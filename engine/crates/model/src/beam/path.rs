//! Arena-backed beam paths and text history.

use super::learned::BeamEdge;
use super::prune::MAX_RECOMBINED_ALTERNATIVES;
pub(super) use super::prune::{
    BeamPathReserve, BeamQuota, PruneScratch, candidate_has_permanent_user_entry,
    embedded_ascii_reserve_slots, prune_paths,
};
use super::word_pool::WordPool;
use crate::analysis::SegmentEdge;
use crate::scoring::{BeamEntry, HistorySnapshot, OctagramHistory, resolve_initial_octagram_words};
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_types::{LearningToken, SegmentKind};

pub(super) const ROOT_NODE: u32 = u32::MAX;
/// Fixed block size for persistent copy-on-write sharing of `PathArena` nodes.
const NODE_BLOCK_SHIFT: usize = 8;
const NODE_BLOCK_SIZE: usize = 1 << NODE_BLOCK_SHIFT;
const NODE_BLOCK_MASK: usize = NODE_BLOCK_SIZE - 1;

#[derive(Clone, Copy, Debug)]
pub(super) struct RecombinedArc {
    pub(super) alt_node: u32,
    pub(super) score_gap: i64,
    pub(super) octagram_gap: i64,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(super) struct PathFlags {
    pub(super) correction_edits: u8,
    pub(super) length_changing_correction: bool,
    pub(super) abbreviation_used: bool,
    pub(super) ends_with_partial: bool,
    pub(super) uses_penalized_embedded_literal: bool,
    pub(super) has_reservable_embedded_ascii: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PartialPath {
    pub(super) node: u32,
    pub(super) text_hash: u64,
    pub(super) text_len: usize,
    pub(super) score_q16: i64,
    pub(super) octagram_score_q16: i64,
    pub(super) edge_count: u16,
    pub(super) flags: PathFlags,
    pub(super) last_word_id: u32,
    pub(super) previous_word_id: u32,
    pub(super) octagram_history: OctagramHistory,
    /// Input bytes consumed by the most recent edge.
    pub(super) last_step_len: u8,
    /// Word ids of the first three tokens, used to protect prefix diversity.
    pub(super) prefix_words: [u32; 3],
}

impl PartialPath {
    pub(super) fn is_reservable_embedded_ascii(&self) -> bool {
        self.flags.has_reservable_embedded_ascii && self.flags.correction_edits == 0
    }

    pub(super) fn root(
        initial_context: &[LearningToken],
        octagram_context: &str,
        arena: &mut PathArena,
    ) -> Self {
        let (previous_word, last_word) =
            resolve_initial_octagram_words(initial_context, octagram_context);
        let last_word_id = arena.intern_word(&last_word);
        let previous_word_id = arena.intern_word(&previous_word);
        Self {
            node: ROOT_NODE,
            text_hash: 0xcbf29ce484222325,
            text_len: 0,
            score_q16: 0,
            octagram_score_q16: 0,
            edge_count: 0,
            flags: PathFlags::default(),
            last_word_id,
            previous_word_id,
            octagram_history: OctagramHistory::from_initial(initial_context, octagram_context),
            last_step_len: 0,
            prefix_words: [0; 3],
        }
    }

    pub(super) fn extend_edge(
        &self,
        arena: &mut PathArena,
        edge: &SegmentEdge,
        token_ref: EdgeTokenRef,
        scored: ScoredBeamEntry<'_>,
        length_changing_correction: bool,
    ) -> Self {
        let word = scored.entry.text();
        let word_id = arena.intern_word(word);
        let annotation = (self.edge_count == 0)
            .then(|| scored.entry.annotation().map(Box::from))
            .flatten();
        let text_hash = extend_text_hash(self.text_hash, word);
        let text_len = self.text_len.saturating_add(word.len());
        let node = arena.extend(self.node, word_id, annotation, token_ref);
        let (score_q16, octagram_score_q16) = scored.scores;
        let is_penalized_embedded_ascii = edge.penalize_embedded_ascii && word.is_ascii();
        let is_reservable_embedded_ascii = edge.reserve_embedded_ascii && word.is_ascii();
        let mut prefix_words = self.prefix_words;
        if let Some(slot) = prefix_words.get_mut(usize::from(self.edge_count)) {
            *slot = word_id;
        }
        Self {
            node,
            text_hash,
            text_len,
            score_q16,
            octagram_score_q16,
            edge_count: self.edge_count.saturating_add(1),
            flags: PathFlags {
                correction_edits: self
                    .flags
                    .correction_edits
                    .saturating_add(edge.correction_edits),
                length_changing_correction: self.flags.length_changing_correction
                    || length_changing_correction,
                abbreviation_used: self.flags.abbreviation_used || edge.is_abbreviation,
                ends_with_partial: edge.kind == SegmentKind::Partial,
                uses_penalized_embedded_literal: self.flags.uses_penalized_embedded_literal
                    || is_penalized_embedded_ascii,
                has_reservable_embedded_ascii: self.flags.has_reservable_embedded_ascii
                    || is_reservable_embedded_ascii,
            },
            last_word_id: word_id,
            previous_word_id: self.last_word_id,
            octagram_history: self.octagram_history.extended(word),
            last_step_len: u8::try_from(edge.end.saturating_sub(edge.start)).unwrap_or(u8::MAX),
            prefix_words,
        }
    }
}

/// One scored dictionary or learned entry, ready to become a path edge.
pub(super) struct ScoredBeamEntry<'a> {
    pub(super) entry: BeamEntry<'a>,
    pub(super) scores: (i64, i64),
}

#[derive(Clone, Debug)]
struct PathNode {
    parent: u32,
    word_id: u32,
    annotation: Option<Box<str>>,
    token: EdgeTokenRef,
    // Out-of-line so the common zero-recombination PathNode shrinks by two words.
    #[expect(
        clippy::box_collection,
        reason = "out-of-line Vec shrinks common zero-recombination PathNode by two words"
    )]
    recombined: Option<Box<Vec<RecombinedArc>>>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PathArena {
    full_blocks: Vec<Arc<Vec<PathNode>>>,
    tail: Vec<PathNode>,
    sealed_len: usize,
    word_pool: WordPool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct EdgeTokenRef {
    pub(super) position: u16,
    pub(super) edge_index: u16,
}

impl PathArena {
    #[inline(always)]
    pub(super) fn len(&self) -> usize {
        (self.full_blocks.len() << NODE_BLOCK_SHIFT) + self.tail.len()
    }

    pub(super) fn word_pool_len(&self) -> usize {
        self.word_pool.len()
    }

    pub(super) fn freeze_for_snapshot(&mut self) {
        self.word_pool.freeze_if_needed();
        if self.tail.len() == NODE_BLOCK_SIZE {
            let full = std::mem::take(&mut self.tail);
            self.full_blocks.push(Arc::new(full));
        }
        self.sealed_len = self.len();
    }

    pub(super) fn intern_word(&mut self, text: &str) -> u32 {
        self.word_pool.intern(text)
    }

    #[inline(always)]
    pub(super) fn word(&self, id: u32) -> &str {
        self.word_pool.get(id)
    }

    pub(super) fn clone_prefix(
        &self,
        node_len: usize,
        word_pool_len: usize,
    ) -> (Self, usize, usize) {
        let node_len = node_len.min(self.len());
        let full_count = node_len >> NODE_BLOCK_SHIFT;
        let tail_len = node_len & NODE_BLOCK_MASK;
        let mut full_blocks = Vec::with_capacity(full_count);
        for block in &self.full_blocks[..full_count] {
            full_blocks.push(Arc::clone(block));
        }
        let (tail, copied_nodes) = if tail_len > 0 {
            let mut tail = Vec::with_capacity(NODE_BLOCK_SIZE);
            if full_count < self.full_blocks.len() {
                tail.extend_from_slice(&self.full_blocks[full_count][..tail_len]);
            } else {
                tail.extend_from_slice(&self.tail[..tail_len]);
            }
            (tail, tail_len)
        } else {
            (Vec::new(), 0)
        };
        let (word_pool, copied_words) = self.word_pool.clone_prefix(word_pool_len);
        (
            Self {
                full_blocks,
                tail,
                sealed_len: node_len,
                word_pool,
            },
            copied_nodes,
            copied_words,
        )
    }

    pub(super) fn extend(
        &mut self,
        parent: u32,
        word_id: u32,
        annotation: Option<Box<str>>,
        token: EdgeTokenRef,
    ) -> u32 {
        let id = u32::try_from(self.len()).expect("beam path node count fits in u32");
        if self.tail.len() == NODE_BLOCK_SIZE {
            let full = std::mem::replace(&mut self.tail, Vec::with_capacity(NODE_BLOCK_SIZE));
            self.full_blocks.push(Arc::new(full));
        }
        self.tail.push(PathNode {
            parent,
            word_id,
            annotation,
            token,
            recombined: None,
        });
        id
    }

    pub(super) fn add_recombined(&mut self, winner_node: u32, arc: RecombinedArc) {
        if winner_node == ROOT_NODE {
            return;
        }
        let idx = winner_node as usize;
        if idx >= self.len() {
            return;
        }
        debug_assert!(
            idx >= self.sealed_len,
            "cannot mutate sealed prefix node {idx} < sealed_len {}",
            self.sealed_len
        );
        let full_len = self.full_blocks.len() << NODE_BLOCK_SHIFT;
        let node = if idx >= full_len {
            &mut self.tail[idx - full_len]
        } else {
            let block = Arc::make_mut(&mut self.full_blocks[idx >> NODE_BLOCK_SHIFT]);
            &mut block[idx & NODE_BLOCK_MASK]
        };
        let arcs = node
            .recombined
            .get_or_insert_with(|| Box::new(Vec::with_capacity(2)));
        if arcs.len() < MAX_RECOMBINED_ALTERNATIVES
            && !arcs
                .iter()
                .any(|existing| existing.alt_node == arc.alt_node)
        {
            arcs.push(arc);
        }
    }

    pub(super) fn recombined(&self, node: u32) -> &[RecombinedArc] {
        self.get(node)
            .and_then(|item| item.recombined.as_deref())
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn collect_chain(&self, node: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut current = node;
        while let Some(item) = self.get(current) {
            chain.push(current);
            current = item.parent;
        }
        chain.reverse();
        chain
    }

    pub(super) fn chain_token_key(&self, chain: &[u32]) -> Rc<[u32]> {
        chain
            .iter()
            .filter_map(|&node| {
                let item = self.get(node)?;
                Some((u32::from(item.token.position) << 16) | u32::from(item.token.edge_index))
            })
            .collect()
    }

    pub(super) fn chain_full_text(&self, chain: &[u32]) -> String {
        let total_len: usize = chain
            .iter()
            .filter_map(|&node| self.get(node))
            .map(|item| self.word(item.word_id).len())
            .sum();
        let mut text = String::with_capacity(total_len);
        for &node in chain {
            if let Some(item) = self.get(node) {
                text.push_str(self.word(item.word_id));
            }
        }
        text
    }

    pub(super) fn chain_first_word(&self, chain: &[u32]) -> Option<&str> {
        let item = self.get(*chain.first()?)?;
        Some(self.word(item.word_id))
    }

    pub(super) fn chain_learning_tokens(
        &self,
        chain: &[u32],
        dictionary: &MemoryDictionary,
        edges_by_start: &[Vec<BeamEdge<'_>>],
    ) -> Vec<LearningToken> {
        chain
            .iter()
            .filter_map(|&node| {
                let item = self.get(node)?;
                let token_ref = item.token;
                let edge = &edges_by_start
                    .get(usize::from(token_ref.position))?
                    .get(usize::from(token_ref.edge_index))?
                    .edge;
                let code = edge.code_str(dictionary).to_owned();
                let reading = match edge.reading_iter(dictionary) {
                    Some(syllables) => syllables.map(str::to_owned).collect(),
                    None => vec![code.clone()],
                };
                Some(LearningToken {
                    code,
                    text: self.word(item.word_id).to_owned(),
                    reading,
                })
            })
            .collect()
    }

    pub(super) fn chain_first_annotation(&self, chain: &[u32]) -> Option<String> {
        if chain.len() != 1 {
            return None;
        }
        self.get(chain[0])
            .and_then(|item| item.annotation.as_deref().map(str::to_owned))
    }

    #[inline(always)]
    fn get(&self, node: u32) -> Option<&PathNode> {
        if node == ROOT_NODE {
            return None;
        }
        let idx = node as usize;
        let full_len = self.full_blocks.len() << NODE_BLOCK_SHIFT;
        if idx >= full_len {
            self.tail.get(idx - full_len)
        } else {
            self.full_blocks
                .get(idx >> NODE_BLOCK_SHIFT)
                .and_then(|block| block.get(idx & NODE_BLOCK_MASK))
        }
    }

    fn reverse_words(&self, node: u32) -> impl Iterator<Item = &str> {
        std::iter::successors(self.get(node), |item| self.get(item.parent))
            .map(|item| self.word(item.word_id))
    }

    #[cfg(test)]
    pub(super) fn full_text(&self, node: u32) -> String {
        self.chain_full_text(&self.collect_chain(node))
    }

    fn reverse_bytes(&self, node: u32) -> impl Iterator<Item = u8> {
        self.reverse_words(node).flat_map(|word| word.bytes().rev())
    }

    pub(super) fn eq_full_text(&self, left: u32, right: u32) -> bool {
        left == right || self.reverse_bytes(left).eq(self.reverse_bytes(right))
    }

    pub(super) fn cmp_full_text(&self, left: &PartialPath, right: &PartialPath) -> Ordering {
        if left.node == right.node {
            return Ordering::Equal;
        }
        // Align the shared byte range at the start. Walking backwards, each
        // earlier difference takes precedence over the suffix and length.
        let common = left.text_len.min(right.text_len);
        let lhs = self.reverse_bytes(left.node).skip(left.text_len - common);
        let rhs = self.reverse_bytes(right.node).skip(right.text_len - common);
        lhs.zip(rhs)
            .fold(left.text_len.cmp(&right.text_len), |order, (a, b)| {
                a.cmp(&b).then(order)
            })
    }

    pub(super) fn history_snapshot_bounded(
        &self,
        node: u32,
        user_context_word: Option<&str>,
        initial_context: &[LearningToken],
        max_window: Option<usize>,
    ) -> HistorySnapshot {
        let mut tokens: Vec<_> = self
            .reverse_words(node)
            .chain(
                initial_context
                    .iter()
                    .rev()
                    .map(|token| token.text.as_str()),
            )
            .chain(user_context_word.filter(|word| !word.is_empty()))
            .take(max_window.unwrap_or(usize::MAX))
            .map(str::to_owned)
            .collect();
        tokens.reverse();
        HistorySnapshot::new(tokens)
    }
}

fn extend_text_hash(mut hash: u64, text: &str) -> u64 {
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

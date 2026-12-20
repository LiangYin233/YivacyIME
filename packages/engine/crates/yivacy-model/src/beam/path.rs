//! Arena-backed beam paths, text history, and path pruning.

use super::learned::BeamEdge;
use crate::analysis::SegmentEdge;
use crate::scoring::{resolve_initial_octagram_words, BeamEntry, HistorySnapshot, OctagramHistory};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_rules::decoder_defaults;
use yivacy_types::{ContextScoreSnapshot, LearningToken, SegmentKind};

pub(super) const ROOT_NODE: u32 = u32::MAX;
const MAX_RECOMBINED_ALTERNATIVES: usize = 16;
const RECOMBINATION_MARGIN_Q16: i64 = 163_840;
const EMBEDDED_ASCII_BEAM_RESERVE: usize = 2;
/// Fixed block size for persistent copy-on-write sharing of `PathArena` nodes.
const NODE_BLOCK_SHIFT: usize = 8;
const NODE_BLOCK_SIZE: usize = 1 << NODE_BLOCK_SHIFT;
const NODE_BLOCK_MASK: usize = NODE_BLOCK_SIZE - 1;
/// Freeze the word pool into an immutable base once it grows past this many unique words.
const WORD_POOL_INITIAL_FREEZE: usize = 32;
/// Re-compact the immutable base once the delta pool exceeds this many words.
const WORD_POOL_COMPACT_THRESHOLD: usize = 256;
/// Maximum dead word slack allowed when sharing an existing immutable base across a shorter prefix.
const WORD_POOL_MAX_SLACK: usize = 256;
/// Fraction of the beam protected for competing segmentation shapes.
const SEGMENTATION_RESERVE_DIVISOR: usize = 8;
const MIN_SEGMENTATION_RESERVE_SLOTS: usize = 2;
const MAX_SEGMENTATION_RESERVE_SLOTS: usize = 5;

pub(super) fn embedded_ascii_reserve_slots(beam_width: usize) -> usize {
    if beam_width >= 8 {
        EMBEDDED_ASCII_BEAM_RESERVE
    } else {
        0
    }
}

fn segmentation_reserve_slots(beam_width: usize) -> usize {
    (beam_width / SEGMENTATION_RESERVE_DIVISOR)
        .clamp(
            MIN_SEGMENTATION_RESERVE_SLOTS,
            MAX_SEGMENTATION_RESERVE_SLOTS,
        )
        .min(beam_width / 3)
}

fn prefix_reserve_slots(beam_width: usize) -> usize {
    if beam_width >= decoder_defaults::LONG_SENTENCE_BEAM_WIDTH {
        (beam_width / 5).clamp(2, 8)
    } else {
        0
    }
}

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

#[derive(Debug)]
struct WordPoolBase {
    words: Box<[Arc<str>]>,
    ids: HashMap<Arc<str>, u32>,
    bytes: usize,
}

impl WordPoolBase {
    fn from_words(words: Vec<Arc<str>>) -> Self {
        let mut ids = HashMap::with_capacity_and_hasher(words.len(), Default::default());
        let mut str_bytes = 0usize;
        for (index, word) in words.iter().enumerate() {
            str_bytes += word.len() + 16;
            if index > 0 {
                ids.insert(Arc::clone(word), index as u32);
            }
        }
        let vec_bytes = words.len() * std::mem::size_of::<Arc<str>>();
        let map_bytes =
            ids.capacity() * (std::mem::size_of::<Arc<str>>() + std::mem::size_of::<u32>() + 1);
        Self {
            words: words.into_boxed_slice(),
            ids,
            bytes: str_bytes + vec_bytes + map_bytes + std::mem::size_of::<Self>(),
        }
    }

    #[inline(always)]
    fn estimated_bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Clone, Debug)]
struct WordPool {
    base: Option<Arc<WordPoolBase>>,
    extra_words: Vec<Arc<str>>,
    extra_ids: HashMap<Arc<str>, u32>,
}

impl Default for WordPool {
    fn default() -> Self {
        Self {
            base: None,
            extra_words: vec![Arc::from("")],
            extra_ids: HashMap::default(),
        }
    }
}

impl WordPool {
    fn base_len(&self) -> usize {
        self.base.as_ref().map_or(0, |base| base.words.len())
    }

    fn len(&self) -> usize {
        self.base_len() + self.extra_words.len()
    }

    fn clone_prefix(&self, len: usize) -> (Self, usize) {
        let len = len.min(self.len()).max(1);
        if let Some(base) = &self.base {
            let base_len = base.words.len();
            if len >= base_len {
                let extra_len = (len - base_len).min(self.extra_words.len());
                let extra_words = self.extra_words[..extra_len].to_vec();
                let mut extra_ids =
                    HashMap::with_capacity_and_hasher(extra_len, Default::default());
                for (offset, word) in extra_words.iter().enumerate() {
                    extra_ids.insert(Arc::clone(word), (base_len + offset) as u32);
                }
                return (
                    Self {
                        base: Some(Arc::clone(base)),
                        extra_words,
                        extra_ids,
                    },
                    extra_len,
                );
            }
            if base_len
                <= len
                    .saturating_add(WORD_POOL_MAX_SLACK)
                    .max(len.saturating_mul(2))
            {
                return (
                    Self {
                        base: Some(Arc::clone(base)),
                        extra_words: Vec::new(),
                        extra_ids: HashMap::default(),
                    },
                    0,
                );
            }
            let words = base.words[..len].to_vec();
            let copied = words.len();
            if len >= WORD_POOL_INITIAL_FREEZE {
                return (
                    Self {
                        base: Some(Arc::new(WordPoolBase::from_words(words))),
                        extra_words: Vec::new(),
                        extra_ids: HashMap::default(),
                    },
                    copied,
                );
            }
            let mut extra_ids = HashMap::with_capacity_and_hasher(len, Default::default());
            for (index, word) in words.iter().enumerate().skip(1) {
                extra_ids.insert(Arc::clone(word), index as u32);
            }
            return (
                Self {
                    base: None,
                    extra_words: words,
                    extra_ids,
                },
                copied,
            );
        }
        let extra_words = self.extra_words[..len].to_vec();
        let mut extra_ids = HashMap::with_capacity_and_hasher(len, Default::default());
        for (index, word) in extra_words.iter().enumerate().skip(1) {
            extra_ids.insert(Arc::clone(word), index as u32);
        }
        (
            Self {
                base: None,
                extra_words,
                extra_ids,
            },
            len,
        )
    }

    fn freeze_if_needed(&mut self) {
        let should_freeze = match &self.base {
            None => self.extra_words.len() >= WORD_POOL_INITIAL_FREEZE,
            Some(_) => self.extra_words.len() >= WORD_POOL_COMPACT_THRESHOLD,
        };
        if !should_freeze {
            return;
        }
        let mut words = Vec::with_capacity(self.len());
        if let Some(base) = self.base.take() {
            words.extend(base.words.iter().cloned());
        }
        words.append(&mut self.extra_words);
        self.extra_ids.clear();
        self.base = Some(Arc::new(WordPoolBase::from_words(words)));
    }

    fn intern(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        if let Some(&id) = self.extra_ids.get(text) {
            return id;
        }
        if let Some(base) = &self.base {
            if let Some(&id) = base.ids.get(text) {
                return id;
            }
        }
        let id = u32::try_from(self.len()).expect("beam word pool fits in u32");
        let word: Arc<str> = Arc::from(text);
        self.extra_words.push(Arc::clone(&word));
        self.extra_ids.insert(word, id);
        id
    }

    #[inline(always)]
    fn get(&self, id: u32) -> &str {
        let idx = id as usize;
        if let Some(base) = &self.base {
            let base_len = base.words.len();
            if idx < base_len {
                return base.words[idx].as_ref();
            }
            return self
                .extra_words
                .get(idx - base_len)
                .map(AsRef::as_ref)
                .unwrap_or("");
        }
        self.extra_words.get(idx).map(AsRef::as_ref).unwrap_or("")
    }

    fn estimated_extra_bytes(&self) -> usize {
        let str_bytes: usize = self.extra_words.iter().map(|w| w.len() + 16).sum();
        let vec_bytes = self.extra_words.capacity() * std::mem::size_of::<Arc<str>>();
        let map_bytes = self.extra_ids.capacity()
            * (std::mem::size_of::<Arc<str>>() + std::mem::size_of::<u32>() + 1);
        str_bytes + vec_bytes + map_bytes
    }

    fn add_unique_bytes(&self, seen: &mut rustc_hash::FxHashSet<usize>, total: &mut usize) {
        if let Some(base) = &self.base {
            let ptr = Arc::as_ptr(base) as usize;
            if seen.insert(ptr) {
                *total += base.estimated_bytes();
            }
        }
        *total += self.estimated_extra_bytes();
    }
}

#[derive(Clone, Debug)]
struct PathNode {
    parent: u32,
    word_id: u32,
    annotation: Option<Box<str>>,
    token: EdgeTokenRef,
    // Out-of-line so the common zero-recombination PathNode shrinks by two words.
    #[allow(clippy::box_collection)]
    recombined: Option<Box<Vec<RecombinedArc>>>,
}

#[derive(Clone, Debug)]
struct PathNodeBlock {
    nodes: Vec<PathNode>,
    bytes: usize,
}

impl PathNodeBlock {
    fn seal(nodes: Vec<PathNode>) -> Self {
        let mut bytes =
            nodes.capacity() * std::mem::size_of::<PathNode>() + std::mem::size_of::<Self>();
        for node in &nodes {
            if let Some(annotation) = &node.annotation {
                bytes += annotation.len();
            }
            if let Some(recombined) = &node.recombined {
                bytes += std::mem::size_of::<Vec<RecombinedArc>>()
                    + recombined.capacity() * std::mem::size_of::<RecombinedArc>();
            }
        }
        Self { nodes, bytes }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct PathArena {
    full_blocks: Vec<Arc<PathNodeBlock>>,
    tail: Vec<PathNode>,
    sealed_len: usize,
    word_pool: WordPool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct EdgeTokenRef {
    pub(super) position: u16,
    pub(super) edge_index: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum BeamPathReserve {
    #[default]
    None,
    Correction(usize),
    Exact(usize),
    ExactWithOmission(usize),
}

impl BeamPathReserve {
    pub(super) fn slots(self) -> usize {
        match self {
            Self::None => 0,
            Self::Correction(slots) | Self::Exact(slots) | Self::ExactWithOmission(slots) => slots,
        }
    }

    pub(super) fn protects(self, path: &PartialPath) -> bool {
        match self {
            Self::None => false,
            Self::Correction(_) => path.flags.correction_edits > 0,
            Self::Exact(_) | Self::ExactWithOmission(_) => path.flags.correction_edits == 0,
        }
    }
}

/// Slot quotas shared by path pruning and the beam's retained-score floor.
#[derive(Clone, Copy, Debug)]
pub(super) struct BeamQuota {
    pub(super) reserve_slots: usize,
    pub(super) embedded_slots: usize,
    pub(super) effective_beam: usize,
    pub(super) omission_count: usize,
    pub(super) normal_beam: usize,
    pub(super) unprotected_cap: usize,
    pub(super) non_omission_cap: usize,
}

impl BeamQuota {
    pub(super) fn new(
        beam_width: usize,
        reserve: BeamPathReserve,
        embedded_count: usize,
        segmentation_reserve: usize,
        prefix_reserve: usize,
        has_protected: bool,
        omission_paths: usize,
    ) -> Self {
        let reserve_slots = reserve.slots();
        let embedded_slots = if embedded_count > 0 {
            embedded_ascii_reserve_slots(beam_width)
        } else {
            0
        };
        let effective_beam = beam_width.saturating_sub(embedded_slots);
        let omission_cap =
            if matches!(reserve, BeamPathReserve::ExactWithOmission(_)) && beam_width >= 4 {
                (beam_width / 8).max(1)
            } else {
                0
            };
        let normal_beam = effective_beam.saturating_sub(segmentation_reserve + prefix_reserve);
        let protected_reserve = if reserve_slots > 0 && has_protected {
            reserve_slots.min(normal_beam)
        } else {
            0
        };
        let omission_count = if omission_cap > 0 {
            omission_paths
                .min(omission_cap)
                .min(normal_beam.saturating_sub(protected_reserve))
        } else {
            0
        };
        let unprotected_cap = normal_beam
            .saturating_sub(protected_reserve)
            .saturating_sub(omission_count);
        let non_omission_cap = normal_beam.saturating_sub(omission_count);
        Self {
            reserve_slots,
            embedded_slots,
            effective_beam,
            omission_count,
            normal_beam,
            unprotected_cap,
            non_omission_cap,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PruneContextKey {
    previous_word_id: u32,
    last_word_id: u32,
    flags: PathFlags,
    octagram_history_hash: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SegmentationKey {
    edge_count: u16,
    last_step_len: u8,
}

fn segmentation_key(path: &PartialPath) -> SegmentationKey {
    SegmentationKey {
        edge_count: path.edge_count,
        last_step_len: path.last_step_len,
    }
}

#[derive(Default)]
pub(super) struct PruneScratch {
    pub(super) last_word_limit: usize,
    pub(super) octagram_history_diversity: bool,
    pub(super) long_sentence_diversity: bool,
    last_word_counts: HashMap<u32, usize>,
    context_counts: HashMap<PruneContextKey, PruneContext>,
    text_indices: Vec<(usize, Option<usize>)>,
    selected: Vec<usize>,
    deferred: Vec<usize>,
    recombined_pending: Vec<(u32, RecombinedArc)>,
    segmentation_counts: HashMap<SegmentationKey, usize>,
    selected_segments: Vec<SegmentationKey>,
    selected_prefixes: Vec<[u32; 3]>,
}

#[derive(Default)]
struct PruneContext {
    count: usize,
    text_index: Option<usize>,
    winner_index: Option<usize>,
    recombined_count: usize,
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
            self.full_blocks.push(Arc::new(PathNodeBlock::seal(full)));
        }
        self.sealed_len = self.len();
    }

    pub(super) fn add_unique_bytes(
        &self,
        seen: &mut rustc_hash::FxHashSet<usize>,
        total: &mut usize,
    ) {
        for block in &self.full_blocks {
            let ptr = Arc::as_ptr(block) as usize;
            if seen.insert(ptr) {
                *total += block.bytes;
            }
        }
        let mut tail_bytes = self.tail.capacity() * std::mem::size_of::<PathNode>();
        for node in &self.tail {
            if let Some(annotation) = &node.annotation {
                tail_bytes += annotation.len();
            }
            if let Some(recombined) = &node.recombined {
                tail_bytes += std::mem::size_of::<Vec<RecombinedArc>>()
                    + recombined.capacity() * std::mem::size_of::<RecombinedArc>();
            }
        }
        *total +=
            tail_bytes + self.full_blocks.capacity() * std::mem::size_of::<Arc<PathNodeBlock>>();
        self.word_pool.add_unique_bytes(seen, total);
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
                tail.extend_from_slice(&self.full_blocks[full_count].nodes[..tail_len]);
            } else {
                tail.extend_from_slice(&self.tail[..tail_len]);
            }
            (tail, tail_len)
        } else {
            (Vec::with_capacity(NODE_BLOCK_SIZE), 0)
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
            self.full_blocks.push(Arc::new(PathNodeBlock::seal(full)));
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
        let mut added_bytes = 0usize;
        let node = if idx >= full_len {
            &mut self.tail[idx - full_len]
        } else {
            &mut Arc::make_mut(&mut self.full_blocks[idx >> NODE_BLOCK_SHIFT]).nodes
                [idx & NODE_BLOCK_MASK]
        };
        let was_none = node.recombined.is_none();
        let arcs = node
            .recombined
            .get_or_insert_with(|| Box::new(Vec::with_capacity(2)));
        let old_cap = arcs.capacity();
        if arcs.len() < MAX_RECOMBINED_ALTERNATIVES
            && !arcs
                .iter()
                .any(|existing| existing.alt_node == arc.alt_node)
        {
            arcs.push(arc);
            if idx < full_len {
                if was_none {
                    added_bytes += std::mem::size_of::<Vec<RecombinedArc>>()
                        + arcs.capacity() * std::mem::size_of::<RecombinedArc>();
                } else if arcs.capacity() > old_cap {
                    added_bytes +=
                        (arcs.capacity() - old_cap) * std::mem::size_of::<RecombinedArc>();
                }
            }
        }
        if added_bytes > 0 {
            Arc::make_mut(&mut self.full_blocks[idx >> NODE_BLOCK_SHIFT]).bytes += added_bytes;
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

    pub(super) fn chain_token_key(&self, chain: &[u32]) -> Box<[u32]> {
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

    pub(super) fn chain_first_correction_span(
        &self,
        chain: &[u32],
        edges_by_start: &[Vec<BeamEdge<'_>>],
    ) -> Option<(usize, usize)> {
        chain.iter().find_map(|&node| {
            let item = self.get(node)?;
            let edge = &edges_by_start
                .get(usize::from(item.token.position))?
                .get(usize::from(item.token.edge_index))?
                .edge;
            (edge.correction_edits > 0).then_some((edge.start, edge.end))
        })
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
                .and_then(|block| block.nodes.get(idx & NODE_BLOCK_MASK))
        }
    }

    /// Walks all word chunks along the path from root to `node` without allocating for <= 64 nodes.
    fn with_forward_words<R>(&self, node: u32, f: impl FnOnce(&[&str]) -> R) -> R {
        let mut stack = [""; 64];
        let mut count = 0usize;
        let mut current = node;
        while let Some(item) = self.get(current) {
            let word = self.word(item.word_id);
            if count < stack.len() {
                stack[count] = word;
                count += 1;
                current = item.parent;
            } else {
                let mut heap = Vec::with_capacity(count + 8);
                heap.extend_from_slice(&stack);
                while let Some(more) = self.get(current) {
                    heap.push(self.word(more.word_id));
                    current = more.parent;
                }
                heap.reverse();
                return f(&heap);
            }
        }
        stack[..count].reverse();
        f(&stack[..count])
    }

    #[cfg(test)]
    pub(super) fn full_text(&self, node: u32) -> String {
        self.with_forward_words(node, |words| {
            let total_len: usize = words.iter().map(|word| word.len()).sum();
            let mut text = String::with_capacity(total_len);
            for word in words {
                text.push_str(word);
            }
            text
        })
    }

    pub(super) fn eq_full_text(&self, left: u32, right: u32) -> bool {
        if left == right {
            return true;
        }
        let mut left_cur = self.get(left);
        let mut right_cur = self.get(right);
        let mut left_rem = left_cur.map_or(&[][..], |n| self.word(n.word_id).as_bytes());
        let mut right_rem = right_cur.map_or(&[][..], |n| self.word(n.word_id).as_bytes());
        loop {
            if left_rem.is_empty() {
                left_cur = left_cur.and_then(|n| self.get(n.parent));
                if let Some(n) = left_cur {
                    left_rem = self.word(n.word_id).as_bytes();
                    continue;
                }
            }
            if right_rem.is_empty() {
                right_cur = right_cur.and_then(|n| self.get(n.parent));
                if let Some(n) = right_cur {
                    right_rem = self.word(n.word_id).as_bytes();
                    continue;
                }
            }
            if left_rem.is_empty() || right_rem.is_empty() {
                return left_rem.is_empty() && right_rem.is_empty();
            }
            let len = left_rem.len().min(right_rem.len());
            if left_rem[left_rem.len() - len..] != right_rem[right_rem.len() - len..] {
                return false;
            }
            left_rem = &left_rem[..left_rem.len() - len];
            right_rem = &right_rem[..right_rem.len() - len];
        }
    }

    pub(super) fn cmp_full_text(&self, left: u32, right: u32) -> Ordering {
        if left == right {
            return Ordering::Equal;
        }
        self.with_forward_words(left, |left_words| {
            self.with_forward_words(right, |right_words| {
                let mut li = 0usize;
                let mut ri = 0usize;
                let mut lo = 0usize;
                let mut ro = 0usize;
                while li < left_words.len() && ri < right_words.len() {
                    let lb = &left_words[li].as_bytes()[lo..];
                    let rb = &right_words[ri].as_bytes()[ro..];
                    if lb.is_empty() {
                        li += 1;
                        lo = 0;
                        continue;
                    }
                    if rb.is_empty() {
                        ri += 1;
                        ro = 0;
                        continue;
                    }
                    let n = lb.len().min(rb.len());
                    match lb[..n].cmp(&rb[..n]) {
                        Ordering::Equal => {
                            lo += n;
                            ro += n;
                        }
                        ord => return ord,
                    }
                }
                while li < left_words.len() && left_words[li].as_bytes()[lo..].is_empty() {
                    li += 1;
                    lo = 0;
                }
                while ri < right_words.len() && right_words[ri].as_bytes()[ro..].is_empty() {
                    ri += 1;
                    ro = 0;
                }
                (li < left_words.len()).cmp(&(ri < right_words.len()))
            })
        })
    }

    pub(super) fn history_snapshot(
        &self,
        node: u32,
        user_context_word: Option<&str>,
        initial_context: &[LearningToken],
    ) -> HistorySnapshot {
        self.with_forward_words(node, |words| {
            HistorySnapshot::from_context(user_context_word, initial_context, words.iter().copied())
        })
    }

    pub(super) fn history_snapshot_bounded(
        &self,
        node: u32,
        user_context_word: Option<&str>,
        initial_context: &[LearningToken],
        max_window: Option<usize>,
    ) -> HistorySnapshot {
        let Some(limit) = max_window else {
            return self.history_snapshot(node, user_context_word, initial_context);
        };
        if limit == 0 {
            return HistorySnapshot::new(Vec::new());
        }
        let mut tokens = Vec::with_capacity(limit);
        let mut current = node;
        while tokens.len() < limit {
            let Some(item) = self.get(current) else {
                break;
            };
            tokens.push(self.word(item.word_id).to_owned());
            current = item.parent;
        }
        if tokens.len() < limit {
            for token in initial_context.iter().rev() {
                if tokens.len() >= limit {
                    break;
                }
                tokens.push(token.text.clone());
            }
        }
        if tokens.len() < limit {
            if let Some(word) = user_context_word.filter(|w| !w.is_empty()) {
                tokens.push(word.to_owned());
            }
        }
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

/// Returns whether the whole candidate is one permanent user entry.
///
/// A composed sentence may contain user-word tokens, but only the complete
/// candidate counts: partial matches never mark a composition as a user word.
pub(super) fn candidate_has_permanent_user_entry(
    model: Option<&dyn ContextScoreSnapshot>,
    candidate_code: &str,
    candidate_text: &str,
    token_path: &[LearningToken],
) -> bool {
    model.is_some_and(|model| {
        yivacy_types::with_candidate_code(candidate_code, token_path, |code| {
            model.is_permanent_phrase(code, candidate_text)
        })
    })
}

pub(super) fn path_order(arena: &PathArena, left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| {
            left.flags
                .correction_edits
                .cmp(&right.flags.correction_edits)
        })
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| arena.cmp_full_text(left.node, right.node))
        .then_with(|| {
            arena
                .word(left.last_word_id)
                .cmp(arena.word(right.last_word_id))
        })
        .then_with(|| {
            arena
                .word(left.previous_word_id)
                .cmp(arena.word(right.previous_word_id))
        })
}

fn context_key(arena: &PathArena, path: &PartialPath, history_diversity: bool) -> PruneContextKey {
    let last_word_is_single_char = arena.word(path.last_word_id).chars().count() == 1;
    let octagram_history_hash = if history_diversity && last_word_is_single_char {
        path.octagram_history.stable_hash()
    } else {
        0
    };
    PruneContextKey {
        previous_word_id: path.previous_word_id,
        last_word_id: path.last_word_id,
        flags: path.flags,
        octagram_history_hash,
    }
}

fn group_contains_full_text(
    arena: &PathArena,
    group: &PruneContext,
    path: &PartialPath,
    paths: &[PartialPath],
    text_indices: &[(usize, Option<usize>)],
) -> bool {
    let mut previous = group.text_index;
    while let Some(node_index) = previous {
        let (prior_index, prior_previous) = text_indices[node_index];
        let prior = &paths[prior_index];
        if prior.text_hash == path.text_hash
            && prior.text_len == path.text_len
            && arena.eq_full_text(prior.node, path.node)
        {
            return true;
        }
        previous = prior_previous;
    }
    false
}

fn try_append_recombined_arc(
    arena: &PathArena,
    group: &mut PruneContext,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    text_indices: &mut Vec<(usize, Option<usize>)>,
    recombined_pending: &mut Vec<(u32, RecombinedArc)>,
) {
    let Some(winner_index) = group.winner_index else {
        return;
    };
    let winner = &paths[winner_index];
    if group
        .recombined_count
        .saturating_add(arena.recombined(winner.node).len())
        >= MAX_RECOMBINED_ALTERNATIVES
    {
        return;
    }
    let score_gap = winner.score_q16.saturating_sub(path.score_q16);
    if (0..=RECOMBINATION_MARGIN_Q16).contains(&score_gap) && path.node != winner.node {
        text_indices.push((index, group.text_index));
        group.text_index = Some(text_indices.len() - 1);
        group.recombined_count += 1;
        recombined_pending.push((
            winner.node,
            RecombinedArc {
                alt_node: path.node,
                score_gap,
                octagram_gap: winner
                    .octagram_score_q16
                    .saturating_sub(path.octagram_score_q16),
            },
        ));
    }
}

fn try_recombine_into_existing(
    arena: &PathArena,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    scratch: &mut PruneScratch,
) -> bool {
    let key = context_key(arena, path, scratch.octagram_history_diversity);
    let PruneScratch {
        context_counts,
        text_indices,
        recombined_pending,
        ..
    } = scratch;
    let Some(group) = context_counts.get_mut(&key) else {
        return false;
    };
    if group.winner_index.is_none() {
        return false;
    }
    if !group_contains_full_text(arena, group, path, paths, text_indices) {
        try_append_recombined_arc(
            arena,
            group,
            index,
            path,
            paths,
            text_indices,
            recombined_pending,
        );
    }
    true
}

fn try_select_path(
    arena: &PathArena,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    paths_per_context: usize,
    recombine: bool,
    scratch: &mut PruneScratch,
) -> bool {
    let key = context_key(arena, path, scratch.octagram_history_diversity);
    let PruneScratch {
        context_counts,
        text_indices,
        selected,
        recombined_pending,
        ..
    } = scratch;
    let group = context_counts.entry(key).or_default();
    if group_contains_full_text(arena, group, path, paths, text_indices) {
        return false;
    }
    if group.count >= paths_per_context {
        if recombine {
            try_append_recombined_arc(
                arena,
                group,
                index,
                path,
                paths,
                text_indices,
                recombined_pending,
            );
        }
        return false;
    }
    text_indices.push((index, group.text_index));
    group.text_index = Some(text_indices.len() - 1);
    if group.winner_index.is_none() {
        group.winner_index = Some(index);
    }
    group.count += 1;
    selected.push(index);
    true
}

pub(super) fn prune_paths(
    arena: &mut PathArena,
    paths: &mut Vec<PartialPath>,
    beam_width: usize,
    paths_per_context: usize,
    reserve: BeamPathReserve,
    recombine: bool,
    scratch: &mut PruneScratch,
) {
    paths.sort_by(|left, right| path_order(arena, left, right));
    let paths_per_context = if recombine {
        1
    } else {
        paths_per_context.max(1)
    };
    scratch.context_counts.clear();
    scratch.last_word_counts.clear();
    scratch.text_indices.clear();
    scratch.selected.clear();
    scratch.deferred.clear();
    scratch.recombined_pending.clear();
    scratch.segmentation_counts.clear();
    scratch.selected_segments.clear();
    scratch.selected_prefixes.clear();
    let dominant_segmentation = paths.first().map(segmentation_key);
    let dominant_prefix = paths.first().map(|path| path.prefix_words);
    for path in paths.iter() {
        *scratch
            .segmentation_counts
            .entry(segmentation_key(path))
            .or_default() += 1;
    }
    let has_segmentation_alternatives = dominant_segmentation.is_some_and(|dominant| {
        paths.iter().any(|path| {
            let key = segmentation_key(path);
            key != dominant && scratch.segmentation_counts.get(&key).copied().unwrap_or(0) >= 2
        })
    });
    let segmentation_reserve = if scratch.long_sentence_diversity && has_segmentation_alternatives {
        segmentation_reserve_slots(beam_width)
    } else {
        0
    };
    let has_prefix_alternatives = dominant_prefix
        .is_some_and(|dominant| paths.iter().any(|path| path.prefix_words != dominant));
    let prefix_reserve = if scratch.long_sentence_diversity && has_prefix_alternatives {
        prefix_reserve_slots(beam_width)
    } else {
        0
    };
    let quota = BeamQuota::new(
        beam_width,
        reserve,
        paths
            .iter()
            .filter(|path| path.is_reservable_embedded_ascii())
            .count(),
        segmentation_reserve,
        prefix_reserve,
        paths.iter().any(|path| reserve.protects(path)),
        paths
            .iter()
            .filter(|path| path.flags.length_changing_correction)
            .count(),
    );
    let mut selected_unprotected = 0usize;
    let mut selected_omission = 0usize;
    let mut selected_non_omission = 0usize;
    let mut selected_embedded = 0usize;
    let mut selected_segmentation_reserved = 0usize;
    let mut selected_prefix_reserved = 0usize;
    let mut min_selected_score = i64::MAX;
    for (index, path) in paths.iter().enumerate() {
        if scratch.selected.len() == beam_width {
            if !recombine
                || min_selected_score.saturating_sub(path.score_q16) > RECOMBINATION_MARGIN_Q16
            {
                break;
            }
            try_recombine_into_existing(arena, index, path, paths, scratch);
            continue;
        }
        let takes_embedded_slot = quota.embedded_slots > 0
            && path.is_reservable_embedded_ascii()
            && selected_embedded < quota.embedded_slots;
        let takes_omission_slot = quota.omission_count > 0
            && path.flags.length_changing_correction
            && selected_omission < quota.omission_count;
        let segmentation = segmentation_key(path);
        let prefix = path.prefix_words;
        let takes_prefix_slot = !takes_embedded_slot
            && !takes_omission_slot
            && prefix_reserve > 0
            && selected_prefix_reserved < prefix_reserve
            && dominant_prefix.is_some_and(|dominant| prefix != dominant)
            && !scratch.selected_prefixes.contains(&prefix);
        let takes_segmentation_slot = !takes_embedded_slot
            && !takes_omission_slot
            && !takes_prefix_slot
            && segmentation_reserve > 0
            && selected_segmentation_reserved < segmentation_reserve
            && dominant_segmentation.is_some_and(|dominant| segmentation != dominant)
            && scratch
                .segmentation_counts
                .get(&segmentation)
                .copied()
                .unwrap_or(0)
                >= 2
            && !scratch.selected_segments.contains(&segmentation);
        let is_protected =
            takes_omission_slot || (quota.reserve_slots > 0 && reserve.protects(path));
        let regular_selected = scratch.selected.len().saturating_sub(selected_embedded);
        let exceeds_regular_cap = !takes_embedded_slot
            && !takes_prefix_slot
            && !takes_segmentation_slot
            && (regular_selected >= quota.normal_beam
                || (quota.omission_count > 0
                    && !takes_omission_slot
                    && selected_non_omission >= quota.non_omission_cap)
                || (!is_protected && selected_unprotected >= quota.unprotected_cap));
        let repeated = scratch.last_word_limit > 0
            && !takes_embedded_slot
            && !takes_prefix_slot
            && !takes_segmentation_slot
            && !is_protected
            && scratch
                .last_word_counts
                .get(&path.last_word_id)
                .copied()
                .unwrap_or(0)
                >= scratch.last_word_limit;
        if exceeds_regular_cap || repeated {
            if !(recombine && try_recombine_into_existing(arena, index, path, paths, scratch)) {
                scratch.deferred.push(index);
            }
            continue;
        }
        if try_select_path(
            arena,
            index,
            path,
            paths,
            paths_per_context,
            recombine,
            scratch,
        ) {
            min_selected_score = min_selected_score.min(path.score_q16);
            if scratch.last_word_limit > 0 {
                *scratch
                    .last_word_counts
                    .entry(path.last_word_id)
                    .or_default() += 1;
            }
            scratch.selected_segments.push(segmentation);
            scratch.selected_prefixes.push(prefix);
            if takes_omission_slot {
                selected_omission += 1;
            }
            if takes_embedded_slot {
                selected_embedded += 1;
            } else {
                if takes_prefix_slot {
                    selected_prefix_reserved += 1;
                } else if takes_segmentation_slot {
                    selected_segmentation_reserved += 1;
                }
                if !takes_omission_slot {
                    selected_non_omission += 1;
                }
                if !is_protected {
                    selected_unprotected += 1;
                }
            }
            if !recombine && scratch.selected.len() == beam_width {
                break;
            }
        }
    }
    if scratch.selected.len() < beam_width && !scratch.deferred.is_empty() {
        let deferred = std::mem::take(&mut scratch.deferred);
        for &index in &deferred {
            if scratch.selected.len() == beam_width {
                if !recombine
                    || min_selected_score.saturating_sub(paths[index].score_q16)
                        > RECOMBINATION_MARGIN_Q16
                {
                    break;
                }
                try_recombine_into_existing(arena, index, &paths[index], paths, scratch);
                continue;
            }
            if try_select_path(
                arena,
                index,
                &paths[index],
                paths,
                paths_per_context,
                recombine,
                scratch,
            ) {
                min_selected_score = min_selected_score.min(paths[index].score_q16);
            }
        }
        scratch.deferred = deferred;
        scratch.selected.sort_unstable();
    }
    for &(winner_node, arc) in &scratch.recombined_pending {
        arena.add_recombined(winner_node, arc);
    }
    scratch.recombined_pending.clear();
    let mut selected = scratch.selected.iter().copied().peekable();
    let mut index = 0;
    paths.retain(|_| {
        let keep = selected.peek().copied() == Some(index);
        if keep {
            selected.next();
        }
        index += 1;
        keep
    });
}

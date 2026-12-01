//! Arena-backed beam paths, text history, and path pruning.

use super::super::learned::BeamEdge;
use super::super::scoring::{resolve_initial_octagram_words, HistorySnapshot, ScoredPathContext};
use super::ranking::ScoredBeamEntry;
use crate::analysis::SegmentEdge;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_types::{ContextScoreSnapshot, LearningToken, SegmentKind};

pub(in super::super) const ROOT_NODE: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub(in super::super) struct PartialPath {
    pub(in super::super) node: u32,
    pub(in super::super) token_count: usize,
    pub(in super::super) text_hash: u64,
    pub(in super::super) text_len: usize,
    pub(in super::super) score_q16: i64,
    pub(in super::super) octagram_score_q16: i64,
    pub(in super::super) user_score_q16: i64,
    pub(in super::super) edge_count: u16,
    pub(in super::super) correction_edits: u8,
    pub(in super::super) abbreviation_used: bool,
    pub(in super::super) ends_with_partial: bool,
    pub(in super::super) uses_penalized_embedded_literal: bool,
    pub(in super::super) last_word: Arc<str>,
    pub(in super::super) previous_word: Arc<str>,
    pub(in super::super) last_word_id: usize,
    pub(in super::super) previous_word_id: usize,
}

impl PartialPath {
    pub(in super::super) fn root(
        initial_context: &[LearningToken],
        octagram_context: &str,
        intern_text_id: &mut impl FnMut(&str) -> usize,
    ) -> Self {
        let (previous_word, last_word) =
            resolve_initial_octagram_words(initial_context, octagram_context);
        let last_word: Arc<str> = Arc::from(last_word.as_ref());
        let previous_word: Arc<str> = Arc::from(previous_word.as_ref());
        let last_word_id = intern_text_id(&last_word);
        let previous_word_id = intern_text_id(&previous_word);
        Self {
            node: ROOT_NODE,
            token_count: 0,
            text_hash: 0xcbf29ce484222325,
            text_len: 0,
            score_q16: 0,
            octagram_score_q16: 0,
            user_score_q16: 0,
            edge_count: 0,
            correction_edits: 0,
            abbreviation_used: false,
            ends_with_partial: false,
            uses_penalized_embedded_literal: false,
            last_word,
            previous_word,
            last_word_id,
            previous_word_id,
        }
    }

    pub(super) fn extend_edge(
        &self,
        arena: &mut PathArena,
        edge: &SegmentEdge,
        token_ref: EdgeTokenRef,
        scored: ScoredBeamEntry<'_>,
        interned_word: (usize, Arc<str>),
    ) -> Self {
        let (word_id, word) = interned_word;
        let annotation = (self.token_count == 0)
            .then(|| scored.entry.annotation().map(Arc::from))
            .flatten();
        let text_hash = extend_text_hash(self.text_hash, &word);
        let text_len = self.text_len.saturating_add(word.len());
        let node = arena.extend(self.node, Arc::clone(&word), annotation, Some(token_ref));
        let (score_q16, octagram_score_q16, user_score_q16) = scored.scores;
        Self {
            node,
            token_count: self.token_count + 1,
            text_hash,
            text_len,
            score_q16,
            octagram_score_q16,
            user_score_q16,
            edge_count: self.edge_count.saturating_add(1),
            correction_edits: self.correction_edits.saturating_add(edge.correction_edits),
            abbreviation_used: self.abbreviation_used || edge.is_abbreviation,
            ends_with_partial: edge.kind == SegmentKind::Partial,
            uses_penalized_embedded_literal: self.uses_penalized_embedded_literal
                || (edge.penalize_embedded_ascii && scored.entry.text().is_ascii()),
            last_word: word,
            previous_word: Arc::clone(&self.last_word),
            last_word_id: word_id,
            previous_word_id: self.last_word_id,
        }
    }
}

pub(in super::super) struct PathScoringContext<'a> {
    pub(in super::super) path: &'a PartialPath,
    pub(in super::super) history: Option<&'a HistorySnapshot>,
}

impl ScoredPathContext for PathScoringContext<'_> {
    fn score_q16(&self) -> i64 {
        self.path.score_q16
    }

    fn octagram_score_q16(&self) -> i64 {
        self.path.octagram_score_q16
    }

    fn user_score_q16(&self) -> i64 {
        self.path.user_score_q16
    }

    fn edge_count(&self) -> u16 {
        self.path.edge_count
    }

    fn previous_word(&self) -> &str {
        &self.path.previous_word
    }

    fn last_word(&self) -> &str {
        &self.path.last_word
    }

    fn history_snapshot(&self, _initial_context: &[LearningToken]) -> &HistorySnapshot {
        self.history
            .expect("user context creates a history snapshot")
    }
}

#[derive(Clone, Debug)]
struct PathNode {
    parent: u32,
    word: Arc<str>,
    annotation: Option<Arc<str>>,
    token: Option<EdgeTokenRef>,
}

#[derive(Clone, Debug, Default)]
pub(in super::super) struct PathArena {
    nodes: Vec<PathNode>,
}

#[derive(Clone, Copy, Debug)]
pub(in super::super) struct EdgeTokenRef {
    pub(in super::super) position: u16,
    pub(in super::super) edge_index: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in super::super) enum BeamPathReserve {
    #[default]
    None,
    Correction(usize),
    Exact(usize),
}

impl BeamPathReserve {
    pub(in super::super) fn slots(self) -> usize {
        match self {
            Self::None => 0,
            Self::Correction(slots) | Self::Exact(slots) => slots,
        }
    }

    pub(in super::super) fn protects(self, path: &PartialPath) -> bool {
        match self {
            Self::None => false,
            Self::Correction(_) => path.correction_edits > 0,
            Self::Exact(_) => path.correction_edits == 0,
        }
    }
}

#[derive(Default)]
pub(in super::super) struct PruneScratch {
    context_counts: HashMap<(usize, usize, u8), PruneContext>,
    text_indices: Vec<(usize, Option<usize>)>,
    selected: Vec<usize>,
    deferred: Vec<usize>,
}

#[derive(Default)]
struct PruneContext {
    count: usize,
    text_index: Option<usize>,
}

impl PathArena {
    pub(in super::super) fn len(&self) -> usize {
        self.nodes.len()
    }

    pub(in super::super) fn clone_prefix(&self, len: usize) -> Self {
        let len = len.min(self.nodes.len());
        Self {
            nodes: self.nodes[..len].to_vec(),
        }
    }

    pub(in super::super) fn extend(
        &mut self,
        parent: u32,
        word: Arc<str>,
        annotation: Option<Arc<str>>,
        token: Option<EdgeTokenRef>,
    ) -> u32 {
        let id = u32::try_from(self.nodes.len()).expect("beam path node count fits in u32");
        self.nodes.push(PathNode {
            parent,
            word,
            annotation,
            token,
        });
        id
    }

    fn get(&self, node: u32) -> Option<&PathNode> {
        (node != ROOT_NODE).then(|| &self.nodes[node as usize])
    }

    /// Walks all word chunks along the path from root to `node` without allocating for <= 64 nodes.
    fn with_forward_words<R>(&self, node: u32, f: impl FnOnce(&[&str]) -> R) -> R {
        let mut stack = [""; 64];
        let mut count = 0usize;
        let mut current = node;
        while let Some(item) = self.get(current) {
            if count < stack.len() {
                stack[count] = item.word.as_ref();
                count += 1;
                current = item.parent;
            } else {
                let mut heap = Vec::with_capacity(count + 8);
                heap.extend_from_slice(&stack);
                while let Some(more) = self.get(current) {
                    heap.push(more.word.as_ref());
                    current = more.parent;
                }
                heap.reverse();
                return f(&heap);
            }
        }
        stack[..count].reverse();
        f(&stack[..count])
    }

    pub(in super::super) fn full_text(&self, node: u32) -> String {
        self.with_forward_words(node, |words| {
            let total_len: usize = words.iter().map(|word| word.len()).sum();
            let mut text = String::with_capacity(total_len);
            for word in words {
                text.push_str(word);
            }
            text
        })
    }

    pub(in super::super) fn eq_full_text(&self, left: u32, right: u32) -> bool {
        if left == right {
            return true;
        }
        let mut left_cur = self.get(left);
        let mut right_cur = self.get(right);
        let mut left_rem = left_cur.map_or(&[][..], |n| n.word.as_bytes());
        let mut right_rem = right_cur.map_or(&[][..], |n| n.word.as_bytes());
        loop {
            if left_rem.is_empty() {
                left_cur = left_cur.and_then(|n| self.get(n.parent));
                if let Some(n) = left_cur {
                    left_rem = n.word.as_bytes();
                    continue;
                }
            }
            if right_rem.is_empty() {
                right_cur = right_cur.and_then(|n| self.get(n.parent));
                if let Some(n) = right_cur {
                    right_rem = n.word.as_bytes();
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

    pub(in super::super) fn cmp_full_text(&self, left: u32, right: u32) -> Ordering {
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

    /// Nodes that carry a learning token, ordered from the root to `node`.
    fn token_nodes(&self, node: u32, token_count: usize) -> Vec<&PathNode> {
        let mut nodes = Vec::with_capacity(token_count);
        let mut current = node;
        while let Some(item) = self.get(current) {
            if item.token.is_some() {
                nodes.push(item);
            }
            current = item.parent;
        }
        nodes.reverse();
        nodes
    }

    pub(in super::super) fn history_snapshot(
        &self,
        node: u32,
        token_count: usize,
        initial_context: &[LearningToken],
    ) -> HistorySnapshot {
        let nodes = self.token_nodes(node, token_count);
        let mut history = Vec::with_capacity(initial_context.len().saturating_add(nodes.len()));
        history.extend(initial_context.iter().map(|token| token.text.clone()));
        history.extend(nodes.into_iter().map(|item| item.word.to_string()));
        HistorySnapshot::new(history)
    }

    pub(in super::super) fn learning_tokens(
        &self,
        node: u32,
        token_count: usize,
        dictionary: &MemoryDictionary,
        edges_by_start: &[Vec<BeamEdge<'_>>],
    ) -> Vec<LearningToken> {
        self.token_nodes(node, token_count)
            .into_iter()
            .filter_map(|item| {
                let token_ref = item.token?;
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
                    text: item.word.to_string(),
                    reading,
                })
            })
            .collect()
    }

    pub(in super::super) fn first_annotation(
        &self,
        node: u32,
        token_count: usize,
    ) -> Option<String> {
        if token_count != 1 {
            return None;
        }
        let mut current = node;
        while let Some(item) = self.get(current) {
            if item.token.is_some() {
                return item.annotation.as_deref().map(str::to_owned);
            }
            current = item.parent;
        }
        None
    }
}

fn extend_text_hash(mut hash: u64, text: &str) -> u64 {
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub(super) fn candidate_has_permanent_user_entry(
    model: Option<&dyn ContextScoreSnapshot>,
    candidate_code: &str,
    candidate_text: &str,
    token_path: &[LearningToken],
) -> bool {
    model.is_some_and(|model| {
        let canonical_reading_code: String =
            if !token_path.is_empty() && token_path.iter().all(|token| !token.reading.is_empty()) {
                token_path
                    .iter()
                    .flat_map(|token| token.reading.iter().map(String::as_str))
                    .collect()
            } else {
                String::new()
            };
        model.is_permanent_phrase(candidate_code, candidate_text)
            || (!canonical_reading_code.is_empty()
                && model.is_permanent_phrase(&canonical_reading_code, candidate_text))
            || token_path
                .iter()
                .any(|token| model.is_permanent_phrase(&token.code, &token.text))
    })
}

pub(super) fn path_order(arena: &PathArena, left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| arena.cmp_full_text(left.node, right.node))
        .then_with(|| left.last_word.cmp(&right.last_word))
        .then_with(|| left.previous_word.cmp(&right.previous_word))
}

fn try_select_path(
    arena: &PathArena,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    paths_per_context: usize,
    scratch: &mut PruneScratch,
) -> bool {
    let context = (
        path.previous_word_id,
        path.last_word_id,
        path.correction_edits,
    );
    let group = scratch.context_counts.entry(context).or_default();
    if group.count >= paths_per_context {
        return false;
    }
    let mut previous = group.text_index;
    while let Some(node_index) = previous {
        let (prior_index, prior_previous) = scratch.text_indices[node_index];
        let prior = &paths[prior_index];
        if prior.text_hash == path.text_hash
            && prior.text_len == path.text_len
            && arena.eq_full_text(prior.node, path.node)
        {
            return false;
        }
        previous = prior_previous;
    }
    scratch.text_indices.push((index, group.text_index));
    group.text_index = Some(scratch.text_indices.len() - 1);
    group.count += 1;
    scratch.selected.push(index);
    true
}

pub(in super::super) fn prune_paths(
    arena: &PathArena,
    paths: &mut Vec<PartialPath>,
    beam_width: usize,
    paths_per_context: usize,
    reserve: BeamPathReserve,
    scratch: &mut PruneScratch,
) {
    paths.sort_by(|left, right| path_order(arena, left, right));
    let paths_per_context = paths_per_context.max(1);
    scratch.context_counts.clear();
    scratch.text_indices.clear();
    scratch.selected.clear();
    scratch.deferred.clear();
    let reserve_slots = reserve.slots();
    let has_protected = reserve_slots > 0 && paths.iter().any(|path| reserve.protects(path));
    let unprotected_cap = if has_protected {
        beam_width.saturating_sub(reserve_slots)
    } else {
        beam_width
    };
    let mut selected_protected = 0usize;
    for (index, path) in paths.iter().enumerate() {
        let is_protected = reserve_slots > 0 && reserve.protects(path);
        if !is_protected && scratch.selected.len() - selected_protected >= unprotected_cap {
            scratch.deferred.push(index);
            continue;
        }
        if try_select_path(arena, index, path, paths, paths_per_context, scratch) && is_protected {
            selected_protected += 1;
        }
        if scratch.selected.len() == beam_width {
            break;
        }
    }
    if scratch.selected.len() < beam_width && !scratch.deferred.is_empty() {
        let deferred = std::mem::take(&mut scratch.deferred);
        for &index in &deferred {
            if scratch.selected.len() == beam_width {
                break;
            }
            try_select_path(
                arena,
                index,
                &paths[index],
                paths,
                paths_per_context,
                scratch,
            );
        }
        scratch.deferred = deferred;
        scratch.selected.sort_unstable();
    }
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

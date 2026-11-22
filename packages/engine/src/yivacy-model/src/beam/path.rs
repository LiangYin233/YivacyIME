//! Shared beam paths, text history, and path pruning.

use super::super::learned::BeamEdge;
use super::super::scoring::{
    resolve_initial_octagram_words, BeamEntry, HistorySnapshot, ScoredPathContext,
};
use super::ranking::ScoredBeamEntry;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use yivacy_types::{ContextScoreSnapshot, LearningToken, SegmentKind};

#[derive(Clone, Debug)]
pub(in super::super) struct PartialPath {
    pub(in super::super) shared: Arc<SharedPathNode>,
    pub(in super::super) score_q16: i32,
    pub(in super::super) octagram_score_q16: i32,
    pub(in super::super) user_score_q16: i32,
    pub(in super::super) edge_count: u16,
    pub(in super::super) correction_edits: u8,
    pub(in super::super) abbreviation_used: bool,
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
            shared: SharedPathNode::root(),
            score_q16: 0,
            octagram_score_q16: 0,
            user_score_q16: 0,
            edge_count: 0,
            correction_edits: 0,
            abbreviation_used: false,
            uses_penalized_embedded_literal: false,
            last_word,
            previous_word,
            last_word_id,
            previous_word_id,
        }
    }

    pub(super) fn extend_edge(
        &self,
        beam_edge: &BeamEdge<'_>,
        shared_reading: &Arc<[String]>,
        scored: ScoredBeamEntry<'_>,
        interned_word: (usize, Arc<str>),
        correction_edit_penalty_q16: i32,
    ) -> Self {
        let edge = &beam_edge.edge;
        let (word_id, word) = interned_word;
        let reading = match scored.entry {
            BeamEntry::Image(_) => Arc::clone(shared_reading),
            BeamEntry::Learned(learned) => {
                if learned.reading.as_slice() == shared_reading.as_ref() {
                    Arc::clone(shared_reading)
                } else {
                    Arc::from(learned.reading.as_slice())
                }
            }
        };
        let token = Some(SharedLearningToken {
            code: Arc::clone(&beam_edge.shared_code),
            reading,
        });
        let annotation = (self.shared.token_count == 0)
            .then(|| scored.entry.annotation().map(Arc::from))
            .flatten();
        let shared = SharedPathNode::extend(&self.shared, Arc::clone(&word), annotation, token);
        let (score_q16, octagram_score_q16, user_score_q16) = scored.scores;
        Self {
            shared,
            score_q16,
            octagram_score_q16,
            user_score_q16,
            edge_count: self.edge_count.saturating_add(1),
            correction_edits: self.correction_edits.saturating_add(edge.correction_edits),
            abbreviation_used: self.abbreviation_used
                || (edge.kind == SegmentKind::Exact
                    && edge.penalty_q16
                        > i32::from(edge.correction_syllables)
                            .saturating_mul(correction_edit_penalty_q16)),
            uses_penalized_embedded_literal: self.uses_penalized_embedded_literal
                || (edge.penalize_embedded_ascii && scored.entry.text().is_ascii()),
            last_word: word,
            previous_word: Arc::clone(&self.last_word),
            last_word_id: word_id,
            previous_word_id: self.last_word_id,
        }
    }
}

impl ScoredPathContext for PartialPath {
    fn score_q16(&self) -> i32 {
        self.score_q16
    }

    fn octagram_score_q16(&self) -> i32 {
        self.octagram_score_q16
    }

    fn user_score_q16(&self) -> i32 {
        self.user_score_q16
    }

    fn edge_count(&self) -> u16 {
        self.edge_count
    }

    fn previous_word(&self) -> &str {
        &self.previous_word
    }

    fn last_word(&self) -> &str {
        &self.last_word
    }

    fn history_snapshot(&self, initial_context: &[LearningToken]) -> &HistorySnapshot {
        self.shared.history_cache.get_or_init(|| {
            let mut history = Vec::with_capacity(
                initial_context
                    .len()
                    .saturating_add(self.shared.token_count),
            );
            history.extend(initial_context.iter().map(|token| token.text.clone()));
            history.extend(self.shared.learning_token_texts());
            HistorySnapshot::new(history)
        })
    }
}

#[derive(Debug)]
pub(in super::super) struct SharedPathNode {
    parent: Option<Arc<SharedPathNode>>,
    word: Arc<str>,
    pub(in super::super) annotation: Option<Arc<str>>,
    token: Option<SharedLearningToken>,
    pub(in super::super) token_count: usize,
    full_text: OnceLock<String>,
    pub(in super::super) history_cache: OnceLock<HistorySnapshot>,
    pub(in super::super) text_hash: u64,
    pub(in super::super) text_len: usize,
}

#[derive(Debug)]
pub(in super::super) struct SharedLearningToken {
    pub(in super::super) code: Arc<str>,
    pub(in super::super) reading: Arc<[String]>,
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

impl SharedPathNode {
    pub(in super::super) fn root() -> Arc<Self> {
        Arc::new(Self {
            parent: None,
            word: Arc::from(""),
            annotation: None,
            token: None,
            token_count: 0,
            full_text: OnceLock::new(),
            history_cache: OnceLock::new(),
            text_hash: 0xcbf29ce484222325,
            text_len: 0,
        })
    }

    pub(in super::super) fn extend(
        parent: &Arc<Self>,
        word: Arc<str>,
        annotation: Option<Arc<str>>,
        token: Option<SharedLearningToken>,
    ) -> Arc<Self> {
        let text_hash = extend_text_hash(parent.text_hash, &word);
        let text_len = parent.text_len.saturating_add(word.len());
        Arc::new(Self {
            parent: Some(Arc::clone(parent)),
            word,
            annotation,
            token_count: parent.token_count + usize::from(token.is_some()),
            token,
            full_text: OnceLock::new(),
            history_cache: OnceLock::new(),
            text_hash,
            text_len,
        })
    }

    pub(in super::super) fn full_text(&self) -> &str {
        self.full_text.get_or_init(|| {
            let mut text = self
                .parent
                .as_ref()
                .map_or_else(String::new, |parent| parent.full_text().to_owned());
            text.push_str(&self.word);
            text
        })
    }

    /// Nodes that carry a learning token, ordered from the root to this node.
    fn token_nodes(&self) -> impl DoubleEndedIterator<Item = &Self> {
        let mut nodes = Vec::with_capacity(self.token_count);
        let mut current = Some(self);
        while let Some(node) = current {
            if node.token.is_some() {
                nodes.push(node);
            }
            current = node.parent.as_deref();
        }
        nodes.into_iter().rev()
    }

    pub(in super::super) fn learning_token_texts(&self) -> Vec<String> {
        self.token_nodes()
            .map(|node| node.word.to_string())
            .collect()
    }

    pub(in super::super) fn learning_tokens(&self) -> Vec<LearningToken> {
        self.token_nodes()
            .filter_map(|node| {
                node.token.as_ref().map(|token| LearningToken {
                    code: token.code.to_string(),
                    text: node.word.to_string(),
                    reading: token.reading.to_vec(),
                })
            })
            .collect()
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

pub(super) fn path_order(left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| left.shared.full_text().cmp(right.shared.full_text()))
        .then_with(|| left.last_word.cmp(&right.last_word))
        .then_with(|| left.previous_word.cmp(&right.previous_word))
}

fn try_select_path(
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
        if prior.shared.text_hash == path.shared.text_hash
            && prior.shared.text_len == path.shared.text_len
            && prior.shared.full_text() == path.shared.full_text()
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
    paths: &mut Vec<PartialPath>,
    beam_width: usize,
    paths_per_context: usize,
    reserve: BeamPathReserve,
    scratch: &mut PruneScratch,
) {
    paths.sort_by(path_order);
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
        if try_select_path(index, path, paths, paths_per_context, scratch) && is_protected {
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
            try_select_path(index, &paths[index], paths, paths_per_context, scratch);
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

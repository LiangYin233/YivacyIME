//! Shared beam paths, text history, and path pruning.

use yivacy_types::CandidateAttribute;

use super::analysis::{is_cancelled, SegmentEdge};
use super::beam::BeamSearchSettings;
use super::beam_scoring::PreparedEntryMetadata;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use yivacy_types::{ContextScoreSnapshot, LearningToken, SegmentKind};

#[derive(Clone, Debug)]
pub(super) struct PartialPath {
    pub(super) shared: Arc<SharedPathNode>,
    pub(super) score_q16: i32,
    pub(super) octagram_score_q16: i32,
    pub(super) user_score_q16: i32,
    pub(super) edge_count: u16,
    pub(super) correction_edits: u8,
    pub(super) abbreviation_used: bool,
    pub(super) last_word: Arc<str>,
    pub(super) previous_word: Arc<str>,
    pub(super) last_word_id: usize,
    pub(super) previous_word_id: usize,
}

impl PartialPath {
    pub(super) fn root(initial_context: &[LearningToken]) -> Self {
        Self {
            shared: SharedPathNode::root(),
            score_q16: 0,
            octagram_score_q16: 0,
            user_score_q16: 0,
            edge_count: 0,
            correction_edits: 0,
            abbreviation_used: false,
            last_word: initial_context
                .last()
                .map_or_else(|| Arc::from(""), |token| Arc::from(token.text.as_str())),
            previous_word: initial_context
                .iter()
                .rev()
                .nth(1)
                .map_or_else(|| Arc::from(""), |token| Arc::from(token.text.as_str())),
            last_word_id: 0,
            previous_word_id: 0,
        }
    }
}

#[derive(Debug)]
pub(super) struct SharedPathNode {
    parent: Option<Arc<SharedPathNode>>,
    word: Arc<str>,
    token: Option<SharedLearningToken>,
    pub(super) token_count: usize,
    full_text: OnceLock<String>,
    pub(super) history_cache: OnceLock<HistorySnapshot>,
    pub(super) text_hash: u64,
    pub(super) text_len: usize,
}

#[derive(Debug)]
pub(super) struct SharedLearningToken {
    pub(super) code: Arc<str>,
    pub(super) reading: Arc<[String]>,
}

#[derive(Debug)]
pub(super) struct HistorySnapshot {
    pub(super) tokens: Arc<[String]>,
    full_hash: u64,
    window_cache: OnceLock<(usize, Option<usize>, u64)>,
}

impl HistorySnapshot {
    pub(super) fn new(tokens: Vec<String>) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tokens.hash(&mut hasher);
        Self {
            tokens: tokens.into(),
            full_hash: hasher.finish(),
            window_cache: OnceLock::new(),
        }
    }

    fn window_and_hash(&self, model: &dyn ContextScoreSnapshot) -> (usize, Option<usize>, u64) {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let compute = || {
            let window = model.context_history_window(&self.tokens);
            let history_hash = if window.is_some() {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                history_suffix(&self.tokens, window).hash(&mut hasher);
                hasher.finish()
            } else {
                self.full_hash
            };
            (scorer_identity, window, history_hash)
        };
        let cached = *self.window_cache.get_or_init(compute);
        if cached.0 == scorer_identity {
            cached
        } else {
            compute()
        }
    }

    pub(super) fn cache_key(
        &self,
        model: &dyn ContextScoreSnapshot,
    ) -> (&[String], u64, Option<usize>) {
        let (_, window, history_hash) = self.window_and_hash(model);
        (history_suffix(&self.tokens, window), history_hash, window)
    }

    pub(super) fn rank_key(&self, model: &dyn ContextScoreSnapshot) -> HistoryRankKey {
        let (scorer_identity, window, hash) = self.window_and_hash(model);
        HistoryRankKey {
            tokens: Arc::clone(&self.tokens),
            window,
            hash,
            scorer_identity,
        }
    }
}

/// Shares the path history across buckets and compares the scored suffix on a hash match.
#[derive(Debug)]
pub(super) struct HistoryRankKey {
    tokens: Arc<[String]>,
    pub(super) window: Option<usize>,
    hash: u64,
    scorer_identity: usize,
}

impl HistoryRankKey {
    fn suffix(&self) -> &[String] {
        history_suffix(&self.tokens, self.window)
    }
}

impl Hash for HistoryRankKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.hash, self.window, self.scorer_identity).hash(state);
    }
}

impl PartialEq for HistoryRankKey {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.window == other.window
            && self.scorer_identity == other.scorer_identity
            && (Arc::ptr_eq(&self.tokens, &other.tokens) || self.suffix() == other.suffix())
    }
}

impl Eq for HistoryRankKey {}

fn history_suffix(tokens: &[String], window: Option<usize>) -> &[String] {
    let start = window.map_or(0, |window| tokens.len().saturating_sub(window));
    &tokens[start..]
}

#[derive(Default)]
pub(super) struct PruneScratch {
    context_counts: HashMap<(usize, usize, u8), PruneContext>,
    text_indices: Vec<(usize, Option<usize>)>,
    selected: Vec<usize>,
}

#[derive(Default)]
struct PruneContext {
    count: usize,
    text_index: Option<usize>,
}

impl SharedPathNode {
    pub(super) fn root() -> Arc<Self> {
        Arc::new(Self {
            parent: None,
            word: Arc::from(""),
            token: None,
            token_count: 0,
            full_text: OnceLock::new(),
            history_cache: OnceLock::new(),
            text_hash: 0xcbf29ce484222325,
            text_len: 0,
        })
    }

    pub(super) fn extend(
        parent: &Arc<Self>,
        word: Arc<str>,
        token: Option<SharedLearningToken>,
    ) -> Arc<Self> {
        let text_hash = extend_text_hash(parent.text_hash, &word);
        let text_len = parent.text_len.saturating_add(word.len());
        Arc::new(Self {
            parent: Some(Arc::clone(parent)),
            word,
            token_count: parent.token_count + usize::from(token.is_some()),
            token,
            full_text: OnceLock::new(),
            history_cache: OnceLock::new(),
            text_hash,
            text_len,
        })
    }

    pub(super) fn full_text(&self) -> &str {
        self.full_text.get_or_init(|| {
            let mut text = self
                .parent
                .as_ref()
                .map_or_else(String::new, |parent| parent.full_text().to_owned());
            text.push_str(&self.word);
            text
        })
    }

    pub(super) fn learning_token_texts(&self) -> Vec<String> {
        let mut nodes = Vec::with_capacity(self.token_count);
        let mut current = Some(self);
        while let Some(node) = current {
            if node.token.is_some() {
                nodes.push(node);
            }
            current = node.parent.as_deref();
        }
        nodes
            .into_iter()
            .rev()
            .map(|node| node.word.to_string())
            .collect()
    }

    pub(super) fn learning_tokens(&self) -> Vec<LearningToken> {
        let mut nodes = Vec::with_capacity(self.token_count);
        let mut current = Some(self);
        while let Some(node) = current {
            if node.token.is_some() {
                nodes.push(node);
            }
            current = node.parent.as_deref();
        }
        nodes
            .into_iter()
            .rev()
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

pub(super) fn expand_beam_entry(
    beams: &mut [Vec<PartialPath>],
    path: &PartialPath,
    edge: &SegmentEdge,
    shared_code: &Arc<str>,
    metadata: &PreparedEntryMetadata,
    search: BeamSearchSettings,
    prune_scratch: &mut PruneScratch,
    cancellation: Option<&AtomicBool>,
    scores: (i32, i32, i32),
) -> Option<bool> {
    if is_cancelled(cancellation) {
        return None;
    }
    let end = edge.end;
    let token = Some(SharedLearningToken {
        code: Arc::clone(shared_code),
        reading: Arc::clone(&metadata.reading),
    });
    let shared = SharedPathNode::extend(&path.shared, Arc::clone(&metadata.word), token);
    let (score_q16, octagram_score_q16, user_score_q16) = scores;
    let target = beams.get_mut(end)?;
    target.push(PartialPath {
        shared,
        score_q16,
        octagram_score_q16,
        user_score_q16,
        edge_count: path.edge_count.saturating_add(1),
        correction_edits: path.correction_edits.saturating_add(edge.correction_edits),
        abbreviation_used: path.abbreviation_used
            || (edge.kind == SegmentKind::Exact
                && edge.penalty_q16
                    > i32::from(edge.correction_syllables)
                        .saturating_mul(metadata.parameters.ranking.correction_edit_penalty_q16)),
        last_word: Arc::clone(&metadata.word),
        previous_word: Arc::clone(&path.last_word),
        last_word_id: metadata.text_id,
        previous_word_id: path.last_word_id,
    });
    let pruned = if target.len()
        >= search
            .beam_width
            .saturating_mul(metadata.parameters.decoder.prune_batch_multiplier)
            .max(metadata.parameters.decoder.prune_batch_minimum)
    {
        prune_paths(
            target,
            search.beam_width,
            search.paths_per_context,
            prune_scratch,
        );
        true
    } else {
        false
    };
    Some(pruned)
}

pub(super) fn octagram_score_q16_with_scale(score: f64, q16_per_score_point: f64) -> i32 {
    let scaled = score * q16_per_score_point;
    if scaled.is_nan() {
        return 0;
    }
    if scaled >= f64::from(i32::MAX) {
        return i32::MAX;
    }
    if scaled <= f64::from(i32::MIN) {
        return i32::MIN;
    }
    scaled.round() as i32
}

pub(super) fn candidate_attributes(
    octagram_score_q16: i32,
    permanent_user_entry: bool,
    abbreviation_used: bool,
) -> Vec<CandidateAttribute> {
    let mut attributes = Vec::with_capacity(3);
    if octagram_score_q16 > 0 {
        attributes.push(CandidateAttribute::Gram);
    }
    if permanent_user_entry {
        attributes.push(CandidateAttribute::User);
    }
    if abbreviation_used {
        attributes.push(CandidateAttribute::Abbreviation);
    }
    attributes
}

fn path_has_permanent_user_entry(
    model: Option<&dyn ContextScoreSnapshot>,
    token_path: &[LearningToken],
) -> bool {
    model.is_some_and(|model| {
        token_path
            .iter()
            .any(|token| model.is_permanent_phrase(&token.code, &token.text))
    })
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
            || path_has_permanent_user_entry(Some(model), token_path)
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

pub(super) fn prune_paths(
    paths: &mut Vec<PartialPath>,
    beam_width: usize,
    paths_per_context: usize,
    scratch: &mut PruneScratch,
) {
    paths.sort_by(path_order);
    let paths_per_context = paths_per_context.max(1);
    scratch.context_counts.clear();
    scratch.text_indices.clear();
    scratch.selected.clear();
    for (index, path) in paths.iter().enumerate() {
        let context = (
            path.previous_word_id,
            path.last_word_id,
            path.correction_edits,
        );
        let group = scratch.context_counts.entry(context).or_default();
        if group.count >= paths_per_context {
            continue;
        }
        let mut previous = group.text_index;
        let mut duplicate = false;
        while let Some(node_index) = previous {
            let (prior_index, prior_previous) = scratch.text_indices[node_index];
            let prior = &paths[prior_index];
            if prior.shared.text_hash == path.shared.text_hash
                && prior.shared.text_len == path.shared.text_len
                && prior.shared.full_text() == path.shared.full_text()
            {
                duplicate = true;
                break;
            }
            previous = prior_previous;
        }
        if duplicate {
            continue;
        }
        scratch.text_indices.push((index, group.text_index));
        group.text_index = Some(scratch.text_indices.len() - 1);
        group.count += 1;
        scratch.selected.push(index);
        if scratch.selected.len() == beam_width {
            break;
        }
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(beam_path);
}

//! Learning events, learned-word ports, override lookup helpers, and context scorers.

use crate::error::{ErrorCode, YivacyError};
use crate::session::CandidateSource;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::sync::Arc;
use yivacy_rules::CandidateOverride;

/// Maximum character length considered a short phrase for auto-promotion.
pub const SHORT_PHRASE_PROMOTION_MAX_CHARS: usize = 4;

const MAX_ENTRY_CODE_BYTES: usize = 256;

/// Checks the canonical syllables attached to a learned phrase or dictionary entry.
#[must_use]
pub fn valid_reading(reading: &[String]) -> bool {
    reading.len() <= 256
        && reading.iter().map(String::len).sum::<usize>() <= 1_024
        && reading.iter().all(|syllable| valid_reading_part(syllable))
}

fn valid_reading_part(syllable: &str) -> bool {
    !syllable.is_empty() && syllable.len() <= 64 && !syllable.chars().any(char::is_whitespace)
}

/// Checks the code that keys a learned phrase or a candidate override.
#[must_use]
pub fn valid_entry_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= MAX_ENTRY_CODE_BYTES
}

/// Returns the canonical reading of a decoded token path, or empty when any
/// token lacks one or the joined reading is malformed.
#[must_use]
pub fn authoritative_reading(tokens: &[&LearningToken]) -> Vec<String> {
    if tokens.is_empty() || tokens.iter().any(|token| token.reading.is_empty()) {
        return Vec::new();
    }
    let reading: Vec<_> = tokens
        .iter()
        .flat_map(|token| token.reading.iter().cloned())
        .collect();
    if valid_reading(&reading) {
        reading
    } else {
        Vec::new()
    }
}

/// Returns the phrase code every learning writer and override key uses.
#[must_use]
pub fn learning_phrase_code(raw_code: &str, reading: &[String]) -> String {
    let canonical_code = reading.concat();
    if valid_entry_code(&canonical_code) {
        canonical_code
    } else {
        raw_code.to_owned()
    }
}

/// How a committed [`LearningEvent`] updates the phrase and context layers.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhraseLearningMode {
    /// Update multi-token component frequencies and context bigrams without writing a whole-phrase entry.
    ContextOnly,
    /// Record or update phrase frequency without promoting to permanent.
    #[default]
    FrequencyOnly,
    /// Record an auto-learned OOV phrase directly in the permanent layer, remaining
    /// probationary (unweighted and excluded from recall/unigrams) until reaching the length-tiered threshold.
    PromoteWhenMature,
}

/// Successful commit payload forwarded to the optional local learning sink.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningEvent {
    pub code: String,
    pub text: String,
    pub source: CandidateSource,
    /// Word-level decode selected for this commit, in composition order.
    pub token_path: Vec<LearningToken>,
    /// Choices made while composing this committed result, in order.
    pub selection_signals: Vec<LearningSelectionSignal>,
    /// How this commit updates the phrase and context layers.
    pub phrase_mode: PhraseLearningMode,
    /// Last committed dictionary word in the same unbroken sentence, used for
    /// cross-commit bigram learning.
    pub previous_word: Option<String>,
}

/// Ranking signal for one candidate accepted during a composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LearningSelectionSignal {
    /// One-based position in the full candidate list at selection time.
    pub rank: u16,
    /// Whether this candidate differed from the result an unassisted commit
    /// would have selected from the same candidate snapshot.
    pub changed_default: bool,
}

/// One dictionary word retained from an internal decoded path.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LearningToken {
    pub code: String,
    pub text: String,
    /// Canonical syllables from the selected dictionary entry. Empty when the
    /// entry only has an inferred reading.
    #[serde(default)]
    pub reading: Vec<String>,
}

/// A phrase learned by the user and its canonical pronunciation when known.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWord {
    pub code: String,
    pub text: String,
    pub reading: Vec<String>,
    /// Weighted user preference for this learned phrase at the current snapshot.
    pub preference_q16: i32,
    /// True when this phrase is retained as a permanent user dictionary entry.
    /// Frequency-only learning must leave this false.
    pub permanent: bool,
}

impl LearnedWord {
    /// Deterministic preference order shared by learned phrase ranking.
    pub fn preference_order(&self, other: &Self) -> Ordering {
        other
            .preference_q16
            .cmp(&self.preference_q16)
            .then_with(|| self.code.cmp(&other.code))
            .then_with(|| self.text.cmp(&other.text))
            .then_with(|| self.reading.cmp(&other.reading))
    }
}

/// Learned phrases that share one complete canonical reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWordGroup {
    pub reading: Vec<String>,
    pub words: Vec<LearnedWord>,
}

/// Read-only syllable trie queried by pinyin-graph matching.
pub trait ReadingTrie: Send + Sync {
    fn is_empty(&self) -> bool;
    fn root(&self) -> usize;
    fn child(&self, node: usize, syllable: &str) -> Option<usize>;
    fn non_pinyin_children(&self, node: usize) -> &[(String, usize)];
    fn group_index(&self, node: usize) -> Option<usize>;
    fn subtree_max_priority(&self, node: usize) -> i32;
}

/// Read-only syllable-trie layer of learned phrases with known readings.
pub trait LearnedWordLayer: Send + Sync {
    fn reading_trie(&self) -> &dyn ReadingTrie;
    fn group(&self, group_index: usize) -> Option<&LearnedWordGroup>;
}

/// Immutable user-context scorer acquired once before a beam search.
pub trait ContextScoreSnapshot: Send + Sync {
    /// Returns a monotonic identity that changes when this snapshot's contents change.
    fn owner_id(&self) -> u64;

    /// Whether this snapshot contains data that can affect ranking or recall.
    ///
    /// Custom scorers default to active so their existing scoring semantics are
    /// preserved. Snapshots backed by empty storage may return `false` to skip
    /// the user-scoring path for a refresh.
    fn has_ranking_data(&self) -> bool {
        true
    }

    /// Whether this snapshot contains learned phrases or context bigrams that can
    /// affect beam scoring or add learned recall edges.
    ///
    /// Snapshots that only carry candidate overrides may return `false` so beam
    /// decoding keeps its zero-user-score fast path while post-merge override
    /// filtering still runs.
    fn has_scoring_data(&self) -> bool {
        self.has_ranking_data()
    }

    /// Bounds `score_context_q16(history, next_word)` to `[min, max]` across every
    /// possible `next_word`, or `None` if unbounded.
    ///
    /// Returning `Some((0, 0))` certifies that `score_context_q16` is identically
    /// zero for `history`, allowing callers to skip per-row context lookups.
    fn context_score_bounds_q16(&self, _history: &[String]) -> Option<(i32, i32)> {
        None
    }

    /// Bounds `phrase_bonus_q16(code, text)` to `[min, max]` across every `text`
    /// with this exact `code`, or `None` if unbounded.
    ///
    /// Returning `Some((0, 0))` certifies that `phrase_bonus_q16` is identically
    /// zero for `code`, allowing callers to skip per-row phrase lookups.
    fn code_phrase_bonus_bounds_q16(&self, _code: &str) -> Option<(i32, i32)> {
        None
    }

    /// Number of trailing history words that determine this history's scores.
    ///
    /// When this and another history both return `Some(n)`, the two histories
    /// with the same last `n` words must produce the same `score_context_q16`
    /// result for every next word. Callers may key scores by this window and
    /// its history suffix; retain the window value in the key. `None` means
    /// scores may depend on the complete history. Custom scorers keep that
    /// conservative behavior unless they explicitly opt into a shorter window.
    fn context_history_window(&self, _history: &[String]) -> Option<usize> {
        None
    }

    /// Upper bound on trailing history words that can affect `score_context_q16`
    /// across every history in this snapshot, or `None` if unbounded.
    fn max_context_history_window(&self) -> Option<usize> {
        None
    }

    /// Returns an unweighted, fixed-point log probability-ratio score.
    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32;

    /// Returns learned continuations with Q16 scores for the longest matching suffix.
    fn predict_context_bigrams(
        &self,
        _left_context: &str,
        _max_candidates: usize,
    ) -> Vec<(String, i32)> {
        Vec::new()
    }

    /// Scores an edge using the words already selected in this composition.
    fn score_context_q16(&self, history: &[String], next_word: &str) -> i32 {
        history
            .last()
            .map_or(0, |previous_word| self.score_q16(previous_word, next_word))
    }

    /// Returns the weighted preference for a complete learned phrase.
    fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
        0
    }

    /// Bounds the combined user score of every candidate whose full code starts
    /// with `code_prefix`, for the supplied history in this snapshot.
    ///
    /// The combined score scales the context score with a saturating multiply
    /// by `weight_percent` followed by division by 100, then saturating-adds
    /// `phrase_bonus_q16`. Return `None` when no bound is available.
    fn prefix_user_score_upper_bound_q16(
        &self,
        _history: &[String],
        _code_prefix: &str,
        _weight_percent: u8,
    ) -> Option<i32> {
        None
    }

    /// Returns the active learned-word layer, if any.
    fn learned_word_layer(&self) -> Option<&dyn LearnedWordLayer> {
        None
    }

    /// Whether a phrase is present in the permanent user dictionary.
    fn is_permanent_phrase(&self, _code: &str, _text: &str) -> bool {
        false
    }

    /// Whether a phrase is present in either user dictionary layer (frequency or permanent).
    fn has_learned_phrase(&self, _code: &str, _text: &str) -> bool {
        false
    }

    /// Returns the user override recorded for one canonical reading and text.
    fn candidate_override(&self, _code: &str, _text: &str) -> Option<CandidateOverride> {
        None
    }
}

fn override_reading<'a>(
    token_path: &[LearningToken],
    buffer: &'a mut [u8; MAX_ENTRY_CODE_BYTES],
) -> Option<&'a str> {
    let mut length = 0;
    for token in token_path {
        if token.reading.is_empty() {
            return None;
        }
        for part in &token.reading {
            if !valid_reading_part(part) {
                return None;
            }
            let end = length + part.len();
            buffer
                .get_mut(length..end)?
                .copy_from_slice(part.as_bytes());
            length = end;
        }
    }
    std::str::from_utf8(&buffer[..length])
        .ok()
        .filter(|code| valid_entry_code(code))
}

/// Queries the learning key of a decoded candidate without allocating a joined reading.
pub fn with_candidate_code<T>(
    raw_code: &str,
    token_path: &[LearningToken],
    query: impl FnOnce(&str) -> T,
) -> T {
    let mut buffer = [0; MAX_ENTRY_CODE_BYTES];
    if let Some(code) = override_reading(token_path, &mut buffer) {
        return query(code);
    }
    if raw_code.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return query(&raw_code.to_ascii_lowercase());
    }
    query(raw_code)
}

/// Returns the phrase code that keys one candidate's override.
///
/// Mirrors the learning writer's key, so a stored override and a freshly
/// derived key agree for the same decoded token path.
#[must_use]
pub fn candidate_override_code(raw_code: &str, token_path: &[LearningToken]) -> String {
    with_candidate_code(raw_code, token_path, str::to_owned)
}

/// Looks a candidate's override up under its canonical reading, then its raw code.
///
/// Returns the stored code together with the override, so a caller can clear
/// exactly the row the lookup found.
#[must_use]
pub fn lookup_candidate_override(
    snapshot: &dyn ContextScoreSnapshot,
    raw_code: &str,
    canonical_text: &str,
    token_path: &[LearningToken],
) -> Option<(String, CandidateOverride)> {
    let mut reading = [0; MAX_ENTRY_CODE_BYTES];
    let canonical = override_reading(token_path, &mut reading);
    if let Some(code) = canonical
        && let Some(entry) = snapshot.candidate_override(code, canonical_text)
    {
        return Some((code.to_owned(), entry));
    }
    if !valid_entry_code(raw_code) {
        return None;
    }
    let mut buffer = [0; MAX_ENTRY_CODE_BYTES];
    let normalized = &mut buffer[..raw_code.len()];
    normalized.copy_from_slice(raw_code.as_bytes());
    normalized.make_ascii_lowercase();
    let code = std::str::from_utf8(normalized).ok()?;
    if canonical == Some(code) {
        return None;
    }
    snapshot
        .candidate_override(code, canonical_text)
        .map(|entry| (code.to_owned(), entry))
}

/// Thread-safe, non-blocking consumer for successful commit events.
pub trait LearningSink: Send + Sync {
    fn record(&self, event: LearningEvent) -> bool;

    /// Builds an immutable snapshot for one candidate refresh. Implementations
    /// should avoid blocking; the beam only calls the returned in-memory scorer.
    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        None
    }

    /// Records or replaces the override stored for one canonical reading and text.
    fn set_candidate_override(
        &self,
        _code: &str,
        _text: &str,
        _candidate_override: CandidateOverride,
    ) -> Result<(), YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Removes the override stored for one canonical reading and text.
    fn clear_candidate_override(&self, _code: &str, _text: &str) -> Result<(), YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Removes the permanent user dictionary entry for one canonical reading and text.
    fn delete_user_entry(&self, _code: &str, _text: &str) -> Result<u64, YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Changes the stored usage count of one canonical reading and text by `delta`.
    ///
    /// `permanent` selects the permanent user dictionary layer; otherwise the
    /// dynamic frequency layer is adjusted.
    fn adjust_candidate_count(
        &self,
        _code: &str,
        _text: &str,
        _permanent: bool,
        _delta: i64,
    ) -> Result<(), YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(learning);
}

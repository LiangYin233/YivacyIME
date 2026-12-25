//! Stable, side-effect-free values shared across the Yivacy IME workspace.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

/// Returns whether a cooperative cancellation token has been signaled.
#[inline]
pub fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

/// Retains at most `limit` smallest items ordered by `compare`, sorted ascending.
pub fn retain_top_sorted<T>(
    items: &mut Vec<T>,
    limit: usize,
    mut compare: impl FnMut(&T, &T) -> Ordering,
) {
    if limit == 0 {
        items.clear();
        return;
    }
    if items.len() > limit {
        items.select_nth_unstable_by(limit, &mut compare);
        items.truncate(limit);
    }
    items.sort_unstable_by(compare);
}

/// Shared read-only byte buffer backed by owned memory or a host-managed mapping.
pub type SharedResourceBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Maximum UTF-16 length of one pre-edit string.
pub const MAX_PREEDIT_UTF16: usize = 256;
/// Maximum UTF-16 length of one committed string.
pub const MAX_COMMIT_UTF16: usize = 1024;
/// Maximum number of Unicode scalar values in a dictionary entry or its annotation.
pub const MAX_ENTRY_CHARS: usize = 32;

/// Checks the text shared by dictionary and user-learning entries.
pub fn is_valid_entry_text(text: &str) -> bool {
    !text.is_empty() && text.chars().nth(MAX_ENTRY_CHARS).is_none()
}

/// Returns the character if `text` is a single non-ASCII candidate character.
#[inline]
#[must_use]
pub fn single_candidate_char(text: &str) -> Option<char> {
    if text.len() > 4 {
        return None;
    }
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if !ch.is_ascii() => Some(ch),
        _ => None,
    }
}

/// Returns whether `text` is a single non-ASCII candidate character.
#[inline]
#[must_use]
pub fn is_single_candidate_char(text: &str) -> bool {
    single_candidate_char(text).is_some()
}

/// Counts linguistic units in `text`, collapsing ASCII alphanumeric runs to one unit.
#[must_use]
pub fn text_unit_len(text: &str) -> usize {
    let mut units = 0usize;
    let mut in_ascii_run = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if !in_ascii_run {
                units += 1;
                in_ascii_run = true;
            }
        } else {
            in_ascii_run = false;
            if !ch.is_ascii_whitespace() {
                units += 1;
            }
        }
    }
    units.max(usize::from(!text.is_empty()))
}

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

const MAX_ENTRY_CODE_BYTES: usize = 256;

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

/// Stable, machine-readable error codes. Values are part of the C ABI contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ErrorCode {
    /// The action, key, or input is malformed.
    InvalidInput = 1001,
    /// The full-Pinyin code buffer exceeded its input limit.
    InputTooLong = 1004,
    /// The candidate ordinal or id does not exist in this snapshot.
    CandidateOutOfRange = 1005,
    /// There is no active composition to commit.
    NoComposition = 2002,
    /// A handle is unknown, belongs to another thread, or was already released.
    InvalidHandle = 3002,
    /// A bounded counter, allocation, or configured limit was exceeded.
    ResourceLimit = 4001,
    /// The pack is truncated, malformed, or fails an integrity check.
    CorruptPack = 4002,
    /// The pack requests a format or required section this version cannot read.
    UnsupportedPack = 4003,
    /// A file could not be read or written.
    Io = 4004,
    /// Input data could not be parsed or validated.
    Parse = 4005,
    /// An unexpected internal failure occurred.
    Internal = 5001,
}

impl ErrorCode {
    /// Returns the stable numeric representation used at ABI boundaries.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// A privacy-safe, stable error value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YivacyError {
    code: ErrorCode,
}

impl YivacyError {
    /// Creates a stable error without including user text or filesystem contents.
    pub const fn new(code: ErrorCode) -> Self {
        Self { code }
    }

    /// Returns the stable machine-readable code.
    pub const fn code(self) -> ErrorCode {
        self.code
    }
}

impl fmt::Display for YivacyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} ({})", self.code, self.code.as_u32())
    }
}

impl std::error::Error for YivacyError {}

/// A host action applied to one session snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Action {
    /// Append one printable key to the current code buffer.
    Key(KeyStroke),
    /// Insert a bounded string into the code buffer as one edit.
    InsertText(String),
    /// Remove one Unicode scalar before the cursor.
    Backspace,
    /// Remove one Unicode scalar at the cursor.
    Delete,
    /// Move the code cursor by signed Unicode-scalar positions.
    MoveCursor { delta: i32 },
    /// Commit the selected candidate, or the first visible candidate.
    Commit,
    /// Commit this literal text and end the current composition.
    CommitText(String),
    /// Clear the active composition.
    Cancel,
    /// Clear the composition and reset the session to its initial state.
    Reset,
}

/// Fixed-point unit corresponding to `1.0` in candidate Q16 scores.
pub const Q16_SCORE_UNIT: i32 = 4_096;

/// Source of one displayed candidate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    /// Candidate is present in the loaded local dictionary.
    Dictionary,
    /// Candidate is the exact raw-code fallback.
    Fallback,
    /// Candidate generated by an input extension provider.
    Generated,
}

/// Engine-owned candidate properties, ordered by their display-label ordering.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateAttribute {
    Abbreviation,
    Gram,
    Onnx,
    User,
    Correction,
    /// Kept at the front of every list that recalls it.
    Pinned,
}

/// A value candidate, valid only in the snapshot that produced it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Candidate {
    /// Snapshot-local identifier. Never reused by a session.
    pub id: u32,
    /// Text inserted on commit.
    pub text: String,
    /// Number of leading raw-input Unicode scalars consumed by this candidate.
    pub consumed_code_len: u16,
    /// Dictionary code or raw input code.
    pub code: String,
    /// Local source classification.
    pub source: CandidateSource,
    /// Quantized diagnostic ranking score; not a probability.
    pub score_q16: i32,
    /// Ordered, unique engine properties used by ranking, selection, and learning.
    pub attributes: Vec<CandidateAttribute>,
    /// Optional free-form display text supplied by an extension.
    pub annotation: Option<String>,
}

impl Candidate {
    /// Returns whether this candidate carries `attribute`.
    #[must_use]
    pub fn has_attribute(&self, attribute: CandidateAttribute) -> bool {
        self.attributes.contains(&attribute)
    }

    /// Returns whether this candidate was produced via spelling correction.
    #[must_use]
    pub fn is_correction(&self) -> bool {
        self.has_attribute(CandidateAttribute::Correction)
    }

    /// Returns whether this candidate matched via a spelling abbreviation.
    #[must_use]
    pub fn is_abbreviation(&self) -> bool {
        self.has_attribute(CandidateAttribute::Abbreviation)
    }
}

/// Decoded data the engine keeps for one displayed candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateMetadata {
    /// Dictionary text before display projection.
    pub canonical_text: String,
    /// Word-level decode selected for this candidate, in composition order.
    pub token_path: Vec<LearningToken>,
}

/// Segment recognition class.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    /// The complete code has an exact dictionary match.
    Exact,
    /// The input ends in an unfinished dictionary code and is used for prefix recall.
    Partial,
}

/// Session state carried by a snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum SnapshotStatus {
    /// No active preedit or candidates.
    Idle = 0,
    /// Input is being composed without a visible candidate page.
    Composing = 1,
    /// A candidate page is available.
    CandidateVisible = 2,
}

/// Successfully committed candidate information.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommitResult {
    /// Text accepted by the host.
    pub text: String,
    /// Source of the committed value.
    pub source: CandidateSource,
    /// Snapshot-local identifier selected for the commit.
    pub candidate_id: u32,
}

/// Maximum character length considered a short phrase for auto-promotion.
pub const SHORT_PHRASE_PROMOTION_MAX_CHARS: usize = 4;

/// How a committed [`LearningEvent`] updates the phrase and context layers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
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

pub use yivacy_rules::CandidateAction;

/// Result of one applied [`CandidateAction`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateActionOutcome {
    /// Canonical reading the engine recomputed for the candidate.
    pub code: String,
    /// Canonical text the engine recomputed for the candidate.
    pub text: String,
    /// User dictionary rows removed by [`CandidateAction::DeleteUserEntry`].
    pub deleted_entries: u64,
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

/// Immutable output of the current session state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    /// Rendered composition: locked candidate text followed by remaining raw code.
    pub preedit: String,
    /// Cursor offset in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Full ordered candidate result set; the window paginates it.
    pub candidates: Vec<Candidate>,
    /// Monotonic identifier of this candidate batch. Every replacement of
    /// `candidates` advances it, so a host-reported page from an older batch is
    /// recognized without comparing candidate identities.
    pub generation: u64,
    /// State-machine state derived from the buffer.
    pub status: SnapshotStatus,
    /// Commit produced by this action, if it committed a candidate.
    pub committed: Option<CommitResult>,
}

/// One physical key event sent to an engine session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyInputEvent {
    pub phase: KeyEventPhase,
    pub stroke: KeyStroke,
}

/// Engine decision produced for one routed key event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyRoutingDecision {
    pub disposition: KeyDisposition,
    pub effect: Option<KeyEffect>,
    pub snapshot: Option<Arc<Snapshot>>,
    pub candidates_current: bool,
    /// True when this decision replaces the published candidate contents.
    pub candidates_changed: bool,
    /// True when the host must route the release of this key: a tap mapping is
    /// waiting for it.
    pub awaits_release: bool,
}

pub use yivacy_rules::{
    CandidateNav, CandidateOverride, CandidateOverrideKind, InputMode, KeyCandidateViewport,
    KeyDisposition, KeyEffect, KeyEventPhase, KeyIdentity, KeyMapping, KeyMappingTrigger,
    KeyModifiers, KeyOutput, KeyPattern, KeyRoutingContext, KeyStroke, key_codes,
};

#[cfg(test)]
mod tests;

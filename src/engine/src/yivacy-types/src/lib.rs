//! Stable, side-effect-free values shared across the Yivacy IME workspace.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Candidate category quotas selected by the user's presentation preference.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidatePreference {
    /// Keep sentence, word, and character choices in a balanced mix.
    #[default]
    Balanced,
    /// Reserve more of the 64 visible choices for complete sentences.
    SentenceFirst,
    /// Reserve more choices for leading words and characters.
    WordCharacterFirst,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateQuotas {
    pub sentences: usize,
    pub words: usize,
    pub characters: usize,
}

impl CandidatePreference {
    /// Returns fixed category caps whose total is the 64-candidate snapshot limit.
    pub const fn quotas(self) -> CandidateQuotas {
        match self {
            Self::Balanced => CandidateQuotas {
                sentences: 3,
                words: 32,
                characters: 29,
            },
            Self::SentenceFirst => CandidateQuotas {
                sentences: 5,
                words: 24,
                characters: 35,
            },
            Self::WordCharacterFirst => CandidateQuotas {
                sentences: 1,
                words: 32,
                characters: 31,
            },
        }
    }
}
use std::fmt;
use std::sync::Arc;

/// Stable, machine-readable error codes. Values are part of the C ABI contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ErrorCode {
    /// No error.
    Ok = 0,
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
    /// A caller-provided output buffer is too small.
    BufferTooSmall = 3003,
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

    /// Returns the coarse error category recorded in diagnostics.
    pub const fn class(self) -> ErrorClass {
        match self {
            Self::Ok => ErrorClass::None,
            Self::InvalidInput | Self::InputTooLong | Self::CandidateOutOfRange => {
                ErrorClass::Input
            }
            Self::NoComposition => ErrorClass::State,
            Self::InvalidHandle | Self::BufferTooSmall => ErrorClass::Platform,
            Self::ResourceLimit | Self::Io => ErrorClass::Resource,
            Self::CorruptPack | Self::UnsupportedPack | Self::Parse => ErrorClass::Data,
            Self::Internal => ErrorClass::Internal,
        }
    }
}

/// Coarse classification for internal diagnostics; never contains user input.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// Successful operation.
    None,
    /// Invalid or unsupported user action.
    Input,
    /// Invalid dictionary or pack data.
    Data,
    /// Platform or ABI boundary failure.
    Platform,
    /// Resource exhaustion or filesystem failure.
    Resource,
    /// Invalid or unavailable session state.
    State,
    /// Unexpected implementation failure.
    Internal,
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

/// Keyboard modifier bits carried from a platform event.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Modifiers(pub u16);

impl Modifiers {
    /// Shift modifier bit.
    pub const SHIFT: u16 = 1 << 0;
    /// Control modifier bit.
    pub const CONTROL: u16 = 1 << 1;
    /// Alt modifier bit.
    pub const ALT: u16 = 1 << 2;
    /// Windows/Command modifier bit.
    pub const SUPER: u16 = 1 << 3;

    /// Returns true when this event carries any modifier that should be passed to the host.
    pub const fn has_host_shortcut(self) -> bool {
        self.0 & (Self::CONTROL | Self::ALT | Self::SUPER) != 0
    }
}

/// One normalized platform key event.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyStroke {
    /// Native virtual-key code when available.
    #[serde(default)]
    pub virtual_key: u16,
    /// Unicode scalar associated with this key, if it is printable text.
    #[serde(default)]
    pub unicode: Option<char>,
    /// Platform modifier flags.
    #[serde(default)]
    pub modifiers: Modifiers,
}

impl KeyStroke {
    /// Creates a text-only key stroke for tests, scripts, and portable hosts.
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            unicode: Some(unicode),
            modifiers: Modifiers(0),
        }
    }
}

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

/// Source of one displayed candidate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    /// Candidate is present in the loaded local dictionary.
    Dictionary,
    /// Candidate is the exact raw-code fallback.
    Fallback,
}

/// Role of a candidate in the cascading sentence, word, and character list.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    /// Multi-character candidate in the full-input sentence group.
    Sentence,
    /// Multi-character dictionary word covering part or all of the remaining input, including
    /// exact full-code matches.
    Word,
    /// Single-character candidate; it may cover all or part of the remaining input.
    Character,
}

/// A value candidate, valid only in the snapshot that produced it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Candidate {
    /// Snapshot-local identifier. Never reused by a session.
    pub id: u32,
    /// Text inserted on commit.
    pub text: String,
    /// Candidate role in the cascading list.
    pub kind: CandidateKind,
    /// Number of leading raw-input Unicode scalars consumed by this candidate.
    pub consumed_code_len: u16,
    /// Dictionary code or raw input code.
    pub code: String,
    /// Local source classification.
    pub source: CandidateSource,
    /// Quantized diagnostic ranking score; not a probability.
    pub score_q16: i32,
    /// Optional local-only diagnostic annotation.
    pub annotation: Option<String>,
}

/// Exact, unparsed segment range in Unicode-scalar offsets.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Segment {
    /// Inclusive start position in the code buffer.
    pub start: u16,
    /// Exclusive end position in the code buffer.
    pub end: u16,
    /// Code slice represented by this segment.
    pub code: String,
    /// Whether this segment was found in the dictionary or retained as raw input.
    pub kind: SegmentKind,
}

/// Segment recognition class.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    /// The complete code has an exact dictionary match.
    Exact,
    /// No exact dictionary code exists; input remains available as a literal fallback.
    Raw,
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
    /// True when this is the final result of a composition that included a
    /// partial segment selection.
    pub permanent: bool,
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
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningToken {
    pub code: String,
    pub text: String,
    /// Canonical syllables from the selected dictionary entry. Empty when the
    /// entry only has an inferred reading.
    pub reading: Vec<String>,
}

/// A phrase learned by the user and its canonical pronunciation when known.
/// Legacy rows may have an empty reading for dictionary-based resolution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWord {
    pub code: String,
    pub text: String,
    pub reading: Vec<String>,
    /// Decayed preference for this learned phrase at the current snapshot.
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

/// Learned phrases with a known reading, grouped so a decoder can select only
/// readings reachable from the current pinyin graph.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LearnedWordIndex {
    groups: Vec<LearnedWordGroup>,
    unresolved_legacy: Vec<LearnedWord>,
    permanent_phrases: BTreeMap<String, BTreeSet<String>>,
}

/// Learned phrases that share one complete canonical reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWordGroup {
    pub reading: Vec<String>,
    pub words: Vec<LearnedWord>,
}

impl LearnedWordIndex {
    /// Groups rows by their complete reading and sorts each group using the
    /// same deterministic preference order used by learned phrase ranking.
    ///
    /// Rows with a blank code or text are dropped: they can never surface as
    /// candidates, so keeping them would only pad the decoder's search budget.
    pub fn new(words: Vec<LearnedWord>) -> Self {
        let mut grouped = BTreeMap::<Vec<String>, Vec<LearnedWord>>::new();
        let mut unresolved_legacy = Vec::new();
        let mut permanent_phrases = BTreeMap::<String, BTreeSet<String>>::new();
        for word in words {
            if word.code.is_empty() || word.text.is_empty() {
                continue;
            }
            if word.permanent {
                permanent_phrases
                    .entry(word.code.clone())
                    .or_default()
                    .insert(word.text.clone());
            }
            if word.reading.is_empty() {
                unresolved_legacy.push(word);
            } else {
                grouped.entry(word.reading.clone()).or_default().push(word);
            }
        }
        let groups = grouped
            .into_iter()
            .map(|(reading, mut words)| {
                words.sort_by(LearnedWord::preference_order);
                LearnedWordGroup { reading, words }
            })
            .collect();
        unresolved_legacy.sort_by(LearnedWord::preference_order);
        Self {
            groups,
            unresolved_legacy,
            permanent_phrases,
        }
    }

    /// All known-reading groups, in stable reading order.
    pub fn groups(&self) -> &[LearnedWordGroup] {
        &self.groups
    }

    /// Groups whose first syllable equals the supplied syllable.
    ///
    /// Groups are ordered by reading, so equal first syllables stay contiguous.
    pub fn groups_for_first_syllable(
        &self,
        first_syllable: &str,
    ) -> impl Iterator<Item = &LearnedWordGroup> {
        let start = self.groups.partition_point(|group| {
            group
                .reading
                .first()
                .is_some_and(|first| first.as_str() < first_syllable)
        });
        let end = self.groups.partition_point(|group| {
            group
                .reading
                .first()
                .is_some_and(|first| first.as_str() <= first_syllable)
        });
        self.groups[start..end].iter()
    }

    /// Rows from legacy storage that require dictionary-based reading lookup.
    pub fn unresolved_legacy(&self) -> &[LearnedWord] {
        &self.unresolved_legacy
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty() && self.unresolved_legacy.is_empty()
    }

    pub fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.permanent_phrases
            .get(code)
            .is_some_and(|texts| texts.contains(text))
    }
}

impl LearningEvent {
    /// Creates an event after the host accepts an explicit commit.
    pub fn from_commit(code: impl Into<String>, commit: &CommitResult) -> Self {
        Self {
            code: code.into(),
            text: commit.text.clone(),
            source: commit.source,
            token_path: Vec::new(),
            selection_signals: Vec::new(),
            permanent: false,
        }
    }

    /// Creates a commit event with the selected word-level decode path.
    pub fn from_commit_with_tokens(
        code: impl Into<String>,
        commit: &CommitResult,
        token_path: Vec<LearningToken>,
    ) -> Self {
        let mut event = Self::from_commit(code, commit);
        event.token_path = token_path;
        event
    }
}

/// Immutable user-context scorer acquired once before a beam search.
pub trait ContextScoreSnapshot: Send + Sync {
    /// Whether this snapshot contains data that can affect ranking or recall.
    ///
    /// Custom scorers default to active so their existing scoring semantics are
    /// preserved. Snapshots backed by empty storage may return `false` to skip
    /// the user-scoring path for a refresh.
    fn has_ranking_data(&self) -> bool {
        true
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

    /// Returns an unweighted, fixed-point log probability-ratio score.
    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32;

    /// Scores an edge using the words already selected in this composition.
    fn score_context_q16(&self, history: &[String], next_word: &str) -> i32 {
        history
            .last()
            .map_or(0, |previous_word| self.score_q16(previous_word, next_word))
    }

    /// Returns the decayed user preference for a word used as one decode edge.
    fn word_preference_q16(&self, _word: &str) -> i32 {
        0
    }

    /// Returns the decayed preference for a complete learned phrase.
    fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
        0
    }

    /// Learned phrases included in this immutable refresh snapshot.
    fn learned_word_index(&self) -> &LearnedWordIndex {
        static EMPTY: OnceLock<LearnedWordIndex> = OnceLock::new();
        EMPTY.get_or_init(LearnedWordIndex::default)
    }

    /// Whether a phrase is present in the permanent user dictionary.
    fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.learned_word_index().is_permanent_phrase(code, text)
    }
}

/// Thread-safe, non-blocking consumer for successful commit events.
pub trait LearningSink: Send + Sync {
    fn record(&self, event: LearningEvent) -> bool;

    /// Returns a non-blocking, deterministic ranking bonus for one candidate.
    /// Implementations should return zero when the overlay is unavailable.
    fn rank_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
        0
    }

    /// Builds an immutable snapshot for one candidate refresh. Implementations
    /// should avoid blocking; the beam only calls the returned in-memory scorer.
    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        None
    }
}

/// Immutable output of the current session state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    /// Rendered composition: locked candidate text followed by remaining raw code.
    pub preedit: String,
    /// Cursor offset in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Available segment ranges into `preedit` for its remaining raw-code suffix.
    /// Deferred edit snapshots may omit them until candidate refresh completes.
    pub segments: Vec<Segment>,
    /// Full ordered candidate result set; the window paginates it.
    pub candidates: Vec<Candidate>,
    /// State-machine state derived from the buffer.
    pub status: SnapshotStatus,
    /// Commit produced by this action, if it committed a candidate.
    pub committed: Option<CommitResult>,
}

/// Snapshot plus the optional commit event emitted by this action.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HandleResult {
    /// New immutable session snapshot.
    pub snapshot: Snapshot,
    /// Present only for a successful commit action.
    pub committed: Option<CommitResult>,
}

#[cfg(test)]
mod tests;

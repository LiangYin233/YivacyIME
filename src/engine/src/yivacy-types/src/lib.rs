//! Stable, side-effect-free values shared across the Yivacy IME workspace.

use serde::{Deserialize, Serialize};

/// Candidate category quotas selected by the user's presentation preference.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidatePreference {
    /// Keep sentence, word, and character choices in a balanced mix.
    Balanced,
    /// Reserve more of the 64 visible choices for complete sentences.
    SentenceFirst,
    /// Reserve more choices for leading words and characters.
    WordCharacterFirst,
}

impl Default for CandidatePreference {
    fn default() -> Self {
        Self::Balanced
    }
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

/// Current version of the public C ABI.
pub const ABI_VERSION: u32 = 2;

/// Stable, machine-readable error codes. Values are part of the C ABI contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ErrorCode {
    /// No error.
    Ok = 0,
    /// The action, key, or input is malformed.
    InvalidInput = 1001,
    /// The requested profile has an invalid definition.
    InvalidProfile = 1002,
    /// The profile or input feature is not supported.
    UnsupportedProfile = 1003,
    /// The code buffer exceeded the profile limit.
    InputTooLong = 1004,
    /// The candidate ordinal or id does not exist in this snapshot.
    CandidateOutOfRange = 1005,
    /// There is no active composition to commit.
    NoComposition = 2002,
    /// The caller and library use different ABI versions.
    AbiMismatch = 3001,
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
            Self::InvalidInput
            | Self::InvalidProfile
            | Self::UnsupportedProfile
            | Self::InputTooLong
            | Self::CandidateOutOfRange => ErrorClass::Input,
            Self::NoComposition => ErrorClass::State,
            Self::AbiMismatch | Self::InvalidHandle | Self::BufferTooSmall => ErrorClass::Platform,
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
    /// Invalid dictionary, profile, or pack data.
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
    /// Monotonic platform timestamp in milliseconds.
    #[serde(default)]
    pub timestamp_ms: u64,
}

impl KeyStroke {
    /// Creates a text-only key stroke for tests, scripts, and portable hosts.
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            unicode: Some(unicode),
            modifiers: Modifiers(0),
            timestamp_ms: 0,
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
    pub profile_id: String,
    pub code: String,
    pub text: String,
    pub source: CandidateSource,
    pub timestamp_bucket: i64,
    /// Word-level decode selected for this commit, in composition order.
    pub token_path: Vec<LearningToken>,
}

/// One dictionary word retained from an internal decoded path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningToken {
    pub code: String,
    pub text: String,
}

impl LearningEvent {
    /// Creates an event after the host accepts an explicit commit.
    pub fn from_commit(
        profile_id: impl Into<String>,
        code: impl Into<String>,
        commit: &CommitResult,
        timestamp_bucket: i64,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            code: code.into(),
            text: commit.text.clone(),
            source: commit.source,
            timestamp_bucket,
            token_path: Vec::new(),
        }
    }

    /// Creates a commit event with the selected word-level decode path.
    pub fn from_commit_with_tokens(
        profile_id: impl Into<String>,
        code: impl Into<String>,
        commit: &CommitResult,
        timestamp_bucket: i64,
        token_path: Vec<LearningToken>,
    ) -> Self {
        let mut event = Self::from_commit(profile_id, code, commit, timestamp_bucket);
        event.token_path = token_path;
        event
    }
}

/// Immutable user-context scorer acquired once before a beam search.
pub trait ContextScoreSnapshot: Send + Sync {
    /// Returns an unweighted, fixed-point log probability-ratio score.
    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32;
}

/// Thread-safe, non-blocking consumer for successful commit events.
pub trait LearningSink: Send + Sync {
    fn record(&self, event: LearningEvent) -> bool;

    /// Returns a non-blocking, deterministic ranking bonus for one candidate.
    /// Implementations should return zero when the overlay is unavailable.
    fn rank_bonus_q16(
        &self,
        _profile_id: &str,
        _code: &str,
        _text: &str,
        _timestamp_bucket: i64,
    ) -> i32 {
        0
    }

    /// Builds an immutable snapshot for one candidate refresh. Implementations
    /// should avoid blocking; the beam only calls the returned in-memory scorer.
    fn context_score_snapshot(
        &self,
        _profile_id: &str,
        _timestamp_bucket: i64,
    ) -> Option<Arc<dyn ContextScoreSnapshot>> {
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

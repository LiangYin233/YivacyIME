//! Engine-internal runtime data plane and dependency-inversion ports.
//!
//! This crate builds on [`yivacy_rules`] to define session state values,
//! learning events, scorer/sink traits, and privacy-safe [`YivacyError`]
//! diagnostics. Host bridges (such as TSF) must depend on `yivacy-rules`
//! through IPC instead of linking this crate.

mod error;
mod learning;
mod session;

pub use error::{
    DictImageError, ErrorCode, ErrorDetail, IoErrorKind, OctagramError, RerankerError,
    ResourceKind, UserStoreError, YivacyError,
};
pub use learning::{
    ContextScoreSnapshot, LearnedWord, LearnedWordGroup, LearnedWordLayer, LearningEvent,
    LearningSelectionSignal, LearningSink, LearningToken, PhraseLearningMode, ReadingTrie,
    SHORT_PHRASE_PROMOTION_MAX_CHARS, authoritative_reading, candidate_override_code,
    learning_phrase_code, lookup_candidate_override, valid_entry_code, valid_reading,
    with_candidate_code,
};
pub use session::{
    Action, Candidate, CandidateActionOutcome, CandidateAttribute, CandidateMetadata,
    CandidateSource, CommitResult, KeyInputEvent, KeyRoutingDecision, MAX_COMMIT_UTF16,
    MAX_ENTRY_CHARS, MAX_PREEDIT_UTF16, Q16_SCORE_UNIT, SegmentKind, SharedResourceBytes, Snapshot,
    SnapshotStatus, is_cancelled, is_single_candidate_char, is_valid_entry_text, retain_top_sorted,
    single_candidate_char, text_unit_len,
};
pub use yivacy_rules::{
    CandidateAction, CandidateNav, CandidateOverride, CandidateOverrideKind, InputMode,
    KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyIdentity, KeyMapping,
    KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern, KeyRoutingContext, KeyStroke,
    key_codes,
};

#[cfg(test)]
pub(crate) mod tests;

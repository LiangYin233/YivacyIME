//! Portable Yivacy engine facade.
//!
//! The runtime owns immutable dictionary-backed engine state and creates one
//! mutable [`Session`] per input context. This facade exposes portable runtime
//! primitives. Data storage, protocol handling, and process lifecycle belong
//! to the host.

/// Semantic version of the engine release group.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use yivacy_dict::{load_image_file, DictionaryEntry, DictionaryEntryView, MemoryDictionary};
pub use yivacy_model::{validate_octagram_file, OctagramModel};
mod candidates;
mod engine;
mod extensions;
mod input;
mod key_routing;
mod num_mode;
mod session;

pub use candidates::{CandidateQuery, CandidateQueryResult};
pub use engine::{CandidateStageTimings, Engine, EngineParameters, ExtensionConfig};
pub use extensions::{
    EmojiTable, EmojiValue, ExtensionResources, LocalDateTime, ModeCandidate, ModeProvider,
    ModeRegistry, OpenCcProfile, TeardownPolicy, TimeModeProvider,
};
pub use key_routing::{
    KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
    KeyRoutingContext, KeyRoutingDecision,
};
pub use num_mode::NumModeProvider;
pub use session::{EditResult, KeyRouteContinuation, KeyRouteOutcome, Session};
pub use yivacy_types::{
    Action, Candidate, CandidateAttribute, CandidateNav as ConfigCandidateNav, CandidateSource,
    CommitResult, ContextScoreSnapshot, ErrorCode, HandleResult, InputMode as ConfigInputMode,
    KeyMapping as ConfigKeyMapping, KeyMappingTrigger as ConfigKeyMappingTrigger,
    KeyModifiers as ConfigKeyModifiers, KeyOutput as ConfigKeyOutput,
    KeyPattern as ConfigKeyPattern, KeyStroke, LearningEvent, LearningSelectionSignal,
    LearningSink, LearningToken, Segment, Snapshot, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16,
    MAX_PREEDIT_UTF16,
};
pub use yivacy_user::{LearningStore, MergeCounts, UserDataMergeReport, UserOverlay};
pub use yivacy_user::{UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage};

#[cfg(test)]
pub(crate) mod tests {
    include!("tests.rs");
    yivacy_tests!(lib);
}

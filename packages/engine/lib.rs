//! Portable Yivacy engine facade.
//!
//! The runtime owns immutable dictionary-backed engine state and creates one
//! mutable [`Session`] per input context. This facade exposes portable runtime
//! primitives. Data storage, protocol handling, and process lifecycle belong
//! to the host.

/// Semantic version of the engine release group.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use yivacy_dict::{built_in_entries, DictionaryEntry, DictionaryEntryView, MemoryDictionary};
pub use yivacy_model::{validate_octagram_file, OctagramModel};
pub use yivacy_pack::load_file as load_dictionary_pack;
pub use yivacy_runtime::{CandidateStageTimings, Engine, EngineConfig, Session};
pub use yivacy_types::{
    Action, Candidate, CandidateNav as ConfigCandidateNav, CandidateSource, CommitResult,
    ContextScoreSnapshot, ErrorCode, HandleResult, InputMode as ConfigInputMode,
    KeyMapping as ConfigKeyMapping, KeyMappingTrigger as ConfigKeyMappingTrigger,
    KeyModifiers as ConfigKeyModifiers, KeyOutput as ConfigKeyOutput,
    KeyPattern as ConfigKeyPattern, KeyStroke, LearnedWord, LearnedWordGroup, LearnedWordIndex,
    LearningEvent, LearningSelectionSignal, LearningSink, LearningToken, Modifiers, Segment,
    SegmentKind, Snapshot, SnapshotStatus, YivacyError,
};
pub use yivacy_user::{LearningSinkAdapter, LearningStore, UserOverlay};
pub use yivacy_user::{
    UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow,
};

mod key_routing;
pub use key_routing::{
    input_invalidates_refresh, EngineSession, KeyCandidateViewport, KeyDisposition, KeyEffect,
    KeyEventPhase, KeyInputEvent, KeyRoutingContext, KeyRoutingDecision, PhysicalKeyStroke,
};

#[cfg(test)]
mod tests;

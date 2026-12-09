//! Portable Yivacy engine orchestration facade.
//!
//! The runtime owns immutable dictionary-backed engine state and creates one
//! mutable [`Session`] per input context. This facade orchestrates input
//! buffers, key routing, candidate decoding, and extension composition. Data
//! storage, protocol handling, and process lifecycle belong to the host.

/// Semantic version of the engine release group.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use yivacy_dict::{DictionaryEntry, MemoryDictionary};
pub use yivacy_extensions::{
    ExtensionResources, LocalDateTime, ModeRegistry, OpenCcProfile, PresentationEntry,
    PresentationKind, PresentationTable, TeardownPolicy,
};
pub use yivacy_lm::{validate_octagram_bytes, CharPrediction, NeuralReranker, OctagramModel};

mod candidates;
mod engine;
mod session;

pub use candidates::{CandidateQuery, CandidateQueryResult};
pub use engine::{
    default_engine_parameters, CandidateStageTimings, Engine, EngineOpenError, EngineOpenOptions,
    EngineOpenStage, EngineParameters, ExtensionConfig, NeuralRerankerInputs, SharedResourceBytes,
};
pub use session::{EditResult, Session};
pub use yivacy_types::{
    Action, Candidate, CandidateAction, CandidateActionOutcome, CandidateAttribute,
    CandidateNav as ConfigCandidateNav, CandidateOverride, CandidateOverrideKind, CandidateSource,
    CommitResult, ContextScoreSnapshot, ErrorCode, InputMode as ConfigInputMode,
    KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
    KeyMapping as ConfigKeyMapping, KeyMappingTrigger as ConfigKeyMappingTrigger,
    KeyModifiers as ConfigKeyModifiers, KeyOutput as ConfigKeyOutput,
    KeyPattern as ConfigKeyPattern, KeyRoutingContext, KeyRoutingDecision, KeyStroke,
    LearningEvent, LearningSelectionSignal, LearningSink, LearningToken, PhraseLearningMode,
    Snapshot, SnapshotStatus, YivacyError,
};

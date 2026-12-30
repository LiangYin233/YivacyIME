//! Portable Yivacy engine orchestration facade.
//!
//! The runtime owns immutable dictionary-backed engine state and creates one
//! mutable [`Session`] per input context. This facade orchestrates input
//! buffers, key routing, candidate decoding, and extension composition. Data
//! storage, protocol handling, and process lifecycle belong to the host.

/// Unified release version of Yivacy IME (overridden at build time via `YIVACY_BUILD_VERSION`).
pub const VERSION: &str = match option_env!("YIVACY_BUILD_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

pub use yivacy_dict::{DictionaryEntry, MemoryDictionary};
pub use yivacy_extensions::{
    ExtensionResources, LocalDateTime, OpenCcProfile, TeardownPolicy, convert_opencc,
};
pub use yivacy_lm::{NeuralReranker, OctagramModel, validate_octagram_bytes};

pub use yivacy_model::NextPrediction;

mod candidates;
mod engine;
mod session;

pub use candidates::{CandidateQuery, CandidateQueryResult};
pub use engine::{
    CandidateStageTimings, Engine, EngineOpenError, EngineOpenOptions, EngineOpenStage,
    EngineParameters, ExtensionConfig, LearningParameters, NeuralRerankerInputs,
    OctagramParameters, PinyinParameters, RerankerParameters, SharedResourceBytes,
    default_engine_parameters,
};
pub use session::{EditResult, LeftContext, LogicalKey, Session, SessionCapabilities};
pub use yivacy_types::{
    Action, Candidate, CandidateAction, CandidateActionOutcome, CandidateAttribute,
    CandidateNav as ConfigCandidateNav, CandidateOverrideKind, CandidateSource, CommitResult,
    ContextScoreSnapshot, DictImageError, ErrorCode, ErrorDetail, InputMode as ConfigInputMode,
    IoErrorKind, KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
    KeyMapping as ConfigKeyMapping, KeyMappingTrigger as ConfigKeyMappingTrigger,
    KeyModifiers as ConfigKeyModifiers, KeyOutput as ConfigKeyOutput,
    KeyPattern as ConfigKeyPattern, KeyRoutingContext, KeyRoutingDecision, KeyStroke,
    LearningEvent, LearningSink, LearningToken, OctagramError, PhraseLearningMode, RerankerError,
    ResourceKind, Snapshot, SnapshotStatus, UserStoreError, YivacyError, is_valid_entry_text,
    valid_entry_code, valid_reading,
};

#[cfg(feature = "evaluation-diagnostics")]
pub use yivacy_lm::diagnostics;

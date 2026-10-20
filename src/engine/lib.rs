//! Portable Yivacy engine facade.
//!
//! The runtime owns immutable dictionary-backed engine state and creates one
//! mutable [`Session`] per input context. This facade also exposes the portable
//! data, dictionary, pack, and learning primitives used by hosts. Protocol
//! handling and process lifecycle belong to the host.

pub use yivacy_data::{
    default_runtime_config, CandidateNav as ConfigCandidateNav, DataRoot,
    InputMode as ConfigInputMode, KeyMapping as ConfigKeyMapping,
    KeyMappingTrigger as ConfigKeyMappingTrigger, KeyModifiers as ConfigKeyModifiers,
    KeyOutput as ConfigKeyOutput, KeyPattern as ConfigKeyPattern, RuntimeConfig,
    RUNTIME_CONFIG_VERSION,
};
pub use yivacy_dict::{built_in_entries, DictionaryEntry, MemoryDictionary};
pub use yivacy_model::{validate_octagram_file, OctagramModel};
pub use yivacy_pack::load_file as load_dictionary_pack;
pub use yivacy_runtime::{CandidateStageTimings, Engine, Session};
pub use yivacy_types::{
    Action, Candidate, CandidateKind, CandidatePreference, CandidateQuotas, CandidateSource,
    CommitResult, ContextScoreSnapshot, ErrorCode, HandleResult, KeyStroke, LearnedWord,
    LearnedWordGroup, LearnedWordIndex, LearningEvent, LearningSelectionSignal, LearningSink,
    LearningToken, Modifiers, Segment, SegmentKind, Snapshot, SnapshotStatus, YivacyError,
};
pub use yivacy_user::{LearningSinkAdapter, LearningStore};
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

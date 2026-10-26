//! Immutable engine resources, configuration, and session creation.

use super::input::InputBuffer;
use super::session::Session;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use yivacy_dict::{built_in_entries, MemoryDictionary};
pub use yivacy_rules::EngineParameters;
use yivacy_rules::ENGINE_RULES;
use yivacy_types::{ErrorCode, LearningSink, Snapshot, SnapshotStatus, YivacyError};

/// Per-refresh phase timings, populated only with the `benchmark-timings` feature.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CandidateStageTimings {
    #[cfg(feature = "benchmark-timings")]
    pub analysis_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub segments_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub exact_candidates_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub direct_texts_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub decode_beam_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub abbreviation_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_recall_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_unit_candidates_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub classification_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub decoded_merge_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub learning_paths_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub final_merge_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub cleanup_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub snapshot_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub learning_bucket_scans: u64,
    #[cfg(feature = "benchmark-timings")]
    pub learning_rows_scanned: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_rows_scored: u64,
    #[cfg(feature = "benchmark-timings")]
    pub abbreviation_rows_scored: u64,
    #[cfg(feature = "benchmark-timings")]
    pub beam: yivacy_model::BeamStageTimings,
}

/// Algorithm settings supplied by the host when it creates an engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineConfig {
    pub max_correction_edits: u8,
    pub user_context_weight_percent: u8,
    pub boundary_penalty_units: u8,
}

impl EngineConfig {
    /// Validates settings against the limits used by the engine algorithms.
    pub fn validate(&self) -> Result<(), YivacyError> {
        if self.max_correction_edits > ENGINE_RULES.pinyin.max_correction_edits
            || self.user_context_weight_percent
                > ENGINE_RULES.decoder.max_user_context_weight_percent
            || self.boundary_penalty_units > ENGINE_RULES.decoder.max_segment_boundary_penalty_units
        {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        Ok(())
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_correction_edits: ENGINE_RULES.pinyin.default_correction_edits,
            user_context_weight_percent: ENGINE_RULES.decoder.default_user_context_weight_percent,
            boundary_penalty_units: ENGINE_RULES.decoder.default_segment_boundary_penalty_units,
        }
    }
}

/// Process-shared immutable dictionary and full-Pinyin engine settings.
#[derive(Clone)]
pub struct Engine {
    dictionary: Arc<MemoryDictionary>,
    octagram_model: Option<Arc<yivacy_model::OctagramModel>>,
    learning_sink: Option<Arc<dyn LearningSink>>,
    max_correction_edits: u8,
    user_context_weight_percent: u8,
    boundary_penalty_units: u8,
}

impl Engine {
    /// Creates the self-contained M0 engine used by tests and first-run harnesses.
    pub fn new() -> Self {
        Self::with_dictionary(built_in_entries())
    }

    /// Creates an engine backed by the supplied immutable dictionary snapshot.
    pub fn with_dictionary(dictionary: MemoryDictionary) -> Self {
        Self {
            dictionary: Arc::new(dictionary),
            octagram_model: None,
            learning_sink: None,
            max_correction_edits: ENGINE_RULES.pinyin.default_correction_edits,
            user_context_weight_percent: ENGINE_RULES.decoder.default_user_context_weight_percent,
            boundary_penalty_units: ENGINE_RULES.decoder.default_segment_boundary_penalty_units,
        }
    }

    /// Creates an engine from the host-resolved dictionary and algorithm settings.
    pub fn from_config(
        dictionary: MemoryDictionary,
        config: EngineConfig,
    ) -> Result<Self, YivacyError> {
        let mut parameters = EngineParameters::default();
        parameters.pinyin.max_correction_edits = config.max_correction_edits;
        parameters.ranking.user_context_weight_percent = config.user_context_weight_percent;
        parameters.ranking.boundary_penalty_units = config.boundary_penalty_units;
        Self::from_parameters(dictionary, parameters)
    }

    pub fn from_parameters(
        dictionary: MemoryDictionary,
        parameters: EngineParameters,
    ) -> Result<Self, YivacyError> {
        parameters
            .validate()
            .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
        let max_correction_edits = parameters.pinyin.max_correction_edits;
        let user_context_weight_percent = parameters.ranking.user_context_weight_percent;
        let boundary_penalty_units = parameters.ranking.boundary_penalty_units;
        Ok(Self {
            dictionary: Arc::new(dictionary.with_parameters(Arc::new(parameters))),
            octagram_model: None,
            learning_sink: None,
            max_correction_edits,
            user_context_weight_percent,
            boundary_penalty_units,
        })
    }

    /// Sets the maximum number of adjacent-key substitutions per input.
    pub fn with_max_correction_edits(mut self, max_correction_edits: u8) -> Self {
        self.max_correction_edits =
            max_correction_edits.min(self.dictionary.parameters().pinyin.correction_edit_limit);
        self
    }

    /// Attaches an immutable Octagram model used to rerank multi-word paths.
    pub fn with_octagram_model(mut self, model: Arc<yivacy_model::OctagramModel>) -> Self {
        self.octagram_model = Some(Arc::new(
            model
                .as_ref()
                .clone()
                .with_parameters(self.dictionary.parameter_snapshot()),
        ));
        self
    }

    /// Attaches a non-blocking commit sink used by local learning storage.
    pub fn with_learning_sink<S>(mut self, sink: Arc<S>) -> Self
    where
        S: LearningSink + 'static,
    {
        self.learning_sink = Some(sink);
        self
    }

    /// Opens the single active session, pinned to the caller thread.
    pub fn new_session(&self) -> Result<Session, YivacyError> {
        static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Ok(Session {
            instance: NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            revision: 0,
            refresh_cancellation: None,
            dictionary: Arc::clone(&self.dictionary),
            octagram_model: self.octagram_model.clone(),
            learning_sink: self.learning_sink.clone(),
            max_correction_edits: self.max_correction_edits,
            user_context_weight_percent: self.user_context_weight_percent,
            boundary_penalty_units: self.boundary_penalty_units,
            owner_thread: thread::current().id(),
            input: InputBuffer::with_limit(self.dictionary.parameters().pinyin.max_code_length),
            selected_text: String::new(),
            selected_code: String::new(),
            selection_history: Vec::new(),
            candidate_paths: BTreeMap::new(),
            analysis_cache: None,
            next_candidate_id: 1,
            candidates_current: true,
            #[cfg(feature = "benchmark-timings")]
            last_candidate_timings: CandidateStageTimings::default(),
            snapshot: Snapshot {
                preedit: String::new(),
                cursor_utf16: 0,
                segments: Vec::new(),
                candidates: Vec::new(),
                status: SnapshotStatus::Idle,
                committed: None,
            },
        })
    }

    /// Returns the number of distinct built-in candidate rows.
    pub fn dictionary_size(&self) -> usize {
        self.dictionary.candidate_count()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

//! Immutable engine resources, configuration, and session creation.

use super::extensions::ExtensionResources;
use super::session::Session;
use std::sync::{Arc, LazyLock};
use yivacy_dict::{built_in_entries, MemoryDictionary};
pub use yivacy_rules::{EngineParameters, ExtensionConfig};
use yivacy_types::{ErrorCode, KeyMapping as ConfigKeyMapping, LearningSink, YivacyError};

pub use yivacy_model::CandidateStageTimings;

/// Process-shared immutable dictionary and full-Pinyin engine settings.
#[derive(Clone)]
pub struct Engine {
    pub(super) dictionary: Arc<MemoryDictionary>,
    pub(super) parameters: Arc<EngineParameters>,
    pub(super) octagram_model: Option<Arc<yivacy_model::OctagramModel>>,
    pub(super) learning_sink: Option<Arc<dyn LearningSink>>,
    pub(super) extension_resources: Arc<ExtensionResources>,
    pub(super) extension_config: ExtensionConfig,
}

/// Single rule for the effective correction depth: the requested value clamped
/// by the limit the configuration declares.
fn clamp_correction_edits(requested: u8, limit: u8) -> u8 {
    requested.min(limit)
}

fn default_engine_parameters() -> Arc<EngineParameters> {
    static DEFAULT: LazyLock<Arc<EngineParameters>> =
        LazyLock::new(|| Arc::new(EngineParameters::default()));
    Arc::clone(&DEFAULT)
}

impl Engine {
    fn from_parts(dictionary: MemoryDictionary, parameters: Arc<EngineParameters>) -> Self {
        Self {
            dictionary: Arc::new(dictionary),
            parameters,
            octagram_model: None,
            learning_sink: None,
            extension_resources: Arc::new(ExtensionResources::default()),
            extension_config: ExtensionConfig::default(),
        }
    }

    /// Creates the self-contained M0 engine used by tests and first-run harnesses.
    pub fn new() -> Self {
        Self::with_dictionary(built_in_entries())
    }

    /// Creates an engine backed by the supplied immutable dictionary snapshot.
    pub fn with_dictionary(dictionary: MemoryDictionary) -> Self {
        Self::from_parts(dictionary, default_engine_parameters())
    }

    pub fn from_parameters(
        dictionary: MemoryDictionary,
        mut parameters: EngineParameters,
    ) -> Result<Self, YivacyError> {
        parameters
            .validate()
            .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
        parameters.pinyin.max_correction_edits = clamp_correction_edits(
            parameters.pinyin.max_correction_edits,
            parameters.pinyin.correction_edit_limit,
        );
        Ok(Self::from_parts(dictionary, Arc::new(parameters)))
    }

    /// Sets the maximum number of adjacent-key substitutions per input.
    pub fn with_max_correction_edits(mut self, max_correction_edits: u8) -> Self {
        let mut parameters = (*self.parameters).clone();
        parameters.pinyin.max_correction_edits = clamp_correction_edits(
            max_correction_edits,
            parameters.pinyin.correction_edit_limit,
        );
        self.parameters = Arc::new(parameters);
        self
    }

    /// Attaches shared immutable extension resources and their runtime options.
    pub fn with_extension_resources(
        mut self,
        resources: Arc<ExtensionResources>,
        config: ExtensionConfig,
    ) -> Self {
        self.extension_resources = resources;
        self.extension_config = config;
        self
    }

    /// Changes extension options while retaining the engine's shared resources.
    pub fn with_extension_config(mut self, config: ExtensionConfig) -> Self {
        self.extension_config = config;
        self
    }

    /// Attaches an immutable Octagram model used to rerank multi-word paths.
    pub fn with_octagram_model(mut self, model: Arc<yivacy_model::OctagramModel>) -> Self {
        self.octagram_model = Some(model);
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

    /// Opens one session pinned to the caller thread without host key mappings.
    pub fn new_session(&self) -> Session {
        self.new_session_with_key_mappings(Vec::new())
    }

    /// Opens one session pinned to the caller thread with host key mappings attached.
    pub fn new_session_with_key_mappings(&self, key_mappings: Vec<ConfigKeyMapping>) -> Session {
        Session::new(self.clone(), key_mappings)
    }

    /// Returns the number of distinct built-in candidate rows.
    pub fn dictionary_size(&self) -> usize {
        self.dictionary.candidate_count()
    }

    pub fn extension_config(&self) -> ExtensionConfig {
        self.extension_config
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

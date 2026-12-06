//! Immutable engine resources, configuration, and session creation.

use super::session::Session;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use yivacy_dict::{load_image_file, MemoryDictionary};
use yivacy_extensions::ExtensionResources;
pub use yivacy_lm::{NeuralReranker, NeuralRerankerPaths, OctagramModel};
pub use yivacy_model::CandidateStageTimings;
pub use yivacy_rules::{default_engine_parameters, EngineParameters, ExtensionConfig};
use yivacy_types::{ErrorCode, KeyMapping as ConfigKeyMapping, LearningSink, YivacyError};

/// Resource stage at which [`Engine::open`] failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EngineOpenStage {
    Dictionary,
    Octagram,
    Reranker,
    Parameters,
}

/// Failure returned by [`Engine::open`], preserving the failing resource stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineOpenError {
    pub stage: EngineOpenStage,
    pub error: YivacyError,
}

impl fmt::Display for EngineOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stage = match self.stage {
            EngineOpenStage::Dictionary => "dictionary",
            EngineOpenStage::Octagram => "octagram",
            EngineOpenStage::Reranker => "reranker",
            EngineOpenStage::Parameters => "parameters",
        };
        write!(formatter, "engine {stage} open failed ({})", self.error)
    }
}

impl std::error::Error for EngineOpenError {}

/// File paths, parameters, and shared runtime services used to open an [`Engine`].
#[derive(Clone)]
pub struct EngineOpenOptions {
    pub dictionary_path: PathBuf,
    /// Uses an empty dictionary when `dictionary_path` does not exist on disk.
    pub allow_missing_dictionary: bool,
    pub octagram_path: Option<PathBuf>,
    pub reranker_paths: Option<NeuralRerankerPaths>,
    pub parameters: Arc<EngineParameters>,
    pub extension_config: ExtensionConfig,
    pub extension_resources: Option<Arc<ExtensionResources>>,
    pub learning_sink: Option<Arc<dyn LearningSink>>,
}

impl EngineOpenOptions {
    /// Creates default open options targeting a compiled dictionary image path.
    #[must_use]
    pub fn new(dictionary_path: impl Into<PathBuf>) -> Self {
        Self {
            dictionary_path: dictionary_path.into(),
            allow_missing_dictionary: false,
            octagram_path: None,
            reranker_paths: None,
            parameters: Arc::clone(default_engine_parameters()),
            extension_config: ExtensionConfig::default(),
            extension_resources: None,
            learning_sink: None,
        }
    }
}

/// Process-shared immutable dictionary and full-Pinyin engine settings.
#[derive(Clone)]
pub struct Engine {
    pub(super) dictionary: Arc<MemoryDictionary>,
    pub(super) parameters: Arc<EngineParameters>,
    pub(super) octagram_model: Option<Arc<OctagramModel>>,
    pub(super) reranker_model: Option<Arc<NeuralReranker>>,
    pub(super) learning_sink: Option<Arc<dyn LearningSink>>,
    pub(super) extension_resources: Arc<ExtensionResources>,
    pub(super) extension_config: ExtensionConfig,
}

impl Engine {
    fn from_parts(dictionary: MemoryDictionary, parameters: Arc<EngineParameters>) -> Self {
        Self {
            dictionary: Arc::new(dictionary),
            parameters,
            octagram_model: None,
            reranker_model: None,
            learning_sink: None,
            extension_resources: Arc::new(ExtensionResources::builtin()),
            extension_config: ExtensionConfig::default(),
        }
    }

    /// Creates the self-contained M0 engine used by tests and first-run harnesses.
    #[must_use]
    pub fn new() -> Self {
        Self::with_dictionary(MemoryDictionary::default())
    }

    /// Creates an engine backed by the supplied immutable dictionary snapshot.
    #[must_use]
    pub fn with_dictionary(dictionary: MemoryDictionary) -> Self {
        Self::from_parts(dictionary, Arc::clone(default_engine_parameters()))
    }

    /// Opens an engine from disk-backed dictionary/octagram resources and validated settings.
    ///
    /// # Errors
    ///
    /// Returns [`EngineOpenError`] identifying whether dictionary loading, optional
    /// Octagram opening, or parameter validation failed.
    pub fn open(options: EngineOpenOptions) -> Result<Self, EngineOpenError> {
        options.parameters.validate().map_err(|_| EngineOpenError {
            stage: EngineOpenStage::Parameters,
            error: YivacyError::new(ErrorCode::InvalidInput),
        })?;
        let dictionary = match load_image_file(&options.dictionary_path) {
            Ok(dictionary) => dictionary,
            Err(error)
                if options.allow_missing_dictionary
                    && error.code() == ErrorCode::Io
                    && matches!(
                        std::fs::symlink_metadata(&options.dictionary_path),
                        Err(meta_error) if meta_error.kind() == std::io::ErrorKind::NotFound
                    ) =>
            {
                MemoryDictionary::default()
            }
            Err(error) => {
                return Err(EngineOpenError {
                    stage: EngineOpenStage::Dictionary,
                    error,
                });
            }
        };
        let octagram_model = options
            .octagram_path
            .as_deref()
            .map(OctagramModel::open)
            .transpose()
            .map_err(|error| EngineOpenError {
                stage: EngineOpenStage::Octagram,
                error,
            })?
            .map(Arc::new);
        let reranker_model = if options.parameters.reranker.enabled {
            options
                .reranker_paths
                .as_ref()
                .map(NeuralReranker::open)
                .transpose()
                .map_err(|error| EngineOpenError {
                    stage: EngineOpenStage::Reranker,
                    error,
                })?
                .map(Arc::new)
        } else {
            None
        };
        let extension_resources = options
            .extension_resources
            .unwrap_or_else(|| Arc::new(ExtensionResources::builtin()));
        Ok(Self {
            dictionary: Arc::new(dictionary),
            parameters: options.parameters,
            octagram_model,
            reranker_model,
            learning_sink: options.learning_sink,
            extension_resources,
            extension_config: options.extension_config,
        })
    }

    /// Creates an engine backed by the supplied dictionary and validated parameters.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::InvalidInput`] if `parameters` fail validation.
    pub fn from_parameters(
        dictionary: MemoryDictionary,
        parameters: EngineParameters,
    ) -> Result<Self, YivacyError> {
        parameters
            .validate()
            .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
        Ok(Self::from_parts(dictionary, Arc::new(parameters)))
    }

    /// Attaches shared immutable extension resources and their runtime options.
    #[must_use]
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
    #[must_use]
    pub fn with_extension_config(mut self, config: ExtensionConfig) -> Self {
        self.extension_config = config;
        self
    }

    /// Attaches an immutable Octagram model used to rerank multi-word paths.
    #[must_use]
    pub fn with_octagram_model(mut self, model: Arc<OctagramModel>) -> Self {
        self.octagram_model = Some(model);
        self
    }

    /// Attaches an immutable neural reranker used to rerank eligible multi-character candidates.
    #[must_use]
    pub fn with_reranker_model(mut self, model: Arc<NeuralReranker>) -> Self {
        self.reranker_model = Some(model);
        self
    }

    /// Attaches a non-blocking commit sink used by local learning storage.
    #[must_use]
    pub fn with_learning_sink<S>(mut self, sink: Arc<S>) -> Self
    where
        S: LearningSink + 'static,
    {
        self.learning_sink = Some(sink);
        self
    }

    /// Opens one session pinned to the caller thread without host key mappings.
    #[must_use]
    pub fn new_session(&self) -> Session {
        self.new_session_with_key_mappings(Vec::new())
    }

    /// Opens one session pinned to the caller thread with host key mappings attached.
    #[must_use]
    pub fn new_session_with_key_mappings(&self, key_mappings: Vec<ConfigKeyMapping>) -> Session {
        Session::new(self.clone(), key_mappings)
    }

    /// Returns the number of distinct built-in candidate rows.
    #[must_use]
    pub fn dictionary_size(&self) -> usize {
        self.dictionary.candidate_count()
    }

    /// Checks the exact code and text against the loaded static dictionary.
    #[must_use]
    pub fn has_dictionary_entry(&self, code: &str, text: &str) -> bool {
        self.dictionary
            .lookup(code, usize::MAX)
            .any(|entry| entry.text() == text)
    }

    #[must_use]
    pub fn extension_config(&self) -> ExtensionConfig {
        self.extension_config
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine);
}

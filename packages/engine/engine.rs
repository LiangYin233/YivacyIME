//! Immutable engine resources, configuration, and session creation.

use super::session::Session;
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_extensions::ExtensionResources;
use yivacy_lm::{NeuralReranker, OctagramModel};
pub use yivacy_model::CandidateStageTimings;
use yivacy_rules::ranking_defaults::{PREDICTION_USER_BIGRAM_ALPHA, Q16_SCORE_UNIT};
pub use yivacy_rules::{default_engine_parameters, EngineParameters, ExtensionConfig};
use yivacy_types::{ErrorCode, KeyMapping as ConfigKeyMapping, LearningSink, YivacyError};

/// A next character or learned word with an unnormalized log score.
#[derive(Clone, Debug, PartialEq)]
pub struct NextPrediction {
    pub text: String,
    pub logit: f32,
}

fn bigram_log_score(score_q16: i32) -> f32 {
    score_q16 as f32 / Q16_SCORE_UNIT as f32 * std::f32::consts::LN_2
}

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

pub use yivacy_types::SharedResourceBytes;

/// In-memory byte inputs required to open a [`NeuralReranker`].
#[derive(Clone)]
pub struct NeuralRerankerInputs {
    pub onnx_bytes: SharedResourceBytes,
    pub tokenizer_bytes: SharedResourceBytes,
    pub weights_bytes: SharedResourceBytes,
    pub dylib_path: Option<PathBuf>,
}

/// In-memory resources, parameters, and shared runtime services used to open an [`Engine`].
#[derive(Clone)]
pub struct EngineOpenOptions {
    /// Compiled dictionary image bytes (`None` opens an empty dictionary).
    pub dictionary_bytes: Option<SharedResourceBytes>,
    pub octagram_bytes: Option<SharedResourceBytes>,
    pub reranker_inputs: Option<NeuralRerankerInputs>,
    pub parameters: Arc<EngineParameters>,
    pub extension_config: ExtensionConfig,
    pub extension_resources: Option<Arc<ExtensionResources>>,
    pub learning_sink: Option<Arc<dyn LearningSink>>,
}

impl Default for EngineOpenOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineOpenOptions {
    /// Creates default open options with an empty dictionary and default parameters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            dictionary_bytes: None,
            octagram_bytes: None,
            reranker_inputs: None,
            parameters: Arc::clone(default_engine_parameters()),
            extension_config: ExtensionConfig::default(),
            extension_resources: None,
            learning_sink: None,
        }
    }

    /// Creates open options targeting compiled in-memory dictionary image bytes.
    #[cfg(test)]
    #[must_use]
    pub fn with_dictionary_bytes(dictionary_bytes: SharedResourceBytes) -> Self {
        let mut options = Self::new();
        options.dictionary_bytes = Some(dictionary_bytes);
        options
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

    /// Opens an engine from in-memory dictionary/octagram/reranker resources and validated settings.
    ///
    /// # Errors
    ///
    /// Returns [`EngineOpenError`] identifying whether dictionary loading, optional
    /// Octagram opening, reranker opening, or parameter validation failed.
    pub fn open(options: EngineOpenOptions) -> Result<Self, EngineOpenError> {
        options.parameters.validate().map_err(|_| EngineOpenError {
            stage: EngineOpenStage::Parameters,
            error: YivacyError::new(ErrorCode::InvalidInput),
        })?;
        let dictionary = match options.dictionary_bytes {
            Some(bytes) => {
                MemoryDictionary::from_shared(bytes).map_err(|error| EngineOpenError {
                    stage: EngineOpenStage::Dictionary,
                    error,
                })?
            }
            None => MemoryDictionary::default(),
        };
        let octagram_model = options
            .octagram_bytes
            .map(OctagramModel::from_shared)
            .transpose()
            .map_err(|error| EngineOpenError {
                stage: EngineOpenStage::Octagram,
                error,
            })?
            .map(Arc::new);
        let reranker_model = if options.parameters.reranker.enabled {
            options
                .reranker_inputs
                .as_ref()
                .map(|inputs| {
                    NeuralReranker::open_from_bytes(
                        inputs.onnx_bytes.as_ref().as_ref(),
                        inputs.tokenizer_bytes.as_ref().as_ref(),
                        inputs.weights_bytes.as_ref().as_ref(),
                        inputs.dylib_path.as_deref(),
                    )
                })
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
    #[cfg(test)]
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

    /// Predicts characters and learned words independently of the rerank gates.
    ///
    /// # Errors
    /// Returns [`ErrorCode::UnsupportedPack`] without either prediction source
    /// and [`ErrorCode::Internal`] when neural inference fails.
    pub fn predict_next(
        &self,
        left_context: &str,
        max_candidates: usize,
    ) -> Result<Vec<NextPrediction>, YivacyError> {
        if self.reranker_model.is_none() && self.learning_sink.is_none() {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        if max_candidates == 0 {
            return Ok(Vec::new());
        }
        let bigrams = self
            .learning_sink
            .as_ref()
            .and_then(|sink| sink.context_score_snapshot())
            .map(|snapshot| snapshot.predict_context_bigrams(left_context, max_candidates))
            .unwrap_or_default();
        let Some(model) = &self.reranker_model else {
            let mut predictions: Vec<_> = bigrams
                .into_iter()
                .map(|(text, score)| NextPrediction {
                    text,
                    logit: bigram_log_score(score),
                })
                .collect();
            predictions.sort_by(|a, b| b.logit.total_cmp(&a.logit));
            predictions.truncate(max_candidates);
            return Ok(predictions);
        };
        let predictions = model
            .predict_next(left_context, max_candidates.max(32), None)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        if bigrams.is_empty() {
            return Ok(predictions
                .into_iter()
                .take(max_candidates)
                .map(|p| NextPrediction {
                    text: p.ch.to_string(),
                    logit: p.logit,
                })
                .collect());
        }
        let floor = predictions.last().map_or(0.0, |p| p.logit);
        let logits: HashMap<_, _> = predictions.into_iter().map(|p| (p.ch, p.logit)).collect();
        let mut merged = HashMap::new();
        for (word, score) in bigrams {
            let base = word
                .chars()
                .next()
                .and_then(|ch| logits.get(&ch))
                .copied()
                .unwrap_or(floor);
            let logit = base + PREDICTION_USER_BIGRAM_ALPHA * bigram_log_score(score);
            merged
                .entry(word)
                .and_modify(|current: &mut f32| *current = current.max(logit))
                .or_insert(logit);
        }
        for (ch, logit) in logits {
            merged.entry(ch.to_string()).or_insert(logit);
        }
        let mut ranked: Vec<_> = merged
            .into_iter()
            .map(|(text, logit)| NextPrediction { text, logit })
            .collect();
        ranked.sort_unstable_by(|a, b| {
            b.logit
                .total_cmp(&a.logit)
                .then_with(|| a.text.cmp(&b.text))
        });
        ranked.truncate(max_candidates);
        Ok(ranked)
    }

    pub(crate) fn terminate_cancellable_rerank(&self) {
        if let Some(reranker) = &self.reranker_model {
            reranker.terminate_cancellable_run();
        }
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

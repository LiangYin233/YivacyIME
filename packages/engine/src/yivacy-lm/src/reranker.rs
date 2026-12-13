//! TinyLM reranking for sentence and lexical candidates.

#[cfg(feature = "neural-reranker")]
mod features;
#[cfg(feature = "neural-reranker")]
mod ort_backend;
#[cfg(feature = "neural-reranker")]
mod tokenizer;

#[cfg(feature = "neural-reranker")]
use features::{build_feature_rows, LinearRerankerWeights};
#[cfg(feature = "neural-reranker")]
use ort_backend::OrtLmScorer;
use std::fmt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "neural-reranker")]
use std::sync::Arc;
#[cfg(feature = "neural-reranker")]
use tokenizer::BpeTokenizer;
#[cfg(feature = "neural-reranker")]
use yivacy_rules::ranking_defaults::Q16_SCORE_UNIT;
use yivacy_rules::FuzzyPinyinConfig;
#[cfg(not(feature = "neural-reranker"))]
use yivacy_types::ErrorCode;
use yivacy_types::{Candidate, YivacyError};

/// Trailing committed characters conditioned on by the neural reranker.
pub const RERANKER_CONTEXT_CHARS: usize = 24;

/// One predicted next character. `logit` is the unnormalized model score at the
/// context's last position: descending order, may be negative, not a probability.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharPrediction {
    pub ch: char,
    pub logit: f32,
}

#[cfg(feature = "neural-reranker")]
pub(super) fn is_unified_cjk(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

#[cfg(feature = "neural-reranker")]
struct RerankerInner {
    scorer: OrtLmScorer,
    weights: LinearRerankerWeights,
}

/// Thread-safe, shared ONNX TinyLM + linear reranker handle.
#[cfg(feature = "neural-reranker")]
#[derive(Clone)]
pub struct NeuralReranker {
    inner: Arc<RerankerInner>,
}

/// Stub handle compiled when the `neural-reranker` feature is disabled.
#[cfg(not(feature = "neural-reranker"))]
#[derive(Clone)]
pub struct NeuralReranker;

impl fmt::Debug for NeuralReranker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NeuralReranker")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "neural-reranker")]
impl NeuralReranker {
    /// Loads tokenizer, 33-dim linear weights, and ONNX Runtime session from in-memory bytes.
    pub fn open_from_bytes(
        onnx_bytes: &[u8],
        tokenizer_bytes: &[u8],
        weights_bytes: &[u8],
        dylib_path: Option<&Path>,
    ) -> Result<Self, YivacyError> {
        let tokenizer = BpeTokenizer::from_bytes(tokenizer_bytes)?;
        let weights = LinearRerankerWeights::from_bytes(weights_bytes)?;
        let scorer = OrtLmScorer::open(onnx_bytes, tokenizer, dylib_path)?;
        Ok(Self {
            inner: Arc::new(RerankerInner { scorer, weights }),
        })
    }

    /// Computes the reranked order of `candidates` (returns `None` if cancelled).
    ///
    /// `order[i]` is the input position that belongs in slot `i`; the caller
    /// owns the candidates and applies the permutation.
    pub fn rerank_order(
        &self,
        code: &str,
        left_context: &str,
        candidates: &[&Candidate],
        fuzzy: FuzzyPinyinConfig,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        if candidates.len() < 2 {
            return Some((0..candidates.len()).collect());
        }
        let texts: Vec<&str> = candidates.iter().map(|c| c.text.as_str()).collect();
        let lm_scores = self
            .inner
            .scorer
            .score_texts(left_context, &texts, cancellation)?;
        let feature_rows = build_feature_rows(code, candidates, &lm_scores, fuzzy);
        let linear_scores: Vec<f32> = feature_rows
            .iter()
            .map(|row| self.inner.weights.score(row))
            .collect::<Option<Vec<_>>>()?;
        features::stable_rank_indices(&linear_scores)
    }

    /// Whether every character is Han text covered by the bundled vocabulary.
    #[must_use]
    pub fn supports_lexical_text(&self, text: &str) -> bool {
        text.chars()
            .all(|ch| is_unified_cjk(ch) && self.inner.scorer.knows_char(ch))
    }

    /// Ranks single-character candidates using one prediction after the shared left context.
    ///
    /// Candidates must each consist of one vocabulary character. Returns `None`
    /// if inference fails or the refresh is cancelled.
    pub fn rerank_characters(
        &self,
        left_context: &str,
        candidates: &[&Candidate],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        let texts = candidates.iter().map(|candidate| candidate.text.as_str());
        let logits = self
            .inner
            .scorer
            .score_next_characters(left_context, texts, cancellation)?;
        let scores: Vec<f32> = candidates
            .iter()
            .zip(logits)
            .map(|(candidate, logit)| candidate.score_q16 as f32 / Q16_SCORE_UNIT as f32 + logit)
            .collect();
        features::stable_rank_indices(&scores)
    }

    /// Predicts the `top_k` most likely next characters after `left_context`.
    ///
    /// Returns `None` if inference fails or the prediction is cancelled.
    pub fn predict_next(
        &self,
        left_context: &str,
        top_k: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        self.inner
            .scorer
            .predict_next_characters(left_context, top_k, cancellation)
    }
}

#[cfg(not(feature = "neural-reranker"))]
impl NeuralReranker {
    /// Returns [`ErrorCode::UnsupportedPack`] when compiled without `neural-reranker`.
    pub fn open_from_bytes(
        _onnx_bytes: &[u8],
        _tokenizer_bytes: &[u8],
        _weights_bytes: &[u8],
        _dylib_path: Option<&Path>,
    ) -> Result<Self, YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Returns identity ordering when compiled without `neural-reranker`.
    pub fn rerank_order(
        &self,
        _code: &str,
        _left_context: &str,
        candidates: &[&Candidate],
        _fuzzy: FuzzyPinyinConfig,
        _cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        Some((0..candidates.len()).collect())
    }

    /// Always returns `false` when compiled without `neural-reranker`.
    #[must_use]
    pub fn supports_lexical_text(&self, _text: &str) -> bool {
        false
    }

    /// Returns identity ordering when compiled without `neural-reranker`.
    pub fn rerank_characters(
        &self,
        _left_context: &str,
        candidates: &[&Candidate],
        _cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        Some((0..candidates.len()).collect())
    }

    /// Returns `None` when compiled without `neural-reranker`.
    pub fn predict_next(
        &self,
        _left_context: &str,
        _top_k: usize,
        _cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        None
    }
}

#[cfg(all(test, feature = "neural-reranker"))]
mod tests {
    include!("reranker/tests.rs");
    yivacy_tests!(reranker);
}

#[cfg(all(test, not(feature = "neural-reranker")))]
mod tests {
    include!("reranker/tests.rs");
    yivacy_tests!(reranker_disabled);
}

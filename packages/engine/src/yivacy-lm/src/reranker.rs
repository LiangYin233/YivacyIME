//! Neural sentence reranker combining TinyLM NLL scores with 33 code-aware features.

mod features;
mod ort_backend;
mod tokenizer;

use features::{build_feature_rows, LinearRerankerWeights};
use ort_backend::OrtLmScorer;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokenizer::BpeTokenizer;
use yivacy_types::{Candidate, YivacyError};

pub use ort_backend::{
    NeuralRerankerPaths, RERANKER_ONNX_FILE, RERANKER_TOKENIZER_FILE, RERANKER_WEIGHTS_FILE,
};

/// Trailing committed characters conditioned on by the neural reranker.
pub const RERANKER_CONTEXT_CHARS: usize = 24;

pub(super) fn is_unified_cjk(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

struct RerankerInner {
    scorer: OrtLmScorer,
    weights: LinearRerankerWeights,
}

/// Thread-safe, shared ONNX TinyLM + linear reranker handle.
#[derive(Clone)]
pub struct NeuralReranker {
    inner: Arc<RerankerInner>,
}

impl fmt::Debug for NeuralReranker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NeuralReranker")
            .finish_non_exhaustive()
    }
}

impl NeuralReranker {
    /// Loads tokenizer, 33-dim linear weights, and ONNX Runtime session from `paths`.
    pub fn open(paths: &NeuralRerankerPaths) -> Result<Self, YivacyError> {
        let tokenizer = BpeTokenizer::from_file(&paths.tokenizer_path)?;
        let weights = LinearRerankerWeights::from_file(&paths.weights_path)?;
        let scorer = OrtLmScorer::open(&paths.onnx_path, tokenizer, paths.dylib_path.as_deref())?;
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
        let feature_rows = build_feature_rows(code, candidates, &lm_scores);
        let linear_scores: Vec<f32> = feature_rows
            .iter()
            .map(|row| self.inner.weights.score(row))
            .collect();
        Some(features::stable_rank_indices(&linear_scores))
    }
}

#[cfg(test)]
mod tests {
    include!("reranker/tests.rs");
    yivacy_tests!(reranker);
}

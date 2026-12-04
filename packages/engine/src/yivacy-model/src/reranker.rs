//! Neural sentence reranker combining TinyLM NLL scores with 33 code-aware features.

mod features;
mod ort_backend;
mod tokenizer;

use crate::ranking::RankedEntry;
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

fn permute_selected_in_place<T>(entries: &mut [T], indices: &[usize], order: &[usize]) {
    let mut visited = vec![false; order.len()];
    for start in 0..order.len() {
        if visited[start] || order[start] == start {
            visited[start] = true;
            continue;
        }
        let mut curr = start;
        while !visited[curr] {
            visited[curr] = true;
            let next = order[curr];
            if !visited[next] {
                entries.swap(indices[curr], indices[next]);
            }
            curr = next;
        }
    }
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

    /// Computes reranked index order for `candidates` (returns `None` if cancelled).
    pub(crate) fn rerank_order(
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

    /// Reranks the candidates at `indices` inside `entries` in-place.
    ///
    /// Returns `false` if aborted by `cancellation`.
    pub(crate) fn rerank_entries(
        &self,
        code: &str,
        left_context: &str,
        entries: &mut [RankedEntry],
        indices: &[usize],
        cancellation: Option<&AtomicBool>,
    ) -> bool {
        if indices.len() < 2 {
            return true;
        }
        let selected: Vec<&Candidate> =
            indices.iter().map(|&idx| &entries[idx].candidate).collect();
        let Some(order) = self.rerank_order(code, left_context, &selected, cancellation) else {
            return false;
        };
        if order.iter().enumerate().any(|(pos, &orig)| pos != orig) {
            permute_selected_in_place(entries, indices, &order);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(reranker);
}

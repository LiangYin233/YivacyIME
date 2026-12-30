//! Prediction of the next character or learned word after a left context.

use std::collections::HashMap;
use yivacy_lm::{CharPrediction, NeuralReranker};
use yivacy_types::{
    ContextScoreSnapshot, ErrorCode, ErrorDetail, Q16_SCORE_UNIT, RerankerError, YivacyError,
};

const PREDICTION_USER_BIGRAM_ALPHA: f32 = 0.35;

/// A next character or learned word with an unnormalized log score.
#[derive(Clone, Debug, PartialEq)]
pub struct NextPrediction {
    pub text: String,
    pub logit: f32,
}

const NEXT_PREDICTION_POOL: usize = 32;

/// Predicts the next character or word from the session's enabled sources.
///
/// # Errors
/// Returns [`ErrorCode::Internal`] when neural inference fails.
pub fn predict_next(
    reranker: Option<&NeuralReranker>,
    user_context: Option<&dyn ContextScoreSnapshot>,
    left_context: &str,
    max_candidates: usize,
) -> Result<Vec<NextPrediction>, YivacyError> {
    let pool = max_candidates.max(NEXT_PREDICTION_POOL);
    let bigram_limit = if reranker.is_some() {
        pool
    } else {
        max_candidates
    };
    let bigrams = user_context
        .map(|snapshot| snapshot.predict_context_bigrams(left_context, bigram_limit))
        .unwrap_or_default();
    let Some(model) = reranker else {
        return Ok(bigrams
            .into_iter()
            .map(|(text, score)| NextPrediction {
                text,
                logit: bigram_log_score(score),
            })
            .collect());
    };
    let predictions = model
        .predict_next(left_context, pool, None)
        .ok_or_else(|| {
            YivacyError::with_detail(
                ErrorCode::Internal,
                ErrorDetail::Reranker(RerankerError::OrtInference),
            )
        })?;
    if bigrams.is_empty() {
        return Ok(char_predictions(predictions, max_candidates));
    }
    Ok(fuse_predictions(predictions, bigrams, max_candidates))
}

fn bigram_log_score(score_q16: i32) -> f32 {
    score_q16 as f32 / Q16_SCORE_UNIT as f32 * std::f32::consts::LN_2
}

fn char_predictions(
    predictions: Vec<CharPrediction>,
    max_candidates: usize,
) -> Vec<NextPrediction> {
    predictions
        .into_iter()
        .take(max_candidates)
        .map(|p| NextPrediction {
            text: p.ch.to_string(),
            logit: p.logit,
        })
        .collect()
}

fn fuse_predictions(
    predictions: Vec<CharPrediction>,
    bigrams: Vec<(String, i32)>,
    max_candidates: usize,
) -> Vec<NextPrediction> {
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
        merged.insert(word, logit);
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
    ranked
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(prediction);
}

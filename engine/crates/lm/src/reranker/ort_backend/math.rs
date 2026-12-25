//! Logit ranking and numerically stable log-sum-exp / NLL math.

use super::super::CharPrediction;

/// Ranks `ids` by their logit in `row`, descending with token-id tie-breaks.
///
/// `ids` is iterated instead of `0..row.len()` because the model row can be
/// wider than the tokenizer vocabulary.
pub(in crate::reranker) fn select_top_k(
    row: &[f32],
    ids: &[(usize, char)],
    top_k: usize,
) -> Vec<CharPrediction> {
    let mut scored: Vec<(f32, usize, char)> = ids
        .iter()
        .filter_map(|&(id, ch)| row.get(id).map(|&logit| (logit, id, ch)))
        .collect();
    yivacy_types::retain_top_sorted(&mut scored, top_k, |a, b| {
        b.0.total_cmp(&a.0).then(a.1.cmp(&b.1))
    });
    scored
        .into_iter()
        .map(|(logit, _, ch)| CharPrediction { ch, logit })
        .collect()
}

/// Approximates `exp(x)` for non-positive `x` (including `-inf`).
///
/// Clamping below `-86.0` returns `0.0` before entering `f32` subnormals
/// (`2^-124`), and splitting `ln(2)` into `LN_2_HI + LN_2_LO` (Cody-Waite)
/// keeps the range-reduced argument `r` accurate across `[-86.0, 0.0]`.
#[inline]
fn fast_exp_nonpositive_f32(x: f32) -> f32 {
    if x < -86.0 {
        return 0.0;
    }
    const LN_2_HI: f32 = f32::from_bits(0x3f31_7200);
    const LN_2_LO: f32 = 1.428_606_8e-6;
    let t = x * std::f32::consts::LOG2_E;
    let k = (t - 0.5) as i32;
    let kf = k as f32;
    let r = (x - kf * LN_2_HI) - kf * LN_2_LO;
    let poly = 1.0
        + r * (1.0
            + r * (0.5
                + r * (1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0 + r * (1.0 / 720.0))))));
    let scale = f32::from_bits(((k + 127) as u32) << 23);
    poly * scale
}

pub(in crate::reranker) fn row_logsumexp(logits: &[f32]) -> Option<f64> {
    if logits.is_empty() {
        return None;
    }
    let mut peak = f32::NEG_INFINITY;
    let mut non_finite = false;
    for &value in logits {
        non_finite |= !value.is_finite();
        if value > peak {
            peak = value;
        }
    }
    if non_finite || !peak.is_finite() {
        return None;
    }
    let mut exp_sum = 0.0f64;
    let mut chunks = logits.chunks_exact(8);
    for chunk in &mut chunks {
        let mut lane_sum = 0.0f32;
        for &value in chunk {
            lane_sum += fast_exp_nonpositive_f32(value - peak);
        }
        exp_sum += f64::from(lane_sum);
    }
    let mut rem_sum = 0.0f32;
    for &value in chunks.remainder() {
        rem_sum += fast_exp_nonpositive_f32(value - peak);
    }
    exp_sum += f64::from(rem_sum);
    if !exp_sum.is_finite() || exp_sum <= 0.0 {
        return None;
    }
    let lse = f64::from(peak) + exp_sum.ln();
    lse.is_finite().then_some(lse)
}

pub(in crate::reranker) fn token_nll(logits: &[f32], target_id: usize) -> Option<f64> {
    if target_id >= logits.len() {
        return None;
    }
    let lse = row_logsumexp(logits)?;
    let nll = lse - f64::from(logits[target_id]);
    nll.is_finite().then_some(nll)
}

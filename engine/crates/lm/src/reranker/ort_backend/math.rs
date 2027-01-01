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
    let underflow = x < -86.0;
    let x = if underflow { 0.0 } else { x };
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
    if underflow { 0.0 } else { poly * scale }
}

/// The bundled graph already rounds logits to u8. Use its own dequantization
/// levels for both operands of the subtraction, preserving f32 rounding.
pub(super) struct Levels {
    pub values: [f32; 256],
    exponentials: Vec<[f32; 256]>,
}

impl Levels {
    pub fn new(values: [f32; 256]) -> Option<Self> {
        // Maximum code must also mean maximum logit for every vocabulary row.
        if !values.iter().all(|v| v.is_finite()) || !values.is_sorted() {
            return None;
        }
        let exponentials = values
            .iter()
            .map(|&peak| values.map(|value| fast_exp_nonpositive_f32((value - peak).min(0.0))))
            .collect();
        Some(Self {
            values,
            exponentials,
        })
    }

    pub fn logsumexp(&self, codes: &[u8]) -> Option<f64> {
        let peak = usize::from(*codes.iter().max()?);
        let exp = &self.exponentials[peak];
        // The grouping and addition order match the original f32 scorer.
        let mut total = 0.0f64;
        for group in codes.chunks(8) {
            total += f64::from(
                group
                    .iter()
                    .fold(0.0f32, |sum, &code| sum + exp[usize::from(code)]),
            );
        }
        Some(f64::from(self.values[peak]) + total.ln())
    }
}

#[cfg(test)]
pub(in crate::reranker) fn row_logsumexp(logits: &[f32]) -> Option<f64> {
    if logits.is_empty() {
        return None;
    }
    let (chunks, tail) = logits.as_chunks::<8>();
    let mut peaks = [f32::NEG_INFINITY; 8];
    let mut invalid = [false; 8];
    for chunk in chunks {
        for i in 0..8 {
            invalid[i] |= !chunk[i].is_finite();
            if chunk[i] > peaks[i] {
                peaks[i] = chunk[i];
            }
        }
    }
    if invalid.contains(&true) || tail.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let peak = peaks
        .into_iter()
        .chain(tail.iter().copied())
        .fold(f32::NEG_INFINITY, f32::max);
    let mut exp_sum = 0.0f64;
    // Evaluate independent lanes together, keeping the original addition order.
    let mut buffer = [0.0f32; 128];
    for block in logits.chunks(buffer.len()) {
        let exps = &mut buffer[..block.len()];
        for (out, &value) in exps.iter_mut().zip(block) {
            *out = fast_exp_nonpositive_f32(value - peak);
        }
        for chunk in exps.chunks(8) {
            let sum = chunk.iter().fold(0.0f32, |sum, &value| sum + value);
            exp_sum += f64::from(sum);
        }
    }
    if !exp_sum.is_finite() || exp_sum <= 0.0 {
        return None;
    }
    let lse = f64::from(peak) + exp_sum.ln();
    lse.is_finite().then_some(lse)
}

#[cfg(test)]
pub(in crate::reranker) fn token_nll(logits: &[f32], target_id: usize) -> Option<f64> {
    if target_id >= logits.len() {
        return None;
    }
    let lse = row_logsumexp(logits)?;
    let nll = lse - f64::from(logits[target_id]);
    nll.is_finite().then_some(nll)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(math);
}

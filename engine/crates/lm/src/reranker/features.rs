//! Code-aware candidate feature extraction and linear scoring.

use pinyin::{ToPinyin, ToPinyinMulti};
use serde::Deserialize;
use yivacy_rules::{FuzzyPinyinConfig, fuzzy_syllable_equivalents};
use yivacy_types::{CandidateAttribute, ErrorCode, ErrorDetail, RerankerError, YivacyError};

use super::LinearEosPolicy;
use super::ort_backend::LmTextScore;

pub(crate) const FEATURE_COUNT: usize = 27;

const MAX_NORMALIZED_FEATURE: f32 = 6.0;

pub(crate) const EXPECTED_FEATURE_NAMES: [&str; FEATURE_COUNT] = [
    "neg_engine_rank",
    "engine_rank_norm",
    "engine_score_scaled",
    "engine_score_z",
    "engine_score_gap",
    "lm_mean",
    "lm_sum",
    "lm_mean_z",
    "lm_sum_z",
    "lm_rank_recip",
    "text_len",
    "log_text_len",
    "syllable_count",
    "code_len_minus_syllables",
    "code_syllable_ratio",
    "full_pinyin_match",
    "seg_match",
    "seg_full_ratio",
    "cjk_only",
    "attr_gram",
    "segment_count",
    "mean_token_len",
    "single_char_token_ratio",
    "is_exact_word",
    "is_multi_word_compound",
    "lm_mean_no_eos",
    "eos_nll",
];

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(default)]
pub(super) struct ContextualPolicy {
    pub char_prior_weight: f32,
    pub lexical_exact_word_overturn_min_delta: f32,
    pub char_rare_reading_share_threshold: f64,
}

impl Default for ContextualPolicy {
    fn default() -> Self {
        Self {
            char_prior_weight: 0.35,
            lexical_exact_word_overturn_min_delta: 0.0,
            char_rare_reading_share_threshold: 0.0,
        }
    }
}

#[derive(Deserialize)]
struct RawLinearWeights {
    #[serde(flatten)]
    contextual: ContextualPolicy,
    version: u32,
    arch: String,
    feature_names: Vec<String>,
    weights: Vec<f32>,
    bias: f32,
    mean: Vec<f32>,
    std: Vec<f32>,
}

/// Validated linear reranker weights and feature scaler.
#[derive(Clone, Debug)]
pub(crate) struct LinearRerankerWeights {
    pub(super) contextual: ContextualPolicy,
    weights: [f32; FEATURE_COUNT],
    bias: f32,
    mean: [f32; FEATURE_COUNT],
    std: [f32; FEATURE_COUNT],
}

impl LinearRerankerWeights {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, YivacyError> {
        let raw: RawLinearWeights = serde_json::from_slice(bytes).map_err(|_| {
            YivacyError::with_detail(
                ErrorCode::Parse,
                ErrorDetail::Reranker(RerankerError::WeightsJson),
            )
        })?;
        if raw.version != 1 || raw.arch != "linear" {
            return Err(YivacyError::with_detail(
                ErrorCode::UnsupportedPack,
                ErrorDetail::Reranker(RerankerError::WeightsUnsupportedVersion),
            ));
        }
        if raw.feature_names.len() != FEATURE_COUNT
            || raw
                .feature_names
                .iter()
                .zip(EXPECTED_FEATURE_NAMES)
                .any(|(actual, expected)| actual != expected)
        {
            return Err(YivacyError::with_detail(
                ErrorCode::UnsupportedPack,
                ErrorDetail::Reranker(RerankerError::WeightsUnsupportedFeatures),
            ));
        }
        let weights = to_fixed_array(&raw.weights)?;
        let mean = to_fixed_array(&raw.mean)?;
        let std = to_fixed_array(&raw.std)?;
        if !(0.0..=1.0).contains(&raw.contextual.char_rare_reading_share_threshold)
            || !raw.contextual.char_prior_weight.is_finite()
            || raw.contextual.char_prior_weight < 0.0
            || !raw
                .contextual
                .lexical_exact_word_overturn_min_delta
                .is_finite()
            || raw.contextual.lexical_exact_word_overturn_min_delta < 0.0
            || !raw.bias.is_finite()
            || std.iter().any(|value| *value <= 0.0)
        {
            return Err(YivacyError::with_detail(
                ErrorCode::CorruptPack,
                ErrorDetail::Reranker(RerankerError::WeightsInvalidValues),
            ));
        }
        Ok(Self {
            contextual: raw.contextual,
            weights,
            bias: raw.bias,
            mean,
            std,
        })
    }

    pub(crate) fn score(&self, features: &[f32; FEATURE_COUNT]) -> Option<f32> {
        if features.iter().any(|feature| !feature.is_finite()) {
            return None;
        }
        let mut total = self.bias;
        for (((&feature, &mean), &std), &weight) in features
            .iter()
            .zip(&self.mean)
            .zip(&self.std)
            .zip(&self.weights)
        {
            let normalized = (feature - mean) / std;
            if !normalized.is_finite() {
                return None;
            }
            let normalized = normalized.clamp(-MAX_NORMALIZED_FEATURE, MAX_NORMALIZED_FEATURE);
            total += normalized * weight;
            if !total.is_finite() {
                return None;
            }
        }
        Some(total)
    }
}

fn to_fixed_array(values: &[f32]) -> Result<[f32; FEATURE_COUNT], YivacyError> {
    if values.len() != FEATURE_COUNT || values.iter().any(|v| !v.is_finite()) {
        return Err(YivacyError::with_detail(
            ErrorCode::CorruptPack,
            ErrorDetail::Reranker(RerankerError::WeightsInvalidValues),
        ));
    }
    let mut array = [0.0f32; FEATURE_COUNT];
    array.copy_from_slice(values);
    Ok(array)
}

fn push_plain_reading(options: &mut Vec<String>, plain_raw: &str) {
    let plain = plain_raw.replace('ü', "v");
    if !plain.is_empty()
        && plain.bytes().all(|b| b.is_ascii_alphabetic())
        && !options.iter().any(|existing| existing == &plain)
    {
        options.push(plain);
    }
}

fn char_pinyin_options(ch: char) -> Vec<String> {
    if ch.is_ascii_alphanumeric() {
        return vec![ch.to_ascii_lowercase().to_string()];
    }
    let mut options = Vec::new();
    if let Some(multi) = ch.to_pinyin_multi() {
        for py in multi {
            push_plain_reading(&mut options, py.plain());
        }
    }
    if options.is_empty()
        && let Some(py) = ch.to_pinyin()
    {
        push_plain_reading(&mut options, py.plain());
    }
    options
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SyllableAlignment {
    pub(crate) syllable_count: usize,
    pub(crate) full_len: usize,
    pub(crate) seg_match: f64,
    pub(crate) seg_full_ratio: f64,
}

#[derive(Clone, Copy)]
struct AlignState {
    full_count: usize,
    exact_count: usize,
    total_len: usize,
}

/// Resolves polyphonic Pinyin readings against `code` without reconstructing chosen strings.
pub(crate) fn resolve_syllables_for_code(
    code: &str,
    text: &str,
    fuzzy: FuzzyPinyinConfig,
) -> SyllableAlignment {
    align_syllables(
        code,
        text.chars()
            .map(char_pinyin_options)
            .filter(|options| !options.is_empty()),
        fuzzy,
    )
}

fn align_syllables<O, S>(
    code: &str,
    options_per_char: impl IntoIterator<Item = S>,
    fuzzy: FuzzyPinyinConfig,
) -> SyllableAlignment
where
    O: AsRef<str>,
    S: AsRef<[O]>,
{
    let fuzzy_enabled = fuzzy.is_any_enabled();
    let mut curr: Vec<Option<AlignState>> = vec![None; code.len() + 1];
    let mut next: Vec<Option<AlignState>> = vec![None; code.len() + 1];
    curr[0] = Some(AlignState {
        full_count: 0,
        exact_count: 0,
        total_len: 0,
    });
    let mut char_count = 0usize;
    let mut default_len = 0usize;
    let mut reachable = true;

    for options_group in options_per_char {
        let options = options_group.as_ref();
        if options.is_empty() {
            continue;
        }
        char_count += 1;
        default_len += options[0].as_ref().len();
        if !reachable {
            continue;
        }
        next.fill(None);
        let mut relax = |end: usize, cand: AlignState| {
            if next[end].is_none_or(|best| {
                (cand.full_count, cand.exact_count) > (best.full_count, best.exact_count)
            }) {
                next[end] = Some(cand);
            }
        };

        for (pos, &state) in curr.iter().enumerate() {
            let Some(state) = state else {
                continue;
            };
            let Some(rest) = code.get(pos..) else {
                continue;
            };
            for option in options {
                let syllable = option.as_ref();
                if rest.starts_with(syllable) {
                    relax(
                        pos + syllable.len(),
                        AlignState {
                            full_count: state.full_count + 1,
                            exact_count: state.exact_count + 1,
                            total_len: state.total_len + syllable.len(),
                        },
                    );
                }
                let alias = match syllable {
                    "lve" => Some("lue"),
                    "nve" => Some("nue"),
                    "lue" => Some("lve"),
                    "nue" => Some("nve"),
                    _ => None,
                };
                if let Some(variant) = alias.filter(|variant| rest.starts_with(*variant)) {
                    relax(
                        pos + variant.len(),
                        AlignState {
                            full_count: state.full_count + 1,
                            exact_count: state.exact_count,
                            total_len: state.total_len + variant.len(),
                        },
                    );
                }
                if fuzzy_enabled {
                    for variant in fuzzy_syllable_equivalents(syllable, fuzzy) {
                        if rest.starts_with(variant) {
                            relax(
                                pos + variant.len(),
                                AlignState {
                                    full_count: state.full_count + 1,
                                    exact_count: state.exact_count,
                                    total_len: state.total_len + variant.len(),
                                },
                            );
                        }
                    }
                }
                if syllable.len() > 1
                    && let Some(&first) = syllable.as_bytes().first().filter(|b| b.is_ascii())
                    && rest.as_bytes().first() == Some(&first)
                {
                    relax(
                        pos + 1,
                        AlignState {
                            full_count: state.full_count,
                            exact_count: state.exact_count,
                            total_len: state.total_len + syllable.len(),
                        },
                    );
                }
            }
        }
        std::mem::swap(&mut curr, &mut next);
        if curr.iter().all(Option::is_none) {
            reachable = false;
        }
    }

    if char_count == 0 {
        return SyllableAlignment {
            syllable_count: 0,
            full_len: 0,
            seg_match: 0.0,
            seg_full_ratio: 0.0,
        };
    }

    if reachable && let Some(best) = curr[code.len()] {
        return SyllableAlignment {
            syllable_count: char_count,
            full_len: best.total_len,
            seg_match: 1.0,
            seg_full_ratio: best.full_count as f64 / char_count as f64,
        };
    }

    SyllableAlignment {
        syllable_count: char_count,
        full_len: default_len,
        seg_match: 0.0,
        seg_full_ratio: 0.0,
    }
}

fn zscore(values: &[f64]) -> Vec<f64> {
    let n = values.len();
    if n <= 1 {
        return vec![0.0; n];
    }
    let mean = values.iter().sum::<f64>() / n as f64;
    let variance = values
        .iter()
        .map(|&v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n as f64;
    let std = variance.sqrt();
    values.iter().map(|&v| (v - mean) / (std + 1e-9)).collect()
}

pub(crate) fn build_feature_rows(
    code: &str,
    candidates: &[super::RerankCandidate<'_>],
    lm_scores: &[LmTextScore],
    fuzzy: FuzzyPinyinConfig,
    eos_policy: LinearEosPolicy,
) -> Vec<[f32; FEATURE_COUNT]> {
    let n = candidates.len();
    if n == 0 {
        return Vec::new();
    }
    debug_assert_eq!(candidates.len(), lm_scores.len());
    let code_norm = code.trim().to_ascii_lowercase();
    let code_stripped: String = code_norm.chars().filter(|&ch| ch != '\'').collect();

    let engine_scores: Vec<f64> = candidates
        .iter()
        .map(|input| f64::from(input.candidate.score_q16))
        .collect();
    let engine_z = zscore(&engine_scores);
    let top_score = engine_scores
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);

    let (lm_means, lm_sums): (Vec<f64>, Vec<f64>) = match eos_policy {
        LinearEosPolicy::Include => lm_scores
            .iter()
            .map(|score| (f64::from(score.mean_nll), f64::from(score.sum_nll)))
            .unzip(),
        LinearEosPolicy::Exclude | LinearEosPolicy::ContextualLexical => lm_scores
            .iter()
            .map(|score| {
                (
                    f64::from(score.mean_nll_no_eos),
                    f64::from(score.sum_nll_no_eos),
                )
            })
            .unzip(),
    };
    let lm_mean_z = zscore(&lm_means);
    let lm_sum_z = zscore(&lm_sums);

    let mut lm_order: Vec<usize> = (0..n).collect();
    lm_order.sort_by(|&a, &b| lm_means[a].total_cmp(&lm_means[b]).then_with(|| a.cmp(&b)));
    let mut lm_rank = vec![1usize; n];
    for (rank, &idx) in lm_order.iter().enumerate() {
        lm_rank[idx] = rank + 1;
    }

    let mut rows = Vec::with_capacity(n);
    for (index, input) in candidates.iter().enumerate() {
        let cand = input.candidate;
        let (syllable_count, full_len, seg, seg_ratio) = match input.reading {
            Some(reading)
                if !reading.is_empty()
                    && reading
                        .iter()
                        .flat_map(|part| part.bytes())
                        .eq(code_stripped.bytes()) =>
            {
                (reading.len(), code_stripped.len(), 1.0, 1.0)
            }
            reading => {
                let alignment = match reading {
                    Some(parts) => align_syllables(
                        &code_stripped,
                        parts
                            .iter()
                            .map(|part| [part.to_ascii_lowercase().replace('ü', "v")]),
                        fuzzy,
                    ),
                    None => resolve_syllables_for_code(&code_stripped, &cand.text, fuzzy),
                };
                (
                    alignment.syllable_count,
                    alignment.full_len,
                    alignment.seg_match,
                    alignment.seg_full_ratio,
                )
            }
        };
        let divisor = input.segment_count.max(1) as f64;
        let text_len = cand.text.chars().count() as f64;
        let cjk_only = if !cand.text.is_empty() && cand.text.chars().all(super::is_unified_cjk) {
            1.0
        } else {
            0.0
        };

        let row = [
            -((index + 1) as f64),
            index as f64 / (n.max(1) as f64),
            engine_scores[index] / 1e5,
            engine_z[index],
            (engine_scores[index] - top_score) / 1e5,
            lm_means[index],
            lm_sums[index],
            lm_mean_z[index],
            lm_sum_z[index],
            1.0 / lm_rank[index] as f64,
            text_len,
            (1.0 + text_len).ln(),
            syllable_count as f64,
            code_stripped.len() as f64 - syllable_count as f64,
            code_stripped.len() as f64 / full_len.max(1) as f64,
            f64::from(seg_ratio == 1.0),
            seg,
            seg_ratio,
            cjk_only,
            f64::from(u8::from(cand.has_attribute(CandidateAttribute::Gram))),
            input.segment_count as f64,
            text_len / divisor,
            input.single_char_tokens as f64 / divisor,
            f64::from(input.is_exact_word),
            f64::from(input.segment_count >= 2 && input.single_char_tokens == 0),
            if eos_policy == LinearEosPolicy::Include {
                f64::from(lm_scores[index].mean_nll_no_eos)
            } else {
                0.0
            },
            if eos_policy == LinearEosPolicy::Include {
                f64::from(lm_scores[index].eos_nll)
            } else {
                0.0
            },
        ];
        rows.push(row.map(|v| v as f32));
    }
    rows
}

pub(crate) fn stable_rank_indices(scores: &[f32]) -> Option<Vec<usize>> {
    if scores.iter().any(|score| !score.is_finite()) {
        return None;
    }
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then_with(|| a.cmp(&b)));
    Some(order)
}

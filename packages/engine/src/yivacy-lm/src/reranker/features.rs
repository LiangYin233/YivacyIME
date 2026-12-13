//! 33-dimensional code-aware candidate feature extraction and linear scoring.

use pinyin::{ToPinyin, ToPinyinMulti};
use rustc_hash::FxHashMap as HashMap;
use serde::Deserialize;
use yivacy_rules::{fuzzy_syllable_equivalents, FuzzyPinyinConfig};
use yivacy_types::{Candidate, CandidateAttribute, CandidateSource, ErrorCode, YivacyError};

pub(crate) const FEATURE_COUNT: usize = 33;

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
    "full_consumed",
    "consumed_ratio",
    "text_len",
    "log_text_len",
    "syllable_count",
    "code_len_minus_syllables",
    "code_syllable_ratio",
    "full_pinyin_match",
    "full_pinyin_prefix",
    "code_is_full_prefix",
    "initials_match",
    "initials_prefix",
    "seg_match",
    "seg_full_ratio",
    "cjk_only",
    "source_dictionary",
    "source_generated",
    "attr_abbreviation",
    "attr_correction",
    "attr_gram",
    "has_latin_digit",
    "rank_full_consumed_interaction",
    "lm_mean_full_consumed_interaction",
];

#[derive(Deserialize)]
struct RawLinearWeights {
    version: u32,
    arch: String,
    feature_names: Vec<String>,
    weights: Vec<f32>,
    bias: f32,
    mean: Vec<f32>,
    std: Vec<f32>,
}

/// Validated 33-dimensional linear reranker weights and feature scaler.
#[derive(Clone, Debug)]
pub(crate) struct LinearRerankerWeights {
    weights: [f32; FEATURE_COUNT],
    bias: f32,
    mean: [f32; FEATURE_COUNT],
    std: [f32; FEATURE_COUNT],
}

impl LinearRerankerWeights {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, YivacyError> {
        let raw: RawLinearWeights =
            serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        if raw.version != 1 || raw.arch != "linear" {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        if raw.feature_names.len() != FEATURE_COUNT
            || raw
                .feature_names
                .iter()
                .zip(EXPECTED_FEATURE_NAMES)
                .any(|(actual, expected)| actual != expected)
        {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        let weights = to_fixed_array(&raw.weights)?;
        let mean = to_fixed_array(&raw.mean)?;
        let std = to_fixed_array(&raw.std)?;
        if !raw.bias.is_finite() || std.contains(&0.0) {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        Ok(Self {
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
        return Err(YivacyError::new(ErrorCode::CorruptPack));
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
    let mut options = Vec::new();
    if let Some(multi) = ch.to_pinyin_multi() {
        for py in multi {
            push_plain_reading(&mut options, py.plain());
        }
    }
    if options.is_empty() {
        if let Some(py) = ch.to_pinyin() {
            push_plain_reading(&mut options, py.plain());
        }
    }
    options
}

/// Resolves polyphonic Pinyin readings against `code`, returning `(syllables, seg_match, seg_full_ratio)`.
pub(crate) fn resolve_syllables_for_code(
    code: &str,
    text: &str,
    fuzzy: FuzzyPinyinConfig,
) -> (Vec<String>, f64, f64) {
    let options_per_char: Vec<Vec<String>> = text
        .chars()
        .map(char_pinyin_options)
        .filter(|options| !options.is_empty())
        .collect();
    if options_per_char.is_empty() {
        return (Vec::new(), 0.0, 0.0);
    }

    type BacktrackStep = HashMap<usize, (usize, usize, Option<&'static str>)>;
    let fuzzy_enabled = fuzzy.is_any_enabled();
    let mut curr: HashMap<usize, (usize, usize)> = HashMap::default();
    curr.insert(0, (0, 0));
    let mut steps: Vec<BacktrackStep> = Vec::with_capacity(options_per_char.len());

    for options in &options_per_char {
        let mut positions: Vec<(usize, (usize, usize))> =
            curr.iter().map(|(&p, &c)| (p, c)).collect();
        positions.sort_unstable_by_key(|&(pos, _)| pos);
        let mut next: HashMap<usize, (usize, usize)> = HashMap::default();
        let mut step_back = BacktrackStep::default();
        let mut relax = |end: usize,
                         cand: (usize, usize),
                         pos: usize,
                         opt_idx: usize,
                         fuzzy_variant: Option<&'static str>| {
            if next.get(&end).is_none_or(|&best| cand > best) {
                next.insert(end, cand);
                step_back.insert(end, (pos, opt_idx, fuzzy_variant));
            }
        };

        for (pos, (full_count, exact_count)) in positions {
            let Some(rest) = code.get(pos..) else {
                continue;
            };
            for (opt_idx, syllable) in options.iter().enumerate() {
                if rest.starts_with(syllable.as_str()) {
                    relax(
                        pos + syllable.len(),
                        (full_count + 1, exact_count + 1),
                        pos,
                        opt_idx,
                        None,
                    );
                }
                if fuzzy_enabled {
                    for variant in fuzzy_syllable_equivalents(syllable, fuzzy) {
                        if rest.starts_with(variant) {
                            relax(
                                pos + variant.len(),
                                (full_count + 1, exact_count),
                                pos,
                                opt_idx,
                                Some(variant),
                            );
                        }
                    }
                }
                if syllable.len() > 1 && rest.starts_with(&syllable[..1]) {
                    relax(pos + 1, (full_count, exact_count), pos, opt_idx, None);
                }
            }
        }
        curr = next;
        if curr.is_empty() {
            break;
        }
        steps.push(step_back);
    }

    if steps.len() == options_per_char.len() {
        if let Some(&(best_full, _)) = curr.get(&code.len()) {
            let mut chosen = Vec::with_capacity(options_per_char.len());
            let mut pos = code.len();
            for (i, step_back) in steps.iter().enumerate().rev() {
                let &(prev_pos, opt_idx, fuzzy_variant) = &step_back[&pos];
                let syllable = match fuzzy_variant {
                    Some(variant) => variant.to_owned(),
                    None => options_per_char[i][opt_idx].clone(),
                };
                chosen.push(syllable);
                pos = prev_pos;
            }
            chosen.reverse();
            return (
                chosen,
                1.0,
                best_full as f64 / options_per_char.len() as f64,
            );
        }
    }

    let default_syllables = options_per_char
        .into_iter()
        .map(|mut options| options.swap_remove(0))
        .collect();
    (default_syllables, 0.0, 0.0)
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
    candidates: &[&Candidate],
    lm_scores: &[(f32, f32)],
    fuzzy: FuzzyPinyinConfig,
) -> Vec<[f32; FEATURE_COUNT]> {
    let n = candidates.len();
    if n == 0 {
        return Vec::new();
    }
    debug_assert_eq!(candidates.len(), lm_scores.len());
    let code_norm = code.trim().to_ascii_lowercase();
    let code_chars = code_norm.chars().count();
    let code_len = code_chars.max(1) as f64;
    let code_stripped: String = code_norm.chars().filter(|&ch| ch != '\'').collect();

    let engine_scores: Vec<f64> = candidates.iter().map(|c| f64::from(c.score_q16)).collect();
    let engine_z = zscore(&engine_scores);
    let top_score = engine_scores
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);

    let lm_means: Vec<f64> = lm_scores.iter().map(|&(mean, _)| f64::from(mean)).collect();
    let lm_sums: Vec<f64> = lm_scores.iter().map(|&(_, sum)| f64::from(sum)).collect();
    let lm_mean_z = zscore(&lm_means);
    let lm_sum_z = zscore(&lm_sums);

    let mut lm_order: Vec<usize> = (0..n).collect();
    lm_order.sort_by(|&a, &b| (-lm_means[a]).total_cmp(&(-lm_means[b])));
    let mut lm_rank = vec![1usize; n];
    for (rank, &idx) in lm_order.iter().enumerate() {
        lm_rank[idx] = rank + 1;
    }

    let mut rows = Vec::with_capacity(n);
    for (index, cand) in candidates.iter().enumerate() {
        let (syllables, seg, seg_ratio) =
            resolve_syllables_for_code(&code_stripped, &cand.text, fuzzy);
        let full: String = syllables.concat();
        let initials: String = syllables.iter().filter_map(|s| s.chars().next()).collect();
        let consumed_code_len = usize::from(cand.consumed_code_len);
        let full_consumed = if consumed_code_len == code_chars.max(1) {
            1.0
        } else {
            0.0
        };
        let text_len = cand.text.chars().count() as f64;
        let cjk_only = if !cand.text.is_empty() && cand.text.chars().all(super::is_unified_cjk) {
            1.0
        } else {
            0.0
        };
        let has_latin_digit = if cand.text.chars().any(|ch| ch.is_ascii_alphanumeric()) {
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
            full_consumed,
            consumed_code_len as f64 / code_len,
            text_len,
            (1.0 + text_len).ln(),
            syllables.len() as f64,
            (code_stripped.len() as isize - syllables.len() as isize) as f64,
            code_stripped.len() as f64 / full.len().max(1) as f64,
            f64::from(u8::from(full == code_stripped)),
            f64::from(u8::from(full.starts_with(&code_stripped))),
            if full.is_empty() {
                0.0
            } else {
                f64::from(u8::from(code_stripped.starts_with(&full)))
            },
            f64::from(u8::from(initials == code_stripped)),
            if initials.is_empty() {
                0.0
            } else {
                f64::from(u8::from(initials.starts_with(&code_stripped)))
            },
            seg,
            seg_ratio,
            cjk_only,
            f64::from(u8::from(cand.source == CandidateSource::Dictionary)),
            f64::from(u8::from(cand.source == CandidateSource::Generated)),
            f64::from(u8::from(cand.is_abbreviation())),
            f64::from(u8::from(cand.is_correction())),
            f64::from(u8::from(cand.has_attribute(CandidateAttribute::Gram))),
            has_latin_digit,
            (index + 1) as f64 * full_consumed,
            lm_mean_z[index] * full_consumed,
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

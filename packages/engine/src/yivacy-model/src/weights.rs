//! Dictionary frequency normalization and length-adjusted priors.

use yivacy_dict::MemoryDictionary;
use yivacy_rules::decoder::{DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16, Q16_SCORE_UNIT};

/// Corpus-relative unigram prior. Multiplying every positive source weight by
/// the same factor leaves probabilities (including zero-weight smoothing) equal.
#[derive(Clone, Copy)]
pub(super) struct DictionaryWeightScale {
    total_mass: f64,
    zero_mass: f64,
}

impl Default for DictionaryWeightScale {
    fn default() -> Self {
        Self {
            total_mass: 1.0,
            zero_mass: 0.5,
        }
    }
}

impl DictionaryWeightScale {
    pub(super) fn new(dictionary: &MemoryDictionary) -> Self {
        let Some(minimum) = dictionary.minimum_positive_weight() else {
            return Self {
                total_mass: dictionary.candidate_count().max(1) as f64,
                zero_mass: 1.0,
            };
        };
        let zero_mass = f64::from(minimum) * 0.5;
        Self {
            total_mass: dictionary.total_weight() as f64
                + dictionary.zero_weight_count() as f64 * zero_mass,
            zero_mass,
        }
    }

    pub(super) fn score_q16(self, weight: i32) -> i32 {
        let mass = if weight > 0 {
            f64::from(weight)
        } else {
            self.zero_mass
        };
        ((mass / self.total_mass).log2() * f64::from(Q16_SCORE_UNIT)).round() as i32
    }
}

pub(super) fn entry_score_q16(dictionary: &MemoryDictionary, weight: i32, text: &str) -> i32 {
    entry_score_q16_with_length_bonus(
        weight,
        text,
        DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16,
        DictionaryWeightScale::new(dictionary),
    )
}

pub(super) fn entry_score_q16_with_length_bonus(
    weight: i32,
    text: &str,
    bonus_per_character_q16: i32,
    weight_scale: DictionaryWeightScale,
) -> i32 {
    let length_bonus =
        text.chars().count().saturating_sub(1).min(8) as i32 * bonus_per_character_q16;
    weight_scale.score_q16(weight).saturating_add(length_bonus)
}

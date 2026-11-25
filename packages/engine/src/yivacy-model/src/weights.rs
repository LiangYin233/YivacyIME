//! Dictionary frequency normalization and length-adjusted priors.

use yivacy_dict::MemoryDictionary;
use yivacy_rules::ranking_defaults;

/// Corpus-relative unigram prior. Multiplying every positive source weight by
/// the same factor leaves probabilities (including zero-weight smoothing) equal.
#[derive(Clone, Copy)]
pub(super) struct DictionaryWeightScale {
    total_mass: f64,
    zero_mass: f64,
    score_unit: i32,
    length_limit: usize,
}

impl Default for DictionaryWeightScale {
    fn default() -> Self {
        Self {
            total_mass: 1.0,
            zero_mass: ranking_defaults::ZERO_WEIGHT_MASS_RATIO,
            score_unit: ranking_defaults::Q16_SCORE_UNIT,
            length_limit: ranking_defaults::LENGTH_BONUS_CHARACTER_LIMIT,
        }
    }
}

impl DictionaryWeightScale {
    pub(super) fn new(dictionary: &MemoryDictionary) -> Self {
        let Some(minimum) = dictionary.minimum_positive_weight() else {
            return Self {
                total_mass: dictionary.candidate_count().max(1) as f64,
                zero_mass: 1.0,
                score_unit: ranking_defaults::Q16_SCORE_UNIT,
                length_limit: ranking_defaults::LENGTH_BONUS_CHARACTER_LIMIT,
            };
        };
        let zero_mass = f64::from(minimum) * ranking_defaults::ZERO_WEIGHT_MASS_RATIO;
        Self {
            total_mass: dictionary.total_weight() as f64
                + dictionary.zero_weight_count() as f64 * zero_mass,
            zero_mass,
            score_unit: ranking_defaults::Q16_SCORE_UNIT,
            length_limit: ranking_defaults::LENGTH_BONUS_CHARACTER_LIMIT,
        }
    }

    pub(super) fn score_q16(self, weight: i32) -> i32 {
        let mass = if weight > 0 {
            f64::from(weight)
        } else {
            self.zero_mass
        };
        ((mass / self.total_mass).log2() * f64::from(self.score_unit)).round() as i32
    }

    pub(super) fn add_length_bonus(
        self,
        score_q16: i32,
        text_len: usize,
        bonus_per_character_q16: i32,
    ) -> i32 {
        let extra_characters = text_len
            .saturating_sub(1)
            .min(self.length_limit)
            .min(i32::MAX as usize) as i32;
        score_q16.saturating_add(extra_characters.saturating_mul(bonus_per_character_q16))
    }
}

pub(super) fn entry_score_q16_with_length_bonus(
    weight: i32,
    text: &str,
    bonus_per_character_q16: i32,
    weight_scale: DictionaryWeightScale,
) -> i32 {
    weight_scale.add_length_bonus(
        weight_scale.score_q16(weight),
        yivacy_types::text_unit_len(text),
        bonus_per_character_q16,
    )
}

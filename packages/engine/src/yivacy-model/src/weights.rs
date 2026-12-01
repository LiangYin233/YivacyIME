//! Dictionary frequency normalization and unigram priors.

use yivacy_dict::MemoryDictionary;
use yivacy_rules::ranking_defaults;

/// Corpus-relative unigram prior. Multiplying every positive source weight by
/// the same factor leaves probabilities (including zero-weight smoothing) equal.
#[derive(Clone, Copy)]
pub(super) struct DictionaryWeightScale {
    total_mass: f64,
    zero_mass: f64,
    score_unit: i32,
}

impl Default for DictionaryWeightScale {
    fn default() -> Self {
        Self {
            total_mass: 1.0,
            zero_mass: ranking_defaults::ZERO_WEIGHT_MASS_RATIO,
            score_unit: ranking_defaults::Q16_SCORE_UNIT,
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
            };
        };
        let zero_mass = f64::from(minimum) * ranking_defaults::ZERO_WEIGHT_MASS_RATIO;
        Self {
            total_mass: dictionary.total_weight() as f64
                + dictionary.zero_weight_count() as f64 * zero_mass,
            zero_mass,
            score_unit: ranking_defaults::Q16_SCORE_UNIT,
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
}

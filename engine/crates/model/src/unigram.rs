//! Static corpus-relative word weights shared by analysis, recall, and scoring.

use crate::defaults::ranking_defaults;
use yivacy_dict::MemoryDictionary;

/// Dictionary frequency normalization: a corpus-relative unigram prior.
///
/// Multiplying every positive source weight by the same factor leaves
/// probabilities (including zero-weight smoothing) equal.
#[derive(Clone, Copy)]
pub(crate) struct DictionaryWeightScale {
    total_mass: f64,
    zero_mass: f64,
    learned_reference_mass: f64,
}

impl Default for DictionaryWeightScale {
    fn default() -> Self {
        Self {
            total_mass: 1.0,
            zero_mass: ranking_defaults::ZERO_WEIGHT_MASS_RATIO,
            learned_reference_mass: 1.0,
        }
    }
}

impl DictionaryWeightScale {
    pub(crate) fn new(dictionary: &MemoryDictionary) -> Self {
        let Some(minimum) = dictionary.minimum_positive_weight() else {
            return Self {
                total_mass: dictionary.candidate_count().max(1) as f64,
                zero_mass: 1.0,
                learned_reference_mass: 1.0,
            };
        };
        let zero_mass = f64::from(minimum) * ranking_defaults::ZERO_WEIGHT_MASS_RATIO;
        // `minimum_positive_weight` is `Some` only while `total_weight > 0`, so at
        // least one row carries a positive weight and the divisor cannot be zero.
        let positive_rows = dictionary
            .candidate_count()
            .saturating_sub(dictionary.zero_weight_count());
        Self {
            total_mass: dictionary.total_weight() as f64
                + dictionary.zero_weight_count() as f64 * zero_mass,
            zero_mass,
            learned_reference_mass: dictionary.total_weight() as f64 / positive_rows as f64,
        }
    }

    pub(super) fn score_for_mass(self, mass: f64) -> i32 {
        ((mass / self.total_mass).log2() * f64::from(ranking_defaults::Q16_SCORE_UNIT)).round()
            as i32
    }

    pub(crate) fn score_q16(self, weight: i32) -> i32 {
        let mass = if weight > 0 {
            f64::from(weight)
        } else {
            self.zero_mass
        };
        self.score_for_mass(mass)
    }

    /// Base score for a phrase that exists only in the user's learned layers.
    ///
    /// Anchoring to the mean positive weight rather than the zero-weight floor
    /// puts learned phrases on the same scale as dictionary rows: a learned phrase
    /// used `f` times carries the implicit mass `mean * (1 + f)`, exactly as a
    /// dictionary row of weight `W` used `f` times carries `W * (1 + f)`. Because
    /// the anchor scales with the corpus, the resulting order is invariant under a
    /// uniform rescaling of every source weight.
    pub(crate) fn learned_score_q16(self) -> i32 {
        self.score_for_mass(self.learned_reference_mass)
    }
}

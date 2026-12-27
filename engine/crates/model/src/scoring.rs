//! Dictionary, Octagram, user-context, and penalty scoring with per-query caches.

mod cache;
mod history;

pub(crate) use cache::{
    BUCKET_HAS_ASCII, BUCKET_HAS_MULTI_CHAR, BUCKET_HAS_NON_ASCII, BUCKET_HAS_SINGLE_CHAR,
    BeamEntry, BeamScoreCache, PreparedBeamBucket, PreparedBeamBucketData, PreparedEntryCache,
    PreparedEntryMetadata, StaticRearScores,
};
pub(crate) use history::{
    BeamScoringContext, HistoryRankKey, HistorySnapshot, OctagramHistory, PathScoringContext,
    resolve_initial_octagram_words,
};

use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::unigram::DictionaryWeightScale;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{PreparedOctagramContext, octagram_defaults};
use yivacy_types::{Candidate, CandidateAttribute};

pub(crate) fn entry_shape_flags(text: &str, has_octagram: bool) -> u8 {
    let mut flags = if text.is_ascii() {
        BUCKET_HAS_ASCII
    } else {
        BUCKET_HAS_NON_ASCII
    };
    if has_octagram {
        flags |= if is_single_char(text) {
            BUCKET_HAS_SINGLE_CHAR
        } else {
            BUCKET_HAS_MULTI_CHAR
        };
    }
    flags
}

fn is_single_char(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some() && chars.next().is_none()
}

pub(crate) fn function_word_bonus_q16(text: &str, code: &str, has_octagram: bool) -> i32 {
    match (text, code) {
        ("的" | "地" | "得", "de") | ("了", "le") | ("着", "zhe") | ("过", "guo") => {
            if has_octagram {
                ranking_defaults::OCTAGRAM_FUNCTION_WORD_BONUS_Q16
            } else {
                ranking_defaults::FUNCTION_WORD_BONUS_Q16
            }
        }
        _ => 0,
    }
}

pub(crate) fn raw_boundary_penalty_q16(
    has_octagram: bool,
    edge_count: u16,
    last_word_is_ascii: bool,
    settings: &BeamModelSettings,
) -> i32 {
    if !has_octagram && edge_count == 1 && last_word_is_ascii {
        i32::from(ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS)
            * ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT
    } else {
        segment_boundary_penalty_q16(edge_count, settings)
    }
}

/// Boundary baseline for an Octagram context with no positive collocation support.
pub(crate) fn octagram_miss_boundary_penalty_q16(edge_count: u16, ascii_boundary: bool) -> i32 {
    if edge_count == 0 {
        return 0;
    }
    let units = if ascii_boundary {
        ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS
            .max(ranking_defaults::OCTAGRAM_MISS_BOUNDARY_PENALTY_UNITS)
    } else {
        ranking_defaults::OCTAGRAM_MISS_BOUNDARY_PENALTY_UNITS
    };
    i32::from(units.min(ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS))
        .saturating_mul(ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT)
}

pub(crate) fn segment_boundary_penalty_q16(edge_count: u16, settings: &BeamModelSettings) -> i32 {
    if edge_count == 0 {
        0
    } else {
        i32::from(
            settings
                .boundary_penalty_units()
                .min(ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS),
        )
        .saturating_mul(ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT)
    }
}

/// Applies the same prefix deductions to a recalled row and to its search upper bound.
pub(crate) fn prefix_score_q16(
    score_q16: i32,
    code_len: usize,
    flattened_code_len: usize,
    complete_code_exists: bool,
) -> i32 {
    let score_q16 = score_q16.saturating_sub(ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16);
    if complete_code_exists && code_len > flattened_code_len {
        score_q16.saturating_sub(ranking_defaults::COMPLETE_CODE_EXTENSION_PENALTY_Q16)
    } else {
        score_q16
    }
}

/// Runtime adjustments that bound the score of prefix rows.
pub(crate) struct PrefixScoreBounds {
    pub(crate) context_adjustment_upper_q16: i32,
    pub(crate) flattened_code_len: usize,
    pub(crate) complete_code_exists: bool,
}

impl PrefixScoreBounds {
    pub(crate) fn apply(&self, score: i32, code_len: usize) -> i32 {
        prefix_score_q16(
            score.saturating_add(self.context_adjustment_upper_q16),
            code_len,
            self.flattened_code_len,
            self.complete_code_exists,
        )
    }
}

pub(crate) fn octagram_net_score_q16(raw_score: f64) -> i32 {
    let scaled = (raw_score - octagram_defaults::NON_COLLOCATION_PENALTY)
        * octagram_defaults::Q16_PER_SCORE_POINT;
    if scaled.is_nan() {
        return 0;
    }
    scaled
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

pub(crate) fn candidate_attributes(
    octagram_score_q16: i32,
    permanent_user_entry: bool,
    abbreviation_used: bool,
) -> Vec<CandidateAttribute> {
    let mut attributes = Vec::with_capacity(3);
    if octagram_score_q16 > 0 {
        attributes.push(CandidateAttribute::Gram);
    }
    if permanent_user_entry {
        attributes.push(CandidateAttribute::User);
    }
    if abbreviation_used {
        attributes.push(CandidateAttribute::Abbreviation);
    }
    attributes
}

pub(crate) struct BeamModelSettings {
    pub(crate) weight_scale: DictionaryWeightScale,
    #[cfg(not(test))]
    has_octagram: bool,
    #[cfg(test)]
    pub(crate) user_context_weight_percent: u8,
    #[cfg(test)]
    pub(crate) boundary_penalty_units: u8,
    #[cfg(test)]
    pub(crate) max_edge_entries: usize,
    #[cfg(test)]
    pub(crate) max_octagram_single_syllable_entries: usize,
    #[cfg(test)]
    pub(crate) max_octagram_multi_syllable_entries: usize,
    #[cfg(test)]
    pub(crate) octagram_start_edge_entries: usize,
}

impl BeamModelSettings {
    #[cfg(test)]
    pub(crate) fn for_dictionary(
        dictionary: &MemoryDictionary,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
    ) -> Self {
        Self::new(
            user_context_weight_percent,
            boundary_penalty_units,
            DictionaryWeightScale::new(dictionary),
        )
    }

    pub(crate) fn for_decode(dictionary: &MemoryDictionary, has_octagram: bool) -> Self {
        Self {
            weight_scale: DictionaryWeightScale::new(dictionary),
            #[cfg(not(test))]
            has_octagram,
            #[cfg(test)]
            user_context_weight_percent: ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
            #[cfg(test)]
            boundary_penalty_units: if has_octagram {
                ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS
            } else {
                ranking_defaults::BOUNDARY_PENALTY_UNITS
            },
            #[cfg(test)]
            max_edge_entries: decoder_defaults::MAX_EDGE_ENTRIES,
            #[cfg(test)]
            max_octagram_single_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES,
            #[cfg(test)]
            max_octagram_multi_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES,
            #[cfg(test)]
            octagram_start_edge_entries: decoder_defaults::OCTAGRAM_START_EDGE_ENTRIES,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
        weight_scale: DictionaryWeightScale,
    ) -> Self {
        Self {
            weight_scale,
            user_context_weight_percent,
            boundary_penalty_units,
            max_edge_entries: decoder_defaults::MAX_EDGE_ENTRIES,
            max_octagram_single_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES,
            max_octagram_multi_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES,
            octagram_start_edge_entries: decoder_defaults::OCTAGRAM_START_EDGE_ENTRIES,
        }
    }

    #[cfg(test)]
    pub(crate) fn default_test() -> Self {
        Self::new(
            ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
            ranking_defaults::BOUNDARY_PENALTY_UNITS,
            DictionaryWeightScale::default(),
        )
    }

    pub(crate) fn user_context_weight_percent(&self) -> u8 {
        #[cfg(test)]
        {
            self.user_context_weight_percent
                .min(ranking_defaults::MAX_USER_CONTEXT_WEIGHT_PERCENT)
        }
        #[cfg(not(test))]
        {
            ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT
                .min(ranking_defaults::MAX_USER_CONTEXT_WEIGHT_PERCENT)
        }
    }

    pub(crate) fn boundary_penalty_units(&self) -> u8 {
        #[cfg(test)]
        {
            self.boundary_penalty_units
        }
        #[cfg(not(test))]
        {
            if self.has_octagram {
                ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS
            } else {
                ranking_defaults::BOUNDARY_PENALTY_UNITS
            }
        }
    }

    pub(crate) fn max_edge_entries(&self) -> usize {
        #[cfg(test)]
        {
            self.max_edge_entries
        }
        #[cfg(not(test))]
        {
            decoder_defaults::MAX_EDGE_ENTRIES
        }
    }

    pub(crate) fn max_octagram_single_syllable_entries(&self) -> usize {
        #[cfg(test)]
        {
            self.max_octagram_single_syllable_entries
        }
        #[cfg(not(test))]
        {
            decoder_defaults::MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES
        }
    }

    pub(crate) fn max_octagram_multi_syllable_entries(&self) -> usize {
        #[cfg(test)]
        {
            self.max_octagram_multi_syllable_entries
        }
        #[cfg(not(test))]
        {
            decoder_defaults::MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES
        }
    }

    pub(crate) fn octagram_start_edge_entries(&self) -> usize {
        #[cfg(test)]
        {
            self.octagram_start_edge_entries
        }
        #[cfg(not(test))]
        {
            decoder_defaults::OCTAGRAM_START_EDGE_ENTRIES
        }
    }
}

pub(super) fn weighted_user_score_q16(
    context_score_q16: i32,
    phrase_bonus_q16: i32,
    weight_percent: u8,
) -> i32 {
    let weighted_context = context_score_q16.saturating_mul(i32::from(weight_percent)) / 100;
    weighted_context.saturating_add(phrase_bonus_q16)
}

/// Scores one dictionary `(code, text)` pair against committed session history,
/// which is the root context every beam edge extends from.
pub(crate) fn score_dictionary_text_with_context(
    code: &str,
    text: &str,
    ends_input: bool,
    scoring: &BeamScoringContext<'_>,
    history: Option<&HistorySnapshot>,
    settings: &BeamModelSettings,
    prepared_context: Option<&PreparedOctagramContext>,
) -> (i32, Vec<CandidateAttribute>) {
    let octagram_score = scoring
        .octagram
        .zip(prepared_context)
        .map_or(0, |(model, context)| {
            let word = model.prepare_word(text);
            let raw_score = model.score_prepared_word(context, &word, ends_input);
            octagram_net_score_q16(raw_score)
        });
    let user_score = scoring.user_context.map_or(0, |model| {
        let context_score =
            history.map_or(0, |history| model.score_context_q16(&history.tokens, text));
        weighted_user_score_q16(
            context_score,
            model.phrase_bonus_q16(code, text),
            settings.user_context_weight_percent(),
        )
    });
    (
        user_score.saturating_add(octagram_score),
        candidate_attributes(
            octagram_score,
            scoring
                .user_context
                .is_some_and(|model| model.is_permanent_phrase(code, text)),
            false,
        ),
    )
}

pub(crate) fn apply_incomplete_code_penalty(candidate: &mut Candidate, input_code_len: usize) {
    let uncovered = input_code_len.saturating_sub(usize::from(candidate.consumed_code_len)) as i32;
    let penalty = uncovered.saturating_mul(ranking_defaults::INCOMPLETE_CODE_PENALTY_Q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

#[cfg(test)]
mod tests {
    include!("scoring/tests.rs");
    yivacy_tests!(scoring);
}

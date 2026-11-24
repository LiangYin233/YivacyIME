//! One candidate refresh: a typed code in, a ranked batch out.
//!
//! Recall, analysis, beam decoding, scoring policy and final ranking all live
//! behind [`refresh`]. Callers supply the dictionary, the optional context
//! model, the learning snapshot source, the per-refresh input and one host
//! port for candidate text projection; they never choose the stage order.
//! Per-stage timings are reported alongside the batch when the
//! `benchmark-timings` feature is enabled.

use crate::analysis::{best_segments_with_analysis_settings, SegmentationAnalysis};
use crate::beam::{BeamDecodeEnv, BeamLattice, BeamSearchSettings, BeamStageTimings};
use crate::octagram::OctagramModel;
use crate::ranking::CandidateRanker;
pub use crate::ranking::{CandidateTextProjection, RefreshedCandidate};
use crate::recall::{
    abbreviation_candidates, exact_candidates_and_texts_with_analysis, prefix_candidates,
    prefix_unit_candidates_with_ranking, RecallOptions,
};
use crate::scoring::{BeamScoringContext, PreparedEntryCache};
use crate::timings::CandidateStageTimings;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{can_split_pinyin, canonicalize_code, is_single_vowel_syllable};
use yivacy_rules::EngineParameters;
use yivacy_types::{is_cancelled, LearningSink, LearningToken, Segment, YivacyError};

/// Everything one refresh needs from its caller.
pub struct CandidateInput<'a> {
    pub code: &'a str,
    /// Up to two committed learning tokens, most recent last.
    pub context: &'a [LearningToken],
    /// Trailing committed text from earlier commits in this session, fed only to Octagram.
    pub octagram_context: &'a str,
    /// Display width already consumed by committed selections, in UTF-16 units.
    pub prior_utf16_len: usize,
    /// Character count already consumed by committed selections.
    pub prior_char_len: usize,
    pub parameters: &'a Arc<EngineParameters>,
    pub previous_analysis: Option<&'a SegmentationAnalysis>,
    pub include_segments: bool,
    pub cancellation: Option<&'a AtomicBool>,
}

/// A finished refresh.
pub struct CandidateOutput {
    pub analysis: SegmentationAnalysis,
    pub segments: Vec<Segment>,
    pub candidates: Vec<RefreshedCandidate>,
    pub timings: CandidateStageTimings,
}

/// Finalized segments and candidates produced for one refresh.
struct RankedBatch {
    segments: Vec<Segment>,
    candidates: Vec<RefreshedCandidate>,
}

/// Returns whether the code can only ever resolve to one terminal vowel.
fn is_single_final_query(code: &str, canonical_code: &str) -> bool {
    !code.contains('\'') && is_single_vowel_syllable(canonical_code)
}

/// Rewrites u/v aliases per apostrophe-separated segment, only where the
/// result is a valid pinyin spelling (so `bluetooth` is never altered).
fn canonicalize_query_code(code: &str) -> String {
    let mut result = String::with_capacity(code.len());
    for (index, segment) in code.split('\'').enumerate() {
        if index > 0 {
            result.push('\'');
        }
        let candidate = canonicalize_code(segment);
        if candidate != segment && can_split_pinyin(&candidate) {
            result.push_str(&candidate);
        } else {
            result.push_str(segment);
        }
    }
    result
}

struct RefreshServices<'a> {
    dictionary: &'a MemoryDictionary,
    octagram: Option<&'a OctagramModel>,
    learning: Option<&'a dyn LearningSink>,
    projection: &'a dyn CandidateTextProjection,
}

/// Runs one complete candidate refresh.
pub fn refresh(
    dictionary: &MemoryDictionary,
    octagram: Option<&OctagramModel>,
    learning: Option<&dyn LearningSink>,
    input: &CandidateInput<'_>,
    projection: &dyn CandidateTextProjection,
) -> Result<Option<CandidateOutput>, YivacyError> {
    if is_cancelled(input.cancellation) {
        return Ok(None);
    }
    let code = input.code;
    let canonical_code = canonicalize_query_code(code);
    let single_final_query = is_single_final_query(code, &canonical_code);
    let per_syllable_edits = input
        .parameters
        .pinyin
        .max_correction_edits
        .min(input.parameters.pinyin.correction_edit_limit);
    let correction_edits = if single_final_query {
        0
    } else {
        per_syllable_edits
    };
    let mut timings = CandidateStageTimings::default();
    let Some(analysis) = yivacy_rules::measure_stage!(&mut timings, analysis_ns, {
        SegmentationAnalysis::new_incremental(
            dictionary,
            code,
            correction_edits,
            input.previous_analysis,
            Arc::clone(input.parameters),
            input.cancellation,
        )
    }) else {
        return Ok(None);
    };
    let services = RefreshServices {
        dictionary,
        octagram,
        learning,
        projection,
    };
    let Some(ranked) = rank_candidates(
        services,
        input,
        &canonical_code,
        single_final_query,
        &analysis,
        &mut timings,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(CandidateOutput {
        analysis,
        segments: ranked.segments,
        candidates: ranked.candidates,
        timings,
    }))
}

fn rank_candidates(
    services: RefreshServices<'_>,
    input: &CandidateInput<'_>,
    canonical_code: &str,
    single_final_query: bool,
    analysis: &SegmentationAnalysis,
    timings: &mut CandidateStageTimings,
) -> Result<Option<RankedBatch>, YivacyError> {
    let RefreshServices {
        dictionary,
        octagram,
        learning,
        projection,
    } = services;
    let code = input.code;
    let cancellation = input.cancellation;
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let parameters = input.parameters;
    let mut segments = if input.include_segments {
        let Some(segments) = yivacy_rules::measure_stage!(&mut *timings, segments_ns, {
            best_segments_with_analysis_settings(
                dictionary,
                analysis,
                parameters.ranking.boundary_penalty_units,
                cancellation,
            )?
        }) else {
            return Ok(None);
        };
        segments
    } else {
        Vec::new()
    };
    let user_context_snapshot = learning.and_then(|sink| sink.context_score_snapshot());
    let user_context_for_ranking = user_context_snapshot
        .as_deref()
        .filter(|snapshot| snapshot.has_ranking_data());
    let multi_syllable_query =
        code.contains('\'') || analysis.pinyin_graph.has_multi_syllable_path();
    let beam_boundary_penalty_units = if octagram.is_some() {
        parameters.ranking.octagram_boundary_penalty_units
    } else {
        parameters.ranking.boundary_penalty_units
    };
    let beam_settings = BeamSearchSettings::new(
        parameters.decoder.beam_width,
        if analysis.correction_graph.is_none() {
            parameters.decoder.max_word_candidates
        } else {
            parameters.decoder.max_word_candidates + parameters.decoder.max_correction_candidates
        },
    )
    .with_context_settings(
        parameters.ranking.user_context_weight_percent,
        beam_boundary_penalty_units,
        parameters.decoder.paths_per_context,
    );
    let beam_model_settings = beam_settings.model_settings(dictionary, Arc::clone(parameters));
    let scoring = BeamScoringContext {
        octagram,
        initial_context: input.context,
        octagram_context: input.octagram_context,
        user_context: user_context_for_ranking,
    };
    let mut ranker = CandidateRanker::new(
        dictionary,
        analysis,
        &beam_model_settings,
        scoring,
        canonical_code,
        multi_syllable_query,
        single_final_query,
    );

    let Some((exact_candidates, direct_texts)) =
        yivacy_rules::measure_stage!(&mut *timings, exact_candidates_ns, {
            exact_candidates_and_texts_with_analysis(
                dictionary,
                analysis,
                parameters.decoder.max_word_candidates,
                |candidate| {
                    ranker.score_dictionary_candidate(candidate, cancellation);
                },
                cancellation,
            )
        })
    else {
        return Ok(None);
    };
    ranker.set_exact_results(exact_candidates, direct_texts);

    let mut prepared_entries = PreparedEntryCache::default();
    let mut beam_timings = BeamStageTimings::default();
    let decoded_sentences = yivacy_rules::measure_stage!(&mut *timings, decode_beam_ns, {
        BeamLattice::decode(
            BeamDecodeEnv {
                dictionary,
                settings: &beam_model_settings,
                scoring: &scoring,
                cancellation,
            },
            analysis,
            beam_settings,
            &mut prepared_entries,
            &mut beam_timings,
        )
    });
    yivacy_rules::measure_stage!(&mut *timings, cleanup_ns, {
        drop(prepared_entries);
    });
    #[cfg(feature = "benchmark-timings")]
    {
        timings.beam = beam_timings;
    }
    let Some(decoded_sentences) = decoded_sentences else {
        return Ok(None);
    };
    ranker.merge_beam_results(decoded_sentences, timings);

    if !single_final_query || user_context_for_ranking.is_some() {
        let Some(abbreviations) = yivacy_rules::measure_stage!(&mut *timings, abbreviation_ns, {
            abbreviation_candidates(
                dictionary,
                code,
                analysis.spelling_rules(),
                RecallOptions {
                    parameters,
                    limit: parameters.decoder.max_prefix_entries,
                    excluded_texts: Some(ranker.direct_texts()),
                    cancellation,
                },
                |candidate| {
                    #[cfg(feature = "benchmark-timings")]
                    {
                        timings.abbreviation_rows_scored += 1;
                    }
                    ranker.score_dictionary_candidate(candidate, cancellation);
                },
            )
        }) else {
            return Ok(None);
        };
        ranker.record_abbreviations(abbreviations);

        let Some(prefixes) = yivacy_rules::measure_stage!(&mut *timings, prefix_recall_ns, {
            let bounds = ranker.prefix_score_bounds();
            prefix_candidates(
                dictionary,
                analysis.code(),
                RecallOptions {
                    parameters,
                    limit: parameters.decoder.max_prefix_entries,
                    excluded_texts: Some(ranker.direct_texts()),
                    cancellation,
                },
                bounds,
                |candidate| {
                    #[cfg(feature = "benchmark-timings")]
                    {
                        timings.prefix_rows_scored += 1;
                    }
                    ranker.score_prefix_candidate(candidate, cancellation);
                },
            )
        }) else {
            return Ok(None);
        };
        ranker.record_prefixes(prefixes);
    }
    ranker.finish_supplemental_candidates();

    if !ranker.is_single_syllable_query() {
        let Some(candidates) =
            yivacy_rules::measure_stage!(&mut *timings, prefix_unit_candidates_ns, {
                prefix_unit_candidates_with_ranking(
                    dictionary,
                    analysis,
                    parameters.decoder.max_partial_word_candidates,
                    |candidate| {
                        ranker.score_dictionary_candidate(candidate, cancellation);
                    },
                    cancellation,
                )
            })
        else {
            return Ok(None);
        };
        ranker.record_partial_candidates(candidates);
    }

    let Some(finalized) = ranker.finalize(
        projection,
        input.prior_utf16_len,
        input.prior_char_len,
        &mut segments,
        cancellation,
        timings,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(RankedBatch {
        segments,
        candidates: finalized,
    }))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(refresh);
}

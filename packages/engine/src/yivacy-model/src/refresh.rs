//! One candidate refresh: a typed code in, a ranked batch out.
//!
//! Recall, analysis, beam decoding, scoring policy and final ranking all live
//! behind [`refresh`]. Callers supply the dictionary, the optional context
//! model, the learning snapshot source, the per-refresh input and one host
//! port for candidate text projection; they never choose the stage order.
//! Per-stage timings are reported alongside the batch when the
//! `benchmark-timings` feature is enabled.

use crate::analysis::SegmentationAnalysis;
use crate::beam::{
    BeamDecodeEnv, BeamLattice, BeamPrefixCache, BeamSearchSettings, BeamStageTimings,
};
use crate::ranking::CandidateRanker;
pub use crate::ranking::{CandidateTextProjection, RefreshedCandidate};
use crate::recall::{
    abbreviation_candidates, exact_candidates_and_texts_with_analysis, prefix_candidates,
    prefix_unit_candidates_with_ranking, RecallOptions,
};
use crate::scoring::BeamScoringContext;
use crate::timings::CandidateStageTimings;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{NeuralReranker, OctagramModel};
use yivacy_pinyin::{can_split_pinyin, canonicalize_code, is_single_vowel_syllable};
use yivacy_rules::{decoder_defaults, ranking_defaults, EngineParameters, PinyinParameters};
use yivacy_types::{is_cancelled, LearningSink, LearningToken, YivacyError};

/// Everything one refresh needs from its caller.
pub struct CandidateInput<'a> {
    pub code: &'a str,
    /// Up to two committed learning tokens, most recent last.
    pub context: &'a [LearningToken],
    /// Trailing committed text from earlier commits in this session, fed only to Octagram.
    pub octagram_context: &'a str,
    /// Trailing committed text used to condition neural reranking on the left context.
    pub reranker_context: &'a str,
    /// Display width already consumed by committed selections, in UTF-16 units.
    pub prior_utf16_len: usize,
    pub parameters: &'a Arc<EngineParameters>,
    pub previous_cache: Option<&'a RefreshCache>,
    pub cancellation: Option<&'a AtomicBool>,
}

/// Incremental analysis and decoding state from a completed refresh.
pub struct RefreshCache {
    pub(super) analysis: SegmentationAnalysis,
    beam: Option<BeamPrefixCache>,
}

/// A finished refresh.
pub struct CandidateOutput {
    pub cache: RefreshCache,
    pub candidates: Vec<RefreshedCandidate>,
    pub timings: CandidateStageTimings,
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
    reranker: Option<&'a NeuralReranker>,
    learning: Option<&'a dyn LearningSink>,
    projection: &'a dyn CandidateTextProjection,
}

/// Runs one complete candidate refresh.
pub fn refresh(
    dictionary: &MemoryDictionary,
    octagram: Option<&OctagramModel>,
    reranker: Option<&NeuralReranker>,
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
        .min(PinyinParameters::CORRECTION_EDIT_LIMIT);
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
            input.previous_cache.map(|cache| &cache.analysis),
            Arc::clone(input.parameters),
            input.cancellation,
        )
    }) else {
        return Ok(None);
    };
    let services = RefreshServices {
        dictionary,
        octagram,
        reranker,
        learning,
        projection,
    };
    let Some((candidates, beam_cache)) = rank_candidates(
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
        cache: RefreshCache {
            analysis,
            beam: beam_cache,
        },
        candidates,
        timings,
    }))
}

type RankedCandidateBatch = (Vec<RefreshedCandidate>, Option<BeamPrefixCache>);

fn rank_candidates(
    services: RefreshServices<'_>,
    input: &CandidateInput<'_>,
    canonical_code: &str,
    single_final_query: bool,
    analysis: &SegmentationAnalysis,
    timings: &mut CandidateStageTimings,
) -> Result<Option<RankedCandidateBatch>, YivacyError> {
    let RefreshServices {
        dictionary,
        octagram,
        reranker,
        learning,
        projection,
    } = services;
    let code = input.code;
    let cancellation = input.cancellation;
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let user_context_snapshot = learning.and_then(|sink| sink.context_score_snapshot());
    let user_context_for_ranking = user_context_snapshot
        .as_deref()
        .filter(|snapshot| snapshot.has_ranking_data());
    let beam_boundary_penalty_units = if octagram.is_some() {
        ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS
    } else {
        ranking_defaults::BOUNDARY_PENALTY_UNITS
    };
    let beam_settings = BeamSearchSettings::new(
        decoder_defaults::BEAM_WIDTH,
        if analysis.correction_graph.is_none() {
            decoder_defaults::MAX_BEAM_CANDIDATES
        } else {
            decoder_defaults::MAX_BEAM_CANDIDATES + decoder_defaults::MAX_CORRECTION_CANDIDATES
        },
    )
    .with_context_settings(
        ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
        beam_boundary_penalty_units,
        decoder_defaults::PATHS_PER_CONTEXT,
    );
    let beam_model_settings = beam_settings.model_settings(dictionary);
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
        reranker.map(|model| crate::ranking::RerankerBinding {
            model,
            params: input.parameters.reranker,
            context: input.reranker_context,
        }),
        canonical_code,
        single_final_query,
    );

    let Some((exact_candidates, direct_texts)) =
        yivacy_rules::measure_stage!(&mut *timings, exact_candidates_ns, {
            exact_candidates_and_texts_with_analysis(
                dictionary,
                analysis,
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

    let mut beam_timings = BeamStageTimings::default();
    let decoded = yivacy_rules::measure_stage!(&mut *timings, decode_beam_ns, {
        BeamLattice::decode(
            BeamDecodeEnv {
                dictionary,
                settings: &beam_model_settings,
                scoring: &scoring,
                cancellation,
            },
            analysis,
            beam_settings,
            input.previous_cache.and_then(|cache| cache.beam.as_ref()),
            &mut beam_timings,
        )
    });
    #[cfg(feature = "benchmark-timings")]
    {
        timings.beam = beam_timings;
    }
    let Some((decoded_sentences, beam_cache)) = decoded else {
        return Ok(None);
    };
    ranker.merge_beam_results(decoded_sentences, timings);

    if !single_final_query || user_context_for_ranking.is_some() {
        let skip_full_spelling_abbreviations = analysis.full_spelling_coverage
            && code.len() > decoder_defaults::MAX_FULL_SPELLING_ABBREVIATION_LEN;
        let has_ranking_context = ranker.has_ranking_context();
        if !skip_full_spelling_abbreviations {
            let Some(abbreviations) =
                yivacy_rules::measure_stage!(&mut *timings, abbreviation_ns, {
                    abbreviation_candidates(
                        dictionary,
                        code,
                        analysis.spelling_rules(),
                        RecallOptions {
                            limit: decoder_defaults::MAX_PREFIX_ENTRIES,
                            excluded_texts: Some(ranker.direct_texts()),
                            has_context: has_ranking_context,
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
                })
            else {
                return Ok(None);
            };
            ranker.record_abbreviations(abbreviations);
        }

        if !analysis.full_spelling_coverage || ranker.is_single_syllable_query() {
            let Some(prefixes) = yivacy_rules::measure_stage!(&mut *timings, prefix_recall_ns, {
                let bounds = ranker.prefix_score_bounds();
                prefix_candidates(
                    dictionary,
                    analysis.code(),
                    RecallOptions {
                        limit: decoder_defaults::MAX_PREFIX_ENTRIES,
                        excluded_texts: Some(ranker.direct_texts()),
                        has_context: has_ranking_context,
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
    }
    ranker.finish_supplemental_candidates();

    if !ranker.is_single_syllable_query() {
        let has_ranking_context = ranker.has_ranking_context();
        let Some(candidates) =
            yivacy_rules::measure_stage!(&mut *timings, prefix_unit_candidates_ns, {
                prefix_unit_candidates_with_ranking(
                    dictionary,
                    analysis,
                    decoder_defaults::MAX_PARTIAL_WORD_CANDIDATES,
                    has_ranking_context,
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

    let Some(finalized) =
        ranker.finalize(projection, input.prior_utf16_len, cancellation, timings)?
    else {
        return Ok(None);
    };
    Ok(Some((finalized, beam_cache)))
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(refresh);
}

//! One candidate refresh: a typed code in, a ranked batch out.
//!
//! Recall, analysis, beam decoding, scoring policy and final ranking all live
//! behind [`refresh`]. Callers supply the dictionary, the optional context
//! model, the learning snapshot source, the per-refresh input and one host
//! port for candidate text projection; they never choose the stage order.
//! Per-stage timings are reported alongside the batch when the
//! `benchmark-timings` feature is enabled.

use crate::DictionaryReranker;
use crate::analysis::SegmentationAnalysis;
use crate::beam::{
    BeamDecodeEnv, BeamLattice, BeamPrefixCache, BeamSearchSettings, BeamStageTimings,
};
use crate::ranking::CandidateRanker;
#[cfg(feature = "evaluation-diagnostics")]
use crate::ranking::diagnostics;
use crate::recall::{
    RecallOptions, abbreviation_candidates, exact_candidates_and_texts_with_analysis,
    prefix_candidates, prefix_unit_candidates_with_ranking,
};
use crate::scoring::{BeamModelSettings, BeamScoringContext};
use crate::timings::CandidateStageTimings;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{CharLogitsCache, OctagramModel, TextScoringContext};
use yivacy_pinyin::{can_split_pinyin, canonicalize_code, is_single_vowel_syllable};
use yivacy_rules::{
    EngineParameters, PinyinParameters, cache_defaults, decoder_defaults, ranking_defaults,
};
use yivacy_types::{
    Candidate, CandidateMetadata, ContextScoreSnapshot, LearningToken, YivacyError, is_cancelled,
};

/// Everything one refresh needs from its caller.
pub struct CandidateInput<'a> {
    pub code: &'a str,
    /// Up to two committed learning tokens, most recent last.
    pub context: &'a [LearningToken],
    /// Trailing committed text from earlier commits in this session, fed only to Octagram.
    pub octagram_context: &'a str,
    /// Last committed dictionary word in the same sentence, fed only to user learning context.
    pub user_context_word: Option<&'a str>,
    /// Trailing committed text used to condition neural reranking on the left context.
    pub reranker_context: TextScoringContext<&'a str>,
    /// Optional caller-owned cache for single-character logits, scoped to one session.
    pub char_logits_cache: Option<&'a CharLogitsCache>,
    /// Display width already consumed by committed selections, in UTF-16 units.
    pub prior_utf16_len: usize,
    pub parameters: &'a Arc<EngineParameters>,
    pub previous_cache: Option<&'a RefreshCache>,
    pub cancellation: Option<&'a AtomicBool>,
}

/// Incremental analysis and decoding state from a completed refresh.
pub struct RefreshCache {
    analysis_history: Vec<Arc<SegmentationAnalysis>>,
    beam: Option<BeamPrefixCache>,
}

impl RefreshCache {
    #[cfg(test)]
    pub(super) fn analysis(&self) -> &Arc<SegmentationAnalysis> {
        &self.analysis_history[0]
    }
    fn find_exact_analysis(
        &self,
        dictionary: &MemoryDictionary,
        code: &str,
        correction_edits: u8,
        parameters: &Arc<EngineParameters>,
    ) -> Option<Arc<SegmentationAnalysis>> {
        self.analysis_history
            .iter()
            .find(|analysis| {
                analysis.matches_request(
                    dictionary,
                    code,
                    correction_edits,
                    parameters,
                    decoder_defaults::MAX_SEGMENT_EDGES,
                )
            })
            .cloned()
    }

    fn best_previous_analysis(
        &self,
        dictionary: &MemoryDictionary,
        code: &str,
        parameters: &Arc<EngineParameters>,
    ) -> Option<&SegmentationAnalysis> {
        let mut best: Option<(&SegmentationAnalysis, usize)> = None;
        for candidate in &self.analysis_history {
            if !candidate.compatible_with(dictionary, parameters) {
                continue;
            }
            let common = candidate
                .code()
                .chars()
                .zip(code.chars())
                .take_while(|(left, right)| left == right)
                .count();
            if best.is_none_or(|(_, best_common)| common > best_common) {
                best = Some((candidate.as_ref(), common));
            }
        }
        best.map(|(analysis, _)| analysis)
    }

    fn next_analysis_history(
        previous: Option<&Self>,
        dictionary: &MemoryDictionary,
        parameters: &Arc<EngineParameters>,
        analysis: Arc<SegmentationAnalysis>,
    ) -> Vec<Arc<SegmentationAnalysis>> {
        let mut history = Vec::with_capacity(cache_defaults::MAX_ANALYSIS_SNAPSHOTS);
        let head = Arc::clone(&analysis);
        let new_code = head.code();
        history.push(analysis);
        if let Some(prev) = previous {
            for existing in &prev.analysis_history {
                if history.len() >= cache_defaults::MAX_ANALYSIS_SNAPSHOTS {
                    break;
                }
                if !existing.compatible_with(dictionary, parameters) || existing.code() == new_code
                {
                    continue;
                }
                history.push(Arc::clone(existing));
            }
        }
        history
    }
}

/// A finished refresh.
pub struct CandidateOutput {
    pub cache: RefreshCache,
    pub candidates: Vec<(Candidate, CandidateMetadata)>,
    pub timings: CandidateStageTimings,
}

/// Runs one complete candidate refresh.
pub fn refresh(
    dictionary: &MemoryDictionary,
    octagram: Option<&OctagramModel>,
    reranker: Option<&DictionaryReranker>,
    user_context: Option<&dyn ContextScoreSnapshot>,
    input: &CandidateInput<'_>,
    projection: Option<&dyn Fn(&str) -> String>,
) -> Result<Option<CandidateOutput>, YivacyError> {
    let cancellation = input.cancellation;
    if is_cancelled(cancellation) {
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
        if let Some(exact) = input.previous_cache.and_then(|cache| {
            cache.find_exact_analysis(dictionary, code, correction_edits, input.parameters)
        }) {
            Some(exact)
        } else {
            let previous_analysis = input
                .previous_cache
                .and_then(|cache| cache.best_previous_analysis(dictionary, code, input.parameters));
            SegmentationAnalysis::new_incremental(
                dictionary,
                code,
                correction_edits,
                previous_analysis,
                Arc::clone(input.parameters),
                cancellation,
            )
            .map(Arc::new)
        }
    }) else {
        return Ok(None);
    };

    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let user_context_for_ranking = user_context.filter(|snapshot| snapshot.has_ranking_data());
    let beam_boundary_penalty_units = if octagram.is_some() {
        ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS
    } else {
        ranking_defaults::BOUNDARY_PENALTY_UNITS
    };
    let beam_settings = BeamSearchSettings::new(
        decoder_defaults::beam_width_for_code_len(analysis.code().chars().count()),
        if analysis.correction_graph.is_none() {
            decoder_defaults::MAX_BEAM_CANDIDATES
        } else {
            decoder_defaults::MAX_BEAM_CANDIDATES + decoder_defaults::MAX_BEAM_CORRECTION_CANDIDATES
        },
    );
    let beam_model_settings = BeamModelSettings::for_dictionary(
        dictionary,
        ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
        beam_boundary_penalty_units,
    );
    let scoring = BeamScoringContext {
        octagram,
        initial_context: input.context,
        octagram_context: input.octagram_context,
        user_context: user_context_for_ranking,
        user_context_word: input.user_context_word,
    };
    let ranker = CandidateRanker::new(
        dictionary,
        &analysis,
        &beam_model_settings,
        scoring,
        reranker.map(|model| crate::ranking::RerankerBinding {
            model,
            params: input.parameters.reranker,
            context: input.reranker_context,
            char_logits_cache: input.char_logits_cache,
        }),
        &canonical_code,
        single_final_query,
    );

    // Exact texts and the presence of a complete match guide supplemental recall.
    let Some((mut pool, direct_texts)) =
        yivacy_rules::measure_stage!(&mut timings, exact_candidates_ns, {
            exact_candidates_and_texts_with_analysis(
                dictionary,
                &analysis,
                |candidate| {
                    ranker.score_dictionary_candidate(candidate, cancellation);
                },
                cancellation,
            )
        })
    else {
        return Ok(None);
    };
    #[cfg(feature = "evaluation-diagnostics")]
    diagnostics::stage("exact_candidates", pool.iter());
    ranker.preserve_lookup_codes(&mut pool);
    let ranker = ranker.with_exact_matches(&pool, direct_texts);

    let mut beam_timings = BeamStageTimings::default();
    let decoded = yivacy_rules::measure_stage!(&mut timings, decode_beam_ns, {
        BeamLattice::decode(
            BeamDecodeEnv {
                dictionary,
                settings: &beam_model_settings,
                scoring: &scoring,
                cancellation,
            },
            &analysis,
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
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    #[cfg(feature = "evaluation-diagnostics")]
    diagnostics::stage("beam_decoded", decoded_sentences.iter());
    ranker.merge_beam_results(&mut pool, decoded_sentences, &mut timings);

    let allow_supplemental = !single_final_query || user_context_for_ranking.is_some();
    let long_full_spelling = analysis.full_spelling_coverage
        && code.len() > decoder_defaults::MAX_FULL_SPELLING_ABBREVIATION_LEN;
    let has_ranking_context = ranker.has_ranking_context();
    let single_syllable_query = ranker.is_single_syllable_query();
    let recall_options = || RecallOptions {
        limit: decoder_defaults::MAX_PREFIX_ENTRIES,
        excluded_texts: Some(ranker.direct_texts()),
        has_context: has_ranking_context,
        cancellation,
    };
    if allow_supplemental && !long_full_spelling {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let Some(mut abbreviations) =
            yivacy_rules::measure_stage!(&mut timings, abbreviation_ns, {
                abbreviation_candidates(
                    dictionary,
                    code,
                    analysis.spelling_rules(),
                    recall_options(),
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
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("abbreviation_candidates", abbreviations.iter());
        ranker.preserve_lookup_codes(&mut abbreviations);
        pool.extend(abbreviations);
    }

    if allow_supplemental && (!analysis.full_spelling_coverage || single_syllable_query) {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let Some(mut prefixes) = yivacy_rules::measure_stage!(&mut timings, prefix_recall_ns, {
            let bounds = ranker.prefix_score_bounds();
            prefix_candidates(
                dictionary,
                analysis.code(),
                recall_options(),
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
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("prefix_candidates", prefixes.iter());
        ranker.mark_prefix_completions(&mut prefixes);
        pool.extend(prefixes);
    }
    ranker.finish_supplemental_candidates(&mut pool);

    // Leading selections are separate from whole-query prefix completions.
    if !single_syllable_query {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let Some(candidates) =
            yivacy_rules::measure_stage!(&mut timings, prefix_unit_candidates_ns, {
                prefix_unit_candidates_with_ranking(
                    dictionary,
                    &analysis,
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
        pool.extend(candidates);
    }

    #[cfg(feature = "evaluation-diagnostics")]
    diagnostics::stage("assembled", pool.iter());
    let Some(candidates) = ranker.finalize(
        pool,
        projection,
        input.prior_utf16_len,
        cancellation,
        &mut timings,
    ) else {
        return Ok(None);
    };
    let analysis_history = RefreshCache::next_analysis_history(
        input.previous_cache,
        dictionary,
        input.parameters,
        Arc::clone(&analysis),
    );
    Ok(Some(CandidateOutput {
        cache: RefreshCache {
            analysis_history,
            beam: beam_cache,
        },
        candidates,
        timings,
    }))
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

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(refresh);
}

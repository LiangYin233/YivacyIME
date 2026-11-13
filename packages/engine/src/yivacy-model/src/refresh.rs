//! One candidate refresh: a typed code in, a ranked batch out.
//!
//! Recall, analysis, beam decoding, scoring policy and final ranking all live
//! behind [`refresh`]. Callers supply the dictionary, the optional context
//! model, the learning snapshot source, the per-refresh input and one host
//! port for candidate text projection; they never choose the stage order.
//! Per-stage timings are reported alongside the batch when the
//! `benchmark-timings` feature is enabled.

use crate::analysis::{
    best_segments_with_analysis_settings, is_cancelled, CandidateMatchKind, SegmentationAnalysis,
};
use crate::beam::{beam_candidates_with_analysis_and_cache, BeamSearchSettings, BeamStageTimings};
use crate::beam_scoring::{BeamModelSettings, PreparedEntryCache};
use crate::octagram::OctagramModel;
use crate::ranking::{
    apply_dictionary_context_rank, apply_incomplete_code_penalty,
    apply_multi_syllable_length_discount, apply_prefix_penalties,
    candidate_has_learning_preference, cap_supplemental_score, merge_decoded_beam_results,
    rank_final_candidates, CandidateRankingContext, DecodedPaths, DictionaryContextRanks,
};
use crate::recall::{
    abbreviation_candidates, exact_candidates_and_texts_with_analysis, prefix_candidates,
    prefix_unit_candidates_with_ranking, PrefixScoreBounds,
};
use crate::timings::CandidateStageTimings;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{
    canonicalize_code, has_multi_syllable_path, is_single_vowel_syllable, split_pinyin,
};
use yivacy_rules::EngineParameters;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, LearningSink, LearningToken, Segment,
    YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

/// Everything one refresh needs from its caller.
pub struct CandidateInput<'a> {
    pub code: &'a str,
    /// Up to two committed learning tokens, most recent last.
    pub context: &'a [LearningToken],
    /// Display width already consumed by committed selections, in UTF-16 units.
    pub prior_utf16_len: usize,
    /// Character count already consumed by committed selections.
    pub prior_char_len: usize,
    pub parameters: &'a Arc<EngineParameters>,
    pub previous_analysis: Option<&'a SegmentationAnalysis>,
    pub cancellation: Option<&'a AtomicBool>,
}

/// One candidate with the learning data resolved for it.
pub struct RefreshedCandidate {
    /// The display text and score this candidate is ranked by.
    pub candidate: Candidate,
    /// The dictionary text before text projection.
    pub canonical_text: String,
    pub token_path: Vec<LearningToken>,
}

/// A finished refresh.
pub struct CandidateOutput {
    pub analysis: SegmentationAnalysis,
    pub segments: Vec<Segment>,
    pub candidates: Vec<RefreshedCandidate>,
    pub timings: CandidateStageTimings,
}

/// A ranked refresh before identifiers and presentation supplements are added.
struct RankedBatch {
    segments: Vec<Segment>,
    candidates: Vec<RefreshedCandidate>,
}

/// Host projection applied to dictionary text before display.
pub trait CandidateTextProjection {
    fn project(&self, text: &str) -> String;
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AuthoritativeReading {
    None,
    Unique(u32),
    Ambiguous,
}

#[derive(Clone, Copy)]
struct BucketRowState {
    reading: AuthoritativeReading,
    best_kind: Option<CandidateMatchKind>,
}

struct ReadingBucket<'a> {
    distinct_readings: Vec<Arc<[String]>>,
    rows: HashMap<&'a str, BucketRowState>,
    has_match_kinds: bool,
}

/// Resolves match classifications and authoritative readings once per homophone
/// bucket during a refresh.
struct CandidateReadingCache<'a> {
    dictionary: &'a MemoryDictionary,
    buckets: HashMap<String, ReadingBucket<'a>>,
    #[cfg(feature = "benchmark-timings")]
    bucket_scans: u64,
    #[cfg(feature = "benchmark-timings")]
    rows_scanned: u64,
}

impl<'a> CandidateReadingCache<'a> {
    fn new(dictionary: &'a MemoryDictionary) -> Self {
        Self {
            dictionary,
            buckets: HashMap::new(),
            #[cfg(feature = "benchmark-timings")]
            bucket_scans: 0,
            #[cfg(feature = "benchmark-timings")]
            rows_scanned: 0,
        }
    }

    fn ensure_bucket(
        &mut self,
        code: &str,
        analysis: Option<&SegmentationAnalysis>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<&ReadingBucket<'a>> {
        let needs_scan = match self.buckets.get(code) {
            Some(bucket) => analysis.is_some() && !bucket.has_match_kinds,
            None => true,
        };
        if needs_scan {
            let fallback = analysis.map(|analysis| analysis.code_match_kind(code));
            let mut distinct_readings: Vec<Arc<[String]>> = Vec::new();
            let mut last_reading: Option<(u32, Option<CandidateMatchKind>)> = None;
            let mut rows = HashMap::<&'a str, BucketRowState>::new();
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_scans += 1;
            }
            for entry in self.dictionary.lookup(code, usize::MAX) {
                if is_cancelled(cancellation) {
                    return None;
                }
                #[cfg(feature = "benchmark-timings")]
                {
                    self.rows_scanned += 1;
                }
                let (reading_idx, kind) = if entry.reading_is_authoritative() {
                    let (idx, kind) = match last_reading {
                        Some((prev_idx, prev_kind))
                            if entry.syllables().eq(distinct_readings[prev_idx as usize]
                                .iter()
                                .map(String::as_str)) =>
                        {
                            (prev_idx, prev_kind)
                        }
                        _ => {
                            let syllables: Vec<String> =
                                entry.syllables().map(str::to_owned).collect();
                            let idx = distinct_readings
                                .iter()
                                .position(|existing| existing.as_ref() == syllables.as_slice())
                                .unwrap_or_else(|| {
                                    let idx = distinct_readings.len();
                                    distinct_readings.push(syllables.into());
                                    idx
                                }) as u32;
                            let kind = analysis.and_then(|analysis| {
                                analysis.reading_match_kind(&distinct_readings[idx as usize])
                            });
                            last_reading = Some((idx, kind));
                            (idx, kind)
                        }
                    };
                    (Some(idx), kind)
                } else {
                    let Some(fallback) = fallback else {
                        continue;
                    };
                    (
                        None,
                        (fallback == CandidateMatchKind::FullSpelling)
                            .then_some(CandidateMatchKind::FullSpelling),
                    )
                };
                rows.entry(entry.text())
                    .and_modify(|state| {
                        if let Some(idx) = reading_idx {
                            state.reading = match state.reading {
                                AuthoritativeReading::None => AuthoritativeReading::Unique(idx),
                                AuthoritativeReading::Unique(existing) if existing != idx => {
                                    AuthoritativeReading::Ambiguous
                                }
                                other => other,
                            };
                        }
                        if state.best_kind != Some(CandidateMatchKind::FullSpelling)
                            && kind.is_some()
                        {
                            state.best_kind = kind;
                        }
                    })
                    .or_insert(BucketRowState {
                        reading: reading_idx
                            .map_or(AuthoritativeReading::None, AuthoritativeReading::Unique),
                        best_kind: kind,
                    });
            }
            self.buckets.insert(
                code.to_owned(),
                ReadingBucket {
                    distinct_readings,
                    rows,
                    has_match_kinds: analysis.is_some(),
                },
            );
        }
        self.buckets.get(code)
    }

    fn match_kind(
        &mut self,
        analysis: &SegmentationAnalysis,
        code: &str,
        text: &str,
    ) -> CandidateMatchKind {
        let fallback = analysis.code_match_kind(code);
        self.ensure_bucket(code, Some(analysis), None)
            .and_then(|bucket| bucket.rows.get(text))
            .and_then(|state| state.best_kind)
            .unwrap_or(fallback)
    }

    fn path_with_code(
        &mut self,
        candidate: &Candidate,
        code: &str,
        text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if candidate.source != CandidateSource::Dictionary
            || candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
        {
            return Some(Vec::new());
        }
        let bucket = self.ensure_bucket(code, None, cancellation)?;
        let reading = match bucket.rows.get(text).map(|state| state.reading) {
            Some(AuthoritativeReading::Unique(idx)) => {
                bucket.distinct_readings[idx as usize].to_vec()
            }
            _ => Vec::new(),
        };
        Some(vec![LearningToken {
            code: code.to_owned(),
            text: text.to_owned(),
            reading,
        }])
    }
}

/// Returns whether the code can only ever resolve to one terminal vowel.
fn is_single_final_query(code: &str, canonical_code: &str) -> bool {
    !code.contains('\'')
        && split_pinyin(canonical_code).is_some_and(|syllables| {
            syllables.len() == 1 && is_single_vowel_syllable(&syllables[0])
        })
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
    let canonical_code = canonicalize_code(code);
    let single_final_query = is_single_final_query(code, &canonical_code);
    let max_correction_edits = input
        .parameters
        .pinyin
        .max_correction_edits
        .min(input.parameters.pinyin.correction_edit_limit);
    let correction_edits = if single_final_query {
        0
    } else {
        max_correction_edits
    };
    let mut timings = CandidateStageTimings::default();
    let analysis = if let Some(cancellation) = input.cancellation {
        yivacy_rules::measure_stage!(&mut timings, analysis_ns, {
            SegmentationAnalysis::new_incremental_cancellable(
                dictionary,
                code,
                correction_edits,
                input.previous_analysis,
                Arc::clone(input.parameters),
                cancellation,
            )
        })
    } else {
        Some(yivacy_rules::measure_stage!(&mut timings, analysis_ns, {
            SegmentationAnalysis::new_incremental(
                dictionary,
                code,
                correction_edits,
                input.previous_analysis,
                Arc::clone(input.parameters),
            )
        }))
    };
    let Some(analysis) = analysis else {
        return Ok(None);
    };
    let Some(ranked) = rank_candidates(
        dictionary,
        octagram,
        learning,
        input,
        projection,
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

#[allow(clippy::too_many_arguments)]
fn rank_candidates(
    dictionary: &MemoryDictionary,
    octagram: Option<&OctagramModel>,
    learning: Option<&dyn LearningSink>,
    input: &CandidateInput<'_>,
    projection: &dyn CandidateTextProjection,
    canonical_code: &str,
    single_final_query: bool,
    analysis: &SegmentationAnalysis,
    timings: &mut CandidateStageTimings,
) -> Result<Option<RankedBatch>, YivacyError> {
    let code = input.code;
    let cancellation = input.cancellation;
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let parameters = input.parameters;
    let Some(mut segments) = yivacy_rules::measure_stage!(&mut *timings, segments_ns, {
        best_segments_with_analysis_settings(
            analysis,
            parameters.ranking.boundary_penalty_units,
            cancellation,
        )?
    }) else {
        return Ok(None);
    };
    let user_context_snapshot = learning.and_then(|sink| sink.context_score_snapshot());
    let user_context_for_ranking = user_context_snapshot
        .as_deref()
        .filter(|snapshot| snapshot.has_ranking_data());
    let initial_context = input.context;
    let multi_syllable_query = code.contains('\'') || has_multi_syllable_path(code);
    // The stages below share this length; `analysis` is always built from
    // this same `code`, so no later stage re-derives it.
    let input_code_len = code.chars().count();
    let flattened_code_len = code.chars().filter(|character| *character != '\'').count();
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
        parameters.ranking.boundary_penalty_units,
        parameters.decoder.paths_per_context,
    );
    let beam_model_settings =
        BeamModelSettings::for_dictionary(beam_settings, dictionary, Arc::clone(parameters));
    let mut dictionary_context_ranks = DictionaryContextRanks::default();
    let mut prepared_entries = PreparedEntryCache::default();
    let rank_dictionary_candidate =
        |candidate: &mut Candidate,
         context_ranks: &mut DictionaryContextRanks,
         prepared: &mut PreparedEntryCache<'_>| {
            apply_dictionary_context_rank(
                candidate,
                dictionary,
                context_ranks,
                prepared,
                &beam_model_settings,
                octagram,
                initial_context,
                user_context_for_ranking,
                input_code_len,
                cancellation,
            );
            if multi_syllable_query {
                apply_multi_syllable_length_discount(candidate, parameters);
            }
            apply_incomplete_code_penalty(candidate, input_code_len, parameters);
        };
    let Some((mut exact_candidates, direct_texts)) =
        yivacy_rules::measure_stage!(&mut *timings, exact_candidates_ns, {
            exact_candidates_and_texts_with_analysis(
                dictionary,
                analysis,
                parameters.decoder.max_word_candidates,
                |candidate| {
                    rank_dictionary_candidate(
                        candidate,
                        &mut dictionary_context_ranks,
                        &mut prepared_entries,
                    );
                },
                cancellation,
            )
        })
    else {
        return Ok(None);
    };
    let mut beam_timings = BeamStageTimings::default();
    let decoded_sentences = yivacy_rules::measure_stage!(&mut *timings, decode_beam_ns, {
        beam_candidates_with_analysis_and_cache(
            dictionary,
            analysis,
            &beam_model_settings,
            octagram,
            initial_context,
            user_context_for_ranking,
            &mut prepared_entries,
            cancellation,
            &mut beam_timings,
        )
    });
    #[cfg(feature = "benchmark-timings")]
    {
        timings.beam = beam_timings;
    }
    let Some(mut decoded_sentences) = decoded_sentences else {
        return Ok(None);
    };
    if multi_syllable_query {
        for decoded in &mut decoded_sentences {
            apply_multi_syllable_length_discount(&mut decoded.candidate, parameters);
        }
    }
    let mut reading_cache = CandidateReadingCache::new(dictionary);
    let mut match_kind = |candidate: &Candidate, path: Option<&[LearningToken]>| {
        if path.is_some() {
            return analysis.candidate_match_kind(dictionary, candidate, path);
        }
        reading_cache.match_kind(analysis, &candidate.code, &candidate.text)
    };
    let mut full_spelling_score = |candidate: &Candidate, path: Option<&[LearningToken]>| {
        (!candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
            && match_kind(candidate, path) == CandidateMatchKind::FullSpelling)
            .then_some(candidate.score_q16)
    };
    let best_complete_score = yivacy_rules::measure_stage!(
        &mut *timings,
        classification_ns,
        exact_candidates
            .iter()
            .map(|candidate| (candidate, None))
            .chain(
                decoded_sentences
                    .iter()
                    .map(|decoded| (&decoded.candidate, Some(decoded.token_path.as_slice()))),
            )
            .filter_map(|(candidate, path)| full_spelling_score(candidate, path))
            .max()
    );
    let ranking_context = CandidateRankingContext {
        dictionary,
        analysis,
        direct_texts: &direct_texts,
        user_context: user_context_for_ranking,
        flattened_code_len,
        best_complete_score,
    };
    let (decoded_paths, mut supplemental_candidates) =
        yivacy_rules::measure_stage!(&mut *timings, decoded_merge_ns, {
            merge_decoded_beam_results(decoded_sentences, &ranking_context, &mut exact_candidates)
        });
    let best_full_pinyin_score = yivacy_rules::measure_stage!(
        &mut *timings,
        classification_ns,
        supplemental_candidates
            .iter()
            .filter(|candidate| candidate.code == canonical_code)
            .filter_map(|candidate| {
                full_spelling_score(
                    candidate,
                    decoded_paths.get(candidate.consumed_code_len, &candidate.text),
                )
            })
            .max()
    );
    let mut cap_supplemental =
        |candidate: &mut Candidate, path: Option<&[LearningToken]>, complete_score: Option<i32>| {
            cap_supplemental_score(
                candidate,
                path,
                complete_score,
                best_full_pinyin_score,
                &ranking_context,
                &mut match_kind,
            );
        };
    for candidate in &mut supplemental_candidates {
        cap_supplemental(
            candidate,
            decoded_paths.get(candidate.consumed_code_len, &candidate.text),
            None,
        );
    }
    let Some(abbreviations) = yivacy_rules::measure_stage!(&mut *timings, abbreviation_ns, {
        abbreviation_candidates(
            dictionary,
            code,
            parameters,
            analysis.spelling_rules(),
            parameters.decoder.max_prefix_entries,
            |candidate| {
                #[cfg(feature = "benchmark-timings")]
                {
                    timings.abbreviation_rows_scored += 1;
                }
                rank_dictionary_candidate(
                    candidate,
                    &mut dictionary_context_ranks,
                    &mut prepared_entries,
                );
                cap_supplemental(candidate, None, None);
            },
            cancellation,
        )
    }) else {
        return Ok(None);
    };
    let mut abbreviation_codes: HashMap<u16, HashMap<String, String>> = HashMap::new();
    for candidate in &abbreviations {
        if candidate.code != code
            && decoded_paths
                .get(candidate.consumed_code_len, &candidate.text)
                .is_none()
        {
            abbreviation_codes
                .entry(candidate.consumed_code_len)
                .or_default()
                .insert(candidate.text.clone(), candidate.code.clone());
        }
    }
    supplemental_candidates.extend(abbreviations);
    let complete_code_exists = exact_candidates.iter().any(|candidate| {
        !candidate
            .attributes
            .contains(&CandidateAttribute::Abbreviation)
    });
    let Some(prefixes) = yivacy_rules::measure_stage!(&mut *timings, prefix_recall_ns, {
        let rank_prefix = |candidate: &mut Candidate| {
            #[cfg(feature = "benchmark-timings")]
            {
                timings.prefix_rows_scored += 1;
            }
            rank_dictionary_candidate(
                candidate,
                &mut dictionary_context_ranks,
                &mut prepared_entries,
            );
            let extends_input = apply_prefix_penalties(
                candidate,
                flattened_code_len,
                complete_code_exists,
                parameters,
            );
            cap_supplemental(
                candidate,
                None,
                best_complete_score.filter(|_| extends_input),
            );
        };
        let context_adjustment_upper =
            if input_code_len <= 1 || (!initial_context.is_empty() && octagram.is_some()) {
                None
            } else if let Some(snapshot) = user_context_for_ranking {
                let history: Vec<_> = initial_context
                    .iter()
                    .map(|token| token.text.clone())
                    .collect();
                snapshot.prefix_user_score_upper_bound_q16(
                    &history,
                    analysis.code(),
                    parameters
                        .ranking
                        .user_context_weight_percent
                        .min(parameters.ranking.max_user_context_weight_percent),
                )
            } else {
                Some(0)
            };
        let bounds = context_adjustment_upper.map(|upper| PrefixScoreBounds {
            // Clipping the dictionary base plus the user score can
            // make a negative adjustment closer to zero.
            context_adjustment_upper_q16: upper.max(0),
            multi_syllable_query,
            flattened_code_len,
            complete_code_exists,
        });
        prefix_candidates(
            dictionary,
            analysis.code(),
            parameters,
            parameters.decoder.max_prefix_entries,
            rank_prefix,
            bounds,
            cancellation,
        )
    }) else {
        return Ok(None);
    };
    supplemental_candidates.extend(prefixes);
    supplemental_candidates.retain(|candidate| {
        usize::from(candidate.consumed_code_len) != input_code_len
            || !direct_texts.contains(candidate.text.as_str())
    });
    if single_final_query {
        exact_candidates.retain(|candidate| {
            !candidate
                .attributes
                .contains(&CandidateAttribute::Abbreviation)
                || candidate_has_learning_preference(
                    candidate,
                    decoded_paths.get(candidate.consumed_code_len, &candidate.text),
                    &ranking_context,
                )
        });
        supplemental_candidates.retain(|candidate| {
            candidate_has_learning_preference(
                candidate,
                decoded_paths.get(candidate.consumed_code_len, &candidate.text),
                &ranking_context,
            )
        });
    }
    if exact_candidates.is_empty() && supplemental_candidates.is_empty() {
        supplemental_candidates.push(Candidate {
            id: 0,
            text: code.to_owned(),
            consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
            code: code.to_owned(),
            source: CandidateSource::Fallback,
            score_q16: i32::MIN,
            attributes: Vec::new(),
            annotation: None,
        });
    }
    let mut partial_candidates = Vec::new();
    if !single_final_query {
        let Some(candidates) =
            yivacy_rules::measure_stage!(&mut *timings, prefix_unit_candidates_ns, {
                prefix_unit_candidates_with_ranking(
                    dictionary,
                    analysis,
                    parameters.decoder.max_word_candidates,
                    |candidate| {
                        rank_dictionary_candidate(
                            candidate,
                            &mut dictionary_context_ranks,
                            &mut prepared_entries,
                        );
                    },
                    cancellation,
                )
            })
        else {
            return Ok(None);
        };
        partial_candidates = candidates;
    }
    let Some(finalized) = finalize_candidates(
        projection,
        input,
        canonical_code,
        input_code_len,
        exact_candidates,
        supplemental_candidates,
        partial_candidates,
        &decoded_paths,
        &abbreviation_codes,
        &mut reading_cache,
        &mut segments,
        timings,
    )?
    else {
        return Ok(None);
    };
    yivacy_rules::measure_stage!(&mut *timings, cleanup_ns, {
        drop(reading_cache);
        drop(abbreviation_codes);
        drop(dictionary_context_ranks);
        drop(prepared_entries);
        drop(direct_texts);
        drop(decoded_paths);
    });
    Ok(Some(RankedBatch {
        segments,
        candidates: finalized,
    }))
}

/// Final ranking: merge the recall sources, resolve learning paths, and apply
/// display limits. Candidate identifiers and presentation supplements stay
/// with the caller.
#[allow(clippy::too_many_arguments)]
fn finalize_candidates(
    projection: &dyn CandidateTextProjection,
    input: &CandidateInput<'_>,
    canonical_code: &str,
    input_code_len: usize,
    exact_candidates: Vec<Candidate>,
    supplemental_candidates: Vec<Candidate>,
    partial_candidates: Vec<Candidate>,
    decoded_paths: &DecodedPaths,
    abbreviation_codes: &HashMap<u16, HashMap<String, String>>,
    reading_cache: &mut CandidateReadingCache<'_>,
    segments: &mut [Segment],
    #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
    timings: &mut CandidateStageTimings,
) -> Result<Option<Vec<RefreshedCandidate>>, YivacyError> {
    let code = input.code;
    let cancellation = input.cancellation;
    let ranked = yivacy_rules::measure_stage!(timings, final_merge_ns, {
        let mut all_candidates = exact_candidates;
        all_candidates.extend(supplemental_candidates);
        all_candidates.extend(partial_candidates);
        rank_final_candidates(all_candidates, canonical_code, input.parameters)
    });
    let ranked = yivacy_rules::measure_stage!(timings, learning_paths_ns, {
        let selected_utf16 = input.prior_utf16_len;
        let mut final_candidates = Vec::with_capacity(ranked.len());
        let mut displayed = BTreeSet::new();
        for mut candidate in ranked {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let canonical_text = candidate.text.clone();
            if candidate.source == CandidateSource::Dictionary {
                candidate.text = projection.project(&candidate.text);
            }
            let consumed = usize::from(candidate.consumed_code_len);
            let display_utf16 = selected_utf16 + candidate.text.encode_utf16().count();
            let within_limit = if consumed == input_code_len {
                display_utf16 <= MAX_COMMIT_UTF16
            } else {
                display_utf16
                    + code
                        .chars()
                        .skip(consumed)
                        .map(char::len_utf16)
                        .sum::<usize>()
                    <= MAX_PREEDIT_UTF16
            };
            if !within_limit
                || !displayed.insert((candidate.consumed_code_len, candidate.text.clone()))
            {
                continue;
            }
            let mut token_path = Vec::new();
            if !candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
                && candidate.source == CandidateSource::Dictionary
            {
                token_path = match decoded_paths.get(candidate.consumed_code_len, &canonical_text) {
                    Some(path) => path.to_vec(),
                    None => {
                        let lookup_code = abbreviation_codes
                            .get(&candidate.consumed_code_len)
                            .and_then(|by_text| by_text.get(&canonical_text))
                            .map_or(candidate.code.as_str(), String::as_str);
                        let Some(path) = reading_cache.path_with_code(
                            &candidate,
                            lookup_code,
                            &canonical_text,
                            cancellation,
                        ) else {
                            return Ok(None);
                        };
                        path
                    }
                };
            }
            final_candidates.push(RefreshedCandidate {
                candidate,
                canonical_text,
                token_path,
            });
        }
        final_candidates
    });
    let segment_offset = u16::try_from(input.prior_char_len).unwrap_or(u16::MAX);
    for segment in segments {
        segment.start = segment.start.saturating_add(segment_offset);
        segment.end = segment.end.saturating_add(segment_offset);
    }
    #[cfg(feature = "benchmark-timings")]
    {
        timings.learning_bucket_scans = reading_cache.bucket_scans;
        timings.learning_rows_scanned = reading_cache.rows_scanned;
    }
    Ok(Some(ranked))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(refresh);
}

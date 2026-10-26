//! Candidate refresh, ranking stages, and contextual adjustments.

use super::candidate_merge::{
    append_annotation, append_correction_candidates, candidate_path_key, has_annotation,
    merge_candidates, merge_decoded_beam_results,
};
use super::engine::CandidateStageTimings;
use super::selection::{selected_token_context, CandidateReadingCache};
use super::session::{is_cancelled, is_single_final_query, PartialSelection, Session};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{canonicalize_code, has_multi_syllable_path};
use yivacy_rules::ENGINE_RULES;
use yivacy_types::{
    Candidate, CandidateSource, ErrorCode, LearningSink, LearningToken, Segment, YivacyError,
    MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

type DictionaryContextRanks = BTreeMap<(bool, String), BTreeMap<String, (i32, Option<String>)>>;

pub(super) struct RankedCandidates {
    #[cfg(feature = "benchmark-timings")]
    pub(super) timings: CandidateStageTimings,
    pub(super) segments: Vec<Segment>,
    pub(super) candidates: Vec<Candidate>,
    pub(super) next_candidate_id: u32,
    pub(super) candidate_paths: BTreeMap<u32, Vec<LearningToken>>,
}

pub(super) struct CandidateRankingContext<'a> {
    pub(super) dictionary: &'a MemoryDictionary,
    pub(super) analysis: &'a yivacy_model::SegmentationAnalysis,
    pub(super) direct_texts: &'a BTreeSet<String>,
    canonical_code: &'a str,
    raw_code: &'a str,
    legacy_code: Option<&'a str>,
    user_context: Option<&'a dyn yivacy_types::ContextScoreSnapshot>,
    legacy_learning_sink: Option<&'a dyn LearningSink>,
    pub(super) flattened_code_len: usize,
    pub(super) best_complete_score: Option<i32>,
}

fn apply_dictionary_context_rank(
    candidate: &mut Candidate,
    dictionary: &MemoryDictionary,
    cache: &mut DictionaryContextRanks,
    search: yivacy_model::BeamSearchSettings,
    octagram: Option<&yivacy_model::OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn yivacy_types::ContextScoreSnapshot>,
    input_code_len: usize,
    cancellation: Option<&AtomicBool>,
) {
    if initial_context.is_empty() && user_context.is_none() {
        return;
    }
    let ends_input = usize::from(candidate.consumed_code_len) >= input_code_len;
    // The same homophone bucket is visited by exact and prefix recall. Score
    // it once instead of rescanning every row for every visible text.
    let cache_key = (ends_input, candidate.code.clone());
    let ranks = cache.entry(cache_key).or_insert_with(|| {
        let mut ranks = BTreeMap::<String, (i32, Option<String>)>::new();
        for entry in dictionary.lookup(&candidate.code, usize::MAX) {
            if is_cancelled(cancellation) {
                break;
            }
            let score = yivacy_model::score_dictionary_entry_with_context(
                dictionary,
                entry,
                ends_input,
                search,
                octagram,
                initial_context,
                user_context,
            );
            ranks
                .entry(entry.text().to_owned())
                .and_modify(|current| {
                    if score.0 > current.0 {
                        *current = score.clone();
                    }
                })
                .or_insert(score);
        }
        ranks
    });
    if let Some((context_adjustment, annotation)) = ranks.get(&candidate.text) {
        candidate.score_q16 = candidate.score_q16.saturating_add(*context_adjustment);
        if let Some(annotation) = annotation {
            for label in annotation.split(" · ").filter(|label| !label.is_empty()) {
                candidate.annotation = append_annotation(candidate.annotation.as_deref(), label);
            }
        }
    }
}

fn apply_multi_syllable_length_discount(
    candidate: &mut Candidate,
    parameters: &yivacy_rules::EngineParameters,
) {
    let extra_characters = candidate
        .text
        .chars()
        .count()
        .saturating_sub(1)
        .min(parameters.ranking.length_bonus_character_limit) as i32;
    let penalty =
        extra_characters.saturating_mul(parameters.ranking.multi_syllable_length_discount_q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

fn apply_incomplete_code_penalty(
    candidate: &mut Candidate,
    input_code_len: usize,
    parameters: &yivacy_rules::EngineParameters,
) {
    let uncovered = input_code_len.saturating_sub(usize::from(candidate.consumed_code_len)) as i32;
    let penalty = uncovered.saturating_mul(parameters.ranking.incomplete_code_penalty_q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

pub(super) fn cap_completion_score(
    candidate: &mut Candidate,
    typed_letters: usize,
    complete_score: Option<i32>,
    has_learning_preference: bool,
) {
    if candidate.code.chars().count() > typed_letters && !has_learning_preference {
        if let Some(score) = complete_score {
            candidate.score_q16 = candidate.score_q16.min(score.saturating_sub(1));
        }
    }
}

pub(super) fn candidate_has_learning_preference(
    candidate: &Candidate,
    token_path: Option<&[LearningToken]>,
    context: &CandidateRankingContext<'_>,
) -> bool {
    if let Some(model) = context.user_context {
        if model.phrase_bonus_q16(&candidate.code, &candidate.text) > 0
            || model.word_preference_q16(&candidate.text) > 0
            || model.is_permanent_phrase(&candidate.code, &candidate.text)
        {
            return true;
        }
        return token_path.is_some_and(|tokens| {
            tokens.iter().any(|token| {
                model.word_preference_q16(&token.text) > 0
                    || model.phrase_bonus_q16(&token.code, &token.text) > 0
                    || model.is_permanent_phrase(&token.code, &token.text)
            })
        });
    }

    let Some(sink) = context.legacy_learning_sink else {
        return false;
    };
    let candidate_codes = [
        Some(candidate.code.as_str()),
        Some(context.raw_code),
        Some(context.canonical_code),
        context.legacy_code,
    ];
    if candidate_codes
        .into_iter()
        .flatten()
        .any(|code| sink.rank_bonus_q16(code, &candidate.text) > 0)
    {
        return true;
    }
    token_path.is_some_and(|tokens| {
        tokens.iter().any(|token| {
            sink.rank_bonus_q16(&token.code, &token.text) > 0
                || candidate_codes
                    .into_iter()
                    .flatten()
                    .any(|code| sink.rank_bonus_q16(code, &token.text) > 0)
        })
    })
}

impl Session {
    pub(super) fn rank_candidates(
        &self,
        code: &str,
        next_candidate_id: u32,
        prior_selections: &[PartialSelection],
        previous_analysis: Option<&yivacy_model::SegmentationAnalysis>,
    ) -> Result<(RankedCandidates, yivacy_model::SegmentationAnalysis), YivacyError> {
        let canonical_code = canonicalize_code(code);
        let correction_edits = if is_single_final_query(code, &canonical_code) {
            0
        } else {
            self.max_correction_edits
        };
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_mut))]
        let mut timings = CandidateStageTimings::default();
        let analysis = measure_stage!(&mut timings, analysis_ns, {
            yivacy_model::SegmentationAnalysis::new_incremental(
                &self.dictionary,
                code,
                correction_edits,
                previous_analysis,
            )
        });
        let ranked = self
            .rank_candidates_inner(
                code,
                next_candidate_id,
                prior_selections,
                &analysis,
                None,
                timings,
            )?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        Ok((ranked, analysis))
    }

    pub(super) fn rank_candidates_inner(
        &self,
        code: &str,
        mut next_candidate_id: u32,
        prior_selections: &[PartialSelection],
        analysis: &yivacy_model::SegmentationAnalysis,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(
            not(feature = "benchmark-timings"),
            allow(unused_mut, unused_variables)
        )]
        mut timings: CandidateStageTimings,
    ) -> Result<Option<RankedCandidates>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let canonical_code = canonicalize_code(code);
        let single_final_query = is_single_final_query(code, &canonical_code);
        let Some(mut segments) = measure_stage!(&mut timings, segments_ns, {
            yivacy_model::best_segments_with_analysis_settings(
                analysis,
                self.boundary_penalty_units,
                cancellation,
            )?
        }) else {
            return Ok(None);
        };
        let user_context_snapshot = self
            .learning_sink
            .as_ref()
            .and_then(|sink| sink.context_score_snapshot());
        let user_context_for_ranking = user_context_snapshot
            .as_deref()
            .filter(|snapshot| snapshot.has_ranking_data());
        let initial_context = selected_token_context(prior_selections);
        let legacy_code = yivacy_pinyin::legacy_alias_code(&canonical_code);
        let multi_syllable_query = code.contains('\'') || has_multi_syllable_path(code);
        let input_code_len = code.chars().count();
        let flattened_code_len = code.chars().filter(|character| *character != '\'').count();
        let beam_settings = yivacy_model::BeamSearchSettings::new(
            self.dictionary.parameters().decoder.beam_width,
            if single_final_query || self.max_correction_edits == 0 {
                self.dictionary.parameters().decoder.max_word_candidates
            } else {
                self.dictionary.parameters().decoder.max_word_candidates
                    + self
                        .dictionary
                        .parameters()
                        .decoder
                        .max_correction_candidates
            },
        )
        .with_context_settings(
            self.user_context_weight_percent,
            self.boundary_penalty_units,
            self.dictionary.parameters().decoder.paths_per_context,
        );
        let mut dictionary_context_ranks = DictionaryContextRanks::new();
        let mut rank_dictionary_candidate = |candidate: &mut Candidate| {
            apply_dictionary_context_rank(
                candidate,
                &self.dictionary,
                &mut dictionary_context_ranks,
                beam_settings,
                self.octagram_model.as_deref(),
                &initial_context,
                user_context_for_ranking,
                input_code_len,
                cancellation,
            );
            if user_context_snapshot.is_none() {
                self.apply_legacy_learning_bonus(
                    candidate,
                    code,
                    &canonical_code,
                    legacy_code.as_deref(),
                );
            }
            if multi_syllable_query {
                apply_multi_syllable_length_discount(candidate, self.dictionary.parameters());
            }
            apply_incomplete_code_penalty(candidate, input_code_len, self.dictionary.parameters());
        };
        let Some(mut exact_candidates) = measure_stage!(&mut timings, exact_candidates_ns, {
            yivacy_model::exact_candidates_with_analysis(
                &self.dictionary,
                analysis,
                self.dictionary.parameters().decoder.max_word_candidates,
                &mut rank_dictionary_candidate,
                cancellation,
            )
        }) else {
            return Ok(None);
        };
        // Direct texts are used to recognize decoded candidates already covered by exact lookup.
        let direct_texts = measure_stage!(&mut timings, direct_texts_ns, {
            yivacy_model::exact_texts_with_analysis(&self.dictionary, analysis)
        });
        let mut beam_timings = yivacy_model::BeamStageTimings::default();
        let decoded_sentences = measure_stage!(&mut timings, decode_beam_ns, {
            yivacy_model::beam_candidates_with_analysis_and_timings(
                &self.dictionary,
                analysis,
                beam_settings,
                self.octagram_model.as_deref(),
                &initial_context,
                user_context_for_ranking,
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
                apply_multi_syllable_length_discount(
                    &mut decoded.candidate,
                    self.dictionary.parameters(),
                );
            }
        }
        let mut dictionary_match_kinds = BTreeMap::new();
        let mut match_kind = |candidate: &Candidate, path: Option<&[LearningToken]>| {
            if path.is_some() {
                return analysis.candidate_match_kind(&self.dictionary, candidate, path);
            }
            let kinds = dictionary_match_kinds
                .entry(candidate.code.clone())
                .or_insert_with(|| {
                    analysis.dictionary_match_kinds(
                        &candidate.code,
                        self.dictionary.lookup(&candidate.code, usize::MAX),
                    )
                });
            kinds[&candidate.text]
        };
        let mut full_spelling_score = |candidate: &Candidate, path: Option<&[LearningToken]>| {
            (!has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            ) && match_kind(candidate, path) == yivacy_model::CandidateMatchKind::FullSpelling)
                .then_some(candidate.score_q16)
        };
        let best_complete_score = measure_stage!(
            &mut timings,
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
            dictionary: &self.dictionary,
            analysis,
            direct_texts: &direct_texts,
            canonical_code: &canonical_code,
            raw_code: code,
            legacy_code: legacy_code.as_deref(),
            user_context: user_context_for_ranking,
            legacy_learning_sink: user_context_snapshot
                .is_none()
                .then_some(self.learning_sink.as_deref())
                .flatten(),
            flattened_code_len,
            best_complete_score,
        };
        let (mut decoded_paths, mut supplemental_candidates) = measure_stage!(
            &mut timings,
            decoded_merge_ns,
            merge_decoded_beam_results(decoded_sentences, &ranking_context, &mut exact_candidates)
        );
        let best_full_pinyin_score = measure_stage!(
            &mut timings,
            classification_ns,
            supplemental_candidates
                .iter()
                .filter(|candidate| candidate.code == canonical_code)
                .filter_map(|candidate| {
                    full_spelling_score(
                        candidate,
                        decoded_paths
                            .get(&candidate_path_key(candidate))
                            .map(Vec::as_slice),
                    )
                })
                .max()
        );
        let mut cap_supplemental =
            |candidate: &mut Candidate,
             path: Option<&[LearningToken]>,
             complete_score: Option<i32>| {
                let complete_score = complete_score.filter(|score| candidate.score_q16 >= *score);
                let full_pinyin_score =
                    best_full_pinyin_score.filter(|score| candidate.score_q16 >= *score);
                if complete_score.is_none() && full_pinyin_score.is_none() {
                    return;
                }
                let limit = match match_kind(candidate, path) {
                    yivacy_model::CandidateMatchKind::PrefixCompletion => full_pinyin_score
                        .into_iter()
                        .chain(complete_score.filter(|_| {
                            !candidate_has_learning_preference(candidate, path, &ranking_context)
                        }))
                        .min(),
                    yivacy_model::CandidateMatchKind::Abbreviation => full_pinyin_score,
                    _ => None,
                };
                if let Some(score) = limit {
                    candidate.score_q16 = candidate.score_q16.min(score.saturating_sub(1));
                }
            };
        for candidate in &mut supplemental_candidates {
            cap_supplemental(
                candidate,
                decoded_paths
                    .get(&candidate_path_key(candidate))
                    .map(Vec::as_slice),
                None,
            );
        }
        let Some(abbreviations) = measure_stage!(&mut timings, abbreviation_ns, {
            yivacy_model::abbreviation_candidates(
                &self.dictionary,
                code,
                self.dictionary.parameters().decoder.max_prefix_entries,
                |candidate| {
                    #[cfg(feature = "benchmark-timings")]
                    {
                        timings.abbreviation_rows_scored += 1;
                    }
                    rank_dictionary_candidate(candidate);
                    cap_supplemental(candidate, None, None);
                },
                cancellation,
            )
        }) else {
            return Ok(None);
        };
        let mut reading_cache = CandidateReadingCache::new(&self.dictionary);
        measure_stage!(&mut timings, learning_paths_ns, {
            for candidate in &abbreviations {
                if let Entry::Vacant(entry) = decoded_paths.entry(candidate_path_key(candidate)) {
                    let Some(token_path) = reading_cache.path(candidate, cancellation) else {
                        return Ok(None);
                    };
                    if !token_path.is_empty() {
                        entry.insert(token_path);
                    }
                }
            }
        });
        supplemental_candidates.extend(abbreviations);
        let complete_code_exists = exact_candidates
            .iter()
            .any(|candidate| !has_annotation(candidate.annotation.as_deref(), "abbrev"));
        let Some(prefixes) = measure_stage!(&mut timings, prefix_recall_ns, {
            yivacy_model::prefix_candidates(
                &self.dictionary,
                analysis.code(),
                self.dictionary.parameters().decoder.max_prefix_entries,
                |candidate| {
                    #[cfg(feature = "benchmark-timings")]
                    {
                        timings.prefix_rows_scored += 1;
                    }
                    rank_dictionary_candidate(candidate);
                    candidate.score_q16 = candidate.score_q16.saturating_sub(
                        self.dictionary
                            .parameters()
                            .ranking
                            .partial_prefix_penalty_q16,
                    );
                    let extends_input = candidate.code.chars().count() > flattened_code_len;
                    if complete_code_exists && extends_input {
                        candidate.score_q16 = candidate.score_q16.saturating_sub(
                            self.dictionary
                                .parameters()
                                .ranking
                                .complete_code_extension_penalty_q16,
                        );
                    }
                    cap_supplemental(
                        candidate,
                        None,
                        best_complete_score.filter(|_| extends_input),
                    );
                },
                cancellation,
            )
        }) else {
            return Ok(None);
        };
        supplemental_candidates.extend(prefixes);
        let input_code_len = analysis.code().chars().count();
        supplemental_candidates.retain(|candidate| {
            usize::from(candidate.consumed_code_len) != input_code_len
                || !direct_texts.contains(candidate.text.as_str())
        });
        if single_final_query {
            exact_candidates.retain(|candidate| {
                !has_annotation(candidate.annotation.as_deref(), "abbrev")
                    || candidate_has_learning_preference(
                        candidate,
                        decoded_paths
                            .get(&candidate_path_key(candidate))
                            .map(Vec::as_slice),
                        &ranking_context,
                    )
            });
            supplemental_candidates.retain(|candidate| {
                candidate_has_learning_preference(
                    candidate,
                    decoded_paths
                        .get(&candidate_path_key(candidate))
                        .map(Vec::as_slice),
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
                annotation: None,
            });
        }
        let mut partial_candidates = Vec::new();
        if !single_final_query {
            let Some(candidates) = measure_stage!(&mut timings, prefix_unit_candidates_ns, {
                yivacy_model::prefix_unit_candidates_with_ranking(
                    &self.dictionary,
                    analysis,
                    self.dictionary.parameters().decoder.max_word_candidates,
                    &mut rank_dictionary_candidate,
                    cancellation,
                )
            }) else {
                return Ok(None);
            };
            partial_candidates = candidates;
        }
        let mut ranked = measure_stage!(&mut timings, final_merge_ns, {
            let mut all_candidates = exact_candidates;
            all_candidates.extend(supplemental_candidates);
            all_candidates.extend(partial_candidates);
            let selected_utf16: usize = prior_selections
                .iter()
                .map(|selection| selection.text.encode_utf16().count())
                .sum();
            all_candidates.retain(|candidate| {
                let text_utf16 = selected_utf16 + candidate.text.encode_utf16().count();
                let consumed = usize::from(candidate.consumed_code_len);
                if consumed == input_code_len {
                    text_utf16 <= MAX_COMMIT_UTF16
                } else {
                    text_utf16
                        + code
                            .chars()
                            .skip(consumed)
                            .map(char::len_utf16)
                            .sum::<usize>()
                        <= MAX_PREEDIT_UTF16
                }
            });
            let (ranked_corrections, regular_candidates): (Vec<_>, Vec<_>) =
                all_candidates.into_iter().partition(|candidate| {
                    has_annotation(
                        candidate.annotation.as_deref(),
                        ENGINE_RULES.runtime.correction_annotation,
                    )
                });
            let regular = merge_candidates(
                regular_candidates,
                &canonical_code,
                self.dictionary.parameters().decoder.max_word_candidates,
            );
            let corrections = merge_candidates(
                ranked_corrections,
                &canonical_code,
                self.dictionary
                    .parameters()
                    .decoder
                    .max_correction_candidates,
            );
            append_correction_candidates(
                regular,
                corrections,
                self.dictionary.parameters().decoder.max_word_candidates,
            )
        });
        let candidate_paths = measure_stage!(&mut timings, learning_paths_ns, {
            let mut candidate_paths = BTreeMap::new();
            for candidate in &mut ranked {
                if is_cancelled(cancellation) {
                    return Ok(None);
                }
                candidate.id = next_candidate_id;
                if !has_annotation(
                    candidate.annotation.as_deref(),
                    ENGINE_RULES.runtime.correction_annotation,
                ) && candidate.source == CandidateSource::Dictionary
                {
                    let token_path = match decoded_paths.get(&candidate_path_key(candidate)) {
                        Some(path) => path.clone(),
                        None => {
                            let Some(path) = reading_cache.path(candidate, cancellation) else {
                                return Ok(None);
                            };
                            path
                        }
                    };
                    if !token_path.is_empty() {
                        candidate_paths.insert(candidate.id, token_path);
                    }
                }
                next_candidate_id = next_candidate_id
                    .checked_add(1)
                    .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
            }
            candidate_paths
        });
        let segment_offset = u16::try_from(
            prior_selections
                .iter()
                .map(|selection| selection.text.chars().count())
                .sum::<usize>(),
        )
        .unwrap_or(u16::MAX);
        for segment in &mut segments {
            segment.start = segment.start.saturating_add(segment_offset);
            segment.end = segment.end.saturating_add(segment_offset);
        }
        #[cfg(feature = "benchmark-timings")]
        {
            timings.learning_bucket_scans = reading_cache.bucket_scans;
            timings.learning_rows_scanned = reading_cache.rows_scanned;
        }
        measure_stage!(&mut timings, cleanup_ns, {
            drop(reading_cache);
            drop(dictionary_context_ranks);
            drop(dictionary_match_kinds);
            drop(direct_texts);
            drop(decoded_paths);
        });
        Ok(Some(RankedCandidates {
            #[cfg(feature = "benchmark-timings")]
            timings,
            segments,
            candidates: ranked,
            next_candidate_id,
            candidate_paths,
        }))
    }

    // Older embedders can supply a scalar preference without a score snapshot.
    // Snapshot-backed stores already contribute inside the decoder.
    fn apply_legacy_learning_bonus(
        &self,
        candidate: &mut Candidate,
        raw_code: &str,
        canonical_code: &str,
        legacy_code: Option<&str>,
    ) {
        let Some(sink) = &self.learning_sink else {
            return;
        };
        let mut bonus = sink.rank_bonus_q16(&candidate.code, &candidate.text);
        for alias in [Some(raw_code), Some(canonical_code), legacy_code]
            .into_iter()
            .flatten()
        {
            bonus = bonus.max(sink.rank_bonus_q16(alias, &candidate.text));
        }
        if bonus > 0 {
            candidate.score_q16 = candidate.score_q16.saturating_add(bonus);
        }
    }
}

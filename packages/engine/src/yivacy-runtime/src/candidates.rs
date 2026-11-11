//! Candidate refresh, ranking stages, and contextual adjustments.

use yivacy_types::CandidateAttribute;

use super::engine::{CandidateStageTimings, Engine};
use super::extensions::{LearningPolicy, ModeMatch};
use super::selection::{candidate_selection_signal, selected_token_context, CandidateReadingCache};
use super::session::{
    derive_status, is_cancelled, is_single_final_query, PartialSelection, Session,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_model::ranking::{
    apply_dictionary_context_rank, apply_incomplete_code_penalty,
    apply_multi_syllable_length_discount, apply_prefix_penalties,
    candidate_has_learning_preference, cap_supplemental_score, merge_decoded_beam_results,
    rank_final_candidates, CandidateRankingContext, DecodedPaths, DictionaryContextRanks,
};
use yivacy_model::PrefixScoreBounds;
use yivacy_pinyin::{canonicalize_code, has_multi_syllable_path};
use yivacy_types::{
    Candidate, CandidateSource, ErrorCode, HandleResult, LearningSelectionSignal, LearningToken,
    Segment, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

pub(super) struct CandidateInput {
    code: String,
    selection_history: Vec<PartialSelection>,
    analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    next_candidate_id: u32,
}

pub(super) struct CandidateComputation {
    pub(super) batch: CandidateBatch,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateMetadata {
    pub(super) canonical_text: String,
    pub(super) token_path: Vec<LearningToken>,
    pub(super) learning_policy: LearningPolicy,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateLearning {
    by_id: BTreeMap<u32, CandidateMetadata>,
    next_id: u32,
}

impl CandidateLearning {
    pub(super) fn new(next_id: u32) -> Self {
        Self {
            by_id: BTreeMap::new(),
            next_id,
        }
    }

    pub(super) fn metadata(&self, candidate_id: u32) -> Option<&CandidateMetadata> {
        self.by_id.get(&candidate_id)
    }

    pub(super) fn next_id(&self) -> u32 {
        self.next_id
    }

    fn assign(&mut self, metadata: CandidateMetadata) -> Result<u32, YivacyError> {
        let candidate_id = take_candidate_id(&mut self.next_id)?;
        self.by_id.insert(candidate_id, metadata);
        Ok(candidate_id)
    }

    pub(super) fn clear(&mut self) {
        self.by_id.clear();
    }

    pub(super) fn view<'a>(&'a self, candidates: &'a [Candidate]) -> CandidateBatchView<'a> {
        CandidateBatchView {
            candidates,
            learning: self,
        }
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> &BTreeMap<u32, CandidateMetadata> {
        &self.by_id
    }

    #[cfg(test)]
    pub(super) fn metadata_mut_for_test(
        &mut self,
        candidate_id: u32,
    ) -> Option<&mut CandidateMetadata> {
        self.by_id.get_mut(&candidate_id)
    }

    #[cfg(test)]
    pub(super) fn set_next_id_for_test(&mut self, next_id: u32) {
        self.next_id = next_id;
    }
}

pub(super) fn take_candidate_id(next_id: &mut u32) -> Result<u32, YivacyError> {
    let id = *next_id;
    *next_id = id
        .checked_add(1)
        .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
    Ok(id)
}

/// An owned ordered candidate list and the learning data assigned to its IDs.
pub(super) struct CandidateBatch {
    #[cfg(feature = "benchmark-timings")]
    pub(super) timings: CandidateStageTimings,
    segments: Vec<Segment>,
    candidates: Vec<Candidate>,
    learning: CandidateLearning,
}

pub(super) struct CandidateBatchView<'a> {
    candidates: &'a [Candidate],
    learning: &'a CandidateLearning,
}

impl<'a> CandidateBatchView<'a> {
    pub(super) fn candidates(&self) -> &'a [Candidate] {
        self.candidates
    }

    pub(super) fn selection_learning(
        &self,
        candidate_id: u32,
        input_code_len: usize,
    ) -> Result<(&'a CandidateMetadata, LearningSelectionSignal), YivacyError> {
        let metadata = self
            .learning
            .metadata(candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        let signal = candidate_selection_signal(self.candidates, candidate_id, input_code_len)
            .expect("selected candidate is in the current candidate list");
        Ok((metadata, signal))
    }

    pub(super) fn next_id(&self) -> u32 {
        self.learning.next_id()
    }
}

impl CandidateBatch {
    pub(super) fn view(&self) -> CandidateBatchView<'_> {
        self.learning.view(&self.candidates)
    }
}

impl Session {
    pub(super) fn candidate_input(
        &self,
        code: String,
        selection_history: &[PartialSelection],
    ) -> CandidateInput {
        CandidateInput {
            code,
            selection_history: selection_history.to_vec(),
            analysis_cache: self.analysis_cache.clone(),
            next_candidate_id: self.candidate_learning.next_id(),
        }
    }

    pub(super) fn apply_candidates(
        &mut self,
        result: CandidateComputation,
        status: Option<SnapshotStatus>,
    ) -> HandleResult {
        let CandidateComputation {
            batch,
            analysis_cache,
        } = result;
        let status = status.unwrap_or_else(|| {
            derive_status(
                self.input.is_empty(),
                self.selected_text.is_empty(),
                batch.candidates.is_empty(),
            )
        });
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = batch.timings;
        }
        let snapshot =
            yivacy_rules::measure_stage!(&mut self.last_candidate_timings, snapshot_ns, {
                super::session::make_snapshot(
                    &self.selected_text,
                    &self.input,
                    batch.segments,
                    batch.candidates,
                    status,
                    None,
                )
            });
        self.candidate_learning = batch.learning;
        self.analysis_cache = analysis_cache;
        self.candidates_current = true;
        self.publish(snapshot)
    }
}

impl Engine {
    pub(super) fn resolve_mode<'a>(&self, raw_input: &'a str) -> Option<ModeMatch<'a>> {
        self.extension_resources.mode_registry.resolve(raw_input)
    }

    pub(super) fn compute(
        &self,
        input: &CandidateInput,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateComputation>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let (ranked, analysis) = if input.code.is_empty() {
            (
                CandidateBatch {
                    #[cfg(feature = "benchmark-timings")]
                    timings: CandidateStageTimings::default(),
                    segments: Vec::new(),
                    candidates: Vec::new(),
                    learning: CandidateLearning::new(input.next_candidate_id),
                },
                None,
            )
        } else {
            let Some(result) = self.rank_candidates_with_cancellation(
                &input.code,
                input.next_candidate_id,
                &input.selection_history,
                input.analysis_cache.as_deref(),
                cancellation,
            )?
            else {
                return Ok(None);
            };
            result
        };
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        Ok(Some(CandidateComputation {
            batch: ranked,
            analysis_cache: analysis.map(Arc::new),
        }))
    }
}

impl Engine {
    fn rank_extension_candidates(
        &self,
        mode: &ModeMatch<'_>,
        code: &str,
        next_candidate_id: u32,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateBatch>, YivacyError> {
        let uncancelled = AtomicBool::new(false);
        let cancellation = cancellation.unwrap_or(&uncancelled);
        let results = self
            .extension_resources
            .mode_registry
            .query(mode, cancellation)?;
        if is_cancelled(Some(cancellation)) {
            return Ok(None);
        }
        let consumed_code_len = u16::try_from(code.chars().count())
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let mut seen = BTreeSet::new();
        let mut candidates = Vec::new();
        let mut learning = CandidateLearning::new(next_candidate_id);
        for result in results {
            if is_cancelled(Some(cancellation)) {
                return Ok(None);
            }
            if result.text.is_empty()
                || result.text.encode_utf16().count() > MAX_COMMIT_UTF16
                || !seen.insert(result.text.clone())
            {
                continue;
            }
            let candidate_text = result.text.clone();
            let candidate_id = learning.assign(CandidateMetadata {
                canonical_text: result.text,
                token_path: Vec::new(),
                learning_policy: LearningPolicy::Skip,
            })?;
            let candidate = Candidate {
                id: candidate_id,
                text: candidate_text,
                consumed_code_len,
                code: code.to_owned(),
                source: CandidateSource::Generated,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: result.annotation,
            };
            candidates.push(candidate);
        }
        Ok(Some(CandidateBatch {
            #[cfg(feature = "benchmark-timings")]
            timings: CandidateStageTimings::default(),
            segments: Vec::new(),
            candidates,
            learning,
        }))
    }

    fn rank_candidates_with_cancellation(
        &self,
        code: &str,
        next_candidate_id: u32,
        prior_selections: &[PartialSelection],
        previous_analysis: Option<&yivacy_model::SegmentationAnalysis>,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<(CandidateBatch, Option<yivacy_model::SegmentationAnalysis>)>, YivacyError>
    {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        if let Some(mode) = self.resolve_mode(code) {
            return Ok(self
                .rank_extension_candidates(&mode, code, next_candidate_id, cancellation)?
                .map(|ranked| (ranked, None)));
        }
        let canonical_code = canonicalize_code(code);
        let single_final_query = is_single_final_query(code, &canonical_code);
        let correction_edits = if single_final_query {
            0
        } else {
            self.max_correction_edits
        };
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_mut))]
        let mut timings = CandidateStageTimings::default();
        let analysis = if let Some(cancellation) = cancellation {
            yivacy_rules::measure_stage!(&mut timings, analysis_ns, {
                yivacy_model::SegmentationAnalysis::new_incremental_cancellable(
                    &self.dictionary,
                    code,
                    correction_edits,
                    previous_analysis,
                    cancellation,
                )
            })
        } else {
            Some(yivacy_rules::measure_stage!(&mut timings, analysis_ns, {
                yivacy_model::SegmentationAnalysis::new_incremental(
                    &self.dictionary,
                    code,
                    correction_edits,
                    previous_analysis,
                )
            }))
        };
        let Some(analysis) = analysis else {
            return Ok(None);
        };
        let Some(ranked) = self.rank_candidates_inner(
            code,
            &canonical_code,
            single_final_query,
            next_candidate_id,
            prior_selections,
            &analysis,
            cancellation,
            timings,
        )?
        else {
            return Ok(None);
        };
        Ok(Some((ranked, Some(analysis))))
    }

    #[allow(clippy::too_many_arguments)]
    fn rank_candidates_inner(
        &self,
        code: &str,
        canonical_code: &str,
        single_final_query: bool,
        next_candidate_id: u32,
        prior_selections: &[PartialSelection],
        analysis: &yivacy_model::SegmentationAnalysis,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(
            not(feature = "benchmark-timings"),
            allow(unused_mut, unused_variables)
        )]
        mut timings: CandidateStageTimings,
    ) -> Result<Option<CandidateBatch>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let parameters = self.dictionary.parameters();
        let Some(mut segments) = yivacy_rules::measure_stage!(&mut timings, segments_ns, {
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
        let multi_syllable_query = code.contains('\'') || has_multi_syllable_path(code);
        // The stages below share this length; `analysis` is always built from
        // this same `code`, so no later stage re-derives it.
        let input_code_len = code.chars().count();
        let flattened_code_len = code.chars().filter(|character| *character != '\'').count();
        let beam_settings = yivacy_model::BeamSearchSettings::new(
            parameters.decoder.beam_width,
            if single_final_query || self.max_correction_edits == 0 {
                parameters.decoder.max_word_candidates
            } else {
                parameters.decoder.max_word_candidates
                    + parameters.decoder.max_correction_candidates
            },
        )
        .with_context_settings(
            self.user_context_weight_percent,
            self.boundary_penalty_units,
            parameters.decoder.paths_per_context,
        );
        let mut dictionary_context_ranks = DictionaryContextRanks::default();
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
            if multi_syllable_query {
                apply_multi_syllable_length_discount(candidate, parameters);
            }
            apply_incomplete_code_penalty(candidate, input_code_len, parameters);
        };
        let Some(mut exact_candidates) =
            yivacy_rules::measure_stage!(&mut timings, exact_candidates_ns, {
                yivacy_model::exact_candidates_with_analysis(
                    &self.dictionary,
                    analysis,
                    parameters.decoder.max_word_candidates,
                    &mut rank_dictionary_candidate,
                    cancellation,
                )
            })
        else {
            return Ok(None);
        };
        // Direct texts are used to recognize decoded candidates already covered by exact lookup.
        let direct_texts = yivacy_rules::measure_stage!(&mut timings, direct_texts_ns, {
            yivacy_model::exact_texts_with_analysis(&self.dictionary, analysis)
        });
        let mut beam_timings = yivacy_model::BeamStageTimings::default();
        let decoded_sentences = yivacy_rules::measure_stage!(&mut timings, decode_beam_ns, {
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
                apply_multi_syllable_length_discount(&mut decoded.candidate, parameters);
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
            (!candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
                && match_kind(candidate, path) == yivacy_model::CandidateMatchKind::FullSpelling)
                .then_some(candidate.score_q16)
        };
        let best_complete_score = yivacy_rules::measure_stage!(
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
            user_context: user_context_for_ranking,
            flattened_code_len,
            best_complete_score,
        };
        let (mut decoded_paths, mut supplemental_candidates) = yivacy_rules::measure_stage!(
            &mut timings,
            decoded_merge_ns,
            merge_decoded_beam_results(decoded_sentences, &ranking_context, &mut exact_candidates)
        );
        let best_full_pinyin_score = yivacy_rules::measure_stage!(
            &mut timings,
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
            |candidate: &mut Candidate,
             path: Option<&[LearningToken]>,
             complete_score: Option<i32>| {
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
        let Some(abbreviations) = yivacy_rules::measure_stage!(&mut timings, abbreviation_ns, {
            yivacy_model::abbreviation_candidates(
                &self.dictionary,
                code,
                parameters.decoder.max_prefix_entries,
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
        yivacy_rules::measure_stage!(&mut timings, learning_paths_ns, {
            for candidate in &abbreviations {
                if decoded_paths
                    .get(candidate.consumed_code_len, &candidate.text)
                    .is_none()
                {
                    let Some(token_path) = reading_cache.path(candidate, cancellation) else {
                        return Ok(None);
                    };
                    if !token_path.is_empty() {
                        decoded_paths.insert(candidate, token_path);
                    }
                }
            }
        });
        supplemental_candidates.extend(abbreviations);
        let complete_code_exists = exact_candidates.iter().any(|candidate| {
            !candidate
                .attributes
                .contains(&CandidateAttribute::Abbreviation)
        });
        let Some(prefixes) = yivacy_rules::measure_stage!(&mut timings, prefix_recall_ns, {
            let rank_prefix = |candidate: &mut Candidate| {
                #[cfg(feature = "benchmark-timings")]
                {
                    timings.prefix_rows_scored += 1;
                }
                rank_dictionary_candidate(candidate);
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
            let bounds = (initial_context.is_empty() && user_context_for_ranking.is_none())
                .then_some(PrefixScoreBounds {
                    multi_syllable_query,
                    flattened_code_len,
                    complete_code_exists,
                });
            yivacy_model::prefix_candidates(
                &self.dictionary,
                analysis.code(),
                parameters.decoder.max_prefix_entries,
                rank_prefix,
                bounds,
                |prefix_singles| {
                    let exact_singles = exact_candidates.iter().filter(|candidate| {
                        !single_final_query
                            || !candidate
                                .attributes
                                .contains(&CandidateAttribute::Abbreviation)
                    });
                    let prefix_singles = prefix_singles.filter(|candidate| {
                        !single_final_query && !direct_texts.contains(candidate.text.as_str())
                    });
                    self.visible_single_score_floor(
                        code,
                        input_code_len,
                        prior_selections,
                        exact_singles,
                        prefix_singles,
                    )
                },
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
                yivacy_rules::measure_stage!(&mut timings, prefix_unit_candidates_ns, {
                    yivacy_model::prefix_unit_candidates_with_ranking(
                        &self.dictionary,
                        analysis,
                        parameters.decoder.max_word_candidates,
                        &mut rank_dictionary_candidate,
                        cancellation,
                    )
                })
            else {
                return Ok(None);
            };
            partial_candidates = candidates;
        }
        let Some(finalized) = self.finalize_candidates(
            code,
            canonical_code,
            prior_selections,
            input_code_len,
            exact_candidates,
            supplemental_candidates,
            partial_candidates,
            &decoded_paths,
            &mut reading_cache,
            next_candidate_id,
            &mut segments,
            &mut timings,
            cancellation,
        )?
        else {
            return Ok(None);
        };
        let FinalizedCandidates {
            learning,
            candidates: ranked,
        } = finalized;
        yivacy_rules::measure_stage!(&mut timings, cleanup_ns, {
            drop(reading_cache);
            drop(dictionary_context_ranks);
            drop(dictionary_match_kinds);
            drop(direct_texts);
            drop(decoded_paths);
        });
        Ok(Some(CandidateBatch {
            #[cfg(feature = "benchmark-timings")]
            timings,
            segments,
            candidates: ranked,
            learning,
        }))
    }
}

/// Final ranking: merge the recall sources, resolve learning paths, apply
/// display limits, then assign candidate ids.
struct FinalizedCandidates {
    learning: CandidateLearning,
    candidates: Vec<Candidate>,
}

impl Engine {
    fn visible_single_score_floor<'a, 'b>(
        &self,
        code: &str,
        input_code_len: usize,
        prior_selections: &[PartialSelection],
        exact_singles: impl Iterator<Item = &'a Candidate>,
        prefix_singles: impl Iterator<Item = &'b Candidate>,
    ) -> Option<i32> {
        const PROTECTED_RANK: usize = 5;
        let selected_utf16: usize = prior_selections
            .iter()
            .map(|selection| selection.rendered_text.encode_utf16().count())
            .sum();
        let emojis = if self.extension_config.emoji_enabled {
            self.extension_resources.emoji_table.lookup(code)
        } else {
            &[]
        };
        let mut best: Vec<(i32, String)> = Vec::with_capacity(PROTECTED_RANK + 1);
        let mut observe = |candidate: &Candidate| {
            if usize::from(candidate.consumed_code_len) != input_code_len
                || candidate.source != CandidateSource::Dictionary
                || candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                || candidate.text.chars().count() != 1
                || (best.len() == PROTECTED_RANK
                    && best[PROTECTED_RANK - 1].0 >= candidate.score_q16)
            {
                return;
            }
            let rendered =
                if self.extension_config.opencc_profile == yivacy_rules::OpenCcProfile::Unchanged {
                    Cow::Borrowed(candidate.text.as_str())
                } else {
                    Cow::Owned(
                        self.extension_resources
                            .text_converter
                            .convert(&candidate.text, self.extension_config.opencc_profile),
                    )
                };
            if selected_utf16 + rendered.encode_utf16().count() > MAX_COMMIT_UTF16
                || emojis
                    .iter()
                    .any(|value| value.emoji.as_str() == rendered.as_ref())
            {
                return;
            }
            if let Some(index) = best
                .iter()
                .position(|(_, text)| text.as_str() == rendered.as_ref())
            {
                if best[index].0 >= candidate.score_q16 {
                    return;
                }
                best.remove(index);
            }
            let index = best.partition_point(|(score, _)| *score >= candidate.score_q16);
            best.insert(index, (candidate.score_q16, rendered.into_owned()));
            best.truncate(PROTECTED_RANK);
        };
        exact_singles.for_each(&mut observe);
        prefix_singles.for_each(observe);
        // Single characters survive the word budget. Merging a dictionary
        // identity can only raise its score, and display dedup keeps its best row.
        best.get(PROTECTED_RANK - 1).map(|(score, _)| *score)
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize_candidates(
        &self,
        code: &str,
        canonical_code: &str,
        prior_selections: &[PartialSelection],
        input_code_len: usize,
        exact_candidates: Vec<Candidate>,
        supplemental_candidates: Vec<Candidate>,
        partial_candidates: Vec<Candidate>,
        decoded_paths: &DecodedPaths,
        reading_cache: &mut CandidateReadingCache<'_>,
        next_candidate_id: u32,
        segments: &mut [Segment],
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<FinalizedCandidates>, YivacyError> {
        let mut ranked = yivacy_rules::measure_stage!(timings, final_merge_ns, {
            let mut all_candidates = exact_candidates;
            all_candidates.extend(supplemental_candidates);
            all_candidates.extend(partial_candidates);
            rank_final_candidates(all_candidates, canonical_code, self.dictionary.parameters())
        });
        let (learning, ranked) = yivacy_rules::measure_stage!(timings, learning_paths_ns, {
            let selected_utf16: usize = prior_selections
                .iter()
                .map(|selection| selection.rendered_text.encode_utf16().count())
                .sum();
            let mut final_candidates = Vec::with_capacity(ranked.len() + 1);
            let mut displayed = BTreeSet::new();
            for mut candidate in ranked.drain(..) {
                if is_cancelled(cancellation) {
                    return Ok(None);
                }
                let canonical_text = candidate.text.clone();
                let mut token_path = Vec::new();
                if !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                    && candidate.source == CandidateSource::Dictionary
                {
                    token_path = match decoded_paths
                        .get(candidate.consumed_code_len, &canonical_text)
                    {
                        Some(path) => path.to_vec(),
                        None => {
                            let Some(path) = reading_cache.path(&candidate, cancellation) else {
                                return Ok(None);
                            };
                            path
                        }
                    };
                }
                if candidate.source == CandidateSource::Dictionary {
                    candidate.text = self
                        .extension_resources
                        .text_converter
                        .convert(&candidate.text, self.extension_config.opencc_profile);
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
                final_candidates.push((
                    candidate,
                    CandidateMetadata {
                        canonical_text,
                        token_path,
                        learning_policy: LearningPolicy::Learn,
                    },
                ));
            }
            if self.extension_config.emoji_enabled {
                let mut emoji_candidates = Vec::new();
                for value in self
                    .extension_resources
                    .emoji_table
                    .lookup(code)
                    .iter()
                    .filter(|value| {
                        selected_utf16 + value.emoji.encode_utf16().count() <= MAX_COMMIT_UTF16
                    })
                {
                    if is_cancelled(cancellation) {
                        return Ok(None);
                    }
                    emoji_candidates.push((
                        Candidate {
                            id: 0,
                            text: value.emoji.clone(),
                            consumed_code_len: u16::try_from(input_code_len)
                                .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?,
                            code: code.to_owned(),
                            source: CandidateSource::Generated,
                            score_q16: 0,
                            attributes: Vec::new(),
                            annotation: value.label.clone(),
                        },
                        CandidateMetadata {
                            canonical_text: value.emoji.clone(),
                            token_path: Vec::new(),
                            learning_policy: LearningPolicy::Skip,
                        },
                    ));
                }
                if !emoji_candidates.is_empty() {
                    final_candidates.retain(|(candidate, _)| {
                        usize::from(candidate.consumed_code_len) != input_code_len
                            || !emoji_candidates
                                .iter()
                                .any(|(emoji, _)| emoji.text == candidate.text)
                    });
                    let position = final_candidates.len().min(2);
                    final_candidates.splice(position..position, emoji_candidates);
                }
            }
            let mut learning = CandidateLearning::new(next_candidate_id);
            ranked.reserve(final_candidates.len());
            for (mut candidate, metadata) in final_candidates {
                candidate.id = learning.assign(metadata)?;
                ranked.push(candidate);
            }
            (learning, ranked)
        });
        let segment_offset = u16::try_from(
            prior_selections
                .iter()
                .map(|selection| selection.rendered_text.chars().count())
                .sum::<usize>(),
        )
        .unwrap_or(u16::MAX);
        for segment in segments {
            segment.start = segment.start.saturating_add(segment_offset);
            segment.end = segment.end.saturating_add(segment_offset);
        }
        #[cfg(feature = "benchmark-timings")]
        {
            timings.learning_bucket_scans = reading_cache.bucket_scans;
            timings.learning_rows_scanned = reading_cache.rows_scanned;
        }
        Ok(Some(FinalizedCandidates {
            learning,
            candidates: ranked,
        }))
    }
}

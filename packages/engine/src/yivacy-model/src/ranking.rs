//! Deep post-decoding ranking, scoring policy, and candidate finalization.

use crate::analysis::{CandidateMatchKind, ReadingCache, SegmentationAnalysis};
use crate::beam::DecodedCandidate;
use crate::octagram::PreparedOctagramContext;
use crate::recall::{candidate_order, retain_candidate_budget, PrefixScoreBounds};
use crate::scoring::{
    multi_syllable_length_penalty, score_dictionary_text_with_context, subtract_prefix_penalties,
    BeamModelSettings, BeamScoringContext, RootScoringPath,
};
use crate::timings::CandidateStageTimings;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_rules::EngineParameters;
use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateSource, ContextScoreSnapshot,
    LearningToken, Segment, YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

/// One candidate with the learning data resolved for it.
pub struct RefreshedCandidate {
    /// The display text and score this candidate is ranked by.
    pub candidate: Candidate,
    /// The dictionary text before text projection.
    pub canonical_text: String,
    pub token_path: Vec<LearningToken>,
}

/// Host projection applied to dictionary text before display.
pub trait CandidateTextProjection {
    fn project(&self, text: &str) -> String;

    fn is_identity(&self) -> bool {
        false
    }
}

/// Learning paths indexed by the candidate's consumed length and text.
#[derive(Default)]
pub(crate) struct DecodedPaths(BTreeMap<u16, BTreeMap<String, Vec<LearningToken>>>);

impl DecodedPaths {
    pub(crate) fn insert(&mut self, candidate: &Candidate, path: Vec<LearningToken>) {
        self.0
            .entry(candidate.consumed_code_len)
            .or_default()
            .insert(candidate.text.clone(), path);
    }

    pub(crate) fn get(&self, consumed_code_len: u16, text: &str) -> Option<&[LearningToken]> {
        self.0.get(&consumed_code_len)?.get(text).map(Vec::as_slice)
    }
}

/// Coordinates candidate scoring, supplemental capping, and final merging for one refresh.
pub(crate) struct CandidateRanker<'a> {
    dictionary: &'a MemoryDictionary,
    analysis: &'a SegmentationAnalysis,
    reading_cache: ReadingCache<'a>,
    model_settings: &'a BeamModelSettings,
    scoring: BeamScoringContext<'a>,
    root_path: RootScoringPath<'a>,
    root_octagram_context: Option<PreparedOctagramContext>,
    direct_texts: BTreeSet<String>,
    exact_candidates: Vec<Candidate>,
    supplemental_candidates: Vec<Candidate>,
    decoded_paths: DecodedPaths,
    abbreviation_codes: HashMap<u16, HashMap<String, String>>,
    prefix_completion_keys: HashMap<u16, HashSet<String>>,
    canonical_code: &'a str,
    input_code_len: usize,
    flattened_code_len: usize,
    multi_syllable_query: bool,
    single_final_query: bool,
    single_syllable_query: bool,
    single_canonical_syllable: bool,
    best_complete_score: Option<i32>,
    best_full_pinyin_score: Option<i32>,
    complete_code_exists: bool,
}

impl<'a> CandidateRanker<'a> {
    pub(crate) fn new(
        dictionary: &'a MemoryDictionary,
        analysis: &'a SegmentationAnalysis,
        model_settings: &'a BeamModelSettings,
        scoring: BeamScoringContext<'a>,
        canonical_code: &'a str,
        multi_syllable_query: bool,
        single_final_query: bool,
    ) -> Self {
        let code = analysis.code();
        let input_code_len = code.chars().count();
        let flattened_code_len = code.chars().filter(|character| *character != '\'').count();
        let has_separator = code.contains('\'');
        let single_canonical_syllable =
            !has_separator && yivacy_pinyin::is_pinyin_syllable(canonical_code);
        let single_syllable_query =
            single_canonical_syllable || (!has_separator && input_code_len == 1);
        let root_path = RootScoringPath::new(scoring.initial_context, scoring.octagram_context);
        let root_octagram_context = scoring.prepared_octagram_context(&root_path, None);
        Self {
            dictionary,
            analysis,
            reading_cache: ReadingCache::new(dictionary),
            model_settings,
            scoring,
            root_path,
            root_octagram_context,
            direct_texts: BTreeSet::new(),
            exact_candidates: Vec::new(),
            supplemental_candidates: Vec::new(),
            decoded_paths: DecodedPaths::default(),
            abbreviation_codes: HashMap::new(),
            prefix_completion_keys: HashMap::new(),
            canonical_code,
            input_code_len,
            flattened_code_len,
            multi_syllable_query,
            single_final_query,
            single_syllable_query,
            single_canonical_syllable,
            best_complete_score: None,
            best_full_pinyin_score: None,
            complete_code_exists: false,
        }
    }

    pub(crate) fn is_single_syllable_query(&self) -> bool {
        self.single_syllable_query
    }

    pub(crate) fn score_dictionary_candidate(
        &mut self,
        candidate: &mut Candidate,
        cancellation: Option<&AtomicBool>,
    ) {
        self.apply_dictionary_context_rank(candidate, cancellation);
        let parameters = self.analysis.parameters();
        if self.multi_syllable_query {
            apply_multi_syllable_length_discount(candidate, parameters);
        }
        apply_incomplete_code_penalty(candidate, self.input_code_len, parameters);
    }

    pub(crate) fn set_exact_results(
        &mut self,
        exact_candidates: Vec<Candidate>,
        direct_texts: BTreeSet<String>,
    ) {
        let code = self.analysis.code();
        for candidate in &exact_candidates {
            if candidate.code != code {
                self.abbreviation_codes
                    .entry(candidate.consumed_code_len)
                    .or_default()
                    .insert(candidate.text.clone(), candidate.code.clone());
            }
        }
        self.exact_candidates = exact_candidates;
        self.direct_texts = direct_texts;
    }

    pub(crate) fn merge_beam_results(
        &mut self,
        mut decoded_sentences: Vec<DecodedCandidate>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) {
        let parameters = self.analysis.parameters();
        if self.multi_syllable_query {
            for decoded in &mut decoded_sentences {
                apply_multi_syllable_length_discount(&mut decoded.candidate, parameters);
            }
        }
        self.best_complete_score = yivacy_rules::measure_stage!(timings, classification_ns, {
            self.exact_candidates
                .iter()
                .map(|candidate| (candidate, None))
                .chain(
                    decoded_sentences
                        .iter()
                        .map(|decoded| (&decoded.candidate, Some(decoded.token_path.as_slice()))),
                )
                .filter(|(_, path)| {
                    !Self::path_uses_penalized_embedded_literal(self.analysis, *path)
                })
                .filter_map(|(candidate, path)| {
                    Self::full_spelling_score(
                        self.dictionary,
                        self.analysis,
                        &mut self.reading_cache,
                        candidate,
                        path,
                    )
                })
                .max()
        });

        let (decoded_paths, mut supplemental_candidates) =
            yivacy_rules::measure_stage!(timings, decoded_merge_ns, {
                self.merge_decoded_beam_results(decoded_sentences)
            });
        let flattened_input = yivacy_pinyin::strip_code_separators(self.analysis.code());
        let best_full_pinyin_score = if self.single_syllable_query
            && !self.single_canonical_syllable
        {
            None
        } else {
            yivacy_rules::measure_stage!(timings, classification_ns, {
                self.exact_candidates
                    .iter()
                    .filter(|candidate| {
                        !candidate
                            .attributes
                            .contains(&CandidateAttribute::Abbreviation)
                            && (!self.single_syllable_query
                                || !crate::recall::is_ascii_word_text(&candidate.text))
                            && (candidate.code == self.analysis.code()
                                || candidate.code == self.canonical_code
                                || candidate.code == flattened_input)
                    })
                    .map(|candidate| (candidate, None))
                    .chain(
                        supplemental_candidates
                            .iter()
                            .filter(|candidate| {
                                (!self.single_syllable_query
                                    || !crate::recall::is_ascii_word_text(&candidate.text))
                                    && (candidate.code == self.analysis.code()
                                        || candidate.code == self.canonical_code)
                            })
                            .map(|candidate| {
                                (
                                    candidate,
                                    decoded_paths.get(candidate.consumed_code_len, &candidate.text),
                                )
                            }),
                    )
                    .filter(|(_, path)| {
                        !Self::path_uses_penalized_embedded_literal(self.analysis, *path)
                    })
                    .filter_map(|(candidate, path)| {
                        Self::full_spelling_score(
                            self.dictionary,
                            self.analysis,
                            &mut self.reading_cache,
                            candidate,
                            path,
                        )
                    })
                    .max()
            })
        };
        self.best_full_pinyin_score = best_full_pinyin_score;

        if let Some(full_score) = self.best_full_pinyin_score {
            if self.single_syllable_query {
                shift_below_cap(&mut self.exact_candidates, full_score, |_, candidate| {
                    !candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
                        && candidate
                            .attributes
                            .contains(&CandidateAttribute::Abbreviation)
                });
            }
            self.shift_supplemental_candidates(
                &mut supplemental_candidates,
                &decoded_paths,
                full_score,
            );
        }
        self.decoded_paths = decoded_paths;
        self.supplemental_candidates = supplemental_candidates;
        self.complete_code_exists = self.exact_candidates.iter().any(|candidate| {
            !candidate
                .attributes
                .contains(&CandidateAttribute::Abbreviation)
        });
    }

    fn prefix_has_learning_preference(
        &self,
        candidate: &Candidate,
        token_path: Option<&[LearningToken]>,
    ) -> bool {
        !self.single_syllable_query
            && candidate_has_learning_preference(candidate, token_path, self.scoring.user_context)
    }

    fn prefix_base_cap(&self) -> Option<i32> {
        [self.best_full_pinyin_score, self.best_complete_score]
            .into_iter()
            .flatten()
            .min()
    }

    fn shift_supplemental_candidates(
        &mut self,
        supplemental_candidates: &mut [Candidate],
        decoded_paths: &DecodedPaths,
        full_score: i32,
    ) {
        let groups: Vec<Option<ShiftGroup>> = supplemental_candidates
            .iter()
            .map(|candidate| {
                if candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                {
                    return None;
                }
                let path = decoded_paths.get(candidate.consumed_code_len, &candidate.text);
                match Self::match_kind(
                    self.dictionary,
                    self.analysis,
                    &mut self.reading_cache,
                    candidate,
                    path,
                ) {
                    CandidateMatchKind::Abbreviation => Some(ShiftGroup::Abbreviation),
                    CandidateMatchKind::PrefixCompletion => {
                        if self.prefix_has_learning_preference(candidate, path) {
                            Some(ShiftGroup::LearnedPrefix)
                        } else {
                            Some(ShiftGroup::BasePrefix)
                        }
                    }
                    _ => None,
                }
            })
            .collect();
        shift_below_cap(supplemental_candidates, full_score, |index, _| {
            groups[index] == Some(ShiftGroup::Abbreviation)
        });
        let prefix_cap = self.prefix_base_cap().unwrap_or(full_score);
        shift_below_cap(supplemental_candidates, prefix_cap, |index, _| {
            groups[index] == Some(ShiftGroup::BasePrefix)
        });
        shift_below_cap(supplemental_candidates, full_score, |index, _| {
            groups[index] == Some(ShiftGroup::LearnedPrefix)
        });
    }

    fn record_prefix_completion_key(&mut self, consumed_code_len: u16, text: &str) {
        self.prefix_completion_keys
            .entry(consumed_code_len)
            .or_default()
            .insert(text.to_owned());
    }

    pub(crate) fn record_abbreviations(&mut self, mut abbreviations: Vec<Candidate>) {
        if let Some(full_score) = self.best_full_pinyin_score {
            let is_abbr: Vec<bool> = abbreviations
                .iter()
                .map(|candidate| {
                    !candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
                        && Self::match_kind(
                            self.dictionary,
                            self.analysis,
                            &mut self.reading_cache,
                            candidate,
                            None,
                        ) == CandidateMatchKind::Abbreviation
                })
                .collect();
            shift_below_cap(&mut abbreviations, full_score, |index, _| is_abbr[index]);
        }
        let code = self.analysis.code();
        for candidate in &abbreviations {
            if candidate.code != code
                && self
                    .decoded_paths
                    .get(candidate.consumed_code_len, &candidate.text)
                    .is_none()
            {
                self.abbreviation_codes
                    .entry(candidate.consumed_code_len)
                    .or_default()
                    .insert(candidate.text.clone(), candidate.code.clone());
            }
        }
        self.supplemental_candidates.extend(abbreviations);
    }

    pub(crate) fn prefix_score_bounds(&self) -> Option<PrefixScoreBounds> {
        let parameters = self.analysis.parameters();
        let initial_context = self.scoring.initial_context;
        let context_adjustment_upper = if self.input_code_len <= 1
            || (self.scoring.has_initial_octagram_context() && self.scoring.octagram.is_some())
        {
            None
        } else if let Some(snapshot) = self.scoring.user_context {
            let history: Vec<_> = initial_context
                .iter()
                .map(|token| token.text.clone())
                .collect();
            snapshot.prefix_user_score_upper_bound_q16(
                &history,
                &yivacy_pinyin::strip_code_separators(self.analysis.code()),
                parameters
                    .ranking
                    .user_context_weight_percent
                    .min(parameters.ranking.max_user_context_weight_percent),
            )
        } else {
            Some(0)
        };
        context_adjustment_upper.map(|upper| PrefixScoreBounds {
            // Clipping the dictionary base plus the user score can
            // make a negative adjustment closer to zero.
            context_adjustment_upper_q16: upper.max(0),
            multi_syllable_query: self.multi_syllable_query,
            flattened_code_len: self.flattened_code_len,
            complete_code_exists: self.complete_code_exists,
        })
    }

    pub(crate) fn score_prefix_candidate(
        &mut self,
        candidate: &mut Candidate,
        cancellation: Option<&AtomicBool>,
    ) {
        self.score_dictionary_candidate(candidate, cancellation);
        apply_prefix_penalties(
            candidate,
            self.flattened_code_len,
            self.complete_code_exists,
            self.analysis.parameters(),
        );
    }

    pub(crate) fn record_prefixes(&mut self, mut prefixes: Vec<Candidate>) {
        prefixes.retain(|candidate| {
            usize::from(candidate.consumed_code_len) != self.input_code_len
                || !self.direct_texts.contains(candidate.text.as_str())
        });
        if let Some(base_cap) = self.prefix_base_cap() {
            let groups: Vec<Option<ShiftGroup>> = prefixes
                .iter()
                .map(|candidate| {
                    if candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
                        || Self::match_kind(
                            self.dictionary,
                            self.analysis,
                            &mut self.reading_cache,
                            candidate,
                            None,
                        ) != CandidateMatchKind::PrefixCompletion
                    {
                        return None;
                    }
                    let extends_input = candidate.code.chars().count() > self.flattened_code_len;
                    if extends_input && !self.prefix_has_learning_preference(candidate, None) {
                        Some(ShiftGroup::BasePrefix)
                    } else {
                        Some(ShiftGroup::LearnedPrefix)
                    }
                })
                .collect();
            shift_below_cap(&mut prefixes, base_cap, |index, _| {
                groups[index] == Some(ShiftGroup::BasePrefix)
            });
            if let Some(full_score) = self.best_full_pinyin_score {
                shift_below_cap(&mut prefixes, full_score, |index, _| {
                    groups[index] == Some(ShiftGroup::LearnedPrefix)
                });
            }
        }
        for candidate in &prefixes {
            if candidate.code.chars().count() > self.flattened_code_len
                && !self
                    .exact_candidates
                    .iter()
                    .any(|existing| same_candidate_path(existing, candidate))
            {
                self.record_prefix_completion_key(candidate.consumed_code_len, &candidate.text);
            }
        }
        self.supplemental_candidates.extend(prefixes);
        self.supplemental_candidates.retain(|candidate| {
            usize::from(candidate.consumed_code_len) != self.input_code_len
                || !self.direct_texts.contains(candidate.text.as_str())
        });
        if self.single_final_query {
            let user_context = self.scoring.user_context;
            let decoded_paths = &self.decoded_paths;
            self.exact_candidates.retain(|candidate| {
                !candidate
                    .attributes
                    .contains(&CandidateAttribute::Abbreviation)
                    || candidate_has_learning_preference(
                        candidate,
                        decoded_paths.get(candidate.consumed_code_len, &candidate.text),
                        user_context,
                    )
            });
            self.supplemental_candidates.retain(|candidate| {
                candidate_has_learning_preference(
                    candidate,
                    decoded_paths.get(candidate.consumed_code_len, &candidate.text),
                    user_context,
                )
            });
        }
        if self.exact_candidates.is_empty() && self.supplemental_candidates.is_empty() {
            let code = self.analysis.code();
            self.supplemental_candidates.push(Candidate {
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
    }

    pub(crate) fn record_partial_candidates(&mut self, candidates: Vec<Candidate>) {
        self.supplemental_candidates.extend(candidates);
    }

    /// Final ranking: merge recall sources, resolve learning paths, and apply display limits.
    pub(crate) fn finalize(
        mut self,
        projection: &dyn CandidateTextProjection,
        prior_utf16_len: usize,
        prior_char_len: usize,
        segments: &mut [Segment],
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> Result<Option<Vec<RefreshedCandidate>>, YivacyError> {
        let code = self.analysis.code();
        let parameters = self.analysis.parameters();
        let ranked = yivacy_rules::measure_stage!(timings, final_merge_ns, {
            let mut all_candidates = std::mem::take(&mut self.exact_candidates);
            all_candidates.extend(std::mem::take(&mut self.supplemental_candidates));
            let full_spelling_best = self
                .analysis
                .full_spelling_coverage
                .then_some(self.best_complete_score)
                .flatten();
            let merged = merge_regular_and_corrections(
                all_candidates,
                self.canonical_code,
                parameters,
                None,
                self.analysis.correction_edit_penalty_q16(),
                full_spelling_best,
            );
            let tagged = self.apply_bucket_quotas(merged, parameters);
            self.arrange_candidate_sections(tagged, parameters)
        });
        let Some(ranked) = yivacy_rules::measure_stage!(timings, learning_paths_ns, {
            self.resolve_final_candidates(ranked, projection, prior_utf16_len, code, cancellation)
        }) else {
            return Ok(None);
        };
        let segment_offset = u16::try_from(prior_char_len).unwrap_or(u16::MAX);
        for segment in segments {
            segment.start = segment.start.saturating_add(segment_offset);
            segment.end = segment.end.saturating_add(segment_offset);
        }
        #[cfg(feature = "benchmark-timings")]
        {
            timings.learning_bucket_scans = self.reading_cache.bucket_scans;
            timings.learning_rows_scanned = self.reading_cache.rows_scanned;
        }
        yivacy_rules::measure_stage!(timings, cleanup_ns, {
            drop(self);
        });
        Ok(Some(ranked))
    }

    fn resolve_final_candidates(
        &mut self,
        ranked: Vec<Candidate>,
        projection: &dyn CandidateTextProjection,
        prior_utf16_len: usize,
        code: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<RefreshedCandidate>> {
        let mut final_candidates = Vec::with_capacity(ranked.len());
        let identity_projection = projection.is_identity();
        let mut displayed = (!identity_projection).then(|| HashSet::with_capacity(ranked.len()));
        for mut candidate in ranked {
            if is_cancelled(cancellation) {
                return None;
            }
            let canonical_text =
                if candidate.source == CandidateSource::Dictionary && !identity_projection {
                    let projected = projection.project(&candidate.text);
                    candidate.annotation = candidate
                        .annotation
                        .map(|annotation| projection.project(&annotation));
                    std::mem::replace(&mut candidate.text, projected)
                } else {
                    candidate.text.clone()
                };
            let consumed = usize::from(candidate.consumed_code_len);
            let display_utf16 = prior_utf16_len + candidate.text.encode_utf16().count();
            let within_limit = if consumed == self.input_code_len {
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
                || displayed.as_mut().is_some_and(|seen| {
                    !seen.insert((candidate.consumed_code_len, candidate.text.clone()))
                })
            {
                continue;
            }
            let token_path =
                self.resolve_candidate_token_path(&candidate, &canonical_text, cancellation)?;
            final_candidates.push(RefreshedCandidate {
                candidate,
                canonical_text,
                token_path,
            });
        }
        Some(final_candidates)
    }

    fn resolve_candidate_token_path(
        &mut self,
        candidate: &Candidate,
        canonical_text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
            || candidate.source != CandidateSource::Dictionary
        {
            return Some(Vec::new());
        }
        if let Some(path) = self
            .decoded_paths
            .get(candidate.consumed_code_len, canonical_text)
        {
            return Some(path.to_vec());
        }
        let lookup_code = self
            .abbreviation_codes
            .get(&candidate.consumed_code_len)
            .and_then(|by_text| by_text.get(canonical_text))
            .map_or(candidate.code.as_str(), String::as_str);
        self.reading_cache
            .path_with_code(candidate, lookup_code, canonical_text, cancellation)
    }

    fn match_kind(
        dictionary: &MemoryDictionary,
        analysis: &SegmentationAnalysis,
        reading_cache: &mut ReadingCache<'_>,
        candidate: &Candidate,
        path: Option<&[LearningToken]>,
    ) -> CandidateMatchKind {
        if path.is_some() {
            return analysis.candidate_match_kind(dictionary, candidate, path);
        }
        reading_cache.match_kind(analysis, &candidate.code, &candidate.text)
    }

    fn full_spelling_score(
        dictionary: &MemoryDictionary,
        analysis: &SegmentationAnalysis,
        reading_cache: &mut ReadingCache<'_>,
        candidate: &Candidate,
        path: Option<&[LearningToken]>,
    ) -> Option<i32> {
        (!candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
            && Self::match_kind(dictionary, analysis, reading_cache, candidate, path)
                == CandidateMatchKind::FullSpelling)
            .then_some(candidate.score_q16)
    }

    fn path_uses_penalized_embedded_literal(
        analysis: &SegmentationAnalysis,
        path: Option<&[LearningToken]>,
    ) -> bool {
        let Some(tokens) = path.filter(|tokens| tokens.len() > 1) else {
            return false;
        };
        tokens.iter().any(|token| {
            token.reading.is_empty()
                && analysis
                    .edges
                    .iter()
                    .any(|edge| edge.penalize_embedded_ascii && edge.code == token.code)
        })
    }

    fn apply_dictionary_context_rank(
        &mut self,
        candidate: &mut Candidate,
        cancellation: Option<&AtomicBool>,
    ) {
        if self.scoring.user_context.is_none()
            && (!self.scoring.has_initial_octagram_context() || self.scoring.octagram.is_none())
        {
            return;
        }
        if is_cancelled(cancellation) {
            return;
        }
        let ends_input = usize::from(candidate.consumed_code_len) >= self.input_code_len;
        let (context_adjustment, attributes) = score_dictionary_text_with_context(
            &candidate.code,
            &candidate.text,
            ends_input,
            &self.scoring,
            &self.root_path,
            self.model_settings,
            self.root_octagram_context.as_ref(),
        );
        candidate.score_q16 = candidate.score_q16.saturating_add(context_adjustment);
        for attribute in attributes {
            append_attribute(&mut candidate.attributes, attribute);
        }
    }

    fn merge_decoded_beam_results(
        &mut self,
        decoded_sentences: Vec<DecodedCandidate>,
    ) -> (DecodedPaths, Vec<Candidate>) {
        let mut decoded_paths = DecodedPaths::default();
        let mut supplemental = Vec::with_capacity(decoded_sentences.len());
        for decoded in decoded_sentences {
            let is_direct = self.direct_texts.contains(decoded.candidate.text.as_str());
            if is_direct || decoded.token_path.len() == 1 {
                let mut decoded_candidate = decoded.candidate;
                let mut route_to_exact = true;
                if !decoded_candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                {
                    if let [token] = decoded.token_path.as_slice() {
                        decoded_candidate.code = token.code.clone();
                    }
                    if self.analysis.candidate_match_kind(
                        self.dictionary,
                        &decoded_candidate,
                        Some(&decoded.token_path),
                    ) == CandidateMatchKind::PrefixCompletion
                    {
                        if is_direct {
                            let has_learning_preference = self.prefix_has_learning_preference(
                                &decoded_candidate,
                                Some(&decoded.token_path),
                            );
                            cap_completion_score(
                                &mut decoded_candidate,
                                self.flattened_code_len,
                                self.best_complete_score,
                                has_learning_preference,
                            );
                        } else {
                            route_to_exact = false;
                        }
                        self.record_prefix_completion_key(
                            decoded_candidate.consumed_code_len,
                            &decoded_candidate.text,
                        );
                    }
                }
                let targets = if route_to_exact {
                    &mut self.exact_candidates
                } else {
                    &mut supplemental
                };
                upsert_decoded_candidate(
                    targets,
                    &mut decoded_paths,
                    decoded_candidate,
                    decoded.token_path,
                    route_to_exact,
                );
            } else {
                upsert_decoded_candidate(
                    &mut supplemental,
                    &mut decoded_paths,
                    decoded.candidate,
                    decoded.token_path,
                    false,
                );
            }
        }
        (decoded_paths, supplemental)
    }

    fn is_composed_sentence(&self, candidate: &Candidate) -> bool {
        usize::from(candidate.consumed_code_len) == self.input_code_len
            && !self.direct_texts.contains(candidate.text.as_str())
            && self
                .decoded_paths
                .get(candidate.consumed_code_len, &candidate.text)
                .is_some_and(|path| path.len() > 1)
    }

    fn classify_candidate(&self, candidate: &Candidate) -> CandidateRole {
        if yivacy_types::is_single_candidate_char(&candidate.text) {
            return CandidateRole::SingleChar;
        }
        if candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
        {
            return CandidateRole::Correction;
        }
        if usize::from(candidate.consumed_code_len) < self.input_code_len {
            return CandidateRole::PartialWord;
        }
        if self.is_composed_sentence(candidate) {
            return CandidateRole::ComposedSentence;
        }
        let is_prefix_completion = !candidate
            .attributes
            .contains(&CandidateAttribute::Abbreviation)
            && self
                .prefix_completion_keys
                .get(&candidate.consumed_code_len)
                .is_some_and(|keys| keys.contains(candidate.text.as_str()));
        if is_prefix_completion {
            return CandidateRole::PrefixCompletion;
        }
        CandidateRole::ExactWord
    }

    /// Classifies candidates once and retains each role within its own quota.
    fn apply_bucket_quotas(
        &self,
        candidates: Vec<Candidate>,
        parameters: &EngineParameters,
    ) -> Vec<(Candidate, CandidateRole)> {
        let decoder = &parameters.decoder;
        let mut tagged: Vec<_> = candidates
            .into_iter()
            .map(|candidate| {
                let role = self.classify_candidate(&candidate);
                (candidate, role)
            })
            .collect();
        let has_complete_non_prefix = tagged.iter().any(|(candidate, role)| {
            matches!(
                role,
                CandidateRole::ExactWord | CandidateRole::ComposedSentence
            ) || (self.single_canonical_syllable
                && *role == CandidateRole::SingleChar
                && !candidate
                    .attributes
                    .contains(&CandidateAttribute::Abbreviation)
                && candidate.code.chars().count() == self.flattened_code_len)
        });
        let prefix_limit = if has_complete_non_prefix {
            decoder.max_prefix_candidates
        } else {
            decoder
                .max_prefix_entries
                .max(decoder.max_prefix_candidates)
        };
        let mut counts = BucketCounts::default();
        tagged.retain(|(candidate, role)| {
            if counts.accept(*role, decoder, prefix_limit) {
                return true;
            }
            if is_exact_ascii_word(candidate, *role, self.input_code_len)
                && counts.reserved_exact_ascii < crate::recall::MAX_RESERVED_FRONT_ASCII_WORDS
            {
                counts.reserved_exact_ascii += 1;
                return true;
            }
            if is_full_ascii_sentence(candidate, *role, self.input_code_len)
                && counts.reserved_sentence_ascii < crate::recall::MAX_RESERVED_FRONT_ASCII_WORDS
            {
                counts.reserved_sentence_ascii += 1;
                return true;
            }
            false
        });
        tagged
    }

    /// Lays out the final candidate order: single characters placed last on
    /// multi-syllable queries, exact full-syllable matches first on single-syllable
    /// queries, then exact ASCII words onto the first page.
    fn arrange_candidate_sections(
        &self,
        tagged: Vec<(Candidate, CandidateRole)>,
        parameters: &EngineParameters,
    ) -> Vec<Candidate> {
        let mut arranged = self.place_single_chars(tagged);
        if self.input_code_len >= 2 {
            promote_exact_ascii_words(
                &mut arranged,
                parameters.decoder.words_before_single_chars,
                self.input_code_len,
            );
        }
        arranged
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect()
    }

    fn is_exact_single_syllable_match(&self, candidate: &Candidate, role: CandidateRole) -> bool {
        usize::from(candidate.consumed_code_len) == self.input_code_len
            && !candidate
                .attributes
                .contains(&CandidateAttribute::Abbreviation)
            && !candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
            && matches!(role, CandidateRole::SingleChar | CandidateRole::ExactWord)
            && !crate::recall::is_ascii_word_text(&candidate.text)
            && (candidate.code == self.analysis.code() || candidate.code == self.canonical_code)
    }

    /// Orders single characters according to the query shape: exact full-syllable
    /// matches lead on canonical single syllables, single letters keep score order,
    /// and multi-syllable or abbreviation queries place single characters last.
    fn place_single_chars(
        &self,
        tagged: Vec<(Candidate, CandidateRole)>,
    ) -> Vec<(Candidate, CandidateRole)> {
        if self.single_canonical_syllable {
            let (mut exact_matches, secondary): (Vec<_>, Vec<_>) =
                tagged.into_iter().partition(|(candidate, role)| {
                    self.is_exact_single_syllable_match(candidate, *role)
                });
            exact_matches.extend(secondary);
            return exact_matches;
        }
        if self.single_syllable_query {
            return tagged;
        }
        let (mut words, singles): (Vec<_>, Vec<_>) = tagged
            .into_iter()
            .partition(|(_, role)| *role != CandidateRole::SingleChar);
        words.extend(singles);
        words
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ShiftGroup {
    Abbreviation,
    BasePrefix,
    LearnedPrefix,
}

fn shift_below_cap(
    candidates: &mut [Candidate],
    cap: i32,
    matches: impl Fn(usize, &Candidate) -> bool,
) {
    let Some(max_score) = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| matches(index, candidate).then_some(candidate.score_q16))
        .max()
    else {
        return;
    };
    if max_score >= cap {
        let delta = max_score.saturating_sub(cap).saturating_add(1);
        for (index, candidate) in candidates.iter_mut().enumerate() {
            if matches(index, candidate) {
                candidate.score_q16 = candidate.score_q16.saturating_sub(delta);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateRole {
    SingleChar,
    Correction,
    ComposedSentence,
    PartialWord,
    PrefixCompletion,
    ExactWord,
}

#[derive(Default)]
struct BucketCounts {
    exact_words: usize,
    reserved_exact_ascii: usize,
    sentences: usize,
    reserved_sentence_ascii: usize,
    partial_words: usize,
    prefixes: usize,
    corrections: usize,
}

impl BucketCounts {
    fn accept(
        &mut self,
        role: CandidateRole,
        decoder: &yivacy_rules::DecoderParameters,
        prefix_limit: usize,
    ) -> bool {
        let (count, limit) = match role {
            CandidateRole::SingleChar => return true,
            CandidateRole::ExactWord => (&mut self.exact_words, decoder.max_word_candidates),
            CandidateRole::ComposedSentence => {
                (&mut self.sentences, decoder.max_sentence_candidates)
            }
            CandidateRole::PartialWord => {
                (&mut self.partial_words, decoder.max_partial_word_candidates)
            }
            CandidateRole::PrefixCompletion => (&mut self.prefixes, prefix_limit),
            CandidateRole::Correction => (&mut self.corrections, decoder.max_correction_candidates),
        };
        if *count >= limit {
            return false;
        }
        *count += 1;
        true
    }
}

fn is_full_ascii_dictionary_candidate(candidate: &Candidate, input_code_len: usize) -> bool {
    candidate.source == CandidateSource::Dictionary
        && usize::from(candidate.consumed_code_len) == input_code_len
        && !candidate
            .attributes
            .contains(&CandidateAttribute::Abbreviation)
        && !candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
        && crate::recall::is_ascii_word_text(&candidate.text)
}

fn is_exact_ascii_word(candidate: &Candidate, role: CandidateRole, input_code_len: usize) -> bool {
    role == CandidateRole::ExactWord
        && is_full_ascii_dictionary_candidate(candidate, input_code_len)
}

fn is_full_ascii_sentence(
    candidate: &Candidate,
    role: CandidateRole,
    input_code_len: usize,
) -> bool {
    role == CandidateRole::ComposedSentence
        && is_full_ascii_dictionary_candidate(candidate, input_code_len)
}

fn promote_exact_ascii_words(
    arranged: &mut Vec<(Candidate, CandidateRole)>,
    front_limit: usize,
    input_code_len: usize,
) {
    let front_end = front_limit.min(arranged.len());
    let max_reserved =
        crate::recall::MAX_RESERVED_FRONT_ASCII_WORDS.min(front_end.saturating_sub(1));
    if max_reserved == 0 {
        return;
    }
    let already_in_front = arranged[..front_end]
        .iter()
        .filter(|(candidate, role)| is_exact_ascii_word(candidate, *role, input_code_len))
        .count();
    let needed = max_reserved.saturating_sub(already_in_front);
    if needed == 0 {
        return;
    }
    let promote_indices: Vec<usize> = arranged
        .iter()
        .enumerate()
        .skip(front_end)
        .filter(|(_, (candidate, role))| is_exact_ascii_word(candidate, *role, input_code_len))
        .map(|(index, _)| index)
        .take(needed)
        .collect();
    if promote_indices.is_empty() {
        return;
    }
    let mut displaced_indices: Vec<usize> = (0..front_end)
        .rev()
        .filter(|&index| {
            !is_exact_ascii_word(&arranged[index].0, arranged[index].1, input_code_len)
        })
        .take(promote_indices.len())
        .collect();
    displaced_indices.reverse();

    let promoted = take_at(arranged, &promote_indices);
    let displaced = take_at(arranged, &displaced_indices);
    // Promoted words take the last front slots; displaced entries follow them.
    let insert_at = front_end - displaced.len();
    arranged.splice(insert_at..insert_at, promoted.into_iter().chain(displaced));
}

/// Removes the items at the ascending `indices`, returning them in order.
fn take_at<T>(items: &mut Vec<T>, indices: &[usize]) -> Vec<T> {
    let mut taken: Vec<T> = indices
        .iter()
        .rev()
        .map(|&index| items.remove(index))
        .collect();
    taken.reverse();
    taken
}

fn merge_candidate_winner(target: &mut Candidate, mut candidate: Candidate) -> bool {
    let replaces = candidate_order(&candidate, target) == Ordering::Less;
    if replaces {
        if candidate.annotation.is_none() {
            candidate.annotation = target.annotation.take();
        }
        *target = candidate;
    } else if target.annotation.is_none() {
        target.annotation = candidate.annotation;
    }
    replaces
}

fn upsert_decoded_candidate(
    targets: &mut Vec<Candidate>,
    decoded_paths: &mut DecodedPaths,
    candidate: Candidate,
    token_path: Vec<LearningToken>,
    update_on_equal: bool,
) {
    if let Some(target) = targets
        .iter_mut()
        .find(|existing| same_candidate_path(existing, &candidate))
    {
        let equal_order = candidate_order(&candidate, target) == Ordering::Equal;
        let replaced = merge_candidate_winner(target, candidate);
        if (replaced || (update_on_equal && equal_order)) && !token_path.is_empty() {
            decoded_paths.insert(target, token_path);
        }
    } else {
        if !token_path.is_empty() {
            decoded_paths.insert(&candidate, token_path);
        }
        targets.push(candidate);
    }
}

fn apply_multi_syllable_length_discount(candidate: &mut Candidate, parameters: &EngineParameters) {
    candidate.score_q16 = candidate
        .score_q16
        .saturating_sub(multi_syllable_length_penalty(
            yivacy_types::text_unit_len(&candidate.text),
            parameters,
        ));
}

fn apply_incomplete_code_penalty(
    candidate: &mut Candidate,
    input_code_len: usize,
    parameters: &EngineParameters,
) {
    let uncovered = input_code_len.saturating_sub(usize::from(candidate.consumed_code_len)) as i32;
    let penalty = uncovered.saturating_mul(parameters.ranking.incomplete_code_penalty_q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

fn cap_completion_score(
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

fn has_entry_learning_preference(model: &dyn ContextScoreSnapshot, code: &str, text: &str) -> bool {
    model.phrase_bonus_q16(code, text) > 0
        || model.word_preference_q16(text) > 0
        || model.is_permanent_phrase(code, text)
}

fn candidate_has_learning_preference(
    candidate: &Candidate,
    token_path: Option<&[LearningToken]>,
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> bool {
    let Some(model) = user_context else {
        return false;
    };
    has_entry_learning_preference(model, &candidate.code, &candidate.text)
        || token_path.is_some_and(|tokens| {
            tokens
                .iter()
                .any(|token| has_entry_learning_preference(model, &token.code, &token.text))
        })
}

/// Applies prefix penalties to a dictionary prefix candidate.
fn apply_prefix_penalties(
    candidate: &mut Candidate,
    flattened_code_len: usize,
    complete_code_exists: bool,
    parameters: &EngineParameters,
) {
    let extends_input = candidate.code.chars().count() > flattened_code_len;
    candidate.score_q16 = subtract_prefix_penalties(
        candidate.score_q16,
        complete_code_exists && extends_input,
        parameters,
    );
}

fn is_committable(candidate: &Candidate, input_code: &str) -> bool {
    candidate.code == input_code
        || candidate
            .attributes
            .contains(&CandidateAttribute::Abbreviation)
}

fn initial_gram_score(candidate: &Candidate) -> Option<i32> {
    candidate
        .attributes
        .contains(&CandidateAttribute::Gram)
        .then_some(candidate.score_q16)
}

fn push_merged_candidate(
    result: &mut Vec<Candidate>,
    mut current: Candidate,
    can_commit: bool,
    gram_score: Option<i32>,
    input_code: &str,
) {
    if can_commit {
        current.code = input_code.to_owned();
    }
    if gram_score.is_some_and(|score| score >= current.score_q16) {
        append_attribute(&mut current.attributes, CandidateAttribute::Gram);
    }
    result.push(current);
}

fn merge_candidates(
    mut candidates: Vec<Candidate>,
    input_code: &str,
    limit: Option<usize>,
) -> Vec<Candidate> {
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort_by(|left, right| {
        left.consumed_code_len
            .cmp(&right.consumed_code_len)
            .then_with(|| left.text.cmp(&right.text))
    });

    let mut result = Vec::with_capacity(candidates.len());
    let mut iter = candidates.into_iter();
    let mut current = iter.next().expect("non-empty candidates");
    let mut can_commit = is_committable(&current, input_code);
    let mut gram_score = initial_gram_score(&current);

    for candidate in iter {
        if same_candidate_path(&candidate, &current) {
            can_commit |= is_committable(&candidate, input_code);
            if let Some(score) = initial_gram_score(&candidate) {
                gram_score = Some(gram_score.map_or(score, |best| best.max(score)));
            }
            merge_candidate_winner(&mut current, candidate);
        } else {
            push_merged_candidate(&mut result, current, can_commit, gram_score, input_code);
            current = candidate;
            can_commit = is_committable(&current, input_code);
            gram_score = initial_gram_score(&current);
        }
    }
    push_merged_candidate(&mut result, current, can_commit, gram_score, input_code);

    result.sort_by(candidate_order);
    if let Some(limit) = limit {
        retain_candidate_budget(&mut result, limit);
    }
    result
}

fn same_candidate_path(left: &Candidate, right: &Candidate) -> bool {
    left.consumed_code_len == right.consumed_code_len && left.text == right.text
}

fn append_attribute(attributes: &mut Vec<CandidateAttribute>, attribute: CandidateAttribute) {
    if !attributes.contains(&attribute) {
        attributes.push(attribute);
        attributes.sort_unstable();
    }
}

fn append_correction_candidates(
    mut ranked: Vec<Candidate>,
    corrections: Vec<Candidate>,
    input_code: &str,
    limit: Option<usize>,
    parameters: &EngineParameters,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
) -> Vec<Candidate> {
    let input_code_len = input_code.chars().count();
    let (ordinary_floor, ordinary_best) = if full_spelling_best.is_some() {
        let mut floor: Option<i32> = None;
        let mut best: Option<i32> = None;
        for candidate in &ranked {
            if candidate.source == CandidateSource::Fallback
                || candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                || usize::from(candidate.consumed_code_len) != input_code_len
            {
                continue;
            }
            let is_abbrev = candidate
                .attributes
                .contains(&CandidateAttribute::Abbreviation);
            if !is_abbrev && candidate.code.chars().count() != input_code_len {
                continue;
            }
            let score = candidate.score_q16;
            floor = Some(floor.map_or(score, |current| current.min(score)));
            best = Some(best.map_or(score, |current| current.max(score)));
        }
        (floor, best)
    } else {
        (None, None)
    };
    let mut corrected = Vec::new();
    let mut corrected_words = 0;
    for mut candidate in corrections {
        if let Some(best_full) = full_spelling_best {
            let best_ordinary = ordinary_best.unwrap_or(best_full);
            let correction_can_compete = candidate
                .score_q16
                .saturating_add(correction_edit_penalty_q16)
                > best_ordinary;
            if !correction_can_compete
                || ordinary_floor.is_some_and(|floor| candidate.score_q16 <= floor)
            {
                continue;
            }
            candidate.score_q16 = candidate.score_q16.min(best_full.saturating_sub(1));
        }
        if ranked
            .iter()
            .chain(corrected.iter())
            .any(|existing: &Candidate| same_candidate_path(existing, &candidate))
        {
            continue;
        }
        let is_word = !yivacy_types::is_single_candidate_char(&candidate.text);
        if is_word && corrected_words == parameters.decoder.max_correction_candidates {
            continue;
        }
        corrected_words += usize::from(is_word);
        corrected.push(candidate);
    }
    if !corrected.is_empty() {
        ranked.extend(corrected);
        ranked.sort_by(candidate_order);
        if let Some(limit) = limit {
            retain_candidate_budget(&mut ranked, limit);
        }
    }
    ranked
}

fn merge_regular_and_corrections(
    candidates: Vec<Candidate>,
    input_code: &str,
    parameters: &EngineParameters,
    budget_limit: Option<usize>,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
) -> Vec<Candidate> {
    let (corrections, regular): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|candidate| {
        candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
    });
    let regular = merge_candidates(regular, input_code, budget_limit);
    let corrections = merge_candidates(
        corrections,
        input_code,
        Some(parameters.decoder.max_correction_candidates),
    );
    append_correction_candidates(
        regular,
        corrections,
        input_code,
        budget_limit,
        parameters,
        correction_edit_penalty_q16,
        full_spelling_best,
    )
}

/// Merges each recall source with the same score cutoffs and word budgets.
#[cfg(test)]
pub(crate) fn rank_final_candidates(
    candidates: Vec<Candidate>,
    input_code: &str,
    parameters: &EngineParameters,
) -> Vec<Candidate> {
    let input_code_len = input_code.chars().count();
    let full_spelling_best = candidates
        .iter()
        .filter(|candidate| {
            candidate.source != CandidateSource::Fallback
                && !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                && !candidate
                    .attributes
                    .contains(&CandidateAttribute::Abbreviation)
                && usize::from(candidate.consumed_code_len) == input_code_len
                && candidate.code.chars().count() == input_code_len
        })
        .map(|candidate| candidate.score_q16)
        .max();
    let penalty_q16 = if full_spelling_best.is_some() {
        parameters.ranking.full_spelling_correction_edit_penalty_q16
    } else {
        parameters.ranking.correction_edit_penalty_q16
    };
    merge_regular_and_corrections(
        candidates,
        input_code,
        parameters,
        Some(parameters.decoder.max_word_candidates),
        penalty_q16,
        full_spelling_best,
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ranking);
}

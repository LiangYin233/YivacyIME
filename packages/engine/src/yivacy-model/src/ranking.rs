//! Deep post-decoding ranking, scoring policy, and candidate finalization.

use crate::analysis::{CandidateMatchKind, SegmentationAnalysis};
use crate::beam::DecodedCandidate;
use crate::octagram::PreparedOctagramContext;
use crate::recall::{
    candidate_order, retain_candidate_budget_by, PrefixScoreBounds, RecalledCandidate,
};
use crate::reranker::NeuralReranker;
use crate::scoring::{
    score_dictionary_text_with_context, subtract_prefix_penalties, BeamModelSettings,
    BeamScoringContext, RootScoringPath, ScoredPathContext,
};
use crate::timings::CandidateStageTimings;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_rules::{decoder_defaults, ranking_defaults, RerankerParameters};
use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateSource, ContextScoreSnapshot,
    LearningToken, YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;

/// One candidate with the learning data resolved for it.
#[derive(Clone, Debug, Eq, PartialEq)]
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

pub(crate) struct RankedEntry {
    pub(crate) candidate: Candidate,
    key_id: Option<u32>,
    match_kind: CandidateMatchKind,
    lookup_code: Option<String>,
    token_path: Vec<LearningToken>,
    uses_penalized_embedded_literal: bool,
    is_prefix_completion: bool,
}

impl RankedEntry {
    fn from_candidate(
        candidate: Candidate,
        match_kind: CandidateMatchKind,
        lookup_code: Option<String>,
        is_prefix_completion: bool,
    ) -> Self {
        Self {
            candidate,
            key_id: None,
            match_kind,
            lookup_code,
            token_path: Vec::new(),
            uses_penalized_embedded_literal: false,
            is_prefix_completion,
        }
    }

    fn from_recalled(
        recalled: RecalledCandidate,
        lookup_code: Option<String>,
        is_prefix_completion: bool,
    ) -> Self {
        Self {
            candidate: recalled.candidate,
            key_id: recalled.key_id,
            match_kind: recalled.match_kind,
            lookup_code,
            token_path: Vec::new(),
            uses_penalized_embedded_literal: false,
            is_prefix_completion,
        }
    }

    fn token_path_opt(&self) -> Option<&[LearningToken]> {
        (!self.token_path.is_empty()).then_some(self.token_path.as_slice())
    }
}

/// The reranker handle plus the parameters and left context for this refresh.
#[derive(Clone, Copy)]
pub(crate) struct RerankerBinding<'a> {
    pub(crate) model: &'a NeuralReranker,
    pub(crate) params: RerankerParameters,
    pub(crate) context: &'a str,
}

/// Coordinates candidate scoring, supplemental capping, and final merging for one refresh.
pub(crate) struct CandidateRanker<'a> {
    analysis: &'a SegmentationAnalysis,
    dictionary: &'a MemoryDictionary,
    model_settings: &'a BeamModelSettings,
    scoring: BeamScoringContext<'a>,
    reranker: Option<RerankerBinding<'a>>,
    root_path: RootScoringPath<'a>,
    root_octagram_context: Option<PreparedOctagramContext>,
    direct_texts: HashSet<String>,
    candidates: Vec<RankedEntry>,
    canonical_code: &'a str,
    input_code_len: usize,
    flattened_code_len: usize,
    single_final_query: bool,
    single_syllable_query: bool,
    single_canonical_syllable: bool,
    complete_code_exists: bool,
}

impl<'a> CandidateRanker<'a> {
    pub(crate) fn new(
        dictionary: &'a MemoryDictionary,
        analysis: &'a SegmentationAnalysis,
        model_settings: &'a BeamModelSettings,
        scoring: BeamScoringContext<'a>,
        reranker: Option<RerankerBinding<'a>>,
        canonical_code: &'a str,
        single_final_query: bool,
    ) -> Self {
        let code = analysis.code();
        let input_code_len = code.chars().count();
        let flattened_code_len = code_len_without_separators(code);
        let has_separator = code.contains('\'');
        let single_canonical_syllable =
            !has_separator && yivacy_pinyin::is_pinyin_syllable(canonical_code);
        let single_syllable_query =
            single_canonical_syllable || (!has_separator && input_code_len == 1);
        let root_path = RootScoringPath::new(scoring.initial_context, scoring.octagram_context);
        let root_octagram_context = scoring.prepared_octagram_context(&root_path, None);
        Self {
            analysis,
            dictionary,
            model_settings,
            scoring,
            reranker,
            root_path,
            root_octagram_context,
            direct_texts: HashSet::default(),
            candidates: Vec::new(),
            canonical_code,
            input_code_len,
            flattened_code_len,
            single_final_query,
            single_syllable_query,
            single_canonical_syllable,
            complete_code_exists: false,
        }
    }

    pub(crate) fn is_single_syllable_query(&self) -> bool {
        self.single_syllable_query
    }

    pub(crate) fn has_ranking_context(&self) -> bool {
        self.scoring.user_context.is_some()
            || (self.scoring.has_initial_octagram_context() && self.scoring.octagram.is_some())
    }

    pub(crate) fn direct_texts(&self) -> &HashSet<String> {
        &self.direct_texts
    }

    pub(crate) fn score_dictionary_candidate(
        &self,
        candidate: &mut Candidate,
        cancellation: Option<&AtomicBool>,
    ) {
        self.apply_dictionary_context_rank(candidate, cancellation);
        apply_incomplete_code_penalty(candidate, self.input_code_len);
    }

    pub(crate) fn set_exact_results(
        &mut self,
        exact_candidates: Vec<RecalledCandidate>,
        direct_texts: HashSet<String>,
    ) {
        let code = self.analysis.code();
        self.candidates = exact_candidates
            .into_iter()
            .map(|recalled| {
                let lookup_code =
                    (recalled.candidate.code != code).then(|| recalled.candidate.code.clone());
                RankedEntry::from_recalled(recalled, lookup_code, false)
            })
            .collect();
        self.direct_texts = direct_texts;
        self.complete_code_exists = self
            .candidates
            .iter()
            .any(|entry| !entry.candidate.is_abbreviation());
    }

    pub(crate) fn merge_beam_results(
        &mut self,
        decoded_sentences: Vec<DecodedCandidate>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) {
        yivacy_rules::measure_stage!(timings, decoded_merge_ns, {
            for mut decoded in decoded_sentences {
                if !decoded.candidate.is_correction() {
                    if let [token] = decoded.token_path.as_slice() {
                        decoded.candidate.code = token.code.clone();
                    }
                }
                let is_prefix_completion = !decoded.candidate.is_correction()
                    && decoded.match_kind == CandidateMatchKind::PrefixCompletion
                    && decoded.token_path.len() == 1
                    && !self.direct_texts.contains(decoded.candidate.text.as_str());
                self.candidates.push(RankedEntry {
                    candidate: decoded.candidate,
                    key_id: None,
                    match_kind: decoded.match_kind,
                    lookup_code: None,
                    token_path: decoded.token_path,
                    uses_penalized_embedded_literal: decoded.uses_penalized_embedded_literal,
                    is_prefix_completion,
                });
            }
        });
    }

    pub(crate) fn record_abbreviations(&mut self, abbreviations: Vec<RecalledCandidate>) {
        let code = self.analysis.code();
        let mut entries: Vec<RankedEntry> = abbreviations
            .into_iter()
            .map(|recalled| {
                let lookup_code =
                    (recalled.candidate.code != code).then(|| recalled.candidate.code.clone());
                RankedEntry::from_recalled(recalled, lookup_code, false)
            })
            .collect();
        retain_non_direct(&mut entries, self.input_code_len, &self.direct_texts);
        self.candidates.extend(entries);
    }

    pub(crate) fn prefix_score_bounds(&self) -> Option<PrefixScoreBounds> {
        let initial_context = self.scoring.initial_context;
        if self.input_code_len <= 1 {
            return None;
        }
        let user_upper = if let Some(snapshot) = self.scoring.user_context {
            let history = &self.root_path.history_snapshot(initial_context).tokens;
            snapshot.prefix_user_score_upper_bound_q16(
                history,
                &yivacy_pinyin::strip_code_separators(self.analysis.code()),
                ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT
                    .min(ranking_defaults::MAX_USER_CONTEXT_WEIGHT_PERCENT),
            )?
        } else {
            0
        };
        let octagram_upper = if self.scoring.has_initial_octagram_context() {
            match (self.scoring.octagram, self.root_octagram_context.as_ref()) {
                (Some(model), Some(root_ctx)) => model
                    .max_context_score_q16(
                        root_ctx,
                        self.model_settings.octagram_q16_per_score_point,
                    )
                    .max(0),
                _ => 0,
            }
        } else {
            0
        };
        Some(PrefixScoreBounds {
            // Clipping the dictionary base plus the user score can
            // make a negative adjustment closer to zero.
            context_adjustment_upper_q16: user_upper.max(0).saturating_add(octagram_upper),
            flattened_code_len: self.flattened_code_len,
            complete_code_exists: self.complete_code_exists,
        })
    }

    pub(crate) fn score_prefix_candidate(
        &self,
        candidate: &mut Candidate,
        cancellation: Option<&AtomicBool>,
    ) {
        self.score_dictionary_candidate(candidate, cancellation);
        apply_prefix_penalties(
            candidate,
            self.flattened_code_len,
            self.complete_code_exists,
        );
    }

    pub(crate) fn record_prefixes(&mut self, prefixes: Vec<RecalledCandidate>) {
        let mut entries: Vec<RankedEntry> = prefixes
            .into_iter()
            .map(|recalled| RankedEntry::from_recalled(recalled, None, false))
            .collect();
        retain_non_direct(&mut entries, self.input_code_len, &self.direct_texts);
        for entry in &mut entries {
            if entry.candidate.code.chars().count() > self.flattened_code_len {
                entry.is_prefix_completion = true;
            }
        }
        self.candidates.extend(entries);
    }

    pub(crate) fn finish_supplemental_candidates(&mut self) {
        if self.single_final_query {
            self.prune_for_single_final_query();
        }
        self.ensure_fallback_candidate();
    }

    fn prune_for_single_final_query(&mut self) {
        let user_context = self.scoring.user_context;
        self.candidates.retain(|entry| {
            let is_direct_full = entry.match_kind == CandidateMatchKind::FullSpelling
                && !entry.is_prefix_completion
                && !entry.candidate.is_abbreviation()
                && !entry.candidate.is_correction();
            is_direct_full
                || candidate_has_learning_preference(
                    &entry.candidate,
                    entry.token_path_opt(),
                    user_context,
                )
        });
    }

    fn ensure_fallback_candidate(&mut self) {
        if self.candidates.is_empty() {
            let code = self.analysis.code();
            self.candidates.push(RankedEntry::from_candidate(
                Candidate {
                    id: 0,
                    text: code.to_owned(),
                    consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                    code: code.to_owned(),
                    source: CandidateSource::Fallback,
                    score_q16: i32::MIN,
                    attributes: Vec::new(),
                    annotation: None,
                },
                CandidateMatchKind::FullSpelling,
                None,
                false,
            ));
        }
    }

    pub(crate) fn record_partial_candidates(&mut self, candidates: Vec<RecalledCandidate>) {
        self.candidates.extend(
            candidates
                .into_iter()
                .map(|recalled| RankedEntry::from_recalled(recalled, None, false)),
        );
    }

    /// Final ranking: merge recall sources, apply display tiers/quotas, and resolve learning paths.
    pub(crate) fn finalize(
        mut self,
        projection: &dyn CandidateTextProjection,
        prior_utf16_len: usize,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> Result<Option<Vec<RefreshedCandidate>>, YivacyError> {
        let code = self.analysis.code();
        let rerank_channel = self.rerank_channel();
        let pre_rerank_sentence_limit = match rerank_channel {
            Some((binding, RerankChannel::Long)) => {
                Some(usize::from(binding.params.max_candidates))
            }
            _ => None,
        };
        let (mut ranked, sentence_limit) = yivacy_rules::measure_stage!(timings, final_merge_ns, {
            let all_candidates = std::mem::take(&mut self.candidates);
            let full_spelling_best = self
                .analysis
                .full_spelling_coverage
                .then(|| {
                    all_candidates
                        .iter()
                        .filter(|entry| {
                            !entry.uses_penalized_embedded_literal
                                && !entry.candidate.is_correction()
                                && entry.match_kind == CandidateMatchKind::FullSpelling
                        })
                        .map(|entry| entry.candidate.score_q16)
                        .max()
                })
                .flatten();
            let merged = merge_regular_and_corrections(
                all_candidates,
                code,
                self.canonical_code,
                self.analysis.correction_edit_penalty_q16(),
                full_spelling_best,
            );
            let (tagged, sentence_limit) =
                self.apply_bucket_quotas(merged, pre_rerank_sentence_limit);
            (self.arrange_candidate_sections(tagged), sentence_limit)
        });
        if let Some((binding, channel)) = rerank_channel {
            let max_candidates = usize::from(binding.params.max_candidates);
            let min_chars = match channel {
                RerankChannel::Long => usize::from(binding.params.min_chars),
                RerankChannel::Short => decoder_defaults::SHORT_RERANK_MIN_CHARS,
            };
            let mut selected: Vec<usize> = ranked
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    usize::from(entry.candidate.consumed_code_len) == self.input_code_len
                        && entry.candidate.source == CandidateSource::Dictionary
                        && !entry.candidate.is_correction()
                        && !entry.candidate.is_abbreviation()
                        && !entry.is_prefix_completion
                        && !entry.uses_penalized_embedded_literal
                        && !entry.candidate.has_attribute(CandidateAttribute::User)
                        && entry.candidate.text.chars().count() >= min_chars
                })
                .map(|(index, _)| index)
                .collect();
            match channel {
                RerankChannel::Long => selected.truncate(max_candidates),
                RerankChannel::Short => select_short_channel(&ranked, &mut selected),
            }
            if selected.len() >= 2 {
                let context = if binding.params.context_enabled {
                    binding.context
                } else {
                    ""
                };
                let completed = yivacy_rules::measure_stage!(timings, rerank_ns, {
                    binding.model.rerank_entries(
                        code,
                        context,
                        &mut ranked,
                        &selected,
                        cancellation,
                    )
                });
                if !completed {
                    return Ok(None);
                }
                for &index in &selected {
                    append_attribute(
                        &mut ranked[index].candidate.attributes,
                        CandidateAttribute::Onnx,
                    );
                }
            }
            if pre_rerank_sentence_limit.is_some() {
                self.trim_reranked_sentences(&mut ranked, sentence_limit);
            }
        }
        let Some(ranked) = yivacy_rules::measure_stage!(timings, learning_paths_ns, {
            self.resolve_final_candidates(ranked, projection, prior_utf16_len, code, cancellation)
        }) else {
            return Ok(None);
        };
        #[cfg(feature = "benchmark-timings")]
        {
            timings.learning_bucket_scans = 0;
            timings.learning_rows_scanned = 0;
        }
        yivacy_rules::measure_stage!(timings, cleanup_ns, {
            drop(self);
        });
        Ok(Some(ranked))
    }

    fn resolve_final_candidates(
        &mut self,
        ranked: Vec<RankedEntry>,
        projection: &dyn CandidateTextProjection,
        prior_utf16_len: usize,
        code: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<RefreshedCandidate>> {
        let mut final_candidates = Vec::with_capacity(ranked.len());
        let identity_projection = projection.is_identity();
        let mut displayed = (!identity_projection)
            .then(|| HashSet::with_capacity_and_hasher(ranked.len(), Default::default()));
        for mut entry in ranked {
            if is_cancelled(cancellation) {
                return None;
            }
            let canonical_text =
                if entry.candidate.source == CandidateSource::Dictionary && !identity_projection {
                    let projected = projection.project(&entry.candidate.text);
                    entry.candidate.annotation = entry
                        .candidate
                        .annotation
                        .map(|annotation| projection.project(&annotation));
                    std::mem::replace(&mut entry.candidate.text, projected)
                } else {
                    entry.candidate.text.clone()
                };
            let consumed = usize::from(entry.candidate.consumed_code_len);
            let display_utf16 = prior_utf16_len + entry.candidate.text.encode_utf16().count();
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
                    !seen.insert((
                        entry.candidate.consumed_code_len,
                        entry.candidate.text.clone(),
                    ))
                })
            {
                continue;
            }
            let token_path =
                self.resolve_candidate_token_path(&entry, &canonical_text, cancellation)?;
            final_candidates.push(RefreshedCandidate {
                candidate: entry.candidate,
                canonical_text,
                token_path,
            });
        }
        Some(final_candidates)
    }

    fn resolve_candidate_token_path(
        &self,
        entry: &RankedEntry,
        canonical_text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if is_cancelled(cancellation) {
            return None;
        }
        if entry.candidate.is_correction() || entry.candidate.source != CandidateSource::Dictionary
        {
            return Some(Vec::new());
        }
        if !entry.token_path.is_empty() {
            return Some(entry.token_path.clone());
        }
        let lookup_code = entry
            .lookup_code
            .as_deref()
            .unwrap_or(entry.candidate.code.as_str());
        let reading = match entry.key_id {
            Some(key_id) if self.dictionary.key_is_authoritative(key_id) => self
                .dictionary
                .key_syllables(key_id)
                .map(str::to_owned)
                .collect(),
            Some(_) => vec![lookup_code.to_owned()],
            None => Vec::new(),
        };
        Some(vec![LearningToken {
            code: lookup_code.to_owned(),
            text: canonical_text.to_owned(),
            reading,
        }])
    }

    fn apply_dictionary_context_rank(
        &self,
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

    fn is_composed_sentence(&self, entry: &RankedEntry) -> bool {
        usize::from(entry.candidate.consumed_code_len) == self.input_code_len
            && !self.direct_texts.contains(entry.candidate.text.as_str())
            && entry.token_path.len() > 1
    }

    fn classify_candidate(&self, entry: &RankedEntry) -> CandidateRole {
        let candidate = &entry.candidate;
        if yivacy_types::is_single_candidate_char(&candidate.text) {
            return CandidateRole::SingleChar;
        }
        if candidate.is_correction() {
            return CandidateRole::Correction;
        }
        if usize::from(candidate.consumed_code_len) < self.input_code_len {
            return CandidateRole::PartialWord;
        }
        if self.is_composed_sentence(entry) {
            return CandidateRole::ComposedSentence;
        }
        if !candidate.is_abbreviation() && entry.is_prefix_completion {
            return CandidateRole::PrefixCompletion;
        }
        CandidateRole::ExactWord
    }

    fn rerank_channel(&self) -> Option<(RerankerBinding<'a>, RerankChannel)> {
        let binding = self.reranker?;
        let params = binding.params;
        if !params.enabled || !self.analysis.full_spelling_coverage {
            return None;
        }
        let min_code_len = usize::from(params.min_code_len);
        let channel = if self.flattened_code_len >= min_code_len {
            RerankChannel::Long
        } else if params.context_enabled
            && !binding.context.is_empty()
            && self.flattened_code_len >= decoder_defaults::SHORT_RERANK_MIN_CODE_LEN
        {
            // Mid/short linear weights require a left context to stay in
            // distribution and avoid extra incremental-typing latency.
            RerankChannel::Short
        } else {
            return None;
        };
        Some((binding, channel))
    }

    fn trim_reranked_sentences(&self, ranked: &mut Vec<RankedEntry>, sentence_limit: usize) {
        let mut kept_sentences = 0usize;
        let mut reserved_ascii = 0usize;
        let mut seen_stems: Vec<(usize, String)> = Vec::new();
        ranked.retain(|entry| {
            if self.classify_candidate(entry) != CandidateRole::ComposedSentence {
                return true;
            }
            let ascii_reserved = is_full_ascii_sentence(
                &entry.candidate,
                CandidateRole::ComposedSentence,
                self.input_code_len,
            );
            let mut stem = None;
            if !ascii_reserved {
                if let Some((char_count, prefix)) = sentence_stem_prefix(&entry.candidate.text) {
                    if seen_stems
                        .iter()
                        .any(|(count, seen)| *count == char_count && seen == prefix)
                    {
                        return false;
                    }
                    stem = Some((char_count, prefix.to_owned()));
                }
            }
            if kept_sentences < sentence_limit {
                kept_sentences += 1;
                if let Some(stem) = stem {
                    seen_stems.push(stem);
                }
                return true;
            }
            if ascii_reserved && reserved_ascii < MAX_RESERVED_FRONT_ASCII_WORDS {
                reserved_ascii += 1;
                return true;
            }
            false
        });
    }

    /// Classifies candidates once and retains each role within its own quota.
    fn apply_bucket_quotas(
        &self,
        candidates: Vec<RankedEntry>,
        min_sentence_limit: Option<usize>,
    ) -> (Vec<(RankedEntry, CandidateRole)>, usize) {
        let tagged: Vec<_> = candidates
            .into_iter()
            .map(|entry| {
                let role = self.classify_candidate(&entry);
                (entry, role)
            })
            .collect();
        let has_complete_non_prefix = tagged.iter().any(|(entry, role)| {
            matches!(
                role,
                CandidateRole::ExactWord | CandidateRole::ComposedSentence
            ) || (self.single_canonical_syllable
                && *role == CandidateRole::SingleChar
                && !entry.candidate.is_abbreviation()
                && entry.candidate.code.chars().count() == self.flattened_code_len)
        });
        let prefix_limit = if has_complete_non_prefix {
            decoder_defaults::MAX_PREFIX_CANDIDATES
        } else {
            decoder_defaults::MAX_PREFIX_ENTRIES.max(decoder_defaults::MAX_PREFIX_CANDIDATES)
        };
        let best_exact_full_word_score = tagged
            .iter()
            .filter(|(entry, role)| {
                *role == CandidateRole::ExactWord
                    && !entry.candidate.is_abbreviation()
                    && !entry.candidate.is_correction()
                    && usize::from(entry.candidate.consumed_code_len) == self.input_code_len
            })
            .map(|(entry, _)| entry.candidate.score_q16)
            .max();
        let best_non_penalized_sentence_score = tagged
            .iter()
            .filter(|(entry, role)| {
                *role == CandidateRole::ComposedSentence
                    && !entry.uses_penalized_embedded_literal
                    && !entry.candidate.is_correction()
            })
            .map(|(entry, _)| entry.candidate.score_q16)
            .max();
        let best_complete_score = best_exact_full_word_score
            .into_iter()
            .chain(best_non_penalized_sentence_score)
            .max();
        let sentence_limit = sentence_bucket_limit(&tagged);
        let effective_sentence_limit =
            min_sentence_limit.map_or(sentence_limit, |min_limit| sentence_limit.max(min_limit));
        let mut counts = BucketCounts::default();
        // With the reranker active the stem-prefix dedup moves after reranking so
        // ONNX sees every tail-character variant before one is discarded.
        let defer_stem_dedup = min_sentence_limit.is_some();
        let mut seen_sentence_prefixes: Vec<(usize, String)> = Vec::new();
        let mut mixed_dedup = MixedSentenceDedup::default();
        let mut retained = Vec::with_capacity(tagged.len());
        for (entry, role) in tagged {
            let is_ascii_reserved =
                is_full_ascii_sentence(&entry.candidate, role, self.input_code_len);
            let mut mixed_key = None;
            // A tail variant of a stem already admitted: when dedup is deferred it
            // joins the rerank batch without consuming the distinct-stem budget.
            let mut duplicate_stem = false;
            let mut pending_stem: Option<(usize, String)> = None;
            if role == CandidateRole::ComposedSentence {
                if is_ascii_reserved {
                    let effective_score = if entry.uses_penalized_embedded_literal {
                        entry
                            .candidate
                            .score_q16
                            .saturating_add(ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16)
                    } else {
                        entry.candidate.score_q16
                    };
                    if best_complete_score.is_some_and(|best| {
                        effective_score
                            < best.saturating_sub(ranking_defaults::JUNK_SENTENCE_MARGIN_Q16)
                    }) {
                        continue;
                    }
                    let key = MixedSentenceKey::from_text(&entry.candidate.text);
                    if !mixed_dedup.allows(&key, entry.candidate.score_q16) {
                        continue;
                    }
                    mixed_key = Some(key);
                } else {
                    if best_exact_full_word_score.is_some_and(|best_word| {
                        entry.candidate.score_q16
                            < best_word.saturating_sub(ranking_defaults::JUNK_SENTENCE_MARGIN_Q16)
                    }) {
                        continue;
                    }
                    if let Some((char_count, prefix)) = sentence_stem_prefix(&entry.candidate.text)
                    {
                        duplicate_stem = seen_sentence_prefixes
                            .iter()
                            .any(|(c, p)| *c == char_count && p == prefix);
                        if duplicate_stem {
                            if !defer_stem_dedup {
                                continue;
                            }
                        } else {
                            pending_stem = Some((char_count, prefix.to_owned()));
                        }
                    }
                }
            }
            let accepted = if defer_stem_dedup && duplicate_stem {
                true
            } else {
                counts.accept(role, effective_sentence_limit, prefix_limit)
                    || (is_ascii_reserved
                        && counts.reserved_sentence_ascii < MAX_RESERVED_FRONT_ASCII_WORDS
                        && {
                            counts.reserved_sentence_ascii += 1;
                            true
                        })
            };
            if accepted {
                if role == CandidateRole::ComposedSentence {
                    if let Some(key) = mixed_key {
                        mixed_dedup.record(key, entry.candidate.score_q16);
                    } else if !duplicate_stem {
                        if let Some(stem) = pending_stem {
                            seen_sentence_prefixes.push(stem);
                        }
                    }
                }
                retained.push((entry, role));
            }
        }
        (retained, sentence_limit)
    }

    fn has_complete_exact_non_abbr(&self, tagged: &[(RankedEntry, CandidateRole)]) -> bool {
        tagged.iter().any(|(entry, role)| {
            matches!(
                role,
                CandidateRole::ExactWord | CandidateRole::ComposedSentence
            ) && !entry.candidate.is_abbreviation()
                && !entry.candidate.is_correction()
                && !entry.uses_penalized_embedded_literal
                && usize::from(entry.candidate.consumed_code_len) == self.input_code_len
        })
    }

    fn display_tier(
        &self,
        entry: &RankedEntry,
        role: CandidateRole,
        has_complete_exact_non_abbr: bool,
    ) -> u8 {
        match role {
            CandidateRole::ExactWord | CandidateRole::ComposedSentence => {
                if role == CandidateRole::ComposedSentence
                    && entry.uses_penalized_embedded_literal
                    && has_complete_exact_non_abbr
                {
                    1
                } else {
                    0
                }
            }
            CandidateRole::PrefixCompletion => {
                let learned = !self.single_syllable_query
                    && candidate_has_learning_preference(
                        &entry.candidate,
                        entry.token_path_opt(),
                        self.scoring.user_context,
                    );
                if learned {
                    2
                } else {
                    3
                }
            }
            CandidateRole::Correction => {
                if self.analysis.full_spelling_coverage || has_complete_exact_non_abbr {
                    4
                } else {
                    0
                }
            }
            CandidateRole::PartialWord => 5,
            CandidateRole::SingleChar => 6,
        }
    }

    /// Lays out the final candidate order: single-syllable exact matches lead
    /// (with top abbreviations interleaved after page-1 exact chars), multi-syllable
    /// queries order cleanly by explicit role tier, and exact ASCII words reserve page-1 slots.
    fn arrange_candidate_sections(
        &self,
        mut tagged: Vec<(RankedEntry, CandidateRole)>,
    ) -> Vec<RankedEntry> {
        let mut arranged = if self.single_canonical_syllable {
            let (exact_matches, mut secondary): (Vec<_>, Vec<_>) =
                tagged.into_iter().partition(|(entry, role)| {
                    self.is_exact_single_syllable_match(&entry.candidate, *role)
                });
            secondary.sort_by_key(|(entry, role)| {
                if !entry.candidate.is_correction() && entry.candidate.is_abbreviation() {
                    0u8
                } else if *role == CandidateRole::PrefixCompletion {
                    2
                } else if *role == CandidateRole::Correction {
                    3
                } else {
                    1
                }
            });
            if exact_matches.len() > SINGLE_SYLLABLE_LEADING_EXACT {
                let mut exact_iter = exact_matches.into_iter();
                let mut out = Vec::with_capacity(exact_iter.len() + secondary.len());
                out.extend(exact_iter.by_ref().take(SINGLE_SYLLABLE_LEADING_EXACT));
                let mut promoted_abbrs = 0usize;
                let mut rest_secondary = Vec::with_capacity(secondary.len());
                for item in secondary {
                    let is_abbr_word = !item.0.candidate.is_correction()
                        && item.0.candidate.is_abbreviation()
                        && !yivacy_types::is_single_candidate_char(&item.0.candidate.text);
                    if is_abbr_word && promoted_abbrs < SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS {
                        promoted_abbrs += 1;
                        out.push(item);
                    } else {
                        rest_secondary.push(item);
                    }
                }
                out.extend(exact_iter);
                out.extend(rest_secondary);
                out
            } else {
                let mut out = exact_matches;
                out.extend(secondary);
                out
            }
        } else if self.single_syllable_query {
            tagged
        } else {
            let has_complete_exact_non_abbr = self.has_complete_exact_non_abbr(&tagged);
            tagged.sort_by_key(|(entry, role)| {
                self.display_tier(entry, *role, has_complete_exact_non_abbr)
            });
            tagged
        };
        if self.input_code_len >= 2 {
            promote_exact_ascii_words(
                &mut arranged,
                decoder_defaults::WORDS_BEFORE_SINGLE_CHARS,
                self.input_code_len,
                |entry| &entry.candidate,
            );
        }
        arranged.into_iter().map(|(entry, _)| entry).collect()
    }

    fn is_exact_single_syllable_match(&self, candidate: &Candidate, role: CandidateRole) -> bool {
        usize::from(candidate.consumed_code_len) == self.input_code_len
            && !candidate.is_abbreviation()
            && !candidate.is_correction()
            && matches!(role, CandidateRole::SingleChar | CandidateRole::ExactWord)
            && !crate::recall::is_ascii_word_text(&candidate.text)
            && (candidate.code == self.analysis.code() || candidate.code == self.canonical_code)
    }
}

fn retain_non_direct(
    entries: &mut Vec<RankedEntry>,
    input_code_len: usize,
    direct_texts: &HashSet<String>,
) {
    entries.retain(|entry| {
        usize::from(entry.candidate.consumed_code_len) != input_code_len
            || !direct_texts.contains(entry.candidate.text.as_str())
    });
}

/// Keeps the mid/short rerank batch only when the engine's top two scores are
/// close enough that ranking is genuinely ambiguous.
fn select_short_channel(ranked: &[RankedEntry], eligible: &mut Vec<usize>) {
    let (Some(&first), Some(&second)) = (eligible.first(), eligible.get(1)) else {
        eligible.clear();
        return;
    };
    let gap = ranked[first]
        .candidate
        .score_q16
        .saturating_sub(ranked[second].candidate.score_q16);
    if gap > ranking_defaults::SHORT_RERANK_MARGIN_Q16 {
        eligible.clear();
    } else {
        eligible.truncate(decoder_defaults::SHORT_RERANK_MAX_CANDIDATES);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RerankChannel {
    /// Full-length sentences: every qualifying candidate is reranked.
    Long,
    /// Mid/short phrases: reranked only when the engine's top two scores are close.
    Short,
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

fn sentence_syllable_count(entry: &RankedEntry) -> usize {
    entry
        .token_path
        .iter()
        .map(|token| token.reading.len().max(1))
        .sum()
}

fn sentence_bucket_limit(tagged: &[(RankedEntry, CandidateRole)]) -> usize {
    let is_long = tagged
        .iter()
        .find(|(_, role)| *role == CandidateRole::ComposedSentence)
        .is_some_and(|(entry, _)| {
            sentence_syllable_count(entry) >= decoder_defaults::LONG_SENTENCE_MIN_SYLLABLES
        });
    if is_long {
        decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES
    } else {
        decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
    }
}

#[derive(Default)]
struct BucketCounts {
    sentences: usize,
    reserved_sentence_ascii: usize,
    partial_words: usize,
    prefixes: usize,
    corrections: usize,
}

impl BucketCounts {
    fn accept(&mut self, role: CandidateRole, sentence_limit: usize, prefix_limit: usize) -> bool {
        let (count, limit) = match role {
            CandidateRole::SingleChar | CandidateRole::ExactWord => return true,
            CandidateRole::ComposedSentence => (&mut self.sentences, sentence_limit),
            CandidateRole::PartialWord => (
                &mut self.partial_words,
                decoder_defaults::MAX_PARTIAL_WORD_CANDIDATES,
            ),
            CandidateRole::PrefixCompletion => (&mut self.prefixes, prefix_limit),
            CandidateRole::Correction => (
                &mut self.corrections,
                decoder_defaults::MAX_CORRECTION_CANDIDATES,
            ),
        };
        if *count >= limit {
            return false;
        }
        *count += 1;
        true
    }
}

fn sentence_stem_prefix(text: &str) -> Option<(usize, &str)> {
    let char_count = text.chars().count();
    if char_count < 4 {
        return None;
    }
    let (last_idx, _) = text.char_indices().next_back()?;
    Some((char_count, &text[..last_idx]))
}

fn mixed_trailing_ascii_tail(text: &str) -> Option<String> {
    let trimmed = text.trim_end();
    let tail_len = trimmed
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_alphanumeric())
        .count();
    if tail_len == 0 || tail_len == trimmed.len() {
        return None;
    }
    let prefix = &trimmed[..trimmed.len() - tail_len];
    if prefix.is_ascii() {
        return None;
    }
    Some(trimmed[trimmed.len() - tail_len..].to_ascii_lowercase())
}

struct MixedSentenceKey {
    folded: String,
    tail: Option<String>,
}

impl MixedSentenceKey {
    fn from_text(text: &str) -> Self {
        Self {
            folded: text.to_ascii_lowercase(),
            tail: mixed_trailing_ascii_tail(text),
        }
    }
}

#[derive(Default)]
struct MixedSentenceDedup {
    case_counts: HashMap<String, usize>,
    tails: HashMap<String, (i32, HashSet<String>)>,
}

impl MixedSentenceDedup {
    fn allows(&self, key: &MixedSentenceKey, score_q16: i32) -> bool {
        if self.case_counts.get(&key.folded).copied().unwrap_or(0) >= MAX_MIXED_CASE_VARIANTS {
            return false;
        }
        let Some(tail) = key.tail.as_ref() else {
            return true;
        };
        let Some((best_tail_score, stems)) = self.tails.get(tail) else {
            return true;
        };
        stems.contains(&key.folded)
            || (stems.len() < MAX_MIXED_TAIL_STEM_VARIANTS
                && score_q16 >= best_tail_score.saturating_sub(MIXED_TAIL_HOMOPHONE_MARGIN_Q16))
    }

    fn record(&mut self, key: MixedSentenceKey, score_q16: i32) {
        *self.case_counts.entry(key.folded.clone()).or_default() += 1;
        if let Some(tail) = key.tail {
            let (_, stems) = self
                .tails
                .entry(tail)
                .or_insert_with(|| (score_q16, HashSet::default()));
            stems.insert(key.folded);
        }
    }
}

fn is_full_ascii_dictionary_candidate(candidate: &Candidate, input_code_len: usize) -> bool {
    candidate.source == CandidateSource::Dictionary
        && usize::from(candidate.consumed_code_len) == input_code_len
        && !candidate.is_abbreviation()
        && !candidate.is_correction()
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

fn promote_exact_ascii_words<T>(
    arranged: &mut Vec<(T, CandidateRole)>,
    front_limit: usize,
    input_code_len: usize,
    as_candidate: impl Fn(&T) -> &Candidate,
) {
    let front_end = front_limit.min(arranged.len());
    let max_reserved = MAX_RESERVED_FRONT_ASCII_WORDS.min(front_end.saturating_sub(1));
    if max_reserved == 0 {
        return;
    }
    let already_in_front = arranged[..front_end]
        .iter()
        .filter(|(item, role)| is_exact_ascii_word(as_candidate(item), *role, input_code_len))
        .count();
    let needed = max_reserved.saturating_sub(already_in_front);
    if needed == 0 {
        return;
    }
    let promote_indices: Vec<usize> = arranged
        .iter()
        .enumerate()
        .skip(front_end)
        .filter(|(_, (item, role))| is_exact_ascii_word(as_candidate(item), *role, input_code_len))
        .map(|(index, _)| index)
        .take(needed)
        .collect();
    if promote_indices.is_empty() {
        return;
    }
    let mut displaced_indices: Vec<usize> = (0..front_end)
        .rev()
        .filter(|&index| {
            !is_exact_ascii_word(
                as_candidate(&arranged[index].0),
                arranged[index].1,
                input_code_len,
            )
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

fn apply_incomplete_code_penalty(candidate: &mut Candidate, input_code_len: usize) {
    let uncovered = input_code_len.saturating_sub(usize::from(candidate.consumed_code_len)) as i32;
    let penalty = uncovered.saturating_mul(ranking_defaults::INCOMPLETE_CODE_PENALTY_Q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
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
) {
    let extends_input = candidate.code.chars().count() > flattened_code_len;
    candidate.score_q16 =
        subtract_prefix_penalties(candidate.score_q16, complete_code_exists && extends_input);
}

fn code_len_without_separators(code: &str) -> usize {
    code.chars().filter(|&ch| ch != '\'').count()
}

fn is_committable(
    candidate: &Candidate,
    input_code: &str,
    canonical_code: &str,
    flattened_input_code: &str,
    flattened_canonical_code: &str,
    input_code_len: usize,
) -> bool {
    candidate.code == input_code
        || (usize::from(candidate.consumed_code_len) == input_code_len
            && (candidate.code == flattened_input_code
                || candidate.code == canonical_code
                || candidate.code == flattened_canonical_code))
        || candidate.is_abbreviation()
}

fn initial_gram_score(candidate: &Candidate) -> Option<i32> {
    candidate
        .has_attribute(CandidateAttribute::Gram)
        .then_some(candidate.score_q16)
}

fn push_merged_entry(
    result: &mut Vec<RankedEntry>,
    mut current: RankedEntry,
    can_commit: bool,
    gram_score: Option<i32>,
    input_code: &str,
) {
    if can_commit {
        current.candidate.code = input_code.to_owned();
    }
    if gram_score.is_some_and(|score| score >= current.candidate.score_q16) {
        append_attribute(&mut current.candidate.attributes, CandidateAttribute::Gram);
    }
    result.push(current);
}

fn merge_entry_winner(current: &mut RankedEntry, incoming: RankedEntry) {
    let replaced = merge_candidate_winner(&mut current.candidate, incoming.candidate);
    current.is_prefix_completion |= incoming.is_prefix_completion;
    if incoming.lookup_code.is_some() {
        current.lookup_code = incoming.lookup_code;
    }
    if replaced {
        if !incoming.token_path.is_empty() {
            current.token_path = incoming.token_path;
            current.uses_penalized_embedded_literal = incoming.uses_penalized_embedded_literal;
        }
        if incoming.key_id.is_some() {
            current.key_id = incoming.key_id;
        }
        if current.match_kind != CandidateMatchKind::FullSpelling
            || incoming.match_kind == CandidateMatchKind::FullSpelling
        {
            current.match_kind = incoming.match_kind;
        }
    } else if current.token_path.is_empty() && !incoming.token_path.is_empty() {
        current.token_path = incoming.token_path;
        current.uses_penalized_embedded_literal = incoming.uses_penalized_embedded_literal;
    }
}

fn merge_candidates(
    mut entries: Vec<RankedEntry>,
    input_code: &str,
    canonical_code: &str,
    limit: Option<usize>,
) -> Vec<RankedEntry> {
    if entries.is_empty() {
        return Vec::new();
    }
    let flattened_input_code = yivacy_pinyin::strip_code_separators(input_code);
    let flattened_canonical_code = yivacy_pinyin::strip_code_separators(canonical_code);
    let input_code_len = input_code.chars().count();
    entries.sort_by(|left, right| {
        left.candidate
            .consumed_code_len
            .cmp(&right.candidate.consumed_code_len)
            .then_with(|| left.candidate.text.cmp(&right.candidate.text))
    });

    let mut result = Vec::with_capacity(entries.len());
    let mut iter = entries.into_iter();
    let mut current = iter.next().expect("non-empty candidates");
    let mut can_commit = is_committable(
        &current.candidate,
        input_code,
        canonical_code,
        &flattened_input_code,
        &flattened_canonical_code,
        input_code_len,
    );
    let mut gram_score = initial_gram_score(&current.candidate);

    for entry in iter {
        if same_candidate_path(&entry.candidate, &current.candidate) {
            can_commit |= is_committable(
                &entry.candidate,
                input_code,
                canonical_code,
                &flattened_input_code,
                &flattened_canonical_code,
                input_code_len,
            );
            if let Some(score) = initial_gram_score(&entry.candidate) {
                gram_score = Some(gram_score.map_or(score, |best| best.max(score)));
            }
            merge_entry_winner(&mut current, entry);
        } else {
            push_merged_entry(&mut result, current, can_commit, gram_score, input_code);
            current = entry;
            can_commit = is_committable(
                &current.candidate,
                input_code,
                canonical_code,
                &flattened_input_code,
                &flattened_canonical_code,
                input_code_len,
            );
            gram_score = initial_gram_score(&current.candidate);
        }
    }
    push_merged_entry(&mut result, current, can_commit, gram_score, input_code);

    result.sort_by(|left, right| candidate_order(&left.candidate, &right.candidate));
    if let Some(limit) = limit {
        retain_candidate_budget_by(&mut result, limit, |entry| &entry.candidate);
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
    mut ranked: Vec<RankedEntry>,
    corrections: Vec<RankedEntry>,
    input_code: &str,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
) -> Vec<RankedEntry> {
    let input_code_len = input_code.chars().count();
    let flattened_input_len = code_len_without_separators(input_code);
    let (ordinary_floor, ordinary_best) = if full_spelling_best.is_some() {
        let mut floor: Option<i32> = None;
        let mut best: Option<i32> = None;
        for entry in &ranked {
            let candidate = &entry.candidate;
            if candidate.source == CandidateSource::Fallback
                || candidate.is_correction()
                || usize::from(candidate.consumed_code_len) != input_code_len
            {
                continue;
            }
            if !candidate.is_abbreviation()
                && code_len_without_separators(&candidate.code) != flattened_input_len
            {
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
    for mut entry in corrections {
        if let Some(best_full) = full_spelling_best {
            let best_ordinary = ordinary_best.unwrap_or(best_full);
            let correction_can_compete = entry
                .candidate
                .score_q16
                .saturating_add(correction_edit_penalty_q16)
                > best_ordinary;
            if !correction_can_compete
                || ordinary_floor.is_some_and(|floor| entry.candidate.score_q16 <= floor)
            {
                continue;
            }
            entry.candidate.score_q16 = entry.candidate.score_q16.min(best_full.saturating_sub(1));
        }
        if ranked
            .iter()
            .chain(corrected.iter())
            .any(|existing: &RankedEntry| {
                same_candidate_path(&existing.candidate, &entry.candidate)
            })
        {
            continue;
        }
        let is_word = !yivacy_types::is_single_candidate_char(&entry.candidate.text);
        if is_word && corrected_words == decoder_defaults::MAX_CORRECTION_CANDIDATES {
            continue;
        }
        corrected_words += usize::from(is_word);
        corrected.push(entry);
    }
    if !corrected.is_empty() {
        ranked.extend(corrected);
        ranked.sort_by(|left, right| candidate_order(&left.candidate, &right.candidate));
    }
    ranked
}

fn merge_regular_and_corrections(
    entries: Vec<RankedEntry>,
    input_code: &str,
    canonical_code: &str,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
) -> Vec<RankedEntry> {
    let (corrections, regular): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|entry| entry.candidate.is_correction());
    let regular = merge_candidates(regular, input_code, canonical_code, None);
    let corrections = merge_candidates(
        corrections,
        input_code,
        canonical_code,
        Some(decoder_defaults::MAX_CORRECTION_CANDIDATES),
    );
    append_correction_candidates(
        regular,
        corrections,
        input_code,
        correction_edit_penalty_q16,
        full_spelling_best,
    )
}

/// Merges each recall source with the same score cutoffs and word budgets.
#[cfg(test)]
pub(crate) fn rank_final_candidates(
    candidates: Vec<Candidate>,
    input_code: &str,
) -> Vec<Candidate> {
    let input_code_len = input_code.chars().count();
    let flattened_input_len = code_len_without_separators(input_code);
    let full_spelling_best = candidates
        .iter()
        .filter(|candidate| {
            candidate.source != CandidateSource::Fallback
                && !candidate.is_correction()
                && !candidate.is_abbreviation()
                && usize::from(candidate.consumed_code_len) == input_code_len
                && code_len_without_separators(&candidate.code) == flattened_input_len
        })
        .map(|candidate| candidate.score_q16)
        .max();
    let penalty_q16 = if full_spelling_best.is_some() {
        ranking_defaults::FULL_SPELLING_CORRECTION_EDIT_PENALTY_Q16
    } else {
        ranking_defaults::CORRECTION_EDIT_PENALTY_Q16
    };
    let entries = candidates
        .into_iter()
        .map(|candidate| {
            RankedEntry::from_candidate(candidate, CandidateMatchKind::FullSpelling, None, false)
        })
        .collect();
    merge_regular_and_corrections(
        entries,
        input_code,
        input_code,
        penalty_q16,
        full_spelling_best,
    )
    .into_iter()
    .map(|entry| entry.candidate)
    .collect()
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ranking);
}

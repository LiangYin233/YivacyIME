//! Deep post-decoding ranking, scoring policy, and candidate finalization.
//!
//! [`CandidateRanker`] owns one refresh's candidate set. It scores recalled
//! candidates, then delegates each stage that carries its own rules: `merge`
//! collapses duplicate paths, `policy` assigns display roles and quotas,
//! `rerank` runs the optional neural pass, and `finalize` projects the text and
//! resolves learning paths.

mod finalize;
mod merge;
mod policy;
mod rerank;

use crate::analysis::{CandidateMatchKind, SegmentationAnalysis};
use crate::recall::PrefixScoreBounds;
use crate::scoring::{
    resolve_initial_octagram_words, score_dictionary_text_with_context, BeamModelSettings,
    BeamScoringContext, HistorySnapshot,
};
use crate::timings::CandidateStageTimings;
pub use finalize::RefreshedCandidate;
use merge::merge_regular_and_corrections;
use policy::{
    apply_incomplete_code_penalty, apply_prefix_penalties, candidate_has_learning_preference,
    retain_non_direct,
};
use rerank::RerankChannel;
pub(crate) use rerank::RerankerBinding;
use rustc_hash::FxHashSet as HashSet;
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::PreparedOctagramContext;
use yivacy_rules::ranking_defaults;
use yivacy_types::{
    authoritative_reading, is_cancelled, learning_phrase_code, Candidate, CandidateAttribute,
    CandidateOverrideKind, CandidateSource, LearningToken, YivacyError,
};

const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RankedEntry {
    pub(crate) candidate: Candidate,
    pub(crate) key_id: Option<u32>,
    pub(crate) match_kind: CandidateMatchKind,
    pub(crate) lookup_code: Option<String>,
    pub(crate) token_path: Vec<LearningToken>,
    pub(crate) uses_penalized_embedded_literal: bool,
    pub(crate) has_reservable_embedded_ascii: bool,
    pub(crate) is_prefix_completion: bool,
}

impl RankedEntry {
    pub(crate) fn recalled(
        candidate: Candidate,
        key_id: Option<u32>,
        match_kind: CandidateMatchKind,
    ) -> Self {
        Self {
            candidate,
            key_id,
            match_kind,
            lookup_code: None,
            token_path: Vec::new(),
            uses_penalized_embedded_literal: false,
            has_reservable_embedded_ascii: false,
            is_prefix_completion: false,
        }
    }

    pub(crate) fn decoded(
        candidate: Candidate,
        match_kind: CandidateMatchKind,
        token_path: Vec<LearningToken>,
        uses_penalized_embedded_literal: bool,
        has_reservable_embedded_ascii: bool,
    ) -> Self {
        Self {
            candidate,
            key_id: None,
            match_kind,
            lookup_code: None,
            token_path,
            uses_penalized_embedded_literal,
            has_reservable_embedded_ascii,
            is_prefix_completion: false,
        }
    }

    fn token_path_opt(&self) -> Option<&[LearningToken]> {
        (!self.token_path.is_empty()).then_some(self.token_path.as_slice())
    }
}

/// Coordinates candidate scoring, supplemental capping, and final merging for one refresh.
pub(crate) struct CandidateRanker<'a> {
    analysis: &'a SegmentationAnalysis,
    dictionary: &'a MemoryDictionary,
    model_settings: &'a BeamModelSettings,
    scoring: BeamScoringContext<'a>,
    reranker: Option<RerankerBinding<'a>>,
    /// Root Octagram context: the two trailing committed words.
    root_previous_word: Cow<'a, str>,
    root_last_word: Cow<'a, str>,
    /// Committed session history every recalled candidate is scored against.
    root_history: HistorySnapshot,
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
        let (root_previous_word, root_last_word) =
            resolve_initial_octagram_words(scoring.initial_context, scoring.octagram_context);
        let root_history = HistorySnapshot::new(
            scoring
                .initial_context
                .iter()
                .map(|token| token.text.clone())
                .collect(),
        );
        let root_octagram_context =
            scoring.prepared_octagram_context(0, &root_previous_word, &root_last_word, None);
        Self {
            analysis,
            dictionary,
            model_settings,
            scoring,
            reranker,
            root_previous_word,
            root_last_word,
            root_history,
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
        mut exact_candidates: Vec<RankedEntry>,
        direct_texts: HashSet<String>,
    ) {
        let code = self.analysis.code();
        for entry in &mut exact_candidates {
            entry.lookup_code =
                (entry.candidate.code != code).then(|| entry.candidate.code.clone());
        }
        self.candidates = exact_candidates;
        self.direct_texts = direct_texts;
        self.complete_code_exists = self
            .candidates
            .iter()
            .any(|entry| !entry.candidate.is_abbreviation());
    }

    pub(crate) fn merge_beam_results(
        &mut self,
        decoded_sentences: Vec<RankedEntry>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) {
        yivacy_rules::measure_stage!(timings, decoded_merge_ns, {
            for mut entry in decoded_sentences {
                if !entry.candidate.is_correction() {
                    if let [token] = entry.token_path.as_slice() {
                        entry.candidate.code = token.code.clone();
                    }
                }
                entry.is_prefix_completion = !entry.candidate.is_correction()
                    && entry.match_kind == CandidateMatchKind::PrefixCompletion
                    && entry.token_path.len() == 1
                    && !self.direct_texts.contains(entry.candidate.text.as_str());
                self.candidates.push(entry);
            }
        });
    }

    pub(crate) fn record_abbreviations(&mut self, mut abbreviations: Vec<RankedEntry>) {
        let code = self.analysis.code();
        for entry in &mut abbreviations {
            entry.lookup_code =
                (entry.candidate.code != code).then(|| entry.candidate.code.clone());
        }
        retain_non_direct(&mut abbreviations, self.input_code_len, &self.direct_texts);
        self.candidates.extend(abbreviations);
    }

    pub(crate) fn prefix_score_bounds(&self) -> Option<PrefixScoreBounds> {
        if self.input_code_len <= 1 {
            return None;
        }
        let user_upper = if let Some(snapshot) = self.scoring.user_context {
            let history = &self.root_history.tokens;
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

    pub(crate) fn record_prefixes(&mut self, mut prefixes: Vec<RankedEntry>) {
        retain_non_direct(&mut prefixes, self.input_code_len, &self.direct_texts);
        for entry in &mut prefixes {
            if entry.candidate.code.chars().count() > self.flattened_code_len {
                entry.is_prefix_completion = true;
            }
        }
        self.candidates.extend(prefixes);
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
            self.candidates.push(RankedEntry::recalled(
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
                None,
                CandidateMatchKind::FullSpelling,
            ));
        }
    }

    pub(crate) fn record_partial_candidates(&mut self, candidates: Vec<RankedEntry>) {
        self.candidates.extend(candidates);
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
            &self.root_previous_word,
            &self.root_last_word,
            &self.root_history,
            self.model_settings,
            self.root_octagram_context.as_ref(),
        );
        candidate.score_q16 = candidate.score_q16.saturating_add(context_adjustment);
        for attribute in attributes {
            append_attribute(&mut candidate.attributes, attribute);
        }
    }

    /// Applies each candidate's stored Boost/Lower offset to its ranking score.
    ///
    /// The key is derived from the candidate's decoded token path, so an override
    /// reaches every path that produces the same canonical reading and text
    /// instead of only the edge whose own code happens to match.
    ///
    /// Corrections and non-dictionary candidates resolve with an empty token path
    /// in `resolve_final_candidates`, so the write and block/pin paths key them by
    /// their own code; this mirrors that rule to keep all three keys identical.
    fn apply_candidate_override_offsets(&self, entries: &mut [RankedEntry]) {
        let Some(snapshot) = self.scoring.user_context else {
            return;
        };
        for entry in entries {
            let raw_code = entry.candidate.code.to_ascii_lowercase();
            let text = entry.candidate.text.as_str();
            let code = if entry.candidate.is_correction()
                || entry.candidate.source != CandidateSource::Dictionary
            {
                raw_code.clone()
            } else {
                let token_refs: Vec<&LearningToken> = entry.token_path.iter().collect();
                learning_phrase_code(&entry.candidate.code, &authoritative_reading(&token_refs))
            };
            let Some(candidate_override) = snapshot.candidate_override(&code, text).or_else(|| {
                (code != raw_code)
                    .then(|| snapshot.candidate_override(&raw_code, text))
                    .flatten()
            }) else {
                continue;
            };
            if matches!(
                candidate_override.kind,
                CandidateOverrideKind::Boost | CandidateOverrideKind::Lower
            ) {
                entry.candidate.score_q16 = entry
                    .candidate
                    .score_q16
                    .saturating_add(candidate_override.offset_q16());
            }
        }
    }

    /// Final ranking: merge recall sources, apply display tiers/quotas, rerank, and resolve learning paths.
    pub(crate) fn finalize(
        mut self,
        projection: Option<&dyn Fn(&str) -> String>,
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
            let mut all_candidates = std::mem::take(&mut self.candidates);
            self.apply_candidate_override_offsets(&mut all_candidates);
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
        if !self.apply_rerank(
            rerank_channel,
            &mut ranked,
            sentence_limit,
            cancellation,
            timings,
        ) {
            return Ok(None);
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
}

fn code_len_without_separators(code: &str) -> usize {
    code.chars().filter(|&ch| ch != '\'').count()
}

fn append_attribute(attributes: &mut Vec<CandidateAttribute>, attribute: CandidateAttribute) {
    if !attributes.contains(&attribute) {
        attributes.push(attribute);
        attributes.sort_unstable();
    }
}

#[cfg(test)]
mod tests {
    include!("ranking/tests.rs");
    yivacy_tests!(ranking);
}

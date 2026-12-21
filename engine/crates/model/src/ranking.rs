//! Deep post-decoding ranking, scoring policy, and candidate finalization.
//!
//! [`CandidateRanker`] owns one refresh's candidate set. It scores recalled
//! candidates, then delegates each stage that carries its own rules: `merge`
//! collapses duplicate paths, `policy` assigns display roles and quotas,
//! `rerank` runs the optional neural pass, and `finalize` projects the text and
//! resolves learning paths.

#[cfg(feature = "evaluation-diagnostics")]
mod diagnostics;
mod finalize;
mod merge;
mod policy;
mod rerank;

use crate::analysis::SegmentationAnalysis;
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::scoring::{
    prefix_score_q16, score_dictionary_text_with_context, BeamModelSettings, BeamScoringContext,
    HistorySnapshot, OctagramHistory, PrefixScoreBounds,
};
use crate::timings::CandidateStageTimings;
use merge::merge_regular_and_corrections_indexed;
use policy::{apply_incomplete_code_penalty, candidate_has_learning_preference, CandidateRole};
use rerank::RerankChannel;
pub(crate) use rerank::RerankerBinding;
use rustc_hash::FxHashSet as HashSet;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::PreparedOctagramContext;
use yivacy_rules::decoder_defaults;
use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateMetadata, CandidateSource, YivacyError,
};

const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;
/// Pre-rerank leaders that must remain visible even if neural ordering demotes them.
const RERANK_PROTECTED_TOP_RANKS: usize = 3;

/// Coordinates candidate scoring, supplemental capping, and final merging for one refresh.
pub(crate) struct CandidateRanker<'a> {
    analysis: &'a SegmentationAnalysis,
    dictionary: &'a MemoryDictionary,
    model_settings: &'a BeamModelSettings,
    scoring: BeamScoringContext<'a>,
    reranker: Option<RerankerBinding<'a>>,
    /// Root Octagram context: the two trailing committed words.
    /// Committed session history every recalled candidate is scored against.
    root_history: HistorySnapshot,
    root_octagram_context: Option<PreparedOctagramContext>,
    direct_texts: HashSet<&'a str>,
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
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::coverage(dictionary, analysis);
        let code = analysis.code();
        let input_code_len = code.chars().count();
        let flattened_code_len = code_len_without_separators(code);
        let has_separator = code.contains('\'');
        let single_canonical_syllable =
            !has_separator && yivacy_pinyin::is_pinyin_syllable(canonical_code);
        let single_syllable_query =
            single_canonical_syllable || (!has_separator && input_code_len == 1);
        let root_octagram_history =
            OctagramHistory::from_initial(scoring.initial_context, scoring.octagram_context);
        let root_history = HistorySnapshot::from_context(
            scoring.user_context_word,
            scoring.initial_context,
            std::iter::empty(),
        );
        let root_octagram_context =
            scoring.prepared_octagram_context(0, root_octagram_history.as_slice(), None);
        Self {
            analysis,
            dictionary,
            model_settings,
            scoring,
            reranker,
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

    pub(crate) fn direct_texts(&self) -> &HashSet<&'a str> {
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
        direct_texts: HashSet<&'a str>,
    ) {
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::recall("exact_candidates", &exact_candidates);
        let code = self.analysis.code();
        for entry in &mut exact_candidates {
            entry.preserve_lookup_code = entry.candidate.code != code;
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
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::recall("beam_decoded", &decoded_sentences);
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
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::recall("abbreviation_candidates", &abbreviations);
        let code = self.analysis.code();
        for entry in &mut abbreviations {
            entry.preserve_lookup_code = entry.candidate.code != code;
        }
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
                self.model_settings.user_context_weight_percent(),
            )?
        } else {
            0
        };
        let octagram_upper = if self.scoring.has_initial_octagram_context() {
            match (self.scoring.octagram, self.root_octagram_context.as_ref()) {
                (Some(model), Some(root_ctx)) => model.max_context_score_q16(root_ctx).max(0),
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
        candidate.score_q16 = prefix_score_q16(
            candidate.score_q16,
            candidate.code.chars().count(),
            self.flattened_code_len,
            self.complete_code_exists,
        );
    }

    pub(crate) fn record_prefixes(&mut self, mut prefixes: Vec<RankedEntry>) {
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::recall("prefix_candidates", &prefixes);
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
            let keep = is_direct_full
                || candidate_has_learning_preference(
                    &entry.candidate,
                    entry.token_path_opt(),
                    user_context,
                );
            #[cfg(feature = "evaluation-diagnostics")]
            if !keep {
                diagnostics::drop_entry(entry, "single_final_prune");
            }
            keep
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
            &self.root_history,
            self.model_settings,
            self.root_octagram_context.as_ref(),
        );
        candidate.score_q16 = candidate.score_q16.saturating_add(context_adjustment);
        for attribute in attributes {
            append_attribute(&mut candidate.attributes, attribute);
        }
    }

    /// Merges recall sources, removes blocked candidates, then applies quotas and reranking.
    pub(crate) fn finalize(
        mut self,
        projection: Option<&dyn Fn(&str) -> String>,
        prior_utf16_len: usize,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> Result<Option<Vec<(Candidate, CandidateMetadata)>>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let code = self.analysis.code();
        let rerank_channel = self.rerank_channel();
        let (pre_rerank_sentence_limit, defer_stem_dedup) = match rerank_channel {
            Some((binding, RerankChannel::Long)) => (
                Some(
                    usize::from(binding.params.max_candidates)
                        .max(decoder_defaults::MAX_BEAM_CANDIDATES),
                ),
                true,
            ),
            Some((_, RerankChannel::Variant | RerankChannel::Contextual)) => (
                Some(decoder_defaults::RERANK_SHORT_SENTENCE_CANDIDATES),
                false,
            ),
            _ => (None, false),
        };
        let all_candidates = std::mem::take(&mut self.candidates);
        let (mut ranked, sentence_limit) = yivacy_rules::measure_stage!(timings, final_merge_ns, {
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
            let (mut merged, mut heads) = merge_regular_and_corrections_indexed(
                all_candidates,
                code,
                self.canonical_code,
                self.analysis.correction_edit_penalty_q16(),
                full_spelling_best,
                matches!(rerank_channel, Some((_, RerankChannel::Variant))),
                Some(self.dictionary),
            );
            #[cfg(feature = "evaluation-diagnostics")]
            {
                let post_merge: Vec<_> = heads
                    .iter()
                    .map(|&idx| merged[idx as usize].clone())
                    .collect();
                diagnostics::recall("post_merge", &post_merge);
            }
            if self
                .retain_unblocked_indexed(&mut merged, &mut heads, cancellation)
                .is_none()
            {
                return Ok(None);
            }
            let mut keep = finalize::display_span_winners(
                heads.iter().map(|&idx| &merged[idx as usize].candidate),
                self.analysis,
                self.dictionary,
            );
            heads.retain(|_| keep.next().expect("one decision per candidate"));
            let (tagged, sentence_limit) = self.apply_bucket_quotas_indexed(
                &merged,
                &heads,
                pre_rerank_sentence_limit,
                defer_stem_dedup,
            );
            (
                self.arrange_candidate_sections_indexed(merged, tagged),
                sentence_limit,
            )
        });
        let Some(protected_sentences) =
            self.apply_rerank(rerank_channel, &mut ranked, cancellation, timings)
        else {
            return Ok(None);
        };
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        self.trim_final_sentences(&mut ranked, sentence_limit, &protected_sentences);
        self.insert_composed_prefix_partial(&mut ranked);
        let Some(ranked) = yivacy_rules::measure_stage!(timings, learning_paths_ns, {
            self.resolve_final_candidates(ranked, projection, prior_utf16_len, code, cancellation)
        }) else {
            return Ok(None);
        };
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

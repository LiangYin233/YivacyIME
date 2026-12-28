//! Deep post-decoding ranking, scoring policy, and candidate finalization.
//!
//! [`CandidateRanker`] holds the scoring context for one refresh. It scores recalled
//! candidates, then delegates each stage that carries its own rules: `merge`
//! collapses duplicate paths, `policy` assigns display roles and section layout,
//! `quota` enforces bucket quotas, diversity, and post-rerank trimming,
//! `rerank` runs the optional neural pass with rare readings from `char_readings`,
//! and `finalize` projects the text and resolves learning paths.

mod char_readings;
#[cfg(feature = "evaluation-diagnostics")]
pub(crate) mod diagnostics;
mod finalize;
mod merge;
mod policy;
mod quota;
mod rerank;

pub use char_readings::DictionaryReranker;

use crate::analysis::SegmentationAnalysis;
use crate::defaults::decoder_defaults;
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::scoring::{
    BeamModelSettings, BeamScoringContext, HistorySnapshot, OctagramHistory, PrefixScoreBounds,
    apply_incomplete_code_penalty, prefix_score_q16, score_dictionary_text_with_context,
};
use crate::timings::CandidateStageTimings;
use merge::merge_regular_and_corrections_indexed;
use policy::{CandidateRole, candidate_has_learning_preference};
use rerank::RerankChannel;
pub(crate) use rerank::RerankerBinding;
use rustc_hash::FxHashSet as HashSet;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::PreparedOctagramContext;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateMetadata, CandidateSource, is_cancelled,
};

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
    root_history: Option<HistorySnapshot>,
    root_octagram_context: Option<PreparedOctagramContext>,
    direct_texts: HashSet<&'a str>,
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
        let root_history = scoring.user_context.map(|_| {
            HistorySnapshot::from_context(
                scoring.user_context_word,
                scoring.initial_context,
                std::iter::empty(),
            )
        });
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

    /// Only exact matches can influence subsequent exclusions and prefix scores.
    pub(crate) fn with_exact_matches(
        mut self,
        exact: &[RankedEntry],
        direct_texts: HashSet<&'a str>,
    ) -> Self {
        self.direct_texts = direct_texts;
        self.complete_code_exists = exact.iter().any(|entry| !entry.candidate.is_abbreviation());
        self
    }

    pub(crate) fn merge_beam_results(
        &self,
        candidates: &mut Vec<RankedEntry>,
        decoded_sentences: Vec<RankedEntry>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) {
        crate::measure_stage!(timings, decoded_merge_ns, {
            for mut entry in decoded_sentences {
                if !entry.candidate.is_correction()
                    && let [token] = entry.token_path.as_slice()
                {
                    entry.candidate.code = token.code.clone();
                }
                entry.is_prefix_completion = !entry.candidate.is_correction()
                    && entry.match_kind == CandidateMatchKind::PrefixCompletion
                    && entry.token_path.len() == 1
                    && !self.direct_texts.contains(entry.candidate.text.as_str());
                candidates.push(entry);
            }
        });
    }

    pub(crate) fn prefix_score_bounds(&self, prefix: &str) -> Option<PrefixScoreBounds> {
        if self.input_code_len <= 1 {
            return None;
        }
        let user_upper = if let (Some(snapshot), Some(root_history)) =
            (self.scoring.user_context, self.root_history.as_ref())
        {
            let history = &root_history.tokens;
            snapshot.prefix_user_score_upper_bound_q16(
                history,
                prefix,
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

    pub(crate) fn mark_prefix_completions(&self, prefixes: &mut [RankedEntry]) {
        for entry in prefixes {
            if entry.candidate.code.chars().count() > self.flattened_code_len {
                entry.is_prefix_completion = true;
            }
        }
    }

    pub(crate) fn finish_supplemental_candidates(&self, candidates: &mut Vec<RankedEntry>) {
        if self.single_final_query {
            self.prune_for_single_final_query(candidates);
        }
        self.ensure_fallback_candidate(candidates);
    }

    fn prune_for_single_final_query(&self, candidates: &mut Vec<RankedEntry>) {
        let user_context = self.scoring.user_context;
        candidates.retain(|entry| {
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

    fn ensure_fallback_candidate(&self, candidates: &mut Vec<RankedEntry>) {
        if candidates.is_empty() {
            let code = self.analysis.code();
            candidates.push(RankedEntry::recalled(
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
            self.root_history.as_ref(),
            self.model_settings,
            self.root_octagram_context.as_ref(),
        );
        candidate.score_q16 = candidate.score_q16.saturating_add(context_adjustment);
        for attribute in attributes {
            append_attribute(&mut candidate.attributes, attribute);
        }
    }

    fn merge_candidates(
        &self,
        all_candidates: Vec<RankedEntry>,
        rerank_variants: bool,
    ) -> (Vec<RankedEntry>, Vec<u32>) {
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
        merge_regular_and_corrections_indexed(
            all_candidates,
            self.analysis.code(),
            self.canonical_code,
            self.analysis.correction_edit_penalty_q16(),
            full_spelling_best,
            rerank_variants,
            Some(self.dictionary),
        )
    }

    fn select_candidates(
        &self,
        candidates: Vec<RankedEntry>,
        rerank_channel: Option<(RerankerBinding<'_>, RerankChannel)>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<RankedEntry>, usize)> {
        let (pre_rerank_sentence_limit, defer_stem_dedup) = match rerank_channel {
            Some((binding, RerankChannel::Long)) => (
                Some(
                    usize::from(binding.params.max_candidates)
                        .max(decoder_defaults::MAX_BEAM_CANDIDATES),
                ),
                true,
            ),
            Some((_, RerankChannel::Variant)) => {
                // The final display quota still applies after neural ranking.
                let mixed = candidates
                    .iter()
                    .filter(|entry| entry.mixed_spelling)
                    .count();
                (
                    Some(decoder_defaults::RERANK_SHORT_SENTENCE_CANDIDATES + mixed),
                    mixed > 0,
                )
            }
            Some((_, RerankChannel::Contextual)) => (
                Some(decoder_defaults::RERANK_SHORT_SENTENCE_CANDIDATES),
                false,
            ),
            _ => (None, false),
        };
        let variants = matches!(rerank_channel, Some((_, RerankChannel::Variant)));
        let (mut merged, mut heads) = self.merge_candidates(candidates, variants);
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("post_merge", heads.iter().map(|&i| &merged[i as usize]));
        self.retain_unblocked_indexed(&mut merged, &mut heads, cancellation)?;
        let mut keep = finalize::display_span_winners(
            heads.iter().map(|&idx| &merged[idx as usize].candidate),
            self.analysis,
            self.dictionary,
        );
        heads.retain(|_| keep.next().expect("one decision per candidate"));
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("post_filter", heads.iter().map(|&i| &merged[i as usize]));
        let (tagged, sentence_limit) = self.apply_bucket_quotas_indexed(
            &merged,
            &heads,
            pre_rerank_sentence_limit,
            defer_stem_dedup,
        );
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage(
            "post_quota",
            tagged.iter().map(|&(i, _)| &merged[i as usize]),
        );
        Some((
            self.arrange_candidate_sections_indexed(merged, tagged),
            sentence_limit,
        ))
    }

    /// Merges recall sources, removes blocked candidates, then applies quotas and reranking.
    pub(crate) fn finalize(
        self,
        candidates: Vec<RankedEntry>,
        projection: Option<&dyn Fn(&str) -> String>,
        prior_utf16_len: usize,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> Option<Vec<(Candidate, CandidateMetadata)>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let rerank_channel = self.rerank_channel();
        let (mut ranked, sentence_limit) = crate::measure_stage!(timings, final_merge_ns, {
            self.select_candidates(candidates, rerank_channel, cancellation)
        })?;
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("arranged", ranked.iter());
        let protected_sentences =
            self.apply_rerank(rerank_channel, &mut ranked, cancellation, timings)?;
        if is_cancelled(cancellation) {
            return None;
        }
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("post_rerank", ranked.iter());
        self.trim_final_sentences(&mut ranked, sentence_limit, &protected_sentences);
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("post_trim", ranked.iter());
        self.insert_composed_prefix_partial(&mut ranked);
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::stage("post_compose", ranked.iter());
        let ranked = crate::measure_stage!(timings, learning_paths_ns, {
            self.resolve_final_candidates(
                ranked,
                projection,
                prior_utf16_len,
                self.analysis.code(),
                cancellation,
            )
        })?;
        crate::measure_stage!(timings, cleanup_ns, {
            drop(self);
        });
        Some(ranked)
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

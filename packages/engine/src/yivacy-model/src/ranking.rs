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
use crate::beam::DecodedCandidate;
use crate::recall::{PrefixScoreBounds, RecalledCandidate};
use crate::scoring::{
    score_dictionary_text_with_context, BeamModelSettings, BeamScoringContext, RootScoringPath,
    ScoredPathContext,
};
use crate::timings::CandidateStageTimings;
pub use finalize::{CandidateTextProjection, RefreshedCandidate};
use merge::merge_regular_and_corrections;
use policy::{
    apply_incomplete_code_penalty, apply_prefix_penalties, candidate_has_learning_preference,
    retain_non_direct,
};
use rerank::RerankChannel;
pub(crate) use rerank::RerankerBinding;
use rustc_hash::FxHashSet as HashSet;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::PreparedOctagramContext;
use yivacy_rules::ranking_defaults;
use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateSource, LearningToken, YivacyError,
};

const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;

struct RankedEntry {
    candidate: Candidate,
    key_id: Option<u32>,
    match_kind: CandidateMatchKind,
    lookup_code: Option<String>,
    token_path: Vec<LearningToken>,
    uses_penalized_embedded_literal: bool,
    has_reservable_embedded_ascii: bool,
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
            has_reservable_embedded_ascii: false,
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
            has_reservable_embedded_ascii: false,
            is_prefix_completion,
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
                    has_reservable_embedded_ascii: decoded.has_reservable_embedded_ascii,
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

    /// Final ranking: merge recall sources, apply display tiers/quotas, rerank, and resolve learning paths.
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

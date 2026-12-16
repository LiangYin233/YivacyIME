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

use crate::analysis::{CandidateMatchKind, SegmentationAnalysis};
use crate::recall::PrefixScoreBounds;
use crate::scoring::{
    score_dictionary_text_with_context, BeamModelSettings, BeamScoringContext, HistorySnapshot,
    OctagramHistory,
};
use crate::timings::CandidateStageTimings;
use merge::merge_regular_and_corrections;
use policy::{
    apply_incomplete_code_penalty, apply_prefix_penalties, candidate_has_learning_preference,
    CandidateRole,
};
use rerank::RerankChannel;
pub(crate) use rerank::RerankerBinding;
use rustc_hash::FxHashSet as HashSet;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::PreparedOctagramContext;
use yivacy_rules::{decoder_defaults, ranking_defaults};
use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateMetadata, CandidateSource, LearningToken,
    YivacyError,
};

const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;
/// Pre-rerank leaders that must remain visible even if neural ordering demotes them.
const RERANK_PROTECTED_TOP_RANKS: usize = 3;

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
        #[cfg(feature = "evaluation-diagnostics")]
        diagnostics::recall("exact_candidates", &exact_candidates);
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
            entry.lookup_code =
                (entry.candidate.code != code).then(|| entry.candidate.code.clone());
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
            let merged = merge_regular_and_corrections(
                all_candidates,
                code,
                self.canonical_code,
                self.analysis.correction_edit_penalty_q16(),
                full_spelling_best,
                matches!(rerank_channel, Some((_, RerankChannel::Variant))),
                Some(self.dictionary),
            );
            #[cfg(feature = "evaluation-diagnostics")]
            diagnostics::recall("post_merge", &merged);
            let Some(merged) = self.retain_unblocked(merged, cancellation) else {
                return Ok(None);
            };
            let (tagged, sentence_limit) =
                self.apply_bucket_quotas(merged, pre_rerank_sentence_limit, defer_stem_dedup);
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

    fn insert_composed_prefix_partial(&self, ranked: &mut Vec<RankedEntry>) {
        let Some(top) = ranked.iter().find(|entry| {
            self.classify_candidate(entry) == CandidateRole::ComposedSentence
                && !entry.candidate.is_correction()
                && !entry.candidate.is_abbreviation()
                && entry.candidate.source == CandidateSource::Dictionary
                && !entry.uses_penalized_embedded_literal
                && entry.token_path.len() >= 2
        }) else {
            return;
        };
        let Some(last_token) = top.token_path.last() else {
            return;
        };
        let prefix_tokens = &top.token_path[..top.token_path.len() - 1];
        let Some(consumed_code_len) = align_composed_prefix_code(
            self.analysis.code(),
            prefix_tokens,
            last_token,
            self.input_code_len,
        ) else {
            return;
        };

        let mut prefix_text = String::new();
        let mut prefix_code = String::new();
        for token in prefix_tokens {
            prefix_text.push_str(&token.text);
            prefix_code.push_str(&token.code);
        }

        if ranked.iter().any(|entry| {
            entry.candidate.text == prefix_text
                && entry.candidate.consumed_code_len == consumed_code_len
        }) {
            return;
        }

        let entry = RankedEntry {
            candidate: Candidate {
                id: 0,
                text: prefix_text,
                consumed_code_len,
                code: prefix_code,
                source: CandidateSource::Dictionary,
                score_q16: top
                    .candidate
                    .score_q16
                    .saturating_sub(ranking_defaults::INCOMPLETE_CODE_PENALTY_Q16),
                attributes: Vec::new(),
                annotation: None,
            },
            key_id: None,
            match_kind: CandidateMatchKind::PartialSelection,
            lookup_code: None,
            token_path: prefix_tokens.to_vec(),
            uses_penalized_embedded_literal: false,
            has_reservable_embedded_ascii: false,
            is_prefix_completion: false,
        };
        let insert_idx = ranked
            .iter()
            .position(|entry| self.classify_candidate(entry) == CandidateRole::PartialWord)
            .unwrap_or(ranked.len());
        ranked.insert(insert_idx, entry);
    }
}

fn align_composed_prefix_code(
    code: &str,
    prefix_tokens: &[LearningToken],
    last_token: &LearningToken,
    input_code_len: usize,
) -> Option<u16> {
    let mut prefix_chars = prefix_tokens
        .iter()
        .flat_map(|token| token.code.chars())
        .filter(|&ch| ch != '\'')
        .peekable();
    prefix_chars.peek()?;

    let mut char_end = 0usize;
    let mut byte_end = 0usize;
    for (char_idx, (byte_idx, ch)) in code.char_indices().enumerate() {
        if ch == '\'' {
            continue;
        }
        let expected = prefix_chars.next()?;
        if !ch.eq_ignore_ascii_case(&expected) {
            return None;
        }
        if prefix_chars.peek().is_none() {
            char_end = char_idx + 1;
            byte_end = byte_idx + ch.len_utf8();
            if code[byte_end..].starts_with('\'') {
                char_end += 1;
                byte_end += '\''.len_utf8();
            }
            break;
        }
    }
    if prefix_chars.peek().is_some() || char_end == 0 || char_end >= input_code_len {
        return None;
    }

    let mut remaining_chars = code[byte_end..].chars().filter(|&ch| ch != '\'');
    let mut last_chars = last_token.code.chars().filter(|&ch| ch != '\'');
    loop {
        match (remaining_chars.next(), last_chars.next()) {
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(&b) => {}
            (None, None) => break,
            _ => return None,
        }
    }

    u16::try_from(char_end).ok()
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

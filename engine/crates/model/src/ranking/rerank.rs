//! The optional neural rerank pass over the top-ranked candidates.
//!
//! The reranker only returns an index order; the in-place permutation stays
//! here so display policy never learns about the model and the model never
//! learns about [`RankedEntry`]. Post-rerank trimming lives in `quota`.

use super::policy::CandidateRole;
use super::quota::SentenceSlots;
use super::{CandidateRanker, append_attribute};
use crate::DictionaryReranker;
use crate::defaults::{decoder_defaults, display, ranking_defaults};
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::policy::{RerankChannel, Spelling};
use crate::timings::CandidateStageTimings;
use std::sync::atomic::AtomicBool;
use yivacy_lm::{LinearEosPolicy, RERANKER_MAX_SEQUENCE_LENGTH, RerankCandidate};
use yivacy_types::RerankerParameters;
use yivacy_types::{CandidateAttribute, CandidateSource};

/// The reranker handle plus the parameters and left context for this refresh.
#[derive(Clone, Copy)]
pub(crate) struct RerankerBinding<'a> {
    pub(crate) model: &'a DictionaryReranker,
    pub(crate) params: RerankerParameters,
    pub(crate) context: yivacy_lm::TextScoringContext<&'a str>,
    pub(crate) char_logits_cache: Option<&'a yivacy_lm::CharLogitsCache>,
}

/// Give mixed paths a chance even when their extra word boundaries put
/// them below the sentence cutoff. Preserve the leading alternatives and
/// the correction slot, and keep the original order for score tie breaks.
fn include_mixed_paths(
    selected: &mut Vec<usize>,
    extra: impl Iterator<Item = usize>,
    limit: usize,
    correction: Option<usize>,
) {
    let reserve = display::VARIANT_RESERVED_LEADERS + 1;
    let capacity = limit.saturating_sub(reserve);
    let mut mixed: Vec<_> = extra
        .filter(|i| !selected.contains(i))
        .take(capacity)
        .collect();
    if mixed.is_empty() {
        return;
    }
    let keep = limit - mixed.len();
    if selected.len() > keep {
        if let Some(index) = correction
            && index >= keep
        {
            selected.swap(index, keep - 1);
        }
        #[cfg(feature = "evaluation-diagnostics")]
        for &index in &selected[keep..] {
            super::diagnostics::batch_exclusion(index, "mixed_reserve");
        }
        selected.truncate(keep);
    }
    selected.append(&mut mixed);
    selected.sort_unstable();
}

impl RerankChannel {
    fn accepts_lexical_role(self, role: CandidateRole) -> bool {
        match self {
            Self::Lexical(1) => role == CandidateRole::SingleChar,
            Self::Lexical(_) => matches!(
                role,
                CandidateRole::ExactWord | CandidateRole::ComposedSentence
            ),
            _ => false,
        }
    }
}

/// Both sides of this word boundary already occur in higher-ranked paths.
fn recombined(
    path: &[yivacy_types::LearningToken],
    earlier: &[usize],
    ranked: &[RankedEntry],
) -> bool {
    let paths = earlier.iter().map(|&i| &ranked[i].token_path);
    (1..path.len()).any(|cut| {
        let (prefix, suffix) = path.split_at(cut);
        paths.clone().any(|p| p.starts_with(prefix)) && paths.clone().any(|p| p.ends_with(suffix))
    })
}

/// Applies `order` to the slots named by `indices`, following permutation cycles.
fn permute_selected_in_place<T>(entries: &mut [T], indices: &[usize], order: &[usize]) {
    let mut visited = vec![false; order.len()];
    for start in 0..order.len() {
        if visited[start] || order[start] == start {
            visited[start] = true;
            continue;
        }
        let mut curr = start;
        while !visited[curr] {
            visited[curr] = true;
            let next = order[curr];
            if !visited[next] {
                entries.swap(indices[curr], indices[next]);
            }
            curr = next;
        }
    }
}

impl<'a> CandidateRanker<'a> {
    pub(super) fn is_exact_rerank_word(&self, entry: &RankedEntry) -> bool {
        entry.match_kind == CandidateMatchKind::FullSpelling
            && self.classify_candidate(entry) == CandidateRole::ExactWord
    }

    fn rerank_order(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        entries: &mut [RankedEntry],
        indices: &mut Vec<usize>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        if yivacy_types::is_cancelled(cancellation) {
            return None;
        }
        let context = match binding.context {
            ctx if binding.params.context_enabled => ctx,
            // When conditioning is disabled, preserve the caller's cache policy.
            yivacy_lm::TextScoringContext::Host(_) => yivacy_lm::TextScoringContext::Host(""),
            _ => "".into(),
        };
        if channel == RerankChannel::Lexical(1) {
            let characters: Vec<_> = indices
                .iter()
                .map(|&index| {
                    let entry = &entries[index];
                    let reading = entry
                        .key_id
                        .map(|key| self.dictionary.key_code(key))
                        .or_else(|| {
                            entry
                                .token_path
                                .first()?
                                .reading
                                .first()
                                .map(String::as_str)
                        })
                        .unwrap_or(self.analysis.code());
                    (
                        &entry.candidate,
                        binding.model.rare_reading(&entry.candidate.text, reading),
                    )
                })
                .collect();
            return binding.model.rerank_characters(
                context,
                &characters,
                binding.char_logits_cache,
                cancellation,
            );
        }
        for &index in indices.iter() {
            let entry = &mut entries[index];
            if entry.token_path.is_empty() {
                self.ensure_token_path(entry, None, cancellation)?;
            }
        }
        let code = self.analysis.code();
        let fuzzy = self.analysis.spelling_rules().fuzzy();
        let readings: Vec<_> = indices
            .iter()
            .map(|&index| {
                let path = &entries[index].token_path;
                (!path.is_empty() && path.iter().all(|token| !token.reading.is_empty())).then(
                    || {
                        path.iter()
                            .flat_map(|token| token.reading.iter().map(String::as_str))
                            .collect::<Vec<_>>()
                    },
                )
            })
            .collect();
        let selected: Vec<_> = indices
            .iter()
            .zip(&readings)
            .map(|(&index, reading)| {
                let entry = &entries[index];
                RerankCandidate {
                    candidate: &entry.candidate,
                    segment_count: entry.token_path.len(),
                    single_char_tokens: entry
                        .token_path
                        .iter()
                        .filter(|token| token.text.chars().count() == 1)
                        .count(),
                    is_exact_word: self.is_exact_rerank_word(entry),
                    reading: reading.as_deref().unwrap_or(&[]),
                }
            })
            .collect();
        let limit = channel.batch_limit(binding.params);
        if channel == RerankChannel::Long && indices.len() > limit {
            let (subset, order) = binding.model.rerank_adaptive(
                code,
                context,
                &selected,
                fuzzy,
                limit,
                cancellation,
            )?;
            for (slot, &source) in subset.iter().enumerate() {
                indices[slot] = indices[source];
            }
            indices.truncate(subset.len());
            #[cfg(feature = "evaluation-diagnostics")]
            self.record_batch(binding, entries, indices, channel);
            return Some(order);
        }
        let eos_policy = match channel {
            RerankChannel::Variant => {
                return binding.model.rerank_variants(
                    (self.query.flat_len >= usize::from(binding.params.min_code_len))
                        .then_some((code, fuzzy)),
                    context,
                    &selected,
                    cancellation,
                );
            }
            RerankChannel::Lexical(_) => LinearEosPolicy::ContextualLexical,
            RerankChannel::Contextual => LinearEosPolicy::Exclude,
            RerankChannel::Long => LinearEosPolicy::Include,
        };
        binding
            .model
            .rerank_order(code, context, &selected, fuzzy, eos_policy, cancellation)
    }

    /// A legal syllable sequence can still be a typo. Compare the best
    /// complete paths before the exact-spelling merge caps correction scores.
    fn competing_correction(&self, candidates: &[RankedEntry]) -> bool {
        if self.complete_code_exists || self.analysis.correction_edges.is_empty() {
            return false;
        }
        let mut exact = None;
        let mut corrected = None;
        for entry in candidates {
            if entry.match_kind != CandidateMatchKind::FullSpelling
                || entry.uses_penalized_embedded_literal
            {
                continue;
            }
            let candidate = &entry.candidate;
            if candidate.is_correction() {
                if candidate.text.chars().count() >= display::SHORT_RERANK_MIN_CHARS {
                    corrected = corrected.max(Some(candidate.score_q16));
                }
            } else {
                exact = exact.max(Some(candidate.score_q16));
            }
        }
        exact.zip(corrected).is_some_and(|(best, alternative)| {
            alternative.saturating_add(self.analysis.spelling.edit_penalty_q16()) >= best
        })
    }

    pub(super) fn rerank_channel(
        &self,
        candidates: &[RankedEntry],
    ) -> Option<(RerankerBinding<'a>, RerankChannel)> {
        let binding = self.reranker?;
        if binding.params.enabled
            && self.analysis.spelling == Spelling::Confident
            && self.competing_correction(candidates)
        {
            return Some((binding, RerankChannel::Variant));
        }
        let channel = RerankChannel::select(
            self.analysis.spelling,
            self.query.flat_len,
            binding.params,
            !binding.context.is_empty(),
        )?;
        Some((binding, channel))
    }

    fn rerank_eligibility(
        &self,
        entry: &RankedEntry,
        binding: RerankerBinding<'_>,
    ) -> Result<usize, &'static str> {
        let candidate = &entry.candidate;
        let confident = self.analysis.spelling == Spelling::Confident;
        let reason = if usize::from(candidate.consumed_code_len) != self.query.len {
            "partial_input"
        } else if candidate.source != CandidateSource::Dictionary {
            "non_dictionary"
        } else if confident && candidate.is_abbreviation() {
            "abbr_under_confident"
        } else if entry.is_prefix_completion {
            "prefix_completion"
        } else if entry.uses_penalized_embedded_literal {
            "embedded_literal"
        } else if candidate.has_attribute(CandidateAttribute::User) {
            "user_attr"
        } else {
            let len = candidate.text.chars().count();
            if len <= Self::max_rerank_candidate_chars(binding) {
                return Ok(len);
            }
            "max_chars"
        };
        Err(reason)
    }

    fn max_rerank_candidate_chars(binding: RerankerBinding<'_>) -> usize {
        let special_tokens =
            1 + usize::from(binding.params.context_enabled && !binding.context.is_empty());
        RERANKER_MAX_SEQUENCE_LENGTH.saturating_sub(special_tokens)
    }

    pub(super) fn batch_role(
        &self,
        entry: &RankedEntry,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
    ) -> Result<CandidateRole, &'static str> {
        let len = self.rerank_eligibility(entry, binding)?;
        if self.analysis.spelling == Spelling::Confident
            && entry.candidate.is_correction()
            && (channel != RerankChannel::Variant || len < display::SHORT_RERANK_MIN_CHARS)
        {
            return Err("correction_under_confident");
        }
        let lexical = matches!(channel, RerankChannel::Lexical(_));
        if lexical && entry.match_kind != CandidateMatchKind::FullSpelling {
            return Err("not_full_spelling");
        }
        channel.check_length(len, binding.params)?;
        let role = self.classify_candidate(entry);
        if lexical {
            if !channel.accepts_lexical_role(role) {
                return Err("lexical_role");
            }
            if !binding.model.supports_lexical_text(&entry.candidate.text) {
                return Err("unsupported_lexical_text");
            }
        }
        Ok(role)
    }

    fn rerank_batch(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        ranked: &[RankedEntry],
    ) -> Option<(Vec<usize>, RerankChannel)> {
        if channel == RerankChannel::Contextual {
            // The first non-user candidate must lead the lexical batch.
            if let Some(first) = ranked
                .iter()
                .position(|entry| !entry.candidate.has_attribute(CandidateAttribute::User))
                && let Some(lexical) =
                    RerankChannel::lexical(ranked[first].candidate.text.chars().count())
                && let Some(selected) = self.select_batch(binding, lexical, ranked, first)
            {
                return Some((selected, lexical));
            }
            if self.query.flat_len < display::SHORT_RERANK_MIN_CODE_LEN {
                #[cfg(feature = "evaluation-diagnostics")]
                yivacy_lm::diagnostics::update(|trace| {
                    trace["skip_reason"] = "lexical_batch_unavailable_below_short_min".into()
                });
                return None;
            }
        }
        Some((self.select_batch(binding, channel, ranked, 0)?, channel))
    }

    fn select_batch(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        ranked: &[RankedEntry],
        start: usize,
    ) -> Option<Vec<usize>> {
        let check_typo =
            channel == RerankChannel::Variant && self.analysis.spelling == Spelling::Confident;
        let mut limit = channel.batch_limit(binding.params);
        if check_typo {
            // A plausible legal spelling already has a strong prior. Only
            // compare its leading interpretations with the best local edits.
            limit = limit.min(display::SHORT_RERANK_MAX_CANDIDATES);
        }
        let mut cap = channel.sentence_limit(binding.params);
        if check_typo {
            cap.slots = limit.div_ceil(2);
        }
        // A dense abbreviation beam can fill the batch with composed paths.
        // Let them use spare slots while leaving room for a correction.
        if channel == RerankChannel::Variant
            && !self.analysis.spelling.is_full()
            && !decoder_defaults::is_long_input(self.query.flat_len)
            && ranked
                .iter()
                .take(limit)
                .filter(|entry| {
                    entry.candidate.is_abbreviation() && self.is_composed_sentence(entry)
                })
                .count()
                >= decoder_defaults::AMBIGUOUS_INITIAL_BRANCHES
        {
            cap.slots = (2 * cap.slots).min(limit.saturating_sub(1));
        }
        let mut sentence_cap = SentenceSlots::new(cap.slots, cap.reserve_shape);
        let mut remaining = ranked.iter().enumerate().skip(start);
        let mut selected = Vec::with_capacity(limit);
        for (index, entry) in remaining.by_ref() {
            let Ok(role) = self.batch_role(entry, binding, channel) else {
                if index == start && matches!(channel, RerankChannel::Lexical(_)) {
                    return None;
                }
                continue;
            };
            if role == CandidateRole::ComposedSentence
                && let Err(_reason) = sentence_cap.admit(entry, Some(index))
            {
                #[cfg(feature = "evaluation-diagnostics")]
                super::diagnostics::batch_exclusion(index, _reason);
                continue;
            }
            selected.push(index);
            if selected.len() == limit {
                break;
            }
        }
        if selected.len() < limit {
            selected.extend(sentence_cap.backfill());
        }
        if channel == RerankChannel::Long
            && selected.len() == limit
            && decoder_defaults::is_long_input(self.query.flat_len)
            && (display::MIN_ADAPTIVE_BATCH..decoder_defaults::MAX_BEAM_CANDIDATES).contains(&limit)
        {
            // A single-fork reserve can displace the only coherent combination
            // of two alternatives. Let the first pass choose the anchor instead.
            selected.extend(
                remaining
                    .by_ref()
                    .filter_map(|(index, entry)| {
                        (self.batch_role(entry, binding, channel)
                            == Ok(CandidateRole::ComposedSentence))
                        .then_some(index)
                    })
                    .take(decoder_defaults::MAX_BEAM_CANDIDATES - limit),
            );
        } else if channel == RerankChannel::Long && selected.len() == limit {
            // Score sorting can bury a single fork under combinations of other
            // forks. Replace only trailing ordinary sentences, never the leader.
            let mut slots = (1..selected.len()).rev();
            for (index, entry) in remaining.by_ref() {
                if !entry.beam_fork
                    || self.batch_role(entry, binding, channel)
                        != Ok(CandidateRole::ComposedSentence)
                {
                    continue;
                }
                let Some(slot) = slots.find(|&slot| {
                    let row = &ranked[selected[slot]];
                    !row.beam_fork && self.is_composed_sentence(row)
                }) else {
                    break;
                };
                if !recombined(
                    &ranked[selected[slot]].token_path,
                    &selected[..slot],
                    ranked,
                ) {
                    break;
                }
                #[cfg(feature = "evaluation-diagnostics")]
                super::diagnostics::batch_exclusion(selected[slot], "beam_fork_reserve");
                selected.remove(slot);
                selected.push(index);
            }
        }
        if channel == RerankChannel::Variant {
            // A full batch only needs the next eligible correction. Ordinary
            // rows beyond the cutoff must not consume or report sentence slots.
            let mut correction = selected
                .iter()
                .position(|&i| ranked[i].candidate.is_correction());
            if selected.len() == limit
                && correction.is_none()
                && let Some((index, _)) = remaining.find(|(_, entry)| {
                    entry.candidate.is_correction()
                        && self.batch_role(entry, binding, channel).is_ok()
                })
            {
                let last = selected.len() - 1;
                #[cfg(feature = "evaluation-diagnostics")]
                super::diagnostics::batch_exclusion(selected[last], "correction_reserve");
                selected[last] = index;
                correction = Some(last);
            }
            // Mixed paths can bypass the ordinary length and sentence limits.
            let mixed = ranked.iter().enumerate().filter_map(|(i, entry)| {
                (entry.mixed_spelling && self.rerank_eligibility(entry, binding).is_ok())
                    .then_some(i)
            });
            include_mixed_paths(&mut selected, mixed, limit, correction);
        }
        let &[first, second, ..] = selected.as_slice() else {
            return None;
        };
        if channel == RerankChannel::Contextual {
            let gap = ranked[first]
                .candidate
                .score_q16
                .saturating_sub(ranked[second].candidate.score_q16);
            if gap > ranking_defaults::SHORT_RERANK_MARGIN_Q16 {
                #[cfg(feature = "evaluation-diagnostics")]
                yivacy_lm::diagnostics::update(|trace| {
                    trace["skip_reason"] = "short_score_gap".into()
                });
                return None;
            }
        }
        Some(selected)
    }

    /// Runs the rerank pass selected for this refresh; `None` when cancelled.
    pub(super) fn apply_rerank(
        &self,
        rerank_channel: Option<(RerankerBinding<'a>, RerankChannel)>,
        ranked: &mut [RankedEntry],
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> Option<()> {
        #[cfg(feature = "evaluation-diagnostics")]
        self.record_pre_rerank(ranked, rerank_channel);
        if yivacy_types::is_cancelled(cancellation) {
            return None;
        }
        if let Some((binding, channel)) = rerank_channel
            && let Some((mut selected, channel)) = self.rerank_batch(binding, channel, ranked)
        {
            if yivacy_types::is_cancelled(cancellation) {
                return None;
            }
            #[cfg(feature = "evaluation-diagnostics")]
            self.record_batch(binding, ranked, &selected, channel);
            let order = crate::measure_stage!(timings, rerank_ns, {
                self.rerank_order(binding, channel, ranked, &mut selected, cancellation)
            });
            #[cfg(feature = "evaluation-diagnostics")]
            for &index in &selected {
                self.record_structure(&ranked[index]);
            }
            match order {
                Some(order) => {
                    if order.iter().enumerate().any(|(pos, &orig)| pos != orig) {
                        permute_selected_in_place(ranked, &selected, &order);
                    }
                    for &index in &selected {
                        append_attribute(
                            &mut ranked[index].candidate.attributes,
                            CandidateAttribute::Onnx,
                        );
                    }
                }
                None if yivacy_types::is_cancelled(cancellation) => return None,
                None => {}
            }
        } else {
            #[cfg(feature = "evaluation-diagnostics")]
            super::diagnostics::skipped_batch();
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(rerank);
}

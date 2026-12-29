//! The optional neural rerank pass over the top-ranked candidates.
//!
//! The reranker only returns an index order; the in-place permutation stays
//! here so display policy never learns about the model and the model never
//! learns about [`RankedEntry`]. Post-rerank trimming lives in `quota`.

use super::policy::CandidateRole;
use super::quota::SentenceSlots;
use super::{CandidateRanker, append_attribute};
use crate::DictionaryReranker;
use crate::defaults::display::{
    self, MAX_RERANK_CHARACTERS, MAX_RERANK_LEXICAL_WORDS, MAX_RERANK_VARIANT_WORDS,
    MAX_RERANK_WORD_CHARS, RERANK_PROTECTED_TOP_RANKS,
};
use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::policy::{RerankChannel, Spelling};
use crate::timings::CandidateStageTimings;
use std::sync::atomic::AtomicBool;
use yivacy_lm::{LinearEosPolicy, RERANKER_MAX_SEQUENCE_LENGTH, RerankCandidate};
use yivacy_rules::RerankerParameters;
use yivacy_types::{CandidateAttribute, CandidateSource};

/// The reranker handle plus the parameters and left context for this refresh.
#[derive(Clone, Copy)]
pub(crate) struct RerankerBinding<'a> {
    pub(crate) model: &'a DictionaryReranker,
    pub(crate) params: RerankerParameters,
    pub(crate) context: yivacy_lm::TextScoringContext<&'a str>,
    pub(crate) char_logits_cache: Option<&'a yivacy_lm::CharLogitsCache>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RerankScoring {
    Variant,
    Linear,
    Lexical,
    NextCharacter,
}

fn variant_slots(
    mut eligible: impl Iterator<Item = usize>,
    limit: usize,
    is_correction: impl Fn(&usize) -> bool,
) -> Vec<usize> {
    let mut selected: Vec<_> = eligible.by_ref().take(limit).collect();
    if selected.len() >= 2
        && !selected.iter().any(&is_correction)
        && let Some(index) = eligible.find(is_correction)
    {
        selected.pop();
        selected.push(index);
    }
    selected
}

/// Give mixed paths a chance even when their extra word boundaries put
/// them below the sentence cutoff. Preserve the leading alternatives and
/// the correction slot, and keep the original order for score tie breaks.
fn include_mixed_paths(
    selected: &mut Vec<usize>,
    extra: impl Iterator<Item = usize>,
    limit: usize,
    is_correction: impl Fn(&usize) -> bool,
) {
    let reserve = RERANK_PROTECTED_TOP_RANKS + 1;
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
        if let Some(index) = selected.iter().position(is_correction)
            && index >= keep
        {
            selected.swap(index, keep - 1);
        }
        selected.truncate(keep);
    }
    selected.append(&mut mixed);
    selected.sort_unstable();
}

fn lexical_scoring(char_count: usize, max_candidates: usize) -> Option<(usize, RerankScoring)> {
    match char_count {
        1 => Some((MAX_RERANK_CHARACTERS, RerankScoring::NextCharacter)),
        2..=MAX_RERANK_WORD_CHARS => Some((
            MAX_RERANK_LEXICAL_WORDS.min(max_candidates),
            RerankScoring::Lexical,
        )),
        _ => None,
    }
}

impl RerankScoring {
    pub(super) fn accepts_lexical_role(self, role: CandidateRole) -> bool {
        matches!(
            (self, role),
            (Self::NextCharacter, CandidateRole::SingleChar)
                | (
                    Self::Lexical,
                    CandidateRole::ExactWord | CandidateRole::ComposedSentence
                )
        )
    }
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
    fn rerank_order(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        scoring: RerankScoring,
        entries: &mut [RankedEntry],
        indices: &[usize],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        if yivacy_types::is_cancelled(cancellation) {
            return None;
        }
        let context = if binding.params.context_enabled {
            binding.context
        } else {
            "".into()
        };
        if scoring == RerankScoring::NextCharacter {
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
        for &index in indices {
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
                    is_exact_word: entry.match_kind == CandidateMatchKind::FullSpelling
                        && self.classify_candidate(entry) == CandidateRole::ExactWord,
                    reading: reading.as_deref().unwrap_or(&[]),
                }
            })
            .collect();
        match scoring {
            RerankScoring::Variant => binding.model.rerank_variants(
                (self.query.flat_len >= usize::from(binding.params.min_code_len))
                    .then_some((code, fuzzy)),
                context,
                &selected,
                cancellation,
            ),
            RerankScoring::Linear | RerankScoring::Lexical => {
                let eos_policy = if scoring == RerankScoring::Lexical {
                    LinearEosPolicy::ContextualLexical
                } else if channel == RerankChannel::Contextual {
                    LinearEosPolicy::Exclude
                } else {
                    LinearEosPolicy::Include
                };
                binding.model.rerank_order(
                    code,
                    context,
                    &selected,
                    fuzzy,
                    eos_policy,
                    cancellation,
                )
            }
            RerankScoring::NextCharacter => unreachable!(),
        }
    }

    pub(super) fn rerank_channel(&self) -> Option<(RerankerBinding<'a>, RerankChannel)> {
        let binding = self.reranker?;
        let channel = RerankChannel::select(
            self.analysis.spelling,
            self.query.flat_len,
            binding.params,
            !binding.context.is_empty(),
        )?;
        Some((binding, channel))
    }

    pub(super) fn rerank_eligibility(
        &self,
        entry: &RankedEntry,
        max_chars: usize,
    ) -> Result<(), &'static str> {
        let candidate = &entry.candidate;
        let confident = self.analysis.spelling == Spelling::Confident;
        let reason = if usize::from(candidate.consumed_code_len) != self.query.len {
            "partial_input"
        } else if candidate.source != CandidateSource::Dictionary {
            "non_dictionary"
        } else if confident && candidate.is_correction() {
            "correction_under_confident"
        } else if confident && candidate.is_abbreviation() {
            "abbr_under_confident"
        } else if entry.is_prefix_completion {
            "prefix_completion"
        } else if entry.uses_penalized_embedded_literal {
            "embedded_literal"
        } else if candidate.has_attribute(CandidateAttribute::User) {
            "user_attr"
        } else if candidate.text.chars().count() > max_chars {
            "max_chars"
        } else {
            return Ok(());
        };
        Err(reason)
    }

    pub(super) fn max_rerank_candidate_chars(binding: RerankerBinding<'_>) -> usize {
        let special_tokens = if binding.params.context_enabled && !binding.context.is_empty() {
            2
        } else {
            1
        };
        RERANKER_MAX_SEQUENCE_LENGTH.saturating_sub(special_tokens)
    }

    fn lexical_batch(
        &self,
        binding: RerankerBinding<'_>,
        ranked: &[RankedEntry],
    ) -> Option<(Vec<usize>, RerankScoring)> {
        let (first_index, first) = ranked
            .iter()
            .enumerate()
            .find(|(_, entry)| !entry.candidate.has_attribute(CandidateAttribute::User))?;
        let char_count = first.candidate.text.chars().count();
        let (limit, scoring) =
            lexical_scoring(char_count, usize::from(binding.params.max_candidates))?;
        let max_candidate_chars = Self::max_rerank_candidate_chars(binding);
        let matches_batch = |entry: &RankedEntry, role: CandidateRole| {
            self.rerank_eligibility(entry, max_candidate_chars).is_ok()
                && entry.match_kind == CandidateMatchKind::FullSpelling
                && entry.candidate.text.chars().count() == char_count
                && scoring.accepts_lexical_role(role)
                && binding.model.supports_lexical_text(&entry.candidate.text)
        };
        let first_role = self.classify_candidate(first);
        if !matches_batch(first, first_role) {
            return None;
        }
        let mut indices = Vec::with_capacity(limit);
        indices.push(first_index);
        let mut sentence_cap =
            SentenceSlots::new(display::RERANK_SHORT_SENTENCE_INPUT_CANDIDATES, true);
        if first_role == CandidateRole::ComposedSentence {
            sentence_cap.record(first);
        }
        for (index, entry) in ranked.iter().enumerate().skip(first_index + 1) {
            if indices.len() == limit {
                break;
            }
            let role = self.classify_candidate(entry);
            if !matches_batch(entry, role) {
                continue;
            }
            if role == CandidateRole::ComposedSentence && !sentence_cap.admit(index, entry) {
                continue;
            }
            indices.push(index);
        }
        if indices.len() < limit {
            indices.extend(sentence_cap.backfill());
        }
        (indices.len() >= 2).then_some((indices, scoring))
    }

    fn rerank_batch(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        ranked: &[RankedEntry],
    ) -> Option<(Vec<usize>, RerankScoring)> {
        let max_candidates = usize::from(binding.params.max_candidates);
        let limit = match channel {
            RerankChannel::Variant => MAX_RERANK_VARIANT_WORDS.min(max_candidates),
            RerankChannel::Long => max_candidates,
            RerankChannel::Contextual => {
                let lexical = self.lexical_batch(binding, ranked);
                if lexical.is_some() {
                    return lexical;
                }
                if self.query.flat_len < display::SHORT_RERANK_MIN_CODE_LEN {
                    #[cfg(feature = "evaluation-diagnostics")]
                    yivacy_lm::diagnostics::update(|trace| {
                        trace["skip_reason"] = "lexical_batch_unavailable_below_short_min".into()
                    });
                    return None;
                }
                display::SHORT_RERANK_MAX_CANDIDATES
            }
        };
        let min_chars = channel.min_chars(binding.params);
        let max_candidate_chars = Self::max_rerank_candidate_chars(binding);
        let max_composed_sentences = match channel {
            RerankChannel::Long => max_candidates.min(decoder_defaults::MAX_BEAM_CANDIDATES),
            RerankChannel::Variant | RerankChannel::Contextual => {
                display::RERANK_SHORT_SENTENCE_INPUT_CANDIDATES
            }
        };
        let mut sentence_cap =
            SentenceSlots::new(max_composed_sentences, channel != RerankChannel::Long);
        let eligible = ranked
            .iter()
            .enumerate()
            .filter(|&(index, entry)| {
                if self.rerank_eligibility(entry, max_candidate_chars).is_err()
                    || entry.candidate.text.chars().count() < min_chars
                {
                    return false;
                }
                if self.classify_candidate(entry) == CandidateRole::ComposedSentence {
                    return sentence_cap.admit(index, entry);
                }
                true
            })
            .map(|(index, _)| index);
        let mut selected: Vec<usize> = if channel == RerankChannel::Variant {
            variant_slots(eligible, limit, |&index| {
                ranked[index].candidate.is_correction()
            })
        } else {
            eligible.take(limit).collect()
        };
        if selected.len() < limit {
            selected.extend(sentence_cap.backfill());
        }
        if channel == RerankChannel::Variant {
            let mixed = ranked.iter().enumerate().filter_map(|(i, entry)| {
                (entry.mixed_spelling
                    && self.rerank_eligibility(entry, max_candidate_chars).is_ok())
                .then_some(i)
            });
            include_mixed_paths(&mut selected, mixed, limit, |&i| {
                ranked[i].candidate.is_correction()
            });
        }
        let &[first, second, ..] = selected.as_slice() else {
            return None;
        };
        if channel == RerankChannel::Variant {
            return Some((selected, RerankScoring::Variant));
        }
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
        Some((selected, RerankScoring::Linear))
    }

    /// Runs the rerank pass selected for this refresh; `None` when cancelled.
    pub(super) fn apply_rerank(
        &self,
        rerank_channel: Option<(RerankerBinding<'a>, RerankChannel)>,
        ranked: &mut [RankedEntry],
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> Option<Vec<String>> {
        #[cfg(feature = "evaluation-diagnostics")]
        self.record_pre_rerank(ranked, rerank_channel);
        if yivacy_types::is_cancelled(cancellation) {
            return None;
        }
        let Some((binding, channel)) = rerank_channel else {
            return Some(Vec::new());
        };
        let protected_sentences: Vec<String> = if channel == RerankChannel::Long {
            ranked
                .iter()
                .take(RERANK_PROTECTED_TOP_RANKS)
                .filter(|entry| self.counts_toward_sentence_quota(entry))
                .map(|entry| entry.candidate.text.clone())
                .collect()
        } else {
            Vec::new()
        };
        if let Some((selected, scoring)) = self.rerank_batch(binding, channel, ranked) {
            if yivacy_types::is_cancelled(cancellation) {
                return None;
            }
            #[cfg(feature = "evaluation-diagnostics")]
            self.record_batch(binding, channel, ranked, &selected, scoring);
            let order = crate::measure_stage!(timings, rerank_ns, {
                self.rerank_order(binding, channel, scoring, ranked, &selected, cancellation)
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
        }
        Some(protected_sentences)
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(rerank);
}

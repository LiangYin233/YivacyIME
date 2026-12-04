//! The optional neural rerank pass over the top-ranked candidates.
//!
//! The reranker only returns an index order; the in-place permutation and the
//! post-rerank trim stay here so display policy never learns about the model
//! and the model never learns about [`super::RankedEntry`].

use super::policy::{is_full_ascii_sentence, sentence_stem_prefix, CandidateRole};
use super::{append_attribute, CandidateRanker, RankedEntry, MAX_RESERVED_FRONT_ASCII_WORDS};
use crate::timings::CandidateStageTimings;
use std::sync::atomic::AtomicBool;
use yivacy_lm::NeuralReranker;
use yivacy_rules::{decoder_defaults, ranking_defaults, RerankerParameters};
use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

/// The reranker handle plus the parameters and left context for this refresh.
#[derive(Clone, Copy)]
pub(crate) struct RerankerBinding<'a> {
    pub(crate) model: &'a NeuralReranker,
    pub(crate) params: RerankerParameters,
    pub(crate) context: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RerankChannel {
    /// Full-length sentences: every qualifying candidate is reranked.
    Long,
    /// Mid/short phrases: reranked only when the engine's top two scores are close.
    Short,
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

/// Reranks `entries` at `indices`, permuting them in place; `false` when cancelled.
fn apply_rerank_order(
    model: &NeuralReranker,
    code: &str,
    left_context: &str,
    entries: &mut [RankedEntry],
    indices: &[usize],
    cancellation: Option<&AtomicBool>,
) -> bool {
    if indices.len() < 2 {
        return true;
    }
    let selected: Vec<&Candidate> = indices.iter().map(|&idx| &entries[idx].candidate).collect();
    let Some(order) = model.rerank_order(code, left_context, &selected, cancellation) else {
        return false;
    };
    if order.iter().enumerate().any(|(pos, &orig)| pos != orig) {
        permute_selected_in_place(entries, indices, &order);
    }
    true
}

impl<'a> CandidateRanker<'a> {
    pub(super) fn rerank_channel(&self) -> Option<(RerankerBinding<'a>, RerankChannel)> {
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

    pub(super) fn trim_reranked_sentences(
        &self,
        ranked: &mut Vec<RankedEntry>,
        sentence_limit: usize,
    ) {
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

    /// Runs the rerank pass selected for this refresh; `false` when cancelled.
    ///
    /// `deferred_stem_dedup` repeats the caller's decision to defer stem dedup
    /// until after the model has seen every tail-character variant.
    pub(super) fn apply_rerank(
        &self,
        rerank_channel: Option<(RerankerBinding<'a>, RerankChannel)>,
        ranked: &mut Vec<RankedEntry>,
        sentence_limit: usize,
        deferred_stem_dedup: bool,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> bool {
        let code = self.analysis.code();
        let Some((binding, channel)) = rerank_channel else {
            return true;
        };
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
            RerankChannel::Short => select_short_channel(ranked, &mut selected),
        }
        if selected.len() >= 2 {
            let context = if binding.params.context_enabled {
                binding.context
            } else {
                ""
            };
            let completed = yivacy_rules::measure_stage!(timings, rerank_ns, {
                apply_rerank_order(
                    binding.model,
                    code,
                    context,
                    ranked,
                    &selected,
                    cancellation,
                )
            });
            if !completed {
                return false;
            }
            for &index in &selected {
                append_attribute(
                    &mut ranked[index].candidate.attributes,
                    CandidateAttribute::Onnx,
                );
            }
        }
        if deferred_stem_dedup {
            self.trim_reranked_sentences(ranked, sentence_limit);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(rerank);
}

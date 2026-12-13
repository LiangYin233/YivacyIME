//! The optional neural rerank pass over the top-ranked candidates.
//!
//! The reranker only returns an index order; the in-place permutation and the
//! post-rerank trim stay here so display policy never learns about the model
//! and the model never learns about [`super::RankedEntry`].

use super::policy::{is_full_ascii_sentence, sentence_stem_prefix, CandidateRole};
use super::{append_attribute, CandidateRanker, RankedEntry, MAX_RESERVED_FRONT_ASCII_WORDS};
use crate::analysis::CandidateMatchKind;
use crate::timings::CandidateStageTimings;
use std::sync::atomic::AtomicBool;
use yivacy_lm::NeuralReranker;
use yivacy_rules::{decoder_defaults, ranking_defaults, FuzzyPinyinConfig, RerankerParameters};
use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

const MAX_RERANK_WORD_CHARS: usize = 4;
const MAX_RERANK_CHARACTERS: usize = 8;
const MAX_RERANK_WORDS: usize = 5;
const RERANKER_MAX_SEQUENCE_LENGTH: usize = 128;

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
    /// Full-spelling characters and words, or ambiguous mid-length compositions.
    Contextual,
}

#[derive(Clone, Copy)]
enum RerankScoring {
    Linear,
    NextCharacter,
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
    binding: RerankerBinding<'_>,
    scoring: RerankScoring,
    code: &str,
    fuzzy: FuzzyPinyinConfig,
    entries: &mut [RankedEntry],
    indices: &[usize],
    cancellation: Option<&AtomicBool>,
) -> bool {
    let selected: Vec<&Candidate> = indices.iter().map(|&idx| &entries[idx].candidate).collect();
    let context = if binding.params.context_enabled {
        binding.context
    } else {
        ""
    };
    let order = match scoring {
        RerankScoring::Linear => {
            binding
                .model
                .rerank_order(code, context, &selected, fuzzy, cancellation)
        }
        RerankScoring::NextCharacter => {
            binding
                .model
                .rerank_characters(context, &selected, cancellation)
        }
    };
    let Some(order) = order else {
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
        } else if params.context_enabled && !binding.context.is_empty() {
            RerankChannel::Contextual
        } else {
            return None;
        };
        Some((binding, channel))
    }

    fn is_rerank_eligible(&self, entry: &RankedEntry, max_candidate_chars: usize) -> bool {
        usize::from(entry.candidate.consumed_code_len) == self.input_code_len
            && entry.candidate.source == CandidateSource::Dictionary
            && !entry.candidate.is_correction()
            && !entry.candidate.is_abbreviation()
            && !entry.is_prefix_completion
            && !entry.uses_penalized_embedded_literal
            && !entry.candidate.has_attribute(CandidateAttribute::User)
            && entry.candidate.text.chars().count() <= max_candidate_chars
    }

    fn max_rerank_candidate_chars(binding: RerankerBinding<'_>) -> usize {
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
        let first = ranked.first()?;
        let char_count = first.candidate.text.chars().count();
        let (role, limit, scoring) = match char_count {
            1 => (
                CandidateRole::SingleChar,
                MAX_RERANK_CHARACTERS,
                RerankScoring::NextCharacter,
            ),
            2..=MAX_RERANK_WORD_CHARS => (
                CandidateRole::ExactWord,
                MAX_RERANK_WORDS,
                RerankScoring::Linear,
            ),
            _ => return None,
        };
        let max_candidate_chars = Self::max_rerank_candidate_chars(binding);
        let matches = |entry: &RankedEntry| {
            self.is_rerank_eligible(entry, max_candidate_chars)
                && entry.match_kind == CandidateMatchKind::FullSpelling
                && entry.candidate.text.chars().count() == char_count
                && self.classify_candidate(entry) == role
                && binding.model.supports_lexical_text(&entry.candidate.text)
        };
        if !matches(first) {
            return None;
        }
        let indices: Vec<_> = ranked
            .iter()
            .enumerate()
            .filter(|(_, entry)| matches(entry))
            .map(|(index, _)| index)
            .take(limit.min(usize::from(binding.params.max_candidates)))
            .collect();
        (indices.len() >= 2).then_some((indices, scoring))
    }

    fn rerank_batch(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        ranked: &[RankedEntry],
    ) -> Option<(Vec<usize>, RerankScoring)> {
        let (min_chars, limit) = match channel {
            RerankChannel::Long => (
                usize::from(binding.params.min_chars),
                usize::from(binding.params.max_candidates),
            ),
            RerankChannel::Contextual => {
                let lexical = self.lexical_batch(binding, ranked);
                if lexical.is_some() {
                    return lexical;
                }
                if self.flattened_code_len < decoder_defaults::SHORT_RERANK_MIN_CODE_LEN {
                    return None;
                }
                (
                    decoder_defaults::SHORT_RERANK_MIN_CHARS,
                    decoder_defaults::SHORT_RERANK_MAX_CANDIDATES,
                )
            }
        };
        let max_candidate_chars = Self::max_rerank_candidate_chars(binding);
        let selected: Vec<_> = ranked
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                self.is_rerank_eligible(entry, max_candidate_chars)
                    && entry.candidate.text.chars().count() >= min_chars
            })
            .map(|(index, _)| index)
            .take(limit)
            .collect();
        let &[first, second, ..] = selected.as_slice() else {
            return None;
        };
        if channel == RerankChannel::Contextual {
            let gap = ranked[first]
                .candidate
                .score_q16
                .saturating_sub(ranked[second].candidate.score_q16);
            if gap > ranking_defaults::SHORT_RERANK_MARGIN_Q16 {
                return None;
            }
        }
        Some((selected, RerankScoring::Linear))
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
    pub(super) fn apply_rerank(
        &self,
        rerank_channel: Option<(RerankerBinding<'a>, RerankChannel)>,
        ranked: &mut Vec<RankedEntry>,
        sentence_limit: usize,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut CandidateStageTimings,
    ) -> bool {
        let code = self.analysis.code();
        let Some((binding, channel)) = rerank_channel else {
            return true;
        };
        let fuzzy = self.analysis.spelling_rules().fuzzy();
        if let Some((selected, scoring)) = self.rerank_batch(binding, channel, ranked) {
            let completed = yivacy_rules::measure_stage!(timings, rerank_ns, {
                apply_rerank_order(
                    binding,
                    scoring,
                    code,
                    fuzzy,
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
        if channel == RerankChannel::Long {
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

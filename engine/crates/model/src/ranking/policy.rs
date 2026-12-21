//! Display roles, candidate classification, and section layout.
//!
//! Everything here decides *what* role a candidate plays and *where* it appears;
//! it never scores or reranks candidates. [`CandidateRole`] is the single
//! classification used by the quota, layout, and post-rerank trim stages.

use super::merge::gather_entries;
use super::CandidateRanker;
use crate::entry::RankedEntry;
use yivacy_rules::decoder_defaults;
use yivacy_types::{Candidate, CandidateSource, ContextScoreSnapshot, LearningToken};

const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CandidateRole {
    SingleChar,
    Correction,
    ComposedSentence,
    PartialWord,
    PrefixCompletion,
    ExactWord,
}

fn contains_ascii_letter(text: &str) -> bool {
    text.bytes().any(|byte| byte.is_ascii_alphabetic())
}

fn is_full_ascii_dictionary_candidate(candidate: &Candidate, input_code_len: usize) -> bool {
    candidate.source == CandidateSource::Dictionary
        && usize::from(candidate.consumed_code_len) == input_code_len
        && !candidate.is_abbreviation()
        && !candidate.is_correction()
        && contains_ascii_letter(&candidate.text)
}

pub(super) fn is_exact_ascii_word(
    candidate: &Candidate,
    role: CandidateRole,
    input_code_len: usize,
) -> bool {
    role == CandidateRole::ExactWord
        && is_full_ascii_dictionary_candidate(candidate, input_code_len)
}

pub(super) fn is_full_ascii_sentence(
    candidate: &Candidate,
    role: CandidateRole,
    input_code_len: usize,
) -> bool {
    role == CandidateRole::ComposedSentence
        && is_full_ascii_dictionary_candidate(candidate, input_code_len)
}

pub(super) fn promote_exact_ascii_words_by<T>(
    arranged: &mut Vec<(T, CandidateRole)>,
    front_limit: usize,
    max_reserved: usize,
    is_promoted: impl Fn(&T, CandidateRole) -> bool,
) {
    let front_end = front_limit.min(arranged.len());
    let max_reserved = max_reserved.min(front_end.saturating_sub(1));
    if max_reserved == 0 {
        return;
    }
    let already_in_front = arranged[..front_end]
        .iter()
        .filter(|(item, role)| is_promoted(item, *role))
        .count();
    let needed = max_reserved.saturating_sub(already_in_front);
    if needed == 0 {
        return;
    }
    let promote_indices: Vec<usize> = arranged
        .iter()
        .enumerate()
        .skip(front_end)
        .filter_map(|(index, (item, role))| is_promoted(item, *role).then_some(index))
        .take(needed)
        .collect();
    if promote_indices.is_empty() {
        return;
    }
    let mut displaced_indices: Vec<usize> = (0..front_end)
        .rev()
        .filter(|&index| !is_promoted(&arranged[index].0, arranged[index].1))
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

fn has_entry_learning_preference(model: &dyn ContextScoreSnapshot, code: &str, text: &str) -> bool {
    model.phrase_bonus_q16(code, text) > 0 || model.is_permanent_phrase(code, text)
}

pub(super) fn candidate_has_learning_preference(
    candidate: &Candidate,
    token_path: Option<&[LearningToken]>,
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> bool {
    let Some(model) = user_context else {
        return false;
    };
    let tokens = token_path.unwrap_or_default();
    yivacy_types::with_candidate_code(&candidate.code, tokens, |code| {
        has_entry_learning_preference(model, code, &candidate.text)
    }) || tokens.iter().any(|token| {
        yivacy_types::with_candidate_code(&token.code, std::slice::from_ref(token), |code| {
            has_entry_learning_preference(model, code, &token.text)
        })
    })
}

impl<'a> CandidateRanker<'a> {
    fn is_composed_sentence(&self, entry: &RankedEntry) -> bool {
        usize::from(entry.candidate.consumed_code_len) == self.input_code_len
            && !self.direct_texts.contains(entry.candidate.text.as_str())
            && entry.token_path.len() > 1
    }

    pub(super) fn counts_toward_sentence_quota(&self, entry: &RankedEntry) -> bool {
        !yivacy_types::is_single_candidate_char(&entry.candidate.text)
            && self.is_composed_sentence(entry)
    }

    pub(super) fn classify_candidate(&self, entry: &RankedEntry) -> CandidateRole {
        if yivacy_types::is_single_candidate_char(&entry.candidate.text) {
            return CandidateRole::SingleChar;
        }
        self.classify_structural_role(entry)
    }

    /// Never yields [`CandidateRole::SingleChar`].
    fn classify_structural_role(&self, entry: &RankedEntry) -> CandidateRole {
        let candidate = &entry.candidate;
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

    fn is_complete_exact_non_abbr(&self, entry: &RankedEntry, role: CandidateRole) -> bool {
        matches!(
            role,
            CandidateRole::ExactWord | CandidateRole::ComposedSentence
        ) && !entry.candidate.is_abbreviation()
            && !entry.uses_penalized_embedded_literal
    }

    fn display_tier_gates_indexed(
        &self,
        candidates: &[RankedEntry],
        tagged: &[(u32, CandidateRole)],
    ) -> (bool, bool) {
        let has_separator = self.analysis.code().contains('\'');
        let mut has_complete_exact = false;
        let mut demote_corrections = self.analysis.full_spelling_coverage;
        for &(idx, role) in tagged {
            let entry = &candidates[idx as usize];
            if !self.is_complete_exact_non_abbr(entry, role) {
                continue;
            }
            has_complete_exact = true;
            if role == CandidateRole::ExactWord
                || has_separator
                || !contains_ascii_letter(&entry.candidate.text)
            {
                demote_corrections = true;
                break;
            }
        }
        (has_complete_exact, demote_corrections)
    }

    fn display_tier(
        &self,
        entry: &RankedEntry,
        role: CandidateRole,
        has_complete_exact_non_abbr: bool,
        demote_corrections: bool,
    ) -> u8 {
        let role = if role == CandidateRole::SingleChar {
            self.classify_structural_role(entry)
        } else {
            role
        };
        match role {
            CandidateRole::ExactWord | CandidateRole::ComposedSentence => {
                if !has_complete_exact_non_abbr {
                    return 0;
                }
                let literal = role == CandidateRole::ComposedSentence
                    && entry.uses_penalized_embedded_literal;
                let abbreviation = self.analysis.full_spelling_coverage
                    && entry.candidate.is_abbreviation()
                    && !candidate_has_learning_preference(
                        &entry.candidate,
                        entry.token_path_opt(),
                        self.scoring.user_context,
                    );
                u8::from(literal || abbreviation)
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
                if self.analysis.weak_full_spelling
                    && self.reranker.is_some_and(|binding| binding.params.enabled)
                {
                    1
                } else if demote_corrections {
                    4
                } else {
                    0
                }
            }
            CandidateRole::PartialWord => 5,
            CandidateRole::SingleChar => unreachable!("structural role never yields SingleChar"),
        }
    }

    /// Lays out the final candidate order over compact `(index, role)` pairs
    /// and gathers the surviving [`RankedEntry`] structs once at the end.
    pub(super) fn arrange_candidate_sections_indexed(
        &self,
        candidates: Vec<RankedEntry>,
        mut tagged: Vec<(u32, CandidateRole)>,
    ) -> Vec<RankedEntry> {
        let len = tagged.len();
        let mut arranged: Vec<(u32, CandidateRole)> = if self.single_canonical_syllable {
            #[cfg(feature = "evaluation-diagnostics")]
            yivacy_lm::diagnostics::update(|trace| {
                trace["arrange_rule"] = "single_canonical_syllable".into();
                trace["display_tier"] = yivacy_lm::diagnostics::Value::Null;
            });
            tagged.sort_by_key(|&(idx, role)| {
                let candidate = &candidates[idx as usize].candidate;
                if self.is_exact_single_syllable_match(candidate, role) {
                    0u8
                } else if !candidate.is_correction() && candidate.is_abbreviation() {
                    1
                } else if role == CandidateRole::PrefixCompletion {
                    3
                } else if role == CandidateRole::Correction {
                    4
                } else {
                    2
                }
            });
            let exact_len = tagged
                .iter()
                .take_while(|&&(idx, role)| {
                    self.is_exact_single_syllable_match(&candidates[idx as usize].candidate, role)
                })
                .count();
            if exact_len > SINGLE_SYLLABLE_LEADING_EXACT {
                let abbr_len = tagged[exact_len..]
                    .iter()
                    .take_while(|&&(idx, _)| {
                        let candidate = &candidates[idx as usize].candidate;
                        !candidate.is_correction() && candidate.is_abbreviation()
                    })
                    .count();
                let mut out = Vec::with_capacity(len);
                out.extend_from_slice(&tagged[..SINGLE_SYLLABLE_LEADING_EXACT]);
                let mut promoted_abbrs = 0usize;
                let mut rest_abbrs = Vec::with_capacity(abbr_len);
                for &item in &tagged[exact_len..exact_len + abbr_len] {
                    let is_abbr_word = !yivacy_types::is_single_candidate_char(
                        &candidates[item.0 as usize].candidate.text,
                    );
                    if is_abbr_word && promoted_abbrs < SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS {
                        promoted_abbrs += 1;
                        out.push(item);
                    } else {
                        rest_abbrs.push(item);
                    }
                }
                out.extend_from_slice(&tagged[SINGLE_SYLLABLE_LEADING_EXACT..exact_len]);
                out.extend(rest_abbrs);
                out.extend_from_slice(&tagged[exact_len + abbr_len..]);
                out
            } else {
                tagged
            }
        } else if self.single_syllable_query {
            #[cfg(feature = "evaluation-diagnostics")]
            yivacy_lm::diagnostics::update(|trace| {
                trace["arrange_rule"] = "single_initial".into();
                trace["display_tier"] = yivacy_lm::diagnostics::Value::Null;
            });
            tagged
        } else {
            let (has_complete_exact_non_abbr, demote_corrections) =
                self.display_tier_gates_indexed(&candidates, &tagged);
            #[cfg(feature = "evaluation-diagnostics")]
            yivacy_lm::diagnostics::update(|trace| {
                trace["arrange_rule"] = "display_tier".into();
                trace["display_tier"] = yivacy_lm::diagnostics::Value::Null;
                for &(idx, role) in &tagged {
                    let entry = &candidates[idx as usize];
                    if super::diagnostics::matches(trace, entry) {
                        trace["display_tier"] = self
                            .display_tier(
                                entry,
                                role,
                                has_complete_exact_non_abbr,
                                demote_corrections,
                            )
                            .into();
                        break;
                    }
                }
            });
            tagged.sort_by_key(|&(idx, role)| {
                self.display_tier(
                    &candidates[idx as usize],
                    role,
                    has_complete_exact_non_abbr,
                    demote_corrections,
                )
            });
            tagged
        };
        if self.input_code_len >= 2 {
            let max_reserved = if self.single_canonical_syllable {
                1
            } else {
                MAX_RESERVED_FRONT_ASCII_WORDS
            };
            let input_code_len = self.input_code_len;
            promote_exact_ascii_words_by(
                &mut arranged,
                decoder_defaults::WORDS_BEFORE_SINGLE_CHARS,
                max_reserved,
                |&idx, role| {
                    is_exact_ascii_word(&candidates[idx as usize].candidate, role, input_code_len)
                },
            );
        }
        gather_entries(candidates, arranged.into_iter().map(|(idx, _)| idx))
    }

    fn is_exact_single_syllable_match(&self, candidate: &Candidate, role: CandidateRole) -> bool {
        usize::from(candidate.consumed_code_len) == self.input_code_len
            && !candidate.is_abbreviation()
            && !candidate.is_correction()
            && matches!(role, CandidateRole::SingleChar | CandidateRole::ExactWord)
            && !contains_ascii_letter(&candidate.text)
            && (candidate.code == self.analysis.code() || candidate.code == self.canonical_code)
    }
}

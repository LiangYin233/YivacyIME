//! Blocked-candidate pruning, final projection, and learning-path resolution.

use super::{CandidateRanker, CandidateRole, append_attribute};
use crate::defaults::ranking_defaults;
use crate::entry::{CandidateMatchKind, RankedEntry};
use rustc_hash::FxHashMap;
use std::sync::atomic::AtomicBool;
use yivacy_rules::CandidateOverrideKind;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateMetadata, CandidateSource, LearningToken,
    MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16, is_cancelled, lookup_candidate_override,
};

impl<'a> CandidateRanker<'a> {
    /// Filters blocked entries and marks pinned ones before span deduplication and quotas.
    pub(super) fn retain_unblocked_indexed(
        &self,
        entries: &mut [RankedEntry],
        heads: &mut Vec<u32>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        if self.scoring.user_context.is_none() {
            return Some(());
        }
        let mut keep = Vec::with_capacity(heads.len());
        for &head in heads.iter() {
            let entry = &mut entries[head as usize];
            if entry.candidate.is_correction() {
                if is_cancelled(cancellation) {
                    return None;
                }
            } else {
                self.ensure_token_path(entry, None, cancellation)?;
            }
            match self.override_kind(entry) {
                Some(CandidateOverrideKind::Blocked) => {
                    #[cfg(feature = "evaluation-diagnostics")]
                    super::diagnostics::drop_entry(entry, "blocked_override");
                    continue;
                }
                Some(CandidateOverrideKind::Pinned) => {
                    append_attribute(&mut entry.candidate.attributes, CandidateAttribute::Pinned);
                }
                None => {}
            }
            keep.push(head);
        }
        *heads = keep;
        Some(())
    }

    fn override_kind(&self, entry: &RankedEntry) -> Option<CandidateOverrideKind> {
        let token_path = if entry.candidate.is_correction() {
            &[][..]
        } else {
            entry.token_path.as_slice()
        };
        self.scoring.user_context.and_then(|snapshot| {
            lookup_candidate_override(
                snapshot,
                &entry.candidate.code,
                &entry.candidate.text,
                token_path,
            )
            .map(|(_, stored)| stored.kind)
        })
    }

    pub(super) fn insert_composed_prefix_partial(&self, ranked: &mut Vec<RankedEntry>) {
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

        let mut entry = RankedEntry {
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
            preserve_lookup_code: false,
        };
        match self.override_kind(&entry) {
            Some(CandidateOverrideKind::Blocked) => return,
            Some(CandidateOverrideKind::Pinned) => {
                append_attribute(&mut entry.candidate.attributes, CandidateAttribute::Pinned);
            }
            None => {}
        }
        let insert_idx = ranked
            .iter()
            .position(|entry| self.classify_candidate(entry) == CandidateRole::PartialWord)
            .unwrap_or(ranked.len());
        ranked.insert(insert_idx, entry);
    }

    pub(super) fn resolve_final_candidates(
        &self,
        ranked: Vec<RankedEntry>,
        projection: Option<&dyn Fn(&str) -> String>,
        prior_utf16_len: usize,
        code: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<(Candidate, CandidateMetadata)>> {
        let mut final_candidates = Vec::with_capacity(ranked.len());
        let mut remaining_stack = [usize::MAX; 32];
        let mut remaining_overflow = FxHashMap::default();
        let remaining_utf16 = |consumed| {
            code.chars()
                .skip(consumed)
                .map(char::len_utf16)
                .sum::<usize>()
        };
        for mut entry in ranked {
            if is_cancelled(cancellation) {
                return None;
            }
            let canonical_text = match (entry.candidate.source, projection) {
                (CandidateSource::Dictionary, Some(project)) => {
                    let projected = project(&entry.candidate.text);
                    entry.candidate.annotation = entry
                        .candidate
                        .annotation
                        .map(|annotation| project(&annotation));
                    std::mem::replace(&mut entry.candidate.text, projected)
                }
                _ => entry.candidate.text.clone(),
            };
            let consumed = usize::from(entry.candidate.consumed_code_len);
            let display_utf16 = prior_utf16_len + entry.candidate.text.encode_utf16().count();
            let within_limit = if consumed == self.input_code_len {
                display_utf16 <= MAX_COMMIT_UTF16
            } else {
                let remaining = if let Some(slot) = remaining_stack.get_mut(consumed) {
                    if *slot == usize::MAX {
                        *slot = remaining_utf16(consumed);
                    }
                    *slot
                } else {
                    *remaining_overflow
                        .entry(consumed)
                        .or_insert_with(|| remaining_utf16(consumed))
                };
                display_utf16 + remaining <= MAX_PREEDIT_UTF16
            };
            if !within_limit {
                continue;
            }
            #[cfg(feature = "evaluation-diagnostics")]
            self.record_structure(&entry);
            self.ensure_token_path(&mut entry, Some(&canonical_text), cancellation)?;
            let token_path = std::mem::take(&mut entry.token_path);
            final_candidates.push((
                entry.candidate,
                CandidateMetadata {
                    canonical_text,
                    token_path,
                },
            ));
        }
        // Projection and composed prefixes can introduce new collisions after quotas.
        let mut keep = display_span_winners(
            final_candidates.iter().map(|(candidate, _)| candidate),
            self.analysis,
            self.dictionary,
        );
        final_candidates.retain(|_| keep.next().expect("one decision per candidate"));
        Some(final_candidates)
    }

    pub(super) fn ensure_token_path(
        &self,
        entry: &mut RankedEntry,
        canonical_text: Option<&str>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        if is_cancelled(cancellation) {
            return None;
        }
        if entry.candidate.is_correction() || entry.candidate.source != CandidateSource::Dictionary
        {
            entry.token_path.clear();
            return Some(());
        }
        if !entry.token_path.is_empty() {
            return Some(());
        }
        let (lookup_code, reading) = self.fallback_reading(entry);
        entry.token_path.push(LearningToken {
            code: lookup_code.to_owned(),
            text: canonical_text.unwrap_or(&entry.candidate.text).to_owned(),
            reading,
        });
        Some(())
    }

    pub(super) fn fallback_reading<'b>(&self, entry: &'b RankedEntry) -> (&'b str, Vec<String>) {
        let lookup_code = entry
            .lookup_code
            .as_deref()
            .unwrap_or(entry.candidate.code.as_str());
        let reading = match entry.key_id {
            Some(key_id) if self.dictionary.key_is_authoritative(key_id) => self
                .dictionary
                .key_syllables(key_id)
                .map(str::to_owned)
                .collect(),
            Some(_) => vec![lookup_code.to_owned()],
            None => Vec::new(),
        };
        (lookup_code, reading)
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

/// Prefer an intact dictionary word over splitting its remaining syllables
/// across several entries, e.g. huodong over o + dong in wshuodong.
fn suffix_word_counts(
    analysis: &super::SegmentationAnalysis,
    dictionary: &super::MemoryDictionary,
) -> Vec<usize> {
    let len = analysis.pinyin_graph.input_len();
    let ends = crate::analysis::pure_pinyin_full_spelling_ends(dictionary, len, &analysis.edges);
    let mut counts = vec![usize::MAX; len + 1];
    counts[len] = 0;
    for start in (0..len).rev() {
        for &end in &ends[start] {
            counts[start] = counts[start].min(counts[end].saturating_add(1));
        }
    }
    counts
}

/// Choose one selection per text without changing the order of surviving rows.
pub(super) fn display_span_winners<'a>(
    candidates: impl ExactSizeIterator<Item = &'a Candidate>,
    analysis: &super::SegmentationAnalysis,
    dictionary: &super::MemoryDictionary,
) -> std::vec::IntoIter<bool> {
    let len = analysis.pinyin_graph.input_len();
    let mut suffixes = None;
    let mut partial_priority = |candidate: &Candidate| {
        let span = usize::from(candidate.consumed_code_len);
        let pinned = candidate.has_attribute(CandidateAttribute::Pinned);
        let words = suffixes.get_or_insert_with(|| suffix_word_counts(analysis, dictionary))[span];
        (pinned, std::cmp::Reverse(words), candidate.score_q16, span)
    };
    // Pick the split independently so a valid tail cannot unconditionally
    // displace a higher-scoring correction of the whole input (nihaoo).
    #[derive(Default)]
    struct Choices<'a> {
        full: Option<(usize, &'a Candidate)>,
        partial: Option<(usize, &'a Candidate)>,
    }
    let mut keep = vec![false; candidates.len()];
    let mut winners: FxHashMap<&str, Choices<'_>> =
        FxHashMap::with_capacity_and_hasher(candidates.len(), Default::default());
    for (index, candidate) in candidates.enumerate() {
        let choices = winners.entry(&candidate.text).or_default();
        if usize::from(candidate.consumed_code_len) == len {
            if choices.full.is_none_or(|(_, old)| {
                (old.is_correction() && !candidate.is_correction())
                    || (old.is_correction() == candidate.is_correction()
                        && candidate.has_attribute(CandidateAttribute::Pinned)
                        && !old.has_attribute(CandidateAttribute::Pinned))
            }) {
                choices.full = Some((index, candidate));
            }
        } else if choices.partial.is_none_or(|(_, old)| {
            let new_pinned = candidate.has_attribute(CandidateAttribute::Pinned);
            let old_pinned = old.has_attribute(CandidateAttribute::Pinned);
            if new_pinned != old_pinned {
                new_pinned
            } else {
                candidate.consumed_code_len != old.consumed_code_len
                    && partial_priority(candidate) > partial_priority(old)
            }
        }) {
            choices.partial = Some((index, candidate));
        }
    }
    for choices in winners.into_values() {
        let index = match (choices.full, choices.partial) {
            (Some((_, full)), Some((i, partial)))
                if full.is_correction()
                    && (partial.has_attribute(CandidateAttribute::Pinned)
                        || partial.score_q16 > full.score_q16) =>
            {
                i
            }
            (Some((i, _)), _) | (None, Some((i, _))) => i,
            (None, None) => unreachable!("each text has a candidate"),
        };
        keep[index] = true;
    }
    keep.into_iter()
}

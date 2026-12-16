//! Candidate merging: collapse identical paths and fold corrections in.
//!
//! Merging is pure bookkeeping over already-scored candidates and never applies
//! display policy; the merged list goes back to [`super::CandidateRanker`].

use super::{append_attribute, code_len_without_separators, RankedEntry};
#[cfg(test)]
use crate::analysis::CandidateMatchKind;
use crate::recall::candidate_order;
use std::cmp::Ordering;
use yivacy_dict::MemoryDictionary;
use yivacy_rules::decoder_defaults;
use yivacy_types::{Candidate, CandidateAttribute, CandidateSource, LearningToken};

/// Keeps every single-character candidate and up to `limit` word or phrase candidates.
/// The input must already be in the desired display order.
fn retain_candidate_budget_by<T>(
    items: &mut Vec<T>,
    limit: usize,
    mut as_candidate: impl FnMut(&T) -> &Candidate,
) {
    let mut retained_words = 0usize;
    items.retain(|item| {
        let candidate = as_candidate(item);
        if yivacy_types::is_single_candidate_char(&candidate.text) {
            true
        } else if retained_words < limit {
            retained_words += 1;
            true
        } else {
            false
        }
    });
}

fn merge_candidate_winner(target: &mut Candidate, mut candidate: Candidate) -> bool {
    let replaces = candidate_order(&candidate, target) == Ordering::Less;
    if replaces {
        if candidate.annotation.is_none() {
            candidate.annotation = target.annotation.take();
        }
        *target = candidate;
    } else if target.annotation.is_none() {
        target.annotation = candidate.annotation;
    }
    replaces
}

fn same_candidate_path(left: &Candidate, right: &Candidate) -> bool {
    left.consumed_code_len == right.consumed_code_len && left.text == right.text
}

fn token_path_matches_winner(
    dictionary: Option<&MemoryDictionary>,
    winner: &RankedEntry,
    token_path: &[LearningToken],
) -> bool {
    let Some(dictionary) = dictionary else {
        return false;
    };
    if token_path.iter().any(|token| token.reading.is_empty()) {
        return false;
    }
    let Some(key_id) = winner.key_id else {
        return false;
    };
    if !dictionary.key_is_authoritative(key_id) {
        return false;
    }
    let winner_reading: Vec<&str> = dictionary.key_syllables(key_id).collect();
    let candidate_reading: Vec<&str> = token_path
        .iter()
        .flat_map(|token| token.reading.iter().map(String::as_str))
        .collect();
    winner_reading == candidate_reading
}

fn merge_entry_winner(
    current: &mut RankedEntry,
    incoming: RankedEntry,
    dictionary: Option<&MemoryDictionary>,
) {
    let RankedEntry {
        candidate,
        key_id,
        match_kind,
        lookup_code,
        token_path,
        uses_penalized_embedded_literal,
        has_reservable_embedded_ascii,
        is_prefix_completion,
    } = incoming;
    let same_text = current.candidate.text == candidate.text;
    let prefer_fewer_tokens = !token_path.is_empty()
        && (current.token_path.is_empty() || token_path.len() < current.token_path.len());
    let replaced = merge_candidate_winner(&mut current.candidate, candidate);
    current.is_prefix_completion |= is_prefix_completion;
    if replaced {
        let displaced_token_path = std::mem::take(&mut current.token_path);
        current.key_id = key_id;
        current.match_kind = match_kind;
        current.lookup_code = lookup_code;
        current.token_path = token_path;
        current.uses_penalized_embedded_literal = uses_penalized_embedded_literal;
        current.has_reservable_embedded_ascii = has_reservable_embedded_ascii;
        if current.token_path.is_empty()
            && token_path_matches_winner(dictionary, current, &displaced_token_path)
        {
            current.token_path = displaced_token_path;
        }
    } else if same_text
        && prefer_fewer_tokens
        && token_path_matches_winner(dictionary, current, &token_path)
    {
        // The same text can come from different segmentations; keep the coarser
        // token path so learned context records the longer word, not its pieces.
        current.token_path = token_path;
        current.uses_penalized_embedded_literal = uses_penalized_embedded_literal;
        current.has_reservable_embedded_ascii = has_reservable_embedded_ascii;
    }
}

fn is_committable(
    candidate: &Candidate,
    input_code: &str,
    canonical_code: &str,
    flattened_input_code: &str,
    flattened_canonical_code: &str,
    input_code_len: usize,
) -> bool {
    candidate.code == input_code
        || (usize::from(candidate.consumed_code_len) == input_code_len
            && (candidate.code == flattened_input_code
                || candidate.code == canonical_code
                || candidate.code == flattened_canonical_code))
        || candidate.is_abbreviation()
}

fn initial_gram_score(candidate: &Candidate) -> Option<i32> {
    candidate
        .has_attribute(CandidateAttribute::Gram)
        .then_some(candidate.score_q16)
}

fn push_merged_entry(
    result: &mut Vec<RankedEntry>,
    mut current: RankedEntry,
    can_commit: bool,
    gram_score: Option<i32>,
    input_code: &str,
) {
    if can_commit {
        current.candidate.code = input_code.to_owned();
    }
    if gram_score.is_some_and(|score| score >= current.candidate.score_q16) {
        append_attribute(&mut current.candidate.attributes, CandidateAttribute::Gram);
    }
    result.push(current);
}

fn merge_candidates(
    mut entries: Vec<RankedEntry>,
    input_code: &str,
    canonical_code: &str,
    limit: Option<usize>,
    dictionary: Option<&MemoryDictionary>,
) -> Vec<RankedEntry> {
    if entries.is_empty() {
        return Vec::new();
    }
    let flattened_input_code = yivacy_pinyin::strip_code_separators(input_code);
    let flattened_canonical_code = yivacy_pinyin::strip_code_separators(canonical_code);
    let input_code_len = input_code.chars().count();
    entries.sort_by(|left, right| {
        left.candidate
            .consumed_code_len
            .cmp(&right.candidate.consumed_code_len)
            .then_with(|| left.candidate.text.cmp(&right.candidate.text))
    });

    let mut result = Vec::with_capacity(entries.len());
    let mut iter = entries.into_iter();
    let mut current = iter.next().expect("non-empty candidates");
    let mut can_commit = is_committable(
        &current.candidate,
        input_code,
        canonical_code,
        &flattened_input_code,
        &flattened_canonical_code,
        input_code_len,
    );
    let mut gram_score = initial_gram_score(&current.candidate);

    for entry in iter {
        if same_candidate_path(&entry.candidate, &current.candidate) {
            can_commit |= is_committable(
                &entry.candidate,
                input_code,
                canonical_code,
                &flattened_input_code,
                &flattened_canonical_code,
                input_code_len,
            );
            if let Some(score) = initial_gram_score(&entry.candidate) {
                gram_score = Some(gram_score.map_or(score, |best| best.max(score)));
            }
            merge_entry_winner(&mut current, entry, dictionary);
        } else {
            push_merged_entry(&mut result, current, can_commit, gram_score, input_code);
            current = entry;
            can_commit = is_committable(
                &current.candidate,
                input_code,
                canonical_code,
                &flattened_input_code,
                &flattened_canonical_code,
                input_code_len,
            );
            gram_score = initial_gram_score(&current.candidate);
        }
    }
    push_merged_entry(&mut result, current, can_commit, gram_score, input_code);

    result.sort_by(|left, right| candidate_order(&left.candidate, &right.candidate));
    if let Some(limit) = limit {
        #[cfg(feature = "evaluation-diagnostics")]
        {
            let mut retained_words = 0usize;
            for entry in &result {
                if !yivacy_types::is_single_candidate_char(&entry.candidate.text) {
                    if retained_words < limit {
                        retained_words += 1;
                    } else {
                        super::diagnostics::drop_entry(entry, "merge_correction_budget");
                    }
                }
            }
        }
        retain_candidate_budget_by(&mut result, limit, |entry| &entry.candidate);
    }
    result
}

fn append_correction_candidates(
    mut ranked: Vec<RankedEntry>,
    corrections: Vec<RankedEntry>,
    input_code: &str,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
) -> Vec<RankedEntry> {
    if corrections.is_empty() {
        return ranked;
    }
    let input_code_len = input_code.chars().count();
    let flattened_input_len = code_len_without_separators(input_code);
    let (ordinary_floor, ordinary_best) = if full_spelling_best.is_some() {
        let mut floor: Option<i32> = None;
        let mut best: Option<i32> = None;
        for entry in &ranked {
            let candidate = &entry.candidate;
            if candidate.source == CandidateSource::Fallback
                || candidate.is_correction()
                || usize::from(candidate.consumed_code_len) != input_code_len
            {
                continue;
            }
            if !candidate.is_abbreviation()
                && code_len_without_separators(&candidate.code) != flattened_input_len
            {
                continue;
            }
            let score = candidate.score_q16;
            floor = Some(floor.map_or(score, |current| current.min(score)));
            best = Some(best.map_or(score, |current| current.max(score)));
        }
        (floor, best)
    } else {
        (None, None)
    };
    let mut corrected = Vec::new();
    for mut entry in corrections {
        if let Some(best_full) = full_spelling_best {
            let best_ordinary = ordinary_best.unwrap_or(best_full);
            let correction_can_compete = entry
                .candidate
                .score_q16
                .saturating_add(correction_edit_penalty_q16)
                > best_ordinary;
            if !correction_can_compete
                || ordinary_floor.is_some_and(|floor| entry.candidate.score_q16 <= floor)
            {
                #[cfg(feature = "evaluation-diagnostics")]
                super::diagnostics::drop_entry(&entry, "merge_correction_filter");
                continue;
            }
            entry.candidate.score_q16 = entry.candidate.score_q16.min(best_full.saturating_sub(1));
        }
        if ranked
            .iter()
            .any(|existing| same_candidate_path(&existing.candidate, &entry.candidate))
        {
            continue;
        }
        corrected.push(entry);
    }
    if !corrected.is_empty() {
        ranked.extend(corrected);
        ranked.sort_by(|left, right| candidate_order(&left.candidate, &right.candidate));
    }
    ranked
}

pub(super) fn merge_regular_and_corrections(
    entries: Vec<RankedEntry>,
    input_code: &str,
    canonical_code: &str,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
    rerank_variants: bool,
    dictionary: Option<&MemoryDictionary>,
) -> Vec<RankedEntry> {
    let (corrections, regular): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|entry| entry.candidate.is_correction());
    let regular = merge_candidates(regular, input_code, canonical_code, None, dictionary);
    let corrections = merge_candidates(
        corrections,
        input_code,
        canonical_code,
        Some(decoder_defaults::MAX_CORRECTION_CANDIDATES),
        dictionary,
    );
    append_correction_candidates(
        regular,
        corrections,
        input_code,
        correction_edit_penalty_q16,
        full_spelling_best.filter(|_| !rerank_variants),
    )
}

/// Merges each recall source with the same score cutoffs and word budgets.
#[cfg(test)]
pub(super) fn rank_final_candidates(
    candidates: Vec<Candidate>,
    input_code: &str,
) -> Vec<Candidate> {
    let input_code_len = input_code.chars().count();
    let flattened_input_len = code_len_without_separators(input_code);
    let full_spelling_best = candidates
        .iter()
        .filter(|candidate| {
            candidate.source != CandidateSource::Fallback
                && !candidate.is_correction()
                && !candidate.is_abbreviation()
                && usize::from(candidate.consumed_code_len) == input_code_len
                && code_len_without_separators(&candidate.code) == flattened_input_len
        })
        .map(|candidate| candidate.score_q16)
        .max();
    let penalty_q16 = if full_spelling_best.is_some() {
        yivacy_rules::ranking_defaults::FULL_SPELLING_CORRECTION_EDIT_PENALTY_Q16
    } else {
        yivacy_rules::ranking_defaults::CORRECTION_EDIT_PENALTY_Q16
    };
    let entries = candidates
        .into_iter()
        .map(|candidate| RankedEntry::recalled(candidate, None, CandidateMatchKind::FullSpelling))
        .collect();
    merge_regular_and_corrections(
        entries,
        input_code,
        input_code,
        penalty_q16,
        full_spelling_best,
        false,
        None,
    )
    .into_iter()
    .map(|entry| entry.candidate)
    .collect()
}

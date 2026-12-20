//! Candidate merging: collapse identical paths and fold corrections in.
//!
//! Merging is pure bookkeeping over already-scored candidates and never applies
//! display policy; the merged list goes back to [`super::CandidateRanker`].

use super::{append_attribute, code_len_without_separators};
#[cfg(test)]
use crate::entry::CandidateMatchKind;
use crate::entry::{candidate_order, RankedEntry};
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use yivacy_dict::MemoryDictionary;
use yivacy_rules::decoder_defaults;
use yivacy_types::{Candidate, CandidateAttribute, CandidateSource, LearningToken};

const NO_NEXT: u32 = u32::MAX;

struct MergeContext<'a> {
    input_code: &'a str,
    canonical_code: &'a str,
    flattened_input_code: Cow<'a, str>,
    flattened_canonical_code: Cow<'a, str>,
    input_code_len: usize,
    flattened_input_len: usize,
}

impl<'a> MergeContext<'a> {
    fn new(input_code: &'a str, canonical_code: &'a str) -> Self {
        let flattened_input_code = flatten_code(input_code);
        let flattened_canonical_code = if canonical_code == input_code {
            match &flattened_input_code {
                Cow::Borrowed(s) => Cow::Borrowed(*s),
                Cow::Owned(s) => Cow::Owned(s.clone()),
            }
        } else {
            flatten_code(canonical_code)
        };
        let input_code_len = input_code.chars().count();
        let flattened_input_len = flattened_input_code.chars().count();
        Self {
            input_code,
            canonical_code,
            flattened_input_code,
            flattened_canonical_code,
            input_code_len,
            flattened_input_len,
        }
    }
}

fn flatten_code(code: &str) -> Cow<'_, str> {
    if code.contains('\'') {
        Cow::Owned(yivacy_pinyin::strip_code_separators(code))
    } else {
        Cow::Borrowed(code)
    }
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
    dictionary.key_syllables(key_id).eq(token_path
        .iter()
        .flat_map(|token| token.reading.iter().map(String::as_str)))
}

fn merge_entry_winner(
    current: &mut RankedEntry,
    incoming: &mut RankedEntry,
    dictionary: Option<&MemoryDictionary>,
) {
    let same_text = current.candidate.text == incoming.candidate.text;
    let prefer_fewer_tokens = !incoming.token_path.is_empty()
        && (current.token_path.is_empty() || incoming.token_path.len() < current.token_path.len());
    let replaces = candidate_order(&incoming.candidate, &current.candidate) == Ordering::Less;
    current.is_prefix_completion |= incoming.is_prefix_completion;
    if replaces {
        if incoming.candidate.annotation.is_none() {
            incoming.candidate.annotation = current.candidate.annotation.take();
        }
        let displaced_token_path = std::mem::take(&mut current.token_path);
        std::mem::swap(&mut current.candidate, &mut incoming.candidate);
        current.key_id = incoming.key_id;
        current.match_kind = incoming.match_kind;
        current.lookup_code = std::mem::take(&mut incoming.lookup_code);
        current.token_path = std::mem::take(&mut incoming.token_path);
        current.uses_penalized_embedded_literal = incoming.uses_penalized_embedded_literal;
        current.has_reservable_embedded_ascii = incoming.has_reservable_embedded_ascii;
        current.preserve_lookup_code = incoming.preserve_lookup_code;
        if current.token_path.is_empty()
            && token_path_matches_winner(dictionary, current, &displaced_token_path)
        {
            current.token_path = displaced_token_path;
        }
    } else {
        if current.candidate.annotation.is_none() {
            current.candidate.annotation = incoming.candidate.annotation.take();
        }
        if same_text
            && prefer_fewer_tokens
            && token_path_matches_winner(dictionary, current, &incoming.token_path)
        {
            // The same text can come from different segmentations; keep the coarser
            // token path so learned context records the longer word, not its pieces.
            current.token_path = std::mem::take(&mut incoming.token_path);
            current.uses_penalized_embedded_literal = incoming.uses_penalized_embedded_literal;
            current.has_reservable_embedded_ascii = incoming.has_reservable_embedded_ascii;
        }
    }
}

fn is_committable(candidate: &Candidate, ctx: &MergeContext<'_>) -> bool {
    candidate.code == ctx.input_code
        || (usize::from(candidate.consumed_code_len) == ctx.input_code_len
            && (candidate.code == ctx.flattened_input_code.as_ref()
                || candidate.code == ctx.canonical_code
                || candidate.code == ctx.flattened_canonical_code.as_ref()))
        || candidate.is_abbreviation()
}

fn initial_gram_score(candidate: &Candidate) -> Option<i32> {
    candidate
        .has_attribute(CandidateAttribute::Gram)
        .then_some(candidate.score_q16)
}

fn finalize_merged_entry(
    current: &mut RankedEntry,
    can_commit: bool,
    gram_score: Option<i32>,
    input_code: &str,
) {
    if can_commit && current.candidate.code != input_code {
        let old_code = std::mem::replace(&mut current.candidate.code, input_code.to_owned());
        if current.preserve_lookup_code && current.lookup_code.is_none() {
            current.lookup_code = Some(old_code);
        }
    }
    if gram_score.is_some_and(|score| score >= current.candidate.score_q16) {
        append_attribute(&mut current.candidate.attributes, CandidateAttribute::Gram);
    }
}

fn sort_merged_indices(entries: &[RankedEntry], indices: &mut [u32]) {
    indices.sort_by(|&left, &right| {
        let left_cand = &entries[left as usize].candidate;
        let right_cand = &entries[right as usize].candidate;
        candidate_order(left_cand, right_cand).then_with(|| {
            left_cand
                .consumed_code_len
                .cmp(&right_cand.consumed_code_len)
        })
    });
}

fn gather_indices(entries: Vec<RankedEntry>, indices: &[u32]) -> Vec<RankedEntry> {
    let mut slots: Vec<Option<RankedEntry>> = entries.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(indices.len());
    for &idx in indices {
        out.push(
            slots[idx as usize]
                .take()
                .expect("each merged index appears once"),
        );
    }
    out
}

struct EntryGroups<'a> {
    map: HashMap<(u16, &'a str), u32>,
    heads: Vec<u32>,
    next: Vec<u32>,
}

fn build_groups(entries: &[RankedEntry]) -> EntryGroups<'_> {
    let mut map: HashMap<(u16, &str), u32> =
        HashMap::with_capacity_and_hasher(entries.len(), Default::default());
    let mut heads = Vec::with_capacity(entries.len());
    let mut next = vec![NO_NEXT; entries.len()];
    for (i, entry) in entries.iter().enumerate() {
        let idx = u32::try_from(i).expect("candidate count fits in u32");
        let key = (
            entry.candidate.consumed_code_len,
            entry.candidate.text.as_str(),
        );
        match map.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(idx);
                heads.push(idx);
            }
            Entry::Occupied(mut slot) => {
                let tail = *slot.get();
                next[tail as usize] = idx;
                slot.insert(idx);
            }
        }
    }
    EntryGroups { map, heads, next }
}

fn merge_groups_from_lists(
    entries: &mut [RankedEntry],
    heads: &[u32],
    next: &[u32],
    ctx: &MergeContext<'_>,
    dictionary: Option<&MemoryDictionary>,
) {
    for &head_u32 in heads {
        let head = head_u32 as usize;
        let mut cursor = next[head];
        if cursor == NO_NEXT {
            let can_commit = is_committable(&entries[head].candidate, ctx);
            let gram_score = initial_gram_score(&entries[head].candidate);
            finalize_merged_entry(&mut entries[head], can_commit, gram_score, ctx.input_code);
            continue;
        }
        let mut can_commit = is_committable(&entries[head].candidate, ctx);
        let mut gram_score = initial_gram_score(&entries[head].candidate);
        while cursor != NO_NEXT {
            let idx = cursor as usize;
            cursor = next[idx];
            can_commit |= is_committable(&entries[idx].candidate, ctx);
            if let Some(score) = initial_gram_score(&entries[idx].candidate) {
                gram_score = Some(gram_score.map_or(score, |best| best.max(score)));
            }
            debug_assert!(head < idx, "group head must precede chained duplicate");
            let (left, right) = entries.split_at_mut(idx);
            merge_entry_winner(&mut left[head], &mut right[0], dictionary);
        }
        finalize_merged_entry(&mut entries[head], can_commit, gram_score, ctx.input_code);
    }
}

fn retain_correction_budget(corrections: &mut Vec<RankedEntry>, limit: usize) {
    let word_count = corrections
        .iter()
        .filter(|entry| !yivacy_types::is_single_candidate_char(&entry.candidate.text))
        .count();
    if word_count <= limit {
        return;
    }
    corrections.sort_by(|left, right| {
        candidate_order(&left.candidate, &right.candidate).then_with(|| {
            left.candidate
                .consumed_code_len
                .cmp(&right.candidate.consumed_code_len)
        })
    });
    let mut remaining_words = limit;
    corrections.retain(|entry| {
        if yivacy_types::is_single_candidate_char(&entry.candidate.text) {
            true
        } else if remaining_words > 0 {
            remaining_words -= 1;
            true
        } else {
            #[cfg(feature = "evaluation-diagnostics")]
            super::diagnostics::drop_entry(entry, "merge_correction_budget");
            false
        }
    });
}

fn ordinary_score_bounds(
    entries: &[RankedEntry],
    heads: &[u32],
    ctx: &MergeContext<'_>,
) -> (Option<i32>, Option<i32>) {
    let mut floor: Option<i32> = None;
    let mut best: Option<i32> = None;
    for &head in heads {
        let candidate = &entries[head as usize].candidate;
        if candidate.source == CandidateSource::Fallback
            || candidate.is_correction()
            || usize::from(candidate.consumed_code_len) != ctx.input_code_len
        {
            continue;
        }
        if !candidate.is_abbreviation()
            && code_len_without_separators(&candidate.code) != ctx.flattened_input_len
        {
            continue;
        }
        let score = candidate.score_q16;
        floor = Some(floor.map_or(score, |current| current.min(score)));
        best = Some(best.map_or(score, |current| current.max(score)));
    }
    (floor, best)
}

/// Merges duplicate paths without moving `RankedEntry` structs, returning the
/// surviving entries buffer together with their sorted winner indices.
pub(super) fn merge_regular_and_corrections_indexed(
    entries: Vec<RankedEntry>,
    input_code: &str,
    canonical_code: &str,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
    rerank_variants: bool,
    dictionary: Option<&MemoryDictionary>,
) -> (Vec<RankedEntry>, Vec<u32>) {
    if entries.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let ctx = MergeContext::new(input_code, canonical_code);
    let correction_count = entries
        .iter()
        .filter(|entry| entry.candidate.is_correction())
        .count();
    if correction_count == 0 {
        let mut regular = entries;
        let EntryGroups {
            map,
            mut heads,
            next,
        } = build_groups(&regular);
        drop(map);
        merge_groups_from_lists(&mut regular, &heads, &next, &ctx, dictionary);
        sort_merged_indices(&regular, &mut heads);
        return (regular, heads);
    }

    let mut regular = Vec::with_capacity(entries.len() - correction_count);
    let mut corrections = Vec::with_capacity(correction_count);
    for entry in entries {
        if entry.candidate.is_correction() {
            corrections.push(entry);
        } else {
            regular.push(entry);
        }
    }

    let EntryGroups {
        map: corr_map,
        heads: corr_heads,
        next: corr_next,
    } = build_groups(&corrections);
    drop(corr_map);
    merge_groups_from_lists(&mut corrections, &corr_heads, &corr_next, &ctx, dictionary);
    let mut corrections = gather_indices(corrections, &corr_heads);
    retain_correction_budget(
        &mut corrections,
        decoder_defaults::MAX_CORRECTION_CANDIDATES,
    );

    let EntryGroups {
        map: regular_map,
        mut heads,
        next,
    } = build_groups(&regular);
    let dup_flags: Vec<bool> = corrections
        .iter()
        .map(|entry| {
            regular_map.contains_key(&(
                entry.candidate.consumed_code_len,
                entry.candidate.text.as_str(),
            ))
        })
        .collect();
    drop(regular_map);

    merge_groups_from_lists(&mut regular, &heads, &next, &ctx, dictionary);

    let effective_full_best = full_spelling_best.filter(|_| !rerank_variants);
    let (ordinary_floor, ordinary_best) = if effective_full_best.is_some() {
        ordinary_score_bounds(&regular, &heads, &ctx)
    } else {
        (None, None)
    };
    for (mut entry, is_dup) in corrections.into_iter().zip(dup_flags) {
        if let Some(best_full) = effective_full_best {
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
        if is_dup {
            continue;
        }
        let idx = u32::try_from(regular.len()).expect("candidate count fits in u32");
        regular.push(entry);
        heads.push(idx);
    }
    sort_merged_indices(&regular, &mut heads);
    (regular, heads)
}

#[cfg(test)]
pub(super) fn merge_regular_and_corrections(
    entries: Vec<RankedEntry>,
    input_code: &str,
    canonical_code: &str,
    correction_edit_penalty_q16: i32,
    full_spelling_best: Option<i32>,
    rerank_variants: bool,
    dictionary: Option<&MemoryDictionary>,
) -> Vec<RankedEntry> {
    let (entries, heads) = merge_regular_and_corrections_indexed(
        entries,
        input_code,
        canonical_code,
        correction_edit_penalty_q16,
        full_spelling_best,
        rerank_variants,
        dictionary,
    );
    gather_indices(entries, &heads)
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

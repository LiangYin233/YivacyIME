use super::empty_candidate;
use crate::entry::{CandidateMatchKind, RankedEntry, candidate_order};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use yivacy_types::Candidate;

pub(super) fn recall_order(left: &Candidate, right: &Candidate) -> Ordering {
    candidate_order(left, right).then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
}

/// Retains all distinct single characters and the best word identities while scanning.
/// `words` is kept sorted ascending by [`recall_order`] (best first, worst at the tail),
/// matching the small recall cap (`limit <= 16`) with zero auxiliary heap/map allocations.
pub(super) struct RecallSelection {
    singles: HashMap<(char, u16), RankedEntry>,
    words: Vec<RankedEntry>,
    limit: usize,
}

impl RecallSelection {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            singles: HashMap::default(),
            words: Vec::with_capacity(limit),
            limit,
        }
    }

    pub(super) fn insert_with_scratch(
        &mut self,
        text: &str,
        single_char: Option<char>,
        key_id: u32,
        match_kind: CandidateMatchKind,
        scratch: &mut Candidate,
    ) {
        if let Some(ch) = single_char {
            let identity = (ch, scratch.consumed_code_len);
            match self.singles.entry(identity) {
                Entry::Occupied(mut entry) => {
                    if recall_order(scratch, &entry.get().candidate).is_lt() {
                        let slot = entry.get_mut();
                        std::mem::swap(&mut slot.candidate, scratch);
                        slot.key_id = Some(key_id);
                        slot.match_kind = match_kind;
                    }
                }
                Entry::Vacant(entry) => {
                    let candidate = std::mem::replace(scratch, empty_candidate());
                    entry.insert(RankedEntry::recalled(candidate, Some(key_id), match_kind));
                }
            }
            return;
        }
        if self.limit == 0 {
            return;
        }
        if self.words.len() == self.limit
            && !recall_order(scratch, &self.words[self.limit - 1].candidate).is_lt()
        {
            return;
        }
        let consumed = scratch.consumed_code_len;
        if let Some(existing_idx) = self.words.iter().position(|entry| {
            entry.candidate.text == text && entry.candidate.consumed_code_len == consumed
        }) {
            if !recall_order(scratch, &self.words[existing_idx].candidate).is_lt() {
                return;
            }
            let mut slot = self.words.remove(existing_idx);
            std::mem::swap(&mut slot.candidate, scratch);
            slot.key_id = Some(key_id);
            slot.match_kind = match_kind;
            let insert_at = self
                .words
                .partition_point(|entry| recall_order(&entry.candidate, &slot.candidate).is_lt());
            self.words.insert(insert_at, slot);
            return;
        }
        let insert_at = self
            .words
            .partition_point(|entry| recall_order(&entry.candidate, scratch).is_lt());
        let candidate = std::mem::replace(scratch, empty_candidate());
        let entry = RankedEntry::recalled(candidate, Some(key_id), match_kind);
        if self.words.len() == self.limit {
            self.words.pop();
        }
        self.words.insert(insert_at, entry);
    }

    #[inline]
    pub(super) fn single_is_strictly_better(
        &self,
        ch: char,
        consumed_code_len: u16,
        score_q16: i32,
    ) -> bool {
        self.singles
            .get(&(ch, consumed_code_len))
            .is_some_and(|existing| existing.candidate.score_q16 > score_q16)
    }

    pub(super) fn word_floor(&self) -> Option<i32> {
        (self.limit > 0 && self.words.len() == self.limit)
            .then(|| self.words[self.limit - 1].candidate.score_q16)
    }

    pub(super) fn finish_unsorted(self) -> Vec<RankedEntry> {
        let mut result = Vec::with_capacity(self.singles.len() + self.words.len());
        result.extend(self.singles.into_values());
        result.extend(self.words);
        result
    }

    pub(super) fn finish(self) -> Vec<RankedEntry> {
        let mut result = self.finish_unsorted();
        result.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
        result
    }
}

use super::empty_candidate;
use crate::entry::{candidate_order, CandidateMatchKind, RankedEntry};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use yivacy_types::Candidate;

pub(super) fn recall_order(left: &Candidate, right: &Candidate) -> Ordering {
    candidate_order(left, right).then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
}

struct WordSlot<'a> {
    entry: RankedEntry,
    text: &'a str,
    heap_pos: usize,
}

/// Retains all distinct single characters and the best word identities while scanning.
/// `heap` is a max-heap ordered by [`recall_order`], so `heap[0]` is always the worst word.
pub(super) struct RecallSelection<'a> {
    singles: HashMap<(char, u16), RankedEntry>,
    words: Vec<WordSlot<'a>>,
    word_map: HashMap<(&'a str, u16), usize>,
    heap: Vec<usize>,
    limit: usize,
}

impl<'a> RecallSelection<'a> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            singles: HashMap::default(),
            words: Vec::with_capacity(limit),
            word_map: HashMap::with_capacity_and_hasher(limit, Default::default()),
            heap: Vec::with_capacity(limit),
            limit,
        }
    }

    fn word_is_worse(&self, a_slot: usize, b_slot: usize) -> bool {
        recall_order(
            &self.words[a_slot].entry.candidate,
            &self.words[b_slot].entry.candidate,
        )
        .is_gt()
    }

    fn swap_heap(&mut self, a: usize, b: usize) {
        self.heap.swap(a, b);
        let slot_a = self.heap[a];
        let slot_b = self.heap[b];
        self.words[slot_a].heap_pos = a;
        self.words[slot_b].heap_pos = b;
    }

    fn sift_up(&mut self, mut pos: usize) {
        while pos > 0 {
            let parent = (pos - 1) / 2;
            if self.word_is_worse(self.heap[pos], self.heap[parent]) {
                self.swap_heap(pos, parent);
                pos = parent;
            } else {
                break;
            }
        }
    }

    fn sift_down(&mut self, mut pos: usize) {
        let len = self.heap.len();
        loop {
            let left = pos * 2 + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let mut worst = left;
            if right < len && self.word_is_worse(self.heap[right], self.heap[left]) {
                worst = right;
            }
            if self.word_is_worse(self.heap[worst], self.heap[pos]) {
                self.swap_heap(pos, worst);
                pos = worst;
            } else {
                break;
            }
        }
    }

    pub(super) fn insert_with_scratch(
        &mut self,
        text: &'a str,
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
            && !recall_order(scratch, &self.words[self.heap[0]].entry.candidate).is_lt()
        {
            return;
        }
        let identity = (text, scratch.consumed_code_len);
        if let Some(&slot_idx) = self.word_map.get(&identity) {
            if !recall_order(scratch, &self.words[slot_idx].entry.candidate).is_lt() {
                return;
            }
            let slot = &mut self.words[slot_idx];
            std::mem::swap(&mut slot.entry.candidate, scratch);
            slot.entry.key_id = Some(key_id);
            slot.entry.match_kind = match_kind;
            let pos = slot.heap_pos;
            self.sift_down(pos);
            return;
        }
        if self.words.len() < self.limit {
            let slot_idx = self.words.len();
            let heap_pos = self.heap.len();
            let candidate = std::mem::replace(scratch, empty_candidate());
            self.words.push(WordSlot {
                entry: RankedEntry::recalled(candidate, Some(key_id), match_kind),
                text,
                heap_pos,
            });
            self.word_map.insert(identity, slot_idx);
            self.heap.push(slot_idx);
            self.sift_up(heap_pos);
        } else {
            let evict_slot = self.heap[0];
            let old_key = (
                self.words[evict_slot].text,
                self.words[evict_slot].entry.candidate.consumed_code_len,
            );
            self.word_map.remove(&old_key);
            let slot = &mut self.words[evict_slot];
            std::mem::swap(&mut slot.entry.candidate, scratch);
            slot.entry.key_id = Some(key_id);
            slot.entry.match_kind = match_kind;
            slot.text = text;
            self.word_map.insert(identity, evict_slot);
            self.sift_down(0);
        }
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
            .then(|| self.words[self.heap[0]].entry.candidate.score_q16)
    }

    pub(super) fn finish_unsorted(self) -> Vec<RankedEntry> {
        let mut result = Vec::with_capacity(self.singles.len() + self.words.len());
        result.extend(self.singles.into_values());
        result.extend(self.words.into_iter().map(|slot| slot.entry));
        result
    }

    pub(super) fn finish(self) -> Vec<RankedEntry> {
        let mut result = self.finish_unsorted();
        result.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
        result
    }
}

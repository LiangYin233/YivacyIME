//! Spelling-code matching over the compiled trie index.

use super::{MAX_RETAINED_MATCHES, MAX_RETAINED_SEEN, with_scratch};
use crate::dictionary::{MemoryDictionary, TrieCursor};
use rustc_hash::FxHashMap as FastHashMap;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::AtomicBool;
use yivacy_pinyin::scoring_penalties;
use yivacy_types::{is_cancelled, retain_top_sorted};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub key_id: u32,
    pub omitted_letters: usize,
    pub match_penalty: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SpellingQueueEntry {
    max_weight: i32,
    match_penalty: i32,
    omitted_letters: usize,
    input_offset: usize,
    cursor: TrieCursor,
}

impl PartialOrd for SpellingQueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SpellingQueueEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.max_weight
            .cmp(&other.max_weight)
            .then_with(|| other.match_penalty.cmp(&self.match_penalty))
            .then_with(|| other.omitted_letters.cmp(&self.omitted_letters))
            .then_with(|| other.input_offset.cmp(&self.input_offset))
            .then_with(|| other.cursor.cmp(&self.cursor))
    }
}

#[derive(Default)]
struct SpellingSearchScratch {
    pending: BinaryHeap<SpellingQueueEntry>,
    best_seen: FastHashMap<(TrieCursor, usize), (i32, usize)>,
    matches: FastHashMap<usize, (i32, usize)>,
}

impl SpellingSearchScratch {
    fn should_retain(&self) -> bool {
        self.best_seen.capacity() <= MAX_RETAINED_SEEN
            && self.matches.capacity() <= MAX_RETAINED_MATCHES
    }
}

thread_local! {
    static SPELLING_SEARCH_SCRATCH: RefCell<SpellingSearchScratch> = RefCell::new(SpellingSearchScratch::default());
}

struct SpellingSearchState<'a> {
    pending: &'a mut BinaryHeap<SpellingQueueEntry>,
    best_seen: &'a mut FastHashMap<(TrieCursor, usize), (i32, usize)>,
    scheduled: usize,
    max_states: usize,
}

impl SpellingSearchState<'_> {
    fn schedule(
        &mut self,
        dictionary: &MemoryDictionary,
        cursor: TrieCursor,
        input_offset: usize,
        match_penalty: i32,
        omitted_letters: usize,
    ) {
        let score = (match_penalty, omitted_letters);
        let key = (cursor, input_offset);
        if self.best_seen.get(&key).is_some_and(|best| *best <= score) {
            return;
        }
        if self.scheduled >= self.max_states {
            return;
        }
        self.best_seen.insert(key, score);
        self.pending.push(SpellingQueueEntry {
            max_weight: dictionary.trie_max_weight(cursor),
            match_penalty,
            omitted_letters,
            input_offset,
            cursor,
        });
        self.scheduled += 1;
    }
}

impl MemoryDictionary {
    pub fn codes_matching_spelling(
        &self,
        spelling: &str,
        rules: &yivacy_pinyin::SpellingRules,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<SpellingCodeMatch>> {
        if spelling.is_empty()
            || max_states == 0
            || limit == 0
            || !self.layout.has_readings()
            || !spelling
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return Some(Vec::new());
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        with_scratch(
            &SPELLING_SEARCH_SCRATCH,
            SpellingSearchScratch::should_retain,
            |scratch| {
                scratch.pending.clear();
                scratch.pending.push(SpellingQueueEntry {
                    max_weight: self.trie_max_weight(root),
                    match_penalty: 0,
                    omitted_letters: 0,
                    input_offset: 0,
                    cursor: root,
                });
                scratch.best_seen.clear();
                scratch.best_seen.insert((root, 0usize), (0i32, 0usize));
                scratch.matches.clear();

                let mut search = SpellingSearchState {
                    pending: &mut scratch.pending,
                    best_seen: &mut scratch.best_seen,
                    scheduled: 1,
                    max_states,
                };
                let matches = &mut scratch.matches;
                let mut visited_states = 0usize;
                let bytes = spelling.as_bytes();
                let mut top_weights: BinaryHeap<Reverse<i32>> = if limit < usize::MAX {
                    BinaryHeap::with_capacity(limit.saturating_add(1))
                } else {
                    BinaryHeap::new()
                };

                while let Some(entry) = search.pending.pop() {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if limit < usize::MAX
                        && top_weights.len() >= limit
                        && top_weights
                            .peek()
                            .is_some_and(|Reverse(floor)| entry.max_weight < *floor)
                    {
                        break;
                    }
                    if search
                        .best_seen
                        .get(&(entry.cursor, entry.input_offset))
                        .is_some_and(|best| *best < (entry.match_penalty, entry.omitted_letters))
                    {
                        continue;
                    }
                    if visited_states >= max_states {
                        break;
                    }
                    visited_states += 1;

                    let mut syllable_offset = entry.input_offset;
                    if syllable_offset > 0 && bytes.get(syllable_offset) == Some(&b'\'') {
                        syllable_offset += 1;
                    }
                    if syllable_offset == bytes.len() {
                        if entry.omitted_letters > 0
                            && let Some(key_id) = self.trie_terminal(entry.cursor)
                        {
                            use std::collections::hash_map::Entry;
                            match matches.entry(key_id) {
                                Entry::Occupied(mut occupied) => {
                                    let best = occupied.get_mut();
                                    *best =
                                        (*best).min((entry.match_penalty, entry.omitted_letters));
                                }
                                Entry::Vacant(vacant) => {
                                    vacant.insert((entry.match_penalty, entry.omitted_letters));
                                    if limit < usize::MAX {
                                        top_weights
                                            .push(Reverse(self.key_max_weight(key_id as u32)));
                                        if top_weights.len() > limit {
                                            top_weights.pop();
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }

                    self.expand_spelling_children(
                        entry,
                        syllable_offset,
                        bytes,
                        rules,
                        cancellation,
                        &mut search,
                    )?;
                }

                let mut ranked: Vec<_> = matches
                    .drain()
                    .map(|(key_id, (match_penalty, omitted_letters))| {
                        (
                            SpellingCodeMatch {
                                key_id: key_id as u32,
                                omitted_letters,
                                match_penalty,
                            },
                            self.key_max_weight(key_id as u32),
                        )
                    })
                    .collect();
                retain_top_sorted(
                    &mut ranked,
                    limit,
                    |(left, left_weight), (right, right_weight)| {
                        right_weight
                            .cmp(left_weight)
                            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
                            .then_with(|| left.omitted_letters.cmp(&right.omitted_letters))
                            .then_with(|| left.key_id.cmp(&right.key_id))
                    },
                );
                Some(ranked.into_iter().map(|(matched, _)| matched).collect())
            },
        )
    }

    fn expand_spelling_children(
        &self,
        entry: SpellingQueueEntry,
        syllable_offset: usize,
        bytes: &[u8],
        rules: &yivacy_pinyin::SpellingRules,
        cancellation: Option<&AtomicBool>,
        search: &mut SpellingSearchState<'_>,
    ) -> Option<()> {
        let tail = &bytes[syllable_offset..];
        let mut children = self.trie_children(entry.cursor, tail[0]);
        while let Some((syllable_id, next_cursor)) = children.next_with(self) {
            if is_cancelled(cancellation) {
                return None;
            }
            let syllable = self.syllable_text(usize::from(syllable_id));
            let syllable_bytes = syllable.as_bytes();
            // Both the full spelling and every abbreviation share the initial.
            if syllable_bytes.first() != Some(&tail[0]) {
                continue;
            }
            if tail.starts_with(syllable_bytes) {
                search.schedule(
                    self,
                    next_cursor,
                    syllable_offset + syllable_bytes.len(),
                    entry.match_penalty,
                    entry.omitted_letters,
                );
            }
            rules.for_each_abbreviation_prefix(syllable, |consumed| {
                if tail.starts_with(&syllable_bytes[..consumed]) {
                    search.schedule(
                        self,
                        next_cursor,
                        syllable_offset + consumed,
                        entry
                            .match_penalty
                            .saturating_add(scoring_penalties::SPELLING_ABBREVIATION_PENALTY_Q16),
                        entry
                            .omitted_letters
                            .saturating_add(syllable_bytes.len().saturating_sub(consumed)),
                    );
                }
            });
        }
        Some(())
    }
}

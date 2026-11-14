//! Spelling and pinyin-graph searches over the compiled indexes.

use crate::dictionary::{MemoryDictionary, TrieCursor};
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_pinyin::PinyinGraph;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub key_id: u32,
    pub omitted_letters: usize,
    pub match_penalty: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinCodeMatch {
    pub start: usize,
    pub end: usize,
    pub key_id: u32,
    pub code: String,
    pub syllables: Vec<String>,
    pub correction_edits: u8,
    pub correction_syllables: u8,
    pub match_penalty: i32,
    pub is_partial: bool,
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PinyinGraphMatchCache {
    input: String,
    dictionary_identity: u64,
    spelling_rules: Option<Arc<yivacy_pinyin::SpellingRules>>,
    graph_correction_edits: u8,
    max_edits: u8,
    max_states_per_start: usize,
    result_limit: usize,
    starts: Vec<CachedPinyinStartMatches>,
}

impl PinyinGraphMatchCache {
    #[cfg(test)]
    pub(crate) fn shares_start_with(&self, other: &Self, start: usize) -> bool {
        self.starts
            .get(start)
            .zip(other.starts.get(start))
            .is_some_and(|(left, right)| Arc::ptr_eq(&left.matches, &right.matches))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CachedPinyinStartMatches {
    matches: Arc<[CompactPinyinMatch]>,
    max_dependency_position: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CompactPinyinMatch {
    end: usize,
    key_id: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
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

#[derive(Clone, Copy, Eq, PartialEq)]
struct GraphQueueEntry {
    max_weight: i32,
    penalty: i32,
    edits: u8,
    corrected_syllables: u8,
    position: usize,
    cursor: TrieCursor,
}

impl PartialOrd for GraphQueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for GraphQueueEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.max_weight
            .cmp(&other.max_weight)
            .then_with(|| other.penalty.cmp(&self.penalty))
            .then_with(|| other.edits.cmp(&self.edits))
            .then_with(|| other.corrected_syllables.cmp(&self.corrected_syllables))
            .then_with(|| other.position.cmp(&self.position))
            .then_with(|| other.cursor.cmp(&self.cursor))
    }
}

#[derive(Clone, Copy)]
enum IndexedGraphSyllable {
    Boundary,
    Unknown,
    Id(u16),
}

#[derive(Clone, Copy)]
struct IndexedGraphEdge {
    end: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
    syllable: IndexedGraphSyllable,
}

type GraphSearchState = (usize, TrieCursor, u8);

#[derive(Default)]
struct PinyinGraphSearchScratch {
    pending: BinaryHeap<GraphQueueEntry>,
    best_seen: HashMap<GraphSearchState, (i32, u8)>,
    scheduled: usize,
    matches: HashMap<(usize, usize, bool), (i32, u8, u8)>,
    graph_edge_offsets: Vec<usize>,
    graph_edges: Vec<IndexedGraphEdge>,
}

impl PinyinGraphSearchScratch {
    fn reset_queue(&mut self, start: usize, root: TrieCursor, max_weight: i32) {
        self.pending.clear();
        self.pending.push(GraphQueueEntry {
            max_weight,
            penalty: 0,
            edits: 0,
            corrected_syllables: 0,
            position: start,
            cursor: root,
        });
        self.best_seen.clear();
        self.best_seen.insert((start, root, 0), (0, 0));
        self.scheduled = 1;
    }

    fn schedule(
        &mut self,
        state: GraphSearchState,
        score: (i32, u8),
        max_weight: i32,
        max_states: usize,
    ) {
        if let Some(best) = self.best_seen.get_mut(&state) {
            if *best <= score {
                return;
            }
            *best = score;
        } else {
            if self.scheduled >= max_states {
                return;
            }
            self.best_seen.insert(state, score);
            self.scheduled += 1;
        }
        self.pending.push(GraphQueueEntry {
            max_weight,
            penalty: score.0,
            edits: score.1,
            corrected_syllables: state.2,
            position: state.0,
            cursor: state.1,
        });
    }

    fn decode_graph_edges(
        &mut self,
        graph: &PinyinGraph,
        dictionary: &MemoryDictionary,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        self.graph_edge_offsets.clear();
        self.graph_edges.clear();
        for position in 0..=graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            self.graph_edge_offsets.push(self.graph_edges.len());
            if position == graph.input_len() {
                break;
            }
            for edge in graph.matching_edges_from(position) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = match edge.syllable.as_deref() {
                    None => IndexedGraphSyllable::Boundary,
                    Some(syllable) => dictionary
                        .syllable_id(syllable)
                        .map_or(IndexedGraphSyllable::Unknown, IndexedGraphSyllable::Id),
                };
                self.graph_edges.push(IndexedGraphEdge {
                    end: edge.end,
                    correction_edits: edge.correction_edits,
                    correction_syllables: edge.correction_syllables,
                    match_penalty: edge.match_penalty,
                    is_partial: edge.is_partial,
                    syllable,
                });
            }
        }
        self.graph_edge_offsets.push(self.graph_edges.len());
        Some(())
    }
}

struct RankedMatchHead<'a> {
    dictionary: &'a MemoryDictionary,
    item: &'a CompactPinyinMatch,
    start_index: usize,
    match_index: usize,
}

impl PartialEq for RankedMatchHead<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for RankedMatchHead<'_> {}

impl PartialOrd for RankedMatchHead<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedMatchHead<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        compact_pinyin_match_order(
            self.dictionary,
            other.item,
            other.start_index,
            self.item,
            self.start_index,
        )
        .then_with(|| other.start_index.cmp(&self.start_index))
        .then_with(|| other.match_index.cmp(&self.match_index))
    }
}

fn retain_graph_match(
    matches: &mut HashMap<(usize, usize, bool), (i32, u8, u8)>,
    end: usize,
    key_id: usize,
    is_partial: bool,
    match_penalty: i32,
    correction_edits: u8,
    correction_syllables: u8,
) {
    matches
        .entry((end, key_id, is_partial))
        .and_modify(|best| {
            *best = (*best).min((match_penalty, correction_edits, correction_syllables))
        })
        .or_insert((match_penalty, correction_edits, correction_syllables));
}

fn compact_pinyin_match_order(
    dictionary: &MemoryDictionary,
    left: &CompactPinyinMatch,
    left_start: usize,
    right: &CompactPinyinMatch,
    right_start: usize,
) -> std::cmp::Ordering {
    dictionary
        .key_max_weight(right.key_id as u32)
        .cmp(&dictionary.key_max_weight(left.key_id as u32))
        .then_with(|| left.match_penalty.cmp(&right.match_penalty))
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.end.cmp(&left.end))
        .then_with(|| left_start.cmp(&right_start))
        .then_with(|| left.key_id.cmp(&right.key_id))
        .then_with(|| left.is_partial.cmp(&right.is_partial))
}

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(Ordering::Acquire))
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
        let mut pending = BinaryHeap::new();
        pending.push(SpellingQueueEntry {
            max_weight: self.trie_max_weight(root),
            match_penalty: 0,
            omitted_letters: 0,
            input_offset: 0,
            cursor: root,
        });
        let mut best_seen = HashMap::from([((root, 0usize), (0i32, 0usize))]);
        let mut matches = HashMap::<usize, (i32, usize)>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;
        let bytes = spelling.as_bytes();

        while let Some(SpellingQueueEntry {
            match_penalty,
            omitted_letters,
            input_offset,
            cursor,
            ..
        }) = pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if best_seen
                .get(&(cursor, input_offset))
                .is_some_and(|best| *best < (match_penalty, omitted_letters))
            {
                continue;
            }
            if visited_states >= max_states {
                break;
            }
            visited_states += 1;

            let mut syllable_offset = input_offset;
            if syllable_offset > 0 && bytes.get(syllable_offset) == Some(&b'\'') {
                syllable_offset += 1;
            }
            if syllable_offset == bytes.len() {
                if omitted_letters > 0 {
                    if let Some(key_id) = self.trie_terminal(cursor) {
                        matches
                            .entry(key_id)
                            .and_modify(|best| {
                                *best = (*best).min((match_penalty, omitted_letters))
                            })
                            .or_insert((match_penalty, omitted_letters));
                    }
                }
                continue;
            }

            let mut children = self.trie_children(cursor);
            while let Some((syllable_id, next_cursor)) = children.next_with(self) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = self.syllable_text(usize::from(syllable_id));
                let syllable_bytes = syllable.as_bytes();
                let mut queue_match = |consumed: usize, is_abbreviation: bool| {
                    let next_offset = syllable_offset + consumed;
                    let next_omitted = omitted_letters
                        .saturating_add(syllable_bytes.len().saturating_sub(consumed));
                    let next_penalty = match_penalty.saturating_add(if is_abbreviation {
                        rules.spelling_abbreviation_penalty_q16()
                    } else {
                        0
                    });
                    let next_score = (next_penalty, next_omitted);
                    let state_key = (next_cursor, next_offset);
                    if best_seen
                        .get(&state_key)
                        .is_some_and(|best| *best <= next_score)
                    {
                        return;
                    }
                    if scheduled_states >= max_states {
                        return;
                    }
                    best_seen.insert(state_key, next_score);
                    pending.push(SpellingQueueEntry {
                        max_weight: self.trie_max_weight(next_cursor),
                        match_penalty: next_penalty,
                        omitted_letters: next_omitted,
                        input_offset: next_offset,
                        cursor: next_cursor,
                    });
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len(), false);
                }
                rules.for_each_abbreviation_prefix(syllable, |consumed| {
                    if bytes[syllable_offset..].starts_with(&syllable_bytes[..consumed]) {
                        queue_match(consumed, true);
                    }
                });
            }
        }

        let mut ranked: Vec<_> = matches
            .into_iter()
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
        let order = |(left, left_weight): &(SpellingCodeMatch, i32),
                     (right, right_weight): &(SpellingCodeMatch, i32)| {
            right_weight
                .cmp(left_weight)
                .then_with(|| left.match_penalty.cmp(&right.match_penalty))
                .then_with(|| left.omitted_letters.cmp(&right.omitted_letters))
                .then_with(|| left.key_id.cmp(&right.key_id))
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(ranked.into_iter().map(|(matched, _)| matched).collect())
    }

    pub fn codes_matching_pinyin_graph(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        previous: Option<&PinyinGraphMatchCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        if !self.layout.has_readings()
            || graph.input_len() == 0
            || max_edits > graph.rules().correction_edit_limit()
            || max_states_per_start == 0
            || limit == 0
        {
            return Some((
                Vec::new(),
                PinyinGraphMatchCache {
                    input: graph.input().to_owned(),
                    dictionary_identity: self.owner_id,
                    spelling_rules: Some(Arc::clone(graph.rules())),
                    graph_correction_edits: graph.max_correction_edits(),
                    max_edits,
                    max_states_per_start,
                    result_limit: limit,
                    starts: Vec::new(),
                },
            ));
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let previous = previous.filter(|cache| {
            cache.dictionary_identity == self.owner_id
                && cache.spelling_rules.as_ref().is_some_and(|cached_rules| {
                    Arc::ptr_eq(cached_rules, graph.rules()) || cached_rules == graph.rules()
                })
                && cache.graph_correction_edits == graph.max_correction_edits()
                && cache.max_edits == max_edits
                && cache.max_states_per_start == max_states_per_start
                && cache.result_limit >= limit
        });
        let common_prefix = previous.map_or(0, |cache| {
            cache
                .input
                .chars()
                .zip(graph.input().chars())
                .take_while(|(left, right)| left == right)
                .count()
        });
        let same_input = previous.is_some_and(|cache| cache.input == graph.input());
        let reusable_position = if same_input {
            usize::MAX
        } else {
            common_prefix.saturating_sub(yivacy_pinyin::MAX_PINYIN_SYLLABLE_LENGTH)
        };
        let mut cached_starts = Vec::with_capacity(graph.input_len());
        let mut search_scratch = PinyinGraphSearchScratch::default();
        let mut graph_edges_decoded = false;
        for start in 0..graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let reusable = previous
                .and_then(|cache| cache.starts.get(start))
                .filter(|cached| {
                    same_input
                        || (start < reusable_position
                            && cached.max_dependency_position < reusable_position)
                });
            if let Some(cached) = reusable {
                cached_starts.push(CachedPinyinStartMatches {
                    matches: Arc::clone(&cached.matches),
                    max_dependency_position: cached.max_dependency_position,
                });
            } else {
                if !graph_edges_decoded {
                    search_scratch.decode_graph_edges(graph, self, cancellation)?;
                    graph_edges_decoded = true;
                }
                cached_starts.push(self.search_pinyin_graph_start(
                    start,
                    max_edits,
                    max_states_per_start,
                    limit,
                    cancellation,
                    &mut search_scratch,
                )?);
            }
        }

        let mut pending = BinaryHeap::with_capacity(cached_starts.len());
        let mut available = 0usize;
        for (start_index, cached) in cached_starts.iter().enumerate() {
            if is_cancelled(cancellation) {
                return None;
            }
            available += cached.matches.len();
            if let Some(item) = cached.matches.first() {
                pending.push(RankedMatchHead {
                    dictionary: self,
                    item,
                    start_index,
                    match_index: 0,
                });
            }
        }
        let mut result = Vec::with_capacity(limit.min(available));
        while result.len() < limit {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(head) = pending.pop() else {
                break;
            };
            let key_id = head.item.key_id as u32;
            result.push(PinyinCodeMatch {
                start: head.start_index,
                end: head.item.end,
                key_id,
                code: self.key_code(key_id).to_owned(),
                syllables: self.key_syllables(key_id).map(str::to_owned).collect(),
                correction_edits: head.item.correction_edits,
                correction_syllables: head.item.correction_syllables,
                match_penalty: head.item.match_penalty,
                is_partial: head.item.is_partial,
            });
            let next_index = head.match_index + 1;
            if let Some(item) = cached_starts[head.start_index].matches.get(next_index) {
                pending.push(RankedMatchHead {
                    dictionary: self,
                    item,
                    start_index: head.start_index,
                    match_index: next_index,
                });
            }
        }
        Some((
            result,
            PinyinGraphMatchCache {
                input: graph.input().to_owned(),
                dictionary_identity: self.owner_id,
                spelling_rules: Some(Arc::clone(graph.rules())),
                graph_correction_edits: graph.max_correction_edits(),
                max_edits,
                max_states_per_start,
                result_limit: limit,
                starts: cached_starts,
            },
        ))
    }

    fn search_pinyin_graph_start(
        &self,
        start: usize,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        scratch: &mut PinyinGraphSearchScratch,
    ) -> Option<CachedPinyinStartMatches> {
        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        scratch.reset_queue(start, root, self.trie_max_weight(root));
        let mut visited = 0usize;
        let mut max_dependency_position = start;
        scratch.matches.clear();

        while let Some(GraphQueueEntry {
            penalty,
            edits,
            corrected_syllables,
            position,
            cursor,
            ..
        }) = scratch.pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if scratch
                .best_seen
                .get(&(position, cursor, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits))
            {
                continue;
            }
            if visited >= max_states_per_start {
                break;
            }
            visited += 1;
            max_dependency_position = max_dependency_position.max(position);

            if let Some(key_id) = self.trie_terminal(cursor) {
                retain_graph_match(
                    &mut scratch.matches,
                    position,
                    key_id,
                    false,
                    penalty,
                    edits,
                    corrected_syllables,
                );
            }
            let edge_start = scratch.graph_edge_offsets[position];
            let edge_end = scratch.graph_edge_offsets[position + 1];
            for index in edge_start..edge_end {
                if is_cancelled(cancellation) {
                    return None;
                }
                let edge = scratch.graph_edges[index];
                let next_edits = edits.saturating_add(edge.correction_edits);
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                if next_edits > max_edits {
                    continue;
                }
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let next_cursor = match edge.syllable {
                    IndexedGraphSyllable::Boundary => {
                        if let Some(key_id) = self.trie_terminal(cursor) {
                            retain_graph_match(
                                &mut scratch.matches,
                                edge.end,
                                key_id,
                                false,
                                next_penalty,
                                next_edits,
                                next_corrected_syllables,
                            );
                        }
                        scratch.schedule(
                            (edge.end, cursor, next_corrected_syllables),
                            (next_penalty, next_edits),
                            self.trie_max_weight(cursor),
                            max_states_per_start,
                        );
                        continue;
                    }
                    IndexedGraphSyllable::Unknown => continue,
                    IndexedGraphSyllable::Id(syllable_id) => {
                        let Some(cursor) = self.trie_advance(cursor, syllable_id) else {
                            continue;
                        };
                        cursor
                    }
                };

                if edge.is_partial {
                    if let Some(key_id) = self.trie_terminal(next_cursor) {
                        retain_graph_match(
                            &mut scratch.matches,
                            edge.end,
                            key_id,
                            true,
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                        );
                    }
                    continue;
                }
                scratch.schedule(
                    (edge.end, next_cursor, next_corrected_syllables),
                    (next_penalty, next_edits),
                    self.trie_max_weight(next_cursor),
                    max_states_per_start,
                );
            }
        }

        let mut ranked: Vec<_> = scratch
            .matches
            .drain()
            .map(
                |(
                    (end, key_id, is_partial),
                    (match_penalty, correction_edits, correction_syllables),
                )| CompactPinyinMatch {
                    end,
                    key_id,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                },
            )
            .collect();
        let order = |left: &CompactPinyinMatch, right: &CompactPinyinMatch| {
            compact_pinyin_match_order(self, left, start, right, start)
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(CachedPinyinStartMatches {
            matches: Arc::from(ranked),
            max_dependency_position,
        })
    }
}

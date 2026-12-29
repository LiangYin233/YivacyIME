//! Pinyin-graph matching and incremental prefix caching over the compiled trie index.

use super::{MAX_RETAINED_MATCHES, MAX_RETAINED_SEEN, with_scratch};
use crate::dictionary::{MemoryDictionary, TrieCursor};
use rustc_hash::FxHashMap as FastHashMap;
use std::cell::RefCell;
use std::collections::BinaryHeap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_pinyin::{PinyinGraph, scoring_penalties};
use yivacy_types::{is_cancelled, retain_top_sorted};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PinyinCodeMatch {
    pub start: usize,
    pub end: usize,
    pub key_id: u32,
    pub correction_edits: u8,
    pub correction_syllables: u8,
    pub match_penalty: i32,
    pub is_partial: bool,
    pub is_abbreviation: bool,
    pub is_fuzzy: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum GraphMatchMode {
    #[default]
    All,
    CorrectionsOnly,
}

impl GraphMatchMode {
    fn accepts_edits(self, edits: u8) -> bool {
        match self {
            Self::All => true,
            Self::CorrectionsOnly => edits > 0,
        }
    }

    fn include_abbreviations(self) -> bool {
        matches!(self, Self::All)
    }
}

#[derive(Clone, Copy)]
struct GraphSearchConfig<'a> {
    max_edits: u8,
    mode: GraphMatchMode,
    max_states_per_start: usize,
    limit: usize,
    cancellation: Option<&'a AtomicBool>,
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PinyinGraphMatchCache {
    graph: DecodedGraph,
    dictionary_identity: u64,
    max_edits: u8,
    mode: GraphMatchMode,
    max_states_per_start: usize,
    result_limit: usize,
    starts: Vec<CachedPinyinStartMatches>,
}

impl PinyinGraphMatchCache {
    /// Matches at the first input position, before merging the per-start lists.
    pub fn leading_matches(&self) -> &[PinyinCodeMatch] {
        self.starts.first().map_or(&[], |start| &start.matches)
    }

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
    matches: Arc<[PinyinCodeMatch]>,
    max_dependency_position: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]

struct GraphQueueEntry {
    max_weight: i32,
    penalty: i32,
    edits: u8,
    corrected_syllables: u8,
    is_abbreviation: bool,
    is_fuzzy: bool,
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
            .then_with(|| other.is_abbreviation.cmp(&self.is_abbreviation))
            .then_with(|| other.is_fuzzy.cmp(&self.is_fuzzy))
            .then_with(|| other.position.cmp(&self.position))
            .then_with(|| other.cursor.cmp(&self.cursor))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct IndexedGraphEdge {
    end: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
    is_abbreviation: bool,
    is_fuzzy: bool,
    syllable: Option<u16>,
}

type GraphSearchState = (usize, TrieCursor, u8);
type GraphMatchMap = FastHashMap<(usize, usize), (i32, bool, u8, u8, bool, bool)>;

#[derive(Default)]
struct PinyinGraphSearchScratch {
    pending: BinaryHeap<GraphQueueEntry>,
    best_seen: FastHashMap<GraphSearchState, (i32, u8, bool, bool)>,
    scheduled: usize,
    matches: GraphMatchMap,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct DecodedGraph {
    offsets: Vec<usize>,
    edges: Vec<IndexedGraphEdge>,
}

impl PinyinGraphSearchScratch {
    fn should_retain(&self) -> bool {
        self.best_seen.capacity() <= MAX_RETAINED_SEEN
            && self.matches.capacity() <= MAX_RETAINED_MATCHES
    }
}

thread_local! {
    static GRAPH_SEARCH_SCRATCH: RefCell<PinyinGraphSearchScratch> = RefCell::new(PinyinGraphSearchScratch::default());
}

impl PinyinGraphSearchScratch {
    fn reset_queue(&mut self, start: usize, root: TrieCursor, max_weight: i32) {
        self.pending.clear();
        self.pending.push(GraphQueueEntry {
            max_weight,
            penalty: 0,
            edits: 0,
            corrected_syllables: 0,
            is_abbreviation: false,
            is_fuzzy: false,
            position: start,
            cursor: root,
        });
        self.best_seen.clear();
        self.best_seen
            .insert((start, root, 0), (0, 0, false, false));
        self.scheduled = 1;
    }

    fn schedule(
        &mut self,
        state: GraphSearchState,
        score: (i32, u8, bool, bool),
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
            is_abbreviation: score.2,
            is_fuzzy: score.3,
            position: state.0,
            cursor: state.1,
        });
    }
}

impl DecodedGraph {
    fn at(&self, position: usize) -> &[IndexedGraphEdge] {
        &self.edges[self.offsets[position]..self.offsets[position + 1]]
    }

    fn common_prefix_len(&self, other: &Self) -> usize {
        self.offsets
            .windows(2)
            .zip(other.offsets.windows(2))
            .take_while(|(a, b)| self.edges[a[0]..a[1]] == other.edges[b[0]..b[1]])
            .count()
    }

    fn decode(
        graph: &PinyinGraph,
        dictionary: &MemoryDictionary,
        include_abbreviations: bool,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Self> {
        let mut offsets = Vec::with_capacity(graph.input_len() + 2);
        let mut edges = Vec::new();
        let input = graph.input();
        for (position, (byte_offset, ch)) in input.char_indices().enumerate() {
            if is_cancelled(cancellation) {
                return None;
            }
            offsets.push(edges.len());
            let mut push_edge = |edge: &yivacy_pinyin::PinyinGraphEdge| -> Option<()> {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = match edge.syllable {
                    None => None,
                    Some(syllable) => {
                        let Some(id) = dictionary.syllable_id(syllable) else {
                            return Some(());
                        };
                        Some(id)
                    }
                };
                edges.push(IndexedGraphEdge {
                    end: edge.end,
                    correction_edits: edge.correction_edits,
                    correction_syllables: u8::from(edge.correction_edits > 0),
                    match_penalty: edge.match_penalty,
                    is_partial: edge.is_partial,
                    is_abbreviation: edge.is_abbreviation,
                    is_fuzzy: edge.is_fuzzy,
                    syllable,
                });
                Some(())
            };
            if include_abbreviations {
                for edge in graph.matching_edges_from(position) {
                    push_edge(edge)?;
                }
            } else {
                for edge in graph.edges_from(position) {
                    push_edge(edge)?;
                }
            }
            if ch.is_ascii_lowercase() {
                let bucket = &dictionary.syllable_index.by_first_byte[usize::from(ch as u8 - b'a')];
                if !bucket.is_empty() {
                    let tail = &input.as_bytes()[byte_offset..];
                    let ascii_len = tail
                        .iter()
                        .take_while(|byte| byte.is_ascii_lowercase())
                        .count();
                    let ascii_run = &tail[..ascii_len];
                    let reaches_end = position + ascii_len == graph.input_len();
                    for &token_id in bucket {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        let token_bytes =
                            dictionary.syllable_text(usize::from(token_id)).as_bytes();
                        if ascii_run.starts_with(token_bytes) {
                            edges.push(IndexedGraphEdge {
                                end: position + token_bytes.len(),
                                correction_edits: 0,
                                correction_syllables: 0,
                                match_penalty: 0,
                                is_partial: false,
                                is_abbreviation: false,
                                is_fuzzy: false,
                                syllable: Some(token_id),
                            });
                        } else if reaches_end
                            && ascii_len < token_bytes.len()
                            && token_bytes.starts_with(ascii_run)
                        {
                            let penalty = (token_bytes.len().saturating_sub(ascii_len) as i32)
                                .saturating_mul(scoring_penalties::SPELLING_OMISSION_PENALTY_Q16)
                                .saturating_add(scoring_penalties::PARTIAL_PREFIX_PENALTY_Q16);
                            edges.push(IndexedGraphEdge {
                                end: graph.input_len(),
                                correction_edits: 0,
                                correction_syllables: 0,
                                match_penalty: penalty,
                                is_partial: true,
                                is_abbreviation: false,
                                is_fuzzy: false,
                                syllable: Some(token_id),
                            });
                        }
                    }
                }
            }
        }
        // A search may visit the terminal position, whose outgoing slice is empty.
        offsets.extend([edges.len(); 2]);
        Some(Self { offsets, edges })
    }
}

struct RankedMatchHead<'a> {
    weight: i32,
    item: &'a PinyinCodeMatch,
    remaining: &'a [PinyinCodeMatch],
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
        self.weight
            .cmp(&other.weight)
            .then_with(|| match_tiebreak(other.item, self.item))
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal graph match helper keeps hot-path parameters unboxed"
)]
fn retain_graph_match(
    matches: &mut GraphMatchMap,
    end: usize,
    key_id: usize,
    is_partial: bool,
    match_penalty: i32,
    correction_edits: u8,
    correction_syllables: u8,
    is_abbreviation: bool,
    is_fuzzy: bool,
) {
    matches
        .entry((end, key_id))
        .and_modify(|best| {
            *best = (*best).min((
                match_penalty,
                is_partial,
                correction_edits,
                correction_syllables,
                is_abbreviation,
                is_fuzzy,
            ))
        })
        .or_insert((
            match_penalty,
            is_partial,
            correction_edits,
            correction_syllables,
            is_abbreviation,
            is_fuzzy,
        ));
}

fn match_tiebreak(left: &PinyinCodeMatch, right: &PinyinCodeMatch) -> std::cmp::Ordering {
    left.match_penalty
        .cmp(&right.match_penalty)
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.end.cmp(&left.end))
        .then_with(|| left.start.cmp(&right.start))
        .then_with(|| left.key_id.cmp(&right.key_id))
        .then_with(|| left.is_partial.cmp(&right.is_partial))
}

impl MemoryDictionary {
    pub fn codes_matching_pinyin_graph(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        previous: Option<&PinyinGraphMatchCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        self.codes_matching_pinyin_graph_inner(
            graph,
            GraphSearchConfig {
                max_edits,
                mode: GraphMatchMode::All,
                max_states_per_start,
                limit,
                cancellation,
            },
            previous,
        )
    }

    pub fn correction_codes_matching_pinyin_graph(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        previous: Option<&PinyinGraphMatchCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        self.codes_matching_pinyin_graph_inner(
            graph,
            GraphSearchConfig {
                max_edits,
                mode: GraphMatchMode::CorrectionsOnly,
                max_states_per_start,
                limit,
                cancellation,
            },
            previous,
        )
    }

    fn codes_matching_pinyin_graph_inner(
        &self,
        graph: &PinyinGraph,
        config: GraphSearchConfig<'_>,
        previous: Option<&PinyinGraphMatchCache>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        let make_cache = |starts, graph_edges| PinyinGraphMatchCache {
            graph: graph_edges,
            dictionary_identity: self.owner_id,
            max_edits: config.max_edits,
            mode: config.mode,
            max_states_per_start: config.max_states_per_start,
            result_limit: config.limit,
            starts,
        };
        if !self.layout.has_readings()
            || graph.input_len() == 0
            || config.max_edits > yivacy_pinyin::MAX_SENTENCE_CORRECTION_EDITS
            || config.max_states_per_start == 0
            || config.limit == 0
        {
            return Some((Vec::new(), make_cache(Vec::new(), DecodedGraph::default())));
        }
        if is_cancelled(config.cancellation) {
            return None;
        }

        let previous = previous.filter(|cache| {
            cache.dictionary_identity == self.owner_id
                && cache.max_edits == config.max_edits
                && cache.mode == config.mode
                && cache.max_states_per_start == config.max_states_per_start
                // leading_matches exposes the per-start limit before global merging.
                && cache.result_limit == config.limit
        });
        let decoded = DecodedGraph::decode(
            graph,
            self,
            config.mode.include_abbreviations(),
            config.cancellation,
        )?;
        // The indexed edges already capture spelling rules, partial matches and
        // corrections. Reuse a search only if every position it visited is unchanged.
        let unchanged = previous.map_or(0, |old| decoded.common_prefix_len(&old.graph));
        let cached_starts = with_scratch(
            &GRAPH_SEARCH_SCRATCH,
            PinyinGraphSearchScratch::should_retain,
            |scratch| {
                let mut starts = Vec::with_capacity(graph.input_len());
                for start in 0..graph.input_len() {
                    if is_cancelled(config.cancellation) {
                        return None;
                    }
                    if let Some(cached) = previous.and_then(|old| old.starts.get(start))
                        && cached.max_dependency_position < unchanged
                    {
                        starts.push(cached.clone());
                    } else {
                        starts.push(
                            self.search_pinyin_graph_start(start, config, &decoded, scratch)?,
                        );
                    }
                }
                Some(starts)
            },
        )?;

        let result =
            self.merge_ranked_start_matches(&cached_starts, config.limit, config.cancellation)?;
        Some((result, make_cache(cached_starts, decoded)))
    }

    fn merge_ranked_start_matches(
        &self,
        cached_starts: &[CachedPinyinStartMatches],
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<PinyinCodeMatch>> {
        let mut pending = BinaryHeap::with_capacity(cached_starts.len());
        let mut available = 0usize;
        for cached in cached_starts {
            if is_cancelled(cancellation) {
                return None;
            }
            available += cached.matches.len();
            if let Some((item, remaining)) = cached.matches.split_first() {
                pending.push(RankedMatchHead {
                    weight: self.key_max_weight(item.key_id),
                    item,
                    remaining,
                });
            }
        }
        let mut result = Vec::with_capacity(limit.min(available));
        while result.len() < limit {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(mut head) = pending.peek_mut() else {
                break;
            };
            result.push(*head.item);
            if let Some((item, remaining)) = head.remaining.split_first() {
                head.remaining = remaining;
                head.item = item;
                head.weight = self.key_max_weight(item.key_id);
            } else {
                std::collections::binary_heap::PeekMut::pop(head);
            }
        }
        Some(result)
    }

    fn search_pinyin_graph_start(
        &self,
        start: usize,
        config: GraphSearchConfig<'_>,
        graph: &DecodedGraph,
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

        while let Some(entry) = scratch.pending.pop() {
            if is_cancelled(config.cancellation) {
                return None;
            }
            if scratch
                .best_seen
                .get(&(entry.position, entry.cursor, entry.corrected_syllables))
                .is_some_and(|best| {
                    *best
                        < (
                            entry.penalty,
                            entry.edits,
                            entry.is_abbreviation,
                            entry.is_fuzzy,
                        )
                })
            {
                continue;
            }
            if visited >= config.max_states_per_start {
                break;
            }
            visited += 1;
            max_dependency_position = max_dependency_position.max(entry.position);

            if config.mode.accepts_edits(entry.edits)
                && let Some(key_id) = self.trie_terminal(entry.cursor)
            {
                retain_graph_match(
                    &mut scratch.matches,
                    entry.position,
                    key_id,
                    false,
                    entry.penalty,
                    entry.edits,
                    entry.corrected_syllables,
                    entry.is_abbreviation,
                    entry.is_fuzzy,
                );
            }
            self.expand_pinyin_graph_node(entry, config, graph, scratch)?;
        }

        let mut ranked: Vec<_> = scratch
            .matches
            .drain()
            .map(
                |(
                    (end, key_id),
                    (
                        match_penalty,
                        is_partial,
                        correction_edits,
                        correction_syllables,
                        is_abbreviation,
                        is_fuzzy,
                    ),
                )| PinyinCodeMatch {
                    start,
                    end,
                    key_id: u32::try_from(key_id).expect("image validation bounds key ids to u32"),
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                    is_abbreviation,
                    is_fuzzy,
                },
            )
            .collect();
        retain_top_sorted(&mut ranked, config.limit, |left, right| {
            self.key_max_weight(right.key_id)
                .cmp(&self.key_max_weight(left.key_id))
                .then_with(|| match_tiebreak(left, right))
        });
        Some(CachedPinyinStartMatches {
            matches: Arc::from(ranked),
            max_dependency_position,
        })
    }

    fn expand_pinyin_graph_node(
        &self,
        entry: GraphQueueEntry,
        config: GraphSearchConfig<'_>,
        graph: &DecodedGraph,
        scratch: &mut PinyinGraphSearchScratch,
    ) -> Option<()> {
        let outgoing = graph.at(entry.position);
        // A separator advances the input without consuming a trie symbol.
        if entry.cursor.step == 0
            && self.node(entry.cursor.node_index as usize).child_count == 0
            && !outgoing.iter().any(|edge| edge.syllable.is_none())
        {
            return Some(());
        }
        for edge in outgoing {
            if is_cancelled(config.cancellation) {
                return None;
            }
            let next_edits = entry.edits.saturating_add(edge.correction_edits);
            if next_edits > config.max_edits {
                continue;
            }
            let next_corrected_syllables = entry
                .corrected_syllables
                .saturating_add(edge.correction_syllables);
            let next_penalty = entry.penalty.saturating_add(edge.match_penalty);
            let next_is_abbr = entry.is_abbreviation || edge.is_abbreviation;
            let next_is_fuzzy = entry.is_fuzzy || edge.is_fuzzy;
            let next_cursor = match edge.syllable {
                None => {
                    if config.mode.accepts_edits(next_edits)
                        && let Some(key_id) = self.trie_terminal(entry.cursor)
                    {
                        retain_graph_match(
                            &mut scratch.matches,
                            edge.end,
                            key_id,
                            false,
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                            next_is_abbr,
                            next_is_fuzzy,
                        );
                    }
                    scratch.schedule(
                        (edge.end, entry.cursor, next_corrected_syllables),
                        (next_penalty, next_edits, next_is_abbr, next_is_fuzzy),
                        self.trie_max_weight(entry.cursor),
                        config.max_states_per_start,
                    );
                    continue;
                }
                Some(syllable_id) => {
                    let Some(cursor) = self.trie_advance(entry.cursor, syllable_id) else {
                        continue;
                    };
                    cursor
                }
            };

            if edge.is_partial {
                if config.mode.accepts_edits(next_edits)
                    && let Some(key_id) = self.trie_terminal(next_cursor)
                {
                    retain_graph_match(
                        &mut scratch.matches,
                        edge.end,
                        key_id,
                        true,
                        next_penalty,
                        next_edits,
                        next_corrected_syllables,
                        next_is_abbr,
                        next_is_fuzzy,
                    );
                }
                continue;
            }
            scratch.schedule(
                (edge.end, next_cursor, next_corrected_syllables),
                (next_penalty, next_edits, next_is_abbr, next_is_fuzzy),
                self.trie_max_weight(next_cursor),
                config.max_states_per_start,
            );
        }
        Some(())
    }
}

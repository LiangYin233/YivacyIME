//! Spelling and pinyin-graph searches over the compiled indexes.

use crate::dictionary::{MemoryDictionary, TrieCursor};
use rustc_hash::FxHashMap as FastHashMap;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_pinyin::PinyinGraph;
use yivacy_rules::ranking_defaults;
use yivacy_types::{is_cancelled, retain_top_sorted};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub key_id: u32,
    pub omitted_letters: usize,
    pub match_penalty: i32,
}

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
    input: String,
    dictionary_identity: u64,
    spelling_rules: Option<Arc<yivacy_pinyin::SpellingRules>>,
    graph_correction_edits: u8,
    max_edits: u8,
    mode: GraphMatchMode,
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
    matches: Arc<[PinyinCodeMatch]>,
    max_dependency_position: usize,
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
    is_abbreviation: bool,
    is_fuzzy: bool,
    syllable: IndexedGraphSyllable,
}

type GraphSearchState = (usize, TrieCursor, u8);
type GraphMatchMap = FastHashMap<(usize, usize), (i32, bool, u8, u8, bool, bool)>;

#[derive(Default)]
struct PinyinGraphSearchScratch {
    pending: BinaryHeap<GraphQueueEntry>,
    best_seen: FastHashMap<GraphSearchState, (i32, u8, bool, bool)>,
    scheduled: usize,
    matches: GraphMatchMap,
    graph_edge_offsets: Vec<usize>,
    graph_edges: Vec<IndexedGraphEdge>,
}

#[derive(Default)]
struct SpellingSearchScratch {
    pending: BinaryHeap<SpellingQueueEntry>,
    best_seen: FastHashMap<(TrieCursor, usize), (i32, usize)>,
    matches: FastHashMap<usize, (i32, usize)>,
}

const MAX_RETAINED_SEEN: usize = 16_384;
const MAX_RETAINED_MATCHES: usize = 8_192;

impl PinyinGraphSearchScratch {
    fn should_retain(&self) -> bool {
        self.best_seen.capacity() <= MAX_RETAINED_SEEN
            && self.matches.capacity() <= MAX_RETAINED_MATCHES
    }
}

impl SpellingSearchScratch {
    fn should_retain(&self) -> bool {
        self.best_seen.capacity() <= MAX_RETAINED_SEEN
            && self.matches.capacity() <= MAX_RETAINED_MATCHES
    }
}

thread_local! {
    static GRAPH_SEARCH_SCRATCH: RefCell<PinyinGraphSearchScratch> = RefCell::new(PinyinGraphSearchScratch::default());
    static SPELLING_SEARCH_SCRATCH: RefCell<SpellingSearchScratch> = RefCell::new(SpellingSearchScratch::default());
}

fn with_scratch<T: Default + 'static, R>(
    slot: &'static std::thread::LocalKey<RefCell<T>>,
    retain: fn(&T) -> bool,
    f: impl FnOnce(&mut T) -> R,
) -> R {
    let mut scratch = slot.with(RefCell::take);
    let result = f(&mut scratch);
    if retain(&scratch) {
        slot.with(|cell| *cell.borrow_mut() = scratch);
    }
    result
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

    fn decode_graph_edges(
        &mut self,
        graph: &PinyinGraph,
        dictionary: &MemoryDictionary,
        include_abbreviations: bool,
        min_start: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        self.graph_edge_offsets.clear();
        self.graph_edges.clear();
        let has_non_pinyin = dictionary.syllable_index.max_token_len > 0;
        let input = graph.input();
        let mut char_positions = input.char_indices();
        for position in 0..=graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            self.graph_edge_offsets.push(self.graph_edges.len());
            if position == graph.input_len() {
                break;
            }
            let (byte_offset, ch) = char_positions
                .next()
                .expect("input_len matches Unicode scalar count");
            if position < min_start {
                continue;
            }
            let mut push_edge = |edge: &yivacy_pinyin::PinyinGraphEdge| -> Option<()> {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = match edge.syllable {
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
            if has_non_pinyin && ch.is_ascii_lowercase() {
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
                            self.graph_edges.push(IndexedGraphEdge {
                                end: position + token_bytes.len(),
                                correction_edits: 0,
                                correction_syllables: 0,
                                match_penalty: 0,
                                is_partial: false,
                                is_abbreviation: false,
                                is_fuzzy: false,
                                syllable: IndexedGraphSyllable::Id(token_id),
                            });
                        } else if reaches_end
                            && ascii_len < token_bytes.len()
                            && token_bytes.starts_with(ascii_run)
                        {
                            let penalty = (token_bytes.len().saturating_sub(ascii_len) as i32)
                                .saturating_mul(ranking_defaults::SPELLING_OMISSION_PENALTY_Q16)
                                .saturating_add(ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16);
                            self.graph_edges.push(IndexedGraphEdge {
                                end: graph.input_len(),
                                correction_edits: 0,
                                correction_syllables: 0,
                                match_penalty: penalty,
                                is_partial: true,
                                is_abbreviation: false,
                                is_fuzzy: false,
                                syllable: IndexedGraphSyllable::Id(token_id),
                            });
                        }
                    }
                }
            }
        }
        self.graph_edge_offsets.push(self.graph_edges.len());
        Some(())
    }
}

struct RankedMatchHead<'a> {
    dictionary: &'a MemoryDictionary,
    item: &'a PinyinCodeMatch,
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
        compact_pinyin_match_order(self.dictionary, other.item, self.item)
            .then_with(|| other.start_index.cmp(&self.start_index))
            .then_with(|| other.match_index.cmp(&self.match_index))
    }
}

#[allow(clippy::too_many_arguments)]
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

fn compact_pinyin_match_order(
    dictionary: &MemoryDictionary,
    left: &PinyinCodeMatch,
    right: &PinyinCodeMatch,
) -> std::cmp::Ordering {
    dictionary
        .key_max_weight(right.key_id)
        .cmp(&dictionary.key_max_weight(left.key_id))
        .then_with(|| left.match_penalty.cmp(&right.match_penalty))
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.end.cmp(&left.end))
        .then_with(|| left.start.cmp(&right.start))
        .then_with(|| left.key_id.cmp(&right.key_id))
        .then_with(|| left.is_partial.cmp(&right.is_partial))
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
                        if entry.omitted_letters > 0 {
                            if let Some(key_id) = self.trie_terminal(entry.cursor) {
                                use std::collections::hash_map::Entry;
                                match matches.entry(key_id) {
                                    Entry::Occupied(mut occupied) => {
                                        let best = occupied.get_mut();
                                        *best = (*best)
                                            .min((entry.match_penalty, entry.omitted_letters));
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
        let mut children = self.trie_children(entry.cursor);
        while let Some((syllable_id, next_cursor)) = children.next_with(self) {
            if is_cancelled(cancellation) {
                return None;
            }
            let syllable = self.syllable_text(usize::from(syllable_id));
            let syllable_bytes = syllable.as_bytes();
            let tail = &bytes[syllable_offset..];
            if tail.starts_with(syllable_bytes) {
                search.schedule(
                    self,
                    next_cursor,
                    syllable_offset + syllable_bytes.len(),
                    entry.match_penalty,
                    entry.omitted_letters,
                );
            }
            if yivacy_pinyin::is_pinyin_syllable(syllable) {
                rules.for_each_abbreviation_prefix(syllable, |consumed| {
                    if tail.starts_with(&syllable_bytes[..consumed]) {
                        search.schedule(
                            self,
                            next_cursor,
                            syllable_offset + consumed,
                            entry.match_penalty.saturating_add(
                                ranking_defaults::SPELLING_ABBREVIATION_PENALTY_Q16,
                            ),
                            entry
                                .omitted_letters
                                .saturating_add(syllable_bytes.len().saturating_sub(consumed)),
                        );
                    }
                });
            }
        }
        Some(())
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
        let make_cache = |starts| PinyinGraphMatchCache {
            input: graph.input().to_owned(),
            dictionary_identity: self.owner_id,
            spelling_rules: Some(Arc::clone(graph.rules())),
            graph_correction_edits: graph.max_correction_edits(),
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
            return Some((Vec::new(), make_cache(Vec::new())));
        }
        if is_cancelled(config.cancellation) {
            return None;
        }

        let previous = previous.filter(|cache| {
            cache.dictionary_identity == self.owner_id
                && cache.spelling_rules.as_ref().is_some_and(|cached_rules| {
                    Arc::ptr_eq(cached_rules, graph.rules()) || cached_rules == graph.rules()
                })
                && cache.graph_correction_edits == graph.max_correction_edits()
                && cache.max_edits == config.max_edits
                && cache.mode == config.mode
                && cache.max_states_per_start == config.max_states_per_start
                && cache.result_limit >= config.limit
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
            common_prefix.saturating_sub(
                (yivacy_pinyin::MAX_PINYIN_SYLLABLE_LENGTH
                    + usize::from(graph.max_correction_edits()))
                .max(self.syllable_index.max_token_len),
            )
        };
        let cached_starts = with_scratch(
            &GRAPH_SEARCH_SCRATCH,
            PinyinGraphSearchScratch::should_retain,
            |search_scratch| {
                let mut cached_starts: Vec<Option<CachedPinyinStartMatches>> =
                    Vec::with_capacity(graph.input_len());
                let mut first_rebuild: Option<usize> = None;
                for start in 0..graph.input_len() {
                    if is_cancelled(config.cancellation) {
                        return None;
                    }
                    let reusable =
                        previous
                            .and_then(|cache| cache.starts.get(start))
                            .filter(|cached| {
                                same_input
                                    || (start < reusable_position
                                        && cached.max_dependency_position < reusable_position)
                            });
                    if let Some(cached) = reusable {
                        cached_starts.push(Some(CachedPinyinStartMatches {
                            matches: Arc::clone(&cached.matches),
                            max_dependency_position: cached.max_dependency_position,
                        }));
                    } else {
                        if first_rebuild.is_none() {
                            first_rebuild = Some(start);
                        }
                        cached_starts.push(None);
                    }
                }
                if let Some(min_start) = first_rebuild {
                    search_scratch.decode_graph_edges(
                        graph,
                        self,
                        config.mode.include_abbreviations(),
                        min_start,
                        config.cancellation,
                    )?;
                    for (start, slot) in cached_starts.iter_mut().enumerate().skip(min_start) {
                        if slot.is_none() {
                            *slot = Some(self.search_pinyin_graph_start(
                                start,
                                config,
                                search_scratch,
                            )?);
                        }
                    }
                }
                Some(
                    cached_starts
                        .into_iter()
                        .map(|slot| slot.expect("every start is either reused or rebuilt"))
                        .collect::<Vec<_>>(),
                )
            },
        )?;

        let result =
            self.merge_ranked_start_matches(&cached_starts, config.limit, config.cancellation)?;
        Some((result, make_cache(cached_starts)))
    }

    fn merge_ranked_start_matches(
        &self,
        cached_starts: &[CachedPinyinStartMatches],
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<PinyinCodeMatch>> {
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
            let item = head.item;
            // Each cached bucket stores its own constant `start`, so the ranked
            // head is already the complete output row for that bucket.
            result.push(PinyinCodeMatch {
                start: head.start_index,
                ..*item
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
        Some(result)
    }

    fn search_pinyin_graph_start(
        &self,
        start: usize,
        config: GraphSearchConfig<'_>,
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

            if config.mode.accepts_edits(entry.edits) {
                if let Some(key_id) = self.trie_terminal(entry.cursor) {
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
            }
            self.expand_pinyin_graph_node(entry, config, scratch)?;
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
            compact_pinyin_match_order(self, left, right)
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
        scratch: &mut PinyinGraphSearchScratch,
    ) -> Option<()> {
        let edge_start = scratch.graph_edge_offsets[entry.position];
        let edge_end = scratch.graph_edge_offsets[entry.position + 1];
        for index in edge_start..edge_end {
            if is_cancelled(config.cancellation) {
                return None;
            }
            let edge = scratch.graph_edges[index];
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
                IndexedGraphSyllable::Boundary => {
                    if config.mode.accepts_edits(next_edits) {
                        if let Some(key_id) = self.trie_terminal(entry.cursor) {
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
                    }
                    scratch.schedule(
                        (edge.end, entry.cursor, next_corrected_syllables),
                        (next_penalty, next_edits, next_is_abbr, next_is_fuzzy),
                        self.trie_max_weight(entry.cursor),
                        config.max_states_per_start,
                    );
                    continue;
                }
                IndexedGraphSyllable::Unknown => continue,
                IndexedGraphSyllable::Id(syllable_id) => {
                    let Some(cursor) = self.trie_advance(entry.cursor, syllable_id) else {
                        continue;
                    };
                    cursor
                }
            };

            if edge.is_partial {
                if config.mode.accepts_edits(next_edits) {
                    if let Some(key_id) = self.trie_terminal(next_cursor) {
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(search);
}

//! Query result types, caches and ranking helpers.

use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub key_id: u32,
    pub code: String,
    pub syllables: Vec<String>,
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
    pub(crate) input: String,
    pub(crate) dictionary_identity: u64,
    pub(crate) spelling_rules: Option<Arc<yivacy_pinyin::SpellingRules>>,
    pub(crate) graph_correction_edits: u8,
    pub(crate) max_edits: u8,
    pub(crate) max_states_per_start: usize,
    pub(crate) result_limit: usize,
    pub(crate) starts: Vec<CachedPinyinStartMatches>,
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
pub(crate) struct CachedPinyinStartMatches {
    pub(crate) matches: Arc<[CompactPinyinMatch]>,
    pub(crate) max_dependency_position: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CompactPinyinMatch {
    pub(crate) end: usize,
    pub(crate) key_id: usize,
    pub(crate) correction_edits: u8,
    pub(crate) correction_syllables: u8,
    pub(crate) match_penalty: i32,
    pub(crate) is_partial: bool,
}

#[derive(Default)]
pub(crate) struct PinyinGraphSearchScratch {
    pub(crate) queue: PinyinGraphSearchQueue,
    pub(crate) matches: HashMap<(usize, usize, bool), (i32, u8, u8)>,
    pub(crate) graph_edge_offsets: Vec<usize>,
    pub(crate) graph_edges: Vec<IndexedGraphEdge>,
}

#[derive(Clone, Copy)]
pub(crate) struct IndexedGraphEdge {
    pub(crate) end: usize,
    pub(crate) correction_edits: u8,
    pub(crate) correction_syllables: u8,
    pub(crate) match_penalty: i32,
    pub(crate) is_partial: bool,
    pub(crate) syllable: IndexedGraphSyllable,
}

#[derive(Clone, Copy)]
pub(crate) enum IndexedGraphSyllable {
    Boundary,
    Unknown,
    Id(u16),
}

pub(crate) fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(Ordering::Acquire))
}

impl PinyinGraphSearchScratch {
    pub(crate) fn decode_graph_edges(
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

pub(crate) struct RankedMatchHead<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) item: &'a CompactPinyinMatch,
    pub(crate) start_index: usize,
    pub(crate) match_index: usize,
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

pub(crate) fn retain_graph_match(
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

type GraphSearchState = (usize, TrieCursor, u8);
type GraphQueueEntry = Reverse<(Reverse<i32>, i32, u8, u8, usize, u32, TrieCursor)>;

#[derive(Default)]
pub(crate) struct PinyinGraphSearchQueue {
    pub(crate) pending: BinaryHeap<GraphQueueEntry>,
    pub(crate) best_seen: HashMap<GraphSearchState, (i32, u8)>,
    scheduled: usize,
}

impl PinyinGraphSearchQueue {
    pub(crate) fn reset(&mut self, start: usize, root: TrieCursor, weight: i32, logical_id: u32) {
        self.pending.clear();
        self.pending
            .push(Reverse((Reverse(weight), 0, 0, 0, start, logical_id, root)));
        self.best_seen.clear();
        self.best_seen.insert((start, root, 0), (0, 0));
        self.scheduled = 1;
    }

    pub(crate) fn schedule(
        &mut self,
        state: GraphSearchState,
        score: (i32, u8),
        max_weight: i32,
        logical_id: u32,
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
        self.pending.push(Reverse((
            Reverse(max_weight),
            score.0,
            score.1,
            state.2,
            state.0,
            logical_id,
            state.1,
        )));
    }
}

pub(crate) fn compact_pinyin_match_order(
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
        .then_with(|| {
            dictionary
                .key_code(left.key_id as u32)
                .cmp(dictionary.key_code(right.key_id as u32))
        })
        .then_with(|| {
            dictionary
                .key_syllables(left.key_id as u32)
                .cmp(dictionary.key_syllables(right.key_id as u32))
        })
        .then_with(|| left.is_partial.cmp(&right.is_partial))
}

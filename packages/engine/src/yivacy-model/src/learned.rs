//! User-learned word edges merged into the decoding graph.

use super::analysis::{EdgePayload, SegmentEdge, SegmentationAnalysis};
use super::scoring::{BeamEntry, PreparedBeamBucket, PreparedEntryMetadata};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{LiteralTokenMatch, PinyinGraph, PinyinGraphMatch};
use yivacy_rules::decoder_defaults;
use yivacy_types::{is_cancelled, LearnedWord, LearnedWordIndex, SegmentKind};

/// True for an exact single-syllable edge without correction edits.
fn is_single_syllable_exact(dictionary: &MemoryDictionary, edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && edge.syllable_len(dictionary) == Some(1)
}

pub(super) fn suppress_redundant_beam_abbreviations(
    dictionary: &MemoryDictionary,
    edges_by_start: &mut [Vec<BeamEdge<'_>>],
) {
    for edges in edges_by_start {
        let has_full_spelling = edges.iter().any(|edge| {
            is_single_syllable_exact(dictionary, &edge.edge) && edge.edge.penalty_q16 == 0
        });
        if has_full_spelling {
            edges.retain(|edge| {
                !(is_single_syllable_exact(dictionary, &edge.edge) && edge.edge.is_abbreviation)
            });
        }
    }
}

pub(super) struct LearnedBucket<'a> {
    words: Box<[&'a LearnedWord]>,
}

impl<'a> LearnedBucket<'a> {
    pub(super) fn new(words: Vec<&'a LearnedWord>) -> Arc<Self> {
        Arc::new(Self {
            words: words.into_boxed_slice(),
        })
    }

    pub(super) fn words(&self) -> &[&'a LearnedWord] {
        &self.words
    }

    pub(super) fn len(&self) -> usize {
        self.words.len()
    }
}

/// Immutable beam-search edge specification after graph construction completes.
pub(super) struct BeamEdge<'a> {
    pub(super) edge: SegmentEdge,
    pub(super) learned_bucket: Option<Arc<LearnedBucket<'a>>>,
    pub(super) shared_code: Arc<str>,
}

pub(super) struct PreparedBeamEdgeData<'a> {
    pub(super) dictionary_entries: PreparedBeamBucket<'a>,
    pub(super) learned_metadata: Vec<Arc<PreparedEntryMetadata>>,
    pub(super) shared_reading: Arc<[String]>,
}

#[derive(Clone, Copy)]
pub(super) struct BeamEdgeView<'edge, 'dictionary, 'user> {
    pub(super) beam_edge: &'edge BeamEdge<'user>,
    pub(super) dictionary_entries: &'edge PreparedBeamBucket<'dictionary>,
    pub(super) learned_metadata: &'edge [Arc<PreparedEntryMetadata>],
}

impl<'edge, 'dictionary, 'user> BeamEdgeView<'edge, 'dictionary, 'user> {
    pub(super) fn edge(self) -> &'edge SegmentEdge {
        &self.beam_edge.edge
    }

    pub(super) fn dictionary_bucket_identity(self) -> usize {
        Arc::as_ptr(self.dictionary_entries) as *const () as usize
    }

    pub(super) fn learned_bucket_identity(self) -> Option<usize> {
        self.beam_edge
            .learned_bucket
            .as_ref()
            .map(|bucket| Arc::as_ptr(bucket) as *const () as usize)
    }

    pub(super) fn row_count(self) -> usize {
        self.dictionary_entries.entries.len()
            + self
                .beam_edge
                .learned_bucket
                .as_ref()
                .map_or(0, |bucket| bucket.len())
    }

    pub(super) fn dictionary_sorted_by_static_score(self) -> bool {
        self.dictionary_entries.sorted_by_static_score
    }

    pub(super) fn prepared_entries<'data>(
        self,
    ) -> impl Iterator<Item = (BeamEntry<'data>, &'edge PreparedEntryMetadata)>
           + use<'edge, 'dictionary, 'user, 'data>
    where
        'dictionary: 'data,
        'user: 'data,
    {
        self.dictionary_entries
            .entries
            .iter()
            .map(|row| (BeamEntry::Image(row.entry), &row.metadata))
            .chain(
                self.beam_edge
                    .learned_bucket
                    .iter()
                    .flat_map(|bucket| bucket.words.iter())
                    .zip(self.learned_metadata)
                    .map(|(&word, metadata)| (BeamEntry::Learned(word), metadata.as_ref())),
            )
    }
}

type MatchedLearnedWord<'a> = (
    &'a LearnedWord,
    &'a [String],
    Vec<yivacy_pinyin::PinyinGraphMatch>,
);

fn retain_learned_match<'a>(
    matched_learned_words: &mut Vec<MatchedLearnedWord<'a>>,
    learned: &'a LearnedWord,
    reading: &'a [String],
    matches: &[PinyinGraphMatch],
) {
    let insertion = matched_learned_words
        .binary_search_by(|(left, _, _)| left.preference_order(learned))
        .unwrap_or_else(|insertion| insertion);
    if insertion >= decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH {
        return;
    }
    matched_learned_words.insert(insertion, (learned, reading, matches.to_vec()));
    if matched_learned_words.len() > decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH {
        matched_learned_words.pop();
    }
}

type TrieMatchMap = BTreeMap<(usize, usize, usize, bool), (i32, u8, u8, bool)>;
type TrieTraversalQueue = BinaryHeap<Reverse<(i32, u8, bool, u8, usize, usize)>>;

#[derive(Default)]
struct TrieTraversalScratch {
    matches: TrieMatchMap,
    pending: TrieTraversalQueue,
    best_seen: HashMap<(usize, usize, u8), (i32, u8, bool)>,
}

impl TrieTraversalScratch {
    fn reset_start(&mut self, start: usize, root: usize) {
        self.pending.clear();
        self.pending
            .push(Reverse((0i32, 0u8, false, 0u8, start, root)));
        self.best_seen.clear();
        self.best_seen
            .insert((start, root, 0u8), (0i32, 0u8, false));
    }

    fn record_best(&mut self, key: (usize, usize, usize, bool), value: (i32, u8, u8, bool)) {
        self.matches
            .entry(key)
            .and_modify(|best| *best = (*best).min(value))
            .or_insert(value);
    }

    fn schedule(
        &mut self,
        scheduled: &mut usize,
        state: (usize, usize, u8),
        penalty: i32,
        edits: u8,
        used_abbreviation: bool,
        max_states: usize,
    ) {
        let score = (penalty, edits, used_abbreviation);
        if let Some(best) = self.best_seen.get_mut(&state) {
            if *best <= score {
                return;
            }
            *best = score;
        } else {
            if *scheduled >= max_states {
                return;
            }
            self.best_seen.insert(state, score);
            *scheduled += 1;
        }
        self.pending.push(Reverse((
            penalty,
            edits,
            used_abbreviation,
            state.2,
            state.0,
            state.1,
        )));
    }
}

fn traverse_trie_graph(
    graph: &PinyinGraph,
    index: &LearnedWordIndex,
    max_edits: u8,
    min_edits: u8,
    scratch: &mut TrieTraversalScratch,
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    scratch.matches.clear();
    let input_len = graph.input_len();
    let root = index.trie_root();
    let rules = graph.rules();
    let max_states = decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START;

    for start in 0..input_len {
        if is_cancelled(cancellation) {
            return None;
        }
        let has_start_edge = graph.matching_edges_from(start).any(|edge| {
            edge.correction_edits <= max_edits
                && match edge.syllable {
                    None => true,
                    Some(syllable) => index.trie_child(root, syllable).is_some_and(|child| {
                        !edge.is_partial
                            || (edge.end == input_len && index.trie_group_index(child).is_some())
                    }),
                }
        }) || index.trie_non_pinyin_children(root).iter().any(
            |(token, child)| match graph.match_literal_token(start, token) {
                LiteralTokenMatch::None => false,
                LiteralTokenMatch::Complete(_) => true,
                LiteralTokenMatch::TerminalPartial { end, .. } => {
                    end == input_len && index.trie_group_index(*child).is_some()
                }
            },
        );
        if !has_start_edge {
            continue;
        }

        scratch.reset_start(start, root);
        let mut scheduled = 1usize;
        let mut visited = 0usize;

        while let Some(Reverse((
            penalty,
            edits,
            used_abbreviation,
            corrected_syllables,
            position,
            trie_node,
        ))) = scratch.pending.pop()
        {
            if scratch
                .best_seen
                .get(&(position, trie_node, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits, used_abbreviation))
            {
                continue;
            }
            if visited >= max_states {
                break;
            }
            visited += 1;

            if edits >= min_edits {
                if let Some(group_index) = index.trie_group_index(trie_node) {
                    scratch.record_best(
                        (group_index, start, position, false),
                        (penalty, edits, corrected_syllables, used_abbreviation),
                    );
                }
            }

            for edge in graph.matching_edges_from(position) {
                let next_edits = edits.saturating_add(edge.correction_edits);
                if next_edits > max_edits {
                    continue;
                }
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let Some(syllable) = edge.syllable else {
                    if next_edits >= min_edits {
                        if let Some(group_index) = index.trie_group_index(trie_node) {
                            scratch.record_best(
                                (group_index, start, edge.end, false),
                                (
                                    next_penalty,
                                    next_edits,
                                    next_corrected_syllables,
                                    used_abbreviation,
                                ),
                            );
                        }
                    }
                    scratch.schedule(
                        &mut scheduled,
                        (edge.end, trie_node, next_corrected_syllables),
                        next_penalty,
                        next_edits,
                        used_abbreviation,
                        max_states,
                    );
                    continue;
                };

                let Some(child_node) = index.trie_child(trie_node, syllable) else {
                    continue;
                };
                if edge.is_partial {
                    if edge.end == input_len && next_edits >= min_edits {
                        if let Some(group_index) = index.trie_group_index(child_node) {
                            scratch.record_best(
                                (group_index, start, edge.end, true),
                                (
                                    next_penalty,
                                    next_edits,
                                    next_corrected_syllables,
                                    used_abbreviation,
                                ),
                            );
                        }
                    }
                    continue;
                }
                let next_used_abbreviation =
                    used_abbreviation || (!edge.is_fuzzy && edge.match_penalty > 0);
                scratch.schedule(
                    &mut scheduled,
                    (edge.end, child_node, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    next_used_abbreviation,
                    max_states,
                );
            }

            for (token, child_node) in index.trie_non_pinyin_children(trie_node) {
                match graph.match_literal_token(position, token) {
                    LiteralTokenMatch::None => {}
                    LiteralTokenMatch::Complete(end) => {
                        scratch.schedule(
                            &mut scheduled,
                            (end, *child_node, corrected_syllables),
                            penalty,
                            edits,
                            used_abbreviation,
                            max_states,
                        );
                    }
                    LiteralTokenMatch::TerminalPartial { end, omitted } => {
                        if end == input_len && edits >= min_edits {
                            if let Some(group_index) = index.trie_group_index(*child_node) {
                                let partial_penalty = penalty.saturating_add(
                                    (omitted as i32)
                                        .saturating_mul(rules.spelling_omission_penalty_q16())
                                        .saturating_add(rules.partial_prefix_penalty_q16()),
                                );
                                scratch.record_best(
                                    (group_index, start, end, true),
                                    (
                                        partial_penalty,
                                        edits,
                                        corrected_syllables,
                                        used_abbreviation,
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Some(())
}

fn collect_index_matches(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    index: &LearnedWordIndex,
    correction_edit_penalty_q16: i32,
    scratch: &mut TrieTraversalScratch,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<(usize, Vec<PinyinGraphMatch>)>> {
    if index.is_empty() {
        return Some(Vec::new());
    }
    traverse_trie_graph(graph, index, 0, 0, scratch, cancellation)?;
    let mut by_group = HashMap::<usize, Vec<PinyinGraphMatch>>::new();
    for (
        (group_index, start, end, is_partial),
        (match_penalty, correction_edits, correction_syllables, used_abbreviation),
    ) in std::mem::take(&mut scratch.matches)
    {
        by_group
            .entry(group_index)
            .or_default()
            .push(PinyinGraphMatch {
                start,
                end,
                correction_edits,
                correction_syllables,
                match_penalty,
                is_partial,
                used_abbreviation,
            });
    }
    for matches in by_group.values_mut() {
        matches.sort_by(|left, right| {
            left.match_penalty
                .cmp(&right.match_penalty)
                .then_with(|| left.correction_edits.cmp(&right.correction_edits))
                .then_with(|| right.end.cmp(&left.end))
                .then_with(|| left.start.cmp(&right.start))
                .then_with(|| left.is_partial.cmp(&right.is_partial))
        });
        let mut counts = BTreeMap::<usize, usize>::new();
        matches.retain(|matched| {
            let count = counts.entry(matched.start).or_insert(0);
            let keep = *count < decoder_defaults::LEARNED_MATCHES_PER_START;
            *count += usize::from(keep);
            keep
        });
    }

    if let Some(corr_graph) = correction_graph {
        traverse_trie_graph(
            corr_graph,
            index,
            corr_graph.max_correction_edits(),
            1,
            scratch,
            cancellation,
        )?;
        let mut corr_by_group = HashMap::<usize, Vec<PinyinGraphMatch>>::new();
        for (
            (group_index, start, end, is_partial),
            (match_penalty, correction_edits, correction_syllables, used_abbreviation),
        ) in std::mem::take(&mut scratch.matches)
        {
            corr_by_group
                .entry(group_index)
                .or_default()
                .push(PinyinGraphMatch {
                    start,
                    end,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                    used_abbreviation,
                });
        }
        for (group_index, mut corrected) in corr_by_group {
            corrected.sort_by_key(|matched| {
                matched.match_penalty.saturating_add(
                    i32::from(matched.correction_syllables)
                        .saturating_mul(correction_edit_penalty_q16),
                )
            });
            let mut starts = BTreeMap::<usize, usize>::new();
            corrected.retain(|matched| {
                let count = starts.entry(matched.start).or_default();
                let keep = *count < decoder_defaults::LEARNED_MATCHES_PER_START;
                *count += usize::from(keep);
                keep
            });
            by_group.entry(group_index).or_default().extend(corrected);
        }
    }

    Some(by_group.into_iter().collect())
}

pub(super) fn add_learned_edges<'a>(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    base_index: &'a LearnedWordIndex,
    delta_index: Option<&'a LearnedWordIndex>,
    edges_by_start: &mut [Vec<BeamEdge<'a>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let graph = &analysis.pinyin_graph;
    let correction_graph = analysis.correction_graph.as_ref();
    let correction_edit_penalty_q16 = analysis.correction_edit_penalty_q16();
    if graph.input_len() == 0
        || (base_index.is_empty() && delta_index.is_none_or(LearnedWordIndex::is_empty))
    {
        return Some(());
    }
    let matched_learned_words = collect_matched_learned_words(
        graph,
        correction_graph,
        base_index,
        delta_index,
        correction_edit_penalty_q16,
        cancellation,
    )?;
    emit_learned_edges(
        dictionary,
        matched_learned_words,
        correction_edit_penalty_q16,
        edges_by_start,
        cancellation,
    )
}

/// Collects the learned words whose readings match this input, in preference order.
fn collect_matched_learned_words<'a>(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    base_index: &'a LearnedWordIndex,
    delta_index: Option<&'a LearnedWordIndex>,
    correction_edit_penalty_q16: i32,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<MatchedLearnedWord<'a>>> {
    let mut scratch = TrieTraversalScratch::default();
    let mut matched_learned_words = Vec::<MatchedLearnedWord<'a>>::with_capacity(
        decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH,
    );
    let mut delta_seen = HashSet::<(&'a str, &'a str)>::new();

    if let Some(delta) = delta_index {
        for (group_index, matches) in collect_index_matches(
            graph,
            correction_graph,
            delta,
            correction_edit_penalty_q16,
            &mut scratch,
            cancellation,
        )? {
            let group = delta.group(group_index);
            for learned in group
                .words
                .iter()
                .take(decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH)
            {
                delta_seen.insert((learned.code.as_str(), learned.text.as_str()));
                retain_learned_match(
                    &mut matched_learned_words,
                    learned,
                    &group.reading,
                    &matches,
                );
            }
        }
    }

    for (group_index, matches) in collect_index_matches(
        graph,
        correction_graph,
        base_index,
        correction_edit_penalty_q16,
        &mut scratch,
        cancellation,
    )? {
        let group = base_index.group(group_index);
        for learned in group
            .words
            .iter()
            .take(decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH)
        {
            if !delta_seen.is_empty()
                && delta_seen.contains(&(learned.code.as_str(), learned.text.as_str()))
            {
                continue;
            }
            retain_learned_match(
                &mut matched_learned_words,
                learned,
                &group.reading,
                &matches,
            );
        }
    }
    Some(matched_learned_words)
}

/// Emits one beam edge per matched position and shares learned buckets across positions.
fn emit_learned_edges<'a>(
    dictionary: &MemoryDictionary,
    matched_learned_words: Vec<MatchedLearnedWord<'a>>,
    correction_edit_penalty_q16: i32,
    edges_by_start: &mut [Vec<BeamEdge<'a>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let mut drafts_by_start: Vec<Vec<(SegmentEdge, Vec<&'a LearnedWord>)>> =
        vec![Vec::new(); edges_by_start.len()];
    for (learned, reading, matches) in matched_learned_words {
        for matched in matches {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(edges) = drafts_by_start.get_mut(matched.start) else {
                continue;
            };
            let kind = if matched.is_partial {
                SegmentKind::Partial
            } else {
                SegmentKind::Exact
            };
            let penalty_q16 = matched.match_penalty.saturating_add(
                i32::from(matched.correction_syllables).saturating_mul(correction_edit_penalty_q16),
            );
            if let Some((_, words)) = edges.iter_mut().find(|(edge, _)| {
                edge.start == matched.start
                    && edge.end == matched.end
                    && edge.owned_parts() == Some((learned.code.as_str(), Some(reading)))
                    && edge.kind == kind
                    && edge.penalty_q16 == penalty_q16
                    && edge.correction_edits == matched.correction_edits
            }) {
                if !words.iter().any(|existing_word| {
                    existing_word.text == learned.text && existing_word.reading == learned.reading
                }) {
                    words.push(learned);
                }
            } else {
                let edge = SegmentEdge {
                    start: matched.start,
                    end: matched.end,
                    payload: EdgePayload::Owned {
                        code: learned.code.clone(),
                        reading: Some(reading.to_vec()),
                    },
                    kind,
                    penalty_q16,
                    correction_edits: matched.correction_edits,
                    correction_syllables: matched.correction_syllables,
                    is_abbreviation: !matched.is_partial && matched.used_abbreviation,
                    penalize_embedded_ascii: false,
                };
                edges.push((edge, vec![learned]));
            }
        }
    }
    let mut buckets = HashMap::<(String, Option<Vec<String>>), Arc<LearnedBucket<'a>>>::new();
    for (target_edges, drafts) in edges_by_start.iter_mut().zip(drafts_by_start) {
        for (edge, words) in drafts {
            let key = {
                let (code, reading) = edge.owned_parts().expect("learned draft edge owns text");
                (code.to_owned(), reading.map(ToOwned::to_owned))
            };
            let learned_bucket = match buckets.get(&key) {
                Some(existing) if same_learned_words(&existing.words, &words) => {
                    Arc::clone(existing)
                }
                Some(_) => LearnedBucket::new(words),
                None => {
                    let bucket = LearnedBucket::new(words);
                    buckets.insert(key, Arc::clone(&bucket));
                    bucket
                }
            };
            if let Some(existing) = target_edges.iter_mut().find(|existing| {
                existing.edge.start == edge.start
                    && existing.edge.end == edge.end
                    && existing.edge.same_code_and_reading(&edge, dictionary)
                    && existing.edge.kind == edge.kind
                    && existing.edge.penalty_q16 == edge.penalty_q16
                    && existing.edge.correction_edits == edge.correction_edits
            }) {
                existing.learned_bucket = Some(learned_bucket);
            } else {
                let shared_code = Arc::from(edge.code_str(dictionary));
                target_edges.push(BeamEdge {
                    edge,
                    learned_bucket: Some(learned_bucket),
                    shared_code,
                });
            }
        }
    }
    Some(())
}

fn same_learned_words(left: &[&LearnedWord], right: &[&LearnedWord]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            std::ptr::eq(*a, *b) || (a.text == b.text && a.code == b.code && a.reading == b.reading)
        })
}

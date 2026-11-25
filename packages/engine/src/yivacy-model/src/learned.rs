//! User-learned word edges merged into the decoding graph.

use super::analysis::{EdgePayload, SegmentEdge, SegmentationAnalysis};
use super::scoring::{BeamEntry, PreparedBeamBucket, PreparedEntryMetadata};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{PinyinGraph, PinyinGraphMatch, ReadingTrie, TrieSearchScratch};
use yivacy_rules::decoder_defaults;
use yivacy_types::{
    is_cancelled, ContextScoreSnapshot, LearnedWord, LearnedWordLayer, SegmentKind,
};

/// True for an exact single-syllable edge without correction edits.
fn is_single_syllable_exact(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact && edge.correction_edits == 0 && edge.syllable_len() == Some(1)
}

pub(super) fn suppress_redundant_beam_abbreviations(edges_by_start: &mut [Vec<BeamEdge<'_>>]) {
    for edges in edges_by_start {
        let has_full_spelling = edges
            .iter()
            .any(|edge| is_single_syllable_exact(&edge.edge) && edge.edge.penalty_q16 == 0);
        if has_full_spelling {
            edges.retain(|edge| {
                !(is_single_syllable_exact(&edge.edge) && edge.edge.is_abbreviation)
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
}

pub(super) struct PreparedBeamEdgeData<'a> {
    pub(super) dictionary_entries: PreparedBeamBucket<'a>,
    pub(super) learned_metadata: Vec<Arc<PreparedEntryMetadata>>,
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

struct LayerTrie<'a>(&'a dyn LearnedWordLayer);

impl ReadingTrie for LayerTrie<'_> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn root(&self) -> usize {
        self.0.root()
    }

    fn child(&self, node: usize, syllable: &str) -> Option<usize> {
        self.0.child(node, syllable)
    }

    fn non_pinyin_children(&self, node: usize) -> &[(String, usize)] {
        self.0.non_pinyin_children(node)
    }

    fn group_index(&self, node: usize) -> Option<usize> {
        self.0.group_index(node)
    }

    fn subtree_max_priority(&self, node: usize) -> i32 {
        self.0.subtree_max_preference_q16(node)
    }
}

fn collect_index_matches(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    layer: &dyn LearnedWordLayer,
    correction_edit_penalty_q16: i32,
    scratch: &mut TrieSearchScratch,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<(usize, Vec<PinyinGraphMatch>)>> {
    if layer.is_empty() {
        return Some(Vec::new());
    }
    let trie = LayerTrie(layer);
    let max_states = decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START;
    graph.match_reading_trie(&trie, 0, 0, max_states, scratch, || {
        is_cancelled(cancellation)
    })?;
    let mut by_group = HashMap::<usize, Vec<PinyinGraphMatch>>::new();
    for (group_index, matched) in scratch.drain_matches() {
        by_group.entry(group_index).or_default().push(matched);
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
        corr_graph.match_reading_trie(
            &trie,
            1,
            corr_graph.max_correction_edits(),
            max_states,
            scratch,
            || is_cancelled(cancellation),
        )?;
        let mut corr_by_group = HashMap::<usize, Vec<PinyinGraphMatch>>::new();
        for (group_index, matched) in scratch.drain_matches() {
            corr_by_group.entry(group_index).or_default().push(matched);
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
    user_context: &'a dyn ContextScoreSnapshot,
    edges_by_start: &mut [Vec<BeamEdge<'a>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let graph = &analysis.pinyin_graph;
    let correction_graph = analysis.correction_graph.as_ref();
    let correction_edit_penalty_q16 = analysis.correction_edit_penalty_q16();
    if graph.input_len() == 0 {
        return Some(());
    }
    let matched_learned_words = collect_matched_learned_words(
        graph,
        correction_graph,
        user_context,
        correction_edit_penalty_q16,
        cancellation,
    )?;
    if matched_learned_words.is_empty() {
        return Some(());
    }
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
    user_context: &'a dyn ContextScoreSnapshot,
    correction_edit_penalty_q16: i32,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<MatchedLearnedWord<'a>>> {
    let mut scratch = TrieSearchScratch::default();
    let mut matched_learned_words = Vec::<MatchedLearnedWord<'a>>::with_capacity(
        decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH,
    );
    let mut prior_seen = HashSet::<(&'a str, &'a str)>::new();
    let mut layer_seen = Vec::<(&'a str, &'a str)>::new();
    let mut cancelled = false;

    user_context.for_each_learned_word_layer(&mut |layer| {
        if cancelled || layer.is_empty() {
            return;
        }
        let Some(index_matches) = collect_index_matches(
            graph,
            correction_graph,
            layer,
            correction_edit_penalty_q16,
            &mut scratch,
            cancellation,
        ) else {
            cancelled = true;
            return;
        };
        layer_seen.clear();
        for (group_index, matches) in index_matches {
            let Some(group) = layer.group(group_index) else {
                continue;
            };
            for learned in group
                .words
                .iter()
                .take(decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH)
            {
                let key = (learned.code.as_str(), learned.text.as_str());
                if prior_seen.contains(&key) {
                    continue;
                }
                layer_seen.push(key);
                retain_learned_match(
                    &mut matched_learned_words,
                    learned,
                    &group.reading,
                    &matches,
                );
            }
        }
        prior_seen.extend(layer_seen.drain(..));
    });

    if cancelled {
        return None;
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
                target_edges.push(BeamEdge {
                    edge,
                    learned_bucket: Some(learned_bucket),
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

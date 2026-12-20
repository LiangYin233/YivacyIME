//! User-learned word edges merged into the decoding graph.

use crate::analysis::{EdgePayload, OwnedEdgePayload, SegmentEdge, SegmentationAnalysis};
use crate::scoring::{BeamEntry, PreparedBeamBucket, PreparedEntryMetadata};
use rustc_hash::FxHashMap as HashMap;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{PinyinGraph, PinyinGraphMatch, ReadingTrie, TrieSearchScratch};
use yivacy_rules::decoder_defaults;
use yivacy_types::{is_cancelled, ContextScoreSnapshot, LearnedWord, SegmentKind};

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

/// Immutable beam-search edge specification after graph construction completes.
pub(super) struct BeamEdge<'a> {
    pub(super) edge: SegmentEdge,
    pub(super) learned_bucket: Option<Arc<[&'a LearnedWord]>>,
    pub(super) length_changing_correction: bool,
}

pub(super) struct PreparedBeamEdgeData {
    pub(super) dictionary_entries: PreparedBeamBucket,
    pub(super) learned_metadata: Vec<Arc<PreparedEntryMetadata>>,
}

impl PreparedBeamEdgeData {
    pub(super) fn dictionary_bucket_identity(&self) -> usize {
        Arc::as_ptr(&self.dictionary_entries) as *const () as usize
    }

    pub(super) fn learned_bucket_identity(beam_edge: &BeamEdge<'_>) -> Option<usize> {
        beam_edge
            .learned_bucket
            .as_ref()
            .map(|bucket| Arc::as_ptr(bucket) as *const () as usize)
    }

    pub(super) fn row_count(&self, beam_edge: &BeamEdge<'_>) -> usize {
        self.dictionary_entries.entries.len()
            + beam_edge
                .learned_bucket
                .as_ref()
                .map_or(0, |bucket| bucket.len())
    }

    pub(super) fn dictionary_sorted_by_static_score(&self) -> bool {
        self.dictionary_entries.sorted_by_static_score
    }

    pub(super) fn prepared_entries<'edge, 'dictionary, 'user, 'data>(
        &'edge self,
        beam_edge: &'edge BeamEdge<'user>,
        dictionary: &'dictionary MemoryDictionary,
    ) -> impl Iterator<Item = (BeamEntry<'data>, &'edge PreparedEntryMetadata)>
           + use<'edge, 'dictionary, 'user, 'data>
    where
        'dictionary: 'data,
        'user: 'data,
    {
        self.dictionary_entries
            .entries
            .iter()
            .map(move |row| {
                (
                    BeamEntry::Image(dictionary.entry_view(row.key_id, row.row_id)),
                    &row.metadata,
                )
            })
            .chain(
                beam_edge
                    .learned_bucket
                    .iter()
                    .flat_map(|bucket| bucket.iter())
                    .zip(&self.learned_metadata)
                    .map(|(&word, metadata)| (BeamEntry::Learned(word), metadata.as_ref())),
            )
    }

    pub(super) fn prepared_metadata(&self) -> impl Iterator<Item = &PreparedEntryMetadata> {
        self.dictionary_entries
            .entries
            .iter()
            .map(|row| &row.metadata)
            .chain(self.learned_metadata.iter().map(Arc::as_ref))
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

fn group_matches(
    scratch: &mut TrieSearchScratch,
    sort: impl Fn(&mut [PinyinGraphMatch]),
) -> HashMap<usize, Vec<PinyinGraphMatch>> {
    let mut by_group = HashMap::<usize, Vec<PinyinGraphMatch>>::default();
    for (group_index, matched) in scratch.drain_matches() {
        by_group.entry(group_index).or_default().push(matched);
    }
    for matches in by_group.values_mut() {
        sort(matches);
        let mut counts = BTreeMap::<usize, usize>::new();
        matches.retain(|matched| {
            let count = counts.entry(matched.start).or_insert(0);
            let keep = *count < decoder_defaults::LEARNED_MATCHES_PER_START;
            *count += usize::from(keep);
            keep
        });
    }

    by_group
}

fn collect_index_matches(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    trie: &dyn ReadingTrie,
    correction_edit_penalty_q16: i32,
    scratch: &mut TrieSearchScratch,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<(usize, Vec<PinyinGraphMatch>)>> {
    if trie.is_empty() {
        return Some(Vec::new());
    }
    let max_states = decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START;
    graph.match_reading_trie(trie, 0, 0, max_states, scratch, || {
        is_cancelled(cancellation)
    })?;
    let mut by_group = group_matches(scratch, |matches| {
        matches.sort_by(|left, right| {
            left.match_penalty
                .cmp(&right.match_penalty)
                .then_with(|| left.correction_edits.cmp(&right.correction_edits))
                .then_with(|| right.end.cmp(&left.end))
                .then_with(|| left.start.cmp(&right.start))
                .then_with(|| left.is_partial.cmp(&right.is_partial))
        })
    });
    if let Some(corr_graph) = correction_graph {
        corr_graph.match_reading_trie(
            trie,
            1,
            corr_graph.max_correction_edits(),
            max_states,
            scratch,
            || is_cancelled(cancellation),
        )?;
        let corr_by_group = group_matches(scratch, |corrected| {
            corrected.sort_by_key(|matched| {
                matched.match_penalty.saturating_add(
                    i32::from(matched.correction_syllables)
                        .saturating_mul(correction_edit_penalty_q16),
                )
            });
        });
        for (group_index, corrected) in corr_by_group {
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
    let Some(layer) = user_context
        .learned_word_layer()
        .filter(|layer| !layer.reading_trie().is_empty())
    else {
        return Some(Vec::new());
    };
    let mut scratch = TrieSearchScratch::default();
    let index_matches = collect_index_matches(
        graph,
        correction_graph,
        layer.reading_trie(),
        correction_edit_penalty_q16,
        &mut scratch,
        cancellation,
    )?;
    let mut matched_learned_words = Vec::<MatchedLearnedWord<'a>>::with_capacity(
        decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH,
    );
    for (group_index, matches) in index_matches {
        let Some(group) = layer.group(group_index) else {
            continue;
        };
        for learned in group
            .words
            .iter()
            .take(decoder_defaults::MAX_LEARNED_WORDS_PER_SEARCH)
        {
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

fn same_beam_edge_key(
    edge: &SegmentEdge,
    start: usize,
    end: usize,
    kind: SegmentKind,
    penalty_q16: i32,
    correction_edits: u8,
) -> bool {
    edge.start == start
        && edge.end == end
        && edge.kind == kind
        && edge.penalty_q16 == penalty_q16
        && edge.correction_edits == correction_edits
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
                same_beam_edge_key(
                    edge,
                    matched.start,
                    matched.end,
                    kind,
                    penalty_q16,
                    matched.correction_edits,
                ) && edge.owned_parts() == Some((learned.code.as_str(), reading))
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
                    payload: EdgePayload::Owned(Arc::new(OwnedEdgePayload {
                        code: learned.code.as_str().into(),
                        reading: reading.to_vec().into_boxed_slice(),
                    })),
                    kind,
                    penalty_q16,
                    correction_edits: matched.correction_edits,
                    correction_syllables: matched.correction_syllables,
                    is_abbreviation: !matched.is_partial && matched.used_abbreviation,
                    is_fuzzy: false,
                    penalize_embedded_ascii: false,
                    reserve_embedded_ascii: false,
                };
                edges.push((edge, vec![learned]));
            }
        }
    }
    let mut buckets = HashMap::<(String, Vec<String>), Arc<[&'a LearnedWord]>>::default();
    for (target_edges, drafts) in edges_by_start.iter_mut().zip(drafts_by_start) {
        for (edge, words) in drafts {
            let key = {
                let (code, reading) = edge.owned_parts().expect("learned draft edge owns text");
                (code.to_owned(), reading.to_vec())
            };
            let learned_bucket = match buckets.get(&key) {
                Some(existing) if same_learned_words(existing, &words) => Arc::clone(existing),
                Some(_) => Arc::from(words),
                None => {
                    let bucket: Arc<[&'a LearnedWord]> = Arc::from(words);
                    buckets.insert(key, Arc::clone(&bucket));
                    bucket
                }
            };
            if let Some(existing) = target_edges.iter_mut().find(|existing| {
                same_beam_edge_key(
                    &existing.edge,
                    edge.start,
                    edge.end,
                    edge.kind,
                    edge.penalty_q16,
                    edge.correction_edits,
                ) && existing.edge.same_code_and_reading(&edge, dictionary)
            }) {
                existing.learned_bucket = Some(learned_bucket);
            } else {
                target_edges.push(BeamEdge {
                    length_changing_correction: edge.correction_edits > 0
                        && edge.syllable_len().is_some_and(|syllables| syllables >= 2)
                        && edge.code_str(dictionary).chars().count()
                            != edge.end.saturating_sub(edge.start),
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

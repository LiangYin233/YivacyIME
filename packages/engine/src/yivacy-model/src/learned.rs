//! User-learned word edges merged into the decoding graph.

use super::analysis::{edge_order, SegmentEdge};
use super::scoring::{BeamEntry, PreparedBeamBucket, PreparedEntryMetadata};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_pinyin::PinyinGraph;

use yivacy_types::{is_cancelled, LearnedWord, SegmentKind};

/// True for an exact single-syllable edge without correction edits.
fn is_single_syllable_exact(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && edge
            .reading
            .as_ref()
            .is_some_and(|reading| reading.len() == 1)
}

pub(super) fn suppress_redundant_beam_abbreviations(edges_by_start: &mut [Vec<BeamEdge<'_>>]) {
    for edges in edges_by_start {
        let has_full_spelling = edges
            .iter()
            .any(|edge| is_single_syllable_exact(&edge.edge) && edge.edge.penalty_q16 == 0);
        if has_full_spelling {
            edges.retain(|edge| {
                !(is_single_syllable_exact(&edge.edge) && edge.edge.penalty_q16 > 0)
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

/// Staging edge used while building the search graph before learned buckets are shared.
pub(super) struct LearnedEdgeDraft<'a> {
    pub(super) edge: SegmentEdge,
    pub(super) learned_words: Vec<&'a LearnedWord>,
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

    pub(super) fn last_dictionary_base_score(self) -> Option<i32> {
        self.dictionary_entries
            .entries
            .last()
            .map(|row| row.metadata.score_q16())
    }

    pub(super) fn prepared_entries(
        self,
    ) -> impl Iterator<Item = (BeamEntry<'edge>, &'edge PreparedEntryMetadata)>
    where
        'dictionary: 'edge,
        'user: 'edge,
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
                    .map(|(word, metadata)| (BeamEntry::Learned(word), metadata.as_ref())),
            )
    }
}

type MatchedLearnedWord<'a> = (
    &'a LearnedWord,
    &'a [String],
    Vec<yivacy_pinyin::PinyinGraphMatch>,
);

fn retain_learned_match<'a>(
    parameters: &yivacy_rules::EngineParameters,
    matched_learned_words: &mut Vec<MatchedLearnedWord<'a>>,
    learned: &'a LearnedWord,
    reading: &'a [String],
    matches: &[yivacy_pinyin::PinyinGraphMatch],
) {
    let insertion = matched_learned_words
        .binary_search_by(|(left, _, _)| left.preference_order(learned))
        .unwrap_or_else(|insertion| insertion);
    if insertion >= parameters.decoder.max_learned_words_per_search {
        return;
    }
    matched_learned_words.insert(insertion, (learned, reading, matches.to_vec()));
    if matched_learned_words.len() > parameters.decoder.max_learned_words_per_search {
        matched_learned_words.pop();
    }
}

fn learned_matches(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    reading: &[String],
    parameters: &yivacy_rules::EngineParameters,
    correction_edit_penalty_q16: i32,
) -> Vec<yivacy_pinyin::PinyinGraphMatch> {
    let mut matches = graph.matches_reading_covering_starts(
        reading,
        0,
        parameters.decoder.max_pinyin_graph_states_per_start,
        parameters.decoder.learned_matches_per_start,
    );
    if let Some(graph) = correction_graph {
        let mut corrected = graph.matches_reading(
            reading,
            graph.max_correction_edits(),
            parameters.decoder.max_pinyin_graph_states_per_start,
            usize::MAX,
        );
        corrected.retain(|matched| matched.correction_edits > 0);
        corrected.sort_by_key(|matched| {
            matched.match_penalty.saturating_add(
                i32::from(matched.correction_syllables).saturating_mul(correction_edit_penalty_q16),
            )
        });
        let mut starts = std::collections::BTreeMap::<usize, usize>::new();
        matches.extend(corrected.into_iter().filter(|matched| {
            let count = starts.entry(matched.start).or_default();
            let keep = *count < parameters.decoder.learned_matches_per_start;
            *count += usize::from(keep);
            keep
        }));
    }
    matches
}

pub(super) fn add_learned_edges<'a>(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    learned_index: &'a yivacy_types::LearnedWordIndex,
    parameters: &yivacy_rules::EngineParameters,
    correction_edit_penalty_q16: i32,
    edges_by_start: &mut [Vec<LearnedEdgeDraft<'a>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    if graph.input_len() == 0 || learned_index.is_empty() {
        return Some(());
    }
    let matched_learned_words = collect_matched_learned_words(
        graph,
        correction_graph,
        learned_index,
        parameters,
        correction_edit_penalty_q16,
        cancellation,
    )?;
    emit_learned_edges(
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
    learned_index: &'a yivacy_types::LearnedWordIndex,
    parameters: &yivacy_rules::EngineParameters,
    correction_edit_penalty_q16: i32,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<MatchedLearnedWord<'a>>> {
    let mut possible_first_syllables = BTreeSet::new();
    for matching_graph in std::iter::once(graph).chain(correction_graph) {
        for position in 0..matching_graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            possible_first_syllables.extend(
                matching_graph
                    .matching_edges_from(position)
                    .filter_map(|edge| edge.syllable.as_deref()),
            );
        }
    }
    for token in learned_index.non_pinyin_first_tokens() {
        if is_cancelled(cancellation) {
            return None;
        }
        if graph.has_literal_token_match(token) {
            possible_first_syllables.insert(token.as_str());
        }
    }
    let mut matched_learned_words = Vec::<MatchedLearnedWord<'a>>::with_capacity(
        parameters.decoder.max_learned_words_per_search,
    );
    for first_syllable in &possible_first_syllables {
        for group in learned_index.groups_for_first_syllable(first_syllable) {
            if is_cancelled(cancellation) {
                return None;
            }
            let matches = learned_matches(
                graph,
                correction_graph,
                &group.reading,
                parameters,
                correction_edit_penalty_q16,
            );
            if matches.is_empty() {
                continue;
            }
            for learned in group
                .words
                .iter()
                .take(parameters.decoder.max_learned_words_per_search)
            {
                retain_learned_match(
                    parameters,
                    &mut matched_learned_words,
                    learned,
                    &group.reading,
                    &matches,
                );
            }
        }
    }
    Some(matched_learned_words)
}

/// Emits one beam edge per matched position and merges duplicate learned rows.
fn emit_learned_edges<'a>(
    matched_learned_words: Vec<MatchedLearnedWord<'a>>,
    correction_edit_penalty_q16: i32,
    edges_by_start: &mut [Vec<LearnedEdgeDraft<'a>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    for (learned, reading, matches) in matched_learned_words {
        for matched in matches {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(edges) = edges_by_start.get_mut(matched.start) else {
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
            if let Some(existing) = edges.iter_mut().find(|existing| {
                existing.edge.start == matched.start
                    && existing.edge.end == matched.end
                    && existing.edge.code == learned.code
                    && existing.edge.reading.as_deref() == Some(reading)
                    && existing.edge.kind == kind
                    && existing.edge.penalty_q16 == penalty_q16
                    && existing.edge.correction_edits == matched.correction_edits
            }) {
                if !existing.learned_words.iter().any(|existing_word| {
                    existing_word.text == learned.text && existing_word.reading == learned.reading
                }) {
                    existing.learned_words.push(learned);
                }
            } else {
                let edge = SegmentEdge {
                    start: matched.start,
                    end: matched.end,
                    key_id: None,
                    code: learned.code.clone(),
                    reading: Some(reading.to_vec()),
                    kind,
                    penalty_q16,
                    correction_edits: matched.correction_edits,
                    correction_syllables: matched.correction_syllables,
                    penalize_embedded_ascii: false,
                };
                let shared_code = Arc::from(edge.code.as_str());
                edges.push(LearnedEdgeDraft {
                    edge,
                    learned_words: vec![learned],
                    shared_code,
                });
            }
        }
    }
    for edges in edges_by_start {
        edges.sort_by(|left, right| edge_order(&left.edge, &right.edge));
    }
    Some(())
}

fn same_learned_words(left: &[&LearnedWord], right: &[&LearnedWord]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            std::ptr::eq(*a, *b) || (a.text == b.text && a.code == b.code && a.reading == b.reading)
        })
}

pub(super) fn share_learned_buckets(
    drafts: Vec<Vec<LearnedEdgeDraft<'_>>>,
) -> Vec<Vec<BeamEdge<'_>>> {
    let mut buckets = HashMap::<(String, Option<Vec<String>>), Arc<LearnedBucket<'_>>>::new();
    drafts
        .into_iter()
        .map(|edges| {
            edges
                .into_iter()
                .map(|draft| {
                    let learned_bucket = (!draft.learned_words.is_empty()).then(|| {
                        let key = (draft.edge.code.clone(), draft.edge.reading.clone());
                        match buckets.get(&key) {
                            Some(existing)
                                if same_learned_words(&existing.words, &draft.learned_words) =>
                            {
                                Arc::clone(existing)
                            }
                            Some(_) => {
                                // Distinct row sets require distinct scoring-cache identities.
                                LearnedBucket::new(draft.learned_words)
                            }
                            None => {
                                let bucket = LearnedBucket::new(draft.learned_words);
                                buckets.insert(key, Arc::clone(&bucket));
                                bucket
                            }
                        }
                    });
                    BeamEdge {
                        edge: draft.edge,
                        learned_bucket,
                        shared_code: draft.shared_code,
                    }
                })
                .collect()
        })
        .collect()
}

//! User-learned word edges merged into the decoding graph.

use super::analysis::{edge_order, is_cancelled, SegmentEdge};
use super::beam_scoring::PreparedEntryMetadata;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use yivacy_dict::{new_entry_owner_id, DictionaryEntryView, EntryIdentity};
use yivacy_pinyin::PinyinGraph;

use yivacy_types::SegmentKind;

/// True for an exact single-syllable edge without correction edits.
fn is_single_syllable_exact(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && edge
            .reading
            .as_ref()
            .is_some_and(|reading| reading.len() == 1)
}

pub(super) fn suppress_redundant_beam_abbreviations(edges_by_start: &mut [Vec<BeamEdge>]) {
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

pub(super) struct LearnedBucket {
    owner_id: u64,
    entries: Box<[yivacy_dict::DictionaryEntry]>,
}

impl LearnedBucket {
    pub(super) fn new(entries: Vec<yivacy_dict::DictionaryEntry>) -> Arc<Self> {
        Arc::new(Self {
            owner_id: new_entry_owner_id(),
            entries: entries.into_boxed_slice(),
        })
    }

    /// Shares one allocation across edges that have no learned rows.
    pub(super) fn empty() -> Arc<Self> {
        static EMPTY: OnceLock<Arc<LearnedBucket>> = OnceLock::new();
        EMPTY.get_or_init(|| Self::new(Vec::new())).clone()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = DictionaryEntryView<'_>> {
        self.entries.iter().enumerate().map(|(row_id, entry)| {
            entry.view(EntryIdentity {
                owner_id: self.owner_id,
                row_id: row_id as u32,
            })
        })
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Immutable beam-search edge specification after graph construction completes.
pub(super) struct BeamEdge {
    pub(super) edge: SegmentEdge,
    pub(super) learned_bucket: Arc<LearnedBucket>,
    pub(super) shared_code: Arc<str>,
}

/// Staging edge used while building the search graph before learned buckets are shared.
pub(super) struct LearnedEdgeDraft {
    pub(super) edge: SegmentEdge,
    pub(super) learned_entries: Vec<yivacy_dict::DictionaryEntry>,
    pub(super) shared_code: Arc<str>,
}

pub(super) struct PreparedBeamEdgeData<'a> {
    pub(super) dictionary_entries: Arc<[PreparedBeamEntry<'a>]>,
    pub(super) learned_metadata: Vec<Arc<PreparedEntryMetadata>>,
}

#[derive(Clone, Copy)]
pub(super) struct BeamEdgeView<'edge, 'dictionary> {
    pub(super) beam_edge: &'edge BeamEdge,
    pub(super) dictionary_entries: &'edge Arc<[PreparedBeamEntry<'dictionary>]>,
    pub(super) learned_metadata: &'edge [Arc<PreparedEntryMetadata>],
}

pub(super) struct PreparedBeamEntry<'a> {
    pub(super) entry: DictionaryEntryView<'a>,
    pub(super) metadata: Arc<PreparedEntryMetadata>,
}

impl<'edge, 'dictionary> BeamEdgeView<'edge, 'dictionary> {
    pub(super) fn edge(self) -> &'edge SegmentEdge {
        &self.beam_edge.edge
    }

    pub(super) fn dictionary_bucket_identity(self) -> usize {
        Arc::as_ptr(self.dictionary_entries) as *const () as usize
    }

    pub(super) fn learned_bucket_identity(self) -> Option<usize> {
        (!self.beam_edge.learned_bucket.is_empty())
            .then_some(Arc::as_ptr(&self.beam_edge.learned_bucket) as *const () as usize)
    }

    pub(super) fn row_count(self) -> usize {
        self.dictionary_entries.len() + self.beam_edge.learned_bucket.len()
    }

    pub(super) fn prepared_entries(
        self,
    ) -> impl Iterator<Item = (DictionaryEntryView<'edge>, &'edge PreparedEntryMetadata)>
    where
        'dictionary: 'edge,
    {
        self.dictionary_entries
            .iter()
            .map(|row| (row.entry, row.metadata.as_ref()))
            .chain(
                self.beam_edge
                    .learned_bucket
                    .iter()
                    .zip(self.learned_metadata)
                    .map(|(entry, metadata)| (entry, metadata.as_ref())),
            )
    }
}

pub(super) type PreparedBeamBucket<'a> = Arc<[PreparedBeamEntry<'a>]>;

type MatchedLearnedWord<'a> = (
    &'a yivacy_types::LearnedWord,
    Vec<String>,
    Vec<yivacy_pinyin::PinyinGraphMatch>,
);

fn retain_learned_match<'a>(
    parameters: &yivacy_rules::EngineParameters,
    matched_learned_words: &mut Vec<MatchedLearnedWord<'a>>,
    learned: &'a yivacy_types::LearnedWord,
    reading: Vec<String>,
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
                i32::from(matched.correction_syllables)
                    .saturating_mul(parameters.ranking.correction_edit_penalty_q16),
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

pub(super) fn add_learned_edges(
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    learned_index: &yivacy_types::LearnedWordIndex,
    parameters: &yivacy_rules::EngineParameters,
    edges_by_start: &mut [Vec<LearnedEdgeDraft>],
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
        cancellation,
    )?;
    emit_learned_edges(
        matched_learned_words,
        parameters,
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
    let mut matched_learned_words = Vec::<MatchedLearnedWord<'a>>::with_capacity(
        parameters.decoder.max_learned_words_per_search,
    );
    for first_syllable in &possible_first_syllables {
        for group in learned_index.groups_for_first_syllable(first_syllable) {
            if is_cancelled(cancellation) {
                return None;
            }
            let matches = learned_matches(graph, correction_graph, &group.reading, parameters);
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
                    group.reading.clone(),
                    &matches,
                );
            }
        }
    }
    Some(matched_learned_words)
}

/// Emits one beam edge per matched position and merges duplicate learned rows.
fn emit_learned_edges(
    matched_learned_words: Vec<MatchedLearnedWord<'_>>,
    parameters: &yivacy_rules::EngineParameters,
    edges_by_start: &mut [Vec<LearnedEdgeDraft>],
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
            let edge = SegmentEdge {
                start: matched.start,
                end: matched.end,
                key_id: None,
                code: learned.code.clone(),
                reading: Some(reading.clone()),
                kind: if matched.is_partial {
                    SegmentKind::Partial
                } else {
                    SegmentKind::Exact
                },
                penalty_q16: matched.match_penalty.saturating_add(
                    i32::from(matched.correction_syllables)
                        .saturating_mul(parameters.ranking.correction_edit_penalty_q16),
                ),
                correction_edits: matched.correction_edits,
                correction_syllables: matched.correction_syllables,
            };
            let learned_entry = yivacy_dict::DictionaryEntry {
                text: learned.text.clone(),
                code: learned.code.clone(),
                syllables: reading.clone(),
                reading_is_authoritative: true,
                weight: 0,
            };
            if let Some(existing) = edges.iter_mut().find(|existing| {
                existing.edge.start == edge.start
                    && existing.edge.end == edge.end
                    && existing.edge.code == edge.code
                    && existing.edge.reading == edge.reading
                    && existing.edge.kind == edge.kind
                    && existing.edge.penalty_q16 == edge.penalty_q16
                    && existing.edge.correction_edits == edge.correction_edits
            }) {
                if !existing.learned_entries.iter().any(|owned_row| {
                    owned_row.text == learned_entry.text
                        && owned_row.syllables == learned_entry.syllables
                }) {
                    existing.learned_entries.push(learned_entry);
                }
            } else {
                let shared_code = Arc::from(edge.code.as_str());
                edges.push(LearnedEdgeDraft {
                    edge,
                    learned_entries: vec![learned_entry],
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

pub(super) fn share_learned_buckets(drafts: Vec<Vec<LearnedEdgeDraft>>) -> Vec<Vec<BeamEdge>> {
    let mut buckets = HashMap::<(String, Option<Vec<String>>), Arc<LearnedBucket>>::new();
    drafts
        .into_iter()
        .map(|edges| {
            edges
                .into_iter()
                .map(|draft| {
                    let learned_bucket = if draft.learned_entries.is_empty() {
                        LearnedBucket::empty()
                    } else {
                        let key = (draft.edge.code.clone(), draft.edge.reading.clone());
                        if let Some(existing) = buckets.get(&key) {
                            if existing.entries.as_ref() == draft.learned_entries.as_slice() {
                                Arc::clone(existing)
                            } else {
                                // Distinct row sets require distinct scoring-cache identities.
                                LearnedBucket::new(draft.learned_entries)
                            }
                        } else {
                            let bucket = LearnedBucket::new(draft.learned_entries);
                            buckets.insert(key, Arc::clone(&bucket));
                            bucket
                        }
                    };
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

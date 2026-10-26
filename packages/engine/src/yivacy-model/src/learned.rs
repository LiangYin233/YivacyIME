//! User-learned word edges merged into the decoding graph.

use super::analysis::{edge_order, is_cancelled, SegmentEdge};
use super::beam_scoring::PreparedEntryMetadata;
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use yivacy_dict::{new_entry_owner_id, DictionaryEntryView, EntryIdentity, MemoryDictionary};
use yivacy_pinyin::PinyinGraph;

use yivacy_types::SegmentKind;

/// Best match kept for each start position of one learned reading.
#[cfg(test)]
pub(super) const LEARNED_MATCHES_PER_START: usize = 1;

pub(super) fn suppress_redundant_beam_abbreviations(edges_by_start: &mut [Vec<BeamEdge<'_>>]) {
    for edges in edges_by_start {
        let has_full_spelling = edges.iter().any(|edge| {
            edge.edge.kind == SegmentKind::Exact
                && edge.edge.correction_edits == 0
                && edge.edge.penalty_q16 == 0
                && edge
                    .edge
                    .reading
                    .as_ref()
                    .is_some_and(|reading| reading.len() == 1)
        });
        if has_full_spelling {
            edges.retain(|edge| {
                !(edge.edge.kind == SegmentKind::Exact
                    && edge.edge.correction_edits == 0
                    && edge.edge.penalty_q16 > 0
                    && edge
                        .edge
                        .reading
                        .as_ref()
                        .is_some_and(|reading| reading.len() == 1))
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

pub(super) struct BeamEdge<'a> {
    pub(super) edge: SegmentEdge,
    // Staging rows collected by `add_learned_edges`; moved into a shared
    // immutable bucket before scoring begins.
    pub(super) learned_entries: Vec<yivacy_dict::DictionaryEntry>,
    pub(super) learned_bucket: Arc<LearnedBucket>,
    pub(super) learned_metadata: Vec<Arc<PreparedEntryMetadata>>,
    pub(super) dictionary_entries: Arc<[PreparedBeamEntry<'a>]>,
    pub(super) shared_code: Arc<str>,
}

pub(super) struct PreparedBeamEntry<'a> {
    pub(super) entry: DictionaryEntryView<'a>,
    pub(super) metadata: Arc<PreparedEntryMetadata>,
}

pub(super) type PreparedBeamBucket<'a> = Arc<[PreparedBeamEntry<'a>]>;

pub(super) fn learned_entry_reading(
    dictionary: &MemoryDictionary,
    learned: &yivacy_types::LearnedWord,
) -> Option<Vec<String>> {
    if !learned.reading.is_empty() {
        return Some(learned.reading.clone());
    }
    let readings: BTreeSet<Vec<String>> = dictionary
        .lookup(&learned.code, usize::MAX)
        .filter(|entry| entry.text() == learned.text && entry.reading_is_authoritative())
        .map(|entry| entry.syllables().map(str::to_owned).collect::<Vec<_>>())
        .collect();
    (readings.len() == 1).then(|| readings.into_iter().next().unwrap_or_default())
}

fn retain_learned_match<'a>(
    parameters: &yivacy_rules::EngineParameters,
    matched_learned_words: &mut Vec<(
        &'a yivacy_types::LearnedWord,
        Vec<String>,
        Vec<yivacy_pinyin::PinyinGraphMatch>,
    )>,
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
) -> Vec<yivacy_pinyin::PinyinGraphMatch> {
    let mut matches = graph.matches_reading_covering_starts(
        reading,
        0,
        graph.parameters().decoder.max_pinyin_graph_states_per_start,
        graph.parameters().decoder.learned_matches_per_start,
    );
    if let Some(graph) = correction_graph {
        let mut corrected = graph.matches_reading(
            reading,
            graph.max_correction_edits(),
            graph.parameters().decoder.max_pinyin_graph_states_per_start,
            usize::MAX,
        );
        corrected.retain(|matched| matched.correction_edits > 0);
        corrected.sort_by_key(|matched| {
            matched.match_penalty.saturating_add(
                i32::from(matched.correction_syllables)
                    .saturating_mul(graph.parameters().ranking.correction_edit_penalty_q16),
            )
        });
        let mut starts = std::collections::BTreeMap::<usize, usize>::new();
        matches.extend(corrected.into_iter().filter(|matched| {
            let count = starts.entry(matched.start).or_default();
            let keep = *count < graph.parameters().decoder.learned_matches_per_start;
            *count += usize::from(keep);
            keep
        }));
    }
    matches
}

pub(super) fn add_learned_edges(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    correction_graph: Option<&PinyinGraph>,
    learned_index: &yivacy_types::LearnedWordIndex,
    edges_by_start: &mut [Vec<BeamEdge<'_>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    if graph.input_len() == 0 || learned_index.is_empty() {
        return Some(());
    }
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
    let mut matched_learned_words =
        Vec::<(
            &yivacy_types::LearnedWord,
            Vec<String>,
            Vec<yivacy_pinyin::PinyinGraphMatch>,
        )>::with_capacity(dictionary.parameters().decoder.max_learned_words_per_search);
    let mut matched_readings = HashMap::<Vec<String>, Vec<yivacy_pinyin::PinyinGraphMatch>>::new();
    for first_syllable in &possible_first_syllables {
        for group in learned_index.groups_for_first_syllable(first_syllable) {
            if is_cancelled(cancellation) {
                return None;
            }
            let matches = learned_matches(graph, correction_graph, &group.reading);
            if matches.is_empty() {
                continue;
            }
            for learned in group
                .words
                .iter()
                .take(dictionary.parameters().decoder.max_learned_words_per_search)
            {
                retain_learned_match(
                    dictionary.parameters(),
                    &mut matched_learned_words,
                    learned,
                    group.reading.clone(),
                    &matches,
                );
            }
        }
    }
    for learned in learned_index.unresolved_legacy() {
        if is_cancelled(cancellation) {
            return None;
        }
        let Some(reading) = learned_entry_reading(dictionary, learned) else {
            continue;
        };
        let matches = matched_readings
            .entry(reading.clone())
            .or_insert_with(|| learned_matches(graph, correction_graph, &reading));
        if !matches.is_empty() {
            retain_learned_match(
                dictionary.parameters(),
                &mut matched_learned_words,
                learned,
                reading,
                matches,
            );
        }
    }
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
                    i32::from(matched.correction_syllables).saturating_mul(
                        dictionary.parameters().ranking.correction_edit_penalty_q16,
                    ),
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
                edges.push(BeamEdge {
                    edge,
                    learned_entries: vec![learned_entry],
                    learned_bucket: LearnedBucket::empty(),
                    learned_metadata: Vec::new(),
                    dictionary_entries: Arc::from([]),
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

pub(super) fn share_learned_buckets(edges_by_start: &mut [Vec<BeamEdge<'_>>]) {
    let mut buckets = HashMap::<(String, Option<Vec<String>>), Arc<LearnedBucket>>::new();
    for edge in edges_by_start.iter_mut().flat_map(|edges| edges.iter_mut()) {
        if edge.learned_entries.is_empty() {
            edge.learned_bucket = LearnedBucket::empty();
            continue;
        }
        let key = (edge.edge.code.clone(), edge.edge.reading.clone());
        let bucket = if let Some(existing) = buckets.get(&key) {
            if existing.entries.as_ref() == edge.learned_entries.as_slice() {
                edge.learned_entries.clear();
                Arc::clone(existing)
            } else {
                // Distinct row sets require distinct scoring-cache identities.
                LearnedBucket::new(std::mem::take(&mut edge.learned_entries))
            }
        } else {
            let bucket: Arc<LearnedBucket> =
                LearnedBucket::new(std::mem::take(&mut edge.learned_entries));
            buckets.insert(key, Arc::clone(&bucket));
            bucket
        };
        edge.learned_bucket = bucket;
    }
}

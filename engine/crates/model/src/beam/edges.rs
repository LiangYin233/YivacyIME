//! Beam-edge graph construction and learned-entry metadata preparation.

use super::learned::{BeamEdge, add_learned_edges};
use crate::analysis::{
    SegmentEdge, SegmentationAnalysis, can_reach_end, edge_order, is_exact_fuzzy_edge,
    is_zero_penalty_full_spelling_edge, lookup_edge_entries, pure_pinyin_full_spelling_ends,
    reachable_from_start,
};
use crate::defaults::decoder_defaults;
use crate::scoring::{
    BeamModelSettings, BeamScoringContext, PreparedEntryCache, PreparedEntryMetadata,
};
use crate::unigram::DictionaryWeightScale;
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::OctagramModel;
use yivacy_types::{ContextScoreSnapshot, LearnedWord, SegmentKind, is_cancelled};

/// Builds the per-position search edges from the analysis graphs.
pub(super) fn build_beam_edges<'user>(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    code_len: usize,
    max_correction_edits: u8,
    scoring: &BeamScoringContext<'user>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Vec<BeamEdge<'user>>>> {
    let full_spelling_coverage = analysis.spelling.is_full();
    let mut edges_by_start: Vec<Vec<BeamEdge<'user>>> = (0..code_len).map(|_| Vec::new()).collect();
    for edge in &analysis.edges {
        if is_cancelled(cancellation) {
            return None;
        }
        if full_spelling_coverage
            && !is_zero_penalty_full_spelling_edge(edge)
            && !is_exact_fuzzy_edge(edge)
            && (!edge.ends_input_with_reading(code_len) || edge.is_abbreviation)
        {
            continue;
        }
        if edge.is_search_edge(code_len) {
            let start = edge.start;
            edges_by_start[start].push(plain_beam_edge(edge.clone(), false));
        }
    }
    if max_correction_edits > 0 {
        let weight_scale = DictionaryWeightScale::new(dictionary);
        let full_spelling_ends = pure_pinyin_full_spelling_ends(
            dictionary,
            code_len,
            edges_by_start.iter().flatten().map(|item| &item.edge),
        );
        let ordinary_reachable =
            reachable_from_start(code_len, &full_spelling_ends, |end| end, |_| true);
        let full_spelling_can_complete =
            can_reach_end(code_len, &full_spelling_ends, |&end| end, |_| true);
        let uncovered_starts: Vec<bool> = (0..code_len)
            .map(|start| {
                ordinary_reachable[start]
                    && (full_spelling_ends[start].is_empty() || !full_spelling_can_complete[start])
            })
            .collect();
        let fragile_positions = &analysis.fragile_positions;
        let touches_fragile = |edge: &SegmentEdge| {
            edge.start < edge.end
                && edge.end <= fragile_positions.len()
                && fragile_positions[edge.start..edge.end]
                    .iter()
                    .any(|&fragile| fragile)
        };
        let mut priority_by_start = vec![[Vec::new(), Vec::new()]; code_len];
        let mut secondary_by_start = vec![[Vec::new(), Vec::new()]; code_len];
        for edge in analysis
            .correction_edges
            .iter()
            .filter(|edge| edge.is_search_edge(code_len))
        {
            if is_cancelled(cancellation) {
                return None;
            }
            let changed = edge.code_str(dictionary).len() != edge.end - edge.start;
            let target = if uncovered_starts[edge.start] || touches_fragile(edge) {
                &mut priority_by_start[edge.start]
            } else {
                &mut secondary_by_start[edge.start]
            };
            target[usize::from(changed)].push(edge);
        }
        for edges in priority_by_start
            .iter_mut()
            .chain(secondary_by_start.iter_mut())
            .flatten()
        {
            edges.sort_by(|left, right| {
                correction_edge_order(dictionary, weight_scale, left, right)
            });
        }
        if !full_spelling_coverage {
            for start in 0..code_len {
                let has_same_length_correction = priority_by_start[start][0]
                    .iter()
                    .chain(secondary_by_start[start][0].iter())
                    .any(|edge| {
                        !edge.is_abbreviation
                            && edge.end - edge.start >= 4
                            && edge.penalty_q16 == analysis.spelling.edit_penalty_q16()
                    });
                if has_same_length_correction {
                    for item in &mut edges_by_start[start] {
                        let edge = &mut item.edge;
                        if edge.is_abbreviation && edge.end == edge.start + 1 {
                            edge.penalty_q16 =
                                edge.penalty_q16.max(analysis.spelling.edit_penalty_q16());
                        }
                    }
                }
            }
        }
        let mut remaining = decoder_defaults::MAX_SEGMENT_EDGES;
        for by_start in [&priority_by_start, &secondary_by_start] {
            let mut active: Vec<_> = by_start
                .iter()
                .flatten()
                .filter(|bucket| !bucket.is_empty())
                .map(Vec::as_slice)
                .collect();
            while remaining > 0 && !active.is_empty() {
                if is_cancelled(cancellation) {
                    return None;
                }
                for bucket in active.iter_mut().take(remaining) {
                    let edge = bucket[0];
                    let length_changing_correction = edge.is_length_changing_correction(dictionary);
                    edges_by_start[edge.start]
                        .push(plain_beam_edge(edge.clone(), length_changing_correction));
                    *bucket = &bucket[1..];
                    remaining -= 1;
                }
                active.retain(|bucket| !bucket.is_empty());
            }
            if remaining == 0 {
                break;
            }
        }
    }
    if let Some(user_context) = scoring.user_context {
        add_learned_edges(
            dictionary,
            analysis,
            user_context,
            &mut edges_by_start,
            cancellation,
        )?;
    }
    for edges in &mut edges_by_start {
        if is_cancelled(cancellation) {
            return None;
        }
        edges.sort_by(|left, right| edge_order(dictionary, &left.edge, &right.edge));
    }
    Some(edges_by_start)
}

/// True for an exact single-syllable edge without correction edits.
fn is_single_syllable_exact(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact && edge.correction_edits == 0 && edge.syllable_len() == Some(1)
}

pub(super) fn suppress_redundant_beam_abbreviations(
    edges_by_start: &mut [Vec<BeamEdge<'_>>],
) -> Vec<u8> {
    // A longer syllable can strand the suffix (wan + pai vs w + anpai).
    // Only prefer it if it can finish within the same remaining edit budget.
    let len = edges_by_start.len();
    let mut min_edits = vec![u8::MAX; len + 1];
    min_edits[len] = 0;
    for (start, edges) in edges_by_start.iter_mut().enumerate().rev() {
        let mut full_edits = u8::MAX;
        for item in edges.iter() {
            let edge = &item.edge;
            let edits = edge.correction_edits.saturating_add(min_edits[edge.end]);
            min_edits[start] = min_edits[start].min(edits);
            if is_single_syllable_exact(edge) && !edge.is_abbreviation && edge.penalty_q16 == 0 {
                full_edits = full_edits.min(edits);
            }
        }
        if full_edits != u8::MAX {
            edges.retain(|item| {
                let edge = &item.edge;
                !edge.is_abbreviation
                    || !is_single_syllable_exact(edge)
                    || min_edits[edge.end] < full_edits
            });
        }
    }
    min_edits
}

fn correction_edge_order(
    dictionary: &MemoryDictionary,
    weight_scale: DictionaryWeightScale,
    left: &SegmentEdge,
    right: &SegmentEdge,
) -> Ordering {
    let utility = |edge: &SegmentEdge| {
        let best_weight = lookup_edge_entries(dictionary, edge, 1)
            .next()
            .map_or(0, |entry| entry.weight());
        i64::from(weight_scale.score_q16(best_weight)).saturating_sub(i64::from(edge.penalty_q16))
    };
    right
        .syllable_len()
        .unwrap_or(0)
        .cmp(&left.syllable_len().unwrap_or(0))
        .then_with(|| utility(right).cmp(&utility(left)))
        .then_with(|| left.penalty_q16.cmp(&right.penalty_q16))
        .then_with(|| edge_order(dictionary, left, right))
}

/// Wraps one analysis edge with no learned words.
fn plain_beam_edge<'a>(edge: SegmentEdge, length_changing_correction: bool) -> BeamEdge<'a> {
    BeamEdge {
        edge,
        learned_bucket: None,
        length_changing_correction,
    }
}

/// Prepares metadata once per distinct learned word referenced by an edge bucket.
pub(super) fn prepare_learned_metadata(
    learned_bucket: Option<&Arc<[&LearnedWord]>>,
    prepared_entries: &mut PreparedEntryCache,
    learned_prepared: &mut HashMap<usize, Arc<PreparedEntryMetadata>>,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> Vec<Arc<PreparedEntryMetadata>> {
    let Some(bucket) = learned_bucket else {
        return Vec::new();
    };
    bucket
        .iter()
        .map(|&word| {
            let key = std::ptr::from_ref(word) as usize;
            if let Some(metadata) = learned_prepared.get(&key) {
                return Arc::clone(metadata);
            }
            let metadata =
                prepared_entries.prepare_learned_word(word, settings, octagram, user_context);
            learned_prepared.insert(key, Arc::clone(&metadata));
            metadata
        })
        .collect()
}

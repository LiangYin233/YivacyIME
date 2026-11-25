//! Pinyin segmentation graph construction and candidate match classification.

use super::weights::{entry_score_q16_with_length_bonus, DictionaryWeightScale};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_pinyin::{default_spelling_rules, PinyinGraph, SpellingRules};
use yivacy_rules::{
    decoder_defaults, default_engine_parameters, ranking_defaults, EngineParameters,
    PinyinParameters,
};

use yivacy_types::{is_cancelled, Segment, SegmentKind, YivacyError};

/// Backing representation of one segmentation edge's key/reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EdgePayload {
    Dictionary {
        key_id: u32,
        authoritative: bool,
        syllable_len: u8,
    },
    Owned {
        code: String,
        reading: Option<Vec<String>>,
    },
}

/// One bounded edge in the input segmentation DAG.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SegmentEdge {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) payload: EdgePayload,
    pub(crate) kind: SegmentKind,
    pub(crate) penalty_q16: i32,
    pub(crate) correction_edits: u8,
    pub(crate) correction_syllables: u8,
    pub(crate) is_abbreviation: bool,
    pub(crate) penalize_embedded_ascii: bool,
}

/// Syllable iterator over either a dictionary key or an owned edge reading.
pub(crate) enum ReadingIter<'a> {
    Dictionary(yivacy_dict::SyllableIter<'a>),
    Owned(std::slice::Iter<'a, String>),
}

impl<'a> Iterator for ReadingIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Dictionary(iter) => iter.next(),
            Self::Owned(iter) => iter.next().map(String::as_str),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Dictionary(iter) => iter.size_hint(),
            Self::Owned(iter) => iter.size_hint(),
        }
    }
}

impl ExactSizeIterator for ReadingIter<'_> {}

impl SegmentEdge {
    /// Dictionary-backed literal-code edge without a reading or correction.
    pub(super) fn dictionary_literal(start: usize, end: usize, key_id: u32) -> Self {
        Self {
            start,
            end,
            payload: EdgePayload::Dictionary {
                key_id,
                authoritative: false,
                syllable_len: 0,
            },
            kind: SegmentKind::Exact,
            penalty_q16: 0,
            correction_edits: 0,
            correction_syllables: 0,
            is_abbreviation: false,
            penalize_embedded_ascii: false,
        }
    }

    /// Owned partial or raw fallback edge without a dictionary key or reading.
    pub(super) fn owned_literal(
        start: usize,
        end: usize,
        code: String,
        kind: SegmentKind,
        penalty_q16: i32,
    ) -> Self {
        Self {
            start,
            end,
            payload: EdgePayload::Owned {
                code,
                reading: None,
            },
            kind,
            penalty_q16,
            correction_edits: 0,
            correction_syllables: 0,
            is_abbreviation: false,
            penalize_embedded_ascii: false,
        }
    }

    pub(crate) fn key_id(&self) -> Option<u32> {
        match self.payload {
            EdgePayload::Dictionary { key_id, .. } => Some(key_id),
            EdgePayload::Owned { .. } => None,
        }
    }

    pub(crate) fn has_reading(&self) -> bool {
        match &self.payload {
            EdgePayload::Dictionary { authoritative, .. } => *authoritative,
            EdgePayload::Owned { reading, .. } => reading.is_some(),
        }
    }

    pub(crate) fn reading_iter<'a>(
        &'a self,
        dictionary: &'a MemoryDictionary,
    ) -> Option<ReadingIter<'a>> {
        match &self.payload {
            EdgePayload::Dictionary {
                key_id,
                authoritative: true,
                ..
            } => Some(ReadingIter::Dictionary(dictionary.key_syllables(*key_id))),
            EdgePayload::Owned {
                reading: Some(syllables),
                ..
            } => Some(ReadingIter::Owned(syllables.iter())),
            _ => None,
        }
    }

    pub(crate) fn syllable_len(&self) -> Option<usize> {
        match &self.payload {
            EdgePayload::Dictionary {
                authoritative: true,
                syllable_len,
                ..
            } => Some(usize::from(*syllable_len)),
            EdgePayload::Owned {
                reading: Some(syllables),
                ..
            } => Some(syllables.len()),
            _ => None,
        }
    }

    pub(crate) fn code_str<'a>(&'a self, dictionary: &'a MemoryDictionary) -> &'a str {
        match &self.payload {
            EdgePayload::Dictionary { key_id, .. } => dictionary.key_code(*key_id),
            EdgePayload::Owned { code, .. } => code.as_str(),
        }
    }

    pub(crate) fn same_code_and_reading(
        &self,
        other: &Self,
        dictionary: &MemoryDictionary,
    ) -> bool {
        match (&self.payload, &other.payload) {
            (
                EdgePayload::Dictionary {
                    key_id: a,
                    authoritative: auth_a,
                    ..
                },
                EdgePayload::Dictionary {
                    key_id: b,
                    authoritative: auth_b,
                    ..
                },
            ) => a == b && auth_a == auth_b,
            _ => {
                self.code_str(dictionary) == other.code_str(dictionary)
                    && compare_edge_readings(dictionary, self, other) == Ordering::Equal
            }
        }
    }

    pub(crate) fn owned_parts(&self) -> Option<(&str, Option<&[String]>)> {
        match &self.payload {
            EdgePayload::Owned { code, reading } => Some((code.as_str(), reading.as_deref())),
            EdgePayload::Dictionary { .. } => None,
        }
    }

    /// True when a partial edge ends this input and carries a reading, so a
    /// decoded path can stop there.
    pub(super) fn ends_input_with_reading(&self, code_len: usize) -> bool {
        self.kind == SegmentKind::Partial && self.has_reading() && self.end == code_len
    }

    /// True when this edge can participate in a decoded path across `code_len`.
    pub(super) fn is_search_edge(&self, code_len: usize) -> bool {
        (self.kind == SegmentKind::Exact || self.ends_input_with_reading(code_len))
            && self.start < code_len
    }
}

/// Marks the positions the input start reaches, walking the edges grouped by
/// their start position.
pub(super) fn reachable_from_start(
    len: usize,
    by_start: &[Vec<usize>],
    end_of: impl Fn(usize) -> usize,
    usable: impl Fn(usize) -> bool,
) -> Vec<bool> {
    let mut reachable = vec![false; len + 1];
    reachable[0] = true;
    for start in 0..len {
        if reachable[start] {
            for &edge in &by_start[start] {
                if usable(edge) {
                    reachable[end_of(edge)] = true;
                }
            }
        }
    }
    reachable
}

/// Marks the positions that still reach the input end, walking the edges
/// grouped by their start position.
pub(super) fn can_reach_end(
    len: usize,
    by_start: &[Vec<usize>],
    end_of: impl Fn(usize) -> usize,
    usable: impl Fn(usize) -> bool,
) -> Vec<bool> {
    let mut can_complete = vec![false; len + 1];
    can_complete[len] = true;
    for start in (0..len).rev() {
        can_complete[start] = by_start[start]
            .iter()
            .any(|&edge| usable(edge) && can_complete[end_of(edge)]);
    }
    can_complete
}

pub(super) fn lookup_edge_entries<'a: 'e, 'e>(
    dictionary: &'a MemoryDictionary,
    edge: &'e SegmentEdge,
    limit: usize,
) -> impl Iterator<Item = DictionaryEntryView<'a>> + 'e {
    let keyed = edge
        .key_id()
        .map(|key_id| dictionary.lookup_key(key_id, limit));
    // `lookup_key` applies the limit itself; literal lookups cap the rows here.
    let literal = edge.owned_parts().map(|(code, reading)| {
        dictionary
            .lookup_edge(code, reading, usize::MAX)
            .take(limit)
    });
    keyed
        .into_iter()
        .flatten()
        .chain(literal.into_iter().flatten())
}

/// Shared segmentation results for one candidate refresh.
///
/// The analysis owns the exact segmentation edges and corrected pinyin edges so
/// all candidate paths in one refresh see the same deterministic spelling graph.
#[derive(Clone, Debug, PartialEq)]
pub struct SegmentationAnalysis {
    dictionary_owner_id: u64,
    parameters: Arc<EngineParameters>,
    pub(super) edges: Vec<SegmentEdge>,
    pub(super) correction_edges: Vec<SegmentEdge>,
    pub(super) full_spelling_coverage: bool,
    pub(super) max_sentence_correction_edits: u8,
    pub(super) pinyin_graph: PinyinGraph,
    pub(super) correction_graph: Option<PinyinGraph>,
    pinyin_match_cache: yivacy_dict::PinyinGraphMatchCache,
    correction_match_caches: [Option<yivacy_dict::PinyinGraphMatchCache>; 2],
}

/// How a candidate covers the current query, independent of display annotations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CandidateMatchKind {
    FullSpelling,
    Abbreviation,
    PrefixCompletion,
    PartialSelection,
}

#[derive(Clone, Copy)]
enum PinyinGraphEdgeMode {
    Exact,
    Corrections {
        max_edits: u8,
        edit_penalty_q16: i32,
    },
}

fn effective_correction_edit_penalty_q16(full_spelling_coverage: bool) -> i32 {
    if full_spelling_coverage {
        ranking_defaults::FULL_SPELLING_CORRECTION_EDIT_PENALTY_Q16
    } else {
        ranking_defaults::CORRECTION_EDIT_PENALTY_Q16
    }
}

impl SegmentationAnalysis {
    /// Builds one bounded analysis using default engine parameters.
    pub fn new(dictionary: &MemoryDictionary, code: &str, max_correction_edits: u8) -> Self {
        Self::new_incremental(
            dictionary,
            code,
            max_correction_edits,
            None,
            Arc::clone(default_engine_parameters()),
            None,
        )
        .expect("analysis without cancellation always completes")
    }

    /// Builds a refresh analysis, reusing safe graph and dictionary-match prefixes.
    pub(crate) fn new_incremental(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
        parameters: Arc<EngineParameters>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Self> {
        Self::new_incremental_with_max_edges(
            dictionary,
            code,
            max_correction_edits,
            previous,
            parameters,
            decoder_defaults::MAX_SEGMENT_EDGES,
            cancellation,
        )
    }

    pub(crate) fn new_incremental_with_max_edges(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
        parameters: Arc<EngineParameters>,
        max_segment_edges: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Self> {
        if is_cancelled(cancellation) {
            return None;
        }
        let dictionary_owner_id = dictionary.owner_id();
        let max_correction_edits =
            max_correction_edits.min(PinyinParameters::CORRECTION_EDIT_LIMIT);
        let previous = previous.filter(|old| {
            old.dictionary_owner_id == dictionary_owner_id
                && (Arc::ptr_eq(&old.parameters, &parameters) || old.parameters == parameters)
        });
        let spelling_rules = previous
            .map(|old| Arc::clone(old.pinyin_graph.rules()))
            .unwrap_or_else(|| {
                let defaults = default_engine_parameters();
                if Arc::ptr_eq(&parameters, defaults) || parameters.as_ref() == defaults.as_ref() {
                    default_spelling_rules()
                } else {
                    Arc::new(SpellingRules::new(&parameters))
                }
            });
        let graph = PinyinGraph::new_incremental_with_rules(
            code,
            0,
            previous.map(|analysis| &analysis.pinyin_graph),
            Arc::clone(&spelling_rules),
        );
        let (edges, full_spelling_coverage, pinyin_match_cache) = segment_edges_inner_with_graph(
            dictionary,
            code,
            &graph,
            max_segment_edges,
            cancellation,
            previous.map(|analysis| &analysis.pinyin_match_cache),
        )?;
        let effective_sentence_edits = if max_correction_edits == 0 {
            0
        } else if full_spelling_coverage {
            max_correction_edits
        } else {
            PinyinParameters::MAX_SENTENCE_CORRECTION_EDITS.max(max_correction_edits)
        };
        let mut correction_match_caches = previous
            .map(|analysis| analysis.correction_match_caches.clone())
            .unwrap_or_default();
        let (correction_graph, correction_edges) = if effective_sentence_edits == 0 {
            correction_match_caches = [None, None];
            (None, Vec::new())
        } else {
            let cache_slot = usize::from(full_spelling_coverage);
            let correction_edit_penalty_q16 =
                effective_correction_edit_penalty_q16(full_spelling_coverage);
            let correction_graph = PinyinGraph::new_incremental_with_rules(
                code,
                max_correction_edits,
                previous.and_then(|analysis| analysis.correction_graph.as_ref()),
                spelling_rules,
            );
            let (mut correction_edges, correction_match_cache) = pinyin_code_edges_with_graph(
                dictionary,
                &correction_graph,
                PinyinGraphEdgeMode::Corrections {
                    max_edits: effective_sentence_edits,
                    edit_penalty_q16: correction_edit_penalty_q16,
                },
                cancellation,
                correction_match_caches[cache_slot].as_ref(),
            )?;
            correction_match_caches[cache_slot] = Some(correction_match_cache);
            append_cross_boundary_transposition_edges(
                dictionary,
                &correction_graph,
                correction_edit_penalty_q16,
                &mut correction_edges,
                cancellation,
            )?;
            (Some(correction_graph), correction_edges)
        };
        Some(Self {
            dictionary_owner_id,
            parameters,
            edges,
            correction_edges,
            full_spelling_coverage,
            max_sentence_correction_edits: effective_sentence_edits,
            pinyin_graph: graph,
            correction_graph,
            pinyin_match_cache,
            correction_match_caches,
        })
    }

    pub(crate) fn assert_dictionary(&self, dictionary: &MemoryDictionary) {
        assert_eq!(
            self.dictionary_owner_id,
            dictionary.owner_id(),
            "SegmentationAnalysis used with a mismatched MemoryDictionary"
        );
    }

    pub(super) fn correction_edit_penalty_q16(&self) -> i32 {
        effective_correction_edit_penalty_q16(self.full_spelling_coverage)
    }

    pub(crate) fn spelling_rules(&self) -> &Arc<SpellingRules> {
        self.pinyin_graph.rules()
    }

    /// Original query analyzed by this object.
    pub(crate) fn code(&self) -> &str {
        self.pinyin_graph.input()
    }
}

pub(super) fn is_zero_penalty_full_spelling_edge(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact && edge.correction_edits == 0 && edge.penalty_q16 == 0
}

fn has_zero_penalty_full_spelling_path(input_len: usize, edges: &[SegmentEdge]) -> bool {
    if input_len == 0 {
        return false;
    }
    let mut ends_by_start = vec![Vec::new(); input_len];
    for edge in edges {
        if is_zero_penalty_full_spelling_edge(edge)
            && edge.start < input_len
            && edge.end > edge.start
            && edge.end <= input_len
        {
            ends_by_start[edge.start].push(edge.end);
        }
    }
    let reachable = reachable_from_start(input_len, &ends_by_start, |end| end, |_| true);
    reachable[input_len]
}

fn is_apostrophe_delimited_edge(chars: &[char], start: usize, end: usize) -> bool {
    (start > 0 && chars[start - 1] == '\'')
        || chars.get(start).copied() == Some('\'')
        || (end > 0 && chars[end - 1] == '\'')
        || chars.get(end).copied() == Some('\'')
}

fn span_covered_by_pinyin(
    pinyin_ends_by_start: &[Vec<usize>],
    start: usize,
    end: usize,
    reachable: &mut [bool],
) -> bool {
    reachable[start..=end].fill(false);
    reachable[start] = true;
    for pos in start..end {
        if reachable[pos] {
            for &next in &pinyin_ends_by_start[pos] {
                if next <= end {
                    reachable[next] = true;
                }
            }
        }
    }
    reachable[end]
}

fn mark_embedded_literal_edges(chars: &[char], edges: &mut [SegmentEdge]) {
    let input_len = chars.len();
    if input_len == 0 {
        return;
    }
    let mut pinyin_ends_by_start = vec![Vec::new(); input_len];
    let mut pinyin_spans = Vec::new();
    for edge in &*edges {
        if edge.has_reading()
            && is_zero_penalty_full_spelling_edge(edge)
            && edge.start < input_len
            && edge.end > edge.start
            && edge.end <= input_len
        {
            pinyin_ends_by_start[edge.start].push(edge.end);
            pinyin_spans.push((edge.start, edge.end));
        }
    }
    let pinyin_full_spelling_coverage =
        reachable_from_start(input_len, &pinyin_ends_by_start, |end| end, |_| true)[input_len];
    let mut reachable = if pinyin_full_spelling_coverage {
        Vec::new()
    } else {
        vec![false; input_len + 1]
    };
    for edge in edges {
        if edge.kind != SegmentKind::Exact
            || edge.has_reading()
            || (edge.start == 0 && edge.end == input_len)
            || is_apostrophe_delimited_edge(chars, edge.start, edge.end)
        {
            continue;
        }
        edge.penalize_embedded_ascii = pinyin_full_spelling_coverage
            || span_covered_by_pinyin(&pinyin_ends_by_start, edge.start, edge.end, &mut reachable)
            || (edge.end == edge.start + 1
                && pinyin_spans
                    .iter()
                    .any(|&(start, end)| start <= edge.start && edge.end <= end));
    }
}

fn collect_literal_and_raw_edges(
    dictionary: &MemoryDictionary,
    chars: &[char],
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    let mut edges = Vec::new();
    for start in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut has_exact_tail = false;
        let mut last_literal_key_id = None;
        let mut key = String::with_capacity(chars.len() - start);
        let mut prefix_bounds = 0..dictionary.key_count();
        for end in (start + 1)..=chars.len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let ch = chars[end - 1];
            if ch == '\'' {
                if let Some(key_id) = last_literal_key_id {
                    has_exact_tail |= end == chars.len();
                    edges.push(SegmentEdge::dictionary_literal(start, end, key_id));
                }
                continue;
            }
            key.push(ch);
            let (exact_range, next_prefix_bounds) =
                dictionary.narrow_code_prefix(prefix_bounds, &key);
            prefix_bounds = next_prefix_bounds;
            let has_any_exact = !exact_range.is_empty();
            let literal_key_id = exact_range
                .into_iter()
                .find(|&key_id| !dictionary.key_is_authoritative(key_id as u32))
                .map(|key_id| key_id as u32);
            if prefix_bounds.is_empty() {
                // No dictionary code can match a longer substring from this
                // start, so stop scanning the remaining suffixes.
                break;
            }
            last_literal_key_id = literal_key_id;
            if has_any_exact {
                has_exact_tail |= end == chars.len();
            }
            if let Some(key_id) = literal_key_id {
                edges.push(SegmentEdge::dictionary_literal(start, end, key_id));
            }
        }

        // Only the suffix at the current input end may be partial. A complete
        // exact edge wins over a prefix edge for the same range.
        if !has_exact_tail && !key.is_empty() && !prefix_bounds.is_empty() {
            edges.push(SegmentEdge::owned_literal(
                start,
                chars.len(),
                key,
                SegmentKind::Partial,
                ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16,
            ));
        }

        // Raw edges preserve coverage and provide the explicit fallback path.
        edges.push(SegmentEdge::owned_literal(
            start,
            start + 1,
            chars[start].to_string(),
            SegmentKind::Raw,
            ranking_defaults::RAW_SEGMENT_PENALTY_Q16,
        ));
    }
    Some(edges)
}

fn apply_segment_edge_budget(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    full_spelling_coverage: bool,
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<SegmentEdge>, bool)> {
    let mut raw_edges = Vec::new();
    let mut ranked_edges = Vec::with_capacity(edges.len());
    for edge in edges {
        if edge.kind == SegmentKind::Raw {
            raw_edges.push(edge);
        } else {
            ranked_edges.push(edge);
        }
    }
    let non_raw_limit = max_segment_edges.saturating_sub(raw_edges.len());
    let mut post_full_spelling = full_spelling_coverage;
    // Raw coverage and an available complete route take priority over the total edge budget.
    // Keep this minimum set even when no budget remains for alternatives.
    if ranked_edges.len() > non_raw_limit {
        ranked_edges = if full_spelling_coverage {
            let (pruned, primary_pruned) = retain_full_spelling_budget(
                dictionary,
                ranked_edges,
                input_len,
                non_raw_limit,
                cancellation,
            )?;
            if primary_pruned {
                post_full_spelling = has_zero_penalty_full_spelling_path(input_len, &pruned);
            }
            pruned
        } else {
            prune_mixed_segment_edges(
                dictionary,
                ranked_edges,
                input_len,
                non_raw_limit,
                cancellation,
            )?
        };
    }
    ranked_edges.extend(raw_edges);
    ranked_edges.sort_by(|left, right| edge_order(dictionary, left, right));
    Some((ranked_edges, post_full_spelling))
}

fn segment_edges_inner_with_graph(
    dictionary: &MemoryDictionary,
    code: &str,
    graph: &PinyinGraph,
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, bool, yivacy_dict::PinyinGraphMatchCache)> {
    if code.is_empty() {
        return Some((
            Vec::new(),
            false,
            yivacy_dict::PinyinGraphMatchCache::default(),
        ));
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let chars: Vec<char> = code.chars().collect();
    let mut edges = collect_literal_and_raw_edges(dictionary, &chars, cancellation)?;
    let (pinyin_edges, pinyin_match_cache) = pinyin_code_edges_with_graph(
        dictionary,
        graph,
        PinyinGraphEdgeMode::Exact,
        cancellation,
        previous_match_cache,
    )?;
    edges.extend(pinyin_edges);
    if is_cancelled(cancellation) {
        return None;
    }
    mark_embedded_literal_edges(&chars, &mut edges);
    edges.retain(|edge| {
        edge.kind != SegmentKind::Exact
            || edge.has_reading()
            || lookup_edge_entries(dictionary, edge, 1).next().is_some()
    });
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(chars.len(), &edges);
    edges.sort_by(|left, right| edge_order(dictionary, left, right));
    let (budgeted, full_spelling_coverage) = apply_segment_edge_budget(
        dictionary,
        edges,
        chars.len(),
        full_spelling_coverage,
        max_segment_edges,
        cancellation,
    )?;
    Some((budgeted, full_spelling_coverage, pinyin_match_cache))
}

/// Keeps all zero-penalty full-spelling edges when they fit, or prunes them
/// by start-position round-robin and static entry score while protecting a
/// complete full-spelling route.
fn retain_full_spelling_budget(
    dictionary: &MemoryDictionary,
    ranked_edges: Vec<SegmentEdge>,
    input_len: usize,
    non_raw_limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<SegmentEdge>, bool)> {
    let (mut primary, secondary): (Vec<_>, Vec<_>) = ranked_edges
        .into_iter()
        .partition(is_zero_penalty_full_spelling_edge);
    if primary.len() <= non_raw_limit {
        let remaining = non_raw_limit - primary.len();
        primary.extend(secondary.into_iter().take(remaining));
        return Some((primary, false));
    }
    let pruned =
        prune_mixed_segment_edges(dictionary, primary, input_len, non_raw_limit, cancellation)?;
    Some((pruned, true))
}

pub(super) fn prune_mixed_segment_edges(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    let mut by_start = vec![Vec::new(); input_len];
    let mut scores = Vec::with_capacity(edges.len());
    let weight_scale = DictionaryWeightScale::new(dictionary);
    for (index, edge) in edges.iter().enumerate() {
        if is_cancelled(cancellation) {
            return None;
        }
        by_start[edge.start].push(index);
        scores.push(
            lookup_edge_entries(dictionary, edge, usize::MAX)
                .map(|entry| {
                    edge_entry_score_q16(weight_scale, edge, entry).saturating_sub(edge.penalty_q16)
                })
                .max()
                .unwrap_or(i32::MIN),
        );
    }
    let reachable = reachable_from_start(
        input_len,
        &by_start,
        |index| edges[index].end,
        |index| edges[index].is_search_edge(input_len),
    );
    let can_complete = can_reach_end(
        input_len,
        &by_start,
        |index| edges[index].end,
        |index| edges[index].is_search_edge(input_len),
    );
    for (start, bucket) in by_start.iter_mut().enumerate() {
        if can_complete[0] {
            bucket.retain(|index| {
                reachable[start]
                    && edges[*index].is_search_edge(input_len)
                    && can_complete[edges[*index].end]
            });
        }
        bucket.sort_by(|left, right| {
            scores[*right]
                .cmp(&scores[*left])
                .then_with(|| edge_order(dictionary, &edges[*left], &edges[*right]))
        });
        // Give different consumed spans a turn before retaining homophonic
        // alternatives for one span at the same input position.
        let mut seen_ends = HashSet::new();
        let (mut spans, alternatives): (Vec<_>, Vec<_>) = bucket
            .drain(..)
            .partition(|index| seen_ends.insert(edges[*index].end));
        spans.extend(alternatives);
        *bucket = spans;
    }
    let mut selected = HashSet::new();
    if can_complete[0] {
        let mut position = 0;
        while position < input_len {
            let index = *by_start[position]
                .first()
                .expect("a completable position has an outgoing edge");
            selected.insert(index);
            position = edges[index].end;
        }
    }
    let mut round = 0;
    loop {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut found = false;
        for bucket in &by_start {
            if selected.len() >= limit {
                break;
            }
            if let Some(index) = bucket.get(round) {
                selected.insert(*index);
                found = true;
            }
        }
        if !found || selected.len() >= limit {
            break;
        }
        round += 1;
    }
    Some(
        edges
            .into_iter()
            .enumerate()
            .filter_map(|(index, edge)| selected.contains(&index).then_some(edge))
            .collect(),
    )
}

fn append_cross_boundary_transposition_edges(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    penalty_q16: i32,
    edges: &mut Vec<SegmentEdge>,
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let mut best_by_key: HashMap<(usize, usize, String), (usize, i32, u8)> = HashMap::new();
    for (index, edge) in edges.iter().enumerate() {
        let key = (edge.start, edge.end, edge.code_str(dictionary).to_owned());
        let score = (edge.penalty_q16, edge.correction_edits);
        best_by_key
            .entry(key)
            .and_modify(|existing| {
                if score < (existing.1, existing.2) {
                    *existing = (index, score.0, score.1);
                }
            })
            .or_insert((index, score.0, score.1));
    }
    for start in 0..graph.input_len() {
        if is_cancelled(cancellation) {
            return None;
        }
        for (end, [first, second]) in graph.cross_boundary_transpositions(start) {
            if is_cancelled(cancellation) {
                return None;
            }
            let code = format!("{first}{second}");
            let key = (start, end, code.clone());
            let existing = best_by_key.get(&key).copied();
            if existing.is_some_and(|(_, pen, edits)| (pen, edits) <= (penalty_q16, 1)) {
                continue;
            }
            let reading = vec![first.to_owned(), second.to_owned()];
            let Some(key_id) = dictionary
                .resolve_edge_key_id(&code, Some(&reading))
                .filter(|&id| dictionary.lookup_key(id, 1).next().is_some())
            else {
                continue;
            };
            let edge = SegmentEdge {
                start,
                end,
                payload: EdgePayload::Dictionary {
                    key_id,
                    authoritative: true,
                    syllable_len: 2,
                },
                kind: SegmentKind::Exact,
                penalty_q16,
                correction_edits: 1,
                correction_syllables: 1,
                is_abbreviation: false,
                penalize_embedded_ascii: false,
            };
            let target_idx = if let Some((idx, _, _)) = existing {
                edges[idx] = edge;
                idx
            } else {
                let idx = edges.len();
                edges.push(edge);
                idx
            };
            best_by_key.insert(key, (target_idx, penalty_q16, 1));
        }
    }
    Some(())
}

fn pinyin_code_edges_with_graph(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    mode: PinyinGraphEdgeMode,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, yivacy_dict::PinyinGraphMatchCache)> {
    if is_cancelled(cancellation) {
        return None;
    }
    let (matches, cache, edit_penalty_q16) = match mode {
        PinyinGraphEdgeMode::Corrections {
            max_edits,
            edit_penalty_q16,
        } => {
            let (matches, cache) = dictionary.correction_codes_matching_pinyin_graph(
                graph,
                max_edits,
                decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START,
                decoder_defaults::MAX_PINYIN_CODE_MATCHES,
                previous_match_cache,
                cancellation,
            )?;
            (matches, cache, edit_penalty_q16)
        }
        PinyinGraphEdgeMode::Exact => {
            let (matches, cache) = dictionary.codes_matching_pinyin_graph(
                graph,
                0,
                decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START,
                decoder_defaults::MAX_PINYIN_CODE_MATCHES,
                previous_match_cache,
                cancellation,
            )?;
            (matches, cache, 0)
        }
    };
    if is_cancelled(cancellation) {
        return None;
    }
    Some((
        matches
            .into_iter()
            .map(|matched| SegmentEdge {
                start: matched.start,
                end: matched.end,
                payload: EdgePayload::Dictionary {
                    key_id: matched.key_id,
                    authoritative: true,
                    syllable_len: u8::try_from(dictionary.key_syllables(matched.key_id).len())
                        .unwrap_or(u8::MAX),
                },
                kind: if matched.is_partial {
                    SegmentKind::Partial
                } else {
                    SegmentKind::Exact
                },
                penalty_q16: i32::from(matched.correction_syllables)
                    .saturating_mul(edit_penalty_q16)
                    .saturating_add(matched.match_penalty),
                correction_edits: matched.correction_edits,
                correction_syllables: matched.correction_syllables,
                is_abbreviation: matched.is_abbreviation,
                penalize_embedded_ascii: false,
            })
            .collect(),
        cache,
    ))
}

/// Selects spelling-valid segments using the same corpus prior and boundary cost
/// as candidate decoding. Raw tails remain available when no dictionary path covers them.
pub(crate) fn best_segments_with_analysis_settings(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    boundary_penalty_units: u8,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    analysis.assert_dictionary(dictionary);
    let Some(segmentation_scores_q16) =
        score_segmentation_edges(dictionary, &analysis.edges, cancellation)
    else {
        return Ok(None);
    };
    let penalty =
        i32::from(boundary_penalty_units.min(ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS))
            .saturating_mul(ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT);
    best_segments_from_edges(
        dictionary,
        analysis.code(),
        &analysis.edges,
        &segmentation_scores_q16,
        penalty,
        cancellation,
    )
}

fn edge_entry_score_q16(
    weight_scale: DictionaryWeightScale,
    edge: &SegmentEdge,
    entry: DictionaryEntryView<'_>,
) -> i32 {
    let ascii_penalty = if edge.penalize_embedded_ascii && entry.text().is_ascii() {
        ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16
    } else {
        0
    };
    entry_score_q16_with_length_bonus(
        entry.weight(),
        entry.text(),
        ranking_defaults::LENGTH_BONUS_PER_CHARACTER_Q16,
        weight_scale,
    )
    .saturating_sub(ascii_penalty)
}

fn score_segmentation_edges(
    dictionary: &MemoryDictionary,
    edges: &[SegmentEdge],
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<i32>> {
    let weight_scale = DictionaryWeightScale::new(dictionary);
    let mut scores = Vec::with_capacity(edges.len());
    for edge in edges {
        if is_cancelled(cancellation) {
            return None;
        }
        let score = lookup_edge_entries(dictionary, edge, decoder_defaults::MAX_EDGE_ENTRIES)
            .map(|entry| edge_entry_score_q16(weight_scale, edge, entry))
            .max()
            .unwrap_or(ranking_defaults::UNKNOWN_CONTEXT_PENALTY_Q16);
        scores.push(score);
    }
    Some(scores)
}

fn best_segments_from_edges(
    dictionary: &MemoryDictionary,
    code: &str,
    edges: &[SegmentEdge],
    edge_scores_q16: &[i32],
    boundary_penalty_q16: i32,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    if code.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let code_len = code.chars().count();
    let mut by_start = vec![Vec::new(); code_len];
    for (edge_index, edge) in edges.iter().enumerate() {
        if edge.start < code_len {
            by_start[edge.start].push(edge_index);
        }
    }
    for values in &mut by_start {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        values.sort_by(|&left, &right| edge_order(dictionary, &edges[left], &edges[right]));
    }

    #[derive(Clone, Copy)]
    struct State {
        cost: i32,
        score_q16: i32,
        edge_count: usize,
        prev_pos: usize,
        edge_index: usize,
    }
    let mut states: Vec<Option<State>> = vec![None; code_len + 1];
    states[0] = Some(State {
        cost: 0,
        score_q16: 0,
        edge_count: 0,
        prev_pos: 0,
        edge_index: 0,
    });
    for start in 0..code_len {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let Some(state) = states[start] else {
            continue;
        };
        for &edge_index in &by_start[start] {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let edge = &edges[edge_index];
            let next = edge.end;
            if next <= start || next > code_len {
                continue;
            }
            let candidate = State {
                cost: state.cost.saturating_add(edge.penalty_q16),
                score_q16: state
                    .score_q16
                    .saturating_add(edge_scores_q16[edge_index])
                    .saturating_sub(if state.edge_count == 0 {
                        0
                    } else {
                        boundary_penalty_q16
                    }),
                edge_count: state.edge_count + 1,
                prev_pos: start,
                edge_index,
            };
            let state_key = |s: &State| (s.cost, std::cmp::Reverse(s.score_q16), s.edge_count);
            if states[next]
                .as_ref()
                .is_none_or(|current| state_key(&candidate) < state_key(current))
            {
                states[next] = Some(candidate);
            }
        }
    }

    let Some(terminal) = states[code_len] else {
        return Ok(Some(Vec::new()));
    };
    let mut selected_edges = Vec::with_capacity(terminal.edge_count);
    let mut cursor = code_len;
    while cursor > 0 {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let state = states[cursor].expect("backpointer chain must exist");
        selected_edges.push(state.edge_index);
        cursor = state.prev_pos;
    }
    selected_edges.reverse();
    let mut segments = Vec::with_capacity(selected_edges.len());
    for edge_index in selected_edges {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let edge = &edges[edge_index];
        segments.push(Segment {
            start: u16::try_from(edge.start)
                .map_err(|_| yivacy_types::ErrorCode::InputTooLong)
                .map_err(YivacyError::new)?,
            end: u16::try_from(edge.end)
                .map_err(|_| yivacy_types::ErrorCode::InputTooLong)
                .map_err(YivacyError::new)?,
            code: edge.code_str(dictionary).to_owned(),
            kind: edge.kind,
        });
    }
    Ok(Some(segments))
}

fn kind_rank(kind: SegmentKind) -> u8 {
    match kind {
        SegmentKind::Exact => 0,
        SegmentKind::Partial => 1,
        SegmentKind::Raw => 2,
    }
}

fn compare_edge_readings(
    dictionary: &MemoryDictionary,
    left: &SegmentEdge,
    right: &SegmentEdge,
) -> Ordering {
    match (
        left.reading_iter(dictionary),
        right.reading_iter(dictionary),
    ) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(left_syls), Some(right_syls)) => left_syls.cmp(right_syls),
    }
}

pub(super) fn edge_order(
    dictionary: &MemoryDictionary,
    left: &SegmentEdge,
    right: &SegmentEdge,
) -> Ordering {
    kind_rank(left.kind)
        .cmp(&kind_rank(right.kind))
        .then_with(|| left.penalty_q16.cmp(&right.penalty_q16))
        .then_with(|| {
            right
                .end
                .saturating_sub(right.start)
                .cmp(&left.end.saturating_sub(left.start))
        })
        .then_with(|| left.start.cmp(&right.start))
        .then_with(|| left.code_str(dictionary).cmp(right.code_str(dictionary)))
        .then_with(|| compare_edge_readings(dictionary, left, right))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(analysis);
}

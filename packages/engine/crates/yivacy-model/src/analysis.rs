//! Pinyin segmentation graph construction.

use crate::unigram::DictionaryWeightScale;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_pinyin::{default_spelling_rules, PinyinGraph, SpellingRules};
use yivacy_rules::{
    decoder_defaults, default_engine_parameters, ranking_defaults, EngineParameters,
    PinyinParameters,
};

use yivacy_types::{is_cancelled, SegmentKind};

static NEXT_ANALYSIS_ID: AtomicU64 = AtomicU64::new(1);

/// Shared heap backing for non-dictionary (e.g. learned) edge metadata.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct OwnedEdgePayload {
    pub(crate) code: Box<str>,
    pub(crate) reading: Box<[String]>,
}

/// Backing representation of one segmentation edge's key/reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EdgePayload {
    Dictionary {
        key_id: u32,
        authoritative: bool,
        syllable_len: u8,
    },
    Owned(Arc<OwnedEdgePayload>),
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
    pub(crate) is_fuzzy: bool,
    pub(crate) penalize_embedded_ascii: bool,
    pub(crate) reserve_embedded_ascii: bool,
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
            is_fuzzy: false,
            penalize_embedded_ascii: false,
            reserve_embedded_ascii: false,
        }
    }

    pub(crate) fn key_id(&self) -> Option<u32> {
        match self.payload {
            EdgePayload::Dictionary { key_id, .. } => Some(key_id),
            EdgePayload::Owned(_) => None,
        }
    }

    pub(crate) fn has_reading(&self) -> bool {
        match &self.payload {
            EdgePayload::Dictionary { authoritative, .. } => *authoritative,
            EdgePayload::Owned(_) => true,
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
            EdgePayload::Owned(owned) => Some(ReadingIter::Owned(owned.reading.iter())),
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
            EdgePayload::Owned(owned) => Some(owned.reading.len()),
            _ => None,
        }
    }

    pub(crate) fn code_str<'a>(&'a self, dictionary: &'a MemoryDictionary) -> &'a str {
        match &self.payload {
            EdgePayload::Dictionary { key_id, .. } => dictionary.key_code(*key_id),
            EdgePayload::Owned(owned) => owned.code.as_ref(),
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

    pub(crate) fn owned_parts(&self) -> Option<(&str, &[String])> {
        match &self.payload {
            EdgePayload::Owned(owned) => Some((owned.code.as_ref(), owned.reading.as_ref())),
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
pub(super) fn can_reach_end<T>(
    len: usize,
    by_start: &[Vec<T>],
    end_of: impl Fn(&T) -> usize,
    usable: impl Fn(&T) -> bool,
) -> Vec<bool> {
    let mut can_complete = vec![false; len + 1];
    can_complete[len] = true;
    for start in (0..len).rev() {
        can_complete[start] = by_start[start]
            .iter()
            .any(|edge| usable(edge) && can_complete[end_of(edge)]);
    }
    can_complete
}

pub(super) fn lookup_edge_entries<'a: 'e, 'e>(
    dictionary: &'a MemoryDictionary,
    edge: &'e SegmentEdge,
    limit: usize,
) -> impl Iterator<Item = DictionaryEntryView<'a>> + 'e {
    edge.key_id()
        .into_iter()
        .flat_map(move |key_id| dictionary.lookup_key(key_id, limit))
}

/// Shared segmentation results for one candidate refresh.
///
/// The analysis owns the exact segmentation edges and corrected pinyin edges so
/// all candidate paths in one refresh see the same deterministic spelling graph.
#[derive(Clone, Debug, PartialEq)]
pub struct SegmentationAnalysis {
    analysis_id: u64,
    dictionary_owner_id: u64,
    requested_correction_edits: u8,
    max_segment_edges: usize,
    parameters: Arc<EngineParameters>,
    pub(super) edges: Vec<SegmentEdge>,
    pub(super) correction_edges: Vec<SegmentEdge>,
    pub(super) full_spelling_coverage: bool,
    pub(super) weak_full_spelling: bool,
    /// Input positions covered by low-confidence full-spelling tokens.
    pub(super) fragile_positions: Vec<bool>,
    pub(super) max_sentence_correction_edits: u8,
    pub(super) pinyin_graph: PinyinGraph,
    pub(super) correction_graph: Option<PinyinGraph>,
    pinyin_match_cache: yivacy_dict::PinyinGraphMatchCache,
    correction_match_caches: [Option<Arc<yivacy_dict::PinyinGraphMatchCache>>; 2],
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
    #[cfg(test)]
    pub(crate) fn new(dictionary: &MemoryDictionary, code: &str, max_correction_edits: u8) -> Self {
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
        if is_cancelled(cancellation) {
            return None;
        }
        let input_char_len = graph.input_len();
        let weight_scale = DictionaryWeightScale::new(dictionary);
        let confidence = if full_spelling_coverage {
            confident_path_info(dictionary, weight_scale, input_char_len, &edges)
        } else {
            PathConfidence::default()
        };
        let weak_full_spelling = full_spelling_coverage && !confidence.confident;
        let confident = full_spelling_coverage && !weak_full_spelling;
        let confident_local_correction = confident
            && input_char_len > decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN
            && input_char_len <= decoder_defaults::CONFIDENT_LOCAL_CORRECTION_MAX_LEN
            && confidence.fragile_positions.iter().any(|&fragile| fragile);
        let effective_sentence_edits = if max_correction_edits == 0
            || (confident
                && input_char_len > decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN
                && !confident_local_correction)
        {
            0
        } else if full_spelling_coverage {
            max_correction_edits
        } else {
            PinyinParameters::MAX_SENTENCE_CORRECTION_EDITS.max(max_correction_edits)
        };
        let mut correction_match_caches = if max_correction_edits == 0 {
            [None, None]
        } else {
            previous
                .map(|analysis| analysis.correction_match_caches.clone())
                .unwrap_or_default()
        };
        let (correction_graph, mut correction_edges) = if effective_sentence_edits == 0 {
            (None, Vec::new())
        } else {
            if is_cancelled(cancellation) {
                return None;
            }
            let cache_slot = usize::from(confident);
            let correction_edit_penalty_q16 = effective_correction_edit_penalty_q16(confident);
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
                correction_match_caches[cache_slot].as_deref(),
            )?;
            correction_match_caches[cache_slot] = Some(Arc::new(correction_match_cache));
            append_cross_boundary_transposition_edges(
                dictionary,
                &correction_graph,
                correction_edit_penalty_q16,
                &mut correction_edges,
                cancellation,
            )?;
            (Some(correction_graph), correction_edges)
        };
        if (weak_full_spelling
            && input_char_len > decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN)
            || confident_local_correction
        {
            if is_cancelled(cancellation) {
                return None;
            }
            correction_edges.retain(|edge| {
                let end = edge.end.min(confidence.fragile_positions.len());
                edge.start < end
                    && confidence.fragile_positions[edge.start..end]
                        .iter()
                        .any(|&fragile| fragile)
            });
        }
        Some(Self {
            analysis_id: NEXT_ANALYSIS_ID.fetch_add(1, AtomicOrdering::Relaxed),
            dictionary_owner_id,
            requested_correction_edits: max_correction_edits,
            max_segment_edges,
            parameters,
            edges,
            correction_edges,
            full_spelling_coverage,
            weak_full_spelling,
            fragile_positions: confidence.fragile_positions,
            max_sentence_correction_edits: effective_sentence_edits,
            pinyin_graph: graph,
            correction_graph,
            pinyin_match_cache,
            correction_match_caches,
        })
    }

    pub(crate) fn analysis_id(&self) -> u64 {
        self.analysis_id
    }

    pub(crate) fn matches_request(
        &self,
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        parameters: &Arc<EngineParameters>,
        max_segment_edges: usize,
    ) -> bool {
        let clamped_edits = max_correction_edits.min(PinyinParameters::CORRECTION_EDIT_LIMIT);
        self.dictionary_owner_id == dictionary.owner_id()
            && self.requested_correction_edits == clamped_edits
            && self.max_segment_edges == max_segment_edges
            && (Arc::ptr_eq(&self.parameters, parameters) || self.parameters == *parameters)
            && self.code() == code
    }

    pub(crate) fn compatible_with(
        &self,
        dictionary: &MemoryDictionary,
        parameters: &Arc<EngineParameters>,
    ) -> bool {
        self.dictionary_owner_id == dictionary.owner_id()
            && (Arc::ptr_eq(&self.parameters, parameters) || self.parameters == *parameters)
    }

    pub(crate) fn assert_dictionary(&self, dictionary: &MemoryDictionary) {
        assert_eq!(
            self.dictionary_owner_id,
            dictionary.owner_id(),
            "SegmentationAnalysis used with a mismatched MemoryDictionary"
        );
    }

    pub(super) fn has_confident_full_spelling(&self) -> bool {
        self.full_spelling_coverage && !self.weak_full_spelling
    }

    pub(super) fn correction_edit_penalty_q16(&self) -> i32 {
        effective_correction_edit_penalty_q16(self.has_confident_full_spelling())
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
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && !edge.is_abbreviation
        && !edge.is_fuzzy
}

pub(super) fn is_exact_fuzzy_edge(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && !edge.is_abbreviation
        && edge.is_fuzzy
}

pub(super) fn edge_reading_is_pure_pinyin(
    dictionary: &MemoryDictionary,
    edge: &SegmentEdge,
) -> bool {
    edge.reading_iter(dictionary)
        .is_some_and(|mut syllables| syllables.all(yivacy_pinyin::is_pinyin_syllable))
}

/// Groups zero-penalty full-spelling pinyin edges by their input start.
pub(super) fn pure_pinyin_full_spelling_ends<'a>(
    dictionary: &MemoryDictionary,
    input_len: usize,
    edges: impl IntoIterator<Item = &'a SegmentEdge>,
) -> Vec<Vec<usize>> {
    let mut ends_by_start = vec![Vec::new(); input_len];
    for edge in edges {
        if edge.start < input_len
            && edge.end > edge.start
            && edge.end <= input_len
            && edge_reading_is_pure_pinyin(dictionary, edge)
            && is_zero_penalty_full_spelling_edge(edge)
        {
            ends_by_start[edge.start].push(edge.end);
        }
    }
    ends_by_start
}

#[derive(Default)]
struct PathConfidence {
    confident: bool,
    fragile_positions: Vec<bool>,
}

fn confident_path_info(
    dictionary: &MemoryDictionary,
    weight_scale: DictionaryWeightScale,
    input_len: usize,
    edges: &[SegmentEdge],
) -> PathConfidence {
    let mut paths = vec![Vec::new(); input_len];
    let mut weak_prefix = vec![false; input_len + 1];
    let mut weak_suffix = vec![false; input_len + 1];
    let mut fragile_spans = Vec::new();
    for edge in edges
        .iter()
        .filter(|edge| is_zero_penalty_full_spelling_edge(edge))
    {
        let Some(mut reading) = edge.reading_iter(dictionary) else {
            continue;
        };
        let syllables = reading.len();
        let single = syllables == 1;
        if !reading.all(|part| {
            yivacy_pinyin::is_pinyin_syllable(part)
                && !(single
                    && (part == "fiao"
                        || (edge.start > 0 && matches!(part, "a" | "o" | "e" | "ang"))))
        }) {
            continue;
        }
        let weight = lookup_edge_entries(dictionary, edge, 1)
            .next()
            .map_or(0, |entry| entry.weight());
        let score_q16 = weight_scale.score_q16(weight);
        if edge.start == 0
            && edge.end == input_len
            && score_q16 >= ranking_defaults::WHOLE_SPAN_CONFIDENT_LOG2_MASS_Q16
        {
            return PathConfidence {
                confident: true,
                fragile_positions: Vec::new(),
            };
        }
        let fragile = single && score_q16 < ranking_defaults::FRAGILE_SINGLE_SYLLABLE_LOG2_MASS_Q16;
        let weak_compound =
            syllables == 2 && score_q16 < ranking_defaults::FRAGILE_COMPOUND_LOG2_MASS_Q16;
        if weak_compound && input_len >= decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN {
            if edge.start == 0 {
                weak_prefix[edge.end] = true;
            }
            if edge.end == input_len {
                weak_suffix[edge.start] = true;
            }
        }
        paths[edge.start].push((edge.end, usize::from(fragile)));
        if fragile || weak_compound {
            fragile_spans.push((edge.start, edge.end));
        }
    }
    let mut fragile_positions = vec![false; input_len];
    for (start, end) in fragile_spans {
        fragile_positions[start..end.min(input_len)].fill(true);
    }
    let strong_prefix_and_suffix = weak_prefix
        .iter()
        .zip(weak_suffix)
        .any(|(&prefix, suffix)| prefix && suffix);
    let mut best = vec![2; input_len + 1];
    if !strong_prefix_and_suffix {
        best[0] = 0;
        for (start, outgoing) in paths.iter().enumerate() {
            for &(end, cost) in outgoing {
                best[end] = best[end].min(best[start] + cost);
            }
        }
    }
    PathConfidence {
        confident: !strong_prefix_and_suffix && best[input_len] < 2,
        fragile_positions,
    }
}

fn has_zero_penalty_full_spelling_path(
    dictionary: &MemoryDictionary,
    input_len: usize,
    edges: &[SegmentEdge],
) -> bool {
    if input_len == 0 {
        return false;
    }
    let ends_by_start = pure_pinyin_full_spelling_ends(dictionary, input_len, edges);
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

fn mark_embedded_literal_edges(
    dictionary: &MemoryDictionary,
    chars: &[char],
    edges: &mut [SegmentEdge],
) -> bool {
    let input_len = chars.len();
    if input_len == 0 {
        return false;
    }
    let mut exact_ends_by_start = vec![Vec::new(); input_len];
    for edge in &*edges {
        if edge.kind == SegmentKind::Exact
            && edge.start < input_len
            && edge.end > edge.start
            && edge.end <= input_len
        {
            exact_ends_by_start[edge.start].push(edge.end);
        }
    }
    let pinyin_ends_by_start = pure_pinyin_full_spelling_ends(dictionary, input_len, edges.iter());
    let pinyin_full_spelling_coverage =
        reachable_from_start(input_len, &pinyin_ends_by_start, |end| end, |_| true)[input_len];
    let mut reachable = Vec::new();
    let mut covering_literal_spans = Vec::new();
    if !pinyin_full_spelling_coverage {
        reachable.resize(input_len + 1, false);
        let exact_from_start =
            reachable_from_start(input_len, &exact_ends_by_start, |end| end, |_| true);
        let exact_to_end = can_reach_end(input_len, &exact_ends_by_start, |&end| end, |_| true);
        for edge in &*edges {
            if edge.kind == SegmentKind::Exact
                && !edge.has_reading()
                && edge.end > edge.start + 1
                && exact_from_start[edge.start]
                && exact_to_end[edge.end]
                && !span_covered_by_pinyin(
                    &pinyin_ends_by_start,
                    edge.start,
                    edge.end,
                    &mut reachable,
                )
            {
                covering_literal_spans.push((edge.start, edge.end));
            }
        }
    }
    for edge in edges {
        if edge.kind != SegmentKind::Exact
            || edge.has_reading()
            || (edge.start == 0 && edge.end == input_len)
        {
            continue;
        }
        if is_apostrophe_delimited_edge(chars, edge.start, edge.end) {
            edge.penalize_embedded_ascii = false;
            edge.reserve_embedded_ascii = true;
            continue;
        }
        let span_len = edge.end.saturating_sub(edge.start);
        let subword_fragment = covering_literal_spans.iter().any(|&(start, end)| {
            start <= edge.start && edge.end <= end && (start < edge.start || edge.end < end)
        });
        let covered_by_pinyin = !pinyin_full_spelling_coverage
            && span_covered_by_pinyin(&pinyin_ends_by_start, edge.start, edge.end, &mut reachable);
        edge.penalize_embedded_ascii =
            span_len == 1 || pinyin_full_spelling_coverage || covered_by_pinyin || subword_fragment;
        edge.reserve_embedded_ascii = !subword_fragment
            && if edge.penalize_embedded_ascii {
                span_len >= 2 && !yivacy_pinyin::is_pinyin_syllable(edge.code_str(dictionary))
            } else {
                span_len >= 3
            };
    }
    pinyin_full_spelling_coverage
}

fn collect_literal_edges(
    dictionary: &MemoryDictionary,
    chars: &[char],
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    let mut edges = Vec::new();
    for start in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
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
                    edges.push(SegmentEdge::dictionary_literal(start, end, key_id));
                }
                continue;
            }
            key.push(ch);
            let (exact_range, next_prefix_bounds) =
                dictionary.narrow_code_prefix(prefix_bounds, &key);
            prefix_bounds = next_prefix_bounds;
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
            if let Some(key_id) = literal_key_id {
                edges.push(SegmentEdge::dictionary_literal(start, end, key_id));
            }
        }
    }
    Some(edges)
}

fn apply_segment_edge_budget(
    dictionary: &MemoryDictionary,
    mut ranked_edges: Vec<SegmentEdge>,
    input_len: usize,
    full_spelling_coverage: bool,
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<SegmentEdge>, bool)> {
    let mut post_full_spelling = full_spelling_coverage;
    if ranked_edges.len() > max_segment_edges {
        ranked_edges = if full_spelling_coverage {
            let (pruned, primary_pruned) = retain_full_spelling_budget(
                dictionary,
                ranked_edges,
                input_len,
                max_segment_edges,
                cancellation,
            )?;
            if primary_pruned {
                post_full_spelling =
                    has_zero_penalty_full_spelling_path(dictionary, input_len, &pruned);
            }
            pruned
        } else {
            prune_mixed_segment_edges(
                dictionary,
                ranked_edges,
                input_len,
                max_segment_edges,
                cancellation,
            )?
        };
        ranked_edges.sort_by(|left, right| edge_order(dictionary, left, right));
    }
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
    let mut edges = collect_literal_edges(dictionary, &chars, cancellation)?;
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
    let full_spelling_coverage = mark_embedded_literal_edges(dictionary, &chars, &mut edges);
    edges.retain(|edge| {
        edge.kind != SegmentKind::Exact
            || edge.has_reading()
            || lookup_edge_entries(dictionary, edge, 1).next().is_some()
    });
    edges.sort_by(|left, right| edge_order(dictionary, left, right));
    if is_cancelled(cancellation) {
        return None;
    }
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
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<SegmentEdge>, bool)> {
    let mut primary = Vec::new();
    let mut fuzzy_exact = Vec::new();
    let mut other_secondary = Vec::new();
    for edge in ranked_edges {
        if is_cancelled(cancellation) {
            return None;
        }
        if is_zero_penalty_full_spelling_edge(&edge) {
            primary.push(edge);
        } else if is_exact_fuzzy_edge(&edge) {
            fuzzy_exact.push(edge);
        } else {
            other_secondary.push(edge);
        }
    }
    if primary.len() + fuzzy_exact.len() <= max_segment_edges {
        primary.extend(fuzzy_exact);
        let remaining = max_segment_edges - primary.len();
        primary.extend(other_secondary.into_iter().take(remaining));
        return Some((primary, false));
    }
    let min_fuzzy_budget = (max_segment_edges / 4).min(fuzzy_exact.len());
    let (mut kept, pruned_primary) = if primary.len() + min_fuzzy_budget <= max_segment_edges {
        (primary, false)
    } else {
        let primary_budget = max_segment_edges - min_fuzzy_budget;
        (
            prune_mixed_segment_edges(
                dictionary,
                primary,
                input_len,
                primary_budget,
                cancellation,
            )?,
            true,
        )
    };
    let fuzzy_budget = max_segment_edges.saturating_sub(kept.len());
    if !fuzzy_exact.is_empty() && fuzzy_budget > 0 {
        if fuzzy_exact.len() <= fuzzy_budget {
            kept.extend(fuzzy_exact);
        } else {
            kept.extend(prune_mixed_segment_edges(
                dictionary,
                fuzzy_exact,
                input_len,
                fuzzy_budget,
                cancellation,
            )?);
        }
    }
    Some((kept, pruned_primary))
}

pub(super) fn prune_mixed_segment_edges(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    if is_cancelled(cancellation) {
        return None;
    }
    if limit == 0 {
        return Some(Vec::new());
    }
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
        |&index| edges[index].end,
        |&index| edges[index].is_search_edge(input_len),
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
        let mut seen_ends = HashSet::default();
        let (mut spans, alternatives): (Vec<_>, Vec<_>) = bucket
            .drain(..)
            .partition(|index| seen_ends.insert(edges[*index].end));
        spans.extend(alternatives);
        *bucket = spans;
    }
    let mut selected = HashSet::default();
    if can_complete[0] {
        let mut position = 0;
        while position < input_len && selected.len() < limit {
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
    let base_len = edges.len();
    let mut updates: Vec<(usize, SegmentEdge)> = Vec::new();
    let mut extra: Vec<SegmentEdge> = Vec::new();
    let mut best_by_key: HashMap<(usize, usize, &str), (usize, i32, u8)> = HashMap::default();
    let mut new_best: HashMap<(usize, usize, String), (usize, i32, u8)> = HashMap::default();
    for (index, edge) in edges.iter().enumerate() {
        let key = (edge.start, edge.end, edge.code_str(dictionary));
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
            let key_ref = (start, end, code.as_str());
            let existing = if new_best.is_empty() {
                None
            } else {
                new_best.get(&(start, end, code.clone())).copied()
            }
            .or_else(|| best_by_key.get(&key_ref).copied());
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
                is_fuzzy: false,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            };
            let target_idx = match existing {
                Some((idx, _, _)) if idx < base_len => {
                    updates.push((idx, edge));
                    idx
                }
                Some((idx, _, _)) => {
                    extra[idx - base_len] = edge;
                    idx
                }
                None => {
                    let idx = base_len + extra.len();
                    extra.push(edge);
                    idx
                }
            };
            new_best.insert((start, end, code), (target_idx, penalty_q16, 1));
        }
    }
    for (idx, edge) in updates {
        edges[idx] = edge;
    }
    edges.extend(extra);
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
            .filter(|matched| matched.correction_edits == 0 || matched.end - matched.start > 1)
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
                is_fuzzy: matched.is_fuzzy,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            })
            .collect(),
        cache,
    ))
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
    weight_scale
        .score_q16(entry.weight())
        .saturating_sub(ascii_penalty)
}

fn kind_rank(kind: SegmentKind) -> u8 {
    match kind {
        SegmentKind::Exact => 0,
        SegmentKind::Partial => 1,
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
    crate::tests::yivacy_tests!(analysis);
}

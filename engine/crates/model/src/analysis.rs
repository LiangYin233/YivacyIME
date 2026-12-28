//! Pinyin segmentation graph construction.

mod edges;

use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::unigram::DictionaryWeightScale;
pub(crate) use edges::edge_order;
#[cfg(test)]
use edges::prune_mixed_segment_edges;
use edges::{
    PinyinGraphEdgeMode, append_cross_boundary_transposition_edges, compare_edge_readings,
    pinyin_code_edges_with_graph, segment_edges_inner_with_graph,
};
use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_pinyin::{PinyinGraph, SpellingRules, default_spelling_rules};
use yivacy_rules::{EngineParameters, PinyinParameters, default_engine_parameters};
use yivacy_types::{SegmentKind, is_cancelled};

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
    pub(crate) fn dictionary_literal(start: usize, end: usize, key_id: u32) -> Self {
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

    pub(crate) fn is_length_changing_correction(&self, dictionary: &MemoryDictionary) -> bool {
        self.correction_edits > 0
            && self.syllable_len().is_some_and(|syllables| syllables >= 2)
            && self.code_str(dictionary).chars().count() != self.end.saturating_sub(self.start)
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
    pub(crate) fn ends_input_with_reading(&self, code_len: usize) -> bool {
        self.kind == SegmentKind::Partial && self.has_reading() && self.end == code_len
    }

    /// True when this edge can participate in a decoded path across `code_len`.
    pub(crate) fn is_search_edge(&self, code_len: usize) -> bool {
        (self.kind == SegmentKind::Exact || self.ends_input_with_reading(code_len))
            && self.start < code_len
    }
}

/// Marks the positions the input start reaches, walking the edges grouped by
/// their start position.
pub(crate) fn reachable_from_start(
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
pub(crate) fn can_reach_end<T>(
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

pub(crate) fn lookup_edge_entries<'a: 'e, 'e>(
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
    pub(crate) edges: Vec<SegmentEdge>,
    pub(crate) correction_edges: Vec<SegmentEdge>,
    pub(crate) full_spelling_coverage: bool,
    pub(crate) weak_full_spelling: bool,
    /// Input positions covered by low-confidence full-spelling tokens.
    pub(crate) fragile_positions: Vec<bool>,
    pub(crate) max_sentence_correction_edits: u8,
    pub(crate) pinyin_graph: PinyinGraph,
    pub(crate) correction_graph: Option<PinyinGraph>,
    pub(crate) pinyin_match_cache: yivacy_dict::PinyinGraphMatchCache,
    correction_match_caches: [Option<Arc<yivacy_dict::PinyinGraphMatchCache>>; 2],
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

    pub(crate) fn has_confident_full_spelling(&self) -> bool {
        self.full_spelling_coverage && !self.weak_full_spelling
    }

    pub(crate) fn correction_edit_penalty_q16(&self) -> i32 {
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

pub(crate) fn is_zero_penalty_full_spelling_edge(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && !edge.is_abbreviation
        && !edge.is_fuzzy
}

pub(crate) fn is_exact_fuzzy_edge(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact
        && edge.correction_edits == 0
        && !edge.is_abbreviation
        && edge.is_fuzzy
}

pub(crate) fn edge_reading_is_pure_pinyin(
    dictionary: &MemoryDictionary,
    edge: &SegmentEdge,
) -> bool {
    edge.reading_iter(dictionary)
        .is_some_and(|mut syllables| syllables.all(yivacy_pinyin::is_pinyin_syllable))
}

/// Groups zero-penalty full-spelling pinyin edges by their input start.
pub(crate) fn pure_pinyin_full_spelling_ends<'a>(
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
        // Keep neighbor correction open for e.g. fiaochajieguo (覅查结果 → 调查结果).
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

pub(super) fn has_zero_penalty_full_spelling_path(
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

#[cfg(test)]
mod tests {
    include!("analysis/tests.rs");
    yivacy_tests!(analysis);
}

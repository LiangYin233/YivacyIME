//! Pinyin segmentation graph construction and candidate match classification.

use super::weights::{entry_score_q16_with_length_bonus, DictionaryWeightScale};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_pinyin::{default_spelling_rules, PinyinGraph, SpellingRules};
use yivacy_rules::{default_engine_parameters, EngineParameters};

use yivacy_types::{
    is_cancelled, Candidate, CandidateSource, LearningToken, Segment, SegmentKind, YivacyError,
};

/// One bounded edge in the input segmentation DAG.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SegmentEdge {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// Resolved dictionary key for graph and spelling edges.
    pub(crate) key_id: Option<u32>,
    pub(crate) code: String,
    /// Canonical syllable path for edges matched through the pinyin graph.
    /// `None` is reserved for literal-code lookup edges.
    pub(crate) reading: Option<Vec<String>>,
    pub(crate) kind: SegmentKind,
    pub(crate) penalty_q16: i32,
    pub(crate) correction_edits: u8,
    pub(crate) correction_syllables: u8,
    pub(crate) is_abbreviation: bool,
    pub(crate) penalize_embedded_ascii: bool,
}

impl SegmentEdge {
    /// Literal-code edge without a reading or correction.
    pub(super) fn literal(
        start: usize,
        end: usize,
        key_id: Option<u32>,
        code: String,
        kind: SegmentKind,
        penalty_q16: i32,
    ) -> Self {
        Self {
            start,
            end,
            key_id,
            code,
            reading: None,
            kind,
            penalty_q16,
            correction_edits: 0,
            correction_syllables: 0,
            is_abbreviation: false,
            penalize_embedded_ascii: false,
        }
    }

    /// True when a partial edge ends this input and carries a reading, so a
    /// decoded path can stop there.
    pub(super) fn ends_input_with_reading(&self, code_len: usize) -> bool {
        self.kind == SegmentKind::Partial && self.reading.is_some() && self.end == code_len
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
        .key_id
        .map(|key_id| dictionary.lookup_key(key_id, limit));
    // `lookup_key` applies the limit itself; literal lookups cap the rows here.
    let literal = edge.key_id.is_none().then(|| {
        dictionary
            .lookup_edge(&edge.code, edge.reading.as_deref(), usize::MAX)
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

fn effective_correction_edit_penalty_q16(
    parameters: &EngineParameters,
    full_spelling_coverage: bool,
) -> i32 {
    if full_spelling_coverage {
        parameters.ranking.full_spelling_correction_edit_penalty_q16
    } else {
        parameters.ranking.correction_edit_penalty_q16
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
        if is_cancelled(cancellation) {
            return None;
        }
        let max_correction_edits =
            max_correction_edits.min(parameters.pinyin.correction_edit_limit);
        let previous = previous.filter(|old| {
            Arc::ptr_eq(&old.parameters, &parameters) || old.parameters == parameters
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
            &parameters,
            cancellation,
            previous.map(|analysis| &analysis.pinyin_match_cache),
        )?;
        let effective_sentence_edits = if max_correction_edits == 0 {
            0
        } else if full_spelling_coverage {
            max_correction_edits
        } else {
            parameters
                .pinyin
                .max_sentence_correction_edits
                .max(max_correction_edits)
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
                effective_correction_edit_penalty_q16(&parameters, full_spelling_coverage);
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
                &parameters,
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

    pub(crate) fn parameters(&self) -> &Arc<EngineParameters> {
        &self.parameters
    }

    pub(super) fn correction_edit_penalty_q16(&self) -> i32 {
        effective_correction_edit_penalty_q16(&self.parameters, self.full_spelling_coverage)
    }

    pub(crate) fn spelling_rules(&self) -> &Arc<SpellingRules> {
        self.pinyin_graph.rules()
    }

    /// Original query analyzed by this object.
    pub(crate) fn code(&self) -> &str {
        self.pinyin_graph.input()
    }

    fn code_match_kind(&self, code: &str) -> CandidateMatchKind {
        if code == self.code().replace('\'', "") {
            CandidateMatchKind::FullSpelling
        } else {
            CandidateMatchKind::PrefixCompletion
        }
    }

    fn reading_match_kind(&self, reading: &[String]) -> Option<CandidateMatchKind> {
        self.pinyin_graph
            .matches_reading_full_span(
                reading,
                self.parameters().decoder.max_pinyin_graph_states_per_start,
            )
            .map(|(_, used_abbreviation)| {
                if !used_abbreviation {
                    CandidateMatchKind::FullSpelling
                } else {
                    CandidateMatchKind::Abbreviation
                }
            })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AuthoritativeReading {
    Unique(u32),
    Ambiguous,
    Literal,
}

#[derive(Clone, Copy)]
struct BucketRowState {
    reading: AuthoritativeReading,
    best_kind: Option<CandidateMatchKind>,
}

impl BucketRowState {
    fn new(reading_idx: Option<u32>, kind: Option<CandidateMatchKind>) -> Self {
        Self {
            reading: reading_idx
                .map_or(AuthoritativeReading::Literal, AuthoritativeReading::Unique),
            best_kind: kind,
        }
    }

    fn merge(&mut self, reading_idx: Option<u32>, kind: Option<CandidateMatchKind>) {
        if let Some(idx) = reading_idx {
            self.reading = match self.reading {
                AuthoritativeReading::Literal => AuthoritativeReading::Unique(idx),
                AuthoritativeReading::Unique(existing) if existing != idx => {
                    AuthoritativeReading::Ambiguous
                }
                other => other,
            };
        }
        if self.best_kind != Some(CandidateMatchKind::FullSpelling) && kind.is_some() {
            self.best_kind = kind;
        }
    }
}

#[derive(Clone, Copy)]
struct KeyReadingInfo {
    key_id: u32,
    reading_idx: Option<u32>,
    kind: Option<CandidateMatchKind>,
}

struct KeyReadingBucket<'a> {
    distinct_readings: Vec<Arc<[String]>>,
    keys: Vec<KeyReadingInfo>,
    rows: HashMap<&'a str, BucketRowState>,
    rows_scanned: bool,
    has_match_kinds: bool,
    uniform_kind: Option<Option<CandidateMatchKind>>,
    uniform_reading: Option<AuthoritativeReading>,
}

impl KeyReadingBucket<'_> {
    fn reading_vec(&self, code: &str, reading: AuthoritativeReading) -> Vec<String> {
        match reading {
            AuthoritativeReading::Unique(idx) => self.distinct_readings[idx as usize].to_vec(),
            AuthoritativeReading::Literal => vec![code.to_owned()],
            AuthoritativeReading::Ambiguous => Vec::new(),
        }
    }
}

fn build_key_reading_bucket<'a>(
    dictionary: &'a MemoryDictionary,
    analysis: Option<&SegmentationAnalysis>,
    code: &str,
    cancellation: Option<&AtomicBool>,
) -> Option<KeyReadingBucket<'a>> {
    let fallback = analysis.map(|analysis| analysis.code_match_kind(code));
    let key_range = dictionary.exact_code_range(code);
    let mut distinct_readings: Vec<Arc<[String]>> = Vec::new();
    let mut reading_kinds: Vec<Option<CandidateMatchKind>> = Vec::new();
    let mut keys = Vec::with_capacity(key_range.len());
    for key_index in key_range {
        if is_cancelled(cancellation) {
            return None;
        }
        let key_id = key_index as u32;
        let (reading_idx, kind) = if dictionary.key_is_authoritative(key_id) {
            let syllables = dictionary.key_syllables(key_id);
            let idx = distinct_readings
                .iter()
                .position(|existing| existing.iter().map(String::as_str).eq(syllables))
                .unwrap_or_else(|| {
                    let syllables_vec: Vec<String> = syllables.map(str::to_owned).collect();
                    let reading: Arc<[String]> = syllables_vec.into();
                    let kind = analysis.and_then(|analysis| analysis.reading_match_kind(&reading));
                    let idx = distinct_readings.len();
                    distinct_readings.push(reading);
                    reading_kinds.push(kind);
                    idx
                });
            (Some(idx as u32), reading_kinds[idx])
        } else {
            (
                None,
                fallback.filter(|&kind| kind == CandidateMatchKind::FullSpelling),
            )
        };
        keys.push(KeyReadingInfo {
            key_id,
            reading_idx,
            kind,
        });
    }
    let uniform_kind = if analysis.is_none() {
        None
    } else if keys.is_empty() {
        Some(None)
    } else {
        let first_kind = keys[0].kind;
        keys.iter()
            .all(|key| key.kind == first_kind)
            .then_some(first_kind)
    };
    let uniform_reading = match keys.as_slice() {
        [only] => Some(
            only.reading_idx
                .map_or(AuthoritativeReading::Literal, AuthoritativeReading::Unique),
        ),
        _ => None,
    };
    Some(KeyReadingBucket {
        distinct_readings,
        keys,
        rows: HashMap::new(),
        rows_scanned: false,
        has_match_kinds: analysis.is_some(),
        uniform_kind,
        uniform_reading,
    })
}

/// Resolves match classifications and authoritative readings once per homophone
/// bucket during a refresh.
pub(super) struct ReadingCache<'a> {
    dictionary: &'a MemoryDictionary,
    buckets: HashMap<String, KeyReadingBucket<'a>>,
    #[cfg(feature = "benchmark-timings")]
    pub(super) bucket_scans: u64,
    #[cfg(feature = "benchmark-timings")]
    pub(super) rows_scanned: u64,
}

impl<'a> ReadingCache<'a> {
    pub(super) fn new(dictionary: &'a MemoryDictionary) -> Self {
        Self {
            dictionary,
            buckets: HashMap::new(),
            #[cfg(feature = "benchmark-timings")]
            bucket_scans: 0,
            #[cfg(feature = "benchmark-timings")]
            rows_scanned: 0,
        }
    }

    fn ensure_bucket(
        &mut self,
        code: &str,
        analysis: Option<&SegmentationAnalysis>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<&KeyReadingBucket<'a>> {
        let needs_build = match self.buckets.get(code) {
            Some(bucket) => analysis.is_some() && !bucket.has_match_kinds,
            None => true,
        };
        if needs_build {
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_scans += 1;
            }
            let bucket = build_key_reading_bucket(self.dictionary, analysis, code, cancellation)?;
            self.buckets.insert(code.to_owned(), bucket);
        }
        self.buckets.get(code)
    }

    fn resolve_row(
        &mut self,
        code: &str,
        text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Option<BucketRowState>> {
        let bucket = self.buckets.get_mut(code)?;
        if bucket.keys.is_empty() {
            return Some(None);
        }
        if let Some(&cached) = bucket.rows.get(text) {
            return Some(Some(cached));
        }
        if !bucket.rows_scanned {
            for key in &bucket.keys {
                for row_id in self.dictionary.key_rows(key.key_id) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    #[cfg(feature = "benchmark-timings")]
                    {
                        self.rows_scanned += 1;
                    }
                    let row_text = self.dictionary.row_text(row_id);
                    bucket
                        .rows
                        .entry(row_text)
                        .and_modify(|state| state.merge(key.reading_idx, key.kind))
                        .or_insert_with(|| BucketRowState::new(key.reading_idx, key.kind));
                }
            }
            bucket.rows_scanned = true;
        }
        Some(bucket.rows.get(text).copied())
    }

    fn match_kind(
        &mut self,
        analysis: &SegmentationAnalysis,
        code: &str,
        text: &str,
    ) -> CandidateMatchKind {
        let fallback = analysis.code_match_kind(code);
        let Some(bucket) = self.ensure_bucket(code, Some(analysis), None) else {
            return fallback;
        };
        if let Some(uniform) = bucket.uniform_kind {
            return uniform.unwrap_or(fallback);
        }
        self.resolve_row(code, text, None)
            .flatten()
            .and_then(|state| state.best_kind)
            .unwrap_or(fallback)
    }

    /// Classifies a candidate using its decoded reading when complete, falling
    /// back to the cached homophone bucket for `(candidate.code, candidate.text)`.
    pub(super) fn candidate_match_kind(
        &mut self,
        analysis: &SegmentationAnalysis,
        candidate: &Candidate,
        token_path: Option<&[LearningToken]>,
    ) -> CandidateMatchKind {
        if usize::from(candidate.consumed_code_len) < analysis.pinyin_graph.input_len() {
            return CandidateMatchKind::PartialSelection;
        }
        if let Some(tokens) = token_path
            .filter(|tokens| !tokens.is_empty() && tokens.iter().all(|t| !t.reading.is_empty()))
        {
            let reading: Vec<String> = tokens
                .iter()
                .flat_map(|token| token.reading.iter().cloned())
                .collect();
            return analysis
                .reading_match_kind(&reading)
                .unwrap_or(CandidateMatchKind::PrefixCompletion);
        }
        self.match_kind(analysis, &candidate.code, &candidate.text)
    }

    pub(super) fn path_with_code(
        &mut self,
        candidate: &Candidate,
        code: &str,
        text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if candidate.source != CandidateSource::Dictionary || candidate.is_correction() {
            return Some(Vec::new());
        }
        let reading = {
            let bucket = self.ensure_bucket(code, None, cancellation)?;
            if let Some(uniform) = bucket.uniform_reading {
                bucket.reading_vec(code, uniform)
            } else {
                let state = self.resolve_row(code, text, cancellation)?;
                let bucket = &self.buckets[code];
                state.map_or_else(Vec::new, |state| bucket.reading_vec(code, state.reading))
            }
        };
        Some(vec![LearningToken {
            code: code.to_owned(),
            text: text.to_owned(),
            reading,
        }])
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
        if edge.reading.is_some()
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
            || edge.reading.is_some()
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
    parameters: &EngineParameters,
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
                    edges.push(SegmentEdge::literal(
                        start,
                        end,
                        Some(key_id),
                        key.clone(),
                        SegmentKind::Exact,
                        0,
                    ));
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
            if literal_key_id.is_some() {
                edges.push(SegmentEdge::literal(
                    start,
                    end,
                    literal_key_id,
                    key.clone(),
                    SegmentKind::Exact,
                    0,
                ));
            }
        }

        // Only the suffix at the current input end may be partial. A complete
        // exact edge wins over a prefix edge for the same range.
        if !has_exact_tail && !key.is_empty() && !prefix_bounds.is_empty() {
            edges.push(SegmentEdge::literal(
                start,
                chars.len(),
                None,
                key,
                SegmentKind::Partial,
                parameters.ranking.partial_prefix_penalty_q16,
            ));
        }

        // Raw edges preserve coverage and provide the explicit fallback path.
        edges.push(SegmentEdge::literal(
            start,
            start + 1,
            None,
            chars[start].to_string(),
            SegmentKind::Raw,
            parameters.ranking.raw_segment_penalty_q16,
        ));
    }
    Some(edges)
}

fn apply_segment_edge_budget(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    full_spelling_coverage: bool,
    parameters: &EngineParameters,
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
    let non_raw_limit = parameters
        .decoder
        .max_segment_edges
        .saturating_sub(raw_edges.len());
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
                parameters,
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
                parameters,
                cancellation,
            )?
        };
    }
    ranked_edges.extend(raw_edges);
    ranked_edges.sort_by(edge_order);
    Some((ranked_edges, post_full_spelling))
}

fn segment_edges_inner_with_graph(
    dictionary: &MemoryDictionary,
    code: &str,
    graph: &PinyinGraph,
    parameters: &EngineParameters,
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
    let mut edges = collect_literal_and_raw_edges(dictionary, &chars, parameters, cancellation)?;
    let (pinyin_edges, pinyin_match_cache) = pinyin_code_edges_with_graph(
        dictionary,
        graph,
        PinyinGraphEdgeMode::Exact,
        parameters,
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
            || edge.reading.is_some()
            || lookup_edge_entries(dictionary, edge, 1).next().is_some()
    });
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(chars.len(), &edges);
    edges.sort_by(edge_order);
    let (budgeted, full_spelling_coverage) = apply_segment_edge_budget(
        dictionary,
        edges,
        chars.len(),
        full_spelling_coverage,
        parameters,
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
    parameters: &EngineParameters,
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
    let pruned = prune_mixed_segment_edges(
        dictionary,
        primary,
        input_len,
        non_raw_limit,
        parameters,
        cancellation,
    )?;
    Some((pruned, true))
}

pub(super) fn prune_mixed_segment_edges(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    limit: usize,
    parameters: &EngineParameters,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    let mut by_start = vec![Vec::new(); input_len];
    let mut scores = Vec::with_capacity(edges.len());
    let weight_scale = DictionaryWeightScale::new(dictionary, &parameters.ranking);
    for (index, edge) in edges.iter().enumerate() {
        if is_cancelled(cancellation) {
            return None;
        }
        by_start[edge.start].push(index);
        scores.push(
            lookup_edge_entries(dictionary, edge, usize::MAX)
                .map(|entry| {
                    edge_entry_score_q16(weight_scale, &parameters.ranking, edge, entry)
                        .saturating_sub(edge.penalty_q16)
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
                .then_with(|| edge_order(&edges[*left], &edges[*right]))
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
        let key = (edge.start, edge.end, edge.code.clone());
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
                key_id: Some(key_id),
                code,
                reading: Some(reading),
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
    parameters: &EngineParameters,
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
                parameters.decoder.max_pinyin_graph_states_per_start,
                parameters.decoder.max_pinyin_code_matches,
                previous_match_cache,
                cancellation,
            )?;
            (matches, cache, edit_penalty_q16)
        }
        PinyinGraphEdgeMode::Exact => {
            let (matches, cache) = dictionary.codes_matching_pinyin_graph(
                graph,
                0,
                parameters.decoder.max_pinyin_graph_states_per_start,
                parameters.decoder.max_pinyin_code_matches,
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
                key_id: Some(matched.key_id),
                code: matched.code,
                reading: Some(matched.syllables),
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
    let Some(segmentation_scores_q16) = score_segmentation_edges(
        dictionary,
        &analysis.edges,
        analysis.parameters(),
        cancellation,
    ) else {
        return Ok(None);
    };
    let penalty = i32::from(
        boundary_penalty_units.min(analysis.parameters().ranking.max_boundary_penalty_units),
    )
    .saturating_mul(analysis.parameters().ranking.segment_boundary_q16_per_unit);
    best_segments_from_edges(
        analysis.code(),
        &analysis.edges,
        &segmentation_scores_q16,
        penalty,
        cancellation,
    )
}

fn edge_entry_score_q16(
    weight_scale: DictionaryWeightScale,
    ranking: &yivacy_rules::RankingParameters,
    edge: &SegmentEdge,
    entry: DictionaryEntryView<'_>,
) -> i32 {
    let ascii_penalty = if edge.penalize_embedded_ascii && entry.text().is_ascii() {
        ranking.embedded_literal_penalty_q16
    } else {
        0
    };
    entry_score_q16_with_length_bonus(
        entry.weight(),
        entry.text(),
        ranking.length_bonus_per_character_q16,
        weight_scale,
    )
    .saturating_sub(ascii_penalty)
}

fn score_segmentation_edges(
    dictionary: &MemoryDictionary,
    edges: &[SegmentEdge],
    parameters: &EngineParameters,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<i32>> {
    let weight_scale = DictionaryWeightScale::new(dictionary, &parameters.ranking);
    let mut scores = Vec::with_capacity(edges.len());
    for edge in edges {
        if is_cancelled(cancellation) {
            return None;
        }
        let score = lookup_edge_entries(dictionary, edge, parameters.decoder.max_edge_entries)
            .map(|entry| edge_entry_score_q16(weight_scale, &parameters.ranking, edge, entry))
            .max()
            .unwrap_or(parameters.ranking.unknown_context_penalty_q16);
        scores.push(score);
    }
    Some(scores)
}

fn best_segments_from_edges(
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
        values.sort_by(|&left, &right| edge_order(&edges[left], &edges[right]));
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
            code: edge.code.clone(),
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

pub(super) fn edge_order(left: &SegmentEdge, right: &SegmentEdge) -> Ordering {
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
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.reading.cmp(&right.reading))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(analysis);
}

//! Pinyin segmentation graph construction and candidate match classification.

use super::weights::entry_score_q16;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock};
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_pinyin::{default_spelling_rules, PinyinGraph, SpellingRules};
use yivacy_rules::EngineParameters;

use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateSource, LearningToken, Segment,
    SegmentKind, YivacyError,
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
}

impl SegmentEdge {
    /// Literal-code edge without a resolved key, reading, or correction.
    pub(super) fn literal(
        start: usize,
        end: usize,
        code: String,
        kind: SegmentKind,
        penalty_q16: i32,
    ) -> Self {
        Self {
            start,
            end,
            key_id: None,
            code,
            reading: None,
            kind,
            penalty_q16,
            correction_edits: 0,
            correction_syllables: 0,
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
    segmentation_scores_q16: Vec<i32>,
    pub(super) correction_edges: Vec<SegmentEdge>,
    pub(super) full_spelling_coverage: bool,
    pub(super) max_sentence_correction_edits: u8,
    pub(super) pinyin_graph: PinyinGraph,
    pub(super) correction_graph: Option<PinyinGraph>,
    pinyin_match_cache: yivacy_dict::PinyinGraphMatchCache,
    correction_match_cache: Option<yivacy_dict::PinyinGraphMatchCache>,
}

/// How a candidate covers the current query, independent of display annotations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CandidateMatchKind {
    FullSpelling,
    Abbreviation,
    PrefixCompletion,
    PartialSelection,
}

pub(super) fn default_engine_parameters() -> Arc<EngineParameters> {
    static DEFAULT: LazyLock<Arc<EngineParameters>> =
        LazyLock::new(|| Arc::new(EngineParameters::default()));
    Arc::clone(&DEFAULT)
}

impl SegmentationAnalysis {
    /// Builds one bounded analysis using default engine parameters.
    pub fn new(dictionary: &MemoryDictionary, code: &str, max_correction_edits: u8) -> Self {
        Self::new_incremental(
            dictionary,
            code,
            max_correction_edits,
            None,
            default_engine_parameters(),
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
        let previous = previous.filter(|old| {
            Arc::ptr_eq(&old.parameters, &parameters) || old.parameters == parameters
        });
        let spelling_rules = previous
            .map(|old| Arc::clone(old.pinyin_graph.rules()))
            .unwrap_or_else(|| {
                let defaults = default_engine_parameters();
                if Arc::ptr_eq(&parameters, &defaults) || parameters.as_ref() == defaults.as_ref() {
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
        let (edges, pinyin_match_cache) = segment_edges_inner_with_graph(
            dictionary,
            code,
            &graph,
            &parameters,
            cancellation,
            previous.map(|analysis| &analysis.pinyin_match_cache),
        )?;
        let full_spelling_coverage = has_zero_penalty_full_spelling_path(graph.input_len(), &edges);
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
        let (correction_graph, correction_edges, correction_match_cache) =
            if effective_sentence_edits == 0 {
                (None, Vec::new(), None)
            } else {
                let correction_graph = PinyinGraph::new_incremental_with_rules(
                    code,
                    max_correction_edits,
                    previous.and_then(|analysis| analysis.correction_graph.as_ref()),
                    spelling_rules,
                );
                let (mut correction_edges, correction_match_cache) = pinyin_code_edges_with_graph(
                    dictionary,
                    &correction_graph,
                    effective_sentence_edits,
                    true,
                    &parameters,
                    cancellation,
                    previous.and_then(|analysis| analysis.correction_match_cache.as_ref()),
                )?;
                if !full_spelling_coverage {
                    append_cross_boundary_transposition_edges(
                        dictionary,
                        &correction_graph,
                        &parameters,
                        &mut correction_edges,
                        cancellation,
                    )?;
                }
                (
                    Some(correction_graph),
                    correction_edges,
                    Some(correction_match_cache),
                )
            };
        let segmentation_scores_q16 =
            score_segmentation_edges(dictionary, &edges, &parameters, cancellation)?;
        Some(Self {
            parameters,
            edges,
            segmentation_scores_q16,
            correction_edges,
            full_spelling_coverage,
            max_sentence_correction_edits: effective_sentence_edits,
            pinyin_graph: graph,
            correction_graph,
            pinyin_match_cache,
            correction_match_cache,
        })
    }

    pub(crate) fn parameters(&self) -> &Arc<EngineParameters> {
        &self.parameters
    }

    pub(crate) fn spelling_rules(&self) -> &Arc<SpellingRules> {
        self.pinyin_graph.rules()
    }

    /// Original query analyzed by this object.
    pub(crate) fn code(&self) -> &str {
        self.pinyin_graph.input()
    }

    /// Classifies the canonical reading before candidates are merged for display.
    pub(crate) fn candidate_match_kind(
        &self,
        dictionary: &MemoryDictionary,
        candidate: &Candidate,
        token_path: Option<&[LearningToken]>,
    ) -> CandidateMatchKind {
        if usize::from(candidate.consumed_code_len) < self.pinyin_graph.input_len() {
            return CandidateMatchKind::PartialSelection;
        }
        if let Some(tokens) = token_path.filter(|tokens| !tokens.is_empty()) {
            let mut reading = Vec::new();
            for token in tokens {
                if token.reading.is_empty() {
                    reading.clear();
                    break;
                }
                reading.extend(token.reading.iter().cloned());
            }
            if !reading.is_empty() {
                return self
                    .reading_match_kind(&reading)
                    .unwrap_or(CandidateMatchKind::PrefixCompletion);
            }
        }
        self.dictionary_match_kinds(
            &candidate.code,
            dictionary
                .lookup(&candidate.code, usize::MAX)
                .filter(|entry| entry.text() == candidate.text),
        )
        .get(&candidate.text)
        .copied()
        .unwrap_or_else(|| self.code_match_kind(&candidate.code))
    }

    /// Classifies a homophone bucket, matching each distinct reading once.
    pub(crate) fn dictionary_match_kinds<'a>(
        &self,
        code: &str,
        entries: impl Iterator<Item = DictionaryEntryView<'a>>,
    ) -> BTreeMap<String, CandidateMatchKind> {
        let fallback = self.code_match_kind(code);
        let bucket = scan_homophone_bucket(entries, Some(self), code, None)
            .expect("uncancellable bucket scan completes");
        bucket
            .rows
            .into_iter()
            .map(|(text, state)| (text.to_owned(), state.best_kind.unwrap_or(fallback)))
            .collect()
    }

    pub(super) fn code_match_kind(&self, code: &str) -> CandidateMatchKind {
        if code == self.code().replace('\'', "") {
            CandidateMatchKind::FullSpelling
        } else {
            CandidateMatchKind::PrefixCompletion
        }
    }

    pub(super) fn reading_match_kind(&self, reading: &[String]) -> Option<CandidateMatchKind> {
        // Every syllable consumes at least one input character.
        if reading.len() > self.pinyin_graph.input_len() {
            return None;
        }
        let mut best = None;
        for matched in self.pinyin_graph.matches_reading(
            reading,
            0,
            self.parameters().decoder.max_pinyin_graph_states_per_start,
            self.parameters().decoder.max_pinyin_code_matches,
        ) {
            if matched.start != 0
                || matched.end != self.pinyin_graph.input_len()
                || matched.is_partial
            {
                continue;
            }
            if matched.match_penalty == 0 {
                return Some(CandidateMatchKind::FullSpelling);
            }
            best = Some(CandidateMatchKind::Abbreviation);
        }
        best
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

struct ReadingBucket<'a> {
    distinct_readings: Vec<Arc<[String]>>,
    rows: HashMap<&'a str, BucketRowState>,
    has_match_kinds: bool,
    #[cfg(feature = "benchmark-timings")]
    row_count: u64,
}

fn scan_homophone_bucket<'a>(
    entries: impl Iterator<Item = DictionaryEntryView<'a>>,
    analysis: Option<&SegmentationAnalysis>,
    code: &str,
    cancellation: Option<&AtomicBool>,
) -> Option<ReadingBucket<'a>> {
    let fallback = analysis.map(|analysis| analysis.code_match_kind(code));
    let mut distinct_readings: Vec<Arc<[String]>> = Vec::new();
    let mut last_reading: Option<(u32, Option<CandidateMatchKind>)> = None;
    let mut rows = HashMap::<&'a str, BucketRowState>::new();
    #[cfg(feature = "benchmark-timings")]
    let mut row_count = 0_u64;
    for entry in entries {
        if is_cancelled(cancellation) {
            return None;
        }
        #[cfg(feature = "benchmark-timings")]
        {
            row_count += 1;
        }
        let (reading_idx, kind) = if entry.reading_is_authoritative() {
            let (idx, kind) = match last_reading {
                Some((prev_idx, prev_kind))
                    if entry.syllables().eq(distinct_readings[prev_idx as usize]
                        .iter()
                        .map(String::as_str)) =>
                {
                    (prev_idx, prev_kind)
                }
                _ => {
                    let syllables: Vec<String> = entry.syllables().map(str::to_owned).collect();
                    let idx = distinct_readings
                        .iter()
                        .position(|existing| existing.as_ref() == syllables.as_slice())
                        .unwrap_or_else(|| {
                            let idx = distinct_readings.len();
                            distinct_readings.push(syllables.into());
                            idx
                        }) as u32;
                    let kind = analysis.and_then(|analysis| {
                        analysis.reading_match_kind(&distinct_readings[idx as usize])
                    });
                    last_reading = Some((idx, kind));
                    (idx, kind)
                }
            };
            (Some(idx), kind)
        } else {
            (
                None,
                fallback.filter(|&kind| kind == CandidateMatchKind::FullSpelling),
            )
        };
        rows.entry(entry.text())
            .and_modify(|state| {
                if let Some(idx) = reading_idx {
                    state.reading = match state.reading {
                        AuthoritativeReading::Literal => AuthoritativeReading::Unique(idx),
                        AuthoritativeReading::Unique(existing) if existing != idx => {
                            AuthoritativeReading::Ambiguous
                        }
                        other => other,
                    };
                }
                if state.best_kind != Some(CandidateMatchKind::FullSpelling) && kind.is_some() {
                    state.best_kind = kind;
                }
            })
            .or_insert(BucketRowState {
                reading: reading_idx
                    .map_or(AuthoritativeReading::Literal, AuthoritativeReading::Unique),
                best_kind: kind,
            });
    }
    Some(ReadingBucket {
        distinct_readings,
        rows,
        has_match_kinds: analysis.is_some(),
        #[cfg(feature = "benchmark-timings")]
        row_count,
    })
}

/// Resolves match classifications and authoritative readings once per homophone
/// bucket during a refresh.
pub(super) struct ReadingCache<'a> {
    dictionary: &'a MemoryDictionary,
    buckets: HashMap<String, ReadingBucket<'a>>,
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
    ) -> Option<&ReadingBucket<'a>> {
        let needs_scan = match self.buckets.get(code) {
            Some(bucket) => analysis.is_some() && !bucket.has_match_kinds,
            None => true,
        };
        if needs_scan {
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_scans += 1;
            }
            let bucket = scan_homophone_bucket(
                self.dictionary.lookup(code, usize::MAX),
                analysis,
                code,
                cancellation,
            )?;
            #[cfg(feature = "benchmark-timings")]
            {
                self.rows_scanned += bucket.row_count;
            }
            self.buckets.insert(code.to_owned(), bucket);
        }
        self.buckets.get(code)
    }

    pub(super) fn match_kind(
        &mut self,
        analysis: &SegmentationAnalysis,
        code: &str,
        text: &str,
    ) -> CandidateMatchKind {
        let fallback = analysis.code_match_kind(code);
        self.ensure_bucket(code, Some(analysis), None)
            .and_then(|bucket| bucket.rows.get(text))
            .and_then(|state| state.best_kind)
            .unwrap_or(fallback)
    }

    pub(super) fn path_with_code(
        &mut self,
        candidate: &Candidate,
        code: &str,
        text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if candidate.source != CandidateSource::Dictionary
            || candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
        {
            return Some(Vec::new());
        }
        let bucket = self.ensure_bucket(code, None, cancellation)?;
        let reading = match bucket.rows.get(text).map(|state| state.reading) {
            Some(AuthoritativeReading::Unique(idx)) => {
                bucket.distinct_readings[idx as usize].to_vec()
            }
            Some(AuthoritativeReading::Literal) => vec![code.to_owned()],
            _ => Vec::new(),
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

pub(super) fn has_zero_penalty_full_spelling_path(input_len: usize, edges: &[SegmentEdge]) -> bool {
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

fn segment_edges_inner_with_graph(
    dictionary: &MemoryDictionary,
    code: &str,
    graph: &PinyinGraph,
    parameters: &EngineParameters,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, yivacy_dict::PinyinGraphMatchCache)> {
    if code.is_empty() {
        return Some((Vec::new(), yivacy_dict::PinyinGraphMatchCache::default()));
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let chars: Vec<char> = code.chars().collect();
    let mut edges = Vec::new();
    for start in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut has_exact_tail = false;
        let mut last_was_literal_exact = false;
        let mut key = String::with_capacity(chars.len() - start);
        for end in (start + 1)..=chars.len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let ch = chars[end - 1];
            if ch == '\'' {
                if last_was_literal_exact {
                    has_exact_tail |= end == chars.len();
                    edges.push(SegmentEdge::literal(
                        start,
                        end,
                        key.clone(),
                        SegmentKind::Exact,
                        0,
                    ));
                }
                continue;
            }
            key.push(ch);
            let range = dictionary.exact_code_range(&key);
            let has_any_exact = !range.is_empty();
            let has_literal_exact = range.into_iter().any(|key_id| {
                dictionary
                    .lookup_key(key_id as u32, 1)
                    .any(|entry| !entry.reading_is_authoritative())
            });
            if !has_any_exact && !dictionary.has_code_with_prefix(&key) {
                // No dictionary code can match a longer substring from this
                // start, so stop scanning the remaining suffixes.
                break;
            }
            last_was_literal_exact = has_literal_exact;
            if has_any_exact {
                has_exact_tail |= end == chars.len();
            }
            if has_literal_exact {
                edges.push(SegmentEdge::literal(
                    start,
                    end,
                    key.clone(),
                    SegmentKind::Exact,
                    0,
                ));
            }
        }

        // Only the suffix at the current input end may be partial. A complete
        // exact edge wins over a prefix edge for the same range.
        if !has_exact_tail {
            let suffix: String = chars[start..]
                .iter()
                .copied()
                .filter(|ch| *ch != '\'')
                .collect();
            if !suffix.is_empty() && dictionary.has_code_with_prefix(&suffix) {
                edges.push(SegmentEdge::literal(
                    start,
                    chars.len(),
                    suffix,
                    SegmentKind::Partial,
                    parameters.ranking.partial_prefix_penalty_q16,
                ));
            }
        }

        // Raw edges preserve coverage and provide the explicit fallback path.
        edges.push(SegmentEdge::literal(
            start,
            start + 1,
            chars[start].to_string(),
            SegmentKind::Raw,
            parameters.ranking.raw_segment_penalty_q16,
        ));
    }
    let (pinyin_edges, pinyin_match_cache) = pinyin_code_edges_with_graph(
        dictionary,
        graph,
        0,
        false,
        parameters,
        cancellation,
        previous_match_cache,
    )?;
    edges.extend(pinyin_edges);
    if is_cancelled(cancellation) {
        return None;
    }
    edges.retain(|edge| {
        edge.kind != SegmentKind::Exact
            || edge.reading.is_some()
            || lookup_edge_entries(dictionary, edge, 1).next().is_some()
    });
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(chars.len(), &edges);
    edges.sort_by(edge_order);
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
    // Raw coverage and an available complete route take priority over the total edge budget.
    // Keep this minimum set even when no budget remains for alternatives.
    if ranked_edges.len() > non_raw_limit && !full_spelling_coverage {
        ranked_edges = prune_mixed_segment_edges(
            dictionary,
            ranked_edges,
            chars.len(),
            non_raw_limit,
            parameters,
            cancellation,
        )?;
    } else if ranked_edges.len() > non_raw_limit {
        ranked_edges = retain_full_spelling_budget(ranked_edges, chars.len(), non_raw_limit);
    }
    ranked_edges.extend(raw_edges);
    ranked_edges.sort_by(edge_order);
    Some((ranked_edges, pinyin_match_cache))
}

/// Retains a complete zero-penalty full-spelling route before filling the remaining budget.
fn retain_full_spelling_budget(
    ranked_edges: Vec<SegmentEdge>,
    input_len: usize,
    non_raw_limit: usize,
) -> Vec<SegmentEdge> {
    let mut by_start = vec![Vec::new(); input_len];
    for (index, edge) in ranked_edges.iter().enumerate() {
        if is_zero_penalty_full_spelling_edge(edge) {
            by_start[edge.start].push(index);
        }
    }
    let can_complete = can_reach_end(
        input_len,
        &by_start,
        |index| ranked_edges[index].end,
        |_| true,
    );
    let mut next_edge = vec![None; input_len];
    for start in (0..input_len).rev() {
        if let Some(index) = by_start[start]
            .iter()
            .copied()
            .find(|index| can_complete[ranked_edges[*index].end])
        {
            next_edge[start] = Some(index);
        }
    }
    let mut protected = HashSet::new();
    if can_complete[0] {
        let mut position = 0;
        while let Some(index) = next_edge.get(position).copied().flatten() {
            protected.insert(index);
            position = ranked_edges[index].end;
        }
    }
    let mut remaining = non_raw_limit.saturating_sub(protected.len());
    ranked_edges
        .into_iter()
        .enumerate()
        .filter_map(|(index, edge)| {
            if protected.contains(&index) {
                Some(edge)
            } else if remaining > 0 {
                remaining -= 1;
                Some(edge)
            } else {
                None
            }
        })
        .collect()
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
    for (index, edge) in edges.iter().enumerate() {
        if is_cancelled(cancellation) {
            return None;
        }
        by_start[edge.start].push(index);
        scores.push(
            lookup_edge_entries(dictionary, edge, usize::MAX)
                .map(|entry| {
                    entry_score_q16(
                        dictionary,
                        &parameters.ranking,
                        entry.weight(),
                        entry.text(),
                    )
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
    parameters: &EngineParameters,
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
    let penalty_q16 = parameters.ranking.correction_edit_penalty_q16;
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
            if dictionary
                .lookup_edge(&code, Some(&reading), 1)
                .next()
                .is_none()
            {
                continue;
            }
            let edge = SegmentEdge {
                start,
                end,
                key_id: None,
                code,
                reading: Some(reading),
                kind: SegmentKind::Exact,
                penalty_q16,
                correction_edits: 1,
                correction_syllables: 1,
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
    max_correction_edits: u8,
    corrections_only: bool,
    parameters: &EngineParameters,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, yivacy_dict::PinyinGraphMatchCache)> {
    if is_cancelled(cancellation) {
        return None;
    }
    let (matches, cache) = if corrections_only {
        dictionary.correction_codes_matching_pinyin_graph(
            graph,
            max_correction_edits,
            parameters.decoder.max_pinyin_graph_states_per_start,
            parameters.decoder.max_pinyin_code_matches,
            previous_match_cache,
            cancellation,
        )?
    } else {
        dictionary.codes_matching_pinyin_graph(
            graph,
            max_correction_edits,
            parameters.decoder.max_pinyin_graph_states_per_start,
            parameters.decoder.max_pinyin_code_matches,
            previous_match_cache,
            cancellation,
        )?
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
                    .saturating_mul(parameters.ranking.correction_edit_penalty_q16)
                    .saturating_add(matched.match_penalty),
                correction_edits: matched.correction_edits,
                correction_syllables: matched.correction_syllables,
            })
            .collect(),
        cache,
    ))
}

/// Selects spelling-valid segments using the same corpus prior and boundary cost
/// as candidate decoding. Raw tails remain available when no dictionary path covers them.
pub(crate) fn best_segments_with_analysis_settings(
    analysis: &SegmentationAnalysis,
    boundary_penalty_units: u8,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    let penalty = i32::from(
        boundary_penalty_units.min(analysis.parameters().ranking.max_boundary_penalty_units),
    )
    .saturating_mul(analysis.parameters().ranking.segment_boundary_q16_per_unit);
    best_segments_from_edges(
        analysis.code(),
        &analysis.edges,
        &analysis.segmentation_scores_q16,
        penalty,
        cancellation,
    )
}

fn score_segmentation_edges(
    dictionary: &MemoryDictionary,
    edges: &[SegmentEdge],
    parameters: &EngineParameters,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<i32>> {
    let mut scores = Vec::with_capacity(edges.len());
    for edge in edges {
        if is_cancelled(cancellation) {
            return None;
        }
        let score = lookup_edge_entries(dictionary, edge, parameters.decoder.max_edge_entries)
            .map(|entry| {
                entry_score_q16(
                    dictionary,
                    &parameters.ranking,
                    entry.weight(),
                    entry.text(),
                )
            })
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
    for (edge, score) in edges.iter().cloned().zip(edge_scores_q16.iter().copied()) {
        if edge.start < code_len {
            by_start[edge.start].push((edge, score));
        }
    }
    for values in &mut by_start {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        values.sort_by(|left, right| edge_order(&left.0, &right.0));
    }

    #[derive(Clone)]
    struct State {
        cost: i32,
        score_q16: i32,
        edge_indexes: Vec<(usize, usize)>,
    }
    let mut states: Vec<Option<State>> = vec![None; code_len + 1];
    states[0] = Some(State {
        cost: 0,
        score_q16: 0,
        edge_indexes: Vec::new(),
    });
    for start in 0..code_len {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let Some(state) = states[start].clone() else {
            continue;
        };
        for (edge_index, (edge, score)) in by_start[start].iter().enumerate() {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let next = edge.end;
            if next > code_len {
                continue;
            }
            let mut edge_indexes = state.edge_indexes.clone();
            edge_indexes.push((start, edge_index));
            let candidate = State {
                cost: state.cost.saturating_add(edge.penalty_q16),
                score_q16: state.score_q16.saturating_add(*score).saturating_sub(
                    if state.edge_indexes.is_empty() {
                        0
                    } else {
                        boundary_penalty_q16
                    },
                ),
                edge_indexes,
            };
            let replace = states[next].as_ref().is_none_or(|current| {
                candidate.cost < current.cost
                    || (candidate.cost == current.cost
                        && (candidate.score_q16 > current.score_q16
                            || (candidate.score_q16 == current.score_q16
                                && candidate.edge_indexes.len() < current.edge_indexes.len())))
            });
            if replace {
                states[next] = Some(candidate);
            }
        }
    }

    let Some(state) = states[code_len].as_ref() else {
        return Ok(Some(Vec::new()));
    };
    let mut segments = Vec::with_capacity(state.edge_indexes.len());
    for (start, edge_index) in &state.edge_indexes {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let edge = &by_start[*start][*edge_index].0;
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

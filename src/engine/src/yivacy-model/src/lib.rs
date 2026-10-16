//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, OnceLock};

use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::PinyinGraph;
use yivacy_types::{
    Candidate, CandidateKind, CandidateSource, ContextScoreSnapshot, LearningToken, Segment,
    SegmentKind, YivacyError,
};

pub use yivacy_rules::decoder::*;

mod octagram;
pub use octagram::{validate_octagram_file, OctagramModel};
use octagram::{OctagramScoreCache, PreparedOctagramContext, PreparedOctagramWord};

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

fn full_span_candidate_kind(text: &str) -> CandidateKind {
    if text.chars().count() == 1 {
        CandidateKind::Character
    } else {
        CandidateKind::Sentence
    }
}

fn dictionary_candidate_kind(text: &str) -> CandidateKind {
    if text.chars().count() == 1 {
        CandidateKind::Character
    } else {
        CandidateKind::Word
    }
}

/// Optional immutable Katz-style context model.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextModel {
    unigram: BTreeMap<String, i32>,
    bigram: BTreeMap<(String, String), i32>,
    trigram: BTreeMap<(String, String, String), i32>,
}

impl ContextModel {
    /// Builds a bounded deterministic model from quantized Q16 scores.
    pub fn new(
        unigram: impl IntoIterator<Item = (String, i32)>,
        bigram: impl IntoIterator<Item = ((String, String), i32)>,
        trigram: impl IntoIterator<Item = ((String, String, String), i32)>,
    ) -> Self {
        let mut model = Self::default();
        for (word, score) in unigram.into_iter().take(MAX_CONTEXT_ENTRIES) {
            model
                .unigram
                .entry(word)
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
        for ((previous, word), score) in bigram.into_iter().take(MAX_CONTEXT_ENTRIES) {
            model
                .bigram
                .entry((previous, word))
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
        for ((previous2, previous1, word), score) in trigram.into_iter().take(MAX_CONTEXT_ENTRIES) {
            model
                .trigram
                .entry((previous2, previous1, word))
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
        model
    }

    /// Returns trigram -> bigram -> unigram -> unknown penalty.
    pub fn score_q16(&self, previous2: &str, previous1: &str, word: &str) -> i32 {
        self.trigram
            .get(&(previous2.to_owned(), previous1.to_owned(), word.to_owned()))
            .copied()
            .or_else(|| {
                self.bigram
                    .get(&(previous1.to_owned(), word.to_owned()))
                    .copied()
            })
            .or_else(|| self.unigram.get(word).copied())
            .unwrap_or(UNKNOWN_CONTEXT_PENALTY_Q16)
    }
}
/// One bounded edge in the input segmentation DAG.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SegmentEdge {
    pub start: usize,
    pub end: usize,
    pub code: String,
    /// Canonical syllable path for edges matched through the pinyin graph.
    /// `None` is reserved for legacy literal-code lookup edges.
    pub reading: Option<Vec<String>>,
    pub kind: SegmentKind,
    pub penalty_q16: i32,
    pub correction_edits: u8,
}

fn lookup_edge_entries<'a>(
    dictionary: &'a MemoryDictionary,
    edge: &'a SegmentEdge,
    limit: usize,
) -> impl Iterator<Item = &'a yivacy_dict::DictionaryEntry> {
    dictionary
        .lookup_edge(&edge.code, edge.reading.as_deref(), usize::MAX)
        // Flat-code edges exist for legacy rows. Authoritative readings enter
        // through graph edges so homophonic spellings stay distinct.
        .filter(|entry| edge.reading.is_some() || !entry.reading_is_authoritative)
        .take(limit)
}

fn suppress_redundant_abbreviation_edges(edges_by_start: &mut [Vec<SegmentEdge>]) {
    for edges in edges_by_start {
        let has_full_spelling = edges.iter().any(|edge| {
            edge.kind == SegmentKind::Exact
                && edge.correction_edits == 0
                && edge.penalty_q16 == 0
                && edge
                    .reading
                    .as_ref()
                    .is_some_and(|reading| reading.len() == 1)
        });
        if has_full_spelling {
            edges.retain(|edge| {
                !(edge.kind == SegmentKind::Exact
                    && edge.correction_edits == 0
                    && edge.penalty_q16 > 0
                    && edge
                        .reading
                        .as_ref()
                        .is_some_and(|reading| reading.len() == 1))
            });
        }
    }
}

fn suppress_redundant_beam_abbreviations(edges_by_start: &mut [Vec<BeamEdge>]) {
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

/// Shared segmentation results for one candidate refresh.
///
/// The analysis owns the exact segmentation edges and corrected pinyin edges so
/// all candidate paths in one refresh see the same deterministic spelling graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SegmentationAnalysis {
    code: String,
    edges: Vec<SegmentEdge>,
    correction_edges: Vec<SegmentEdge>,
    pinyin_graph: PinyinGraph,
    correction_graph: Option<PinyinGraph>,
    pinyin_match_cache: yivacy_dict::PinyinGraphMatchCache,
    correction_match_cache: Option<yivacy_dict::PinyinGraphMatchCache>,
}

impl SegmentationAnalysis {
    /// Builds one bounded analysis for independent model callers.
    pub fn new(dictionary: &MemoryDictionary, code: &str, max_correction_edits: u8) -> Self {
        Self::new_inner(dictionary, code, max_correction_edits, None)
            .expect("analysis without cancellation always completes")
    }

    /// Builds one analysis and returns `None` when the refresh is cancelled.
    pub fn new_cancellable(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        cancellation: &AtomicBool,
    ) -> Option<Self> {
        Self::new_inner(dictionary, code, max_correction_edits, Some(cancellation))
    }

    fn new_inner(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Self> {
        Self::new_incremental_inner(dictionary, code, max_correction_edits, None, cancellation)
    }

    /// Builds a refresh analysis, reusing safe graph and dictionary-match prefixes.
    pub fn new_incremental(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
    ) -> Self {
        Self::new_incremental_inner(dictionary, code, max_correction_edits, previous, None)
            .expect("analysis without cancellation always completes")
    }

    /// Cancellable variant of [`Self::new_incremental`].
    pub fn new_incremental_cancellable(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
        cancellation: &AtomicBool,
    ) -> Option<Self> {
        Self::new_incremental_inner(
            dictionary,
            code,
            max_correction_edits,
            previous,
            Some(cancellation),
        )
    }

    fn new_incremental_inner(
        dictionary: &MemoryDictionary,
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Self> {
        if is_cancelled(cancellation) {
            return None;
        }
        let graph =
            PinyinGraph::new_incremental(code, 0, previous.map(|analysis| &analysis.pinyin_graph));
        let (edges, pinyin_match_cache) = segment_edges_inner_with_graph(
            dictionary,
            code,
            Some(&graph),
            cancellation,
            previous.map(|analysis| &analysis.pinyin_match_cache),
        )?;
        let (correction_graph, correction_edges, correction_match_cache) =
            if max_correction_edits == 0 {
                (None, Vec::new(), None)
            } else {
                let correction_graph = PinyinGraph::new_incremental(
                    code,
                    max_correction_edits,
                    previous.and_then(|analysis| analysis.correction_graph.as_ref()),
                );
                let (correction_edges, correction_match_cache) = pinyin_code_edges_with_graph(
                    dictionary,
                    &correction_graph,
                    max_correction_edits,
                    cancellation,
                    previous.and_then(|analysis| analysis.correction_match_cache.as_ref()),
                )?;
                (
                    Some(correction_graph),
                    correction_edges,
                    Some(correction_match_cache),
                )
            };
        Some(Self {
            code: code.to_owned(),
            edges,
            correction_edges,
            pinyin_graph: graph,
            correction_graph,
            pinyin_match_cache,
            correction_match_cache,
        })
    }

    /// Original query analyzed by this object.
    pub fn code(&self) -> &str {
        &self.code
    }
}

/// Converts one code query to immutable, deterministically sorted candidates.
pub fn exact_candidates(dictionary: &MemoryDictionary, code: &str, limit: usize) -> Vec<Candidate> {
    exact_candidates_inner(dictionary, code, None, limit, &mut |_| {}, None).unwrap_or_default()
}

/// Scores all exact entries of one category before retaining its best choices.
pub fn exact_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    code: &str,
    kind: CandidateKind,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    exact_candidates_inner(dictionary, code, Some(kind), limit, &mut rank, cancellation)
}

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
pub fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    kind: CandidateKind,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(MAX_CANDIDATES);
    let mut candidates = Vec::with_capacity(limit);
    if limit == 0 || analysis.code.is_empty() {
        return Some(candidates);
    }
    let input_len = analysis.code.chars().count();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    for edge in analysis
        .edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end == input_len && edge.kind == SegmentKind::Exact)
    {
        if is_cancelled(cancellation) {
            return None;
        }
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            let entry_kind = dictionary_candidate_kind(&entry.text);
            if entry_kind != kind {
                continue;
            }
            let mut candidate = Candidate {
                id: 0,
                text: entry.text.clone(),
                kind: entry_kind,
                consumed_code_len,
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(entry.weight, &entry.text)
                    .saturating_sub(edge.penalty_q16),
                annotation: (edge.penalty_q16 > 0 && edge.correction_edits == 0)
                    .then(|| "abbrev".to_owned()),
            };
            rank(&mut candidate);
            retain_ranked_candidate(&mut candidates, candidate, limit);
        }
    }
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.id = (index as u32).saturating_add(1);
    }
    Some(candidates)
}

/// Returns all exact dictionary texts that cover the complete analyzed input.
pub fn exact_texts_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
) -> BTreeSet<String> {
    let input_len = analysis.code.chars().count();
    analysis
        .edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end == input_len && edge.kind == SegmentKind::Exact)
        .flat_map(|edge| lookup_edge_entries(dictionary, edge, usize::MAX))
        .map(|entry| entry.text.clone())
        .collect()
}

fn exact_candidates_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    kind: Option<CandidateKind>,
    limit: usize,
    rank: &mut impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    if is_cancelled(cancellation) {
        return None;
    }
    let limit = limit.min(MAX_CANDIDATES);
    let mut candidates = Vec::with_capacity(limit);
    if limit == 0 {
        return Some(candidates);
    }
    let consumed_code_len = u16::try_from(code.chars().count()).unwrap_or(u16::MAX);
    for entry in dictionary.lookup(code, usize::MAX) {
        if is_cancelled(cancellation) {
            return None;
        }
        let entry_kind = dictionary_candidate_kind(&entry.text);
        if kind.is_some_and(|kind| kind != entry_kind) {
            continue;
        }
        let mut candidate = Candidate {
            id: 0,
            text: entry.text.clone(),
            kind: entry_kind,
            consumed_code_len,
            code: entry.code.clone(),
            source: CandidateSource::Dictionary,
            score_q16: entry_score_q16(entry.weight, &entry.text),
            annotation: None,
        };
        rank(&mut candidate);
        retain_ranked_candidate(&mut candidates, candidate, limit);
    }
    if is_cancelled(cancellation) {
        return None;
    }
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.id = (index as u32).saturating_add(1);
    }
    Some(candidates)
}

/// Recalls complete dictionary entries through bounded mixed spelling paths.
pub fn abbreviation_candidates(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    limit: usize,
) -> Vec<Candidate> {
    abbreviation_candidates_inner(dictionary, abbreviation, limit, None).unwrap_or_default()
}

/// Cancellable variant of [`abbreviation_candidates`].
pub fn abbreviation_candidates_cancellable(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    abbreviation_candidates_inner(dictionary, abbreviation, limit, Some(cancellation))
}

fn abbreviation_candidates_inner(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(MAX_PREFIX_ENTRIES);
    if abbreviation.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let mut candidates = Vec::new();
    if abbreviation.chars().count() == 1 {
        if let Some(initial) = abbreviation.chars().next() {
            for code in dictionary
                .single_syllable_codes_for_initial(initial)
                .take(MAX_ABBREVIATION_CODES)
            {
                if is_cancelled(cancellation) {
                    return None;
                }
                let omitted = i32::try_from(code.len().saturating_sub(1)).unwrap_or(i32::MAX);
                let spelling_penalty = omitted.saturating_mul(SPELLING_OMISSION_PENALTY_Q16);
                for entry in dictionary.lookup(code, MAX_EDGE_ENTRIES) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if entry.text.chars().count() != 1 {
                        continue;
                    }
                    candidates.push(Candidate {
                        id: 0,
                        text: entry.text.clone(),
                        kind: dictionary_candidate_kind(&entry.text),
                        consumed_code_len: u16::try_from(abbreviation.chars().count())
                            .unwrap_or(u16::MAX),
                        code: abbreviation.to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16: entry_score_q16(entry.weight, &entry.text)
                            .saturating_sub(spelling_penalty),
                        annotation: Some("abbrev".to_owned()),
                    });
                    candidates.sort_by(candidate_order);
                    if candidates.len() > limit {
                        candidates.truncate(limit);
                    }
                }
            }
        }
    }
    let spelling_matches = match cancellation {
        Some(token) => dictionary.codes_matching_spelling_cancellable(
            abbreviation,
            MAX_SPELLING_STATES,
            MAX_ABBREVIATION_CODES,
            token,
        )?,
        None => dictionary.codes_matching_spelling(
            abbreviation,
            MAX_SPELLING_STATES,
            MAX_ABBREVIATION_CODES,
        ),
    };
    if is_cancelled(cancellation) {
        return None;
    }
    for spelling_match in spelling_matches {
        if is_cancelled(cancellation) {
            return None;
        }
        let omitted = i32::try_from(spelling_match.omitted_letters).unwrap_or(i32::MAX);
        let spelling_penalty = omitted.saturating_mul(SPELLING_OMISSION_PENALTY_Q16);
        for entry in dictionary.lookup(&spelling_match.code, MAX_EDGE_ENTRIES) {
            if is_cancelled(cancellation) {
                return None;
            }
            if abbreviation.chars().count() == 1 && entry.text.chars().count() != 1 {
                continue;
            }
            candidates.push(Candidate {
                id: 0,
                text: entry.text.clone(),
                kind: dictionary_candidate_kind(&entry.text),
                consumed_code_len: u16::try_from(abbreviation.chars().count()).unwrap_or(u16::MAX),
                code: abbreviation.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(entry.weight, &entry.text)
                    .saturating_sub(spelling_penalty),
                annotation: Some("abbrev".to_owned()),
            });
            candidates.sort_by(candidate_order);
            if candidates.len() > limit {
                candidates.truncate(limit);
            }
        }
    }
    candidates.sort_by(candidate_order);
    Some(candidates)
}

/// Recalls dictionary entries whose complete code begins with an unfinished input.
/// The query is only intended for a final partial segment and is never a complete
/// commit path by itself.
pub fn prefix_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
) -> Vec<Candidate> {
    prefix_candidates_inner(dictionary, code, limit, None).unwrap_or_default()
}

/// Cancellable variant of [`prefix_candidates`].
pub fn prefix_candidates_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    prefix_candidates_inner(dictionary, code, limit, Some(cancellation))
}

/// Recalls unfinished-syllable entries using a refresh's shared query analysis.
pub fn prefix_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
) -> Vec<Candidate> {
    prefix_candidates_inner(dictionary, analysis.code(), limit, None).unwrap_or_default()
}

/// Cancellable variant of [`prefix_candidates_with_analysis`].
pub fn prefix_candidates_with_analysis_cancellable(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    prefix_candidates_inner(dictionary, analysis.code(), limit, Some(cancellation))
}

fn prefix_candidates_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(MAX_PREFIX_ENTRIES);
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }

    let mut candidates = Vec::new();
    let single_initial = code.chars().count() == 1;
    let full_codes = if single_initial {
        dictionary
            .single_syllable_codes_for_initial(code.chars().next().expect("single char exists"))
            .take(MAX_PREFIX_CODES)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    } else {
        match cancellation {
            Some(token) => dictionary.ranked_codes_with_prefix_cancellable(
                code,
                MAX_SPELLING_STATES,
                MAX_PREFIX_CODES,
                token,
            )?,
            None => {
                dictionary.ranked_codes_with_prefix(code, MAX_SPELLING_STATES, MAX_PREFIX_CODES)
            }
        }
    };
    for full_code in &full_codes {
        if is_cancelled(cancellation) {
            return None;
        }
        for entry in dictionary.lookup(full_code, MAX_EDGE_ENTRIES) {
            if is_cancelled(cancellation) {
                return None;
            }
            if single_initial && entry.text.chars().count() != 1 {
                continue;
            }
            candidates.push(Candidate {
                id: 0,
                text: entry.text.clone(),
                kind: dictionary_candidate_kind(&entry.text),
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(entry.weight, &entry.text).saturating_sub(
                    i32::try_from(
                        entry
                            .code
                            .chars()
                            .count()
                            .saturating_sub(code.chars().count()),
                    )
                    .unwrap_or(i32::MAX)
                    .saturating_mul(PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16),
                ),
                annotation: None,
            });
            candidates.sort_by(candidate_order);
            if candidates.len() > limit {
                candidates.truncate(limit);
            }
        }
    }
    candidates.sort_by(candidate_order);
    Some(candidates)
}

/// Returns dictionary entries that can consume one leading word or character.
///
/// Only exact edges that stop before the end of the residual input are partial
/// choices. Whole-input candidates stay in the sentence group, and unfinished
/// syllable recall remains handled by [`prefix_candidates`].
pub fn prefix_unit_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    kind: CandidateKind,
    limit: usize,
) -> Vec<Candidate> {
    prefix_unit_candidates_inner(dictionary, code, kind, limit, None, &mut |_| {}, None)
        .unwrap_or_default()
}

/// Cancellable variant of [`prefix_unit_candidates`].
pub fn prefix_unit_candidates_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    kind: CandidateKind,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    prefix_unit_candidates_inner(
        dictionary,
        code,
        kind,
        limit,
        None,
        &mut |_| {},
        Some(cancellation),
    )
}

/// Returns leading word or character choices from a refresh's shared analysis.
pub fn prefix_unit_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    kind: CandidateKind,
    limit: usize,
) -> Vec<Candidate> {
    prefix_unit_candidates_inner(
        dictionary,
        analysis.code(),
        kind,
        limit,
        Some(analysis),
        &mut |_| {},
        None,
    )
    .unwrap_or_default()
}

/// Cancellable variant of [`prefix_unit_candidates_with_analysis`].
pub fn prefix_unit_candidates_with_analysis_cancellable(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    kind: CandidateKind,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    prefix_unit_candidates_inner(
        dictionary,
        analysis.code(),
        kind,
        limit,
        Some(analysis),
        &mut |_| {},
        Some(cancellation),
    )
}

/// Applies runtime scoring before pruning leading word or character choices.
pub fn prefix_unit_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    kind: CandidateKind,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    prefix_unit_candidates_inner(
        dictionary,
        analysis.code(),
        kind,
        limit,
        Some(analysis),
        &mut rank,
        cancellation,
    )
}

fn prefix_unit_candidates_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    kind: CandidateKind,
    limit: usize,
    analysis: Option<&SegmentationAnalysis>,
    rank: &mut impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    if code.is_empty() || limit == 0 || kind == CandidateKind::Sentence {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let code_len = code.chars().count();
    let limit = limit.min(MAX_CANDIDATES);
    let mut candidates = Vec::with_capacity(limit);
    let owned_analysis = if analysis.is_none() {
        Some(SegmentationAnalysis::new_inner(
            dictionary,
            code,
            0,
            cancellation,
        )?)
    } else {
        None
    };
    let analysis = analysis.or(owned_analysis.as_ref())?;
    let edges = &analysis.edges;
    let complete_texts = exact_texts_with_analysis(dictionary, analysis);
    for edge in edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end < code_len && edge.kind == SegmentKind::Exact)
    {
        if is_cancelled(cancellation) {
            return None;
        }
        let consumed_code_len = u16::try_from(edge.end).unwrap_or(u16::MAX);
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            let text_len = entry.text.chars().count();
            if complete_texts.contains(&entry.text) {
                continue;
            }
            let matches_kind = match kind {
                CandidateKind::Word => text_len > 1,
                CandidateKind::Character => text_len == 1,
                CandidateKind::Sentence => false,
            };
            if !matches_kind {
                continue;
            }
            let mut candidate = Candidate {
                id: 0,
                text: entry.text.clone(),
                kind,
                consumed_code_len,
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(entry.weight, &entry.text)
                    .saturating_sub(edge.penalty_q16),
                annotation: None,
            };
            rank(&mut candidate);
            retain_ranked_candidate(&mut candidates, candidate, limit);
        }
    }
    (!is_cancelled(cancellation)).then_some(candidates)
}

fn retain_ranked_candidate(candidates: &mut Vec<Candidate>, candidate: Candidate, limit: usize) {
    let order = |left: &Candidate, right: &Candidate| {
        candidate_order(left, right)
            .then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
    };
    if let Some(index) = candidates
        .iter()
        .position(|existing| existing.text == candidate.text && existing.kind == candidate.kind)
    {
        if order(&candidate, &candidates[index]) != Ordering::Less {
            return;
        }
        candidates.remove(index);
    }
    let index = candidates
        .binary_search_by(|existing| order(existing, &candidate))
        .unwrap_or_else(|index| index);
    if index < limit {
        candidates.insert(index, candidate);
        candidates.truncate(limit);
    }
}

/// Generates exact, final-partial, and raw edges with a deterministic cap.
/// Dictionary keys are used as a compact pinyin syllable trie for now; the
/// scan remains bounded in retained memory and never guesses polyphone readings.
pub fn segment_edges(dictionary: &MemoryDictionary, code: &str) -> Vec<SegmentEdge> {
    segment_edges_inner(dictionary, code, None).unwrap_or_default()
}

/// Returns segmentation edges unless cancellation is requested while scanning.
pub fn segment_edges_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    cancellation: &AtomicBool,
) -> Option<Vec<SegmentEdge>> {
    segment_edges_inner(dictionary, code, Some(cancellation))
}

fn segment_edges_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    let graph = Some(PinyinGraph::new(code, 0));
    segment_edges_inner_with_graph(dictionary, code, graph.as_ref(), cancellation, None)
        .map(|(edges, _)| edges)
}

fn segment_edges_inner_with_graph(
    dictionary: &MemoryDictionary,
    code: &str,
    graph: Option<&PinyinGraph>,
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
        let mut key = String::with_capacity(chars.len() - start);
        for end in (start + 1)..=chars.len() {
            if is_cancelled(cancellation) {
                return None;
            }
            key.push(chars[end - 1]);
            let exact = !dictionary.lookup(&key, 1).is_empty();
            if !exact && dictionary.codes_with_prefix(&key).next().is_none() {
                // No dictionary code can match a longer substring from this
                // start, so stop scanning the remaining suffixes.
                break;
            }
            if !exact {
                continue;
            }
            has_exact_tail |= end == chars.len();
            edges.push(SegmentEdge {
                start,
                end,
                code: key.clone(),
                reading: None,
                kind: SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
            });
        }

        // Only the suffix at the current input end may be partial. A complete
        // exact edge wins over a prefix edge for the same range.
        if !has_exact_tail {
            let suffix: String = chars[start..].iter().collect();
            if dictionary.codes_with_prefix(&suffix).next().is_some() {
                edges.push(SegmentEdge {
                    start,
                    end: chars.len(),
                    code: suffix,
                    reading: None,
                    kind: SegmentKind::Partial,
                    penalty_q16: 1 << 12,
                    correction_edits: 0,
                });
            }
        }

        // Raw edges preserve coverage and provide the explicit fallback path.
        edges.push(SegmentEdge {
            start,
            end: start + 1,
            code: chars[start].to_string(),
            reading: None,
            kind: SegmentKind::Raw,
            penalty_q16: 1 << 16,
            correction_edits: 0,
        });
    }
    let pinyin_match_cache = if let Some(graph) = graph {
        let (pinyin_edges, cache) =
            pinyin_code_edges_with_graph(dictionary, graph, 0, cancellation, previous_match_cache)?;
        edges.extend(pinyin_edges);
        cache
    } else {
        yivacy_dict::PinyinGraphMatchCache::default()
    };
    if is_cancelled(cancellation) {
        return None;
    }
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
    let non_raw_limit = MAX_SEGMENT_EDGES.saturating_sub(raw_edges.len());
    if ranked_edges.len() > non_raw_limit {
        // Retain a complete exact route before filling the remaining edge budget.
        let mut by_start = vec![Vec::new(); chars.len()];
        for (index, edge) in ranked_edges.iter().enumerate() {
            if edge.kind == SegmentKind::Exact {
                by_start[edge.start].push(index);
            }
        }
        let mut can_complete = vec![false; chars.len() + 1];
        can_complete[chars.len()] = true;
        let mut next_edge = vec![None; chars.len()];
        for start in (0..chars.len()).rev() {
            if let Some(index) = by_start[start]
                .iter()
                .copied()
                .find(|index| can_complete[ranked_edges[*index].end])
            {
                can_complete[start] = true;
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
        ranked_edges = ranked_edges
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
            .take(non_raw_limit)
            .collect();
    }
    ranked_edges.extend(raw_edges);
    ranked_edges.sort_by(edge_order);
    ranked_edges.truncate(MAX_SEGMENT_EDGES);
    Some((ranked_edges, pinyin_match_cache))
}

fn pinyin_code_edges_with_graph(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    max_correction_edits: u8,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, yivacy_dict::PinyinGraphMatchCache)> {
    if is_cancelled(cancellation) {
        return None;
    }
    let (matches, cache) = dictionary.codes_matching_pinyin_graph_incremental(
        graph,
        max_correction_edits,
        MAX_PINYIN_GRAPH_STATES_PER_START,
        MAX_PINYIN_CODE_MATCHES,
        previous_match_cache,
        cancellation,
    )?;
    if is_cancelled(cancellation) {
        return None;
    }
    Some((
        matches
            .into_iter()
            .map(|matched| SegmentEdge {
                start: matched.start,
                end: matched.end,
                code: matched.code,
                reading: Some(matched.syllables),
                kind: if matched.is_partial {
                    SegmentKind::Partial
                } else {
                    SegmentKind::Exact
                },
                penalty_q16: i32::from(matched.correction_edits)
                    .saturating_mul(CORRECTION_EDIT_PENALTY_Q16)
                    .saturating_add(matched.match_penalty),
                correction_edits: matched.correction_edits,
            })
            .collect(),
        cache,
    ))
}

/// Chooses one stable full-coverage view of the DAG for a snapshot.
pub fn best_segments(
    dictionary: &MemoryDictionary,
    code: &str,
) -> Result<Vec<Segment>, YivacyError> {
    best_segments_inner(dictionary, code, None)?
        .ok_or_else(|| YivacyError::new(yivacy_types::ErrorCode::Internal))
}

/// Chooses segments while allowing a refresh to stop cooperatively.
pub fn best_segments_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    cancellation: &AtomicBool,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    best_segments_inner(dictionary, code, Some(cancellation))
}

fn best_segments_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    if code.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let Some(edges) = segment_edges_inner(dictionary, code, cancellation) else {
        return Ok(None);
    };
    best_segments_from_edges(code, &edges, cancellation)
}

/// Chooses segments from a candidate refresh's shared analysis.
pub fn best_segments_with_analysis_cancellable(
    analysis: &SegmentationAnalysis,
    cancellation: &AtomicBool,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    best_segments_from_edges(analysis.code(), &analysis.edges, Some(cancellation))
}

/// Chooses segments from an already-built analysis without cancellation.
pub fn best_segments_with_analysis(
    analysis: &SegmentationAnalysis,
) -> Result<Vec<Segment>, YivacyError> {
    best_segments_from_edges(analysis.code(), &analysis.edges, None)?
        .ok_or_else(|| YivacyError::new(yivacy_types::ErrorCode::Internal))
}

fn best_segments_from_edges(
    code: &str,
    edges: &[SegmentEdge],
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    if code.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if is_cancelled(cancellation) {
        return Ok(None);
    }
    let chars: Vec<char> = code.chars().collect();
    let mut by_start = vec![Vec::new(); chars.len()];
    for edge in edges.iter().cloned() {
        if edge.start < chars.len() {
            by_start[edge.start].push(edge);
        }
    }
    for values in &mut by_start {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        values.sort_by(edge_order);
    }

    #[derive(Clone)]
    struct State {
        cost: i32,
        edge_indexes: Vec<(usize, usize)>,
    }
    let mut states: Vec<Option<State>> = vec![None; chars.len() + 1];
    states[0] = Some(State {
        cost: 0,
        edge_indexes: Vec::new(),
    });
    for start in 0..chars.len() {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let Some(state) = states[start].clone() else {
            continue;
        };
        for (edge_index, edge) in by_start[start].iter().enumerate() {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let next = edge.end;
            if next > chars.len() {
                continue;
            }
            let candidate = State {
                cost: state.cost.saturating_add(edge.penalty_q16),
                edge_indexes: state
                    .edge_indexes
                    .iter()
                    .copied()
                    .chain(std::iter::once((start, edge_index)))
                    .collect(),
            };
            let replace = states[next].as_ref().is_none_or(|current| {
                candidate.cost < current.cost
                    || (candidate.cost == current.cost
                        && candidate.edge_indexes.len() < current.edge_indexes.len())
            });
            if replace {
                states[next] = Some(candidate);
            }
        }
    }

    let Some(state) = states[chars.len()].as_ref() else {
        return Ok(Some(Vec::new()));
    };
    let mut segments = Vec::with_capacity(state.edge_indexes.len());
    for (start, edge_index) in &state.edge_indexes {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let edge = &by_start[*start][*edge_index];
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

#[derive(Clone, Debug)]
struct PartialPath {
    shared: Arc<SharedPathNode>,
    history_cache: Arc<OnceLock<Vec<String>>>,
    score_q16: i32,
    octagram_score_q16: i32,
    user_score_q16: i32,
    edge_count: u16,
    correction_edits: u8,
    abbreviation_used: bool,
    last_word: Arc<str>,
    previous_word: Arc<str>,
}

impl PartialPath {
    fn root(initial_context: &[LearningToken]) -> Self {
        Self {
            shared: SharedPathNode::root(),
            history_cache: Arc::new(OnceLock::new()),
            score_q16: 0,
            octagram_score_q16: 0,
            user_score_q16: 0,
            edge_count: 0,
            correction_edits: 0,
            abbreviation_used: false,
            last_word: initial_context
                .last()
                .map_or_else(|| Arc::from(""), |token| Arc::from(token.text.as_str())),
            previous_word: initial_context
                .iter()
                .rev()
                .nth(1)
                .map_or_else(|| Arc::from(""), |token| Arc::from(token.text.as_str())),
        }
    }
}

#[derive(Debug)]
struct SharedPathNode {
    parent: Option<Arc<SharedPathNode>>,
    word: Arc<str>,
    token: Option<SharedLearningToken>,
    token_count: usize,
    full_text: OnceLock<String>,
}

#[derive(Debug)]
struct SharedLearningToken {
    code: Arc<str>,
    reading: Arc<[String]>,
}

#[derive(Default)]
struct PruneScratch {
    context_counts: HashMap<(Arc<str>, Arc<str>), usize>,
    context_texts: HashMap<(Arc<str>, Arc<str>, u64), usize>,
    text_indices: Vec<(usize, Option<usize>)>,
    selected: Vec<usize>,
}

impl SharedPathNode {
    fn root() -> Arc<Self> {
        Arc::new(Self {
            parent: None,
            word: Arc::from(""),
            token: None,
            token_count: 0,
            full_text: OnceLock::new(),
        })
    }

    fn extend(parent: &Arc<Self>, word: Arc<str>, token: Option<SharedLearningToken>) -> Arc<Self> {
        Arc::new(Self {
            parent: Some(Arc::clone(parent)),
            word,
            token_count: parent.token_count + usize::from(token.is_some()),
            token,
            full_text: OnceLock::new(),
        })
    }

    fn full_text(&self) -> &str {
        self.full_text.get_or_init(|| {
            let mut text = self
                .parent
                .as_ref()
                .map_or_else(String::new, |parent| parent.full_text().to_owned());
            text.push_str(&self.word);
            text
        })
    }

    fn learning_token_texts(&self) -> Vec<String> {
        let mut nodes = Vec::with_capacity(self.token_count);
        let mut current = Some(self);
        while let Some(node) = current {
            if node.token.is_some() {
                nodes.push(node);
            }
            current = node.parent.as_deref();
        }
        nodes
            .into_iter()
            .rev()
            .map(|node| node.word.to_string())
            .collect()
    }

    fn learning_tokens(&self) -> Vec<LearningToken> {
        let mut nodes = Vec::with_capacity(self.token_count);
        let mut current = Some(self);
        while let Some(node) = current {
            if node.token.is_some() {
                nodes.push(node);
            }
            current = node.parent.as_deref();
        }
        nodes
            .into_iter()
            .rev()
            .filter_map(|node| {
                node.token.as_ref().map(|token| LearningToken {
                    code: token.code.to_string(),
                    text: node.word.to_string(),
                    reading: token.reading.to_vec(),
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
struct BeamEdge {
    edge: SegmentEdge,
    learned_entries: Vec<yivacy_dict::DictionaryEntry>,
}

fn learned_entry_reading(
    dictionary: &MemoryDictionary,
    learned: &yivacy_types::LearnedWord,
) -> Option<Vec<String>> {
    if !learned.reading.is_empty() {
        return Some(learned.reading.clone());
    }
    let readings: BTreeSet<Vec<String>> = dictionary
        .lookup(&learned.code, usize::MAX)
        .iter()
        .filter(|entry| entry.text == learned.text && entry.reading_is_authoritative)
        .map(|entry| entry.syllables.clone())
        .collect();
    (readings.len() == 1).then(|| readings.into_iter().next().unwrap_or_default())
}

fn add_learned_edges(
    dictionary: &MemoryDictionary,
    code: &str,
    learned_words: &[yivacy_types::LearnedWord],
    edges_by_start: &mut [Vec<BeamEdge>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    if code.is_empty() || learned_words.is_empty() {
        return Some(());
    }
    let graph = PinyinGraph::new(code, 0);
    let learned_order = |left: &yivacy_types::LearnedWord, right: &yivacy_types::LearnedWord| {
        right
            .preference_q16
            .cmp(&left.preference_q16)
            .then_with(|| left.code.cmp(&right.code))
            .then_with(|| left.text.cmp(&right.text))
            .then_with(|| left.reading.cmp(&right.reading))
    };
    let mut matched_learned_words: Vec<(usize, Vec<String>, Vec<yivacy_pinyin::PinyinGraphMatch>)> =
        Vec::with_capacity(MAX_LEARNED_WORDS_PER_SEARCH);
    for (index, learned) in learned_words.iter().enumerate() {
        if is_cancelled(cancellation) {
            return None;
        }
        if learned.code.is_empty() || learned.text.is_empty() {
            continue;
        }
        let Some(reading) = learned_entry_reading(dictionary, &learned) else {
            continue;
        };
        let matches = graph.matches_reading(&reading, 0, MAX_PINYIN_GRAPH_STATES_PER_START, 4);
        if matches.is_empty() {
            continue;
        }
        let insertion = matched_learned_words
            .binary_search_by(|(existing_index, _, _)| {
                learned_order(&learned_words[*existing_index], learned)
            })
            .unwrap_or_else(|insertion| insertion);
        if insertion >= MAX_LEARNED_WORDS_PER_SEARCH {
            continue;
        }
        matched_learned_words.insert(insertion, (index, reading, matches));
        if matched_learned_words.len() > MAX_LEARNED_WORDS_PER_SEARCH {
            matched_learned_words.pop();
        }
    }
    for (index, reading, matches) in matched_learned_words {
        let learned = &learned_words[index];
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
                code: learned.code.clone(),
                reading: Some(reading.clone()),
                kind: if matched.is_partial {
                    SegmentKind::Partial
                } else {
                    SegmentKind::Exact
                },
                penalty_q16: matched.match_penalty,
                correction_edits: matched.correction_edits,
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
                if !existing.learned_entries.iter().any(|entry| {
                    entry.text == learned_entry.text && entry.syllables == learned_entry.syllables
                }) {
                    existing.learned_entries.push(learned_entry);
                }
            } else {
                edges.push(BeamEdge {
                    edge,
                    learned_entries: vec![learned_entry],
                });
            }
        }
    }
    for edges in edges_by_start {
        edges.sort_by(|left, right| edge_order(&left.edge, &right.edge));
    }
    Some(())
}

/// A decoded candidate paired with its internal word-level path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedCandidate {
    pub candidate: Candidate,
    pub token_path: Vec<LearningToken>,
}

/// Search limits and user-context tuning for one beam decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BeamSearchSettings {
    /// Maximum number of partial paths retained at each input position.
    pub beam_width: usize,
    /// Maximum number of complete candidates returned.
    pub limit: usize,
    /// Percentage of the user-context score added to the path score.
    pub user_context_weight_percent: u8,
    /// Penalty applied for each additional word boundary.
    pub boundary_penalty_units: u8,
    /// Maximum paths retained for each two-word history.
    pub paths_per_context: usize,
}

impl BeamSearchSettings {
    /// Builds settings with the engine's default context tuning.
    pub const fn new(beam_width: usize, candidate_limit: usize) -> Self {
        Self {
            beam_width,
            limit: candidate_limit,
            user_context_weight_percent: DEFAULT_USER_CONTEXT_WEIGHT_PERCENT,
            boundary_penalty_units: DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS,
            paths_per_context: MAX_SENTENCE_CANDIDATES,
        }
    }

    /// Sets the user-context weight, word-boundary penalty, and context diversity.
    pub const fn with_context_settings(
        mut self,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
        paths_per_context: usize,
    ) -> Self {
        self.user_context_weight_percent = user_context_weight_percent;
        self.boundary_penalty_units = boundary_penalty_units;
        self.paths_per_context = paths_per_context;
        self
    }
}

#[derive(Clone, Copy, Default)]
struct BeamScoringContext<'a> {
    context_model: Option<&'a ContextModel>,
    octagram: Option<&'a OctagramModel>,
    initial_context: &'a [LearningToken],
    user_context: Option<&'a dyn ContextScoreSnapshot>,
}

struct BeamModelSettings {
    search: BeamSearchSettings,
    length_bonus_per_character_q16: i32,
    octagram_q16_per_score_point: f64,
}

struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    word: Arc<str>,
    reading: Arc<[String]>,
}

impl PreparedEntryMetadata {
    fn new(
        entry: &yivacy_dict::DictionaryEntry,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Self {
        Self {
            score_q16: entry_score_q16_with_length_bonus(
                entry.weight,
                &entry.text,
                settings.length_bonus_per_character_q16,
            ),
            octagram_word: octagram.map(|model| model.prepare_word(&entry.text)),
            word: Arc::from(entry.text.as_str()),
            reading: if entry.reading_is_authoritative {
                Arc::from(entry.syllables.clone())
            } else {
                Arc::from([])
            },
        }
    }
}

#[derive(Default)]
struct PreparedEntryCache {
    entries: HashMap<usize, PreparedEntryMetadata>,
}

const MAX_CACHED_BEAM_USER_SCORES: usize = 16_384;

/// Scores reused between ordinary and correction beams in one candidate refresh.
///
/// Keep this cache scoped to one immutable user-context snapshot and scoring
/// model. The runtime creates one for each refresh and shares it across both
/// searches.
#[derive(Default)]
pub struct BeamScoreCache {
    octagram_scores: OctagramScoreCache,
    user_scores: HashMap<u64, Vec<CachedUserScore>>,
    cached_user_score_count: usize,
}

struct CachedUserScore {
    history: Vec<String>,
    code: String,
    text: String,
    weight_percent: u8,
    scorer_identity: usize,
    score_q16: i32,
}

impl BeamScoreCache {
    fn user_score_q16(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &[String],
        entry: &yivacy_dict::DictionaryEntry,
        weight_percent: u8,
    ) -> i32 {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        history.hash(&mut hasher);
        entry.code.hash(&mut hasher);
        entry.text.hash(&mut hasher);
        weight_percent.hash(&mut hasher);
        scorer_identity.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(score) = self.user_scores.get(&key).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.history == history
                    && cached.code == entry.code
                    && cached.text == entry.text
                    && cached.weight_percent == weight_percent
                    && cached.scorer_identity == scorer_identity
            })
        }) {
            return score.score_q16;
        }
        let weighted = model
            .score_context_q16(history, &entry.text)
            .saturating_add(model.word_preference_q16(&entry.text))
            .saturating_mul(i32::from(weight_percent))
            / 100;
        let score_q16 = weighted.saturating_add(model.phrase_bonus_q16(&entry.code, &entry.text));
        if self.cached_user_score_count < MAX_CACHED_BEAM_USER_SCORES {
            self.user_scores
                .entry(key)
                .or_default()
                .push(CachedUserScore {
                    history: history.to_vec(),
                    code: entry.code.clone(),
                    text: entry.text.clone(),
                    weight_percent,
                    scorer_identity,
                    score_q16,
                });
            self.cached_user_score_count += 1;
        }
        score_q16
    }
}

impl PreparedEntryCache {
    fn get_or_prepare<'a>(
        &'a mut self,
        entry: &yivacy_dict::DictionaryEntry,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> &'a PreparedEntryMetadata {
        self.entries
            .entry(entry as *const yivacy_dict::DictionaryEntry as usize)
            .or_insert_with(|| PreparedEntryMetadata::new(entry, settings, octagram))
    }
}

impl BeamModelSettings {
    fn new(search: BeamSearchSettings) -> Self {
        Self {
            search,
            length_bonus_per_character_q16: DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16,
            octagram_q16_per_score_point: OCTAGRAM_Q16_PER_SCORE_POINT,
        }
    }
}

impl BeamScoringContext<'_> {
    fn extension_score_q16(
        &self,
        path: &PartialPath,
        entry: &yivacy_dict::DictionaryEntry,
        ends_input: bool,
        settings: &BeamModelSettings,
        edge_penalty_q16: i32,
    ) -> (i32, i32, i32) {
        let prepared_context = self.prepared_octagram_context(path);
        let prepared_entry = PreparedEntryMetadata::new(entry, settings, self.octagram);
        self.extension_score_q16_cached(
            path,
            entry,
            ends_input,
            settings,
            edge_penalty_q16,
            None,
            prepared_context.as_ref(),
            Some(&prepared_entry),
        )
    }

    fn prepared_octagram_context(&self, path: &PartialPath) -> Option<PreparedOctagramContext> {
        self.octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map(|model| model.prepare_context_parts(&path.previous_word, &path.last_word))
    }

    fn extension_score_q16_cached(
        &self,
        path: &PartialPath,
        entry: &yivacy_dict::DictionaryEntry,
        ends_input: bool,
        settings: &BeamModelSettings,
        edge_penalty_q16: i32,
        mut score_cache: Option<&mut BeamScoreCache>,
        prepared_context: Option<&PreparedOctagramContext>,
        prepared_entry: Option<&PreparedEntryMetadata>,
    ) -> (i32, i32, i32) {
        let octagram_score = self
            .octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map_or(0, |model| {
                let raw_score = if let Some(cache) = score_cache.as_deref_mut() {
                    if let Some(context) = prepared_context {
                        if let Some(word) =
                            prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                        {
                            cache
                                .octagram_scores
                                .score(model, context, word, ends_input)
                        } else {
                            let word = model.prepare_word(&entry.text);
                            cache
                                .octagram_scores
                                .score(model, context, &word, ends_input)
                        }
                    } else {
                        let context =
                            model.prepare_context_parts(&path.previous_word, &path.last_word);
                        if let Some(word) =
                            prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                        {
                            cache
                                .octagram_scores
                                .score(model, &context, word, ends_input)
                        } else {
                            let word = model.prepare_word(&entry.text);
                            cache
                                .octagram_scores
                                .score(model, &context, &word, ends_input)
                        }
                    }
                } else if let Some(context) = prepared_context {
                    if let Some(word) =
                        prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                    {
                        model.score_prepared_word(context, word, ends_input)
                    } else {
                        model.score_prepared(context, &entry.text, ends_input)
                    }
                } else {
                    let context = match (path.previous_word.is_empty(), path.last_word.is_empty()) {
                        (true, true) => String::new(),
                        (true, false) => path.last_word.to_string(),
                        (false, true) => path.previous_word.to_string(),
                        (false, false) => format!("{}{}", path.previous_word, path.last_word),
                    };
                    model.score(&context, &entry.text, ends_input)
                };
                octagram_score_q16_with_scale(raw_score, settings.octagram_q16_per_score_point)
            });
        let user_score_q16 = self.user_context.map_or(0, |model| {
            let history = path.history_cache.get_or_init(|| {
                let mut history = Vec::with_capacity(
                    self.initial_context
                        .len()
                        .saturating_add(path.shared.token_count),
                );
                if path.shared.token_count == 0 && path.edge_count > 0 {
                    if !path.previous_word.is_empty() {
                        history.push(path.previous_word.to_string());
                    }
                    if !path.last_word.is_empty() {
                        history.push(path.last_word.to_string());
                    }
                } else {
                    history.extend(self.initial_context.iter().map(|token| token.text.clone()));
                    history.extend(path.shared.learning_token_texts());
                }
                history
            });
            let weight_percent = settings.search.user_context_weight_percent.min(
                yivacy_rules::ENGINE_RULES
                    .decoder
                    .max_user_context_weight_percent,
            );
            if let Some(cache) = score_cache.as_deref_mut() {
                cache.user_score_q16(model, history, entry, weight_percent)
            } else {
                let weighted = model
                    .score_context_q16(history, &entry.text)
                    .saturating_add(model.word_preference_q16(&entry.text))
                    .saturating_mul(i32::from(weight_percent))
                    / 100;
                weighted.saturating_add(model.phrase_bonus_q16(&entry.code, &entry.text))
            }
        });
        let score = path
            .score_q16
            .saturating_add(prepared_entry.map_or_else(
                || {
                    entry_score_q16_with_length_bonus(
                        entry.weight,
                        &entry.text,
                        settings.length_bonus_per_character_q16,
                    )
                },
                |metadata| metadata.score_q16,
            ))
            .saturating_add(self.context_model.map_or(0, |model| {
                model.score_q16(&path.previous_word, &path.last_word, &entry.text)
            }))
            .saturating_add(user_score_q16)
            .saturating_add(octagram_score)
            .saturating_sub(if path.edge_count == 0 {
                0
            } else {
                i32::from(
                    settings.search.boundary_penalty_units.min(
                        yivacy_rules::ENGINE_RULES
                            .decoder
                            .max_segment_boundary_penalty_units,
                    ),
                )
                .saturating_mul(SEGMENT_BOUNDARY_Q16_PER_UNIT)
            })
            .saturating_sub(edge_penalty_q16);
        (
            score,
            path.octagram_score_q16.saturating_add(octagram_score),
            path.user_score_q16.saturating_add(user_score_q16),
        )
    }
}

fn expand_beam_entry(
    beams: &mut [Vec<PartialPath>],
    path: &PartialPath,
    edge: &SegmentEdge,
    metadata: &PreparedEntryMetadata,
    keep_learning_tokens: bool,
    search: BeamSearchSettings,
    prune_scratch: &mut PruneScratch,
    cancellation: Option<&AtomicBool>,
    scores: (i32, i32, i32),
) -> Option<()> {
    if is_cancelled(cancellation) {
        return None;
    }
    let end = edge.end;
    let token = keep_learning_tokens.then(|| SharedLearningToken {
        code: Arc::from(edge.code.as_str()),
        reading: Arc::clone(&metadata.reading),
    });
    let shared = SharedPathNode::extend(&path.shared, Arc::clone(&metadata.word), token);
    let (score_q16, octagram_score_q16, user_score_q16) = scores;
    let target = beams.get_mut(end)?;
    target.push(PartialPath {
        shared,
        history_cache: Arc::new(OnceLock::new()),
        score_q16,
        octagram_score_q16,
        user_score_q16,
        edge_count: path.edge_count.saturating_add(1),
        correction_edits: path.correction_edits.saturating_add(edge.correction_edits),
        abbreviation_used: path.abbreviation_used
            || (edge.kind == SegmentKind::Exact && edge.penalty_q16 > 0),
        last_word: Arc::clone(&metadata.word),
        previous_word: Arc::clone(&path.last_word),
    });
    if target.len() >= search.beam_width.saturating_mul(2).max(32) {
        prune_paths(
            target,
            search.beam_width,
            search.paths_per_context,
            prune_scratch,
        );
    }
    Some(())
}

fn retain_scored_entry<'a>(
    entries: &mut Vec<(&'a yivacy_dict::DictionaryEntry, (i32, i32, i32))>,
    entry: &'a yivacy_dict::DictionaryEntry,
    scores: (i32, i32, i32),
) {
    if let Some(existing_index) = entries
        .iter()
        .position(|(existing, _)| existing.text == entry.text)
    {
        if scores.0 <= entries[existing_index].1 .0 {
            return;
        }
        entries.remove(existing_index);
    }
    let index = entries
        .binary_search_by(|(existing, existing_scores)| {
            existing_scores
                .0
                .cmp(&scores.0)
                .reverse()
                .then_with(|| existing.text.cmp(&entry.text))
                .then_with(|| existing.code.cmp(&entry.code))
        })
        .unwrap_or_else(|index| index);
    if index < MAX_EDGE_ENTRIES {
        entries.insert(index, (entry, scores));
        entries.truncate(MAX_EDGE_ENTRIES);
    }
}

/// Scores one dictionary row with the same context path used by beam edges.
/// This is used by exact and leading-word rows before their category cap.
pub fn score_dictionary_entry_with_context(
    entry: &yivacy_dict::DictionaryEntry,
    ends_input: bool,
    search: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> (i32, Option<String>) {
    let scoring = BeamScoringContext {
        context_model: None,
        octagram,
        initial_context,
        user_context,
    };
    let path = PartialPath::root(initial_context);
    let settings = BeamModelSettings::new(search);
    let (score, octagram_score, user_score) =
        scoring.extension_score_q16(&path, entry, ends_input, &settings, 0);
    let base_score = entry_score_q16_with_length_bonus(
        entry.weight,
        &entry.text,
        settings.length_bonus_per_character_q16,
    );
    (
        score.saturating_sub(base_score),
        candidate_annotations(octagram_score, user_score, false),
    )
}

/// Finds complete multi-entry paths through a code string with a fixed beam.
/// Partial edges are intentionally excluded from final paths.
/// Finds complete paths with the deterministic no-model fallback scorer.
pub fn beam_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
) -> Vec<Candidate> {
    beam_candidates_with_context(dictionary, code, beam_width, limit, None)
}

/// Finds complete paths with optional trigram/bigram/unigram context scores.
pub fn beam_candidates_with_context(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    context: Option<&ContextModel>,
) -> Vec<Candidate> {
    beam_candidates_with_defaults(
        dictionary,
        code,
        BeamSearchSettings::new(beam_width, limit),
        BeamScoringContext {
            context_model: context,
            octagram: None,
            initial_context: &[],
            user_context: None,
        },
        None,
    )
    .unwrap_or_default()
    .into_iter()
    .map(|decoded| decoded.candidate)
    .collect()
}

/// Finds complete paths with Octagram collocation scores added during path expansion.
/// A prior selection in this composition gives even a single residual edge context.
pub fn beam_candidates_with_octagram(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    octagram: Option<&OctagramModel>,
) -> Vec<Candidate> {
    beam_candidates_with_defaults(
        dictionary,
        code,
        BeamSearchSettings::new(beam_width, limit),
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context: &[],
            user_context: None,
        },
        None,
    )
    .unwrap_or_default()
    .into_iter()
    .map(|decoded| decoded.candidate)
    .collect()
}

/// Finds complete paths with Octagram and immutable user-context scores.
pub fn beam_candidates_with_user_context(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> Vec<DecodedCandidate> {
    beam_candidates_with_user_context_settings(
        dictionary,
        code,
        BeamSearchSettings::new(beam_width, limit),
        octagram,
        initial_context,
        user_context,
    )
}

/// Finds complete paths with configurable context weight, boundary penalty and
/// per-context path diversity.
pub fn beam_candidates_with_user_context_settings(
    dictionary: &MemoryDictionary,
    code: &str,
    settings: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> Vec<DecodedCandidate> {
    beam_candidates_with_model_settings(
        dictionary,
        code,
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        BeamModelSettings::new(settings),
        None,
        None,
    )
    .unwrap_or_default()
}

/// Cancellable variant of [`beam_candidates_with_user_context`].
pub fn beam_candidates_with_user_context_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    settings: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: &AtomicBool,
) -> Option<Vec<DecodedCandidate>> {
    beam_candidates_with_model_settings(
        dictionary,
        code,
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        BeamModelSettings::new(settings),
        None,
        Some(cancellation),
    )
}

/// Finds complete paths from an analysis shared by the current refresh.
pub fn beam_candidates_with_user_context_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> Vec<DecodedCandidate> {
    beam_candidates_with_model_settings(
        dictionary,
        analysis.code(),
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        BeamModelSettings::new(settings),
        Some(analysis),
        None,
    )
    .unwrap_or_default()
}

/// Cached variant of [`beam_candidates_with_user_context_analysis`].
///
/// The caller may reuse `score_cache` for the correction beam in the same
/// refresh, while passing the same scoring model and user-context snapshot.
#[allow(clippy::too_many_arguments)]
pub fn beam_candidates_with_user_context_analysis_cached(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    score_cache: &mut BeamScoreCache,
) -> Vec<DecodedCandidate> {
    beam_candidates_with_model_settings_cached(
        dictionary,
        analysis.code(),
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        BeamModelSettings::new(settings),
        Some(analysis),
        None,
        score_cache,
    )
    .unwrap_or_default()
}

/// Cancellable variant of [`beam_candidates_with_user_context_analysis`].
pub fn beam_candidates_with_user_context_analysis_cancellable(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: &AtomicBool,
) -> Option<Vec<DecodedCandidate>> {
    beam_candidates_with_model_settings(
        dictionary,
        analysis.code(),
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        BeamModelSettings::new(settings),
        Some(analysis),
        Some(cancellation),
    )
}

/// Cancellable cached variant of [`beam_candidates_with_user_context_analysis`].
#[allow(clippy::too_many_arguments)]
pub fn beam_candidates_with_user_context_analysis_cancellable_cached(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: &AtomicBool,
    score_cache: &mut BeamScoreCache,
) -> Option<Vec<DecodedCandidate>> {
    beam_candidates_with_model_settings_cached(
        dictionary,
        analysis.code(),
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        BeamModelSettings::new(settings),
        Some(analysis),
        Some(cancellation),
        score_cache,
    )
}

/// Cancellable variant of [`beam_candidates_with_octagram`].
pub fn beam_candidates_with_octagram_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    octagram: Option<&OctagramModel>,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    beam_candidates_with_defaults(
        dictionary,
        code,
        BeamSearchSettings::new(beam_width, limit),
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context: &[],
            user_context: None,
        },
        Some(cancellation),
    )
    .map(|decoded| {
        decoded
            .into_iter()
            .map(|decoded| decoded.candidate)
            .collect()
    })
}

fn beam_candidates_with_defaults(
    dictionary: &MemoryDictionary,
    code: &str,
    search: BeamSearchSettings,
    scoring: BeamScoringContext<'_>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<DecodedCandidate>> {
    beam_candidates_with_model_settings(
        dictionary,
        code,
        scoring,
        BeamModelSettings::new(search),
        None,
        cancellation,
    )
}

fn beam_candidates_with_model_settings(
    dictionary: &MemoryDictionary,
    code: &str,
    scoring: BeamScoringContext<'_>,
    settings: BeamModelSettings,
    analysis: Option<&SegmentationAnalysis>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<DecodedCandidate>> {
    let mut score_cache = BeamScoreCache::default();
    beam_candidates_with_model_settings_cached(
        dictionary,
        code,
        scoring,
        settings,
        analysis,
        cancellation,
        &mut score_cache,
    )
}

fn beam_candidates_with_model_settings_cached(
    dictionary: &MemoryDictionary,
    code: &str,
    scoring: BeamScoringContext<'_>,
    settings: BeamModelSettings,
    analysis: Option<&SegmentationAnalysis>,
    cancellation: Option<&AtomicBool>,
    score_cache: &mut BeamScoreCache,
) -> Option<Vec<DecodedCandidate>> {
    if code.is_empty() || settings.search.beam_width == 0 || settings.search.limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let initial_context = scoring.initial_context;
    let search = settings.search;
    let owned_analysis = if analysis.is_none() {
        Some(SegmentationAnalysis::new_inner(
            dictionary,
            code,
            0,
            cancellation,
        )?)
    } else {
        None
    };
    let analysis = analysis.or(owned_analysis.as_ref())?;
    let chars: Vec<char> = code.chars().collect();
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(chars.len(), &analysis.edges);
    let mut edges_by_start: Vec<Vec<BeamEdge>> = vec![Vec::new(); chars.len()];
    for edge in analysis.edges.iter().cloned() {
        if is_cancelled(cancellation) {
            return None;
        }
        let full_spelling_edge = is_zero_penalty_full_spelling_edge(&edge);
        let terminal_partial_edge =
            edge.kind == SegmentKind::Partial && edge.reading.is_some() && edge.end == chars.len();
        if full_spelling_coverage && !full_spelling_edge && !terminal_partial_edge {
            continue;
        }
        if (edge.kind == SegmentKind::Exact
            || (edge.kind == SegmentKind::Partial
                && edge.reading.is_some()
                && edge.end == chars.len()))
            && edge.start < chars.len()
        {
            edges_by_start[edge.start].push(BeamEdge {
                edge,
                learned_entries: Vec::new(),
            });
        }
    }
    add_learned_edges(
        dictionary,
        code,
        scoring
            .user_context
            .map_or(&[], |model| model.learned_words()),
        &mut edges_by_start,
        cancellation,
    )?;
    suppress_redundant_beam_abbreviations(&mut edges_by_start);
    for edges in &mut edges_by_start {
        edges.sort_by(|left, right| edge_order(&left.edge, &right.edge));
    }

    let mut beams: Vec<Vec<PartialPath>> = vec![Vec::new(); chars.len() + 1];
    let mut prepared_entries = PreparedEntryCache::default();
    let mut ranked_entries = Vec::with_capacity(MAX_EDGE_ENTRIES);
    let mut prune_scratch = PruneScratch::default();
    beams[0].push(PartialPath::root(initial_context));
    for position in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        let current = std::mem::take(&mut beams[position]);
        if current.is_empty() {
            continue;
        }
        for path in current {
            if is_cancelled(cancellation) {
                return None;
            }
            let prepared_context = scoring.prepared_octagram_context(&path);
            for search_edge in &edges_by_start[position] {
                if is_cancelled(cancellation) {
                    return None;
                }
                ranked_entries.clear();
                for entry in lookup_edge_entries(dictionary, &search_edge.edge, usize::MAX) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    let prepared_entry =
                        prepared_entries.get_or_prepare(entry, &settings, scoring.octagram);
                    let scores = scoring.extension_score_q16_cached(
                        &path,
                        entry,
                        search_edge.edge.end == chars.len(),
                        &settings,
                        search_edge.edge.penalty_q16,
                        Some(&mut *score_cache),
                        prepared_context.as_ref(),
                        Some(prepared_entry),
                    );
                    retain_scored_entry(&mut ranked_entries, entry, scores);
                }
                for entry in &search_edge.learned_entries {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    let prepared_entry =
                        prepared_entries.get_or_prepare(entry, &settings, scoring.octagram);
                    let scores = scoring.extension_score_q16_cached(
                        &path,
                        entry,
                        search_edge.edge.end == chars.len(),
                        &settings,
                        search_edge.edge.penalty_q16,
                        Some(&mut *score_cache),
                        prepared_context.as_ref(),
                        Some(prepared_entry),
                    );
                    retain_scored_entry(&mut ranked_entries, entry, scores);
                }
                let expanded = !ranked_entries.is_empty();
                for (entry, scores) in ranked_entries.drain(..) {
                    let metadata =
                        prepared_entries.get_or_prepare(entry, &settings, scoring.octagram);
                    expand_beam_entry(
                        &mut beams,
                        &path,
                        &search_edge.edge,
                        metadata,
                        true,
                        search,
                        &mut prune_scratch,
                        cancellation,
                        scores,
                    )?;
                }
                if expanded {
                    prune_paths(
                        &mut beams[search_edge.edge.end],
                        search.beam_width,
                        search.paths_per_context,
                        &mut prune_scratch,
                    );
                }
            }
        }
    }

    let mut complete = beams[chars.len()].clone();
    complete.sort_by(path_order);
    let mut candidates: Vec<DecodedCandidate> = Vec::new();
    for path in complete {
        if is_cancelled(cancellation) {
            return None;
        }
        if candidates.len() >= search.limit.min(MAX_CANDIDATES) {
            break;
        }
        if candidates
            .iter()
            .any(|candidate| candidate.candidate.text == path.shared.full_text())
        {
            continue;
        }
        let text = path.shared.full_text().to_owned();
        let token_path = path.shared.learning_tokens();
        let kind = full_span_candidate_kind(&text);
        candidates.push(DecodedCandidate {
            candidate: Candidate {
                id: (candidates.len() as u32).saturating_add(1),
                text,
                kind,
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: path.score_q16,
                annotation: candidate_annotations(
                    path.octagram_score_q16,
                    path.user_score_q16,
                    path.abbreviation_used,
                ),
            },
            token_path,
        });
    }
    Some(candidates)
}

fn is_zero_penalty_full_spelling_edge(edge: &SegmentEdge) -> bool {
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
    let mut reachable = vec![false; input_len + 1];
    reachable[0] = true;
    for start in 0..input_len {
        if reachable[start] {
            for end in &ends_by_start[start] {
                reachable[*end] = true;
            }
        }
    }
    reachable[input_len]
}

fn octagram_score_q16_with_scale(score: f64, q16_per_score_point: f64) -> i32 {
    let scaled = score * q16_per_score_point;
    if scaled.is_nan() {
        return 0;
    }
    if scaled >= f64::from(i32::MAX) {
        return i32::MAX;
    }
    if scaled <= f64::from(i32::MIN) {
        return i32::MIN;
    }
    scaled.round() as i32
}

fn candidate_annotations(
    octagram_score_q16: i32,
    user_score_q16: i32,
    abbreviation_used: bool,
) -> Option<String> {
    let mut annotations = Vec::with_capacity(3);
    if octagram_score_q16 > 0 {
        annotations.push(OCTAGRAM_ANNOTATION);
    }
    if user_score_q16 > 0 {
        annotations.push("user");
    }
    if abbreviation_used {
        annotations.push("abbrev");
    }
    (!annotations.is_empty()).then(|| annotations.join(" · "))
}

/// Finds dictionary paths that use at least one configured adjacent-key correction.
///
/// The edit budget is tracked independently at each raw input position, keeping
/// corrected paths from reducing the beam available to exact candidates.
pub fn correction_candidates_with_context(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    max_correction_edits: u8,
    context: Option<&ContextModel>,
) -> Vec<Candidate> {
    correction_candidates_inner(
        dictionary,
        code,
        BeamSearchSettings::new(beam_width, limit),
        max_correction_edits,
        BeamScoringContext {
            context_model: context,
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap_or_default()
}

/// Cancellable variant of [`correction_candidates_with_context`].
pub fn correction_candidates_with_context_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    max_correction_edits: u8,
    context: Option<&ContextModel>,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    correction_candidates_inner(
        dictionary,
        code,
        BeamSearchSettings::new(beam_width, limit),
        max_correction_edits,
        BeamScoringContext {
            context_model: context,
            ..Default::default()
        },
        None,
        Some(cancellation),
    )
}

/// Finds corrected paths using a refresh's shared pinyin analysis.
pub fn correction_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    beam_width: usize,
    limit: usize,
    max_correction_edits: u8,
    context: Option<&ContextModel>,
) -> Vec<Candidate> {
    correction_candidates_inner(
        dictionary,
        analysis.code(),
        BeamSearchSettings::new(beam_width, limit),
        max_correction_edits,
        BeamScoringContext {
            context_model: context,
            ..Default::default()
        },
        Some(analysis),
        None,
    )
    .unwrap_or_default()
}

/// Cancellable variant of [`correction_candidates_with_analysis`].
pub fn correction_candidates_with_analysis_cancellable(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    beam_width: usize,
    limit: usize,
    max_correction_edits: u8,
    context: Option<&ContextModel>,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    correction_candidates_inner(
        dictionary,
        analysis.code(),
        BeamSearchSettings::new(beam_width, limit),
        max_correction_edits,
        BeamScoringContext {
            context_model: context,
            ..Default::default()
        },
        Some(analysis),
        Some(cancellation),
    )
}

/// Corrected paths using the current refresh's ranking settings and context.
#[allow(clippy::too_many_arguments)]
pub fn correction_candidates_with_user_context_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: BeamSearchSettings,
    max_correction_edits: u8,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    correction_candidates_inner(
        dictionary,
        analysis.code(),
        settings,
        max_correction_edits,
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        Some(analysis),
        cancellation,
    )
}

/// Cached variant of [`correction_candidates_with_user_context_analysis`].
///
/// A `BeamScoreCache` may be shared with the ordinary beam from the same
/// refresh and immutable scoring snapshot.
#[allow(clippy::too_many_arguments)]
pub fn correction_candidates_with_user_context_analysis_cached(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: BeamSearchSettings,
    max_correction_edits: u8,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
    score_cache: &mut BeamScoreCache,
) -> Option<Vec<Candidate>> {
    correction_candidates_inner_cached(
        dictionary,
        analysis.code(),
        settings,
        max_correction_edits,
        BeamScoringContext {
            context_model: None,
            octagram,
            initial_context,
            user_context,
        },
        Some(analysis),
        cancellation,
        score_cache,
    )
}

fn correction_candidates_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    search: BeamSearchSettings,
    max_correction_edits: u8,
    scoring: BeamScoringContext<'_>,
    analysis: Option<&SegmentationAnalysis>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let mut score_cache = BeamScoreCache::default();
    correction_candidates_inner_cached(
        dictionary,
        code,
        search,
        max_correction_edits,
        scoring,
        analysis,
        cancellation,
        &mut score_cache,
    )
}

fn correction_candidates_inner_cached(
    dictionary: &MemoryDictionary,
    code: &str,
    search: BeamSearchSettings,
    max_correction_edits: u8,
    scoring: BeamScoringContext<'_>,
    analysis: Option<&SegmentationAnalysis>,
    cancellation: Option<&AtomicBool>,
    score_cache: &mut BeamScoreCache,
) -> Option<Vec<Candidate>> {
    if code.is_empty()
        || search.beam_width == 0
        || search.limit == 0
        || max_correction_edits == 0
        || max_correction_edits > yivacy_rules::ENGINE_RULES.pinyin.max_correction_edits
    {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }

    let search = BeamSearchSettings {
        beam_width: search
            .beam_width
            .min(MAX_CORRECTION_CANDIDATES.saturating_mul(2)),
        limit: search.limit.min(MAX_CORRECTION_CANDIDATES),
        ..search
    };
    let chars: Vec<char> = code.chars().collect();
    let settings = BeamModelSettings::new(search);
    let edit_levels = usize::from(max_correction_edits) + 1;
    let mut edges_by_start: Vec<Vec<SegmentEdge>> = vec![Vec::new(); chars.len()];
    let mut correction_edges_by_start: Vec<Vec<SegmentEdge>> = vec![Vec::new(); chars.len()];
    let owned_analysis = if analysis.is_none() {
        Some(SegmentationAnalysis::new_inner(
            dictionary,
            code,
            max_correction_edits,
            cancellation,
        )?)
    } else {
        None
    };
    let analysis = analysis.or(owned_analysis.as_ref())?;
    let full_correction_spans: HashSet<_> = analysis
        .correction_edges
        .iter()
        .filter(|edge| {
            edge.kind == SegmentKind::Exact
                && edge.correction_edits > 0
                && edge.penalty_q16
                    == i32::from(edge.correction_edits).saturating_mul(CORRECTION_EDIT_PENALTY_Q16)
        })
        .map(|edge| (edge.start, edge.end))
        .collect();
    for edge in analysis
        .edges
        .iter()
        .filter(|edge| {
            edge.kind == SegmentKind::Exact
                || (edge.kind == SegmentKind::Partial
                    && edge.reading.is_some()
                    && edge.end == chars.len())
        })
        .cloned()
    {
        if is_cancelled(cancellation) {
            return None;
        }
        if edge.start < chars.len() {
            edges_by_start[edge.start].push(edge);
        }
    }
    for edge in analysis
        .correction_edges
        .iter()
        .filter(|edge| edge.correction_edits > 0)
        .cloned()
    {
        if is_cancelled(cancellation) {
            return None;
        }
        if edge.start >= chars.len() {
            continue;
        }
        let abbreviation_penalty = edge.penalty_q16.saturating_sub(
            i32::from(edge.correction_edits).saturating_mul(CORRECTION_EDIT_PENALTY_Q16),
        );
        if edge.kind == SegmentKind::Exact
            && abbreviation_penalty > 0
            && full_correction_spans.contains(&(edge.start, edge.end))
        {
            continue;
        }
        correction_edges_by_start[edge.start].push(edge);
    }
    for edges in &mut correction_edges_by_start {
        edges.sort_by(edge_order);
    }
    let mut next_correction_edge = vec![0usize; chars.len()];
    let mut remaining_correction_edges = MAX_SEGMENT_EDGES;
    while remaining_correction_edges > 0 {
        let mut selected_any = false;
        for start in 0..chars.len() {
            let next = next_correction_edge[start];
            let Some(edge) = correction_edges_by_start[start].get(next) else {
                continue;
            };
            edges_by_start[start].push(edge.clone());
            next_correction_edge[start] += 1;
            remaining_correction_edges -= 1;
            selected_any = true;
            if remaining_correction_edges == 0 {
                break;
            }
        }
        if !selected_any {
            break;
        }
    }
    for edges in &mut edges_by_start {
        if is_cancelled(cancellation) {
            return None;
        }
        edges.sort_by(edge_order);
    }
    suppress_redundant_abbreviation_edges(&mut edges_by_start);

    let mut beams: Vec<Vec<Vec<PartialPath>>> =
        vec![vec![Vec::new(); edit_levels]; chars.len() + 1];
    let mut prepared_entries = PreparedEntryCache::default();
    let mut ranked_entries = Vec::with_capacity(MAX_EDGE_ENTRIES);
    let mut prune_scratch = PruneScratch::default();
    beams[0][0].push(PartialPath::root(scoring.initial_context));
    for position in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        for edits_used in 0..edit_levels {
            if is_cancelled(cancellation) {
                return None;
            }
            let current = std::mem::take(&mut beams[position][edits_used]);
            if current.is_empty() {
                continue;
            }
            let prepared_contexts: Vec<_> = current
                .iter()
                .map(|path| scoring.prepared_octagram_context(path))
                .collect();
            for edge in &edges_by_start[position] {
                if is_cancelled(cancellation) {
                    return None;
                }
                for (path, prepared_context) in current.iter().zip(&prepared_contexts) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    let next_edits = path.correction_edits.saturating_add(edge.correction_edits);
                    let next_edit_level = usize::from(next_edits);
                    if next_edit_level >= edit_levels {
                        continue;
                    }

                    // Score the whole pronunciation-filtered bucket before
                    // retaining its context-best entries. This bounds text
                    // construction and path expansion without restoring a
                    // static source-order cap.
                    ranked_entries.clear();
                    for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        let prepared_entry =
                            prepared_entries.get_or_prepare(entry, &settings, scoring.octagram);
                        let scores = scoring.extension_score_q16_cached(
                            path,
                            entry,
                            edge.end == chars.len(),
                            &settings,
                            edge.penalty_q16,
                            Some(&mut *score_cache),
                            prepared_context.as_ref(),
                            Some(prepared_entry),
                        );
                        retain_scored_entry(&mut ranked_entries, entry, scores);
                    }
                    if ranked_entries.is_empty() {
                        continue;
                    }

                    for (entry, (score_q16, octagram_score_q16, user_score_q16)) in
                        ranked_entries.drain(..)
                    {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        let metadata =
                            prepared_entries.get_or_prepare(entry, &settings, scoring.octagram);
                        let shared =
                            SharedPathNode::extend(&path.shared, Arc::clone(&metadata.word), None);
                        let target = &mut beams[edge.end][next_edit_level];
                        target.push(PartialPath {
                            shared,
                            history_cache: Arc::new(OnceLock::new()),
                            score_q16,
                            octagram_score_q16,
                            user_score_q16,
                            edge_count: path.edge_count.saturating_add(1),
                            correction_edits: next_edits,
                            abbreviation_used: path.abbreviation_used
                                || (edge.kind == SegmentKind::Exact
                                    && edge.correction_edits == 0
                                    && edge.penalty_q16 > 0),
                            last_word: Arc::clone(&metadata.word),
                            previous_word: Arc::clone(&path.last_word),
                        });
                        if target.len() >= search.beam_width.saturating_mul(2).max(32) {
                            prune_paths(
                                target,
                                search.beam_width,
                                search.paths_per_context,
                                &mut prune_scratch,
                            );
                        }
                    }
                    prune_paths(
                        &mut beams[edge.end][next_edit_level],
                        search.beam_width,
                        search.paths_per_context,
                        &mut prune_scratch,
                    );
                }
            }
        }
    }

    let complete: Vec<_> = beams[chars.len()]
        .iter()
        .skip(1)
        .flat_map(|paths| paths.iter().cloned())
        .collect();
    correction_candidates_from_paths(complete, code, search.limit, cancellation)
}

fn correction_candidates_from_paths(
    mut paths: Vec<PartialPath>,
    code: &str,
    limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(MAX_CORRECTION_CANDIDATES);
    paths.sort_by(path_order);
    let mut candidates = Vec::with_capacity(limit);
    for path in paths {
        if candidates.len() == limit {
            break;
        }
        if is_cancelled(cancellation) {
            return None;
        }
        if candidates
            .iter()
            .any(|candidate: &Candidate| candidate.text == path.shared.full_text())
        {
            continue;
        }
        let text = path.shared.full_text().to_owned();
        let kind = full_span_candidate_kind(&text);
        candidates.push(Candidate {
            id: (candidates.len() as u32).saturating_add(1),
            text,
            kind,
            consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
            code: code.to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: path.score_q16,
            annotation: Some(
                match candidate_annotations(
                    path.octagram_score_q16,
                    path.user_score_q16,
                    path.abbreviation_used,
                ) {
                    Some(labels) => format!("纠错 · {labels}"),
                    None => "纠错".to_owned(),
                },
            ),
        });
    }
    Some(candidates)
}

fn kind_rank(kind: SegmentKind) -> u8 {
    match kind {
        SegmentKind::Exact => 0,
        SegmentKind::Partial => 1,
        SegmentKind::Raw => 2,
    }
}

fn edge_order(left: &SegmentEdge, right: &SegmentEdge) -> Ordering {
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

fn path_order(left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| left.shared.full_text().cmp(right.shared.full_text()))
        .then_with(|| left.last_word.cmp(&right.last_word))
        .then_with(|| left.previous_word.cmp(&right.previous_word))
}

fn prune_paths(
    paths: &mut Vec<PartialPath>,
    beam_width: usize,
    paths_per_context: usize,
    scratch: &mut PruneScratch,
) {
    paths.sort_by(path_order);
    let paths_per_context = paths_per_context.max(1);
    scratch.context_counts.clear();
    scratch.context_texts.clear();
    scratch.text_indices.clear();
    scratch.selected.clear();
    for (index, path) in paths.iter().enumerate() {
        let context = (Arc::clone(&path.previous_word), Arc::clone(&path.last_word));
        let count = scratch.context_counts.entry(context.clone()).or_default();
        if *count >= paths_per_context {
            continue;
        }
        let text = path.shared.full_text();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let key = (context.0, context.1, hasher.finish());
        if let Some(mut node_index) = scratch.context_texts.get(&key).copied() {
            let mut duplicate = false;
            loop {
                let (prior_index, previous) = scratch.text_indices[node_index - 1];
                if paths[prior_index].shared.full_text() == text {
                    duplicate = true;
                    break;
                }
                if let Some(previous) = previous {
                    node_index = previous;
                } else {
                    break;
                }
            }
            if duplicate {
                continue;
            }
        }
        let previous = scratch
            .context_texts
            .insert(key, scratch.text_indices.len().saturating_add(1));
        scratch.text_indices.push((index, previous));
        *count += 1;
        scratch.selected.push(index);
        if scratch.selected.len() == beam_width {
            break;
        }
    }
    let mut selected = scratch.selected.iter().copied().peekable();
    let mut index = 0;
    paths.retain(|_| {
        let keep = selected.peek().copied() == Some(index);
        if keep {
            selected.next();
        }
        index += 1;
        keep
    });
}

fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
}

fn entry_score_q16(weight: i32, text: &str) -> i32 {
    entry_score_q16_with_length_bonus(weight, text, DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16)
}

fn entry_score_q16_with_length_bonus(weight: i32, text: &str, bonus_per_character_q16: i32) -> i32 {
    let length_bonus =
        text.chars().count().saturating_sub(1).min(8) as i32 * bonus_per_character_q16;
    weight_q16(weight)
        .saturating_sub(DICTIONARY_WEIGHT_Q16_AT_MAX)
        .saturating_add(length_bonus)
}

fn weight_q16(weight: i32) -> i32 {
    let value = weight.max(0);
    if value == 0 {
        return 0;
    }
    let normalized_max = NORMALIZED_DICTIONARY_WEIGHT_MAX.max(1);
    let score_at_max = DICTIONARY_WEIGHT_Q16_AT_MAX.max(0);
    if value <= normalized_max {
        let numerator = i64::from(value).saturating_mul(i64::from(score_at_max));
        let denominator = i64::from(normalized_max);
        return i32::try_from((numerator + denominator / 2) / denominator).unwrap_or(i32::MAX);
    }

    // Shipped rank sources use a normalized 0..10,000 score. Keep that range
    // linear so adjacent source scores remain distinct, and retain a smooth
    // logarithmic tail for older fixtures and packs with larger frequencies.
    let ratio = f64::from(value) / f64::from(normalized_max);
    let tail = ratio.log2() * f64::from(Q16_SCORE_UNIT);
    if !tail.is_finite() || tail >= f64::from(i32::MAX.saturating_sub(score_at_max)) {
        return i32::MAX;
    }
    score_at_max.saturating_add(tail.round() as i32)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(model);
}

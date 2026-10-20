//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, OnceLock};

use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::PinyinGraph;
use yivacy_types::{
    Candidate, CandidateSource, ContextScoreSnapshot, LearningToken, Segment, SegmentKind,
    YivacyError,
};

pub use yivacy_rules::decoder::*;

mod octagram;
pub use octagram::{validate_octagram_file, OctagramModel};
use octagram::{
    OctagramScoreCache, OctagramScoringContextKey, PreparedOctagramContext, PreparedOctagramWord,
};

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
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
    pub correction_syllables: u8,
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

fn suppress_redundant_beam_abbreviations(edges_by_start: &mut [Vec<BeamEdge<'_>>]) {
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
    segmentation_scores_q16: Vec<i32>,
    correction_edges: Vec<SegmentEdge>,
    pinyin_graph: PinyinGraph,
    correction_graph: Option<PinyinGraph>,
    pinyin_match_cache: yivacy_dict::PinyinGraphMatchCache,
    correction_match_cache: Option<yivacy_dict::PinyinGraphMatchCache>,
}

/// How a candidate covers the current query, independent of display annotations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateMatchKind {
    FullSpelling,
    Abbreviation,
    PrefixCompletion,
    PartialSelection,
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
        let segmentation_scores_q16 = score_segmentation_edges(dictionary, &edges, cancellation)?;
        Some(Self {
            code: code.to_owned(),
            edges,
            segmentation_scores_q16,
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

    /// Classifies the canonical reading before candidates are merged for display.
    pub fn candidate_match_kind(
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
        let mut abbreviated = false;
        for entry in dictionary
            .lookup(&candidate.code, usize::MAX)
            .iter()
            .filter(|entry| entry.text == candidate.text)
        {
            if !entry.reading_is_authoritative {
                if entry.code == self.code.replace('\'', "") {
                    return CandidateMatchKind::FullSpelling;
                }
                continue;
            }
            match self.reading_match_kind(&entry.syllables) {
                Some(CandidateMatchKind::FullSpelling) => {
                    return CandidateMatchKind::FullSpelling;
                }
                Some(CandidateMatchKind::Abbreviation) => abbreviated = true,
                _ => {}
            }
        }
        if abbreviated {
            CandidateMatchKind::Abbreviation
        } else if candidate.code == self.code.replace('\'', "") {
            CandidateMatchKind::FullSpelling
        } else {
            CandidateMatchKind::PrefixCompletion
        }
    }

    fn reading_match_kind(&self, reading: &[String]) -> Option<CandidateMatchKind> {
        let mut best = None;
        for matched in self.pinyin_graph.matches_reading(
            reading,
            0,
            MAX_PINYIN_GRAPH_STATES_PER_START,
            MAX_PINYIN_CODE_MATCHES,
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

/// Converts one code query to immutable, deterministically sorted candidates.
pub fn exact_candidates(dictionary: &MemoryDictionary, code: &str, limit: usize) -> Vec<Candidate> {
    exact_candidates_inner(dictionary, code, limit, &mut |_| {}, None)
        .expect("non-cancellable model path must complete")
}

/// Scores all exact entries before retaining the best choices.
pub fn exact_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    exact_candidates_inner(dictionary, code, limit, &mut rank, cancellation)
}

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
pub fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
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
            let mut candidate = Candidate {
                id: 0,
                text: entry.text.clone(),
                consumed_code_len,
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight, &entry.text)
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
        let mut candidate = Candidate {
            id: 0,
            text: entry.text.clone(),
            consumed_code_len,
            code: entry.code.clone(),
            source: CandidateSource::Dictionary,
            score_q16: entry_score_q16(dictionary, entry.weight, &entry.text),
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
    abbreviation_candidates_inner(dictionary, abbreviation, limit, None)
        .expect("non-cancellable model path must complete")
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
                let spelling_penalty = SPELLING_ABBREVIATION_PENALTY_Q16;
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
                        consumed_code_len: u16::try_from(abbreviation.chars().count())
                            .unwrap_or(u16::MAX),
                        code: code.to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16: entry_score_q16(dictionary, entry.weight, &entry.text)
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
        let spelling_penalty = spelling_match.match_penalty;
        for entry in dictionary.lookup_reading(
            &spelling_match.code,
            &spelling_match.syllables,
            MAX_EDGE_ENTRIES,
        ) {
            if is_cancelled(cancellation) {
                return None;
            }
            if abbreviation.chars().count() == 1 && entry.text.chars().count() != 1 {
                continue;
            }
            candidates.push(Candidate {
                id: 0,
                text: entry.text.clone(),
                consumed_code_len: u16::try_from(abbreviation.chars().count()).unwrap_or(u16::MAX),
                code: spelling_match.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight, &entry.text)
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
    prefix_candidates_inner(dictionary, code, limit, None)
        .expect("non-cancellable model path must complete")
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
    prefix_candidates_inner(dictionary, analysis.code(), limit, None)
        .expect("non-cancellable model path must complete")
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
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight, &entry.text).saturating_sub(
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

/// Returns dictionary entries that can consume a leading part of the input.
///
/// Only exact edges that stop before the end of the residual input are partial
/// choices. Whole-input candidates are supplied by exact and beam retrieval,
/// and unfinished syllable recall remains handled by [`prefix_candidates`].
pub fn prefix_unit_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
) -> Vec<Candidate> {
    prefix_unit_candidates_inner(dictionary, code, limit, None, &mut |_| {}, None)
        .expect("non-cancellable model path must complete")
}

/// Cancellable variant of [`prefix_unit_candidates`].
pub fn prefix_unit_candidates_cancellable(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    prefix_unit_candidates_inner(
        dictionary,
        code,
        limit,
        None,
        &mut |_| {},
        Some(cancellation),
    )
}

/// Returns leading choices from a refresh's shared analysis.
pub fn prefix_unit_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
) -> Vec<Candidate> {
    prefix_unit_candidates_inner(
        dictionary,
        analysis.code(),
        limit,
        Some(analysis),
        &mut |_| {},
        None,
    )
    .expect("non-cancellable model path must complete")
}

/// Cancellable variant of [`prefix_unit_candidates_with_analysis`].
pub fn prefix_unit_candidates_with_analysis_cancellable(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    cancellation: &AtomicBool,
) -> Option<Vec<Candidate>> {
    prefix_unit_candidates_inner(
        dictionary,
        analysis.code(),
        limit,
        Some(analysis),
        &mut |_| {},
        Some(cancellation),
    )
}

/// Applies runtime scoring before pruning leading choices.
pub fn prefix_unit_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    prefix_unit_candidates_inner(
        dictionary,
        analysis.code(),
        limit,
        Some(analysis),
        &mut rank,
        cancellation,
    )
}

fn prefix_unit_candidates_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
    analysis: Option<&SegmentationAnalysis>,
    rank: &mut impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    if code.is_empty() || limit == 0 {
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
            let mut candidate = Candidate {
                id: 0,
                text: entry.text.clone(),
                consumed_code_len,
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight, &entry.text)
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
    if let Some(index) = candidates.iter().position(|existing| {
        existing.text == candidate.text && existing.consumed_code_len == candidate.consumed_code_len
    }) {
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
    segment_edges_inner(dictionary, code, None).expect("non-cancellable model path must complete")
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
                correction_syllables: 0,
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
                    correction_syllables: 0,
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
            correction_syllables: 0,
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
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(chars.len(), &edges);
    if !full_spelling_coverage {
        edges.retain(|edge| {
            edge.kind != SegmentKind::Exact
                || edge.reading.is_some()
                || lookup_edge_entries(dictionary, edge, 1).next().is_some()
        });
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
    if ranked_edges.len() > non_raw_limit && !full_spelling_coverage {
        ranked_edges = prune_mixed_segment_edges(
            dictionary,
            ranked_edges,
            chars.len(),
            non_raw_limit,
            cancellation,
        )?;
    } else if ranked_edges.len() > non_raw_limit {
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

fn prune_mixed_segment_edges(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    limit: usize,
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
                    entry_score_q16(dictionary, entry.weight, &entry.text)
                        .saturating_sub(edge.penalty_q16)
                })
                .max()
                .unwrap_or(i32::MIN),
        );
    }
    let usable = |edge: &SegmentEdge| {
        edge.kind == SegmentKind::Exact
            || (edge.kind == SegmentKind::Partial
                && edge.reading.is_some()
                && edge.end == input_len)
    };
    let mut can_complete = vec![false; input_len + 1];
    can_complete[input_len] = true;
    for start in (0..input_len).rev() {
        can_complete[start] = by_start[start]
            .iter()
            .any(|index| usable(&edges[*index]) && can_complete[edges[*index].end]);
    }
    let mut reachable = vec![false; input_len + 1];
    reachable[0] = true;
    for start in 0..input_len {
        if reachable[start] {
            for index in &by_start[start] {
                let edge = &edges[*index];
                if usable(edge) {
                    reachable[edge.end] = true;
                }
            }
        }
    }
    for (start, bucket) in by_start.iter_mut().enumerate() {
        if can_complete[0] {
            bucket.retain(|index| {
                reachable[start] && usable(&edges[*index]) && can_complete[edges[*index].end]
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
            .take(limit)
            .collect(),
    )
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
                penalty_q16: i32::from(matched.correction_syllables)
                    .saturating_mul(CORRECTION_EDIT_PENALTY_Q16)
                    .saturating_add(matched.match_penalty),
                correction_edits: matched.correction_edits,
                correction_syllables: matched.correction_syllables,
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
    let Some(scores) = score_segmentation_edges(dictionary, &edges, cancellation) else {
        return Ok(None);
    };
    best_segments_from_edges(
        code,
        &edges,
        &scores,
        SEGMENT_BOUNDARY_PENALTY_Q16,
        cancellation,
    )
}

/// Chooses segments from a candidate refresh's shared analysis.
pub fn best_segments_with_analysis_cancellable(
    analysis: &SegmentationAnalysis,
    cancellation: &AtomicBool,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    best_segments_with_analysis_settings(
        analysis,
        DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS,
        Some(cancellation),
    )
}

/// Chooses segments from an already-built analysis without cancellation.
pub fn best_segments_with_analysis(
    analysis: &SegmentationAnalysis,
) -> Result<Vec<Segment>, YivacyError> {
    best_segments_with_analysis_settings(analysis, DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS, None)?
        .ok_or_else(|| YivacyError::new(yivacy_types::ErrorCode::Internal))
}

/// Selects spelling-valid segments using the same corpus prior and boundary cost
/// as candidate decoding. Raw tails remain available when no dictionary path covers them.
pub fn best_segments_with_analysis_settings(
    analysis: &SegmentationAnalysis,
    boundary_penalty_units: u8,
    cancellation: Option<&AtomicBool>,
) -> Result<Option<Vec<Segment>>, YivacyError> {
    let penalty = i32::from(
        boundary_penalty_units.min(
            yivacy_rules::ENGINE_RULES
                .decoder
                .max_segment_boundary_penalty_units,
        ),
    ) * SEGMENT_BOUNDARY_Q16_PER_UNIT;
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
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<i32>> {
    let mut scores = Vec::with_capacity(edges.len());
    for edge in edges {
        if is_cancelled(cancellation) {
            return None;
        }
        let score = lookup_edge_entries(dictionary, edge, MAX_EDGE_ENTRIES)
            .map(|entry| entry_score_q16(dictionary, entry.weight, &entry.text))
            .max()
            .unwrap_or(UNKNOWN_CONTEXT_PENALTY_Q16);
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
    let chars: Vec<char> = code.chars().collect();
    let mut by_start = vec![Vec::new(); chars.len()];
    for (edge, score) in edges.iter().cloned().zip(edge_scores_q16.iter().copied()) {
        if edge.start < chars.len() {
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
    let mut states: Vec<Option<State>> = vec![None; chars.len() + 1];
    states[0] = Some(State {
        cost: 0,
        score_q16: 0,
        edge_indexes: Vec::new(),
    });
    for start in 0..chars.len() {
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
            if next > chars.len() {
                continue;
            }
            let candidate = State {
                cost: state.cost.saturating_add(edge.penalty_q16),
                score_q16: state.score_q16.saturating_add(*score).saturating_sub(
                    if state.edge_indexes.is_empty() {
                        0
                    } else {
                        boundary_penalty_q16
                    },
                ),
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
                        && (candidate.score_q16 > current.score_q16
                            || (candidate.score_q16 == current.score_q16
                                && candidate.edge_indexes.len() < current.edge_indexes.len())))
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

#[derive(Clone, Debug)]
struct PartialPath {
    shared: Arc<SharedPathNode>,
    score_q16: i32,
    octagram_score_q16: i32,
    user_score_q16: i32,
    edge_count: u16,
    correction_edits: u8,
    abbreviation_used: bool,
    last_word: Arc<str>,
    previous_word: Arc<str>,
    last_word_id: usize,
    previous_word_id: usize,
}

impl PartialPath {
    fn root(initial_context: &[LearningToken]) -> Self {
        Self {
            shared: SharedPathNode::root(),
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
            last_word_id: 0,
            previous_word_id: 0,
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
    history_cache: OnceLock<HistorySnapshot>,
    text_hash: u64,
    text_len: usize,
}

#[derive(Debug)]
struct SharedLearningToken {
    code: Arc<str>,
    reading: Arc<[String]>,
}

#[derive(Debug)]
struct HistorySnapshot {
    tokens: Vec<String>,
    full_hash: u64,
    window_cache: OnceLock<(usize, Option<usize>, u64)>,
}

impl HistorySnapshot {
    fn new(tokens: Vec<String>) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tokens.hash(&mut hasher);
        Self {
            tokens,
            full_hash: hasher.finish(),
            window_cache: OnceLock::new(),
        }
    }

    fn window_and_hash(&self, model: &dyn ContextScoreSnapshot) -> (Option<usize>, u64) {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let compute = || {
            let window = model.context_history_window(&self.tokens);
            let history_hash = if let Some(window) = window {
                let history = &self.tokens[self.tokens.len().saturating_sub(window)..];
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                history.hash(&mut hasher);
                hasher.finish()
            } else {
                self.full_hash
            };
            (scorer_identity, window, history_hash)
        };
        let (cached_identity, cached_window, cached_hash) = self.window_cache.get_or_init(compute);
        if *cached_identity == scorer_identity {
            (*cached_window, *cached_hash)
        } else {
            let (_, window, hash) = compute();
            (window, hash)
        }
    }

    fn cache_key(&self, model: &dyn ContextScoreSnapshot) -> (&[String], u64, Option<usize>) {
        let (window, history_hash) = self.window_and_hash(model);
        if let Some(window) = window {
            let history = &self.tokens[self.tokens.len().saturating_sub(window)..];
            (history, history_hash, Some(window))
        } else {
            (&self.tokens, history_hash, None)
        }
    }
}

#[derive(Default)]
struct PruneScratch {
    context_counts: HashMap<(usize, usize), PruneContext>,
    text_indices: Vec<(usize, Option<usize>)>,
    selected: Vec<usize>,
}

#[derive(Default)]
struct PruneContext {
    count: usize,
    text_index: Option<usize>,
}

impl SharedPathNode {
    fn root() -> Arc<Self> {
        Arc::new(Self {
            parent: None,
            word: Arc::from(""),
            token: None,
            token_count: 0,
            full_text: OnceLock::new(),
            history_cache: OnceLock::new(),
            text_hash: 0xcbf29ce484222325,
            text_len: 0,
        })
    }

    fn extend(parent: &Arc<Self>, word: Arc<str>, token: Option<SharedLearningToken>) -> Arc<Self> {
        let text_hash = extend_text_hash(parent.text_hash, &word);
        let text_len = parent.text_len.saturating_add(word.len());
        Arc::new(Self {
            parent: Some(Arc::clone(parent)),
            word,
            token_count: parent.token_count + usize::from(token.is_some()),
            token,
            full_text: OnceLock::new(),
            history_cache: OnceLock::new(),
            text_hash,
            text_len,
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

fn extend_text_hash(mut hash: u64, text: &str) -> u64 {
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

struct BeamEdge<'a> {
    edge: SegmentEdge,
    // Staging rows collected by `add_learned_edges`; moved into a shared
    // immutable bucket before scoring begins.
    learned_entries: Vec<yivacy_dict::DictionaryEntry>,
    learned_bucket: Arc<[yivacy_dict::DictionaryEntry]>,
    learned_metadata: Vec<Arc<PreparedEntryMetadata>>,
    dictionary_entries: Arc<[PreparedBeamEntry<'a>]>,
    shared_code: Arc<str>,
}

struct PreparedBeamEntry<'a> {
    entry: &'a yivacy_dict::DictionaryEntry,
    metadata: Arc<PreparedEntryMetadata>,
}

type PreparedBeamBucket<'a> = Arc<[PreparedBeamEntry<'a>]>;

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

fn retain_learned_match<'a>(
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
    if insertion >= MAX_LEARNED_WORDS_PER_SEARCH {
        return;
    }
    matched_learned_words.insert(insertion, (learned, reading, matches.to_vec()));
    if matched_learned_words.len() > MAX_LEARNED_WORDS_PER_SEARCH {
        matched_learned_words.pop();
    }
}

fn add_learned_edges(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    learned_index: &yivacy_types::LearnedWordIndex,
    edges_by_start: &mut [Vec<BeamEdge<'_>>],
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    if graph.input_len() == 0 || learned_index.is_empty() {
        return Some(());
    }
    let mut possible_first_syllables = BTreeSet::new();
    for position in 0..graph.input_len() {
        if is_cancelled(cancellation) {
            return None;
        }
        possible_first_syllables.extend(
            graph
                .matching_edges_from(position)
                .filter_map(|edge| edge.syllable.as_deref()),
        );
    }
    let mut matched_learned_words = Vec::<(
        &yivacy_types::LearnedWord,
        Vec<String>,
        Vec<yivacy_pinyin::PinyinGraphMatch>,
    )>::with_capacity(MAX_LEARNED_WORDS_PER_SEARCH);
    let mut matched_readings = HashMap::<Vec<String>, Vec<yivacy_pinyin::PinyinGraphMatch>>::new();
    for first_syllable in &possible_first_syllables {
        for group in learned_index.groups_for_first_syllable(first_syllable) {
            if is_cancelled(cancellation) {
                return None;
            }
            let matches =
                graph.matches_reading(&group.reading, 0, MAX_PINYIN_GRAPH_STATES_PER_START, 4);
            if matches.is_empty() {
                continue;
            }
            for learned in group.words.iter().take(MAX_LEARNED_WORDS_PER_SEARCH) {
                retain_learned_match(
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
        let matches = matched_readings.entry(reading.clone()).or_insert_with(|| {
            graph.matches_reading(&reading, 0, MAX_PINYIN_GRAPH_STATES_PER_START, 4)
        });
        if !matches.is_empty() {
            retain_learned_match(&mut matched_learned_words, learned, reading, matches);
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
                code: learned.code.clone(),
                reading: Some(reading.clone()),
                kind: if matched.is_partial {
                    SegmentKind::Partial
                } else {
                    SegmentKind::Exact
                },
                penalty_q16: matched.match_penalty,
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
                if !existing.learned_entries.iter().any(|entry| {
                    entry.text == learned_entry.text && entry.syllables == learned_entry.syllables
                }) {
                    existing.learned_entries.push(learned_entry);
                }
            } else {
                let shared_code = Arc::from(edge.code.as_str());
                edges.push(BeamEdge {
                    edge,
                    learned_entries: vec![learned_entry],
                    learned_bucket: Arc::from([]),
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

fn share_learned_buckets(edges_by_start: &mut [Vec<BeamEdge<'_>>]) {
    let mut buckets =
        HashMap::<(String, Option<Vec<String>>), Arc<[yivacy_dict::DictionaryEntry]>>::new();
    for edge in edges_by_start.iter_mut().flat_map(|edges| edges.iter_mut()) {
        if edge.learned_entries.is_empty() {
            edge.learned_bucket = Arc::from([]);
            continue;
        }
        let key = (edge.edge.code.clone(), edge.edge.reading.clone());
        let bucket = if let Some(existing) = buckets.get(&key) {
            if existing.as_ref() == edge.learned_entries.as_slice() {
                edge.learned_entries.clear();
                Arc::clone(existing)
            } else {
                // Distinct row sets require distinct scoring-cache identities.
                std::mem::take(&mut edge.learned_entries).into()
            }
        } else {
            let bucket: Arc<[yivacy_dict::DictionaryEntry]> =
                std::mem::take(&mut edge.learned_entries).into();
            buckets.insert(key, Arc::clone(&bucket));
            bucket
        };
        edge.learned_bucket = bucket;
    }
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
            paths_per_context: DECODER_RULES.default_paths_per_context,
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

fn segment_boundary_penalty_q16(edge_count: u16, settings: &BeamModelSettings) -> i32 {
    if edge_count == 0 {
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
    }
}

struct BeamModelSettings {
    search: BeamSearchSettings,
    weight_scale: DictionaryWeightScale,
    length_bonus_per_character_q16: i32,
    octagram_q16_per_score_point: f64,
}

struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    word: Arc<str>,
    code_text_hash: u64,
    text_id: usize,
    reading: Arc<[String]>,
    user_static_scores: OnceLock<PreparedUserStaticScores>,
}

struct PreparedUserStaticScores {
    scorer_identity: usize,
    word_preference_q16: i32,
    phrase_bonus_q16: i32,
}

fn hash_entry_code_text(code: &str, text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

impl PreparedEntryMetadata {
    fn new(
        entry: &yivacy_dict::DictionaryEntry,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Self {
        Self::new_with_text_id(entry, settings, octagram, 0)
    }

    fn new_with_text_id(
        entry: &yivacy_dict::DictionaryEntry,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        text_id: usize,
    ) -> Self {
        Self {
            score_q16: entry_score_q16_with_length_bonus(
                entry.weight,
                &entry.text,
                settings.length_bonus_per_character_q16,
                settings.weight_scale,
            ),
            octagram_word: octagram.map(|model| model.prepare_word(&entry.text)),
            word: Arc::from(entry.text.as_str()),
            code_text_hash: hash_entry_code_text(&entry.code, &entry.text),
            text_id,
            reading: if entry.reading_is_authoritative {
                Arc::from(entry.syllables.clone())
            } else {
                Arc::from([])
            },
            user_static_scores: OnceLock::new(),
        }
    }

    fn cached_user_static_scores(&self, model: &dyn ContextScoreSnapshot) -> Option<(i32, i32)> {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        if let Some(scores) = self.user_static_scores.get() {
            if scores.scorer_identity == scorer_identity {
                return Some((scores.word_preference_q16, scores.phrase_bonus_q16));
            }
        }
        None
    }

    fn store_user_static_scores(&self, model: &dyn ContextScoreSnapshot, scores: (i32, i32)) {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let _ = self.user_static_scores.set(PreparedUserStaticScores {
            scorer_identity,
            word_preference_q16: scores.0,
            phrase_bonus_q16: scores.1,
        });
    }
}

struct PreparedEntryCache<'a> {
    entries: HashMap<usize, Arc<PreparedEntryMetadata>>,
    buckets: HashMap<(String, Option<Vec<String>>), PreparedBeamBucket<'a>>,
    text_ids: HashMap<String, usize>,
    next_text_id: usize,
}

impl Default for PreparedEntryCache<'_> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            buckets: HashMap::new(),
            text_ids: HashMap::new(),
            next_text_id: 1,
        }
    }
}

const MAX_CACHED_BEAM_USER_SCORES: usize = 16_384;

/// Scores reused between ordinary and correction beams in one candidate refresh.
///
/// Keep this cache scoped to one immutable user-context snapshot and scoring
/// model. Serial searches share it within a refresh; parallel searches each
/// own a cache.
#[derive(Default)]
pub struct BeamScoreCache {
    octagram_scores: OctagramScoreCache,
    user_scores: HashMap<u64, Vec<CachedUserScore>>,
    user_static_scores: HashMap<u64, Vec<CachedUserStaticScore>>,
    cached_user_score_count: usize,
    cached_user_static_score_count: usize,
}

struct CachedUserScore {
    history: Vec<String>,
    history_window: Option<usize>,
    code: String,
    text: String,
    weight_percent: u8,
    scorer_identity: usize,
    score_q16: i32,
}

struct CachedUserStaticScore {
    code: String,
    text: String,
    scorer_identity: usize,
    word_preference_q16: i32,
    phrase_bonus_q16: i32,
}

impl BeamScoreCache {
    fn user_static_scores_q16(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        entry: &yivacy_dict::DictionaryEntry,
    ) -> (i32, i32) {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        entry.code.hash(&mut hasher);
        entry.text.hash(&mut hasher);
        scorer_identity.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(scores) = self.user_static_scores.get(&key).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.code == entry.code
                    && cached.text == entry.text
                    && cached.scorer_identity == scorer_identity
            })
        }) {
            return (scores.word_preference_q16, scores.phrase_bonus_q16);
        }
        let scores = (
            model.word_preference_q16(&entry.text),
            model.phrase_bonus_q16(&entry.code, &entry.text),
        );
        if self.cached_user_static_score_count < MAX_CACHED_BEAM_USER_SCORES {
            self.user_static_scores
                .entry(key)
                .or_default()
                .push(CachedUserStaticScore {
                    code: entry.code.clone(),
                    text: entry.text.clone(),
                    scorer_identity,
                    word_preference_q16: scores.0,
                    phrase_bonus_q16: scores.1,
                });
            self.cached_user_static_score_count += 1;
        }
        scores
    }

    #[cfg(test)]
    fn user_score_q16(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: &yivacy_dict::DictionaryEntry,
        weight_percent: u8,
    ) -> i32 {
        self.user_score_q16_prepared(model, history, entry, weight_percent, None)
    }

    fn user_score_q16_prepared(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: &yivacy_dict::DictionaryEntry,
        weight_percent: u8,
        prepared_entry: Option<&PreparedEntryMetadata>,
    ) -> i32 {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let (cache_history, history_hash, history_window) = history.cache_key(model);
        let code_text_hash = prepared_entry.map_or_else(
            || hash_entry_code_text(&entry.code, &entry.text),
            |metadata| metadata.code_text_hash,
        );
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        history_hash.hash(&mut hasher);
        history_window.hash(&mut hasher);
        code_text_hash.hash(&mut hasher);
        weight_percent.hash(&mut hasher);
        scorer_identity.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(score) = self.user_scores.get(&key).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.history.as_slice() == cache_history
                    && cached.history_window == history_window
                    && cached.code == entry.code
                    && cached.text == entry.text
                    && cached.weight_percent == weight_percent
                    && cached.scorer_identity == scorer_identity
            })
        }) {
            return score.score_q16;
        }
        let cache_slot = if self.cached_user_score_count < MAX_CACHED_BEAM_USER_SCORES {
            Some((cache_history, history_window, key))
        } else {
            None
        };
        let context_score = model.score_context_q16(&history.tokens, &entry.text);
        let (word_preference, phrase_bonus) = if let Some(metadata) = prepared_entry {
            if let Some(scores) = metadata.cached_user_static_scores(model) {
                scores
            } else {
                let scores = self.user_static_scores_q16(model, entry);
                metadata.store_user_static_scores(model, scores);
                scores
            }
        } else {
            self.user_static_scores_q16(model, entry)
        };
        let weighted_context = context_score.saturating_mul(i32::from(weight_percent)) / 100;
        let score_q16 = weighted_context.saturating_add(word_preference.max(phrase_bonus));
        if let Some((cache_history, history_window, key)) = cache_slot {
            self.user_scores
                .entry(key)
                .or_default()
                .push(CachedUserScore {
                    history: cache_history.to_vec(),
                    history_window,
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

impl<'a> PreparedEntryCache<'a> {
    fn intern_text_id(&mut self, text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        if let Some(text_id) = self.text_ids.get(text) {
            return *text_id;
        }
        let text_id = self.next_text_id;
        self.next_text_id = self.next_text_id.saturating_add(1);
        self.text_ids.insert(text.to_owned(), text_id);
        text_id
    }

    fn root_path(&mut self, initial_context: &[LearningToken]) -> PartialPath {
        let mut path = PartialPath::root(initial_context);
        path.last_word_id = self.intern_text_id(&path.last_word);
        path.previous_word_id = self.intern_text_id(&path.previous_word);
        path
    }

    fn get_or_prepare(
        &mut self,
        entry: &yivacy_dict::DictionaryEntry,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Arc<PreparedEntryMetadata> {
        let key = entry as *const yivacy_dict::DictionaryEntry as usize;
        if let Some(metadata) = self.entries.get(&key) {
            return Arc::clone(metadata);
        }
        let text_id = self.intern_text_id(&entry.text);
        let metadata = Arc::new(PreparedEntryMetadata::new_with_text_id(
            entry, settings, octagram, text_id,
        ));
        self.entries.insert(key, Arc::clone(&metadata));
        metadata
    }

    fn get_or_prepare_bucket(
        &mut self,
        dictionary: &'a MemoryDictionary,
        edge: &SegmentEdge,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Arc<[PreparedBeamEntry<'a>]> {
        let key = (edge.code.clone(), edge.reading.clone());
        if let Some(bucket) = self.buckets.get(&key) {
            return Arc::clone(bucket);
        }

        let entries = dictionary
            .lookup(&edge.code, usize::MAX)
            .iter()
            .filter(|entry| {
                edge.reading
                    .as_deref()
                    .map_or(!entry.reading_is_authoritative, |reading| {
                        entry.syllables == reading
                    })
            })
            .map(|entry| PreparedBeamEntry {
                entry,
                metadata: self.get_or_prepare(entry, settings, octagram),
            })
            .collect::<Vec<_>>();
        let bucket: Arc<[PreparedBeamEntry<'a>]> = entries.into();
        self.buckets.insert(key, Arc::clone(&bucket));
        bucket
    }
}

impl BeamModelSettings {
    fn new(search: BeamSearchSettings) -> Self {
        Self {
            search,
            weight_scale: DictionaryWeightScale::default(),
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
        self.extension_score_parts_q16_cached(
            path,
            entry,
            ends_input,
            settings,
            edge_penalty_q16,
            None,
            prepared_context.as_ref(),
            Some(&prepared_entry),
            None,
        )
        .scores(path)
    }

    fn prepared_octagram_context(&self, path: &PartialPath) -> Option<PreparedOctagramContext> {
        self.octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map(|model| model.prepare_context_parts(&path.previous_word, &path.last_word))
    }

    fn prepare_octagram_context_cached(
        &self,
        path: &PartialPath,
        score_cache: &mut BeamScoreCache,
    ) -> Option<PreparedOctagramContext> {
        self.octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map(|model| {
                score_cache.octagram_scores.prepare_parts_cached(
                    model,
                    &path.previous_word,
                    &path.last_word,
                )
            })
    }

    fn history_snapshot<'a>(&self, path: &'a PartialPath) -> Option<&'a HistorySnapshot> {
        self.user_context.map(|_| {
            path.shared.history_cache.get_or_init(|| {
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
                HistorySnapshot::new(history)
            })
        })
    }

    fn extension_score_parts_q16_cached(
        &self,
        path: &PartialPath,
        entry: &yivacy_dict::DictionaryEntry,
        ends_input: bool,
        settings: &BeamModelSettings,
        edge_penalty_q16: i32,
        mut score_cache: Option<&mut BeamScoreCache>,
        prepared_context: Option<&PreparedOctagramContext>,
        prepared_entry: Option<&PreparedEntryMetadata>,
        prepared_user_score: Option<i32>,
    ) -> EntryScoreParts {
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
                                .score_prepared_cached(model, context, word, ends_input)
                        } else {
                            let word = model.prepare_word(&entry.text);
                            cache
                                .octagram_scores
                                .score_prepared_cached(model, context, &word, ends_input)
                        }
                    } else {
                        if let Some(word) =
                            prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                        {
                            cache.octagram_scores.score_parts(
                                model,
                                &path.previous_word,
                                &path.last_word,
                                word,
                                ends_input,
                            )
                        } else {
                            let word = model.prepare_word(&entry.text);
                            cache.octagram_scores.score_parts(
                                model,
                                &path.previous_word,
                                &path.last_word,
                                &word,
                                ends_input,
                            )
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
        let user_score_q16 = prepared_user_score.unwrap_or_else(|| {
            self.user_context.map_or(0, |model| {
                let history = self
                    .history_snapshot(path)
                    .expect("user context creates a history snapshot");
                let weight_percent = settings.search.user_context_weight_percent.min(
                    yivacy_rules::ENGINE_RULES
                        .decoder
                        .max_user_context_weight_percent,
                );
                if let Some(cache) = score_cache {
                    cache.user_score_q16_prepared(
                        model,
                        history,
                        entry,
                        weight_percent,
                        prepared_entry,
                    )
                } else {
                    let context = model
                        .score_context_q16(&history.tokens, &entry.text)
                        .saturating_mul(i32::from(weight_percent))
                        / 100;
                    let preference = model
                        .word_preference_q16(&entry.text)
                        .max(model.phrase_bonus_q16(&entry.code, &entry.text));
                    context.saturating_add(preference)
                }
            })
        });
        EntryScoreParts {
            base: prepared_entry.map_or_else(
                || {
                    entry_score_q16_with_length_bonus(
                        entry.weight,
                        &entry.text,
                        settings.length_bonus_per_character_q16,
                        settings.weight_scale,
                    )
                },
                |metadata| metadata.score_q16,
            ),
            context: self.context_model.map_or(0, |model| {
                model.score_q16(&path.previous_word, &path.last_word, &entry.text)
            }),
            user: user_score_q16,
            octagram: octagram_score,
            boundary_penalty: segment_boundary_penalty_q16(path.edge_count, settings),
            edge_penalty: edge_penalty_q16,
        }
    }
}

fn expand_beam_entry(
    beams: &mut [Vec<PartialPath>],
    path: &PartialPath,
    edge: &SegmentEdge,
    shared_code: &Arc<str>,
    metadata: &PreparedEntryMetadata,
    keep_learning_tokens: bool,
    search: BeamSearchSettings,
    prune_scratch: &mut PruneScratch,
    cancellation: Option<&AtomicBool>,
    scores: (i32, i32, i32),
) -> Option<bool> {
    if is_cancelled(cancellation) {
        return None;
    }
    let end = edge.end;
    let token = keep_learning_tokens.then(|| SharedLearningToken {
        code: Arc::clone(shared_code),
        reading: Arc::clone(&metadata.reading),
    });
    let shared = SharedPathNode::extend(&path.shared, Arc::clone(&metadata.word), token);
    let (score_q16, octagram_score_q16, user_score_q16) = scores;
    let target = beams.get_mut(end)?;
    target.push(PartialPath {
        shared,
        score_q16,
        octagram_score_q16,
        user_score_q16,
        edge_count: path.edge_count.saturating_add(1),
        correction_edits: path.correction_edits.saturating_add(edge.correction_edits),
        abbreviation_used: path.abbreviation_used
            || (edge.kind == SegmentKind::Exact
                && edge.penalty_q16
                    > i32::from(edge.correction_syllables)
                        .saturating_mul(CORRECTION_EDIT_PENALTY_Q16)),
        last_word: Arc::clone(&metadata.word),
        previous_word: Arc::clone(&path.last_word),
        last_word_id: metadata.text_id,
        previous_word_id: path.last_word_id,
    });
    let pruned = if target.len() >= search.beam_width.saturating_mul(2).max(32) {
        prune_paths(
            target,
            search.beam_width,
            search.paths_per_context,
            prune_scratch,
        );
        true
    } else {
        false
    };
    Some(pruned)
}

#[derive(Clone, Copy)]
struct EntryScoreParts {
    base: i32,
    context: i32,
    user: i32,
    octagram: i32,
    boundary_penalty: i32,
    edge_penalty: i32,
}

impl EntryScoreParts {
    fn scores(self, path: &PartialPath) -> (i32, i32, i32) {
        let score = path
            .score_q16
            .saturating_add(self.base)
            .saturating_add(self.context)
            .saturating_add(self.user)
            .saturating_add(self.octagram)
            .saturating_sub(self.boundary_penalty)
            .saturating_sub(self.edge_penalty);
        (
            score,
            path.octagram_score_q16.saturating_add(self.octagram),
            path.user_score_q16.saturating_add(self.user),
        )
    }

    fn relative_delta(self) -> i64 {
        i64::from(self.base)
            + i64::from(self.context)
            + i64::from(self.user)
            + i64::from(self.octagram)
    }

    fn relative_prefix_bounds(self) -> (i64, i64, i64) {
        let increments = [
            i64::from(self.base),
            i64::from(self.context),
            i64::from(self.user),
            i64::from(self.octagram),
        ];
        let mut total = 0_i64;
        let mut minimum = 0_i64;
        let mut maximum = 0_i64;
        for increment in increments {
            total += increment;
            minimum = minimum.min(total);
            maximum = maximum.max(total);
        }
        (minimum, maximum, total)
    }

    fn with_penalties(self, boundary_penalty: i32, edge_penalty: i32) -> Self {
        Self {
            boundary_penalty,
            edge_penalty,
            ..self
        }
    }
}

#[derive(Clone, Copy)]
struct RelativeScoredBeamEntry<'a> {
    entry: &'a yivacy_dict::DictionaryEntry,
    metadata: &'a PreparedEntryMetadata,
    parts: EntryScoreParts,
}

#[derive(Hash, Eq, PartialEq)]
struct BeamRankCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    ends_input: bool,
    context_previous: Option<Arc<str>>,
    context_last: Option<Arc<str>>,
    octagram_suffix: Option<OctagramScoringContextKey>,
    user_history_window: Option<usize>,
    user_history: Vec<String>,
}

struct CachedBucketRank<'a> {
    entries: Vec<RelativeScoredBeamEntry<'a>>,
    minimum_relative_prefix: i64,
    maximum_relative_prefix: i64,
    minimum_relative_total: i64,
    maximum_relative_total: i64,
}

const MAX_CACHED_BEAM_RANKS: usize = 1_024;
const MAX_CACHED_USER_BUCKET_ROWS: usize = 65_536;

#[derive(Hash, Eq, PartialEq)]
struct UserBucketCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    history_window: Option<usize>,
    history: Vec<String>,
    scorer_identity: usize,
    weight_percent: u8,
}

#[derive(Default)]
struct BeamRankCache<'a> {
    buckets: HashMap<BeamRankCacheKey, CachedBucketRank<'a>>,
    text_groups: HashMap<(usize, Option<usize>), PreparedTextGroups>,
    user_buckets: HashMap<UserBucketCacheKey, Arc<[i32]>>,
    user_bucket_rows: usize,
}

impl BeamRankCache<'_> {
    fn begin_position(&mut self) {
        self.buckets.clear();
        self.user_buckets.clear();
        self.user_bucket_rows = 0;
    }

    fn user_bucket_scores(
        &mut self,
        scoring: &BeamScoringContext<'_>,
        path: &PartialPath,
        edge: &BeamEdge<'_>,
        settings: &BeamModelSettings,
        score_cache: &mut BeamScoreCache,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Option<Arc<[i32]>>> {
        let Some(model) = scoring.user_context else {
            return Some(None);
        };
        let history = scoring.history_snapshot(path)?;
        let (tokens, _, history_window) = history.cache_key(model);
        let weight_percent = settings.search.user_context_weight_percent.min(
            yivacy_rules::ENGINE_RULES
                .decoder
                .max_user_context_weight_percent,
        );
        let key = UserBucketCacheKey {
            dictionary_bucket_identity: Arc::as_ptr(&edge.dictionary_entries) as *const () as usize,
            learned_bucket_identity: (!edge.learned_bucket.is_empty()).then_some(Arc::as_ptr(
                &edge.learned_bucket,
            )
                as *const ()
                as usize),
            history_window,
            history: tokens.to_vec(),
            scorer_identity: std::ptr::from_ref(model) as *const () as usize,
            weight_percent,
        };
        if let Some(scores) = self.user_buckets.get(&key) {
            return Some(Some(Arc::clone(scores)));
        }
        let row_count = edge.dictionary_entries.len() + edge.learned_bucket.len();
        if row_count > MAX_CACHED_USER_BUCKET_ROWS.saturating_sub(self.user_bucket_rows) {
            return Some(None);
        }
        let mut scores = Vec::with_capacity(row_count);
        for (entry, metadata) in edge
            .dictionary_entries
            .iter()
            .map(|row| (row.entry, row.metadata.as_ref()))
            .chain(
                edge.learned_bucket
                    .iter()
                    .zip(&edge.learned_metadata)
                    .map(|(entry, metadata)| (entry, metadata.as_ref())),
            )
        {
            if is_cancelled(cancellation) {
                return None;
            }
            scores.push(score_cache.user_score_q16_prepared(
                model,
                history,
                entry,
                weight_percent,
                Some(metadata),
            ));
        }
        let scores: Arc<[i32]> = scores.into();
        self.user_bucket_rows += row_count;
        self.user_buckets.insert(key, Arc::clone(&scores));
        Some(Some(scores))
    }
}

struct PreparedTextGroups {
    unique_rows: Vec<usize>,
    duplicates: Vec<(usize, usize)>,
}

impl PreparedTextGroups {
    fn new<'a>(
        rows: &[RelativeScoredBeamEntry<'a>],
        text_indices: &mut HashMap<&'a str, usize>,
    ) -> Self {
        text_indices.clear();
        let mut groups = Self {
            unique_rows: Vec::with_capacity(rows.len()),
            duplicates: Vec::new(),
        };
        for (row_index, row) in rows.iter().enumerate() {
            if let Some(&group_index) = text_indices.get(row.entry.text.as_str()) {
                groups.duplicates.push((row_index, group_index));
            } else {
                text_indices.insert(row.entry.text.as_str(), groups.unique_rows.len());
                groups.unique_rows.push(row_index);
            }
        }
        groups
    }

    fn select_relative<'a>(
        &self,
        rows: &[RelativeScoredBeamEntry<'a>],
        selected: &mut Vec<RelativeScoredBeamEntry<'a>>,
    ) {
        selected.clear();
        selected.extend(self.unique_rows.iter().map(|&index| rows[index]));
        for &(row_index, group_index) in &self.duplicates {
            if rows[row_index].parts.relative_delta() > selected[group_index].parts.relative_delta()
            {
                selected[group_index] = rows[row_index];
            }
        }
    }

    fn select_scored<'a>(
        &self,
        rows: &[RelativeScoredBeamEntry<'a>],
        path: &PartialPath,
        selected: &mut Vec<ScoredBeamEntry<'a>>,
    ) {
        selected.clear();
        selected.extend(self.unique_rows.iter().map(|&index| ScoredBeamEntry {
            entry: rows[index].entry,
            metadata: rows[index].metadata,
            scores: rows[index].parts.scores(path),
        }));
        for &(row_index, group_index) in &self.duplicates {
            let row = rows[row_index];
            let scores = row.parts.scores(path);
            if scores.0 > selected[group_index].scores.0 {
                selected[group_index] = ScoredBeamEntry {
                    entry: row.entry,
                    metadata: row.metadata,
                    scores,
                };
            }
        }
    }
}

struct ScoredBeamEntry<'a> {
    entry: &'a yivacy_dict::DictionaryEntry,
    metadata: &'a PreparedEntryMetadata,
    scores: (i32, i32, i32),
}

struct RankEdgeScratch<'edge> {
    ranked_entries: Vec<ScoredBeamEntry<'edge>>,
    all_parts: Vec<RelativeScoredBeamEntry<'edge>>,
    relative_entries: Vec<RelativeScoredBeamEntry<'edge>>,
    text_indices: HashMap<&'edge str, usize>,
}

fn extend_ranked_entries_from_cache<'edge>(
    cached: &CachedBucketRank<'edge>,
    path: &PartialPath,
    edge: &BeamEdge<'_>,
    settings: &BeamModelSettings,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) -> bool {
    let boundary_penalty = segment_boundary_penalty_q16(path.edge_count, settings);
    let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
        cached.minimum_relative_prefix,
        cached.maximum_relative_prefix,
        cached.minimum_relative_total,
        cached.maximum_relative_total,
        boundary_penalty,
        edge.edge.penalty_q16,
    );
    if !relative_rank_is_exact(path.score_q16, minimum_prefix, maximum_prefix) {
        return false;
    }
    ranked_entries.extend(cached.entries.iter().map(|entry| {
        ScoredBeamEntry {
            entry: entry.entry,
            metadata: entry.metadata,
            scores: entry
                .parts
                .with_penalties(boundary_penalty, edge.edge.penalty_q16)
                .scores(path),
        }
    }));
    true
}

impl<'edge> RankEdgeScratch<'edge> {
    fn new() -> Self {
        Self {
            ranked_entries: Vec::with_capacity(MAX_EDGE_ENTRIES),
            all_parts: Vec::new(),
            relative_entries: Vec::with_capacity(MAX_EDGE_ENTRIES),
            text_indices: HashMap::with_capacity(MAX_EDGE_ENTRIES * 2),
        }
    }
}

fn beam_rank_cache_key(
    scoring: &BeamScoringContext<'_>,
    path: &PartialPath,
    edge: &BeamEdge<'_>,
    ends_input: bool,
    prepared_context: Option<&PreparedOctagramContext>,
) -> Option<BeamRankCacheKey> {
    let (user_history_window, user_history) = if let Some(model) = scoring.user_context {
        let history = scoring.history_snapshot(path)?;
        let (tokens, _, window) = history.cache_key(model);
        let window = window?;
        (Some(window), tokens.to_vec())
    } else {
        (None, Vec::new())
    };
    Some(BeamRankCacheKey {
        dictionary_bucket_identity: Arc::as_ptr(&edge.dictionary_entries) as *const () as usize,
        learned_bucket_identity: (!edge.learned_bucket.is_empty())
            .then_some(Arc::as_ptr(&edge.learned_bucket) as *const () as usize),
        ends_input,
        context_previous: scoring
            .context_model
            .map(|_| Arc::clone(&path.previous_word)),
        context_last: scoring.context_model.map(|_| Arc::clone(&path.last_word)),
        octagram_suffix: prepared_context.map(PreparedOctagramContext::scoring_suffix_key),
        user_history_window,
        user_history,
    })
}

fn relative_scored_entry_order(
    left: &RelativeScoredBeamEntry<'_>,
    right: &RelativeScoredBeamEntry<'_>,
) -> Ordering {
    right
        .parts
        .relative_delta()
        .cmp(&left.parts.relative_delta())
        .then_with(|| left.entry.text.cmp(&right.entry.text))
        .then_with(|| left.entry.code.cmp(&right.entry.code))
}

#[cfg(test)]
fn retain_relative_scored_entry<'a>(
    entries: &mut Vec<RelativeScoredBeamEntry<'a>>,
    text_indices: &mut HashMap<&'a str, usize>,
    entry: &'a yivacy_dict::DictionaryEntry,
    metadata: &'a PreparedEntryMetadata,
    parts: EntryScoreParts,
) {
    if let Some(existing_index) = text_indices.get(entry.text.as_str()).copied() {
        if parts.relative_delta() > entries[existing_index].parts.relative_delta() {
            entries[existing_index] = RelativeScoredBeamEntry {
                entry,
                metadata,
                parts,
            };
        }
        return;
    }
    text_indices.insert(entry.text.as_str(), entries.len());
    entries.push(RelativeScoredBeamEntry {
        entry,
        metadata,
        parts,
    });
}

fn rank_relative_scored_entries(entries: &mut Vec<RelativeScoredBeamEntry<'_>>) {
    if entries.len() > MAX_EDGE_ENTRIES {
        entries.select_nth_unstable_by(MAX_EDGE_ENTRIES - 1, relative_scored_entry_order);
        entries.truncate(MAX_EDGE_ENTRIES);
    }
    entries.sort_unstable_by(relative_scored_entry_order);
}

fn relative_rank_is_exact(path_score: i32, minimum_prefix: i64, maximum_prefix: i64) -> bool {
    let lowest = i64::from(path_score) + minimum_prefix;
    let highest = i64::from(path_score) + maximum_prefix;
    lowest >= i64::from(i32::MIN) && highest <= i64::from(i32::MAX)
}

fn cached_bucket_prefix_bounds(
    minimum_relative_prefix: i64,
    maximum_relative_prefix: i64,
    minimum_relative_total: i64,
    maximum_relative_total: i64,
    boundary_penalty: i32,
    edge_penalty: i32,
) -> (i64, i64) {
    let after_boundary_minimum = minimum_relative_total - i64::from(boundary_penalty);
    let after_boundary_maximum = maximum_relative_total - i64::from(boundary_penalty);
    let after_edge_minimum = after_boundary_minimum - i64::from(edge_penalty);
    let after_edge_maximum = after_boundary_maximum - i64::from(edge_penalty);
    (
        minimum_relative_prefix
            .min(after_boundary_minimum)
            .min(after_edge_minimum),
        maximum_relative_prefix
            .max(after_boundary_maximum)
            .max(after_edge_maximum),
    )
}

#[derive(Clone, Copy, Default)]
struct BucketRankStatus {
    #[cfg(test)]
    cache_eligible: bool,
    cache_hit: bool,
    cache_capacity_miss: bool,
    saturation_fallback: bool,
    scanned_rows: usize,
}

#[allow(clippy::too_many_arguments)]
fn rank_edge_entries<'edge, 'dictionary>(
    scoring: &BeamScoringContext<'_>,
    path: &PartialPath,
    edge: &'edge BeamEdge<'dictionary>,
    ends_input: bool,
    settings: &BeamModelSettings,
    score_cache: &mut BeamScoreCache,
    rank_cache: &mut BeamRankCache<'edge>,
    prepared_context: Option<&PreparedOctagramContext>,
    scratch: &mut RankEdgeScratch<'edge>,
    cancellation: Option<&AtomicBool>,
) -> Option<BucketRankStatus>
where
    'dictionary: 'edge,
{
    let RankEdgeScratch {
        ranked_entries,
        all_parts,
        relative_entries,
        text_indices,
    } = scratch;
    ranked_entries.clear();
    let key = beam_rank_cache_key(scoring, path, edge, ends_input, prepared_context);
    let mut status = BucketRankStatus {
        #[cfg(test)]
        cache_eligible: key.is_some(),
        ..BucketRankStatus::default()
    };
    if let Some(key) = key.as_ref() {
        if let Some(cached) = rank_cache.buckets.get(key) {
            status.cache_hit = true;
            if extend_ranked_entries_from_cache(cached, path, edge, settings, ranked_entries) {
                return Some(status);
            }
            status.saturation_fallback = true;
        }
    }
    let user_bucket_scores =
        rank_cache.user_bucket_scores(scoring, path, edge, settings, score_cache, cancellation)?;
    let mut user_scores = user_bucket_scores
        .as_deref()
        .map(|scores| scores.iter().copied());
    all_parts.clear();
    let total_rows = edge.dictionary_entries.len() + edge.learned_bucket.len();
    all_parts.reserve(total_rows.saturating_sub(all_parts.len()));
    let mut minimum_relative_prefix = 0_i64;
    let mut maximum_relative_prefix = 0_i64;
    let mut minimum_relative_total = 0_i64;
    let mut maximum_relative_total = 0_i64;
    for prepared_entry in edge.dictionary_entries.iter() {
        if is_cancelled(cancellation) {
            return None;
        }
        let parts = scoring.extension_score_parts_q16_cached(
            path,
            prepared_entry.entry,
            ends_input,
            settings,
            edge.edge.penalty_q16,
            Some(&mut *score_cache),
            prepared_context,
            Some(prepared_entry.metadata.as_ref()),
            user_scores.as_mut().and_then(Iterator::next),
        );
        let (minimum, maximum, total) = parts.relative_prefix_bounds();
        minimum_relative_prefix = minimum_relative_prefix.min(minimum);
        maximum_relative_prefix = maximum_relative_prefix.max(maximum);
        minimum_relative_total = minimum_relative_total.min(total);
        maximum_relative_total = maximum_relative_total.max(total);
        all_parts.push(RelativeScoredBeamEntry {
            entry: prepared_entry.entry,
            metadata: prepared_entry.metadata.as_ref(),
            parts,
        });
    }
    for (entry, metadata) in edge.learned_bucket.iter().zip(&edge.learned_metadata) {
        if is_cancelled(cancellation) {
            return None;
        }
        let parts = scoring.extension_score_parts_q16_cached(
            path,
            entry,
            ends_input,
            settings,
            edge.edge.penalty_q16,
            Some(&mut *score_cache),
            prepared_context,
            Some(metadata.as_ref()),
            user_scores.as_mut().and_then(Iterator::next),
        );
        let (minimum, maximum, total) = parts.relative_prefix_bounds();
        minimum_relative_prefix = minimum_relative_prefix.min(minimum);
        maximum_relative_prefix = maximum_relative_prefix.max(maximum);
        minimum_relative_total = minimum_relative_total.min(total);
        maximum_relative_total = maximum_relative_total.max(total);
        all_parts.push(RelativeScoredBeamEntry {
            entry,
            metadata: metadata.as_ref(),
            parts,
        });
    }
    status.scanned_rows = all_parts.len();

    let group_key = (
        Arc::as_ptr(&edge.dictionary_entries) as *const () as usize,
        (!edge.learned_bucket.is_empty())
            .then_some(Arc::as_ptr(&edge.learned_bucket) as *const () as usize),
    );
    let text_groups = rank_cache
        .text_groups
        .entry(group_key)
        .or_insert_with(|| PreparedTextGroups::new(all_parts, text_indices));
    let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
        minimum_relative_prefix,
        maximum_relative_prefix,
        minimum_relative_total,
        maximum_relative_total,
        segment_boundary_penalty_q16(path.edge_count, settings),
        edge.edge.penalty_q16,
    );
    if relative_rank_is_exact(path.score_q16, minimum_prefix, maximum_prefix) {
        text_groups.select_relative(all_parts, relative_entries);
        rank_relative_scored_entries(relative_entries);
        if let Some(key) = key {
            if rank_cache.buckets.len() < MAX_CACHED_BEAM_RANKS {
                rank_cache.buckets.insert(
                    key,
                    CachedBucketRank {
                        entries: relative_entries
                            .iter()
                            .map(|entry| RelativeScoredBeamEntry {
                                parts: entry.parts.with_penalties(0, 0),
                                ..*entry
                            })
                            .collect(),
                        minimum_relative_prefix,
                        maximum_relative_prefix,
                        minimum_relative_total,
                        maximum_relative_total,
                    },
                );
            } else {
                status.cache_capacity_miss = true;
            }
        }
        ranked_entries.extend(relative_entries.iter().map(|entry| ScoredBeamEntry {
            entry: entry.entry,
            metadata: entry.metadata,
            scores: entry.parts.scores(path),
        }));
    } else {
        status.saturation_fallback = true;
        text_groups.select_scored(all_parts, path, ranked_entries);
        rank_scored_entries(ranked_entries);
    }
    Some(status)
}

fn scored_entry_order(left: &ScoredBeamEntry<'_>, right: &ScoredBeamEntry<'_>) -> Ordering {
    right
        .scores
        .0
        .cmp(&left.scores.0)
        .then_with(|| left.entry.text.cmp(&right.entry.text))
        .then_with(|| left.entry.code.cmp(&right.entry.code))
}

#[cfg(test)]
fn retain_scored_entry<'a>(
    entries: &mut Vec<ScoredBeamEntry<'a>>,
    text_indices: &mut HashMap<&'a str, usize>,
    entry: &'a yivacy_dict::DictionaryEntry,
    metadata: &'a PreparedEntryMetadata,
    scores: (i32, i32, i32),
) {
    if let Some(existing_index) = text_indices.get(entry.text.as_str()).copied() {
        if scores.0 > entries[existing_index].scores.0 {
            entries[existing_index] = ScoredBeamEntry {
                entry,
                metadata,
                scores,
            };
        }
        return;
    }
    text_indices.insert(entry.text.as_str(), entries.len());
    entries.push(ScoredBeamEntry {
        entry,
        metadata,
        scores,
    });
}

fn rank_scored_entries(entries: &mut Vec<ScoredBeamEntry<'_>>) {
    if entries.len() > MAX_EDGE_ENTRIES {
        entries.select_nth_unstable_by(MAX_EDGE_ENTRIES - 1, scored_entry_order);
        entries.truncate(MAX_EDGE_ENTRIES);
    }
    entries.sort_unstable_by(scored_entry_order);
}

/// Scores one dictionary row with the same context path used by beam edges.
/// This is used by exact and leading-word rows before their category cap.
pub fn score_dictionary_entry_with_context(
    dictionary: &MemoryDictionary,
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
    let mut settings = BeamModelSettings::new(search);
    settings.weight_scale = DictionaryWeightScale::new(dictionary);
    let (score, octagram_score, _user_score) =
        scoring.extension_score_q16(&path, entry, ends_input, &settings, 0);
    let base_score = entry_score_q16_with_length_bonus(
        entry.weight,
        &entry.text,
        settings.length_bonus_per_character_q16,
        settings.weight_scale,
    );
    (
        score.saturating_sub(base_score),
        candidate_annotations(
            octagram_score,
            user_context.is_some_and(|model| model.is_permanent_phrase(&entry.code, &entry.text)),
            false,
        ),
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
    .expect("non-cancellable model path must complete")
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
    .expect("non-cancellable model path must complete")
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
    .expect("non-cancellable model path must complete")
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
    .expect("non-cancellable model path must complete")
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
    .expect("non-cancellable model path must complete")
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
    mut settings: BeamModelSettings,
    analysis: Option<&SegmentationAnalysis>,
    cancellation: Option<&AtomicBool>,
    score_cache: &mut BeamScoreCache,
) -> Option<Vec<DecodedCandidate>> {
    settings.weight_scale = DictionaryWeightScale::new(dictionary);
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
    let max_correction_edits = analysis
        .correction_graph
        .as_ref()
        .map_or(0, PinyinGraph::max_correction_edits);
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(chars.len(), &analysis.edges);
    let mut edges_by_start: Vec<Vec<BeamEdge<'_>>> = (0..chars.len()).map(|_| Vec::new()).collect();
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
            let shared_code = Arc::from(edge.code.as_str());
            edges_by_start[edge.start].push(BeamEdge {
                edge,
                learned_entries: Vec::new(),
                learned_bucket: Arc::from([]),
                learned_metadata: Vec::new(),
                dictionary_entries: Arc::from([]),
                shared_code,
            });
        }
    }
    if max_correction_edits > 0 {
        let mut correction_edges = analysis
            .correction_edges
            .iter()
            .filter(|edge| {
                edge.correction_edits > 0
                    && (edge.kind == SegmentKind::Exact
                        || (edge.kind == SegmentKind::Partial
                            && edge.reading.is_some()
                            && edge.end == chars.len()))
                    && edge.start < chars.len()
            })
            .cloned()
            .collect::<Vec<_>>();
        correction_edges.sort_by(edge_order);
        correction_edges.truncate(MAX_SEGMENT_EDGES);
        for edge in correction_edges {
            let shared_code = Arc::from(edge.code.as_str());
            edges_by_start[edge.start].push(BeamEdge {
                edge,
                learned_entries: Vec::new(),
                learned_bucket: Arc::from([]),
                learned_metadata: Vec::new(),
                dictionary_entries: Arc::from([]),
                shared_code,
            });
        }
    }
    if let Some(user_context) = scoring.user_context {
        add_learned_edges(
            dictionary,
            &analysis.pinyin_graph,
            user_context.learned_word_index(),
            &mut edges_by_start,
            cancellation,
        )?;
    }
    share_learned_buckets(&mut edges_by_start);
    suppress_redundant_beam_abbreviations(&mut edges_by_start);
    for edges in &mut edges_by_start {
        edges.sort_by(|left, right| edge_order(&left.edge, &right.edge));
    }

    let mut prepared_entries = PreparedEntryCache::default();
    for edges in &mut edges_by_start {
        for search_edge in edges {
            search_edge.dictionary_entries = prepared_entries.get_or_prepare_bucket(
                dictionary,
                &search_edge.edge,
                &settings,
                scoring.octagram,
            );
            search_edge.learned_metadata = search_edge
                .learned_bucket
                .iter()
                .map(|entry| prepared_entries.get_or_prepare(entry, &settings, scoring.octagram))
                .collect();
        }
    }

    let mut beams: Vec<Vec<PartialPath>> = vec![Vec::new(); chars.len() + 1];
    let mut rank_scratch = RankEdgeScratch::new();
    let mut rank_cache = BeamRankCache::default();
    let mut prune_scratch = PruneScratch::default();
    beams[0].push(prepared_entries.root_path(initial_context));
    for position in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        rank_cache.begin_position();
        let current = std::mem::take(&mut beams[position]);
        if current.is_empty() {
            continue;
        }
        for path in current {
            if is_cancelled(cancellation) {
                return None;
            }
            let prepared_context =
                scoring.prepare_octagram_context_cached(&path, &mut *score_cache);
            for search_edge in &edges_by_start[position] {
                if is_cancelled(cancellation) {
                    return None;
                }
                if path
                    .correction_edits
                    .saturating_add(search_edge.edge.correction_edits)
                    > max_correction_edits
                {
                    continue;
                }
                rank_edge_entries(
                    &scoring,
                    &path,
                    search_edge,
                    search_edge.edge.end == chars.len(),
                    &settings,
                    &mut *score_cache,
                    &mut rank_cache,
                    prepared_context.as_ref(),
                    &mut rank_scratch,
                    cancellation,
                )?;
                let expanded = !rank_scratch.ranked_entries.is_empty();
                let mut last_push_pruned = false;
                for scored in rank_scratch.ranked_entries.drain(..) {
                    last_push_pruned = expand_beam_entry(
                        &mut beams,
                        &path,
                        &search_edge.edge,
                        &search_edge.shared_code,
                        scored.metadata,
                        true,
                        search,
                        &mut prune_scratch,
                        cancellation,
                        scored.scores,
                    )?;
                }
                if expanded && !last_push_pruned {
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
    let candidate_limit = search.limit.min(
        MAX_CANDIDATES
            + if max_correction_edits > 0 {
                MAX_CORRECTION_CANDIDATES
            } else {
                0
            },
    );
    for path in complete {
        if is_cancelled(cancellation) {
            return None;
        }
        if candidates.len() >= candidate_limit {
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
        let permanent_user_entry =
            candidate_has_permanent_user_entry(scoring.user_context, code, &text, &token_path);
        candidates.push(DecodedCandidate {
            candidate: Candidate {
                id: (candidates.len() as u32).saturating_add(1),
                text,
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: path.score_q16,
                annotation: candidate_annotations(
                    path.octagram_score_q16,
                    permanent_user_entry,
                    path.abbreviation_used,
                )
                .map(|annotation| {
                    if path.correction_edits > 0 {
                        format!("纠错 · {annotation}")
                    } else {
                        annotation
                    }
                })
                .or_else(|| (path.correction_edits > 0).then(|| "纠错".to_owned())),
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
    permanent_user_entry: bool,
    abbreviation_used: bool,
) -> Option<String> {
    let mut annotations = Vec::with_capacity(3);
    if octagram_score_q16 > 0 {
        annotations.push(OCTAGRAM_ANNOTATION);
    }
    if permanent_user_entry {
        annotations.push("user");
    }
    if abbreviation_used {
        annotations.push("abbrev");
    }
    (!annotations.is_empty()).then(|| annotations.join(" · "))
}

fn path_has_permanent_user_entry(
    model: Option<&dyn ContextScoreSnapshot>,
    token_path: &[LearningToken],
) -> bool {
    model.is_some_and(|model| {
        token_path
            .iter()
            .any(|token| model.is_permanent_phrase(&token.code, &token.text))
    })
}

fn candidate_has_permanent_user_entry(
    model: Option<&dyn ContextScoreSnapshot>,
    candidate_code: &str,
    candidate_text: &str,
    token_path: &[LearningToken],
) -> bool {
    model.is_some_and(|model| {
        let canonical_reading_code: String =
            if !token_path.is_empty() && token_path.iter().all(|token| !token.reading.is_empty()) {
                token_path
                    .iter()
                    .flat_map(|token| token.reading.iter().map(String::as_str))
                    .collect()
            } else {
                String::new()
            };
        model.is_permanent_phrase(candidate_code, candidate_text)
            || (!canonical_reading_code.is_empty()
                && model.is_permanent_phrase(&canonical_reading_code, candidate_text))
            || path_has_permanent_user_entry(Some(model), token_path)
    })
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
    .expect("non-cancellable model path must complete")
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
    .expect("non-cancellable model path must complete")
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
    let mut settings = BeamModelSettings::new(search);
    settings.weight_scale = DictionaryWeightScale::new(dictionary);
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
                    == i32::from(edge.correction_syllables)
                        .saturating_mul(CORRECTION_EDIT_PENALTY_Q16)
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
            i32::from(edge.correction_syllables).saturating_mul(CORRECTION_EDIT_PENALTY_Q16),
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

    let mut prepared_entries = PreparedEntryCache::default();
    let mut prepared_edges_by_start: Vec<Vec<BeamEdge<'_>>> =
        Vec::with_capacity(edges_by_start.len());
    for edges in edges_by_start {
        let mut prepared_edges = Vec::with_capacity(edges.len());
        for edge in edges {
            let dictionary_entries = prepared_entries.get_or_prepare_bucket(
                dictionary,
                &edge,
                &settings,
                scoring.octagram,
            );
            let shared_code = Arc::from(edge.code.as_str());
            prepared_edges.push(BeamEdge {
                edge,
                learned_entries: Vec::new(),
                learned_bucket: Arc::from([]),
                learned_metadata: Vec::new(),
                dictionary_entries,
                shared_code,
            });
        }
        prepared_edges_by_start.push(prepared_edges);
    }

    let mut beams: Vec<Vec<Vec<PartialPath>>> =
        vec![vec![Vec::new(); edit_levels]; chars.len() + 1];
    let mut rank_scratch = RankEdgeScratch::new();
    let mut rank_cache = BeamRankCache::default();
    let mut prune_scratch = PruneScratch::default();
    beams[0][0].push(prepared_entries.root_path(scoring.initial_context));
    for position in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        rank_cache.begin_position();
        for edits_used in 0..edit_levels {
            if is_cancelled(cancellation) {
                return None;
            }
            let current = std::mem::take(&mut beams[position][edits_used]);
            if current.is_empty() {
                continue;
            }
            for edge in &prepared_edges_by_start[position] {
                if is_cancelled(cancellation) {
                    return None;
                }
                for path in &current {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    let next_edits = path
                        .correction_edits
                        .saturating_add(edge.edge.correction_edits);
                    let next_edit_level = usize::from(next_edits);
                    if next_edit_level >= edit_levels {
                        continue;
                    }

                    // Score the whole pronunciation-filtered bucket before
                    // retaining its context-best entries. This bounds text
                    // construction and path expansion without restoring a
                    // static source-order cap.
                    let prepared_context =
                        scoring.prepare_octagram_context_cached(path, &mut *score_cache);
                    rank_edge_entries(
                        &scoring,
                        path,
                        edge,
                        edge.edge.end == chars.len(),
                        &settings,
                        &mut *score_cache,
                        &mut rank_cache,
                        prepared_context.as_ref(),
                        &mut rank_scratch,
                        cancellation,
                    )?;
                    if rank_scratch.ranked_entries.is_empty() {
                        continue;
                    }

                    let mut last_push_pruned = false;
                    for scored in rank_scratch.ranked_entries.drain(..) {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        let shared = SharedPathNode::extend(
                            &path.shared,
                            Arc::clone(&scored.metadata.word),
                            None,
                        );
                        let target = &mut beams[edge.edge.end][next_edit_level];
                        target.push(PartialPath {
                            shared,
                            score_q16: scored.scores.0,
                            octagram_score_q16: scored.scores.1,
                            user_score_q16: scored.scores.2,
                            edge_count: path.edge_count.saturating_add(1),
                            correction_edits: next_edits,
                            abbreviation_used: path.abbreviation_used
                                || (edge.edge.kind == SegmentKind::Exact
                                    && edge.edge.correction_edits == 0
                                    && edge.edge.penalty_q16 > 0),
                            last_word: Arc::clone(&scored.metadata.word),
                            previous_word: Arc::clone(&path.last_word),
                            last_word_id: scored.metadata.text_id,
                            previous_word_id: path.last_word_id,
                        });
                        last_push_pruned =
                            if target.len() >= search.beam_width.saturating_mul(2).max(32) {
                                prune_paths(
                                    target,
                                    search.beam_width,
                                    search.paths_per_context,
                                    &mut prune_scratch,
                                );
                                true
                            } else {
                                false
                            };
                    }
                    if !last_push_pruned {
                        prune_paths(
                            &mut beams[edge.edge.end][next_edit_level],
                            search.beam_width,
                            search.paths_per_context,
                            &mut prune_scratch,
                        );
                    }
                }
            }
        }
    }

    let complete: Vec<_> = beams[chars.len()]
        .iter()
        .skip(1)
        .flat_map(|paths| paths.iter().cloned())
        .collect();
    correction_candidates_from_paths(
        complete,
        code,
        search.limit,
        scoring.user_context,
        cancellation,
    )
}

fn correction_candidates_from_paths(
    mut paths: Vec<PartialPath>,
    code: &str,
    limit: usize,
    user_context: Option<&dyn ContextScoreSnapshot>,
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
        let permanent_user_entry = candidate_has_permanent_user_entry(
            user_context,
            code,
            &text,
            &path.shared.learning_tokens(),
        );
        candidates.push(Candidate {
            id: (candidates.len() as u32).saturating_add(1),
            text,
            consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
            code: code.to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: path.score_q16,
            annotation: Some(
                match candidate_annotations(
                    path.octagram_score_q16,
                    permanent_user_entry,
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
    scratch.text_indices.clear();
    scratch.selected.clear();
    for (index, path) in paths.iter().enumerate() {
        let context = (path.previous_word_id, path.last_word_id);
        let group = scratch.context_counts.entry(context).or_default();
        if group.count >= paths_per_context {
            continue;
        }
        let mut previous = group.text_index;
        let mut duplicate = false;
        while let Some(node_index) = previous {
            let (prior_index, prior_previous) = scratch.text_indices[node_index];
            let prior = &paths[prior_index];
            if prior.shared.text_hash == path.shared.text_hash
                && prior.shared.text_len == path.shared.text_len
                && prior.shared.full_text() == path.shared.full_text()
            {
                duplicate = true;
                break;
            }
            previous = prior_previous;
        }
        if duplicate {
            continue;
        }
        scratch.text_indices.push((index, group.text_index));
        group.text_index = Some(scratch.text_indices.len() - 1);
        group.count += 1;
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

/// Corpus-relative unigram prior. Multiplying every positive source weight by
/// the same factor leaves probabilities (including zero-weight smoothing) equal.
#[derive(Clone, Copy)]
struct DictionaryWeightScale {
    total_mass: f64,
    zero_mass: f64,
}

impl Default for DictionaryWeightScale {
    fn default() -> Self {
        Self {
            total_mass: 1.0,
            zero_mass: 0.5,
        }
    }
}

impl DictionaryWeightScale {
    fn new(dictionary: &MemoryDictionary) -> Self {
        let Some(minimum) = dictionary.minimum_positive_weight() else {
            return Self {
                total_mass: dictionary.candidate_count().max(1) as f64,
                zero_mass: 1.0,
            };
        };
        let zero_mass = f64::from(minimum) * 0.5;
        Self {
            total_mass: dictionary.total_weight() as f64
                + dictionary.zero_weight_count() as f64 * zero_mass,
            zero_mass,
        }
    }

    fn score_q16(self, weight: i32) -> i32 {
        let mass = if weight > 0 {
            f64::from(weight)
        } else {
            self.zero_mass
        };
        ((mass / self.total_mass).log2() * f64::from(Q16_SCORE_UNIT)).round() as i32
    }
}

fn entry_score_q16(dictionary: &MemoryDictionary, weight: i32, text: &str) -> i32 {
    entry_score_q16_with_length_bonus(
        weight,
        text,
        DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16,
        DictionaryWeightScale::new(dictionary),
    )
}

fn entry_score_q16_with_length_bonus(
    weight: i32,
    text: &str,
    bonus_per_character_q16: i32,
    weight_scale: DictionaryWeightScale,
) -> i32 {
    let length_bonus =
        text.chars().count().saturating_sub(1).min(8) as i32 * bonus_per_character_q16;
    weight_scale.score_q16(weight).saturating_add(length_bonus)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(model);
}

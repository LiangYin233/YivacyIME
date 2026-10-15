//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::PinyinGraph;
use yivacy_types::{
    Candidate, CandidateKind, CandidateSource, ContextScoreSnapshot, LearningToken, Segment,
    SegmentKind, YivacyError,
};

pub use yivacy_rules::decoder::*;

mod octagram;
pub use octagram::{validate_octagram_file, OctagramModel};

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
    pub kind: SegmentKind,
    pub penalty_q16: i32,
    pub correction_edits: u8,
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
        if is_cancelled(cancellation) {
            return None;
        }
        let graph = (code.contains('\'') || max_correction_edits > 0)
            .then(|| PinyinGraph::new(code, max_correction_edits));
        let edges = segment_edges_inner_with_graph(dictionary, code, graph.as_ref(), cancellation)?;
        let correction_edges = if max_correction_edits == 0 {
            Vec::new()
        } else {
            pinyin_code_edges_with_graph(
                dictionary,
                graph.as_ref().expect("correction graph was created"),
                max_correction_edits,
                cancellation,
            )?
        };
        Some(Self {
            code: code.to_owned(),
            edges,
            correction_edges,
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
                        score_q16: weight_q16(entry.weight).saturating_sub(spelling_penalty),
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
                score_q16: weight_q16(entry.weight).saturating_sub(spelling_penalty),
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
                score_q16: weight_q16(entry.weight).saturating_sub(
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
    for edge in edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end < code_len && edge.kind == SegmentKind::Exact)
    {
        if is_cancelled(cancellation) {
            return None;
        }
        let consumed_code_len = u16::try_from(edge.end).unwrap_or(u16::MAX);
        for entry in dictionary.lookup(&edge.code, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            let text_len = entry.text.chars().count();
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
            .then_with(|| left.consumed_code_len.cmp(&right.consumed_code_len))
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
    let graph = code.contains('\'').then(|| PinyinGraph::new(code, 0));
    segment_edges_inner_with_graph(dictionary, code, graph.as_ref(), cancellation)
}

fn segment_edges_inner_with_graph(
    dictionary: &MemoryDictionary,
    code: &str,
    graph: Option<&PinyinGraph>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    if code.is_empty() {
        return Some(Vec::new());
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
            kind: SegmentKind::Raw,
            penalty_q16: 1 << 16,
            correction_edits: 0,
        });
    }
    if code.contains('\'') {
        edges.extend(pinyin_code_edges_with_graph(
            dictionary,
            graph.expect("apostrophe segmentation requires a pinyin graph"),
            0,
            cancellation,
        )?);
    }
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
    Some(ranked_edges)
}

fn pinyin_code_edges_with_graph(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    max_correction_edits: u8,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    if is_cancelled(cancellation) {
        return None;
    }
    let matches = match cancellation {
        Some(token) => dictionary.codes_matching_pinyin_graph_cancellable(
            &graph,
            max_correction_edits,
            MAX_PINYIN_GRAPH_STATES_PER_START,
            MAX_PINYIN_CODE_MATCHES,
            token,
        )?,
        None => dictionary.codes_matching_pinyin_graph(
            &graph,
            max_correction_edits,
            MAX_PINYIN_GRAPH_STATES_PER_START,
            MAX_PINYIN_CODE_MATCHES,
        ),
    };
    if is_cancelled(cancellation) {
        return None;
    }
    Some(
        matches
            .into_iter()
            .map(|matched| SegmentEdge {
                start: matched.start,
                end: matched.end,
                code: matched.code,
                kind: SegmentKind::Exact,
                penalty_q16: i32::from(matched.correction_edits)
                    .saturating_mul(CORRECTION_EDIT_PENALTY_Q16),
                correction_edits: matched.correction_edits,
            })
            .collect(),
    )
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
    text: String,
    score_q16: i32,
    octagram_score_q16: i32,
    edge_count: u16,
    correction_edits: u8,
    last_word: String,
    previous_word: String,
    token_path: Vec<LearningToken>,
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
    ) -> (i32, i32) {
        let octagram_score = self
            .octagram
            .filter(|_| !(path.edge_count == 0 && ends_input))
            .map_or(0, |model| {
                let context = match (path.previous_word.is_empty(), path.last_word.is_empty()) {
                    (true, true) => String::new(),
                    (true, false) => path.last_word.clone(),
                    (false, true) => path.previous_word.clone(),
                    (false, false) => format!("{}{}", path.previous_word, path.last_word),
                };
                octagram_score_q16_with_scale(
                    model.score(&context, &entry.text, ends_input),
                    settings.octagram_q16_per_score_point,
                )
            });
        let score = path
            .score_q16
            .saturating_add(entry_score_q16_with_length_bonus(
                entry.weight,
                &entry.text,
                settings.length_bonus_per_character_q16,
            ))
            .saturating_add(self.context_model.map_or(0, |model| {
                model.score_q16(&path.previous_word, &path.last_word, &entry.text)
            }))
            .saturating_add(self.user_context.map_or(0, |model| {
                model
                    .score_q16(&path.last_word, &entry.text)
                    .saturating_mul(i32::from(
                        settings.search.user_context_weight_percent.min(
                            yivacy_rules::ENGINE_RULES
                                .decoder
                                .max_user_context_weight_percent,
                        ),
                    ))
                    / 100
            }))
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
                .saturating_mul(Q16_SCORE_UNIT)
            })
            .saturating_sub(edge_penalty_q16);
        (
            score,
            path.octagram_score_q16.saturating_add(octagram_score),
        )
    }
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
///
/// The model reranks multi-entry paths only. A single edge spanning the entire
/// input remains a direct dictionary lookup and does not receive an Octagram score.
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
    let mut edges_by_start: Vec<Vec<SegmentEdge>> = vec![Vec::new(); chars.len()];
    for edge in analysis.edges.iter().cloned() {
        if is_cancelled(cancellation) {
            return None;
        }
        if edge.kind == SegmentKind::Exact && edge.start < chars.len() {
            edges_by_start[edge.start].push(edge);
        }
    }
    for edges in &mut edges_by_start {
        edges.sort_by(edge_order);
    }

    let mut beams: Vec<Vec<PartialPath>> = vec![Vec::new(); chars.len() + 1];
    beams[0].push(PartialPath {
        text: String::new(),
        score_q16: 0,
        octagram_score_q16: 0,
        edge_count: 0,
        correction_edits: 0,
        last_word: initial_context
            .last()
            .map_or_else(String::new, |token| token.text.clone()),
        previous_word: initial_context
            .iter()
            .rev()
            .nth(1)
            .map_or_else(String::new, |token| token.text.clone()),
        token_path: Vec::new(),
    });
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
            for edge in &edges_by_start[position] {
                if is_cancelled(cancellation) {
                    return None;
                }
                let mut expanded = false;
                for entry in dictionary.lookup(&edge.code, MAX_EDGE_ENTRIES) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    expanded = true;
                    let end = edge.end;
                    let mut text = path.text.clone();
                    text.push_str(&entry.text);
                    let mut token_path = path.token_path.clone();
                    token_path.push(LearningToken {
                        code: edge.code.clone(),
                        text: entry.text.clone(),
                    });
                    let (score_q16, octagram_score_q16) = scoring.extension_score_q16(
                        &path,
                        entry,
                        end == chars.len(),
                        &settings,
                        edge.penalty_q16,
                    );
                    beams[end].push(PartialPath {
                        text,
                        score_q16,
                        octagram_score_q16,
                        edge_count: path.edge_count.saturating_add(1),
                        correction_edits: path
                            .correction_edits
                            .saturating_add(edge.correction_edits),
                        last_word: entry.text.clone(),
                        previous_word: path.last_word.clone(),
                        token_path,
                    });
                }
                if expanded {
                    prune_paths(
                        &mut beams[edge.end],
                        search.beam_width,
                        search.paths_per_context,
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
            .any(|candidate| candidate.candidate.text == path.text)
        {
            continue;
        }
        let kind = full_span_candidate_kind(&path.text);
        candidates.push(DecodedCandidate {
            candidate: Candidate {
                id: (candidates.len() as u32).saturating_add(1),
                text: path.text,
                kind,
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: path.score_q16,
                annotation: (path.octagram_score_q16 > 0).then(|| OCTAGRAM_ANNOTATION.to_owned()),
            },
            token_path: path.token_path,
        });
    }
    Some(candidates)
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

fn correction_candidates_inner(
    dictionary: &MemoryDictionary,
    code: &str,
    search: BeamSearchSettings,
    max_correction_edits: u8,
    scoring: BeamScoringContext<'_>,
    analysis: Option<&SegmentationAnalysis>,
    cancellation: Option<&AtomicBool>,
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

    let chars: Vec<char> = code.chars().collect();
    let settings = BeamModelSettings::new(search);
    let edit_levels = usize::from(max_correction_edits) + 1;
    let mut edges_by_start: Vec<Vec<SegmentEdge>> = vec![Vec::new(); chars.len()];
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
    for edge in analysis
        .edges
        .iter()
        .filter(|edge| edge.kind == SegmentKind::Exact)
        .cloned()
        .chain(
            analysis
                .correction_edges
                .iter()
                .filter(|edge| edge.correction_edits > 0)
                .cloned(),
        )
    {
        if is_cancelled(cancellation) {
            return None;
        }
        if edge.start < chars.len() {
            edges_by_start[edge.start].push(edge);
        }
    }
    for edges in &mut edges_by_start {
        if is_cancelled(cancellation) {
            return None;
        }
        edges.sort_by(edge_order);
    }

    let mut beams: Vec<Vec<Vec<PartialPath>>> =
        vec![vec![Vec::new(); edit_levels]; chars.len() + 1];
    beams[0][0].push(PartialPath {
        text: String::new(),
        score_q16: 0,
        octagram_score_q16: 0,
        edge_count: 0,
        correction_edits: 0,
        last_word: scoring
            .initial_context
            .last()
            .map_or_else(String::new, |token| token.text.clone()),
        previous_word: scoring
            .initial_context
            .iter()
            .rev()
            .nth(1)
            .map_or_else(String::new, |token| token.text.clone()),
        token_path: Vec::new(),
    });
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
            for edge in &edges_by_start[position] {
                if is_cancelled(cancellation) {
                    return None;
                }
                let next_edits = current[0]
                    .correction_edits
                    .saturating_add(edge.correction_edits);
                let next_edit_level = usize::from(next_edits);
                if next_edit_level >= edit_levels {
                    continue;
                }
                let mut expanded = false;
                for path in &current {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    for entry in dictionary.lookup(&edge.code, MAX_EDGE_ENTRIES) {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        expanded = true;
                        let mut text = path.text.clone();
                        text.push_str(&entry.text);
                        let (score_q16, octagram_score_q16) = scoring.extension_score_q16(
                            path,
                            entry,
                            edge.end == chars.len(),
                            &settings,
                            edge.penalty_q16,
                        );
                        beams[edge.end][next_edit_level].push(PartialPath {
                            text,
                            score_q16,
                            octagram_score_q16,
                            edge_count: path.edge_count.saturating_add(1),
                            correction_edits: next_edits,
                            last_word: entry.text.clone(),
                            previous_word: path.last_word.clone(),
                            token_path: Vec::new(),
                        });
                    }
                }
                if expanded {
                    prune_paths(
                        &mut beams[edge.end][next_edit_level],
                        search.beam_width,
                        search.paths_per_context,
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
            .any(|candidate: &Candidate| candidate.text == path.text)
        {
            continue;
        }
        let kind = full_span_candidate_kind(&path.text);
        candidates.push(Candidate {
            id: (candidates.len() as u32).saturating_add(1),
            text: path.text,
            kind,
            consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
            code: code.to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: path.score_q16,
            annotation: Some(if path.octagram_score_q16 > 0 {
                format!("纠错 · {OCTAGRAM_ANNOTATION}")
            } else {
                "纠错".to_owned()
            }),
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
}

fn path_order(left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.last_word.cmp(&right.last_word))
        .then_with(|| left.previous_word.cmp(&right.previous_word))
}

fn prune_paths(paths: &mut Vec<PartialPath>, beam_width: usize, paths_per_context: usize) {
    paths.sort_by(path_order);
    let paths_per_context = paths_per_context.max(1);
    let selected = {
        let mut context_counts = HashMap::<(&str, &str), usize>::new();
        let mut context_texts = HashSet::<(&str, &str, &str)>::new();
        let mut selected = Vec::with_capacity(paths.len().min(beam_width));
        for (index, path) in paths.iter().enumerate() {
            let context = (path.previous_word.as_str(), path.last_word.as_str());
            if !context_texts.insert((context.0, context.1, path.text.as_str())) {
                continue;
            }
            let count = context_counts.entry(context).or_default();
            if *count >= paths_per_context {
                continue;
            }
            *count += 1;
            selected.push(index);
            if selected.len() == beam_width {
                break;
            }
        }
        selected
    };
    let mut selected = selected.into_iter().peekable();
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
    weight_q16(weight).saturating_add(length_bonus)
}

fn weight_q16(weight: i32) -> i32 {
    let value = weight.max(0) as u32;
    if value == 0 {
        return 0;
    }
    let exponent = u32::BITS - value.leading_zeros() - 1;
    let base = i32::try_from(exponent)
        .unwrap_or(i32::MAX)
        .saturating_mul(4_096);
    let remainder = value.saturating_sub(1u32 << exponent);
    let fraction = (remainder >> exponent.saturating_sub(4))
        .min(15)
        .saturating_mul(256);
    base.saturating_add(i32::try_from(fraction).unwrap_or(i32::MAX))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(model);
}

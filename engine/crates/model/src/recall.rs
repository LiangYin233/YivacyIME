//! Exact, abbreviation, and prefix candidate recall.

mod mixed;
mod prefix;
mod selection;

pub(crate) use mixed::mixed_spelling_candidates;
pub(crate) use prefix::prefix_candidates;
use selection::{RecallSelection, recall_order};

use crate::analysis::{SegmentationAnalysis, lookup_edge_entries};
use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::unigram::DictionaryWeightScale;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::collections::hash_map::Entry;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_pinyin::SpellingRules;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, SegmentKind, is_cancelled,
    single_candidate_char,
};

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
#[cfg(test)]
pub(crate) fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    exact_candidates_inner(dictionary, analysis, rank, None, cancellation)
}

/// Scores exact whole-input rows and collects all exact dictionary texts in one pass.
pub(crate) fn exact_candidates_and_texts_with_analysis<'a>(
    dictionary: &'a MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<RankedEntry>, HashSet<&'a str>)> {
    let mut direct_texts = HashSet::default();
    let candidates = exact_candidates_inner(
        dictionary,
        analysis,
        rank,
        Some(&mut direct_texts),
        cancellation,
    )?;
    Some((candidates, direct_texts))
}

fn exact_candidates_inner<'a>(
    dictionary: &'a MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    mut direct_texts: Option<&mut HashSet<&'a str>>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    if analysis.code().is_empty() {
        return Some(Vec::new());
    }
    analysis.assert_dictionary(dictionary);
    let mut collector = RecallCollector::new(dictionary, rank);
    let input_len = analysis.pinyin_graph.input_len();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    for edge in analysis
        .edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end == input_len && edge.kind == SegmentKind::Exact)
    {
        if is_cancelled(cancellation) {
            return None;
        }
        let match_kind = if edge.is_abbreviation {
            CandidateMatchKind::Abbreviation
        } else {
            CandidateMatchKind::FullSpelling
        };
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if let Some(texts) = direct_texts.as_deref_mut() {
                texts.insert(entry.text());
            }
            let attributes = if edge.is_abbreviation {
                vec![CandidateAttribute::Abbreviation]
            } else {
                Vec::new()
            };
            collector.push_entry(
                entry,
                consumed_code_len,
                entry.code(),
                edge.penalty_q16,
                attributes,
                match_kind,
            );
        }
    }
    sort_and_dedup_candidates(&mut collector.candidates);
    for (index, item) in collector.candidates.iter_mut().enumerate() {
        item.candidate.id = (index as u32).saturating_add(1);
    }
    (!is_cancelled(cancellation)).then_some(collector.candidates)
}

/// Shared options for supplemental abbreviation and prefix recall.
pub(crate) struct RecallOptions<'a> {
    pub(crate) limit: usize,
    pub(crate) excluded_texts: Option<&'a HashSet<&'a str>>,
    pub(crate) has_context: bool,
    pub(crate) cancellation: Option<&'a AtomicBool>,
}

/// Recalls complete entries through bounded mixed spelling paths.
pub(crate) fn abbreviation_candidates(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    rules: &SpellingRules,
    options: RecallOptions<'_>,
    rank: impl FnMut(&mut Candidate),
) -> Option<Vec<RankedEntry>> {
    abbreviation_candidates_inner(
        dictionary,
        abbreviation,
        rules,
        options,
        rank,
        #[cfg(test)]
        None,
    )
}

#[inline]
fn abbreviation_candidates_inner(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    rules: &SpellingRules,
    options: RecallOptions<'_>,
    rank: impl FnMut(&mut Candidate),
    #[cfg(test)] test_search: Option<(usize, bool)>,
) -> Option<Vec<RankedEntry>> {
    let (single_initial_limit, force_general_search) =
        (decoder_defaults::MAX_ABBREVIATION_CODES, false);
    #[cfg(test)]
    let (single_initial_limit, force_general_search) =
        test_search.unwrap_or((single_initial_limit, force_general_search));
    let RecallOptions {
        limit,
        excluded_texts,
        has_context,
        cancellation,
    } = options;
    let limit = limit.min(decoder_defaults::MAX_PREFIX_ENTRIES);
    if abbreviation.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let mut collector = RecallCollector::new(dictionary, rank);
    let input_len = abbreviation.chars().count();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    let single_initial = input_len == 1;
    let mut search_general = true;
    if let Some(initial) = abbreviation.chars().next().filter(|_| single_initial) {
        let mut terminals = dictionary.single_syllable_terminals_for_initial(initial);
        search_general = false;
        for (code, key_id) in terminals.by_ref().take(single_initial_limit) {
            if is_cancelled(cancellation) {
                return None;
            }
            let mut accepted = false;
            rules.for_each_abbreviation_prefix(code, |length| {
                accepted |= length == 1;
            });
            if !accepted {
                continue;
            }
            search_general |= dictionary.key_code(key_id) != code;
            let spelling_penalty = ranking_defaults::SPELLING_ABBREVIATION_PENALTY_Q16;
            for entry in dictionary.lookup(code, usize::MAX) {
                if is_cancelled(cancellation) {
                    return None;
                }
                if !yivacy_types::is_single_candidate_char(entry.text())
                    || excluded_texts.is_some_and(|texts| texts.contains(entry.text()))
                {
                    continue;
                }
                collector.push_entry(
                    entry,
                    consumed_code_len,
                    code,
                    spelling_penalty,
                    vec![CandidateAttribute::Abbreviation],
                    CandidateMatchKind::Abbreviation,
                );
            }
        }
        // One input character normally reaches only one terminal. The flattened lookup
        // above already covers those rows, unless capped or the trie key names another code.
        search_general |= terminals.next().is_some();
    }
    let spelling_matches = if force_general_search || search_general {
        let spelling_limit = if has_context {
            usize::MAX
        } else {
            (limit * 4).max(64)
        };
        dictionary.codes_matching_spelling(
            abbreviation,
            rules,
            decoder_defaults::MAX_SPELLING_STATES,
            spelling_limit,
            cancellation,
        )?
    } else {
        Vec::new()
    };
    if is_cancelled(cancellation) {
        return None;
    }
    for spelling_match in spelling_matches {
        if is_cancelled(cancellation) {
            return None;
        }
        let spelling_penalty = spelling_match.match_penalty;
        for entry in dictionary.lookup_key(spelling_match.key_id, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if (single_initial && !yivacy_types::is_single_candidate_char(entry.text()))
                || excluded_texts.is_some_and(|texts| texts.contains(entry.text()))
            {
                continue;
            }
            collector.push_entry(
                entry,
                consumed_code_len,
                entry.code(),
                spelling_penalty,
                vec![CandidateAttribute::Abbreviation],
                CandidateMatchKind::Abbreviation,
            );
        }
    }
    sort_and_dedup_candidates(&mut collector.candidates);
    retain_stratified_abbreviation_words(dictionary, &mut collector.candidates, limit);
    (!is_cancelled(cancellation)).then_some(collector.candidates)
}

const ABBREVIATION_STRATA_RESERVE: usize = 2;

/// Keeps all single characters and distributes word quota across distinct target
/// syllable counts before filling remaining capacity by global score order.
fn retain_stratified_abbreviation_words(
    dictionary: &MemoryDictionary,
    candidates: &mut Vec<RankedEntry>,
    limit: usize,
) {
    if candidates.len() <= limit {
        return;
    }
    let word_count = candidates
        .iter()
        .filter(|item| !yivacy_types::is_single_candidate_char(&item.candidate.text))
        .count();
    if word_count <= limit {
        return;
    }
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for (index, item) in candidates.iter().enumerate() {
        if yivacy_types::is_single_candidate_char(&item.candidate.text) {
            continue;
        }
        let syl_len = item
            .key_id
            .map_or(0, |key_id| dictionary.key_syllables(key_id).len());
        if let Some((_, indices)) = groups.iter_mut().find(|(len, _)| *len == syl_len) {
            indices.push(index);
        } else {
            groups.push((syl_len, vec![index]));
        }
    }
    let mut reserved = vec![false; candidates.len()];
    let mut remaining = limit;
    for round in 0..ABBREVIATION_STRATA_RESERVE {
        for (_, indices) in &groups {
            if remaining == 0 {
                break;
            }
            if let Some(&index) = indices.get(round) {
                reserved[index] = true;
                remaining -= 1;
            }
        }
    }
    let mut index = 0;
    candidates.retain(|item| {
        let keep = reserved[index] || yivacy_types::is_single_candidate_char(&item.candidate.text);
        index += 1;
        if keep || remaining == 0 {
            keep
        } else {
            remaining -= 1;
            true
        }
    });
}

fn is_broken_syllable_boundary(analysis: &SegmentationAnalysis, boundary: usize) -> bool {
    let next_edges = analysis.pinyin_graph.edges_from(boundary);
    let has_ambiguous_seam = next_edges.iter().any(|edge| edge.is_ambiguous_seam);
    if !has_ambiguous_seam {
        return false;
    }
    !next_edges.iter().any(|edge| {
        edge.syllable.is_some()
            && edge.correction_edits == 0
            && !edge.is_partial
            && !edge.is_fuzzy
            && !edge.is_ambiguous_seam
    })
}

/// Scores leading choices from the refresh's shared analysis before pruning.
pub(crate) fn prefix_unit_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    has_context: bool,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    let code = analysis.code();
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    analysis.assert_dictionary(dictionary);
    if is_cancelled(cancellation) {
        return None;
    }
    let code_len = code.chars().count();
    let limit = limit.min(decoder_defaults::MAX_PARTIAL_WORD_CANDIDATES);
    let weight_scale = DictionaryWeightScale::new(dictionary);
    let mut selection = RecallSelection::new(limit);
    let mut scratch = empty_candidate();
    let edges = &analysis.edges;
    for edge in edges.iter().filter(|edge| {
        edge.start == 0
            && edge.end < code_len
            && edge.kind == SegmentKind::Exact
            && !(analysis.full_spelling_coverage && edge.is_abbreviation)
            && !is_broken_syllable_boundary(analysis, edge.end)
    }) {
        if is_cancelled(cancellation) {
            return None;
        }
        let consumed_code_len = u16::try_from(edge.end).unwrap_or(u16::MAX);
        let uncovered_penalty = (code_len.saturating_sub(edge.end) as i32)
            .saturating_mul(ranking_defaults::INCOMPLETE_CODE_PENALTY_Q16);
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            let text = entry.text();
            if edge.penalize_embedded_ascii && text.is_ascii() {
                continue;
            }
            let raw_score = weight_scale
                .score_q16(entry.weight())
                .saturating_sub(edge.penalty_q16);
            let single_char = single_candidate_char(text);
            if !has_context {
                let adjusted = raw_score.saturating_sub(uncovered_penalty);
                if let Some(ch) = single_char {
                    if selection.single_is_strictly_better(ch, consumed_code_len, adjusted) {
                        continue;
                    }
                } else if selection.word_floor().is_some_and(|floor| adjusted < floor) {
                    continue;
                }
            }
            fill_candidate(
                &mut scratch,
                entry,
                consumed_code_len,
                entry.code(),
                raw_score,
            );
            rank(&mut scratch);
            selection.insert_with_scratch(
                text,
                single_char,
                entry.key_id(),
                CandidateMatchKind::PartialSelection,
                &mut scratch,
            );
        }
    }
    (!is_cancelled(cancellation)).then(|| selection.finish_unsorted())
}

struct RecallCollector<F> {
    weight_scale: DictionaryWeightScale,
    rank: F,
    candidates: Vec<RankedEntry>,
}

impl<F: FnMut(&mut Candidate)> RecallCollector<F> {
    fn new(dictionary: &MemoryDictionary, rank: F) -> Self {
        Self {
            weight_scale: DictionaryWeightScale::new(dictionary),
            rank,
            candidates: Vec::new(),
        }
    }

    fn push_entry(
        &mut self,
        entry: DictionaryEntryView<'_>,
        consumed_code_len: u16,
        code: &str,
        penalty_q16: i32,
        attributes: Vec<CandidateAttribute>,
        match_kind: CandidateMatchKind,
    ) {
        let score = self
            .weight_scale
            .score_q16(entry.weight())
            .saturating_sub(penalty_q16);
        let mut candidate = recall_candidate(entry, consumed_code_len, code, score, attributes);
        (self.rank)(&mut candidate);
        self.candidates.push(RankedEntry::recalled(
            candidate,
            Some(entry.key_id()),
            match_kind,
        ));
    }
}

pub(super) fn empty_candidate() -> Candidate {
    Candidate {
        id: 0,
        text: String::new(),
        consumed_code_len: 0,
        code: String::new(),
        source: CandidateSource::Dictionary,
        score_q16: 0,
        attributes: Vec::new(),
        annotation: None,
    }
}

pub(super) fn fill_candidate(
    candidate: &mut Candidate,
    entry: DictionaryEntryView<'_>,
    consumed_code_len: u16,
    code: &str,
    score_q16: i32,
) {
    candidate.id = 0;
    candidate.text.clear();
    candidate.text.push_str(entry.text());
    candidate.consumed_code_len = consumed_code_len;
    candidate.code.clear();
    candidate.code.push_str(code);
    candidate.source = CandidateSource::Dictionary;
    candidate.score_q16 = score_q16;
    candidate.attributes.clear();
    match entry.annotation() {
        Some(annotation) => {
            let dst = candidate.annotation.get_or_insert_with(String::new);
            dst.clear();
            dst.push_str(annotation);
        }
        None => candidate.annotation = None,
    }
}

/// Builds one dictionary recall candidate; ids are assigned after ranking.
fn recall_candidate(
    entry: DictionaryEntryView<'_>,
    consumed_code_len: u16,
    code: &str,
    score_q16: i32,
    attributes: Vec<CandidateAttribute>,
) -> Candidate {
    Candidate {
        id: 0,
        text: entry.text().to_owned(),
        consumed_code_len,
        code: code.to_owned(),
        source: CandidateSource::Dictionary,
        score_q16,
        attributes,
        annotation: entry.annotation().map(str::to_owned),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DedupAction {
    Drop,
    Keep,
    NormalizeAttr,
    PromoteAndNormalize,
}

fn sort_and_dedup_candidates(candidates: &mut Vec<RankedEntry>) {
    if candidates.len() <= 1 {
        return;
    }
    candidates.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
    let mut actions = vec![DedupAction::Drop; candidates.len()];
    let mut identities: HashMap<(&str, u16), usize> =
        HashMap::with_capacity_and_hasher(candidates.len(), Default::default());
    for (idx, item) in candidates.iter().enumerate() {
        let key = (
            item.candidate.text.as_str(),
            item.candidate.consumed_code_len,
        );
        match identities.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(idx);
                actions[idx] = DedupAction::Keep;
            }
            Entry::Occupied(entry) => {
                let kept_idx = *entry.get();
                if item.match_kind == CandidateMatchKind::FullSpelling
                    && candidates[kept_idx].match_kind == CandidateMatchKind::Abbreviation
                {
                    actions[kept_idx] = DedupAction::PromoteAndNormalize;
                } else if actions[kept_idx] == DedupAction::Keep {
                    actions[kept_idx] = DedupAction::NormalizeAttr;
                }
            }
        }
    }
    drop(identities);
    let mut actions = actions.into_iter();
    candidates.retain_mut(|item| {
        let action = actions.next().expect("one dedup action per candidate");
        if action == DedupAction::Drop {
            return false;
        }
        if matches!(
            action,
            DedupAction::NormalizeAttr | DedupAction::PromoteAndNormalize
        ) {
            if action == DedupAction::PromoteAndNormalize {
                item.match_kind = CandidateMatchKind::FullSpelling;
            }
            item.candidate
                .attributes
                .retain(|attribute| *attribute != CandidateAttribute::Abbreviation);
            if item.match_kind == CandidateMatchKind::Abbreviation {
                item.candidate
                    .attributes
                    .push(CandidateAttribute::Abbreviation);
                item.candidate.attributes.sort_unstable();
            }
        }
        true
    });
}

#[cfg(test)]
mod tests {
    include!("recall/tests.rs");
    yivacy_tests!(recall);
}

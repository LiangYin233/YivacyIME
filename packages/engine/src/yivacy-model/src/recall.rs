//! Exact, abbreviation, and prefix candidate recall.

use yivacy_types::CandidateAttribute;

use super::analysis::{is_cancelled, lookup_edge_entries, SegmentationAnalysis};
use super::weights::entry_score_q16;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;

use yivacy_types::{Candidate, CandidateSource, SegmentKind};

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
pub fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(dictionary.parameters().decoder.max_word_candidates);
    let mut candidates = Vec::new();
    if limit == 0 || analysis.code().is_empty() {
        return Some(candidates);
    }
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
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            let mut candidate = Candidate {
                id: 0,
                text: entry.text().to_owned(),
                consumed_code_len,
                code: entry.code().to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                    .saturating_sub(edge.penalty_q16),
                attributes: if edge.penalty_q16 > 0 && edge.correction_edits == 0 {
                    vec![CandidateAttribute::Abbreviation]
                } else {
                    Vec::new()
                },
                annotation: None,
            };
            rank(&mut candidate);
            candidates.push(candidate);
        }
    }
    sort_dedup_and_limit_candidates(&mut candidates, limit);
    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.id = (index as u32).saturating_add(1);
    }
    (!is_cancelled(cancellation)).then_some(candidates)
}

/// Returns all exact dictionary texts that cover the complete analyzed input.
pub fn exact_texts_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
) -> BTreeSet<String> {
    let input_len = analysis.pinyin_graph.input_len();
    analysis
        .edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end == input_len && edge.kind == SegmentKind::Exact)
        .flat_map(|edge| lookup_edge_entries(dictionary, edge, usize::MAX))
        .map(|entry| entry.text().to_owned())
        .collect()
}

/// Recalls complete entries through bounded mixed spelling paths.
pub fn abbreviation_candidates(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(dictionary.parameters().decoder.max_prefix_entries);
    if abbreviation.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let mut candidates = Vec::new();
    let input_len = abbreviation.chars().count();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    let single_initial = input_len == 1;
    if single_initial {
        if let Some(initial) = abbreviation.chars().next() {
            let rules = dictionary.spelling_rules();
            for code in dictionary
                .single_syllable_codes_for_initial(initial)
                .take(dictionary.parameters().decoder.max_abbreviation_codes)
            {
                if is_cancelled(cancellation) {
                    return None;
                }
                let mut accepted = false;
                rules.for_each_abbreviation_prefix(&code, |length| {
                    accepted |= length == 1;
                });
                if !accepted {
                    continue;
                }
                let spelling_penalty = dictionary
                    .parameters()
                    .ranking
                    .spelling_abbreviation_penalty_q16;
                for entry in dictionary.lookup(&code, usize::MAX) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if entry.text().chars().count() != 1 {
                        continue;
                    }
                    let mut candidate = Candidate {
                        id: 0,
                        text: entry.text().to_owned(),
                        consumed_code_len,
                        code: code.to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                            .saturating_sub(spelling_penalty),
                        attributes: vec![CandidateAttribute::Abbreviation],
                        annotation: None,
                    };
                    rank(&mut candidate);
                    candidates.push(candidate);
                }
            }
        }
    }
    let spelling_matches = match cancellation {
        Some(token) => dictionary.codes_matching_spelling_cancellable(
            abbreviation,
            dictionary.parameters().decoder.max_spelling_states,
            usize::MAX,
            token,
        )?,
        None => dictionary.codes_matching_spelling(
            abbreviation,
            dictionary.parameters().decoder.max_spelling_states,
            usize::MAX,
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
        for entry in dictionary.lookup_key(spelling_match.key_id, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if single_initial && entry.text().chars().count() != 1 {
                continue;
            }
            let mut candidate = Candidate {
                id: 0,
                text: entry.text().to_owned(),
                consumed_code_len,
                code: spelling_match.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                    .saturating_sub(spelling_penalty),
                attributes: vec![CandidateAttribute::Abbreviation],
                annotation: None,
            };
            rank(&mut candidate);
            candidates.push(candidate);
        }
    }
    sort_dedup_and_limit_candidates(&mut candidates, limit);
    (!is_cancelled(cancellation)).then_some(candidates)
}

/// Recalls entries whose code begins with an unfinished query.
pub fn prefix_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(dictionary.parameters().decoder.max_prefix_entries);
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }

    let mut candidates = RecallSelection::new(limit);
    let input_len = code.chars().count();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    let single_initial = input_len == 1;
    let full_codes: Box<dyn Iterator<Item = String> + '_> = if single_initial {
        Box::new(
            dictionary
                .single_syllable_codes_for_initial(code.chars().next().expect("single char exists"))
                .take(dictionary.parameters().decoder.max_prefix_codes),
        )
    } else {
        Box::new(dictionary.codes_with_prefix(code))
    };
    for full_code in full_codes {
        if is_cancelled(cancellation) {
            return None;
        }
        for entry in dictionary.lookup(&full_code, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if single_initial && entry.text().chars().count() != 1 {
                continue;
            }
            let mut candidate = Candidate {
                id: 0,
                text: entry.text().to_owned(),
                consumed_code_len,
                code: entry.code().to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                    .saturating_sub(
                        i32::try_from(entry.code().chars().count().saturating_sub(input_len))
                            .unwrap_or(i32::MAX)
                            .saturating_mul(
                                dictionary
                                    .parameters()
                                    .ranking
                                    .prefix_completion_penalty_per_letter_q16,
                            ),
                    ),
                attributes: Vec::new(),
                annotation: None,
            };
            rank(&mut candidate);
            candidates.insert(candidate);
        }
    }
    let candidates = candidates.finish();
    (!is_cancelled(cancellation)).then_some(candidates)
}

/// Scores leading choices from the refresh's shared analysis before pruning.
pub fn prefix_unit_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let code = analysis.code();
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let code_len = code.chars().count();
    let limit = limit.min(dictionary.parameters().decoder.max_word_candidates);
    let mut candidates = Vec::new();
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
                text: entry.text().to_owned(),
                consumed_code_len,
                code: entry.code().to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                    .saturating_sub(edge.penalty_q16),
                attributes: Vec::new(),
                annotation: None,
            };
            rank(&mut candidate);
            candidates.push(candidate);
        }
    }
    sort_dedup_and_limit_candidates(&mut candidates, limit);
    (!is_cancelled(cancellation)).then_some(candidates)
}

/// Keeps every single-character candidate and up to `limit` word or phrase candidates.
/// The input must already be in the desired display order.
pub fn retain_candidate_budget(candidates: &mut Vec<Candidate>, limit: usize) {
    let mut retained_words = 0;
    candidates.retain(|candidate| {
        if candidate.text.chars().count() == 1 {
            true
        } else if retained_words < limit {
            retained_words += 1;
            true
        } else {
            false
        }
    });
}

fn sort_dedup_and_limit_candidates(candidates: &mut Vec<Candidate>, limit: usize) {
    candidates.sort_by(recall_order);
    let mut identities = HashSet::new();
    candidates.retain(|candidate| {
        identities.insert((candidate.text.clone(), candidate.consumed_code_len))
    });
    retain_candidate_budget(candidates, limit);
}

fn recall_order(left: &Candidate, right: &Candidate) -> Ordering {
    candidate_order(left, right).then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
}

/// Retains all distinct single characters and the best word identities while scanning.
pub(super) struct RecallSelection {
    singles: HashMap<(String, u16), Candidate>,
    words: Vec<Candidate>,
    limit: usize,
}

impl RecallSelection {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            singles: HashMap::new(),
            words: Vec::with_capacity(limit),
            limit,
        }
    }

    pub(super) fn insert(&mut self, candidate: Candidate) {
        if candidate.text.chars().count() == 1 {
            let identity = (candidate.text.clone(), candidate.consumed_code_len);
            match self.singles.entry(identity) {
                Entry::Occupied(mut entry) => {
                    if recall_order(&candidate, entry.get()).is_lt() {
                        entry.insert(candidate);
                    }
                }
                Entry::Vacant(entry) => {
                    entry.insert(candidate);
                }
            }
            return;
        }
        if self.words.len() == self.limit
            && !recall_order(&candidate, self.words.last().expect("full word selection")).is_lt()
        {
            return;
        }
        if let Some(index) = self.words.iter().position(|existing| {
            existing.text == candidate.text
                && existing.consumed_code_len == candidate.consumed_code_len
        }) {
            if !recall_order(&candidate, &self.words[index]).is_lt() {
                return;
            }
            self.words.remove(index);
        }
        let index = self
            .words
            .partition_point(|existing| !recall_order(&candidate, existing).is_lt());
        self.words.insert(index, candidate);
        self.words.truncate(self.limit);
    }

    pub(super) fn finish(self) -> Vec<Candidate> {
        let mut result: Vec<_> = self.singles.into_values().chain(self.words).collect();
        result.sort_by(recall_order);
        result
    }
}

/// Orders candidates by descending score, then by the shared tie-breakers.
pub fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.attributes.cmp(&right.attributes))
}

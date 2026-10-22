//! Exact, abbreviation, and prefix candidate recall.

use super::analysis::{is_cancelled, lookup_edge_entries, SegmentationAnalysis};
use super::weights::entry_score_q16;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_rules::decoder::{
    MAX_ABBREVIATION_CODES, MAX_PREFIX_CODES, MAX_PREFIX_ENTRIES, MAX_SPELLING_STATES,
    MAX_WORD_CANDIDATES, PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16,
    SPELLING_ABBREVIATION_PENALTY_Q16,
};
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
    let limit = limit.min(MAX_WORD_CANDIDATES);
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
                annotation: (edge.penalty_q16 > 0 && edge.correction_edits == 0)
                    .then(|| "abbrev".to_owned()),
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
                for entry in dictionary.lookup(&code, usize::MAX) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if entry.text().chars().count() != 1 {
                        continue;
                    }
                    candidates.push(Candidate {
                        id: 0,
                        text: entry.text().to_owned(),
                        consumed_code_len: u16::try_from(abbreviation.chars().count())
                            .unwrap_or(u16::MAX),
                        code: code.to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                            .saturating_sub(spelling_penalty),
                        annotation: Some("abbrev".to_owned()),
                    });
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
        for entry in dictionary.lookup_key(spelling_match.key_id, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if abbreviation.chars().count() == 1 && entry.text().chars().count() != 1 {
                continue;
            }
            candidates.push(Candidate {
                id: 0,
                text: entry.text().to_owned(),
                consumed_code_len: u16::try_from(abbreviation.chars().count()).unwrap_or(u16::MAX),
                code: spelling_match.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                    .saturating_sub(spelling_penalty),
                annotation: Some("abbrev".to_owned()),
            });
        }
    }
    candidates.sort_by(candidate_order);
    retain_candidate_budget(&mut candidates, limit);
    Some(candidates)
}

/// Recalls entries whose code begins with an unfinished query.
pub fn prefix_candidates(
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
            .collect::<Vec<_>>()
    } else {
        match cancellation {
            Some(token) => {
                dictionary.ranked_codes_with_prefix_cancellable(code, MAX_PREFIX_CODES, token)?
            }
            None => dictionary.ranked_codes_with_prefix(code, MAX_PREFIX_CODES),
        }
    };
    for full_code in &full_codes {
        if is_cancelled(cancellation) {
            return None;
        }
        for entry in dictionary.lookup(full_code, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if single_initial && entry.text().chars().count() != 1 {
                continue;
            }
            candidates.push(Candidate {
                id: 0,
                text: entry.text().to_owned(),
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: entry.code().to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(dictionary, entry.weight(), entry.text())
                    .saturating_sub(
                        i32::try_from(
                            entry
                                .code()
                                .chars()
                                .count()
                                .saturating_sub(code.chars().count()),
                        )
                        .unwrap_or(i32::MAX)
                        .saturating_mul(PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16),
                    ),
                annotation: None,
            });
        }
    }
    candidates.sort_by(candidate_order);
    retain_candidate_budget(&mut candidates, limit);
    Some(candidates)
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
    let limit = limit.min(MAX_WORD_CANDIDATES);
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
    let order = |left: &Candidate, right: &Candidate| {
        candidate_order(left, right)
            .then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
    };
    candidates.sort_by(order);
    let mut identities = HashSet::new();
    candidates.retain(|candidate| {
        identities.insert((candidate.text.clone(), candidate.consumed_code_len))
    });
    retain_candidate_budget(candidates, limit);
}

/// Orders candidates by descending score, then by the shared tie-breakers.
pub fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.annotation.cmp(&right.annotation))
}

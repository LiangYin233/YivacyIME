//! Candidate deduplication, merging, annotations, and final ordering.

use super::candidates::{
    apply_multi_syllable_length_discount, candidate_has_learning_preference, cap_completion_score,
    CandidateRankingContext,
};
use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use yivacy_rules::ENGINE_RULES;
use yivacy_types::{Candidate, LearningToken};

type CandidatePathKey = (u16, String);

pub(super) fn merge_decoded_beam_results(
    decoded_sentences: Vec<yivacy_model::DecodedCandidate>,
    context: &CandidateRankingContext<'_>,
    exact_candidates: &mut Vec<Candidate>,
) -> (
    BTreeMap<CandidatePathKey, Vec<LearningToken>>,
    Vec<Candidate>,
) {
    let mut decoded_paths = BTreeMap::<CandidatePathKey, Vec<LearningToken>>::new();
    let mut supplemental = Vec::with_capacity(decoded_sentences.len());
    for decoded in decoded_sentences {
        if context
            .direct_texts
            .contains(decoded.candidate.text.as_str())
            || decoded.token_path.len() == 1
        {
            let mut decoded_candidate = decoded.candidate;
            if !has_annotation(
                decoded_candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            ) {
                if let [token] = decoded.token_path.as_slice() {
                    decoded_candidate.code = token.code.clone();
                }
            }
            if context.multi_syllable_query {
                apply_multi_syllable_length_discount(&mut decoded_candidate);
            }
            if context.analysis.candidate_match_kind(
                context.dictionary,
                &decoded_candidate,
                Some(&decoded.token_path),
            ) == yivacy_model::CandidateMatchKind::PrefixCompletion
            {
                let has_learning_preference = candidate_has_learning_preference(
                    &decoded_candidate,
                    Some(&decoded.token_path),
                    context,
                );
                cap_completion_score(
                    &mut decoded_candidate,
                    context.flattened_code_len,
                    context.best_complete_score,
                    has_learning_preference,
                );
            }
            if let Some(target) = exact_candidates.iter_mut().find(|candidate| {
                candidate_path_key(candidate) == candidate_path_key(&decoded_candidate)
            }) {
                let decoded_wins = candidate_order(&decoded_candidate, target) == Ordering::Less;
                if decoded_wins {
                    *target = decoded_candidate.clone();
                }
                if candidate_order(&decoded_candidate, target) != Ordering::Greater
                    && !decoded.token_path.is_empty()
                {
                    decoded_paths.insert(candidate_path_key(target), decoded.token_path);
                }
            } else {
                let key = candidate_path_key(&decoded_candidate);
                if let Some(index) = exact_candidates
                    .iter()
                    .position(|item| candidate_path_key(item) == key)
                {
                    if candidate_order(&decoded_candidate, &exact_candidates[index])
                        == Ordering::Less
                    {
                        exact_candidates[index] = decoded_candidate;
                        if !decoded.token_path.is_empty() {
                            decoded_paths.insert(key, decoded.token_path);
                        }
                    }
                } else {
                    exact_candidates.push(decoded_candidate);
                    if !decoded.token_path.is_empty() {
                        decoded_paths.insert(key, decoded.token_path);
                    }
                }
            }
        } else {
            let candidate = decoded.candidate;
            let key = candidate_path_key(&candidate);
            if let Some(index) = supplemental
                .iter()
                .position(|existing| candidate_path_key(existing) == key)
            {
                if candidate_order(&candidate, &supplemental[index]) == Ordering::Less {
                    supplemental[index] = candidate;
                    if !decoded.token_path.is_empty() {
                        decoded_paths.insert(key, decoded.token_path);
                    }
                }
            } else {
                supplemental.push(candidate);
                if !decoded.token_path.is_empty() {
                    decoded_paths.insert(key, decoded.token_path);
                }
            }
        }
    }
    (decoded_paths, supplemental)
}

pub(super) fn merge_candidates(
    candidates: Vec<Candidate>,
    input_code: &str,
    limit: usize,
) -> Vec<Candidate> {
    let mut merged = BTreeMap::<(u16, String), (Candidate, bool, Option<i32>)>::new();
    for candidate in candidates {
        let committable = candidate.code == input_code
            || has_annotation(candidate.annotation.as_deref(), "abbrev");
        let identity = (candidate.consumed_code_len, candidate.text.clone());
        match merged.entry(identity) {
            Entry::Occupied(mut entry) => {
                let (current, can_commit, gram_score) = entry.get_mut();
                *can_commit |= committable;
                if has_annotation(
                    candidate.annotation.as_deref(),
                    yivacy_model::OCTAGRAM_ANNOTATION,
                ) {
                    *gram_score = Some(
                        gram_score
                            .map_or(candidate.score_q16, |score| score.max(candidate.score_q16)),
                    );
                }
                if candidate_order(&candidate, current) == Ordering::Less {
                    *current = candidate;
                }
            }
            Entry::Vacant(entry) => {
                let gram_score = has_annotation(
                    candidate.annotation.as_deref(),
                    yivacy_model::OCTAGRAM_ANNOTATION,
                )
                .then_some(candidate.score_q16);
                entry.insert((candidate, committable, gram_score));
            }
        }
    }

    let mut result: Vec<_> = merged
        .into_values()
        .map(|(mut candidate, committable, gram_score)| {
            if committable {
                candidate.code = input_code.to_owned();
            }
            if gram_score.is_some_and(|score| score >= candidate.score_q16) {
                candidate.annotation = append_annotation(
                    candidate.annotation.as_deref(),
                    yivacy_model::OCTAGRAM_ANNOTATION,
                );
            }
            candidate
        })
        .collect();
    result.sort_by(candidate_order);
    yivacy_model::retain_candidate_budget(&mut result, limit);
    result
}

pub(super) fn candidate_path_key(candidate: &Candidate) -> CandidatePathKey {
    (candidate.consumed_code_len, candidate.text.clone())
}

pub(super) fn has_annotation(annotation: Option<&str>, label: &str) -> bool {
    annotation.is_some_and(|annotation| annotation.split(" · ").any(|item| item == label))
}

pub(super) fn append_annotation(annotation: Option<&str>, label: &str) -> Option<String> {
    let mut labels = annotation
        .unwrap_or_default()
        .split(" · ")
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>();
    if !labels.contains(&label) {
        labels.push(label);
    }
    labels.sort_unstable();
    Some(labels.join(" · "))
}

pub(super) fn append_correction_candidates(
    mut ranked: Vec<Candidate>,
    corrections: Vec<Candidate>,
    limit: usize,
) -> Vec<Candidate> {
    let ordinary_scores = ranked
        .iter()
        .filter(|candidate| {
            !has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            ) && (has_annotation(candidate.annotation.as_deref(), "abbrev")
                || usize::from(candidate.consumed_code_len) == candidate.code.chars().count())
        })
        .map(|candidate| candidate.score_q16)
        .collect::<Vec<_>>();
    let ordinary_floor = ordinary_scores.iter().copied().min();
    let ordinary_best = ordinary_scores.iter().copied().max();
    let mut corrected = Vec::new();
    let mut corrected_words = 0;
    for candidate in corrections {
        let correction_can_compete = ordinary_best.is_none_or(|best| {
            candidate
                .score_q16
                .saturating_add(yivacy_model::CORRECTION_EDIT_PENALTY_Q16)
                > best
        });
        if !correction_can_compete
            || ordinary_floor.is_some_and(|floor| candidate.score_q16 <= floor)
        {
            continue;
        }
        if ranked
            .iter()
            .chain(corrected.iter())
            .any(|existing: &Candidate| {
                candidate_path_key(existing) == candidate_path_key(&candidate)
            })
        {
            continue;
        }
        if candidate.text.chars().count() > 1
            && corrected_words == yivacy_model::MAX_CORRECTION_CANDIDATES
        {
            continue;
        }
        corrected_words += usize::from(candidate.text.chars().count() > 1);
        corrected.push(candidate);
    }
    ranked.extend(corrected);
    ranked.sort_by(candidate_order);
    yivacy_model::retain_candidate_budget(&mut ranked, limit);
    ranked
}

pub(super) fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.annotation.cmp(&right.annotation))
}

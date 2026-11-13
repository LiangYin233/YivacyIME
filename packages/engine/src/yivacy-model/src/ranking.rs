//! Shared scoring policies for dictionary recall, decoded paths and final ranking.

use crate::analysis::is_cancelled;
use crate::analysis::CandidateMatchKind;
use crate::beam::{BeamSearchSettings, DecodedCandidate};
use crate::beam_path::PartialPath;
use crate::beam_scoring::{
    score_dictionary_entry_with_context, BeamModelSettings, BeamScoringContext,
    PreparedEntryMetadata,
};
use crate::recall::{candidate_order, retain_candidate_budget};
use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;
use yivacy_dict::{EntryIdentity, MemoryDictionary};
use yivacy_types::{Candidate, CandidateAttribute, LearningToken};

type BucketRanks = HashMap<String, (i32, Vec<CandidateAttribute>)>;
type BucketRanksByCode = HashMap<String, BucketRanks>;
/// One prepared metadata instance per dictionary row.
///
/// Deliberately independent of `PreparedEntryCache`: this cache lives for one
/// candidate refresh and fills before beam decoding starts, while the beam
/// cache also interns text ids. `text_id` stays 0 here, which this path never
/// reads.
type PreparedRows = HashMap<EntryIdentity, PreparedEntryMetadata>;

/// Dictionary context scores for one refresh, keyed by homophone bucket.
#[derive(Default)]
pub struct DictionaryContextRanks {
    /// Indexed by `ends_input`.
    buckets: [BucketRanksByCode; 2],
    prepared: PreparedRows,
}

impl DictionaryContextRanks {
    fn bucket(
        &mut self,
        ends_input: bool,
        code: &str,
        build: impl FnOnce(&mut PreparedRows) -> BucketRanks,
    ) -> &BucketRanks {
        let slot = &mut self.buckets[usize::from(ends_input)];
        if !slot.contains_key(code) {
            let ranks = build(&mut self.prepared);
            slot.insert(code.to_owned(), ranks);
        }
        &slot[code]
    }
}

pub struct CandidateRankingContext<'a> {
    pub dictionary: &'a MemoryDictionary,
    pub analysis: &'a crate::SegmentationAnalysis,
    pub direct_texts: &'a BTreeSet<String>,
    pub user_context: Option<&'a dyn yivacy_types::ContextScoreSnapshot>,
    pub flattened_code_len: usize,
    pub best_complete_score: Option<i32>,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_dictionary_context_rank(
    candidate: &mut Candidate,
    dictionary: &MemoryDictionary,
    cache: &mut DictionaryContextRanks,
    search: BeamSearchSettings,
    octagram: Option<&crate::OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn yivacy_types::ContextScoreSnapshot>,
    input_code_len: usize,
    parameters: &std::sync::Arc<yivacy_rules::EngineParameters>,
    cancellation: Option<&AtomicBool>,
) {
    if user_context.is_none() && (initial_context.is_empty() || octagram.is_none()) {
        return;
    }
    let ends_input = usize::from(candidate.consumed_code_len) >= input_code_len;
    // The same homophone bucket is visited by exact and prefix recall. Score
    // it once instead of rescanning every row for every visible text, and keep
    // the prepared metadata so the other bucket reuses it.
    let ranks = cache.bucket(ends_input, candidate.code.as_str(), |prepared| {
        let scoring = BeamScoringContext {
            octagram,
            initial_context,
            user_context,
        };
        let path = PartialPath::root(initial_context);
        let settings = BeamModelSettings::for_dictionary(
            search,
            dictionary,
            std::sync::Arc::clone(parameters),
        );
        let prepared_context = scoring.prepared_octagram_context(&path, None);
        let mut ranks = BucketRanks::new();
        for entry in dictionary.lookup(&candidate.code, usize::MAX) {
            if is_cancelled(cancellation) {
                break;
            }
            let metadata = prepared
                .entry(entry.identity())
                .or_insert_with(|| PreparedEntryMetadata::new(entry, &settings, octagram));
            let score = score_dictionary_entry_with_context(
                entry,
                ends_input,
                &scoring,
                &path,
                &settings,
                prepared_context.as_ref(),
                metadata,
            );
            ranks
                .entry(entry.text().to_owned())
                .and_modify(|current| {
                    if score.0 > current.0 {
                        *current = score.clone();
                    }
                })
                .or_insert(score);
        }
        ranks
    });
    if let Some((context_adjustment, attributes)) = ranks.get(candidate.text.as_str()) {
        candidate.score_q16 = candidate.score_q16.saturating_add(*context_adjustment);
        for attribute in attributes {
            append_attribute(&mut candidate.attributes, *attribute);
        }
    }
}

pub fn apply_multi_syllable_length_discount(
    candidate: &mut Candidate,
    parameters: &yivacy_rules::EngineParameters,
) {
    candidate.score_q16 = candidate
        .score_q16
        .saturating_sub(multi_syllable_length_penalty(
            candidate.text.chars().count(),
            parameters,
        ));
}

pub(super) fn multi_syllable_length_penalty(
    text_len: usize,
    parameters: &yivacy_rules::EngineParameters,
) -> i32 {
    let extra_characters = text_len
        .saturating_sub(1)
        .min(parameters.ranking.length_bonus_character_limit) as i32;
    extra_characters.saturating_mul(parameters.ranking.multi_syllable_length_discount_q16)
}

pub fn apply_incomplete_code_penalty(
    candidate: &mut Candidate,
    input_code_len: usize,
    parameters: &yivacy_rules::EngineParameters,
) {
    let uncovered = input_code_len.saturating_sub(usize::from(candidate.consumed_code_len)) as i32;
    let penalty = uncovered.saturating_mul(parameters.ranking.incomplete_code_penalty_q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

fn cap_completion_score(
    candidate: &mut Candidate,
    typed_letters: usize,
    complete_score: Option<i32>,
    has_learning_preference: bool,
) {
    if candidate.code.chars().count() > typed_letters && !has_learning_preference {
        if let Some(score) = complete_score {
            candidate.score_q16 = candidate.score_q16.min(score.saturating_sub(1));
        }
    }
}

pub fn candidate_has_learning_preference(
    candidate: &Candidate,
    token_path: Option<&[LearningToken]>,
    context: &CandidateRankingContext<'_>,
) -> bool {
    let Some(model) = context.user_context else {
        return false;
    };
    model.phrase_bonus_q16(&candidate.code, &candidate.text) > 0
        || model.word_preference_q16(&candidate.text) > 0
        || model.is_permanent_phrase(&candidate.code, &candidate.text)
        || token_path.is_some_and(|tokens| {
            tokens.iter().any(|token| {
                model.word_preference_q16(&token.text) > 0
                    || model.phrase_bonus_q16(&token.code, &token.text) > 0
                    || model.is_permanent_phrase(&token.code, &token.text)
            })
        })
}

/// Caps supplemental candidates only when their current score reaches a reference.
pub fn cap_supplemental_score(
    candidate: &mut Candidate,
    path: Option<&[LearningToken]>,
    complete_score: Option<i32>,
    full_pinyin_score: Option<i32>,
    context: &CandidateRankingContext<'_>,
    mut match_kind: impl FnMut(&Candidate, Option<&[LearningToken]>) -> CandidateMatchKind,
) {
    let complete_score = complete_score.filter(|score| candidate.score_q16 >= *score);
    let full_pinyin_score = full_pinyin_score.filter(|score| candidate.score_q16 >= *score);
    if complete_score.is_none() && full_pinyin_score.is_none() {
        return;
    }
    let limit = match match_kind(candidate, path) {
        CandidateMatchKind::PrefixCompletion => full_pinyin_score
            .into_iter()
            .chain(
                complete_score
                    .filter(|_| !candidate_has_learning_preference(candidate, path, context)),
            )
            .min(),
        CandidateMatchKind::Abbreviation => full_pinyin_score,
        _ => None,
    };
    if let Some(score) = limit {
        candidate.score_q16 = candidate.score_q16.min(score.saturating_sub(1));
    }
}

/// Applies prefix penalties and reports whether the candidate extends the input.
pub fn apply_prefix_penalties(
    candidate: &mut Candidate,
    flattened_code_len: usize,
    complete_code_exists: bool,
    parameters: &yivacy_rules::EngineParameters,
) -> bool {
    let extends_input = candidate.code.chars().count() > flattened_code_len;
    candidate.score_q16 = subtract_prefix_penalties(
        candidate.score_q16,
        complete_code_exists && extends_input,
        parameters,
    );
    extends_input
}

pub(super) fn subtract_prefix_penalties(
    score_q16: i32,
    penalize_extension: bool,
    parameters: &yivacy_rules::EngineParameters,
) -> i32 {
    let score_q16 = score_q16.saturating_sub(parameters.ranking.partial_prefix_penalty_q16);
    if penalize_extension {
        score_q16.saturating_sub(parameters.ranking.complete_code_extension_penalty_q16)
    } else {
        score_q16
    }
}

/// Learning paths indexed by the candidate's consumed length and text.
#[derive(Default)]
pub struct DecodedPaths(BTreeMap<u16, BTreeMap<String, Vec<LearningToken>>>);

impl DecodedPaths {
    pub fn insert(&mut self, candidate: &Candidate, path: Vec<LearningToken>) {
        self.0
            .entry(candidate.consumed_code_len)
            .or_default()
            .insert(candidate.text.clone(), path);
    }

    pub fn get(&self, consumed_code_len: u16, text: &str) -> Option<&[LearningToken]> {
        self.0.get(&consumed_code_len)?.get(text).map(Vec::as_slice)
    }
}

pub fn merge_decoded_beam_results(
    decoded_sentences: Vec<DecodedCandidate>,
    context: &CandidateRankingContext<'_>,
    exact_candidates: &mut Vec<Candidate>,
) -> (DecodedPaths, Vec<Candidate>) {
    let mut decoded_paths = DecodedPaths::default();
    let mut supplemental = Vec::with_capacity(decoded_sentences.len());
    for decoded in decoded_sentences {
        if context
            .direct_texts
            .contains(decoded.candidate.text.as_str())
            || decoded.token_path.len() == 1
        {
            let mut decoded_candidate = decoded.candidate;
            if !decoded_candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
            {
                if let [token] = decoded.token_path.as_slice() {
                    decoded_candidate.code = token.code.clone();
                }
            }
            if context.analysis.candidate_match_kind(
                context.dictionary,
                &decoded_candidate,
                Some(&decoded.token_path),
            ) == CandidateMatchKind::PrefixCompletion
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
            if let Some(target) = exact_candidates
                .iter_mut()
                .find(|candidate| same_candidate_path(candidate, &decoded_candidate))
            {
                let decoded_order = candidate_order(&decoded_candidate, target);
                if decoded_order == Ordering::Less {
                    *target = decoded_candidate.clone();
                }
                if decoded_order != Ordering::Greater && !decoded.token_path.is_empty() {
                    decoded_paths.insert(target, decoded.token_path);
                }
            } else {
                if !decoded.token_path.is_empty() {
                    decoded_paths.insert(&decoded_candidate, decoded.token_path);
                }
                exact_candidates.push(decoded_candidate);
            }
        } else {
            let candidate = decoded.candidate;
            if let Some(index) = supplemental
                .iter()
                .position(|existing| same_candidate_path(existing, &candidate))
            {
                if candidate_order(&candidate, &supplemental[index]) == Ordering::Less {
                    if !decoded.token_path.is_empty() {
                        decoded_paths.insert(&candidate, decoded.token_path);
                    }
                    supplemental[index] = candidate;
                }
            } else {
                if !decoded.token_path.is_empty() {
                    decoded_paths.insert(&candidate, decoded.token_path);
                }
                supplemental.push(candidate);
            }
        }
    }
    (decoded_paths, supplemental)
}

fn merge_candidates(candidates: Vec<Candidate>, input_code: &str, limit: usize) -> Vec<Candidate> {
    let mut merged = BTreeMap::<(u16, String), (Candidate, bool, Option<i32>)>::new();
    for candidate in candidates {
        let committable = candidate.code == input_code
            || candidate
                .attributes
                .contains(&CandidateAttribute::Abbreviation);
        let identity = (candidate.consumed_code_len, candidate.text.clone());
        match merged.entry(identity) {
            Entry::Occupied(mut entry) => {
                let (current, can_commit, gram_score) = entry.get_mut();
                *can_commit |= committable;
                if candidate.attributes.contains(&CandidateAttribute::Gram) {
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
                let gram_score = candidate
                    .attributes
                    .contains(&CandidateAttribute::Gram)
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
                append_attribute(&mut candidate.attributes, CandidateAttribute::Gram);
            }
            candidate
        })
        .collect();
    result.sort_by(candidate_order);
    retain_candidate_budget(&mut result, limit);
    result
}

fn same_candidate_path(left: &Candidate, right: &Candidate) -> bool {
    left.consumed_code_len == right.consumed_code_len && left.text == right.text
}

fn append_attribute(attributes: &mut Vec<CandidateAttribute>, attribute: CandidateAttribute) {
    if !attributes.contains(&attribute) {
        attributes.push(attribute);
    }
    attributes.sort_unstable();
}

fn append_correction_candidates(
    mut ranked: Vec<Candidate>,
    corrections: Vec<Candidate>,
    limit: usize,
    parameters: &yivacy_rules::EngineParameters,
) -> Vec<Candidate> {
    let (ordinary_floor, ordinary_best) =
        ranked
            .iter()
            .fold((None, None), |(floor, best), candidate| {
                if candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                    || (!candidate
                        .attributes
                        .contains(&CandidateAttribute::Abbreviation)
                        && usize::from(candidate.consumed_code_len)
                            != candidate.code.chars().count())
                {
                    return (floor, best);
                }
                let score = candidate.score_q16;
                (
                    Some(floor.map_or(score, |floor: i32| floor.min(score))),
                    Some(best.map_or(score, |best: i32| best.max(score))),
                )
            });
    let mut corrected = Vec::new();
    let mut corrected_words = 0;
    for candidate in corrections {
        let correction_can_compete = ordinary_best.is_none_or(|best| {
            candidate
                .score_q16
                .saturating_add(parameters.ranking.correction_edit_penalty_q16)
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
            .any(|existing: &Candidate| same_candidate_path(existing, &candidate))
        {
            continue;
        }
        if candidate.text.chars().count() > 1
            && corrected_words == parameters.decoder.max_correction_candidates
        {
            continue;
        }
        corrected_words += usize::from(candidate.text.chars().count() > 1);
        corrected.push(candidate);
    }
    ranked.extend(corrected);
    ranked.sort_by(candidate_order);
    retain_candidate_budget(&mut ranked, limit);
    ranked
}

/// Merges each recall source with the same score cutoffs and word budgets.
pub fn rank_final_candidates(
    candidates: Vec<Candidate>,
    input_code: &str,
    parameters: &yivacy_rules::EngineParameters,
) -> Vec<Candidate> {
    let (corrections, regular): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|candidate| {
        candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
    });
    let regular = merge_candidates(regular, input_code, parameters.decoder.max_word_candidates);
    let corrections = merge_candidates(
        corrections,
        input_code,
        parameters.decoder.max_correction_candidates,
    );
    append_correction_candidates(
        regular,
        corrections,
        parameters.decoder.max_word_candidates,
        parameters,
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ranking);
}

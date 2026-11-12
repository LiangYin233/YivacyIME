//! Immutable user-context snapshots published to the decoder.

use super::overlay::OutgoingContext;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use yivacy_types::{ContextScoreSnapshot, LearnedWordIndex};

#[derive(Clone, Debug, Default)]
pub(super) struct UserContextSnapshot {
    pub(super) parameters: Arc<yivacy_rules::LearningParameters>,
    pub(super) unigram: BTreeMap<String, f64>,
    pub(super) outgoing: BTreeMap<String, OutgoingContext>,
    pub(super) total_unigrams: f64,
    pub(super) word_preference: BTreeMap<String, i32>,
    pub(super) max_word_preference_q16: i32,
    pub(super) phrase_preference: BTreeMap<String, BTreeMap<String, i32>>,
    pub(super) learned_word_index: LearnedWordIndex,
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn has_ranking_data(&self) -> bool {
        !self.unigram.is_empty()
            || !self.outgoing.is_empty()
            || self.total_unigrams != 0.0
            || !self.word_preference.is_empty()
            || !self.phrase_preference.is_empty()
            || !self.learned_word_index.is_empty()
    }

    fn context_history_window(&self, history: &[String]) -> Option<usize> {
        Some(history.last().is_some_and(|previous_word| {
            !previous_word.is_empty() && self.outgoing.contains_key(previous_word)
        }) as usize)
    }

    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() {
            return 0;
        }
        let Some(outgoing) = self.outgoing.get(previous_word) else {
            return 0;
        };
        let vocabulary = self.unigram.len().max(1) as f64;
        let transition = outgoing.transitions.get(next_word).copied();
        let unigram = self.unigram.get(next_word).copied();
        if transition.is_none() && unigram.is_none() {
            return outgoing.missing_transition_and_unigram_score_q16;
        }
        context_score_q16_from_counts(
            &self.parameters,
            transition.unwrap_or(0.0),
            outgoing.count,
            unigram.unwrap_or(0.0),
            vocabulary,
            self.total_unigrams,
        )
    }

    fn word_preference_q16(&self, word: &str) -> i32 {
        self.word_preference.get(word).copied().unwrap_or_default()
    }

    fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
        self.phrase_preference
            .get(code)
            .and_then(|preferences| preferences.get(text))
            .copied()
            .unwrap_or_default()
    }

    fn prefix_user_score_upper_bound_q16(
        &self,
        history: &[String],
        code_prefix: &str,
        weight_percent: u8,
    ) -> Option<i32> {
        let mut context_upper = 0;
        let outgoing = history
            .last()
            .filter(|word| !word.is_empty())
            .and_then(|word| self.outgoing.get(word).map(|outgoing| (word, outgoing)));
        if let Some((previous, outgoing)) = outgoing {
            if !(self.parameters.context_smoothing > 0.0
                && self.parameters.context_q16_per_log2_point >= 0.0)
            {
                return None;
            }
            // A unigram without an observed transition can only reduce the
            // score relative to a word missing from both maps.
            context_upper = outgoing.missing_transition_and_unigram_score_q16.max(0);
            for next in outgoing.transitions.keys() {
                context_upper = context_upper.max(self.score_q16(previous, next));
            }
        }
        let phrase_upper = self
            .phrase_preference
            .range(code_prefix.to_owned()..)
            .take_while(|(code, _)| code.starts_with(code_prefix))
            .flat_map(|(_, preferences)| preferences.values().copied())
            .max()
            .unwrap_or_default();
        let weighted_context = context_upper.saturating_mul(i32::from(weight_percent)) / 100;
        Some(weighted_context.saturating_add(self.max_word_preference_q16.max(phrase_upper)))
    }

    fn learned_word_index(&self) -> &LearnedWordIndex {
        &self.learned_word_index
    }
}

pub(super) fn context_score_q16_from_counts(
    parameters: &yivacy_rules::LearningParameters,
    transition: f64,
    outgoing: f64,
    unigram: f64,
    vocabulary: f64,
    total_unigrams: f64,
) -> i32 {
    let conditional_probability = (transition + parameters.context_smoothing)
        / (outgoing + parameters.context_smoothing * vocabulary);
    let unigram_probability = (unigram + parameters.context_smoothing)
        / (total_unigrams + parameters.context_smoothing * vocabulary);
    let score = (conditional_probability / unigram_probability).log2()
        * parameters.context_q16_per_log2_point;
    if !score.is_finite() {
        return 0;
    }
    score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

pub(super) type PublishedContextSnapshot = Arc<RwLock<Arc<UserContextSnapshot>>>;

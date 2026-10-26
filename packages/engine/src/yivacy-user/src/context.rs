//! Immutable user-context snapshots published to the decoder.

use super::overlay::OutgoingContext;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use yivacy_types::{ContextScoreSnapshot, LearnedWordIndex};

#[derive(Clone, Debug, Default)]
pub(super) struct UserContextSnapshot {
    pub(super) parameters: Arc<yivacy_rules::LearningParameters>,
    pub(super) unigram: BTreeMap<String, f64>,
    pub(super) bigram: BTreeMap<String, BTreeMap<String, f64>>,
    pub(super) outgoing: BTreeMap<String, OutgoingContext>,
    pub(super) total_unigrams: f64,
    pub(super) word_preference: BTreeMap<String, i32>,
    pub(super) phrase_preference: BTreeMap<String, BTreeMap<String, i32>>,
    pub(super) learned_word_index: LearnedWordIndex,
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn has_ranking_data(&self) -> bool {
        !self.unigram.is_empty()
            || !self.bigram.is_empty()
            || !self.outgoing.is_empty()
            || self.total_unigrams != 0.0
            || !self.word_preference.is_empty()
            || !self.phrase_preference.is_empty()
            || !self.learned_word_index.is_empty()
    }

    fn context_history_window(&self, history: &[String]) -> Option<usize> {
        let Some(previous_word) = history.last() else {
            return Some(0);
        };
        if previous_word.is_empty()
            || self.bigram.is_empty()
            || !self.outgoing.contains_key(previous_word)
        {
            Some(0)
        } else {
            Some(1)
        }
    }

    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() || self.bigram.is_empty() {
            return 0;
        }
        let Some(outgoing) = self.outgoing.get(previous_word) else {
            return 0;
        };
        let vocabulary = self.unigram.len().max(1) as f64;
        let transition = self
            .bigram
            .get(previous_word)
            .and_then(|next_counts| next_counts.get(next_word))
            .copied();
        let unigram = self.unigram.get(next_word).copied();
        match (transition, unigram) {
            (None, None) => outgoing.missing_transition_and_unigram_score_q16,
            (transition, unigram) => context_score_q16_from_counts(
                &self.parameters,
                transition.unwrap_or(0.0),
                outgoing.count,
                unigram.unwrap_or(0.0),
                vocabulary,
                self.total_unigrams,
            ),
        }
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

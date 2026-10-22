//! In-memory word frequencies, learned phrases, and decay rules.

use super::context::{context_score_q16_from_counts, UserContextSnapshot};
use super::data::{
    valid_reading, UserContextBigram, UserContextUnigram, UserDataEntry, UserDictionaryLayer,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, LearnedWord, LearnedWordIndex, LearningEvent,
    LearningToken,
};

pub(super) const DEFAULT_COUNT_LIMIT: i64 = 1_000_000;

pub(super) const MAX_CONTEXT_ENTRIES: usize = 65_536;

pub(super) const LEARNING_HALF_LIFE_EVENTS: i64 = 1_440;

pub(super) const CONTEXT_Q16_PER_LOG2_POINT: f64 = 4_096.0;

const DEFAULT_SELECTION_WEIGHT: f64 = 1.0;

const CHANGED_DEFAULT_SELECTION_WEIGHT: f64 = 2.0;

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserOverlay {
    pub(super) event_sequence: i64,
    pub(super) counts: BTreeMap<(String, String), OverlayEntry>,
    pub(super) permanent_entries: BTreeMap<(String, String), PermanentOverlayEntry>,
    pub(super) context_unigrams: BTreeMap<String, ContextCount>,
    pub(super) context_bigrams: BTreeMap<(String, String), ContextCount>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct OverlayEntry {
    pub(super) frequency: i64,
    pub(super) effective_frequency: f64,
    pub(super) last_sequence: i64,
    pub(super) source: CandidateSource,
    pub(super) reading: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PermanentOverlayEntry {
    pub(super) reading: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ContextCount {
    pub(super) frequency: i64,
    pub(super) effective_frequency: f64,
    pub(super) last_sequence: i64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct OutgoingContext {
    pub(super) count: f64,
    pub(super) missing_transition_and_unigram_score_q16: i32,
}

impl Default for OverlayEntry {
    fn default() -> Self {
        Self {
            frequency: 0,
            effective_frequency: 0.0,
            last_sequence: 0,
            source: CandidateSource::Dictionary,
            reading: Vec::new(),
        }
    }
}

impl UserOverlay {
    pub fn increment(&mut self, event: &LearningEvent) {
        self.event_sequence = self.event_sequence.saturating_add(1);
        let sequence = self.event_sequence;
        let observation_weight = event_observation_weight(event);
        let tokens: Vec<_> = event
            .token_path
            .iter()
            .filter(|token| {
                !token.code.is_empty()
                    && token.code.len() <= 256
                    && !token.text.is_empty()
                    && token.text.chars().count() <= 256
            })
            .take(32)
            .collect();
        let reading = authoritative_reading(&tokens);
        let code = learning_phrase_code(&event.code, &reading);
        let count = self
            .counts
            .entry((code.clone(), event.text.clone()))
            .or_default();
        count.effective_frequency = updated_effective_count(
            count.effective_frequency,
            count.last_sequence,
            sequence,
            observation_weight,
        );
        count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
        count.last_sequence = sequence;
        count.source = event.source;
        if !reading.is_empty() {
            count.reading = reading;
        }
        if event.permanent {
            self.permanent_entries
                .entry((code, event.text.clone()))
                .or_insert_with(|| PermanentOverlayEntry {
                    reading: authoritative_reading(&tokens),
                });
        }
        for token in &tokens {
            increment_context_count(
                &mut self.context_unigrams,
                token.text.clone(),
                sequence,
                observation_weight,
            );
        }
        for pair in tokens.windows(2) {
            increment_context_count(
                &mut self.context_bigrams,
                (pair[0].text.clone(), pair[1].text.clone()),
                sequence,
                observation_weight,
            );
        }
    }

    pub fn frequency(&self, code: &str, text: &str) -> i64 {
        self.counts
            .get(&(code.to_owned(), text.to_owned()))
            .map_or(0, |entry| entry.frequency)
    }

    /// Returns the frequency weighted by later accepted learning events.
    pub fn ranked_frequency(&self, code: &str, text: &str) -> f64 {
        let Some(entry) = self.counts.get(&(code.to_owned(), text.to_owned())) else {
            return 0.0;
        };
        decayed_effective_count(
            entry.effective_frequency,
            entry.last_sequence,
            self.event_sequence,
        )
    }

    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
            && self.permanent_entries.is_empty()
            && self.context_unigrams.is_empty()
            && self.context_bigrams.is_empty()
    }

    pub(super) fn to_entries(&self) -> Vec<UserDataEntry> {
        let mut entries: Vec<_> = self
            .counts
            .iter()
            .map(|((code, text), entry)| UserDataEntry {
                layer: UserDictionaryLayer::Frequency,
                code: code.clone(),
                text: text.clone(),
                reading: entry.reading.clone(),
                effective_frequency: entry.effective_frequency,
                frequency: Some(entry.frequency),
                last_sequence: Some(entry.last_sequence),
                source: Some(entry.source),
            })
            .collect();
        entries.extend(
            self.permanent_entries
                .iter()
                .map(|((code, text), entry)| UserDataEntry {
                    layer: UserDictionaryLayer::Permanent,
                    code: code.clone(),
                    text: text.clone(),
                    reading: entry.reading.clone(),
                    effective_frequency: 0.0,
                    frequency: None,
                    last_sequence: None,
                    source: None,
                }),
        );
        entries
    }

    pub(super) fn to_context_unigrams(&self) -> Vec<UserContextUnigram> {
        self.context_unigrams
            .iter()
            .map(|(word, count)| UserContextUnigram {
                word: word.clone(),
                frequency: count.frequency,
                effective_frequency: count.effective_frequency,
                last_sequence: count.last_sequence,
            })
            .collect()
    }

    pub(super) fn to_context_bigrams(&self) -> Vec<UserContextBigram> {
        self.context_bigrams
            .iter()
            .map(|((previous_word, next_word), count)| UserContextBigram {
                previous_word: previous_word.clone(),
                next_word: next_word.clone(),
                frequency: count.frequency,
                effective_frequency: count.effective_frequency,
                last_sequence: count.last_sequence,
            })
            .collect()
    }

    pub(super) fn context_snapshot(&self) -> UserContextSnapshot {
        let unigram: BTreeMap<_, _> = self
            .context_unigrams
            .iter()
            .map(|(word, count)| {
                (
                    word.clone(),
                    decayed_effective_count(
                        count.effective_frequency,
                        count.last_sequence,
                        self.event_sequence,
                    ),
                )
            })
            .collect();
        let mut bigram = BTreeMap::<String, BTreeMap<String, f64>>::new();
        for ((previous, next), count) in &self.context_bigrams {
            bigram.entry(previous.clone()).or_default().insert(
                next.clone(),
                decayed_effective_count(
                    count.effective_frequency,
                    count.last_sequence,
                    self.event_sequence,
                ),
            );
        }
        let mut outgoing = BTreeMap::<String, OutgoingContext>::new();
        for (previous, next_counts) in &bigram {
            outgoing.entry(previous.clone()).or_default().count +=
                next_counts.values().sum::<f64>();
        }
        let total_unigrams = unigram.values().sum();
        let vocabulary = unigram.len().max(1) as f64;
        for outgoing_context in outgoing.values_mut() {
            outgoing_context.missing_transition_and_unigram_score_q16 =
                context_score_q16_from_counts(
                    0.0,
                    outgoing_context.count,
                    0.0,
                    vocabulary,
                    total_unigrams,
                );
        }
        let word_preference = self
            .context_unigrams
            .iter()
            .map(|(word, count)| {
                (
                    word.clone(),
                    preference_q16(decayed_effective_count(
                        count.effective_frequency,
                        count.last_sequence,
                        self.event_sequence,
                    )),
                )
            })
            .collect();
        let mut phrase_preference = BTreeMap::<String, BTreeMap<String, i32>>::new();
        for ((code, text), entry) in &self.counts {
            phrase_preference.entry(code.clone()).or_default().insert(
                text.clone(),
                preference_q16(decayed_effective_count(
                    entry.effective_frequency,
                    entry.last_sequence,
                    self.event_sequence,
                )),
            );
        }
        for (code, text) in self.permanent_entries.keys() {
            let preference = phrase_preference
                .entry(code.clone())
                .or_default()
                .entry(text.clone())
                .or_default();
            *preference = (*preference).max(4_096);
        }
        let mut learned = BTreeMap::<(String, String), LearnedWord>::new();
        for ((code, text), entry) in &self.counts {
            learned.insert(
                (code.clone(), text.clone()),
                LearnedWord {
                    code: code.clone(),
                    text: text.clone(),
                    reading: entry.reading.clone(),
                    preference_q16: phrase_preference
                        .get(code)
                        .and_then(|preferences| preferences.get(text))
                        .copied()
                        .unwrap_or_default(),
                    permanent: false,
                },
            );
        }
        for ((code, text), entry) in &self.permanent_entries {
            let phrase = learned
                .entry((code.clone(), text.clone()))
                .or_insert_with(|| LearnedWord {
                    code: code.clone(),
                    text: text.clone(),
                    reading: entry.reading.clone(),
                    preference_q16: 4_096,
                    permanent: true,
                });
            if phrase.reading.is_empty() {
                phrase.reading = entry.reading.clone();
            }
            phrase.preference_q16 = phrase_preference
                .get(code)
                .and_then(|preferences| preferences.get(text))
                .copied()
                .unwrap_or(4_096);
            phrase.permanent = true;
        }
        let learned_word_index = LearnedWordIndex::new(learned.into_values().collect());
        UserContextSnapshot {
            unigram,
            bigram,
            outgoing,
            total_unigrams,
            word_preference,
            phrase_preference,
            learned_word_index,
        }
    }

    /// Captures immutable ranking state from this in-memory overlay.
    pub fn context_score_snapshot(&self) -> Arc<dyn ContextScoreSnapshot> {
        Arc::new(self.context_snapshot())
    }

    pub(super) fn clear(&mut self) {
        self.event_sequence = 0;
        self.counts.clear();
        self.permanent_entries.clear();
        self.context_unigrams.clear();
        self.context_bigrams.clear();
    }

    pub(super) fn clear_frequency(&mut self) {
        self.event_sequence = 0;
        self.counts.clear();
        self.context_unigrams.clear();
        self.context_bigrams.clear();
    }

    pub(super) fn remove_entry(&mut self, layer: UserDictionaryLayer, code: &str, text: &str) {
        match layer {
            UserDictionaryLayer::Frequency => {
                self.counts.remove(&(code.to_owned(), text.to_owned()));
            }
            UserDictionaryLayer::Permanent => {
                self.permanent_entries
                    .remove(&(code.to_owned(), text.to_owned()));
            }
        }
    }
}

fn increment_context_count<K: Ord>(
    counts: &mut BTreeMap<K, ContextCount>,
    key: K,
    sequence: i64,
    observation_weight: f64,
) {
    if !counts.contains_key(&key) && counts.len() >= MAX_CONTEXT_ENTRIES {
        return;
    }
    let count = counts.entry(key).or_default();
    count.effective_frequency = updated_effective_count(
        count.effective_frequency,
        count.last_sequence,
        sequence,
        observation_weight,
    );
    count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
    count.last_sequence = sequence;
}

pub(super) fn decayed_effective_count(
    effective: f64,
    last_sequence: i64,
    current_sequence: i64,
) -> f64 {
    if current_sequence <= last_sequence {
        return effective.max(0.0);
    }
    let elapsed = current_sequence.saturating_sub(last_sequence) as f64;
    effective.max(0.0) * 2.0_f64.powf(-elapsed / LEARNING_HALF_LIFE_EVENTS as f64)
}

pub(super) fn updated_effective_count(
    effective: f64,
    last_sequence: i64,
    current_sequence: i64,
    observation_weight: f64,
) -> f64 {
    (decayed_effective_count(effective, last_sequence, current_sequence) + observation_weight)
        .min(DEFAULT_COUNT_LIMIT as f64)
}

pub(super) fn event_observation_weight(event: &LearningEvent) -> f64 {
    if event.selection_signals.is_empty() {
        return DEFAULT_SELECTION_WEIGHT;
    }
    if event
        .selection_signals
        .iter()
        .any(|signal| signal.changed_default)
    {
        CHANGED_DEFAULT_SELECTION_WEIGHT
    } else {
        DEFAULT_SELECTION_WEIGHT
    }
}

pub(super) fn preference_q16(weighted_frequency: f64) -> i32 {
    ((1.0 + weighted_frequency.max(0.0)).log2() * CONTEXT_Q16_PER_LOG2_POINT)
        .round()
        .clamp(0.0, i32::MAX as f64) as i32
}

pub(super) fn authoritative_reading(tokens: &[&LearningToken]) -> Vec<String> {
    if tokens.is_empty() || tokens.iter().any(|token| token.reading.is_empty()) {
        return Vec::new();
    }
    let reading: Vec<_> = tokens
        .iter()
        .flat_map(|token| token.reading.iter().cloned())
        .collect();
    if valid_reading(&reading) {
        reading
    } else {
        Vec::new()
    }
}

pub(super) fn learning_phrase_code(raw_code: &str, reading: &[String]) -> String {
    let canonical_code = reading.concat();
    if !canonical_code.is_empty() && canonical_code.len() <= 256 {
        canonical_code
    } else {
        raw_code.to_owned()
    }
}

//! In-memory word frequencies, learned phrases, and decay rules.

use super::context::{context_score_q16_from_counts, UserContextSnapshot};
use super::data::{
    valid_entry, valid_entry_code, valid_reading, UserContextBigram, UserContextUnigram,
    UserDataEntry, UserDictionaryLayer,
};
use super::policy::{ContextKey, ContextSlot, Counters, EntryKey, EventPlan, LearningTarget};
use std::collections::BTreeMap;
use std::sync::Arc;
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, LearnedWord, LearnedWordIndex, LearningEvent,
    LearningToken, YivacyError,
};

#[cfg(test)]
pub(super) const MAX_CONTEXT_ENTRIES: usize = 65_536;

#[cfg(test)]
pub(super) const LEARNING_HALF_LIFE_EVENTS: i64 = 1_440;

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserOverlay {
    pub(super) parameters: Arc<yivacy_rules::LearningParameters>,
    pub(super) event_sequence: i64,
    pub(super) counts: BTreeMap<EntryKey, OverlayEntry>,
    pub(super) permanent_entries: BTreeMap<EntryKey, PermanentOverlayEntry>,
    pub(super) context_unigrams: BTreeMap<String, Counters>,
    pub(super) context_bigrams: BTreeMap<(String, String), Counters>,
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
    pub fn with_parameters(parameters: yivacy_rules::LearningParameters) -> Self {
        Self {
            parameters: Arc::new(parameters),
            ..Self::default()
        }
    }

    pub fn increment(&mut self, event: &LearningEvent) {
        if !valid_entry(&event.code, &event.text) {
            return;
        }
        self.event_sequence = self.event_sequence.saturating_add(1);
        let sequence = self.event_sequence;
        let parameters = Arc::clone(&self.parameters);
        super::policy::apply_event(&mut OverlayTarget(self), &parameters, event, sequence)
            .expect("in-memory learning cannot fail");
    }

    pub fn frequency(&self, code: &str, text: &str) -> i64 {
        self.counts
            .get(&(code.to_owned(), text.to_owned()))
            .map_or(0, |entry| entry.frequency)
    }

    /// Returns the frequency weighted by later accepted learning events.
    #[cfg(test)]
    pub(crate) fn ranked_frequency(&self, code: &str, text: &str) -> f64 {
        let Some(entry) = self.counts.get(&(code.to_owned(), text.to_owned())) else {
            return 0.0;
        };
        decayed_effective_count_with_parameters(
            &self.parameters,
            entry.effective_frequency,
            entry.last_sequence,
            self.event_sequence,
        )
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
                    decayed_effective_count_with_parameters(
                        &self.parameters,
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
                decayed_effective_count_with_parameters(
                    &self.parameters,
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
                    &self.parameters,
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
                    preference_q16_with_parameters(
                        &self.parameters,
                        decayed_effective_count_with_parameters(
                            &self.parameters,
                            count.effective_frequency,
                            count.last_sequence,
                            self.event_sequence,
                        ),
                    ),
                )
            })
            .collect();
        let mut phrase_preference = BTreeMap::<String, BTreeMap<String, i32>>::new();
        for ((code, text), entry) in &self.counts {
            phrase_preference.entry(code.clone()).or_default().insert(
                text.clone(),
                preference_q16_with_parameters(
                    &self.parameters,
                    decayed_effective_count_with_parameters(
                        &self.parameters,
                        entry.effective_frequency,
                        entry.last_sequence,
                        self.event_sequence,
                    ),
                ),
            );
        }
        for (code, text) in self.permanent_entries.keys() {
            let preference = phrase_preference
                .entry(code.clone())
                .or_default()
                .entry(text.clone())
                .or_default();
            *preference = (*preference).max(self.parameters.permanent_preference_q16);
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
                    preference_q16: self.parameters.permanent_preference_q16,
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
            parameters: Arc::clone(&self.parameters),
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

/// Applies the shared learning policy to the in-memory overlay.
struct OverlayTarget<'a>(&'a mut UserOverlay);

impl LearningTarget for OverlayTarget<'_> {
    fn entry(&self, key: &EntryKey) -> Result<Counters, YivacyError> {
        Ok(self
            .0
            .counts
            .get(key)
            .map_or_else(Counters::default, |entry| Counters {
                frequency: entry.frequency,
                effective_frequency: entry.effective_frequency,
                last_sequence: entry.last_sequence,
            }))
    }

    fn store_entry(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let entry = self.0.counts.entry(key.clone()).or_default();
        entry.frequency = counters.frequency;
        entry.effective_frequency = counters.effective_frequency;
        entry.last_sequence = counters.last_sequence;
        entry.source = plan.source;
        if !plan.reading.is_empty() {
            entry.reading.clone_from(&plan.reading);
        }
        Ok(())
    }

    fn store_permanent(&mut self, key: &EntryKey, plan: &EventPlan<'_>) -> Result<(), YivacyError> {
        self.0
            .permanent_entries
            .entry(key.clone())
            .or_insert_with(|| PermanentOverlayEntry {
                reading: plan.reading.clone(),
            });
        Ok(())
    }

    fn context_slot(&self, key: ContextKey<'_>) -> Result<ContextSlot, YivacyError> {
        let overlay = &*self.0;
        let limit = overlay.parameters.max_context_entries;
        Ok(match key {
            ContextKey::Unigram(word) => match overlay.context_unigrams.get(word) {
                Some(count) => ContextSlot::Writable(*count),
                None if overlay.context_unigrams.len() >= limit => ContextSlot::Full,
                None => ContextSlot::Writable(Counters::default()),
            },
            ContextKey::Bigram(previous, next) => {
                match overlay
                    .context_bigrams
                    .get(&(previous.to_owned(), next.to_owned()))
                {
                    Some(count) => ContextSlot::Writable(*count),
                    None if overlay.context_bigrams.len() >= limit => ContextSlot::Full,
                    None => ContextSlot::Writable(Counters::default()),
                }
            }
        })
    }

    fn store_context(
        &mut self,
        key: ContextKey<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let count = match key {
            ContextKey::Unigram(word) => {
                self.0.context_unigrams.entry(word.to_owned()).or_default()
            }
            ContextKey::Bigram(previous, next) => self
                .0
                .context_bigrams
                .entry((previous.to_owned(), next.to_owned()))
                .or_default(),
        };
        *count = counters;
        Ok(())
    }
}

pub(super) fn decayed_effective_count_with_parameters(
    parameters: &yivacy_rules::LearningParameters,
    effective: f64,
    last_sequence: i64,
    current_sequence: i64,
) -> f64 {
    if current_sequence <= last_sequence {
        return effective.max(0.0);
    }
    let elapsed = current_sequence.saturating_sub(last_sequence) as f64;
    effective.max(0.0) * 2.0_f64.powf(-elapsed / parameters.half_life_events)
}

pub(super) fn updated_effective_count(
    parameters: &yivacy_rules::LearningParameters,
    effective: f64,
    last_sequence: i64,
    current_sequence: i64,
    observation_weight: f64,
) -> f64 {
    (decayed_effective_count_with_parameters(
        parameters,
        effective,
        last_sequence,
        current_sequence,
    ) + observation_weight)
        .min(parameters.count_limit as f64)
}

pub(super) fn event_observation_weight(
    parameters: &yivacy_rules::LearningParameters,
    event: &LearningEvent,
) -> f64 {
    if event.selection_signals.is_empty() {
        return parameters.default_selection_weight;
    }
    if event
        .selection_signals
        .iter()
        .any(|signal| signal.changed_default)
    {
        parameters.changed_default_selection_weight
    } else {
        parameters.default_selection_weight
    }
}

pub(super) fn preference_q16_with_parameters(
    parameters: &yivacy_rules::LearningParameters,
    weighted_frequency: f64,
) -> i32 {
    ((1.0 + weighted_frequency.max(0.0)).log2() * parameters.context_q16_per_log2_point)
        .round()
        .clamp(0.0, i32::MAX as f64) as i32
}

pub(super) fn learning_tokens(event: &LearningEvent) -> Vec<&LearningToken> {
    event
        .token_path
        .iter()
        .filter(|token| valid_entry(&token.code, &token.text))
        .collect()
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
    if valid_entry_code(&canonical_code) {
        canonical_code
    } else {
        raw_code.to_owned()
    }
}

#[cfg(test)]
pub(super) fn decayed_effective_count(effective: f64, last: i64, current: i64) -> f64 {
    decayed_effective_count_with_parameters(
        &yivacy_rules::LearningParameters::default(),
        effective,
        last,
        current,
    )
}
#[cfg(test)]
pub(super) fn preference_q16(frequency: f64) -> i32 {
    preference_q16_with_parameters(&yivacy_rules::LearningParameters::default(), frequency)
}

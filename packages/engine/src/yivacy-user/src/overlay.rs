//! In-memory word frequencies, learned phrases, and published ranking snapshots.

use super::data::{
    valid_entry, UserContextBigram, UserContextUnigram, UserDataEntry, UserDictionaryLayer,
};
use super::policy::{
    context_score_q16_from_counts, preference_q16_with_parameters, ContextKey, ContextSlot,
    Counters, EntryKey, EventPlan, LearningTarget,
};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, LearnedWord, LearnedWordIndex, LearningEvent,
    YivacyError,
};

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserOverlay {
    pub(super) parameters: Arc<yivacy_rules::LearningParameters>,
    pub(super) counts: BTreeMap<EntryKey, OverlayEntry>,
    pub(super) permanent_entries: BTreeMap<EntryKey, PermanentOverlayEntry>,
    pub(super) context_unigrams: BTreeMap<String, Counters>,
    pub(super) context_bigrams: BTreeMap<(String, String), Counters>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct OverlayEntry {
    pub(super) counters: Counters,
    pub(super) source: CandidateSource,
    pub(super) reading: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PermanentOverlayEntry {
    pub(super) counters: Counters,
    pub(super) reading: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct OutgoingContext {
    pub(super) transitions: BTreeMap<String, f64>,
    pub(super) count: f64,
    pub(super) missing_transition_and_unigram_score_q16: i32,
}

impl Default for OverlayEntry {
    fn default() -> Self {
        Self {
            counters: Counters::default(),
            source: CandidateSource::Dictionary,
            reading: Vec::new(),
        }
    }
}

impl UserOverlay {
    pub fn increment(&mut self, event: &LearningEvent) {
        if !valid_entry(&event.code, &event.text) {
            return;
        }
        let parameters = Arc::clone(&self.parameters);
        super::policy::apply_event(&mut OverlayTarget(self), &parameters, event)
            .expect("in-memory learning cannot fail");
    }

    fn entry_counters(&self, code: &str, text: &str) -> impl Iterator<Item = Counters> {
        let key = (code.to_owned(), text.to_owned());
        [
            self.permanent_entries.get(&key).map(|entry| entry.counters),
            self.counts.get(&key).map(|entry| entry.counters),
        ]
        .into_iter()
        .flatten()
    }

    pub fn frequency(&self, code: &str, text: &str) -> i64 {
        self.entry_counters(code, text)
            .map(|counters| counters.frequency)
            .max()
            .unwrap_or(0)
    }

    /// Returns the weighted observation count including selection signals.
    #[cfg(test)]
    pub(crate) fn ranked_frequency(&self, code: &str, text: &str) -> f64 {
        self.entry_counters(code, text)
            .map(|counters| counters.effective_frequency)
            .fold(0.0, f64::max)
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
                effective_frequency: entry.counters.effective_frequency,
                frequency: entry.counters.frequency,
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
                    effective_frequency: entry.counters.effective_frequency,
                    frequency: entry.counters.frequency,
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
            })
            .collect()
    }

    pub(super) fn context_snapshot(&self) -> UserContextSnapshot {
        // Fold each source map's derived tables into one pass so every count
        // and preference is computed once instead of once per table.
        let mut unigram = BTreeMap::<String, f64>::new();
        let mut word_preference = BTreeMap::<String, i32>::new();
        let mut max_word_preference_q16 = 0;
        for (word, count) in &self.context_unigrams {
            let effective = count.effective_frequency.max(0.0);
            unigram.insert(word.clone(), effective);
            let preference = preference_q16_with_parameters(&self.parameters, effective);
            max_word_preference_q16 = max_word_preference_q16.max(preference);
            word_preference.insert(word.clone(), preference);
        }
        let total_unigrams = unigram.values().sum();
        let vocabulary = unigram.len().max(1) as f64;

        let mut outgoing = BTreeMap::<String, OutgoingContext>::new();
        for ((previous, next), count) in &self.context_bigrams {
            let effective = count.effective_frequency.max(0.0);
            let context = outgoing.entry(previous.clone()).or_default();
            context.transitions.insert(next.clone(), effective);
            context.count += effective;
        }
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

        let mut phrase_preference = BTreeMap::<String, BTreeMap<String, i32>>::new();
        let mut learned = BTreeMap::<(String, String), LearnedWord>::new();
        for ((code, text), entry) in &self.counts {
            let preference = preference_q16_with_parameters(
                &self.parameters,
                entry.counters.effective_frequency,
            );
            record_learned_phrase(
                &mut phrase_preference,
                &mut learned,
                code,
                text,
                &entry.reading,
                preference,
                false,
            );
        }
        for ((code, text), entry) in &self.permanent_entries {
            let perm_preference = preference_q16_with_parameters(
                &self.parameters,
                entry.counters.effective_frequency,
            )
            .max(self.parameters.permanent_preference_q16);
            record_learned_phrase(
                &mut phrase_preference,
                &mut learned,
                code,
                text,
                &entry.reading,
                perm_preference,
                true,
            );
        }
        let learned_word_index = Arc::new(LearnedWordIndex::new(learned.into_values().collect()));
        UserContextSnapshot {
            parameters: Arc::clone(&self.parameters),
            unigram: Arc::new(unigram),
            outgoing: Arc::new(outgoing),
            total_unigrams,
            word_preference: Arc::new(word_preference),
            max_word_preference_q16,
            phrase_preference: Arc::new(phrase_preference),
            learned_word_index,
        }
    }

    /// Captures immutable ranking state from this in-memory overlay.
    pub fn context_score_snapshot(&self) -> Arc<dyn ContextScoreSnapshot> {
        Arc::new(self.context_snapshot())
    }

    pub(super) fn clear(&mut self) {
        self.clear_frequency();
        self.permanent_entries.clear();
    }

    pub(super) fn clear_frequency(&mut self) {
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

fn record_learned_phrase(
    phrase_preference: &mut BTreeMap<String, BTreeMap<String, i32>>,
    learned: &mut BTreeMap<(String, String), LearnedWord>,
    code: &str,
    text: &str,
    reading: &[String],
    preference_q16: i32,
    permanent: bool,
) {
    let preference = phrase_preference
        .entry(code.to_owned())
        .or_default()
        .entry(text.to_owned())
        .or_default();
    *preference = (*preference).max(preference_q16);
    let phrase = learned
        .entry((code.to_owned(), text.to_owned()))
        .or_insert_with(|| LearnedWord {
            code: code.to_owned(),
            text: text.to_owned(),
            reading: reading.to_vec(),
            preference_q16: *preference,
            permanent,
        });
    if phrase.reading.is_empty() && !reading.is_empty() {
        phrase.reading = reading.to_vec();
    }
    phrase.preference_q16 = *preference;
    phrase.permanent |= permanent;
}

/// Applies the shared learning policy to the in-memory overlay.
struct OverlayTarget<'a>(&'a mut UserOverlay);

impl LearningTarget for OverlayTarget<'_> {
    fn entry(&self, key: &EntryKey) -> Result<Counters, YivacyError> {
        Ok(self
            .0
            .counts
            .get(key)
            .map_or_else(Counters::default, |entry| entry.counters))
    }

    fn store_entry(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let entry = self.0.counts.entry(key.clone()).or_default();
        entry.counters = counters;
        entry.source = plan.source;
        if !plan.reading.is_empty() {
            entry.reading.clone_from(&plan.reading);
        }
        Ok(())
    }

    fn remove_entry(&mut self, key: &EntryKey) -> Result<(), YivacyError> {
        self.0.counts.remove(key);
        Ok(())
    }

    fn permanent_entry(&self, key: &EntryKey) -> Result<Option<Counters>, YivacyError> {
        Ok(self
            .0
            .permanent_entries
            .get(key)
            .map(|entry| entry.counters))
    }

    fn store_permanent(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let entry = self.0.permanent_entries.entry(key.clone()).or_default();
        entry.counters = counters;
        if !plan.reading.is_empty() {
            entry.reading.clone_from(&plan.reading);
        }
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

/// Immutable user-context snapshot published to the decoder.
#[derive(Clone, Debug, Default)]
pub(super) struct UserContextSnapshot {
    pub(super) parameters: Arc<yivacy_rules::LearningParameters>,
    pub(super) unigram: Arc<BTreeMap<String, f64>>,
    pub(super) outgoing: Arc<BTreeMap<String, OutgoingContext>>,
    pub(super) total_unigrams: f64,
    pub(super) word_preference: Arc<BTreeMap<String, i32>>,
    pub(super) max_word_preference_q16: i32,
    pub(super) phrase_preference: Arc<BTreeMap<String, BTreeMap<String, i32>>>,
    pub(super) learned_word_index: Arc<LearnedWordIndex>,
}

impl UserContextSnapshot {
    /// Incrementally updates only the derived maps touched by `events`, sharing untouched
    /// sub-structures via `Arc`.
    pub(super) fn apply_events(&self, overlay: &UserOverlay, events: &[LearningEvent]) -> Self {
        let mut touched_phrases = std::collections::BTreeSet::<EntryKey>::new();
        let mut touched_unigrams = std::collections::BTreeSet::<String>::new();
        let mut touched_bigrams = std::collections::BTreeSet::<(String, String)>::new();

        for event in events {
            if !valid_entry(&event.code, &event.text) {
                continue;
            }
            let plan = EventPlan::new(&overlay.parameters, event);
            touched_phrases.insert((plan.code.clone(), plan.text.to_owned()));
            for context in plan.context_keys() {
                match context {
                    ContextKey::Unigram(word) => {
                        touched_unigrams.insert(word.to_owned());
                    }
                    ContextKey::Bigram(prev, next) => {
                        touched_bigrams.insert((prev.to_owned(), next.to_owned()));
                    }
                }
            }
        }

        if touched_phrases.is_empty() && touched_unigrams.is_empty() && touched_bigrams.is_empty() {
            return self.clone();
        }

        let mut next = self.clone();
        let mut unigram_stats_changed = false;
        if !touched_unigrams.is_empty() {
            let mut updated_any_unigram = false;
            for word in &touched_unigrams {
                let Some(count) = overlay.context_unigrams.get(word) else {
                    continue;
                };
                let effective = count.effective_frequency.max(0.0);
                let unigram_map = Arc::make_mut(&mut next.unigram);
                let word_pref_map = Arc::make_mut(&mut next.word_preference);
                unigram_map.insert(word.clone(), effective);
                let preference = preference_q16_with_parameters(&next.parameters, effective);
                next.max_word_preference_q16 = next.max_word_preference_q16.max(preference);
                word_pref_map.insert(word.clone(), preference);
                updated_any_unigram = true;
            }
            if updated_any_unigram {
                next.total_unigrams = next.unigram.values().sum();
                unigram_stats_changed = true;
            }
        }

        if !touched_bigrams.is_empty() || unigram_stats_changed {
            let mut updated_bigram = false;
            for (prev, next_word) in &touched_bigrams {
                let Some(count) = overlay
                    .context_bigrams
                    .get(&(prev.clone(), next_word.clone()))
                else {
                    continue;
                };
                let outgoing_map = Arc::make_mut(&mut next.outgoing);
                let context = outgoing_map.entry(prev.clone()).or_default();
                let effective = count.effective_frequency.max(0.0);
                context.transitions.insert(next_word.clone(), effective);
                context.count = context.transitions.values().sum();
                updated_bigram = true;
            }
            if (updated_bigram || unigram_stats_changed) && !next.outgoing.is_empty() {
                let vocabulary = next.unigram.len().max(1) as f64;
                let total_unigrams = next.total_unigrams;
                let parameters = Arc::clone(&next.parameters);
                let outgoing_map = Arc::make_mut(&mut next.outgoing);
                for outgoing_context in outgoing_map.values_mut() {
                    outgoing_context.missing_transition_and_unigram_score_q16 =
                        context_score_q16_from_counts(
                            &parameters,
                            0.0,
                            outgoing_context.count,
                            0.0,
                            vocabulary,
                            total_unigrams,
                        );
                }
            }
        }

        if !touched_phrases.is_empty() {
            let phrase_map = Arc::make_mut(&mut next.phrase_preference);
            let learned_index = Arc::make_mut(&mut next.learned_word_index);
            for key in touched_phrases {
                let freq = overlay.counts.get(&key);
                let perm = overlay.permanent_entries.get(&key);
                let (preference, reading, permanent) = match (freq, perm) {
                    (None, None) => continue,
                    (Some(entry), None) => (
                        preference_q16_with_parameters(
                            &next.parameters,
                            entry.counters.effective_frequency,
                        ),
                        entry.reading.clone(),
                        false,
                    ),
                    (None, Some(entry)) => (
                        preference_q16_with_parameters(
                            &next.parameters,
                            entry.counters.effective_frequency,
                        )
                        .max(next.parameters.permanent_preference_q16),
                        entry.reading.clone(),
                        true,
                    ),
                    (Some(freq_entry), Some(perm_entry)) => {
                        let fp = preference_q16_with_parameters(
                            &next.parameters,
                            freq_entry.counters.effective_frequency,
                        );
                        let pp = preference_q16_with_parameters(
                            &next.parameters,
                            perm_entry.counters.effective_frequency,
                        )
                        .max(next.parameters.permanent_preference_q16);
                        let reading = if !freq_entry.reading.is_empty() {
                            freq_entry.reading.clone()
                        } else {
                            perm_entry.reading.clone()
                        };
                        (fp.max(pp), reading, true)
                    }
                };
                let entry_pref = phrase_map
                    .entry(key.0.clone())
                    .or_default()
                    .entry(key.1.clone())
                    .or_default();
                *entry_pref = (*entry_pref).max(preference);
                learned_index.upsert(LearnedWord {
                    code: key.0,
                    text: key.1,
                    reading,
                    preference_q16: *entry_pref,
                    permanent,
                });
            }
        }

        next
    }
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn has_ranking_data(&self) -> bool {
        !self.unigram.is_empty() || !self.outgoing.is_empty() || !self.phrase_preference.is_empty()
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

pub(super) type PublishedContextSnapshot = Arc<RwLock<Arc<UserContextSnapshot>>>;

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(overlay);
}

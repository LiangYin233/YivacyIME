//! In-memory word frequencies, learned phrases, and published ranking snapshots.

use super::data::{
    valid_entry, UserContextBigram, UserContextUnigram, UserDataEntry, UserDictionaryLayer,
};
use super::learned_index::LearnedWordIndex;
use super::policy::{
    context_score_q16_from_counts, preference_q16, ContextKey, ContextSlot, Counters, EntryKey,
    EventPlan, LearningTarget, StoreLimits,
};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use yivacy_rules::learning_defaults;
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, LearnedWord, LearnedWordLayer, LearningEvent,
    YivacyError,
};

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserOverlay {
    pub(super) limits: StoreLimits,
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
        let limits = self.limits;
        super::policy::apply_event(&mut OverlayTarget(self), &limits, event)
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
            let preference = preference_q16(effective);
            max_word_preference_q16 = max_word_preference_q16.max(preference);
            word_preference.insert(word.clone(), preference);
        }
        let total_unigrams = unigram.values().sum();
        let vocabulary_len = unigram.len();

        let mut outgoing = BTreeMap::<String, OutgoingContext>::new();
        for ((previous, next), count) in &self.context_bigrams {
            let effective = count.effective_frequency.max(0.0);
            let context = outgoing.entry(previous.clone()).or_default();
            context.transitions.insert(next.clone(), effective);
            context.count += effective;
        }

        let mut phrase_preference = BTreeMap::<String, BTreeMap<String, i32>>::new();
        let mut learned = BTreeMap::<(String, String), LearnedWord>::new();
        for ((code, text), entry) in &self.counts {
            let preference = preference_q16(entry.counters.effective_frequency);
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
            let perm_preference = preference_q16(entry.counters.effective_frequency)
                .max(learning_defaults::PERMANENT_PREFERENCE_Q16);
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
        let learned_word_index = LearnedWordIndex::new(learned.into_values().collect());
        UserContextSnapshot {
            base: Arc::new(UserContextBase {
                unigram,
                outgoing,
                total_unigrams,
                word_preference,
                phrase_preference,
                learned_word_index,
            }),
            delta: Arc::new(UserContextDelta::default()),
            total_unigrams,
            vocabulary_len,
            max_word_preference_q16,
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

    fn context_slot(&mut self, key: ContextKey<'_>) -> Result<ContextSlot, YivacyError> {
        let overlay = &*self.0;
        let limit = overlay.limits.max_context_entries;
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

pub(super) const DELTA_COMPACTION_THRESHOLD: usize = 256;

#[derive(Clone, Debug, Default)]
pub(super) struct UserContextBase {
    pub(super) unigram: BTreeMap<String, f64>,
    pub(super) outgoing: BTreeMap<String, OutgoingContext>,
    pub(super) total_unigrams: f64,
    pub(super) word_preference: BTreeMap<String, i32>,
    pub(super) phrase_preference: BTreeMap<String, BTreeMap<String, i32>>,
    pub(super) learned_word_index: LearnedWordIndex,
}

#[derive(Clone, Debug, Default)]
pub(super) struct UserContextDelta {
    pub(super) unigram: BTreeMap<String, f64>,
    pub(super) outgoing: BTreeMap<String, OutgoingContext>,
    pub(super) word_preference: BTreeMap<String, i32>,
    pub(super) phrase_preference: BTreeMap<String, BTreeMap<String, i32>>,
    pub(super) learned_word_index: LearnedWordIndex,
}

/// Immutable user-context snapshot published to the decoder.
#[derive(Clone, Debug, Default)]
pub(super) struct UserContextSnapshot {
    pub(super) base: Arc<UserContextBase>,
    pub(super) delta: Arc<UserContextDelta>,
    pub(super) total_unigrams: f64,
    pub(super) vocabulary_len: usize,
    pub(super) max_word_preference_q16: i32,
}

pub(super) struct PreparedDeltaBatch {
    touched_phrases: std::collections::BTreeSet<EntryKey>,
    touched_unigrams: std::collections::BTreeSet<String>,
    touched_bigrams: std::collections::BTreeSet<(String, String)>,
}

impl PreparedDeltaBatch {
    pub(super) fn from_events(events: &[LearningEvent]) -> Self {
        let mut touched_phrases = std::collections::BTreeSet::<EntryKey>::new();
        let mut touched_unigrams = std::collections::BTreeSet::<String>::new();
        let mut touched_bigrams = std::collections::BTreeSet::<(String, String)>::new();

        for event in events {
            if !valid_entry(&event.code, &event.text) {
                continue;
            }
            let plan = EventPlan::new(event);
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

        Self {
            touched_phrases,
            touched_unigrams,
            touched_bigrams,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.touched_phrases.is_empty()
            && self.touched_unigrams.is_empty()
            && self.touched_bigrams.is_empty()
    }
}

impl UserContextSnapshot {
    pub(super) fn delta_entries_len(&self) -> usize {
        self.delta.unigram.len() + self.delta.outgoing.len() + self.delta.phrase_preference.len()
    }

    fn unigram_count(&self, word: &str) -> Option<f64> {
        self.delta
            .unigram
            .get(word)
            .or_else(|| self.base.unigram.get(word))
            .copied()
    }

    fn outgoing_count(&self, previous_word: &str) -> Option<f64> {
        self.delta
            .outgoing
            .get(previous_word)
            .or_else(|| self.base.outgoing.get(previous_word))
            .map(|outgoing| outgoing.count)
    }

    fn outgoing_transition(&self, previous_word: &str, next_word: &str) -> Option<f64> {
        self.delta
            .outgoing
            .get(previous_word)
            .and_then(|outgoing| outgoing.transitions.get(next_word))
            .or_else(|| {
                self.base
                    .outgoing
                    .get(previous_word)
                    .and_then(|outgoing| outgoing.transitions.get(next_word))
            })
            .copied()
    }

    /// Incrementally updates only the small `delta` overlay touched by `events`, keeping `base`
    /// shared via `Arc` until [`DELTA_COMPACTION_THRESHOLD`] triggers a full rebuild.
    #[cfg(test)]
    pub(super) fn apply_events(&self, overlay: &UserOverlay, events: &[LearningEvent]) -> Self {
        let batch = PreparedDeltaBatch::from_events(events);
        self.apply_prepared(overlay, &batch)
    }

    /// Builds a copy-on-write successor snapshot when another reader holds an `Arc` to `self`.
    pub(super) fn apply_prepared(&self, overlay: &UserOverlay, batch: &PreparedDeltaBatch) -> Self {
        if batch.is_empty() {
            return self.clone();
        }
        let mut next = self.clone();
        next.apply_prepared_in_place(overlay, batch);
        if next.delta_entries_len() >= DELTA_COMPACTION_THRESHOLD {
            return overlay.context_snapshot();
        }
        next
    }

    /// Mutates `delta` in place when uniquely owned (or via CoW if shared) without cloning `base`.
    pub(super) fn apply_prepared_in_place(
        &mut self,
        overlay: &UserOverlay,
        batch: &PreparedDeltaBatch,
    ) {
        if batch.is_empty() {
            return;
        }
        let base = &self.base;
        let delta = Arc::make_mut(&mut self.delta);

        if !batch.touched_unigrams.is_empty() {
            let mut updated_any_unigram = false;
            for word in &batch.touched_unigrams {
                let Some(count) = overlay.context_unigrams.get(word) else {
                    continue;
                };
                let effective = count.effective_frequency.max(0.0);
                delta.unigram.insert(word.clone(), effective);
                let preference = preference_q16(effective);
                self.max_word_preference_q16 = self.max_word_preference_q16.max(preference);
                delta.word_preference.insert(word.clone(), preference);
                updated_any_unigram = true;
            }
            if updated_any_unigram {
                let delta_total: f64 = delta
                    .unigram
                    .iter()
                    .map(|(word, &value)| value - base.unigram.get(word).copied().unwrap_or(0.0))
                    .sum();
                let added_vocab = delta
                    .unigram
                    .keys()
                    .filter(|word| !base.unigram.contains_key(*word))
                    .count();
                self.total_unigrams = base.total_unigrams + delta_total;
                self.vocabulary_len = base.unigram.len() + added_vocab;
            }
        }

        for (prev, next_word) in &batch.touched_bigrams {
            let Some(count) = overlay
                .context_bigrams
                .get(&(prev.clone(), next_word.clone()))
            else {
                continue;
            };
            let effective = count.effective_frequency.max(0.0);
            let prev_total = delta
                .outgoing
                .get(prev)
                .or_else(|| base.outgoing.get(prev))
                .map_or(0.0, |outgoing| outgoing.count);
            let prev_transition = delta
                .outgoing
                .get(prev)
                .and_then(|outgoing| outgoing.transitions.get(next_word))
                .or_else(|| {
                    base.outgoing
                        .get(prev)
                        .and_then(|outgoing| outgoing.transitions.get(next_word))
                })
                .copied()
                .unwrap_or(0.0);
            let context = delta
                .outgoing
                .entry(prev.clone())
                .or_insert_with(|| OutgoingContext {
                    transitions: BTreeMap::new(),
                    count: prev_total,
                });
            context.transitions.insert(next_word.clone(), effective);
            context.count = prev_total + (effective - prev_transition);
        }

        if !batch.touched_phrases.is_empty() {
            for key in &batch.touched_phrases {
                let freq = overlay.counts.get(key);
                let perm = overlay.permanent_entries.get(key);
                let (preference, reading, permanent) = match (freq, perm) {
                    (None, None) => continue,
                    (Some(entry), None) => (
                        preference_q16(entry.counters.effective_frequency),
                        entry.reading.clone(),
                        false,
                    ),
                    (None, Some(entry)) => (
                        preference_q16(entry.counters.effective_frequency)
                            .max(learning_defaults::PERMANENT_PREFERENCE_Q16),
                        entry.reading.clone(),
                        true,
                    ),
                    (Some(freq_entry), Some(perm_entry)) => {
                        let fp = preference_q16(freq_entry.counters.effective_frequency);
                        let pp = preference_q16(perm_entry.counters.effective_frequency)
                            .max(learning_defaults::PERMANENT_PREFERENCE_Q16);
                        let reading = if !freq_entry.reading.is_empty() {
                            freq_entry.reading.clone()
                        } else {
                            perm_entry.reading.clone()
                        };
                        (fp.max(pp), reading, true)
                    }
                };
                let prior_pref = base
                    .phrase_preference
                    .get(&key.0)
                    .and_then(|entries| entries.get(&key.1))
                    .copied()
                    .unwrap_or_default();
                let entry_pref = delta
                    .phrase_preference
                    .entry(key.0.clone())
                    .or_default()
                    .entry(key.1.clone())
                    .or_default();
                *entry_pref = (*entry_pref).max(prior_pref).max(preference);
                delta.learned_word_index.upsert(LearnedWord {
                    code: key.0.clone(),
                    text: key.1.clone(),
                    reading,
                    preference_q16: *entry_pref,
                    permanent,
                });
            }
        }
    }
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn has_ranking_data(&self) -> bool {
        !self.base.unigram.is_empty()
            || !self.base.outgoing.is_empty()
            || !self.base.phrase_preference.is_empty()
            || !self.delta.unigram.is_empty()
            || !self.delta.outgoing.is_empty()
            || !self.delta.phrase_preference.is_empty()
    }

    fn context_history_window(&self, history: &[String]) -> Option<usize> {
        Some(history.last().is_some_and(|previous_word| {
            !previous_word.is_empty()
                && (self.delta.outgoing.contains_key(previous_word)
                    || self.base.outgoing.contains_key(previous_word))
        }) as usize)
    }

    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() {
            return 0;
        }
        let Some(outgoing_count) = self.outgoing_count(previous_word) else {
            return 0;
        };
        let vocabulary = self.vocabulary_len.max(1) as f64;
        let transition = self.outgoing_transition(previous_word, next_word);
        let unigram = self.unigram_count(next_word);
        context_score_q16_from_counts(
            transition.unwrap_or(0.0),
            outgoing_count,
            unigram.unwrap_or(0.0),
            vocabulary,
            self.total_unigrams,
        )
    }

    fn word_preference_q16(&self, word: &str) -> i32 {
        self.delta
            .word_preference
            .get(word)
            .or_else(|| self.base.word_preference.get(word))
            .copied()
            .unwrap_or_default()
    }

    fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
        self.delta
            .phrase_preference
            .get(code)
            .and_then(|preferences| preferences.get(text))
            .or_else(|| {
                self.base
                    .phrase_preference
                    .get(code)
                    .and_then(|preferences| preferences.get(text))
            })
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
        if let Some(previous) = history.last().filter(|word| !word.is_empty()) {
            let delta_out = self.delta.outgoing.get(previous);
            let base_out = self.base.outgoing.get(previous);
            if let Some(outgoing_count) = delta_out
                .map(|o| o.count)
                .or_else(|| base_out.map(|o| o.count))
            {
                let vocabulary = self.vocabulary_len.max(1) as f64;
                // A unigram without an observed transition can only reduce the
                // score relative to a word missing from both maps.
                context_upper = context_score_q16_from_counts(
                    0.0,
                    outgoing_count,
                    0.0,
                    vocabulary,
                    self.total_unigrams,
                )
                .max(0);
                if let Some(delta_out) = delta_out {
                    for next in delta_out.transitions.keys() {
                        context_upper = context_upper.max(self.score_q16(previous, next));
                    }
                }
                if let Some(base_out) = base_out {
                    for next in base_out.transitions.keys() {
                        if !delta_out.is_some_and(|d| d.transitions.contains_key(next)) {
                            context_upper = context_upper.max(self.score_q16(previous, next));
                        }
                    }
                }
            }
        }
        let base_phrase_upper = self
            .base
            .phrase_preference
            .range(code_prefix.to_owned()..)
            .take_while(|(code, _)| code.starts_with(code_prefix))
            .flat_map(|(_, preferences)| preferences.values().copied())
            .max()
            .unwrap_or_default();
        let delta_phrase_upper = self
            .delta
            .phrase_preference
            .range(code_prefix.to_owned()..)
            .take_while(|(code, _)| code.starts_with(code_prefix))
            .flat_map(|(_, preferences)| preferences.values().copied())
            .max()
            .unwrap_or_default();
        let phrase_upper = base_phrase_upper.max(delta_phrase_upper);
        let weighted_context = context_upper.saturating_mul(i32::from(weight_percent)) / 100;
        Some(weighted_context.saturating_add(self.max_word_preference_q16.max(phrase_upper)))
    }

    fn for_each_learned_word_layer<'a>(&'a self, visit: &mut dyn FnMut(&'a dyn LearnedWordLayer)) {
        if !self.delta.learned_word_index.is_empty() {
            visit(&self.delta.learned_word_index);
        }
        if !self.base.learned_word_index.is_empty() {
            visit(&self.base.learned_word_index);
        }
    }

    fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.delta
            .learned_word_index
            .is_permanent_phrase(code, text)
            || self.base.learned_word_index.is_permanent_phrase(code, text)
    }
}

pub(super) type PublishedContextSnapshot = Arc<RwLock<Arc<UserContextSnapshot>>>;

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(overlay);
}

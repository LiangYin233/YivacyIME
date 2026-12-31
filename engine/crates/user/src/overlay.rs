//! Single-copy in-memory user frequency index and ranking snapshot.

use super::data::valid_entry;
use super::learned_index::LearnedWordIndex;
use super::policy::{
    Counters, EventPlan, StoreLimits, context_score_q16_from_counts, is_admissible_event,
    is_mature_permanent, preference_q16,
};
use crate::learning_defaults;
use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;
#[cfg(feature = "storage")]
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(feature = "storage", test))]
use yivacy_types::UserDictionaryClearScope;
#[cfg(feature = "storage")]
use yivacy_types::UserDictionaryLayer;
use yivacy_types::{
    CandidateOverrideKind, CandidateSource, LearnedWord, LearningEvent, LearningToken,
    MAX_ENTRY_CODE_BYTES, PhraseLearningMode, authoritative_reading, learning_phrase_code,
    override_reading, valid_entry_code,
};

static NEXT_USER_OVERLAY_OWNER_ID: AtomicU64 = AtomicU64::new(1);

fn next_user_overlay_owner_id() -> u64 {
    NEXT_USER_OVERLAY_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct LayerEntry {
    pub(super) counters: Counters,
    pub(super) reading: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct PhraseState {
    pub(super) frequency: Option<LayerEntry>,
    pub(super) permanent: Option<LayerEntry>,
    pub(super) preference_q16: i32,
}

impl PhraseState {
    fn mature(&self, text: &str) -> bool {
        self.permanent
            .as_ref()
            .is_some_and(|entry| is_mature_permanent(text, entry.counters.frequency))
    }

    fn refresh_preference(&mut self, text: &str) {
        self.preference_q16 = self.frequency.as_ref().map_or(0, |entry| {
            preference_q16(entry.counters.effective_frequency)
        });
        if let Some(entry) = self.permanent.as_ref().filter(|_| self.mature(text)) {
            self.preference_q16 = self
                .preference_q16
                .max(preference_q16(entry.counters.effective_frequency))
                .max(learning_defaults::PERMANENT_PREFERENCE_Q16);
        }
    }

    fn learned_word(&self, code: &str, text: &str) -> Option<(Vec<String>, LearnedWord)> {
        let permanent = self.mature(text);
        let reading = if permanent {
            self.effective_reading()
        } else {
            &self.frequency.as_ref()?.reading
        };
        (!reading.is_empty()).then(|| {
            (
                reading.to_vec(),
                LearnedWord {
                    code: code.to_owned(),
                    text: text.to_owned(),
                    preference_q16: self.preference_q16,
                },
            )
        })
    }

    pub(super) fn effective_reading(&self) -> &[String] {
        self.frequency
            .as_ref()
            .filter(|entry| !entry.reading.is_empty())
            .map(|entry| entry.reading.as_slice())
            .or_else(|| {
                self.permanent
                    .as_ref()
                    .map(|entry| entry.reading.as_slice())
            })
            .unwrap_or(&[])
    }

    #[cfg(test)]
    fn counters(&self) -> impl Iterator<Item = Counters> + '_ {
        self.permanent
            .as_ref()
            .into_iter()
            .chain(self.frequency.as_ref())
            .map(|entry| entry.counters)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct OutgoingContext {
    pub(super) transitions: BTreeMap<String, Counters>,
    pub(super) count: f64,
    pub(super) max_transition: f64,
}

/// Persisted SQLite row mutations derived from a single accepted [`LearningEvent`].
#[cfg_attr(not(feature = "storage"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(super) struct EventMutation {
    pub(super) decay_factor: Option<f64>,
    pub(super) phrases: Vec<PhraseMutation>,
    pub(super) contexts: Vec<ContextMutation>,
}

#[cfg_attr(not(feature = "storage"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(super) enum PhraseMutation {
    Upsert {
        code: String,
        text: String,
        counters: Counters,
        reading: Vec<String>,
        operation: PhraseOperation,
    },
    DeleteFrequency(String, String),
    DeleteProbation(String, String),
}

#[cfg_attr(not(feature = "storage"), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(super) enum PhraseOperation {
    Frequency(CandidateSource),
    Permanent,
}

#[cfg_attr(not(feature = "storage"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(super) enum ContextMutation {
    Bigram {
        previous_word: String,
        next_word: String,
        counters: Counters,
    },
    DeleteBigram {
        previous_word: String,
        next_word: String,
    },
}

/// Single in-memory index of learned phrases and context frequencies.
///
/// Serves both live decoding (via immutable `Arc<UserOverlay>` snapshots) and
/// in-memory harness evaluation.
#[derive(Clone, Debug)]
pub struct UserOverlay {
    pub(super) owner_id: u64,
    pub(super) limits: StoreLimits,
    pub(super) events_since_decay: u64,
    pub(super) phrases: BTreeMap<String, BTreeMap<String, PhraseState>>,
    pub(super) word_unigrams: BTreeMap<String, f64>,
    pub(super) total_unigrams: f64,
    pub(super) frequency_count: usize,
    pub(super) outgoing: Arc<BTreeMap<String, OutgoingContext>>,
    pub(super) max_previous_bytes: usize,
    pub(super) bigram_count: usize,
    pub(super) overrides: Arc<BTreeMap<String, BTreeMap<String, CandidateOverrideKind>>>,
    pub(super) learned_word_index: LearnedWordIndex,
}

impl Default for UserOverlay {
    fn default() -> Self {
        Self {
            owner_id: next_user_overlay_owner_id(),
            limits: StoreLimits::default(),
            events_since_decay: 0,
            phrases: BTreeMap::new(),
            word_unigrams: BTreeMap::new(),
            total_unigrams: 0.0,
            frequency_count: 0,
            outgoing: Arc::new(BTreeMap::new()),
            max_previous_bytes: 0,
            bigram_count: 0,
            overrides: Arc::new(BTreeMap::new()),
            learned_word_index: LearnedWordIndex::default(),
        }
    }
}

#[cfg(feature = "storage")]
pub(super) type PublishedIndex = Arc<RwLock<Arc<UserOverlay>>>;

impl UserOverlay {
    pub fn increment(&mut self, event: &LearningEvent) {
        let _ = self.apply_event(event);
    }

    fn apply_phrase(
        &mut self,
        code: &str,
        text: &str,
        reading: &[String],
        weight: f64,
        operation: PhraseOperation,
        mutations: &mut Vec<PhraseMutation>,
    ) {
        let existing = self.phrases.get(code).and_then(|entries| entries.get(text));
        let permanent = matches!(operation, PhraseOperation::Permanent)
            || existing.is_some_and(|state| state.permanent.is_some());
        if !permanent && existing.is_none() {
            if self.frequency_count >= self.limits.max_context_entries {
                self.evict_coldest_entries(mutations);
            }
            self.frequency_count += 1;
        }
        let state = self
            .phrases
            .entry(code.to_owned())
            .or_default()
            .entry(text.to_owned())
            .or_default();
        let was_active = !permanent || state.mature(text);
        let entry = if permanent {
            &mut state.permanent
        } else {
            &mut state.frequency
        }
        .get_or_insert_with(LayerEntry::default);
        let previous = if was_active {
            entry.counters.effective_frequency
        } else {
            0.0
        };
        let counters = entry.counters.advanced(&self.limits, weight);
        entry.counters = counters;
        if !reading.is_empty() {
            entry.reading = reading.to_vec();
        }
        if !permanent || state.mature(text) {
            let delta = counters.effective_frequency - previous;
            *self.word_unigrams.entry(text.to_owned()).or_default() += delta;
            self.total_unigrams += delta;
            state.refresh_preference(text);
            if let Some((reading, word)) = state.learned_word(code, text) {
                self.learned_word_index.upsert(&reading, word);
            }
        }
        mutations.push(PhraseMutation::Upsert {
            code: code.to_owned(),
            text: text.to_owned(),
            counters,
            reading: reading.to_vec(),
            operation: if permanent {
                PhraseOperation::Permanent
            } else {
                operation
            },
        });
    }

    fn apply_decay(&mut self, mutations: &mut Vec<PhraseMutation>) {
        let factor = self.limits.decay_factor;
        let min_eff = self.limits.min_effective_frequency;
        self.phrases.retain(|code, entries| {
            entries.retain(|text, state| {
                if let Some(freq) = state.frequency.as_mut() {
                    freq.counters = freq.counters.decayed(factor, min_eff);
                }
                if let Some(perm) = state.permanent.as_mut() {
                    perm.counters = perm.counters.decayed(factor, min_eff);
                    if perm.counters.effective_frequency == 0.0
                        && !is_mature_permanent(text, perm.counters.frequency)
                    {
                        state.permanent = None;
                        mutations.push(PhraseMutation::DeleteProbation(code.clone(), text.clone()));
                    }
                }
                state.frequency.is_some() || state.permanent.is_some()
            });
            !entries.is_empty()
        });
        self.rebuild_phrase_indexes();

        for out in Arc::make_mut(&mut self.outgoing).values_mut() {
            let mut count = 0.0;
            let mut max_transition = 0.0f64;
            for counters in out.transitions.values_mut() {
                *counters = counters.decayed(factor, min_eff);
                let effective = counters.effective_frequency.max(0.0);
                count += effective;
                max_transition = max_transition.max(effective);
            }
            out.count = count;
            out.max_transition = max_transition;
        }
    }

    fn evict_coldest_entries(&mut self, mutations: &mut Vec<PhraseMutation>) {
        let candidates = self
            .phrases
            .iter()
            .flat_map(|(code, entries)| {
                entries.iter().filter_map(move |(text, state)| {
                    let counters = state.frequency.as_ref()?.counters;
                    Some((
                        counters.effective_frequency,
                        counters.frequency,
                        code.as_str(),
                        text.as_str(),
                    ))
                })
            })
            .collect();
        for (code, text) in
            Self::coldest(candidates, self.limits.eviction_count(self.frequency_count))
        {
            if let Some(entries) = self.phrases.get_mut(&code)
                && let Some(state) = entries.get_mut(&text)
            {
                state.frequency = None;
                if state.permanent.is_none() {
                    entries.remove(&text);
                }
                if entries.is_empty() {
                    self.phrases.remove(&code);
                }
                mutations.push(PhraseMutation::DeleteFrequency(code, text));
            }
        }
        self.rebuild_phrase_indexes();
    }

    fn coldest(
        mut candidates: Vec<(f64, i64, &str, &str)>,
        evict_count: usize,
    ) -> Vec<(String, String)> {
        candidates.select_nth_unstable_by(evict_count - 1, |a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(b.2))
                .then_with(|| a.3.cmp(b.3))
        });
        candidates
            .into_iter()
            .take(evict_count)
            .map(|(_, _, prev, next)| (prev.to_owned(), next.to_owned()))
            .collect()
    }

    fn evict_coldest_bigrams(&mut self, contexts: &mut Vec<ContextMutation>) {
        if self.bigram_count == 0 {
            return;
        }
        let evict_count = self.limits.eviction_count(self.bigram_count);
        let candidates: Vec<_> = self
            .outgoing
            .iter()
            .flat_map(|(prev, out)| {
                out.transitions.iter().map(move |(next, counters)| {
                    (
                        counters.effective_frequency,
                        counters.frequency,
                        prev.as_str(),
                        next.as_str(),
                    )
                })
            })
            .collect();
        let victims = Self::coldest(candidates, evict_count);
        let outgoing = Arc::make_mut(&mut self.outgoing);
        for (prev, next) in victims {
            if let Some(out) = outgoing.get_mut(&prev)
                && out.transitions.remove(&next).is_some()
            {
                self.bigram_count -= 1;
                if out.transitions.is_empty() {
                    outgoing.remove(&prev);
                } else {
                    let mut count = 0.0;
                    let mut max_transition = 0.0f64;
                    for counters in out.transitions.values() {
                        let effective = counters.effective_frequency.max(0.0);
                        count += effective;
                        max_transition = max_transition.max(effective);
                    }
                    out.count = count;
                    out.max_transition = max_transition;
                }
                contexts.push(ContextMutation::DeleteBigram {
                    previous_word: prev,
                    next_word: next,
                });
            }
        }
    }

    pub(super) fn apply_event(&mut self, event: &LearningEvent) -> Option<EventMutation> {
        if !is_admissible_event(event) {
            return None;
        }
        self.events_since_decay += 1;
        let mut phrases = Vec::new();
        let mut decay_factor = None;
        if self.limits.decay_interval_events > 0
            && self.events_since_decay >= self.limits.decay_interval_events
        {
            self.events_since_decay = 0;
            self.apply_decay(&mut phrases);
            decay_factor = Some(self.limits.decay_factor);
        }

        let plan = EventPlan::new(event);
        let operation = match event.phrase_mode {
            PhraseLearningMode::ContextOnly => None,
            PhraseLearningMode::FrequencyOnly => Some(PhraseOperation::Frequency(event.source)),
            PhraseLearningMode::PromoteWhenMature => Some(PhraseOperation::Permanent),
        };
        if let Some(operation) = operation {
            let reading = authoritative_reading(&plan.tokens);
            let code = learning_phrase_code(&event.code, &reading);
            self.apply_phrase(
                &code,
                &event.text,
                &reading,
                plan.weight,
                operation,
                &mut phrases,
            );
        }
        // Every token in a multi-token commit counts on its own. A token that is
        // already a user word updates its permanent row; any other token gains a
        // frequency row without promotion.
        if plan.tokens.len() > 1 {
            for token in &plan.tokens {
                let code = learning_phrase_code(&token.code, &token.reading);
                if !valid_entry(&code, &token.text) {
                    continue;
                }
                self.apply_phrase(
                    &code,
                    &token.text,
                    &token.reading,
                    plan.weight,
                    PhraseOperation::Frequency(event.source),
                    &mut phrases,
                );
            }
        }
        let mut contexts = Vec::new();
        for (previous, next) in plan.bigrams() {
            let exists = self
                .outgoing
                .get(previous)
                .is_some_and(|out| out.transitions.contains_key(next));
            if !exists && self.bigram_count >= self.limits.max_context_entries {
                self.evict_coldest_bigrams(&mut contexts);
            }
            self.max_previous_bytes = self.max_previous_bytes.max(previous.len());
            let out = Arc::make_mut(&mut self.outgoing)
                .entry(previous.to_owned())
                .or_default();
            let prev_counters = out.transitions.get(next).copied().unwrap_or_default();
            let old_effective = prev_counters.effective_frequency.max(0.0);
            let counters = prev_counters.advanced(&self.limits, plan.weight);
            let new_effective = counters.effective_frequency.max(0.0);
            out.transitions.insert(next.to_owned(), counters);
            out.count += new_effective - old_effective;
            out.max_transition = out.max_transition.max(new_effective);
            if !exists {
                self.bigram_count += 1;
            }
            contexts.push(ContextMutation::Bigram {
                previous_word: previous.to_owned(),
                next_word: next.to_owned(),
                counters,
            });
        }
        self.owner_id = next_user_overlay_owner_id();
        Some(EventMutation {
            decay_factor,
            phrases,
            contexts,
        })
    }

    pub(super) fn insert_loaded_phrase(
        &mut self,
        code: String,
        text: String,
        frequency: Option<LayerEntry>,
        permanent: Option<LayerEntry>,
    ) {
        let state = self
            .phrases
            .entry(code)
            .or_default()
            .entry(text)
            .or_default();
        if let Some(freq) = frequency {
            state.frequency = Some(freq);
        }
        if let Some(perm) = permanent {
            state.permanent = Some(perm);
        }
    }

    pub(super) fn insert_loaded_bigram(
        &mut self,
        previous_word: String,
        next_word: String,
        counters: Counters,
    ) {
        let effective = counters.effective_frequency.max(0.0);
        self.max_previous_bytes = self.max_previous_bytes.max(previous_word.len());
        let out = Arc::make_mut(&mut self.outgoing)
            .entry(previous_word)
            .or_default();
        if out.transitions.insert(next_word, counters).is_none() {
            self.bigram_count += 1;
        }
        out.count += effective;
        out.max_transition = out.max_transition.max(effective);
    }

    pub(super) fn insert_loaded_override(
        &mut self,
        code: String,
        text: String,
        kind: CandidateOverrideKind,
    ) {
        Arc::make_mut(&mut self.overrides)
            .entry(code)
            .or_default()
            .insert(text, kind);
    }

    pub fn set_override(&mut self, code: String, text: String, kind: CandidateOverrideKind) {
        self.insert_loaded_override(code, text, kind);
        self.owner_id = next_user_overlay_owner_id();
    }

    pub fn set_learned_words(&mut self, index: LearnedWordIndex) {
        self.learned_word_index = index;
        self.owner_id = next_user_overlay_owner_id();
    }

    pub fn insert_bigram(&mut self, previous_word: String, next_word: String, frequency: i64) {
        let counters = Counters {
            frequency,
            effective_frequency: frequency as f64,
        };
        self.insert_loaded_bigram(previous_word, next_word, counters);
        self.owner_id = next_user_overlay_owner_id();
    }

    pub fn insert_phrase(
        &mut self,
        code: String,
        text: String,
        reading: Vec<String>,
        frequency: i64,
        permanent: bool,
    ) {
        let counters = Counters {
            frequency,
            effective_frequency: frequency as f64,
        };
        let entry = Some(LayerEntry { counters, reading });
        if permanent {
            self.insert_loaded_phrase(code, text, None, entry);
        } else {
            self.insert_loaded_phrase(code, text, entry, None);
        }
        self.rebuild_phrase_indexes();
        self.owner_id = next_user_overlay_owner_id();
    }

    #[cfg(feature = "storage")]
    pub(super) fn remove_override(&mut self, code: &str, text: &str) {
        let overrides = Arc::make_mut(&mut self.overrides);
        if let Some(entries) = overrides.get_mut(code) {
            entries.remove(text);
            if entries.is_empty() {
                overrides.remove(code);
            }
        }
        self.owner_id = next_user_overlay_owner_id();
    }

    #[cfg(feature = "storage")]
    pub(super) fn clear_overrides(&mut self) {
        Arc::make_mut(&mut self.overrides).clear();
        self.owner_id = next_user_overlay_owner_id();
    }

    #[cfg(feature = "storage")]
    pub(super) fn delete_bigram(&mut self, previous_word: &str, next_word: &str) {
        let outgoing = Arc::make_mut(&mut self.outgoing);
        if let Some(out) = outgoing.get_mut(previous_word)
            && out.transitions.remove(next_word).is_some()
        {
            self.bigram_count = self.bigram_count.saturating_sub(1);
            if out.transitions.is_empty() {
                outgoing.remove(previous_word);
            } else {
                let mut count = 0.0;
                let mut max_transition = 0.0f64;
                for counters in out.transitions.values() {
                    let effective = counters.effective_frequency.max(0.0);
                    count += effective;
                    max_transition = max_transition.max(effective);
                }
                out.count = count;
                out.max_transition = max_transition;
            }
        }
        self.owner_id = next_user_overlay_owner_id();
    }

    #[cfg(feature = "storage")]
    pub(super) fn delete_phrase(&mut self, layer: UserDictionaryLayer, code: &str, text: &str) {
        let mut changed = false;
        if let Some(entries) = self.phrases.get_mut(code) {
            if let Some(state) = entries.get_mut(text) {
                let slot = match layer {
                    UserDictionaryLayer::Frequency => &mut state.frequency,
                    UserDictionaryLayer::Permanent => &mut state.permanent,
                };
                if slot.take().is_some() {
                    changed = true;
                }
                if state.frequency.is_none() && state.permanent.is_none() {
                    entries.remove(text);
                }
            }
            if entries.is_empty() {
                self.phrases.remove(code);
            }
        }
        if changed {
            self.rebuild_phrase_indexes();
        }
        self.owner_id = next_user_overlay_owner_id();
    }

    #[cfg(any(feature = "storage", test))]
    pub(super) fn clear_scope(&mut self, scope: UserDictionaryClearScope) {
        match scope {
            UserDictionaryClearScope::Frequency => {
                self.phrases.retain(|_, entries| {
                    entries.retain(|_, state| {
                        state.frequency = None;
                        state.permanent.is_some()
                    });
                    !entries.is_empty()
                });
                self.rebuild_phrase_indexes();
            }
            UserDictionaryClearScope::Permanent => {
                self.phrases.retain(|_, entries| {
                    entries.retain(|_, state| {
                        state.permanent = None;
                        state.frequency.is_some()
                    });
                    !entries.is_empty()
                });
                self.rebuild_phrase_indexes();
            }
            UserDictionaryClearScope::ContextBigram => {
                Arc::make_mut(&mut self.outgoing).clear();
                self.max_previous_bytes = 0;
                self.bigram_count = 0;
            }
            UserDictionaryClearScope::All => {
                self.events_since_decay = 0;
                self.phrases.clear();
                self.word_unigrams.clear();
                self.total_unigrams = 0.0;
                self.frequency_count = 0;
                Arc::make_mut(&mut self.outgoing).clear();
                self.max_previous_bytes = 0;
                self.bigram_count = 0;
                Arc::make_mut(&mut self.overrides).clear();
                self.learned_word_index = LearnedWordIndex::default();
            }
        }
        self.owner_id = next_user_overlay_owner_id();
    }

    #[cfg(feature = "storage")]
    pub(super) fn apply_frequency_adjustment(
        &mut self,
        layer: UserDictionaryLayer,
        code: String,
        text: String,
        counters: Counters,
        evicted_frequency: &[(String, String)],
    ) {
        for (evicted_code, evicted_text) in evicted_frequency {
            if let Some(entries) = self.phrases.get_mut(evicted_code) {
                if let Some(state) = entries.get_mut(evicted_text) {
                    state.frequency = None;
                    if state.permanent.is_none() {
                        entries.remove(evicted_text);
                    }
                }
                if entries.is_empty() {
                    self.phrases.remove(evicted_code);
                }
            }
        }
        let state = self
            .phrases
            .entry(code)
            .or_default()
            .entry(text)
            .or_default();
        let entry = match layer {
            UserDictionaryLayer::Frequency => &mut state.frequency,
            UserDictionaryLayer::Permanent => &mut state.permanent,
        }
        .get_or_insert_with(LayerEntry::default);
        entry.counters = counters;
        self.rebuild_phrase_indexes();
        self.owner_id = next_user_overlay_owner_id();
    }

    pub(super) fn rebuild_phrase_indexes(&mut self) {
        self.word_unigrams.clear();
        self.frequency_count = 0;
        for entries in self.phrases.values_mut() {
            for (text, state) in entries {
                state.refresh_preference(text);
                if let Some(freq) = &state.frequency {
                    self.frequency_count += 1;
                    *self.word_unigrams.entry(text.clone()).or_default() +=
                        freq.counters.effective_frequency;
                }
                if let Some(perm) = state.permanent.as_ref().filter(|_| state.mature(text)) {
                    *self.word_unigrams.entry(text.clone()).or_default() +=
                        perm.counters.effective_frequency;
                }
            }
        }
        self.total_unigrams = self.word_unigrams.values().sum();
        let words = self.phrases.iter().flat_map(|(code, entries)| {
            entries
                .iter()
                .filter_map(move |(text, state)| state.learned_word(code, text))
        });
        self.learned_word_index = LearnedWordIndex::new(words);
    }

    #[cfg(test)]
    pub(crate) fn frequency(&self, code: &str, text: &str) -> i64 {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .and_then(|state| state.counters().map(|c| c.frequency).max())
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn ranked_frequency(&self, code: &str, text: &str) -> f64 {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .map_or(0.0, |state| {
                state
                    .counters()
                    .map(|c| c.effective_frequency)
                    .fold(0.0, f64::max)
            })
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.clear_scope(UserDictionaryClearScope::All);
    }
}

impl UserOverlay {
    pub fn owner_id(&self) -> u64 {
        self.owner_id
    }

    pub fn has_ranking_data(&self) -> bool {
        !self.outgoing.is_empty()
            || !self.phrases.is_empty()
            || !self.overrides.is_empty()
            || !self.learned_word_index.is_empty()
    }

    pub fn has_scoring_data(&self) -> bool {
        !self.outgoing.is_empty() || !self.phrases.is_empty() || !self.learned_word_index.is_empty()
    }

    pub fn context_score_bounds_q16(&self, history: &[String]) -> Option<(i32, i32)> {
        let Some(previous) = history.last().filter(|word| !word.is_empty()) else {
            return Some((0, 0));
        };
        let Some(outgoing) = self.outgoing.get(previous) else {
            return Some((0, 0));
        };
        let vocabulary = self.word_unigrams.len().max(1) as f64;
        let upper = context_score_q16_from_counts(
            outgoing.max_transition,
            outgoing.count,
            0.0,
            vocabulary,
            self.total_unigrams,
        );
        Some((i32::MIN, upper))
    }

    pub fn code_phrase_bonus_bounds_q16(&self, code: &str) -> Option<(i32, i32)> {
        let upper = self
            .phrases
            .get(code)
            .and_then(|entries| entries.values().map(|state| state.preference_q16).max())
            .unwrap_or(0)
            .max(0);
        Some((0, upper))
    }

    pub fn context_history_window(&self, history: &[String]) -> usize {
        history.last().is_some_and(|previous_word| {
            !previous_word.is_empty() && self.outgoing.contains_key(previous_word)
        }) as usize
    }

    pub fn has_bigram_context(&self) -> bool {
        !self.outgoing.is_empty()
    }

    pub fn predict_context_bigrams(
        &self,
        left_context: &str,
        max_candidates: usize,
    ) -> Vec<(String, i32)> {
        if left_context.is_empty() || max_candidates == 0 || self.outgoing.is_empty() {
            return Vec::new();
        }
        let start = left_context
            .ceil_char_boundary(left_context.len().saturating_sub(self.max_previous_bytes));
        let Some((previous, outgoing)) = left_context[start..]
            .char_indices()
            .find_map(|(offset, _)| self.outgoing.get_key_value(&left_context[start + offset..]))
        else {
            return Vec::new();
        };
        let mut words: Vec<_> = outgoing
            .transitions
            .iter()
            .filter(|(_, counters)| counters.effective_frequency > 0.0)
            .map(|(word, counters)| {
                (
                    word,
                    self.score_q16(previous, word),
                    counters.effective_frequency,
                )
            })
            .collect();
        let rank = |a: &(&String, i32, f64), b: &(&String, i32, f64)| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| a.0.cmp(b.0))
        };
        if words.len() > max_candidates {
            words.select_nth_unstable_by(max_candidates, rank);
            words.truncate(max_candidates);
        }
        words.sort_unstable_by(rank);
        words
            .into_iter()
            .map(|(word, score, _)| (word.clone(), score))
            .collect()
    }

    pub fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() {
            return 0;
        }
        let Some(outgoing) = self.outgoing.get(previous_word) else {
            return 0;
        };
        let vocabulary = self.word_unigrams.len().max(1) as f64;
        let transition = outgoing
            .transitions
            .get(next_word)
            .map_or(0.0, |counters| counters.effective_frequency.max(0.0));
        let unigram = self
            .word_unigrams
            .get(next_word)
            .copied()
            .unwrap_or_default();
        context_score_q16_from_counts(
            transition,
            outgoing.count,
            unigram,
            vocabulary,
            self.total_unigrams,
        )
    }

    pub fn score_context_q16(&self, history: &[String], next_word: &str) -> i32 {
        history
            .last()
            .map_or(0, |previous_word| self.score_q16(previous_word, next_word))
    }

    pub fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .map_or(0, |state| state.preference_q16)
    }

    pub fn prefix_user_score_upper_bound_q16(
        &self,
        history: &[String],
        code_prefix: &str,
        weight_percent: u8,
    ) -> Option<i32> {
        let mut context_upper = 0;
        if let Some(previous) = history.last().filter(|word| !word.is_empty())
            && let Some(outgoing) = self.outgoing.get(previous)
        {
            let vocabulary = self.word_unigrams.len().max(1) as f64;
            // A unigram without an observed transition can only reduce the
            // score relative to a word missing from both maps.
            context_upper = context_score_q16_from_counts(
                0.0,
                outgoing.count,
                0.0,
                vocabulary,
                self.total_unigrams,
            )
            .max(0);
            for (next, counters) in &outgoing.transitions {
                let transition = counters.effective_frequency.max(0.0);
                let unigram = self.word_unigrams.get(next).copied().unwrap_or_default();
                context_upper = context_upper.max(context_score_q16_from_counts(
                    transition,
                    outgoing.count,
                    unigram,
                    vocabulary,
                    self.total_unigrams,
                ));
            }
        }
        let phrase_upper = self
            .phrases
            .range::<str, _>((Bound::Included(code_prefix), Bound::Unbounded))
            .take_while(|(code, _)| code.starts_with(code_prefix))
            .flat_map(|(_, entries)| entries.values().map(|state| state.preference_q16))
            .max()
            .unwrap_or_default();
        let weighted_context = context_upper.saturating_mul(i32::from(weight_percent)) / 100;
        Some(weighted_context.saturating_add(phrase_upper))
    }

    pub fn learned_word_layer(&self) -> Option<&LearnedWordIndex> {
        (!self.learned_word_index.is_empty()).then_some(&self.learned_word_index)
    }

    pub fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .is_some_and(|state| state.mature(text))
    }

    pub fn has_learned_phrase(&self, code: &str, text: &str) -> bool {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .is_some()
    }

    pub fn candidate_override(&self, code: &str, text: &str) -> Option<CandidateOverrideKind> {
        self.overrides
            .get(code)
            .and_then(|entries| entries.get(text))
            .copied()
    }
}

/// Looks a candidate's override up under its canonical reading, then its raw code.
///
/// Returns the stored code together with the override, so a caller can clear
/// exactly the row the lookup found.
#[must_use]
pub fn lookup_candidate_override(
    snapshot: &UserOverlay,
    raw_code: &str,
    canonical_text: &str,
    token_path: &[LearningToken],
) -> Option<(String, CandidateOverrideKind)> {
    let mut reading = [0; MAX_ENTRY_CODE_BYTES];
    let canonical = override_reading(token_path, &mut reading);
    if let Some(code) = canonical
        && let Some(entry) = snapshot.candidate_override(code, canonical_text)
    {
        return Some((code.to_owned(), entry));
    }
    if !valid_entry_code(raw_code) {
        return None;
    }
    let mut buffer = [0; MAX_ENTRY_CODE_BYTES];
    let normalized = &mut buffer[..raw_code.len()];
    normalized.copy_from_slice(raw_code.as_bytes());
    normalized.make_ascii_lowercase();
    let code = std::str::from_utf8(normalized).ok()?;
    if canonical == Some(code) {
        return None;
    }
    snapshot
        .candidate_override(code, canonical_text)
        .map(|entry| (code.to_owned(), entry))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(overlay);
}

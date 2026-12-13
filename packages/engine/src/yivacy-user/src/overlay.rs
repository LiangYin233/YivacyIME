//! Single-copy in-memory user frequency index and ranking snapshot.

use super::data::valid_entry;
use super::learned_index::LearnedWordIndex;
use super::policy::{
    context_score_q16_from_counts, is_admissible_event, preference_q16, promotion_threshold,
    ContextKey, Counters, EventPlan, StoreLimits,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use yivacy_rules::{learning_defaults, CandidateOverride};
use yivacy_types::{
    learning_phrase_code, CandidateSource, ContextScoreSnapshot, LearnedWord, LearnedWordLayer,
    LearningEvent, PhraseLearningMode,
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
    pub(super) fn refresh_preference(&mut self) {
        let freq_pref = self.frequency.as_ref().map_or(0, |entry| {
            preference_q16(entry.counters.effective_frequency)
        });
        let perm_pref = self.permanent.as_ref().map_or(0, |entry| {
            preference_q16(entry.counters.effective_frequency)
                .max(learning_defaults::PERMANENT_PREFERENCE_Q16)
        });
        self.preference_q16 = freq_pref.max(perm_pref);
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

    fn counters(&self) -> impl Iterator<Item = Counters> + '_ {
        self.permanent
            .as_ref()
            .into_iter()
            .chain(self.frequency.as_ref())
            .map(|entry| entry.counters)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct UnigramState {
    pub(super) counters: Counters,
    pub(super) preference_q16: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct OutgoingContext {
    pub(super) transitions: BTreeMap<String, Counters>,
    pub(super) count: f64,
}

/// Persisted SQLite row mutations derived from a single accepted [`LearningEvent`].
#[derive(Clone, Debug)]
pub(super) struct EventMutation {
    pub(super) decay_factor: Option<f64>,
    pub(super) phrases: Vec<PhraseMutation>,
    pub(super) contexts: Vec<ContextMutation>,
}

#[derive(Clone, Debug)]
pub(super) enum PhraseMutation {
    UpsertFrequency {
        code: String,
        text: String,
        counters: Counters,
        source: CandidateSource,
        reading: Vec<String>,
    },
    UpsertPermanent {
        code: String,
        text: String,
        counters: Counters,
        reading: Vec<String>,
    },
    Promote {
        code: String,
        text: String,
        counters: Counters,
        reading: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub(super) enum ContextMutation {
    Unigram {
        word: String,
        counters: Counters,
    },
    Bigram {
        previous_word: String,
        next_word: String,
        counters: Counters,
    },
    DeleteUnigram {
        word: String,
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
    pub(super) unigrams: BTreeMap<String, UnigramState>,
    pub(super) total_unigrams: f64,
    pub(super) max_word_preference_q16: i32,
    pub(super) outgoing: BTreeMap<String, OutgoingContext>,
    pub(super) bigram_count: usize,
    pub(super) overrides: BTreeMap<String, BTreeMap<String, CandidateOverride>>,
    pub(super) learned_word_index: LearnedWordIndex,
}

impl Default for UserOverlay {
    fn default() -> Self {
        Self {
            owner_id: next_user_overlay_owner_id(),
            limits: StoreLimits::default(),
            events_since_decay: 0,
            phrases: BTreeMap::new(),
            unigrams: BTreeMap::new(),
            total_unigrams: 0.0,
            max_word_preference_q16: 0,
            outgoing: BTreeMap::new(),
            bigram_count: 0,
            overrides: BTreeMap::new(),
            learned_word_index: LearnedWordIndex::default(),
        }
    }
}

pub(super) type PublishedIndex = Arc<RwLock<Arc<UserOverlay>>>;

impl UserOverlay {
    pub fn increment(&mut self, event: &LearningEvent) {
        let _ = self.apply_event(event);
    }

    /// Records one phrase observation and returns its persisted mutation.
    fn apply_phrase(
        &mut self,
        code: &str,
        text: &str,
        reading: &[String],
        weight: f64,
        phrase_mode: PhraseLearningMode,
        source: CandidateSource,
    ) -> PhraseMutation {
        let state = self
            .phrases
            .entry(code.to_owned())
            .or_default()
            .entry(text.to_owned())
            .or_default();

        let phrase_mutation = if let Some(perm) = state.permanent.as_mut() {
            perm.counters = perm.counters.advanced(&self.limits, weight);
            if !reading.is_empty() {
                perm.reading = reading.to_vec();
            }
            PhraseMutation::UpsertPermanent {
                code: code.to_owned(),
                text: text.to_owned(),
                counters: perm.counters,
                reading: reading.to_vec(),
            }
        } else {
            let counters = state
                .frequency
                .as_ref()
                .map_or(Counters::default(), |entry| entry.counters)
                .advanced(&self.limits, weight);
            let should_promote = phrase_mode == PhraseLearningMode::PromoteWhenMature
                && counters.frequency >= promotion_threshold(text);
            if should_promote {
                let existing_reading = state
                    .frequency
                    .take()
                    .map(|entry| entry.reading)
                    .unwrap_or_default();
                let reading = if !reading.is_empty() {
                    reading.to_vec()
                } else {
                    existing_reading
                };
                state.permanent = Some(LayerEntry {
                    counters,
                    reading: reading.clone(),
                });
                PhraseMutation::Promote {
                    code: code.to_owned(),
                    text: text.to_owned(),
                    counters,
                    reading,
                }
            } else {
                let entry = state.frequency.get_or_insert_with(LayerEntry::default);
                entry.counters = counters;
                if !reading.is_empty() {
                    entry.reading = reading.to_vec();
                }
                PhraseMutation::UpsertFrequency {
                    code: code.to_owned(),
                    text: text.to_owned(),
                    counters,
                    source,
                    reading: reading.to_vec(),
                }
            }
        };

        state.refresh_preference();
        let preference_q16 = state.preference_q16;
        let reading = state.effective_reading().to_vec();
        let permanent = state.permanent.is_some();
        self.learned_word_index.upsert(LearnedWord {
            code: code.to_owned(),
            text: text.to_owned(),
            reading,
            preference_q16,
            permanent,
        });
        phrase_mutation
    }

    fn apply_decay(&mut self) {
        let factor = self.limits.decay_factor;
        let min_eff = self.limits.min_effective_frequency;
        for by_text in self.phrases.values_mut() {
            for state in by_text.values_mut() {
                if let Some(freq) = state.frequency.as_mut() {
                    freq.counters = freq.counters.decayed(factor, min_eff);
                }
                if let Some(perm) = state.permanent.as_mut() {
                    perm.counters = perm.counters.decayed(factor, min_eff);
                }
                state.refresh_preference();
            }
        }
        self.rebuild_learned_word_index();

        let mut total_unigrams = 0.0;
        let mut max_word_preference_q16 = 0;
        for slot in self.unigrams.values_mut() {
            slot.counters = slot.counters.decayed(factor, min_eff);
            let eff = slot.counters.effective_frequency.max(0.0);
            slot.preference_q16 = preference_q16(eff);
            total_unigrams += eff;
            max_word_preference_q16 = max_word_preference_q16.max(slot.preference_q16);
        }
        self.total_unigrams = total_unigrams;
        self.max_word_preference_q16 = max_word_preference_q16;

        for out in self.outgoing.values_mut() {
            let mut count = 0.0;
            for counters in out.transitions.values_mut() {
                *counters = counters.decayed(factor, min_eff);
                count += counters.effective_frequency.max(0.0);
            }
            out.count = count;
        }
    }

    fn evict_coldest_unigrams(&mut self, contexts: &mut Vec<ContextMutation>) {
        if self.unigrams.is_empty() {
            return;
        }
        let evict_count =
            (self.limits.max_context_entries * self.limits.context_eviction_batch_percent / 100)
                .max(1)
                .min(self.unigrams.len());
        let mut candidates: Vec<(f64, i64, String)> = self
            .unigrams
            .iter()
            .map(|(word, state)| {
                (
                    state.counters.effective_frequency,
                    state.counters.frequency,
                    word.clone(),
                )
            })
            .collect();
        candidates.select_nth_unstable_by(evict_count - 1, |a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        for (_, _, victim) in candidates.into_iter().take(evict_count) {
            self.unigrams.remove(&victim);
            contexts.push(ContextMutation::DeleteUnigram { word: victim });
        }
        self.total_unigrams = self
            .unigrams
            .values()
            .map(|slot| slot.counters.effective_frequency.max(0.0))
            .sum();
        self.max_word_preference_q16 = self
            .unigrams
            .values()
            .map(|slot| slot.preference_q16)
            .max()
            .unwrap_or(0);
    }

    fn evict_coldest_bigrams(&mut self, contexts: &mut Vec<ContextMutation>) {
        if self.bigram_count == 0 {
            return;
        }
        let evict_count =
            (self.limits.max_context_entries * self.limits.context_eviction_batch_percent / 100)
                .max(1)
                .min(self.bigram_count);
        let mut candidates: Vec<(f64, i64, String, String)> = self
            .outgoing
            .iter()
            .flat_map(|(prev, out)| {
                out.transitions.iter().map(move |(next, counters)| {
                    (
                        counters.effective_frequency,
                        counters.frequency,
                        prev.clone(),
                        next.clone(),
                    )
                })
            })
            .collect();
        candidates.select_nth_unstable_by(evict_count - 1, |a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        for (_, _, prev, next) in candidates.into_iter().take(evict_count) {
            if let Some(out) = self.outgoing.get_mut(&prev) {
                if out.transitions.remove(&next).is_some() {
                    self.bigram_count -= 1;
                    if out.transitions.is_empty() {
                        self.outgoing.remove(&prev);
                    } else {
                        out.count = out
                            .transitions
                            .values()
                            .map(|c| c.effective_frequency.max(0.0))
                            .sum();
                    }
                    contexts.push(ContextMutation::DeleteBigram {
                        previous_word: prev,
                        next_word: next,
                    });
                }
            }
        }
    }

    pub(super) fn apply_event(&mut self, event: &LearningEvent) -> Option<EventMutation> {
        if !is_admissible_event(event) {
            return None;
        }
        self.events_since_decay += 1;
        let mut decay_factor = None;
        if self.limits.decay_interval_events > 0
            && self.events_since_decay >= self.limits.decay_interval_events
        {
            self.events_since_decay = 0;
            self.apply_decay();
            decay_factor = Some(self.limits.decay_factor);
        }

        let plan = EventPlan::new(event);
        let mut phrases = Vec::new();
        match plan.phrase_mode {
            PhraseLearningMode::ContextOnly => {}
            PhraseLearningMode::FrequencyOnly | PhraseLearningMode::PromoteWhenMature => {
                phrases.push(self.apply_phrase(
                    &plan.code,
                    plan.text,
                    &plan.reading,
                    plan.weight,
                    plan.phrase_mode,
                    plan.source,
                ));
            }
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
                phrases.push(self.apply_phrase(
                    &code,
                    &token.text,
                    &token.reading,
                    plan.weight,
                    PhraseLearningMode::FrequencyOnly,
                    plan.source,
                ));
            }
        }

        let mut contexts = Vec::new();
        for context in plan.context_keys() {
            match context {
                ContextKey::Unigram(word) => {
                    if !self.unigrams.contains_key(word)
                        && self.unigrams.len() >= self.limits.max_context_entries
                    {
                        if self.limits.max_context_entries == 0 {
                            continue;
                        }
                        self.evict_coldest_unigrams(&mut contexts);
                    }
                    let slot = self.unigrams.entry(word.to_owned()).or_default();
                    let old_effective = slot.counters.effective_frequency.max(0.0);
                    let counters = slot.counters.advanced(&self.limits, plan.weight);
                    let new_effective = counters.effective_frequency.max(0.0);
                    slot.counters = counters;
                    slot.preference_q16 = super::policy::preference_q16(new_effective);
                    self.total_unigrams += new_effective - old_effective;
                    self.max_word_preference_q16 =
                        self.max_word_preference_q16.max(slot.preference_q16);
                    contexts.push(ContextMutation::Unigram {
                        word: word.to_owned(),
                        counters,
                    });
                }
                ContextKey::Bigram(previous, next) => {
                    let exists = self
                        .outgoing
                        .get(previous)
                        .is_some_and(|out| out.transitions.contains_key(next));
                    if !exists && self.bigram_count >= self.limits.max_context_entries {
                        if self.limits.max_context_entries == 0 {
                            continue;
                        }
                        self.evict_coldest_bigrams(&mut contexts);
                    }
                    let out = self.outgoing.entry(previous.to_owned()).or_default();
                    let prev_counters = out.transitions.get(next).copied().unwrap_or_default();
                    let old_effective = prev_counters.effective_frequency.max(0.0);
                    let counters = prev_counters.advanced(&self.limits, plan.weight);
                    let new_effective = counters.effective_frequency.max(0.0);
                    out.transitions.insert(next.to_owned(), counters);
                    out.count += new_effective - old_effective;
                    if !exists {
                        self.bigram_count += 1;
                    }
                    contexts.push(ContextMutation::Bigram {
                        previous_word: previous.to_owned(),
                        next_word: next.to_owned(),
                        counters,
                    });
                }
            }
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
        state.refresh_preference();
    }

    pub(super) fn insert_loaded_unigram(&mut self, word: String, counters: Counters) {
        let effective = counters.effective_frequency.max(0.0);
        let preference_q16 = preference_q16(effective);
        self.total_unigrams += effective;
        self.max_word_preference_q16 = self.max_word_preference_q16.max(preference_q16);
        self.unigrams.insert(
            word,
            UnigramState {
                counters,
                preference_q16,
            },
        );
    }

    pub(super) fn insert_loaded_bigram(
        &mut self,
        previous_word: String,
        next_word: String,
        counters: Counters,
    ) {
        let effective = counters.effective_frequency.max(0.0);
        let out = self.outgoing.entry(previous_word).or_default();
        if out.transitions.insert(next_word, counters).is_none() {
            self.bigram_count += 1;
        }
        out.count += effective;
    }

    pub(super) fn insert_loaded_override(
        &mut self,
        code: String,
        text: String,
        candidate_override: CandidateOverride,
    ) {
        self.overrides
            .entry(code)
            .or_default()
            .insert(text, candidate_override);
    }

    pub(super) fn rebuild_learned_word_index(&mut self) {
        let mut words = Vec::new();
        for (code, by_text) in &self.phrases {
            for (text, state) in by_text {
                words.push(LearnedWord {
                    code: code.clone(),
                    text: text.clone(),
                    reading: state.effective_reading().to_vec(),
                    preference_q16: state.preference_q16,
                    permanent: state.permanent.is_some(),
                });
            }
        }
        self.learned_word_index = LearnedWordIndex::new(words);
    }

    pub fn frequency(&self, code: &str, text: &str) -> i64 {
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

    /// Captures immutable ranking state from this in-memory overlay.
    pub fn context_score_snapshot(&self) -> Arc<dyn ContextScoreSnapshot> {
        Arc::new(self.clone())
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.events_since_decay = 0;
        self.phrases.clear();
        self.unigrams.clear();
        self.total_unigrams = 0.0;
        self.max_word_preference_q16 = 0;
        self.outgoing.clear();
        self.bigram_count = 0;
        self.overrides.clear();
        self.owner_id = next_user_overlay_owner_id();
        self.learned_word_index = LearnedWordIndex::default();
    }
}

impl ContextScoreSnapshot for UserOverlay {
    fn owner_id(&self) -> u64 {
        self.owner_id
    }

    fn has_ranking_data(&self) -> bool {
        !self.unigrams.is_empty()
            || !self.outgoing.is_empty()
            || !self.phrases.is_empty()
            || !self.overrides.is_empty()
    }

    fn context_history_window(&self, history: &[String]) -> Option<usize> {
        Some(history.last().is_some_and(|previous_word| {
            !previous_word.is_empty() && self.outgoing.contains_key(previous_word)
        }) as usize)
    }

    fn max_context_history_window(&self) -> Option<usize> {
        Some(usize::from(!self.outgoing.is_empty()))
    }

    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() {
            return 0;
        }
        let Some(outgoing) = self.outgoing.get(previous_word) else {
            return 0;
        };
        let vocabulary = self.unigrams.len().max(1) as f64;
        let transition = outgoing
            .transitions
            .get(next_word)
            .map_or(0.0, |counters| counters.effective_frequency.max(0.0));
        let unigram = self
            .unigrams
            .get(next_word)
            .map_or(0.0, |entry| entry.counters.effective_frequency.max(0.0));
        context_score_q16_from_counts(
            transition,
            outgoing.count,
            unigram,
            vocabulary,
            self.total_unigrams,
        )
    }

    fn word_preference_q16(&self, word: &str) -> i32 {
        self.unigrams
            .get(word)
            .map_or(0, |entry| entry.preference_q16)
    }

    fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .map_or(0, |state| state.preference_q16)
    }

    fn prefix_user_score_upper_bound_q16(
        &self,
        history: &[String],
        code_prefix: &str,
        weight_percent: u8,
    ) -> Option<i32> {
        let mut context_upper = 0;
        if let Some(previous) = history.last().filter(|word| !word.is_empty()) {
            if let Some(outgoing) = self.outgoing.get(previous) {
                let vocabulary = self.unigrams.len().max(1) as f64;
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
                for next in outgoing.transitions.keys() {
                    context_upper = context_upper.max(self.score_q16(previous, next));
                }
            }
        }
        let phrase_upper = self
            .phrases
            .range(code_prefix.to_owned()..)
            .take_while(|(code, _)| code.starts_with(code_prefix))
            .flat_map(|(_, entries)| entries.values().map(|state| state.preference_q16))
            .max()
            .unwrap_or_default();
        let weighted_context = context_upper.saturating_mul(i32::from(weight_percent)) / 100;
        Some(weighted_context.saturating_add(self.max_word_preference_q16.max(phrase_upper)))
    }

    fn learned_word_layer(&self) -> Option<&dyn LearnedWordLayer> {
        (!self.learned_word_index.is_empty()).then_some(&self.learned_word_index)
    }

    fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .is_some_and(|state| state.permanent.is_some())
    }

    fn has_learned_phrase(&self, code: &str, text: &str) -> bool {
        self.phrases
            .get(code)
            .and_then(|entries| entries.get(text))
            .is_some()
    }

    fn candidate_override(&self, code: &str, text: &str) -> Option<CandidateOverride> {
        self.overrides
            .get(code)
            .and_then(|entries| entries.get(text))
            .copied()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(overlay);
}

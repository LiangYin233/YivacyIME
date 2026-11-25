//! One definition of how a learning event advances the stored counters, plus
//! shared preference and context scoring rules.
//!
//! The in-memory overlay and the SQLite writer run the same sequence — derive
//! the phrase, advance either the permanent layer or the frequency layer, then
//! touch every context key — and differ only in how they read and record it.
//! Keeping the sequence and scoring math here means a policy change cannot
//! land on one side only.

use super::data::{valid_entry, valid_entry_code, valid_reading};
use yivacy_rules::learning_defaults;
use yivacy_types::{CandidateSource, LearningEvent, LearningToken, YivacyError};

/// Phrase identity shared by the entry layer and the permanent layer.
pub(super) type EntryKey = (String, String);

const AUTO_PERMANENT_MAX_CHARS: usize = 6;
const AUTO_PERMANENT_MIN_FREQUENCY: i64 = 2;

/// Internal learning storage and queue bounds, defaulting to [`learning_defaults`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StoreLimits {
    pub(super) count_limit: i64,
    pub(super) max_context_entries: usize,
    pub(super) max_pending_events: usize,
    pub(super) event_publication_batch: usize,
    pub(super) sqlite_busy_timeout_ms: u64,
    pub(super) retry_initial_ms: u64,
    pub(super) retry_max_ms: u64,
    pub(super) retry_multiplier: u32,
}

impl StoreLimits {
    pub(super) const DEFAULT: Self = Self {
        count_limit: learning_defaults::COUNT_LIMIT,
        max_context_entries: learning_defaults::MAX_CONTEXT_ENTRIES,
        max_pending_events: learning_defaults::MAX_PENDING_EVENTS,
        event_publication_batch: learning_defaults::EVENT_PUBLICATION_BATCH,
        sqlite_busy_timeout_ms: learning_defaults::SQLITE_BUSY_TIMEOUT_MS,
        retry_initial_ms: learning_defaults::RETRY_INITIAL_MS,
        retry_max_ms: learning_defaults::RETRY_MAX_MS,
        retry_multiplier: learning_defaults::RETRY_MULTIPLIER,
    };
}

impl Default for StoreLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Counters recorded for one learned entry or one context key.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counters {
    pub(super) frequency: i64,
    pub(super) effective_frequency: f64,
}

impl Counters {
    pub(super) fn from_raw(frequency: i64, effective_frequency: f64, limits: &StoreLimits) -> Self {
        Self {
            frequency: frequency.clamp(0, limits.count_limit),
            effective_frequency: effective_frequency.clamp(0.0, limits.count_limit as f64),
        }
    }

    /// Advances the counters by one event.
    ///
    /// A key that was never stored starts from [`Self::default`]: it contributes
    /// exactly this event's observation weight, capped by the configured count limit.
    pub(super) fn advanced(self, limits: &StoreLimits, weight: f64) -> Self {
        Self {
            frequency: self.frequency.saturating_add(1).min(limits.count_limit),
            effective_frequency: (self.effective_frequency.max(0.0) + weight)
                .min(limits.count_limit as f64),
        }
    }
}

/// One context key touched by an event.
#[derive(Clone, Copy)]
pub(super) enum ContextKey<'a> {
    Unigram(&'a str),
    Bigram(&'a str, &'a str),
}

/// Whether this event may record one context key.
pub(super) enum ContextSlot {
    /// The key exists, or there is room to create it.
    Writable(Counters),
    /// The table already holds the configured maximum and the key is new.
    Full,
}

/// What one accepted event contributes, before storage decides how to record it.
pub(super) struct EventPlan<'a> {
    pub(super) code: String,
    pub(super) text: &'a str,
    pub(super) reading: Vec<String>,
    pub(super) tokens: Vec<&'a LearningToken>,
    pub(super) weight: f64,
    pub(super) permanent: bool,
    pub(super) source: CandidateSource,
}

impl<'a> EventPlan<'a> {
    /// Callers admit only entries that pass `valid_entry`.
    pub(super) fn new(event: &'a LearningEvent) -> Self {
        let tokens = learning_tokens(event);
        let reading = authoritative_reading(&tokens);
        let code = learning_phrase_code(&event.code, &reading);
        Self {
            code,
            text: &event.text,
            reading,
            tokens,
            weight: event_observation_weight(event),
            permanent: event.permanent,
            source: event.source,
        }
    }

    /// Context keys in recording order: every token, then every adjacent pair.
    pub(super) fn context_keys(&self) -> impl Iterator<Item = ContextKey<'a>> + '_ {
        self.tokens
            .iter()
            .map(|token| ContextKey::Unigram(token.text.as_str()))
            .chain(
                self.tokens
                    .windows(2)
                    .map(|pair| ContextKey::Bigram(pair[0].text.as_str(), pair[1].text.as_str())),
            )
    }
}

/// Storage side of the policy: read the current counters, record the next ones.
pub(super) trait LearningTarget {
    fn entry(&self, key: &EntryKey) -> Result<Counters, YivacyError>;

    fn store_entry(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError>;

    fn remove_entry(&mut self, key: &EntryKey) -> Result<(), YivacyError>;

    fn permanent_entry(&self, key: &EntryKey) -> Result<Option<Counters>, YivacyError>;

    fn store_permanent(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError>;

    fn context_slot(&mut self, key: ContextKey<'_>) -> Result<ContextSlot, YivacyError>;

    fn store_context(&mut self, key: ContextKey<'_>, counters: Counters)
        -> Result<(), YivacyError>;
}

/// Applies one accepted event to `target`.
pub(super) fn apply_event<T: LearningTarget>(
    target: &mut T,
    limits: &StoreLimits,
    event: &LearningEvent,
) -> Result<(), YivacyError> {
    let plan = EventPlan::new(event);
    let key = (plan.code.clone(), plan.text.to_owned());
    if let Some(previous) = target.permanent_entry(&key)? {
        let counters = previous.advanced(limits, plan.weight);
        target.store_permanent(&key, &plan, counters)?;
    } else if plan.permanent && plan.text.chars().count() <= AUTO_PERMANENT_MAX_CHARS {
        let counters = target.entry(&key)?.advanced(limits, plan.weight);
        if counters.frequency >= AUTO_PERMANENT_MIN_FREQUENCY {
            target.store_permanent(&key, &plan, counters)?;
            target.remove_entry(&key)?;
        } else {
            target.store_entry(&key, &plan, counters)?;
        }
    } else {
        let counters = target.entry(&key)?.advanced(limits, plan.weight);
        target.store_entry(&key, &plan, counters)?;
    }
    for context in plan.context_keys() {
        let ContextSlot::Writable(previous) = target.context_slot(context)? else {
            continue;
        };
        let counters = previous.advanced(limits, plan.weight);
        target.store_context(context, counters)?;
    }
    Ok(())
}

pub(super) fn event_observation_weight(event: &LearningEvent) -> f64 {
    if event.selection_signals.is_empty() {
        return learning_defaults::DEFAULT_SELECTION_WEIGHT;
    }
    if event
        .selection_signals
        .iter()
        .any(|signal| signal.changed_default)
    {
        learning_defaults::CHANGED_DEFAULT_SELECTION_WEIGHT
    } else {
        learning_defaults::DEFAULT_SELECTION_WEIGHT
    }
}

pub(super) fn preference_q16(weighted_frequency: f64) -> i32 {
    ((1.0 + weighted_frequency.max(0.0)).log2() * learning_defaults::CONTEXT_Q16_PER_LOG2_POINT)
        .round()
        .clamp(0.0, i32::MAX as f64) as i32
}

pub(super) fn context_score_q16_from_counts(
    transition: f64,
    outgoing: f64,
    unigram: f64,
    vocabulary: f64,
    total_unigrams: f64,
) -> i32 {
    let conditional_probability = (transition + learning_defaults::CONTEXT_SMOOTHING)
        / (outgoing + learning_defaults::CONTEXT_SMOOTHING * vocabulary);
    let unigram_probability = (unigram + learning_defaults::CONTEXT_SMOOTHING)
        / (total_unigrams + learning_defaults::CONTEXT_SMOOTHING * vocabulary);
    let score = (conditional_probability / unigram_probability).log2()
        * learning_defaults::CONTEXT_Q16_PER_LOG2_POINT;
    if !score.is_finite() {
        return 0;
    }
    score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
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

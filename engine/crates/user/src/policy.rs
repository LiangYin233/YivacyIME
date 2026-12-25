//! Shared learning counter rules, limits, and scoring math.

use super::data::valid_entry;
use yivacy_types::{LearningEvent, LearningToken, PhraseLearningMode, is_valid_entry_text};

/// Internal user learning storage and scoring constants.
pub mod learning_defaults {
    pub use yivacy_types::SHORT_PHRASE_PROMOTION_MAX_CHARS;

    pub const COUNT_LIMIT: i64 = 1_000_000;
    pub const MAX_CONTEXT_ENTRIES: usize = 65_536;
    pub const DECAY_INTERVAL_EVENTS: u64 = 512;
    pub const DECAY_FACTOR: f64 = 0.95;
    pub const MIN_EFFECTIVE_FREQUENCY: f64 = 1e-3;
    pub const CONTEXT_EVICTION_BATCH_PERCENT: usize = 5;
    pub const CONTEXT_Q16_PER_LOG2_POINT: f64 = 4096.0;
    pub const DEFAULT_SELECTION_WEIGHT: f64 = 1.0;
    pub const CHANGED_DEFAULT_SELECTION_WEIGHT: f64 = 2.0;
    pub const PERMANENT_PREFERENCE_Q16: i32 = 4096;
    pub const SHORT_PHRASE_PROMOTION_THRESHOLD: i64 = 2;
    pub const LONG_PHRASE_PROMOTION_THRESHOLD: i64 = 3;
    pub const CONTEXT_SMOOTHING: f64 = 1.0;
    pub const MAX_PENDING_EVENTS: usize = 8192;
    pub const EVENT_PUBLICATION_BATCH: usize = 128;
    pub const SQLITE_BUSY_TIMEOUT_MS: u64 = 100;
    pub const RETRY_INITIAL_MS: u64 = 20;
    pub const RETRY_MAX_MS: u64 = 1000;
    pub const RETRY_MULTIPLIER: u32 = 2;
}

/// Internal learning storage and queue bounds, defaulting to [`learning_defaults`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StoreLimits {
    pub(super) count_limit: i64,
    pub(super) max_context_entries: usize,
    pub(super) decay_interval_events: u64,
    pub(super) decay_factor: f64,
    pub(super) min_effective_frequency: f64,
    pub(super) context_eviction_batch_percent: usize,
    pub(super) max_pending_events: usize,
    pub(super) event_publication_batch: usize,
    pub(super) sqlite_busy_timeout_ms: u64,
    pub(super) retry_initial_ms: u64,
    pub(super) retry_max_ms: u64,
    pub(super) retry_multiplier: u32,
}

impl StoreLimits {
    pub(super) fn eviction_count(&self, size: usize) -> usize {
        (self.max_context_entries * self.context_eviction_batch_percent / 100)
            .max(1)
            .min(size)
    }

    pub(super) const DEFAULT: Self = Self {
        count_limit: learning_defaults::COUNT_LIMIT,
        max_context_entries: learning_defaults::MAX_CONTEXT_ENTRIES,
        decay_interval_events: learning_defaults::DECAY_INTERVAL_EVENTS,
        decay_factor: learning_defaults::DECAY_FACTOR,
        min_effective_frequency: learning_defaults::MIN_EFFECTIVE_FREQUENCY,
        context_eviction_batch_percent: learning_defaults::CONTEXT_EVICTION_BATCH_PERCENT,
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
    pub(super) fn advanced(self, limits: &StoreLimits, weight: f64) -> Self {
        Self {
            frequency: self.frequency.saturating_add(1).min(limits.count_limit),
            effective_frequency: (self.effective_frequency.max(0.0) + weight)
                .min(limits.count_limit as f64),
        }
    }

    /// Decays `effective_frequency` by `factor`, snapping values below `min_effective_frequency` to `0.0`.
    pub(super) fn decayed(self, factor: f64, min_effective_frequency: f64) -> Self {
        let decayed = self.effective_frequency * factor;
        Self {
            frequency: self.frequency,
            effective_frequency: if decayed < min_effective_frequency {
                0.0
            } else {
                decayed
            },
        }
    }
}

pub(super) fn is_admissible_event(event: &LearningEvent) -> bool {
    if event.phrase_mode == PhraseLearningMode::ContextOnly {
        event
            .token_path
            .iter()
            .any(|token| valid_entry(&token.code, &token.text))
    } else {
        valid_entry(&event.code, &event.text)
    }
}

pub(super) fn promotion_threshold(text: &str) -> i64 {
    if text.chars().count() <= learning_defaults::SHORT_PHRASE_PROMOTION_MAX_CHARS {
        learning_defaults::SHORT_PHRASE_PROMOTION_THRESHOLD
    } else {
        learning_defaults::LONG_PHRASE_PROMOTION_THRESHOLD
    }
}

pub(super) fn is_mature_permanent(text: &str, frequency: i64) -> bool {
    frequency >= promotion_threshold(text)
}

/// What one accepted event contributes to phrase and context tables.
pub(super) struct EventPlan<'a> {
    pub(super) tokens: Vec<&'a LearningToken>,
    pub(super) weight: f64,
    pub(super) previous_word: Option<&'a str>,
}

impl<'a> EventPlan<'a> {
    pub(super) fn new(event: &'a LearningEvent) -> Self {
        let tokens = learning_tokens(event);
        let previous_word = event
            .previous_word
            .as_deref()
            .filter(|word| is_valid_entry_text(word));
        Self {
            tokens,
            weight: event_observation_weight(event),
            previous_word,
        }
    }

    pub(super) fn bigrams(&self) -> impl Iterator<Item = (&'a str, &'a str)> + '_ {
        let cross_commit = self
            .previous_word
            .zip(self.tokens.first())
            .map(|(previous, first)| (previous, first.text.as_str()));
        cross_commit.into_iter().chain(
            self.tokens
                .windows(2)
                .map(|pair| (pair[0].text.as_str(), pair[1].text.as_str())),
        )
    }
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

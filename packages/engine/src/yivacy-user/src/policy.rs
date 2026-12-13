//! Shared learning counter rules, limits, and scoring math.

use super::data::valid_entry;
use yivacy_rules::learning_defaults;
use yivacy_types::{
    authoritative_reading, is_valid_entry_text, learning_phrase_code, CandidateSource,
    LearningEvent, LearningToken, PhraseLearningMode,
};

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

/// One context key touched by an event.
#[derive(Clone, Copy)]
pub(super) enum ContextKey<'a> {
    Unigram(&'a str),
    Bigram(&'a str, &'a str),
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

/// What one accepted event contributes to phrase and context tables.
pub(super) struct EventPlan<'a> {
    pub(super) code: String,
    pub(super) text: &'a str,
    pub(super) reading: Vec<String>,
    pub(super) tokens: Vec<&'a LearningToken>,
    pub(super) weight: f64,
    pub(super) phrase_mode: PhraseLearningMode,
    pub(super) previous_word: Option<&'a str>,
    pub(super) source: CandidateSource,
}

impl<'a> EventPlan<'a> {
    pub(super) fn new(event: &'a LearningEvent) -> Self {
        let tokens = learning_tokens(event);
        let reading = authoritative_reading(&tokens);
        let code = learning_phrase_code(&event.code, &reading);
        let previous_word = event
            .previous_word
            .as_deref()
            .filter(|word| is_valid_entry_text(word));
        Self {
            code,
            text: &event.text,
            reading,
            tokens,
            weight: event_observation_weight(event),
            phrase_mode: event.phrase_mode,
            previous_word,
            source: event.source,
        }
    }

    /// Context keys in recording order: every token, optional cross-commit bigram, then every adjacent pair.
    pub(super) fn context_keys(&self) -> impl Iterator<Item = ContextKey<'a>> + '_ {
        let cross_commit = self
            .previous_word
            .zip(self.tokens.first())
            .map(|(previous, first)| ContextKey::Bigram(previous, first.text.as_str()));
        self.tokens
            .iter()
            .map(|token| ContextKey::Unigram(token.text.as_str()))
            .chain(cross_commit)
            .chain(
                self.tokens
                    .windows(2)
                    .map(|pair| ContextKey::Bigram(pair[0].text.as_str(), pair[1].text.as_str())),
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

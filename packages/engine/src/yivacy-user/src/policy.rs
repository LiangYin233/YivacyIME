//! One definition of how a learning event advances the stored counters, plus
//! shared decay, preference, and context scoring rules.
//!
//! The in-memory overlay and the SQLite writer run the same sequence — derive
//! the phrase, advance the entry counters, record the permanent layer, then
//! touch every context key — and differ only in how they read and record it.
//! Keeping the sequence and scoring math here means a policy change cannot
//! land on one side only.

use super::data::{valid_entry, valid_entry_code, valid_reading};
use yivacy_types::{CandidateSource, LearningEvent, LearningToken, YivacyError};

/// Phrase identity shared by the entry layer and the permanent layer.
pub(super) type EntryKey = (String, String);

/// Counters recorded for one learned entry or one context key.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counters {
    pub(super) frequency: i64,
    pub(super) effective_frequency: f64,
    pub(super) last_sequence: i64,
}

impl Counters {
    pub(super) fn from_raw(
        frequency: i64,
        effective_frequency: f64,
        last_sequence: i64,
        parameters: &yivacy_rules::LearningParameters,
    ) -> Self {
        Self {
            frequency: frequency.clamp(0, parameters.count_limit),
            effective_frequency: effective_frequency.min(parameters.count_limit as f64),
            last_sequence,
        }
    }

    pub(super) fn decayed(
        self,
        parameters: &yivacy_rules::LearningParameters,
        current_sequence: i64,
    ) -> f64 {
        decayed_effective_count_with_parameters(
            parameters,
            self.effective_frequency,
            self.last_sequence,
            current_sequence,
        )
    }

    /// Advances the counters by one event.
    ///
    /// A key that was never stored starts from [`Self::default`]: its decayed
    /// weight is zero, so it contributes exactly this event's observation
    /// weight, capped by the configured count limit.
    pub(super) fn advanced(
        self,
        parameters: &yivacy_rules::LearningParameters,
        sequence: i64,
        weight: f64,
    ) -> Self {
        Self {
            frequency: self.frequency.saturating_add(1).min(parameters.count_limit),
            effective_frequency: updated_effective_count(
                parameters,
                self.effective_frequency,
                self.last_sequence,
                sequence,
                weight,
            ),
            last_sequence: sequence,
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
    pub(super) fn new(
        parameters: &yivacy_rules::LearningParameters,
        event: &'a LearningEvent,
    ) -> Self {
        let tokens = learning_tokens(event);
        let reading = authoritative_reading(&tokens);
        let code = learning_phrase_code(&event.code, &reading);
        Self {
            code,
            text: &event.text,
            reading,
            tokens,
            weight: event_observation_weight(parameters, event),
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

    fn store_permanent(&mut self, key: &EntryKey, plan: &EventPlan<'_>) -> Result<(), YivacyError>;

    fn context_slot(&self, key: ContextKey<'_>) -> Result<ContextSlot, YivacyError>;

    fn store_context(&mut self, key: ContextKey<'_>, counters: Counters)
        -> Result<(), YivacyError>;
}

/// Applies one accepted event to `target`.
pub(super) fn apply_event<T: LearningTarget>(
    target: &mut T,
    parameters: &yivacy_rules::LearningParameters,
    event: &LearningEvent,
    sequence: i64,
) -> Result<(), YivacyError> {
    let plan = EventPlan::new(parameters, event);
    let key = (plan.code.clone(), plan.text.to_owned());
    let counters = target
        .entry(&key)?
        .advanced(parameters, sequence, plan.weight);
    target.store_entry(&key, &plan, counters)?;
    if plan.permanent {
        target.store_permanent(&key, &plan)?;
    }
    for context in plan.context_keys() {
        let ContextSlot::Writable(previous) = target.context_slot(context)? else {
            continue;
        };
        let counters = previous.advanced(parameters, sequence, plan.weight);
        target.store_context(context, counters)?;
    }
    Ok(())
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

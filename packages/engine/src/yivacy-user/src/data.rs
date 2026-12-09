//! User dictionary management and import/export value types.

use super::policy::StoreLimits;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
pub use yivacy_rules::{
    CandidateOverrideRow, UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryRow,
    UserDictionarySort,
};
use yivacy_types::{
    is_valid_entry_text, valid_entry_code, valid_reading, CandidateSource, ErrorCode, YivacyError,
};

/// An explicit user-data export. Export is opt-in and may contain
/// committed text; the runtime never writes this structure to its diagnostics.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataExport {
    pub entries: Vec<UserDataEntry>,
    pub context_unigrams: Vec<UserContextUnigram>,
    pub context_bigrams: Vec<UserContextBigram>,
    /// Documents written before candidate overrides existed parse as empty.
    #[serde(default)]
    pub overrides: Vec<CandidateOverrideRow>,
}

/// One persisted learning row in an export or import document.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataEntry {
    pub layer: UserDictionaryLayer,
    pub code: String,
    pub text: String,
    /// Canonical syllables of the selected token path, when known.
    pub reading: Vec<String>,
    pub frequency: i64,
    /// Weighted observation count including selection signals.
    pub effective_frequency: f64,
    pub source: Option<CandidateSource>,
}

/// A bounded page and database count for one dictionary layer.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct UserDictionaryPage {
    pub total_count: u64,
    pub entries: Vec<UserDictionaryRow>,
}

/// One persisted word count used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserContextUnigram {
    pub word: String,
    pub frequency: i64,
    /// Weighted observation count including selection signals.
    pub effective_frequency: f64,
}

/// One persisted adjacent-word transition used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserContextBigram {
    pub previous_word: String,
    pub next_word: String,
    pub frequency: i64,
    /// Weighted observation count including selection signals.
    pub effective_frequency: f64,
}

impl UserDataExport {
    pub(super) fn validate_with_limits(&self, limits: &StoreLimits) -> Result<(), YivacyError> {
        if self.context_unigrams.len() > limits.max_context_entries
            || self.context_bigrams.len() > limits.max_context_entries
        {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let mut keys = HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if !valid_entry(&entry.code, &entry.text)
                || !valid_reading(&entry.reading)
                || !(0..=limits.count_limit).contains(&entry.frequency)
                || !valid_effective_frequency(limits, entry.effective_frequency)
                || match entry.layer {
                    UserDictionaryLayer::Frequency => entry.source.is_none(),
                    UserDictionaryLayer::Permanent => entry.source.is_some(),
                }
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            let key = (entry.layer, &entry.code, &entry.text);
            if !keys.insert(key) {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut unigram_keys = HashSet::with_capacity(self.context_unigrams.len());
        for entry in &self.context_unigrams {
            if !is_valid_entry_text(&entry.word)
                || !(0..=limits.count_limit).contains(&entry.frequency)
                || !valid_effective_frequency(limits, entry.effective_frequency)
                || !unigram_keys.insert(&entry.word)
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut bigram_keys = HashSet::with_capacity(self.context_bigrams.len());
        for entry in &self.context_bigrams {
            if !is_valid_entry_text(&entry.previous_word)
                || !is_valid_entry_text(&entry.next_word)
                || !(0..=limits.count_limit).contains(&entry.frequency)
                || !valid_effective_frequency(limits, entry.effective_frequency)
                || !bigram_keys.insert((&entry.previous_word, &entry.next_word))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut override_keys = HashSet::with_capacity(self.overrides.len());
        for row in &self.overrides {
            if !valid_entry(&row.code, &row.text)
                || row.kind.offset_q16() != row.weight
                || !override_keys.insert((&row.code, &row.text))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        Ok(())
    }
}

fn valid_effective_frequency(limits: &StoreLimits, value: f64) -> bool {
    value.is_finite() && (0.0..=limits.count_limit as f64).contains(&value)
}

pub(super) fn valid_entry(code: &str, text: &str) -> bool {
    valid_entry_code(code) && is_valid_entry_text(text)
}

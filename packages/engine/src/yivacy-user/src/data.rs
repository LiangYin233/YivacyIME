//! User dictionary management and import/export value types.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use yivacy_types::{is_valid_entry_text, CandidateSource, ErrorCode, YivacyError};

/// An explicit user-data export. Export is opt-in and may contain
/// committed text; the runtime never writes this structure to its diagnostics.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataExport {
    pub entries: Vec<UserDataEntry>,
    pub context_unigrams: Vec<UserContextUnigram>,
    pub context_bigrams: Vec<UserContextBigram>,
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

/// One managed dictionary layer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryLayer {
    Frequency,
    Permanent,
}

/// Scope used to clear managed dictionary data.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryClearScope {
    Frequency,
    Permanent,
    All,
}

/// A single page row returned to the settings service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserDictionaryRow {
    pub code: String,
    pub text: String,
    pub frequency: Option<u64>,
}

/// A bounded page and database count for one dictionary layer.
#[derive(Clone, Debug, Eq, PartialEq)]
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
    pub(super) fn validate_with_parameters(
        &self,
        parameters: &yivacy_rules::LearningParameters,
    ) -> Result<(), YivacyError> {
        if self.context_unigrams.len() > parameters.max_context_entries
            || self.context_bigrams.len() > parameters.max_context_entries
        {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let mut keys = HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if !valid_entry(&entry.code, &entry.text)
                || !valid_reading(&entry.reading)
                || !(0..=parameters.count_limit).contains(&entry.frequency)
                || !valid_effective_frequency(parameters, entry.effective_frequency)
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
                || !(0..=parameters.count_limit).contains(&entry.frequency)
                || !valid_effective_frequency(parameters, entry.effective_frequency)
                || !unigram_keys.insert(&entry.word)
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut bigram_keys = HashSet::with_capacity(self.context_bigrams.len());
        for entry in &self.context_bigrams {
            if !is_valid_entry_text(&entry.previous_word)
                || !is_valid_entry_text(&entry.next_word)
                || !(0..=parameters.count_limit).contains(&entry.frequency)
                || !valid_effective_frequency(parameters, entry.effective_frequency)
                || !bigram_keys.insert((&entry.previous_word, &entry.next_word))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        Ok(())
    }
}

fn valid_effective_frequency(parameters: &yivacy_rules::LearningParameters, value: f64) -> bool {
    value.is_finite() && (0.0..=parameters.count_limit as f64).contains(&value)
}

pub(super) fn valid_reading(reading: &[String]) -> bool {
    reading.len() <= 256
        && reading.iter().map(String::len).sum::<usize>() <= 1_024
        && reading
            .iter()
            .all(|syllable| !syllable.is_empty() && syllable.len() <= 64)
}

pub(super) fn valid_entry_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 256
}

pub(super) fn valid_entry(code: &str, text: &str) -> bool {
    valid_entry_code(code) && is_valid_entry_text(text)
}

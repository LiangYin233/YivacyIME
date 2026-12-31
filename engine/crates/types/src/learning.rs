//! Learning events, reading and override keys, candidate overrides, and user-dictionary DTOs.

use crate::session::CandidateSource;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Maximum character length considered a short phrase for auto-promotion.
pub const SHORT_PHRASE_PROMOTION_MAX_CHARS: usize = 4;

/// Maximum byte length of a candidate override or learning entry code.
pub const MAX_ENTRY_CODE_BYTES: usize = 256;

/// Checks the canonical syllables attached to a learned phrase or dictionary entry.
#[must_use]
pub fn valid_reading(reading: &[String]) -> bool {
    reading.len() <= 256
        && reading.iter().map(String::len).sum::<usize>() <= 1_024
        && reading.iter().all(|syllable| valid_reading_part(syllable))
}

fn valid_reading_part(syllable: &str) -> bool {
    !syllable.is_empty() && syllable.len() <= 64 && !syllable.chars().any(char::is_whitespace)
}

/// Checks the code that keys a learned phrase or a candidate override.
#[must_use]
pub fn valid_entry_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= MAX_ENTRY_CODE_BYTES
}

/// Returns the canonical reading of a decoded token path, or empty when any
/// token lacks one or the joined reading is malformed.
#[must_use]
pub fn authoritative_reading(tokens: &[&LearningToken]) -> Vec<String> {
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

/// Returns the phrase code every learning writer and override key uses.
#[must_use]
pub fn learning_phrase_code(raw_code: &str, reading: &[String]) -> String {
    let canonical_code = reading.concat();
    if valid_entry_code(&canonical_code) {
        canonical_code
    } else {
        raw_code.to_owned()
    }
}

/// How a committed [`LearningEvent`] updates the phrase and context layers.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhraseLearningMode {
    /// Update multi-token component frequencies and context bigrams without writing a whole-phrase entry.
    ContextOnly,
    /// Record or update phrase frequency without promoting to permanent.
    #[default]
    FrequencyOnly,
    /// Record an auto-learned OOV phrase directly in the permanent layer, remaining
    /// probationary (unweighted and excluded from recall/unigrams) until reaching the length-tiered threshold.
    PromoteWhenMature,
}

/// Successful commit payload forwarded to the optional local learning sink.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningEvent {
    pub code: String,
    pub text: String,
    pub source: CandidateSource,
    /// Word-level decode selected for this commit, in composition order.
    pub token_path: Vec<LearningToken>,
    /// Whether the committed result differed from the unassisted default candidate.
    pub changed_default: bool,
    /// How this commit updates the phrase and context layers.
    pub phrase_mode: PhraseLearningMode,
    /// Last committed dictionary word in the same unbroken sentence, used for
    /// cross-commit bigram learning.
    pub previous_word: Option<String>,
}

/// One dictionary word retained from an internal decoded path.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LearningToken {
    pub code: String,
    pub text: String,
    /// Canonical syllables from the selected dictionary entry. Empty when the
    /// entry only has an inferred reading.
    #[serde(default)]
    pub reading: Vec<String>,
}

/// A phrase learned by the user, grouped under its canonical reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWord {
    pub code: String,
    pub text: String,
    /// Weighted user preference for this learned phrase at the current snapshot.
    pub preference_q16: i32,
}

impl LearnedWord {
    /// Deterministic preference order shared by learned phrase ranking.
    pub fn preference_order(&self, other: &Self) -> Ordering {
        other
            .preference_q16
            .cmp(&self.preference_q16)
            .then_with(|| self.code.cmp(&other.code))
            .then_with(|| self.text.cmp(&other.text))
    }
}

/// Learned phrases that share one complete canonical reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWordGroup {
    pub reading: Vec<String>,
    pub words: Vec<LearnedWord>,
}

#[doc(hidden)]
pub fn override_reading<'a>(
    token_path: &[LearningToken],
    buffer: &'a mut [u8; MAX_ENTRY_CODE_BYTES],
) -> Option<&'a str> {
    let mut length = 0;
    for token in token_path {
        if token.reading.is_empty() {
            return None;
        }
        for part in &token.reading {
            if !valid_reading_part(part) {
                return None;
            }
            let end = length + part.len();
            buffer
                .get_mut(length..end)?
                .copy_from_slice(part.as_bytes());
            length = end;
        }
    }
    std::str::from_utf8(&buffer[..length])
        .ok()
        .filter(|code| valid_entry_code(code))
}

/// Queries the learning key of a decoded candidate without allocating a joined reading.
pub fn with_candidate_code<T>(
    raw_code: &str,
    token_path: &[LearningToken],
    query: impl FnOnce(&str) -> T,
) -> T {
    let mut buffer = [0; MAX_ENTRY_CODE_BYTES];
    if let Some(code) = override_reading(token_path, &mut buffer) {
        return query(code);
    }
    if raw_code.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return query(&raw_code.to_ascii_lowercase());
    }
    query(raw_code)
}

/// Returns the phrase code that keys one candidate's override.
///
/// Mirrors the learning writer's key, so a stored override and a freshly
/// derived key agree for the same decoded token path.
#[must_use]
pub fn candidate_override_code(raw_code: &str, token_path: &[LearningToken]) -> String {
    with_candidate_code(raw_code, token_path, str::to_owned)
}

/// What the user asked the engine to do with one displayed candidate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateOverrideKind {
    /// Keep the candidate out of every candidate list; learning still records it.
    Blocked,
    /// Move the candidate to the front of every list that recalls it.
    Pinned,
}

impl CandidateOverrideKind {
    /// Returns the stable integer stored in SQLite.
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        match self {
            Self::Blocked => 1,
            Self::Pinned => 2,
        }
    }

    /// Returns the kind stored as `value`, or `None` for an unknown encoding.
    #[must_use]
    pub const fn from_i64(value: i64) -> Option<Self> {
        match value {
            1 => Some(Self::Blocked),
            2 => Some(Self::Pinned),
            _ => None,
        }
    }
}

/// One stored override row exchanged with hosts and export documents.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateOverrideRow {
    pub code: String,
    pub text: String,
    pub kind: CandidateOverrideKind,
    pub weight: i32,
}

/// A bounded page and database count for stored candidate overrides.
pub type CandidateOverridePage = Page<CandidateOverrideRow>;

/// One independently managed layer of the user's dictionary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryLayer {
    Frequency,
    Permanent,
}

/// Scope used when clearing managed user dictionary data.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryClearScope {
    Frequency,
    Permanent,
    ContextBigram,
    All,
}

/// Ordering applied to one user dictionary page.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionarySort {
    /// Descending recorded count, then code and text.
    Frequency,
    /// Ascending row insertion order within the layer.
    Insertion,
    /// Ascending code, then text.
    #[default]
    Alphabetical,
}

/// A page of rows and the total count before pagination.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Page<T> {
    pub total_count: u64,
    pub entries: Vec<T>,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Self {
            total_count: 0,
            entries: Vec::new(),
        }
    }
}

pub type UserDictionaryPage = Page<UserDictionaryRow>;

/// One word row in a user dictionary page.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryRow {
    pub code: String,
    pub text: String,
    pub frequency: Option<u64>,
    #[serde(default)]
    pub probation: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserContextBigramRow {
    pub previous_word: String,
    pub next_word: String,
    pub frequency: u64,
}

pub type UserContextBigramPage = Page<UserContextBigramRow>;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct MergeCounts {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataMergeReport {
    pub permanent: MergeCounts,
    pub frequency: MergeCounts,
    pub context_bigrams: MergeCounts,
    pub overrides: MergeCounts,
    pub reading_conflicts: u64,
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(learning);
}

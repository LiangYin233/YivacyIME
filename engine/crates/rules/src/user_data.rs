//! User dictionary management and merge DTOs shared across engine, host, and IPC.

use serde::{Deserialize, Serialize};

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

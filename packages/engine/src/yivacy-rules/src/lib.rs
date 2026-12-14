//! Shared, explainable algorithm rules for the portable engine.
//!
//! Keep tunable defaults in [`parameters`] and language invariants in [`pinyin`].

use serde::{Deserialize, Serialize};

mod extensions;
pub use extensions::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
pub mod key_codes;
mod key_mapping;
pub use key_mapping::*;
mod parameters;
pub mod pinyin;
pub use parameters::*;

pub use pinyin::{fuzzy_syllable_equivalents, PINYIN_RULES};

/// Local calendar date, wall-clock time, UTC offset, and Unix seconds sampled from one instant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    /// Day of week where `0` is Sunday and `6` is Saturday.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub utc_offset_minutes: i16,
    pub unix_seconds: i64,
}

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

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserContextBigramPage {
    pub total_count: u64,
    pub entries: Vec<UserContextBigramRow>,
}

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

/// A user action applied to one displayed candidate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateAction {
    /// Keep the candidate out of every candidate list.
    Block,
    /// Move the candidate to the front of every list that recalls it.
    Pin,
    /// Remove the candidate's permanent user dictionary entry.
    DeleteUserEntry,
    /// Change the candidate's stored usage count by `delta`.
    ///
    /// A user dictionary word adjusts its permanent row, any other candidate
    /// adjusts its dynamic frequency row.
    AdjustCount { delta: i64 },
}

/// One stored user override for a canonical reading and text pair.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateOverride {
    pub kind: CandidateOverrideKind,
    /// Stored ranking weight; always zero for the supported kinds.
    pub weight: i32,
}

impl CandidateOverride {
    /// Returns the override stored for `kind`.
    #[must_use]
    pub const fn new(kind: CandidateOverrideKind) -> Self {
        Self { kind, weight: 0 }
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
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CandidateOverridePage {
    pub total_count: u64,
    pub entries: Vec<CandidateOverrideRow>,
}

/// One permanent dictionary entry exchanged with the source-file converter.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryTransferRow {
    pub code: String,
    pub text: String,
    pub reading: Vec<String>,
    pub weight: i64,
}

/// A parsed source file and the number of unsupported rows it contained.
#[derive(Debug, Deserialize, Serialize)]
pub struct UserDictionaryImportBatch {
    pub entries: Vec<UserDictionaryTransferRow>,
    pub unsupported: u64,
}

/// Counts reported after importing permanent dictionary entries.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryImportReport {
    pub added: u64,
    pub frequency_updates: u64,
    pub duplicates: u64,
    pub unsupported: u64,
}

/// Returns the shared default [`EngineParameters`] instance so `Arc::ptr_eq`
/// fast paths succeed across crates.
pub fn default_engine_parameters() -> &'static std::sync::Arc<EngineParameters> {
    static DEFAULT: std::sync::LazyLock<std::sync::Arc<EngineParameters>> =
        std::sync::LazyLock::new(|| std::sync::Arc::new(EngineParameters::default()));
    &DEFAULT
}

#[macro_export]
macro_rules! measure_stage {
    ($timings:expr, $field:ident, $value:expr) => {{
        #[cfg(feature = "benchmark-timings")]
        let started = std::time::Instant::now();
        let value = $value;
        #[cfg(feature = "benchmark-timings")]
        {
            $timings.$field = $timings
                .$field
                .saturating_add(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        }
        value
    }};
}

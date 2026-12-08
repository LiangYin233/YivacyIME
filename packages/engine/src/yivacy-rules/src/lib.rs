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

pub use pinyin::PINYIN_RULES;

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

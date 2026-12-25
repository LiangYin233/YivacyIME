//! Shared `serde`-only, platform-neutral contracts and algorithm rules shared
//! across the portable engine, host services, IPC protocol, and TSF bridge.
//!
//! Keep tunable defaults in [`parameters`], language invariants in [`pinyin`],
//! ABI error codes in [`error`], and host-visible management/override DTOs in
//! [`user_data`], [`candidate_override`], and [`time`].

mod candidate_override;
mod error;
mod extensions;
pub mod key_codes;
mod key_mapping;
mod parameters;
pub mod pinyin;
mod time;
mod user_data;

pub use candidate_override::{
    CandidateAction, CandidateOverride, CandidateOverrideKind, CandidateOverridePage,
    CandidateOverrideRow,
};
pub use error::ErrorCode;
pub use extensions::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
pub use key_mapping::*;
pub use parameters::*;
pub use pinyin::{PINYIN_RULES, fuzzy_syllable_equivalents};
pub use time::LocalDateTime;
pub use user_data::{
    MergeCounts, Page, UserContextBigramPage, UserContextBigramRow, UserDataMergeReport,
    UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow,
    UserDictionarySort,
};

/// Returns the shared default [`EngineParameters`] instance so `Arc::ptr_eq`
/// fast paths succeed across crates.
pub fn default_engine_parameters() -> &'static std::sync::Arc<EngineParameters> {
    static DEFAULT: std::sync::LazyLock<std::sync::Arc<EngineParameters>> =
        std::sync::LazyLock::new(|| std::sync::Arc::new(EngineParameters::default()));
    &DEFAULT
}

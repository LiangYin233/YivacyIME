//! Shared `serde`-only, platform-neutral contracts, parameters, language rules,
//! session state values, learning events, and privacy-safe [`YivacyError`]
//! diagnostics shared across the portable engine, host services, IPC protocol,
//! and TSF bridge.

mod config;
mod error;
mod learning;
mod pinyin;
mod session;
mod time;

pub use config::{
    AbbreviationConfig, EngineParameters, ExtensionConfig, FuzzyPinyinConfig, LearningParameters,
    OctagramParameters, OpenCcProfile, PinyinParameters, RerankerParameters,
    default_engine_parameters,
};
pub use error::{
    DictImageError, ErrorCode, ErrorDetail, IoErrorKind, OctagramError, RerankerError,
    ResourceKind, UserStoreError, YivacyError,
};
pub use learning::{
    CandidateOverrideKind, CandidateOverridePage, CandidateOverrideRow, LearnedWord,
    LearnedWordGroup, LearningEvent, LearningToken, MAX_ENTRY_CODE_BYTES, MergeCounts, Page,
    PhraseLearningMode, SHORT_PHRASE_PROMOTION_MAX_CHARS, UserContextBigramPage,
    UserContextBigramRow, UserDataMergeReport, UserDictionaryClearScope, UserDictionaryLayer,
    UserDictionaryPage, UserDictionaryRow, UserDictionarySort, authoritative_reading,
    candidate_override_code, learning_phrase_code, override_reading, valid_entry_code,
    valid_reading, with_candidate_code,
};
pub use pinyin::{PINYIN_RULES, PinyinRuleSet, fuzzy_syllable_equivalents};
pub use session::{
    Action, Candidate, CandidateAction, CandidateActionOutcome, CandidateAttribute,
    CandidateMetadata, CandidateSource, CommitResult, MAX_COMMIT_UTF16, MAX_ENTRY_CHARS,
    MAX_PREEDIT_UTF16, Q16_SCORE_UNIT, SegmentKind, SharedResourceBytes, Snapshot, SnapshotStatus,
    TeardownPolicy, is_cancelled, is_single_candidate_char, is_valid_entry_text, retain_top_sorted,
    single_candidate_char, text_unit_len,
};
pub use time::LocalDateTime;

#[cfg(test)]
pub(crate) mod tests;

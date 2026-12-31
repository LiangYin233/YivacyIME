//! Local user learning storage and in-memory ranking overlay.
//!
//! Pure-memory ranking types ([`UserOverlay`], [`LearnedWordIndex`],
//! [`LearningSink`]) compile without SQLite. Enabling the default `storage`
//! feature adds [`LearningStore`], which admits events into a bounded
//! in-memory queue without waiting for SQLite while a single writer thread
//! owns SQLite and enables WAL.

mod data;
mod learned_index;
#[cfg(feature = "storage")]
mod learning_store;
#[cfg(feature = "storage")]
mod merge;
mod overlay;
mod policy;
#[cfg(feature = "storage")]
mod storage;
#[cfg(feature = "storage")]
mod writer;

use std::sync::Arc;
pub use yivacy_types::{
    CandidateOverrideKind, CandidateOverridePage, CandidateOverrideRow, ErrorCode, LearningEvent,
    LearningToken, MergeCounts, PhraseLearningMode, UserContextBigramPage, UserContextBigramRow,
    UserDataMergeReport, YivacyError,
};

pub use data::{
    UserContextBigram, UserDataEntry, UserDataExport, UserDictionaryClearScope,
    UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow, UserDictionarySort,
};
pub use learned_index::LearnedWordIndex;
#[cfg(feature = "storage")]
pub use learning_store::{LearningStore, QueueStats};
pub use overlay::{UserOverlay, lookup_candidate_override};
#[doc(hidden)]
pub use policy::learning_defaults;

/// Thread-safe, non-blocking consumer for successful commit events.
pub trait LearningSink: Send + Sync {
    fn record(&self, event: LearningEvent) -> bool;

    /// Returns the current immutable in-memory overlay snapshot for a refresh.
    fn context_score_snapshot(&self) -> Option<Arc<UserOverlay>> {
        None
    }

    /// Records or replaces the override stored for one canonical reading and text.
    fn set_candidate_override(
        &self,
        _code: &str,
        _text: &str,
        _kind: CandidateOverrideKind,
    ) -> Result<(), YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Removes the override stored for one canonical reading and text.
    fn clear_candidate_override(&self, _code: &str, _text: &str) -> Result<(), YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Removes the permanent user dictionary entry for one canonical reading and text.
    fn delete_user_entry(&self, _code: &str, _text: &str) -> Result<u64, YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }

    /// Changes the stored usage count of one canonical reading and text by `delta`.
    ///
    /// `permanent` selects the permanent user dictionary layer; otherwise the
    /// dynamic frequency layer is adjusted.
    fn adjust_candidate_count(
        &self,
        _code: &str,
        _text: &str,
        _permanent: bool,
        _delta: i64,
    ) -> Result<(), YivacyError> {
        Err(YivacyError::new(ErrorCode::UnsupportedPack))
    }
}

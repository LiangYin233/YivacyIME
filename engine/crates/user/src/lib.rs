//! Local user learning storage.
//!
//! The input hot path admits events into a bounded in-memory queue without
//! waiting for SQLite. A single writer thread owns SQLite and enables WAL;
//! uncommitted preedit text never enters this crate. During a write failure,
//! accepted events retry in FIFO order while the store runs; controls that need
//! a flush return an I/O error while events remain pending, and shutdown may
//! leave those events unpersisted.

mod data;
mod learned_index;
mod learning_store;
mod merge;
mod overlay;
mod policy;
mod storage;
mod writer;

pub use yivacy_types::{LearningEvent, LearningToken, PhraseLearningMode};

pub use data::{
    UserContextBigram, UserDataEntry, UserDataExport, UserDictionaryClearScope,
    UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow, UserDictionarySort,
};
pub use learning_store::{LearningStore, QueueStats};
pub use overlay::UserOverlay;
#[doc(hidden)]
pub use policy::learning_defaults;
pub use yivacy_rules::{
    CandidateOverride, CandidateOverrideKind, CandidateOverridePage, CandidateOverrideRow,
};
pub use yivacy_rules::{
    MergeCounts, UserContextBigramPage, UserContextBigramRow, UserDataMergeReport,
};

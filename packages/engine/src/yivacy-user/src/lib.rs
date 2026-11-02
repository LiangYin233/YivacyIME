//! Local user learning storage.
//!
//! The input hot path admits events into a bounded in-memory queue without
//! waiting for SQLite. A single writer thread owns SQLite and enables WAL;
//! uncommitted preedit text never enters this crate. During a write failure,
//! accepted events retry in FIFO order while the store runs; controls that need
//! a flush return an I/O error while events remain pending, and shutdown may
//! leave those events unpersisted.

mod context;
mod data;
mod learning_store;
mod merge;
mod overlay;
mod writer;

mod storage;
pub use yivacy_types::{LearningEvent, LearningToken};

pub use data::{
    UserContextBigram, UserContextUnigram, UserDataEntry, UserDataExport, UserDictionaryClearScope,
    UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow,
};
pub use learning_store::{LearningSinkAdapter, LearningStore, QueueStats};
pub use merge::{MergeCounts, UserDataMergeReport};
pub use overlay::UserOverlay;

#[cfg(test)]
mod tests;

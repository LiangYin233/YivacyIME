//! Portable, embeddable Yivacy input-method core.
//!
//! The core owns immutable dictionary-backed engine state and creates one
//! mutable [`Session`] per input context. It has no transport, filesystem,
//! process, or platform responsibilities; hosts load data and adapt snapshots
//! to their own UI or wire protocol.

pub use yivacy_runtime::{Engine, Session};
pub use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, KeyStroke,
    LearningEvent, LearningSink, Modifiers, Segment, SegmentKind, Snapshot, SnapshotStatus,
    YivacyError,
};

#[cfg(test)]
mod tests;

//! User candidate override and action contracts shared across engine, host, and IPC.

use crate::user_data::Page;
use serde::{Deserialize, Serialize};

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
pub type CandidateOverridePage = Page<CandidateOverrideRow>;

//! Candidate data and base ordering shared by recall, decoding, and final ranking.

use std::cmp::Ordering;
use yivacy_types::{Candidate, LearningToken};

/// How a candidate covers the current query, independent of display annotations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CandidateMatchKind {
    FullSpelling,
    Abbreviation,
    PrefixCompletion,
    PartialSelection,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RankedEntry {
    pub(crate) candidate: Candidate,
    pub(crate) key_id: Option<u32>,
    pub(crate) match_kind: CandidateMatchKind,
    pub(crate) token_path: Vec<LearningToken>,
    pub(crate) uses_penalized_embedded_literal: bool,
    pub(crate) has_reservable_embedded_ascii: bool,
    pub(crate) is_prefix_completion: bool,
    /// Recalled from an abbreviated word followed by fully spelled words.
    pub(crate) mixed_spelling: bool,
    /// Emitted in the round-robin pass over the best path’s single forks.
    pub(crate) beam_fork: bool,
}

impl RankedEntry {
    pub(crate) fn recalled(
        candidate: Candidate,
        key_id: Option<u32>,
        match_kind: CandidateMatchKind,
    ) -> Self {
        Self {
            candidate,
            key_id,
            match_kind,
            token_path: Vec::new(),
            uses_penalized_embedded_literal: false,
            has_reservable_embedded_ascii: false,
            is_prefix_completion: false,
            mixed_spelling: false,
            beam_fork: false,
        }
    }

    pub(crate) fn decoded(
        candidate: Candidate,
        match_kind: CandidateMatchKind,
        token_path: Vec<LearningToken>,
        uses_penalized_embedded_literal: bool,
        has_reservable_embedded_ascii: bool,
    ) -> Self {
        Self {
            candidate,
            key_id: None,
            match_kind,
            token_path,
            uses_penalized_embedded_literal,
            has_reservable_embedded_ascii,
            is_prefix_completion: false,
            mixed_spelling: false,
            beam_fork: false,
        }
    }

    pub(crate) fn token_path_opt(&self) -> Option<&[LearningToken]> {
        (!self.token_path.is_empty()).then_some(self.token_path.as_slice())
    }
}

/// Orders candidates by descending score, then by the shared tie-breakers.
pub(crate) fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| left.code.chars().count().cmp(&right.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.attributes.cmp(&right.attributes))
}

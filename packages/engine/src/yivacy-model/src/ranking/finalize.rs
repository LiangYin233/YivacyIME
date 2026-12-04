//! Final projection and learning-path resolution for the ranked batch.

use super::{CandidateRanker, RankedEntry};
use rustc_hash::FxHashSet as HashSet;
use std::sync::atomic::AtomicBool;
use yivacy_types::{
    is_cancelled, Candidate, CandidateSource, LearningToken, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

/// One candidate with the learning data resolved for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefreshedCandidate {
    /// The display text and score this candidate is ranked by.
    pub candidate: Candidate,
    /// The dictionary text before text projection.
    pub canonical_text: String,
    pub token_path: Vec<LearningToken>,
}

/// Host projection applied to dictionary text before display.
pub trait CandidateTextProjection {
    fn project(&self, text: &str) -> String;

    fn is_identity(&self) -> bool {
        false
    }
}

impl<'a> CandidateRanker<'a> {
    pub(super) fn resolve_final_candidates(
        &self,
        ranked: Vec<RankedEntry>,
        projection: &dyn CandidateTextProjection,
        prior_utf16_len: usize,
        code: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<RefreshedCandidate>> {
        let mut final_candidates = Vec::with_capacity(ranked.len());
        let identity_projection = projection.is_identity();
        let mut displayed = (!identity_projection)
            .then(|| HashSet::with_capacity_and_hasher(ranked.len(), Default::default()));
        for mut entry in ranked {
            if is_cancelled(cancellation) {
                return None;
            }
            let canonical_text =
                if entry.candidate.source == CandidateSource::Dictionary && !identity_projection {
                    let projected = projection.project(&entry.candidate.text);
                    entry.candidate.annotation = entry
                        .candidate
                        .annotation
                        .map(|annotation| projection.project(&annotation));
                    std::mem::replace(&mut entry.candidate.text, projected)
                } else {
                    entry.candidate.text.clone()
                };
            let consumed = usize::from(entry.candidate.consumed_code_len);
            let display_utf16 = prior_utf16_len + entry.candidate.text.encode_utf16().count();
            let within_limit = if consumed == self.input_code_len {
                display_utf16 <= MAX_COMMIT_UTF16
            } else {
                display_utf16
                    + code
                        .chars()
                        .skip(consumed)
                        .map(char::len_utf16)
                        .sum::<usize>()
                    <= MAX_PREEDIT_UTF16
            };
            if !within_limit
                || displayed.as_mut().is_some_and(|seen| {
                    !seen.insert((
                        entry.candidate.consumed_code_len,
                        entry.candidate.text.clone(),
                    ))
                })
            {
                continue;
            }
            let token_path =
                self.resolve_candidate_token_path(&entry, &canonical_text, cancellation)?;
            final_candidates.push(RefreshedCandidate {
                candidate: entry.candidate,
                canonical_text,
                token_path,
            });
        }
        Some(final_candidates)
    }

    fn resolve_candidate_token_path(
        &self,
        entry: &RankedEntry,
        canonical_text: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if is_cancelled(cancellation) {
            return None;
        }
        if entry.candidate.is_correction() || entry.candidate.source != CandidateSource::Dictionary
        {
            return Some(Vec::new());
        }
        if !entry.token_path.is_empty() {
            return Some(entry.token_path.clone());
        }
        let lookup_code = entry
            .lookup_code
            .as_deref()
            .unwrap_or(entry.candidate.code.as_str());
        let reading = match entry.key_id {
            Some(key_id) if self.dictionary.key_is_authoritative(key_id) => self
                .dictionary
                .key_syllables(key_id)
                .map(str::to_owned)
                .collect(),
            Some(_) => vec![lookup_code.to_owned()],
            None => Vec::new(),
        };
        Some(vec![LearningToken {
            code: lookup_code.to_owned(),
            text: canonical_text.to_owned(),
            reading,
        }])
    }
}

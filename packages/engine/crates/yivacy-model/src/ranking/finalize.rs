//! Blocked-candidate pruning, final projection, and learning-path resolution.

use super::CandidateRanker;
use crate::entry::RankedEntry;
use rustc_hash::{FxHashMap, FxHashSet as HashSet};
use std::sync::atomic::AtomicBool;
use yivacy_rules::CandidateOverrideKind;
use yivacy_types::{
    is_cancelled, lookup_candidate_override, Candidate, CandidateMetadata, CandidateSource,
    LearningToken, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

impl<'a> CandidateRanker<'a> {
    /// Filters normalized candidate keys before blocked entries can consume bucket quotas.
    pub(super) fn retain_unblocked(
        &self,
        entries: Vec<RankedEntry>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<RankedEntry>> {
        let Some(snapshot) = self.scoring.user_context else {
            return Some(entries);
        };
        let mut retained = Vec::with_capacity(entries.len());
        for mut entry in entries {
            self.ensure_token_path(&mut entry, None, cancellation)?;
            if lookup_candidate_override(
                snapshot,
                &entry.candidate.code,
                &entry.candidate.text,
                &entry.token_path,
            )
            .is_some_and(|(_, stored)| stored.kind == CandidateOverrideKind::Blocked)
            {
                #[cfg(feature = "evaluation-diagnostics")]
                super::diagnostics::drop_entry(&entry, "blocked_override");
                continue;
            }
            retained.push(entry);
        }
        Some(retained)
    }

    pub(super) fn resolve_final_candidates(
        &self,
        ranked: Vec<RankedEntry>,
        projection: Option<&dyn Fn(&str) -> String>,
        prior_utf16_len: usize,
        code: &str,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<(Candidate, CandidateMetadata)>> {
        let mut final_candidates = Vec::with_capacity(ranked.len());
        let mut remaining_lengths = FxHashMap::default();
        let mut displayed = projection
            .is_some()
            .then(|| HashSet::with_capacity_and_hasher(ranked.len(), Default::default()));
        for mut entry in ranked {
            if is_cancelled(cancellation) {
                return None;
            }
            let canonical_text = match (entry.candidate.source, projection) {
                (CandidateSource::Dictionary, Some(project)) => {
                    let projected = project(&entry.candidate.text);
                    entry.candidate.annotation = entry
                        .candidate
                        .annotation
                        .map(|annotation| project(&annotation));
                    std::mem::replace(&mut entry.candidate.text, projected)
                }
                _ => entry.candidate.text.clone(),
            };
            let consumed = usize::from(entry.candidate.consumed_code_len);
            let display_utf16 = prior_utf16_len + entry.candidate.text.encode_utf16().count();
            let within_limit = if consumed == self.input_code_len {
                display_utf16 <= MAX_COMMIT_UTF16
            } else {
                let remaining = remaining_lengths.entry(consumed).or_insert_with(|| {
                    code.chars()
                        .skip(consumed)
                        .map(char::len_utf16)
                        .sum::<usize>()
                });
                display_utf16 + *remaining <= MAX_PREEDIT_UTF16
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
            #[cfg(feature = "evaluation-diagnostics")]
            self.record_structure(&entry);
            self.ensure_token_path(&mut entry, Some(&canonical_text), cancellation)?;
            let token_path = std::mem::take(&mut entry.token_path);
            final_candidates.push((
                entry.candidate,
                CandidateMetadata {
                    canonical_text,
                    token_path,
                },
            ));
        }
        Some(final_candidates)
    }

    pub(super) fn ensure_token_path(
        &self,
        entry: &mut RankedEntry,
        canonical_text: Option<&str>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        if is_cancelled(cancellation) {
            return None;
        }
        if entry.candidate.is_correction() || entry.candidate.source != CandidateSource::Dictionary
        {
            entry.token_path.clear();
            return Some(());
        }
        if !entry.token_path.is_empty() {
            return Some(());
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
        entry.token_path.push(LearningToken {
            code: lookup_code.to_owned(),
            text: canonical_text.unwrap_or(&entry.candidate.text).to_owned(),
            reading,
        });
        Some(())
    }
}

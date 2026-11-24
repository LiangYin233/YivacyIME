//! Commit and partial candidate selection transitions for [`Session`].

use super::input::InputBuffer;
use super::{CandidateRefresh, CompositionMode, PartialSelection, Session};
use crate::candidates::{default_commit_candidate, take_candidate_id, CandidateLearning};
use yivacy_types::{
    Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, LearningEvent,
    LearningToken, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

pub(super) enum CommitSelection<'a> {
    Candidate(&'a Candidate),
    RawInput,
    SelectedText,
}

struct CommitComposition<'a> {
    input: &'a InputBuffer,
    selected_text: &'a str,
    selected_code: &'a str,
    selection_history: &'a [PartialSelection],
}

struct PreparedCommit {
    commit: CommitResult,
    gram_text: String,
    next_candidate_id: u32,
    learning_event: Option<LearningEvent>,
}

fn is_correction_candidate(candidate: &Candidate) -> bool {
    candidate.source == CandidateSource::Dictionary && candidate.is_correction()
}

impl Session {
    fn commit_composition(&self) -> CommitComposition<'_> {
        CommitComposition {
            input: &self.input,
            selected_text: &self.selected_text,
            selected_code: &self.selected_code,
            selection_history: &self.selection_history,
        }
    }

    pub(super) fn commit_default_candidate(
        &mut self,
        mode: CompositionMode,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let prepared = self.prepare_default_commit(
            &self.commit_composition(),
            mode,
            &self.snapshot.candidates,
            &self.candidate_learning,
        )?;
        self.finish_commit(prepared, suffix)
    }

    fn prepare_default_commit(
        &self,
        composition: &CommitComposition<'_>,
        mode: CompositionMode,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        if composition.input.is_empty() && composition.selected_text.is_empty() {
            return Err(YivacyError::new(ErrorCode::NoComposition));
        }
        let candidate = if mode.is_extension() {
            candidates.first()
        } else {
            default_commit_candidate(candidates, composition.input.len())
        };
        let selection = if let Some(candidate) = candidate {
            CommitSelection::Candidate(candidate)
        } else if composition.input.is_empty() {
            CommitSelection::SelectedText
        } else {
            CommitSelection::RawInput
        };
        self.prepare_commit(composition, selection, candidates, learning)
    }

    pub(super) fn commit_selection(
        &mut self,
        selection: CommitSelection<'_>,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let prepared = self.prepare_commit(
            &self.commit_composition(),
            selection,
            &self.snapshot.candidates,
            &self.candidate_learning,
        )?;
        self.finish_commit(prepared, suffix)
    }

    pub(super) fn commit_literal_text(
        &mut self,
        text: String,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        if text.is_empty() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let mut next_candidate_id = self.candidate_learning.next_id();
        let prepared = PreparedCommit {
            commit: CommitResult {
                text,
                source: CandidateSource::Fallback,
                candidate_id: take_candidate_id(&mut next_candidate_id)?,
            },
            gram_text: String::new(),
            next_candidate_id,
            learning_event: None,
        };
        self.finish_commit(prepared, suffix)
    }

    fn prepare_commit(
        &self,
        composition: &CommitComposition<'_>,
        selection: CommitSelection<'_>,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        let mut next_candidate_id = learning.next_id();
        let mut canonical_text: String = composition
            .selection_history
            .iter()
            .map(|step| step.canonical_text.as_str())
            .collect();
        let mut selection_signals: Vec<_> = composition
            .selection_history
            .iter()
            .map(|step| step.selection_signal)
            .collect();
        let mut skip_learning = composition
            .selection_history
            .iter()
            .any(|step| !step.learnable);
        let mut is_correction = composition
            .selection_history
            .iter()
            .any(|step| step.is_correction);
        let mut trailing_tokens: &[LearningToken] = &[];
        let mut permanent_learning = !composition.selection_history.is_empty();
        let commit = match selection {
            CommitSelection::Candidate(candidate) => {
                let (metadata, signal) = learning.selection_learning(
                    candidates,
                    candidate.id,
                    composition.input.len(),
                )?;
                selection_signals.push(signal);
                match metadata {
                    Some(metadata) => {
                        canonical_text.push_str(&metadata.canonical_text);
                        is_correction |= is_correction_candidate(candidate);
                        trailing_tokens = &metadata.token_path;
                    }
                    None if candidate.source == CandidateSource::Generated
                        && !self.mode.is_extension()
                        && composition.selection_history.is_empty() =>
                    {
                        canonical_text.push_str(&candidate.text);
                        permanent_learning = false;
                    }
                    None => skip_learning = true,
                }
                CommitResult {
                    text: format!("{}{}", composition.selected_text, candidate.text),
                    source: candidate.source,
                    candidate_id: candidate.id,
                }
            }
            CommitSelection::SelectedText => {
                let last = composition
                    .selection_history
                    .last()
                    .expect("selected text has selection history");
                CommitResult {
                    text: composition.selected_text.to_owned(),
                    source: last.source,
                    candidate_id: last.candidate_id,
                }
            }
            CommitSelection::RawInput => {
                let code = composition.input.as_string();
                canonical_text.push_str(&code);
                CommitResult {
                    text: format!("{}{}", composition.selected_text, code),
                    source: CandidateSource::Fallback,
                    candidate_id: take_candidate_id(&mut next_candidate_id)?,
                }
            }
        };
        let learning_event =
            if !skip_learning && !is_correction && self.engine.learning_sink.is_some() {
                let token_path = composition
                    .selection_history
                    .iter()
                    .flat_map(|step| step.token_path.iter().cloned())
                    .chain(trailing_tokens.iter().cloned())
                    .collect();
                let code = format!(
                    "{}{}",
                    composition.selected_code,
                    composition.input.as_string()
                )
                .to_ascii_lowercase();
                Some(LearningEvent {
                    code,
                    text: canonical_text.clone(),
                    source: commit.source,
                    token_path,
                    selection_signals,
                    permanent: permanent_learning,
                })
            } else {
                None
            };
        let gram_text = if commit.source == CandidateSource::Dictionary {
            canonical_text
        } else {
            String::new()
        };
        Ok(PreparedCommit {
            commit,
            gram_text,
            next_candidate_id,
            learning_event,
        })
    }

    fn finish_commit(
        &mut self,
        mut prepared: PreparedCommit,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        if prepared.commit.text.encode_utf16().count() + suffix.encode_utf16().count()
            > MAX_COMMIT_UTF16
        {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        prepared.commit.text.push_str(suffix);
        self.input.clear();
        self.selected_text.clear();
        self.selected_code.clear();
        self.selection_history.clear();
        self.mode = CompositionMode::Normal;
        self.input_changed();
        self.record_committed_gram_context(prepared.commit.source, &prepared.gram_text, suffix);
        let result = self.publish_cleared(
            Some(prepared.next_candidate_id),
            true,
            true,
            Some(SnapshotStatus::Idle),
            Some(prepared.commit),
        );
        if let (Some(sink), Some(event)) = (
            self.engine.learning_sink.as_deref(),
            prepared.learning_event,
        ) {
            let _ = sink.record(event);
        }
        Ok(result)
    }

    /// Selects a candidate when present; partial spans stay composing and full spans commit.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread, if candidates are
    /// stale or out of range, or if committing exceeds output limits.
    pub fn commit_candidate(&mut self, candidate_id: u32) -> Result<HandleResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, CandidateRefresh::Immediate, None)
    }

    /// Applies selection immediately and leaves suffix candidates for the query worker.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread, if candidates are
    /// stale or out of range, or if preedit/commit length limits are exceeded.
    pub fn select_candidate_deferred(
        &mut self,
        candidate_id: u32,
    ) -> Result<HandleResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, CandidateRefresh::Deferred, None)
    }

    /// Commits a candidate or its locked prefix plus synchronously resolved remainder with `suffix`.
    pub(super) fn commit_candidate_with_suffix(
        &mut self,
        candidate_id: u32,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let refresh = if suffix.is_empty() {
            CandidateRefresh::Deferred
        } else {
            CandidateRefresh::Immediate
        };
        self.commit_candidate_with_refresh(candidate_id, refresh, Some(suffix))
    }

    fn commit_candidate_with_refresh(
        &mut self,
        candidate_id: u32,
        refresh: CandidateRefresh,
        commit_suffix: Option<&str>,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        let candidate = self
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let remaining_len = self.input.len();
        let consumed_len = usize::from(candidate.consumed_code_len);
        if consumed_len == 0 || consumed_len > remaining_len {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }

        if consumed_len == remaining_len {
            let prepared = self.prepare_commit(
                &self.commit_composition(),
                CommitSelection::Candidate(candidate),
                &self.snapshot.candidates,
                &self.candidate_learning,
            )?;
            return self.finish_commit(prepared, commit_suffix.unwrap_or(""));
        }

        let (candidate_metadata, selection_signal) = self.candidate_learning.selection_learning(
            &self.snapshot.candidates,
            candidate.id,
            remaining_len,
        )?;
        let mut draft_input = self.input.clone();
        let consumed_code = draft_input
            .consume_prefix(consumed_len)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        if self.selected_text.encode_utf16().count()
            + candidate.text.encode_utf16().count()
            + draft_input.utf16_len()
            > MAX_PREEDIT_UTF16
        {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        let mut selected_text = self.selected_text.clone();
        selected_text.push_str(&candidate.text);
        let mut selected_code = self.selected_code.clone();
        selected_code.push_str(&consumed_code);
        let mut selection_history = self.selection_history.clone();
        let (canonical_text, token_path, learnable) = match candidate_metadata {
            Some(meta) => (meta.canonical_text.clone(), meta.token_path.clone(), true),
            None => (candidate.text.clone(), Vec::new(), false),
        };
        selection_history.push(PartialSelection {
            canonical_text,
            rendered_text: candidate.text.clone(),
            code: consumed_code,
            source: candidate.source,
            candidate_id: candidate.id,
            token_path,
            learnable,
            selection_signal,
            is_correction: is_correction_candidate(candidate),
        });
        let computation = match refresh {
            CandidateRefresh::Immediate => {
                Some(self.compute_candidates_for(draft_input.as_string(), &selection_history)?)
            }
            CandidateRefresh::Deferred => None,
        };
        if let Some(suffix) = commit_suffix.filter(|suffix| !suffix.is_empty()) {
            let computation = computation.expect("immediate candidate query computed");
            #[cfg(feature = "benchmark-timings")]
            let timings = computation.batch.timings;
            let draft = CommitComposition {
                input: &draft_input,
                selected_text: &selected_text,
                selected_code: &selected_code,
                selection_history: &selection_history,
            };
            let prepared = self.prepare_default_commit(
                &draft,
                CompositionMode::Normal,
                &computation.batch.candidates,
                &computation.batch.learning,
            )?;
            let result = self.finish_commit(prepared, suffix)?;
            #[cfg(feature = "benchmark-timings")]
            {
                self.last_candidate_timings = timings;
            }
            return Ok(result);
        }
        self.set_composition(
            draft_input,
            selected_text,
            selected_code,
            selection_history,
            CompositionMode::Normal,
        );
        if let Some(result) = computation {
            return Ok(self.publish_computation(result, Some(SnapshotStatus::CandidateVisible)));
        }
        Ok(self.publish_cleared(
            None,
            false,
            false,
            Some(SnapshotStatus::CandidateVisible),
            None,
        ))
    }
}

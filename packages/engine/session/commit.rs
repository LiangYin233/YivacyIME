//! Commit and partial candidate selection transitions for [`Session`].

use super::{BatchTransition, CandidateRefresh, CompositionMode, PartialSelection, Session};
use crate::candidates::{
    default_commit_candidate, take_candidate_id, CandidateComputation, CandidateLearning,
    LearningPolicy,
};
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, CommitResult, ErrorCode, HandleResult,
    LearningEvent, LearningToken, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

pub(super) enum CommitSelection<'a> {
    Candidate(&'a Candidate),
    RawInput,
    SelectedText,
    LiteralText(String),
}

struct PreparedCommit {
    commit: CommitResult,
    gram_text: String,
    next_candidate_id: u32,
    learning_event: Option<LearningEvent>,
}

fn is_correction_candidate(candidate: &Candidate) -> bool {
    candidate.source == CandidateSource::Dictionary
        && candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
}

impl Session {
    pub(super) fn commit_default_candidate(
        &mut self,
        mode: CompositionMode,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let prepared =
            self.prepare_default_commit(mode, &self.snapshot.candidates, &self.candidate_learning)?;
        self.finish_commit(prepared, suffix)
    }

    fn prepare_default_commit(
        &self,
        mode: CompositionMode,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        if self.input.is_empty() && self.selected_text.is_empty() {
            return Err(YivacyError::new(ErrorCode::NoComposition));
        }
        let candidate = if mode.is_extension() {
            candidates.first()
        } else {
            default_commit_candidate(candidates, self.input.len())
        };
        let selection = if let Some(candidate) = candidate {
            CommitSelection::Candidate(candidate)
        } else if self.input.is_empty() {
            CommitSelection::SelectedText
        } else {
            CommitSelection::RawInput
        };
        self.prepare_commit(selection, candidates, learning)
    }

    pub(super) fn commit_computed_candidates(
        &mut self,
        computation: CandidateComputation,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        if self.mode.is_extension() && computation.batch.candidates.is_empty() {
            return Ok(self.publish_computation(computation, None));
        }
        let prepared = self.prepare_default_commit(
            self.mode,
            &computation.batch.candidates,
            &computation.batch.learning,
        )?;
        #[cfg(feature = "benchmark-timings")]
        let timings = computation.batch.timings;
        let result = self.finish_commit(prepared, suffix)?;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = timings;
        }
        Ok(result)
    }

    pub(super) fn commit_selection(
        &mut self,
        selection: CommitSelection<'_>,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let prepared = self.prepare_commit(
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
        self.commit_selection(CommitSelection::LiteralText(text), suffix)
    }

    fn prepare_commit(
        &self,
        selection: CommitSelection<'_>,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        let mut next_candidate_id = learning.next_id();
        let mut canonical_text: String = self
            .selection_history
            .iter()
            .map(|step| step.canonical_text.as_str())
            .collect();
        let mut selection_signals: Vec<_> = self
            .selection_history
            .iter()
            .map(|step| step.selection_signal)
            .collect();
        let mut skip_learning = self
            .selection_history
            .iter()
            .any(|step| step.learning_policy == LearningPolicy::Skip);
        let mut is_correction = self.selection_history.iter().any(|step| step.is_correction);
        let mut trailing_tokens: &[LearningToken] = &[];
        let commit = match selection {
            CommitSelection::Candidate(candidate) => {
                let (metadata, signal) =
                    learning.selection_learning(candidates, candidate.id, self.input.len())?;
                selection_signals.push(signal);
                skip_learning |= metadata.learning_policy == LearningPolicy::Skip;
                canonical_text.push_str(&metadata.canonical_text);
                is_correction |= is_correction_candidate(candidate);
                trailing_tokens = &metadata.token_path;
                CommitResult {
                    text: format!("{}{}", self.selected_text, candidate.text),
                    source: candidate.source,
                    candidate_id: candidate.id,
                }
            }
            CommitSelection::SelectedText => {
                let last = self
                    .selection_history
                    .last()
                    .expect("selected text has selection history");
                CommitResult {
                    text: self.selected_text.clone(),
                    source: last.source,
                    candidate_id: last.candidate_id,
                }
            }
            CommitSelection::RawInput => {
                let code = self.input.as_string();
                canonical_text.push_str(&code);
                CommitResult {
                    text: format!("{}{}", self.selected_text, code),
                    source: CandidateSource::Fallback,
                    candidate_id: take_candidate_id(&mut next_candidate_id)?,
                }
            }
            CommitSelection::LiteralText(text) => {
                skip_learning = true;
                CommitResult {
                    text,
                    source: CandidateSource::Fallback,
                    candidate_id: take_candidate_id(&mut next_candidate_id)?,
                }
            }
        };
        let learning_event =
            if !skip_learning && !is_correction && self.engine.learning_sink.is_some() {
                let token_path = self
                    .selection_history
                    .iter()
                    .flat_map(|step| step.token_path.iter().cloned())
                    .chain(trailing_tokens.iter().cloned())
                    .collect();
                let code = format!("{}{}", self.selected_code, self.input.as_string());
                Some(LearningEvent {
                    code,
                    text: canonical_text.clone(),
                    source: commit.source,
                    token_path,
                    selection_signals,
                    permanent: !self.selection_history.is_empty(),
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
        let result = self.publish(
            BatchTransition::Clear {
                next_candidate_id: Some(prepared.next_candidate_id),
                candidates_current: true,
                clear_analysis_cache: true,
            },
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
        self.commit_candidate_with_refresh(candidate_id, CandidateRefresh::Immediate, "")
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
        self.select_candidate_deferred_with_suffix(candidate_id, "")
    }

    /// Adds mapped text only when this selection commits the complete input.
    pub(super) fn select_candidate_deferred_with_suffix(
        &mut self,
        candidate_id: u32,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, CandidateRefresh::Deferred, suffix)
    }

    fn commit_candidate_with_refresh(
        &mut self,
        candidate_id: u32,
        refresh: CandidateRefresh,
        commit_suffix: &str,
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
                CommitSelection::Candidate(candidate),
                &self.snapshot.candidates,
                &self.candidate_learning,
            )?;
            return self.finish_commit(prepared, commit_suffix);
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
            + draft_input.as_string().encode_utf16().count()
            > MAX_PREEDIT_UTF16
        {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        let mut selected_text = self.selected_text.clone();
        selected_text.push_str(&candidate.text);
        let mut selected_code = self.selected_code.clone();
        selected_code.push_str(&consumed_code);
        let mut selection_history = self.selection_history.clone();
        selection_history.push(PartialSelection {
            canonical_text: candidate_metadata.canonical_text.clone(),
            rendered_text: candidate.text.clone(),
            code: consumed_code,
            source: candidate.source,
            candidate_id: candidate.id,
            token_path: candidate_metadata.token_path.clone(),
            learning_policy: candidate_metadata.learning_policy,
            selection_signal,
            is_correction: is_correction_candidate(candidate),
        });
        let computation = match refresh {
            CandidateRefresh::Immediate => {
                let input = self.candidate_input(draft_input.as_string(), &selection_history);
                Some(
                    self.engine
                        .compute(&input, None)?
                        .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?,
                )
            }
            CandidateRefresh::Deferred => None,
        };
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
        Ok(self.publish(
            BatchTransition::Clear {
                next_candidate_id: None,
                candidates_current: false,
                clear_analysis_cache: false,
            },
            Some(SnapshotStatus::CandidateVisible),
            None,
        ))
    }
}

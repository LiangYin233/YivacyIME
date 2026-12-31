//! Commit and partial candidate selection transitions for [`Session`].

use super::input::InputBuffer;
use super::{
    CandidateRefresh, ClearPublish, CommittedContext, CompositionMode, EditResult,
    PartialSelection, Session, collect_selected_code, collect_selected_text, selected_utf16_len,
};
use crate::candidates::{
    CandidateLearning, default_commit_candidate, first_selectable_candidate, take_candidate_id,
};
use std::sync::Arc;
use yivacy_extensions::EXTENSION_ENTRY;
use yivacy_rules::CandidateOverrideKind;
use yivacy_types::{
    Action, Candidate, CandidateAction, CandidateActionOutcome, CandidateAttribute,
    CandidateSource, CommitResult, ErrorCode, LearningEvent, LearningToken, MAX_COMMIT_UTF16,
    MAX_PREEDIT_UTF16, PhraseLearningMode, SnapshotStatus, YivacyError, candidate_override_code,
    lookup_candidate_override,
};

enum CommitSelection<'a> {
    Candidate(&'a Candidate),
    RawInput,
    SelectedText,
}

struct PreparedCommit {
    commit: CommitResult,
    gram_text: String,
    last_learning_word: Option<String>,
    next_candidate_id: u32,
    learning_event: Option<LearningEvent>,
}

fn is_correction_candidate(candidate: &Candidate) -> bool {
    candidate.source == CandidateSource::Dictionary && candidate.is_correction()
}

fn is_auto_learnable_phrase(
    canonical_text: &str,
    token_path: &[LearningToken],
    max_auto_learn_chars: u8,
) -> bool {
    if max_auto_learn_chars == 0
        || canonical_text.is_empty()
        || canonical_text.chars().count() > usize::from(max_auto_learn_chars)
    {
        return false;
    }
    if token_path.is_empty() || token_path.iter().any(|token| token.reading.is_empty()) {
        return false;
    }
    if canonical_text.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    if !canonical_text.chars().all(char::is_alphanumeric) {
        return false;
    }
    let fragmented_singles = token_path.len() >= 5
        && token_path
            .iter()
            .all(|token| yivacy_types::is_single_candidate_char(&token.text));
    !fragmented_singles
}

fn is_direct_selection_auto_learnable(
    canonical_text: &str,
    token_path: &[LearningToken],
    changed_default: bool,
) -> bool {
    changed_default
        && token_path.len() >= 2
        && (2..=yivacy_types::SHORT_PHRASE_PROMOTION_MAX_CHARS)
            .contains(&canonical_text.chars().count())
}

impl Session {
    /// Commit with current candidates, computing a stale batch directly into
    /// the commit draft. Only an empty extension needs to display that batch.
    ///
    /// # Errors
    /// Reports owner-thread, computation and commit errors.
    pub fn commit_current(&mut self) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.composing_with_stale_candidates() {
            return self.handle(Action::Commit);
        }
        let batch = self.compute_candidates_sync()?;
        if self.mode.is_extension() && batch.candidates.is_empty() {
            return Ok(self.publish_computation(batch, None));
        }
        if self.mode.is_selecting() {
            let selector = batch
                .learning
                .mode_option(batch.candidates[0].id)
                .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
            return self.apply_mode_option(selector);
        }
        let prepared = self.prepare_default(&batch.candidates, &batch.learning)?;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = batch.timings;
        }
        self.finish_commit(prepared, "")
    }

    /// Commit the displayed text without selecting a candidate.
    ///
    /// # Errors
    /// Returns an error for invalid thread, composition or commit bounds.
    pub fn commit_preedit(&mut self) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.is_composing() {
            return Err(YivacyError::new(ErrorCode::NoComposition));
        }
        let selection = if self.input.is_empty() {
            CommitSelection::SelectedText
        } else {
            CommitSelection::RawInput
        };
        self.commit_selection(selection, "")
    }

    /// Append punctuation or mapped text to the selected conversion in one commit.
    /// Resolve stale candidates for implicit selection. Explicit IDs must belong
    /// to the current batch. An empty extension produces no commit.
    ///
    /// # Errors
    /// Reports invalid selections, owner-thread, computation and commit failures.
    pub fn commit_with_suffix(
        &mut self,
        selected: Option<u32>,
        suffix: &str,
    ) -> Result<Option<EditResult>, YivacyError> {
        self.ensure_owner_thread()?;
        if selected.is_none() {
            self.refresh_if_stale()?;
        }
        let empty = self.snapshot.candidates.is_empty();
        if selected.is_none() && self.is_extension() && empty {
            return Ok(None);
        }
        let edit = match selected.or_else(|| self.first_selectable_id()) {
            Some(id) => self.commit_candidate_with_suffix(id, suffix)?,
            None => self.commit_default_candidate(suffix)?,
        };
        let changed = edit.snapshot.committed.is_some() || !empty;
        Ok(Some(edit.with_changed(changed)))
    }

    /// Insert a symbol after the current conversion, or apply decimal punctuation when idle.
    ///
    /// # Errors
    /// Reports the same errors as [`Self::commit_with_suffix`] and literal commits.
    pub fn input_symbol(
        &mut self,
        text: String,
        selected: Option<u32>,
        preceded_by_digit: bool,
    ) -> Result<Option<EditResult>, YivacyError> {
        if self.is_composing() {
            return self.commit_with_suffix(selected, &text);
        }
        let text = if preceded_by_digit {
            smart_digit_punctuation(text)
        } else {
            text
        };
        self.handle(Action::CommitText(text))
            .map(|edit| Some(edit.with_changed(false)))
    }

    pub(super) fn commit_default_candidate(
        &mut self,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        if self.mode.is_selecting() {
            let Some(candidate) = self.snapshot.candidates.first() else {
                return Ok(EditResult::new(self.shared_snapshot(), false));
            };
            return self.commit_mode_option(candidate.id, suffix);
        }
        if self.input.is_empty() && self.selection_history.is_empty() {
            return Err(YivacyError::new(ErrorCode::NoComposition));
        }
        let prepared = self.prepare_default(&self.snapshot.candidates, &self.candidate_learning)?;
        self.finish_commit(prepared, suffix)
    }

    fn prepare_default(
        &self,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        let candidate = if self.mode.is_extension() {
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
        self.prepare_commit(
            &self.input,
            &self.selection_history,
            selection,
            candidates,
            learning,
        )
    }

    fn commit_mode_option(
        &mut self,
        candidate_id: u32,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        let Some(selector) = self
            .candidate_learning
            .mode_option(candidate_id)
            .map(str::to_owned)
        else {
            return Ok(EditResult::new(self.shared_snapshot(), false));
        };
        if suffix.is_empty() {
            return self.apply_mode_option(&selector);
        }
        self.commit_literal_text(suffix.to_owned(), "")
    }

    /// Replaces the selector region with `selector` and enters the chosen mode.
    fn apply_mode_option(&mut self, selector: &str) -> Result<EditResult, YivacyError> {
        let Some(kind) = self.engine.extension_resources.selector_kind(selector) else {
            return Ok(EditResult::new(self.shared_snapshot(), false));
        };
        let prefix_len = EXTENSION_ENTRY.len();
        let raw_input = self.input.as_string();
        let prefix = raw_input.get(..prefix_len).unwrap_or(EXTENSION_ENTRY);
        let mut input = InputBuffer::default();
        input.apply(&Action::InsertText(format!("{prefix}{selector}")))?;
        self.set_composition(input, Vec::new(), CompositionMode::ExtensionMode { kind });
        let computation =
            self.compute_candidates_for(self.input.as_string(), &self.selection_history)?;
        Ok(self.publish_computation(computation, None))
    }

    fn commit_selection(
        &mut self,
        selection: CommitSelection<'_>,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        let prepared = self.prepare_commit(
            &self.input,
            &self.selection_history,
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
    ) -> Result<EditResult, YivacyError> {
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
            last_learning_word: None,
            next_candidate_id,
            learning_event: None,
        };
        self.finish_commit(prepared, suffix)
    }

    fn prepare_commit(
        &self,
        input: &InputBuffer,
        selection_history: &[PartialSelection],
        selection: CommitSelection<'_>,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        let mut next_candidate_id = learning.next_id();
        let selected_text = collect_selected_text(selection_history);
        let mut canonical_text: String = selection_history
            .iter()
            .map(|step| step.canonical_text.as_str())
            .collect();
        let mut changed_default = selection_history.iter().any(|step| step.changed_default);
        let mut skip_learning =
            !self.capabilities.learning || selection_history.iter().any(|step| !step.learnable);
        let mut is_correction = selection_history.iter().any(|step| step.is_correction);
        let mut trailing_tokens: &[LearningToken] = &[];
        let partial_selection = !selection_history.is_empty();
        let commit = match selection {
            CommitSelection::Candidate(candidate) => {
                let metadata = if candidate.source == CandidateSource::Dictionary {
                    let (metadata, step_changed_default) =
                        learning.selection_learning(candidates, candidate.id, input.len())?;
                    changed_default |= step_changed_default;
                    metadata
                } else {
                    None
                };
                match metadata {
                    Some(metadata) => {
                        canonical_text.push_str(&metadata.canonical_text);
                        is_correction |= is_correction_candidate(candidate);
                        trailing_tokens = &metadata.token_path;
                    }
                    None => skip_learning = true,
                }
                CommitResult {
                    text: format!("{selected_text}{}", candidate.text),
                    source: candidate.source,
                    candidate_id: candidate.id,
                }
            }
            CommitSelection::SelectedText => {
                let last = selection_history
                    .last()
                    .expect("selected text has selection history");
                CommitResult {
                    text: selected_text,
                    source: last.source,
                    candidate_id: last.candidate_id,
                }
            }
            CommitSelection::RawInput => {
                skip_learning = true;
                let code = input.as_string();
                canonical_text.push_str(&code);
                CommitResult {
                    text: format!("{selected_text}{code}"),
                    source: CandidateSource::Fallback,
                    candidate_id: take_candidate_id(&mut next_candidate_id)?,
                }
            }
        };
        let token_path: Vec<LearningToken> = if !skip_learning && !is_correction {
            selection_history
                .iter()
                .flat_map(|step| step.token_path.iter().cloned())
                .chain(trailing_tokens.iter().cloned())
                .collect()
        } else {
            Vec::new()
        };
        let last_learning_word = (commit.source == CandidateSource::Dictionary
            && !skip_learning
            && !is_correction
            && canonical_text
                .chars()
                .last()
                .is_some_and(char::is_alphanumeric))
        .then(|| {
            token_path
                .last()
                .map(|token| token.text.as_str())
                .filter(|word| !word.is_empty() && word.chars().all(char::is_alphanumeric))
                .map(str::to_owned)
        })
        .flatten();
        let learning_event = (!skip_learning && !is_correction)
            .then(|| {
                self.build_learning_event(
                    input,
                    selection_history,
                    partial_selection,
                    commit.source,
                    &canonical_text,
                    token_path,
                    changed_default,
                )
            })
            .flatten();
        let gram_text = if commit.source == CandidateSource::Dictionary {
            canonical_text
        } else {
            String::new()
        };
        Ok(PreparedCommit {
            commit,
            gram_text,
            last_learning_word,
            next_candidate_id,
            learning_event,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper builds a learning event from commit state fields"
    )]
    fn build_learning_event(
        &self,
        input: &InputBuffer,
        selection_history: &[PartialSelection],
        partial_selection: bool,
        source: CandidateSource,
        canonical_text: &str,
        token_path: Vec<LearningToken>,
        changed_default: bool,
    ) -> Option<LearningEvent> {
        let sink = self
            .engine
            .learning_sink
            .as_deref()
            .filter(|_| self.engine.parameters.learning.enabled)?;
        let mut code = collect_selected_code(selection_history);
        code.push_str(&input.as_string());
        code.make_ascii_lowercase();
        let phrase_code = candidate_override_code(&code, &token_path);
        let in_dictionary = self
            .engine
            .has_dictionary_entry(&phrase_code, canonical_text);
        let snapshot = sink.context_score_snapshot();
        let already_permanent = snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.is_permanent_phrase(&phrase_code, canonical_text));
        let already_learned = snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_learned_phrase(&phrase_code, canonical_text));
        let phrase_mode = if in_dictionary || already_permanent {
            Some(PhraseLearningMode::FrequencyOnly)
        } else if (partial_selection
            || already_learned
            || is_direct_selection_auto_learnable(canonical_text, &token_path, changed_default))
            && is_auto_learnable_phrase(
                canonical_text,
                &token_path,
                self.engine.parameters.learning.max_auto_learn_chars,
            )
        {
            Some(PhraseLearningMode::PromoteWhenMature)
        } else if !token_path.is_empty() {
            Some(PhraseLearningMode::ContextOnly)
        } else {
            None
        };
        phrase_mode.map(|phrase_mode| LearningEvent {
            code,
            text: canonical_text.to_owned(),
            source,
            token_path,
            changed_default,
            phrase_mode,
            previous_word: self.last_committed_learning_word.clone(),
        })
    }

    fn finish_commit(
        &mut self,
        mut prepared: PreparedCommit,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        if prepared.commit.text.encode_utf16().count() + suffix.encode_utf16().count()
            > MAX_COMMIT_UTF16
        {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        prepared.commit.text.push_str(suffix);
        self.input.clear();
        self.selection_history.clear();
        self.mode = CompositionMode::Normal;
        self.input_changed();
        self.record_committed_context(
            CommittedContext::Gram,
            prepared.commit.source,
            &prepared.gram_text,
            suffix,
        );
        self.record_committed_context(
            CommittedContext::Reranker,
            prepared.commit.source,
            &prepared.gram_text,
            suffix,
        );
        self.last_committed_learning_word = if self.capabilities.context && suffix.is_empty() {
            prepared.last_learning_word
        } else {
            None
        };
        let result = self.publish_cleared(ClearPublish {
            next_candidate_id: Some(prepared.next_candidate_id),
            candidates_current: true,
            clear_refresh_cache: true,
            status: Some(SnapshotStatus::Idle),
            committed: Some(prepared.commit),
        });
        if let (Some(sink), Some(event)) = (
            self.engine.learning_sink.as_deref(),
            prepared.learning_event,
        ) {
            let _ = sink.record(event);
        }
        Ok(EditResult::changed(result))
    }

    /// Applies one user action to the candidate identified by `candidate_id`.
    ///
    /// The override key is recomputed here from the candidate's decoded token
    /// path; callers never supply it. This never recomputes candidates, so the
    /// caller decides whether to follow up with [`Session::refresh_candidates`].
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread, if the
    /// candidate is stale, out of range, a correction, or carries no decoded metadata, or if
    /// the attached learning sink does not support the action.
    pub fn apply_candidate_action(
        &mut self,
        candidate_id: u32,
        action: CandidateAction,
    ) -> Result<CandidateActionOutcome, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.capabilities.learning {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        if !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        let candidate = self
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        if candidate.is_correction() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let metadata = self
            .candidate_learning
            .metadata(candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::InvalidInput))?;
        let code = candidate_override_code(&candidate.code, &metadata.token_path);
        let text = metadata.canonical_text.clone();
        let sink = self
            .engine
            .learning_sink
            .as_deref()
            .ok_or_else(|| YivacyError::new(ErrorCode::UnsupportedPack))?;
        let mut deleted_entries = 0;
        match action {
            CandidateAction::Block => {
                sink.set_candidate_override(&code, &text, CandidateOverrideKind::Blocked)?
            }
            CandidateAction::Pin => {
                let pinned = sink
                    .context_score_snapshot()
                    .and_then(|snapshot| {
                        lookup_candidate_override(
                            snapshot.as_ref(),
                            &candidate.code,
                            &text,
                            &metadata.token_path,
                        )
                    })
                    .filter(|(_, kind)| *kind == CandidateOverrideKind::Pinned);
                match pinned {
                    // Pinning an already pinned candidate toggles it back out.
                    Some((reading, _)) => sink.clear_candidate_override(&reading, &text)?,
                    None => {
                        sink.set_candidate_override(&code, &text, CandidateOverrideKind::Pinned)?
                    }
                }
            }
            CandidateAction::DeleteUserEntry => {
                if candidate.has_attribute(CandidateAttribute::User) {
                    deleted_entries = sink.delete_user_entry(&code, &text)?;
                }
            }
            CandidateAction::AdjustCount { delta } => {
                // A user dictionary word counts in the permanent layer; every
                // other candidate counts in the dynamic frequency layer.
                let permanent = candidate.has_attribute(CandidateAttribute::User);
                sink.adjust_candidate_count(&code, &text, permanent, delta)?
            }
        }
        // Results computed before the override must never replace the list.
        // Keep the displayed IDs actionable until the host requests a refresh.
        self.cancel_candidate_query();
        Ok(CandidateActionOutcome {
            code,
            text,
            deleted_entries,
        })
    }

    /// Selects a candidate when present; partial spans stay composing and full spans commit.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread, if candidates are
    /// stale or out of range, or if committing exceeds output limits.
    pub fn commit_candidate(&mut self, candidate_id: u32) -> Result<EditResult, YivacyError> {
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
    ) -> Result<EditResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, CandidateRefresh::Deferred, "")
    }

    /// Commits a candidate or its locked prefix plus synchronously resolved remainder with `suffix`.
    pub(super) fn commit_candidate_with_suffix(
        &mut self,
        candidate_id: u32,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, CandidateRefresh::Deferred, suffix)
    }

    fn commit_candidate_with_refresh(
        &mut self,
        candidate_id: u32,
        refresh: CandidateRefresh,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        if self.mode.is_selecting() {
            return self.commit_mode_option(candidate_id, suffix);
        }
        let snapshot = Arc::clone(&self.snapshot);
        let candidate = snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let consumed_len = checked_candidate_span(candidate, &self.input)?;
        if consumed_len == self.input.len() {
            return self.commit_selection(CommitSelection::Candidate(candidate), suffix);
        }

        let mut draft_input = self.input.clone();
        let mut selection_history = self.selection_history.clone();
        lock_candidate_prefix(
            &mut draft_input,
            &mut selection_history,
            candidate,
            consumed_len,
            &self.snapshot.candidates,
            &self.candidate_learning,
        )?;
        if !suffix.is_empty() {
            return self.commit_after_partial(draft_input, selection_history, suffix);
        }
        let computation = match refresh {
            CandidateRefresh::Immediate => {
                Some(self.compute_candidates_for(draft_input.as_string(), &selection_history)?)
            }
            CandidateRefresh::Deferred => None,
        };
        self.set_composition(draft_input, selection_history, CompositionMode::Normal);
        if let Some(result) = computation {
            return Ok(self.publish_computation(result, Some(SnapshotStatus::CandidateVisible)));
        }
        Ok(EditResult::changed(self.publish_cleared(ClearPublish {
            next_candidate_id: None,
            candidates_current: false,
            clear_refresh_cache: false,
            status: Some(SnapshotStatus::CandidateVisible),
            committed: None,
        })))
    }

    /// Resolve the draft as if the leading candidate had been selected before
    /// this punctuation operation. Never publish or learn from an unfinished draft.
    fn commit_after_partial(
        &mut self,
        mut input: InputBuffer,
        mut history: Vec<PartialSelection>,
        suffix: &str,
    ) -> Result<EditResult, YivacyError> {
        let mut query = self.candidate_input(input.as_string(), &history);
        loop {
            let computation = self.compute_candidate_input(query)?;
            let selection = match first_selectable_candidate(&computation.candidates, false) {
                Some(candidate) => {
                    let span = checked_candidate_span(candidate, &input)?;
                    if span < input.len() {
                        lock_candidate_prefix(
                            &mut input,
                            &mut history,
                            candidate,
                            span,
                            &computation.candidates,
                            &computation.learning,
                        )?;
                        query = self.candidate_input(input.as_string(), &history);
                        query.next_candidate_id = computation.learning.next_id();
                        query.refresh_cache = computation.refresh_cache;
                        continue;
                    }
                    CommitSelection::Candidate(candidate)
                }
                None => CommitSelection::RawInput,
            };
            let prepared = self.prepare_commit(
                &input,
                &history,
                selection,
                &computation.candidates,
                &computation.learning,
            )?;
            let result = self.finish_commit(prepared, suffix)?;
            #[cfg(feature = "benchmark-timings")]
            {
                self.last_candidate_timings = computation.timings;
            }
            return Ok(result);
        }
    }
}

fn checked_candidate_span(
    candidate: &Candidate,
    input: &InputBuffer,
) -> Result<usize, YivacyError> {
    let span = usize::from(candidate.consumed_code_len);
    if span == 0 || span > input.len() {
        return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
    }
    Ok(span)
}

fn lock_candidate_prefix(
    input: &mut InputBuffer,
    history: &mut Vec<PartialSelection>,
    candidate: &Candidate,
    span: usize,
    candidates: &[Candidate],
    learning: &CandidateLearning,
) -> Result<(), YivacyError> {
    let (metadata, changed_default) =
        learning.selection_learning(candidates, candidate.id, input.len())?;
    let code = input
        .consume_prefix(span)
        .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
    if selected_utf16_len(history) + candidate.text.encode_utf16().count() + input.utf16_len()
        > MAX_PREEDIT_UTF16
    {
        return Err(YivacyError::new(ErrorCode::ResourceLimit));
    }
    let (canonical_text, token_path, learnable) =
        match metadata.filter(|_| candidate.source == CandidateSource::Dictionary) {
            Some(meta) => (meta.canonical_text.clone(), meta.token_path.clone(), true),
            None => (candidate.text.clone(), Vec::new(), false),
        };
    history.push(PartialSelection {
        canonical_text,
        rendered_text: candidate.text.clone(),
        code,
        source: candidate.source,
        candidate_id: candidate.id,
        token_path,
        learnable,
        changed_default,
        is_correction: is_correction_candidate(candidate),
    });
    Ok(())
}

fn smart_digit_punctuation(text: String) -> String {
    match text.as_str() {
        "。" => ".".to_owned(),
        "：" => ":".to_owned(),
        "，" => ",".to_owned(),
        _ => text,
    }
}

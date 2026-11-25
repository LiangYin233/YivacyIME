//! Key routing command execution for [`Session`].

use super::commit::CommitSelection;
use super::Session;
use crate::key_routing::{
    is_non_editing_key, is_text_key, KeyCommand, KeyCompletion, KeyExecution, KeyIdentity,
    KeyRoutePlan, KeySessionState,
};
use std::sync::Arc;
use yivacy_types::{
    Action, CandidateSource, ErrorCode, HandleResult, KeyDisposition, KeyEffect, KeyEventPhase,
    KeyInputEvent, KeyRoutingContext, KeyRoutingDecision, KeyStroke, Snapshot, YivacyError,
};

fn is_limit_error(error: &YivacyError) -> bool {
    matches!(
        error.code(),
        ErrorCode::InputTooLong | ErrorCode::ResourceLimit
    )
}

impl Session {
    /// Returns whether routing `event` requires current candidates and an uncancelled
    /// candidate query is already in flight for the current session revision.
    #[must_use]
    pub fn can_join_pending_query_for_key(
        &self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> bool {
        self.refresh_cancellation
            .as_ref()
            .is_some_and(|token| !token.load(std::sync::atomic::Ordering::Acquire))
            && self
                .key_state
                .requires_candidates(event, context, self.key_session_state())
    }

    /// Evaluates one physical key event against key mappings and session state.
    ///
    /// A key that needs current candidates computes them inline, so the
    /// returned decision is complete.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if an
    /// unrecoverable engine failure occurs while executing the routed command.
    pub fn route_key_event(
        &mut self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        self.ensure_owner_thread()?;
        let state = self.key_session_state();
        let execution = match self.key_state.plan_key_event(event, context, state) {
            KeyRoutePlan::Execute(execution) => execution,
            KeyRoutePlan::CandidatesRequired => {
                let computation = self.compute_candidates_sync()?;
                self.publish_computation(computation, None);
                match self
                    .key_state
                    .plan_key_event(event, context, self.key_session_state())
                {
                    KeyRoutePlan::Execute(execution) => execution,
                    KeyRoutePlan::CandidatesRequired => {
                        unreachable!("candidates were just computed for this revision")
                    }
                }
            }
        };
        let decision = self.execute_key(execution, context)?;
        if decision.disposition == KeyDisposition::PassThrough
            && event.phase == KeyEventPhase::Down
            && !is_non_editing_key(event.stroke.virtual_key)
        {
            self.clear_committed_gram_context();
        }
        Ok(decision)
    }

    fn key_session_state(&self) -> KeySessionState {
        let num_extension_mode = self.mode.is_extension()
            && self
                .engine
                .resolve_mode(&self.input.as_string().to_ascii_lowercase())
                .is_some_and(|mode| mode.command == "num");
        KeySessionState {
            composing: self.is_composing(),
            extension_mode: self.mode.is_extension(),
            num_extension_mode,
            can_enter_extension: self.can_enter_extension_mode(),
            candidates_current: self.candidates_current,
        }
    }

    fn execute_key(
        &mut self,
        execution: KeyExecution,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let KeyExecution {
            completion,
            command,
        } = execution;
        match command {
            KeyCommand::Decision {
                disposition,
                effect,
                cancel_extension,
            } => {
                let snapshot = if cancel_extension {
                    Some(self.handle(Action::Cancel)?.snapshot)
                } else {
                    None
                };
                let candidates_changed = snapshot.is_some();
                Ok(self.finish_decision(
                    completion,
                    disposition,
                    effect,
                    snapshot,
                    candidates_changed,
                ))
            }
            KeyCommand::EnterExtensionMode => {
                let result = self.enter_extension_mode()?;
                Ok(self.finish_decision(
                    completion,
                    KeyDisposition::Consume,
                    None,
                    Some(result.snapshot),
                    true,
                ))
            }
            KeyCommand::Edit(action) => {
                let outcome = self.edit_with_change(action).map(|edited| {
                    self.finish_decision(
                        completion,
                        KeyDisposition::Consume,
                        None,
                        Some(edited.snapshot),
                        edited.candidates_changed,
                    )
                });
                self.or_consume_on_limit(completion, outcome)
            }
            KeyCommand::Action(action) => {
                let was_composing = self.is_composing();
                let result = self.handle(action);
                self.finish_handle_on_limit(completion, result, |_| was_composing)
            }
            KeyCommand::CommitActive => {
                if let Some(outcome) = self.guard_current_candidates(completion) {
                    return Ok(outcome);
                }
                self.commit_active_with_suffix(context, "", completion)
            }
            KeyCommand::MappedText { text } => {
                if !self.is_composing() {
                    let text = if context.preceded_by_digit {
                        smart_digit_punctuation(text)
                    } else {
                        text
                    };
                    let result = self.handle(Action::CommitText(text));
                    self.finish_handle_on_limit(completion, result, |_| false)
                } else if !self.candidates_current {
                    Ok(self.consume_unchanged(completion))
                } else {
                    self.commit_active_with_suffix(context, &text, completion)
                }
            }
            KeyCommand::SelectCurrentCandidate => {
                self.select_current_candidate(context, completion)
            }
            KeyCommand::SelectCandidateAt { ordinal } => {
                self.select_candidate_at(context, ordinal, completion)
            }
            KeyCommand::PassKeyToHost { stroke } => self.pass_key_to_host(stroke, completion),
        }
    }

    fn guard_current_candidates(
        &mut self,
        completion: KeyCompletion,
    ) -> Option<KeyRoutingDecision> {
        if !self.is_composing() {
            Some(self.finish_decision(completion, KeyDisposition::PassThrough, None, None, false))
        } else if !self.candidates_current {
            Some(self.consume_unchanged(completion))
        } else {
            None
        }
    }

    fn finish_decision(
        &mut self,
        completion: KeyCompletion,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        snapshot: Option<Arc<Snapshot>>,
        candidates_changed: bool,
    ) -> KeyRoutingDecision {
        let decision = self.decision(
            completion.identity,
            disposition,
            effect,
            snapshot,
            candidates_changed,
        );
        self.key_state
            .finish_execution(completion.alternating_mapping_index);
        decision
    }

    fn or_consume_on_limit(
        &mut self,
        completion: KeyCompletion,
        outcome: Result<KeyRoutingDecision, YivacyError>,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match outcome {
            Err(error) if is_limit_error(&error) => Ok(self.consume_on_limit(completion.identity)),
            other => other,
        }
    }

    fn finish_handle_on_limit(
        &mut self,
        completion: KeyCompletion,
        result: Result<HandleResult, YivacyError>,
        candidates_changed: impl FnOnce(&HandleResult) -> bool,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let outcome = result.map(|handled| {
            let changed = candidates_changed(&handled);
            self.finish_decision(
                completion,
                KeyDisposition::Consume,
                None,
                Some(handled.snapshot),
                changed,
            )
        });
        self.or_consume_on_limit(completion, outcome)
    }

    fn consume_on_limit(&mut self, identity: KeyIdentity) -> KeyRoutingDecision {
        self.decision(
            identity,
            KeyDisposition::Consume,
            None,
            Some(Arc::clone(&self.snapshot)),
            false,
        )
    }

    fn consume_unchanged(&mut self, completion: KeyCompletion) -> KeyRoutingDecision {
        self.finish_decision(completion, KeyDisposition::Consume, None, None, false)
    }

    fn commit_default_on_limit(
        &mut self,
        completion: KeyCompletion,
        suffix: &str,
        candidates_changed_on_clear: bool,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.commit_default_candidate(self.mode, suffix);
        self.finish_handle_on_limit(completion, result, |handled| {
            handled.committed.is_some() || candidates_changed_on_clear
        })
    }

    fn commit_active_with_suffix(
        &mut self,
        context: &KeyRoutingContext,
        suffix: &str,
        completion: KeyCompletion,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let before_candidates_empty = self.snapshot.candidates.is_empty();
        if self.mode.is_extension() && before_candidates_empty {
            return Ok(self.consume_unchanged(completion));
        }
        if let Some(candidate_id) = self.active_candidate(context) {
            let outcome = self
                .commit_candidate_with_suffix(candidate_id, suffix)
                .map(|result| {
                    let candidates_changed = result.committed.is_some() || !before_candidates_empty;
                    self.finish_decision(
                        completion,
                        KeyDisposition::Consume,
                        None,
                        Some(result.snapshot),
                        candidates_changed,
                    )
                });
            return self.or_consume_on_limit(completion, outcome);
        }

        self.commit_default_on_limit(completion, suffix, !before_candidates_empty)
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
        completion: KeyCompletion,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if let Some(outcome) = self.guard_current_candidates(completion) {
            return Ok(outcome);
        }
        let Some(candidate_id) = self.active_candidate(context) else {
            if self.mode.is_extension() {
                return Ok(self.consume_unchanged(completion));
            }
            return self.commit_default_on_limit(completion, "", false);
        };

        self.apply_deferred_candidate_selection(candidate_id, completion)
    }

    fn select_candidate_at(
        &mut self,
        context: &KeyRoutingContext,
        ordinal: usize,
        completion: KeyCompletion,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if let Some(outcome) = self.guard_current_candidates(completion) {
            return Ok(outcome);
        }
        let candidate_id = ordinal
            .checked_sub(1)
            .and_then(|offset| self.candidate_id_at(context, offset));
        let Some(candidate_id) = candidate_id else {
            return self.cancel_and_release_digit(completion);
        };
        self.apply_deferred_candidate_selection(candidate_id, completion)
    }

    /// Ends the composition without committing its raw code and lets the host
    /// insert the digit itself: a numbered key is a selection intent, never text.
    fn cancel_and_release_digit(
        &mut self,
        completion: KeyCompletion,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let snapshot = Some(self.handle(Action::Cancel)?.snapshot);
        Ok(self.finish_decision(
            completion,
            KeyDisposition::PassThrough,
            None,
            snapshot,
            true,
        ))
    }

    fn apply_deferred_candidate_selection(
        &mut self,
        candidate_id: u32,
        completion: KeyCompletion,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.select_candidate_deferred(candidate_id);
        self.finish_handle_on_limit(completion, result, |_| true)
    }

    fn pass_key_to_host(
        &mut self,
        stroke: KeyStroke,
        completion: KeyCompletion,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let snapshot = if self.mode.is_extension() {
            Some(self.handle(Action::Cancel)?.snapshot)
        } else if self.is_composing() && is_text_key(stroke) {
            let selection = if self.input.is_empty() {
                CommitSelection::SelectedText
            } else {
                CommitSelection::RawInput
            };
            Some(self.commit_selection(selection, "")?.snapshot)
        } else {
            None
        };
        let candidates_changed = snapshot.is_some();
        Ok(self.finish_decision(
            completion,
            KeyDisposition::PassThrough,
            None,
            snapshot,
            candidates_changed,
        ))
    }

    fn active_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        self.selected_candidate(context)
            .or_else(|| self.first_selectable_candidate())
    }

    fn first_selectable_candidate(&self) -> Option<u32> {
        if self.mode.is_extension() {
            self.snapshot
                .candidates
                .first()
                .map(|candidate| candidate.id)
        } else {
            self.snapshot
                .candidates
                .iter()
                .find(|candidate| candidate.source != CandidateSource::Generated)
                .map(|candidate| candidate.id)
        }
    }

    fn selected_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        let viewport = context.viewport.as_ref()?;
        if viewport.generation != self.snapshot.generation {
            return None;
        }
        let offset = usize::try_from(viewport.selected_index?).ok()?;
        let seat = (offset < usize::from(viewport.page_len))
            .then(|| viewport.page_start as usize + offset)?;
        self.snapshot
            .candidates
            .get(seat)
            .map(|candidate| candidate.id)
    }

    /// Candidate-table index of the candidate the host shows at `offset`.
    ///
    /// A page from the current generation is resolved through its page slice;
    /// a page from an older generation is ignored and the same offset is used
    /// against the fresh table, because the host still shows replaced candidates.
    fn seat_at(&self, context: &KeyRoutingContext, offset: usize) -> Option<usize> {
        let Some(viewport) = context.viewport.as_ref() else {
            return Some(offset);
        };
        if viewport.generation != self.snapshot.generation {
            return Some(offset);
        }
        (offset < usize::from(viewport.page_len)).then(|| viewport.page_start as usize + offset)
    }

    fn candidate_id_at(&self, context: &KeyRoutingContext, offset: usize) -> Option<u32> {
        self.snapshot
            .candidates
            .get(self.seat_at(context, offset)?)
            .map(|candidate| candidate.id)
    }

    fn decision(
        &self,
        identity: KeyIdentity,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        snapshot: Option<Arc<Snapshot>>,
        candidates_changed: bool,
    ) -> KeyRoutingDecision {
        KeyRoutingDecision {
            disposition,
            effect,
            snapshot,
            candidates_current: self.candidates_current,
            candidates_changed,
            awaits_release: self.key_state.awaits_release(identity),
        }
    }
}

fn smart_digit_punctuation(text: String) -> String {
    match text.as_str() {
        "。" => ".".to_owned(),
        "：" => ":".to_owned(),
        "，" => ",".to_owned(),
        _ => text,
    }
}

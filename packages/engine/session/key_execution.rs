//! Key routing command execution and async continuation handling for [`Session`].

use super::commit::CommitSelection;
use super::Session;
use crate::candidates::{CandidateQuery, CandidateQueryResult};
use crate::key_routing::{
    is_non_editing_key, is_text_key, KeyCommand, KeyCompletion, KeyExecution, KeyIdentity,
    KeyRoutePlan, KeySessionState,
};
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_types::{
    Action, CandidateSource, ErrorCode, HandleResult, KeyDisposition, KeyEffect, KeyEventPhase,
    KeyInputEvent, KeyRoutingContext, KeyRoutingDecision, KeyStroke, Snapshot, YivacyError,
};

/// Result of routing one key event on a [`Session`].
#[must_use]
pub enum KeyRouteOutcome {
    Decision(KeyRoutingDecision),
    PendingQuery {
        query: CandidateQuery,
        continuation: KeyRouteContinuation,
    },
}

impl fmt::Debug for KeyRouteOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decision(decision) => f.debug_tuple("Decision").field(decision).finish(),
            Self::PendingQuery { .. } => f.write_str("PendingQuery { .. }"),
        }
    }
}

fn is_limit_error(error: &YivacyError) -> bool {
    matches!(
        error.code(),
        ErrorCode::InputTooLong | ErrorCode::ResourceLimit
    )
}

/// Deferred routing work resumed once its background candidate query completes.
#[must_use]
#[derive(Clone, Debug)]
pub struct KeyRouteContinuation {
    kind: KeyRouteContinuationKind,
}

#[derive(Clone, Debug)]
enum KeyRouteContinuationKind {
    AwaitCandidates {
        event: KeyInputEvent,
        context: KeyRoutingContext,
    },
    CommitSuffix {
        completion: KeyCompletion,
        suffix: String,
    },
}

impl Session {
    /// Evaluates one physical key event against key mappings and session state.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if an
    /// unrecoverable engine failure occurs while executing the routed command.
    pub fn route_key_event(
        &mut self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        self.ensure_owner_thread()?;
        let state = self.key_session_state();
        match self.key_state.plan_key_event(event, context, state) {
            KeyRoutePlan::AwaitCandidates => {
                let query = self.prepare_candidate_query(Arc::new(AtomicBool::new(false)))?;
                Ok(KeyRouteOutcome::PendingQuery {
                    query,
                    continuation: KeyRouteContinuation {
                        kind: KeyRouteContinuationKind::AwaitCandidates {
                            event,
                            context: context.clone(),
                        },
                    },
                })
            }
            KeyRoutePlan::Execute(execution) => {
                let outcome = self.execute_key(execution, context)?;
                if let KeyRouteOutcome::Decision(ref decision) = outcome {
                    if decision.disposition == KeyDisposition::PassThrough
                        && event.phase == KeyEventPhase::Down
                        && !is_non_editing_key(event.stroke.virtual_key)
                    {
                        self.clear_committed_gram_context();
                    }
                }
                Ok(outcome)
            }
        }
    }

    /// Resumes a deferred key route once its background candidate query finishes.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if
    /// completing the deferred route fails with a non-limit error.
    pub fn resume_key_route(
        &mut self,
        query_result: Option<CandidateQueryResult>,
        continuation: KeyRouteContinuation,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        self.ensure_owner_thread()?;
        match continuation.kind {
            KeyRouteContinuationKind::AwaitCandidates { event, context } => {
                if query_result
                    .map(|result| self.apply_candidate_query(result))
                    .transpose()?
                    .flatten()
                    .is_none()
                {
                    return Ok(self.consume_on_limit(KeyIdentity::from(event.stroke)));
                }
                self.route_key_event(event, &context)
            }
            KeyRouteContinuationKind::CommitSuffix { completion, suffix } => {
                let Some(computation) =
                    query_result.and_then(|result| self.accept_candidate_query(result))
                else {
                    return Ok(self.consume_on_limit(completion.identity));
                };
                let result = self.commit_computed_candidates(computation, &suffix);
                self.finish_handle_on_limit(completion, result, |_| true)
            }
        }
    }

    fn key_session_state(&self) -> KeySessionState {
        KeySessionState {
            composing: self.is_composing(),
            extension_mode: self.mode.is_extension(),
            can_enter_extension: self.can_enter_extension_mode(),
            candidates_current: self.candidates_current,
        }
    }

    fn execute_key(
        &mut self,
        execution: KeyExecution,
        context: &KeyRoutingContext,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let KeyExecution {
            completion,
            command,
        } = execution;
        match command {
            KeyCommand::Decision {
                disposition,
                effect,
            } => Ok(self.finish_decision(completion, disposition, effect, None, false)),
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
            KeyCommand::Cancel {
                disposition,
                effect,
            } => {
                let result = self.handle(Action::Cancel)?;
                Ok(self.finish_decision(
                    completion,
                    disposition,
                    effect,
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
            KeyCommand::SelectCandidateAt {
                ordinal,
                fallback_stroke,
            } => self.select_candidate_at(context, ordinal, fallback_stroke, completion),
            KeyCommand::PassKeyToHost { stroke } => self.pass_key_to_host(stroke, completion),
        }
    }

    fn guard_current_candidates(&mut self, completion: KeyCompletion) -> Option<KeyRouteOutcome> {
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
        snapshot: Option<Snapshot>,
        candidates_changed: bool,
    ) -> KeyRouteOutcome {
        let mut decision = self.decision(
            completion.identity,
            disposition,
            effect,
            snapshot,
            candidates_changed,
        );
        if let Some(override_disposition) = completion.override_disposition {
            decision.disposition = override_disposition;
        }
        self.key_state
            .finish_execution(completion.alternating_mapping_index);
        KeyRouteOutcome::Decision(decision)
    }

    fn or_consume_on_limit(
        &mut self,
        completion: KeyCompletion,
        outcome: Result<KeyRouteOutcome, YivacyError>,
    ) -> Result<KeyRouteOutcome, YivacyError> {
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
    ) -> Result<KeyRouteOutcome, YivacyError> {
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

    fn consume_on_limit(&mut self, identity: KeyIdentity) -> KeyRouteOutcome {
        KeyRouteOutcome::Decision(self.decision(
            identity,
            KeyDisposition::Consume,
            None,
            Some(self.snapshot.clone()),
            false,
        ))
    }

    fn consume_unchanged(&mut self, completion: KeyCompletion) -> KeyRouteOutcome {
        self.finish_decision(completion, KeyDisposition::Consume, None, None, false)
    }

    fn finish_commit_with_suffix(
        &mut self,
        completion: KeyCompletion,
        suffix: &str,
        candidates_changed_on_clear: bool,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let result = self.commit_with_suffix(suffix);
        self.finish_handle_on_limit(completion, result, |handled| {
            handled.committed.is_some() || candidates_changed_on_clear
        })
    }

    fn commit_active_with_suffix(
        &mut self,
        context: &KeyRoutingContext,
        suffix: &str,
        completion: KeyCompletion,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let before_candidates_empty = self.snapshot.candidates.is_empty();
        if self.mode.is_extension() && before_candidates_empty {
            return Ok(self.consume_unchanged(completion));
        }
        if let Some(candidate_id) = self.active_candidate(context) {
            let outcome = match self.select_candidate_deferred_with_suffix(candidate_id, suffix) {
                Ok(result) if result.committed.is_none() && !suffix.is_empty() => {
                    let query = self.prepare_candidate_query(Arc::new(AtomicBool::new(false)))?;
                    Ok(KeyRouteOutcome::PendingQuery {
                        query,
                        continuation: KeyRouteContinuation {
                            kind: KeyRouteContinuationKind::CommitSuffix {
                                completion: KeyCompletion {
                                    override_disposition: None,
                                    ..completion
                                },
                                suffix: suffix.to_owned(),
                            },
                        },
                    })
                }
                Ok(result) => {
                    let candidates_changed = result.committed.is_some() || !before_candidates_empty;
                    Ok(self.finish_decision(
                        completion,
                        KeyDisposition::Consume,
                        None,
                        Some(result.snapshot),
                        candidates_changed,
                    ))
                }
                Err(error) => Err(error),
            };
            return self.or_consume_on_limit(completion, outcome);
        }

        self.finish_commit_with_suffix(completion, suffix, !before_candidates_empty)
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
        completion: KeyCompletion,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        if let Some(outcome) = self.guard_current_candidates(completion) {
            return Ok(outcome);
        }
        let Some(candidate_id) = self.active_candidate(context) else {
            if self.mode.is_extension() {
                return Ok(self.consume_unchanged(completion));
            }
            return self.finish_commit_with_suffix(completion, "", false);
        };

        self.apply_deferred_candidate_selection(candidate_id, completion)
    }

    fn select_candidate_at(
        &mut self,
        context: &KeyRoutingContext,
        ordinal: usize,
        fallback_stroke: KeyStroke,
        completion: KeyCompletion,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        if let Some(outcome) = self.guard_current_candidates(completion) {
            return Ok(outcome);
        }
        let Some(candidate_id) = self.candidate_at(context, ordinal) else {
            return self.pass_key_to_host(fallback_stroke, completion);
        };
        self.apply_deferred_candidate_selection(candidate_id, completion)
    }

    fn apply_deferred_candidate_selection(
        &mut self,
        candidate_id: u32,
        completion: KeyCompletion,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let result = self.select_candidate_deferred(candidate_id);
        self.finish_handle_on_limit(completion, result, |_| true)
    }

    fn pass_key_to_host(
        &mut self,
        stroke: KeyStroke,
        completion: KeyCompletion,
    ) -> Result<KeyRouteOutcome, YivacyError> {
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
        let selected_id = context.viewport.as_ref()?.selected_id?;
        self.snapshot
            .candidates
            .iter()
            .any(|candidate| candidate.id == selected_id)
            .then_some(selected_id)
    }

    fn candidate_at(&self, context: &KeyRoutingContext, ordinal: usize) -> Option<u32> {
        let index = ordinal.checked_sub(1)?;
        let candidate_id = match context.viewport.as_ref() {
            Some(viewport) => *viewport.visible_ids.get(index)?,
            None => self.snapshot.candidates.get(index)?.id,
        };
        self.snapshot
            .candidates
            .iter()
            .any(|candidate| candidate.id == candidate_id)
            .then_some(candidate_id)
    }

    fn decision(
        &self,
        identity: KeyIdentity,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        snapshot: Option<Snapshot>,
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

//! Windows key-down policy. TSF owns tap gestures and key releases.
use std::sync::Arc;
use yivacy_engine::{Action, EditResult, ErrorCode, Session, Snapshot, YivacyError};
use yivacy_ipc::CandidateNav;
use yivacy_ipc::engine::{
    InputMode, KeyCandidateViewport, KeyDisposition, KeyEffect, KeyMapping, KeyMappingTrigger,
    KeyOutput, KeyRoutingContext, KeyStroke, key_codes::*,
};

pub(super) struct KeyRoutingDecision {
    pub disposition: KeyDisposition,
    pub effect: Option<KeyEffect>,
    pub snapshot: Option<Arc<Snapshot>>,
    pub candidates_changed: bool,
    pub candidates_current: bool,
}

/// Mapping and alternating symbol state for one physical keyboard context.
#[derive(Default)]
pub(super) struct KeyRouter {
    key_mappings: Vec<KeyMapping>,
    alternating_mapping_uses_second: Vec<bool>,
}

impl KeyRouter {
    /// Start tracking gestures with the supplied mappings.
    #[must_use]
    pub(super) fn new(key_mappings: Vec<KeyMapping>) -> Self {
        Self {
            alternating_mapping_uses_second: vec![false; key_mappings.len()],
            key_mappings,
        }
    }

    fn find_mapping(
        &self,
        stroke: KeyStroke,
        mode: InputMode,
        composing: bool,
    ) -> Option<(usize, &KeyMapping)> {
        self.key_mappings
            .iter()
            .enumerate()
            .find(|(_, mapping)| mapping.key.matches(stroke, mode, composing))
    }
}

fn is_limit_error(error: &YivacyError) -> bool {
    matches!(
        error.code(),
        ErrorCode::InputTooLong | ErrorCode::ResourceLimit
    )
}

struct Routing<'a> {
    session: &'a mut Session,
    key_state: &'a mut KeyRouter,
}

impl KeyRouter {
    pub(super) fn route(
        &mut self,
        session: &mut Session,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        session.ensure_owner_thread()?;
        let decision = Routing {
            session,
            key_state: self,
        }
        .route_key_down(stroke, context);
        if decision
            .as_ref()
            .is_ok_and(|reply| reply.disposition == KeyDisposition::PassThrough)
            && !is_non_editing_key(stroke.virtual_key)
        {
            session.clear_committed_contexts();
        } else {
            session.expire_host_context_if_idle();
        }
        decision
    }

    fn num_extension_text(session: &Session, stroke: KeyStroke) -> Option<char> {
        if session.is_num_extension_mode() && stroke.modifiers.0 == 0 {
            num_mode_numpad_text(stroke.virtual_key)
        } else {
            None
        }
    }

    pub(super) fn requires_candidates(
        &self,
        session: &Session,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> bool {
        session.composing_with_stale_candidates()
            && Self::num_extension_text(session, stroke).is_none()
            && self
                .find_mapping(stroke, context.input_mode, true)
                .is_some_and(|(_, mapping)| {
                    mapping.trigger == KeyMappingTrigger::Down
                        && output_requires_candidates(&mapping.output)
                })
    }
}

impl Routing<'_> {
    fn route_key_down(
        &mut self,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if let Some(text) = KeyRouter::num_extension_text(self.session, stroke) {
            return self.execute_edit(Action::InsertChar(text));
        }

        let composing = self.session.is_composing();
        let matched = self
            .key_state
            .find_mapping(stroke, context.input_mode, composing)
            .map(|(index, mapping)| (index, mapping.trigger, mapping.output.clone()));

        let Some((mapping_index, trigger, output)) = matched else {
            if self.session.is_extension() {
                return self.pass_key_to_host(stroke);
            }
            return Ok(self.pass_through());
        };

        if trigger == KeyMappingTrigger::Tap {
            return Ok(self.pass_through());
        }

        if self.session.composing_with_stale_candidates() && output_requires_candidates(&output) {
            let _ = self.session.refresh_candidates()?;
        }
        if !self.session.is_composing() && !output.consumes_key_down_when_idle() {
            return Ok(self.pass_through());
        }
        match output {
            KeyOutput::Symbol {
                symbol,
                paired,
                page_delta,
            } => {
                if let Some(delta) = page_delta
                    && context.candidate_page_visible
                    && self.session.is_composing()
                    && context.viewport.as_ref().is_some_and(|page| {
                        page.generation == self.session.snapshot().generation
                            && page.page_len != 0
                            && (page.page_start as usize) < self.session.snapshot().candidates.len()
                    })
                    && self.active_candidate(context).is_some()
                {
                    let nav = CandidateNav::Page { delta };
                    return Ok(self.decision(
                        KeyDisposition::Consume,
                        Some(KeyEffect::Navigate { nav }),
                        None,
                        false,
                    ));
                }
                if paired && stroke.repeat {
                    return Ok(self.decision(KeyDisposition::Consume, None, None, false));
                }
                let outcome = self.execute_mapped_text(symbol.to_string(), context);
                self.or_consume_on_limit(outcome)
            }
            KeyOutput::CommitTextAfterComposition { text } => {
                let outcome = self.execute_mapped_text(text, context);
                self.or_consume_on_limit(outcome)
            }
            KeyOutput::AlternateTextAfterComposition { first, second } => {
                if stroke.repeat {
                    return Ok(self.decision(KeyDisposition::Consume, None, None, false));
                }
                let uses_second = self.key_state.alternating_mapping_uses_second[mapping_index];
                let text = if uses_second { second } else { first };
                let outcome = self.execute_mapped_text(text, context);
                if outcome.is_ok() {
                    self.key_state.alternating_mapping_uses_second[mapping_index] = !uses_second;
                }
                self.or_consume_on_limit(outcome)
            }
            KeyOutput::InsertCode { text } => self.execute_edit(Action::InsertText(text)),
            KeyOutput::CommitText { text } => {
                let was_composing = self.session.is_composing();
                let result = self
                    .session
                    .handle(Action::CommitText(text))
                    .map(|edit| edit.with_changed(was_composing));
                self.finish_edit_on_limit(result)
            }
            KeyOutput::Backspace => self.execute_edit(Action::Backspace),
            KeyOutput::Delete => self.execute_edit(Action::Delete),
            KeyOutput::Cancel => {
                let result = self
                    .session
                    .handle(Action::Cancel)
                    .map(|edit| edit.with_changed(true));
                self.finish_edit_on_limit(result)
            }
            KeyOutput::Commit => {
                let outcome = self.execute_commit(context);
                self.or_consume_on_limit(outcome)
            }
            KeyOutput::SelectCandidate => self.select_current_candidate(context),
            KeyOutput::SelectCandidateAt { ordinal } => {
                self.select_candidate_at(context, usize::from(ordinal))
            }
            KeyOutput::MoveCursor { delta } => self.execute_edit(Action::MoveCursor { delta }),
            KeyOutput::Navigate { nav } => Ok(self.decision(
                KeyDisposition::Consume,
                Some(KeyEffect::Navigate { nav }),
                None,
                false,
            )),
            KeyOutput::ToggleInputMode => {
                let snapshot = if self.session.is_extension() {
                    Some(self.session.handle(Action::Cancel)?.snapshot)
                } else {
                    None
                };
                let candidates_changed = snapshot.is_some();
                Ok(self.decision(
                    KeyDisposition::Consume,
                    Some(KeyEffect::ToggleInputMode),
                    snapshot,
                    candidates_changed,
                ))
            }
            KeyOutput::PassThrough => self.pass_key_to_host(stroke),
            KeyOutput::Consume => Ok(self.decision(KeyDisposition::Consume, None, None, false)),
        }
    }

    fn execute_edit(&mut self, action: Action) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.session.edit(action);
        self.finish_edit_on_limit(result)
    }

    fn execute_commit(
        &mut self,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let edit = self
            .session
            .commit_with_suffix(self.selected_candidate(context), "")?;
        Ok(self.conversion_decision(edit))
    }

    fn execute_mapped_text(
        &mut self,
        text: String,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let edit = self.session.input_symbol(
            text,
            self.selected_candidate(context),
            context.preceded_by_digit,
        )?;
        Ok(self.conversion_decision(edit))
    }

    fn conversion_decision(&self, edit: Option<EditResult>) -> KeyRoutingDecision {
        let changed = edit.as_ref().is_some_and(|edit| edit.candidates_changed);
        self.decision(
            KeyDisposition::Consume,
            None,
            edit.map(|edit| edit.snapshot),
            changed,
        )
    }

    fn or_consume_on_limit(
        &mut self,
        outcome: Result<KeyRoutingDecision, YivacyError>,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match outcome {
            Ok(decision) => Ok(decision),
            Err(error) if is_limit_error(&error) => Ok(self.decision(
                KeyDisposition::Consume,
                None,
                Some(self.session.shared_snapshot()),
                false,
            )),
            Err(error) => Err(error),
        }
    }

    fn finish_edit_on_limit(
        &mut self,
        result: Result<EditResult, YivacyError>,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let outcome = result.map(|edit| self.conversion_decision(Some(edit)));
        self.or_consume_on_limit(outcome)
    }

    fn select_routed_candidate(
        &mut self,
        candidate_id: u32,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self
            .session
            .select_candidate_deferred(candidate_id)
            .map(|edit| edit.with_changed(true));
        self.finish_edit_on_limit(result)
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let Some(candidate_id) = self.active_candidate(context) else {
            if self.session.is_extension() {
                return Ok(self.decision(KeyDisposition::Consume, None, None, false));
            }
            let outcome = self.execute_commit(context);
            return self.or_consume_on_limit(outcome);
        };

        self.select_routed_candidate(candidate_id)
    }

    fn select_candidate_at(
        &mut self,
        context: &KeyRoutingContext,
        ordinal: usize,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let candidate_id = ordinal
            .checked_sub(1)
            .and_then(|offset| self.candidate_id_at(context, offset));
        let Some(candidate_id) = candidate_id else {
            // Ends the composition without committing its raw code and lets the host
            // insert the digit itself: a numbered key is a selection intent, never text.
            let snapshot = Some(self.session.handle(Action::Cancel)?.snapshot);
            return Ok(self.decision(KeyDisposition::PassThrough, None, snapshot, true));
        };
        self.select_routed_candidate(candidate_id)
    }

    fn pass_key_to_host(&mut self, stroke: KeyStroke) -> Result<KeyRoutingDecision, YivacyError> {
        let snapshot = if self.session.is_extension() {
            Some(self.session.handle(Action::Cancel)?.snapshot)
        } else if self.session.is_composing() && is_text_key(stroke) {
            Some(self.session.commit_preedit()?.snapshot)
        } else {
            None
        };
        let candidates_changed = snapshot.is_some();
        Ok(self.decision(
            KeyDisposition::PassThrough,
            None,
            snapshot,
            candidates_changed,
        ))
    }

    fn active_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        self.selected_candidate(context)
            .or_else(|| self.session.first_selectable_id())
    }

    fn viewport_seat(&self, viewport: &KeyCandidateViewport, offset: usize) -> Option<usize> {
        (offset < usize::from(viewport.page_len))
            .then_some(viewport.page_start as usize)?
            .checked_add(offset)
    }

    fn selected_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        let viewport = context
            .viewport
            .as_ref()
            .filter(|viewport| viewport.generation == self.session.snapshot().generation)?;
        let offset = usize::try_from(viewport.selected_index?).ok()?;
        let seat = self.viewport_seat(viewport, offset)?;
        self.session
            .snapshot()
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
        let Some(viewport) = context
            .viewport
            .as_ref()
            .filter(|viewport| viewport.generation == self.session.snapshot().generation)
        else {
            return Some(offset);
        };
        self.viewport_seat(viewport, offset)
    }

    fn candidate_id_at(&self, context: &KeyRoutingContext, offset: usize) -> Option<u32> {
        self.session
            .snapshot()
            .candidates
            .get(self.seat_at(context, offset)?)
            .map(|candidate| candidate.id)
    }

    fn pass_through(&self) -> KeyRoutingDecision {
        self.decision(KeyDisposition::PassThrough, None, None, false)
    }

    fn decision(
        &self,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        snapshot: Option<Arc<Snapshot>>,
        candidates_changed: bool,
    ) -> KeyRoutingDecision {
        KeyRoutingDecision {
            disposition,
            effect,
            snapshot,
            candidates_current: self.session.candidates_current(),
            candidates_changed,
        }
    }
}

fn num_mode_numpad_text(virtual_key: u16) -> Option<char> {
    match virtual_key {
        VK_NUMPAD0..=VK_NUMPAD9 => char::from_digit(u32::from(virtual_key - VK_NUMPAD0), 10),
        VK_DECIMAL => Some('.'),
        VK_SUBTRACT => Some('-'),
        _ => None,
    }
}

fn output_requires_candidates(output: &KeyOutput) -> bool {
    matches!(
        output,
        KeyOutput::Commit
            | KeyOutput::SelectCandidate
            | KeyOutput::SelectCandidateAt { .. }
            | KeyOutput::Symbol { .. }
            | KeyOutput::CommitTextAfterComposition { .. }
            | KeyOutput::AlternateTextAfterComposition { .. }
    )
}

fn is_non_editing_key(virtual_key: u16) -> bool {
    matches!(
        virtual_key,
        VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_CAPITAL
            | VK_SNAPSHOT
    )
}

fn is_text_key(stroke: KeyStroke) -> bool {
    stroke
        .unicode
        .is_some_and(|character| !character.is_control())
        || is_printable_key(stroke.virtual_key)
}

fn is_printable_key(virtual_key: u16) -> bool {
    matches!(
        virtual_key,
        VK_SPACE
            | VK_0..=VK_9
            | VK_A..=VK_Z
            | VK_NUMPAD0..=VK_DIVIDE
            | VK_OEM_1..=VK_OEM_3
            | VK_OEM_4..=VK_OEM_7
            | VK_OEM_102
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(routing);
}

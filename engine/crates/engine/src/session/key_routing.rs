//! Key routing, tap-gesture tracking, and execution for [`Session`].

use super::commit::CommitSelection;
use super::{CompositionMode, Session};
use crate::candidates::first_selectable_candidate;
use std::collections::HashMap;
use std::sync::Arc;
use yivacy_extensions::ExtensionModeKind;
use yivacy_types::key_codes::*;
use yivacy_types::{
    Action, ErrorCode, InputMode as ConfigInputMode, KeyDisposition, KeyEffect, KeyEventPhase,
    KeyIdentity, KeyInputEvent, KeyMapping as ConfigKeyMapping,
    KeyMappingTrigger as ConfigKeyMappingTrigger, KeyModifiers, KeyOutput as ConfigKeyOutput,
    KeyRoutingContext, KeyRoutingDecision, KeyStroke, Snapshot, YivacyError,
};

#[derive(Default)]
struct TapMappingGesture {
    tap_candidate: Option<(KeyIdentity, usize)>,
    chorded: bool,
}

impl TapMappingGesture {
    fn on_key_down(
        &mut self,
        stroke: KeyStroke,
        mapping_index: Option<usize>,
        other_keys_down: bool,
    ) {
        let identity = KeyIdentity::from(stroke);
        if let Some((candidate, _)) = self.tap_candidate {
            if identity != candidate || stroke.repeat {
                self.chorded = true;
            }
            return;
        }
        if !stroke.repeat
            && let Some(mapping_index) = mapping_index
        {
            self.tap_candidate = Some((identity, mapping_index));
            self.chorded = other_keys_down;
        }
    }

    fn awaits_release(&self, identity: KeyIdentity) -> bool {
        self.tap_candidate
            .is_some_and(|(candidate, _)| candidate == identity)
    }

    fn mapping_on_key_up(&self, stroke: KeyStroke) -> Option<usize> {
        let (candidate, mapping_index) = self.tap_candidate?;
        (candidate == KeyIdentity::from(stroke) && !self.chorded).then_some(mapping_index)
    }

    fn on_key_up(&mut self, stroke: KeyStroke, tap_chorded: bool) -> Option<usize> {
        let identity = KeyIdentity::from(stroke);
        let matched = (!tap_chorded)
            .then(|| self.mapping_on_key_up(stroke))
            .flatten();
        if self
            .tap_candidate
            .is_some_and(|(candidate, _)| candidate == identity)
        {
            self.tap_candidate = None;
            self.chorded = false;
        }
        matched
    }
}

/// Tap-gesture and alternating-mapping state owned by one [`Session`].
#[derive(Default)]
pub(super) struct KeyRouteState {
    key_mappings: Vec<ConfigKeyMapping>,
    alternating_mapping_uses_second: HashMap<usize, bool>,
    tap_mapping_gesture: TapMappingGesture,
}

impl KeyRouteState {
    pub(super) fn new(key_mappings: Vec<ConfigKeyMapping>) -> Self {
        Self {
            key_mappings,
            alternating_mapping_uses_second: HashMap::new(),
            tap_mapping_gesture: TapMappingGesture::default(),
        }
    }

    fn find_mapping(
        &self,
        stroke: KeyStroke,
        mode: ConfigInputMode,
        composing: bool,
    ) -> Option<(usize, &ConfigKeyMapping)> {
        self.key_mappings
            .iter()
            .enumerate()
            .find(|(_, mapping)| mapping.key.matches(stroke, mode, composing))
    }

    fn toggle_alternating(&mut self, mapping_index: usize) {
        let uses_second = self
            .alternating_mapping_uses_second
            .get(&mapping_index)
            .copied()
            .unwrap_or(false);
        self.alternating_mapping_uses_second
            .insert(mapping_index, !uses_second);
    }
}

fn is_limit_error(error: &YivacyError) -> bool {
    matches!(
        error.code(),
        ErrorCode::InputTooLong | ErrorCode::ResourceLimit
    )
}

/// Logical key-down after host shortcuts, modifiers and page navigation.
#[derive(Clone, Copy, Debug)]
pub enum LogicalKey {
    Character(char),
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Escape,
    Enter,
}

impl Session {
    /// Whether a passed-through character is available to host punctuation rules.
    #[must_use]
    pub fn allows_punctuation(&self, key: LogicalKey) -> bool {
        !self.mode.is_extension()
            && matches!(key, LogicalKey::Character(ch)
            if !ch.is_control() && !ch.is_alphanumeric() && !ch.is_whitespace())
    }

    fn accepts_code_character(&self, ch: char) -> bool {
        match ch {
            'a'..='z' => true,
            'A'..='Z' | '\'' => self.is_composing(),
            '0'..='9' | '.' | '-' => self.mode.is_extension(),
            _ => false,
        }
    }

    /// Routes portable input through the physical router's commands.
    /// Unmapped punctuation stays with the host, including its commit policy.
    ///
    /// # Errors
    /// Reports owner-thread, edit or candidate computation failures.
    pub fn route_logical_key(
        &mut self,
        key: LogicalKey,
        viewport: Option<yivacy_rules::KeyCandidateViewport>,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        use ConfigKeyOutput as Output;
        self.ensure_owner_thread()?;
        let stroke = KeyStroke::default();
        let identity = KeyIdentity::from(stroke);
        let composing = self.is_composing();
        let context = KeyRoutingContext {
            viewport,
            ..Default::default()
        };
        let output = match key {
            LogicalKey::Character(' ') => Output::SelectCandidate,
            LogicalKey::Character(ch) if self.accepts_code_character(ch) => {
                return self.execute_edit(
                    identity,
                    Action::Key(KeyStroke::text(ch.to_ascii_lowercase())),
                );
            }
            LogicalKey::Character(ch @ '0'..='9') if composing => {
                let offset = if ch == '0' {
                    9
                } else {
                    usize::from(ch as u8 - b'1')
                };
                // A stale page loses its offset, but its numbered-key range
                // still limits selection. Other digits edit the code.
                if context
                    .viewport
                    .as_ref()
                    .is_none_or(|page| offset < usize::from(page.page_len))
                {
                    if self.composing_with_stale_candidates() {
                        self.refresh_candidates()?;
                    }
                    if let Some(id) = self.candidate_id_at(&context, offset) {
                        return self.select_routed_candidate(identity, id);
                    }
                }
                return self.execute_edit(identity, Action::Key(KeyStroke::text(ch)));
            }
            LogicalKey::Character(_) => return Ok(self.pass_through(identity)),
            LogicalKey::Backspace => Output::Backspace,
            LogicalKey::Delete => Output::Delete,
            LogicalKey::Left => Output::MoveCursor { delta: -1 },
            LogicalKey::Right => Output::MoveCursor { delta: 1 },
            LogicalKey::Home => Output::MoveCursor { delta: i32::MIN },
            LogicalKey::End => Output::MoveCursor { delta: i32::MAX },
            LogicalKey::Escape => Output::Cancel,
            LogicalKey::Enter if composing => {
                let result = self.commit_selection(CommitSelection::RawInput, "");
                return self.finish_handle_on_limit(identity, result, |_| true);
            }
            LogicalKey::Enter => return Ok(self.pass_through(identity)),
        };
        let generation = self.snapshot.generation;
        let mut decision = self.execute_key_down(0, output, stroke, &context)?;
        // Selecting from an empty extension can consume the key after an inline
        // refresh without producing a second edit. Publish the refreshed table.
        if decision.snapshot.is_none() && generation != self.snapshot.generation {
            decision.snapshot = Some(self.unchanged());
            decision.candidates_changed = true;
        }
        Ok(decision)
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
        let decision = match event.phase {
            KeyEventPhase::Down => self.route_key_down(event.stroke, context),
            KeyEventPhase::Up => self.route_key_up(event.stroke, context),
        };
        if event.phase == KeyEventPhase::Down
            && decision
                .as_ref()
                .is_ok_and(|reply| reply.disposition == KeyDisposition::PassThrough)
            && !is_non_editing_key(event.stroke.virtual_key)
        {
            self.clear_committed_contexts();
        } else {
            self.expire_host_context_if_idle();
        }
        decision
    }

    fn is_num_extension_mode(&self) -> bool {
        matches!(
            self.mode,
            CompositionMode::ExtensionMode {
                kind: ExtensionModeKind::Num,
                ..
            }
        )
    }

    /// Whether the foreground composition needs a candidate query.
    #[must_use]
    pub fn composing_with_stale_candidates(&self) -> bool {
        self.is_composing() && !self.candidates_current
    }

    fn num_extension_text(&self, stroke: KeyStroke) -> Option<&'static str> {
        if self.is_num_extension_mode() && stroke.modifiers.0 == 0 {
            num_mode_numpad_text(stroke.virtual_key)
        } else {
            None
        }
    }

    /// Returns whether routing `event` requires up-to-date candidates.
    #[must_use]
    pub fn event_requires_candidates(
        &self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> bool {
        match event.phase {
            KeyEventPhase::Down => {
                if !self.composing_with_stale_candidates()
                    || self.num_extension_text(event.stroke).is_some()
                {
                    return false;
                }
                let Some((_, mapping)) =
                    self.key_state
                        .find_mapping(event.stroke, context.input_mode, true)
                else {
                    return false;
                };
                mapping.trigger == ConfigKeyMappingTrigger::Down
                    && output_requires_candidates(&mapping.output)
            }
            KeyEventPhase::Up => self.key_up_needs_candidates(event.stroke, context),
        }
    }

    fn key_up_needs_candidates(&self, stroke: KeyStroke, context: &KeyRoutingContext) -> bool {
        !context.tap_chorded
            && self.composing_with_stale_candidates()
            && self
                .key_state
                .tap_mapping_gesture
                .mapping_on_key_up(stroke)
                .and_then(|index| self.key_state.key_mappings.get(index))
                .is_some_and(|mapping| output_requires_candidates(&mapping.output))
    }

    fn route_key_down(
        &mut self,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let identity = KeyIdentity::from(stroke);
        // Releases of ordinary keys never reach the engine, so a key held
        // before this one is only visible through the held modifiers.
        let other_keys_down = stroke.modifiers.0 & !own_modifier(stroke.virtual_key) != 0;

        if let Some(text) = self.num_extension_text(stroke) {
            self.key_state
                .tap_mapping_gesture
                .on_key_down(stroke, None, other_keys_down);
            return self.execute_edit(identity, Action::InsertText(text.to_owned()));
        }

        let composing = self.is_composing();
        let matched = self
            .key_state
            .find_mapping(stroke, context.input_mode, composing)
            .map(|(index, mapping)| (index, mapping.trigger, mapping.output.clone()));

        let Some((mapping_index, trigger, output)) = matched else {
            self.key_state
                .tap_mapping_gesture
                .on_key_down(stroke, None, other_keys_down);
            if self.mode.is_extension() {
                return self.pass_key_to_host(identity, stroke);
            }
            return Ok(self.pass_through(identity));
        };

        let tap_index = (trigger == ConfigKeyMappingTrigger::Tap).then_some(mapping_index);
        self.key_state
            .tap_mapping_gesture
            .on_key_down(stroke, tap_index, other_keys_down);

        if trigger == ConfigKeyMappingTrigger::Tap {
            return Ok(self.pass_through(identity));
        }

        self.execute_key_down(mapping_index, output, stroke, context)
    }

    fn execute_key_down(
        &mut self,
        mapping_index: usize,
        output: ConfigKeyOutput,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let identity = KeyIdentity::from(stroke);
        if self.composing_with_stale_candidates() && output_requires_candidates(&output) {
            self.refresh_candidates()?;
        }
        self.execute_key_output(
            mapping_index,
            output,
            KeyEventPhase::Down,
            stroke,
            identity,
            context,
        )
    }

    fn route_key_up(
        &mut self,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let identity = KeyIdentity::from(stroke);
        if self.key_up_needs_candidates(stroke, context) {
            self.refresh_candidates()?;
        }
        let Some((mapping_index, output)) = self
            .key_state
            .tap_mapping_gesture
            .on_key_up(stroke, context.tap_chorded)
            .and_then(|index| {
                self.key_state
                    .key_mappings
                    .get(index)
                    .map(|mapping| (index, mapping.output.clone()))
            })
        else {
            return Ok(self.pass_through(identity));
        };
        self.execute_key_output(
            mapping_index,
            output,
            KeyEventPhase::Up,
            stroke,
            identity,
            context,
        )
    }

    fn execute_key_output(
        &mut self,
        mapping_index: usize,
        output: ConfigKeyOutput,
        phase: KeyEventPhase,
        stroke: KeyStroke,
        identity: KeyIdentity,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() && !output.consumes_key_down_when_idle() {
            return Ok(self.pass_through(identity));
        }
        match output {
            ConfigKeyOutput::Symbol {
                symbol,
                paired,
                page_delta,
            } => {
                if let Some(delta) = page_delta
                    && context.candidate_page_visible
                    && self.is_composing()
                    && context.viewport.as_ref().is_some_and(|page| {
                        page.generation == self.snapshot.generation
                            && page.page_len != 0
                            && (page.page_start as usize) < self.snapshot.candidates.len()
                    })
                    && self.active_candidate(context).is_some()
                {
                    let nav = yivacy_rules::CandidateNav::Page { delta };
                    return Ok(self.decision(
                        identity,
                        KeyDisposition::Consume,
                        Some(KeyEffect::Navigate { nav }),
                        None,
                        false,
                    ));
                }
                if paired && stroke.repeat {
                    return Ok(self.decision(identity, KeyDisposition::Consume, None, None, false));
                }
                let outcome = self.execute_mapped_text(identity, symbol.to_string(), context);
                self.or_consume_on_limit(identity, outcome)
            }
            ConfigKeyOutput::CommitTextAfterComposition { text } => {
                let outcome = self.execute_mapped_text(identity, text, context);
                self.or_consume_on_limit(identity, outcome)
            }
            ConfigKeyOutput::AlternateTextAfterComposition { first, second } => {
                if stroke.repeat {
                    return Ok(self.decision(identity, KeyDisposition::Consume, None, None, false));
                }
                let uses_second = self
                    .key_state
                    .alternating_mapping_uses_second
                    .get(&mapping_index)
                    .copied()
                    .unwrap_or(false);
                let text = if uses_second { second } else { first };
                let outcome = self.execute_mapped_text(identity, text, context);
                if outcome.is_ok() {
                    self.key_state.toggle_alternating(mapping_index);
                }
                self.or_consume_on_limit(identity, outcome)
            }
            ConfigKeyOutput::InsertCode { text } => {
                self.execute_edit(identity, Action::InsertText(text))
            }
            ConfigKeyOutput::CommitText { text } => {
                let was_composing = self.is_composing();
                let result = self.handle(Action::CommitText(text));
                self.finish_handle_on_limit(identity, result, |_| was_composing)
            }
            ConfigKeyOutput::Backspace => self.execute_edit(identity, Action::Backspace),
            ConfigKeyOutput::Delete => self.execute_edit(identity, Action::Delete),
            ConfigKeyOutput::Cancel => {
                let result = self.handle(Action::Cancel);
                self.finish_handle_on_limit(identity, result, |_| true)
            }
            ConfigKeyOutput::Commit => {
                let outcome = self.commit_active_with_suffix(context, "", identity);
                self.or_consume_on_limit(identity, outcome)
            }
            ConfigKeyOutput::SelectCandidate => self.select_current_candidate(context, identity),
            ConfigKeyOutput::SelectCandidateAt { ordinal } => {
                self.select_candidate_at(context, usize::from(ordinal), identity)
            }
            ConfigKeyOutput::MoveCursor { delta } => {
                self.execute_edit(identity, Action::MoveCursor { delta })
            }
            ConfigKeyOutput::Navigate { nav } => Ok(self.decision(
                identity,
                KeyDisposition::Consume,
                Some(KeyEffect::Navigate { nav }),
                None,
                false,
            )),
            ConfigKeyOutput::ToggleInputMode => {
                // The host keeps seeing a tap-release that toggles the mode.
                let disposition = if phase == KeyEventPhase::Up {
                    KeyDisposition::PassThrough
                } else {
                    KeyDisposition::Consume
                };
                let snapshot = if self.mode.is_extension() {
                    Some(self.handle(Action::Cancel)?)
                } else {
                    None
                };
                let candidates_changed = snapshot.is_some();
                Ok(self.decision(
                    identity,
                    disposition,
                    Some(KeyEffect::ToggleInputMode),
                    snapshot,
                    candidates_changed,
                ))
            }
            ConfigKeyOutput::PassThrough => self.pass_key_to_host(identity, stroke),
            ConfigKeyOutput::Consume => {
                Ok(self.decision(identity, KeyDisposition::Consume, None, None, false))
            }
        }
    }

    fn execute_edit(
        &mut self,
        identity: KeyIdentity,
        action: Action,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let outcome = self.edit(action).map(|edited| {
            self.decision(
                identity,
                KeyDisposition::Consume,
                None,
                Some(edited.snapshot),
                edited.candidates_changed,
            )
        });
        self.or_consume_on_limit(identity, outcome)
    }

    fn execute_mapped_text(
        &mut self,
        identity: KeyIdentity,
        text: String,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            let text = if context.preceded_by_digit {
                smart_digit_punctuation(text)
            } else {
                text
            };
            let result = self.handle(Action::CommitText(text));
            self.finish_handle(identity, result, |_| false)
        } else {
            self.commit_active_with_suffix(context, &text, identity)
        }
    }

    fn or_consume_on_limit(
        &mut self,
        identity: KeyIdentity,
        outcome: Result<KeyRoutingDecision, YivacyError>,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match outcome {
            Ok(decision) => Ok(decision),
            Err(error) if is_limit_error(&error) => Ok(self.decision(
                identity,
                KeyDisposition::Consume,
                None,
                Some(Arc::clone(&self.snapshot)),
                false,
            )),
            Err(error) => Err(error),
        }
    }

    fn finish_handle(
        &mut self,
        identity: KeyIdentity,
        result: Result<Arc<Snapshot>, YivacyError>,
        candidates_changed: impl FnOnce(&Snapshot) -> bool,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        result.map(|snapshot| {
            let changed = candidates_changed(&snapshot);
            self.decision(
                identity,
                KeyDisposition::Consume,
                None,
                Some(snapshot),
                changed,
            )
        })
    }

    fn finish_handle_on_limit(
        &mut self,
        identity: KeyIdentity,
        result: Result<Arc<Snapshot>, YivacyError>,
        candidates_changed: impl FnOnce(&Snapshot) -> bool,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let outcome = self.finish_handle(identity, result, candidates_changed);
        self.or_consume_on_limit(identity, outcome)
    }

    fn commit_default(
        &mut self,
        identity: KeyIdentity,
        suffix: &str,
        candidates_changed_on_clear: bool,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.commit_default_candidate(suffix);
        self.finish_handle(identity, result, |snapshot| {
            snapshot.committed.is_some() || candidates_changed_on_clear
        })
    }

    fn commit_active_with_suffix(
        &mut self,
        context: &KeyRoutingContext,
        suffix: &str,
        identity: KeyIdentity,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let before_candidates_empty = self.snapshot.candidates.is_empty();
        if self.mode.is_extension() && before_candidates_empty {
            return Ok(self.decision(identity, KeyDisposition::Consume, None, None, false));
        }
        if let Some(candidate_id) = self.active_candidate(context) {
            let result = self.commit_candidate_with_suffix(candidate_id, suffix);
            return self.finish_handle(identity, result, |snapshot| {
                snapshot.committed.is_some() || !before_candidates_empty
            });
        }

        self.commit_default(identity, suffix, !before_candidates_empty)
    }

    fn select_routed_candidate(
        &mut self,
        identity: KeyIdentity,
        candidate_id: u32,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.select_candidate_deferred(candidate_id);
        self.finish_handle_on_limit(identity, result, |_| true)
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
        identity: KeyIdentity,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let Some(candidate_id) = self.active_candidate(context) else {
            if self.mode.is_extension() {
                return Ok(self.decision(identity, KeyDisposition::Consume, None, None, false));
            }
            let outcome = self.commit_default(identity, "", false);
            return self.or_consume_on_limit(identity, outcome);
        };

        self.select_routed_candidate(identity, candidate_id)
    }

    fn select_candidate_at(
        &mut self,
        context: &KeyRoutingContext,
        ordinal: usize,
        identity: KeyIdentity,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let candidate_id = ordinal
            .checked_sub(1)
            .and_then(|offset| self.candidate_id_at(context, offset));
        let Some(candidate_id) = candidate_id else {
            // Ends the composition without committing its raw code and lets the host
            // insert the digit itself: a numbered key is a selection intent, never text.
            let snapshot = Some(self.handle(Action::Cancel)?);
            return Ok(self.decision(identity, KeyDisposition::PassThrough, None, snapshot, true));
        };
        self.select_routed_candidate(identity, candidate_id)
    }

    fn pass_key_to_host(
        &mut self,
        identity: KeyIdentity,
        stroke: KeyStroke,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let snapshot = if self.mode.is_extension() {
            Some(self.handle(Action::Cancel)?)
        } else if self.is_composing() && is_text_key(stroke) {
            let selection = if self.input.is_empty() {
                CommitSelection::SelectedText
            } else {
                CommitSelection::RawInput
            };
            Some(self.commit_selection(selection, "")?)
        } else {
            None
        };
        let candidates_changed = snapshot.is_some();
        Ok(self.decision(
            identity,
            KeyDisposition::PassThrough,
            None,
            snapshot,
            candidates_changed,
        ))
    }

    fn active_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        self.selected_candidate(context).or_else(|| {
            first_selectable_candidate(&self.snapshot.candidates, self.mode.is_extension())
                .map(|candidate| candidate.id)
        })
    }

    fn viewport_seat(
        &self,
        viewport: &yivacy_rules::KeyCandidateViewport,
        offset: usize,
    ) -> Option<usize> {
        (offset < usize::from(viewport.page_len))
            .then_some(viewport.page_start as usize)?
            .checked_add(offset)
    }

    fn selected_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        let viewport = context
            .viewport
            .as_ref()
            .filter(|viewport| viewport.generation == self.snapshot.generation)?;
        let offset = usize::try_from(viewport.selected_index?).ok()?;
        let seat = self.viewport_seat(viewport, offset)?;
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
        let Some(viewport) = context
            .viewport
            .as_ref()
            .filter(|viewport| viewport.generation == self.snapshot.generation)
        else {
            return Some(offset);
        };
        self.viewport_seat(viewport, offset)
    }

    fn candidate_id_at(&self, context: &KeyRoutingContext, offset: usize) -> Option<u32> {
        self.snapshot
            .candidates
            .get(self.seat_at(context, offset)?)
            .map(|candidate| candidate.id)
    }

    fn pass_through(&self, identity: KeyIdentity) -> KeyRoutingDecision {
        self.decision(identity, KeyDisposition::PassThrough, None, None, false)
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
            awaits_release: self.key_state.tap_mapping_gesture.awaits_release(identity),
        }
    }
}

/// The modifier bit a modifier key sets in its own key-down.
fn own_modifier(virtual_key: u16) -> u16 {
    match virtual_key {
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => KeyModifiers::SHIFT,
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => KeyModifiers::CONTROL,
        VK_MENU | VK_LMENU | VK_RMENU => KeyModifiers::ALT,
        VK_LWIN | VK_RWIN => KeyModifiers::SUPER,
        _ => 0,
    }
}

fn num_mode_numpad_text(virtual_key: u16) -> Option<&'static str> {
    match virtual_key {
        VK_NUMPAD0 => Some("0"),
        VK_NUMPAD1 => Some("1"),
        VK_NUMPAD2 => Some("2"),
        VK_NUMPAD3 => Some("3"),
        VK_NUMPAD4 => Some("4"),
        VK_NUMPAD5 => Some("5"),
        VK_NUMPAD6 => Some("6"),
        VK_NUMPAD7 => Some("7"),
        VK_NUMPAD8 => Some("8"),
        VK_NUMPAD9 => Some("9"),
        VK_DECIMAL => Some("."),
        VK_SUBTRACT => Some("-"),
        _ => None,
    }
}

fn output_requires_candidates(output: &ConfigKeyOutput) -> bool {
    matches!(
        output,
        ConfigKeyOutput::Commit
            | ConfigKeyOutput::SelectCandidate
            | ConfigKeyOutput::SelectCandidateAt { .. }
            | ConfigKeyOutput::Symbol { .. }
            | ConfigKeyOutput::CommitTextAfterComposition { .. }
            | ConfigKeyOutput::AlternateTextAfterComposition { .. }
    )
}

fn is_non_editing_key(virtual_key: u16) -> bool {
    own_modifier(virtual_key) != 0 || matches!(virtual_key, VK_CAPITAL | VK_SNAPSHOT)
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

fn smart_digit_punctuation(text: String) -> String {
    match text.as_str() {
        "。" => ".".to_owned(),
        "：" => ":".to_owned(),
        "，" => ",".to_owned(),
        _ => text,
    }
}

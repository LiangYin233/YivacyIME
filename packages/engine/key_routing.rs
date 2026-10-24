//! Platform-neutral key decisions attached to one engine session.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use crate::{
    Action, ConfigCandidateNav, ConfigInputMode, ConfigKeyMapping, ConfigKeyMappingTrigger,
    ConfigKeyOutput, ConfigKeyPattern, ErrorCode, HandleResult, Session, Snapshot, YivacyError,
};

const SHIFT: u16 = 1;
const CONTROL: u16 = 2;
const ALT: u16 = 4;
const SUPER: u16 = 8;

/// Which edge of a physical key press is being routed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KeyEventPhase {
    /// The key was pressed.
    #[default]
    Down,
    /// The key was released.
    Up,
}

/// A normalized physical key stroke, without any operating-system types.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PhysicalKeyStroke {
    pub virtual_key: u16,
    pub scan_code: u16,
    pub extended: bool,
    pub repeat: bool,
    pub caps_lock: bool,
    pub unicode: Option<char>,
    pub modifiers: u16,
}

/// One physical key event sent to the engine session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyInputEvent {
    pub phase: KeyEventPhase,
    pub stroke: PhysicalKeyStroke,
}

/// Candidate information needed for a route decision.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyCandidateViewport {
    pub visible_ids: Vec<u32>,
    pub selected_id: Option<u32>,
}

/// Non-text state supplied by the host when asking the engine to route a key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyRoutingContext {
    pub input_mode: ConfigInputMode,
    pub viewport: Option<KeyCandidateViewport>,
    pub navigation_pending: bool,
}

/// Whether the host should consume the physical key after applying its result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyDisposition {
    Consume,
    PassThrough,
}

/// An action the host executes after applying the optional session snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyEffect {
    ToggleInputMode,
    Navigate { nav: ConfigCandidateNav },
}

/// Engine's decision for one key event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyRoutingDecision {
    pub disposition: KeyDisposition,
    pub effect: Option<KeyEffect>,
    pub snapshot: Option<Snapshot>,
    pub candidates_current: bool,
}

/// One input session plus the pressed-key state needed to pair key-up events.
pub struct EngineSession {
    session: Session,
    key_mappings: Vec<ConfigKeyMapping>,
    key_dispositions: HashMap<KeyIdentity, KeyDisposition>,
    alternating_mapping_uses_second: HashMap<usize, bool>,
    tap_mapping_gesture: TapMappingGesture,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct KeyIdentity {
    virtual_key: u16,
    scan_code: u16,
    extended: bool,
}

impl From<PhysicalKeyStroke> for KeyIdentity {
    fn from(stroke: PhysicalKeyStroke) -> Self {
        Self {
            virtual_key: stroke.virtual_key,
            scan_code: stroke.scan_code,
            extended: stroke.extended,
        }
    }
}

#[derive(Default)]
struct TapMappingGesture {
    tap_candidate: Option<(KeyIdentity, usize)>,
    chorded: bool,
}

impl TapMappingGesture {
    fn on_key_down(&mut self, stroke: PhysicalKeyStroke, mapping_index: Option<usize>) {
        let identity = KeyIdentity::from(stroke);
        if let Some((candidate, _)) = self.tap_candidate {
            if identity != candidate || stroke.repeat {
                self.chorded = true;
            }
            return;
        }
        if !stroke.repeat {
            if let Some(mapping_index) = mapping_index {
                self.tap_candidate = Some((identity, mapping_index));
                self.chorded = false;
            }
        }
    }

    fn on_key_up(&mut self, stroke: PhysicalKeyStroke) -> Option<usize> {
        let identity = KeyIdentity::from(stroke);
        let (candidate, mapping_index) = self.tap_candidate?;
        if candidate != identity {
            return None;
        }
        let mapping_index = (!self.chorded).then_some(mapping_index);
        self.tap_candidate = None;
        self.chorded = false;
        mapping_index
    }

    fn reset(&mut self) {
        self.tap_candidate = None;
        self.chorded = false;
    }
}

impl EngineSession {
    /// Associates configured mappings and route state with one input session.
    pub fn new(session: Session, key_mappings: Vec<ConfigKeyMapping>) -> Self {
        Self {
            session,
            key_mappings,
            key_dispositions: HashMap::new(),
            alternating_mapping_uses_second: HashMap::new(),
            tap_mapping_gesture: TapMappingGesture::default(),
        }
    }

    /// Routes one key event and updates the session when the engine consumes it.
    pub fn route_key_event(
        &mut self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match event.phase {
            KeyEventPhase::Down => self.route_key_down(event.stroke, context),
            KeyEventPhase::Up => self.route_key_up(event.stroke, context),
        }
    }

    /// Clears incomplete physical-key pairs while preserving the composition.
    pub fn reset_key_state(&mut self) {
        self.key_dispositions.clear();
        self.tap_mapping_gesture.reset();
    }

    fn route_key_down(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let identity = KeyIdentity::from(stroke);
        let composing = self.is_composing();
        let mapping = self
            .key_mappings
            .iter()
            .enumerate()
            .find(|(_, mapping)| key_matches(&mapping.key, stroke, context.input_mode, composing))
            .map(|(index, mapping)| (index, mapping.trigger, mapping.output.clone()));
        let tap_mapping_index = mapping.as_ref().and_then(|(index, trigger, _)| {
            (*trigger == ConfigKeyMappingTrigger::Tap).then_some(*index)
        });
        self.tap_mapping_gesture
            .on_key_down(stroke, tap_mapping_index);

        let decision = match mapping {
            Some((_, ConfigKeyMappingTrigger::Tap, output)) => {
                if context.navigation_pending && self.is_composing() && is_candidate_action(&output)
                {
                    self.decision(KeyDisposition::Consume, None, None)
                } else {
                    self.pass_through()
                }
            }
            Some((mapping_index, ConfigKeyMappingTrigger::Down, mapping)) => {
                self.apply_key_output(mapping_index, mapping, context, stroke)?
            }
            None if context.navigation_pending
                && (0x31..=0x37).contains(&stroke.virtual_key)
                && stroke.modifiers == 0 =>
            {
                self.decision(KeyDisposition::Consume, None, None)
            }
            None => self.route_builtin_key(stroke, context)?,
        };

        self.key_dispositions.insert(identity, decision.disposition);
        Ok(decision)
    }

    fn route_key_up(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let disposition = self
            .key_dispositions
            .remove(&KeyIdentity::from(stroke))
            .unwrap_or(KeyDisposition::PassThrough);
        let Some(mapping_index) = self.tap_mapping_gesture.on_key_up(stroke) else {
            return Ok(self.decision(disposition, None, None));
        };
        let Some(mapping) = self.key_mappings.get(mapping_index).cloned() else {
            return Ok(self.decision(disposition, None, None));
        };
        self.apply_key_output(mapping_index, mapping.output, context, stroke)
    }

    fn apply_key_output(
        &mut self,
        mapping_index: usize,
        output: ConfigKeyOutput,
        context: &KeyRoutingContext,
        stroke: PhysicalKeyStroke,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match output {
            ConfigKeyOutput::InsertCode { text } => self.apply_edit(Action::InsertText(text)),
            ConfigKeyOutput::CommitText { text } => self.apply_action(Action::CommitText(text)),
            ConfigKeyOutput::CommitTextAfterComposition { text } => {
                self.apply_mapped_text(text, context)
            }
            ConfigKeyOutput::AlternateTextAfterComposition { first, second } => {
                if stroke.repeat {
                    return Ok(self.decision(KeyDisposition::Consume, None, None));
                }
                let uses_second = self
                    .alternating_mapping_uses_second
                    .get(&mapping_index)
                    .copied()
                    .unwrap_or(false);
                let text = if uses_second { second } else { first };
                let decision = self.apply_mapped_text(text, context)?;
                self.alternating_mapping_uses_second
                    .insert(mapping_index, !uses_second);
                Ok(decision)
            }
            ConfigKeyOutput::Backspace => {
                if self.is_composing() {
                    self.apply_edit(Action::Backspace)
                } else {
                    Ok(self.pass_through())
                }
            }
            ConfigKeyOutput::Delete => {
                if self.is_composing() {
                    self.apply_edit(Action::Delete)
                } else {
                    Ok(self.pass_through())
                }
            }
            ConfigKeyOutput::Cancel => {
                if self.is_composing() {
                    self.apply_action(Action::Cancel)
                } else {
                    Ok(self.pass_through())
                }
            }
            ConfigKeyOutput::Commit => self.commit_active(context),
            ConfigKeyOutput::SelectCandidate => self.select_current_candidate(context),
            ConfigKeyOutput::MoveCursor { delta } if self.is_composing() => {
                self.apply_action(Action::MoveCursor { delta })
            }
            ConfigKeyOutput::MoveCursor { .. } => Ok(self.pass_through()),
            ConfigKeyOutput::Navigate { nav } => Ok(self.navigate(nav)),
            ConfigKeyOutput::ToggleInputMode => Ok(self.decision(
                KeyDisposition::Consume,
                Some(KeyEffect::ToggleInputMode),
                None,
            )),
            ConfigKeyOutput::PassThrough => self.pass_key_to_host(stroke),
        }
    }

    fn apply_mapped_text(
        &mut self,
        text: String,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            return self.apply_action(Action::CommitText(text));
        }
        if !self.session.candidates_current() || context.navigation_pending {
            let raw_preedit = self.session.snapshot().preedit.clone();
            return self.apply_action(Action::CommitText(format!("{raw_preedit}{text}")));
        }

        let mut decision = self.commit_active(context)?;
        if self.is_composing() {
            decision = self.apply_action(Action::Commit)?;
        }
        if let Some(committed) = decision
            .snapshot
            .as_mut()
            .and_then(|snapshot| snapshot.committed.as_mut())
        {
            committed.text.push_str(&text);
        }
        Ok(decision)
    }

    fn route_builtin_key(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let vk = stroke.virtual_key;
        let composing = self.is_composing();
        if has_host_shortcut(stroke.modifiers) {
            return Ok(self.pass_through());
        }
        if context.input_mode == ConfigInputMode::English {
            return self.pass_key_to_host(stroke);
        }
        match vk {
            0x08 if composing => self.apply_edit(Action::Backspace),
            0x2e if composing => self.apply_edit(Action::Delete),
            0x1b if composing => self.apply_action(Action::Cancel),
            0x21 if composing => Ok(self.navigate(ConfigCandidateNav::Page { delta: -1 })),
            0x22 if composing => Ok(self.navigate(ConfigCandidateNav::Page { delta: 1 })),
            0x30 | 0x38 | 0x39 | 0x60 | 0x68 | 0x69
                if composing && stroke.modifiers & SHIFT == 0 =>
            {
                Ok(self.decision(KeyDisposition::Consume, None, None))
            }
            0x31..=0x37 if composing && stroke.modifiers & SHIFT == 0 => {
                let ordinal = usize::from(vk - 0x30);
                if !self.session.candidates_current() {
                    Ok(self.decision(KeyDisposition::Consume, None, None))
                } else if let Some(id) = self.candidate_at(context, ordinal) {
                    self.commit_candidate(id)
                } else {
                    self.pass_key_to_host(stroke)
                }
            }
            0x41..=0x5a => {
                let character = stroke
                    .unicode
                    .or_else(|| char::from_u32(u32::from(vk + 32)));
                match character {
                    Some(character) if composing && character.is_ascii_alphabetic() => self
                        .apply_edit(Action::Key(crate::KeyStroke {
                            virtual_key: stroke.virtual_key,
                            unicode: Some(character.to_ascii_lowercase()),
                            modifiers: crate::Modifiers(stroke.modifiers),
                        })),
                    Some(character)
                        if character.is_ascii_lowercase()
                            && !stroke.caps_lock
                            && stroke.modifiers & SHIFT == 0 =>
                    {
                        self.apply_edit(Action::Key(crate::KeyStroke {
                            virtual_key: stroke.virtual_key,
                            unicode: Some(character),
                            modifiers: crate::Modifiers(stroke.modifiers),
                        }))
                    }
                    _ => self.pass_key_to_host(stroke),
                }
            }
            _ if composing && is_text_key(stroke) => self.pass_key_to_host(stroke),
            _ => Ok(self.pass_through()),
        }
    }

    fn apply_edit(&mut self, action: Action) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.session.edit(action)?;
        Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
    }

    fn apply_action(&mut self, action: Action) -> Result<KeyRoutingDecision, YivacyError> {
        match self.session.handle(action) {
            Ok(result) => {
                Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
            }
            Err(failure) if failure.code() == ErrorCode::NoComposition => Ok(self.pass_through()),
            Err(failure) => Err(failure),
        }
    }

    fn commit_active(
        &mut self,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            return Ok(self.pass_through());
        }
        if context.navigation_pending {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        if !self.session.candidates_current() {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        if let Some(id) = self.selected_candidate(context) {
            return self.commit_candidate(id);
        }
        self.apply_action(Action::Commit)
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            return Ok(self.pass_through());
        }
        if context.navigation_pending {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        if !self.session.candidates_current() {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        match self.selected_candidate(context) {
            Some(id) => self.commit_candidate(id),
            None => Ok(self.decision(KeyDisposition::Consume, None, None)),
        }
    }

    fn candidate_at(&self, context: &KeyRoutingContext, ordinal: usize) -> Option<u32> {
        if ordinal == 0 || !self.session.candidates_current() {
            return None;
        }
        let candidate_id = match &context.viewport {
            Some(viewport) => *viewport.visible_ids.get(ordinal - 1)?,
            None => self.session.snapshot().candidates.get(ordinal - 1)?.id,
        };
        self.session
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.id == candidate_id)
            .then_some(candidate_id)
    }

    fn selected_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        if !self.session.candidates_current() {
            return None;
        }
        let id = match &context.viewport {
            Some(viewport) => viewport
                .selected_id
                .or_else(|| viewport.visible_ids.first().copied())?,
            None => self.session.snapshot().candidates.first()?.id,
        };
        self.session
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.id == id)
            .then_some(id)
    }

    fn commit_candidate(&mut self, id: u32) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.session.commit_candidate(id)?;
        Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
    }

    fn navigate(&self, nav: ConfigCandidateNav) -> KeyRoutingDecision {
        if !self.is_composing() || self.session.snapshot().candidates.is_empty() {
            return self.pass_through();
        }
        self.decision(
            KeyDisposition::Consume,
            Some(KeyEffect::Navigate { nav }),
            None,
        )
    }

    fn pass_through(&self) -> KeyRoutingDecision {
        self.decision(KeyDisposition::PassThrough, None, None)
    }

    fn pass_key_to_host(
        &mut self,
        stroke: PhysicalKeyStroke,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() || !is_text_key(stroke) {
            return Ok(self.pass_through());
        }
        let raw = self.session.snapshot().preedit.clone();
        let result = self.session.handle(Action::CommitText(raw))?;
        Ok(self.decision_from_handle_result(KeyDisposition::PassThrough, None, result))
    }

    fn decision_from_handle_result(
        &self,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        result: HandleResult,
    ) -> KeyRoutingDecision {
        self.decision(disposition, effect, Some(result.snapshot))
    }

    fn decision(
        &self,
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
        snapshot: Option<Snapshot>,
    ) -> KeyRoutingDecision {
        KeyRoutingDecision {
            disposition,
            effect,
            snapshot,
            candidates_current: self.session.candidates_current(),
        }
    }

    fn is_composing(&self) -> bool {
        !self.session.snapshot().preedit.is_empty()
    }
}

impl Deref for EngineSession {
    type Target = Session;

    fn deref(&self) -> &Self::Target {
        &self.session
    }
}

impl DerefMut for EngineSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.session
    }
}

/// Reports whether this key's mapped action can invalidate an active refresh.
pub fn input_invalidates_refresh(
    mappings: &[ConfigKeyMapping],
    stroke: PhysicalKeyStroke,
    mode: ConfigInputMode,
    phase: KeyEventPhase,
    composing: bool,
) -> bool {
    if let Some(mapping) = mappings
        .iter()
        .find(|mapping| key_matches(&mapping.key, stroke, mode, composing))
    {
        let fires_on_phase = matches!(
            (mapping.trigger, phase),
            (ConfigKeyMappingTrigger::Down, KeyEventPhase::Down)
                | (ConfigKeyMappingTrigger::Tap, KeyEventPhase::Up)
        );
        return fires_on_phase
            && matches!(
                mapping.output,
                ConfigKeyOutput::InsertCode { .. }
                    | ConfigKeyOutput::Backspace
                    | ConfigKeyOutput::Delete
                    | ConfigKeyOutput::MoveCursor { .. }
                    | ConfigKeyOutput::Cancel
            );
    }
    if phase != KeyEventPhase::Down
        || mode != ConfigInputMode::Chinese
        || has_host_shortcut(stroke.modifiers)
    {
        return false;
    }
    if matches!(stroke.virtual_key, 0x08 | 0x2e | 0x1b) {
        return true;
    }
    let character = stroke
        .unicode
        .or_else(|| char::from_u32(u32::from(stroke.virtual_key + 32)));
    (0x41..=0x5a).contains(&stroke.virtual_key)
        && character.is_some_and(|character| character.is_ascii_alphabetic())
}

fn key_matches(
    key: &ConfigKeyPattern,
    stroke: PhysicalKeyStroke,
    mode: ConfigInputMode,
    composing: bool,
) -> bool {
    // Windows reports both Shift keys as VK_SHIFT and identifies the side by scan code.
    (key.virtual_key == stroke.virtual_key
        || matches!(
            (key.virtual_key, stroke.virtual_key, stroke.scan_code),
            (0xa0, 0x10, 0x2a) | (0xa1, 0x10, 0x36)
        ))
        && key.scan_code.is_none_or(|value| value == stroke.scan_code)
        && key.extended.is_none_or(|value| value == stroke.extended)
        && key
            .unicode
            .is_none_or(|value| Some(value) == stroke.unicode)
        && key.modifiers.0 == stroke.modifiers
        && key.input_mode.is_none_or(|value| value == mode)
        && key.when_composing.is_none_or(|value| value == composing)
}

fn is_candidate_action(output: &ConfigKeyOutput) -> bool {
    matches!(
        output,
        ConfigKeyOutput::Commit | ConfigKeyOutput::SelectCandidate
    )
}

fn has_host_shortcut(modifiers: u16) -> bool {
    modifiers & (CONTROL | ALT | SUPER) != 0
}

fn is_text_key(stroke: PhysicalKeyStroke) -> bool {
    stroke
        .unicode
        .is_some_and(|character| !character.is_control())
        || is_printable_key(stroke.virtual_key)
}

fn is_printable_key(virtual_key: u16) -> bool {
    matches!(
        virtual_key,
        0x20 | 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x6f | 0xba..=0xc0 | 0xdb..=0xde | 0xe2
    )
}

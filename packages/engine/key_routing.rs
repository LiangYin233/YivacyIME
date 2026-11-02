//! Platform-neutral key decisions attached to one engine session.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use crate::{
    Action, Candidate, CandidateSource, ConfigCandidateNav, ConfigInputMode, ConfigKeyMapping,
    ConfigKeyMappingTrigger, ConfigKeyOutput, ConfigKeyPattern, ErrorCode, HandleResult, Session,
    Snapshot, YivacyError,
};
use yivacy_types::key_codes::*;
use yivacy_types::virtual_key_matches;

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
    /// True when this decision replaces the published candidate contents.
    pub candidates_changed: bool,
}

#[derive(Clone, Debug)]
enum KeyIntent {
    ExtensionEntry,
    Mapping {
        index: usize,
        trigger: ConfigKeyMappingTrigger,
        output: ConfigKeyOutput,
    },
    Unmapped,
}

/// One input session plus the pressed-key state needed to pair key-up events.
pub struct EngineSession {
    pending_text: Option<String>,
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
    fn on_key_down(
        &mut self,
        stroke: PhysicalKeyStroke,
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
        if !stroke.repeat {
            if let Some(mapping_index) = mapping_index {
                self.tap_candidate = Some((identity, mapping_index));
                self.chorded = other_keys_down;
            }
        }
    }

    fn mapping_on_key_up(&self, stroke: PhysicalKeyStroke) -> Option<usize> {
        let (candidate, mapping_index) = self.tap_candidate?;
        (candidate == KeyIdentity::from(stroke) && !self.chorded).then_some(mapping_index)
    }

    fn on_key_up(&mut self, stroke: PhysicalKeyStroke) -> Option<usize> {
        let identity = KeyIdentity::from(stroke);
        let (candidate, _) = self.tap_candidate?;
        if candidate != identity {
            return None;
        }
        let mapping_index = self.mapping_on_key_up(stroke);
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
            pending_text: None,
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
        let result = match event.phase {
            KeyEventPhase::Down => self.route_key_down(event.stroke, context),
            KeyEventPhase::Up => self.route_key_up(event.stroke, context),
        };
        if event.phase == KeyEventPhase::Down
            && result
                .as_ref()
                .is_err_and(|error| error.code() == ErrorCode::ResourceLimit)
        {
            self.key_dispositions
                .insert(KeyIdentity::from(event.stroke), KeyDisposition::Consume);
        }
        result
    }

    /// Clears incomplete physical-key pairs while preserving the composition.
    pub fn reset_key_state(&mut self) {
        self.key_dispositions.clear();
        self.tap_mapping_gesture.reset();
    }

    /// Candidate-dependent keys wait on the query worker before changing key state.
    pub fn key_requires_candidates(
        &self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> bool {
        match self.key_intent_for_preflight(event, context) {
            KeyIntent::ExtensionEntry => false,
            _ if self.pending_text.is_some() => true,
            KeyIntent::Mapping {
                trigger, output, ..
            } => {
                matches!(
                    (event.phase, trigger),
                    (KeyEventPhase::Down, ConfigKeyMappingTrigger::Down)
                        | (KeyEventPhase::Up, ConfigKeyMappingTrigger::Tap)
                ) && self.is_composing()
                    && !self.session.candidates_current()
                    && (is_candidate_action(&output)
                        || matches!(
                            output,
                            ConfigKeyOutput::CommitTextAfterComposition { .. }
                                | ConfigKeyOutput::AlternateTextAfterComposition { .. }
                        ))
            }
            KeyIntent::Unmapped => false,
        }
    }

    fn key_intent_for_preflight(
        &self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> KeyIntent {
        if event.phase == KeyEventPhase::Up {
            return self
                .tap_mapping_gesture
                .mapping_on_key_up(event.stroke)
                .and_then(|index| self.key_mappings.get(index).map(|mapping| (index, mapping)))
                .map_or(KeyIntent::Unmapped, |(index, mapping)| KeyIntent::Mapping {
                    index,
                    trigger: ConfigKeyMappingTrigger::Tap,
                    output: mapping.output.clone(),
                });
        }
        self.resolve_key_intent(event, context)
    }

    /// Resolves a key once for both candidate preflight and stateful routing.
    fn resolve_key_intent(&self, event: KeyInputEvent, context: &KeyRoutingContext) -> KeyIntent {
        let composing = self.is_composing();
        let mapping = self
            .key_mappings
            .iter()
            .enumerate()
            .find_map(|(index, mapping)| {
                if key_matches(&mapping.key, event.stroke, context.input_mode, composing) {
                    Some(KeyIntent::Mapping {
                        index,
                        trigger: mapping.trigger,
                        output: mapping.output.clone(),
                    })
                } else {
                    None
                }
            });

        if event.phase == KeyEventPhase::Down
            && context.input_mode == ConfigInputMode::Chinese
            && event.stroke.unicode == Some('\\')
            && self.session.can_enter_extension_mode()
        {
            let has_default_separator_mapping = match &mapping {
                Some(KeyIntent::Mapping {
                    index,
                    trigger: ConfigKeyMappingTrigger::Down,
                    output: ConfigKeyOutput::CommitTextAfterComposition { text },
                }) if text == "、" && event.stroke.modifiers == 0 => {
                    let key = &self.key_mappings[*index].key;
                    key.virtual_key == VK_OEM_5
                        && key.scan_code.is_none()
                        && key.extended.is_none()
                        && key.unicode.is_none()
                        && key.modifiers.0 == 0
                        && key.input_mode == Some(ConfigInputMode::Chinese)
                        && key.when_composing.is_none()
                }
                _ => false,
            };
            if has_default_separator_mapping {
                return KeyIntent::ExtensionEntry;
            }
        }

        mapping.unwrap_or(KeyIntent::Unmapped)
    }

    pub fn pending_text(&self) -> bool {
        self.pending_text.is_some()
    }

    pub fn refresh_candidates(&mut self) -> Result<HandleResult, YivacyError> {
        let query = self.session.prepare_candidate_query(std::sync::Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        ))?;
        let result = query
            .run()?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        self.complete_candidate_query(result)?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))
    }

    pub fn complete_candidate_query(
        &mut self,
        result: yivacy_runtime::CandidateQueryResult,
    ) -> Result<Option<HandleResult>, YivacyError> {
        let Some(text) = self.pending_text.as_deref() else {
            return self.session.apply_candidate_query(result);
        };
        match self.session.apply_candidate_query_with_suffix(result, text) {
            Ok(Some(applied)) => {
                self.pending_text = None;
                Ok(Some(applied))
            }
            Ok(None) => Ok(None),
            Err(error) if error.code() == ErrorCode::ResourceLimit => {
                self.pending_text = None;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn route_key_down(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        let identity = KeyIdentity::from(stroke);
        let intent = self.resolve_key_intent(
            KeyInputEvent {
                phase: KeyEventPhase::Down,
                stroke,
            },
            context,
        );
        let tap_mapping_index = match &intent {
            KeyIntent::Mapping {
                index,
                trigger: ConfigKeyMappingTrigger::Tap,
                ..
            } => Some(*index),
            _ => None,
        };
        let other_keys_down = self
            .key_dispositions
            .keys()
            .any(|pressed| *pressed != identity);
        self.tap_mapping_gesture
            .on_key_down(stroke, tap_mapping_index, other_keys_down);

        let decision = match intent {
            KeyIntent::ExtensionEntry => {
                let result = self.session.enter_extension_mode()?;
                self.decision_from_handle_result(KeyDisposition::Consume, None, result)
            }
            KeyIntent::Mapping {
                trigger: ConfigKeyMappingTrigger::Tap,
                output,
                ..
            } => {
                if context.navigation_pending && self.is_composing() && is_candidate_action(&output)
                {
                    self.decision(KeyDisposition::Consume, None, None)
                } else {
                    self.pass_through()
                }
            }
            KeyIntent::Mapping {
                index: mapping_index,
                trigger: ConfigKeyMappingTrigger::Down,
                output,
            } => self.apply_key_output(mapping_index, output, context, stroke)?,
            KeyIntent::Unmapped if self.session.is_extension_mode() => self.cancel_for_host()?,
            KeyIntent::Unmapped => self.pass_through(),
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
        let toggle_input_mode = matches!(mapping.output, ConfigKeyOutput::ToggleInputMode);
        let mut decision = self.apply_key_output(mapping_index, mapping.output, context, stroke)?;
        if toggle_input_mode {
            decision.disposition = disposition;
        }
        Ok(decision)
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
            ConfigKeyOutput::Commit => self.commit_active_with_suffix(context, ""),
            ConfigKeyOutput::SelectCandidate => self.select_current_candidate(context),
            ConfigKeyOutput::SelectCandidateAt { ordinal } => {
                self.select_candidate_at(context, usize::from(ordinal), stroke)
            }
            ConfigKeyOutput::MoveCursor { delta } if self.is_composing() => {
                self.apply_edit(Action::MoveCursor { delta })
            }
            ConfigKeyOutput::MoveCursor { .. } => Ok(self.pass_through()),
            ConfigKeyOutput::Navigate { nav } => Ok(self.navigate(nav)),
            ConfigKeyOutput::ToggleInputMode => {
                if self.session.is_extension_mode() {
                    let result = self.session.handle(Action::Cancel)?;
                    Ok(self.decision_from_handle_result(
                        KeyDisposition::Consume,
                        Some(KeyEffect::ToggleInputMode),
                        result,
                    ))
                } else {
                    Ok(self.decision(
                        KeyDisposition::Consume,
                        Some(KeyEffect::ToggleInputMode),
                        None,
                    ))
                }
            }
            ConfigKeyOutput::PassThrough => self.pass_key_to_host(stroke),
            ConfigKeyOutput::Consume => Ok(self.decision(KeyDisposition::Consume, None, None)),
        }
    }

    fn apply_mapped_text(
        &mut self,
        text: String,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if self.session.is_extension_mode() {
            return self.commit_active_with_suffix(context, &text);
        }
        if !self.is_composing() {
            return self.apply_action(Action::CommitText(text));
        }
        if !self.session.candidates_current() || context.navigation_pending {
            let raw_preedit = self.session.snapshot().preedit.clone();
            return self.apply_action(Action::CommitText(format!("{raw_preedit}{text}")));
        }

        let decision = self.commit_active_with_suffix(context, &text)?;
        if self.is_composing() {
            self.pending_text = Some(text);
            return Ok(decision);
        }
        Ok(decision)
    }

    fn apply_edit(&mut self, action: Action) -> Result<KeyRoutingDecision, YivacyError> {
        let was_extension = self.session.is_extension_mode();
        let result = self.session.edit(action)?;
        let mut decision = self.decision_from_handle_result(KeyDisposition::Consume, None, result);
        let is_extension = self.session.is_extension_mode();
        decision.candidates_changed = was_extension != is_extension || !self.is_composing();
        Ok(decision)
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

    fn commit_active_with_suffix(
        &mut self,
        context: &KeyRoutingContext,
        suffix: &str,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            return Ok(self.pass_through());
        }
        if context.navigation_pending || !self.session.candidates_current() {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        let extension = self.session.is_extension_mode();
        if extension && self.session.snapshot().candidates.is_empty() {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        let selected = self.selected_candidate(context).or_else(|| {
            if extension {
                None
            } else {
                self.first_selectable_candidate(context)
            }
        });
        let result = match selected {
            Some(id) => self
                .session
                .select_candidate_deferred_with_suffix(id, suffix)?,
            None => self.session.commit_with_suffix(suffix)?,
        };
        Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            return Ok(self.pass_through());
        }
        if context.navigation_pending || !self.session.candidates_current() {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        let selected = self
            .selected_candidate(context)
            .or_else(|| self.first_selectable_candidate(context));
        match selected {
            Some(id) => self.commit_candidate(id),
            None => Ok(self.decision(KeyDisposition::Consume, None, None)),
        }
    }

    fn select_candidate_at(
        &mut self,
        context: &KeyRoutingContext,
        ordinal: usize,
        stroke: PhysicalKeyStroke,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if !self.is_composing() {
            return Ok(self.pass_through());
        }
        if context.navigation_pending || !self.session.candidates_current() {
            return Ok(self.decision(KeyDisposition::Consume, None, None));
        }
        match self.candidate_at(context, ordinal) {
            Some(id) => self.commit_candidate(id),
            None if self.session.is_extension_mode() => {
                Ok(self.decision(KeyDisposition::Consume, None, None))
            }
            None => self.pass_key_to_host(stroke),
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
        let id = context.viewport.as_ref()?.selected_id?;
        self.session
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.id == id)
            .then_some(id)
    }

    fn first_selectable_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        let allow_generated = self.session.is_extension_mode();
        let candidates = &self.session.snapshot().candidates;
        let selectable = |candidate: &&Candidate| {
            allow_generated || candidate.source != CandidateSource::Generated
        };
        match &context.viewport {
            Some(viewport) => viewport.visible_ids.iter().find_map(|id| {
                candidates
                    .iter()
                    .find(|candidate| candidate.id == *id)
                    .filter(selectable)
                    .map(|candidate| candidate.id)
            }),
            None => candidates
                .iter()
                .find(selectable)
                .map(|candidate| candidate.id),
        }
    }

    fn commit_candidate(&mut self, id: u32) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.session.select_candidate_deferred(id)?;
        Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
    }

    fn navigate(&self, nav: ConfigCandidateNav) -> KeyRoutingDecision {
        if !self.is_composing() {
            return self.pass_through();
        }
        if self.session.snapshot().candidates.is_empty() {
            return if self.session.is_extension_mode() {
                self.decision(KeyDisposition::Consume, None, None)
            } else {
                self.pass_through()
            };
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
        if self.session.is_extension_mode() {
            return self.cancel_for_host();
        }
        if !self.is_composing() || !is_text_key(stroke) {
            return Ok(self.pass_through());
        }
        let raw = self.session.snapshot().preedit.clone();
        let result = self.session.handle(Action::CommitText(raw))?;
        Ok(self.decision_from_handle_result(KeyDisposition::PassThrough, None, result))
    }

    fn cancel_for_host(&mut self) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.session.handle(Action::Cancel)?;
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
            candidates_changed: snapshot.is_some(),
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

fn key_matches(
    key: &ConfigKeyPattern,
    stroke: PhysicalKeyStroke,
    mode: ConfigInputMode,
    composing: bool,
) -> bool {
    virtual_key_matches(
        key.virtual_key,
        stroke.virtual_key,
        stroke.scan_code,
        stroke.extended,
    ) && key.scan_code.is_none_or(|value| value == stroke.scan_code)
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
        ConfigKeyOutput::Commit
            | ConfigKeyOutput::SelectCandidate
            | ConfigKeyOutput::SelectCandidateAt { .. }
    )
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
        VK_SPACE | VK_0..=VK_9 | VK_A..=VK_Z | VK_NUMPAD0..=VK_DIVIDE | VK_OEM_1..=VK_OEM_3 | VK_OEM_4..=VK_OEM_7 | VK_OEM_102
    )
}

//! Platform-neutral key decisions attached to one engine session.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::session::BatchTransition;
use crate::{
    Action, Candidate, CandidateQuery, CandidateQueryResult, CandidateSource, ConfigCandidateNav,
    ConfigInputMode, ConfigKeyMapping, ConfigKeyMappingTrigger, ConfigKeyOutput, ConfigKeyPattern,
    ErrorCode, HandleResult, Session, Snapshot, YivacyError,
};
use yivacy_types::key_codes::*;
use yivacy_types::virtual_key_matches;
pub use yivacy_types::KeyEventPhase;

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

/// Opaque continuation for a key route paused on off-thread candidate computation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyRouteContinuation {
    kind: KeyRouteContinuationKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum KeyRouteContinuationKind {
    AwaitCandidates {
        event: KeyInputEvent,
        context: KeyRoutingContext,
    },
    CommitSuffix {
        partial_decision: KeyRoutingDecision,
        suffix: String,
    },
}

/// Result of attempting to route one physical key event.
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
            Self::PendingQuery { continuation, .. } => f
                .debug_struct("PendingQuery")
                .field("continuation", continuation)
                .finish_non_exhaustive(),
        }
    }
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

/// Pressed-key and alternating-mapping state owned by one [`Session`].
#[derive(Default)]
pub(super) struct KeyRouteState {
    key_mappings: Vec<ConfigKeyMapping>,
    key_dispositions: HashMap<KeyIdentity, KeyDisposition>,
    alternating_mapping_uses_second: HashMap<usize, bool>,
    tap_mapping_gesture: TapMappingGesture,
}

impl KeyRouteState {
    pub(super) fn new(key_mappings: Vec<ConfigKeyMapping>) -> Self {
        Self {
            key_mappings,
            key_dispositions: HashMap::new(),
            alternating_mapping_uses_second: HashMap::new(),
            tap_mapping_gesture: TapMappingGesture::default(),
        }
    }

    fn reset(&mut self) {
        self.key_dispositions.clear();
        self.tap_mapping_gesture.reset();
    }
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
        let matched = self.mapping_on_key_up(stroke);
        if self
            .tap_candidate
            .is_some_and(|(candidate, _)| candidate == identity)
        {
            self.reset();
        }
        matched
    }

    fn reset(&mut self) {
        self.tap_candidate = None;
        self.chorded = false;
    }
}

impl Session {
    /// Routes one key event immediately if candidates are ready, or returns a pending candidate query.
    pub fn route_key_event(
        &mut self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        match event.phase {
            KeyEventPhase::Down => {
                let intent = self.resolve_key_down_intent(event.stroke, context);
                if !context.navigation_pending && self.key_down_intent_requires_candidates(&intent)
                {
                    return self.pending_key_query(KeyRouteContinuationKind::AwaitCandidates {
                        event,
                        context: context.clone(),
                    });
                }
                self.finish_key_down(event.stroke, context, intent)
            }
            KeyEventPhase::Up => {
                if !context.navigation_pending && self.key_up_requires_candidates(event.stroke) {
                    return self.pending_key_query(KeyRouteContinuationKind::AwaitCandidates {
                        event,
                        context: context.clone(),
                    });
                }
                self.route_key_up(event.stroke, context)
            }
        }
    }

    /// Resumes a deferred key route once its candidate query completes or is cancelled.
    pub fn resume_key_route(
        &mut self,
        result: Option<CandidateQueryResult>,
        continuation: KeyRouteContinuation,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        self.ensure_owner_thread()?;
        let computation = result.and_then(|query_result| self.accept_candidate_query(query_result));
        match continuation.kind {
            KeyRouteContinuationKind::AwaitCandidates { event, context } => {
                let Some(computation) = computation else {
                    return Ok(KeyRouteOutcome::Decision(self.decision(
                        KeyDisposition::Consume,
                        None,
                        None,
                    )));
                };
                self.publish(BatchTransition::Replace(computation), None, None);
                self.route_key_event(event, &context)
            }
            KeyRouteContinuationKind::CommitSuffix {
                mut partial_decision,
                suffix,
            } => {
                let Some(computation) = computation else {
                    partial_decision.snapshot = Some(self.snapshot().clone());
                    partial_decision.candidates_current = self.candidates_current();
                    partial_decision.candidates_changed = false;
                    return Ok(KeyRouteOutcome::Decision(partial_decision));
                };
                match self.commit_computed_candidates(computation, &suffix) {
                    Ok(result) => Ok(KeyRouteOutcome::Decision(self.decision_from_handle_result(
                        KeyDisposition::Consume,
                        None,
                        result,
                    ))),
                    Err(error) if error.code() == ErrorCode::ResourceLimit => {
                        Ok(KeyRouteOutcome::Decision(partial_decision))
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }

    fn pending_key_query(
        &mut self,
        kind: KeyRouteContinuationKind,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let query = self.prepare_candidate_query(Arc::new(AtomicBool::new(false)))?;
        Ok(KeyRouteOutcome::PendingQuery {
            query,
            continuation: KeyRouteContinuation { kind },
        })
    }

    /// Clears incomplete physical-key pairs while preserving the composition.
    pub fn reset_key_state(&mut self) {
        self.key_state_mut().reset();
    }

    fn key_down_intent_requires_candidates(&self, intent: &KeyIntent) -> bool {
        match intent {
            KeyIntent::ExtensionEntry => false,
            KeyIntent::Mapping {
                trigger: ConfigKeyMappingTrigger::Down,
                output,
                ..
            } => {
                self.is_composing()
                    && !self.candidates_current()
                    && output_requires_candidates(output)
            }
            KeyIntent::Mapping { .. } | KeyIntent::Unmapped => false,
        }
    }

    fn key_up_requires_candidates(&self, stroke: PhysicalKeyStroke) -> bool {
        self.is_composing()
            && !self.candidates_current()
            && self
                .key_state()
                .tap_mapping_gesture
                .mapping_on_key_up(stroke)
                .and_then(|index| self.key_state().key_mappings.get(index))
                .is_some_and(|mapping| output_requires_candidates(&mapping.output))
    }

    /// Resolves key-down intent once across preflight and stateful execution.
    fn resolve_key_down_intent(
        &self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
    ) -> KeyIntent {
        let composing = self.is_composing();
        let mapping =
            self.key_state()
                .key_mappings
                .iter()
                .enumerate()
                .find_map(|(index, mapping)| {
                    if key_matches(&mapping.key, stroke, context.input_mode, composing) {
                        Some(KeyIntent::Mapping {
                            index,
                            trigger: mapping.trigger,
                            output: mapping.output.clone(),
                        })
                    } else {
                        None
                    }
                });

        if context.input_mode == ConfigInputMode::Chinese
            && stroke.unicode == Some('\\')
            && self.can_enter_extension_mode()
            && self.is_default_separator_mapping(&mapping, stroke)
        {
            return KeyIntent::ExtensionEntry;
        }

        mapping.unwrap_or(KeyIntent::Unmapped)
    }

    /// Returns whether the resolved mapping is the shipped `\` separator that opens extension mode.
    fn is_default_separator_mapping(
        &self,
        mapping: &Option<KeyIntent>,
        stroke: PhysicalKeyStroke,
    ) -> bool {
        let Some(KeyIntent::Mapping {
            index,
            trigger: ConfigKeyMappingTrigger::Down,
            output: ConfigKeyOutput::CommitTextAfterComposition { text },
        }) = mapping
        else {
            return false;
        };
        if text != DEFAULT_SEPARATOR_TEXT || stroke.modifiers != 0 {
            return false;
        }
        let key = &self.key_state().key_mappings[*index].key;
        key.virtual_key == VK_OEM_5
            && key.scan_code.is_none()
            && key.extended.is_none()
            && key.unicode.is_none()
            && key.modifiers.0 == 0
            && key.input_mode == Some(ConfigInputMode::Chinese)
            && key.when_composing.is_none()
    }

    fn finish_key_down(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
        intent: KeyIntent,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let result = self.route_key_down_with_intent(stroke, context, intent);
        if result
            .as_ref()
            .is_err_and(|error| error.code() == ErrorCode::ResourceLimit)
        {
            self.key_state_mut()
                .key_dispositions
                .insert(KeyIdentity::from(stroke), KeyDisposition::Consume);
        }
        result
    }

    fn route_key_down_with_intent(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
        intent: KeyIntent,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let identity = KeyIdentity::from(stroke);
        let tap_mapping_index = match &intent {
            KeyIntent::Mapping {
                index,
                trigger: ConfigKeyMappingTrigger::Tap,
                ..
            } => Some(*index),
            _ => None,
        };
        let key_state = self.key_state_mut();
        let other_keys_down = key_state
            .key_dispositions
            .keys()
            .any(|pressed| *pressed != identity);
        key_state
            .tap_mapping_gesture
            .on_key_down(stroke, tap_mapping_index, other_keys_down);

        let outcome = match intent {
            KeyIntent::Mapping {
                index: mapping_index,
                trigger: ConfigKeyMappingTrigger::Down,
                output,
            } => self.apply_key_output(mapping_index, output, context, stroke)?,
            other => KeyRouteOutcome::Decision(match other {
                KeyIntent::ExtensionEntry => {
                    let result = self.enter_extension_mode()?;
                    self.decision_from_handle_result(KeyDisposition::Consume, None, result)
                }
                KeyIntent::Mapping {
                    trigger: ConfigKeyMappingTrigger::Tap,
                    output,
                    ..
                } if context.navigation_pending
                    && self.is_composing()
                    && is_candidate_action(&output) =>
                {
                    self.decision(KeyDisposition::Consume, None, None)
                }
                KeyIntent::Mapping { .. } => self.pass_through(),
                KeyIntent::Unmapped if self.is_extension_mode() => self.cancel_for_host()?,
                KeyIntent::Unmapped => self.pass_through(),
            }),
        };

        let disposition = match &outcome {
            KeyRouteOutcome::Decision(decision) => decision.disposition,
            KeyRouteOutcome::PendingQuery { .. } => KeyDisposition::Consume,
        };
        self.key_state_mut()
            .key_dispositions
            .insert(identity, disposition);
        Ok(outcome)
    }

    fn route_key_up(
        &mut self,
        stroke: PhysicalKeyStroke,
        context: &KeyRoutingContext,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let disposition = self
            .key_state_mut()
            .key_dispositions
            .remove(&KeyIdentity::from(stroke))
            .unwrap_or(KeyDisposition::PassThrough);
        let Some((mapping_index, output)) = self
            .key_state_mut()
            .tap_mapping_gesture
            .on_key_up(stroke)
            .and_then(|index| {
                self.key_state()
                    .key_mappings
                    .get(index)
                    .map(|mapping| (index, mapping.output.clone()))
            })
        else {
            return Ok(KeyRouteOutcome::Decision(self.decision(
                disposition,
                None,
                None,
            )));
        };
        let toggle_input_mode = matches!(output, ConfigKeyOutput::ToggleInputMode);
        let mut outcome = self.apply_key_output(mapping_index, output, context, stroke)?;
        if toggle_input_mode {
            if let KeyRouteOutcome::Decision(decision) = &mut outcome {
                decision.disposition = disposition;
            }
        }
        Ok(outcome)
    }

    fn apply_key_output(
        &mut self,
        mapping_index: usize,
        output: ConfigKeyOutput,
        context: &KeyRoutingContext,
        stroke: PhysicalKeyStroke,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        match output {
            ConfigKeyOutput::CommitTextAfterComposition { text } => {
                self.apply_mapped_text(text, context)
            }
            ConfigKeyOutput::AlternateTextAfterComposition { first, second } => {
                if stroke.repeat {
                    return Ok(KeyRouteOutcome::Decision(self.decision(
                        KeyDisposition::Consume,
                        None,
                        None,
                    )));
                }
                let uses_second = self
                    .key_state()
                    .alternating_mapping_uses_second
                    .get(&mapping_index)
                    .copied()
                    .unwrap_or(false);
                let text = if uses_second { second } else { first };
                let outcome = self.apply_mapped_text(text, context)?;
                self.key_state_mut()
                    .alternating_mapping_uses_second
                    .insert(mapping_index, !uses_second);
                Ok(outcome)
            }
            other => self
                .apply_sync_key_output(other, context, stroke)
                .map(KeyRouteOutcome::Decision),
        }
    }

    fn apply_sync_key_output(
        &mut self,
        output: ConfigKeyOutput,
        context: &KeyRoutingContext,
        stroke: PhysicalKeyStroke,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match output {
            ConfigKeyOutput::InsertCode { text } => self.apply_edit(Action::InsertText(text)),
            ConfigKeyOutput::CommitText { text } => self.apply_action(Action::CommitText(text)),
            ConfigKeyOutput::Backspace | ConfigKeyOutput::Delete | ConfigKeyOutput::Cancel => {
                if !self.is_composing() {
                    return Ok(self.pass_through());
                }
                match output {
                    ConfigKeyOutput::Backspace => self.apply_edit(Action::Backspace),
                    ConfigKeyOutput::Delete => self.apply_edit(Action::Delete),
                    _ => self.apply_action(Action::Cancel),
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
                if self.is_extension_mode() {
                    let result = self.handle(Action::Cancel)?;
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
            ConfigKeyOutput::CommitTextAfterComposition { .. }
            | ConfigKeyOutput::AlternateTextAfterComposition { .. } => {
                unreachable!("mapped text outputs are handled in apply_key_output")
            }
        }
    }

    fn apply_mapped_text(
        &mut self,
        text: String,
        context: &KeyRoutingContext,
    ) -> Result<KeyRouteOutcome, YivacyError> {
        let decision = if self.is_extension_mode() {
            self.commit_active_with_suffix(context, &text)?
        } else if !self.is_composing() {
            self.apply_action(Action::CommitText(text))?
        } else if !self.candidates_current() || context.navigation_pending {
            let raw_preedit = self.snapshot().preedit.clone();
            self.apply_action(Action::CommitText(format!("{raw_preedit}{text}")))?
        } else {
            let decision = self.commit_active_with_suffix(context, &text)?;
            if self.is_composing() {
                return self.pending_key_query(KeyRouteContinuationKind::CommitSuffix {
                    partial_decision: decision,
                    suffix: text,
                });
            }
            decision
        };
        Ok(KeyRouteOutcome::Decision(decision))
    }

    fn apply_edit(&mut self, action: Action) -> Result<KeyRoutingDecision, YivacyError> {
        let outcome = self.edit_with_change(action)?;
        let mut decision = self.decision(KeyDisposition::Consume, None, Some(outcome.snapshot));
        decision.candidates_changed = outcome.candidates_changed;
        Ok(decision)
    }

    fn apply_action(&mut self, action: Action) -> Result<KeyRoutingDecision, YivacyError> {
        match self.handle(action) {
            Ok(result) => {
                Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
            }
            Err(failure) if failure.code() == ErrorCode::NoComposition => Ok(self.pass_through()),
            Err(failure) => Err(failure),
        }
    }

    /// Rejects a commit or selection when there is no composition or the view is stale.
    fn commit_guard(&self, context: &KeyRoutingContext) -> Option<KeyRoutingDecision> {
        if !self.is_composing() {
            return Some(self.pass_through());
        }
        if context.navigation_pending || !self.candidates_current() {
            return Some(self.decision(KeyDisposition::Consume, None, None));
        }
        None
    }

    fn commit_active_with_suffix(
        &mut self,
        context: &KeyRoutingContext,
        suffix: &str,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if let Some(rejected) = self.commit_guard(context) {
            return Ok(rejected);
        }
        let extension = self.is_extension_mode();
        if extension && self.snapshot().candidates.is_empty() {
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
            Some(id) => self.select_candidate_deferred_with_suffix(id, suffix)?,
            None => self.commit_with_suffix(suffix)?,
        };
        Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
    }

    fn select_current_candidate(
        &mut self,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if let Some(rejected) = self.commit_guard(context) {
            return Ok(rejected);
        }
        let selected = self
            .selected_candidate(context)
            .or_else(|| self.first_selectable_candidate(context));
        match selected {
            Some(id) => self.commit_selected_candidate(id),
            None => Ok(self.decision(KeyDisposition::Consume, None, None)),
        }
    }

    fn select_candidate_at(
        &mut self,
        context: &KeyRoutingContext,
        ordinal: usize,
        stroke: PhysicalKeyStroke,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        if let Some(rejected) = self.commit_guard(context) {
            return Ok(rejected);
        }
        match self.candidate_at(context, ordinal) {
            Some(id) => self.commit_selected_candidate(id),
            None if self.is_extension_mode() => {
                Ok(self.decision(KeyDisposition::Consume, None, None))
            }
            None => self.pass_key_to_host(stroke),
        }
    }

    fn candidate_at(&self, context: &KeyRoutingContext, ordinal: usize) -> Option<u32> {
        if ordinal == 0 {
            return None;
        }
        let candidate_id = match &context.viewport {
            Some(viewport) => *viewport.visible_ids.get(ordinal - 1)?,
            None => self.snapshot().candidates.get(ordinal - 1)?.id,
        };
        self.snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.id == candidate_id)
            .then_some(candidate_id)
    }

    fn selected_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        if !self.candidates_current() {
            return None;
        }
        let id = context.viewport.as_ref()?.selected_id?;
        self.snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.id == id)
            .then_some(id)
    }

    fn first_selectable_candidate(&self, context: &KeyRoutingContext) -> Option<u32> {
        let allow_generated = self.is_extension_mode();
        let candidates = &self.snapshot().candidates;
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

    fn commit_selected_candidate(&mut self, id: u32) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.select_candidate_deferred(id)?;
        Ok(self.decision_from_handle_result(KeyDisposition::Consume, None, result))
    }

    fn navigate(&self, nav: ConfigCandidateNav) -> KeyRoutingDecision {
        if !self.is_composing() {
            return self.pass_through();
        }
        if self.snapshot().candidates.is_empty() {
            return if self.is_extension_mode() {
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
        if self.is_extension_mode() {
            return self.cancel_for_host();
        }
        if !self.is_composing() || !is_text_key(stroke) {
            return Ok(self.pass_through());
        }
        let raw = self.snapshot().preedit.clone();
        let result = self.handle(Action::CommitText(raw))?;
        Ok(self.decision_from_handle_result(KeyDisposition::PassThrough, None, result))
    }

    fn cancel_for_host(&mut self) -> Result<KeyRoutingDecision, YivacyError> {
        let result = self.handle(Action::Cancel)?;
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
            candidates_current: self.candidates_current(),
        }
    }

    fn is_composing(&self) -> bool {
        !self.snapshot().preedit.is_empty()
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

/// Text committed by the shipped separator mapping that opens extension mode.
const DEFAULT_SEPARATOR_TEXT: &str = "、";

fn output_requires_candidates(output: &ConfigKeyOutput) -> bool {
    is_candidate_action(output)
        || matches!(
            output,
            ConfigKeyOutput::CommitTextAfterComposition { .. }
                | ConfigKeyOutput::AlternateTextAfterComposition { .. }
        )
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

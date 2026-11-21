//! Platform-neutral, pure key-routing decisions and gesture state.

use std::collections::HashMap;

use yivacy_types::key_codes::*;
use yivacy_types::{
    Action, InputMode as ConfigInputMode, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
    KeyMapping as ConfigKeyMapping, KeyMappingTrigger as ConfigKeyMappingTrigger, KeyModifiers,
    KeyOutput as ConfigKeyOutput, KeyPattern as ConfigKeyPattern, KeyRoutingContext, KeyStroke,
    KeyStrokeMatch,
};

/// Read-only session state needed to plan a key event without touching `Session`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct KeySessionState {
    pub composing: bool,
    pub extension_mode: bool,
    pub can_enter_extension: bool,
    pub candidates_current: bool,
}

/// Pure routing plan produced by [`KeyRouteState::plan_key_event`].
#[derive(Clone, Debug)]
pub(super) enum KeyRoutePlan {
    CandidatesRequired,
    Execute(KeyExecution),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct KeyCompletion {
    pub(super) identity: KeyIdentity,
    pub(super) override_disposition: Option<KeyDisposition>,
    pub(super) alternating_mapping_index: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct KeyExecution {
    pub(super) completion: KeyCompletion,
    pub(super) command: KeyCommand,
}

#[derive(Clone, Debug)]
pub(super) enum KeyCommand {
    Decision {
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
    },
    EnterExtensionMode,
    Cancel {
        disposition: KeyDisposition,
        effect: Option<KeyEffect>,
    },
    Edit(Action),
    Action(Action),
    CommitActive,
    MappedText {
        text: String,
    },
    SelectCurrentCandidate,
    SelectCandidateAt {
        ordinal: usize,
        fallback_stroke: KeyStroke,
    },
    PassKeyToHost {
        stroke: KeyStroke,
    },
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

/// Tap-gesture and alternating-mapping state owned by one [`crate::Session`].
#[derive(Default)]
pub(super) struct KeyRouteState {
    key_mappings: Vec<ConfigKeyMapping>,
    alternating_mapping_uses_second: HashMap<usize, bool>,
    tap_mapping_gesture: TapMappingGesture,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct KeyIdentity {
    virtual_key: u16,
    scan_code: u16,
    extended: bool,
}

impl From<KeyStroke> for KeyIdentity {
    fn from(stroke: KeyStroke) -> Self {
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
        if !stroke.repeat {
            if let Some(mapping_index) = mapping_index {
                self.tap_candidate = Some((identity, mapping_index));
                self.chorded = other_keys_down;
            }
        }
    }

    /// True while `identity` is the key whose release the gesture waits for.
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
            self.reset();
        }
        matched
    }

    fn reset(&mut self) {
        self.tap_candidate = None;
        self.chorded = false;
    }
}

impl KeyRouteState {
    pub(super) fn new(key_mappings: Vec<ConfigKeyMapping>) -> Self {
        Self {
            key_mappings,
            alternating_mapping_uses_second: HashMap::new(),
            tap_mapping_gesture: TapMappingGesture::default(),
        }
    }

    /// Returns whether routing `event` requires current candidates before execution.
    pub(super) fn requires_candidates(
        &self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
        state: KeySessionState,
    ) -> bool {
        match event.phase {
            KeyEventPhase::Down => {
                let intent = self.resolve_key_down_intent(event.stroke, context, state);
                !context.navigation_pending && key_down_intent_requires_candidates(&intent, state)
            }
            KeyEventPhase::Up => {
                !context.tap_chorded
                    && !context.navigation_pending
                    && self.key_up_requires_candidates(event.stroke, state)
            }
        }
    }

    /// Plans one key event against the read-only session state without touching `Session`.
    pub(super) fn plan_key_event(
        &mut self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
        state: KeySessionState,
    ) -> KeyRoutePlan {
        match event.phase {
            KeyEventPhase::Down => self.plan_key_down(event.stroke, context, state),
            KeyEventPhase::Up => self.plan_key_up(event.stroke, context, state),
        }
    }

    /// Commits alternating-quote state after a key executed.
    pub(super) fn finish_execution(&mut self, alternating_mapping_index: Option<usize>) {
        if let Some(mapping_index) = alternating_mapping_index {
            let uses_second = self
                .alternating_mapping_uses_second
                .get(&mapping_index)
                .copied()
                .unwrap_or(false);
            self.alternating_mapping_uses_second
                .insert(mapping_index, !uses_second);
        }
    }

    /// True when the host must report the release of the key `identity`.
    pub(super) fn awaits_release(&self, identity: KeyIdentity) -> bool {
        self.tap_mapping_gesture.awaits_release(identity)
    }

    fn plan_key_down(
        &mut self,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
        state: KeySessionState,
    ) -> KeyRoutePlan {
        let intent = self.resolve_key_down_intent(stroke, context, state);
        if !context.navigation_pending && key_down_intent_requires_candidates(&intent, state) {
            return KeyRoutePlan::CandidatesRequired;
        }
        let identity = KeyIdentity::from(stroke);
        let tap_mapping_index = match &intent {
            KeyIntent::Mapping {
                index,
                trigger: ConfigKeyMappingTrigger::Tap,
                ..
            } => Some(*index),
            _ => None,
        };
        // Releases of ordinary keys never reach the engine, so a key held
        // before this one is only visible through the held modifiers.
        let other_keys_down = stroke.modifiers.0 & !own_modifier(stroke.virtual_key) != 0;
        self.tap_mapping_gesture
            .on_key_down(stroke, tap_mapping_index, other_keys_down);

        let (command, alternating_mapping_index) = match intent {
            KeyIntent::Mapping {
                index: mapping_index,
                trigger: ConfigKeyMappingTrigger::Down,
                output,
            } => self.plan_output(mapping_index, output, context, state, stroke),
            KeyIntent::ExtensionEntry => (KeyCommand::EnterExtensionMode, None),
            KeyIntent::Mapping {
                trigger: ConfigKeyMappingTrigger::Tap,
                output,
                ..
            } if context.navigation_pending && state.composing && is_candidate_action(&output) => {
                (consume_command(), None)
            }
            KeyIntent::Mapping { .. } => (pass_through_command(), None),
            KeyIntent::Unmapped if state.extension_mode => (
                KeyCommand::Cancel {
                    disposition: KeyDisposition::PassThrough,
                    effect: None,
                },
                None,
            ),
            KeyIntent::Unmapped => (pass_through_command(), None),
        };

        KeyRoutePlan::Execute(KeyExecution {
            completion: KeyCompletion {
                identity,
                override_disposition: None,
                alternating_mapping_index,
            },
            command,
        })
    }

    /// Plans a key release; only the release that ends a tap gesture does anything.
    fn plan_key_up(
        &mut self,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
        state: KeySessionState,
    ) -> KeyRoutePlan {
        if !context.tap_chorded
            && !context.navigation_pending
            && self.key_up_requires_candidates(stroke, state)
        {
            return KeyRoutePlan::CandidatesRequired;
        }
        let identity = KeyIdentity::from(stroke);
        let Some((mapping_index, output)) = self
            .tap_mapping_gesture
            .on_key_up(stroke, context.tap_chorded)
            .and_then(|index| {
                self.key_mappings
                    .get(index)
                    .map(|mapping| (index, mapping.output.clone()))
            })
        else {
            return KeyRoutePlan::Execute(KeyExecution {
                completion: KeyCompletion {
                    identity,
                    override_disposition: None,
                    alternating_mapping_index: None,
                },
                command: pass_through_command(),
            });
        };

        // The host keeps seeing the modifier release that toggles the mode.
        let override_disposition = matches!(output, ConfigKeyOutput::ToggleInputMode)
            .then_some(KeyDisposition::PassThrough);
        let (command, alternating_mapping_index) =
            self.plan_output(mapping_index, output, context, state, stroke);
        KeyRoutePlan::Execute(KeyExecution {
            completion: KeyCompletion {
                identity,
                override_disposition,
                alternating_mapping_index,
            },
            command,
        })
    }

    /// Resolves key-down intent once across preflight and stateful execution.
    fn resolve_key_down_intent(
        &self,
        stroke: KeyStroke,
        context: &KeyRoutingContext,
        state: KeySessionState,
    ) -> KeyIntent {
        let Some((index, mapping)) = self.key_mappings.iter().enumerate().find(|(_, mapping)| {
            key_matches(&mapping.key, stroke, context.input_mode, state.composing)
        }) else {
            return KeyIntent::Unmapped;
        };

        match &mapping.output {
            ConfigKeyOutput::EnterExtensionOrCommitText { .. }
                if mapping.trigger == ConfigKeyMappingTrigger::Down
                    && state.can_enter_extension =>
            {
                KeyIntent::ExtensionEntry
            }
            output => KeyIntent::Mapping {
                index,
                trigger: mapping.trigger,
                output: output.clone(),
            },
        }
    }

    fn key_up_requires_candidates(&self, stroke: KeyStroke, state: KeySessionState) -> bool {
        state.composing
            && !state.candidates_current
            && self
                .tap_mapping_gesture
                .mapping_on_key_up(stroke)
                .and_then(|index| self.key_mappings.get(index))
                .is_some_and(|mapping| output_requires_candidates(&mapping.output))
    }

    fn plan_output(
        &self,
        mapping_index: usize,
        output: ConfigKeyOutput,
        context: &KeyRoutingContext,
        state: KeySessionState,
        stroke: KeyStroke,
    ) -> (KeyCommand, Option<usize>) {
        if context.navigation_pending && state.composing && is_candidate_action(&output) {
            return (consume_command(), None);
        }
        match output {
            ConfigKeyOutput::CommitTextAfterComposition { text }
            | ConfigKeyOutput::EnterExtensionOrCommitText { text } => {
                (KeyCommand::MappedText { text }, None)
            }
            ConfigKeyOutput::AlternateTextAfterComposition { first, second } => {
                if stroke.repeat {
                    return (consume_command(), None);
                }
                let uses_second = self
                    .alternating_mapping_uses_second
                    .get(&mapping_index)
                    .copied()
                    .unwrap_or(false);
                let text = if uses_second { second } else { first };
                (KeyCommand::MappedText { text }, Some(mapping_index))
            }
            ConfigKeyOutput::InsertCode { text } => {
                (KeyCommand::Edit(Action::InsertText(text)), None)
            }
            ConfigKeyOutput::CommitText { text } => {
                (KeyCommand::Action(Action::CommitText(text)), None)
            }
            ConfigKeyOutput::Backspace | ConfigKeyOutput::Delete | ConfigKeyOutput::Cancel => {
                if !state.composing {
                    return (pass_through_command(), None);
                }
                let command = match output {
                    ConfigKeyOutput::Backspace => KeyCommand::Edit(Action::Backspace),
                    ConfigKeyOutput::Delete => KeyCommand::Edit(Action::Delete),
                    _ => KeyCommand::Action(Action::Cancel),
                };
                (command, None)
            }
            ConfigKeyOutput::Commit => (KeyCommand::CommitActive, None),
            ConfigKeyOutput::SelectCandidate => (KeyCommand::SelectCurrentCandidate, None),
            ConfigKeyOutput::SelectCandidateAt { ordinal } => (
                KeyCommand::SelectCandidateAt {
                    ordinal: usize::from(ordinal),
                    fallback_stroke: stroke,
                },
                None,
            ),
            ConfigKeyOutput::MoveCursor { delta } if state.composing => {
                (KeyCommand::Edit(Action::MoveCursor { delta }), None)
            }
            ConfigKeyOutput::MoveCursor { .. } => (pass_through_command(), None),
            ConfigKeyOutput::Navigate { .. } if !state.composing => (pass_through_command(), None),
            ConfigKeyOutput::Navigate { nav } => (
                KeyCommand::Decision {
                    disposition: KeyDisposition::Consume,
                    effect: Some(KeyEffect::Navigate { nav }),
                },
                None,
            ),
            ConfigKeyOutput::ToggleInputMode if state.extension_mode => (
                KeyCommand::Cancel {
                    disposition: KeyDisposition::Consume,
                    effect: Some(KeyEffect::ToggleInputMode),
                },
                None,
            ),
            ConfigKeyOutput::ToggleInputMode => (
                KeyCommand::Decision {
                    disposition: KeyDisposition::Consume,
                    effect: Some(KeyEffect::ToggleInputMode),
                },
                None,
            ),
            ConfigKeyOutput::PassThrough => (KeyCommand::PassKeyToHost { stroke }, None),
            ConfigKeyOutput::Consume => (consume_command(), None),
        }
    }
}

fn consume_command() -> KeyCommand {
    KeyCommand::Decision {
        disposition: KeyDisposition::Consume,
        effect: None,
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

fn pass_through_command() -> KeyCommand {
    KeyCommand::Decision {
        disposition: KeyDisposition::PassThrough,
        effect: None,
    }
}

fn key_down_intent_requires_candidates(intent: &KeyIntent, state: KeySessionState) -> bool {
    match intent {
        KeyIntent::ExtensionEntry => false,
        KeyIntent::Mapping {
            trigger: ConfigKeyMappingTrigger::Down,
            output,
            ..
        } => state.composing && !state.candidates_current && output_requires_candidates(output),
        KeyIntent::Mapping { .. } | KeyIntent::Unmapped => false,
    }
}

fn key_matches(
    key: &ConfigKeyPattern,
    stroke: KeyStroke,
    mode: ConfigInputMode,
    composing: bool,
) -> bool {
    key.matches(
        KeyStrokeMatch {
            virtual_key: stroke.virtual_key,
            scan_code: stroke.scan_code,
            extended: stroke.extended,
            unicode: stroke.unicode,
            modifiers: stroke.modifiers,
        },
        mode,
        composing,
    )
}

fn output_requires_candidates(output: &ConfigKeyOutput) -> bool {
    is_candidate_action(output)
        || matches!(
            output,
            ConfigKeyOutput::CommitTextAfterComposition { .. }
                | ConfigKeyOutput::EnterExtensionOrCommitText { .. }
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

pub(super) fn is_non_editing_key(virtual_key: u16) -> bool {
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

pub(super) fn is_text_key(stroke: KeyStroke) -> bool {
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

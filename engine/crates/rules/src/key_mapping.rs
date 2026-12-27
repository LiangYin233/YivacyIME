//! Platform-neutral key mapping values consumed by the engine session router.

use crate::key_codes::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    Chinese,
    English,
}

/// Which edge of a physical key press is being routed.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyEventPhase {
    #[default]
    Down,
    Up,
}

fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

fn is_empty_modifiers(value: &KeyModifiers) -> bool {
    value.0 == 0
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct KeyModifiers(pub u16);

/// One normalized platform key event.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyStroke {
    /// Native virtual-key code when available.
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub virtual_key: u16,
    /// Hardware scan code from the key message.
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub scan_code: u16,
    /// Extended-key bit from the key message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extended: bool,
    /// True when the OS marked this key-down as an autorepeat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
    /// CapsLock toggle state observed for this key event.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caps_lock: bool,
    /// Unicode scalar associated with this key, if it is printable text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unicode: Option<char>,
    /// Platform modifier flags.
    #[serde(default, skip_serializing_if = "is_empty_modifiers")]
    pub modifiers: KeyModifiers,
}

impl KeyStroke {
    /// Creates a text-only key stroke for tests, scripts, and portable hosts.
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            scan_code: 0,
            extended: false,
            repeat: false,
            caps_lock: false,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
        }
    }
}

/// Non-text state supplied by the host when routing a physical key.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyRoutingContext {
    pub input_mode: InputMode,
    /// The current selection survives a renderer temporarily hiding its page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<KeyCandidateViewport>,
    /// Derived by the server from presentation and delivery, never from the wire.
    #[serde(skip)]
    pub candidate_page_visible: bool,
    /// True when the host saw another key press while awaiting this tap release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tap_chorded: bool,
    /// True when the immediately preceding host key event inserted an unmodified ASCII digit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preceded_by_digit: bool,
}

/// The physical key a key-down and its release have in common.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct KeyIdentity {
    pub virtual_key: u16,
    pub scan_code: u16,
    pub extended: bool,
}

impl From<&KeyStroke> for KeyIdentity {
    fn from(stroke: &KeyStroke) -> Self {
        Self {
            virtual_key: stroke.virtual_key,
            scan_code: stroke.scan_code,
            extended: stroke.extended,
        }
    }
}

impl From<KeyStroke> for KeyIdentity {
    fn from(stroke: KeyStroke) -> Self {
        Self::from(&stroke)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyPattern {
    pub virtual_key: u16,
    #[serde(default)]
    pub scan_code: Option<u16>,
    #[serde(default)]
    pub extended: Option<bool>,
    #[serde(default)]
    pub unicode: Option<char>,
    #[serde(default)]
    pub modifiers: KeyModifiers,
    #[serde(default)]
    pub input_mode: Option<InputMode>,
    /// Limits this mapping to an active or idle preedit; None matches both.
    #[serde(default)]
    pub when_composing: Option<bool>,
}

impl KeyPattern {
    /// Returns true when this pattern matches the stroke and session state.
    pub fn matches(&self, stroke: KeyStroke, input_mode: InputMode, composing: bool) -> bool {
        virtual_key_matches(
            self.virtual_key,
            stroke.virtual_key,
            stroke.scan_code,
            stroke.extended,
        ) && self.scan_code.is_none_or(|value| value == stroke.scan_code)
            && self.extended.is_none_or(|value| value == stroke.extended)
            && self
                .unicode
                .is_none_or(|value| Some(value) == stroke.unicode)
            && self.modifiers == stroke.modifiers
            && self.input_mode.is_none_or(|value| value == input_mode)
            && self.when_composing.is_none_or(|value| value == composing)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyMappingTrigger {
    #[default]
    Down,
    Tap,
}

fn is_default_key_mapping_trigger(trigger: &KeyMappingTrigger) -> bool {
    *trigger == KeyMappingTrigger::Down
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyPreflightConsume {
    Always,
    WhenComposing,
    PairedSymbol(char),
    TapToggle,
}

impl KeyPreflightConsume {
    /// Returns true when a key matching this rule should be claimed by the bridge.
    pub const fn consumes(self, composing: bool) -> bool {
        match self {
            Self::Always | Self::PairedSymbol(_) => true,
            Self::WhenComposing => composing,
            Self::TapToggle => false,
        }
    }
}

/// Compact key-down preflight rule projected from a [`KeyMapping`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyPreflightRule {
    pub key: KeyPattern,
    pub consume: KeyPreflightConsume,
}

impl KeyPreflightRule {
    /// Returns true when a key matching this rule should be claimed by the bridge.
    pub const fn consumes(self, composing: bool) -> bool {
        self.consume.consumes(composing)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyMapping {
    pub key: KeyPattern,
    #[serde(default, skip_serializing_if = "is_default_key_mapping_trigger")]
    pub trigger: KeyMappingTrigger,
    pub output: KeyOutput,
}

impl KeyMapping {
    /// Projects the bridge key-down preflight rule for this mapping.
    pub const fn preflight_rule(&self) -> KeyPreflightRule {
        let consume = match (self.trigger, &self.output) {
            (KeyMappingTrigger::Tap, KeyOutput::ToggleInputMode) => KeyPreflightConsume::TapToggle,
            (KeyMappingTrigger::Tap, _) => KeyPreflightConsume::Always,
            (
                KeyMappingTrigger::Down,
                KeyOutput::Symbol {
                    symbol,
                    paired: true,
                    ..
                },
            ) => KeyPreflightConsume::PairedSymbol(*symbol),
            (KeyMappingTrigger::Down, output) => {
                if output.consumes_key_down_when_idle() {
                    KeyPreflightConsume::Always
                } else {
                    KeyPreflightConsume::WhenComposing
                }
            }
        };
        KeyPreflightRule {
            key: self.key,
            consume,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyOutput {
    InsertCode {
        text: String,
    },
    CommitText {
        text: String,
    },
    CommitTextAfterComposition {
        text: String,
    },
    /// A punctuation key that can also page through selectable candidates.
    Symbol {
        symbol: char,
        paired: bool,
        page_delta: Option<i8>,
    },
    AlternateTextAfterComposition {
        first: String,
        second: String,
    },
    MoveCursor {
        delta: i32,
    },
    Backspace,
    Delete,
    Cancel,
    Commit,
    SelectCandidate,
    SelectCandidateAt {
        ordinal: u8,
    },
    Navigate {
        nav: CandidateNav,
    },
    ToggleInputMode,
    Consume,
    PassThrough,
}

impl KeyOutput {
    /// Returns true when a key-down mapping with this output consumes the key even while idle.
    pub const fn consumes_key_down_when_idle(&self) -> bool {
        match self {
            Self::InsertCode { .. }
            | Self::CommitText { .. }
            | Self::Symbol { .. }
            | Self::CommitTextAfterComposition { .. }
            | Self::AlternateTextAfterComposition { .. }
            | Self::Consume
            | Self::ToggleInputMode => true,
            Self::Commit
            | Self::SelectCandidate
            | Self::SelectCandidateAt { .. }
            | Self::Backspace
            | Self::Delete
            | Self::Cancel
            | Self::MoveCursor { .. }
            | Self::Navigate { .. }
            | Self::PassThrough => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateNav {
    Move { delta: i8 },
    Page { delta: i8 },
}

/// Candidate page the host currently shows, expressed as a slice of the
/// engine's candidate table rather than as candidate identities.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyCandidateViewport {
    /// Candidate batch the page belongs to.
    pub generation: u64,
    /// Starting candidate-table index shown on the page.
    pub page_start: u32,
    /// Number of candidate rows shown on the page.
    pub page_len: u16,
    /// Highlighted candidate as a zero-based offset inside the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<u32>,
}

/// Whether the host should consume or pass through a routed physical key.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyDisposition {
    Consume,
    PassThrough,
}

/// Non-text host effect requested alongside a routed key decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyEffect {
    ToggleInputMode,
    Navigate { nav: CandidateNav },
}

impl KeyModifiers {
    /// Shift modifier bit.
    pub const SHIFT: u16 = 1 << 0;
    /// Control modifier bit.
    pub const CONTROL: u16 = 1 << 1;
    /// Alt modifier bit.
    pub const ALT: u16 = 1 << 2;
    /// Windows/Command modifier bit.
    pub const SUPER: u16 = 1 << 3;

    /// Returns true when this event carries any modifier that should be passed
    /// to the host instead of the input method.
    pub const fn has_host_shortcut(self) -> bool {
        self.0 & (Self::CONTROL | Self::ALT | Self::SUPER) != 0
    }

    /// Validates that only known modifier bits are set.
    pub const fn is_valid(self) -> bool {
        self.0 & !(Self::SHIFT | Self::CONTROL | Self::ALT | Self::SUPER) == 0
    }
}

/// Sided modifier keys, each with the generic key and scan code Windows pairs it with.
const SIDED_MODIFIER_KEYS: [(u16, u16, u16, bool); 6] = [
    (VK_LSHIFT, VK_SHIFT, SC_LSHIFT, false),
    (VK_RSHIFT, VK_SHIFT, SC_RSHIFT, false),
    (VK_LCONTROL, VK_CONTROL, SC_CONTROL, false),
    (VK_RCONTROL, VK_CONTROL, SC_CONTROL, true),
    (VK_LMENU, VK_MENU, SC_ALT, false),
    (VK_RMENU, VK_MENU, SC_ALT, true),
];

/// Returns true when a configured modifier key can match the event reported by
/// Windows, which may use a generic virtual key and identify the side by scan
/// code or the extended-key flag.
pub fn virtual_key_matches(pattern: u16, event: u16, scan_code: u16, extended: bool) -> bool {
    if pattern == event {
        return true;
    }

    if let Some((_, generic, side_scan, is_right)) = SIDED_MODIFIER_KEYS
        .iter()
        .copied()
        .find(|(side, ..)| *side == pattern)
    {
        return event == generic && scan_code == side_scan && extended == is_right;
    }

    match pattern {
        VK_SHIFT => {
            !extended
                && matches!(
                    (event, scan_code),
                    (VK_LSHIFT, SC_LSHIFT) | (VK_RSHIFT, SC_RSHIFT)
                )
        }
        VK_CONTROL => {
            event == if extended { VK_RCONTROL } else { VK_LCONTROL } && scan_code == SC_CONTROL
        }
        VK_MENU => event == if extended { VK_RMENU } else { VK_LMENU } && scan_code == SC_ALT,
        _ => false,
    }
}

impl CandidateNav {
    /// Returns false when the intent would move nowhere.
    pub const fn is_valid(self) -> bool {
        let delta = match self {
            Self::Move { delta } | Self::Page { delta } => delta,
        };
        delta != 0
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(key_mapping);
}

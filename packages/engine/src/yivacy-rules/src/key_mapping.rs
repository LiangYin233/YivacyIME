//! Platform-neutral key mapping values consumed by the engine session router.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    Chinese,
    English,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct KeyModifiers(pub u16);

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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyMapping {
    pub key: KeyPattern,
    #[serde(default, skip_serializing_if = "is_default_key_mapping_trigger")]
    pub trigger: KeyMappingTrigger,
    pub output: KeyOutput,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyOutput {
    InsertCode { text: String },
    CommitText { text: String },
    CommitTextAfterComposition { text: String },
    AlternateTextAfterComposition { first: String, second: String },
    MoveCursor { delta: i32 },
    Backspace,
    Delete,
    Cancel,
    Commit,
    SelectCandidate,
    SelectCandidateAt { ordinal: u8 },
    Navigate { nav: CandidateNav },
    ToggleInputMode,
    Consume,
    PassThrough,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateNav {
    Move { delta: i8 },
    Page { delta: i8 },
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

/// Returns true when a configured modifier key can match the event reported by
/// Windows, which may use a generic virtual key and identify the side by scan
/// code or the extended-key flag.
pub fn virtual_key_matches(pattern: u16, event: u16, scan_code: u16, extended: bool) -> bool {
    if pattern == event {
        return true;
    }

    match pattern {
        0x10 => !extended && matches!((event, scan_code), (0xa0, 0x2a) | (0xa1, 0x36)),
        0xa0 => event == 0x10 && scan_code == 0x2a && !extended,
        0xa1 => event == 0x10 && scan_code == 0x36 && !extended,
        0x11 => event == if extended { 0xa3 } else { 0xa2 } && scan_code == 0x1d,
        0xa2 => event == 0x11 && scan_code == 0x1d && !extended,
        0xa3 => event == 0x11 && scan_code == 0x1d && extended,
        0x12 => event == if extended { 0xa5 } else { 0xa4 } && scan_code == 0x38,
        0xa4 => event == 0x12 && scan_code == 0x38 && !extended,
        0xa5 => event == 0x12 && scan_code == 0x38 && extended,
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
    rules_tests!(key_mapping);
}

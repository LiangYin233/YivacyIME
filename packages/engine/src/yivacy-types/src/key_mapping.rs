//! Platform-neutral key mapping values consumed by the engine session router.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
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

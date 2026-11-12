//! Settings owned by the UI process.
//!
//! Candidate presentation — pagination, palette and animation timing — has no effect on
//! decoding, so it does not live in `config.json`: the engine never reads it,
//! and a palette must not be able to make the engine reject a config. It is
//! stored in `ui.json` beside the engine config and read only from here.

use crate::error::UiError;
use garde::Validate;
use serde::{Deserialize, Serialize};
use yivacy_host::DataRoot;

#[derive(Deserialize)]
struct CandidateTheme {
    id: String,
    colors: CandidateColors,
}

static CANDIDATE_THEMES: std::sync::LazyLock<Vec<CandidateTheme>> =
    std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../../candidate-themes.json"))
            .expect("candidate theme catalogue should be valid JSON")
    });

const UI_PREFERENCES_VERSION: u16 = 1;
const MAX_ANIMATION_MS: u16 = 2000;
const MAX_HIGHLIGHT_MS: u16 = 1000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CandidateColors {
    #[garde(custom(valid_hex_color))]
    pub background: String,
    #[garde(custom(valid_hex_color))]
    pub foreground: String,
    #[garde(custom(valid_hex_color))]
    pub border: String,
    #[garde(custom(valid_hex_color))]
    pub accent: String,
    #[garde(custom(valid_hex_color))]
    pub selection: String,
    #[garde(custom(valid_hex_color))]
    pub muted: String,
}

impl Default for CandidateColors {
    fn default() -> Self {
        CANDIDATE_THEMES
            .iter()
            .find(|theme| theme.id == "green")
            .expect("candidate theme catalogue should contain green")
            .colors
            .clone()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct CandidateUiConfig {
    #[garde(range(min = 1, max = 9))]
    pub candidates_per_page: u8,
    #[garde(dive)]
    pub colors: CandidateColors,
    #[garde(range(max = MAX_ANIMATION_MS))]
    pub enter_ms: u16,
    #[garde(range(max = MAX_ANIMATION_MS))]
    pub exit_ms: u16,
    #[garde(range(max = MAX_HIGHLIGHT_MS))]
    pub highlight_ms: u16,
}

impl Default for CandidateUiConfig {
    fn default() -> Self {
        Self {
            candidates_per_page: 7,
            colors: CandidateColors::default(),
            enter_ms: 100,
            exit_ms: 100,
            highlight_ms: 140,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct UiPreferences {
    #[garde(range(equal = UI_PREFERENCES_VERSION))]
    pub schema_version: u16,
    #[garde(dive)]
    pub candidate_ui: CandidateUiConfig,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            schema_version: UI_PREFERENCES_VERSION,
            candidate_ui: CandidateUiConfig::default(),
        }
    }
}

fn valid_hex_color(value: &str, _: &()) -> garde::Result {
    let Some(hex) = value.strip_prefix('#') else {
        return Err(garde::Error::new("expected a hexadecimal color"));
    };
    if matches!(hex.len(), 6 | 8) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(garde::Error::new("expected a hexadecimal color"))
    }
}

/// Reads `ui.json`. `Ok(None)` means the file does not exist yet, which is not
/// an error — the caller falls back to defaults.
pub fn read(root: &DataRoot) -> Result<Option<UiPreferences>, UiError> {
    root.read_ui_document()
        .map_err(|_| UiError::new("ui_preferences_read_failed"))
}

/// Reads `ui.json`, falling back to defaults when it is missing or unreadable.
pub fn load(root: &DataRoot) -> UiPreferences {
    read(root).ok().flatten().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ui_preferences);
}

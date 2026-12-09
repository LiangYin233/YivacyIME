//! Settings owned by the UI process.
//!
//! Candidate presentation — pagination, palette and animation timing — has no effect on
//! decoding, so it does not live in `config.json`: the engine never reads it,
//! and a palette must not be able to make the engine reject a config. It is
//! stored in `ui.json` beside the engine config and read only from here.

use crate::error::UiError;
use garde::Validate;
use serde::{Deserialize, Serialize};
use yivacy_host::ui_contracts::{
    DEFAULT_CANDIDATES_PER_PAGE, DEFAULT_CANDIDATE_ENTER_MS, DEFAULT_CANDIDATE_EXIT_MS,
    DEFAULT_CANDIDATE_HIGHLIGHT_MS, MAX_CANDIDATES_PER_PAGE, MAX_CANDIDATE_ANIMATION_MS,
    MAX_CANDIDATE_HIGHLIGHT_MS, MIN_CANDIDATES_PER_PAGE,
};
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

impl CandidateColors {
    fn preset(id: &str) -> Self {
        CANDIDATE_THEMES
            .iter()
            .find(|theme| theme.id == id)
            .unwrap_or_else(|| panic!("candidate theme catalogue should contain {id}"))
            .colors
            .clone()
    }
}

/// Direction in which the candidate window arranges its items.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateLayout {
    /// Arrange candidates side by side.
    #[default]
    Horizontal,
    /// Arrange candidates in a single column.
    Vertical,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct CandidateUiConfig {
    #[garde(skip)]
    pub layout: CandidateLayout,
    #[garde(range(min = MIN_CANDIDATES_PER_PAGE, max = MAX_CANDIDATES_PER_PAGE))]
    pub candidates_per_page: u8,
    #[garde(dive)]
    pub colors: CandidateColors,
    #[garde(dive)]
    pub dark_colors: CandidateColors,
    #[garde(range(max = MAX_CANDIDATE_ANIMATION_MS))]
    pub enter_ms: u16,
    #[garde(range(max = MAX_CANDIDATE_ANIMATION_MS))]
    pub exit_ms: u16,
    #[garde(range(max = MAX_CANDIDATE_HIGHLIGHT_MS))]
    pub highlight_ms: u16,
    /// Whether resting the pointer on a candidate opens its action menu.
    #[garde(skip)]
    pub candidate_menu_enabled: bool,
}

impl Default for CandidateUiConfig {
    fn default() -> Self {
        Self {
            layout: CandidateLayout::default(),
            candidates_per_page: DEFAULT_CANDIDATES_PER_PAGE,
            colors: CandidateColors::preset("green"),
            dark_colors: CandidateColors::preset("dark"),
            enter_ms: DEFAULT_CANDIDATE_ENTER_MS,
            exit_ms: DEFAULT_CANDIDATE_EXIT_MS,
            highlight_ms: DEFAULT_CANDIDATE_HIGHLIGHT_MS,
            candidate_menu_enabled: true,
        }
    }
}

/// Candidate attribute badges shown in the candidate window, all enabled by default.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CandidateTagConfig {
    pub gram: bool,
    pub user: bool,
    pub onnx: bool,
    pub correction: bool,
}

impl CandidateTagConfig {
    pub const DEFAULT: Self = Self {
        gram: true,
        user: true,
        onnx: true,
        correction: true,
    };
}

impl Default for CandidateTagConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct UiPreferences {
    #[garde(dive)]
    pub candidate_ui: CandidateUiConfig,
    #[garde(skip)]
    pub candidate_tags: CandidateTagConfig,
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
    crate::tests::yivacy_tests!(ui_preferences);
}

//! Settings owned by the UI process.
//!
//! Candidate presentation — pagination, palette and animation timing — has no effect on
//! decoding, so it does not live in `config.json`: the engine never reads it,
//! and a palette must not be able to make the engine reject a config. It is
//! stored in `ui.json` beside the engine config and read only from here.

use crate::error::UiError;
use serde::{Deserialize, Serialize};
use yivacy_host::DataRoot;
use yivacy_host::Validate;
use yivacy_host::ui_contracts::{
    DEFAULT_CANDIDATE_ENTER_MS, DEFAULT_CANDIDATE_EXIT_MS, DEFAULT_CANDIDATE_HIGHLIGHT_MS,
    DEFAULT_CANDIDATES_PER_PAGE, MAX_CANDIDATE_ANIMATION_MS, MAX_CANDIDATE_HIGHLIGHT_MS,
    MAX_CANDIDATES_PER_PAGE, MIN_CANDIDATES_PER_PAGE,
};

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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateColors {
    pub background: String,
    pub foreground: String,
    pub border: String,
    pub accent: String,
    pub selection: String,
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CandidateUiConfig {
    pub layout: CandidateLayout,
    pub candidates_per_page: u8,
    pub colors: CandidateColors,
    pub dark_colors: CandidateColors,
    pub enter_ms: u16,
    pub exit_ms: u16,
    pub highlight_ms: u16,
    /// Whether resting the pointer on a candidate opens its action menu.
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

/// Candidate attribute badges shown in the candidate window.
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
        gram: false,
        user: true,
        onnx: false,
        correction: true,
    };
}

impl Default for CandidateTagConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Color theme mode for the settings window.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsTheme {
    /// Follow the operating system color scheme.
    #[default]
    System,
    /// Always use the light theme.
    Light,
    /// Always use the dark theme.
    Dark,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiPreferences {
    pub candidate_ui: CandidateUiConfig,
    pub candidate_tags: CandidateTagConfig,
    pub settings_theme: SettingsTheme,
}

impl Validate for CandidateColors {
    fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("background", &self.background),
            ("foreground", &self.foreground),
            ("border", &self.border),
            ("accent", &self.accent),
            ("selection", &self.selection),
            ("muted", &self.muted),
        ] {
            if !is_hex_color(value) {
                return Err(format!("{name}: expected a hexadecimal color"));
            }
        }
        Ok(())
    }
}

impl Validate for CandidateUiConfig {
    fn validate(&self) -> Result<(), String> {
        if !(MIN_CANDIDATES_PER_PAGE..=MAX_CANDIDATES_PER_PAGE).contains(&self.candidates_per_page)
        {
            return Err(format!(
                "candidates_per_page: must be {MIN_CANDIDATES_PER_PAGE} to {MAX_CANDIDATES_PER_PAGE}"
            ));
        }
        self.colors
            .validate()
            .map_err(|message| format!("colors.{message}"))?;
        self.dark_colors
            .validate()
            .map_err(|message| format!("dark_colors.{message}"))?;
        for (name, value, max) in [
            ("enter_ms", self.enter_ms, MAX_CANDIDATE_ANIMATION_MS),
            ("exit_ms", self.exit_ms, MAX_CANDIDATE_ANIMATION_MS),
            (
                "highlight_ms",
                self.highlight_ms,
                MAX_CANDIDATE_HIGHLIGHT_MS,
            ),
        ] {
            if value > max {
                return Err(format!("{name}: greater than {max}"));
            }
        }
        Ok(())
    }
}

impl Validate for UiPreferences {
    fn validate(&self) -> Result<(), String> {
        self.candidate_ui
            .validate()
            .map_err(|message| format!("candidate_ui.{message}"))
    }
}

fn is_hex_color(value: &str) -> bool {
    value.strip_prefix('#').is_some_and(|hex| {
        matches!(hex.len(), 6 | 8) && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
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

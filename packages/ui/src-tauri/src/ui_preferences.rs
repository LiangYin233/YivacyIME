//! Settings owned by the UI process.
//!
//! Candidate presentation — palette and animation timing — has no effect on
//! decoding, so it does not live in `config.json`: the engine never reads it,
//! and a palette id must not be able to make the engine reject a config. It is
//! stored in `ui.json` beside the engine config and read only from here.

use serde::{Deserialize, Serialize};
use yivacy_host::{atomic_write_json, DataError, DataRoot};

/// Palettes the settings page can offer. Keep in sync with
/// `packages/ui/src/themes.ts` and `packages/ui/src/styles/_candidate.scss`.
pub const CANDIDATE_THEME_IDS: &[&str] = &[
    "green", "blue", "sage", "indigo", "autumn", "lilac", "apricot", "glacier", "coral", "dark",
    "ocean", "plum",
];

const UI_PREFERENCES_VERSION: u16 = 1;
const MAX_ANIMATION_MS: u16 = 2000;
const MAX_HIGHLIGHT_MS: u16 = 1000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CandidateUiConfig {
    pub theme: String,
    pub enter_ms: u16,
    pub exit_ms: u16,
    pub highlight_ms: u16,
}

impl Default for CandidateUiConfig {
    fn default() -> Self {
        Self {
            theme: "green".into(),
            enter_ms: 280,
            exit_ms: 280,
            highlight_ms: 140,
        }
    }
}

impl CandidateUiConfig {
    pub fn is_valid(&self) -> bool {
        CANDIDATE_THEME_IDS.contains(&self.theme.as_str())
            && self.enter_ms <= MAX_ANIMATION_MS
            && self.exit_ms <= MAX_ANIMATION_MS
            && self.highlight_ms <= MAX_HIGHLIGHT_MS
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiPreferences {
    pub schema_version: u16,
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

impl UiPreferences {
    fn validate(&self) -> Result<(), DataError> {
        if self.schema_version != UI_PREFERENCES_VERSION || !self.candidate_ui.is_valid() {
            return Err(DataError::InvalidConfig);
        }
        Ok(())
    }
}

/// Reads `ui.json`. `Ok(None)` means the file does not exist yet, which is not
/// an error — the caller falls back to defaults.
pub fn read(root: &DataRoot) -> Result<Option<UiPreferences>, DataError> {
    let path = root.ui_preferences_path();
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(|_| DataError::Io)?;
    let preferences: UiPreferences =
        serde_json::from_slice(&bytes).map_err(|_| DataError::Parse)?;
    preferences.validate()?;
    Ok(Some(preferences))
}

/// Reads `ui.json`, falling back to defaults when it is missing or unreadable.
pub fn load(root: &DataRoot) -> UiPreferences {
    read(root).ok().flatten().unwrap_or_default()
}

pub fn write(root: &DataRoot, preferences: &UiPreferences) -> Result<(), DataError> {
    preferences.validate()?;
    atomic_write_json(&root.ui_preferences_path(), preferences)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ui_preferences);
}

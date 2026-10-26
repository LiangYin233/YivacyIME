//! Settings state shared by desktop commands and resource managers.

use crate::error::UiError;
use crate::settings::abbreviations::AbbreviationPreset;
use crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK;
use crate::settings::paging_shortcut::PagingShortcut;
use crate::settings::persistence::{default_settings, persist_runtime_settings_at};
use crate::ui_preferences;
use crate::ui_preferences::CandidateUiConfig;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use yivacy_host::{
    default_runtime_config, DataRoot, EngineParameters, RuntimeConfig as StoredRuntimeConfig,
};

pub(crate) mod abbreviations;
pub(crate) mod catalog;
pub(crate) mod commands;
pub(crate) mod dictionaries;
pub(crate) mod lifecycle;
pub(crate) mod octagram;
pub(crate) mod paging_shortcut;
pub(crate) mod persistence;
pub(crate) mod toggle_shortcut;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DictionaryItem {
    id: String,
    name: String,
    entries: u64,
    hash: String,
    license: String,
    enabled: bool,
    source: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DictionaryMetadata {
    name: String,
    source: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct OctagramModelItem {
    id: String,
    name: String,
    bytes: u64,
    sha256: String,
    enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct OctagramMetadata {
    name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct UserDictionaryCounts {
    pub(crate) frequency_count: u64,
    pub(crate) permanent_count: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct SettingsState {
    #[serde(default)]
    pub(crate) candidate_ui: CandidateUiConfig,
    learning_enabled: bool,
    #[serde(default = "default_true")]
    default_dictionary_enabled: bool,
    max_correction_edits: u8,
    first_letter_abbreviation: bool,
    retroflex_abbreviation: bool,
    #[serde(default = "default_user_context_weight_percent")]
    user_context_weight_percent: u8,
    #[serde(default = "default_boundary_penalty_units")]
    boundary_penalty_units: u8,
    data_dir: String,
    log_level: String,
    dictionaries: Vec<DictionaryItem>,
    octagram_models: Vec<OctagramModelItem>,
    user_dictionary_counts: Option<UserDictionaryCounts>,
    /// Effective key mappings parsed from the expert-edited config.json.
    key_mapping_json: String,
    /// Enabled input-mode toggle preset key ids from config.json.
    #[serde(default)]
    toggle_input_shortcuts: Vec<String>,
    /// Display labels of expert-edited toggle mappings from config.json.
    #[serde(default)]
    custom_toggle_keys: Vec<String>,
    paging_shortcuts: Vec<PagingShortcut>,
}

pub(crate) fn validate_runtime_config(config: &StoredRuntimeConfig) -> Result<(), UiError> {
    config
        .validate()
        .map_err(|_| UiError::new("invalid_runtime_config"))
}

pub(crate) fn default_user_context_weight_percent() -> u8 {
    yivacy_host::EngineParameters::default()
        .ranking
        .user_context_weight_percent
}

const fn default_true() -> bool {
    true
}

fn default_boundary_penalty_units() -> u8 {
    yivacy_host::EngineParameters::default()
        .ranking
        .boundary_penalty_units
}

#[derive(Clone, Default)]
pub(crate) struct SettingsStateStore(Arc<Mutex<Option<SettingsState>>>);

impl SettingsStateStore {
    pub(crate) fn get(&self) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        Ok(state.get_or_insert_with(default_settings).clone())
    }

    pub(crate) fn update(
        &self,
        update: impl FnOnce(&mut SettingsState),
    ) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        update(current);
        Ok(current.clone())
    }

    pub(crate) fn replace(&self, next: SettingsState) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        *state = Some(next.clone());
        Ok(next)
    }

    pub(crate) fn update_runtime(
        &self,
        root: &DataRoot,
        update: impl FnOnce(&mut SettingsState) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        let mut next = current.clone();
        let engine = root
            .read_or_create_engine_parameters()
            .map_err(UiError::new)?;
        refresh_engine_projection(&mut next, &engine);
        update(&mut next)?;
        let config = persist_runtime_settings_at(root, &next, engine)?;
        refresh_key_mapping_projection(&mut next, &config)?;
        *current = next;
        Ok(current.clone())
    }

    /// Persists a UI-owned preference without touching `config.json` or the
    /// engine generation: appearance reaches the candidate window directly.
    pub(crate) fn update_ui_preferences(
        &self,
        root: &DataRoot,
        candidate_ui: CandidateUiConfig,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let mut preferences = ui_preferences::load(root);
        preferences.candidate_ui = candidate_ui.clone();
        ui_preferences::write(root, &preferences)
            .map_err(|_| UiError::new("ui_preferences_write_failed"))?;
        let current = state.get_or_insert_with(default_settings);
        current.candidate_ui = candidate_ui;
        Ok(current.clone())
    }

    pub(crate) fn reset_key_mappings(&self, root: &DataRoot) -> Result<SettingsState, UiError> {
        let defaults =
            default_runtime_config().map_err(|_| UiError::new("runtime_config_read_failed"))?;
        self.rewrite_key_mappings(root, move |config| {
            config.key_mappings = defaults.key_mappings;
            Ok(())
        })
    }

    /// Replaces the preset toggle shortcuts while keeping expert-edited
    /// toggle mappings and all other mappings from config.json verbatim.
    pub(crate) fn set_toggle_shortcuts(
        &self,
        root: &DataRoot,
        keys: Vec<String>,
    ) -> Result<SettingsState, UiError> {
        let preset_mappings = toggle_shortcut::toggle_shortcut_mappings(&keys)
            .ok_or_else(|| UiError::new("invalid_toggle_shortcut"))?;
        self.rewrite_key_mappings(root, move |config| {
            let split = toggle_shortcut::split_toggle_mappings(&config.key_mappings);
            config.key_mappings = preset_mappings
                .into_iter()
                .chain(split.custom_toggles)
                .chain(split.others)
                .collect();
            Ok(())
        })
    }

    pub(crate) fn get_with_key_mapping_json(
        &self,
        root: &DataRoot,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let config = root
            .read_or_create_runtime_config()
            .map_err(|_| UiError::new("runtime_config_read_failed"))?;
        let engine = root
            .read_or_create_engine_parameters()
            .map_err(UiError::new)?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        refresh_key_mapping_projection(current, &config)?;
        refresh_engine_projection(current, &engine);
        Ok(current.clone())
    }

    pub(crate) fn set_paging_shortcut(
        &self,
        root: &DataRoot,
        id: PagingShortcut,
        enabled: bool,
    ) -> Result<SettingsState, UiError> {
        self.rewrite_key_mappings(root, move |config| {
            paging_shortcut::apply(&mut config.key_mappings, id, enabled);
            Ok(())
        })
    }

    pub(crate) fn set_abbreviation(
        &self,
        root: &DataRoot,
        id: AbbreviationPreset,
        enabled: bool,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime(root, |state| {
            match id {
                AbbreviationPreset::FirstLetter => state.first_letter_abbreviation = enabled,
                AbbreviationPreset::Retroflex => state.retroflex_abbreviation = enabled,
            }
            Ok(())
        })
    }

    /// Under the lifecycle lock, prepares the runtime config's key mappings
    /// with `prepare`, bumps the generation, persists, and refreshes the
    /// key-mapping projection of the settings state.
    fn rewrite_key_mappings(
        &self,
        root: &DataRoot,
        prepare: impl FnOnce(&mut StoredRuntimeConfig) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        let mut next = current.clone();
        let mut config = root
            .read_or_create_runtime_config()
            .map_err(|_| UiError::new("runtime_config_read_failed"))?;
        prepare(&mut config)?;
        config.generation = config
            .generation
            .checked_add(1)
            .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
        root.write_runtime_config(&config)
            .map_err(|_| UiError::new("runtime_config_write_failed"))?;
        refresh_key_mapping_projection(&mut next, &config)?;
        *current = next.clone();
        Ok(next)
    }
}

fn refresh_engine_projection(state: &mut SettingsState, engine: &EngineParameters) {
    state.learning_enabled = engine.learning.enabled;
    state.max_correction_edits = engine.pinyin.max_correction_edits;
    (
        state.first_letter_abbreviation,
        state.retroflex_abbreviation,
    ) = abbreviations::selection(&engine.pinyin.abbreviations);
    state.user_context_weight_percent = engine.ranking.user_context_weight_percent;
    state.boundary_penalty_units = engine.ranking.boundary_penalty_units;
}

/// Projects the effective key mappings of a runtime config onto the
/// settings state: toggle shortcut presets, custom toggle labels, and the
/// serialized mapping list shown by the read-only view.
fn refresh_key_mapping_projection(
    state: &mut SettingsState,
    config: &StoredRuntimeConfig,
) -> Result<(), UiError> {
    let selection = toggle_shortcut::detect_toggle_shortcuts(&config.key_mappings);
    state.toggle_input_shortcuts = selection.presets;
    state.custom_toggle_keys = selection.custom;
    state.paging_shortcuts = paging_shortcut::selection(&config.key_mappings);
    state.key_mapping_json = serde_json::to_string_pretty(&config.key_mappings)
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(fixtures);
    yivacy_tests!(system_settings);
    yivacy_tests!(toggle_shortcut);
    yivacy_tests!(input_preferences);
}

//! Settings state shared by desktop commands and resource managers.

use crate::error::UiError;
use crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK;
use crate::settings::persistence::{
    default_settings, persist_runtime_settings_at, read_key_mapping_json,
};
use crate::ui_preferences;
use crate::ui_preferences::CandidateUiConfig;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use yivacy_host::{default_runtime_config, DataRoot};
use yivacy_ipc::engine::RuntimeConfig;

pub(crate) mod catalog;
pub(crate) mod commands;
pub(crate) mod dictionaries;
pub(crate) mod lifecycle;
pub(crate) mod octagram;
pub(crate) mod persistence;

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
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SettingsRuntimeRequest {
    dictionary_ids: Vec<String>,
    #[serde(default = "default_true")]
    default_dictionary_enabled: bool,
    #[serde(default)]
    octagram_model_id: Option<String>,
    learning_enabled: bool,
    max_correction_edits: u8,
    #[serde(default = "default_user_context_weight_percent")]
    user_context_weight_percent: u8,
    #[serde(default = "default_boundary_penalty_units")]
    boundary_penalty_units: u8,
    log_level: String,
}

impl SettingsRuntimeRequest {
    pub(crate) fn validate(&self) -> Result<(), yivacy_ipc::ProtocolErrorCode> {
        if self.user_context_weight_percent > 50 || self.boundary_penalty_units > 64 {
            return Err(yivacy_ipc::ProtocolErrorCode::InvalidRequest);
        }
        RuntimeConfig {
            dictionary_ids: self.dictionary_ids.clone(),
            default_dictionary_enabled: self.default_dictionary_enabled,
            learning_enabled: self.learning_enabled,
            max_correction_edits: self.max_correction_edits,
            log_level: self.log_level.clone(),
            key_mappings: Vec::new(),
        }
        .validate()
    }
}

pub(crate) const fn default_user_context_weight_percent() -> u8 {
    20
}

const fn default_true() -> bool {
    true
}

const fn default_boundary_penalty_units() -> u8 {
    32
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
        update(&mut next)?;
        persist_runtime_settings_at(root, &next)?;
        next.key_mapping_json = read_key_mapping_json(root)?;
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
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        let mut next = current.clone();
        let mut config = root
            .read_or_create_runtime_config()
            .map_err(|_| UiError::new("runtime_config_read_failed"))?;
        config.generation = config
            .generation
            .checked_add(1)
            .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
        config.key_mappings = defaults.key_mappings;
        next.key_mapping_json = serde_json::to_string_pretty(&config.key_mappings)
            .map_err(|_| UiError::new("runtime_config_write_failed"))?;
        root.write_runtime_config(&config)
            .map_err(|_| UiError::new("runtime_config_write_failed"))?;
        *current = next.clone();
        Ok(next)
    }

    pub(crate) fn get_with_key_mapping_json(
        &self,
        root: &DataRoot,
    ) -> Result<SettingsState, UiError> {
        let key_mapping_json = read_key_mapping_json(root)?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        current.key_mapping_json = key_mapping_json;
        Ok(current.clone())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(fixtures);
    yivacy_tests!(system_settings);
}

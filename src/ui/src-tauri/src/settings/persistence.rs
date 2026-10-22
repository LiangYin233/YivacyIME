//! Settings projection and persistence in the product data directory.

use crate::error::UiError;
use crate::settings::catalog::{discover_imported_dictionaries, discover_octagram_models};
use crate::settings::SettingsState;
use crate::ui_preferences;
use yivacy_host::{DataRoot, RuntimeConfig as StoredRuntimeConfig, RUNTIME_CONFIG_VERSION};

pub(crate) fn default_settings() -> SettingsState {
    settings_for_root(&default_data_root())
}

pub(crate) fn settings_for_root(root: &DataRoot) -> SettingsState {
    let _ = root.ensure_layout();
    let config = root
        .read_or_create_runtime_config()
        .ok()
        .unwrap_or_default();
    settings_from_runtime_config(root, &config)
}

pub(crate) fn settings_from_runtime_config(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
) -> SettingsState {
    let dictionaries = discover_imported_dictionaries(root, &config.dictionary_ids);
    let octagram_models = discover_octagram_models(root, config.octagram_model_id.as_deref());
    let key_mapping_json =
        serde_json::to_string_pretty(&config.key_mappings).unwrap_or_else(|_| "[]".to_owned());
    SettingsState {
        candidate_ui: ui_preferences::load(root).candidate_ui,
        learning_enabled: config.learning_enabled,
        default_dictionary_enabled: config.default_dictionary_enabled,
        max_correction_edits: config.max_correction_edits,
        user_context_weight_percent: config.user_context_weight_percent,
        boundary_penalty_units: config.boundary_penalty_units,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level.clone(),
        dictionaries,
        octagram_models,
        user_dictionary_counts: None,
        key_mapping_json,
    }
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

pub(crate) fn persist_runtime_settings_at(
    root: &DataRoot,
    state: &SettingsState,
) -> Result<(), UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let existing = match root
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
    {
        Some(existing) => existing,
        None => root
            .read_or_create_runtime_config()
            .map_err(|_| UiError::new("runtime_config_write_failed"))?,
    };
    let generation = existing
        .generation
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    let enabled_octagram_models = state
        .octagram_models
        .iter()
        .filter(|model| model.enabled)
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    if enabled_octagram_models.len() > 1 {
        return Err(UiError::new("multiple_octagram_models_enabled"));
    }
    let stored = StoredRuntimeConfig {
        protocol_version: RUNTIME_CONFIG_VERSION,
        generation,
        dictionary_ids: state
            .dictionaries
            .iter()
            .filter(|dictionary| dictionary.enabled && dictionary.id.starts_with("import-"))
            .map(|dictionary| dictionary.id.clone())
            .collect(),
        default_dictionary_enabled: state.default_dictionary_enabled,
        octagram_model_id: enabled_octagram_models.into_iter().next(),
        learning_enabled: state.learning_enabled,
        max_correction_edits: state.max_correction_edits,
        user_context_weight_percent: state.user_context_weight_percent,
        boundary_penalty_units: state.boundary_penalty_units,
        log_level: state.log_level.clone(),
        key_mappings: existing.key_mappings,
    };
    root.write_runtime_config(&stored)
        .map_err(|_| UiError::new("runtime_config_write_failed"))
}

pub(crate) fn read_key_mapping_json(root: &DataRoot) -> Result<String, UiError> {
    let config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    serde_json::to_string_pretty(&config.key_mappings)
        .map_err(|_| UiError::new("runtime_config_read_failed"))
}

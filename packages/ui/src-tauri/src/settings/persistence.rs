//! Settings projection and persistence in the product data directory.

use crate::error::UiError;
use crate::settings::catalog::{discover_imported_dictionaries, discover_octagram_models};
use crate::settings::SettingsState;
use crate::settings::{abbreviations, paging_shortcut, toggle_shortcut};
use crate::ui_preferences;
use yivacy_host::{
    DataRoot, EngineParameters, RuntimeConfig as StoredRuntimeConfig, RUNTIME_CONFIG_VERSION,
};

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
    let engine = root.read_or_create_engine_parameters().unwrap_or_default();
    let dictionaries = discover_imported_dictionaries(root, &config.dictionary_ids);
    let octagram_models = discover_octagram_models(root, config.octagram_model_id.as_deref());
    let selection = toggle_shortcut::detect_toggle_shortcuts(&config.key_mappings);
    let key_mapping_json =
        serde_json::to_string_pretty(&config.key_mappings).unwrap_or_else(|_| "[]".to_owned());
    let (first_letter_abbreviation, retroflex_abbreviation) =
        abbreviations::selection(&engine.pinyin.abbreviations);
    SettingsState {
        toggle_input_shortcuts: selection.presets,
        custom_toggle_keys: selection.custom,
        candidate_ui: ui_preferences::load(root).candidate_ui,
        learning_enabled: engine.learning.enabled,
        default_dictionary_enabled: config.default_dictionary_enabled,
        max_correction_edits: engine.pinyin.max_correction_edits,
        first_letter_abbreviation,
        retroflex_abbreviation,
        user_context_weight_percent: engine.ranking.user_context_weight_percent,
        boundary_penalty_units: engine.ranking.boundary_penalty_units,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level.clone(),
        dictionaries,
        octagram_models,
        user_dictionary_counts: None,
        key_mapping_json,
        paging_shortcuts: paging_shortcut::selection(&config.key_mappings),
    }
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

pub(crate) fn persist_runtime_settings_at(
    root: &DataRoot,
    state: &SettingsState,
    mut engine: EngineParameters,
) -> Result<StoredRuntimeConfig, UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let existing = root
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    let generation = existing
        .generation
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    let mut enabled_octagram_models = state.octagram_models.iter().filter(|model| model.enabled);
    let octagram_model_id = enabled_octagram_models.next().map(|model| model.id.clone());
    if enabled_octagram_models.next().is_some() {
        return Err(UiError::new("multiple_octagram_models_enabled"));
    }
    let abbreviations_changed = abbreviations::apply(
        &mut engine.pinyin.abbreviations,
        state.first_letter_abbreviation,
        state.retroflex_abbreviation,
    );
    let engine_changed = abbreviations_changed
        || engine.learning.enabled != state.learning_enabled
        || engine.pinyin.max_correction_edits != state.max_correction_edits
        || engine.ranking.user_context_weight_percent != state.user_context_weight_percent
        || engine.ranking.boundary_penalty_units != state.boundary_penalty_units;
    engine.learning.enabled = state.learning_enabled;
    engine.pinyin.max_correction_edits = state.max_correction_edits;
    engine.ranking.user_context_weight_percent = state.user_context_weight_percent;
    engine.ranking.boundary_penalty_units = state.boundary_penalty_units;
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
        octagram_model_id,
        log_level: state.log_level.clone(),
        key_mappings: existing.key_mappings,
    };
    stored
        .validate()
        .map_err(|_| UiError::new("runtime_config_write_failed"))?;
    if engine_changed {
        root.write_engine_parameters(&engine)
            .map_err(UiError::new)?;
    }
    root.write_runtime_config(&stored)
        .map_err(|_| UiError::new("runtime_config_write_failed"))?;
    Ok(stored)
}

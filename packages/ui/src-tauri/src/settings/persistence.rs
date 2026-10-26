//! Reads and edits the canonical configuration files, then projects settings for the UI.
use crate::error::UiError;
use crate::settings::catalog::{discover_imported_dictionaries, discover_octagram_models};
use crate::settings::{abbreviations, paging_shortcut, toggle_shortcut, SettingsState};
use crate::ui_preferences;
use yivacy_host::{
    files::write_atomic, DataRoot, EngineParameters, RuntimeConfig as StoredRuntimeConfig,
};

pub(crate) fn settings_for_root(root: &DataRoot) -> Result<SettingsState, UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let config = root
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    settings_from_runtime_config(root, &config)
}

pub(crate) fn settings_from_runtime_config(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
) -> Result<SettingsState, UiError> {
    let engine = root
        .read_engine_parameters()
        .map_err(UiError::new)?
        .unwrap_or_default();
    let dictionaries = discover_imported_dictionaries(root, &config.dictionary_ids);
    let selection = toggle_shortcut::detect_toggle_shortcuts(&config.key_mappings);
    let key_mapping_json =
        serde_json::to_string_pretty(&config.key_mappings).unwrap_or_else(|_| "[]".to_owned());
    let (first_letter_abbreviation, retroflex_abbreviation) =
        abbreviations::selection(&engine.pinyin.abbreviations);
    Ok(SettingsState {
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
        octagram_models: discover_octagram_models(root, config.octagram_model_id.as_deref()),
        user_dictionary_counts: None,
        key_mapping_json,
        paging_shortcuts: paging_shortcut::selection(&config.key_mappings),
    })
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

pub(crate) fn update_runtime(
    root: &DataRoot,
    update: impl FnOnce(&mut StoredRuntimeConfig, &mut EngineParameters) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let mut config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    let mut engine = root
        .read_or_create_engine_parameters()
        .map_err(UiError::new)?;
    let original_engine = engine.clone();
    update(&mut config, &mut engine)?;
    config.generation = config
        .generation
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    config
        .validate()
        .map_err(|_| UiError::new("runtime_config_write_failed"))?;
    engine.validate().map_err(UiError::new)?;
    let backup = if engine != original_engine {
        let bytes = std::fs::read(root.engine_parameters_path()).map_err(UiError::new)?;
        root.write_engine_parameters(&engine)
            .map_err(UiError::new)?;
        Some(bytes)
    } else {
        None
    };
    if root.write_runtime_config(&config).is_err() {
        if let Some(bytes) = backup {
            write_atomic(&root.engine_parameters_path(), &bytes)
                .map_err(|error| UiError::new(format!("engine_config_rollback_failed: {error}")))?;
        }
        return Err(UiError::new("runtime_config_write_failed"));
    }
    settings_from_runtime_config(root, &config)
}

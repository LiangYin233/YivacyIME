//! Reads and edits the canonical configuration files, then projects settings for the UI.
use crate::error::UiError;
use crate::settings::catalog::{discover_imported_dictionaries, discover_octagram_models};
use crate::settings::{abbreviations, paging_shortcut, toggle_shortcut, SettingsState};
use crate::ui_preferences;
use yivacy_host::{DataRoot, EngineParameters, RuntimeConfig as StoredRuntimeConfig};

#[derive(Clone, Copy)]
pub(crate) enum SettingsResources {
    None,
    Dictionaries,
    Octagram,
    All,
}

pub(crate) fn settings_for_root(root: &DataRoot) -> Result<SettingsState, UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let config = root
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    settings_from_runtime_config(root, &config, SettingsResources::All)
}

pub(crate) fn settings_from_runtime_config(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
    resources: SettingsResources,
) -> Result<SettingsState, UiError> {
    let engine = root
        .read_engine_parameters()
        .map_err(UiError::new)?
        .unwrap_or_default();
    let selection = toggle_shortcut::detect_toggle_shortcuts(&config.key_mappings);
    let key_mapping_json =
        serde_json::to_string_pretty(&config.key_mappings).unwrap_or_else(|_| "[]".to_owned());
    let (first_letter_abbreviation, retroflex_abbreviation) =
        abbreviations::selection(&engine.pinyin.abbreviations);
    let mut settings = SettingsState {
        toggle_input_shortcuts: selection.presets,
        custom_toggle_keys: selection.custom,
        candidate_ui: ui_preferences::load(root).candidate_ui,
        extensions: config.extensions,
        learning_enabled: engine.learning.enabled,
        default_dictionary_enabled: config.default_dictionary_enabled,
        max_correction_edits: engine.pinyin.max_correction_edits,
        first_letter_abbreviation,
        retroflex_abbreviation,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level.clone(),
        dictionaries: None,
        octagram_models: None,
        user_dictionary_counts: None,
        key_mapping_json,
        paging_shortcuts: paging_shortcut::selection(&config.key_mappings),
    };
    if matches!(
        resources,
        SettingsResources::Dictionaries | SettingsResources::All
    ) {
        settings.dictionaries = Some(discover_imported_dictionaries(root, &config.dictionary_ids));
    }
    if matches!(
        resources,
        SettingsResources::Octagram | SettingsResources::All
    ) {
        settings.octagram_models = Some(discover_octagram_models(
            root,
            config.octagram_model_id.as_deref(),
        ));
    }
    Ok(settings)
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

pub(crate) fn update_runtime(
    root: &DataRoot,
    update: impl FnOnce(&mut StoredRuntimeConfig, &mut EngineParameters) -> Result<(), UiError>,
    resources: SettingsResources,
) -> Result<SettingsState, UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let mut config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    let mut engine = root
        .read_or_create_engine_parameters()
        .map_err(UiError::new)?;
    update(&mut config, &mut engine)?;
    config.generation = config
        .generation
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    root.write_runtime_settings(&config, &engine)
        .map_err(|error| {
            if error.path == root.desired_config_path() {
                UiError::new("runtime_config_write_failed")
            } else {
                UiError::new(error)
            }
        })?;
    settings_from_runtime_config(root, &config, resources)
}

//! Reads and edits the canonical configuration files, then projects settings for the UI.
use crate::error::UiError;
use crate::settings::catalog::{discover_imported_dictionaries, discover_octagram_models};
use crate::settings::{abbreviations, paging_shortcut, toggle_shortcut, SettingsState};
use crate::ui_preferences;
use crate::ui_preferences::CandidateUiConfig;
use std::path::Path;
use yivacy_host::{DataRoot, EngineParameters, RuntimeConfig as StoredRuntimeConfig};

pub(crate) fn remove_resource_directory(
    root: &DataRoot,
    directory: &Path,
    resources: SettingsResources,
    error_prefix: &str,
    update: impl FnOnce(&mut StoredRuntimeConfig) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    let mut config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new(format!("{error_prefix}_config_read_failed")))?;
    let original = config.clone();
    update(&mut config)?;
    let write = |config: &StoredRuntimeConfig| {
        root.write_runtime_config(config)
            .map_err(|_| UiError::new(format!("{error_prefix}_config_write_failed")))
    };
    if config != original {
        write(&config)?;
    }
    if std::fs::remove_dir_all(directory).is_err() {
        if config != original {
            let _ = write(&original);
        }
        return Err(UiError::new(format!("{error_prefix}_remove_failed")));
    }
    settings_from_runtime_config(root, &config, resources)
}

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
    let (engine, candidate_ui) = read_projection_inputs(root)?;
    Ok(settings_from_parts(
        root,
        config,
        &engine,
        candidate_ui,
        resources,
    ))
}

pub(crate) fn read_projection_inputs(
    root: &DataRoot,
) -> Result<(EngineParameters, CandidateUiConfig), UiError> {
    let engine = root
        .read_engine_parameters()
        .map_err(UiError::new)?
        .unwrap_or_default();
    let candidate_ui = read_candidate_ui(root)?;
    Ok((engine, candidate_ui))
}

fn read_candidate_ui(root: &DataRoot) -> Result<CandidateUiConfig, UiError> {
    Ok(ui_preferences::read(root)
        .map_err(|_| UiError::new("ui_preferences_read_failed"))?
        .unwrap_or_default()
        .candidate_ui)
}

pub(crate) fn settings_from_parts(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
    engine: &EngineParameters,
    candidate_ui: CandidateUiConfig,
    resources: SettingsResources,
) -> SettingsState {
    let selection = toggle_shortcut::detect_toggle_shortcuts(&config.key_mappings);
    let (first_letter_abbreviation, retroflex_abbreviation) =
        abbreviations::selection(&engine.pinyin.abbreviations);
    let mut settings = SettingsState {
        toggle_input_shortcuts: selection.presets,
        custom_toggle_keys: selection.custom,
        candidate_ui,
        extensions: config.extensions,
        learning_enabled: engine.learning.enabled,
        max_correction_edits: engine.pinyin.max_correction_edits,
        first_letter_abbreviation,
        retroflex_abbreviation,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level.clone(),
        dictionaries: None,
        octagram_models: None,
        key_mappings: config.key_mappings.clone(),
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
    settings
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
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    let (mut engine, candidate_ui) = read_projection_inputs(root)?;
    update(&mut config, &mut engine)?;
    let next = settings_from_parts(root, &config, &engine, candidate_ui, resources);
    root.write_runtime_settings(&config, &engine)
        .map_err(|error| {
            if error.path == root.desired_config_path() {
                UiError::new("runtime_config_write_failed")
            } else {
                UiError::new(error)
            }
        })?;
    Ok(next)
}

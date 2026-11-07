//! Reads and edits canonical configuration files under the data-root transaction.

use crate::error::UiError;
use crate::settings::catalog::{
    discover_imported_dictionaries_with_count, discover_octagram_models,
};
use crate::settings::{abbreviations, paging_shortcut, toggle_shortcut, SettingsState};
use crate::ui_preferences::{CandidateUiConfig, UiPreferences};
use yivacy_host::{
    DataRoot, DataTransaction, EngineParameters, RuntimeConfig as StoredRuntimeConfig,
};

#[derive(Clone, Copy)]
pub(crate) enum SettingsResources {
    None,
    Dictionaries,
    Octagram,
    All,
}

pub(crate) fn settings_for_transaction(
    transaction: &DataTransaction<'_>,
) -> Result<SettingsState, UiError> {
    let root: &DataRoot = transaction;
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let config = transaction
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    let (engine, candidate_ui) = read_projection_inputs(transaction)?;
    Ok(settings_from_parts(
        root,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::All,
        None,
    ))
}

pub(crate) fn read_projection_inputs(
    transaction: &DataTransaction<'_>,
) -> Result<(EngineParameters, CandidateUiConfig), UiError> {
    let engine = transaction
        .read_engine_parameters()
        .map_err(UiError::new)?
        .unwrap_or_default();
    let candidate_ui = read_candidate_ui(transaction)?;
    Ok((engine, candidate_ui))
}

pub(crate) fn read_candidate_ui(
    transaction: &DataTransaction<'_>,
) -> Result<CandidateUiConfig, UiError> {
    transaction
        .read_ui_document::<UiPreferences>()
        .map_err(|_| UiError::new("ui_preferences_read_failed"))
        .map(|preferences| preferences.unwrap_or_default().candidate_ui)
}

pub(crate) fn settings_from_parts(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
    engine: &EngineParameters,
    candidate_ui: CandidateUiConfig,
    resources: SettingsResources,
    imported_dictionary_count: Option<(&str, usize)>,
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
        settings.dictionaries = Some(discover_imported_dictionaries_with_count(
            root,
            &config.dictionary_ids,
            imported_dictionary_count,
        ));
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

pub(crate) fn update_runtime_config(
    transaction: &mut DataTransaction<'_>,
    update: impl FnOnce(&mut StoredRuntimeConfig) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    transaction
        .ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let (engine, candidate_ui) = read_projection_inputs(transaction)?;
    let config = transaction
        .update_runtime_config(|config| update(config).map_err(UpdateError::Change))
        .map_err(|error| match error {
            UpdateError::Change(error) => error,
            UpdateError::Config(error) => {
                crate::error::config_access_error(error, "runtime_config")
            }
        })?;
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::None,
        None,
    ))
}

pub(crate) fn update_engine_parameters(
    transaction: &mut DataTransaction<'_>,
    update: impl FnOnce(&mut EngineParameters) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    transaction
        .ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let config = transaction
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    let candidate_ui = read_candidate_ui(transaction)?;
    let engine = transaction
        .update_engine_parameters(|engine| update(engine).map_err(UpdateError::Change))
        .map_err(|error| match error {
            UpdateError::Change(error) => error,
            UpdateError::Config(error) => {
                crate::error::config_access_error(error, "engine_parameters")
            }
        })?;
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::None,
        None,
    ))
}

enum UpdateError {
    Change(UiError),
    Config(yivacy_host::ConfigError),
}

impl From<yivacy_host::ConfigError> for UpdateError {
    fn from(error: yivacy_host::ConfigError) -> Self {
        Self::Config(error)
    }
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

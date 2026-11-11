//! Reads and edits canonical configuration files under the data-root transaction.

use crate::error::UiError;
use crate::settings::catalog::{
    discover_imported_dictionaries_with_count, discover_octagram_models,
};
use crate::settings::{abbreviations, paging_shortcut, toggle_shortcut, SettingsState};
use crate::ui_preferences::{CandidateUiConfig, UiPreferences};
use std::borrow::Cow;
use std::path::Path;
use yivacy_host::{
    ConfigError, DataRoot, DataTransaction, EngineParameters, ResourceKind,
    RuntimeConfig as StoredRuntimeConfig, StagedResource,
};

#[derive(Clone, Copy)]
pub(crate) enum SettingsResources {
    None,
    Dictionaries,
    Octagram,
    All,
}

pub(crate) fn ensure_layout(root: &DataRoot) -> Result<(), UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))
}

pub(crate) fn settings_for_transaction(
    transaction: &DataTransaction<'_>,
) -> Result<SettingsState, UiError> {
    let root: &DataRoot = transaction;
    ensure_layout(root)?;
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

fn read_projection_inputs(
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

pub(crate) fn publish_enabled_resource(
    transaction: &mut DataTransaction<'_>,
    staged: StagedResource,
    kind: ResourceKind,
    imported_dictionary_entries: Option<usize>,
    map_error: impl FnOnce(ConfigError, &Path) -> UiError,
) -> Result<SettingsState, UiError> {
    ensure_layout(transaction)?;
    apply_resource_change(transaction, kind, move |transaction| {
        let config_path = transaction.desired_config_path();
        let published = transaction
            .publish_resource(staged, true)
            .map_err(|error| map_error(error, &config_path))?;
        let config = published
            .config
            .expect("enabled resource publication updates runtime config");
        let imported_dictionary_count =
            imported_dictionary_entries.map(|count| (Cow::Owned(published.id), count));
        Ok((config, imported_dictionary_count))
    })
}

pub(crate) fn update_resource_config<'a>(
    transaction: &mut DataTransaction<'_>,
    kind: ResourceKind,
    validate: impl FnOnce() -> Result<Option<(&'a str, usize)>, UiError>,
    update: impl FnOnce(&mut StoredRuntimeConfig),
) -> Result<SettingsState, UiError> {
    apply_resource_change(transaction, kind, |transaction| {
        let dictionary_count = validate()?.map(|(id, count)| (Cow::Borrowed(id), count));
        let config = transaction
            .update_runtime_config(|config| {
                update(config);
                Ok::<(), ConfigError>(())
            })
            .map_err(|error| crate::error::config_access_error(error, "runtime_config"))?;
        Ok((config, dictionary_count))
    })
}

fn apply_resource_change<'a>(
    transaction: &mut DataTransaction<'_>,
    kind: ResourceKind,
    apply: impl FnOnce(
        &mut DataTransaction<'_>,
    ) -> Result<(StoredRuntimeConfig, Option<(Cow<'a, str>, usize)>), UiError>,
) -> Result<SettingsState, UiError> {
    let (engine, candidate_ui) = read_projection_inputs(transaction)?;
    let (config, imported_dictionary_count) = apply(transaction)?;
    let resources = match kind {
        ResourceKind::Dictionary => SettingsResources::Dictionaries,
        ResourceKind::Octagram => SettingsResources::Octagram,
    };
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        resources,
        imported_dictionary_count
            .as_ref()
            .map(|(id, count)| (id.as_ref(), *count)),
    ))
}

pub(crate) fn remove_resource(
    transaction: &mut DataTransaction<'_>,
    kind: ResourceKind,
    id: &str,
    invalid_code: &'static str,
    operation_code: &'static str,
) -> Result<SettingsState, UiError> {
    let document = match kind {
        ResourceKind::Dictionary => "dictionary_config",
        ResourceKind::Octagram => "octagram_config",
    };
    apply_resource_change(transaction, kind, move |transaction| {
        let config_path = transaction.desired_config_path();
        let config = transaction
            .remove_resource(kind, id)
            .map_err(|error| {
                if error.kind == yivacy_host::DataError::InvalidIdentifier {
                    UiError::new(invalid_code)
                } else {
                    crate::error::config_or_operation_error(
                        error,
                        &config_path,
                        document,
                        operation_code,
                    )
                }
            })?
            .unwrap_or_default();
        Ok((config, None))
    })
}

pub(crate) fn update_runtime_config(
    transaction: &mut DataTransaction<'_>,
    update: impl FnOnce(&mut StoredRuntimeConfig) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    ensure_layout(transaction)?;
    let (engine, candidate_ui) = read_projection_inputs(transaction)?;
    let config = transaction
        .update_runtime_config(|config| update(config).map_err(UpdateError::Change))
        .map_err(|error| map_update_error(error, "runtime_config"))?;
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
    ensure_layout(transaction)?;
    let config = transaction
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .unwrap_or_default();
    let candidate_ui = read_candidate_ui(transaction)?;
    let engine = transaction
        .update_engine_parameters(|engine| update(engine).map_err(UpdateError::Change))
        .map_err(|error| map_update_error(error, "engine_parameters"))?;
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

fn map_update_error(error: UpdateError, document: &str) -> UiError {
    match error {
        UpdateError::Change(error) => error,
        UpdateError::Config(error) => crate::error::config_access_error(error, document),
    }
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

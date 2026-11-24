//! Canonical settings store and transactional configuration persistence.

use crate::error::UiError;
use crate::settings::abbreviations::{self, AbbreviationPreset};
use crate::settings::catalog::{discover_dictionaries, discover_octagram_models};
use crate::settings::shortcuts::{self, PagingShortcut};
use crate::settings::{dictionaries, octagram, SettingsChange, SettingsState};
use crate::ui_preferences::{self, CandidateUiConfig, UiPreferences};
use yivacy_host::{
    ConfigError, DataRoot, DataTransaction, EngineConfig, ExtensionConfig,
    RuntimeConfig as StoredRuntimeConfig,
};

#[derive(Clone, Copy)]
pub(crate) enum SettingsResources {
    None,
    Dictionaries,
    Octagram,
    All,
}

pub(crate) fn default_data_root() -> DataRoot {
    DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute")
}

pub(crate) fn ensure_layout(root: &DataRoot) -> Result<(), UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))
}

#[derive(Clone)]
pub(crate) struct SettingsStateStore {
    root: DataRoot,
    candidate_ui: std::sync::Arc<std::sync::RwLock<CandidateUiConfig>>,
}

impl Default for SettingsStateStore {
    fn default() -> Self {
        Self::for_root(default_data_root())
    }
}

impl SettingsStateStore {
    pub(crate) fn apply(&self, change: SettingsChange) -> Result<SettingsState, UiError> {
        use SettingsChange::*;
        match change {
            CandidateUi { config } => self.update_ui_preferences(config),
            Learning { enabled } => self.update_engine_parameters(|engine| {
                engine.learning.enabled = enabled;
                Ok(())
            }),
            Extensions { extensions } => self.set_extensions(extensions),
            LogLevel { level } => self.update_runtime_config(|config| {
                if !matches!(level.as_str(), "error" | "warn" | "info" | "debug") {
                    return Err(UiError::new("invalid_log_level"));
                }
                config.log_level = level;
                Ok(())
            }),
            ToggleShortcuts { keys } => self.set_toggle_shortcuts(keys),
            PagingShortcut { id, enabled } => self.set_paging_shortcut(id, enabled),
            Abbreviation { id, enabled } => self.set_abbreviation(id, enabled),
            FuzzyPinyin { fuzzy_pinyin } => self.update_engine_parameters(|engine| {
                engine.pinyin.fuzzy = fuzzy_pinyin;
                Ok(())
            }),
            ResetKeyMappings => self.reset_key_mappings(),
            ImportDictionary { path } => {
                dictionaries::import_dictionary_from_path(self.root(), std::path::Path::new(&path))
            }
            RemoveDictionary { file } => dictionaries::remove_dictionary(self.root(), &file),
            RebuildDictionary => dictionaries::rebuild_dictionary(self.root()),
            ImportOctagramModel { path } => {
                octagram::import_octagram_model_from_path(self.root(), std::path::Path::new(&path))
            }
            RemoveOctagramModel { id } => octagram::remove_octagram_model(self.root(), &id),
            OctagramModelEnabled { id, enabled } => {
                octagram::set_octagram_model_enabled(self.root(), &id, enabled)
            }
            OctagramContext { enabled } => self.update_engine_parameters(|engine| {
                engine.octagram.context_enabled = enabled;
                Ok(())
            }),
        }
    }

    pub(crate) fn for_root(root: DataRoot) -> Self {
        let candidate_ui = std::sync::Arc::new(std::sync::RwLock::new(
            ui_preferences::load(&root).candidate_ui,
        ));
        Self { root, candidate_ui }
    }

    pub(crate) fn candidate_ui(&self) -> CandidateUiConfig {
        self.candidate_ui
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn publish_candidate_ui(&self, config: CandidateUiConfig) {
        *self
            .candidate_ui
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = config;
    }

    pub(crate) fn root(&self) -> &DataRoot {
        &self.root
    }

    fn in_transaction<T>(
        &self,
        operation: impl FnOnce(&mut DataTransaction<'_>) -> Result<T, UiError>,
    ) -> Result<T, UiError> {
        let mut transaction = self.root.transaction();
        ensure_layout(&transaction)?;
        operation(&mut transaction)
    }

    pub(crate) fn get(&self) -> Result<SettingsState, UiError> {
        self.in_transaction(|transaction| project_state(transaction, SettingsResources::All))
    }

    pub(crate) fn update_engine_parameters(
        &self,
        update: impl FnOnce(&mut EngineConfig) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        self.in_transaction(|transaction| {
            let config = read_runtime_config(transaction)?;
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
            ))
        })
    }

    pub(crate) fn update_runtime_config(
        &self,
        update: impl FnOnce(&mut StoredRuntimeConfig) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        self.in_transaction(|transaction| {
            project_runtime_change(transaction, SettingsResources::None, |transaction| {
                transaction
                    .update_runtime_config(|config| update(config).map_err(UpdateError::Change))
                    .map_err(|error| map_update_error(error, "runtime_config"))
            })
        })
    }

    pub(crate) fn set_extensions(
        &self,
        extensions: ExtensionConfig,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime_config(|config| {
            config.extensions = extensions;
            Ok(())
        })
    }

    pub(crate) fn update_ui_preferences(
        &self,
        candidate_ui: CandidateUiConfig,
    ) -> Result<SettingsState, UiError> {
        let next = self.in_transaction(|transaction| {
            let config = read_runtime_config(transaction)?;
            let engine = read_engine_parameters(transaction)?;
            transaction
                .write_ui_document(&UiPreferences {
                    candidate_ui: candidate_ui.clone(),
                })
                .map_err(|error| {
                    if error.kind == yivacy_host::DataError::InvalidConfig {
                        UiError::new("invalid_candidate_ui")
                    } else {
                        UiError::new("ui_preferences_write_failed")
                    }
                })?;
            Ok(settings_from_parts(
                transaction,
                &config,
                &engine,
                candidate_ui.clone(),
                SettingsResources::None,
            ))
        })?;
        self.publish_candidate_ui(candidate_ui);
        Ok(next)
    }

    pub(crate) fn reset_key_mappings(&self) -> Result<SettingsState, UiError> {
        self.update_runtime_config(|config| {
            config.key_mappings = StoredRuntimeConfig::default().key_mappings;
            Ok(())
        })
    }

    pub(crate) fn set_toggle_shortcuts(&self, keys: Vec<String>) -> Result<SettingsState, UiError> {
        let presets = shortcuts::toggle_shortcut_mappings(&keys)
            .ok_or_else(|| UiError::new("invalid_toggle_shortcut"))?;
        self.update_runtime_config(|config| {
            let split = shortcuts::split_toggle_mappings(&config.key_mappings);
            config.key_mappings = presets
                .into_iter()
                .chain(split.custom_toggles)
                .chain(split.others)
                .collect();
            Ok(())
        })
    }

    pub(crate) fn set_paging_shortcut(
        &self,
        id: PagingShortcut,
        enabled: bool,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime_config(|config| {
            shortcuts::apply_paging_shortcut(&mut config.key_mappings, id, enabled);
            Ok(())
        })
    }

    pub(crate) fn set_abbreviation(
        &self,
        id: AbbreviationPreset,
        enabled: bool,
    ) -> Result<SettingsState, UiError> {
        self.update_engine_parameters(|engine| {
            let (mut first, mut retroflex) = abbreviations::selection(&engine.pinyin.abbreviations);
            match id {
                AbbreviationPreset::FirstLetter => first = enabled,
                AbbreviationPreset::Retroflex => retroflex = enabled,
            }
            abbreviations::apply(&mut engine.pinyin.abbreviations, first, retroflex);
            Ok(())
        })
    }
}

pub(crate) fn settings_for_transaction(
    transaction: &DataTransaction<'_>,
    resources: SettingsResources,
) -> Result<SettingsState, UiError> {
    ensure_layout(transaction)?;
    project_state(transaction, resources)
}

pub(crate) fn project_runtime_change(
    transaction: &mut DataTransaction<'_>,
    resources: SettingsResources,
    apply: impl FnOnce(&mut DataTransaction<'_>) -> Result<StoredRuntimeConfig, UiError>,
) -> Result<SettingsState, UiError> {
    ensure_layout(transaction)?;
    let engine = read_engine_parameters(transaction)?;
    let candidate_ui = read_candidate_ui(transaction)?;
    let config = apply(transaction)?;
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        resources,
    ))
}

fn project_state(
    transaction: &DataTransaction<'_>,
    resources: SettingsResources,
) -> Result<SettingsState, UiError> {
    let config = read_runtime_config(transaction)?;
    let engine = read_engine_parameters(transaction)?;
    let candidate_ui = read_candidate_ui(transaction)?;
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        resources,
    ))
}

fn read_runtime_config(transaction: &DataTransaction<'_>) -> Result<StoredRuntimeConfig, UiError> {
    transaction
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))
        .map(Option::unwrap_or_default)
}

fn read_engine_parameters(transaction: &DataTransaction<'_>) -> Result<EngineConfig, UiError> {
    transaction
        .read_engine_parameters()
        .map_err(UiError::new)
        .map(Option::unwrap_or_default)
}

fn read_candidate_ui(transaction: &DataTransaction<'_>) -> Result<CandidateUiConfig, UiError> {
    crate::ui_preferences::read(transaction)
        .map(|preferences| preferences.unwrap_or_default().candidate_ui)
}

fn settings_from_parts(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
    engine: &EngineConfig,
    candidate_ui: CandidateUiConfig,
    resources: SettingsResources,
) -> SettingsState {
    let selection = shortcuts::detect_toggle_shortcuts(&config.key_mappings);
    let (first_letter_abbreviation, retroflex_abbreviation) =
        abbreviations::selection(&engine.pinyin.abbreviations);
    let mut settings = SettingsState {
        toggle_input_shortcuts: selection.presets,
        custom_toggle_keys: selection.custom,
        candidate_ui,
        extensions: config.extensions,
        learning_enabled: engine.learning.enabled,
        octagram_context_enabled: engine.octagram.context_enabled,
        first_letter_abbreviation,
        retroflex_abbreviation,
        fuzzy_pinyin: engine.pinyin.fuzzy,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level.clone(),
        dictionaries: None,
        octagram_models: None,
        key_mappings: config.key_mappings.clone(),
        paging_shortcuts: shortcuts::paging_selection(&config.key_mappings),
    };
    if matches!(
        resources,
        SettingsResources::Dictionaries | SettingsResources::All
    ) {
        settings.dictionaries = Some(discover_dictionaries(root));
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

enum UpdateError {
    Change(UiError),
    Config(ConfigError),
}

impl From<ConfigError> for UpdateError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

fn map_update_error(error: UpdateError, document: &str) -> UiError {
    match error {
        UpdateError::Change(error) => error,
        UpdateError::Config(error) => crate::error::config_access_error(error, document),
    }
}

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(store);
}

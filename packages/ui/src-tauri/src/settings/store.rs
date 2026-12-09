//! Canonical settings store and transactional configuration persistence.

use crate::error::UiError;
use crate::settings::abbreviations::{self, AbbreviationPreset};
use crate::settings::catalog::{discover_dictionaries, discover_octagram_model};
use crate::settings::{dictionaries, octagram, SettingsChange, SettingsState};
use crate::ui_preferences::{
    self, CandidateLayout, CandidateTagConfig, CandidateUiConfig, UiPreferences,
};
use yivacy_host::key_mappings::{PagingShortcut, ToggleShortcutKey};
use yivacy_host::{
    ConfigError, DataRoot, DataTransaction, EngineConfig, ExtensionConfig,
    RuntimeConfig as StoredRuntimeConfig,
};

#[derive(Clone, Copy)]
pub(crate) enum SettingsResources {
    None,
    Dictionaries,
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
    ui_preferences: std::sync::Arc<std::sync::RwLock<UiPreferences>>,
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
            CandidateUi { config } => self.update_candidate_ui(config),
            Learning { enabled } => self.update_engine_parameters(|engine| {
                engine.learning.enabled = enabled;
                Ok(())
            }),
            Extensions { extensions } => self.set_extensions(extensions),
            CandidateTags { candidate_tags } => self.update_candidate_tags(candidate_tags),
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
            ImportDictionary { paths } => dictionaries::import_dictionary_from_paths(
                self.root(),
                &paths,
                dictionaries::run_builder,
            ),
            RemoveDictionary { file } => {
                dictionaries::remove_dictionary(self.root(), &file, dictionaries::run_builder)
            }
            RebuildDictionary => dictionaries::rebuild_dictionary(self.root()),
            ImportOctagramModel { path } => {
                octagram::import_octagram_model_from_path(self.root(), std::path::Path::new(&path))
            }
            RemoveOctagramModel => octagram::remove_octagram_model(self.root()),
            OctagramModelEnabled { enabled } => {
                octagram::set_octagram_model_enabled(self.root(), enabled)
            }
            OctagramContext { enabled } => self.update_engine_parameters(|engine| {
                engine.octagram.context_enabled = enabled;
                Ok(())
            }),
            Reranker { enabled } => self.update_engine_parameters(|engine| {
                engine.reranker.enabled = enabled;
                Ok(())
            }),
            RerankerContext { enabled } => self.update_engine_parameters(|engine| {
                engine.reranker.context_enabled = enabled;
                Ok(())
            }),
        }
    }

    pub(crate) fn for_root(root: DataRoot) -> Self {
        let ui_preferences =
            std::sync::Arc::new(std::sync::RwLock::new(ui_preferences::load(&root)));
        Self {
            root,
            ui_preferences,
        }
    }

    pub(crate) fn ui_preferences(&self) -> UiPreferences {
        self.read_ui_preferences(UiPreferences::clone)
    }

    pub(crate) fn candidate_ui(&self) -> CandidateUiConfig {
        self.read_ui_preferences(|preferences| preferences.candidate_ui.clone())
    }

    pub(crate) fn candidate_tags(&self) -> CandidateTagConfig {
        self.read_ui_preferences(|preferences| preferences.candidate_tags)
    }

    /// Fade-out duration of the candidate window, read without copying the palette.
    pub(crate) fn candidate_exit_ms(&self) -> u16 {
        self.read_ui_preferences(|preferences| preferences.candidate_ui.exit_ms)
    }

    /// Arrangement of the candidate window, which the action menu follows.
    pub(crate) fn candidate_layout(&self) -> CandidateLayout {
        self.read_ui_preferences(|preferences| preferences.candidate_ui.layout)
    }

    /// Copies out only what `read` returns, so callers never clone the whole document.
    fn read_ui_preferences<T>(&self, read: impl FnOnce(&UiPreferences) -> T) -> T {
        let preferences = self
            .ui_preferences
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read(&preferences)
    }

    pub(crate) fn publish_ui_preferences(&self, preferences: UiPreferences) {
        *self
            .ui_preferences
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = preferences;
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
            let ui_preferences = read_ui_preferences(transaction)?;
            let engine = transaction
                .update_engine_parameters(|engine| update(engine).map_err(UpdateError::Change))
                .map_err(|error| map_update_error(error, "engine_parameters"))?;
            Ok(settings_from_parts(
                transaction,
                &config,
                &engine,
                ui_preferences,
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

    pub(crate) fn update_candidate_ui(
        &self,
        candidate_ui: CandidateUiConfig,
    ) -> Result<SettingsState, UiError> {
        self.update_ui_preferences(|preferences| {
            preferences.candidate_ui = candidate_ui;
        })
    }

    pub(crate) fn update_candidate_tags(
        &self,
        candidate_tags: CandidateTagConfig,
    ) -> Result<SettingsState, UiError> {
        self.update_ui_preferences(|preferences| {
            preferences.candidate_tags = candidate_tags;
        })
    }

    fn update_ui_preferences(
        &self,
        update: impl FnOnce(&mut UiPreferences),
    ) -> Result<SettingsState, UiError> {
        let (next, preferences) = self.in_transaction(|transaction| {
            let config = read_runtime_config(transaction)?;
            let engine = read_engine_parameters(transaction)?;
            let mut preferences = read_ui_preferences(transaction)?;
            update(&mut preferences);
            transaction
                .write_ui_document(&preferences)
                .map_err(|error| {
                    if error.kind == yivacy_host::DataError::InvalidConfig {
                        UiError::new("invalid_candidate_ui")
                    } else {
                        UiError::new("ui_preferences_write_failed")
                    }
                })?;
            let state = settings_from_parts(
                transaction,
                &config,
                &engine,
                preferences.clone(),
                SettingsResources::None,
            );
            Ok((state, preferences))
        })?;
        self.publish_ui_preferences(preferences);
        Ok(next)
    }

    pub(crate) fn set_toggle_shortcuts(
        &self,
        keys: Vec<ToggleShortcutKey>,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime_config(|config| {
            config.toggle_input_shortcuts =
                [ToggleShortcutKey::LeftShift, ToggleShortcutKey::RightShift]
                    .into_iter()
                    .filter(|preset| keys.contains(preset))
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
            config.paging_shortcuts = [PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
                .into_iter()
                .filter(|preset| {
                    if *preset == id {
                        enabled
                    } else {
                        config.paging_shortcuts.contains(preset)
                    }
                })
                .collect();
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
    let ui_preferences = read_ui_preferences(transaction)?;
    let config = apply(transaction)?;
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        ui_preferences,
        resources,
    ))
}

fn project_state(
    transaction: &DataTransaction<'_>,
    resources: SettingsResources,
) -> Result<SettingsState, UiError> {
    let config = read_runtime_config(transaction)?;
    let engine = read_engine_parameters(transaction)?;
    let ui_preferences = read_ui_preferences(transaction)?;
    Ok(settings_from_parts(
        transaction,
        &config,
        &engine,
        ui_preferences,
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

fn read_ui_preferences(transaction: &DataTransaction<'_>) -> Result<UiPreferences, UiError> {
    crate::ui_preferences::read(transaction).map(Option::unwrap_or_default)
}

fn settings_from_parts(
    root: &DataRoot,
    config: &StoredRuntimeConfig,
    engine: &EngineConfig,
    ui_preferences: UiPreferences,
    resources: SettingsResources,
) -> SettingsState {
    let (first_letter_abbreviation, retroflex_abbreviation) =
        abbreviations::selection(&engine.pinyin.abbreviations);
    let mut settings = SettingsState {
        toggle_input_shortcuts: config.toggle_input_shortcuts.clone(),
        candidate_ui: ui_preferences.candidate_ui,
        extensions: config.extensions,
        candidate_tags: ui_preferences.candidate_tags,
        learning_enabled: engine.learning.enabled,
        octagram_context_enabled: engine.octagram.context_enabled,
        reranker_enabled: engine.reranker.enabled,
        reranker_context_enabled: engine.reranker.context_enabled,
        first_letter_abbreviation,
        retroflex_abbreviation,
        fuzzy_pinyin: engine.pinyin.fuzzy,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level.clone(),
        dictionaries: None,
        octagram_model: discover_octagram_model(root, config.octagram_model_id.as_deref()),
        paging_shortcuts: config.paging_shortcuts.clone(),
    };
    if matches!(
        resources,
        SettingsResources::Dictionaries | SettingsResources::All
    ) {
        settings.dictionaries = Some(discover_dictionaries(root));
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

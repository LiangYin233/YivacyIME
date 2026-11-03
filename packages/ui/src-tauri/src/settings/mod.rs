//! Settings state shared by desktop commands and resource managers.

use crate::error::UiError;
use crate::settings::abbreviations::AbbreviationPreset;
use crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK;
use crate::settings::paging_shortcut::PagingShortcut;
use crate::settings::persistence::SettingsResources;
use crate::ui_preferences;
use crate::ui_preferences::CandidateUiConfig;
use serde::{Deserialize, Serialize};
use yivacy_host::{
    DataRoot, EngineParameters, ExtensionConfig, RuntimeConfig as StoredRuntimeConfig,
};

pub(crate) mod abbreviations;
pub(crate) mod catalog;
pub(crate) mod commands;
pub(crate) mod dictionaries;
pub(crate) mod lifecycle;
pub(crate) mod octagram;
pub(crate) mod paging_shortcut;
pub(crate) mod persistence;
pub(crate) mod recovery;
pub(crate) mod toggle_shortcut;

pub(crate) async fn run_blocking<T: Send + 'static>(
    task_error: &'static str,
    task: impl FnOnce() -> T + Send + 'static,
) -> Result<T, UiError> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|_| UiError::new(task_error))
}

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

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SettingsChange {
    CandidateUi {
        config: CandidateUiConfig,
    },
    Learning {
        enabled: bool,
    },
    Extensions {
        extensions: ExtensionConfig,
    },
    MaxCorrectionEdits {
        max_correction_edits: u8,
    },
    LogLevel {
        level: String,
    },
    ToggleShortcuts {
        keys: Vec<String>,
    },
    PagingShortcut {
        id: PagingShortcut,
        enabled: bool,
    },
    Abbreviation {
        id: AbbreviationPreset,
        enabled: bool,
    },
    ResetKeyMappings,
    ImportDictionary {
        path: String,
    },
    RemoveDictionary {
        id: String,
    },
    DictionaryEnabled {
        id: String,
        enabled: bool,
    },
    ImportOctagramModel {
        path: String,
    },
    RemoveOctagramModel {
        id: String,
    },
    OctagramModelEnabled {
        id: String,
        enabled: bool,
    },
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SettingsState {
    pub(crate) candidate_ui: CandidateUiConfig,
    extensions: ExtensionConfig,
    learning_enabled: bool,
    max_correction_edits: u8,
    first_letter_abbreviation: bool,
    retroflex_abbreviation: bool,
    data_dir: String,
    log_level: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dictionaries: Option<Vec<DictionaryItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    octagram_models: Option<Vec<OctagramModelItem>>,
    /// Effective key mappings parsed from the expert-edited config.json.
    key_mappings: Vec<yivacy_ipc::engine::KeyMapping>,
    /// Enabled input-mode toggle preset key ids from config.json.
    toggle_input_shortcuts: Vec<String>,
    /// Display labels of expert-edited toggle mappings from config.json.
    custom_toggle_keys: Vec<String>,
    paging_shortcuts: Vec<PagingShortcut>,
}

pub(crate) fn validate_runtime_config(config: &StoredRuntimeConfig) -> Result<(), UiError> {
    config
        .validate()
        .map_err(|_| UiError::new("invalid_runtime_config"))
}

#[derive(Clone)]
pub(crate) struct SettingsStateStore {
    root: DataRoot,
    candidate_ui: std::sync::Arc<std::sync::RwLock<CandidateUiConfig>>,
}

impl Default for SettingsStateStore {
    fn default() -> Self {
        Self::for_root(persistence::default_data_root())
    }
}

impl SettingsStateStore {
    pub(crate) fn apply(&self, change: SettingsChange) -> Result<SettingsState, UiError> {
        use SettingsChange::*;
        match change {
            CandidateUi { config } => {
                if !config.is_valid() {
                    return Err(UiError::new("invalid_candidate_ui"));
                }
                self.update_ui_preferences(config)
            }
            Learning { enabled } => self.update_runtime(|_, engine| {
                engine.learning.enabled = enabled;
                Ok(())
            }),
            Extensions { extensions } => self.set_extensions(extensions),
            MaxCorrectionEdits {
                max_correction_edits,
            } => self.update_runtime(|_, engine| {
                if max_correction_edits > 2 {
                    return Err(UiError::new("invalid_max_correction_edits"));
                }
                engine.pinyin.max_correction_edits = max_correction_edits;
                Ok(())
            }),
            LogLevel { level } => self.update_runtime(|config, _| {
                if !matches!(level.as_str(), "error" | "warn" | "info" | "debug") {
                    return Err(UiError::new("invalid_log_level"));
                }
                config.log_level = level;
                Ok(())
            }),
            ToggleShortcuts { keys } => self.set_toggle_shortcuts(keys),
            PagingShortcut { id, enabled } => self.set_paging_shortcut(id, enabled),
            Abbreviation { id, enabled } => self.set_abbreviation(id, enabled),
            ResetKeyMappings => self.reset_key_mappings(),
            ImportDictionary { path } => {
                dictionaries::import_dictionary_from_path(self.root(), std::path::Path::new(&path))
            }
            RemoveDictionary { id } => lifecycle::with_engine_paused(self.root(), |root| {
                dictionaries::remove_dictionary(root, &id)
            }),
            DictionaryEnabled { id, enabled } => {
                dictionaries::set_dictionary_enabled(self, &id, enabled)
            }
            ImportOctagramModel { path } => {
                octagram::import_octagram_model_from_path(self.root(), std::path::Path::new(&path))
            }
            RemoveOctagramModel { id } => octagram::remove_octagram_model(self.root(), &id),
            OctagramModelEnabled { id, enabled } => {
                octagram::set_octagram_model_enabled_at(self, &id, enabled)
            }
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

    pub(crate) fn get(&self) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        if lifecycle::reset_marker(&self.root).exists() {
            return Err(UiError::new("data_reset_incomplete"));
        }
        persistence::settings_for_root(&self.root)
    }

    pub(crate) fn update_runtime(
        &self,
        update: impl FnOnce(&mut StoredRuntimeConfig, &mut EngineParameters) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime_with_resources(SettingsResources::None, update)
    }

    pub(crate) fn set_extensions(
        &self,
        extensions: ExtensionConfig,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime(|config, _| {
            config.extensions = extensions;
            Ok(())
        })
    }

    pub(crate) fn update_runtime_with_resources(
        &self,
        resources: SettingsResources,
        update: impl FnOnce(&mut StoredRuntimeConfig, &mut EngineParameters) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        persistence::update_runtime(&self.root, update, resources)
    }

    pub(crate) fn update_ui_preferences(
        &self,
        candidate_ui: CandidateUiConfig,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let config = self
            .root
            .read_runtime_config()
            .map_err(|_| UiError::new("runtime_config_read_failed"))?
            .unwrap_or_default();
        let (engine, _) = persistence::read_projection_inputs(&self.root)?;
        let next = persistence::settings_from_parts(
            &self.root,
            &config,
            &engine,
            candidate_ui.clone(),
            SettingsResources::None,
        );
        ui_preferences::write(
            &self.root,
            &ui_preferences::UiPreferences {
                candidate_ui: candidate_ui.clone(),
                ..Default::default()
            },
        )
        .map_err(|_| UiError::new("ui_preferences_write_failed"))?;
        self.publish_candidate_ui(candidate_ui);
        Ok(next)
    }

    pub(crate) fn reset_key_mappings(&self) -> Result<SettingsState, UiError> {
        self.update_runtime(|config, _| {
            config.key_mappings = StoredRuntimeConfig::default().key_mappings;
            Ok(())
        })
    }

    pub(crate) fn set_toggle_shortcuts(&self, keys: Vec<String>) -> Result<SettingsState, UiError> {
        let presets = toggle_shortcut::toggle_shortcut_mappings(&keys)
            .ok_or_else(|| UiError::new("invalid_toggle_shortcut"))?;
        self.update_runtime(|config, _| {
            let split = toggle_shortcut::split_toggle_mappings(&config.key_mappings);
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
        self.update_runtime(|config, _| {
            paging_shortcut::apply(&mut config.key_mappings, id, enabled);
            Ok(())
        })
    }

    pub(crate) fn set_abbreviation(
        &self,
        id: AbbreviationPreset,
        enabled: bool,
    ) -> Result<SettingsState, UiError> {
        self.update_runtime(|_, engine| {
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(fixtures);
    yivacy_tests!(blocking_tasks);
    yivacy_tests!(system_settings);
    yivacy_tests!(toggle_shortcut);
    yivacy_tests!(input_preferences);
}

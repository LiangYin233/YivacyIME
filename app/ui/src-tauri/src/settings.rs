//! Settings state shared by desktop commands and resource managers.

use crate::error::UiError;
use crate::settings::abbreviations::AbbreviationPreset;
use crate::ui_preferences::{CandidateTagConfig, CandidateUiConfig, SettingsTheme};
use serde::{Deserialize, Serialize};
use yivacy_host::key_mappings::{PagingShortcut, ToggleModifier};
use yivacy_host::{ExtensionConfig, FuzzyPinyinConfig};

pub(crate) mod abbreviations;
pub(crate) mod commands;
pub(crate) mod dictionaries;
pub(crate) mod lifecycle;
pub(crate) mod octagram;
pub(crate) mod recovery;
pub(crate) mod store;

#[cfg(test)]
mod tests;

pub(crate) use store::{SettingsStateStore, UiPreferencesCache, default_data_root, ensure_layout};

/// Stores a section requested before the settings WebView finishes mounting.
#[derive(Default)]
pub(crate) struct PendingSettingsSection(std::sync::Mutex<Option<&'static str>>);

impl PendingSettingsSection {
    pub(crate) fn set(&self, section: &'static str) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(section);
        }
    }

    pub(crate) fn take(&self) -> Option<&'static str> {
        self.0.lock().ok().and_then(|mut guard| guard.take())
    }
}

pub(crate) async fn run_blocking<T: Send + 'static>(
    task_error: &'static str,
    task: impl FnOnce() -> T + Send + 'static,
) -> Result<T, UiError> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|_| UiError::new(task_error))
}

/// One flat `dictionary/*.dict.yaml` source merged into the shared image.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct DictionaryItem {
    file: String,
    name: String,
    rows: Option<usize>,
    /// The cached image was built from a different source set.
    stale: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct OctagramModelItem {
    id: String,
    name: String,
    bytes: u64,
    enabled: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct PagingShortcutToggle {
    pub(crate) id: PagingShortcut,
    pub(crate) enabled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct AbbreviationToggle {
    pub(crate) id: AbbreviationPreset,
    pub(crate) enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct UiSettingsPatch {
    pub(crate) candidate_ui: Option<Box<CandidateUiConfig>>,
    pub(crate) candidate_tags: Option<CandidateTagConfig>,
    pub(crate) settings_theme: Option<SettingsTheme>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RuntimeSettingsPatch {
    pub(crate) extensions: Option<ExtensionConfig>,
    pub(crate) log_level: Option<String>,
    pub(crate) toggle_shortcuts: Option<Vec<ToggleModifier>>,
    pub(crate) paired_symbols: Option<bool>,
    pub(crate) paging_shortcut: Option<PagingShortcutToggle>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct EngineSettingsPatch {
    pub(crate) learning_enabled: Option<bool>,
    pub(crate) octagram_context_enabled: Option<bool>,
    pub(crate) reranker_enabled: Option<bool>,
    pub(crate) reranker_context_enabled: Option<bool>,
    pub(crate) abbreviation: Option<AbbreviationToggle>,
    pub(crate) fuzzy_pinyin: Option<FuzzyPinyinConfig>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SettingsChange {
    Ui(UiSettingsPatch),
    Runtime(RuntimeSettingsPatch),
    Engine(EngineSettingsPatch),
    ImportDictionary { paths: Vec<String> },
    RemoveDictionary { files: Vec<String> },
    RebuildDictionary,
    ImportOctagramModel { path: String },
    RemoveOctagramModel,
    OctagramModelEnabled { enabled: bool },
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SettingsState {
    pub(crate) candidate_ui: CandidateUiConfig,
    extensions: ExtensionConfig,
    candidate_tags: CandidateTagConfig,
    pub(crate) settings_theme: SettingsTheme,
    learning_enabled: bool,
    octagram_context_enabled: bool,
    reranker_enabled: bool,
    reranker_context_enabled: bool,
    first_letter_abbreviation: bool,
    retroflex_abbreviation: bool,
    fuzzy_pinyin: FuzzyPinyinConfig,
    data_dir: String,
    log_level: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dictionaries: Option<Vec<DictionaryItem>>,
    octagram_model: Option<OctagramModelItem>,
    /// Enabled input-mode toggle preset key ids from config.json.
    toggle_input_shortcuts: Vec<ToggleModifier>,
    paging_shortcuts: Vec<PagingShortcut>,
    paired_symbols: bool,
}

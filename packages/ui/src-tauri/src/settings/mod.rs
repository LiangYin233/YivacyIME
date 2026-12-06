//! Settings state shared by desktop commands and resource managers.

use crate::error::UiError;
use crate::settings::abbreviations::AbbreviationPreset;
use crate::ui_preferences::{CandidateTagConfig, CandidateUiConfig};
use serde::{Deserialize, Serialize};
use yivacy_host::key_mappings::{PagingShortcut, ToggleShortcutKey};
use yivacy_host::{ExtensionConfig, FuzzyPinyinConfig};

pub(crate) mod abbreviations;
pub(crate) mod catalog;
pub(crate) mod commands;
pub(crate) mod dictionaries;
pub(crate) mod lifecycle;
pub(crate) mod octagram;
pub(crate) mod recovery;
pub(crate) mod store;
pub(crate) mod user_dictionary;

#[cfg(test)]
mod tests;

pub(crate) use store::{default_data_root, ensure_layout, SettingsStateStore};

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
    CandidateTags {
        candidate_tags: CandidateTagConfig,
    },
    LogLevel {
        level: String,
    },
    ToggleShortcuts {
        keys: Vec<ToggleShortcutKey>,
    },
    PagingShortcut {
        id: PagingShortcut,
        enabled: bool,
    },
    Abbreviation {
        id: AbbreviationPreset,
        enabled: bool,
    },
    FuzzyPinyin {
        fuzzy_pinyin: FuzzyPinyinConfig,
    },
    ImportDictionary {
        paths: Vec<String>,
    },
    RemoveDictionary {
        file: String,
    },
    RebuildDictionary,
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
    OctagramContext {
        enabled: bool,
    },
    Reranker {
        enabled: bool,
    },
    RerankerContext {
        enabled: bool,
    },
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct SettingsState {
    pub(crate) candidate_ui: CandidateUiConfig,
    extensions: ExtensionConfig,
    candidate_tags: CandidateTagConfig,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    octagram_models: Option<Vec<OctagramModelItem>>,
    /// Enabled input-mode toggle preset key ids from config.json.
    toggle_input_shortcuts: Vec<ToggleShortcutKey>,
    paging_shortcuts: Vec<PagingShortcut>,
}

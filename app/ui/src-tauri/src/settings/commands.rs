//! Desktop settings and user-dictionary commands.

use crate::engine_client::{
    exchange, exchange_ack, optional_engine_result, query_engine_status, DEFAULT_EXCHANGE_TIMEOUT,
    USER_DATA_IMPORT_TIMEOUT,
};
use crate::error::UiError;
use crate::settings::lifecycle::restart_engine;
use crate::settings::{PendingSettingsSection, SettingsChange, SettingsState, SettingsStateStore};
use crate::ui_preferences::{CandidateTagConfig, CandidateUiConfig, UiPreferences};
use serde::Deserialize;
use std::process::Command;
use tauri::{AppHandle, Emitter, State};
use yivacy_ipc::engine::{
    CandidateOverridePageResponse, EngineRequest, EngineResponse, EngineStatus,
    UserContextBigramPageResponse, UserDataMergeReport, UserDictionaryClearScope,
    UserDictionaryDeleteRequest, UserDictionaryLayer, UserDictionaryPageRequest,
    UserDictionaryPageResponse, UserDictionarySort,
};

#[tauri::command]
pub(crate) async fn settings_get_state(
    settings: State<'_, SettingsStateStore>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("settings_state_task_failed", move || settings.get()).await?
}

async fn optional_engine<T: Send + 'static>(
    task_error: &'static str,
    query: impl FnOnce() -> Result<T, UiError> + Send + 'static,
) -> Result<Option<T>, UiError> {
    super::run_blocking(task_error, move || optional_engine_result(query())).await?
}

#[tauri::command]
pub(crate) async fn settings_get_recovery_state(
    settings: State<'_, SettingsStateStore>,
) -> Result<Vec<super::recovery::ConfigIssue>, UiError> {
    let root = settings.root().clone();
    super::run_blocking("config_recovery_state_task_failed", move || {
        super::recovery::issues(&root)
    })
    .await?
}

#[derive(serde::Serialize)]
pub(crate) struct RestoreResult {
    pub backup_path: Option<String>,
    pub engine_applied: bool,
}

#[tauri::command]
pub(crate) async fn settings_restore_config(
    app: AppHandle,
    settings: State<'_, SettingsStateStore>,
    file: super::recovery::ConfigFile,
) -> Result<RestoreResult, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("config_restore_task_failed", move || {
        restore_config_with_actions(
            &settings,
            file,
            |ui_preferences| {
                let _ = app.emit("candidate-ui-changed", &ui_preferences.candidate_ui);
                let _ = app.emit("candidate-tags-changed", &ui_preferences.candidate_tags);
            },
            || restart_engine().is_ok(),
        )
    })
    .await?
}

fn restore_config_with_actions(
    settings: &SettingsStateStore,
    file: super::recovery::ConfigFile,
    notify_ui_preferences: impl FnOnce(UiPreferences),
    restart_engine: impl FnOnce() -> bool,
) -> Result<RestoreResult, UiError> {
    let backup_path = super::recovery::restore(settings, file)?;
    let engine_applied = if matches!(file, super::recovery::ConfigFile::Ui) {
        notify_ui_preferences(settings.ui_preferences());
        false
    } else {
        restart_engine()
    };
    Ok(RestoreResult {
        backup_path,
        engine_applied,
    })
}

#[tauri::command]
pub(crate) async fn settings_get_user_dictionary_page(
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: String,
) -> Result<Option<UserDictionaryPageResponse>, UiError> {
    optional_engine("user_dictionary_page_task_failed", move || {
        exchange(
            &EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                layer,
                offset,
                page_size,
                sort,
                search,
            }),
            DEFAULT_EXCHANGE_TIMEOUT,
            "user_dictionary",
            |response| match response {
                EngineResponse::UserDictionaryPage(page) => Some(page),
                _ => None,
            },
        )
    })
    .await
}

#[tauri::command]
pub(crate) fn settings_open_data_directory(
    settings: State<'_, SettingsStateStore>,
) -> Result<String, UiError> {
    let root = settings.root();
    super::ensure_layout(root)?;

    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(root.path())
            .spawn()
            .map_err(|_| UiError::new("open_data_directory_failed"))?;
        Ok(root.path().to_string_lossy().into_owned())
    }

    #[cfg(not(windows))]
    {
        Err(UiError::new("open_data_directory_unsupported"))
    }
}

#[tauri::command]
pub(crate) fn settings_window_visible(window: tauri::WebviewWindow) -> bool {
    crate::application::settings_window_visible(&window)
}

#[tauri::command]
pub(crate) async fn settings_get_engine_status() -> Result<Option<EngineStatus>, UiError> {
    optional_engine("engine_status_task_failed", query_engine_status).await
}

#[tauri::command]
pub(crate) async fn settings_update(
    app: AppHandle,
    settings: State<'_, SettingsStateStore>,
    change: SettingsChange,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("settings_update_task_failed", move || {
        let appearance_changed = matches!(change, SettingsChange::CandidateUi { .. });
        let tags_changed = matches!(change, SettingsChange::CandidateTags { .. });
        let next = settings.apply(change)?;
        if appearance_changed {
            if let Err(error) = app.emit("candidate-ui-changed", &next.candidate_ui) {
                crate::diagnostics::ui_debug(&format!(
                    "candidate UI preferences saved; event failed: {error}"
                ));
            }
        }
        if tags_changed {
            if let Err(error) = app.emit("candidate-tags-changed", &next.candidate_tags) {
                crate::diagnostics::ui_debug(&format!(
                    "candidate tag preferences saved; event failed: {error}"
                ));
            }
        }
        Ok(next)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_restart_engine() -> Result<EngineStatus, UiError> {
    super::run_blocking("engine_restart_task_failed", restart_engine).await?
}

#[tauri::command]
pub(crate) fn candidate_get_ui_config(
    settings: State<'_, SettingsStateStore>,
) -> CandidateUiConfig {
    settings.candidate_ui()
}

#[tauri::command]
pub(crate) fn candidate_get_tags(settings: State<'_, SettingsStateStore>) -> CandidateTagConfig {
    settings.candidate_tags()
}

async fn send_user_request(
    request: EngineRequest,
    task_error: &'static str,
    prefix: &'static str,
) -> Result<bool, UiError> {
    super::run_blocking(task_error, move || {
        exchange_ack(&request, DEFAULT_EXCHANGE_TIMEOUT, prefix)
    })
    .await??;
    Ok(true)
}

#[tauri::command]
pub(crate) async fn settings_delete_user_entry(
    layer: UserDictionaryLayer,
    code: String,
    text: String,
) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest { layer, code, text }),
        "user_dictionary_delete_task_failed",
        "user_dictionary",
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub(crate) async fn settings_clear_user_dictionary(
    scope: UserDictionaryClearScope,
) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::UserDictionaryClear { scope },
        "user_dictionary_clear_task_failed",
        "user_dictionary",
    )
    .await
}

#[tauri::command]
pub(crate) async fn settings_get_candidate_override_page(
    offset: u64,
    page_size: u8,
) -> Result<Option<CandidateOverridePageResponse>, UiError> {
    optional_engine("candidate_override_page_task_failed", move || {
        exchange(
            &EngineRequest::CandidateOverridePage { offset, page_size },
            DEFAULT_EXCHANGE_TIMEOUT,
            "candidate_override",
            |response| match response {
                EngineResponse::CandidateOverridePage(page) => Some(page),
                _ => None,
            },
        )
    })
    .await
}

#[tauri::command]
pub(crate) async fn settings_clear_candidate_override(
    code: String,
    text: String,
) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::CandidateOverrideClear { code, text },
        "candidate_override_clear_task_failed",
        "candidate_override",
    )
    .await
}

#[tauri::command]
pub(crate) async fn settings_clear_all_candidate_overrides() -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::CandidateOverrideClearAll,
        "candidate_override_clear_all_task_failed",
        "candidate_override",
    )
    .await
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub(crate) enum GuideExternalLink {
    #[serde(rename = "rime_ice")]
    Ice,
    #[serde(rename = "rime_wanxiang")]
    Wanxiang,
    #[serde(rename = "rime_wanxiang_data")]
    WanxiangData,
}

impl GuideExternalLink {
    pub(crate) fn url(self) -> &'static str {
        match self {
            Self::Ice => "https://github.com/iDvel/rime-ice",
            Self::Wanxiang => "https://github.com/amzxyz/rime-wanxiang",
            Self::WanxiangData => "https://github.com/amzxyz/rime-wanxiang-data",
        }
    }
}

#[cfg(windows)]
fn open_external_url(url: &str) -> Result<(), UiError> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `operation` and `target` are NUL-terminated UTF-16 strings referencing static HTTPS URLs.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        return Err(UiError::new("open_guide_link_failed"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_external_url(_url: &str) -> Result<(), UiError> {
    Err(UiError::new("open_guide_link_unsupported"))
}

#[tauri::command]
pub(crate) fn settings_take_pending_section(
    pending: State<'_, PendingSettingsSection>,
) -> Option<&'static str> {
    pending.take()
}

#[tauri::command]
pub(crate) async fn settings_open_guide_link(link: GuideExternalLink) -> Result<(), UiError> {
    let url = link.url();
    super::run_blocking("open_guide_link_task_failed", move || {
        open_external_url(url)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_export_user_data(path: String) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::UserDataExport { path },
        "user_data_export_task_failed",
        "user_dictionary",
    )
    .await
}

#[tauri::command]
pub(crate) async fn settings_import_user_data(
    path: String,
) -> Result<UserDataMergeReport, UiError> {
    super::run_blocking("user_data_import_task_failed", move || {
        exchange(
            &EngineRequest::UserDataImport { path },
            USER_DATA_IMPORT_TIMEOUT,
            "user_data_import",
            |response| match response {
                EngineResponse::UserDataImported(report) => Some(report),
                _ => None,
            },
        )
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_get_user_context_bigram_page(
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: String,
) -> Result<Option<UserContextBigramPageResponse>, UiError> {
    optional_engine("user_context_bigram_page_task_failed", move || {
        exchange(
            &EngineRequest::UserContextBigramPage {
                offset,
                page_size,
                sort,
                search,
            },
            DEFAULT_EXCHANGE_TIMEOUT,
            "user_context_bigram",
            |response| match response {
                EngineResponse::UserContextBigramPage(page) => Some(page),
                _ => None,
            },
        )
    })
    .await
}

#[tauri::command]
pub(crate) async fn settings_delete_user_context_bigram(
    previous_word: String,
    next_word: String,
) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::UserContextBigramDelete {
            previous_word,
            next_word,
        },
        "user_context_bigram_delete_task_failed",
        "user_context_bigram",
    )
    .await
}

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(commands);
}

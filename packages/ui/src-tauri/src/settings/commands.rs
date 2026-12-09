//! Desktop settings and user-dictionary commands.

use crate::engine_client::{
    exchange_candidate_override_page, exchange_user_dictionary_ack, exchange_user_dictionary_page,
    optional_engine_result, query_engine_status, query_user_dictionary_counts,
};
use crate::error::UiError;
use crate::settings::lifecycle::restart_engine;
use crate::settings::{
    PendingSettingsSection, SettingsChange, SettingsState, SettingsStateStore, UserDictionaryCounts,
};
use crate::ui_preferences::{CandidateTagConfig, CandidateUiConfig, UiPreferences};
use serde::Deserialize;
use std::process::Command;
use tauri::{AppHandle, Emitter, State};
use yivacy_ipc::engine::{
    CandidateOverridePageResponse, EngineRequest, EngineStatus, UserDictionaryClearScope,
    UserDictionaryDeleteRequest, UserDictionaryLayer, UserDictionaryPageResponse,
    UserDictionarySort,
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
pub(crate) async fn settings_get_user_dictionary_counts(
) -> Result<Option<UserDictionaryCounts>, UiError> {
    optional_engine(
        "user_dictionary_counts_task_failed",
        query_user_dictionary_counts,
    )
    .await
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
) -> Result<UserDictionaryPageResponse, UiError> {
    super::run_blocking("user_dictionary_page_task_failed", move || {
        exchange_user_dictionary_page(
            "settings-ui-user-dictionary-page",
            layer,
            offset,
            page_size,
            sort,
            &search,
        )
    })
    .await?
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
    client_id: &'static str,
    task_error: &'static str,
) -> Result<bool, UiError> {
    super::run_blocking(task_error, move || {
        exchange_user_dictionary_ack(&request, client_id)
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
        "settings-ui-user-dictionary-delete",
        "user_dictionary_delete_task_failed",
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub(crate) async fn settings_clear_user_dictionary(
    scope: UserDictionaryClearScope,
) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::UserDictionaryClear { scope },
        "settings-ui-user-dictionary-clear",
        "user_dictionary_clear_task_failed",
    )
    .await
}

#[tauri::command]
pub(crate) async fn settings_get_candidate_override_page(
    offset: u64,
    page_size: u8,
) -> Result<CandidateOverridePageResponse, UiError> {
    super::run_blocking("candidate_override_page_task_failed", move || {
        exchange_candidate_override_page("settings-ui-candidate-override-page", offset, page_size)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_clear_candidate_override(
    code: String,
    text: String,
) -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::CandidateOverrideClear { code, text },
        "settings-ui-candidate-override-clear",
        "candidate_override_clear_task_failed",
    )
    .await
}

#[tauri::command]
pub(crate) async fn settings_clear_all_candidate_overrides() -> Result<bool, UiError> {
    send_user_request(
        EngineRequest::CandidateOverrideClearAll,
        "settings-ui-candidate-override-clear-all",
        "candidate_override_clear_all_task_failed",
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
        "settings-ui-user-data-export",
        "user_data_export_task_failed",
    )
    .await
}

#[tauri::command]
pub(crate) async fn settings_import_user_dictionary(
    path: String,
) -> Result<yivacy_ipc::engine::UserDictionaryImportReport, UiError> {
    super::run_blocking("user_dictionary_import_task_failed", move || {
        super::user_dictionary::import_dictionary(
            &super::default_data_root(),
            std::path::Path::new(&path),
        )
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_export_user_dictionary(path: String) -> Result<u64, UiError> {
    super::run_blocking("user_dictionary_export_task_failed", move || {
        super::user_dictionary::export_dictionary(
            &super::default_data_root(),
            std::path::Path::new(&path),
        )
    })
    .await?
}

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(commands);
}

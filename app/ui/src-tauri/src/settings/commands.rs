//! Desktop settings and user-dictionary commands.

use crate::engine_client::{
    DEFAULT_EXCHANGE_TIMEOUT, USER_DATA_IMPORT_TIMEOUT, exchange, optional_engine_result,
    query_engine_status,
};
use crate::error::UiError;
use crate::settings::lifecycle::restart_engine;
use crate::settings::{PendingSettingsSection, SettingsChange, SettingsState, SettingsStateStore};
use serde::Deserialize;
use std::process::Command;
use tauri::{AppHandle, Manager, State};
use yivacy_ipc::engine::{
    EngineRequest, EngineResponse, EngineStatus, UserDataRequest, UserDataResponse,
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
    let result = super::run_blocking("config_restore_task_failed", move || {
        restore_config_with_actions(
            &settings,
            file,
            crate::application::notify_preferences_changed,
            || restart_engine().is_ok(),
        )
    })
    .await??;
    if matches!(file, super::recovery::ConfigFile::Ui)
        && let Some(window) = app.get_webview_window("settings")
    {
        crate::application::apply_settings_window_theme(
            &window,
            crate::ui_preferences::SettingsTheme::default(),
        );
    }
    Ok(result)
}

fn restore_config_with_actions(
    settings: &SettingsStateStore,
    file: super::recovery::ConfigFile,
    notify_ui_preferences: impl FnOnce(),
    restart_engine: impl FnOnce() -> bool,
) -> Result<RestoreResult, UiError> {
    let backup_path = super::recovery::restore(settings.root(), file)?;
    let engine_applied = if matches!(file, super::recovery::ConfigFile::Ui) {
        notify_ui_preferences();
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
pub(crate) async fn settings_user_data(
    request: UserDataRequest,
) -> Result<Option<UserDataResponse>, UiError> {
    let is_query = matches!(
        request,
        UserDataRequest::ListEntries { .. }
            | UserDataRequest::ListBigrams { .. }
            | UserDataRequest::ListOverrides { .. }
    );
    let timeout = if matches!(request, UserDataRequest::ImportData { .. }) {
        USER_DATA_IMPORT_TIMEOUT
    } else {
        DEFAULT_EXCHANGE_TIMEOUT
    };
    let (task_error, prefix) = match &request {
        UserDataRequest::ListEntries { .. } => {
            ("user_dictionary_page_task_failed", "user_dictionary")
        }
        UserDataRequest::DeleteEntry { .. } => {
            ("user_dictionary_delete_task_failed", "user_dictionary")
        }
        UserDataRequest::Clear { .. } => ("user_dictionary_clear_task_failed", "user_dictionary"),
        UserDataRequest::ListBigrams { .. } => (
            "user_context_bigram_page_task_failed",
            "user_context_bigram",
        ),
        UserDataRequest::DeleteBigram { .. } => (
            "user_context_bigram_delete_task_failed",
            "user_context_bigram",
        ),
        UserDataRequest::ListOverrides { .. } => {
            ("candidate_override_page_task_failed", "candidate_override")
        }
        UserDataRequest::ClearOverride { .. } => {
            ("candidate_override_clear_task_failed", "candidate_override")
        }
        UserDataRequest::ClearOverrides => (
            "candidate_override_clear_all_task_failed",
            "candidate_override",
        ),
        UserDataRequest::ExportData { .. } => ("user_data_export_task_failed", "user_dictionary"),
        UserDataRequest::ImportData { .. } => ("user_data_import_task_failed", "user_data_import"),
    };
    let send = move || {
        exchange(
            &EngineRequest::UserData(request),
            timeout,
            prefix,
            |response| match response {
                EngineResponse::UserData(payload) => Some(payload),
                _ => None,
            },
        )
    };
    if is_query {
        optional_engine(task_error, send).await
    } else {
        super::run_blocking(task_error, send).await?.map(Some)
    }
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
    let theme_changed = matches!(
        &change,
        SettingsChange::Ui(patch) if patch.settings_theme.is_some()
    );
    let candidate_preferences_changed = matches!(
        &change,
        SettingsChange::Ui(patch) if patch.candidate_ui.is_some() || patch.candidate_tags.is_some()
    );
    let next = super::run_blocking("settings_update_task_failed", move || {
        let next = settings.apply(change)?;
        if candidate_preferences_changed {
            crate::application::notify_preferences_changed();
        }
        Ok::<_, UiError>(next)
    })
    .await??;
    if theme_changed && let Some(window) = app.get_webview_window("settings") {
        crate::application::apply_settings_window_theme(&window, next.settings_theme);
    }
    Ok(next)
}

#[tauri::command]
pub(crate) async fn settings_restart_engine() -> Result<EngineStatus, UiError> {
    super::run_blocking("engine_restart_task_failed", restart_engine).await?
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
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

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

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(commands);
}

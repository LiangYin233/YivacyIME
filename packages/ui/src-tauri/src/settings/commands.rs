//! Desktop settings and user-dictionary commands.

use crate::engine_client::{
    connect_engine, exchange_user_dictionary_page, exchange_user_dictionary_request,
    optional_engine_result, query_engine_status, query_user_dictionary_counts,
};
use crate::error::UiError;
use crate::settings::lifecycle::restart_engine;
use crate::settings::{SettingsChange, SettingsState, SettingsStateStore, UserDictionaryCounts};
use crate::ui_preferences::CandidateUiConfig;
use std::process::Command;
use tauri::{AppHandle, Emitter, State};
use yivacy_ipc::engine::{
    EngineRequest, EngineStatus, UserDataExportRequest, UserDictionaryClearRequest,
    UserDictionaryClearScope, UserDictionaryDeleteRequest, UserDictionaryLayer,
    UserDictionaryPageResponse,
};

#[tauri::command]
pub(crate) async fn settings_get_state(
    settings: State<'_, SettingsStateStore>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("settings_state_task_failed", move || settings.get()).await?
}

#[tauri::command]
pub(crate) async fn settings_get_user_dictionary_counts(
) -> Result<Option<UserDictionaryCounts>, UiError> {
    super::run_blocking("user_dictionary_counts_task_failed", || {
        optional_engine_result(query_user_dictionary_counts())
    })
    .await?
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

#[tauri::command]
pub(crate) async fn settings_restore_config(
    app: AppHandle,
    settings: State<'_, SettingsStateStore>,
    file: super::recovery::ConfigFile,
) -> Result<super::recovery::RestoreResult, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("config_restore_task_failed", move || {
        restore_config_with_actions(
            &settings,
            file,
            |candidate_ui| {
                let _ = app.emit("candidate-ui-changed", candidate_ui);
            },
            || restart_engine().is_ok(),
        )
    })
    .await?
}

fn restore_config_with_actions(
    settings: &SettingsStateStore,
    file: super::recovery::ConfigFile,
    notify_candidate_ui: impl FnOnce(CandidateUiConfig),
    restart_engine: impl FnOnce() -> bool,
) -> Result<super::recovery::RestoreResult, UiError> {
    let mut result = super::recovery::restore(settings, file)?;
    if matches!(file, super::recovery::ConfigFile::Ui) {
        notify_candidate_ui(settings.candidate_ui());
    } else {
        result.engine_applied = restart_engine();
    }
    Ok(result)
}

#[tauri::command]
pub(crate) async fn settings_get_user_dictionary_page(
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPageResponse, UiError> {
    super::run_blocking("user_dictionary_page_task_failed", move || {
        let mut stream = connect_engine("settings-ui-user-dictionary-page")?;
        exchange_user_dictionary_page(&mut stream, layer, offset, page_size)
    })
    .await?
}

#[tauri::command]
pub(crate) fn settings_open_data_directory(
    settings: State<'_, SettingsStateStore>,
) -> Result<String, UiError> {
    let root = settings.root();
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;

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
    super::run_blocking("engine_status_task_failed", || {
        optional_engine_result(query_engine_status())
    })
    .await?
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
        let next = settings.apply(change)?;
        if appearance_changed {
            if let Err(error) = app.emit("candidate-ui-changed", &next.candidate_ui) {
                crate::diagnostics::ui_debug(&format!(
                    "candidate UI preferences saved; event failed: {error}"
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
pub(crate) async fn settings_delete_user_entry(
    layer: UserDictionaryLayer,
    code: String,
    text: String,
) -> Result<bool, UiError> {
    super::run_blocking("user_dictionary_delete_task_failed", move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest { layer, code, text }),
            "settings-ui-user-dictionary-delete",
        )
    })
    .await??;
    Ok(true)
}

#[tauri::command(rename_all = "snake_case")]
pub(crate) async fn settings_clear_user_dictionary(
    scope: UserDictionaryClearScope,
) -> Result<bool, UiError> {
    super::run_blocking("user_dictionary_clear_task_failed", move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDictionaryClear(UserDictionaryClearRequest { scope }),
            "settings-ui-user-dictionary-clear",
        )
    })
    .await??;
    Ok(true)
}

#[tauri::command]
pub(crate) async fn settings_export_user_data(path: String) -> Result<bool, UiError> {
    super::run_blocking("user_data_export_task_failed", move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDataExport(UserDataExportRequest { path }),
            "settings-ui-user-data-export",
        )
    })
    .await??;
    Ok(true)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(recovery_command);
}

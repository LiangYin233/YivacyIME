//! Desktop settings and user-dictionary commands.

use crate::engine_client::{
    connect_engine, exchange_user_dictionary_page, exchange_user_dictionary_request,
    optional_engine_result, query_engine_status, query_user_dictionary_counts,
};
use crate::error::UiError;
use crate::settings::abbreviations::AbbreviationPreset;
use crate::settings::dictionaries::set_dictionary_enabled;
use crate::settings::lifecycle::{reset_application_data, restart_engine};
use crate::settings::paging_shortcut::PagingShortcut;
use crate::settings::{SettingsState, SettingsStateStore, UserDictionaryCounts};
use crate::ui_preferences::CandidateUiConfig;
use std::process::Command;
use tauri::{AppHandle, Emitter, State};
use yivacy_host::ExtensionConfig;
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
pub(crate) fn settings_get_recovery_state(
    settings: State<'_, SettingsStateStore>,
) -> Vec<super::recovery::ConfigIssue> {
    super::recovery::issues(settings.root())
}

#[tauri::command]
pub(crate) async fn settings_restore_config(
    app: AppHandle,
    settings: State<'_, SettingsStateStore>,
    file: super::recovery::ConfigFile,
) -> Result<super::recovery::RestoreResult, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("config_restore_task_failed", move || {
        let mut result = super::recovery::restore(&settings, file)?;
        if matches!(file, super::recovery::ConfigFile::Ui) {
            let _ = app.emit("candidate-ui-changed", settings.candidate_ui());
        } else if super::recovery::issues(settings.root()).is_empty() {
            result.engine_applied = restart_engine().is_ok();
        }
        Ok(result)
    })
    .await?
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
pub(crate) async fn settings_reset_key_mappings(
    settings: State<'_, SettingsStateStore>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("runtime_config_reset_task_failed", move || {
        settings.reset_key_mappings()
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_set_toggle_shortcuts(
    settings: State<'_, SettingsStateStore>,
    keys: Vec<String>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("toggle_shortcut_set_task_failed", move || {
        settings.set_toggle_shortcuts(keys)
    })
    .await?
}

#[tauri::command]
pub(crate) async fn settings_set_paging_shortcut(
    settings: State<'_, SettingsStateStore>,
    id: PagingShortcut,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("paging_shortcut_set_task_failed", move || {
        settings.set_paging_shortcut(id, enabled)
    })
    .await?
}

#[tauri::command]
pub(crate) fn settings_set_abbreviation(
    settings: State<'_, SettingsStateStore>,
    id: AbbreviationPreset,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.set_abbreviation(id, enabled)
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
pub(crate) fn settings_set_candidate_ui(
    app: AppHandle,
    settings: State<'_, SettingsStateStore>,
    config: CandidateUiConfig,
) -> Result<SettingsState, UiError> {
    if !config.is_valid() {
        return Err(UiError::new("invalid_candidate_ui"));
    }
    let next = settings.update_ui_preferences(config)?;
    if let Err(error) = app.emit("candidate-ui-changed", &next.candidate_ui) {
        crate::diagnostics::ui_debug(&format!(
            "candidate UI preferences saved; event failed: {error}"
        ));
    }
    Ok(next)
}

#[tauri::command]
pub(crate) fn settings_set_learning(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(|_, engine| {
        engine.learning.enabled = enabled;
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_extensions(
    settings: State<'_, SettingsStateStore>,
    extensions: ExtensionConfig,
) -> Result<SettingsState, UiError> {
    settings.set_extensions(extensions)
}

#[tauri::command]
pub(crate) fn settings_set_max_correction_edits(
    settings: State<'_, SettingsStateStore>,
    max_correction_edits: u8,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(|_, engine| {
        if max_correction_edits > 2 {
            return Err(UiError::new("invalid_max_correction_edits"));
        }
        engine.pinyin.max_correction_edits = max_correction_edits;
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_log_level(
    settings: State<'_, SettingsStateStore>,
    level: String,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(|config, _| {
        if !matches!(level.as_str(), "error" | "warn" | "info" | "debug") {
            return Err(UiError::new("invalid_log_level"));
        }
        config.log_level = level;
        Ok(())
    })
}

#[tauri::command]
pub(crate) async fn settings_set_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    id: String,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    super::run_blocking("dictionary_enable_task_failed", move || {
        set_dictionary_enabled(&settings, &id, enabled)
    })
    .await?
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
pub(crate) async fn settings_reset_application_data(app: AppHandle) -> Result<bool, UiError> {
    super::run_blocking("application_data_reset_task_failed", move || {
        reset_application_data(&app)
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

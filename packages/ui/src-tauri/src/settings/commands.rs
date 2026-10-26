//! Desktop settings and user-dictionary commands.

use crate::engine_client::{
    connect_engine, engine_status_result, exchange_user_dictionary_page,
    exchange_user_dictionary_request, query_engine_status, query_user_dictionary_counts,
};
use crate::error::UiError;
use crate::settings::abbreviations::AbbreviationPreset;
use crate::settings::lifecycle::{reset_application_data, restart_engine};
use crate::settings::paging_shortcut::PagingShortcut;
use crate::settings::persistence::default_data_root;
use crate::settings::{SettingsState, SettingsStateStore};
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
    tauri::async_runtime::spawn_blocking(move || {
        let user_dictionary_counts = query_user_dictionary_counts().ok();
        let mut state = settings.get()?;
        state.user_dictionary_counts = user_dictionary_counts;
        Ok(state)
    })
    .await
    .map_err(|_| UiError::new("settings_state_task_failed"))?
}

#[tauri::command]
pub(crate) async fn settings_get_user_dictionary_page(
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPageResponse, UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut stream = connect_engine("settings-ui-user-dictionary-page")?;
        exchange_user_dictionary_page(&mut stream, layer, offset, page_size)
    })
    .await
    .map_err(|_| UiError::new("user_dictionary_page_task_failed"))?
}

#[tauri::command]
pub(crate) fn settings_open_data_directory() -> Result<String, UiError> {
    let root = default_data_root();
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
    tauri::async_runtime::spawn_blocking(|| engine_status_result(query_engine_status()))
        .await
        .map_err(|_| UiError::new("engine_status_task_failed"))?
}

#[tauri::command]
pub(crate) async fn settings_reset_key_mappings(
    settings: State<'_, SettingsStateStore>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || settings.reset_key_mappings(&root))
        .await
        .map_err(|_| UiError::new("runtime_config_reset_task_failed"))?
}

#[tauri::command]
pub(crate) async fn settings_set_toggle_shortcuts(
    settings: State<'_, SettingsStateStore>,
    keys: Vec<String>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || settings.set_toggle_shortcuts(&root, keys))
        .await
        .map_err(|_| UiError::new("toggle_shortcut_set_task_failed"))?
}

#[tauri::command]
pub(crate) async fn settings_set_paging_shortcut(
    settings: State<'_, SettingsStateStore>,
    id: PagingShortcut,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || settings.set_paging_shortcut(&root, id, enabled))
        .await
        .map_err(|_| UiError::new("paging_shortcut_set_task_failed"))?
}

#[tauri::command]
pub(crate) fn settings_set_abbreviation(
    settings: State<'_, SettingsStateStore>,
    id: AbbreviationPreset,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.set_abbreviation(&default_data_root(), id, enabled)
}

#[tauri::command]
pub(crate) async fn settings_restart_engine() -> Result<EngineStatus, UiError> {
    tauri::async_runtime::spawn_blocking(restart_engine)
        .await
        .map_err(|_| UiError::new("engine_restart_task_failed"))?
}

#[tauri::command]
pub(crate) fn candidate_get_ui_config() -> Result<CandidateUiConfig, UiError> {
    Ok(crate::ui_preferences::load(&default_data_root()).candidate_ui)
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
    let next = settings.update_ui_preferences(&default_data_root(), config)?;
    app.emit("candidate-ui-changed", &next.candidate_ui)
        .map_err(|_| UiError::new("candidate_ui_notify_failed"))?;
    Ok(next)
}

#[tauri::command]
pub(crate) fn settings_set_learning(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |_, engine| {
        engine.learning.enabled = enabled;
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_max_correction_edits(
    settings: State<'_, SettingsStateStore>,
    max_correction_edits: u8,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |_, engine| {
        if max_correction_edits > 2 {
            return Err(UiError::new("invalid_max_correction_edits"));
        }
        engine.pinyin.max_correction_edits = max_correction_edits;
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_decode_preferences(
    settings: State<'_, SettingsStateStore>,
    user_context_weight_percent: u8,
    boundary_penalty_units: u8,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |_, engine| {
        if user_context_weight_percent > 50 || boundary_penalty_units > 64 {
            return Err(UiError::new("invalid_decode_preferences"));
        }
        engine.ranking.user_context_weight_percent = user_context_weight_percent;
        engine.ranking.boundary_penalty_units = boundary_penalty_units;
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_log_level(
    settings: State<'_, SettingsStateStore>,
    level: String,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |config, _| {
        if !matches!(level.as_str(), "error" | "warn" | "info" | "debug") {
            return Err(UiError::new("invalid_log_level"));
        }
        config.log_level = level;
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    id: String,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |config, _| {
        if !default_data_root()
            .dictionary_pack(&id)
            .map_err(|_| UiError::new("invalid_dictionary_id"))?
            .is_file()
        {
            return Err(UiError::new("dictionary_not_found"));
        }
        config.dictionary_ids.retain(|current| current != &id);
        if enabled {
            config.dictionary_ids.push(id);
        }
        Ok(())
    })
}

#[tauri::command]
pub(crate) fn settings_set_default_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |config, _| {
        config.default_dictionary_enabled = enabled;
        Ok(())
    })
}

#[tauri::command]
pub(crate) async fn settings_delete_user_entry(
    layer: UserDictionaryLayer,
    code: String,
    text: String,
) -> Result<bool, UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest { layer, code, text }),
            "settings-ui-user-dictionary-delete",
        )
    })
    .await
    .map_err(|_| UiError::new("user_dictionary_delete_task_failed"))??;
    Ok(true)
}

#[tauri::command(rename_all = "snake_case")]
pub(crate) async fn settings_clear_user_dictionary(
    scope: UserDictionaryClearScope,
) -> Result<bool, UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDictionaryClear(UserDictionaryClearRequest { scope }),
            "settings-ui-user-dictionary-clear",
        )
    })
    .await
    .map_err(|_| UiError::new("user_dictionary_clear_task_failed"))??;
    Ok(true)
}

#[tauri::command]
pub(crate) async fn settings_reset_application_data(app: AppHandle) -> Result<bool, UiError> {
    tauri::async_runtime::spawn_blocking(move || reset_application_data(&app))
        .await
        .map_err(|_| UiError::new("application_data_reset_task_failed"))??;
    Ok(true)
}

#[tauri::command]
pub(crate) async fn settings_export_user_data(path: String) -> Result<bool, UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDataExport(UserDataExportRequest { path }),
            "settings-ui-user-data-export",
        )
    })
    .await
    .map_err(|_| UiError::new("user_data_export_task_failed"))??;
    Ok(true)
}

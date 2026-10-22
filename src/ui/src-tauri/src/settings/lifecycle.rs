//! Engine process startup, restart, pause, and application-data reset.

use crate::diagnostics::ui_debug;
use crate::engine_client::{is_engine_offline, query_engine_status, request_engine_shutdown};
use crate::error::UiError;
use crate::settings::catalog::{discover_imported_dictionaries, validate_octagram_file};
use crate::settings::persistence::{
    default_data_root, settings_for_root, settings_from_runtime_config,
};
use crate::settings::{SettingsRuntimeRequest, SettingsStateStore};
use crate::ui_preferences;
use crate::ui_preferences::{CandidateUiConfig, UiPreferences};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use yivacy_host::{
    default_runtime_config, DataRoot, RuntimeConfig as StoredRuntimeConfig, RUNTIME_CONFIG_VERSION,
};
use yivacy_ipc::engine::EngineStatus;

pub(crate) fn engine_server_path() -> Result<std::path::PathBuf, UiError> {
    let current =
        std::env::current_exe().map_err(|_| UiError::new("engine_restart_path_unavailable"))?;
    let sibling = current
        .parent()
        .map(|directory| directory.join("yivacy-server.exe"));
    let development =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../artifacts/yivacy-server.exe");
    sibling
        .filter(|path| path.is_file())
        .or_else(|| development.is_file().then_some(development))
        .ok_or_else(|| UiError::new("engine_server_missing"))
}

fn spawn_engine_server(server_path: &Path, root: &DataRoot) -> Result<Child, UiError> {
    let log_path = root.logs_dir().join("server.log");
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|_| UiError::new("engine_log_unavailable"))?;
    let stderr = stdout
        .try_clone()
        .map_err(|_| UiError::new("engine_log_unavailable"))?;
    let mut command = Command::new(server_path);
    command
        .arg("--log")
        .arg(log_path)
        .arg("--data-dir")
        .arg(root.path())
        .current_dir(server_path.parent().unwrap_or_else(|| Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
        .spawn()
        .map_err(|_| UiError::new("engine_start_failed"))
}

fn wait_for_engine_stop(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match query_engine_status() {
            Ok(_) => std::thread::sleep(Duration::from_millis(80)),
            Err(error) if is_engine_offline(&error) => {
                std::thread::sleep(Duration::from_millis(150));
                return true;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(80)),
        }
    }
    false
}

fn stop_engine_for_lifecycle() -> Result<(), UiError> {
    match request_engine_shutdown() {
        Ok(()) => {}
        Err(error) if error.code == "engine_unavailable" => {}
        Err(error) => return Err(error),
    }
    if !wait_for_engine_stop(Duration::from_secs(10)) {
        return Err(UiError::new("engine_shutdown_timeout"));
    }
    Ok(())
}

fn start_engine_for_lifecycle(
    server_path: &Path,
    root: &DataRoot,
) -> Result<EngineStatus, UiError> {
    let mut child = spawn_engine_server(server_path, root)?;
    wait_for_engine_start(&mut child, Duration::from_secs(60))
}

fn wait_for_engine_start(child: &mut Child, timeout: Duration) -> Result<EngineStatus, UiError> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(status) = query_engine_status() {
            return Ok(status);
        }
        if let Some(exit) = child
            .try_wait()
            .map_err(|_| UiError::new("engine_start_failed"))?
        {
            return Err(UiError::new(format!(
                "engine_start_failed_{}",
                exit.code().unwrap_or_default()
            )));
        }
        if Instant::now() >= deadline {
            return Err(UiError::new("engine_start_timeout"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn restart_engine(
    settings: &SettingsStateStore,
    request: SettingsRuntimeRequest,
) -> Result<EngineStatus, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    request
        .validate()
        .map_err(|_| UiError::new("invalid_runtime_config"))?;
    let server_path = engine_server_path()?;
    let root = default_data_root();
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let available_dictionaries = discover_imported_dictionaries(&root, &[]);
    if request.dictionary_ids.iter().any(|id| {
        !available_dictionaries
            .iter()
            .any(|dictionary| dictionary.id == id.as_str())
    }) {
        return Err(UiError::new("runtime_dictionary_unavailable"));
    }
    if let Some(id) = request.octagram_model_id.as_deref() {
        let model = root
            .octagram_model(id)
            .map_err(|_| UiError::new("runtime_octagram_unavailable"))?;
        validate_octagram_file(&model).map_err(|_| UiError::new("runtime_octagram_unavailable"))?;
    }
    let engine_status = match query_engine_status() {
        Ok(status) => Some(status),
        Err(error) if error.code == "engine_unavailable" => None,
        Err(error) => return Err(error),
    };
    let existing = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    let generation = engine_status
        .as_ref()
        .map(|status| status.config_generation)
        .unwrap_or(existing.generation)
        .max(existing.generation)
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    let stored = StoredRuntimeConfig {
        protocol_version: RUNTIME_CONFIG_VERSION,
        generation,
        dictionary_ids: request.dictionary_ids.clone(),
        default_dictionary_enabled: request.default_dictionary_enabled,
        octagram_model_id: request.octagram_model_id.clone(),
        learning_enabled: request.learning_enabled,
        max_correction_edits: request.max_correction_edits,
        user_context_weight_percent: request.user_context_weight_percent,
        boundary_penalty_units: request.boundary_penalty_units,
        log_level: request.log_level.clone(),
        key_mappings: existing.key_mappings.clone(),
    };
    root.write_runtime_config(&stored)
        .map_err(|_| UiError::new("runtime_config_write_failed"))?;
    settings.update(|state| {
        state.learning_enabled = request.learning_enabled;
        state.default_dictionary_enabled = request.default_dictionary_enabled;
        state.max_correction_edits = request.max_correction_edits;
        state.user_context_weight_percent = request.user_context_weight_percent;
        state.boundary_penalty_units = request.boundary_penalty_units;
        state.log_level = request.log_level;
        state.key_mapping_json = serde_json::to_string_pretty(&existing.key_mappings)
            .unwrap_or_else(|_| "[]".to_owned());
        for model in &mut state.octagram_models {
            model.enabled = request.octagram_model_id.as_deref() == Some(model.id.as_str());
        }
        for dictionary in &mut state.dictionaries {
            dictionary.enabled = request.dictionary_ids.iter().any(|id| id == &dictionary.id);
        }
    })?;

    if engine_status.is_some() {
        stop_engine_for_lifecycle()?;
    }

    start_engine_for_lifecycle(&server_path, &root)
}

pub(crate) static ENGINE_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn reset_application_data_root(
    root: &DataRoot,
    settings: &SettingsStateStore,
) -> Result<CandidateUiConfig, UiError> {
    if root.clear_contents().is_err() {
        let _ = settings.replace(settings_for_root(root));
        return Err(UiError::new("data_reset_clear_failed"));
    }

    let defaults =
        default_runtime_config().map_err(|_| UiError::new("runtime_config_reset_failed"))?;
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    root.write_runtime_config(&defaults)
        .map_err(|_| UiError::new("runtime_config_reset_failed"))?;
    let preferences = UiPreferences::default();
    ui_preferences::write(root, &preferences)
        .map_err(|_| UiError::new("ui_preferences_reset_failed"))?;

    let fresh = settings_from_runtime_config(root, &defaults);
    settings.replace(fresh)?;
    Ok(preferences.candidate_ui)
}

pub(crate) fn reset_application_data(
    app: &AppHandle,
    settings: &SettingsStateStore,
) -> Result<(), UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let server_path = engine_server_path()?;
    stop_engine_for_lifecycle()?;

    let root = default_data_root();
    let candidate_ui = match reset_application_data_root(&root, settings) {
        Ok(candidate_ui) => candidate_ui,
        Err(error) => {
            let _ = settings.replace(settings_for_root(&root));
            return Err(error);
        }
    };
    if let Err(error) = app.emit("candidate-ui-changed", &candidate_ui) {
        ui_debug(&format!("candidate UI reset event failed: {error}"));
    }
    start_engine_for_lifecycle(&server_path, &root)?;
    Ok(())
}

pub(crate) fn with_engine_paused<T>(
    root: &DataRoot,
    operation: impl FnOnce(&DataRoot) -> Result<T, UiError>,
) -> Result<T, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let was_running = match query_engine_status() {
        Ok(_) => true,
        Err(error) if is_engine_offline(&error) => false,
        Err(error) => return Err(error),
    };
    if was_running {
        stop_engine_for_lifecycle()?;
    }

    let result = operation(root);
    let restart_result = if was_running {
        let server_path = engine_server_path()?;
        start_engine_for_lifecycle(&server_path, root).map(|_| ())
    } else {
        Ok(())
    };
    restart_result?;
    result
}

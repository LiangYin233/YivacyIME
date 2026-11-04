//! Engine process startup, restart, pause, and application-data reset.

use crate::diagnostics::ui_debug;
use crate::engine_client::{is_engine_offline, query_engine_status, request_engine_shutdown};
use crate::error::UiError;
use crate::settings::catalog::{imported_dictionary_is_valid, validate_octagram_file};
use crate::settings::persistence::default_data_root;
use crate::settings::validate_runtime_config;
use crate::ui_preferences;
use crate::ui_preferences::{CandidateUiConfig, UiPreferences};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use yivacy_host::DataRoot;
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
    yivacy_host::process::logged_command(
        server_path,
        server_path.parent().unwrap_or_else(|| Path::new(".")),
        &log_path,
        &[
            OsStr::new("--log"),
            log_path.as_os_str(),
            OsStr::new("--data-dir"),
            root.path().as_os_str(),
        ],
    )
    .map_err(|_| UiError::new("engine_log_unavailable"))?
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

pub(crate) fn restart_engine() -> Result<EngineStatus, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let server_path = engine_server_path()?;
    let root = default_data_root();
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    validate_runtime_config(&config)?;
    root.read_or_create_engine_parameters()
        .map_err(UiError::new)?;
    if config
        .dictionary_ids
        .iter()
        .any(|id| !imported_dictionary_is_valid(&root, id))
    {
        return Err(UiError::new("runtime_dictionary_unavailable"));
    }

    if let Some(id) = config.octagram_model_id.as_deref() {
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
    if engine_status.is_some() {
        stop_engine_for_lifecycle()?;
    }

    start_engine_for_lifecycle(&server_path, &root)
}

pub(crate) static ENGINE_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn reset_marker(root: &DataRoot) -> std::path::PathBuf {
    let mut name = root.path().file_name().unwrap_or_default().to_owned();
    name.push(".reset-pending");
    root.path().with_file_name(name)
}

pub(super) fn validate_reset_root(
    root: &DataRoot,
    local_data_dir: &Path,
    program_files: &[&Path],
) -> Result<DataRoot, UiError> {
    let unsafe_root = || {
        UiError::new(format!(
            "只能重置 Windows 默认应用数据目录。当前目录为 {}",
            root.path().display()
        ))
    };
    let allowed =
        resolve_reset_directory(&local_data_dir.join("YivacyIME")).map_err(|_| unsafe_root())?;
    if resolve_reset_directory(root.path()).ok().as_ref() != Some(&allowed) {
        return Err(unsafe_root());
    }
    for program in program_files {
        let program = program
            .canonicalize()
            .map_err(|_| UiError::new("data_reset_program_path_unavailable"))?;
        if program.starts_with(&allowed) {
            return Err(UiError::new(format!(
                "数据目录包含程序文件，无法重置。程序路径为 {}",
                program.display()
            )));
        }
    }
    DataRoot::from_path(allowed).map_err(|_| unsafe_root())
}

fn resolve_reset_directory(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            path.canonicalize()
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            Ok(parent.canonicalize()?.join(name))
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn reset_application_data_root(
    root: &DataRoot,
    resources: &yivacy_host::InstalledResources,
) -> Result<CandidateUiConfig, UiError> {
    let _owner = yivacy_host::DatabaseOwner::acquire(&root.user_db())
        .map_err(|_| UiError::new("data_reset_lock_failed"))?
        .ok_or_else(|| UiError::new("data_reset_database_busy"))?;
    yivacy_host::files::write_atomic(&reset_marker(root), b"rebuilding")
        .map_err(|_| UiError::new("data_reset_marker_failed"))?;
    if root.clear_contents().is_err() {
        return Err(UiError::new("data_reset_clear_failed"));
    }

    resources
        .install(root)
        .map_err(|_| UiError::new("data_reset_resources_failed"))?;
    root.write_engine_parameters(&yivacy_host::EngineParameters::default())
        .map_err(UiError::new)?;
    let preferences = UiPreferences::default();
    ui_preferences::write(root, &preferences)
        .map_err(|_| UiError::new("ui_preferences_reset_failed"))?;

    Ok(preferences.candidate_ui)
}

pub(crate) fn reset_application_data(app: &AppHandle) -> Result<(), UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let settings = app.state::<super::SettingsStateStore>();
    let local_data_dir = app
        .path()
        .local_data_dir()
        .map_err(|_| UiError::new("data_reset_local_directory_unavailable"))?;
    let server_path = engine_server_path()?;
    let ui_path =
        std::env::current_exe().map_err(|_| UiError::new("data_reset_program_path_unavailable"))?;
    let root = validate_reset_root(settings.root(), &local_data_dir, &[&ui_path, &server_path])?;
    let resources = yivacy_host::InstalledResources::prepare(
        server_path
            .parent()
            .ok_or_else(|| UiError::new("engine_restart_path_unavailable"))?,
    )
    .map_err(|_| UiError::new("data_reset_preflight_failed"))?;
    let expected = yivacy_dict::pack::validate(resources.dictionary_bytes())
        .map_err(|_| UiError::new("data_reset_preflight_failed"))?;
    stop_engine_for_lifecycle()?;

    let candidate_ui = reset_application_data_root(&root, &resources)?;
    settings.publish_candidate_ui(candidate_ui.clone());
    if let Err(error) = app.emit("candidate-ui-changed", &candidate_ui) {
        ui_debug(&format!("candidate UI reset event failed: {error}"));
    }
    let status = start_engine_for_lifecycle(&server_path, &root)?;
    if status.dictionary_size != expected
        || status.pack_id.as_deref() != Some(yivacy_host::PRESET_DICTIONARY_ID)
    {
        return Err(UiError::new("data_reset_dictionary_verification_failed"));
    }
    std::fs::remove_file(reset_marker(&root))
        .map_err(|_| UiError::new("data_reset_finish_failed"))?;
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

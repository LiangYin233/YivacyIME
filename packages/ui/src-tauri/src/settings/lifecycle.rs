//! Engine process startup, restart, and pause.

use crate::engine_client::{is_engine_offline, query_engine_status, request_engine_shutdown};
use crate::error::UiError;
use crate::settings::catalog::{imported_dictionary_is_valid, validate_octagram_file};
use crate::settings::persistence::default_data_root;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant};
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
    let mut transaction = root.transaction().map_err(UiError::new)?;
    let config = transaction
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    transaction
        .read_or_create_engine_parameters()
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
    drop(transaction);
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

pub(crate) fn with_engine_paused<T>(
    root: &DataRoot,
    restart_after: bool,
    operation: impl FnOnce(&mut yivacy_host::DataTransaction<'_>) -> Result<T, UiError>,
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

    let result = (|| {
        let _database_owner = yivacy_host::DatabaseOwner::acquire(&root.user_db())
            .map_err(|_| UiError::new("database_owner_unavailable"))?
            .ok_or_else(|| UiError::new("database_owned"))?;
        let mut transaction = root.transaction().map_err(UiError::new)?;
        operation(&mut transaction)
    })();
    let restart_result = if was_running && (restart_after || result.is_err()) {
        engine_server_path()
            .and_then(|server_path| start_engine_for_lifecycle(&server_path, root).map(|_| ()))
    } else {
        Ok(())
    };
    match result {
        Err(error) => Err(error),
        Ok(value) => {
            restart_result?;
            Ok(value)
        }
    }
}

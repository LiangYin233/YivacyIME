//! Engine process startup, restart, and pause.

use crate::engine_client::{is_engine_offline, query_engine_status, request_engine_shutdown};
use crate::error::UiError;
use crate::settings::catalog::validate_octagram_file;
use crate::settings::persistence::{default_data_root, ensure_layout};
use std::ffi::OsStr;
use std::path::Path;
use std::process::Child;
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

/// The packaged CLI that compiles dictionary sources into the cache.
#[cfg(not(test))]
pub(crate) fn cli_path() -> Result<std::path::PathBuf, UiError> {
    let current =
        std::env::current_exe().map_err(|_| UiError::new("dictionary_builder_unavailable"))?;
    let sibling = current
        .parent()
        .map(|directory| directory.join("yivacy.exe"));
    let development = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../artifacts/yivacy.exe");
    sibling
        .filter(|path| path.is_file())
        .or_else(|| development.is_file().then_some(development))
        .ok_or_else(|| UiError::new("dictionary_builder_unavailable"))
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

/// The two call sites pass deliberately different offline predicates; do not merge them.
fn engine_running(is_offline: impl Fn(&UiError) -> bool) -> Result<bool, UiError> {
    match query_engine_status() {
        Ok(_) => Ok(true),
        Err(error) if is_offline(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn restart_engine() -> Result<EngineStatus, UiError> {
    let server_path = engine_server_path()?;
    let root = default_data_root();
    ensure_layout(&root)?;
    let mut transaction = root.transaction();
    let config = transaction
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    transaction
        .read_or_create_engine_parameters()
        .map_err(UiError::new)?;
    if !root.dictionary_cache().is_file() {
        return Err(UiError::new("runtime_dictionary_unavailable"));
    }

    if let Some(id) = config.octagram_model_id.as_deref() {
        let model = root
            .octagram_model(id)
            .map_err(|_| UiError::new("runtime_octagram_unavailable"))?;
        validate_octagram_file(&model).map_err(|_| UiError::new("runtime_octagram_unavailable"))?;
    }
    drop(transaction);
    if engine_running(|error| error.code == "engine_unavailable")? {
        stop_engine_for_lifecycle()?;
    }

    start_engine_for_lifecycle(&server_path, &root)
}

pub(crate) fn with_engine_paused<T>(
    root: &DataRoot,
    restart_after: bool,
    operation: impl FnOnce(&mut yivacy_host::DataTransaction<'_>) -> Result<T, UiError>,
) -> Result<T, UiError> {
    let was_running = engine_running(is_engine_offline)?;
    if was_running {
        stop_engine_for_lifecycle()?;
    }

    let result = {
        let mut transaction = root.transaction();
        operation(&mut transaction)
    };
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

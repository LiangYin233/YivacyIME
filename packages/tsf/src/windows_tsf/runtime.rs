use super::*;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use yivacy_host::DataRoot;
use yivacy_winpipe::{
    ProcessMutex, ENGINE_SERVER_MUTEX_NAME, RUNTIME_SUPERVISOR_MUTEX_NAME, UI_MUTEX_NAME,
};

const RUNTIME_RETRY_COOLDOWN: Duration = Duration::from_secs(2);
static MODULE_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
static RUNTIME_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

struct RuntimeLaunchGate {
    in_flight: bool,
    last_attempt: Option<Instant>,
}

impl RuntimeLaunchGate {
    const fn new() -> Self {
        Self {
            in_flight: false,
            last_attempt: None,
        }
    }

    fn try_begin(&mut self, now: Instant, cooldown: Option<Duration>) -> bool {
        if self.in_flight {
            return false;
        }
        if let (Some(cooldown), Some(last_attempt)) = (cooldown, self.last_attempt) {
            if now.saturating_duration_since(last_attempt) < cooldown {
                return false;
            }
        }
        self.in_flight = true;
        self.last_attempt = Some(now);
        true
    }

    fn finish(&mut self, now: Instant) {
        self.in_flight = false;
        self.last_attempt = Some(now);
    }

    fn cancel_spawn(&mut self) {
        self.in_flight = false;
    }
}

static RUNTIME_LAUNCH_GATE: Mutex<RuntimeLaunchGate> = Mutex::new(RuntimeLaunchGate::new());

fn launch_gate() -> std::sync::MutexGuard<'static, RuntimeLaunchGate> {
    RUNTIME_LAUNCH_GATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct RuntimeLaunchGuard;

impl Drop for RuntimeLaunchGuard {
    fn drop(&mut self) {
        launch_gate().finish(Instant::now());
    }
}

fn schedule_runtime_start_with_cooldown(cooldown: Option<Duration>) -> std::io::Result<()> {
    if crate::is_app_container() {
        return Ok(());
    }
    if !launch_gate().try_begin(Instant::now(), cooldown) {
        return Ok(());
    }
    if let Err(error) = spawn_background_task("yivacy-runtime-start", || {
        let _guard = RuntimeLaunchGuard;
        ensure_runtime_processes();
    }) {
        launch_gate().cancel_spawn();
        return Err(error);
    }
    Ok(())
}

/// Schedules an initial runtime launch during TSF activation.
pub(super) fn schedule_runtime_start() -> std::io::Result<()> {
    schedule_runtime_start_with_cooldown(None)
}

/// Schedules an asynchronous runtime launch during key input with cooldown throttling.
pub(super) fn schedule_runtime_start_on_demand() {
    if let Err(error) = schedule_runtime_start_with_cooldown(Some(RUNTIME_RETRY_COOLDOWN)) {
        tsf_debug!("on-demand runtime start failed: {error}");
    }
}

pub(super) fn request_settings_window() {
    let sent = yivacy_winpipe::ui::send_ui_message(
        "tsf-control",
        yivacy_ipc::UiClientMessage::SettingsOpen,
        Duration::from_millis(120),
    )
    .is_ok();
    if sent || crate::is_app_container() {
        return;
    }

    let Some(module_path) = current_module_path() else {
        tsf_debug!("settings launch skipped: module path unavailable");
        return;
    };
    let Some(directory) = module_path.parent() else {
        tsf_debug!("settings launch skipped: module directory unavailable");
        return;
    };
    let window_path = directory.join("yivacy-ui.exe");
    if !window_path.is_file() {
        tsf_debug!("settings launch skipped: UI executable missing");
        return;
    }
    match yivacy_host::process::hidden_null_command(&window_path, directory)
        .arg("--settings")
        .spawn()
    {
        Ok(child) => tsf_debug!("settings UI started pid={}", child.id()),
        Err(error) => tsf_debug!("settings UI start failed: {error}"),
    }
}

pub(super) fn current_module_path() -> Option<&'static Path> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    MODULE_PATH
        .get_or_init(|| {
            let mut module = windows::Win32::Foundation::HMODULE::default();
            let address = DllGetClassObject as *const () as *const u16;
            unsafe {
                if GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    PCWSTR(address),
                    &mut module,
                )
                .is_err()
                {
                    return None;
                }
            }
            let mut capacity = 260usize;
            loop {
                let mut path = vec![0u16; capacity];
                let length = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
                if length == 0 {
                    return None;
                }
                let truncated = length >= path.len()
                    || unsafe { windows::Win32::Foundation::GetLastError() }
                        == ERROR_INSUFFICIENT_BUFFER;
                if !truncated {
                    return Some(PathBuf::from(std::ffi::OsString::from_wide(
                        &path[..length],
                    )));
                }
                if capacity >= 32768 {
                    return None;
                }
                capacity = (capacity * 2).min(32768);
            }
        })
        .as_deref()
}

/// Writes startup diagnostics even when opt-in TSF tracing is disabled.
///
/// This path is deliberately separate from the input trace: it records only
/// paths, process ids, endpoint state, and OS errors, never user text.
pub(super) fn runtime_log(message: &str) {
    if crate::is_app_container() {
        return;
    }
    let path = RUNTIME_LOG_PATH.get_or_init(|| {
        let root = DataRoot::from_path(yivacy_host::default_data_dir())
            .expect("the host data directory should be absolute");
        let logs = root.logs_dir();
        let _ = std::fs::create_dir_all(&logs);
        logs.join("tsf-runtime.log")
    });
    crate::debug_log::append_line_only(
        path,
        &crate::log_timestamp::timestamped(&format!(
            "Yivacy runtime pid={} {message}",
            std::process::id()
        )),
    );
}

fn ensure_runtime_processes() {
    let Some(module_path) = current_module_path() else {
        runtime_log("launch skipped: module path unavailable");
        tsf_debug!("runtime launch skipped: module path unavailable");
        return;
    };
    let Some(directory) = module_path.parent() else {
        runtime_log("launch skipped: module directory unavailable");
        tsf_debug!("runtime launch skipped: module directory unavailable");
        return;
    };
    let _runtime_supervisor = match ProcessMutex::acquire(RUNTIME_SUPERVISOR_MUTEX_NAME) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => return,
        Err(error) => {
            runtime_log(&format!(
                "launch skipped: mutex acquisition failed ({error})"
            ));
            tsf_debug!("runtime launch skipped: mutex acquisition failed");
            return;
        }
    };

    let engine_running = ProcessMutex::exists(ENGINE_SERVER_MUTEX_NAME);
    let ui_running = ProcessMutex::exists(UI_MUTEX_NAME);
    if engine_running && ui_running {
        return;
    }

    let root = DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute");
    let _ = root.ensure_layout();
    if !engine_running {
        let server_path = directory.join("yivacy-server.exe");
        if server_path.is_file() {
            let result =
                yivacy_host::process::logged_engine_server_command(&server_path, directory, &root)
                    .and_then(|mut command| command.spawn());
            match result {
                Ok(child) => {
                    runtime_log(&format!(
                        "engine started pid={} log={}",
                        child.id(),
                        root.logs_dir().join("server.log").display()
                    ));
                    tsf_debug!("runtime engine started");
                }
                Err(error) => {
                    runtime_log(&format!("engine start failed error={error}"));
                    tsf_debug!("runtime engine start failed: {error}");
                }
            }
        } else {
            runtime_log("engine start skipped: executable missing");
        }
    }

    if !ui_running {
        let window_path = directory.join("yivacy-ui.exe");
        if window_path.is_file() {
            let log_path = root.logs_dir().join("ui.log");
            let result = yivacy_host::process::logged_command(&window_path, directory, &log_path)
                .and_then(|mut command| command.spawn());
            match result {
                Ok(child) => {
                    runtime_log(&format!(
                        "ui started pid={} log={}",
                        child.id(),
                        log_path.display()
                    ));
                    tsf_debug!("runtime candidate window started");
                }
                Err(error) => {
                    runtime_log(&format!("ui start failed error={error}"));
                    tsf_debug!("runtime candidate window start failed: {error}");
                }
            }
        } else {
            runtime_log("ui start skipped: executable missing");
            tsf_debug!("runtime UI start skipped: executable missing");
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(runtime);
}

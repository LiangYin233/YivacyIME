use super::*;
use std::sync::Mutex;
use std::time::Instant;
use yivacy_host::DataRoot;
use yivacy_winpipe::{
    ProcessMutex, ENGINE_SERVER_MUTEX_NAME, RUNTIME_SUPERVISOR_MUTEX_NAME, UI_MUTEX_NAME,
};

const RUNTIME_RETRY_COOLDOWN: Duration = Duration::from_secs(2);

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
        tsf_debug(&format!("on-demand runtime start failed: {error}"));
    }
}

pub(super) fn request_settings_window() {
    let sent = yivacy_winpipe::ui::send_candidate_message(
        "tsf-control",
        CandidateMessage::SettingsOpen,
        Duration::from_millis(120),
    )
    .is_ok();
    if sent || crate::is_app_container() {
        return;
    }

    let Some(module_path) = current_module_path() else {
        tsf_debug("settings launch skipped: module path unavailable");
        return;
    };
    let Some(directory) = module_path.parent() else {
        tsf_debug("settings launch skipped: module directory unavailable");
        return;
    };
    let window_path = directory.join("yivacy-ui.exe");
    if !window_path.is_file() {
        tsf_debug("settings launch skipped: UI executable missing");
        return;
    }
    match yivacy_host::process::hidden_null_command(&window_path, directory)
        .arg("--settings")
        .spawn()
    {
        Ok(child) => tsf_debug(&format!("settings UI started pid={}", child.id())),
        Err(error) => tsf_debug(&format!("settings UI start failed: {error}")),
    }
}
pub(super) fn current_module_path() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    let mut module = windows::Win32::Foundation::HMODULE::default();
    let address = DllGetClassObject as *const () as *const u16;
    unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address),
            &mut module,
        )
        .is_err()
        {
            return None;
        }
    }
    let mut path = [0u16; 32768];
    let length = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
    if length == 0 || length >= path.len() {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        &path[..length],
    )))
}

/// Writes startup diagnostics even when opt-in TSF tracing is disabled.
///
/// This path is deliberately separate from the input trace: it records only
/// paths, process ids, endpoint state, and OS errors, never user text.
pub(super) fn runtime_log(message: &str) {
    if crate::is_app_container() {
        return;
    }
    let root = DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute");
    let _ = root.ensure_layout();
    let path = root.logs_dir().join("tsf-runtime.log");
    crate::debug_log::append_line(
        &path,
        &crate::log_timestamp::timestamped(&format!(
            "Yivacy runtime pid={} {message}",
            std::process::id()
        )),
    );
}

fn ensure_runtime_processes() {
    let Some(module_path) = current_module_path() else {
        runtime_log("launch skipped: module path unavailable");
        tsf_debug("runtime launch skipped: module path unavailable");
        return;
    };
    let Some(directory) = module_path.parent() else {
        runtime_log("launch skipped: module directory unavailable");
        tsf_debug("runtime launch skipped: module directory unavailable");
        return;
    };
    runtime_log(&format!(
        "module={} directory={}",
        module_path.display(),
        directory.display()
    ));
    let _runtime_supervisor = match ProcessMutex::acquire(RUNTIME_SUPERVISOR_MUTEX_NAME) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => {
            runtime_log("launch skipped: another runtime supervisor is active");
            return;
        }
        Err(error) => {
            runtime_log(&format!(
                "launch skipped: mutex acquisition failed ({error})"
            ));
            tsf_debug("runtime launch skipped: mutex acquisition failed");
            return;
        }
    };

    let root = DataRoot::from_path(yivacy_host::default_data_dir())
        .expect("the host data directory should be absolute");
    let _ = root.ensure_layout();
    let engine_ready =
        yivacy_winpipe::engine::probe_ready("runtime-supervisor", Duration::from_millis(100));
    let server_path = directory.join("yivacy-server.exe");
    runtime_log(&format!(
        "server path={} exists={} endpoint_ready={}",
        server_path.display(),
        server_path.is_file(),
        engine_ready
    ));
    if !engine_ready {
        if ProcessMutex::exists(ENGINE_SERVER_MUTEX_NAME) {
            runtime_log("engine endpoint unavailable while server process is running");
            tsf_debug("runtime engine process exists but its Named Pipe is unavailable");
        } else if server_path.is_file() {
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
                    tsf_debug("runtime engine started");
                }
                Err(error) => {
                    runtime_log(&format!("engine start failed error={error}"));
                    tsf_debug(&format!("runtime engine start failed: {error}"));
                }
            }
        } else {
            runtime_log("engine start skipped: executable missing");
        }
    }

    let candidate_ready = PipeStream::connect(UI_PIPE_NAME, Duration::from_millis(50)).is_ok();
    let window_path = directory.join("yivacy-ui.exe");
    runtime_log(&format!(
        "ui path={} exists={} endpoint_ready={}",
        window_path.display(),
        window_path.is_file(),
        candidate_ready
    ));
    if !candidate_ready {
        if ProcessMutex::exists(UI_MUTEX_NAME) {
            runtime_log("ui endpoint unavailable while UI process is running");
            tsf_debug("runtime UI process exists but its Named Pipe is unavailable");
        } else if window_path.is_file() {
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
                    tsf_debug("runtime candidate window started");
                }
                Err(error) => {
                    runtime_log(&format!("ui start failed error={error}"));
                    tsf_debug(&format!("runtime candidate window start failed: {error}"));
                }
            }
        } else {
            runtime_log("ui start skipped: executable missing");
            tsf_debug("runtime UI start skipped: executable missing");
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(runtime);
}

use super::*;
use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use yivacy_ipc::engine::{EngineRequest, EngineResponse};
use yivacy_winpipe::{
    ENGINE_SERVER_MUTEX_NAME, ProcessMutex, RUNTIME_SUPERVISOR_MUTEX_NAME,
    engine as engine_transport,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUNTIME_RETRY_COOLDOWN: Duration = Duration::from_secs(2);
static MODULE_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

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
        if let (Some(cooldown), Some(last_attempt)) = (cooldown, self.last_attempt)
            && now.saturating_duration_since(last_attempt) < cooldown
        {
            return false;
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
    if yivacy_winpipe::is_current_process_app_container() {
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
        tsf_log!(Error, "failed to schedule engine startup: {error}");
    }
}

pub(super) fn allow_foreground_window() {
    use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    // SAFETY: `ASFW_ANY` is a documented sentinel allowing the UI/server process to take focus.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

pub(super) fn request_settings_window() {
    allow_foreground_window();
    let sent = matches!(
        engine_transport::exchange_once(
            &EngineRequest::OpenSettings,
            Duration::from_millis(250),
            Duration::from_millis(800),
        ),
        Ok(EngineResponse::Ack)
    );
    if sent || yivacy_winpipe::is_current_process_app_container() {
        return;
    }

    schedule_runtime_start_on_demand();

    let Some(module_path) = current_module_path() else {
        tsf_log!(Error, "cannot start settings: module path unavailable");
        return;
    };
    let Some(directory) = module_path.parent() else {
        tsf_log!(Error, "cannot start settings: module directory unavailable");
        return;
    };
    let window_path = directory.join("yivacy-ui.exe");
    if !window_path.is_file() {
        tsf_log!(Error, "cannot start settings: UI executable missing");
        return;
    }
    match hidden_null_command(&window_path, directory)
        .arg("--settings")
        .spawn()
    {
        Ok(child) => tsf_log!(Info, "started settings process settings_pid={}", child.id()),
        Err(error) => tsf_log!(Error, "failed to start settings: {error}"),
    }
}

pub(super) fn current_module_path() -> Option<&'static Path> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::core::PCWSTR;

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

// Deliberately duplicates `yivacy_host::process::hidden_null_command`:
// TSF is a cdylib loaded into every host process, so it must not pull in
// `yivacy-host` and its dependency tree (dictionary compiler, sha2, memmap2).
fn hidden_null_command(executable: &Path, directory: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn ensure_runtime_processes() {
    crate::debug::refresh_level();
    let Some(module_path) = current_module_path() else {
        tsf_log!(Error, "cannot start engine: module path unavailable");
        return;
    };
    let Some(directory) = module_path.parent() else {
        tsf_log!(Error, "cannot start engine: module directory unavailable");
        return;
    };
    let _runtime_supervisor = match ProcessMutex::acquire(RUNTIME_SUPERVISOR_MUTEX_NAME) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => return,
        Err(error) => {
            tsf_log!(Error, "failed to acquire runtime mutex: {error}");
            return;
        }
    };

    if ProcessMutex::exists(ENGINE_SERVER_MUTEX_NAME) {
        return;
    }

    let data_dir = crate::debug::default_data_dir();
    let logs_dir = data_dir.join("logs");
    let server_path = directory.join("yivacy-server.exe");
    if server_path.is_file() {
        let log_path = logs_dir.join("server.log");
        let args: [OsString; 4] = [
            OsString::from("--log"),
            log_path.into_os_string(),
            OsString::from("--data-dir"),
            data_dir.as_os_str().to_os_string(),
        ];
        let result = hidden_null_command(&server_path, directory)
            .args(args)
            .spawn();
        match result {
            Ok(child) => tsf_log!(Info, "started engine process engine_pid={}", child.id()),
            Err(error) => tsf_log!(Error, "failed to start engine: {error}"),
        }
    } else {
        tsf_log!(Error, "cannot start engine: yivacy-server.exe missing");
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(runtime);
}

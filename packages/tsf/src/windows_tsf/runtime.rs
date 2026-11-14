use super::*;
use yivacy_host::DataRoot;
use yivacy_winpipe::{ProcessMutex, UI_MUTEX_NAME};

/// Session-scoped marker for the TSF runtime supervisor. The window mutex is
/// shared with `yivacy-ui`; the engine server guards itself with its own name.
const RUNTIME_SUPERVISOR_MUTEX_NAME: &str = "Local\\YivacyIME-Runtime";

pub(super) fn request_settings_window() {
    let sent = PipeStream::connect(UI_PIPE_NAME, Duration::from_millis(120))
        .ok()
        .and_then(|mut stream| {
            let hello = UiMessage::Hello {
                client_id: "tsf-control".to_owned(),
            };
            let payload = encode_ui_message(&hello).ok()?;
            write_frame_timeout(&mut stream, &payload, Duration::from_millis(120)).ok()?;
            let message =
                encode_ui_message(&UiMessage::Candidate(CandidateMessage::SettingsOpen)).ok()?;
            write_frame_timeout(&mut stream, &message, Duration::from_millis(120)).ok()?;
            Some(())
        })
        .is_some();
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
    match Command::new(&window_path)
        .arg("--settings")
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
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

fn engine_pipe_ready() -> bool {
    let Ok(mut stream) = PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(100)) else {
        return false;
    };
    let hello = EngineRequest::Hello(HelloRequest {
        client_id: "runtime-supervisor".to_owned(),
    });
    let Ok(payload) = encode_engine_request(&hello) else {
        return false;
    };
    if write_frame_timeout(&mut stream, &payload, Duration::from_millis(100)).is_err() {
        return false;
    }
    let Ok(Some(frame)) = read_frame_timeout(&mut stream, Duration::from_millis(100)) else {
        return false;
    };
    matches!(decode_engine_response(&frame), Ok(EngineResponse::Hello(_)))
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

pub(super) fn ensure_runtime_processes() {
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
    let engine_ready = engine_pipe_ready();
    let server_path = directory.join("yivacy-server.exe");
    runtime_log(&format!(
        "server path={} exists={} endpoint_ready={}",
        server_path.display(),
        server_path.is_file(),
        engine_ready
    ));
    if !engine_ready && server_path.is_file() {
        let log_path = root.logs_dir().join("server.log");
        let args = [
            std::ffi::OsStr::new("--log"),
            log_path.as_os_str(),
            std::ffi::OsStr::new("--data-dir"),
            root.path().as_os_str(),
        ];
        let result =
            yivacy_host::process::logged_command(&server_path, directory, &log_path, &args)
                .and_then(|mut command| command.spawn());
        match result {
            Ok(child) => {
                runtime_log(&format!(
                    "engine started pid={} log={}",
                    child.id(),
                    log_path.display()
                ));
                tsf_debug("runtime engine started");
            }
            Err(error) => {
                runtime_log(&format!("engine start failed error={error}"));
                tsf_debug(&format!("runtime engine start failed: {error}"));
            }
        }
    } else if !engine_ready {
        runtime_log("engine start skipped: executable missing");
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
            let result =
                yivacy_host::process::logged_command(&window_path, directory, &log_path, &[])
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

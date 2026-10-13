use super::*;

pub(super) fn request_settings_window() {
    let sent = PipeStream::connect(UI_PIPE_NAME, Duration::from_millis(120))
        .ok()
        .and_then(|mut stream| {
            let hello = UiMessage::Hello {
                protocol_version: UI_PROTOCOL_VERSION,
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
    if sent {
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
        protocol_version: yivacy_ipc::engine::ENGINE_PROTOCOL_VERSION,
        client_id: "runtime-supervisor".to_owned(),
        client_build: env!("CARGO_PKG_VERSION").to_owned(),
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
    matches!(
        decode_engine_response(&frame),
        Ok(EngineResponse::Hello(response))
            if response.protocol_version == yivacy_ipc::engine::ENGINE_PROTOCOL_VERSION
    )
}

fn runtime_pipe_ready(name: &str) -> bool {
    PipeStream::connect(name, Duration::from_millis(50)).is_ok()
}

/// Writes startup diagnostics even when opt-in TSF tracing is disabled.
///
/// This path is deliberately separate from the input trace: it records only
/// paths, process ids, endpoint state, and OS errors, never user text.
pub(super) fn runtime_log(message: &str) {
    use std::io::Write;
    let root = crate::data::root();
    let _ = crate::data::ensure_layout(&root);
    let path = crate::data::logs_dir(&root).join("tsf-runtime.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{}",
            crate::log_timestamp::timestamped(&format!(
                "Yivacy runtime pid={} {message}",
                std::process::id()
            ))
        );
    }
}

fn candidate_ui_running() -> bool {
    let mutex_name: Vec<u16> = format!("Local\\YivacyIME-UI-v{UI_PROTOCOL_VERSION}\0")
        .encode_utf16()
        .collect();
    let mutex = unsafe { CreateMutexW(None, false, windows::core::PCWSTR(mutex_name.as_ptr())) };
    let Ok(mutex) = mutex else {
        return false;
    };
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    unsafe {
        let _ = CloseHandle(mutex);
    }
    exists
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
    let mutex_name: Vec<u16> = format!(
        "Local\\YivacyIME-Runtime-Engine-v{}-Ui-v{}\0",
        yivacy_ipc::engine::ENGINE_PROTOCOL_VERSION,
        UI_PROTOCOL_VERSION
    )
    .encode_utf16()
    .collect();
    let mutex = unsafe { CreateMutexW(None, true, windows::core::PCWSTR(mutex_name.as_ptr())) };
    let Ok(mutex) = mutex else {
        runtime_log("launch skipped: mutex creation failed");
        tsf_debug("runtime launch skipped: mutex creation failed");
        return;
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        runtime_log("launch skipped: another runtime supervisor is active");
        unsafe {
            let _ = CloseHandle(mutex);
        }
        return;
    }
    // Keep the kernel mutex alive for this host process so later activations
    // cannot start a second server and candidate window.
    let _ = RUNTIME_MUTEX.set(mutex.0 as isize);

    let logs_dir = crate::data::root();
    let _ = crate::data::ensure_layout(&logs_dir);
    let engine_ready = engine_pipe_ready();
    let server_path = directory.join("yivacy-server.exe");
    runtime_log(&format!(
        "server path={} exists={} endpoint_ready={}",
        server_path.display(),
        server_path.is_file(),
        engine_ready
    ));
    if !engine_ready && server_path.is_file() {
        let log_path = crate::data::logs_dir(&logs_dir).join("server.log");
        let stdout = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path);
        let stderr = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path);
        let result = match (stdout, stderr) {
            (Ok(stdout), Ok(stderr)) => {
                let mut command = Command::new(&server_path);
                command
                    .arg("--log")
                    .arg(&log_path)
                    .arg("--data-dir")
                    .arg(logs_dir.as_path());
                command
                    .current_dir(directory)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(stdout))
                    .stderr(Stdio::from(stderr))
                    .creation_flags(0x0800_0000)
                    .spawn()
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        };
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

    let candidate_ready = runtime_pipe_ready(UI_PIPE_NAME);
    let window_path = directory.join("yivacy-ui.exe");
    runtime_log(&format!(
        "ui path={} exists={} endpoint_ready={}",
        window_path.display(),
        window_path.is_file(),
        candidate_ready
    ));
    if !candidate_ready {
        if candidate_ui_running() {
            runtime_log("ui endpoint unavailable while UI process is running");
            tsf_debug("runtime UI process exists but its Named Pipe is unavailable");
        } else if window_path.is_file() {
            let log_path = crate::data::logs_dir(&logs_dir).join("ui.log");
            let stdout = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path);
            let stderr = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path);
            let result = match (stdout, stderr) {
                (Ok(stdout), Ok(stderr)) => Command::new(&window_path)
                    .current_dir(directory)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(stdout))
                    .stderr(Stdio::from(stderr))
                    .creation_flags(0x0800_0000)
                    .spawn(),
                (Err(error), _) | (_, Err(error)) => Err(error),
            };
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

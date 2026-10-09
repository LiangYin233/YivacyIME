//! Bridge diagnostics.
//!
//! Both entry points write to `YIVACY_TSF_DEBUG_FILE` when it is set. Messages
//! never contain pre-edit text, candidate text, commit text, or document
//! content: only ids, counts, versions, and error codes.

/// Writes one line for the given scope when a debug file is configured.
pub fn log(scope: &str, message: &str) {
    let Some(path) = std::env::var_os("YIVACY_TSF_DEBUG_FILE") else {
        return;
    };
    write_file(&path, scope, message);
}

/// Writes one line to the debug file and to the attached debugger.
///
/// Requires `YIVACY_TSF_DEBUG`, which keeps the noisier host-side trace opt-in.
#[cfg(windows)]
pub fn log_debug(scope: &str, message: &str) {
    if std::env::var_os("YIVACY_TSF_DEBUG").is_none() {
        return;
    }
    if let Some(path) = std::env::var_os("YIVACY_TSF_DEBUG_FILE") {
        write_file(&path, scope, message);
    }
    let wide: Vec<u16> = format!("Yivacy {scope} {message}\0")
        .encode_utf16()
        .collect();
    unsafe {
        windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(windows::core::PCWSTR(
            wide.as_ptr(),
        ));
    }
}

#[cfg(not(windows))]
pub fn log_debug(scope: &str, message: &str) {
    log(scope, message);
}

fn write_file(path: &std::ffi::OsStr, scope: &str, message: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "Yivacy {scope} {message}");
    }
}

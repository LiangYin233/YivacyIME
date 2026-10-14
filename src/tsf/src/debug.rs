//! Bridge diagnostics.
//!
//! Verbose diagnostics follow the saved Settings-page log level. Messages
//! never contain pre-edit text, candidate text, commit text, or document
//! content: only ids, counts, versions, and error codes.

/// Writes a debug-level line when the saved log level is `debug`.
pub fn log(scope: &str, message: &str) {
    log_debug(scope, message);
}

/// Writes one debug-level line and mirrors it to an attached debugger on Windows.
#[cfg(windows)]
pub fn log_debug(scope: &str, message: &str) {
    let root = crate::host_data::default_data_dir();
    if !crate::debug_log::enabled(&root.join("config.json")) {
        return;
    }
    let line = format_line(scope, message);
    write_file(&log_path(&root), &line);
    let wide: Vec<u16> = format!("{line}\0").encode_utf16().collect();
    unsafe {
        windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(windows::core::PCWSTR(
            wide.as_ptr(),
        ));
    }
}

#[cfg(not(windows))]
pub fn log_debug(scope: &str, message: &str) {
    let root = crate::host_data::default_data_dir();
    if !crate::debug_log::enabled(&root.join("config.json")) {
        return;
    }
    write_file(&log_path(&root), &format_line(scope, message));
}

fn format_line(scope: &str, message: &str) -> String {
    crate::log_timestamp::timestamped(&format!("Yivacy {scope} DEBUG {message}"))
}

fn log_path(root: &std::path::Path) -> std::path::PathBuf {
    std::env::var_os("YIVACY_TSF_DEBUG_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("logs").join("tsf.log"))
}

fn write_file(path: &std::path::Path, line: &str) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

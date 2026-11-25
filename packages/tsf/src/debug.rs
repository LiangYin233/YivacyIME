//! Bridge diagnostics.
//!
//! Verbose diagnostics follow the saved Settings-page log level, pushed by
//! the engine greeting so hot paths never poll `config.json`. Messages never
//! contain pre-edit text, candidate text, commit text, or document content:
//! only ids, counts, versions, and error codes.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Returns true when verbose TSF diagnostics are enabled for this process.
#[inline]
pub fn is_enabled() -> bool {
    !crate::is_app_container() && DEBUG_ENABLED.load(Ordering::Relaxed)
}

/// Updates the cached debug-logging gate from the engine greeting.
pub fn set_enabled(enabled: bool) {
    DEBUG_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Formats and writes one debug-level line when [`is_enabled`] is true.
pub fn log_args(scope: &str, args: fmt::Arguments<'_>) {
    if !is_enabled() {
        return;
    }
    let timestamp = crate::log_timestamp::timestamp();
    let line = format!("[{timestamp}] Yivacy {scope} DEBUG {args}");
    crate::debug_log::append_line_only(log_path(), &line);
    #[cfg(windows)]
    {
        let wide: Vec<u16> = format!("{line}\0").encode_utf16().collect();
        // SAFETY: `wide` is NUL-terminated for the duration of this call.
        unsafe {
            windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(windows::core::PCWSTR(
                wide.as_ptr(),
            ));
        }
    }
}

macro_rules! debug_log {
    ($scope:expr, $($arg:tt)+) => {{
        if $crate::debug::is_enabled() {
            $crate::debug::log_args($scope, format_args!($($arg)+));
        }
    }};
}

pub(crate) use debug_log;

fn log_path() -> &'static PathBuf {
    LOG_PATH.get_or_init(|| {
        let path = std::env::var_os("YIVACY_TSF_DEBUG_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| yivacy_host::default_data_dir().join("logs").join("tsf.log"));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        path
    })
}

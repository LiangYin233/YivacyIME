//! Bridge diagnostics.
//!
//! Before the engine handshake completes, `is_enabled` reads `config.json`
//! once lazily so activation, registration, and connection failures are
//! captured when `"log_level": "debug"` is configured. Once `Hello` arrives,
//! the engine greeting updates the cached gate without polling disk again.
//! Messages never contain pre-edit text, candidate text, commit text, or
//! document content: only ids, counts, versions, and error codes.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

const STATE_UNINITIALIZED: u8 = 0;
const STATE_DISABLED: u8 = 1;
const STATE_ENABLED: u8 = 2;

static DEBUG_STATE: AtomicU8 = AtomicU8::new(STATE_UNINITIALIZED);
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
#[cfg(windows)]
static RUNTIME_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Returns true when verbose TSF diagnostics are enabled for this process.
#[inline]
pub fn is_enabled() -> bool {
    if yivacy_winpipe::is_current_process_app_container() {
        return false;
    }
    let state = DEBUG_STATE.load(Ordering::Acquire);
    if state != STATE_UNINITIALIZED {
        return state == STATE_ENABLED;
    }
    let next = if read_debug_config(&default_data_dir().join("config.json")) {
        STATE_ENABLED
    } else {
        STATE_DISABLED
    };
    match DEBUG_STATE.compare_exchange(
        STATE_UNINITIALIZED,
        next,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => next == STATE_ENABLED,
        Err(current) => current == STATE_ENABLED,
    }
}

/// Updates the cached debug-logging gate from the engine greeting.
pub fn set_enabled(enabled: bool) {
    DEBUG_STATE.store(
        if enabled {
            STATE_ENABLED
        } else {
            STATE_DISABLED
        },
        Ordering::Release,
    );
}

/// Selects the per-user product data directory.
pub(crate) fn default_data_dir() -> PathBuf {
    let path = std::env::var_os("YIVACY_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("YivacyIME"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("YivacyIME"));

    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(path)
    }
}

fn append_line(path: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

fn timestamp() -> String {
    #[cfg(windows)]
    {
        // SAFETY: `GetLocalTime` fills the provided `SYSTEMTIME` synchronously.
        let local = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
            local.wSecond,
            local.wMilliseconds
        )
    }

    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        format!("{secs}.000")
    }
}

fn ensure_logs_file(slot: &'static OnceLock<PathBuf>, filename: &str) -> &'static PathBuf {
    slot.get_or_init(|| {
        let logs = default_data_dir().join("logs");
        let _ = std::fs::create_dir_all(&logs);
        logs.join(filename)
    })
}

/// Writes startup diagnostics even when opt-in TSF tracing is disabled.
///
/// Records only paths, process ids, endpoint state, and OS errors, never user text.
#[cfg(windows)]
pub(crate) fn runtime_log(message: &str) {
    if yivacy_winpipe::is_current_process_app_container() {
        return;
    }
    let path = ensure_logs_file(&RUNTIME_LOG_PATH, "tsf-runtime.log");
    let line = format!(
        "[{}] Yivacy runtime pid={} {message}",
        timestamp(),
        std::process::id()
    );
    append_line(path, &line);
}

/// Formats and writes one debug-level line when [`is_enabled`] is true.
pub fn log_args(scope: &str, args: fmt::Arguments<'_>) {
    if !is_enabled() {
        return;
    }
    let line = format!("[{}] Yivacy {scope} DEBUG {args}", timestamp());
    let path = LOG_PATH.get_or_init(|| {
        let path = std::env::var_os("YIVACY_TSF_DEBUG_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_data_dir().join("logs").join("tsf.log"));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        path
    });
    append_line(path, &line);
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

fn read_debug_config(config_path: &Path) -> bool {
    std::fs::read(config_path)
        .ok()
        .is_some_and(|bytes| is_debug_config_bytes(&bytes))
}

#[derive(serde::Deserialize)]
struct DebugConfig {
    log_level: Option<String>,
}

/// Checks whether a UTF-8 JSON object has a top-level `"log_level": "debug"` member.
fn is_debug_config_bytes(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{')
        && serde_json::from_slice::<DebugConfig>(bytes)
            .is_ok_and(|config| config.log_level.as_deref() == Some("debug"))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(debug);
}

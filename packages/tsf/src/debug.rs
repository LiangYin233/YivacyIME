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
#[allow(non_snake_case)]
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct SystemTime {
    wYear: u16,
    wMonth: u16,
    wDayOfWeek: u16,
    wDay: u16,
    wHour: u16,
    wMinute: u16,
    wSecond: u16,
    wMilliseconds: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(system_time: *mut SystemTime);
}

/// Returns true when verbose TSF diagnostics are enabled for this process.
#[inline]
pub fn is_enabled() -> bool {
    if crate::is_app_container() {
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

/// Appends one diagnostic line assuming the parent directory already exists.
pub(crate) fn append_line_only(path: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Returns a local wall-clock timestamp formatted for log lines.
pub(crate) fn timestamp() -> String {
    #[cfg(windows)]
    {
        let mut local = SystemTime::default();
        // SAFETY: `GetLocalTime` fills the provided `SYSTEMTIME` synchronously.
        unsafe { GetLocalTime(&mut local) };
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

/// Formats one message with the shared diagnostic timestamp prefix.
pub(crate) fn timestamped(message: &str) -> String {
    format!("[{}] {message}", timestamp())
}

/// Formats and writes one debug-level line when [`is_enabled`] is true.
pub fn log_args(scope: &str, args: fmt::Arguments<'_>) {
    if !is_enabled() {
        return;
    }
    let timestamp = timestamp();
    let line = format!("[{timestamp}] Yivacy {scope} DEBUG {args}");
    append_line_only(log_path(), &line);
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
            .unwrap_or_else(|| default_data_dir().join("logs").join("tsf.log"));
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        path
    })
}

fn read_debug_config(config_path: &Path) -> bool {
    std::fs::read(config_path)
        .ok()
        .is_some_and(|bytes| is_debug_config_bytes(&bytes))
}

/// Checks whether a UTF-8 JSON object has a top-level `"log_level": "debug"` member.
fn is_debug_config_bytes(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let mut scanner = JsonScanner { bytes, pos: 0 };
    scanner.skip_ws();
    if scanner.next_byte() != Some(b'{') {
        return false;
    }
    scanner.skip_ws();
    if scanner.peek() == Some(b'}') {
        return false;
    }
    loop {
        scanner.skip_ws();
        let Some(key) = scanner.read_raw_string() else {
            return false;
        };
        scanner.skip_ws();
        if scanner.next_byte() != Some(b':') {
            return false;
        }
        scanner.skip_ws();
        if key == b"log_level" {
            return scanner.read_raw_string() == Some(b"debug");
        }
        if !scanner.skip_value() {
            return false;
        }
        scanner.skip_ws();
        match scanner.next_byte() {
            Some(b',') => {}
            _ => return false,
        }
    }
}

struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn read_raw_string(&mut self) -> Option<&'a [u8]> {
        if self.next_byte()? != b'"' {
            return None;
        }
        let start = self.pos;
        while let Some(byte) = self.next_byte() {
            match byte {
                b'"' => return Some(&self.bytes[start..self.pos - 1]),
                b'\\' => {
                    self.next_byte()?;
                }
                _ => {}
            }
        }
        None
    }

    fn skip_value(&mut self) -> bool {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.read_raw_string().is_some(),
            Some(open @ (b'{' | b'[')) => {
                let close = if open == b'{' { b'}' } else { b']' };
                self.pos += 1;
                let mut depth = 1usize;
                while depth > 0 {
                    let Some(byte) = self.next_byte() else {
                        return false;
                    };
                    match byte {
                        b'"' => {
                            self.pos -= 1;
                            if self.read_raw_string().is_none() {
                                return false;
                            }
                        }
                        b'{' | b'[' if byte == open => depth += 1,
                        b'}' | b']' if byte == close => depth -= 1,
                        _ => {}
                    }
                }
                true
            }
            Some(_) => {
                let start = self.pos;
                while let Some(byte) = self.peek() {
                    if byte.is_ascii_whitespace() || matches!(byte, b',' | b'}' | b']') {
                        break;
                    }
                    self.pos += 1;
                }
                self.pos > start
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(debug);
}

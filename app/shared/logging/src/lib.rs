//! Process-local logging for the Windows host binaries and TSF bridge.
//! Only application targets are accepted. Never send input text or key codes here.

use log::{Level, LevelFilter, Log, Metadata, Record};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const MIB: u64 = 1024 * 1024;

/// Read only the saved level. TSF cannot link the host configuration crate.
pub fn saved_level(path: &Path) -> Option<LevelFilter> {
    let bytes = fs::read(path).ok()?;
    configured_level(&bytes)
}

fn configured_level(bytes: &[u8]) -> Option<LevelFilter> {
    #[derive(serde::Deserialize)]
    struct Settings {
        log_level: String,
    }

    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    // Serde also accepts positional structs. Only accept a JSON object here.
    if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let settings: Settings = serde_json::from_slice(bytes).ok()?;
    match settings.log_level.as_str() {
        "error" => Some(LevelFilter::Error),
        "warn" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Component {
    Server,
    Ui,
    Tsf,
}

impl Component {
    fn name(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Ui => "ui",
            Self::Tsf => "tsf",
        }
    }

    fn limit(self) -> u64 {
        match self {
            Self::Server | Self::Ui => 5 * MIB,
            Self::Tsf => 10 * MIB,
        }
    }
}

pub struct Logger {
    component: Component,
    path: Option<PathBuf>,
    managed: bool,
    filter: fn() -> LevelFilter,
}

impl Logger {
    /// Only rotate product-owned files. Explicit overrides may be shared with other tools.
    pub fn new(component: Component, directory: &Path, override_path: Option<PathBuf>) -> Self {
        let default = directory.join(format!("{}.log", component.name()));
        let managed = override_path.as_ref().is_none_or(|path| path == &default);
        Self {
            component,
            filter: log::max_level,
            managed,
            path: Some(override_path.unwrap_or(default)),
        }
    }

    pub fn console(component: Component) -> Self {
        Self {
            component,
            filter: log::max_level,
            path: None,
            managed: false,
        }
    }

    /// A running UI can observe settings changes without restarting.
    pub fn with_filter(mut self, filter: fn() -> LevelFilter) -> Self {
        self.filter = filter;
        self
    }

    /// Install once per binary or DLL. No thread or persistent file handle is needed.
    pub fn install(self, level: LevelFilter) {
        static LOGGER: OnceLock<Logger> = OnceLock::new();
        if log::set_logger(LOGGER.get_or_init(|| self)).is_ok() {
            log::set_max_level(level);
        }
    }

    fn write(&self, level: Level, message: fmt::Arguments<'_>) {
        let mut line = format!(
            "[{}] [{level}] [{}] [pid={}] {message}",
            timestamp(),
            self.component.name(),
            std::process::id()
        );
        // External errors can contain line breaks. Keep one record per line.
        line.retain(|ch| !matches!(ch, '\r' | '\n' | '\0'));
        line.push('\n');
        if let Some(path) = &self.path {
            let _ = append(
                path,
                line.as_bytes(),
                self.managed.then(|| self.component.limit()),
            );
        } else {
            let _ = io::stderr().lock().write_all(line.as_bytes());
        }
        #[cfg(windows)]
        if self.component == Component::Tsf && level == Level::Debug {
            let wide: Vec<_> = line.encode_utf16().chain([0]).collect();
            // SAFETY: the terminated buffer lives through the synchronous call.
            unsafe {
                windows::Win32::System::Diagnostics::Debug::OutputDebugStringW(
                    windows::core::PCWSTR(wide.as_ptr()),
                );
            }
        }
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target().starts_with("yivacy_") && metadata.level() <= (self.filter)()
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            self.write(record.level(), *record.args());
        }
    }

    fn flush(&self) {}
}

// Lock only the individual log across open/rotate/write. The stable sidecar survives
// renames. A busy writer drops the diagnostic instead of blocking a host keystroke.
fn append(path: &Path, bytes: &[u8], limit: Option<u64>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _guard = if let Some(limit) = limit {
        if bytes.len() as u64 > limit {
            return Ok(());
        }
        let guard = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_added_extension("lock"))?;
        guard.try_lock()?;
        if let Ok(meta) = path.metadata()
            && meta.len().saturating_add(bytes.len() as u64) > limit
        {
            let previous = path.with_added_extension("1");
            if previous.exists() {
                fs::rename(&previous, path.with_added_extension("2"))?;
            }
            fs::rename(path, previous)?;
        }
        Some(guard)
    } else {
        None
    };
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(bytes)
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(logging);
}

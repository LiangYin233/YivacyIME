//! Runtime-config gate for verbose bridge and UI diagnostics.

use crate::config::DEBUG_LOG_LEVEL;
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CACHE_WINDOW: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Cache {
    path: Option<PathBuf>,
    checked_at: Option<Instant>,
    enabled: bool,
}

#[derive(Deserialize)]
struct RuntimeLogSettings {
    log_level: String,
}

/// Appends a diagnostic line when the destination can be opened.
pub fn append_line(path: &Path, line: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    append_line_only(path, line);
}

/// Appends a diagnostic line assuming any parent directory already exists.
pub fn append_line_only(path: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Returns true only when the saved Settings-page level is `debug`.
///
/// The short cache avoids reading the config file for every keystroke while
/// making saved log-level changes visible to already-running host processes.
pub fn enabled(config_path: &Path) -> bool {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Cache::default()));
    let Ok(mut cached) = cache.lock() else {
        return false;
    };
    if cached.path.as_deref() == Some(config_path)
        && cached
            .checked_at
            .is_some_and(|checked_at| checked_at.elapsed() < CACHE_WINDOW)
    {
        return cached.enabled;
    }

    let enabled = std::fs::read(config_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RuntimeLogSettings>(&bytes).ok())
        .is_some_and(|settings| settings.log_level == DEBUG_LOG_LEVEL);
    cached.path = Some(config_path.to_path_buf());
    cached.checked_at = Some(Instant::now());
    cached.enabled = enabled;
    enabled
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(debug_log);
}

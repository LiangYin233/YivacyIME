//! UI diagnostics gated by the saved runtime log level.

use crate::settings::default_data_root;
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use yivacy_host::{is_debug_log_level, log_timestamp};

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

/// Returns true only when the saved Settings-page level is `debug`.
///
/// The short cache avoids reading the config file for every keystroke while
/// making saved log-level changes visible to already-running host processes.
fn debug_enabled(config_path: &Path) -> bool {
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
        .is_some_and(|settings| is_debug_log_level(&settings.log_level));
    cached.path = Some(config_path.to_path_buf());
    cached.checked_at = Some(Instant::now());
    cached.enabled = enabled;
    enabled
}

/// Reports whether the saved log level enables debug lines.
pub(crate) fn ui_debug_enabled() -> bool {
    debug_enabled(&default_data_root().desired_config_path())
}

fn append_line(path: &Path, line: &str) {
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

pub(crate) fn ui_debug(message: &str) {
    if !ui_debug_enabled() {
        return;
    }
    let path = std::env::var_os("YIVACY_UI_DEBUG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_data_root().logs_dir().join("ui.log"));
    append_line(
        &path,
        &log_timestamp::timestamped(&format!("Yivacy UI DEBUG {message}")),
    );
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(diagnostics);
}

//! Runtime-config gate for verbose bridge and UI diagnostics.

use serde::Deserialize;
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
        .is_some_and(|settings| settings.log_level == "debug");
    cached.path = Some(config_path.to_path_buf());
    cached.checked_at = Some(Instant::now());
    cached.enabled = enabled;
    enabled
}

#[cfg(test)]
mod tests {
    use super::{enabled, CACHE_WINDOW};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static NEXT_PATH: AtomicU64 = AtomicU64::new(1);

    fn config_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "yivacy-debug-level-{}-{}.json",
            std::process::id(),
            NEXT_PATH.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn debug_output_follows_the_saved_runtime_log_level() {
        let config = config_path();
        std::fs::write(&config, br#"{"log_level":"debug"}"#).unwrap();

        assert!(enabled(&config));
        std::fs::write(&config, br#"{"log_level":"info"}"#).unwrap();
        std::thread::sleep(CACHE_WINDOW + Duration::from_millis(10));
        assert!(!enabled(&config));

        let _ = std::fs::remove_file(config);
    }
}

//! UI diagnostics gated by the saved runtime log level.

use crate::settings::default_data_root;
use log::LevelFilter;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use yivacy_logging::{Component, Logger};

const CACHE_WINDOW: Duration = Duration::from_millis(250);

struct Cache {
    path: PathBuf,
    checked_at: Instant,
    level: LevelFilter,
}

/// The short cache avoids reading the config file for every keystroke while
/// making saved log-level changes visible to already-running host processes.
fn saved_level(config_path: &Path) -> LevelFilter {
    static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let Ok(mut cached) = cache.lock() else {
        return LevelFilter::Off;
    };
    if let Some(entry) = cached.as_ref()
        && entry.path == config_path
        && entry.checked_at.elapsed() < CACHE_WINDOW
    {
        return entry.level;
    }

    let level = yivacy_logging::saved_level(config_path).unwrap_or(LevelFilter::Off);
    *cached = Some(Cache {
        path: config_path.to_owned(),
        checked_at: Instant::now(),
        level,
    });
    level
}

fn ui_level() -> LevelFilter {
    static CONFIG: OnceLock<PathBuf> = OnceLock::new();
    saved_level(CONFIG.get_or_init(|| default_data_root().desired_config_path()))
}

pub(crate) fn install() {
    Logger::new(
        Component::Ui,
        &default_data_root().logs_dir(),
        std::env::var_os("YIVACY_UI_DEBUG_FILE").map(PathBuf::from),
    )
    .with_filter(ui_level)
    .install(LevelFilter::Debug);
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(diagnostics);
}

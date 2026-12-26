//! TSF diagnostics. Cache the saved level across keystrokes and refresh when
//! starting or reconnecting to the engine. Hello only carries a debug boolean.
//! Keep input text, candidates, document contents and key codes out of logs.

use log::{Level, LevelFilter};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use yivacy_logging::{Component, Logger};

fn saved_level(root: &Path) -> LevelFilter {
    yivacy_logging::saved_level(&root.join("config.json")).unwrap_or(LevelFilter::Warn)
}

fn logger_root() -> Option<&'static Path> {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    if yivacy_winpipe::is_current_process_app_container() {
        return None;
    }
    Some(ROOT.get_or_init(|| {
        let root = default_data_dir();
        Logger::new(
            Component::Tsf,
            &root.join("logs"),
            std::env::var_os("YIVACY_TSF_DEBUG_FILE").map(PathBuf::from),
        )
        .install(saved_level(&root));
        root
    }))
}

pub(crate) fn refresh_level() {
    if let Some(root) = logger_root() {
        log::set_max_level(saved_level(root));
    }
}

pub(crate) fn enabled(level: Level) -> bool {
    logger_root().is_some() && level <= log::max_level()
}

macro_rules! tsf_log {
    ($level:ident, $($arg:tt)+) => {{
        if $crate::debug::enabled(log::Level::$level) {
            log::log!(log::Level::$level, $($arg)+);
        }
    }};
}
pub(crate) use tsf_log;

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

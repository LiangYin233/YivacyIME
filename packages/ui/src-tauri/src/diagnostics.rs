//! UI diagnostics gated by the saved runtime log level.

use crate::settings::persistence::default_data_root;
use yivacy_host::{debug_log, log_timestamp};

/// Reports whether the saved log level enables debug lines.
pub(crate) fn ui_debug_enabled() -> bool {
    debug_log::enabled(&default_data_root().desired_config_path())
}

pub(crate) fn ui_debug(message: &str) {
    if !ui_debug_enabled() {
        return;
    }
    let path = std::env::var_os("YIVACY_TSF_DEBUG_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| default_data_root().logs_dir().join("ui.log"));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    debug_log::append_line(
        &path,
        &log_timestamp::timestamped(&format!("Yivacy UI DEBUG {message}")),
    );
}

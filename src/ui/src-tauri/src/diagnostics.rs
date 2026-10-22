//! UI diagnostics gated by the saved runtime log level.

use crate::settings::persistence::default_data_root;
use yivacy_host::{debug_log, log_timestamp};

pub(crate) fn ui_debug(message: &str) {
    let root = default_data_root();
    if !debug_log::enabled(&root.desired_config_path()) {
        return;
    }
    let path = std::env::var_os("YIVACY_TSF_DEBUG_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.logs_dir().join("ui.log"));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{}",
            log_timestamp::timestamped(&format!("Yivacy UI DEBUG {message}"))
        );
    }
}

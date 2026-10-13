use super::{log_level_value, LogSeverity, Logger, ServerOptions};
use yivacy_ipc::engine::ENGINE_PIPE_NAME;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_LOG: AtomicU64 = AtomicU64::new(1);

fn temporary_log_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "yivacy-server-log-{}-{}.log",
        std::process::id(),
        NEXT_LOG.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn file_logging_emits_one_copy_and_leaves_redirected_stdout_empty() {
    let path = temporary_log_path();
    let logger = Logger::new(Some(path.clone()), "info");
    let mut console = Vec::new();
    logger.write_line("one event", &mut console);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one event\n");
    assert!(console.is_empty());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn file_logging_falls_back_to_stdout_when_the_file_is_unavailable() {
    let logger = Logger::new(Some(temporary_log_path().join("server.log")), "info");
    let mut console = Vec::new();
    logger.write_line("fallback event", &mut console);
    assert_eq!(console, b"fallback event\n");
}

#[test]
fn console_logging_emits_one_copy_when_no_file_is_configured() {
    let logger = Logger::new(None, "info");
    let mut console = Vec::new();
    logger.write_line("console event", &mut console);
    assert_eq!(console, b"console event\n");
}

#[test]
fn server_options_default_to_the_engine_named_pipe() {
    let options = ServerOptions::default();
    assert!(options.pipe_name.is_empty());
    assert!(!ENGINE_PIPE_NAME.is_empty());
}

#[test]
fn configured_log_levels_filter_by_severity() {
    assert_eq!(log_level_value("error"), LogSeverity::Error as u8);
    assert_eq!(log_level_value("warn"), LogSeverity::Warn as u8);
    assert_eq!(log_level_value("info"), LogSeverity::Info as u8);
}

#[test]
fn logger_uses_the_configured_level_and_accepts_updates() {
    let logger = Logger::new(None, "info");
    assert_eq!(
        logger.max_level.load(std::sync::atomic::Ordering::Relaxed),
        2
    );

    logger.set_level("error");

    assert_eq!(
        logger.max_level.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn log_timestamp_has_millisecond_precision() {
    assert_eq!(
        crate::log_timestamp::format_fields(2024, 1, 2, 3, 4, 5, 6),
        "2024-01-02 03:04:05.006"
    );
}

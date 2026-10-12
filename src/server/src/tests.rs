use super::{log_level_value, LogSeverity, Logger, ServerOptions};
use yivacy_ipc::engine::ENGINE_PIPE_NAME;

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

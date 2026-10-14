use super::{log_level_value, LogSeverity, Logger};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_engine::{
    ConfigInputMode, ConfigKeyMapping, ConfigKeyMappingTrigger, ConfigKeyModifiers,
    ConfigKeyOutput, ConfigKeyPattern,
};
use yivacy_ipc::engine::{InputInterruptRequest, InputMode, KeyModifiers, KeyStrokeView};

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
fn configured_log_levels_filter_by_severity() {
    assert_eq!(log_level_value("error"), LogSeverity::Error as u8);
    assert_eq!(log_level_value("warn"), LogSeverity::Warn as u8);
    assert_eq!(log_level_value("info"), LogSeverity::Info as u8);
    assert_eq!(log_level_value("debug"), LogSeverity::Debug as u8);
}

#[test]
fn logger_uses_the_configured_level_and_accepts_updates() {
    let logger = Logger::new(None, "info");
    assert_eq!(
        logger.max_level.load(std::sync::atomic::Ordering::Relaxed),
        2
    );

    logger.set_level("debug");
    assert_eq!(
        logger.max_level.load(std::sync::atomic::Ordering::Relaxed),
        3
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

#[test]
fn input_interrupt_only_cancels_the_matching_client_and_refresh_id() {
    let control = crate::server::RefreshControl::new(Vec::new());
    let client_a_old = control.register("client-a", 41);
    let client_a_current = control.register("client-a", 42);
    let client_b = control.register("client-b", 41);

    let stale = control.interrupt(InputInterruptRequest {
        client_id: "client-a".to_owned(),
        refresh_id: 41,
        stroke: text_key('a'),
        input_mode: InputMode::Chinese,
    });
    assert!(stale.appends_input);
    assert!(!stale.cancellation_requested);
    assert!(client_a_old.load(Ordering::Acquire));
    assert!(!client_a_current.load(Ordering::Acquire));

    let other_client = control.interrupt(InputInterruptRequest {
        client_id: "client-b".to_owned(),
        refresh_id: 41,
        stroke: text_key('b'),
        input_mode: InputMode::Chinese,
    });
    assert!(other_client.cancellation_requested);
    assert!(client_b.load(Ordering::Acquire));

    let current = control.interrupt(InputInterruptRequest {
        client_id: "client-a".to_owned(),
        refresh_id: 42,
        stroke: text_key('c'),
        input_mode: InputMode::Chinese,
    });
    assert!(current.cancellation_requested);
    assert!(client_a_current.load(Ordering::Acquire));
}

#[test]
fn non_appending_keys_do_not_cancel_candidate_refreshes() {
    let control = crate::server::RefreshControl::new(Vec::new());
    for (index, virtual_key) in [0x08, 0x2e, 0x25, 0x0d, 0x1b].into_iter().enumerate() {
        let client_id = format!("client-{index}");
        let token = control.register(&client_id, 1);
        let response = control.interrupt(InputInterruptRequest {
            client_id,
            refresh_id: 1,
            stroke: KeyStrokeView {
                virtual_key,
                modifiers: KeyModifiers(0),
                ..KeyStrokeView::default()
            },
            input_mode: InputMode::Chinese,
        });
        assert!(!response.appends_input);
        assert!(!response.cancellation_requested);
        assert!(!token.load(Ordering::Acquire));
    }
}

#[test]
fn mapped_insert_code_is_classified_as_appended_input() {
    let control = crate::server::RefreshControl::new(vec![ConfigKeyMapping {
        key: ConfigKeyPattern {
            virtual_key: u16::from(b'X'),
            scan_code: None,
            extended: None,
            unicode: Some('x'),
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output: ConfigKeyOutput::InsertCode {
            text: "shu".to_owned(),
        },
    }]);
    let token = control.register("client", 8);
    let response = control.interrupt(InputInterruptRequest {
        client_id: "client".to_owned(),
        refresh_id: 8,
        stroke: text_key('x'),
        input_mode: InputMode::Chinese,
    });
    assert!(response.appends_input);
    assert!(response.cancellation_requested);
    assert!(token.load(Ordering::Acquire));
}

fn text_key(character: char) -> KeyStrokeView {
    KeyStrokeView {
        virtual_key: u16::from(character.to_ascii_uppercase() as u8),
        unicode: Some(character),
        ..KeyStrokeView::default()
    }
}

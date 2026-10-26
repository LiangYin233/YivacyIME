use super::{encode_response_frames, log_level_value, LogSeverity, Logger};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use yivacy_engine::{
    ConfigCandidateNav, ConfigInputMode, ConfigKeyMapping, ConfigKeyMappingTrigger,
    ConfigKeyModifiers, ConfigKeyOutput, ConfigKeyPattern,
};
use yivacy_ipc::engine::{
    EngineResponse, InputInterruptRequest, InputMode, KeyDecisionResponse, KeyDisposition,
    KeyEventPhase, KeyModifiers, KeyStrokeView, SessionView, UpdateResponse,
};
use yivacy_ipc::CandidateItem;

static NEXT_LOG: AtomicU64 = AtomicU64::new(1);

fn default_key_mappings() -> Vec<ConfigKeyMapping> {
    yivacy_host::default_runtime_config()
        .unwrap()
        .key_mappings
        .iter()
        .map(crate::server::engine_host::wire_key_mapping)
        .collect()
}

#[test]
fn engine_response_frames_keep_each_candidate_frame_below_the_limit() {
    let candidates = (1..=5_422)
        .map(|id| CandidateItem {
            id,
            ordinal: id as u16,
            text: format!("候选词条{id:05}内容扩展"),
            annotation: Some("shufupack".to_owned()),
        })
        .collect::<Vec<_>>();
    let frames = encode_response_frames(EngineResponse::Update(UpdateResponse {
        view: SessionView {
            composing: true,
            preedit_utf16: vec![115, 104, 117],
            cursor_utf16: 3,
            commit_utf16: None,
            end_composition: false,
            candidates_selectable: true,
            candidates,
        },
    }))
    .collect::<Result<Vec<_>, _>>()
    .unwrap();

    assert!(frames.len() > 1);
    assert!(frames
        .iter()
        .all(|frame| frame.len() <= yivacy_ipc::MAX_REQUEST_BYTES));
    let decoded = frames
        .iter()
        .map(|frame| yivacy_ipc::engine::decode_engine_response(frame).unwrap())
        .collect::<Vec<_>>();
    assert!(
        matches!(&decoded[0], EngineResponse::CandidatePreview(update) if update.view.candidates.len() == 64)
    );
    assert!(decoded[1..decoded.len() - 1].iter().all(
        |response| matches!(response, EngineResponse::CandidatePage(page)
            if page.candidates.len() == yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE)
    ));
    let EngineResponse::Update(update) = decoded.last().unwrap() else {
        panic!("last frame must be the logical response");
    };
    assert_eq!(
        update.view.candidates.len(),
        5_422 % yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE
    );
}

#[test]
fn engine_response_frames_page_by_serialized_bytes_and_reassemble_in_order() {
    let candidates = (1..=100)
        .map(|id| CandidateItem {
            id,
            ordinal: id as u16,
            text: "词".repeat(1_024),
            annotation: Some("annotation".to_owned()),
        })
        .collect::<Vec<_>>();
    let view = SessionView {
        composing: true,
        preedit_utf16: vec![115, 104, 117],
        cursor_utf16: 3,
        commit_utf16: None,
        end_composition: false,
        candidates_selectable: true,
        candidates: candidates.clone(),
    };

    fn assert_reassembled(
        response: EngineResponse,
        candidates: &[CandidateItem],
        expects_preview: bool,
    ) {
        let expected = response.clone();
        let frames = encode_response_frames(response)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();

        assert!(frames.len() >= 4);
        assert!(frames
            .iter()
            .all(|frame| frame.len() <= yivacy_ipc::MAX_REQUEST_BYTES));

        let mut received = Vec::new();
        let mut saw_preview = false;
        let mut terminal = None;
        for (index, frame) in frames.iter().enumerate() {
            match yivacy_ipc::engine::decode_engine_response(frame).unwrap() {
                EngineResponse::CandidatePreview(update) => {
                    assert!(expects_preview);
                    assert_eq!(index, 0);
                    assert!(!saw_preview);
                    saw_preview = true;
                    assert!(!update.view.candidates.is_empty());
                    assert!(
                        update.view.candidates.len() < yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE
                    );
                    received.extend(update.view.candidates);
                }
                EngineResponse::CandidatePage(page) => {
                    assert!(!page.candidates.is_empty());
                    assert!(page.candidates.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                    received.extend(page.candidates);
                }
                EngineResponse::Update(mut update) => {
                    assert_eq!(index + 1, frames.len());
                    assert!(
                        update.view.candidates.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE
                    );
                    received.extend(std::mem::take(&mut update.view.candidates));
                    update.view.candidates = received.clone();
                    terminal = Some(EngineResponse::Update(update));
                }
                EngineResponse::KeyDecision(mut decision) => {
                    assert!(!expects_preview);
                    assert_eq!(index + 1, frames.len());
                    let view = decision.view.as_mut().expect("terminal decision view");
                    assert!(view.candidates.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                    received.extend(std::mem::take(&mut view.candidates));
                    view.candidates = received.clone();
                    terminal = Some(EngineResponse::KeyDecision(decision));
                }
                other => panic!("unexpected candidate frame: {other:?}"),
            }
        }
        assert_eq!(saw_preview, expects_preview);
        assert_eq!(received, candidates);
        assert_eq!(terminal.unwrap(), expected);
    }

    assert_reassembled(
        EngineResponse::Update(UpdateResponse { view: view.clone() }),
        &candidates,
        true,
    );
    assert_reassembled(
        EngineResponse::KeyDecision(KeyDecisionResponse {
            disposition: KeyDisposition::Consume,
            effect: None,
            view: Some(view),
        }),
        &candidates,
        false,
    );
}

#[test]
fn an_engine_candidate_that_cannot_fit_any_frame_fails_before_emitting_pages() {
    let response = EngineResponse::Update(UpdateResponse {
        view: SessionView {
            composing: true,
            preedit_utf16: vec![115, 104, 117],
            cursor_utf16: 3,
            commit_utf16: None,
            end_composition: false,
            candidates_selectable: true,
            candidates: vec![
                CandidateItem {
                    id: 1,
                    ordinal: 1,
                    text: "词".to_owned(),
                    annotation: None,
                },
                CandidateItem {
                    id: 2,
                    ordinal: 2,
                    text: "词".to_owned(),
                    annotation: Some("annotation".repeat(yivacy_ipc::MAX_REQUEST_BYTES)),
                },
            ],
        },
    });
    let frames = encode_response_frames(response).collect::<Vec<_>>();
    assert_eq!(
        frames,
        vec![Err(yivacy_ipc::ProtocolErrorCode::RequestTooLarge)]
    );
}

#[test]
fn candidates_that_only_fit_a_page_precede_an_empty_update() {
    let empty_page = EngineResponse::CandidatePage(yivacy_ipc::engine::CandidatePageResponse {
        candidates: Vec::new(),
    });
    let empty_update = EngineResponse::Update(UpdateResponse {
        view: SessionView {
            composing: true,
            preedit_utf16: vec![115, 104, 117],
            cursor_utf16: 3,
            commit_utf16: None,
            end_composition: false,
            candidates_selectable: true,
            candidates: Vec::new(),
        },
    });
    let row_shell = CandidateItem {
        id: 1,
        ordinal: 1,
        text: String::new(),
        annotation: None,
    };
    let row_overhead = serde_json::to_vec(&row_shell).unwrap().len();
    let page_base = serde_json::to_vec(&empty_page).unwrap().len();
    let update_base = serde_json::to_vec(&empty_update).unwrap().len();
    assert!(update_base > page_base);
    let text = "x".repeat(yivacy_ipc::MAX_REQUEST_BYTES - page_base - row_overhead);
    let candidate = CandidateItem { text, ..row_shell };

    let page = EngineResponse::CandidatePage(yivacy_ipc::engine::CandidatePageResponse {
        candidates: vec![candidate.clone()],
    });
    let mut full_update = empty_update.clone();
    if let EngineResponse::Update(update) = &mut full_update {
        update.view.candidates.push(candidate.clone());
    }
    assert_eq!(
        yivacy_ipc::engine::encode_engine_response(&page)
            .unwrap()
            .len(),
        yivacy_ipc::MAX_REQUEST_BYTES
    );
    assert_eq!(
        yivacy_ipc::engine::encode_engine_response(&full_update),
        Err(yivacy_ipc::ProtocolErrorCode::RequestTooLarge)
    );

    let frames = encode_response_frames(full_update)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(frames.len(), 2);
    assert!(matches!(
        yivacy_ipc::engine::decode_engine_response(&frames[0]).unwrap(),
        EngineResponse::CandidatePage(page) if page.candidates == vec![candidate]
    ));
    assert!(matches!(
        yivacy_ipc::engine::decode_engine_response(&frames[1]).unwrap(),
        EngineResponse::Update(update) if update.view.candidates.is_empty()
    ));
}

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
fn input_interrupt_only_cancels_the_matching_client_and_refresh_id() {
    let control = crate::server::RefreshControl::new(default_key_mappings());
    let client_a_old = control.register("client-a", 41);
    let client_a_current = control.register("client-a", 42);
    let client_b = control.register("client-b", 41);

    let stale = control.interrupt(InputInterruptRequest {
        composing: true,
        client_id: "client-a".to_owned(),
        refresh_id: 41,
        stroke: text_key('a'),
        phase: KeyEventPhase::Down,
        input_mode: InputMode::Chinese,
    });
    assert!(stale.invalidates_refresh);
    assert!(!stale.cancellation_requested);
    assert!(client_a_old.load(Ordering::Acquire));
    assert!(!client_a_current.load(Ordering::Acquire));

    let other_client = control.interrupt(InputInterruptRequest {
        composing: true,
        client_id: "client-b".to_owned(),
        refresh_id: 41,
        stroke: text_key('b'),
        phase: KeyEventPhase::Down,
        input_mode: InputMode::Chinese,
    });
    assert!(other_client.cancellation_requested);
    assert!(client_b.load(Ordering::Acquire));

    let current = control.interrupt(InputInterruptRequest {
        composing: true,
        client_id: "client-a".to_owned(),
        refresh_id: 42,
        stroke: text_key('c'),
        phase: KeyEventPhase::Down,
        input_mode: InputMode::Chinese,
    });
    assert!(current.cancellation_requested);
    assert!(client_a_current.load(Ordering::Acquire));
}

#[test]
fn input_interrupt_before_register_is_retained_for_that_refresh() {
    let control = crate::server::RefreshControl::new(default_key_mappings());
    let previous = control.register("client-a", 41);
    let response = control.interrupt(InputInterruptRequest {
        composing: true,
        client_id: "client-a".to_owned(),
        refresh_id: 42,
        stroke: text_key('a'),
        phase: KeyEventPhase::Down,
        input_mode: InputMode::Chinese,
    });
    assert!(response.invalidates_refresh);
    assert!(response.cancellation_requested);
    assert!(previous.load(Ordering::Acquire));

    let token = control.register("client-a", 42);
    assert!(token.load(Ordering::Acquire));
    let repeated = control.register("client-a", 42);
    assert!(Arc::ptr_eq(&token, &repeated));
    assert!(repeated.load(Ordering::Acquire));
}

#[test]
fn stale_interrupt_and_register_cannot_replace_a_newer_refresh() {
    let control = crate::server::RefreshControl::new(default_key_mappings());
    let current = control.register("client-a", 43);

    let stale_interrupt = control.interrupt(InputInterruptRequest {
        composing: true,
        client_id: "client-a".to_owned(),
        refresh_id: 42,
        stroke: text_key('a'),
        phase: KeyEventPhase::Down,
        input_mode: InputMode::Chinese,
    });
    assert!(stale_interrupt.invalidates_refresh);
    assert!(!stale_interrupt.cancellation_requested);
    assert!(!current.load(Ordering::Acquire));

    let stale_register = control.register("client-a", 42);
    assert!(stale_register.load(Ordering::Acquire));
    assert!(!current.load(Ordering::Acquire));

    control.finish("client-a", 42);
    assert!(!current.load(Ordering::Acquire));
    let same_current = control.register("client-a", 43);
    assert!(Arc::ptr_eq(&current, &same_current));
}

#[test]
fn candidate_dependent_and_host_keys_do_not_cancel_candidate_refreshes() {
    let control = crate::server::RefreshControl::new(Vec::new());
    for (index, virtual_key) in [0x25, 0x0d, 0x31, 0x26].into_iter().enumerate() {
        let client_id = format!("client-{index}");
        let token = control.register(&client_id, 1);
        let response = control.interrupt(InputInterruptRequest {
            composing: true,
            client_id,
            refresh_id: 1,
            stroke: KeyStrokeView {
                virtual_key,
                modifiers: KeyModifiers(0),
                ..KeyStrokeView::default()
            },
            phase: KeyEventPhase::Down,
            input_mode: InputMode::Chinese,
        });
        assert!(!response.invalidates_refresh);
        assert!(!response.cancellation_requested);
        assert!(!token.load(Ordering::Acquire));
    }
}

#[test]
fn unmapped_keys_do_not_interrupt_refresh() {
    let control = crate::server::RefreshControl::new(Vec::new());
    let token = control.register("unmapped", 1);
    let response = control.interrupt(InputInterruptRequest {
        composing: true,
        client_id: "unmapped".to_owned(),
        refresh_id: 1,
        stroke: text_key('a'),
        phase: KeyEventPhase::Down,
        input_mode: InputMode::Chinese,
    });
    assert!(!response.invalidates_refresh);
    assert!(!response.cancellation_requested);
    assert!(!token.load(Ordering::Acquire));
}

#[test]
fn mapped_composition_edits_invalidate_refresh_only_on_key_down() {
    let control = crate::server::RefreshControl::new(default_key_mappings());
    for (index, virtual_key) in [0x08, 0x2e, 0x1b].into_iter().enumerate() {
        for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
            let client_id = format!("client-{index}-{phase:?}");
            let token = control.register(&client_id, 1);
            let response = control.interrupt(InputInterruptRequest {
                composing: true,
                client_id,
                refresh_id: 1,
                stroke: KeyStrokeView {
                    virtual_key,
                    modifiers: KeyModifiers(0),
                    ..KeyStrokeView::default()
                },
                phase,
                input_mode: InputMode::Chinese,
            });
            assert_eq!(response.invalidates_refresh, phase == KeyEventPhase::Down);
            assert_eq!(
                response.cancellation_requested,
                phase == KeyEventPhase::Down
            );
            assert_eq!(token.load(Ordering::Acquire), phase == KeyEventPhase::Down);
        }
    }
}

#[test]
fn mapped_refresh_invalidations_follow_output_and_trigger_phase() {
    let mapping = |virtual_key, trigger, output| ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger,
        output,
    };
    let mappings = vec![
        mapping(
            u16::from(b'X'),
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::InsertCode {
                text: "shu".to_owned(),
            },
        ),
        mapping(
            0x08,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::Backspace,
        ),
        mapping(0x2e, ConfigKeyMappingTrigger::Down, ConfigKeyOutput::Delete),
        mapping(
            0x25,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::MoveCursor { delta: -1 },
        ),
        mapping(0x1b, ConfigKeyMappingTrigger::Down, ConfigKeyOutput::Cancel),
        mapping(
            u16::from(b'T'),
            ConfigKeyMappingTrigger::Tap,
            ConfigKeyOutput::InsertCode {
                text: "ni".to_owned(),
            },
        ),
        mapping(
            u16::from(b'C'),
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::Commit,
        ),
        mapping(
            u16::from(b'S'),
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::SelectCandidate,
        ),
        mapping(
            u16::from(b'N'),
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::Navigate {
                nav: ConfigCandidateNav::Move { delta: 1 },
            },
        ),
        mapping(
            u16::from(b'A'),
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::CommitText {
                text: "a".to_owned(),
            },
        ),
    ];
    let control = crate::server::RefreshControl::new(mappings);
    let cases = [
        (u16::from(b'X'), KeyEventPhase::Down, true),
        (0x08, KeyEventPhase::Down, true),
        (0x2e, KeyEventPhase::Down, true),
        (0x25, KeyEventPhase::Down, true),
        (0x1b, KeyEventPhase::Down, true),
        (u16::from(b'T'), KeyEventPhase::Down, false),
        (u16::from(b'T'), KeyEventPhase::Up, true),
        (u16::from(b'C'), KeyEventPhase::Down, false),
        (u16::from(b'S'), KeyEventPhase::Down, false),
        (u16::from(b'N'), KeyEventPhase::Down, false),
        // An explicit mapping overrides the default alphabetic insertion rule.
        (u16::from(b'A'), KeyEventPhase::Down, false),
    ];
    for (index, (virtual_key, phase, expected)) in cases.into_iter().enumerate() {
        let client_id = format!("mapped-{index}");
        let token = control.register(&client_id, 8);
        let response = control.interrupt(InputInterruptRequest {
            composing: true,
            client_id,
            refresh_id: 8,
            stroke: KeyStrokeView {
                virtual_key,
                modifiers: KeyModifiers(0),
                ..KeyStrokeView::default()
            },
            phase,
            input_mode: InputMode::Chinese,
        });
        assert_eq!(response.invalidates_refresh, expected);
        assert_eq!(response.cancellation_requested, expected);
        assert_eq!(token.load(Ordering::Acquire), expected);
    }
}

fn text_key(character: char) -> KeyStrokeView {
    KeyStrokeView {
        virtual_key: u16::from(character.to_ascii_uppercase() as u8),
        unicode: Some(character),
        ..KeyStrokeView::default()
    }
}

#[test]
fn apostrophe_refresh_interrupts_follow_the_composition_condition() {
    let key_mappings = yivacy_host::default_runtime_config()
        .unwrap()
        .key_mappings
        .iter()
        .map(super::engine_host::wire_key_mapping)
        .collect();
    let control = crate::server::RefreshControl::new(key_mappings);
    for composing in [false, true] {
        for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
            let client_id = format!("apostrophe-{composing}-{phase:?}");
            let token = control.register(&client_id, 9);
            let response = control.interrupt(InputInterruptRequest {
                client_id,
                refresh_id: 9,
                stroke: KeyStrokeView {
                    virtual_key: 0xde,
                    unicode: Some('\''),
                    ..KeyStrokeView::default()
                },
                phase,
                input_mode: InputMode::Chinese,
                composing,
            });
            let expected = composing && phase == KeyEventPhase::Down;
            assert_eq!(response.invalidates_refresh, expected);
            assert_eq!(response.cancellation_requested, expected);
            assert_eq!(token.load(Ordering::Acquire), expected);
        }
    }
}

#[cfg(windows)]
mod connection_read_tests {
    use super::super::{serve_connection, HostMessage, Logger, RefreshControl};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::{Duration, Instant};
    use yivacy_ipc::engine::{
        decode_engine_response, encode_engine_request, EngineRequest, EngineResponse,
        InputInterruptRequest, InputMode, KeyEventPhase, KeyStrokeView,
    };
    use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream};

    static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

    fn pipe_pair() -> (PipeStream, PipeStream) {
        let name = format!(
            r"\\.\pipe\YivacyServer.ConnectionRead.{}.{}",
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        );
        let server_name = name.clone();
        let accept = thread::spawn(move || PipeStream::server(&server_name, true).unwrap());
        let client = PipeStream::connect(&name, Duration::from_secs(2)).unwrap();
        let server = accept.join().unwrap();
        (server, client)
    }

    fn send_interrupt(stream: &mut PipeStream) {
        let request = EngineRequest::InputInterrupt(InputInterruptRequest {
            client_id: "connection-read-test".to_owned(),
            refresh_id: 1,
            stroke: KeyStrokeView::default(),
            phase: KeyEventPhase::Down,
            input_mode: InputMode::Chinese,
            composing: false,
        });
        let frame = encode_engine_request(&request).unwrap();
        write_frame_timeout(stream, &frame, Duration::from_secs(1)).unwrap();
        let response = read_frame_timeout(stream, Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert!(matches!(
            decode_engine_response(&response).unwrap(),
            EngineResponse::InputInterrupt(_)
        ));
    }

    fn start_connection(
        stream: PipeStream,
        connection: u64,
        frame_timeout: Duration,
    ) -> (thread::JoinHandle<()>, mpsc::Receiver<HostMessage>) {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            serve_connection(
                yivacy_host::ServerParameters {
                    frame_timeout_ms: frame_timeout.as_millis() as u64,
                    ..Default::default()
                },
                stream,
                connection,
                tx,
                Logger::new(None, "error"),
                Arc::new(RefreshControl::new(Vec::new())),
            );
        });
        (worker, rx)
    }

    #[test]
    fn first_input_interrupt_switches_the_connection_to_idle_frame_reads() {
        let (server, mut client) = pipe_pair();
        let (worker, host_messages) = start_connection(server, 41, Duration::from_millis(120));

        send_interrupt(&mut client);
        thread::sleep(Duration::from_millis(200));
        send_interrupt(&mut client);

        drop(client);
        worker.join().unwrap();
        assert!(matches!(
            host_messages.recv_timeout(Duration::from_secs(1)),
            Ok(HostMessage::Disconnect { connection: 41 })
        ));
    }

    #[test]
    fn connection_still_requires_its_first_frame_within_the_timeout() {
        let (server, _client) = pipe_pair();
        let started = Instant::now();
        let (worker, host_messages) = start_connection(server, 42, Duration::from_millis(120));

        assert!(matches!(
            host_messages.recv_timeout(Duration::from_secs(1)),
            Ok(HostMessage::Disconnect { connection: 42 })
        ));
        worker.join().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(80));
    }
}

#[test]
fn standalone_engine_configuration_validation_is_read_only() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-invalid-engine-config-{}.json",
        std::process::id()
    ));
    let bytes = br#"{"decoder":{"beam_width":"wide"}}"#;
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(
        crate::validate_engine_config_arguments(&[path.to_string_lossy().into_owned()]),
        std::process::ExitCode::from(2)
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let _ = std::fs::remove_file(path);
}

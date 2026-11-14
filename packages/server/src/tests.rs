macro_rules! tests {
    (server) => {
use super::{encode_response_frames, log_level_value, LogSeverity, Logger};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_ipc::engine::{
    CandidateUpdateKind, EngineResponse, KeyDecisionResponse, KeyDisposition, SessionView,
    UpdateResponse,
};
use yivacy_ipc::CandidateItem;

static NEXT_LOG: AtomicU64 = AtomicU64::new(1);

#[test]
fn engine_response_frames_keep_each_candidate_frame_below_the_limit() {
    let candidates = (1..=5_422)
        .map(|id| CandidateItem {
            id,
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
            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
            candidates_selectable: true,
            candidate_update: CandidateUpdateKind::Replace,
            candidates,
        },
    }))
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
        matches!(&decoded[0], EngineResponse::CandidatePreview(update)
            if update.view.candidate_update == CandidateUpdateKind::Replace
                && update.view.candidates.len() == 64)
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
    assert_eq!(update.view.candidate_update, CandidateUpdateKind::Append);
}

#[test]
fn engine_response_frames_page_by_item_count_and_reassemble_in_order() {
    let candidates = (1..=130)
        .map(|id| CandidateItem {
            id,
            text: format!("候选词{id:04}"),
            annotation: Some("annotation".to_owned()),
        })
        .collect::<Vec<_>>();
    let view = SessionView {
        composing: true,
        preedit_utf16: vec![115, 104, 117],
        cursor_utf16: 3,
        commit_utf16: None,
        end_composition: false,
        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
        candidates_selectable: true,
        candidate_update: CandidateUpdateKind::Replace,
        candidates: candidates.clone(),
    };

    let frames = encode_response_frames(EngineResponse::Update(UpdateResponse { view })).unwrap();

    assert_eq!(frames.len(), 3);
    assert!(frames
        .iter()
        .all(|frame| frame.len() <= yivacy_ipc::MAX_REQUEST_BYTES));
    let mut received = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        match yivacy_ipc::engine::decode_engine_response(frame).unwrap() {
            EngineResponse::CandidatePreview(update) => {
                assert_eq!(index, 0);
                assert_eq!(update.view.candidate_update, CandidateUpdateKind::Replace);
                assert_eq!(update.view.candidates.len(), 64);
                received.extend(update.view.candidates);
            }
            EngineResponse::CandidatePage(page) => {
                assert_eq!(index, 1);
                assert_eq!(page.candidates.len(), 64);
                received.extend(page.candidates);
            }
            EngineResponse::Update(mut update) => {
                assert_eq!(index + 1, frames.len());
                assert_eq!(update.view.candidate_update, CandidateUpdateKind::Append);
                assert_eq!(update.view.candidates.len(), 2);
                received.extend(std::mem::take(&mut update.view.candidates));
            }
            other => panic!("unexpected candidate frame: {other:?}"),
        }
    }
    assert_eq!(received, candidates);
}

#[test]
fn nonpreview_key_decision_pages_keep_replace_on_the_terminal_view() {
    let candidates = (1..=130)
        .map(|id| CandidateItem {
            id,
            text: format!("候选词{id:04}"),
            annotation: None,
        })
        .collect::<Vec<_>>();
    let frames = encode_response_frames(EngineResponse::KeyDecision(KeyDecisionResponse {
        disposition: KeyDisposition::Consume,
        effect: None,
        view: Some(SessionView {
            composing: true,
            preedit_utf16: vec![115, 104, 117],
            cursor_utf16: 3,
            commit_utf16: None,
            end_composition: false,
            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
            candidates_selectable: false,
            candidate_update: CandidateUpdateKind::Replace,
            candidates,
        }),
    }))
    .unwrap();

    assert_eq!(frames.len(), 3);
    let first = yivacy_ipc::engine::decode_engine_response(&frames[0]).unwrap();
    let second = yivacy_ipc::engine::decode_engine_response(&frames[1]).unwrap();
    let terminal = yivacy_ipc::engine::decode_engine_response(&frames[2]).unwrap();
    assert!(matches!(first, EngineResponse::CandidatePage(page) if page.candidates.len() == 64));
    assert!(matches!(second, EngineResponse::CandidatePage(page) if page.candidates.len() == 64));
    assert!(matches!(&terminal, EngineResponse::KeyDecision(decision)
        if decision.view.as_ref().is_some_and(|view|
            view.candidate_update == CandidateUpdateKind::Replace
                && view.candidates.len() == 2)));
}

#[test]
fn a_single_response_over_the_frame_limit_is_rejected() {
    let response = EngineResponse::Update(UpdateResponse {
        view: SessionView {
            composing: true,
            preedit_utf16: vec![115, 104, 117],
            cursor_utf16: 3,
            commit_utf16: None,
            end_composition: false,
            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
            candidates_selectable: true,
            candidate_update: CandidateUpdateKind::Replace,
            candidates: vec![CandidateItem {
                id: 1,
                text: "词".to_owned(),
                annotation: Some("a".repeat(yivacy_ipc::MAX_REQUEST_BYTES)),
            }],
        },
    });
    assert_eq!(
        encode_response_frames(response),
        Err(yivacy_ipc::ProtocolErrorCode::RequestTooLarge)
    );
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
fn logger_uses_the_configured_level() {
    for (level, expected) in [("info", 2), ("debug", 3), ("error", 0)] {
        let logger = Logger::new(None, level);
        assert_eq!(logger.max_level, expected);
        assert_eq!(logger.clone().max_level, expected);
    }
}

#[cfg(windows)]
mod connection_read_tests {
    use super::super::engine_host::HostWork;
    use super::super::{
        disconnect_closed_query_owners, run_host, serve_connection, EngineHost, HostMessage,
        HostOptions, HostReply, Logger,
    };
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::{Duration, Instant};
    use yivacy_ipc::engine::{
        decode_engine_response, encode_engine_request, AttachRequest, EditAction, EditRequest,
        EngineRequest, EngineResponse, HelloRequest, HelloResponse, InputMode, KeyContext,
        KeyDisposition, KeyEventPhase, KeyRouteRequest, KeyStrokeView,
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

    /// Queues one host request and returns the receiver its reply arrives on.
    fn host_request(
        host_tx: &mpsc::Sender<HostMessage>,
        stream: &PipeStream,
        connection: u64,
        process_id: u32,
        request: EngineRequest,
        refresh_cancellation: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> mpsc::Receiver<EngineResponse> {
        let (sender, receiver) = mpsc::channel();
        host_tx
            .send(HostMessage::Request {
                connection,
                request,
                refresh_cancellation,
                reply: HostReply {
                    sender,
                    stream: stream.clone(),
                    process_id,
                },
                shutdown_written: None,
            })
            .unwrap();
        receiver
    }

    fn host_with_mapping(
        label: &str,
        mapping: yivacy_engine::ConfigKeyMapping,
    ) -> (EngineHost, std::path::PathBuf, String) {
        let root = std::env::temp_dir().join(format!(
            "yivacy-query-owner-{label}-{}-{}",
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let image_path = root.join("dictionary.bin");
        let dictionary = yivacy_engine::MemoryDictionary::new([
            yivacy_engine::DictionaryEntry::from_syllables("书", ["shu"], 100),
            yivacy_engine::DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
            yivacy_engine::DictionaryEntry::from_syllables("你", ["ni"], 100),
        ]);
        yivacy_host::files::write_atomic(&image_path, dictionary.to_image_bytes()).unwrap();
        let mut parameters = yivacy_engine::EngineParameters::default();
        parameters.learning.enabled = false;
        let client_id = format!("query-owner-{label}");
        let mut host = EngineHost::open(HostOptions {
            dictionary: Some(image_path),
            parameters: Arc::new(parameters),
            key_mappings: vec![mapping],
            ..HostOptions::new(root.join("data"))
        })
        .unwrap();
        assert!(matches!(
            host.handle(
                1,
                EngineRequest::Hello(HelloRequest {
                    client_id: client_id.clone(),
                }),
            ),
            EngineResponse::Hello(_)
        ));
        assert!(matches!(
            host.handle(1, EngineRequest::Attach(AttachRequest {})),
            EngineResponse::Update(_)
        ));
        (host, root, client_id)
    }

    #[test]
    fn online_merge_keeps_host_responsive_and_publishes_before_acknowledgement() {
        let root = std::env::temp_dir().join(format!("yivacy-online-merge-{}-{}", std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&root).unwrap();
        let data_root = yivacy_host::DataRoot::from_path(&root).unwrap();
        data_root.ensure_layout().unwrap();
        let dictionary = yivacy_engine::MemoryDictionary::new(std::iter::empty());
        yivacy_host::files::write_atomic(&data_root.dictionary_cache(), dictionary.to_image_bytes()).unwrap();
        let database = root.join("user.db");
        let input = root.join("backup.json");
        let entries = (0..5000).map(|index| serde_json::json!({
            "layer": "frequency", "code": format!("code{index}"), "text": format!("word{index}"), "reading": [],
            "frequency": 5, "effective_frequency": 5.0, "last_sequence": 1000, "source": "dictionary",
        })).collect::<Vec<_>>();
        std::fs::write(&input, serde_json::to_vec(&serde_json::json!({ "event_sequence": 1000, "entries": entries, "context_unigrams": [], "context_bigrams": [] })).unwrap()).unwrap();
        let mut host = EngineHost::open(HostOptions::new(root.clone())).unwrap();
        host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "merge-test".into() }));
        let merge = yivacy_ipc::engine::UserDataMergeRequest { database_path: database.to_string_lossy().into_owned(), input_path: input.to_string_lossy().into_owned() };
        let mut wrong = merge.clone(); wrong.database_path = root.join("other.db").to_string_lossy().into_owned();
        assert!(host.prepare_merge_for_test(1, &wrong).is_err());
        let learning = host.prepare_merge_for_test(1, &merge).unwrap();
        let (pipe, _client) = pipe_pair();
        let (host_tx, host_rx) = mpsc::channel();
        let completion = host_tx.clone();
        let host_thread = thread::spawn(move || run_host(yivacy_host::ServerParameters::default(), host, host_rx, Logger::new(None, "error"), completion));
        let send = |request| host_request(&host_tx, &pipe, 1, std::process::id(), request, None);
        let merged = send(EngineRequest::UserDataMerge(merge));
        let status = send(EngineRequest::Status);
        let management = send(EngineRequest::UserDictionaryClear(yivacy_ipc::engine::UserDictionaryClearRequest { scope: yivacy_ipc::engine::UserDictionaryClearScope::All }));
        assert!(matches!(status.recv_timeout(Duration::from_secs(2)).unwrap(), EngineResponse::Status(_)));
        assert!(matches!(management.recv_timeout(Duration::from_secs(2)).unwrap(), EngineResponse::Error(error) if error.code == yivacy_ipc::engine::error_code::MAINTENANCE_BUSY));
        for _ in 0..20 {
            assert!(yivacy_engine::LearningSink::record(learning.as_ref(), yivacy_engine::LearningEvent { code: "shu".into(), text: "书".into(), source: yivacy_engine::CandidateSource::Dictionary, token_path: vec![], selection_signals: vec![], permanent: false }));
        }
        let response = merged.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(response, EngineResponse::UserDataMerged(report) if report.frequency.added == 5000));
        learning.flush().unwrap();
        let bytes = learning.export_json().unwrap();
        let export: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(export["event_sequence"], 20);
        assert_eq!(export["entries"].as_array().unwrap().len(), 5001);
        let repeated = learning.merge_json(&bytes).unwrap();
        assert_eq!(repeated.frequency.added, 0);
        assert_eq!(repeated.frequency.updated, 0);
        drop(learning);
        assert!(matches!(send(EngineRequest::Shutdown).recv_timeout(Duration::from_secs(3)).unwrap(), EngineResponse::Shutdown));
        assert!(host_thread.join().unwrap());
        let reopened = yivacy_engine::LearningStore::open(&database).unwrap();
        assert!(reopened.export_json().unwrap() == bytes, "restart must preserve the complete exported state");
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn mapping(
        virtual_key: u16,
        output: yivacy_engine::ConfigKeyOutput,
    ) -> yivacy_engine::ConfigKeyMapping {
        yivacy_engine::ConfigKeyMapping {
            key: yivacy_engine::ConfigKeyPattern {
                when_composing: Some(true),
                virtual_key,
                scan_code: None,
                extended: None,
                unicode: None,
                modifiers: yivacy_engine::ConfigKeyModifiers(0),
                input_mode: Some(yivacy_engine::ConfigInputMode::Chinese),
            },
            trigger: yivacy_engine::ConfigKeyMappingTrigger::Down,
            output,
        }
    }

    fn edit_code(host: &mut EngineHost, code: &str) {
        for character in code.chars() {
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::Edit(EditRequest {
                        action: EditAction::Key(KeyStrokeView::text(character)),
                    }),
                ),
                EngineResponse::Update(_)
            ));
        }
    }

    fn route(
        virtual_key: u16,
        unicode: Option<char>,
        viewport: Option<yivacy_ipc::engine::KeyCandidateViewport>,
    ) -> KeyRouteRequest {
        KeyRouteRequest {
            stroke: KeyStrokeView {
                virtual_key,
                unicode,
                ..KeyStrokeView::default()
            },
            phase: KeyEventPhase::Down,
            context: KeyContext {
                input_mode: InputMode::Chinese,
                viewport,
                navigation_pending: false,
            },
        }
    }

    fn greet(stream: &mut PipeStream, host_messages: &mpsc::Receiver<HostMessage>) {
        let request = EngineRequest::Hello(HelloRequest {
            client_id: "connection-read-test".to_owned(),
        });
        let frame = encode_engine_request(&request).unwrap();
        write_frame_timeout(stream, &frame, Duration::from_secs(1)).unwrap();
        let message = host_messages.recv_timeout(Duration::from_secs(1)).unwrap();
        let HostMessage::Request {
            request: EngineRequest::Hello(_),
            reply,
            ..
        } = message
        else {
            panic!("expected hello request")
        };
        reply
            .send(EngineResponse::Hello(HelloResponse { started_ms: 1 }))
            .unwrap();
        let response = read_frame_timeout(stream, Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert!(matches!(
            decode_engine_response(&response).unwrap(),
            EngineResponse::Hello(_)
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
            );
        });
        (worker, rx)
    }

    #[test]
    fn greeted_connection_waits_for_later_frames_after_the_idle_timeout() {
        let (server, mut client) = pipe_pair();
        let (worker, host_messages) = start_connection(server, 41, Duration::from_millis(120));

        greet(&mut client, &host_messages);
        thread::sleep(Duration::from_millis(200));
        greet(&mut client, &host_messages);
        thread::sleep(Duration::from_millis(200));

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

    #[test]
    fn pending_route_owner_close_discards_a_prepared_query_before_apply() {
        let (mut host, root, _) = host_with_mapping(
            "closed-route",
            mapping(0x20, yivacy_engine::ConfigKeyOutput::SelectCandidate),
        );
        edit_code(&mut host, "shu");
        let route = route(0x20, Some(' '), None);
        let mut step = host.handle_request(
            1,
            1,
            std::process::id(),
            EngineRequest::RouteKeyEvent(route),
            None,
        );
        assert!(step.replies.is_empty());
        let HostWork::Query {
            owner,
            query_id,
            reply_to,
            query,
        } = step.work.pop().unwrap()
        else {
            panic!("expected key candidate query");
        };
        assert!(reply_to.is_none());
        let result = query.run();

        let (pipe, client_pipe) = pipe_pair();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let pending_replies = HashMap::from([(
            1,
            (
                1,
                HostReply {
                    sender: reply_tx,
                    stream: pipe.clone(),
                    process_id: std::process::id(),
                },
            ),
        )]);
        drop(client_pipe);
        assert!(!pending_replies[&1].1.is_connected());

        let disconnect_step = disconnect_closed_query_owners(&mut host, owner, &pending_replies);
        assert!(matches!(
            disconnect_step.replies.as_slice(),
            [(1, EngineResponse::Error(error))]
                if error.code == yivacy_ipc::engine::error_code::NO_ACTIVE_SESSION
        ));
        assert_eq!(host.status().session_count, 0);

        let finish_step = host.finish_query(owner, query_id, reply_to, result);
        assert!(finish_step.replies.is_empty());
        assert!(finish_step.work.is_empty());
        assert_eq!(host.status().session_count, 0);
        drop(host);
        drop(pipe);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disconnected_commit_suffix_owner_is_removed_before_suffix_query_finishes() {
        let (mut host, root, _) = host_with_mapping(
            "closed-suffix",
            mapping(
                0xbc,
                yivacy_engine::ConfigKeyOutput::CommitTextAfterComposition {
                    text: "，".to_owned(),
                },
            ),
        );
        edit_code(&mut host, "womenni");
        let EngineResponse::Update(initial) =
            host.handle(1, EngineRequest::RefreshCandidates { refresh_id: 1 })
        else {
            panic!("initial candidate query completes");
        };
        let prefix = initial
            .view
            .candidates
            .iter()
            .find(|candidate| candidate.text == "我们")
            .expect("prefix candidate")
            .id;
        let route = route(
            0xbc,
            Some(','),
            Some(yivacy_ipc::engine::KeyCandidateViewport {
                visible_ids: vec![prefix],
                selected_id: Some(prefix),
            }),
        );
        let mut step = host.handle_request(
            1,
            1,
            std::process::id(),
            EngineRequest::RouteKeyEvent(route),
            None,
        );
        assert!(step.replies.is_empty());
        let HostWork::Query {
            owner,
            query_id,
            reply_to,
            query,
        } = step.work.pop().unwrap()
        else {
            panic!("mapped suffix begins a deferred candidate query");
        };
        assert!(reply_to.is_none());
        let result = query.run();

        let (pipe, client_pipe) = pipe_pair();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let pending_replies = HashMap::from([(
            1,
            (
                1,
                HostReply {
                    sender: reply_tx,
                    stream: pipe.clone(),
                    process_id: std::process::id(),
                },
            ),
        )]);
        drop(client_pipe);
        assert!(!pending_replies[&1].1.is_connected());

        let disconnect_step = disconnect_closed_query_owners(&mut host, owner, &pending_replies);
        assert!(matches!(
            disconnect_step.replies.as_slice(),
            [(1, EngineResponse::Error(error))]
                if error.code == yivacy_ipc::engine::error_code::NO_ACTIVE_SESSION
        ));
        assert_eq!(host.status().session_count, 0);

        let finish_step = host.finish_query(owner, query_id, reply_to, result);
        assert!(finish_step.replies.is_empty());
        assert!(finish_step.work.is_empty());
        assert_eq!(host.status().session_count, 0);
        drop(host);
        drop(pipe);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn foreground_key_queries_survive_late_background_queries() {
        use yivacy_engine::{ConfigKeyMappingTrigger, ConfigKeyOutput};

        for (trigger, suffix) in [
            (ConfigKeyMappingTrigger::Down, false),
            (ConfigKeyMappingTrigger::Tap, false),
            (ConfigKeyMappingTrigger::Down, true),
        ] {
            let (key, character, output, code, expected) = if suffix {
                (0xbc, ',', ConfigKeyOutput::CommitTextAfterComposition { text: "，".into() }, "womenni", "我们你，")
            } else {
                (0x20, ' ', ConfigKeyOutput::SelectCandidate, "shu", "书")
            };
            let mut key_mapping = mapping(key, output);
            key_mapping.trigger = trigger;
            let (mut host, root, client_id) = host_with_mapping(
                "key-replay",
                key_mapping,
            );
            edit_code(&mut host, code);
            let viewport = if suffix {
                let EngineResponse::Update(initial) = host.handle(1, EngineRequest::RefreshCandidates { refresh_id: 1 }) else {
                    panic!("initial candidate query completes");
                };
                let prefix = initial.view.candidates.iter().find(|item| item.text == "我们").unwrap().id;
                Some(yivacy_ipc::engine::KeyCandidateViewport {
                    visible_ids: vec![prefix],
                    selected_id: Some(prefix),
                })
            } else {
                None
            };
            let mut route = route(key, Some(character), viewport);
            if trigger == ConfigKeyMappingTrigger::Tap {
                let response = host.handle(1, EngineRequest::RouteKeyEvent(route.clone()));
                assert!(matches!(response, EngineResponse::KeyDecision(_)));
                route.phase = KeyEventPhase::Up;
            }

            let (pipe, _client_pipe) = pipe_pair();
            let (host_tx, host_rx) = mpsc::channel();
            let (completion_tx, completion_rx) = mpsc::channel();
            let driver = thread::spawn(move || {
                let send = |connection, request, refresh_cancellation| {
                    host_request(&host_tx, &pipe, connection, std::process::id(), request, refresh_cancellation)
                };
                let key_rx = send(1, EngineRequest::RouteKeyEvent(route), None);
                // Queue the sideband query ahead of the key's completion.
                let completion = completion_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                let background_rx = send(
                    2,
                    EngineRequest::QueryCandidates { client_id, refresh_id: 1 },
                    Some(Arc::new(std::sync::atomic::AtomicBool::new(false))),
                );
                host_tx.send(completion).unwrap();
                let key_response = key_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                let background_response = background_rx.try_recv().ok();
                let shutdown_rx = send(1, EngineRequest::Shutdown, None);
                let shutdown_response = shutdown_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                (key_response, background_response, shutdown_response)
            });

            assert!(run_host(
                yivacy_host::ServerParameters::default(),
                host,
                host_rx,
                Logger::new(None, "error"),
                completion_tx,
            ));
            let (key_response, background_response, shutdown_response) = driver.join().unwrap();
            let EngineResponse::KeyDecision(decision) = key_response else {
                panic!("the deferred key is replayed");
            };
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(
                decision.view.and_then(|view| view.commit_utf16),
                Some(expected.encode_utf16().collect())
            );
            assert!(matches!(
                background_response,
                Some(EngineResponse::Update(update))
                    if update.view.candidate_update == yivacy_ipc::engine::CandidateUpdateKind::Keep
                        && !update.view.candidates_selectable
                        && update.view.commit_utf16.is_none()
            ));
            assert!(matches!(shutdown_response, EngineResponse::Shutdown));
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn background_queries_respect_session_ownership_and_refresh_order() {
        let (mut host, root, client_id) = host_with_mapping(
            "foreign-query",
            mapping(0x20, yivacy_engine::ConfigKeyOutput::SelectCandidate),
        );
        edit_code(&mut host, "shu");
        let process_id = std::process::id();
        let (pipe, _client) = pipe_pair();
        let (host_tx, host_rx) = mpsc::channel();
        let (completion_tx, completion_rx) = mpsc::channel();
        let driver = thread::spawn(move || {
            let send = |connection, process_id, request, refresh_cancellation| {
                host_request(&host_tx, &pipe, connection, process_id, request, refresh_cancellation)
            };
            let query = |refresh_id| EngineRequest::QueryCandidates {
                client_id: client_id.clone(),
                refresh_id,
            };
            let receive = |receiver: mpsc::Receiver<EngineResponse>| {
                receiver.recv_timeout(Duration::from_secs(3)).unwrap()
            };
            let token = Arc::default();
            let authorized = send(2, process_id, query(2), Some(Arc::clone(&token)));
            let completion = completion_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let foreign = receive(send(3, process_id ^ 1, query(3), Some(Arc::default())));
            assert!(matches!(
                foreign,
                EngineResponse::Error(error) if error.code == yivacy_ipc::engine::error_code::NO_ACTIVE_SESSION
            ));
            host_tx.send(HostMessage::Disconnect { connection: 3 }).unwrap();
            let stale = receive(send(4, process_id, query(1), Some(Arc::default())));
            assert!(matches!(
                stale,
                EngineResponse::Update(update) if update.view.candidate_update == yivacy_ipc::engine::CandidateUpdateKind::Keep
            ));
            assert!(!token.load(Ordering::Acquire));
            host_tx.send(completion).unwrap();
            assert!(matches!(
                receive(authorized),
                EngineResponse::Update(update) if update.view.preedit_utf16 == "shu".encode_utf16().collect::<Vec<_>>()
            ));

            let token = Arc::default();
            let authorized = send(2, process_id, query(4), Some(Arc::clone(&token)));
            let completion = completion_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let hello = EngineRequest::Hello(HelloRequest { client_id: client_id.clone() });
            assert!(matches!(receive(send(5, process_id ^ 1, hello, None)), EngineResponse::Hello(_)));
            let attach = EngineRequest::Attach(AttachRequest {});
            assert!(matches!(receive(send(5, process_id ^ 1, attach, None)), EngineResponse::Update(_)));
            assert!(token.load(Ordering::Acquire));
            host_tx.send(completion).unwrap();
            assert!(matches!(
                receive(authorized),
                EngineResponse::Error(error) if error.code == yivacy_ipc::engine::error_code::NO_ACTIVE_SESSION
            ));

            assert!(matches!(
                receive(send(1, process_id, EngineRequest::Shutdown, None)),
                EngineResponse::Shutdown
            ));
        });
        assert!(run_host(
            yivacy_host::ServerParameters::default(),
            host,
            host_rx,
            Logger::new(None, "error"),
            completion_tx,
        ));
        driver.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn query_reply_timeout_cancels_its_request_token() {
        let (server, mut client) = pipe_pair();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            serve_connection(
                yivacy_host::ServerParameters {
                    host_reply_timeout_ms: 80,
                    ..Default::default()
                },
                server,
                43,
                tx,
                Logger::new(None, "error"),
            );
        });
        let bytes = encode_engine_request(&EngineRequest::QueryCandidates {
            client_id: "unhelloed-query".to_owned(),
            refresh_id: 17,
        })
        .unwrap();
        write_frame_timeout(&mut client, &bytes, Duration::from_secs(1)).unwrap();
        let message = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let HostMessage::Request {
            refresh_cancellation: Some(cancellation),
            ..
        } = message
        else {
            panic!("query registration carries its cancellation token");
        };
        assert!(!cancellation.load(Ordering::Acquire));
        drop(client);
        worker.join().unwrap();
        assert!(cancellation.load(Ordering::Acquire));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(HostMessage::Disconnect { connection: 43 })
        ));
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
    };
    (main) => {
        use super::{load_extension_resources, validate_octagram_arguments, EXIT_OCTAGRAM, EXIT_USAGE};
        use std::process::ExitCode;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_GRAM: AtomicU64 = AtomicU64::new(1);

        #[test]
        fn extension_resource_loading_uses_embedded_defaults_and_data_overrides() {
            let root = std::env::temp_dir().join(format!(
                "yivacy-server-emoji-load-{}-{}",
                std::process::id(),
                NEXT_GRAM.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).unwrap();
            let user = root.join("user.json");
            let builtin = serde_json::json!([
                    {"codes":["kaixin"],"emoji":"😊","label":"开心"},
                    {"codes":["kaixin"],"emoji":"😄","label":"快乐"}
                ])
                .to_string();

            let resources = load_extension_resources(&builtin, &user)
                .expect("a missing override should leave the built-in table active");
            let builtin_emoji = resources.emoji_table.lookup("kaixin");
            assert_eq!(
                builtin_emoji
                    .iter()
                    .map(|value| value.emoji.as_str())
                    .collect::<Vec<_>>(),
                vec!["😊", "😄"],
            );

            std::fs::write(
                &user,
                serde_json::json!([{"codes":["kaixin"],"emoji":"🥹","label":"自定义"}])
                    .to_string(),
            )
            .unwrap();
            let overridden = load_extension_resources(&builtin, &user).unwrap();
            let overridden_emoji = overridden.emoji_table.lookup("kaixin");
            assert_eq!(
                overridden_emoji
                    .iter()
                    .map(|value| value.emoji.as_str())
                    .collect::<Vec<_>>(),
                vec!["🥹"],
            );

            std::fs::write(&user, "not json").unwrap();
            assert!(load_extension_resources(&builtin, &user).is_err());

            let engine = yivacy_engine::Engine::with_dictionary(
                yivacy_dict::MemoryDictionary::new(std::iter::empty()),
            )
            .with_extension_resources(resources, yivacy_engine::ExtensionConfig::default());
            let mut session = engine.new_session();
            let snapshot = session
                .handle(yivacy_engine::Action::InsertText("time\\iso".to_owned()))
                .unwrap()
                .snapshot;
            assert_eq!(snapshot.candidates.len(), 1);
            assert_eq!(
                snapshot.candidates[0].source,
                yivacy_engine::CandidateSource::Generated
            );
            assert_eq!(
                snapshot.candidates[0].annotation.as_deref(),
                Some("ISO 8601")
            );
            assert!(snapshot.candidates[0].text.contains('T'));

            let mut num_session = engine.new_session();
            let num_snapshot = num_session
                .handle(yivacy_engine::Action::InsertText(
                    "num\\yiqiansanbaisishiwan".to_owned(),
                ))
                .unwrap()
                .snapshot;
            assert_eq!(num_snapshot.candidates.len(), 1);
            assert_eq!(num_snapshot.candidates[0].text, "壹仟叁佰肆拾万");
            assert_eq!(num_snapshot.candidates[0].annotation.as_deref(), Some("大写"));

            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn octagram_validation_mode_uses_engine_facade_and_rejects_bad_files() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-server-validation-{}-{}.gram",
                std::process::id(),
                NEXT_GRAM.fetch_add(1, Ordering::Relaxed)
            ));
            let mut valid = vec![0u8; 52];
            const FORMAT: &[u8] = b"Rime::Grammar/1.0";
            valid[..FORMAT.len()].copy_from_slice(FORMAT);
            valid[36..40].copy_from_slice(&2u32.to_le_bytes());
            valid[40..44].copy_from_slice(&4i32.to_le_bytes());
            valid[48..52].copy_from_slice(&1u32.to_le_bytes());
            std::fs::write(&path, valid).expect("valid fixture should be written");

            assert_eq!(validate_octagram_arguments(&[path.to_string_lossy().into_owned()]), ExitCode::SUCCESS);
            std::fs::write(&path, b"invalid grammar").expect("invalid fixture should be written");
            assert_eq!(validate_octagram_arguments(&[path.to_string_lossy().into_owned()]), ExitCode::from(EXIT_OCTAGRAM));
            assert_eq!(validate_octagram_arguments(&[]), ExitCode::from(EXIT_USAGE));
            let _ = std::fs::remove_file(path);
        }
    };
}

macro_rules! yivacy_tests {
    (engine_client) => {
        use super::*;
        use std::sync::atomic::AtomicU64;
        use std::sync::mpsc;
        use yivacy_ipc::engine::{
            decode_engine_request_envelope, encode_framed_engine_response_into,
            CandidateUpdateKind, EngineHello, EngineResponse, EngineStatus, InputMode,
            KeyDecisionResponse, KeyDisposition, KeyModifiers, KeyPattern, KeyPreflightConsume,
            KeyPreflightRule, SessionView,
        };
        use yivacy_ipc::CandidateItem;
        use yivacy_winpipe::{read_frame_timeout, write_preframed_timeout, PipeStream};

        fn unique_pipe(tag: &str) -> String {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            format!(
                r"\\.\pipe\YivacyIme.Test.TsfEng.{tag}.{}.{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn respond(stream: &mut PipeStream, request_id: u64, resp: EngineResponse) {
            let mut bytes = Vec::new();
            encode_framed_engine_response_into(request_id, &resp, &mut bytes).unwrap();
            write_preframed_timeout(stream, &bytes, Duration::from_secs(2)).unwrap();
        }

        #[test]
        fn engine_client_connects_routes_keys_and_streams_preview_update() {
            let pipe = unique_pipe("ok");
            let server_thread = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    // Single multiplexed pipe carries handshake, sync requests, and QueryCandidates.
                    let mut conn =
                        PipeStream::server_timeout(&pipe, false, Duration::from_secs(3)).unwrap();
                    let hello = decode_engine_request_envelope(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(hello.request, EngineRequest::Hello { .. }));
                    respond(
                        &mut conn,
                        hello.request_id,
                        EngineResponse::Hello(EngineHello {
                            debug_logging: false,
                            key_preflight: vec![KeyPreflightRule {
                                key: KeyPattern {
                                    virtual_key: 0x41,
                                    scan_code: None,
                                    extended: None,
                                    unicode: Some('a'),
                                    modifiers: KeyModifiers(0),
                                    input_mode: Some(InputMode::Chinese),
                                    when_composing: Some(false),
                                },
                                consume: KeyPreflightConsume::Always,
                            }],
                        }),
                    );

                    // First request: Status
                    let status_req = decode_engine_request_envelope(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(status_req.request, EngineRequest::Status));
                    respond(
                        &mut conn,
                        status_req.request_id,
                        EngineResponse::Status(EngineStatus {
                            engine_version: "0.14.10".into(),
                            engine_commit: "test".into(),
                            learning_available: true,
                            learning_accepted: 0,
                            learning_persisted: 0,
                            learning_pending: 0,
                            dictionary_size: 1,
                            session_count: 1,
                        }),
                    );

                    // Second request: Detach -> Error rejected
                    let detach_req = decode_engine_request_envelope(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    respond(
                        &mut conn,
                        detach_req.request_id,
                        EngineResponse::Error { code: 2002 },
                    );

                    // A slow key reply must be applied instead of degrading to passthrough.
                    let key_req = decode_engine_request_envelope(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    std::thread::sleep(Duration::from_millis(1200));
                    respond(
                        &mut conn,
                        key_req.request_id,
                        EngineResponse::KeyDecision(KeyDecisionResponse {
                            disposition: KeyDisposition::PassThrough,
                            effect: None,
                            view: None,
                            awaits_release: false,
                        }),
                    );

                    // Multiplexed QueryCandidates on the SAME connection streams preview + append
                    // interleaved with another synchronous Status request!
                    let qreq = decode_engine_request_envelope(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(
                        qreq.request,
                        EngineRequest::QueryCandidates { refresh_id: 7, .. }
                    ));

                    let item = |id: u32| CandidateItem {
                        id,
                        text: format!("候{id}"),
                        annotation: None,
                    };
                    let preview_view = SessionView {
                        composing: true,
                        preedit: "a".into(),
                        cursor_utf16: 1,
                        commit: None,
                        end_composition: false,
                        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                        candidates_selectable: true,
                        generation: 1,
                        candidate_update: CandidateUpdateKind::Replace,
                        candidates: vec![item(1)],
                    };
                    respond(
                        &mut conn,
                        qreq.request_id,
                        EngineResponse::CandidatePreview(preview_view.clone()),
                    );

                    // Sync request arrives while QueryCandidates is still pending.
                    let sync_req = decode_engine_request_envelope(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(sync_req.request, EngineRequest::Status));
                    respond(
                        &mut conn,
                        sync_req.request_id,
                        EngineResponse::Status(EngineStatus {
                            engine_version: "0.14.10".into(),
                            engine_commit: "test".into(),
                            learning_available: true,
                            learning_accepted: 0,
                            learning_persisted: 0,
                            learning_pending: 0,
                            dictionary_size: 2,
                            session_count: 1,
                        }),
                    );

                    respond(
                        &mut conn,
                        qreq.request_id,
                        EngineResponse::Update(SessionView {
                            candidate_update: CandidateUpdateKind::Append,
                            candidates: vec![item(2), item(3)],
                            ..preview_view
                        }),
                    );
                }
            });

            let client = EngineClient::start_on_pipe("tsf-test", pipe).unwrap();
            assert_eq!(client.client_id(), "tsf-test");
            assert!(client.wait_connected(Duration::from_secs(3)));
            assert!(client.health().connected);
            assert!(!crate::debug::is_enabled());
            assert_eq!(client.preflight_rules().len(), 1);

            assert!(matches!(
                client.request(&EngineRequest::Status).unwrap(),
                EngineResponse::Status(_)
            ));
            assert!(matches!(
                client.request(&EngineRequest::Detach).unwrap(),
                EngineResponse::Error { code: 2002 }
            ));
            let key_req = EngineRequest::RouteKeyEvent(yivacy_ipc::engine::KeyRouteRequest {
                phase: yivacy_ipc::engine::KeyEventPhase::Down,
                stroke: yivacy_ipc::engine::KeyStrokeView {
                    unicode: Some('a'),
                    ..Default::default()
                },
                context: yivacy_ipc::engine::KeyContext {
                    input_mode: yivacy_ipc::engine::InputMode::Chinese,
                    ..Default::default()
                },
            });
            assert!(matches!(
                client.request(&key_req).unwrap(),
                EngineResponse::KeyDecision(_)
            ));

            let (tx, rx) = mpsc::channel();
            client
                .start_query_candidates(7, move |event| {
                    let _ = tx.send(event);
                })
                .unwrap();
            let preview = match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                QueryEvent::Preview(view) => view,
                QueryEvent::Finished(other) => panic!("expected preview, got {other:?}"),
            };
            assert_eq!(
                preview.candidates.iter().map(|c| c.id).collect::<Vec<_>>(),
                [1]
            );
            assert!(matches!(
                client.request(&EngineRequest::Status).unwrap(),
                EngineResponse::Status(s) if s.dictionary_size == 2
            ));
            let tail = match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                QueryEvent::Finished(Ok(resp)) => resp,
                _ => panic!("expected terminal query update"),
            };
            assert!(matches!(
                tail,
                EngineResponse::Update(ref v)
                    if v.candidate_update == CandidateUpdateKind::Append
                        && v.candidates.iter().map(|c| c.id).collect::<Vec<_>>() == [2, 3]
            ));

            drop(client);
            server_thread.join().unwrap();
        }
    };
    (notify) => {
        use super::*;
        use std::cell::Cell;
        use std::rc::Rc;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };

        #[test]
        fn thread_notifier_delivers_cross_thread_wake_on_message_pump() {
            let woken = Rc::new(Cell::new(false));
            let notifier = ThreadNotifier::create({
                let woken = Rc::clone(&woken);
                move || {
                    woken.set(true);
                }
            })
            .expect("thread notifier creates message window");
            let waker = notifier.waker();
            std::thread::spawn(move || {
                assert!(waker.wake());
            })
            .join()
            .unwrap();

            // Pump messages for this thread to deliver WM_APP.
            unsafe {
                let mut msg = MSG::default();
                let start = std::time::Instant::now();
                while !woken.get() && start.elapsed() < std::time::Duration::from_secs(1) {
                    if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
            }
            assert!(woken.get());
        }
    };
    (transport) => {
        use super::*;
        use yivacy_ipc::{
            decode_ui_client_message, encode_framed_ui_server_into, CandidateNav, UiClientMessage,
            UiServerMessage, CANDIDATES_PER_TRANSFER_PAGE,
        };
        use yivacy_winpipe::{read_frame_timeout, write_preframed_timeout, PipeStream};

        #[test]
        fn candidate_transport_connects_forwards_batches_and_receives_selects_and_viewports() {
            use std::sync::atomic::AtomicU64;
            static TEST_PIPE_SEQ: AtomicU64 = AtomicU64::new(1);
            let pipe = format!(
                r"\\.\pipe\YivacyIme.Test.Cand.{}.{}",
                std::process::id(),
                TEST_PIPE_SEQ.fetch_add(1, Ordering::Relaxed)
            );
            let ui_server = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&pipe, true, Duration::from_secs(3)).unwrap();
                    let hello = decode_ui_client_message(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert_eq!(hello, UiClientMessage::Hello { client_id: "tsf-test-1".into() });

                    // Reply with a Viewport and a Select right away.
                    let mut framed = Vec::new();
                    let vp = UiServerMessage::Viewport(CandidateViewport {
                        page_starts: vec![0],
                        navigation_id: 1,
                        page_index: 0,
                        generation: 1,
                        selected_index: Some(0),
                    });
                    encode_framed_ui_server_into(&vp, &mut framed).unwrap();
                    write_preframed_timeout(&mut stream, &framed, Duration::from_secs(2)).unwrap();
                    framed.clear();
                    let select = UiServerMessage::Select {
                        candidate_id: 1,
                        snapshot_revision: 1,
                    };
                    encode_framed_ui_server_into(&select, &mut framed).unwrap();
                    write_preframed_timeout(&mut stream, &framed, Duration::from_secs(2)).unwrap();

                    // Read outbound messages sent by transport (Snapshot + Intent, no re-splitting).
                    let mut received = Vec::new();
                    for _ in 0..2 {
                        if let Some(frame) = read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap() {
                            received.push(decode_ui_client_message(&frame).unwrap());
                        }
                    }
                    received
                }
            });

            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (transport, _) = CandidateTransport::start_at(&pipe, "tsf-test-1").unwrap();
            transport.set_action_waker(move || {
                let _ = ready_tx.send(());
            });
            // Wait until serve_connection has passed reset_for_reconnect and received Viewport/Select.
            let selects = loop {
                let drained = transport.drain_selects();
                if !drained.is_empty() {
                    break drained;
                }
                ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            };
            assert_eq!(selects, vec![(1, 1)]);

            let snap = CandidateSnapshot {
                revision: 0,
                generation: 1,
                selected_id: Some(1),
                visible: true,
                selectable: true,
                anchor: yivacy_ipc::ScreenRect::default(),
                candidates: (1..=(CANDIDATES_PER_TRANSFER_PAGE as u32 + 2))
                    .map(|id| CandidateItem {
                        id,
                        text: format!("候{id}"),
                        annotation: None,
                    })
                    .collect(),
            };
            assert!(transport.send_snapshot(Arc::new(snap)));
            assert!(transport.is_current_snapshot(1));
            assert!(transport.send_intent(CandidateIntent::new(1, CandidateNav::Move { delta: 1 })));
            transport.remember_selection(Some(2));

            let frames = ui_server.join().unwrap();
            assert!(matches!(&frames[0], UiClientMessage::Snapshot(snapshot) if snapshot.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE + 2));
            assert!(matches!(&frames[1], UiClientMessage::Intent(_)));

            let viewports = transport.drain_viewports();
            assert_eq!(viewports.len(), 1);
            assert!(transport.take_reconnected());
        }
    };
    (debug) => {
        use super::*;

        #[test]
        fn debug_config_scanner_and_gate_handle_startup_and_updates() {
            assert!(is_debug_config_bytes(br#"{"log_level":"debug"}"#));
            assert!(is_debug_config_bytes(
                b"\xEF\xBB\xBF {\n  \"other\": \"a\\\"b\",\n  \"nested\": {\"log_level\": \"warn\"},\n  \"log_level\" : \"debug\"\n}"
            ));
            assert!(!is_debug_config_bytes(br#"{"log_level":"warn"}"#));
            assert!(!is_debug_config_bytes(
                br#"{"nested":{"log_level":"debug"},"log_level":"info"}"#
            ));
            assert!(!is_debug_config_bytes(
                br#"{"nested":{"log_level":"debug"}}"#
            ));
            assert!(!is_debug_config_bytes(b""));
            assert!(!is_debug_config_bytes(b"{broken"));

            let previous = is_enabled();
            set_enabled(true);
            assert!(is_enabled());
            set_enabled(false);
            assert!(!is_enabled());
            set_enabled(previous);
        }
    };
}

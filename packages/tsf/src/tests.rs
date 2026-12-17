macro_rules! yivacy_tests {
    (engine_client) => {
        use super::*;
        use std::sync::atomic::AtomicU64;
        use yivacy_ipc::engine::{
            decode_engine_request_frame, encode_framed_engine_response_into, EngineHello,
            EngineResponse, EngineStatus, InputMode, KeyDecisionResponse, KeyDisposition,
            KeyModifiers, KeyPattern, KeyPreflightConsume, KeyPreflightRule, TeardownPolicy,
        };
        use yivacy_ipc::HostCandidateItem;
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
        fn engine_client_connects_routes_keys_and_drains_server_pushes() {
            let pipe = unique_pipe("ok");
            let server_thread = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut conn =
                        PipeStream::server_timeout(&pipe, false, Duration::from_secs(3)).unwrap();
                    let (hello_id, hello_req) = decode_engine_request_frame(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(
                        hello_req,
                        EngineRequest::Hello {
                            role: ClientRole::Tsf,
                            ..
                        }
                    ));
                    respond(
                        &mut conn,
                        hello_id,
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
                            needs_dictionary_guide: true,
                        }),
                    );

                    // 1. Synchronous Status request
                    let (status_id, status_req) = decode_engine_request_frame(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(status_req, EngineRequest::Status));
                    respond(
                        &mut conn,
                        status_id,
                        EngineResponse::Status(EngineStatus {
                            engine_version: "0.14.10".into(),
                            engine_commit: "test".into(),
                            learning_available: true,
                            learning_accepted: 0,
                            learning_persisted: 0,
                            learning_pending: 0,
                            dictionary_size: 1,
                            session_count: 1,
                            ui_pid: Some(42),
                        }),
                    );

                    // 2. Notification UpdatePresentation carries request_id == 0
                    let (pres_id, pres_req) = decode_engine_request_frame(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert_eq!(pres_id, 0);
                    assert!(matches!(
                        pres_req,
                        EngineRequest::UpdatePresentation { custom_ui: true, .. }
                    ));

                    // 3. Server pushes HostCandidates + PushEdit ahead of KeyDecision on FIFO pipe
                    respond(
                        &mut conn,
                        0,
                        EngineResponse::PushHostCandidates(HostCandidateBatch {
                            generation: 9,
                            selectable: true,
                            candidates: vec![HostCandidateItem {
                                id: 1,
                                text: "你".into(),
                            }],
                        }),
                    );
                    respond(
                        &mut conn,
                        0,
                        EngineResponse::PushEdit(TextEdit {
                            composing: false,
                            preedit: String::new(),
                            cursor_utf16: 0,
                            commit: Some("你".into()),
                            end_composition: true,
                            teardown_policy: TeardownPolicy::CommitPreedit,
                        }),
                    );

                    let (key_id, _) = decode_engine_request_frame(
                        &read_frame_timeout(&mut conn, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    respond(
                        &mut conn,
                        key_id,
                        EngineResponse::KeyDecision(KeyDecisionResponse {
                            disposition: KeyDisposition::PassThrough,
                            effect: None,
                            edit: None,
                            awaits_release: false,
                            guide_triggered: false,
                        }),
                    );
                }
            });

            let client = EngineClient::start_on_pipe(pipe).unwrap();
            assert!(client.wait_connected(Duration::from_secs(3)));
            assert!(client.health().connected);
            assert!(!crate::debug::is_enabled());
            assert_eq!(client.preflight_rules().len(), 1);
            assert!(client.needs_dictionary_guide());

            assert!(matches!(
                client.request(&EngineRequest::Status).unwrap(),
                EngineResponse::Status(ref s) if s.ui_pid == Some(42)
            ));
            client
                .send_notification(&EngineRequest::UpdatePresentation {
                    anchor: yivacy_ipc::ScreenRect::default(),
                    custom_ui: true,
                })
                .unwrap();

            let key_req = EngineRequest::RouteKeyEvent(yivacy_ipc::engine::KeyRouteRequest {
                left_context: None,
                phase: yivacy_ipc::engine::KeyEventPhase::Down,
                stroke: yivacy_ipc::engine::KeyStroke {
                    unicode: Some('a'),
                    ..Default::default()
                },
                context: yivacy_ipc::engine::KeyRoutingContext {
                    input_mode: yivacy_ipc::engine::InputMode::Chinese,
                    ..Default::default()
                },
            });
            assert!(matches!(
                client.request(&key_req).unwrap(),
                EngineResponse::KeyDecision(_)
            ));

            let pushes = client.drain_pushes();
            assert_eq!(pushes.len(), 2);
            assert!(matches!(
                &pushes[0],
                TsfPush::HostCandidates(b) if b.generation == 9 && b.candidates[0].text == "你"
            ));
            assert!(matches!(
                &pushes[1],
                TsfPush::Edit(e) if e.commit.as_deref() == Some("你")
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
    (debug) => {
        use super::*;

        #[test]
        fn debug_config_scanner_and_gate_handle_startup_and_updates() {
            assert!(is_debug_config_bytes(br#"{"log_level":"debug"}"#));
            assert!(is_debug_config_bytes(
                b"\xEF\xBB\xBF {\n  \"other\": \"a\\\"b\",\n  \"nested\": {\"log_level\": \"warn\"},\n  \"log_level\" : \"debug\"\n}"
            ));
            assert!(!is_debug_config_bytes(br#"{"log_level":"warn"}"#));
            assert!(is_debug_config_bytes(br#"{"log_level":"de\u0062ug","unrelated":[1,{}]}"#));
            assert!(!is_debug_config_bytes(br#"["debug"]"#));
            assert!(!is_debug_config_bytes(br#"{"log_level":["debug"]}"#));
            assert!(!is_debug_config_bytes(br#"{"log_level":null}"#));
            assert!(!is_debug_config_bytes(br#"{"log_level":"warn","log_level":"debug"}"#));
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

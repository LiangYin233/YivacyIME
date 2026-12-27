macro_rules! yivacy_tests {
    (engine_client) => {
        use super::*;
        use std::sync::atomic::AtomicU64;
        use yivacy_ipc::engine::{
            decode_engine_request_frame, encode_framed_engine_response_into, EngineHello,
            EngineResponse, InputMode, KeyDecisionResponse, KeyDisposition, KeyModifiers,
            KeyPattern, KeyPreflightConsume, KeyPreflightRule, TeardownPolicy,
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

        fn read_request(stream: &mut PipeStream) -> (u64, EngineRequest) {
            decode_engine_request_frame(
                &read_frame_timeout(stream, Duration::from_secs(2))
                    .unwrap()
                    .unwrap(),
            )
            .unwrap()
        }

        #[test]
        fn engine_client_connects_routes_keys_and_drains_server_pushes() {
            let pipe = unique_pipe("ok");
            let server_thread = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut conn =
                        PipeStream::server_timeout(&pipe, false, Duration::from_secs(3)).unwrap();
                    let (hello_id, hello_req) = read_request(&mut conn);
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
                            needs_dictionary_guide: true,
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
                    // One-way notifications arrive with request_id == 0.
                    let (pres_id, pres_req) = read_request(&mut conn);
                    assert_eq!(pres_id, 0);
                    assert!(matches!(
                        pres_req,
                        EngineRequest::UpdatePresentation { presentation: yivacy_ipc::CandidatePresentation::Host, .. }
                    ));
                    // Pushes queued before the key decision stay ahead of it on the FIFO pipe.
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
                    let (key_id, _) = read_request(&mut conn);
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
            let mut client = EngineClient::start_on_pipe(pipe).unwrap();
            assert!(client.wait_connected(Duration::from_secs(3)));
            assert!(client.active_generation() != 0);
            assert!(client.needs_dictionary_guide());
            assert_eq!(client.preflight_rules().len(), 1);
            client
                .send_notification(&EngineRequest::UpdatePresentation {
                    anchor: yivacy_ipc::ScreenRect::default(),
                    presentation: yivacy_ipc::CandidatePresentation::Host,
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
            // Join this fixture's worker here so it cannot affect a concurrent
            // DllCanUnloadNow probe through the process-wide worker registry.
            let worker = client.worker.take().unwrap();
            drop(client);
            worker.join().unwrap();
            server_thread.join().unwrap();
        }

        #[test]
        fn engine_client_times_out_and_disconnects_stalled_request() {
            let pipe = unique_pipe("timeout");
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let server_thread = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut conn =
                        PipeStream::server_timeout(&pipe, false, Duration::from_secs(3)).unwrap();
                    let (hello_id, _) = read_request(&mut conn);
                    respond(
                        &mut conn,
                        hello_id,
                        EngineResponse::Hello(EngineHello {
                            debug_logging: false,
                            needs_dictionary_guide: false,
                            key_preflight: Vec::new(),
                        }),
                    );
                    let (_req_id, _req) = read_request(&mut conn);
                    let _ = release_rx.recv_timeout(Duration::from_secs(3));
                }
            });
            let mut client = EngineClient::start_on_pipe(pipe).unwrap();
            assert!(client.wait_connected(Duration::from_secs(3)));
            let started = Instant::now();
            let result = client.request_with_timeout(&EngineRequest::Attach, Duration::from_millis(60));
            assert!(matches!(result, Err(EngineClientError::Timeout)));
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(client.active_generation(), 0);
            let _ = release_tx.send(());
            let worker = client.worker.take().unwrap();
            drop(client);
            worker.join().unwrap();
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
}

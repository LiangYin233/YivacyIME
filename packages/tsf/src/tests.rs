macro_rules! yivacy_tests {
    (bridge) => {
        use super::*;
        use yivacy_ipc::engine::key_codes::{VK_0, VK_9, VK_A, VK_Z};
        use yivacy_ipc::CandidateItem;

        #[test]
        fn virtual_key_helpers_and_view_adapters_enforce_contracts() {
            assert_eq!(ascii_from_virtual_key(VK_A), Some('a'));
            assert_eq!(ascii_from_virtual_key(VK_Z), Some('z'));
            assert_eq!(ascii_from_virtual_key(VK_0), Some('0'));
            assert_eq!(ascii_from_virtual_key(VK_9), Some('9'));
            assert_eq!(ascii_from_virtual_key(0x20), None);

            assert_eq!(letter_from_virtual_key(VK_A, false, false), Some('a'));
            assert_eq!(letter_from_virtual_key(VK_A, true, false), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, false, true), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, true, true), Some('a'));
            assert_eq!(letter_from_virtual_key(VK_0, false, false), None);

            assert!(connection_changed(1, 1, false));
            assert!(connection_changed(1, 2, true));
            assert!(!connection_changed(2, 2, true));

            let preedit = vec![b'n' as u16, b'i' as u16];
            let lit = literal_commit_view(preedit.clone(), 99);
            assert!(!lit.composing);
            assert!(lit.end_composition);
            assert_eq!(lit.cursor_utf16, 2);
            assert_eq!(lit.commit_utf16, Some(preedit));

            let mut active = ended_view();
            active.composing = true;
            active.candidates_selectable = true;
            active.candidates = vec![CandidateItem { id: 7, text: "你".into(), annotation: None }];
            let anchor = ScreenRect { left: 10, top: 20, right: 30, bottom: 40 };
            let snap = candidate_snapshot(&active, anchor);
            assert!(snap.visible);
            assert!(snap.selectable);
            assert_eq!(snap.anchor, anchor);
            assert_eq!(snap.candidates.len(), 1);
        }
    };
    (engine_client) => {
        use super::*;
        use std::sync::atomic::AtomicU64;
        use yivacy_ipc::engine::{
            decode_engine_request, encode_engine_response, CandidateUpdateKind, EngineResponse,
            EngineStatus, ErrorResponse, HelloResponse, KeyDisposition, KeyDecisionResponse,
            SessionView, StatusResponse, UpdateResponse,
        };
        use yivacy_ipc::CandidateItem;
        use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream};

        fn unique_pipe(tag: &str) -> String {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            format!(
                r"\\.\pipe\YivacyIme.Test.TsfEng.{tag}.{}.{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn respond(stream: &mut PipeStream, resp: &EngineResponse) {
            let bytes = encode_engine_response(resp).unwrap();
            write_frame_timeout(stream, &bytes, Duration::from_secs(2)).unwrap();
        }

        #[test]
        fn engine_client_connects_routes_keys_and_merges_preview_batches() {
            let pipe = unique_pipe("ok");
            let server_thread = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    // Connection 1: monitor handshake + main request / key-route / status.
                    let mut main_conn = PipeStream::server_timeout(&pipe, false, Duration::from_secs(3)).unwrap();
                    let hello = decode_engine_request(&read_frame_timeout(&mut main_conn, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(hello, EngineRequest::Hello(_)));
                    respond(&mut main_conn, &EngineResponse::Hello(HelloResponse { started_ms: 1 }));

                    // First request: Status
                    let _ = decode_engine_request(&read_frame_timeout(&mut main_conn, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    respond(&mut main_conn, &EngineResponse::Status(StatusResponse {
                        status: EngineStatus {
                            engine_version: "0.14.10".into(),
                            engine_commit: "test".into(),
                            started_ms: 1,
                            learning_available: true,
                            learning_accepted: 0,
                            learning_persisted: 0,
                            learning_pending: 0,
                            pack_id: None,
                            dictionary_size: 1,
                            session_count: 1,
                            clients: vec![],
                        },
                    }));

                    // Second request: Detach -> Error rejected OR Ack
                    let _ = decode_engine_request(&read_frame_timeout(&mut main_conn, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    respond(&mut main_conn, &EngineResponse::Error(ErrorResponse { code: 2002 }));

                    // A slow key reply must be applied instead of degrading
                    // the key to passthrough.
                    let _ = decode_engine_request(&read_frame_timeout(&mut main_conn, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    std::thread::sleep(Duration::from_millis(1200));
                    respond(&mut main_conn, &EngineResponse::KeyDecision(KeyDecisionResponse {
                        disposition: KeyDisposition::PassThrough,
                        effect: None,
                        view: None,
                        awaits_release: false,
                    }));

                    // Auxiliary query connection: no Hello handshake; sends QueryCandidates directly.
                    let mut query_conn = PipeStream::server_timeout(&pipe, false, Duration::from_secs(3)).unwrap();
                    let qreq = decode_engine_request(&read_frame_timeout(&mut query_conn, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(qreq, EngineRequest::QueryCandidates { refresh_id: 7, .. }));

                    let item = |id: u32| CandidateItem { id, text: format!("候{id}"), annotation: None };
                    let preview_view = SessionView {
                        composing: true,
                        preedit_utf16: vec![b'a' as u16],
                        cursor_utf16: 1,
                        commit_utf16: None,
                        end_composition: false,
                        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                        candidates_selectable: true,
                        candidate_update: CandidateUpdateKind::Replace,
                        candidates: vec![item(1)],
                    };
                    respond(&mut query_conn, &EngineResponse::CandidatePreview(UpdateResponse { view: preview_view.clone() }));
                    respond(&mut query_conn, &EngineResponse::CandidatePage(yivacy_ipc::engine::CandidatePageResponse {
                        candidates: vec![item(2)],
                    }));
                    respond(&mut query_conn, &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            candidate_update: CandidateUpdateKind::Append,
                            candidates: vec![item(3)],
                            ..preview_view
                        },
                    }));
                }
            });

            let client = EngineClient::start_on_pipe("tsf-test", pipe).unwrap();
            assert_eq!(client.client_id(), "tsf-test");
            assert!(client.wait_connected(Duration::from_secs(3)));
            assert!(client.health().connected);

            assert!(matches!(client.request(&EngineRequest::Status).unwrap(), EngineResponse::Status(_)));
            assert!(matches!(client.request(&EngineRequest::Detach).unwrap(), EngineResponse::Error(ref e) if e.code == 2002));
            let key_req = EngineRequest::RouteKeyEvent(yivacy_ipc::engine::KeyRouteRequest {
                phase: yivacy_ipc::engine::KeyEventPhase::Down,
                stroke: yivacy_ipc::engine::KeyStrokeView::text('a'),
                context: yivacy_ipc::engine::KeyContext {
                    input_mode: yivacy_ipc::engine::InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                    tap_chorded: false,
                },
            });
            assert!(matches!(client.request(&key_req).unwrap(), EngineResponse::KeyDecision(_)));

            let mut previews = Vec::new();
            let merged = client
                .request_handle()
                .query_candidates_with_preview(7, |view| previews.push(view))
                .unwrap();
            assert_eq!(previews.len(), 1);
            assert_eq!(previews[0].candidates.iter().map(|c| c.id).collect::<Vec<_>>(), [1]);
            assert!(matches!(
                merged,
                EngineResponse::Update(ref u)
                    if u.view.candidate_update == CandidateUpdateKind::Append
                        && u.view.candidates.iter().map(|c| c.id).collect::<Vec<_>>() == [2, 3]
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
        use yivacy_ipc::{decode_ui_message, encode_ui_message, CandidateNav, UiMessage, CANDIDATES_PER_TRANSFER_PAGE};
        use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream};

        #[test]
        fn candidate_transport_connects_splits_large_batches_and_receives_actions_and_viewports() {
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
                    let hello = decode_ui_message(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(hello, UiMessage::Hello { .. }));

                    // Reply with a Viewport and an Action right away.
                    let vp = UiMessage::Candidate(CandidateMessage::Viewport {
                        viewport: CandidateViewport {
                            page_starts: vec![0],
                            navigation_id: 1,
                            page_index: 0,
                            visible_ids: vec![1, 2],
                            selected_id: Some(1),
                        },
                    });
                    write_frame_timeout(&mut stream, &encode_ui_message(&vp).unwrap(), Duration::from_secs(2)).unwrap();
                    let act = UiMessage::Candidate(CandidateMessage::Action {
                        action: CandidateAction::Select { candidate_id: 1 },
                        snapshot_revision: 1,
                    });
                    write_frame_timeout(&mut stream, &encode_ui_message(&act).unwrap(), Duration::from_secs(2)).unwrap();

                    // Read outbound messages sent by transport.
                    let mut received = Vec::new();
                    for _ in 0..3 {
                        if let Some(frame) = read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap() {
                            received.push(decode_ui_message(&frame).unwrap());
                        }
                    }
                    received
                }
            });

            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (transport, _) = CandidateTransport::start_at(&pipe).unwrap();
            transport.set_action_waker(move || {
                let _ = ready_tx.send(());
            });
            // Wait until serve_connection has passed reset_for_reconnect and received Viewport/Action.
            let actions = loop {
                let drained = transport.drain_actions();
                if !drained.is_empty() {
                    break drained;
                }
                ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            };
            assert_eq!(actions, vec![(1, CandidateAction::Select { candidate_id: 1 })]);

            let snap = CandidateSnapshot {
                revision: 0,
                selected_id: Some(1),
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: (1..=(CANDIDATES_PER_TRANSFER_PAGE as u32 + 2))
                    .map(|id| yivacy_ipc::CandidateItem {
                        id,
                        text: format!("候{id}"),
                        annotation: None,
                    })
                    .collect(),
            };
            assert!(transport.send_snapshot(snap));
            assert!(transport.is_current_snapshot(1));
            assert!(transport.send_intent(CandidateIntent::new(1, CandidateNav::Move { delta: 1 })));
            transport.remember_selection(Some(2));

            let frames = ui_server.join().unwrap();
            assert!(matches!(&frames[0], UiMessage::Candidate(CandidateMessage::Snapshot { snapshot }) if snapshot.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE));
            assert!(matches!(&frames[1], UiMessage::Candidate(CandidateMessage::CandidatePage { candidates }) if candidates.len() == 2));
            assert!(matches!(&frames[2], UiMessage::Candidate(CandidateMessage::Intent { .. })));

            let viewports = transport.drain_viewports();
            assert_eq!(viewports.len(), 1);
            assert!(transport.take_reconnected());
        }
    };
}

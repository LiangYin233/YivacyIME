macro_rules! yivacy_tests {
    (bridge) => {
        use yivacy_ipc::engine::key_codes::{VK_A, VK_OEM_PLUS};
        use super::{
            ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
            letter_from_virtual_key, literal_commit_view, CandidateRefresh,
            CandidateNavigation, CandidateVisibility,
        };
        use yivacy_ipc::engine::{CandidateUpdateKind, SessionView};
        use yivacy_ipc::{CandidateItem, CandidateViewport, ScreenRect};

        fn candidate(id: u32, text: &str) -> CandidateItem {
            CandidateItem {
                id,
                text: text.to_owned(),
                annotation: None,
            }
        }

        fn view(composing: bool, candidates: Vec<CandidateItem>) -> SessionView {
            let preedit_utf16 = if composing {
                "shu".encode_utf16().collect()
            } else {
                Vec::new()
            };
            SessionView {
                composing,
                cursor_utf16: preedit_utf16.len() as u32,
                preedit_utf16,
                commit_utf16: None,
                end_composition: !composing,
                teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                candidate_update: CandidateUpdateKind::Replace,
                candidates_selectable: true,
                candidates,
            }
        }

        #[test]
        fn an_idle_refresh_starts_immediately() {
            let mut refresh = CandidateRefresh::default();
            assert_eq!(refresh.start(), None);
            refresh.schedule();
            let first = refresh.start().unwrap();
            assert!(refresh.matches(first));
            assert_eq!(refresh.start(), None);
            refresh.complete(first);
            refresh.cancel();
            assert!(!refresh.pending());
            refresh.schedule();
            assert_ne!(refresh.start(), Some(first));
        }

        #[test]
        fn edits_coalesce_while_the_previous_worker_finishes() {
            let mut refresh = CandidateRefresh::default();
            refresh.schedule();
            let first = refresh.start().unwrap();
            refresh.schedule();
            refresh.schedule();
            assert!(!refresh.matches(first));
            assert_eq!(refresh.start(), None);
            refresh.complete(first + 10);
            assert_eq!(refresh.running(), Some(first));
            refresh.complete(first);
            let latest = refresh.start().unwrap();
            assert_eq!(latest, first + 2);
            assert!(refresh.matches(latest));
            refresh.complete(first);
            assert_eq!(refresh.running(), Some(latest));
        }

        #[test]
        fn cancelling_a_context_retains_the_running_worker_slot() {
            let mut refresh = CandidateRefresh::default();
            refresh.schedule();
            let first = refresh.start().unwrap();
            refresh.cancel();
            assert!(!refresh.matches(first));
            assert_eq!(refresh.running(), Some(first));
            refresh.schedule();
            assert_eq!(refresh.start(), None);
            refresh.complete(first);
            assert_eq!(refresh.start(), Some(first + 1));
        }

        #[test]
        fn navigation_uses_only_the_current_projected_viewport() {
            let old = CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 0, page_index: 0,
                visible_ids: vec![1, 2], selected_id: Some(2),
            };
            let mut navigation = CandidateNavigation::default();
            navigation.navigation_id = 1;
            assert_eq!(navigation.current_viewport(Some(&old)), None);
            let new = CandidateViewport {
                navigation_id: 1, page_index: 1, visible_ids: vec![10, 11],
                selected_id: Some(11), ..old.clone()
            };
            assert_eq!(navigation.current_viewport(Some(&new)), Some(&new));
            navigation.navigation_id = 2;
            assert_eq!(navigation.current_viewport(Some(&new)), None);
            navigation.reset_view();
            assert_eq!(navigation.current_viewport(Some(&old)), Some(&old));
        }
        #[test]
        fn a_literal_commit_inserts_the_pending_preedit_verbatim() {
            let preedit: Vec<u16> = "shu".encode_utf16().collect();
            let view = literal_commit_view(preedit.clone(), 3);
            assert!(view.validate().is_ok());
            assert_eq!(view.commit_utf16, Some(preedit.clone()));
            assert_eq!(view.preedit_utf16, preedit);
            assert!(view.end_composition);
            assert!(!view.composing);
            assert_eq!(view.cursor_utf16, 3);
            // The document write is the same pre-edit, so ending a composition never
            // loses what the user typed, and the surface hides with it.
            let snapshot = candidate_snapshot(&view, ScreenRect::default());
            assert!(!snapshot.visible);

            // A cursor past the pre-edit cannot produce an invalid update.
            let clamped = literal_commit_view("shu".encode_utf16().collect(), 99);
            assert_eq!(clamped.cursor_utf16, 3);
            assert!(clamped.validate().is_ok());
        }

        #[test]
        fn letter_case_follows_the_uppercase_state() {
            assert_eq!(letter_from_virtual_key(VK_A, false, false), Some('a'));
            assert_eq!(letter_from_virtual_key(VK_A, true, false), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, false, true), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, true, true), Some('a'));
            assert_eq!(letter_from_virtual_key(b'1' as u16, true, true), None);
            assert_eq!(ascii_from_virtual_key(VK_A), Some('a'));
            assert_eq!(ascii_from_virtual_key(b'7' as u16), Some('7'));
            assert_eq!(ascii_from_virtual_key(VK_OEM_PLUS), None);
        }

        #[test]
        fn an_ended_view_hides_the_candidate_surface() {
            let view = ended_view();
            assert!(view.validate().is_ok());
            let snapshot = candidate_snapshot(&view, ScreenRect::default());
            assert!(!snapshot.visible);
            assert!(snapshot.candidates.is_empty());
        }

        #[test]
        fn candidate_snapshot_preserves_candidate_ids_anchor_and_visibility() {
            let snapshot = candidate_snapshot(
                &view(true, vec![candidate(4, "书"), candidate(5, "数")]),
                ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
            );
            assert!(snapshot.visible);
            assert_eq!(snapshot.candidates[0].id, 4);
            assert_eq!(snapshot.anchor.bottom, 40);

            let empty_page = candidate_snapshot(&view(true, Vec::new()), ScreenRect::default());
            assert!(empty_page.visible, "an empty page still permits display once content arrives");
            assert!(empty_page.candidates.is_empty());
            assert!(empty_page.selectable);

            let waiting_view = SessionView {
                candidates_selectable: false,
                ..view(true, vec![candidate(4, "旧候选")])
            };
            let waiting = candidate_snapshot(&waiting_view, ScreenRect::default());
            assert!(waiting.visible);
            assert!(!waiting.selectable);

            let ended = candidate_snapshot(&view(false, Vec::new()), ScreenRect::default());
            assert!(!ended.visible);
        }

        #[test]
        fn candidate_visibility_follows_content_and_document_focus_events() {
            let mut visibility = CandidateVisibility::default();
            assert!(!visibility.on_document_focus(true));

            assert!(visibility.on_view_update(true));
            assert!(!visibility.on_document_focus(false));
            // Returning to the old document does not restore the ended surface.
            assert!(!visibility.on_document_focus(true));
            // A later content update starts a fresh visible composition.
            assert!(visibility.on_view_update(true));
            assert!(!visibility.on_view_update(false));
        }

        #[test]
        fn candidate_visibility_host_termination_matches_composition_state() {
            let mut visibility = CandidateVisibility::default();
            assert!(visibility.on_view_update(true));
            assert!(visibility.on_composition_terminated(true));
            assert!(!visibility.on_composition_terminated(false));

            assert!(!visibility.on_document_focus(true));
            assert!(!visibility.on_service_focus_lost());
        }

        #[test]
        fn cached_state_is_only_valid_for_the_same_live_connection() {
            assert!(!connection_changed(3, 3, true));
            assert!(connection_changed(3, 3, false));
            assert!(connection_changed(3, 4, true));
            assert!(connection_changed(0, 1, true));
        }

    };
    (engine_client) => {
        use yivacy_ipc::engine::key_codes::{VK_OEM_COMMA, SC_COMMA};
        use yivacy_winpipe::{read_frame_timeout, write_frame_timeout};
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::time::Instant;
        use yivacy_ipc::engine::{
            decode_engine_request, encode_engine_response, EngineStatus, HelloResponse,
            CandidateUpdateKind, InputMode, KeyContext, KeyDecisionResponse, KeyDisposition,
            KeyEventPhase, KeyRouteRequest, KeyStrokeView, SessionView, StatusResponse,
            UpdateResponse,
        };

        #[test]
        fn default_engine_request_timeout_is_five_seconds() {
            assert_eq!(DEFAULT_REQUEST_TIMEOUT, Duration::from_secs(5));
            assert_eq!(KEY_ROUTE_TIMEOUT, Duration::from_secs(1));
            assert!(
                KEY_ROUTE_TIMEOUT * 2 < DEFAULT_REQUEST_TIMEOUT,
                "a key callback must not share the request budget"
            );
        }

        #[test]
        fn every_virtual_key_and_edge_reaches_the_engine_with_its_metadata() {
            let requests: Vec<_> = (1..=0xff).flat_map(|virtual_key| {
                [KeyEventPhase::Down, KeyEventPhase::Up].map(move |phase| {
                    EngineRequest::RouteKeyEvent(KeyRouteRequest {
                        stroke: KeyStrokeView {
                            virtual_key,
                            scan_code: virtual_key,
                            extended: virtual_key % 2 == 0,
                            repeat: phase == KeyEventPhase::Down && virtual_key % 3 == 0,
                            caps_lock: virtual_key % 2 != 0,
                            unicode: Some('键'),
                            modifiers: yivacy_ipc::engine::KeyModifiers(virtual_key & 0xf),
                        },
                        phase,
                        context: KeyContext {
                            input_mode: if virtual_key % 2 == 0 { InputMode::Chinese } else { InputMode::English },
                            viewport: None,
                            navigation_pending: false,
                        },
                    })
                })
            }).collect();
            let name = pipe_name();
            let server_name = name.clone();
            let expected = requests.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                for (index, request) in expected.iter().enumerate() {
                    let mut received = read_request(&mut stream);
                    while matches!(received, EngineRequest::Status) {
                        write_response(&mut stream, &status());
                        received = read_request(&mut stream);
                    }
                    assert_eq!(&received, request);
                    write_response(&mut stream, &EngineResponse::KeyDecision(KeyDecisionResponse {
                        disposition: if index % 2 == 0 { KeyDisposition::Consume } else { KeyDisposition::PassThrough },
                        effect: None,
                        view: None,
                    }));
                }
            });
            let client = EngineClient::start_on_pipe("all-keys-test", Duration::from_secs(2), name).unwrap();
            assert!(client.wait_connected(Duration::from_secs(2)));
            for (index, request) in requests.iter().enumerate() {
                let EngineResponse::KeyDecision(decision) = client.route_key(request).unwrap() else {
                    panic!("expected key decision");
                };
                assert_eq!(decision.disposition,
                    if index % 2 == 0 { KeyDisposition::Consume } else { KeyDisposition::PassThrough });
            }
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn paged_candidate_response_over_real_pipe_restores_the_full_ordered_view() {
            use yivacy_ipc::engine::{
                AttachRequest, CandidatePageResponse, EngineResponse, UpdateResponse,
            };
            use yivacy_ipc::CandidateItem;

            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Attach(_)));

                let candidates: Vec<_> = (1..=5_422)
                    .map(|id| CandidateItem {
                        id,
                        text: format!("候选词条{id:05}{}", "内容扩展".repeat(40)),
                        annotation: Some("shufupack".to_owned()),
                    })
                    .collect();
                let oversized = EngineResponse::Update(UpdateResponse {
                    view: SessionView {
                        composing: true,
                        preedit_utf16: vec![115, 104, 117],
                        cursor_utf16: 3,
                        commit_utf16: None,
                        end_composition: false,
                        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                        candidate_update: CandidateUpdateKind::Replace,
                        candidates_selectable: true,
                        candidates: candidates.clone(),
                    },
                });
                assert!(encode_engine_response(&oversized).is_err());

                let page_size = yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
                for page in candidates[..candidates.len() - candidates.len() % page_size]
                    .chunks(page_size)
                {
                    write_response(
                        &mut stream,
                        &EngineResponse::CandidatePage(CandidatePageResponse {
                            candidates: page.to_vec(),
                        }),
                    );
                }
                let tail_start = candidates.len() - candidates.len() % page_size;
                write_response(
                    &mut stream,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: true,
                            preedit_utf16: vec![115, 104, 117],
                            cursor_utf16: 3,
                            commit_utf16: None,
                            end_composition: false,
                            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                            candidate_update: CandidateUpdateKind::Replace,
                            candidates_selectable: true,
                            candidates: candidates[tail_start..].to_vec(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe(
                "candidate-pages-test",
                Duration::from_secs(4),
                name,
            )
            .expect("start engine client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let response = client
                .request(&EngineRequest::Attach(AttachRequest {}))
                .expect("candidate response pages are assembled");
            let EngineResponse::Update(update) = response else {
                panic!("expected update response");
            };
            assert_eq!(update.view.candidates.len(), 5_422);
            assert_eq!(update.view.candidates[0].id, 1);
            assert_eq!(update.view.candidates[5_421].id, 5_422);
            assert_eq!(
                update.view.candidates[2_000].text,
                format!("候选词条02001{}", "内容扩展".repeat(40))
            );
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn interrupted_candidate_pages_are_discarded_before_reconnect() {
            use yivacy_ipc::engine::{
                AttachRequest, CandidatePageResponse, EngineResponse, UpdateResponse,
            };
            use yivacy_ipc::CandidateItem;

            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Attach(_)));
                write_response(
                    &mut first,
                    &EngineResponse::CandidatePage(CandidatePageResponse {
                        candidates: vec![CandidateItem {
                            id: 777,
                            text: "旧页候选".to_owned(),
                            annotation: None,
                        }],
                    }),
                );
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Attach(_)));
                write_response(
                    &mut second,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: false,
                            preedit_utf16: Vec::new(),
                            cursor_utf16: 0,
                            commit_utf16: None,
                            end_composition: true,
                            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                            candidate_update: CandidateUpdateKind::Replace,
                            candidates_selectable: true,
                            candidates: Vec::new(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe(
                "candidate-pages-interrupt-test",
                Duration::from_secs(2),
                name,
            )
            .expect("start engine client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(client
                .request(&EngineRequest::Attach(AttachRequest {}))
                .is_err());
            assert!(client.wait_connected(Duration::from_secs(2)));
            let response = client
                .request(&EngineRequest::Attach(AttachRequest {}))
                .expect("reconnected request");
            let EngineResponse::Update(update) = response else {
                panic!("expected update response");
            };
            assert!(update.view.candidates.is_empty());
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn connection_lock_wakes_on_release_and_keeps_its_deadline() {
            let mutex = Arc::new(super::ConnectionMutex::new(()));
            let held = mutex.lock();
            let waiting = Arc::clone(&mutex);
            let (started_tx, started_rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                started_tx.send(()).unwrap();
                let _guard = super::lock_until(&waiting, Instant::now() + Duration::from_secs(1)).unwrap();
            });
            started_rx.recv().unwrap();
            drop(held);
            worker.join().unwrap();
            let _held = mutex.lock();
            let waiting = Arc::clone(&mutex);
            thread::spawn(move || assert!(matches!(
                super::lock_until(&waiting, Instant::now() + Duration::from_millis(20)),
                Err(EngineClientError::Timeout)
            ))).join().unwrap();
        }

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

        fn pipe_name() -> String {
            let id = NEXT_PIPE.fetch_add(1, Ordering::Relaxed);
            format!(
                r"\\.\pipe\YivacyEngineClientTest-{}-{id}",
                std::process::id()
            )
        }

        fn accept(name: &str, first: bool) -> PipeStream {
            PipeStream::server(name, first).expect("create test named pipe")
        }

        fn read_request(stream: &mut PipeStream) -> EngineRequest {
            let frame = read_frame_timeout(stream, Duration::from_secs(3))
                .expect("read request frame")
                .expect("request frame is present");
            decode_engine_request(&frame).expect("decode request")
        }

        fn write_response(stream: &mut PipeStream, response: &EngineResponse) {
            let bytes = encode_engine_response(response).expect("encode response");
            write_frame_timeout(stream, &bytes, Duration::from_secs(3)).expect("write response frame");
        }

        fn greet(stream: &mut PipeStream) {
            assert!(matches!(read_request(stream), EngineRequest::Hello(_)));
            write_response(
                stream,
                &EngineResponse::Hello(HelloResponse {
                    started_ms: 1,
                }),
            );
        }

        fn status() -> EngineResponse {
            EngineResponse::Status(StatusResponse {
                status: EngineStatus {
                    engine_version: "0.1.0".to_owned(),
                    engine_commit: "abcdef0".to_owned(),
                    started_ms: 1,
                    learning_available: true,
                    learning_accepted: 0,
                    learning_persisted: 0,
                    learning_pending: 0,
                    pack_id: None,
                    dictionary_size: 0,
                    session_count: 0,
                    clients: Vec::new(),
                },
            })
        }

        fn hello_required() -> EngineResponse {
            EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                code: error_code::HELLO_REQUIRED,
            })
        }

        #[test]
        fn mismatched_response_type_is_rejected() {
            let input = EngineRequest::Input(yivacy_ipc::engine::InputRequest {
                action: yivacy_ipc::engine::EngineAction::Backspace,
            });
            assert!(matches!(validate_response(&input, EngineResponse::Ack),
                Err(EngineClientError::Contract(_))));
        }

        #[test]
        fn key_route_client_forwards_both_phases_and_accepts_engine_dispositions() {
            let name = pipe_name();
            let server_name = name.clone();
            let make_request = |phase| {
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    stroke: KeyStrokeView {
                        virtual_key: VK_OEM_COMMA,
                        scan_code: SC_COMMA,
                        extended: false,
                        repeat: false,
                        caps_lock: false,
                        unicode: Some('<'),
                        modifiers: yivacy_ipc::engine::KeyModifiers(
                            yivacy_ipc::engine::KeyModifiers::SHIFT,
                        ),
                    },
                    phase,
                    context: KeyContext {
                        input_mode: InputMode::Chinese,
                        viewport: None,
                        navigation_pending: false,
                    },
                })
            };
            let decision = |phase| {
                EngineResponse::KeyDecision(KeyDecisionResponse {
                    disposition: KeyDisposition::Consume,
                    effect: None,
                    view: (phase == KeyEventPhase::Up).then_some(SessionView {
                        composing: false,
                        preedit_utf16: Vec::new(),
                        cursor_utf16: 0,
                        commit_utf16: Some(vec![20320]),
                        end_composition: true,
                        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                        candidate_update: CandidateUpdateKind::Replace,
                        candidates_selectable: true,
                        candidates: Vec::new(),
                    }),
                })
            };
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                    assert_eq!(read_request(&mut stream), make_request(phase));
                    write_response(&mut stream, &decision(phase));
                }
                assert_eq!(read_request(&mut stream), EngineRequest::Status);
                write_response(&mut stream, &status());
            });

            let client = EngineClient::start_on_pipe(
                "key-phase-test",
                Duration::from_secs(2),
                name,
            )
            .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                assert_eq!(
                    client.route_key(&make_request(phase)).unwrap(),
                    decision(phase)
                );
            }
            assert!(client.health().connected);
            assert_eq!(client.request(&EngineRequest::Status).unwrap(), status());

            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn a_probe_reply_can_stay_pending_while_the_key_connection_responds() {
            let name = pipe_name();
            let server_name = name.clone();
            let (seen_tx, seen_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                let mut side = accept(&server_name, false);
                assert!(matches!(read_request(&mut side), EngineRequest::Probe { .. }));
                seen_tx.send(()).unwrap();
                assert_eq!(read_request(&mut main), EngineRequest::Status);
                write_response(&mut main, &status());
                write_response(&mut side, &EngineResponse::Ack);
            });
            let client = EngineClient::start_on_pipe("independent-probe", Duration::from_secs(1), name).unwrap();
            assert!(client.wait_connected(Duration::from_secs(2)));
            let shared = Arc::clone(&client.shared);
            let probe = thread::spawn(move || super::probe(&shared));
            seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(matches!(client.request(&EngineRequest::Status), Ok(EngineResponse::Status(_))));
            probe.join().unwrap();
            assert!(client.health().connected);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn the_preview_is_delivered_before_the_server_sends_its_candidate_tail() {
            use yivacy_ipc::engine::UpdateResponse;
            let name = pipe_name();
            let server_name = name.clone();
            let (preview_tx, preview_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                let mut query = accept(&server_name, false);
                assert!(matches!(read_request(&mut query), EngineRequest::QueryCandidates { .. }));
                let candidates = (1..=128).map(|id| yivacy_ipc::CandidateItem {
                    id, text: id.to_string(), annotation: None,
                }).collect::<Vec<_>>();
                let mut view = SessionView { composing: true, preedit_utf16: vec![110], cursor_utf16: 1,
                    commit_utf16: None, end_composition: false,
                    teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                    candidate_update: CandidateUpdateKind::Replace, candidates_selectable: true,
                    candidates: candidates[..64].to_vec(),
                };
                write_response(&mut query, &EngineResponse::CandidatePreview(UpdateResponse {view:view.clone()}));
                preview_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                view.candidates = candidates[64..].to_vec();
                view.candidate_update = CandidateUpdateKind::Append;
                write_response(&mut query, &EngineResponse::Update(UpdateResponse {view}));
            });
            let client = EngineClient::start_on_pipe("preview-test", Duration::from_secs(2), name).unwrap();
            assert!(client.wait_connected(Duration::from_secs(2)));
            let response = client.request_handle().query_candidates_with_preview(1, |view| {
                assert_eq!(view.candidate_update, CandidateUpdateKind::Replace);
                assert_eq!(view.candidates.len(),64);
                assert_eq!(view.candidates[0].id,1);
                preview_tx.send(()).unwrap();
            }).unwrap();
            assert!(matches!(response,EngineResponse::Update(update)
                if update.view.candidate_update == CandidateUpdateKind::Append
                    && update.view.candidates.len() == 64
                    && update.view.candidates[0].id == 65));
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn preview_query_returns_an_empty_append_when_the_terminal_tail_is_empty() {
            let name = pipe_name();
            let server_name = name.clone();
            let (preview_tx, preview_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                let mut query = accept(&server_name, false);
                assert!(matches!(read_request(&mut query), EngineRequest::QueryCandidates { .. }));
                write_response(
                    &mut query,
                    &EngineResponse::CandidatePreview(UpdateResponse {
                        view: SessionView {
                            composing: true,
                            preedit_utf16: vec![110],
                            cursor_utf16: 1,
                            commit_utf16: None,
                            end_composition: false,
                            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                            candidate_update: CandidateUpdateKind::Replace,
                            candidates_selectable: true,
                            candidates: vec![yivacy_ipc::CandidateItem {
                                id: 1,
                                text: "你".to_owned(),
                                annotation: None,
                            }],
                        },
                    }),
                );
                preview_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                write_response(
                    &mut query,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: true,
                            preedit_utf16: vec![110],
                            cursor_utf16: 1,
                            commit_utf16: None,
                            end_composition: false,
                            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                            candidate_update: CandidateUpdateKind::Append,
                            candidates_selectable: true,
                            candidates: Vec::new(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe("empty-preview-tail", Duration::from_secs(2), name)
                .expect("start engine client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let response = client
                .request_handle()
                .query_candidates_with_preview(2, |view| {
                    assert_eq!(view.candidate_update, CandidateUpdateKind::Replace);
                    assert_eq!(view.candidates.len(), 1);
                    preview_tx.send(()).unwrap();
                })
                .expect("terminal response is an empty append");
            assert!(matches!(response, EngineResponse::Update(update)
                if update.view.candidate_update == CandidateUpdateKind::Append
                    && update.view.candidates.is_empty()));
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn cancellation_stops_a_preview_query_before_its_tail_arrives() {
            use yivacy_ipc::engine::UpdateResponse;
            let name = pipe_name();
            let server_name = name.clone();
            let (seen_tx, seen_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                let mut query = accept(&server_name, false);
                assert!(matches!(read_request(&mut query), EngineRequest::QueryCandidates { .. }));
                write_response(&mut query, &EngineResponse::CandidatePreview(UpdateResponse {view:SessionView {
                    composing:true,preedit_utf16:vec![110],cursor_utf16:1,commit_utf16:None,
                    end_composition:false,candidate_update:CandidateUpdateKind::Replace,candidates_selectable:true,
                    teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                    candidates:vec![yivacy_ipc::CandidateItem {id:1,text:"你".into(),annotation:None}],
                }}));
                release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            });
            let client = EngineClient::start_on_pipe("cancel-preview", Duration::from_secs(5), name).unwrap();
            assert!(client.wait_connected(Duration::from_secs(2)));
            let handle = client.request_handle();
            let query = thread::spawn(move || handle.query_candidates_with_preview(1, |_| {seen_tx.send(()).unwrap();}));
            seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            client.cancel_query();
            assert!(matches!(query.join().unwrap(), Err(EngineClientError::Io(_))));
            assert!(client.health().connected);
            release_tx.send(()).unwrap();
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn query_connection_does_not_delay_a_key_up() {
            let name = pipe_name();
            let server_name = name.clone();
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                let mut query = accept(&server_name, false);
                assert!(matches!(read_request(&mut query), EngineRequest::QueryCandidates { refresh_id: 17, .. }));
                started_tx.send(()).unwrap();
                assert!(matches!(read_request(&mut main), EngineRequest::RouteKeyEvent(KeyRouteRequest { phase: KeyEventPhase::Up, .. })));
                write_response(&mut main, &EngineResponse::KeyDecision(KeyDecisionResponse { disposition: KeyDisposition::Consume, effect: None, view: None }));
                release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                write_response(&mut query, &EngineResponse::Update(UpdateResponse { view: SessionView {
                    composing: true, preedit_utf16: vec![110], cursor_utf16: 1, commit_utf16: None,
                    end_composition: false, candidate_update: CandidateUpdateKind::Replace,
                    teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                    candidates_selectable: true, candidates: Vec::new(),
                } }));
            });
            let client = EngineClient::start_on_pipe("independent-query-test", Duration::from_secs(2), name).unwrap();
            assert!(client.wait_connected(Duration::from_secs(2)));
            let handle = client.request_handle();
            let query = thread::spawn(move || handle.query_candidates_with_preview(17, |_| {}));
            started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let result = client.route_key(&EngineRequest::RouteKeyEvent(KeyRouteRequest {
                stroke: KeyStrokeView { virtual_key: 78, unicode: Some('n'), ..KeyStrokeView::default() },
                phase: KeyEventPhase::Up,
                context: KeyContext { input_mode: InputMode::Chinese, viewport: None, navigation_pending: false },
            })).unwrap();
            assert!(matches!(result, EngineResponse::KeyDecision(_)));
            assert!(!query.is_finished(), "query is still deliberately held by the server");
            release_tx.send(()).unwrap();
            assert!(matches!(query.join().unwrap(), Ok(EngineResponse::Update(update))
                if update.view.candidate_update == CandidateUpdateKind::Replace));
            drop(client);
            server.join().unwrap();
        }

        fn probe_until_disconnected(client: &EngineClient) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while client.health().connected && Instant::now() < deadline {
                // The monitor may briefly own the connection, causing probe to skip.
                probe(&client.shared);
                thread::yield_now();
            }
            assert!(!client.health().connected);
        }

        fn wait_for_generation(client: &EngineClient, generation: u64) -> bool {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                let health = client.health();
                if health.connected && health.generation >= generation {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        }

        #[test]
        fn hanging_request_times_out_and_drops_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let (received_tx, received_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                received_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });

            let client = EngineClient::start_on_pipe("hang-test", Duration::from_millis(80), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let started = Instant::now();
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Timeout)
            ));
            assert!(started.elapsed() < Duration::from_millis(500));
            received_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(!client.health().connected);

            release_tx.send(()).unwrap();
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn all_engine_requests_share_the_callers_absolute_deadline() {
            let name = pipe_name();
            let server_name = name.clone();
            let (route_seen_tx, route_seen_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Attach(_)));
                thread::sleep(Duration::from_millis(150));
                write_response(
                    &mut stream,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: false,
                            preedit_utf16: Vec::new(),
                            cursor_utf16: 0,
                            commit_utf16: None,
                            end_composition: true,
                            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                            candidate_update: CandidateUpdateKind::Replace,
                            candidates_selectable: true,
                            candidates: Vec::new(),
                        },
                    }),
                );
                assert!(matches!(read_request(&mut stream), EngineRequest::RouteKeyEvent(_)));
                route_seen_tx.send(()).unwrap();
                let closed = read_frame_timeout(&mut stream, Duration::from_secs(1));
                assert!(matches!(closed, Ok(None)) || closed.is_err());
            });

            let client = EngineClient::start_on_pipe("shared-deadline-test", Duration::from_secs(2), name)
                .expect("start engine client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let deadline = Instant::now() + Duration::from_millis(600);
            let started = Instant::now();
            assert!(matches!(
                client.request_until(
                    &EngineRequest::Attach(yivacy_ipc::engine::AttachRequest {}),
                    deadline,
                ),
                Ok(EngineResponse::Update(_))
            ));
            assert!(started.elapsed() >= Duration::from_millis(100));

            let route = EngineRequest::RouteKeyEvent(KeyRouteRequest {
                stroke: KeyStrokeView {
                    virtual_key: u16::from(b'A'),
                    unicode: Some('a'),
                    ..KeyStrokeView::default()
                },
                phase: KeyEventPhase::Down,
                context: KeyContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                },
            });
            let second_started = Instant::now();
            assert!(matches!(
                client.request_until(&route, deadline),
                Err(EngineClientError::Timeout)
            ));
            let second_elapsed = second_started.elapsed();
            assert!(second_elapsed >= Duration::from_millis(350));
            assert!(second_elapsed < Duration::from_millis(700));
            route_seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(!client.health().connected, "timeout releases the backend owner");

            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn late_reply_on_timed_out_pipe_cannot_answer_the_next_request() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Status));
                thread::sleep(Duration::from_millis(180));
                let _ = write_frame_timeout(
                    &mut first,
                    &encode_engine_response(&status()).unwrap(),
                    Duration::from_secs(1),
                );
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Status));
                write_response(&mut second, &status());
            });

            let client = EngineClient::start_on_pipe("late-test", Duration::from_millis(70), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Timeout)
            ));
            assert!(wait_for_generation(&client, 2));
            let response = client
                .request(&EngineRequest::Status)
                .expect("second request");
            let EngineResponse::Status(_) = response else {
                panic!("expected status response");
            };
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn malformed_probe_response_disconnects_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                let _main = stream;
                let mut stream = accept(&server_name, false);
                assert!(matches!(read_request(&mut stream), EngineRequest::Probe { .. }));
                write_frame_timeout(&mut stream, b"{", Duration::from_secs(1)).unwrap();
            });

            let client = EngineClient::start_on_pipe("probe-format-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            probe_until_disconnected(&client);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn hello_required_probe_response_disconnects_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                let _main = stream;
                let mut stream = accept(&server_name, false);
                assert!(matches!(read_request(&mut stream), EngineRequest::Probe { .. }));
                write_response(&mut stream, &hello_required());
            });

            let client = EngineClient::start_on_pipe("probe-hello-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            probe_until_disconnected(&client);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn hello_required_response_disconnects_and_monitor_greets_again() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Status));
                write_response(&mut first, &hello_required());
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Status));
                write_response(&mut second, &status());
            });

            let client = EngineClient::start_on_pipe("hello-required-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Backend(error_code::HELLO_REQUIRED))
            ));
            assert!(!client.health().connected);
            assert!(wait_for_generation(&client, 2));
            let response = client
                .request(&EngineRequest::Status)
                .expect("request after greeting");
            assert!(matches!(response, EngineResponse::Status(_)));
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn reconnect_reopens_query_and_probe_pipes() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let accept = |first| {
                    PipeStream::server_timeout(&server_name, first, Duration::from_secs(3))
                        .expect("accept test connection")
                };
                for refresh_id in 1..=2 {
                    let mut main = accept(refresh_id == 1);
                    greet(&mut main);
                    let mut query = accept(false);
                    assert!(matches!(
                        read_request(&mut query),
                        EngineRequest::QueryCandidates { refresh_id: actual, .. } if actual == refresh_id
                    ));
                    write_response(&mut query, &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: false,
                            preedit_utf16: Vec::new(),
                            cursor_utf16: 0,
                            commit_utf16: None,
                            end_composition: true,
                            teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                            candidate_update: CandidateUpdateKind::Replace,
                            candidates_selectable: true,
                            candidates: Vec::new(),
                        },
                    }));
                    let mut probe = accept(false);
                    assert!(matches!(read_request(&mut probe), EngineRequest::Probe { .. }));
                    write_response(&mut probe, &EngineResponse::Ack);

                    assert!(matches!(read_request(&mut main), EngineRequest::Status));
                    if refresh_id == 2 {
                        write_response(&mut main, &status());
                    }
                }
            });

            let client = EngineClient::start_on_pipe("reconnect-all-pipes", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let handle = client.request_handle();
            handle.query_candidates_with_preview(1, |_| {}).expect("first query");
            probe(&client.shared);
            assert!(client.health().connected);
            assert!(client.request(&EngineRequest::Status).is_err());

            assert!(wait_for_generation(&client, 2));
            assert!(matches!(
                handle.query_candidates_with_preview(1, |_| panic!("stale query preview")),
                Err(EngineClientError::NotConnected)
            ));
            client.request_handle().query_candidates_with_preview(2, |_| {}).expect("first query after reconnect");
            probe(&client.shared);
            assert!(client.health().connected);
            assert!(matches!(client.request(&EngineRequest::Status), Ok(EngineResponse::Status(_))));
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn drop_cancels_a_monitor_probe_waiting_for_the_server() {
            let name = pipe_name();
            let server_name = name.clone();
            let (probe_tx, probe_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                let _main = stream;
                let mut stream = accept(&server_name, false);
                assert!(matches!(read_request(&mut stream), EngineRequest::Probe { .. }));
                probe_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });

            let client = EngineClient::start_on_pipe("drop-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(probe_rx.recv_timeout(Duration::from_secs(4)).is_ok());
            let started = Instant::now();
            drop(client);
            assert!(started.elapsed() < Duration::from_secs(1));
            release_tx.send(()).unwrap();
            server.join().unwrap();
        }

    };
    (notify) => {
        use super::ThreadNotifier;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };

        /// Dispatches the messages this thread already has, then yields briefly.
        fn pump_once() {
            let mut message = MSG::default();
            let mut dispatched = false;
            // SAFETY: the message is written by this call before it is dispatched.
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                // SAFETY: the message came from this thread's queue.
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                dispatched = true;
            }
            if !dispatched {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        #[test]
        fn a_posted_wake_runs_the_callback_on_the_owning_thread() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");

            assert!(notifier.waker().wake());
            let deadline = Instant::now() + Duration::from_secs(5);
            while runs.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                pump_once();
            }
            assert_eq!(runs.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn a_dropped_notifier_stops_its_callback() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");
            let waker = notifier.waker();
            drop(notifier);

            assert!(!waker.wake(), "a destroyed window cannot be woken");
            pump_once();
            assert_eq!(runs.load(Ordering::SeqCst), 0);
        }

    };
    (transport) => {
        use super::{CandidateTransport, OutboundMessage, OutboundQueue, QueuePush};
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::sync::mpsc::{self, Receiver};
        use std::sync::Arc;
        use std::thread::{self, JoinHandle};
        use std::time::{Duration, Instant};
        use yivacy_ipc::{
            decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
            CandidateNav, CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect,
            UiMessage,
        };
        use yivacy_winpipe::{read_frame, write_frame, PipeError, PipeStream};

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

        struct UiListener {
            stop: Arc<AtomicBool>,
            accepted: Receiver<PipeStream>,
            worker: Option<JoinHandle<()>>,
        }

        impl UiListener {
            fn start(name: String) -> Self {
                let stop = Arc::new(AtomicBool::new(false));
                let worker_stop = Arc::clone(&stop);
                let (accepted_tx, accepted) = mpsc::channel();
                let worker = thread::spawn(move || {
                    let mut first_instance = true;
                    while !worker_stop.load(Ordering::Acquire) {
                        match PipeStream::server_timeout(&name, first_instance, Duration::from_millis(100))
                        {
                            Ok(stream) => {
                                first_instance = false;
                                if accepted_tx.send(stream).is_err() {
                                    break;
                                }
                            }
                            Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut => {}
                            Err(_) if worker_stop.load(Ordering::Acquire) => break,
                            Err(_) => thread::sleep(Duration::from_millis(20)),
                        }
                    }
                });
                Self {
                    stop,
                    accepted,
                    worker: Some(worker),
                }
            }

            fn accept(&self) -> UiPeer {
                let stream = self
                    .accepted
                    .recv_timeout(Duration::from_secs(4))
                    .expect("TSF client connects to the UI listener");
                UiPeer::new(stream)
            }
        }

        impl Drop for UiListener {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
            }
        }

        struct UiPeer {
            stream: PipeStream,
            client_id: String,
        }

        impl UiPeer {
            fn new(mut stream: PipeStream) -> Self {
                let hello = read_message(&mut stream);
                let client_id = match hello {
                    UiMessage::Hello { client_id } => {
                        assert!(client_id.starts_with("tsf-"));
                        client_id
                    }
                    other => panic!("expected TSF Hello, got {other:?}"),
                };
                Self { stream, client_id }
            }

            fn send(&mut self, message: CandidateMessage) -> Result<(), PipeError> {
                let bytes = encode_ui_message(&UiMessage::Candidate(message)).unwrap();
                write_frame(&mut self.stream, &bytes)
            }

            fn receive(&mut self) -> CandidateMessage {
                match read_message(&mut self.stream) {
                    UiMessage::Candidate(message) => message,
                    other => panic!("expected candidate message, got {other:?}"),
                }
            }
        }

        fn read_message(stream: &mut PipeStream) -> UiMessage {
            let frame = read_frame(stream)
                .expect("pipe frame reads")
                .expect("peer is connected");
            decode_ui_message(&frame).expect("valid UI protocol frame")
        }

        fn pipe_name() -> String {
            format!(
                r"\\.\pipe\YivacyTest.Candidate.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn snapshot() -> CandidateSnapshot {
            CandidateSnapshot {
                revision: 0,
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: vec![yivacy_ipc::CandidateItem {
                    id: 4,
                    text: "书".to_owned(),
                    annotation: None,
                }],
            }
        }

        fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if predicate() {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(predicate(), "condition was not reached before timeout");
        }

        #[test]
        fn large_candidate_snapshots_are_sent_as_ordered_transfer_pages() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).unwrap();
            let mut ui = listener.accept();
            let mut state = snapshot();
            state.candidates = (1..=4_096).map(|id| yivacy_ipc::CandidateItem {
                id,
                text: "字".to_owned(),
                annotation: None,
            }).collect();
            assert!(transport.send_snapshot(state.clone()));
            let CandidateMessage::Snapshot { snapshot: first } = ui.receive() else { panic!("first batch"); };
            assert_eq!(first.candidates.len(), yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
            let mut received = first.candidates;
            while received.len() < state.candidates.len() {
                let CandidateMessage::CandidatePage { candidates } = ui.receive() else { panic!("append batch"); };
                assert!(!candidates.is_empty());
                assert!(candidates.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                received.extend(candidates);
            }
            assert_eq!(received, state.candidates);
        }

        #[test]
        fn larger_candidate_frames_are_sent_as_count_limited_pages() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).unwrap();
            let mut ui = listener.accept();
            let mut state = snapshot();
            state.candidates = (1..=80).map(|id| yivacy_ipc::CandidateItem {
                id,
                text: "字".repeat(1_024),
                annotation: None,
            }).collect();
            assert!(transport.send_snapshot(state.clone()));
            let CandidateMessage::Snapshot { snapshot: first } = ui.receive() else { panic!("first batch"); };
            assert_eq!(first.candidates.len(), yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
            let encoded = encode_ui_message(&UiMessage::Candidate(CandidateMessage::Snapshot {
                snapshot: first.clone(),
            }))
            .unwrap();
            assert!(encoded.len() > 64 * 1024);
            assert!(encoded.len() < yivacy_ipc::MAX_REQUEST_BYTES);
            let mut received = first.candidates;
            while received.len() < state.candidates.len() {
                let CandidateMessage::CandidatePage { candidates } = ui.receive() else { panic!("snapshot append batch"); };
                assert!(!candidates.is_empty());
                assert!(candidates.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                received.extend(candidates);
            }
            assert_eq!(received, state.candidates);

            let appended = (81..=160).map(|id| yivacy_ipc::CandidateItem {
                id,
                text: "字".repeat(1_024),
                annotation: None,
            }).collect::<Vec<_>>();
            assert!(transport.append_candidates(appended.clone()));
            let mut received_appended = Vec::new();
            while received_appended.len() < appended.len() {
                let CandidateMessage::CandidatePage { candidates } = ui.receive() else { panic!("candidate append page"); };
                assert!(!candidates.is_empty());
                assert!(candidates.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                received_appended.extend(candidates);
            }
            assert_eq!(received_appended, appended);
        }

        #[test]
        fn connects_to_ui_and_exchanges_snapshots_intents_actions_and_viewports() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, bound) = CandidateTransport::start_at(&name).expect("client starts");
            assert_eq!(bound, name);
            let mut ui = listener.accept();
            let client_id = ui.client_id.clone();

            assert!(transport.send_snapshot(snapshot()));
            let CandidateMessage::Snapshot { snapshot } = ui.receive() else {
                panic!("expected candidate snapshot");
            };
            assert!(snapshot.visible);

            let intent = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            assert!(transport.send_intent(intent.clone()));
            assert_eq!(
                ui.receive(),
                CandidateMessage::Intent {
                    intent: intent.clone()
                }
            );

            let woken = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&woken);
            transport.set_action_waker(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            let action = CandidateAction::Select {
                candidate_id: 4,
            };
            ui.send(CandidateMessage::Action {
                action: action.clone(),
                snapshot_revision: snapshot.revision,
            })
            .unwrap();
            wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 1);
            assert_eq!(transport.drain_actions(), vec![(snapshot.revision, action)]);
            assert!(transport.drain_actions().is_empty());

            let viewport = CandidateViewport {
                page_starts: vec![0],
                navigation_id: 0,
                page_index: 0,
                visible_ids: vec![4],
                selected_id: Some(4),
            };
            ui.send(CandidateMessage::Viewport {
                viewport: viewport.clone(),
            })
            .unwrap();
            let mut received = Vec::new();
            wait_until(Duration::from_secs(2), || {
                received = transport.drain_viewports();
                !received.is_empty()
            });
            assert_eq!(received, vec![viewport]);
            wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 2);

            drop(transport);
            drop(ui);
            drop(listener);
            assert!(!client_id.is_empty());
        }

        #[test]
        fn a_queued_click_expires_when_the_same_transport_replaces_its_list() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).unwrap();
            let mut ui = listener.accept();
            assert!(transport.send_snapshot(snapshot()));
            let CandidateMessage::Snapshot { snapshot: old } = ui.receive() else {
                panic!("expected the old snapshot");
            };
            ui.send(CandidateMessage::Action {
                action: CandidateAction::Select { candidate_id: 4 },
                snapshot_revision: old.revision,
            }).unwrap();
            wait_until(Duration::from_secs(2), || {
                !transport.shared.actions.lock().unwrap().is_empty()
            });

            let mut replacement = snapshot();
            replacement.candidates[0].text = "新候选".into();
            assert!(transport.send_snapshot(replacement));
            let CandidateMessage::Snapshot { snapshot: new } = ui.receive() else {
                panic!("expected the replacement snapshot");
            };
            let (revision, action) = transport.drain_actions().pop().unwrap();
            assert_eq!(action, CandidateAction::Select { candidate_id: new.candidates[0].id });
            assert!(!transport.is_current_snapshot(revision));
            assert!(transport.is_current_snapshot(new.revision));
        }

        #[test]
        fn reconnect_replays_latest_snapshot_and_discards_old_inbound_messages() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");

            let mut first = listener.accept();
            assert!(transport.send_snapshot(snapshot()));
            let CandidateMessage::Snapshot { snapshot } = first.receive() else {
                panic!("expected the initial snapshot");
            };
            assert!(snapshot.visible);
            let anchor = ScreenRect { left: 50, top: 60, right: 70, bottom: 80 };
            assert!(transport.send_anchor(anchor));
            assert_eq!(first.receive(), CandidateMessage::Anchor { anchor });

            let stale_action = CandidateAction::Cancel;
            first
                .send(CandidateMessage::Action {
                    action: stale_action,
                    snapshot_revision: snapshot.revision,
                })
                .unwrap();
            let stale_viewport = CandidateViewport {
                page_starts: vec![0],
                navigation_id: 0,
                page_index: 0,
                visible_ids: vec![4],
                selected_id: Some(4),
            };
            first
                .send(CandidateMessage::Viewport {
                    viewport: stale_viewport,
                })
                .unwrap();
            wait_until(Duration::from_secs(2), || {
                transport.shared.actions.lock().unwrap().len() == 1
                    && transport.shared.viewports.lock().unwrap().len() == 1
            });

            transport.remember_selection(Some(4));
            let first_client_id = first.client_id.clone();
            let disconnected_at = Instant::now();
            drop(first);
            wait_until(Duration::from_secs(2), || !transport.is_connected());

            let mut second = listener.accept();
            assert!(disconnected_at.elapsed() >= Duration::from_millis(100));
            assert_eq!(first_client_id, second.client_id);
            assert!(matches!(
                second.receive(),
                CandidateMessage::Snapshot { snapshot } if snapshot.visible && snapshot.anchor == anchor && snapshot.selected_id == Some(4)
            ));
            assert!(transport.drain_actions().is_empty());
            assert!(transport.drain_viewports().is_empty());

            let fresh_action = CandidateAction::Select { candidate_id: 4 };
            second
                .send(CandidateMessage::Action {
                    action: fresh_action.clone(),
                    snapshot_revision: snapshot.revision,
                })
                .unwrap();
            wait_until(Duration::from_secs(2), || {
                transport.shared.actions.lock().unwrap().len() == 1
            });
            assert_eq!(transport.drain_actions(), vec![(snapshot.revision, fresh_action)]);

            let fresh_viewport = CandidateViewport {
                page_starts: vec![0],
                navigation_id: 0,
                page_index: 0,
                visible_ids: vec![4],
                selected_id: Some(4),
            };
            second
                .send(CandidateMessage::Viewport {
                    viewport: fresh_viewport.clone(),
                })
                .unwrap();
            wait_until(Duration::from_secs(2), || {
                transport.shared.viewports.lock().unwrap().len() == 1
            });
            assert_eq!(transport.drain_viewports(), vec![fresh_viewport]);
        }

        #[test]
        fn state_updates_preserve_candidate_content_and_replay_metadata_on_reconnect() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut first = listener.accept();
            let mut initial = snapshot();
            assert!(transport.send_snapshot(initial.clone()));
            initial.revision = 1;
            assert_eq!(
                first.receive(),
                CandidateMessage::Snapshot {
                    snapshot: initial.clone()
                }
            );

            let state = CandidateStateUpdate {
                visible: true,
                selectable: false,
                anchor: ScreenRect {
                    left: 90,
                    top: 100,
                    right: 110,
                    bottom: 120,
                },
            };
            assert!(transport.send_state(state));
            assert_eq!(first.receive(), CandidateMessage::State { state });
            assert!(transport.send_state(state), "identical state is accepted as a no-op");
            assert!(transport.shared.outbound.state.lock().unwrap().messages.is_empty());

            drop(first);
            let mut second = listener.accept();
            let CandidateMessage::Snapshot { snapshot: replay } = second.receive() else {
                panic!("reconnect replays a full snapshot");
            };
            assert_eq!(replay.candidates, initial.candidates);
            assert_eq!(replay.visible, state.visible);
            assert_eq!(replay.selectable, state.selectable);
            assert_eq!(replay.anchor, state.anchor);
        }

        #[test]
        fn dropping_a_client_closes_its_connection_and_the_same_pipe_can_be_reused() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("first client starts");
            let mut first = listener.accept();
            drop(transport);

            let started = Instant::now();
            let closed = read_frame(&mut first.stream);
            assert!(matches!(closed, Ok(None)) || closed.is_err());
            assert!(started.elapsed() < Duration::from_secs(1));

            let (_second_transport, _) = CandidateTransport::start_at(&name).expect("second client starts");
            let second = listener.accept();
            assert_ne!(first.client_id, second.client_id);
        }

        #[test]
        fn a_slow_ui_does_not_block_snapshot_publication_on_the_tsf_thread() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let _ui = listener.accept(); // Keep the pipe open without reading any frames.

            let large_candidates = (0..48)
                .map(|index| yivacy_ipc::CandidateItem {
                    id: index + 1,
                    text: "x".repeat(900),
                    annotation: None,
                })
                .collect::<Vec<_>>();
            let started = Instant::now();
            for _ in 0..64 {
                let mut value = snapshot();
                value.candidates = large_candidates.clone();
                let _ = transport.send_snapshot(value);
            }
            assert!(started.elapsed() < Duration::from_secs(1));
        }

        #[test]
        fn overflowing_the_action_queue_preserves_accepted_actions() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut ui = listener.accept();
            let woken = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&woken);
            transport.set_action_waker(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });

            for candidate_id in 0..33 {
                let action = CandidateAction::Select {
                    candidate_id,
                };
                let _ = ui.send(CandidateMessage::Action { action, snapshot_revision: 1 });
            }
            wait_until(Duration::from_secs(2), || {
                woken.load(Ordering::SeqCst) >= 32
            });
            let accepted = transport.drain_actions();
            assert_eq!(accepted.len(), 32);
            assert!(matches!(
                accepted[0].1,
                CandidateAction::Select {
                    candidate_id: 0,
                    ..
                }
            ));
            assert!(matches!(
                accepted[31].1,
                CandidateAction::Select {
                    candidate_id: 31,
                    ..
                }
            ));
        }

        #[test]
        fn viewport_updates_keep_latest_arrival_across_navigation_reset() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut ui = listener.accept();

            for navigation_id in 0..=2 {
                ui.send(CandidateMessage::Viewport {
                    viewport: CandidateViewport {
                        page_starts: vec![0],
                        navigation_id,
                        page_index: 0,
                        visible_ids: vec![1],
                        selected_id: Some(1),
                    },
                })
                .unwrap();
            }
            // A new candidate view restarts navigation at zero. Its viewport
            // must replace a delayed viewport from the previous view.
            ui.send(CandidateMessage::Viewport {
                viewport: CandidateViewport {
                    page_starts: vec![0],
                    navigation_id: 0,
                    page_index: 0,
                    visible_ids: vec![1],
                    selected_id: Some(1),
                },
            })
            .unwrap();
            thread::sleep(Duration::from_millis(100));
            let received = transport.drain_viewports();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].navigation_id, 0);
            assert_eq!(received[0].selected_id, Some(1));
        }

        #[test]
        fn snapshot_coalescing_preserves_intent_order_and_visibility_boundaries() {
            let queue = OutboundQueue::new();
            let first = snapshot();
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(first.clone()))),
                QueuePush::Accepted
            );

            let intent = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            assert_eq!(
                queue.push(OutboundMessage::Intent(intent.clone())),
                QueuePush::Accepted
            );

            // Geometry changes after an intent must remain after it.
            let mut geometry_update = first.clone();
            geometry_update.anchor.left = 99;
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(geometry_update.clone()))),
                QueuePush::Accepted
            );

            let stop = AtomicBool::new(false);
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::Snapshot(value)) if *value == first
            ));
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::Intent(value)) if value == intent
            ));
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::Snapshot(value)) if *value == geometry_update
            ));

            // Visibility transitions remain ordering boundaries rather than being
            // folded into the newest visible snapshot.
            let mut hidden = snapshot();
            hidden.visible = false;
            let resumed = snapshot();
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(snapshot()))),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(hidden.clone()))),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(resumed.clone()))),
                QueuePush::Accepted
            );
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::Snapshot(value)) if value.visible
            ));
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::Snapshot(value)) if *value == hidden
            ));
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::Snapshot(value)) if *value == resumed
            ));
        }

        #[test]
        fn state_coalescing_preserves_visibility_transitions() {
            let queue = OutboundQueue::new();
            let anchor = ScreenRect {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4,
            };
            let first = CandidateStateUpdate {
                visible: true,
                selectable: false,
                anchor,
            };
            let latest = CandidateStateUpdate {
                selectable: true,
                ..first
            };
            let hidden = CandidateStateUpdate {
                visible: false,
                ..latest
            };
            assert_eq!(
                queue.push(OutboundMessage::State(first)),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push(OutboundMessage::State(latest)),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push(OutboundMessage::State(hidden)),
                QueuePush::Accepted
            );
            let stop = AtomicBool::new(false);
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::State(state)) if state == latest
            ));
            assert!(matches!(
                queue.pop(&stop),
                Some(OutboundMessage::State(state)) if state == hidden
            ));
        }

        #[test]
        fn disconnect_wakes_an_outbound_writer_waiting_for_a_message() {
            let queue = Arc::new(OutboundQueue::new());
            let stop = Arc::new(AtomicBool::new(false));
            let (started_tx, started_rx) = mpsc::channel();
            let worker_queue = Arc::clone(&queue);
            let worker_stop = Arc::clone(&stop);
            let worker = thread::spawn(move || {
                started_tx.send(()).unwrap();
                worker_queue.pop(&worker_stop)
            });
            started_rx.recv().unwrap();
            thread::sleep(Duration::from_millis(20));
            queue.disconnect_current();
            assert!(worker.join().unwrap().is_none());
        }

        #[test]
        fn outbound_overflow_keeps_queued_intents_for_reconnect_to_discard() {
            let queue = OutboundQueue::new();
            for navigation_id in 1..=32 {
                assert_eq!(
                    queue.push(OutboundMessage::Intent(CandidateIntent::new(
                        navigation_id,
                        CandidateNav::Move { delta: 1 },
                    ))),
                    QueuePush::Accepted
                );
            }
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(snapshot()))),
                QueuePush::Overflow
            );
            assert_eq!(queue.state.lock().unwrap().messages.len(), 32);
            assert!(queue
                .state
                .lock()
                .unwrap()
                .messages
                .iter()
                .all(|message| matches!(message, OutboundMessage::Intent(_))));
            assert!(queue.pop(&AtomicBool::new(false)).is_none());
        }

    };
    (language_bar) => {
        use super::{InputMode, LanguageBarState};
        use windows::Win32::UI::TextServices::{
            TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_NATIVE,
        };

        #[test]
        fn missing_compartment_values_keep_the_chinese_open_defaults() {
            let state = LanguageBarState::default();

            assert!(!state.update_from_values(None, None));
            assert_eq!(state.mode(), InputMode::Chinese);
            assert!(state.input_open());
            assert_eq!(state.generation(), 0);
        }

        #[test]
        fn conversion_and_open_values_refresh_independently() {
            let state = LanguageBarState::default();

            assert!(state.update_from_values(Some(TF_CONVERSIONMODE_NATIVE as i32), Some(0)));
            assert_eq!(state.mode(), InputMode::Chinese);
            assert!(!state.input_open());
            assert_eq!(state.generation(), 1);

            assert!(state.update_from_values(
                Some(TF_CONVERSIONMODE_ALPHANUMERIC as i32),
                Some(1)
            ));
            assert_eq!(state.mode(), InputMode::English);
            assert!(state.input_open());
            assert_eq!(state.generation(), 2);
        }

        #[test]
        fn an_unavailable_compartment_value_preserves_the_last_observed_state() {
            let state = LanguageBarState::default();
            state.update_from_values(None, Some(0));

            assert!(!state.update_from_values(None, None));
            assert_eq!(state.mode(), InputMode::Chinese);
            assert!(!state.input_open());
        }
    };
}

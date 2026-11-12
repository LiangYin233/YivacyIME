macro_rules! yivacy_tests {
    (candidate_pipe) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::sync::{Arc, Mutex};
        use std::time::Instant;
        use yivacy_ipc::candidate::{CandidateItem, CandidateNav, CandidateStateUpdate, ScreenRect};
        use yivacy_ipc::{
            decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, UiMessage,
        };
        use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeError};

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

        fn pipe_name() -> String {
            let serial = NEXT_PIPE.fetch_add(1, Ordering::Relaxed);
            format!(
                r"\\.\pipe\YivacyUiRouterTest-{}-{serial}",
                std::process::id()
            )
        }

        fn connect(name: &str, client_id: &str) -> PipeStream {
            let mut stream = PipeStream::connect(name, Duration::from_secs(2)).expect("connect UI pipe");
            let hello = UiMessage::Hello {
                client_id: client_id.to_owned(),
            };
            write_frame_timeout(
                &mut stream,
                &encode_ui_message(&hello).expect("encode hello"),
                Duration::from_secs(1),
            )
            .expect("write hello");
            stream
        }

        fn snapshot(candidate_id: u32, visible: bool) -> CandidateSnapshot {
            CandidateSnapshot {
                revision: 5,
                selected_id: None,
                visible,
                selectable: visible,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: vec![CandidateItem {
                    id: candidate_id,
                    text: format!("候选{candidate_id}"),
                    annotation: None,
                }],
            }
        }

        fn send_candidate(stream: &mut PipeStream, message: CandidateMessage) {
            let payload = encode_ui_message(&UiMessage::Candidate(message)).expect("encode candidate");
            write_frame_timeout(stream, &payload, Duration::from_secs(1)).expect("write candidate");
        }

        fn receive_connected(receiver: &mpsc::Receiver<CandidatePipeEvent>) -> PeerSender {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let event = receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("receive UI connection event");
                if let CandidatePipeEvent::Connected { peer } = event {
                    return peer;
                }
            }
        }

        fn receive_message(
            receiver: &mpsc::Receiver<CandidatePipeEvent>,
        ) -> (PeerSender, CandidateMessage) {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let event = receiver
                    .recv_timeout(remaining)
                    .expect("receive UI pipe event");
                if let CandidatePipeEvent::Message { peer, message } = event {
                    return (peer, message);
                }
            }
        }

        fn receive_disconnect(receiver: &mpsc::Receiver<CandidatePipeEvent>) -> (u64, String) {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let event = receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("receive disconnect event");
                if let CandidatePipeEvent::Disconnected {
                    connection,
                    client_id,
                } = event
                {
                    return (connection, client_id);
                }
            }
        }

        #[test]
        fn candidate_pages_publish_the_first_batch_before_the_tail_and_route_its_last_row() {
            let name = pipe_name();
            let (event_tx, event_rx) = mpsc::channel();
            let _listener = start_listener(name.clone(), move |event| {
                let _ = event_tx.send(event);
            }).unwrap();
            let mut host = connect(&name, "paged-host");
            let peer = receive_connected(&event_rx);
            let mut state = snapshot(1, true);
            state.candidates = (1..=4_096).map(|id| CandidateItem {
                id,
                text: "字".to_owned(),
                annotation: None,
            }).collect();
            let mut messages = state.clone().into_messages().into_iter();
            send_candidate(&mut host, messages.next().unwrap());
            let (received_peer, CandidateMessage::Snapshot { snapshot: received }) = receive_message(&event_rx) else { panic!("first batch"); };
            assert_eq!(received.candidates.len(), yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
            let mut routing = CandidateRouting::default();
            routing.connected(&peer);
            routing.apply_snapshot(&received_peer, &received);
            let revision = routing.snapshot_revision();
            for message in messages { send_candidate(&mut host, message); }
            while routing.snapshot().unwrap().candidates.len() < state.candidates.len() {
                let (peer, CandidateMessage::CandidatePage { candidates }) = receive_message(&event_rx) else { panic!("append batch"); };
                assert!(routing.append_candidates(&peer, &candidates).is_some());
            }
            assert_eq!(routing.snapshot().unwrap(), &state);
            routing.send_candidate_action(
                CandidateAction::Select { candidate_id: 4_096 },
                revision,
            ).unwrap();
            let frame = read_frame_timeout(&mut host, Duration::from_secs(2)).unwrap().unwrap();
            assert_eq!(decode_ui_message(&frame).unwrap(), UiMessage::Candidate(CandidateMessage::Action {
                action: CandidateAction::Select { candidate_id: 4_096 },
                snapshot_revision: state.revision,
            }));
        }

        #[test]
        fn disconnected_candidate_pages_are_discarded_before_reconnection() {
            let name = pipe_name();
            let (event_tx, event_rx) = mpsc::channel();
            let _listener = start_listener(name.clone(), move |event| {
                let _ = event_tx.send(event);
            }).unwrap();
            let mut host = connect(&name, "paged-host");
            receive_connected(&event_rx);
            send_candidate(&mut host, CandidateMessage::CandidatePage {
                candidates: vec![snapshot(1, true).candidates.remove(0); yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE],
            });
            assert!(matches!(receive_message(&event_rx).1, CandidateMessage::CandidatePage { .. }));
            host.shutdown();
            drop(host);
            assert!(matches!(event_rx.recv_timeout(Duration::from_secs(3)).unwrap(), CandidatePipeEvent::Disconnected { .. }));
            let mut host = connect(&name, "paged-host");
            receive_connected(&event_rx);
            let state = snapshot(2, true);
            send_candidate(&mut host, CandidateMessage::Snapshot { snapshot: state.clone() });
            let (_, CandidateMessage::Snapshot { snapshot: received }) = receive_message(&event_rx) else {
                panic!("new connection should publish its own snapshot");
            };
            assert_eq!(received, state);
        }

        #[test]
        fn layout_anchor_updates_only_the_current_owner_without_replacing_candidates() {
            let (owner_sender, _owner_receiver) = mpsc::sync_channel(1);
            let (other_sender, _other_receiver) = mpsc::sync_channel(1);
            let owner = PeerSender { connection: 1, client_id: "owner".into(), sender: Arc::new(Mutex::new(Some(owner_sender))) };
            let other = PeerSender { connection: 2, client_id: "other".into(), sender: Arc::new(Mutex::new(Some(other_sender))) };
            let mut routing = CandidateRouting::default();
            routing.connected(&owner);
            routing.connected(&other);
            let original = snapshot(11, true);
            routing.apply_snapshot(&owner, &original);
            let anchor = ScreenRect { left: 100, top: 200, right: 100, bottom: 220 };
            assert!(!routing.apply_anchor(&other, anchor));
            assert_eq!(routing.snapshot(), Some(&original));
            assert!(routing.apply_anchor(&owner, anchor));
            assert_eq!(routing.snapshot().unwrap().anchor, anchor);
            assert_eq!(routing.snapshot().unwrap().candidates, original.candidates);
            assert_eq!(routing.snapshot().unwrap().selected_id, original.selected_id);
        }

        #[test]
        fn candidate_state_updates_keep_rows_and_require_the_snapshot_owner() {
            let (owner_sender, owner_receiver) = mpsc::sync_channel(1);
            let (other_sender, _other_receiver) = mpsc::sync_channel(1);
            let owner = PeerSender { connection: 7, client_id: "owner".into(), sender: Arc::new(Mutex::new(Some(owner_sender))) };
            let other = PeerSender { connection: 8, client_id: "other".into(), sender: Arc::new(Mutex::new(Some(other_sender))) };
            let mut routing = CandidateRouting::default();
            routing.connected(&owner);
            routing.connected(&other);
            let original = snapshot(11, true);
            assert!(routing.apply_snapshot(&owner, &original));
            let rows = original.candidates.clone();
            let previous_revision = routing.revision();
            let snapshot_revision = routing.snapshot_revision();
            let state = CandidateStateUpdate {
                visible: false,
                selectable: false,
                anchor: ScreenRect { left: 100, top: 200, right: 100, bottom: 220 },
            };

            assert_eq!(routing.apply_state(&other, state), None);
            assert_eq!(routing.apply_state(&owner, state), Some(previous_revision + 1));
            let snapshot = routing.snapshot().unwrap();
            assert_eq!(snapshot.candidates, rows);
            assert_eq!((snapshot.visible, snapshot.selectable, snapshot.anchor),
                (false, false, state.anchor));
            assert_eq!(
                routing.send_candidate_action(CandidateAction::Cancel, snapshot_revision),
                Err(RoutingError::Unavailable),
            );

            let tail = CandidateItem { id: 12, text: "追加".into(), annotation: None };
            assert_eq!(routing.append_candidates(&owner, std::slice::from_ref(&tail)), Some(previous_revision + 2));
            assert_eq!(routing.snapshot().unwrap().candidates.last(), Some(&tail));

            let visible = CandidateStateUpdate { visible: true, ..state };
            assert_eq!(routing.apply_state(&owner, visible), Some(previous_revision + 3));
            assert_eq!(routing.snapshot().unwrap().candidates.len(), rows.len() + 1);
            assert_eq!(
                routing.send_candidate_action(CandidateAction::Cancel, snapshot_revision),
                Ok(()),
            );
            assert_eq!(
                owner_receiver.recv().unwrap(),
                UiMessage::Candidate(CandidateMessage::Action {
                    action: CandidateAction::Cancel,
                    snapshot_revision: original.revision,
                })
            );
        }

        #[test]
        fn tail_appends_keep_the_layout_generation_that_measured_the_current_page() {
            let (owner_sender, _owner_receiver) = mpsc::sync_channel(1);
            let owner = PeerSender {
                connection: 7,
                client_id: "owner".into(),
                sender: Arc::new(Mutex::new(Some(owner_sender))),
            };
            let mut routing = CandidateRouting::default();
            routing.connected(&owner);
            let original = snapshot(11, true);
            assert!(routing.apply_snapshot(&owner, &original));
            let published = routing.revision();
            assert_eq!(routing.layout_revision(), published);

            let tail = CandidateItem { id: 12, text: "追加".into(), annotation: None };
            assert_eq!(
                routing.append_candidates(&owner, std::slice::from_ref(&tail)),
                Some(published + 1)
            );
            assert_eq!(routing.layout_revision(), published);

            let anchor = ScreenRect { left: 100, top: 200, right: 100, bottom: 220 };
            assert!(routing.apply_anchor(&owner, anchor));
            assert_eq!(routing.layout_revision(), routing.revision());

            let state = CandidateStateUpdate { visible: true, selectable: false, anchor };
            let before_state = routing.revision();
            assert_eq!(routing.apply_state(&owner, state), Some(before_state + 1));
            assert_eq!(routing.layout_revision(), before_state + 1);

            assert!(routing.apply_snapshot(&owner, &snapshot(21, true)));
            assert_eq!(routing.layout_revision(), routing.revision());

            assert!(routing.disconnected(owner.connection, "owner"));
            assert_eq!(routing.layout_revision(), routing.revision());
        }

        #[test]
        fn two_hosts_route_in_arrival_order_to_the_current_connection_owner() {
            let name = pipe_name();
            let (event_tx, event_rx) = mpsc::channel();
            let _listener = start_listener(name.clone(), move |event| {
                let _ = event_tx.send(event);
            })
            .expect("start UI listener");
            let mut routing = CandidateRouting::default();

            let mut host_a = connect(&name, "host-a");
            let peer_a = receive_connected(&event_rx);
            assert!(!routing.connected(&peer_a));
            let mut host_b = connect(&name, "host-b");
            let peer_b = receive_connected(&event_rx);
            assert!(!routing.connected(&peer_b));

            let snapshot_a = snapshot(11, true);
            let mut snapshot_b = snapshot(11, true);
            snapshot_b.candidates[0].text = "另一个候选".into();
            send_candidate(
                &mut host_a,
                CandidateMessage::Snapshot {
                    snapshot: snapshot_a.clone(),
                },
            );
            let (received_peer_a, message_a) = receive_message(&event_rx);
            let CandidateMessage::Snapshot {
                snapshot: received_a,
            } = message_a
            else {
                panic!("host A should send a snapshot");
            };
            assert_eq!(received_peer_a.connection, peer_a.connection);
            assert_eq!(received_a, snapshot_a);
            assert!(routing
                .apply_snapshot(&received_peer_a, &received_a));
            let revision_a = routing.snapshot_revision();

            send_candidate(
                &mut host_b,
                CandidateMessage::Snapshot {
                    snapshot: snapshot_b.clone(),
                },
            );
            let (received_peer_b, message_b) = receive_message(&event_rx);
            let CandidateMessage::Snapshot {
                snapshot: received_b,
            } = message_b
            else {
                panic!("host B should send a snapshot");
            };
            assert_eq!(received_peer_b.connection, peer_b.connection);
            assert_eq!(received_b, snapshot_b);
            assert!(routing
                .apply_snapshot(&received_peer_b, &received_b));
            assert_eq!(
                routing.send_candidate_action(CandidateAction::Select { candidate_id: 11 }, revision_a),
                Err(RoutingError::Stale),
                "the previous host's click cannot select the same ID on host B",
            );
            let intent_a = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            send_candidate(
                &mut host_a,
                CandidateMessage::Intent {
                    intent: intent_a.clone(),
                },
            );
            let (intent_peer_a, message) = receive_message(&event_rx);
            let CandidateMessage::Intent { intent } = message else {
                panic!("host A should send an intent");
            };
            assert!(routing.route_intent(&intent_peer_a, &intent).is_none());

            let intent_b = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            send_candidate(
                &mut host_b,
                CandidateMessage::Intent {
                    intent: intent_b.clone(),
                },
            );
            let (intent_peer_b, message) = receive_message(&event_rx);
            let CandidateMessage::Intent { intent } = message else {
                panic!("host B should send an intent");
            };
            assert_eq!(
                routing.route_intent(&intent_peer_b, &intent).unwrap().navigation_id,
                1
            );

            send_candidate(&mut host_a, CandidateMessage::SettingsOpen);
            let (settings_peer, message) = receive_message(&event_rx);
            assert_eq!(settings_peer.connection, peer_a.connection);
            assert_eq!(message, CandidateMessage::SettingsOpen);

            send_candidate(
                &mut host_a,
                CandidateMessage::Snapshot {
                    snapshot: snapshot(11, false),
                },
            );
            let (hidden_peer, message) = receive_message(&event_rx);
            let CandidateMessage::Snapshot { snapshot } = message else {
                panic!("host A should send a hidden snapshot");
            };
            assert!(!routing.apply_snapshot(&hidden_peer, &snapshot));
            assert_eq!(routing.snapshot().unwrap(), &snapshot_b);

            let mut waiting = snapshot_b.clone();
            waiting.selectable = false;
            send_candidate(
                &mut host_b,
                CandidateMessage::Snapshot { snapshot: waiting },
            );
            let (waiting_peer, message) = receive_message(&event_rx);
            let CandidateMessage::Snapshot { snapshot: waiting } = message else {
                panic!("host B should publish a pending snapshot");
            };
            assert!(routing.apply_snapshot(&waiting_peer, &waiting));
            assert_eq!(
                routing.send_candidate_action(
                    CandidateAction::Select { candidate_id: 11 },
                    routing.snapshot_revision(),
                ),
                Err(RoutingError::Stale)
            );

            let ready = snapshot_b.clone();
            send_candidate(
                &mut host_b,
                CandidateMessage::Snapshot { snapshot: ready },
            );
            let (ready_peer, message) = receive_message(&event_rx);
            let CandidateMessage::Snapshot { snapshot: ready } = message else {
                panic!("host B should publish refreshed candidates");
            };
            assert!(routing.apply_snapshot(&ready_peer, &ready));
            assert_eq!(routing.snapshot().unwrap(), &snapshot_b);
            let revision_b = routing.snapshot_revision();
            assert_eq!(
                routing.send_candidate_action(CandidateAction::Select { candidate_id: 999 }, revision_b),
                Err(RoutingError::Invalid)
            );
            routing
                .send_candidate_action(CandidateAction::Select { candidate_id: 11 }, revision_b)
                .expect("send action to host B");
            let action_frame = read_frame_timeout(&mut host_b, Duration::from_secs(1))
                .expect("read routed action")
                .expect("action frame");
            assert_eq!(
                decode_ui_message(&action_frame).unwrap(),
                UiMessage::Candidate(CandidateMessage::Action {
                    action: CandidateAction::Select { candidate_id: 11 },
                    snapshot_revision: snapshot_b.revision,
                })
            );

            routing
                .send_candidate_action(CandidateAction::Cancel, revision_b)
                .expect("cancel applies to the current visible composition");
            let cancel_frame = read_frame_timeout(&mut host_b, Duration::from_secs(1))
                .expect("read routed cancel")
                .expect("cancel frame");
            assert_eq!(
                decode_ui_message(&cancel_frame).unwrap(),
                UiMessage::Candidate(CandidateMessage::Action {
                    action: CandidateAction::Cancel,
                    snapshot_revision: snapshot_b.revision,
                })
            );

            routing
                .send_candidate_viewport(yivacy_ipc::CandidateViewport {
                    page_starts: vec![0],
                    navigation_id: 4,
                    page_index: 0,
                    visible_ids: vec![11],
                    selected_id: Some(11),
                })
                .expect("send viewport to host B");
            let frame = read_frame_timeout(&mut host_b, Duration::from_secs(1))
                .unwrap()
                .unwrap();
            assert!(matches!(
                decode_ui_message(&frame).unwrap(),
                UiMessage::Candidate(CandidateMessage::Viewport { viewport })
                    if viewport.navigation_id == 4 && viewport.visible_ids == vec![11]
            ));

            assert!(matches!(
                read_frame_timeout(&mut host_a, Duration::from_millis(120)),
                Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut
            ));
            drop(host_a);
            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, peer_a.connection);
            assert_eq!(client_id, "host-a");
            assert!(!routing.disconnected(disconnected, &client_id));
            assert_eq!(routing.snapshot().unwrap(), &snapshot_b);

            host_b.shutdown();
            drop(host_b);
            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, peer_b.connection);
            assert!(routing.disconnected(disconnected, &client_id));
            assert!(routing.snapshot().is_none());
        }

        #[test]
        fn the_same_candidate_owner_can_hide_its_surface_after_focus_loss() {
            let name = pipe_name();
            let (event_tx, event_rx) = mpsc::channel();
            let _listener = start_listener(name.clone(), move |event| {
                let _ = event_tx.send(event);
            })
            .expect("start UI listener");
            let mut routing = CandidateRouting::default();
            let mut host = connect(&name, "host-a");
            let peer = receive_connected(&event_rx);
            routing.connected(&peer);

            for visible in [true, false] {
                let value = snapshot(11, visible);
                send_candidate(
                    &mut host,
                    CandidateMessage::Snapshot {
                        snapshot: value.clone(),
                    },
                );
                let (received_peer, message) = receive_message(&event_rx);
                let CandidateMessage::Snapshot { snapshot: received } = message else {
                    panic!("host should send a candidate snapshot");
                };
                assert_eq!(received_peer.connection, peer.connection);
                assert_eq!(received, value);
                assert!(routing.apply_snapshot(&received_peer, &received));
                assert_eq!(routing.snapshot().unwrap().visible, visible);
            }
            assert!(!routing.snapshot().unwrap().visible);
        }

        #[test]
        fn reconnect_replaces_the_old_connection_for_a_stable_client_id() {
            let name = pipe_name();
            let (event_tx, event_rx) = mpsc::channel();
            let _listener = start_listener(name.clone(), move |event| {
                let _ = event_tx.send(event);
            })
            .expect("start UI listener");
            let mut routing = CandidateRouting::default();

            let mut old_stream = connect(&name, "stable-host");
            let old_peer = receive_connected(&event_rx);
            assert!(!routing.connected(&old_peer));
            send_candidate(
                &mut old_stream,
                CandidateMessage::Snapshot {
                    snapshot: snapshot(1, true),
                },
            );
            let (peer, message) = receive_message(&event_rx);
            let CandidateMessage::Snapshot { snapshot: old_snapshot } = message else {
                panic!("old connection should send a snapshot");
            };
            assert!(routing.apply_snapshot(&peer, &old_snapshot));

            let before_reconnect = routing.revision();
            let mut new_stream = connect(&name, "stable-host");
            let new_peer = receive_connected(&event_rx);
            assert_ne!(new_peer.connection, old_peer.connection);
            assert!(routing.connected(&new_peer));
            assert!(routing.snapshot().is_none());
            assert_eq!(routing.revision(), before_reconnect + 1);

            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, old_peer.connection);
            assert_eq!(client_id, "stable-host");
            assert!(!routing.disconnected(disconnected, &client_id));
            assert_eq!(routing.revision(), before_reconnect + 1);

            send_candidate(
                &mut new_stream,
                CandidateMessage::Snapshot {
                    snapshot: snapshot(2, true),
                },
            );
            let (peer, message) = receive_message(&event_rx);
            assert_eq!(peer.connection, new_peer.connection);
            let CandidateMessage::Snapshot { snapshot: new_snapshot } = message else {
                panic!("new connection should send a snapshot");
            };
            assert!(routing.apply_snapshot(&peer, &new_snapshot));
            assert_eq!(routing.snapshot().unwrap().candidates[0].id, 2);

            let before_disconnect = routing.revision();
            new_stream.shutdown();
            drop(new_stream);
            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, new_peer.connection);
            assert!(routing.disconnected(disconnected, &client_id));
            assert!(routing.snapshot().is_none());
            assert_eq!(routing.revision(), before_disconnect + 1);
        }

    };

    (candidate_geometry) => {
        use super::*;
        use yivacy_ipc::ScreenRect;
        #[test]
        fn candidate_window_width_respects_the_work_area_and_minimum() {
            assert_eq!(candidate_window_width(0, 1_200), 320);
            assert_eq!(candidate_window_width(320, 1_200), 320);
            assert_eq!(candidate_window_width(500, 1_200), 500);
            assert_eq!(candidate_window_width(2_000, 1_200), 1_200);
            assert_eq!(candidate_window_width(0, 300), 300);
        }

        #[test]
        fn candidate_window_height_respects_the_work_area_and_maximum() {
            assert_eq!(candidate_window_height(0, 1_000), 92);
            assert_eq!(candidate_window_height(92, 1_000), 92);
            assert_eq!(candidate_window_height(361, 1_000), 360);
            assert_eq!(candidate_window_height(0, 60), 60);
        }

        #[test]
        fn candidate_window_limits_convert_physical_work_area_using_monitor_scale() {
            let limits = candidate_window_limits_for_display(CandidateDisplay {
                work_area: CandidateWorkArea {
                    left: -1_536,
                    top: 40,
                    right: 0,
                    bottom: 1_000,
                },
                scale_factor: 1.5,
                anchor: ScreenRect::default(),
            });

            assert_eq!(limits.max_window_width, 1_024);
            assert_eq!(limits.max_window_height, 640);
        }

        #[test]
        fn candidate_window_position_follows_anchor_work_area_and_scale() {
            for (
                scenario,
                (left, top, right, bottom),
                (work_left, work_top, work_right, work_bottom),
                (width, height),
                scale_factor,
                expected,
            ) in [
                (
                    "center", (240, 180, 280, 210), (0, 0, 1_920, 1_040),
                    (320, 92), 1.0, (220, 192),
                ),
                (
                    "top_left", (5, 5, 25, 25), (0, 0, 1_000, 800),
                    (320, 92), 1.0, (0, 7),
                ),
                (
                    "right", (950, 400, 970, 420), (0, 0, 1_000, 800),
                    (320, 92), 1.0, (670, 402),
                ),
                (
                    "bottom_right", (1_850, 980, 1_880, 1_010), (0, 0, 1_920, 1_040),
                    (600, 92), 1.0, (1_300, 916),
                ),
                (
                    "negative_coordinates", (-1_910, 30, -1_880, 50), (-1_920, 40, 0, 1_040),
                    (500, 92), 1.0, (-1_920, 40),
                ),
                (
                    "high_dpi", (1_000, 200, 1_060, 230), (0, 0, 1_920, 1_040),
                    (600, 138), 1.5, (970, 203),
                ),
            ] {
                let position = candidate_window_position(
                    ScreenRect { left, top, right, bottom },
                    CandidateWorkArea {
                        left: work_left,
                        top: work_top,
                        right: work_right,
                        bottom: work_bottom,
                    },
                    tauri::PhysicalSize::new(width, height),
                    scale_factor,
                );

                assert_eq!((position.x, position.y), expected, "{scenario}");
            }
        }

        #[test]
        fn invalid_candidate_anchor_falls_back_to_cursor_then_work_area_center() {
            let work_area = CandidateWorkArea {
                left: -1_920,
                top: 40,
                right: 0,
                bottom: 1_040,
            };

            assert_eq!(
                candidate_fallback_anchor(Some((-200, 500)), work_area),
                ScreenRect {
                    left: -200,
                    top: 520,
                    right: -200,
                    bottom: 520,
                }
            );
            assert_eq!(
                candidate_fallback_anchor(None, work_area),
                ScreenRect {
                    left: -960,
                    top: 540,
                    right: -960,
                    bottom: 540,
                }
            );
        }

        #[test]
        fn unchanged_candidate_geometry_does_not_schedule_window_updates() {
            let display = CandidateDisplay {
                work_area: CandidateWorkArea {
                    left: -1_920,
                    top: 40,
                    right: 0,
                    bottom: 1_040,
                },
                scale_factor: 1.0,
                anchor: ScreenRect {
                    left: -800,
                    top: 400,
                    right: -780,
                    bottom: 420,
                },
            };
            let size = tauri::PhysicalSize::new(420, 92);
            let position = candidate_window_position(
                display.anchor,
                display.work_area,
                size,
                display.scale_factor,
            );
            let plan = candidate_window_geometry_plan(display, size, Some(position), size);

            assert_eq!(plan.target_size, size);
            assert_eq!(plan.target_position, position);
            assert!(!plan.update);
        }

        #[test]
        fn candidate_geometry_resizes_and_repositions_only_when_needed() {
            let display = CandidateDisplay {
                work_area: CandidateWorkArea {
                    left: 0,
                    top: 0,
                    right: 1_000,
                    bottom: 800,
                },
                scale_factor: 1.0,
                anchor: ScreenRect {
                    left: 950,
                    top: 400,
                    right: 970,
                    bottom: 420,
                },
            };
            let current_size = tauri::PhysicalSize::new(320, 92);
            let current_position = tauri::PhysicalPosition::new(0, 0);
            let target_size = tauri::PhysicalSize::new(600, 120);
            let plan = candidate_window_geometry_plan(
                display,
                current_size,
                Some(current_position),
                target_size,
            );

            assert_eq!(plan.target_size, target_size);
            assert!(plan.update);
            assert_eq!(
                (plan.target_position.x, plan.target_position.y),
                (390, 402),
            );
        }
    };

    (candidate_window) => {
        use super::candidate_content_size_is_current;
        use yivacy_ipc::{CandidateItem, CandidateSnapshot, ScreenRect};

        #[test]
        fn content_size_opens_a_page_measured_in_the_current_layout_generation() {
            let measured = CandidateSnapshot {
                revision: 0,
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: vec![CandidateItem {
                    id: 1,
                    text: "候选".to_owned(),
                    annotation: None,
                }],
            };
            assert!(candidate_content_size_is_current(Some(&measured), 1, 1, 1));
            assert!(!candidate_content_size_is_current(None, 1, 1, 1));

            // Tail appends advance the revision without replacing the measured
            // page, so the first page can open while the tail is still arriving.
            assert!(candidate_content_size_is_current(Some(&measured), 1, 4, 1));
            assert!(candidate_content_size_is_current(Some(&measured), 1, 4, 4));

            // The caret can stay in place across several edits. A report from a
            // replaced candidate list belongs to a closed generation.
            let mut current = measured.clone();
            current.candidates[0].text = "新候选".to_owned();
            assert!(!candidate_content_size_is_current(Some(&current), 6, 6, 5));

            current.candidates.clear();
            assert!(!candidate_content_size_is_current(Some(&current), 7, 7, 7));

            current = measured.clone();
            current.visible = false;
            assert!(!candidate_content_size_is_current(Some(&current), 8, 8, 8));

            current = measured.clone();
            current.anchor.left = 100;
            assert!(!candidate_content_size_is_current(Some(&current), 9, 9, 8));
            assert!(candidate_content_size_is_current(Some(&current), 9, 9, 9));

            current = measured.clone();
            current.selectable = false;
            assert!(!candidate_content_size_is_current(Some(&current), 10, 10, 9));
            assert!(candidate_content_size_is_current(Some(&current), 10, 10, 10));
        }

        #[test]
        fn candidate_window_is_not_focusable_and_hidden_settings_do_not_take_initial_focus() {
            let config: tauri::Config =
                serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
            let candidate = config.app.windows.iter()
                .find(|window| window.label == "candidate").unwrap();
            assert!(!candidate.focus);
            assert!(!candidate.focusable);
            let settings = config.app.windows.iter()
                .find(|window| window.label == "settings").unwrap();
            assert!(!settings.focus);
        }

    };

    (ui_preferences) => {
        use garde::Validate;
        use crate::ui_preferences::CandidateUiConfig;

        #[test]
        fn candidate_page_size_accepts_selection_digits() {
            assert_eq!(CandidateUiConfig::default().candidates_per_page, 7);
            for candidates_per_page in [1, 9] {
                assert!(CandidateUiConfig { candidates_per_page, ..Default::default() }.validate().is_ok());
            }
            for candidates_per_page in [0, 10] {
                assert!(CandidateUiConfig { candidates_per_page, ..Default::default() }.validate().is_err());
            }
        }

        #[test]
        fn every_declared_candidate_palette_is_valid() {
            let themes = super::CANDIDATE_THEMES.as_slice();
            let unique: std::collections::HashSet<&str> =
                themes.iter().map(|theme| theme.id.as_str()).collect();
            assert_eq!(unique.len(), themes.len());

            for theme in themes {
                let config = CandidateUiConfig {
                    colors: theme.colors.clone(),
                    ..CandidateUiConfig::default()
                };
                assert!(config.validate().is_ok(), "palette {} must validate", theme.id);
            }

            let invalid = CandidateUiConfig {
                colors: super::CandidateColors {
                    background: "#GGGGGG".into(),
                    ..CandidateUiConfig::default().colors
                },
                ..CandidateUiConfig::default()
            };
            assert!(invalid.validate().is_err());
        }

    };
}

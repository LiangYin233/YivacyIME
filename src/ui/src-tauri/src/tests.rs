macro_rules! yivacy_tests {
    (candidate_pipe) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::time::Instant;
        use yivacy_ipc::candidate::{CandidateItem, CandidateNav, ScreenRect};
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
                    ordinal: 1,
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
        fn candidate_pages_publish_one_complete_snapshot_and_route_its_last_row() {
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
                ordinal: id as u16,
                text: "字".to_owned(),
                annotation: None,
            }).collect();
            assert!(encode_ui_message(&UiMessage::Candidate(CandidateMessage::Snapshot {
                snapshot: state.clone(),
            })).is_err());
            for message in state.clone().into_messages() {
                send_candidate(&mut host, message);
            }
            let (received_peer, CandidateMessage::Snapshot { snapshot: received }) = receive_message(&event_rx) else {
                panic!("pages should publish only the completed snapshot");
            };
            assert_eq!(received, state);
            let mut routing = CandidateRouting::default();
            routing.connected(&peer);
            routing.apply_snapshot(&received_peer, received).unwrap();
            routing.send_candidate_message(CandidateMessage::Action {
                action: CandidateAction::Select { candidate_id: 4_096 },
            }).unwrap();
            let frame = read_frame_timeout(&mut host, Duration::from_secs(2)).unwrap().unwrap();
            assert_eq!(decode_ui_message(&frame).unwrap(), UiMessage::Candidate(CandidateMessage::Action {
                action: CandidateAction::Select { candidate_id: 4_096 },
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
            let (sender, _) = mpsc::sync_channel(1);
            let owner = PeerSender { connection: 1, client_id: "owner".into(), sender: sender.clone() };
            let other = PeerSender { connection: 2, client_id: "other".into(), sender };
            let mut routing = CandidateRouting::default();
            routing.connected(&owner);
            routing.connected(&other);
            let original = snapshot(11, true);
            routing.apply_snapshot(&owner, original.clone()).unwrap();
            let anchor = ScreenRect { left: 100, top: 200, right: 100, bottom: 220 };
            assert!(!routing.apply_anchor(&other, anchor));
            assert_eq!(routing.snapshot(), Some(&original));
            assert!(routing.apply_anchor(&owner, anchor));
            assert_eq!(routing.snapshot().unwrap().anchor, anchor);
            assert_eq!(routing.snapshot().unwrap().candidates, original.candidates);
            assert_eq!(routing.snapshot().unwrap().selected_id, original.selected_id);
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
            let snapshot_b = snapshot(11, true);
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
                .apply_snapshot(&received_peer_a, received_a)
                .unwrap());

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
                .apply_snapshot(&received_peer_b, received_b)
                .unwrap());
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
            assert!(!routing.apply_snapshot(&hidden_peer, snapshot).unwrap());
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
            assert!(routing.apply_snapshot(&waiting_peer, waiting).unwrap());
            assert_eq!(
                routing.send_candidate_message(CandidateMessage::Action {
                    action: CandidateAction::Select { candidate_id: 11 },
                }),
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
            assert!(routing.apply_snapshot(&ready_peer, ready).unwrap());
            assert_eq!(routing.snapshot().unwrap(), &snapshot_b);
            assert_eq!(
                routing.send_candidate_message(CandidateMessage::Action {
                    action: CandidateAction::Select { candidate_id: 999 },
                }),
                Err(RoutingError::Invalid)
            );
            routing
                .send_candidate_message(CandidateMessage::Action {
                    action: CandidateAction::Select { candidate_id: 11 },
                })
                .expect("send action to host B");
            let action_frame = read_frame_timeout(&mut host_b, Duration::from_secs(1))
                .expect("read routed action")
                .expect("action frame");
            assert_eq!(
                decode_ui_message(&action_frame).unwrap(),
                UiMessage::Candidate(CandidateMessage::Action {
                    action: CandidateAction::Select { candidate_id: 11 },
                })
            );

            routing
                .send_candidate_message(CandidateMessage::Action {
                    action: CandidateAction::Cancel,
                })
                .expect("late cancel applies to the current visible composition");
            let cancel_frame = read_frame_timeout(&mut host_b, Duration::from_secs(1))
                .expect("read routed cancel")
                .expect("cancel frame");
            assert_eq!(
                decode_ui_message(&cancel_frame).unwrap(),
                UiMessage::Candidate(CandidateMessage::Action {
                    action: CandidateAction::Cancel,
                })
            );

            routing
                .send_candidate_message(CandidateMessage::Viewport {
                    viewport: yivacy_ipc::CandidateViewport {
                        page_starts: vec![0],
                        navigation_id: 4,
                        page_index: 0,
                        page_count: 1,
                        visible_ids: vec![11],
                        selected_id: Some(11),
                    },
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
                assert!(routing.apply_snapshot(&received_peer, received).unwrap());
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
            assert!(routing
                .apply_snapshot(
                    &peer,
                    match message {
                        CandidateMessage::Snapshot { snapshot } => snapshot,
                        _ => panic!("old connection should send a snapshot"),
                    }
                )
                .unwrap());

            let mut new_stream = connect(&name, "stable-host");
            let new_peer = receive_connected(&event_rx);
            assert_ne!(new_peer.connection, old_peer.connection);
            assert!(routing.connected(&new_peer));
            assert!(routing.snapshot().is_none());

            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, old_peer.connection);
            assert_eq!(client_id, "stable-host");
            assert!(!routing.disconnected(disconnected, &client_id));

            send_candidate(
                &mut new_stream,
                CandidateMessage::Snapshot {
                    snapshot: snapshot(2, true),
                },
            );
            let (peer, message) = receive_message(&event_rx);
            assert_eq!(peer.connection, new_peer.connection);
            assert!(routing
                .apply_snapshot(
                    &peer,
                    match message {
                        CandidateMessage::Snapshot { snapshot } => snapshot,
                        _ => panic!("new connection should send a snapshot"),
                    }
                )
                .unwrap());
            assert_eq!(routing.snapshot().unwrap().candidates[0].id, 2);

            new_stream.shutdown();
            drop(new_stream);
            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, new_peer.connection);
            assert!(routing.disconnected(disconnected, &client_id));
            assert!(routing.snapshot().is_none());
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
        fn candidate_window_stays_below_a_center_anchor_when_room_is_available() {
            let position = candidate_window_position(
                ScreenRect {
                    left: 240,
                    top: 180,
                    right: 280,
                    bottom: 210,
                },
                CandidateWorkArea {
                    left: 0,
                    top: 0,
                    right: 1_920,
                    bottom: 1_040,
                },
                tauri::PhysicalSize::new(320, 92),
                1.0,
            );

            assert_eq!((position.x, position.y), (220, 192));
        }

        #[test]
        fn candidate_window_clamps_at_the_top_and_left_work_area_edges() {
            let position = candidate_window_position(
                ScreenRect {
                    left: 5,
                    top: 5,
                    right: 25,
                    bottom: 25,
                },
                CandidateWorkArea {
                    left: 0,
                    top: 0,
                    right: 1_000,
                    bottom: 800,
                },
                tauri::PhysicalSize::new(320, 92),
                1.0,
            );

            assert_eq!((position.x, position.y), (0, 7));
        }

        #[test]
        fn candidate_window_moves_left_near_the_right_work_area_edge() {
            let position = candidate_window_position(
                ScreenRect {
                    left: 950,
                    top: 400,
                    right: 970,
                    bottom: 420,
                },
                CandidateWorkArea {
                    left: 0,
                    top: 0,
                    right: 1_000,
                    bottom: 800,
                },
                tauri::PhysicalSize::new(320, 92),
                1.0,
            );

            assert_eq!((position.x, position.y), (670, 402));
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
        fn candidate_window_flips_up_and_left_near_the_bottom_right_edges() {
            let position = candidate_window_position(
                ScreenRect {
                    left: 1_850,
                    top: 980,
                    right: 1_880,
                    bottom: 1_010,
                },
                CandidateWorkArea {
                    left: 0,
                    top: 0,
                    right: 1_920,
                    bottom: 1_040,
                },
                tauri::PhysicalSize::new(600, 92),
                1.0,
            );

            assert_eq!((position.x, position.y), (1_300, 916));
        }

        #[test]
        fn candidate_window_clamps_inside_a_negative_coordinate_monitor_work_area() {
            let position = candidate_window_position(
                ScreenRect {
                    left: -1_910,
                    top: 30,
                    right: -1_880,
                    bottom: 50,
                },
                CandidateWorkArea {
                    left: -1_920,
                    top: 40,
                    right: 0,
                    bottom: 1_040,
                },
                tauri::PhysicalSize::new(500, 92),
                1.0,
            );

            assert_eq!((position.x, position.y), (-1_920, 40));
        }

        #[test]
        fn candidate_window_position_scales_shadow_padding_on_high_dpi_displays() {
            let position = candidate_window_position(
                ScreenRect {
                    left: 1_000,
                    top: 200,
                    right: 1_060,
                    bottom: 230,
                },
                CandidateWorkArea {
                    left: 0,
                    top: 0,
                    right: 1_920,
                    bottom: 1_040,
                },
                tauri::PhysicalSize::new(600, 138),
                1.5,
            );

            assert_eq!((position.x, position.y), (970, 203));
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
        fn content_size_only_opens_the_current_nonempty_visible_snapshot() {
            let measured = CandidateSnapshot {
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: vec![CandidateItem {
                    id: 1,
                    ordinal: 1,
                    text: "候选".to_owned(),
                    annotation: None,
                }],
            };
            assert!(candidate_content_size_is_current(Some(&measured), &measured));
            assert!(!candidate_content_size_is_current(None, &measured));

            let mut current = measured.clone();
            current.candidates.clear();
            assert!(!candidate_content_size_is_current(Some(&current), &current));
            assert!(!candidate_content_size_is_current(Some(&current), &measured));
            current = measured.clone();
            current.visible = false;
            assert!(!candidate_content_size_is_current(Some(&current), &measured));
            assert!(!candidate_content_size_is_current(Some(&current), &current));

            // The caret can stay in place across several edits. Matching only
            // the anchor would accept these reports from a previous input.
            current = measured.clone();
            current.candidates[0].text = "新候选".to_owned();
            assert!(!candidate_content_size_is_current(Some(&current), &measured));
            current = measured.clone();
            current.selectable = false;
            assert!(!candidate_content_size_is_current(Some(&current), &measured));
            assert!(candidate_content_size_is_current(Some(&current), &current));
            current = measured.clone();
            current.anchor.left = 100;
            assert!(!candidate_content_size_is_current(Some(&current), &measured));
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
    (dictionary_management) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::path::PathBuf;

        static NEXT_DICTIONARY_TEST: AtomicU64 = AtomicU64::new(1);

        struct TemporaryDataRoot {
            path: PathBuf,
            root: DataRoot,
        }

        impl TemporaryDataRoot {
            fn new() -> Self {
                let path = std::env::temp_dir().join(format!(
                    "yivacy-ui-dictionary-{}-{}",
                    std::process::id(),
                    NEXT_DICTIONARY_TEST.fetch_add(1, Ordering::Relaxed)
                ));
                let root = DataRoot::from_path(&path).expect("temporary path should be absolute");
                root.ensure_layout().expect("temporary data root should be created");
                Self { path, root }
            }
        }

        impl Drop for TemporaryDataRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }

        fn dictionary_settings() -> SettingsStateStore {
            SettingsStateStore(Arc::new(Mutex::new(Some(SettingsState {
                candidate_ui: CandidateUiConfig::default(),
                learning_enabled: true,
                default_dictionary_enabled: true,
                max_correction_edits: 1,
                user_context_weight_percent: 20,
                boundary_penalty_units: 32,
                data_dir: "test-data".to_owned(),
                log_level: "warn".to_owned(),
                dictionaries: Vec::new(),
                octagram_models: Vec::new(),
                user_dictionary_counts: None,
                key_mapping_json: "[]".to_owned(),
            }))))
        }

        fn valid_dictionary_pack() -> Vec<u8> {
            // One `词`/`ci` row compiled by `yivacy-cli dict import-jsonl`.
            const PACK_HEX: &str = concat!(
                "59565000010040000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000010000000000000000000000040068000000000000001c",
                "030000000000000100000000000000e38fe5490100000000000000000059444931010040001500000001000000010000000100000001000000000000000200000002000000010000000000",
                "000001000000000000001c0300000000000001000000e801000008000000020000008770977702000000f00100000300000003000000b10726e203000000f8010000040000000100000079",
                "b8f899040000000002000004000000010000001cdf4421050000000802000001000000010000001bdf05a5060000001002000008000000020000000cb89edd070000001802000002000000",
                "01000000ff12d941080000002002000004000000010000001cdf442109000000280200000800000002000000e2172bcf0a00000030020000020000000200000067f3673b0b000000380200",
                "0008000000020000000cb89edd0c0000004002000004000000010000001cdf44210d000000480200000000000000000000000000000e0000004802000020000000020000007340f5480f00",
                "0000680200000200000001000000ff12d9411000000070020000060000000200000094cb00b01100000078020000200000000200000090477ac61200000098020000020000000200000067",
                "f3673b13000000a00200000600000002000000cd7546b214000000a80200006c0000001b000000349b11dd150000001803000004000000010000001cdf4421000000000000000003000000",
                "e8af8d000000000001000000000000000000000000000000010000000000000000000000010000000000000000000000000000000000000000000000020000006369000000000000000000",
                "00010000000000000000000000010000010000000000ffffff010000000200000000000000010000000100000000000000000000000000000100000000010000010000000000ffffff0100",
                "000002000000000000000200000001000000636900000000000000000002000000000000000000000000000000000100000001000000010000000100000001000000010000000100000001",
                "000000010000000100000001000000010000000100000001000000010000000100000001000000010000000100000001000000010000000100000001000000010000000000000000000000",
            );
            PACK_HEX
                .as_bytes()
                .chunks_exact(2)
                .map(|pair| {
                    let byte = std::str::from_utf8(pair).expect("hex pair should be ASCII");
                    u8::from_str_radix(byte, 16).expect("sample pack hex should be valid")
                })
                .collect()
        }

        #[test]
        fn importing_a_dictionary_enables_it_and_persists_its_runtime_id() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("sample.yvp");
            let mut contents = valid_dictionary_pack();
            let manifest_hash = [0x5a; 32];
            contents[20..52].copy_from_slice(&manifest_hash);
            std::fs::write(&source, &contents).expect("source pack should be written");

            let updated = import_dictionary_from_path(&temporary.root, &settings, &source)
                .expect("valid pack should import");

            assert_eq!(updated.dictionaries.len(), 1);
            assert!(updated.dictionaries[0].enabled);
            assert_eq!(updated.dictionaries[0].id, "import-1");
            let installed = std::fs::read(
                temporary.root.dictionary_pack("import-1")
                    .expect("dictionary id should be valid"),
            ).expect("imported pack should be readable");
            assert_eq!(installed, contents);
            yivacy_pack::decode_with_manifest(Some(manifest_hash), &installed)
                .expect("imported pack should retain its source manifest hash");
            let hash = format!("{:x}", Sha256::digest(&installed));
            assert_eq!(updated.dictionaries[0].hash, format!("sha256: {}…", &hash[..12]));
            let config = temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .expect("runtime config should be persisted");
            assert_eq!(config.dictionary_ids, vec!["import-1"]);
        }

        #[test]
        fn invalid_and_oversized_dictionary_files_are_rejected_before_installation() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let invalid = temporary.path.join("invalid.yvp");
            std::fs::write(&invalid, b"not a yvp pack").expect("invalid pack should be written");
            assert_eq!(
                import_dictionary_from_path(&temporary.root, &settings, &invalid)
                    .expect_err("invalid pack should fail")
                    .code,
                "invalid_dictionary_pack"
            );

            let oversized = temporary.path.join("oversized.yvp");
            std::fs::File::create(&oversized)
                .expect("oversized file should be created")
                .set_len(MAX_DICTIONARY_PACK_BYTES + 1)
                .expect("oversized file should be sparse");
            assert_eq!(
                import_dictionary_from_path(&temporary.root, &settings, &oversized)
                    .expect_err("oversized pack should fail")
                    .code,
                "dictionary_file_too_large"
            );

            assert!(settings.get().expect("settings should remain available").dictionaries.is_empty());
            assert!(temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .is_none());
        }

        #[test]
        fn unsupported_dictionary_version_is_rejected_and_never_installed() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("unsupported.yvp");
            let mut contents = valid_dictionary_pack();
            contents[4..6].copy_from_slice(&2u16.to_le_bytes());
            std::fs::write(&source, contents).expect("unsupported-version pack should be written");

            assert_eq!(
                import_dictionary_from_path(&temporary.root, &settings, &source)
                    .expect_err("unsupported pack should be rejected")
                    .code,
                "invalid_dictionary_pack"
            );
            assert!(settings
                .get()
                .expect("settings should remain available")
                .dictionaries
                .is_empty());
            assert!(temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .is_none());
        }

        #[test]
        fn discovery_skips_an_installed_pack_with_an_unsupported_version() {
            let temporary = TemporaryDataRoot::new();
            let pack = temporary
                .root
                .dictionary_pack("import-1")
                .expect("dictionary id should be valid");
            std::fs::create_dir_all(pack.parent().unwrap())
                .expect("dictionary directory should be created");
            let mut contents = valid_dictionary_pack();
            contents[4..6].copy_from_slice(&2u16.to_le_bytes());
            std::fs::write(&pack, contents).expect("unsupported-version pack should be written");

            assert!(discover_imported_dictionaries(&temporary.root, &["import-1".to_owned()])
                .is_empty());
        }

        #[test]
        fn import_rejects_a_pack_when_all_dictionary_slots_are_enabled() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("sample.yvp");
            std::fs::write(&source, valid_dictionary_pack()).expect("source pack should be written");
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig {
                    protocol_version: RUNTIME_CONFIG_VERSION,
                    generation: 1,
                    dictionary_ids: (0..MAX_DICTIONARY_IDS)
                        .map(|index| format!("import-{index}"))
                        .collect(),
                    default_dictionary_enabled: true,
                    octagram_model_id: None,
                    learning_enabled: true,
                    max_correction_edits: 1,
                    user_context_weight_percent: 20,
                    boundary_penalty_units: 32,
                    log_level: "warn".to_owned(),
                    key_mappings: Vec::new(),
                })
                .expect("full runtime config should be valid");

            assert_eq!(
                import_dictionary_from_path(&temporary.root, &settings, &source)
                    .expect_err("full dictionary list should reject another pack")
                    .code,
                "dictionary_limit_reached"
            );
            assert!(settings.get().expect("settings should remain available").dictionaries.is_empty());
        }

        #[test]
        fn removing_a_dictionary_deletes_its_pack_and_runtime_reference() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("sample.yvp");
            std::fs::write(&source, valid_dictionary_pack()).expect("source pack should be written");
            let imported = import_dictionary_from_path(&temporary.root, &settings, &source)
                .expect("valid pack should import");
            let id = imported.dictionaries[0].id.clone();
            let pack = temporary
                .root
                .dictionary_pack(&id)
                .expect("dictionary id should be valid");

            let updated = remove_dictionary(&temporary.root, &settings, &id)
                .expect("installed pack should be removed");

            assert!(!pack.exists());
            assert!(updated.dictionaries.is_empty());
            let config = temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .expect("runtime config should remain persisted");
            assert!(config.dictionary_ids.is_empty());
        }
    };
    (octagram_management) => {
        fn valid_octagram_gram() -> Vec<u8> {
            let mut bytes = vec![0u8; 52];
            const FORMAT: &[u8] = b"Rime::Grammar/1.0";
            bytes[..FORMAT.len()].copy_from_slice(FORMAT);
            bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
            bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
            bytes[44..48].copy_from_slice(&0u32.to_le_bytes());
            bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
            bytes
        }

        fn import_test_gram(
            temporary: &TemporaryDataRoot,
            settings: &SettingsStateStore,
            name: &str,
        ) -> SettingsState {
            let source = temporary.path.join(name);
            std::fs::write(&source, valid_octagram_gram())
                .expect("test grammar should be written");
            import_octagram_model_from_path(&temporary.root, settings, &source)
                .expect("valid grammar should import")
        }

        #[test]
        fn importing_octagram_validates_then_saves_metadata_and_enables_atomically() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("sample.gram");
            let contents = valid_octagram_gram();
            std::fs::write(&source, &contents).expect("source grammar should be written");

            let updated = import_octagram_model_from_path(&temporary.root, &settings, &source)
                .expect("valid grammar should import");

            assert_eq!(updated.octagram_models.len(), 1);
            let model = &updated.octagram_models[0];
            assert_eq!(model.id, "import-1");
            assert_eq!(model.name, "sample");
            assert_eq!(model.bytes, contents.len() as u64);
            assert!(model.enabled);
            assert_eq!(model.sha256, format!("{:x}", Sha256::digest(&contents)));
            let installed = temporary.root.octagram_model(&model.id).unwrap();
            assert_eq!(std::fs::read(&installed).unwrap(), contents);
            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(config.octagram_model_id.as_deref(), Some("import-1"));
            let restored =
                discover_octagram_models(&temporary.root, config.octagram_model_id.as_deref());
            assert_eq!(restored, updated.octagram_models);
        }

        #[test]
        fn importing_invalid_octagram_keeps_state_and_disk_unchanged() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("invalid.gram");
            std::fs::write(&source, b"not a grammar").expect("invalid source should be written");
            let before = settings.get().unwrap();

            assert!(import_octagram_model_from_path(&temporary.root, &settings, &source).is_err());

            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(before).unwrap()
            );
            assert!(temporary.root.read_runtime_config().unwrap().is_none());
            assert!(std::fs::read_dir(temporary.root.octagram_models_dir())
                .unwrap()
                .next()
                .is_none());
        }

        #[test]
        fn enabling_is_exclusive_disabling_clears_selection_and_delete_removes_active_model() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let first = import_test_gram(&temporary, &settings, "first.gram");
            assert_eq!(first.octagram_models[0].id, "import-1");
            let second = import_test_gram(&temporary, &settings, "second.gram");
            assert_eq!(second.octagram_models.len(), 2);
            assert!(second
                .octagram_models
                .iter()
                .any(|model| model.id == "import-2" && model.enabled));
            assert!(!second
                .octagram_models
                .iter()
                .any(|model| model.id == "import-1" && model.enabled));

            let enabled =
                set_octagram_model_enabled_at(&temporary.root, &settings, "import-1", true)
                    .expect("another model should become active");
            assert_eq!(
                enabled
                    .octagram_models
                    .iter()
                    .filter(|model| model.enabled)
                    .map(|model| model.id.as_str())
                    .collect::<Vec<_>>(),
                ["import-1"]
            );
            assert_eq!(
                temporary
                    .root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id
                    .as_deref(),
                Some("import-1")
            );

            let disabled =
                set_octagram_model_enabled_at(&temporary.root, &settings, "import-1", false)
                    .expect("active model should disable");
            assert!(disabled.octagram_models.iter().all(|model| !model.enabled));
            assert_eq!(
                temporary
                    .root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id,
                None
            );

            set_octagram_model_enabled_at(&temporary.root, &settings, "import-2", true)
                .expect("second model should enable");
            let target = temporary.root.octagram_model("import-2").unwrap();
            let removed = remove_octagram_model(&temporary.root, &settings, "import-2")
                .expect("active model should delete");
            assert!(!target.parent().unwrap().exists());
            assert_eq!(
                temporary
                    .root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id,
                None
            );
            assert_eq!(removed.octagram_models.len(), 1);
            assert!(!removed.octagram_models[0].enabled);
        }

        #[test]
        fn failed_octagram_config_write_rolls_back_installed_model() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let source = temporary.path.join("rollback.gram");
            std::fs::write(&source, valid_octagram_gram())
                .expect("source grammar should be written");
            std::fs::create_dir(temporary.path.join("config.json"))
                .expect("configuration target should block the atomic replacement");

            assert!(import_octagram_model_from_path(&temporary.root, &settings, &source).is_err());

            assert!(!temporary.root.octagram_models_dir().join("import-1").exists());
            assert!(settings.get().unwrap().octagram_models.is_empty());
        }
    };
    (system_settings) => {
        #[test]
        fn engine_status_poll_only_maps_known_offline_errors_to_none() {
            for code in ["engine_unavailable", "engine_disconnected"] {
                assert!(matches!(
                    super::engine_status_result(Err(super::UiError::new(code))),
                    Ok(None)
                ));
            }

            for code in [
                "engine_handshake_failed",
                "engine_invalid_response",
                "engine_status_invalid_response",
                "engine_status_1",
            ] {
                let error = super::engine_status_result(Err(super::UiError::new(code)))
                    .expect_err("unexpected status errors should be surfaced");
                assert_eq!(error.code, code);
            }
        }

        #[test]
        fn system_settings_persist_learning_log_correction_and_dictionary_config() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .expect("the local runtime config should be written");
            let state = SettingsState {
                candidate_ui: CandidateUiConfig::default(),
                learning_enabled: true,
                default_dictionary_enabled: true,
                max_correction_edits: 1,
                user_context_weight_percent: 20,
                boundary_penalty_units: 32,
                data_dir: temporary.path.to_string_lossy().into_owned(),
                log_level: "warn".to_owned(),
                dictionaries: vec![DictionaryItem {
                    id: "import-sample".to_owned(),
                    name: "sample".to_owned(),
                    entries: 1,
                    hash: "sha256: sample".to_owned(),
                    license: "test".to_owned(),
                    enabled: false,
                    source: "test".to_owned(),
                }],
                octagram_models: Vec::new(),
                user_dictionary_counts: None,
                key_mapping_json: "[]".to_owned(),
            };

            let settings = SettingsStateStore(Arc::new(Mutex::new(Some(state))));
            let updated = settings
                .update_runtime(&temporary.root, |state| {
                    state.learning_enabled = false;
                    state.default_dictionary_enabled = false;
                    state.max_correction_edits = 2;
                    state.user_context_weight_percent = 37;
                    state.boundary_penalty_units = 44;
                    state.log_level = "debug".to_owned();
                    state.dictionaries[0].enabled = true;
                    Ok(())
                })
                .expect("system settings should persist");

            assert_eq!(
                serde_json::to_value(settings.get().expect("settings should be readable")).unwrap(),
                serde_json::to_value(&updated).unwrap(),
            );

            let stored = temporary
                .root
                .read_runtime_config()
                .expect("runtime settings should be readable")
                .expect("runtime settings should exist");
            assert_eq!(stored.generation, 1);
            assert!(!stored.learning_enabled);
            assert!(!stored.default_dictionary_enabled);
            assert_eq!(stored.max_correction_edits, 2);
            assert_eq!(stored.user_context_weight_percent, 37);
            assert_eq!(stored.boundary_penalty_units, 44);
            assert_eq!(stored.log_level, "debug");
            assert_eq!(stored.dictionary_ids, ["import-sample"]);
        }

        #[test]
        fn application_data_reset_clears_imports_and_restores_defaults() {
            let temporary = TemporaryDataRoot::new();
            let dictionary_dir = temporary.root.dictionaries_dir().join("import-old");
            let model_dir = temporary.root.octagram_models_dir().join("import-old");
            std::fs::create_dir_all(&dictionary_dir).unwrap();
            std::fs::create_dir_all(&model_dir).unwrap();
            std::fs::create_dir_all(temporary.root.logs_dir().join("nested")).unwrap();
            std::fs::create_dir_all(temporary.root.tmp_dir()).unwrap();
            std::fs::write(dictionary_dir.join("pack.yvp"), b"old dictionary").unwrap();
            std::fs::write(model_dir.join("model.gram"), b"old model").unwrap();
            std::fs::write(temporary.root.logs_dir().join("nested").join("server.log"), b"old log").unwrap();
            std::fs::write(temporary.root.tmp_dir().join("work.tmp"), b"temporary").unwrap();
            std::fs::write(temporary.root.user_db(), b"old database").unwrap();
            let mut config = StoredRuntimeConfig::default();
            config.learning_enabled = false;
            config.log_level = "debug".to_owned();
            config.dictionary_ids = vec!["import-old".to_owned()];
            config.octagram_model_id = Some("import-old".to_owned());
            temporary.root.write_runtime_config(&config).unwrap();
            ui_preferences::write(
                &temporary.root,
                &UiPreferences {
                    candidate_ui: CandidateUiConfig { theme: "ocean".into(), ..CandidateUiConfig::default() },
                    ..UiPreferences::default()
                },
            )
            .unwrap();

            let settings = dictionary_settings();
            settings
                .update(|state| {
                    state.learning_enabled = false;
                    state.data_dir = temporary.path.to_string_lossy().into_owned();
                    state.log_level = "debug".to_owned();
                    state.candidate_ui.theme = "ocean".to_owned();
                    state.dictionaries.push(DictionaryItem {
                        id: "import-old".to_owned(),
                        name: "old".to_owned(),
                        entries: 1,
                        hash: "sha256: old".to_owned(),
                        license: "test".to_owned(),
                        enabled: true,
                        source: "test".to_owned(),
                    });
                })
                .unwrap();

            let candidate_ui = reset_application_data_root(&temporary.root, &settings)
                .expect("the data directory should reset");
            let defaults = default_runtime_config().unwrap();
            let refreshed = settings.get().unwrap();

            assert_eq!(candidate_ui, CandidateUiConfig::default());
            assert_eq!(temporary.root.read_runtime_config().unwrap(), Some(defaults.clone()));
            assert_eq!(ui_preferences::load(&temporary.root), UiPreferences::default());
            assert_eq!(refreshed.candidate_ui, CandidateUiConfig::default());
            assert!(refreshed.learning_enabled);
            assert_eq!(refreshed.log_level, defaults.log_level);
            assert_eq!(refreshed.data_dir, temporary.path.to_string_lossy());
            assert!(refreshed.dictionaries.is_empty());
            assert!(refreshed.octagram_models.is_empty());
            assert!(refreshed.user_dictionary_counts.is_none());
            assert!(!temporary.root.user_db().exists());
            assert!(!dictionary_dir.exists());
            assert!(!model_dir.exists());
            assert!(temporary.root.logs_dir().is_dir());
            assert!(temporary.root.tmp_dir().is_dir());
        }

        #[test]
        fn ordinary_settings_apply_preserves_expert_key_mappings() {
            let temporary = TemporaryDataRoot::new();
            let mut stored = StoredRuntimeConfig::default();
            stored.key_mappings = serde_json::from_value(serde_json::json!([
                {
                    "key": {
                        "virtual_key": 124,
                        "scan_code": null,
                        "extended": null,
                        "unicode": null,
                        "modifiers": 0,
                        "input_mode": "chinese"
                    },
                    "output": { "type": "insert_code", "text": "shu" }
                }
            ]))
            .expect("the expert mapping fixture should parse");
            let original_mappings = stored.key_mappings.clone();
            temporary.root.write_runtime_config(&stored).unwrap();

            let settings = dictionary_settings();
            let updated = settings
                .update_runtime(&temporary.root, |state| {
                    state.learning_enabled = false;
                    state.log_level = "info".to_owned();
                    Ok(())
                })
                .expect("ordinary settings should persist");

            let reread = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(reread.key_mappings, original_mappings);
            assert_eq!(
                updated.key_mapping_json,
                serde_json::to_string_pretty(&original_mappings).unwrap()
            );
        }

        #[test]
        fn resetting_key_mappings_restores_defaults_and_preserves_other_settings() {
            let temporary = TemporaryDataRoot::new();
            let mut stored = StoredRuntimeConfig::default();
            stored.generation = 7;
            stored.learning_enabled = false;
            stored.user_context_weight_percent = 43;
            stored.boundary_penalty_units = 45;
            stored.log_level = "info".to_owned();
            stored.dictionary_ids = vec!["custom".to_owned()];
            stored.key_mappings = serde_json::from_value(serde_json::json!([
                {
                    "key": {
                        "virtual_key": 124,
                        "scan_code": null,
                        "extended": null,
                        "unicode": null,
                        "modifiers": 0,
                        "input_mode": "chinese"
                    },
                    "output": { "type": "insert_code", "text": "shu" }
                }
            ]))
            .expect("the custom mapping fixture should parse");
            temporary.root.write_runtime_config(&stored).unwrap();

            let settings = SettingsStateStore(Arc::new(Mutex::new(Some(SettingsState {
                candidate_ui: CandidateUiConfig::default(),
                learning_enabled: false,
                default_dictionary_enabled: true,
                max_correction_edits: 2,
                user_context_weight_percent: 43,
                boundary_penalty_units: 45,
                data_dir: temporary.path.to_string_lossy().into_owned(),
                log_level: "info".to_owned(),
                dictionaries: Vec::new(),
                octagram_models: Vec::new(),
                user_dictionary_counts: None,
                key_mapping_json: "custom".to_owned(),
            }))));

            let updated = settings
                .reset_key_mappings(&temporary.root)
                .expect("default key mappings should be written");
            let reread = temporary.root.read_runtime_config().unwrap().unwrap();
            let defaults = default_runtime_config().unwrap();

            assert_eq!(reread.generation, 8);
            assert!(!reread.learning_enabled);
            assert_eq!(reread.user_context_weight_percent, 43);
            assert_eq!(reread.boundary_penalty_units, 45);
            assert_eq!(reread.log_level, "info");
            assert_eq!(reread.dictionary_ids, ["custom"]);
            assert_eq!(reread.key_mappings, defaults.key_mappings);
            assert_eq!(
                updated.key_mapping_json,
                serde_json::to_string_pretty(&defaults.key_mappings).unwrap()
            );
            assert_eq!(settings.get().unwrap().key_mapping_json, updated.key_mapping_json);
        }

        #[test]
        fn candidate_appearance_lives_in_ui_json_and_outlives_engine_settings() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let appearance = CandidateUiConfig {
                theme: "ocean".into(), enter_ms: 0, exit_ms: 1200, highlight_ms: 250,
            };
            settings
                .update_ui_preferences(&temporary.root, appearance.clone())
                .unwrap();
            let ui_file = std::fs::read(temporary.root.ui_preferences_path()).unwrap();

            // An engine-owned change rewrites config.json only.
            settings
                .update_runtime(&temporary.root, |state| {
                    state.learning_enabled = false;
                    Ok(())
                })
                .unwrap();

            let saved = temporary.root.read_runtime_config().unwrap().unwrap();
            assert!(!saved.learning_enabled);
            assert_eq!(
                std::fs::read(temporary.root.ui_preferences_path()).unwrap(),
                ui_file,
                "engine settings must not rewrite the UI-owned file"
            );
            assert_eq!(
                ui_preferences::load(&temporary.root).candidate_ui,
                appearance
            );
            assert_eq!(settings.get().unwrap().candidate_ui, appearance);
        }

        #[test]
        fn ui_preferences_round_trip_and_reject_invalid_values() {
            let temporary = TemporaryDataRoot::new();
            let root = &temporary.root;
            assert!(ui_preferences::read(root).unwrap().is_none());

            let prefs = |candidate_ui| UiPreferences { candidate_ui, ..UiPreferences::default() };
            let theme = |theme: &str| CandidateUiConfig { theme: theme.into(), ..CandidateUiConfig::default() };
            assert!(ui_preferences::write(root, &prefs(theme("neon"))).is_err());
            assert!(ui_preferences::write(root, &prefs(CandidateUiConfig { exit_ms: 4000, ..CandidateUiConfig::default() })).is_err());

            let valid = prefs(CandidateUiConfig { theme: "plum".into(), enter_ms: 90, exit_ms: 400, highlight_ms: 90 });
            ui_preferences::write(root, &valid).unwrap();
            assert_eq!(ui_preferences::read(root).unwrap(), Some(valid));

            // Unknown keys in ui.json are rejected like any other config file.
            let mut raw = serde_json::to_value(UiPreferences::default()).unwrap();
            raw.as_object_mut()
                .unwrap()
                .insert("window_position".to_owned(), serde_json::json!([0, 0]));
            std::fs::write(
                root.ui_preferences_path(),
                serde_json::to_vec_pretty(&raw).unwrap(),
            )
            .unwrap();
            assert!(ui_preferences::read(root).is_err());
        }

        #[test]
        fn rejected_runtime_settings_preserve_memory_and_saved_config() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let before = settings.get().expect("settings should be readable");
            persist_runtime_settings_at(&temporary.root, &before)
                .expect("initial settings should persist");
            let saved = std::fs::read(temporary.root.desired_config_path()).unwrap();

            let error = settings
                .update_runtime(&temporary.root, |state| {
                    state.learning_enabled = false;
                    Err(UiError::new("dictionary_not_found"))
                })
                .expect_err("rejected edit should fail");
            assert_eq!(error.code, "dictionary_not_found");
            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(&before).unwrap(),
            );

            let error = settings
                .update_runtime(&temporary.root, |state| {
                    state.log_level = "verbose".to_owned();
                    Ok(())
                })
                .expect_err("invalid configuration should fail");
            assert_eq!(error.code, "runtime_config_write_failed");
            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(&before).unwrap(),
            );
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), saved);
        }

        #[test]
        fn failed_runtime_settings_write_preserves_memory() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings();
            let before = settings.get().expect("settings should be readable");
            std::fs::create_dir(temporary.root.desired_config_path())
                .expect("config path should be blocked");

            let error = settings
                .update_runtime(&temporary.root, |state| {
                    state.learning_enabled = false;
                    Ok(())
                })
                .expect_err("blocked config path should fail");
            assert_eq!(error.code, "runtime_config_write_failed");
            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(before).unwrap(),
            );
            assert!(temporary.root.desired_config_path().is_dir());
        }

    };

    (ui_preferences) => {
        use ui_preferences::UiPreferences;

        #[test]
        fn every_declared_candidate_theme_id_is_accepted() {
            // Tripwire for the three lists that move together: this constant,
            // `src/ui/src/themes.ts`, and `src/ui/src/styles/_candidate.scss`.
            assert_eq!(ui_preferences::CANDIDATE_THEME_IDS.len(), 12);
            let unique: std::collections::HashSet<&str> =
                ui_preferences::CANDIDATE_THEME_IDS.iter().copied().collect();
            assert_eq!(unique.len(), ui_preferences::CANDIDATE_THEME_IDS.len());

            for id in ui_preferences::CANDIDATE_THEME_IDS {
                let config = CandidateUiConfig {
                    theme: (*id).into(),
                    ..CandidateUiConfig::default()
                };
                assert!(config.is_valid(), "declared theme {id} must validate");
            }
            let unknown = CandidateUiConfig { theme: "neon".into(), ..CandidateUiConfig::default() };
            assert!(!unknown.is_valid());
        }

    };
}

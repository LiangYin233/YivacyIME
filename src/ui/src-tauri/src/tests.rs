macro_rules! yivacy_tests {
    (candidate_pipe) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::time::Instant;
        use yivacy_ipc::candidate::{CandidateItem, CandidateNav, ScreenRect};
        use yivacy_ipc::{
            decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, UiMessage,
            CANDIDATE_PROTOCOL_VERSION,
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
                protocol_version: UI_PROTOCOL_VERSION,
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

        fn snapshot(
            context_id: &str,
            revision: u64,
            candidate_id: u32,
            visible: bool,
        ) -> CandidateSnapshot {
            CandidateSnapshot {
                protocol_version: CANDIDATE_PROTOCOL_VERSION,
                context_id: context_id.to_owned(),
                revision,
                visible,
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
        fn two_hosts_route_only_to_the_visible_snapshot_owner() {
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

            let snapshot_a = snapshot("context-a", 1, 11, true);
            let snapshot_b = snapshot("context-b", 7, 22, true);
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

            let intent_a = CandidateIntent::new("context-a".to_owned(), 1, CandidateNav::Move { delta: 1 });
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
            assert!(!routing.accepts_intent(&intent_peer_a, &intent));

            let intent_b = CandidateIntent::new("context-b".to_owned(), 7, CandidateNav::Move { delta: 1 });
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
            assert!(routing.accepts_intent(&intent_peer_b, &intent));

            send_candidate(&mut host_a, CandidateMessage::SettingsOpen);
            let (settings_peer, message) = receive_message(&event_rx);
            assert_eq!(settings_peer.connection, peer_a.connection);
            assert_eq!(message, CandidateMessage::SettingsOpen);

            send_candidate(
                &mut host_a,
                CandidateMessage::Snapshot {
                    snapshot: snapshot("context-a", 2, 11, false),
                },
            );
            let (hidden_peer, message) = receive_message(&event_rx);
            let CandidateMessage::Snapshot { snapshot } = message else {
                panic!("host A should send a hidden snapshot");
            };
            assert!(!routing.apply_snapshot(&hidden_peer, snapshot).unwrap());
            assert_eq!(routing.snapshot().unwrap().context_id, "context-b");

            assert_eq!(
                routing.send_candidate_message(CandidateMessage::Action {
                    action: CandidateAction::Cancel {
                        context_id: "context-a".to_owned(),
                        revision: 1,
                    },
                }),
                Err(RoutingError::Stale)
            );
            routing
                .send_candidate_message(CandidateMessage::Action {
                    action: CandidateAction::Select {
                        context_id: "context-b".to_owned(),
                        revision: 7,
                        candidate_id: 22,
                    },
                })
                .expect("send action to host B");
            let action_frame = read_frame_timeout(&mut host_b, Duration::from_secs(1))
                .expect("read routed action")
                .expect("action frame");
            assert_eq!(
                decode_ui_message(&action_frame).unwrap(),
                UiMessage::Candidate(CandidateMessage::Action {
                    action: CandidateAction::Select {
                        context_id: "context-b".to_owned(),
                        revision: 7,
                        candidate_id: 22,
                    },
                })
            );

            assert!(matches!(
                read_frame_timeout(&mut host_a, Duration::from_millis(120)),
                Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut
            ));
            drop(host_a);
            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, peer_a.connection);
            assert_eq!(client_id, "host-a");
            assert!(!routing.disconnected(disconnected, &client_id));
            assert_eq!(routing.snapshot().unwrap().context_id, "context-b");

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
                let value = snapshot("context-a", 1, 11, visible);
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
                    snapshot: snapshot("old-context", 1, 1, true),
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
                    snapshot: snapshot("new-context", 3, 2, true),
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
            assert_eq!(routing.snapshot().unwrap().context_id, "new-context");

            new_stream.shutdown();
            drop(new_stream);
            let (disconnected, client_id) = receive_disconnect(&event_rx);
            assert_eq!(disconnected, new_peer.connection);
            assert!(routing.disconnected(disconnected, &client_id));
            assert!(routing.snapshot().is_none());
        }

    };
    (candidate_window) => {
        use super::{candidate_window_height, candidate_window_width};

        #[test]
        fn candidate_window_width_includes_shadow_padding_with_both_bounds() {
            assert_eq!(candidate_window_width(0), 320);
            assert_eq!(candidate_window_width(320), 320);
            assert_eq!(candidate_window_width(500), 500);
            assert_eq!(candidate_window_width(2000), 1064);
        }

        #[test]
        fn candidate_window_height_keeps_the_minimum_and_maximum_bounds() {
            assert_eq!(candidate_window_height(0), 92);
            assert_eq!(candidate_window_height(92), 92);
            assert_eq!(candidate_window_height(361), 360);
        }
    };
}

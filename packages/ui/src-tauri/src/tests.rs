macro_rules! yivacy_tests {
    (candidate_geometry) => {
        use super::*;

        fn display(
            work_area: CandidateWorkArea,
            anchor: ScreenRect,
            scale_factor: f64,
        ) -> CandidateDisplay {
            CandidateDisplay {
                work_area,
                scale_factor,
                anchor,
            }
        }

        #[test]
        fn geometry_places_below_or_flips_inside_work_area() {
            let work = CandidateWorkArea {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            };
            let size = PhysicalSize::new(260, 220);

            // Standard caret with space below: places right below the anchor.
            let below = candidate_window_position(
                ScreenRect {
                    left: 300,
                    top: 200,
                    right: 320,
                    bottom: 224,
                },
                work,
                size,
                1.0,
            );
            assert_eq!(below.y, 224 - CANDIDATE_SHADOW_PADDING_TOP_PX as i32);

            // Near bottom-right corner: flips above anchor and shifts left, never leaving work area.
            let flipped = candidate_window_position(
                ScreenRect {
                    left: 1850,
                    top: 980,
                    right: 1890,
                    bottom: 1010,
                },
                work,
                size,
                1.0,
            );
            assert!(flipped.y + size.height as i32 <= work.bottom);
            assert!(
                flipped.y <= 980 + CANDIDATE_SHADOW_PADDING_BOTTOM_PX as i32 - size.height as i32
            );
            assert!(flipped.x + size.width as i32 <= work.right);
            assert!(flipped.x >= work.left);
        }

        #[test]
        fn geometry_clamps_limits_dpi_size_and_fallback_anchor() {
            let work = CandidateWorkArea {
                left: 100,
                top: 50,
                right: 2020,
                bottom: 1130,
            };
            let disp = display(work, ScreenRect::default(), 1.5);
            let limits = candidate_window_limits_for_display(disp);
            assert_eq!(limits.max_window_width, 1280);
            assert_eq!(limits.max_window_height, 720);

            let too_small = candidate_physical_size(1, 1, disp);
            assert!(too_small.width >= CANDIDATE_WINDOW_MIN_WIDTH_PX);
            assert!(too_small.height >= CANDIDATE_WINDOW_MIN_HEIGHT_PX);

            let oversized = candidate_physical_size(5000, 5000, disp);
            assert!(oversized.width <= work.width());
            assert!(
                oversized.height
                    <= ((f64::from(CANDIDATE_WINDOW_MAX_HEIGHT_PX) * 1.5).round() as u32)
            );

            assert!(!candidate_anchor_is_valid(ScreenRect::default()));
            let cursor_anchor = candidate_fallback_anchor(Some((400, 300)), work);
            assert_eq!((cursor_anchor.left, cursor_anchor.top), (400, 320));
            let center_anchor = candidate_fallback_anchor(None, work);
            assert_eq!(
                (center_anchor.left, center_anchor.top),
                (100 + 960, 50 + 540)
            );
        }
    };

    (candidate_pipe) => {
        use super::*;
        use std::sync::mpsc;
        use yivacy_ipc::{CandidateItem, ScreenRect};

        fn test_peer(
            connection: u64,
            client_id: &str,
            capacity: usize,
        ) -> (PeerSender, mpsc::Receiver<UiServerMessage>) {
            let (tx, rx) = mpsc::sync_channel(capacity);
            (
                PeerSender {
                    connection,
                    client_id: client_id.to_owned(),
                    sender: Arc::new(Mutex::new(Some(PeerSink::Test(tx)))),
                },
                rx,
            )
        }

        fn snapshot(revision: u64, visible: bool, selectable: bool) -> CandidateSnapshot {
            CandidateSnapshot {
                revision,
                generation: 1,
                selected_id: Some(101),
                visible,
                selectable,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: vec![
                    CandidateItem {
                        id: 101,
                        text: "一".into(),
                        annotation: None,
                    },
                    CandidateItem {
                        id: 102,
                        text: "二".into(),
                        annotation: Some("user".into()),
                    },
                ],
            }
        }

        #[test]
        fn routing_fences_stale_connections_and_preserves_layout_on_tail_append() {
            let mut routing = CandidateRouting::default();
            let (peer_a1, _rx_a1) = test_peer(1, "client-a", 4);
            let (peer_a2, _rx_a2) = test_peer(2, "client-a", 4);
            let (peer_b, _rx_b) = test_peer(3, "client-b", 4);

            assert!(!routing.connected(&peer_a1));
            assert!(routing.apply_snapshot(&peer_a1, &snapshot(1, true, true)));
            let snap_rev = routing.snapshot_revision();
            let layout_rev = routing.layout_revision();

            // Tail append increments `revision` while keeping layout/snapshot revisions pinned.
            let append_rev = routing
                .append_candidates(
                    &peer_a1,
                    &[CandidateItem {
                        id: 103,
                        text: "三".into(),
                        annotation: None,
                    }],
                )
                .expect("owner tail append should succeed");
            assert!(append_rev > layout_rev);
            assert_eq!(routing.layout_revision(), layout_rev);
            assert_eq!(routing.snapshot_revision(), snap_rev);

            // Unchanged state update is a no-op; modified state opens a new layout revision.
            assert!(routing
                .apply_state(
                    &peer_a1,
                    CandidateStateUpdate {
                        visible: true,
                        selectable: true,
                        anchor: snapshot(1, true, true).anchor,
                    }
                )
                .is_none());
            let new_layout = routing
                .apply_state(
                    &peer_a1,
                    CandidateStateUpdate {
                        visible: true,
                        selectable: false,
                        anchor: snapshot(1, true, true).anchor,
                    },
                )
                .expect("changed selectable state should advance layout revision");
            assert_eq!(routing.layout_revision(), new_layout);
            assert_eq!(routing.snapshot_revision(), snap_rev);

            // Reconnecting peer A replaces old connection and clears active ownership.
            assert!(routing.connected(&peer_a2));
            assert!(routing.snapshot().is_none());
            assert!(!routing.apply_snapshot(&peer_a1, &snapshot(2, true, true)));

            // Peer B cannot hide an unowned surface, then claims ownership when visible.
            assert!(!routing.connected(&peer_b));
            assert!(!routing.apply_snapshot(&peer_b, &snapshot(3, false, false)));
            assert!(routing.apply_snapshot(&peer_b, &snapshot(3, true, true)));

            // Stale peer A disconnect does not disturb Peer B's active surface.
            assert!(!routing.disconnected(1, "client-a"));
            assert!(routing.snapshot().is_some());

            // Hiding via local close request hides the surface once while keeping owner routing intact.
            assert!(routing.hide_active_snapshot().is_some());
            assert!(routing.hide_active_snapshot().is_none());
            let hidden = routing.snapshot().unwrap();
            assert!(!hidden.visible);
            assert!(!hidden.selectable);
            assert!(routing
                .apply_state(
                    &peer_b,
                    CandidateStateUpdate {
                        visible: true,
                        selectable: true,
                        anchor: snapshot(3, true, true).anchor,
                    }
                )
                .is_some());
        }

        #[test]
        fn routing_validates_selects_viewports_and_queue_backpressure() {
            let mut routing = CandidateRouting::default();
            let (peer, rx) = test_peer(10, "client-main", 1);
            routing.connected(&peer);
            routing.apply_snapshot(&peer, &snapshot(7, true, true));
            let snap_rev = routing.snapshot_revision();

            assert_eq!(
                routing.send_candidate_select(101, snap_rev.saturating_sub(1)),
                Err(RoutingError::Stale)
            );
            assert_eq!(
                routing.send_candidate_select(999, snap_rev),
                Err(RoutingError::Invalid)
            );
            assert_eq!(
                routing.send_candidate_viewport(CandidateViewport {
                    page_starts: vec![0],
                    navigation_id: 0,
                    page_index: 0,
                    generation: 2,
                    selected_index: None,
                }),
                Err(RoutingError::Stale)
            );
            assert_eq!(
                routing.send_candidate_viewport(CandidateViewport {
                    page_starts: vec![0],
                    navigation_id: 0,
                    page_index: 1,
                    generation: 1,
                    selected_index: None,
                }),
                Err(RoutingError::Invalid)
            );
            assert_eq!(
                routing.send_candidate_viewport(CandidateViewport {
                    page_starts: vec![0],
                    navigation_id: 0,
                    page_index: 0,
                    generation: 1,
                    selected_index: Some(99),
                }),
                Err(RoutingError::Invalid)
            );

            // Capacity 1 accepts first message, then reports Full on second without blocking.
            assert_eq!(routing.send_candidate_select(102, snap_rev), Ok(()));
            assert_eq!(
                routing.send_candidate_select(101, snap_rev),
                Err(RoutingError::Full)
            );
            assert!(matches!(
                rx.try_recv(),
                Ok(UiServerMessage::Select {
                    candidate_id: 102,
                    snapshot_revision: 7,
                })
            ));

            drop(rx);
            assert_eq!(
                routing.send_candidate_select(101, snap_rev),
                Err(RoutingError::Disconnected)
            );
        }
    };

    (candidate_window) => {
        use super::*;
        use yivacy_ipc::CandidateItem;

        #[test]
        fn content_size_validity_tracks_layout_generation_window() {
            let visible_snap = CandidateSnapshot {
                revision: 5,
                generation: 1,
                selected_id: Some(1),
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: vec![CandidateItem {
                    id: 1,
                    text: "测".into(),
                    annotation: None,
                }],
            };
            // Tail append opened layout at rev 5 and advanced current revision to 6: both are valid.
            assert!(candidate_content_size_is_current(
                Some(&visible_snap),
                5,
                6,
                5
            ));
            assert!(candidate_content_size_is_current(
                Some(&visible_snap),
                5,
                6,
                6
            ));
            // Prior layout generation or future revision must be rejected.
            assert!(!candidate_content_size_is_current(
                Some(&visible_snap),
                5,
                6,
                4
            ));
            assert!(!candidate_content_size_is_current(
                Some(&visible_snap),
                5,
                6,
                7
            ));

            let hidden = CandidateSnapshot {
                visible: false,
                ..visible_snap.clone()
            };
            assert!(!candidate_content_size_is_current(Some(&hidden), 5, 5, 5));

            let empty = CandidateSnapshot {
                candidates: Vec::new(),
                ..visible_snap
            };
            assert!(!candidate_content_size_is_current(Some(&empty), 5, 5, 5));
            assert!(!candidate_content_size_is_current(None, 5, 5, 5));
        }

        #[test]
        fn empty_candidate_view_serializes_candidates_array_and_null_selected_id() {
            let snapshot = CandidateSnapshot {
                revision: 1,
                generation: 0,
                selected_id: None,
                visible: false,
                selectable: false,
                anchor: ScreenRect::default(),
                candidates: Vec::new(),
            };
            let view = CandidateView {
                snapshot: &snapshot,
                native_revision: 1,
                snapshot_revision: 1,
                limits: None,
                hide_generation: Some(1),
            };
            let value = serde_json::to_value(&view).unwrap();
            assert_eq!(value["candidates"], serde_json::json!([]));
            assert_eq!(value.get("selected_id"), Some(&serde_json::Value::Null));
        }
    };

    (ui_preferences) => {
        use super::*;

        #[test]
        fn default_ui_preferences_are_valid_and_malformed_inputs_fail_validation() {
            let prefs = UiPreferences::default();
            assert!(prefs.validate().is_ok());

            // 8-digit RGBA hex is accepted alongside 6-digit RGB hex.
            let mut with_alpha = prefs.clone();
            with_alpha.candidate_ui.colors.background = "#102030ee".into();
            assert!(with_alpha.validate().is_ok());

            for bad_color in ["102030", "#12345", "#1234567", "#zzzzzz"] {
                let mut invalid = prefs.clone();
                invalid.candidate_ui.colors.accent = bad_color.into();
                assert!(
                    invalid.validate().is_err(),
                    "{bad_color} should be rejected"
                );
            }

            let mut out_of_range = prefs;
            out_of_range.candidate_ui.candidates_per_page = 0;
            assert!(out_of_range.validate().is_err());

            // Unknown fields must be rejected by `deny_unknown_fields`.
            let unknown_field = r##"{"candidate_ui":{"unknown":true}}"##;
            assert!(serde_json::from_str::<UiPreferences>(unknown_field).is_err());
        }
    };
}

pub(crate) use yivacy_tests;

macro_rules! yivacy_tests {
    (candidate_geometry) => {
        use super::*;

        fn display(
            work_area: ScreenRect,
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
            let work = ScreenRect {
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

            // Near bottom-right corner: flips above anchor and clamps right edge to work area.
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

            // Overflowing the right edge clamps the window flush with the work area right edge.
            let right_edge_size = PhysicalSize::new(400, 120);
            let clamped = candidate_window_position(
                ScreenRect {
                    left: 1600,
                    top: 200,
                    right: 1610,
                    bottom: 224,
                },
                work,
                right_edge_size,
                1.0,
            );
            assert_eq!(clamped.x, 1920 - 400);
            assert!(clamped.x >= work.left);
            assert!(clamped.x + right_edge_size.width as i32 <= work.right);
        }

        #[test]
        fn geometry_clamps_limits_dpi_size_and_fallback_anchor() {
            let work = ScreenRect {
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
            assert_eq!(too_small.width, 300);
            assert_eq!(candidate_physical_size(240, 120, disp).width, 360);
            assert!(too_small.height >= CANDIDATE_WINDOW_MIN_HEIGHT_PX);

            let oversized = candidate_physical_size(5000, 5000, disp);
            assert!(oversized.width <= area_width(work));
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

        #[test]
        fn beside_position_centers_the_menu_on_its_candidate_card() {
            let work = ScreenRect {
                left: 100,
                top: 50,
                right: 2020,
                bottom: 1130,
            };
            let rect = ScreenRect {
                left: 400,
                top: 300,
                right: 700,
                bottom: 360,
            };
            let size = PhysicalSize::new(216, 120);
            let anchor = (550, 330);
            let gap = 4;

            // A horizontal candidate window keeps the menu below or above it,
            // centered on the card the pointer opened it from.
            let below = beside_position(rect, anchor, size, work, false, gap);
            assert_eq!((below.x, below.y), (550 - 216 / 2, 360 + gap));
            let near_bottom = ScreenRect {
                top: 1050,
                bottom: 1110,
                ..rect
            };
            let above = beside_position(near_bottom, anchor, size, work, false, gap);
            assert_eq!((above.x, above.y), (550 - 216 / 2, 1050 - gap - 120));

            // A vertical candidate window keeps the menu beside it, centered on
            // the same card.
            let right = beside_position(rect, anchor, size, work, true, gap);
            assert_eq!((right.x, right.y), (700 + gap, 330 - 120 / 2));
            let near_right = ScreenRect {
                left: 1900,
                right: 1960,
                ..rect
            };
            let left = beside_position(near_right, anchor, size, work, true, gap);
            assert_eq!((left.x, left.y), (1900 - gap - 216, 330 - 120 / 2));

            // A popup larger than the work area stays pinned to its origin.
            let oversized = beside_position(
                rect,
                anchor,
                PhysicalSize::new(4096, 4096),
                work,
                false,
                gap,
            );
            assert_eq!((oversized.x, oversized.y), (100, 50));
        }

        #[test]
        fn menu_long_axis_never_exceeds_the_candidate_window() {
            let rect = ScreenRect {
                left: 400,
                top: 300,
                right: 700,
                bottom: 360,
            };
            let oversized = PhysicalSize::new(500, 500);

            assert_eq!(
                menu_size_within_candidate(oversized, rect, false),
                PhysicalSize::new(300, 500)
            );
            assert_eq!(
                menu_size_within_candidate(oversized, rect, true),
                PhysicalSize::new(500, 60)
            );
            // A menu that already fits keeps its measured size.
            assert_eq!(
                menu_size_within_candidate(PhysicalSize::new(120, 40), rect, false),
                PhysicalSize::new(120, 40)
            );
        }

        #[test]
        fn candidate_surface_rect_drops_the_shadow_padding() {
            let rect = ScreenRect {
                left: 100,
                top: 50,
                right: 500,
                bottom: 300,
            };

            assert_eq!(
                candidate_surface_rect(rect, 1.0),
                ScreenRect {
                    left: 120,
                    top: 68,
                    right: 480,
                    bottom: 272,
                }
            );
            assert_eq!(
                candidate_surface_rect(rect, 2.0),
                ScreenRect {
                    left: 140,
                    top: 86,
                    right: 460,
                    bottom: 244,
                }
            );
        }
    };

    (candidate_menu) => {
        use super::*;

        fn opening(menu_id: u64) -> CandidateMenuTarget {
            CandidateMenuTarget {
                candidate_id: 11,
                text: "一".into(),
                snapshot_revision: 4,
                actionable: true,
                user_entry: false,
                pinned: false,
                anchor_x: 0.0,
                anchor_y: 0.0,
                max_width: 0.0,
                max_height: 0.0,
                menu_id,
            }
        }

        fn delivered(dispatch: &mut MenuDispatch) -> Option<u64> {
            dispatch.listener_ready().map(|target| target.menu_id)
        }

        #[test]
        fn opening_waits_until_the_page_listener_is_ready() {
            let mut dispatch = MenuDispatch::new();

            // The opening lands before the page registers its listener: it waits.
            assert!(dispatch.open(opening(1)).is_none());
            // The page asks for the waiting opening once its listener is in place.
            assert_eq!(delivered(&mut dispatch), Some(1));
            // Every later opening reaches the listening page right away.
            assert_eq!(
                dispatch.open(opening(2)).map(|target| target.menu_id),
                Some(2)
            );
        }

        #[test]
        fn repeated_ready_redelivers_only_the_unmeasured_opening() {
            let mut dispatch = MenuDispatch::new();
            assert_eq!(
                delivered(&mut dispatch),
                None,
                "nothing waits before the first opening"
            );
            assert_eq!(
                dispatch.open(opening(3)).map(|target| target.menu_id),
                Some(3)
            );

            // A listener that registers again re-receives the opening the page
            // has not measured yet, so registration never silently loses it.
            assert_eq!(delivered(&mut dispatch), Some(3));
            assert!(dispatch.claim_display(3).is_some());
            assert_eq!(
                delivered(&mut dispatch),
                None,
                "a measured opening is not delivered again"
            );
        }

        #[test]
        fn newest_opening_replaces_the_waiting_one_and_ignores_its_size() {
            let mut dispatch = MenuDispatch::new();
            assert!(dispatch.open(opening(5)).is_none());
            assert!(dispatch.open(opening(6)).is_none());
            assert_eq!(delivered(&mut dispatch), Some(6));

            // A size report from the replaced opening must not show a menu.
            assert!(dispatch.claim_display(5).is_none());
            assert_eq!(delivered(&mut dispatch), Some(6));
            assert!(dispatch.claim_display(6).is_some());
            assert!(
                dispatch.claim_display(6).is_none(),
                "one measured size shows one menu"
            );
        }

        #[test]
        fn hiding_drops_the_opening_no_late_report_can_revive() {
            let mut dispatch = MenuDispatch::new();
            assert!(dispatch.open(opening(7)).is_none());
            dispatch.hide();

            // Neither a page that becomes ready later nor the size of the
            // dropped opening may bring the old menu back.
            assert_eq!(delivered(&mut dispatch), None);
            assert!(dispatch.claim_display(7).is_none());
        }
    };

    (candidate_pipe) => {
        use super::*;
        use std::sync::mpsc;
        use yivacy_ipc::engine::{CandidateAction, CandidateActionRequest};
        use yivacy_ipc::{CandidateItem, ScreenRect};

        fn test_sender(capacity: usize) -> (UiSender, mpsc::Receiver<EngineRequest>) {
            let (tx, rx) = mpsc::sync_channel(capacity);
            (UiSender::test(tx), rx)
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
                        tags: Vec::new(),
                        annotation: None,
                        actionable: true,
                        pinned: false,
                    },
                    CandidateItem {
                        id: 102,
                        text: "二".into(),
                        tags: vec![yivacy_ipc::CandidateTag::User],
                        annotation: None,
                        actionable: false,
                        pinned: false,
                    },
                ],
            }
        }

        #[test]
        fn routing_tracks_revisions_layout_append_and_reconnect_clears_surface() {
            let mut routing = CandidateRouting::default();
            let (sender_a, _rx_a) = test_sender(4);
            let (sender_b, _rx_b) = test_sender(4);

            assert!(!routing.connected(sender_a));
            assert!(routing.apply_snapshot(&snapshot(1, true, true)));
            let snap_rev = routing.snapshot_revision();
            let layout_rev = routing.layout_revision();

            // Tail append increments `revision` while keeping layout/snapshot revisions pinned.
            let append_rev = routing
                .append_candidates(&[CandidateItem {
                    id: 103,
                    text: "三".into(),
                    tags: Vec::new(),
                    annotation: None,
                    actionable: true,
                    pinned: false,
                }])
                .expect("tail append should succeed");
            assert!(append_rev > layout_rev);
            assert_eq!(routing.layout_revision(), layout_rev);
            assert_eq!(routing.snapshot_revision(), snap_rev);

            // Unchanged state update is a no-op; modified state opens a new layout revision.
            assert!(routing
                .apply_state(CandidateStateUpdate {
                    visible: true,
                    selectable: true,
                    anchor: snapshot(1, true, true).anchor,
                })
                .is_none());
            let new_layout = routing
                .apply_state(CandidateStateUpdate {
                    visible: true,
                    selectable: false,
                    anchor: snapshot(1, true, true).anchor,
                })
                .expect("changed selectable state should advance layout revision");
            assert_eq!(routing.layout_revision(), new_layout);
            assert_eq!(routing.snapshot_revision(), snap_rev);

            // Disconnect clears active snapshot; reconnect clears any remaining snapshot.
            assert!(routing.disconnected());
            assert!(routing.snapshot().is_none());
            assert!(!routing.apply_snapshot(&snapshot(2, true, true)));
            assert!(!routing.connected(sender_b));
            assert!(routing.apply_snapshot(&snapshot(3, true, true)));

            // Local close request hides the surface once.
            assert!(routing.hide_active_snapshot().is_some());
            assert!(routing.hide_active_snapshot().is_none());
            let hidden = routing.snapshot().unwrap();
            assert!(!hidden.visible);
            assert!(!hidden.selectable);
        }

        #[test]
        fn routing_validates_selects_viewports_and_queue_backpressure() {
            let mut routing = CandidateRouting::default();
            let (sender, rx) = test_sender(1);
            routing.connected(sender);
            routing.apply_snapshot(&snapshot(7, true, true));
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
                Ok(EngineRequest::UiSelect {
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

        #[test]
        fn routing_validates_candidate_actions_before_sending_them() {
            let mut routing = CandidateRouting::default();
            let (sender, rx) = test_sender(2);
            assert_eq!(
                routing.send_candidate_action(101, 1, CandidateAction::Block),
                Err(RoutingError::Unavailable)
            );

            routing.connected(sender);
            routing.apply_snapshot(&snapshot(7, true, true));
            let snap_rev = routing.snapshot_revision();

            assert_eq!(
                routing.send_candidate_action(101, snap_rev + 1, CandidateAction::Pin),
                Err(RoutingError::Stale)
            );
            assert_eq!(
                routing.send_candidate_action(999, snap_rev, CandidateAction::Pin),
                Err(RoutingError::Invalid)
            );

            assert_eq!(
                routing.send_candidate_action(102, snap_rev, CandidateAction::DeleteUserEntry),
                Ok(())
            );
            assert!(matches!(
                rx.try_recv(),
                Ok(EngineRequest::UiCandidateAction(CandidateActionRequest {
                    candidate_id: 102,
                    snapshot_revision: 7,
                    action: CandidateAction::DeleteUserEntry,
                }))
            ));

            // A retained but unselectable list rejects actions like selection.
            routing.apply_state(CandidateStateUpdate {
                visible: true,
                selectable: false,
                anchor: snapshot(7, true, true).anchor,
            });
            assert_eq!(
                routing.send_candidate_action(101, snap_rev, CandidateAction::Block),
                Err(RoutingError::Stale)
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
                    tags: Vec::new(),
                    annotation: None,
                    actionable: true,
                    pinned: false,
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
            let snapshot: CandidateSnapshot = CandidateSnapshot {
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

        #[test]
        fn snapshot_hide_rule_covers_empty_selectable_and_invisible_lists() {
            let mut snapshot = CandidateSnapshot {
                revision: 1,
                generation: 1,
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: Vec::new(),
            };
            assert!(snapshot_should_hide(&snapshot));
            snapshot.selectable = false;
            assert!(!snapshot_should_hide(&snapshot));
            snapshot.visible = false;
            assert!(snapshot_should_hide(&snapshot));
        }
    };

    (ui_preferences) => {
        use super::*;

        #[test]
        fn candidate_layout_defaults_to_horizontal_and_round_trips_vertical() {
            use crate::ui_preferences::CandidateLayout;

            let existing: UiPreferences =
                serde_json::from_str(r#"{"candidate_ui":{"candidates_per_page":5}}"#).unwrap();
            assert_eq!(existing.candidate_ui.layout, CandidateLayout::Horizontal);
            assert_eq!(existing.candidate_ui.candidates_per_page, 5);
            assert_eq!(existing.candidate_ui.dark_colors.background, "#20262C");

            let vertical: UiPreferences =
                serde_json::from_str(r#"{"candidate_ui":{"layout":"vertical"}}"#).unwrap();
            assert_eq!(vertical.candidate_ui.layout, CandidateLayout::Vertical);
            let saved = serde_json::to_value(&vertical).unwrap();
            assert_eq!(saved["candidate_ui"]["layout"], "vertical");
            assert!(serde_json::from_str::<UiPreferences>(
                r#"{"candidate_ui":{"layout":"diagonal"}}"#
            )
            .is_err());
        }

        #[test]
        fn default_ui_preferences_are_valid_and_malformed_inputs_fail_validation() {
            let prefs = UiPreferences::default();
            assert!(prefs.validate().is_ok());
            assert_eq!(prefs.candidate_tags, CandidateTagConfig::DEFAULT);

            let partial_tags: UiPreferences =
                serde_json::from_str(r#"{"candidate_tags":{"gram":true}}"#).unwrap();
            assert_eq!(
                partial_tags.candidate_tags,
                CandidateTagConfig {
                    gram: true,
                    user: true,
                    onnx: false,
                    correction: true,
                }
            );
            assert!(serde_json::from_str::<UiPreferences>(
                r#"{"candidate_tags":{"unknown":true}}"#
            )
            .is_err());

            // 8-digit RGBA hex is accepted alongside 6-digit RGB hex.
            let mut with_alpha = prefs.clone();
            with_alpha.candidate_ui.colors.background = "#102030ee".into();
            with_alpha.candidate_ui.dark_colors.background = "#102030ee".into();
            assert!(with_alpha.validate().is_ok());

            for bad_color in ["102030", "#12345", "#1234567", "#zzzzzz"] {
                let mut invalid = prefs.clone();
                invalid.candidate_ui.colors.accent = bad_color.into();
                assert!(
                    invalid.validate().is_err(),
                    "{bad_color} should be rejected"
                );
            }

            let mut invalid_dark = prefs.clone();
            invalid_dark.candidate_ui.dark_colors.accent = "invalid".into();
            assert!(invalid_dark.validate().is_err());

            let mut out_of_range = prefs;
            out_of_range.candidate_ui.candidates_per_page = 0;
            assert!(out_of_range.validate().is_err());

            // Unknown fields must be rejected by `deny_unknown_fields`.
            let unknown_field = r##"{"candidate_ui":{"unknown":true}}"##;
            assert!(serde_json::from_str::<UiPreferences>(unknown_field).is_err());
        }
    };

    (diagnostics) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        #[test]
        fn debug_enabled_tracks_log_level_and_append_creates_parent() {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "yivacy-ui-diagnostics-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).unwrap();
            let on_cfg = root.join("debug.json");
            let off_cfg = root.join("warn.json");
            let bad_cfg = root.join("bad.json");
            std::fs::write(&on_cfg, br#"{"log_level":"debug"}"#).unwrap();
            std::fs::write(&off_cfg, br#"{"log_level":"warn"}"#).unwrap();
            std::fs::write(&bad_cfg, b"{broken").unwrap();

            assert!(debug_enabled(&on_cfg));
            assert!(!debug_enabled(&off_cfg));
            assert!(!debug_enabled(&bad_cfg));
            assert!(!debug_enabled(&root.join("missing.json")));

            let log_path = root.join("logs").join("ui.log");
            append_line(&log_path, "line-one");
            append_line(&log_path, "line-two");
            assert_eq!(
                std::fs::read_to_string(&log_path)
                    .unwrap()
                    .lines()
                    .collect::<Vec<_>>(),
                vec!["line-one", "line-two"]
            );
            let _ = std::fs::remove_dir_all(&root);
        }
    };

    (application) => {
        #[cfg(windows)]
        #[test]
        fn settings_wakeup_receives_posted_message_and_drops_cleanly() {
            use super::*;
            use std::cell::RefCell;
            use std::rc::Rc;
            use std::time::Duration;
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, IsWindow, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
            };

            let class_name = format!("YivacyUiWakeTest{}", std::process::id());
            let received = Rc::new(RefCell::new(Vec::new()));
            let received_clone = Rc::clone(&received);
            let wakeup = wakeup::SettingsWakeup::create_with_class(&class_name, move |target| {
                received_clone.borrow_mut().push(target);
            })
            .expect("test wakeup window should be created");
            let raw_hwnd = wakeup.hwnd_raw();
            let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);

            assert!(wakeup::notify_window(
                &class_name,
                SettingsWakeTarget::Settings,
                Duration::from_millis(200)
            ));
            assert!(wakeup::notify_window(
                &class_name,
                SettingsWakeTarget::Guide,
                Duration::from_millis(200)
            ));

            let mut msg = MSG::default();
            // SAFETY: pumping messages queued for this thread's test wakeup window.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            assert_eq!(
                *received.borrow(),
                vec![SettingsWakeTarget::Settings, SettingsWakeTarget::Guide]
            );

            drop(wakeup);
            // SAFETY: draining `WM_CLOSE` / `WM_DESTROY` posted by `Drop`.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        }
    };
}

pub(crate) use yivacy_tests;

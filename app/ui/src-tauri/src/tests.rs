macro_rules! yivacy_tests {
    (candidate_geometry) => {
        use super::*;

        fn screen(left: i32, top: i32, right: i32, bottom: i32) -> ScreenRect {
            ScreenRect {
                left,
                top,
                right,
                bottom,
            }
        }

        #[test]
        fn candidate_window_position_clamps_to_work_area_on_both_axes() {
            let work = screen(0, 0, 1920, 1040);
            let size = PhysicalSize::new(260, 220);
            let place = |anchor: ScreenRect, size: PhysicalSize<u32>| {
                candidate_window_position(anchor, work, size, 1.0)
            };
            // Standard caret with room below places the window right below the anchor.
            let below = place(screen(300, 200, 320, 224), size);
            assert_eq!(below.y, 224 - CANDIDATE_SHADOW_PADDING_TOP_PX as i32);
            // Near the bottom-right corner it flips above and clamps to the right edge.
            let flipped = place(screen(1850, 980, 1890, 1010), size);
            let shadow_bottom = CANDIDATE_SHADOW_PADDING_BOTTOM_PX as i32;
            assert!(flipped.y + size.height as i32 <= work.bottom);
            assert!(flipped.y <= 980 + shadow_bottom - size.height as i32);
            assert!(flipped.x + size.width as i32 <= work.right);
            assert!(flipped.x >= work.left);
            // Overflowing the right edge clamps the window flush with the work area.
            let wide = PhysicalSize::new(400, 120);
            let clamped = place(screen(1600, 200, 1610, 224), wide);
            assert_eq!(clamped.x, 1920 - 400);
            assert!(clamped.x >= work.left);
            assert!(clamped.x + wide.width as i32 <= work.right);
        }

        #[test]
        fn geometry_clamps_limits_dpi_size_and_fallback_anchor() {
            let work = screen(100, 50, 2020, 1130);
            let disp = CandidateDisplay {
                work_area: work,
                anchor: ScreenRect::default(),
                scale_factor: 1.5,
            };
            let limits = candidate_window_limits_for_display(disp);
            assert_eq!(limits.max_window_width, 1280);
            assert_eq!(limits.max_window_height, 720);
            // Sizes clamp to minimum/maximum windows, scale by DPI, and stay inside the work area.
            let too_small = candidate_physical_size(1, 1, disp);
            assert_eq!(too_small.width, 300);
            assert_eq!(candidate_physical_size(240, 120, disp).width, 360);
            assert!(too_small.height >= CANDIDATE_WINDOW_MIN_HEIGHT_PX);
            let oversized = candidate_physical_size(5000, 5000, disp);
            let max_height = (f64::from(CANDIDATE_WINDOW_MAX_HEIGHT_PX) * 1.5).round() as u32;
            assert!(oversized.width <= area_width(work));
            assert!(oversized.height <= max_height);
            // Invalid anchors fall back to the cursor (+20px) or the work-area center.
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
        fn menu_geometry_stays_beside_the_candidate_and_inside_the_work_area() {
            let work = screen(100, 50, 2020, 1130);
            let rect = screen(400, 300, 700, 360);
            let anchor = (550, 330);
            let size = PhysicalSize::new(216, 120);
            let gap = 4;
            let place = |rect, anchor, size, vertical| {
                beside_position(rect, anchor, size, work, vertical, gap)
            };
            // A horizontal candidate window keeps the menu below or above it,
            // centered on the card the pointer opened it from.
            let below = place(rect, anchor, size, false);
            assert_eq!((below.x, below.y), (550 - 216 / 2, 360 + gap));
            let above = place(screen(400, 1050, 700, 1110), anchor, size, false);
            assert_eq!((above.x, above.y), (550 - 216 / 2, 1050 - gap - 120));
            // A vertical candidate window keeps the menu beside it, centered on the same card.
            let right = place(rect, anchor, size, true);
            assert_eq!((right.x, right.y), (700 + gap, 330 - 120 / 2));
            let left = place(screen(1900, 300, 1960, 360), anchor, size, true);
            assert_eq!((left.x, left.y), (1900 - gap - 216, 330 - 120 / 2));
            // A popup larger than the work area stays pinned to its origin.
            let huge = PhysicalSize::new(4096, 4096);
            let oversized = place(rect, anchor, huge, false);
            assert_eq!((oversized.x, oversized.y), (100, 50));
        }

        #[test]
        fn menu_and_surface_rects_follow_candidate_size_and_shadow_padding() {
            let rect = screen(400, 300, 700, 360);
            // The menu's long axis never exceeds the candidate window's; fitting menus keep their size.
            let oversized = PhysicalSize::new(500, 500);
            let horizontal = menu_size_within_candidate(oversized, rect, false);
            assert_eq!((horizontal.width, horizontal.height), (300, 500));
            let vertical = menu_size_within_candidate(oversized, rect, true);
            assert_eq!((vertical.width, vertical.height), (500, 60));
            // Visible surface drops the shadow padding, scaled by DPI.
            let padded = screen(100, 50, 500, 300);
            assert_eq!(
                candidate_surface_rect(padded, 1.0),
                screen(120, 68, 480, 272)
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
        fn dispatch_waits_for_listener_redelivers_unmeasured_and_delivers_later_openings() {
            let mut dispatch = MenuDispatch::new();
            // An opening before the page listens waits; readiness delivers it once.
            assert!(dispatch.open(opening(1)).is_none());
            assert_eq!(delivered(&mut dispatch), Some(1));
            // Every later opening reaches the listening page right away.
            assert_eq!(dispatch.open(opening(2)).map(|t| t.menu_id), Some(2));
            // A re-registered listener receives the still-unmeasured opening again;
            // measuring it shows the menu exactly once and stops redelivery.
            assert_eq!(delivered(&mut dispatch), Some(2));
            assert!(dispatch.claim_display(2).is_some());
            assert_eq!(delivered(&mut dispatch), None);
        }

        #[test]
        fn newest_opening_wins_stale_sizes_are_ignored_and_hide_drops_it() {
            let mut dispatch = MenuDispatch::new();
            assert!(dispatch.open(opening(5)).is_none());
            assert!(dispatch.open(opening(6)).is_none());
            assert_eq!(delivered(&mut dispatch), Some(6));
            // A size report from the replaced opening must not show a menu or consume the newest.
            assert!(dispatch.claim_display(5).is_none());
            assert_eq!(delivered(&mut dispatch), Some(6));
            assert!(dispatch.claim_display(6).is_some());
            assert!(dispatch.claim_display(6).is_none());
            // Hiding drops the opening, so neither a late readiness nor its size can revive it.
            let _ = dispatch.open(opening(7));
            dispatch.hide();
            assert_eq!(delivered(&mut dispatch), None);
            assert!(dispatch.claim_display(7).is_none());
        }
    };

    (candidate_pipe) => {
        use super::RoutingError::{Disconnected, Full, Invalid, Stale, Unavailable};
        use super::*;
        use std::sync::mpsc;
        use yivacy_ipc::engine::{CandidateAction as Act, CandidateActionRequest};
        use yivacy_ipc::{CandidateItem, ScreenRect};

        fn test_sender(capacity: usize) -> (UiSender, mpsc::Receiver<EngineRequest>) {
            let (tx, rx) = mpsc::sync_channel(capacity);
            (UiSender::test(tx), rx)
        }

        fn candidate(id: u32, text: &str) -> CandidateItem {
            CandidateItem {
                id,
                text: text.into(),
                tags: Vec::new(),
                annotation: None,
                actionable: true,
                pinned: false,
            }
        }

        fn snapshot(revision: u64, visible: bool, selectable: bool) -> CandidateSnapshot {
            CandidateSnapshot {
                revision,
                generation: 1,
                selected_id: Some(101),
                visible,
                selectable,
                anchor: ScreenRect::default(),
                candidates: vec![candidate(101, "一"), candidate(102, "二")],
            }
        }

        fn expect_error(result: Result<(), RoutingError>, error: RoutingError) {
            assert_eq!(result, Err(error));
        }

        #[test]
        fn routing_tracks_revisions_layout_append_and_reconnect_clears_surface() {
            let mut routing = CandidateRouting::default();
            let (sender_a, _rx_a) = test_sender(4);
            let (sender_b, _rx_b) = test_sender(4);
            assert!(!routing.connected(sender_a));
            assert!(routing.apply_snapshot(&snapshot(1, true, true)));
            let (snap_rev, layout_rev) = (routing.snapshot_revision(), routing.layout_revision());
            // Tail append advances only the current revision.
            let appended = candidate(103, "三");
            let append_rev = routing.append_candidates(&[appended]).unwrap();
            assert!(append_rev > layout_rev);
            assert_eq!(routing.layout_revision(), layout_rev);
            assert_eq!(routing.snapshot_revision(), snap_rev);
            // Unchanged state is a no-op; a changed field opens a new layout revision.
            let anchor = snapshot(1, true, true).anchor;
            let state_update = |selectable| CandidateStateUpdate {
                visible: true,
                selectable,
                anchor,
            };
            assert!(routing.apply_state(state_update(true)).is_none());
            let new_layout = routing.apply_state(state_update(false)).unwrap();
            assert_eq!(routing.layout_revision(), new_layout);
            assert_eq!(routing.snapshot_revision(), snap_rev);
            // Disconnect drops the snapshot; reconnect clears again and only a connected route accepts one.
            assert!(routing.disconnected());
            assert!(routing.snapshot().is_none());
            assert!(!routing.apply_snapshot(&snapshot(2, true, true)));
            assert!(!routing.connected(sender_b));
            assert!(routing.apply_snapshot(&snapshot(3, true, true)));
            // A local close hides the active surface exactly once.
            assert!(routing.hide_active_snapshot().is_some());
            assert!(routing.hide_active_snapshot().is_none());
            let hidden = routing.snapshot().unwrap();
            assert!(!hidden.visible && !hidden.selectable);
        }

        #[test]
        fn routing_validates_requests_and_reports_queue_backpressure() {
            let mut routing = CandidateRouting::default();
            let (sender, rx) = test_sender(2);
            expect_error(
                routing.send_candidate_action(101, 1, Act::Block),
                Unavailable,
            );
            routing.connected(sender);
            routing.apply_snapshot(&snapshot(7, true, true));
            let snap_rev = routing.snapshot_revision();
            let anchor = snapshot(7, true, true).anchor;
            let state_update = |selectable| CandidateStateUpdate {
                visible: true,
                selectable,
                anchor,
            };
            // Selection rejects stale revisions and unknown candidates; actions reject the same.
            expect_error(
                routing.send_candidate_select(101, snap_rev.saturating_sub(1)),
                Stale,
            );
            expect_error(routing.send_candidate_select(999, snap_rev), Invalid);
            expect_error(
                routing.send_candidate_action(101, snap_rev + 1, Act::Pin),
                Stale,
            );
            expect_error(
                routing.send_candidate_action(999, snap_rev, Act::Pin),
                Invalid,
            );
            // Viewport rejects a stale generation, an out-of-range page, and an unknown selected candidate.
            let viewport = |page_index, generation, selected_index| CandidateViewport {
                page_starts: vec![0],
                navigation_id: 0,
                page_index,
                generation,
                selected_index,
            };
            let send_viewport = |viewport| routing.send_candidate_viewport(viewport);
            expect_error(send_viewport(viewport(0, 2, None)), Stale);
            expect_error(send_viewport(viewport(1, 1, None)), Invalid);
            expect_error(send_viewport(viewport(0, 1, Some(99))), Invalid);
            // Capacity two queues two requests, then reports Full without blocking.
            assert_eq!(routing.send_candidate_select(102, snap_rev), Ok(()));
            let action = routing.send_candidate_action(102, snap_rev, Act::DeleteUserEntry);
            assert_eq!(action, Ok(()));
            expect_error(routing.send_candidate_select(101, snap_rev), Full);
            assert_eq!(
                rx.try_recv().unwrap(),
                EngineRequest::UiSelect {
                    candidate_id: 102,
                    snapshot_revision: 7,
                }
            );
            assert_eq!(
                rx.try_recv().unwrap(),
                EngineRequest::UiCandidateAction(CandidateActionRequest {
                    candidate_id: 102,
                    snapshot_revision: 7,
                    action: Act::DeleteUserEntry,
                })
            );
            // A retained but unselectable list rejects selection and actions as stale.
            routing.apply_state(state_update(false));
            expect_error(
                routing.send_candidate_action(101, snap_rev, Act::Block),
                Stale,
            );
            // Once the receiver is gone, a visible selectable list reports a disconnected channel.
            drop(rx);
            routing.apply_state(state_update(true));
            expect_error(routing.send_candidate_select(102, snap_rev), Disconnected);
        }
    };
    (candidate_window) => {
        use super::*;
        use yivacy_ipc::CandidateItem;

        fn candidate_item() -> CandidateItem {
            CandidateItem {
                id: 1,
                text: "测".into(),
                tags: Vec::new(),
                annotation: None,
                actionable: true,
                pinned: false,
            }
        }

        fn snapshot(
            visible: bool,
            selectable: bool,
            candidates: Vec<CandidateItem>,
        ) -> CandidateSnapshot {
            CandidateSnapshot {
                revision: 5,
                generation: 1,
                selected_id: Some(1),
                visible,
                selectable,
                anchor: ScreenRect::default(),
                candidates,
            }
        }

        #[test]
        fn content_size_hide_rule_and_empty_view_serialization_keep_contracts() {
            let visible = snapshot(true, true, vec![candidate_item()]);
            // A tail append keeps both the opened layout revision and current revision valid.
            assert!(candidate_content_size_is_current(Some(&visible), 5, 6, 5));
            assert!(candidate_content_size_is_current(Some(&visible), 5, 6, 6));
            // Prior layout generations and future revisions are rejected.
            assert!(!candidate_content_size_is_current(Some(&visible), 5, 6, 4));
            assert!(!candidate_content_size_is_current(Some(&visible), 5, 6, 7));
            let hidden = CandidateSnapshot {
                visible: false,
                ..visible.clone()
            };
            assert!(!candidate_content_size_is_current(Some(&hidden), 5, 5, 5));
            let mut empty = CandidateSnapshot {
                candidates: Vec::new(),
                ..visible.clone()
            };
            empty.selected_id = None;
            assert!(!candidate_content_size_is_current(Some(&empty), 5, 5, 5));
            assert!(!candidate_content_size_is_current(None, 5, 5, 5));
            // Empty selectable and invisible lists hide; an unselectable retained list does not.
            assert!(snapshot_should_hide(&empty));
            assert!(!snapshot_should_hide(&snapshot(true, false, Vec::new())));
            assert!(snapshot_should_hide(&hidden));
            // An empty view serializes an explicit candidates array and a null selected id.
            let view = CandidateView {
                snapshot: &empty,
                native_revision: 5,
                snapshot_revision: 5,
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
        fn ui_preferences_validate_defaults_layouts_palettes_and_unknown_fields() {
            use crate::ui_preferences::CandidateLayout;
            let prefs = UiPreferences::default();
            assert!(prefs.validate().is_ok());
            // Documents without layout, tags, or palette fields fall back to defaults.
            let existing: UiPreferences =
                serde_json::from_str(r#"{"candidate_ui":{"candidates_per_page":5}}"#).unwrap();
            assert_eq!(existing.candidate_ui.layout, CandidateLayout::Horizontal);
            assert_eq!(existing.candidate_ui.candidates_per_page, 5);
            assert_eq!(existing.candidate_ui.dark_colors.background, "#20262C");
            let partial: UiPreferences =
                serde_json::from_str(r#"{"candidate_tags":{"gram":true}}"#).unwrap();
            assert_eq!(
                partial.candidate_tags,
                CandidateTagConfig {
                    gram: true,
                    ..CandidateTagConfig::DEFAULT
                }
            );
            let vertical: UiPreferences =
                serde_json::from_str(r#"{"candidate_ui":{"layout":"vertical"}}"#).unwrap();
            assert_eq!(vertical.candidate_ui.layout, CandidateLayout::Vertical);
            let saved = serde_json::to_value(&vertical).unwrap();
            assert_eq!(saved["candidate_ui"]["layout"], "vertical");
            // 8-digit RGBA hex is accepted alongside 6-digit RGB hex.
            let mut with_alpha = prefs.clone();
            with_alpha.candidate_ui.colors.background = "#102030ee".into();
            with_alpha.candidate_ui.dark_colors.background = "#102030ee".into();
            assert!(with_alpha.validate().is_ok());
            for bad in ["102030", "#12345", "#1234567", "#zzzzzz"] {
                let mut invalid = prefs.clone();
                invalid.candidate_ui.colors.accent = bad.into();
                assert!(invalid.validate().is_err(), "{bad} should be rejected");
            }
            let mut invalid_dark = prefs.clone();
            invalid_dark.candidate_ui.dark_colors.accent = "invalid".into();
            assert!(invalid_dark.validate().is_err());
            let mut out_of_range = prefs;
            out_of_range.candidate_ui.candidates_per_page = 0;
            assert!(out_of_range.validate().is_err());
            // Invalid enum values and unknown fields are rejected at every level.
            for invalid in [
                r#"{"candidate_ui":{"layout":"diagonal"}}"#,
                r#"{"candidate_ui":{"unknown":true}}"#,
                r#"{"candidate_tags":{"unknown":true}}"#,
            ] {
                assert!(serde_json::from_str::<UiPreferences>(invalid).is_err());
            }
        }
    };

    (diagnostics) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        #[test]
        fn debug_enabled_tracks_log_level_and_append_creates_parent() {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "yivacy-ui-diag-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).unwrap();
            let cfg = |name: &str, body: &str| {
                let path = root.join(name);
                std::fs::write(&path, body).unwrap();
                path
            };
            assert!(debug_enabled(&cfg("on.json", r#"{"log_level":"debug"}"#)));
            assert!(!debug_enabled(&cfg("off.json", r#"{"log_level":"warn"}"#)));
            // Appends create the log parent and preserve line order.
            let log_path = root.join("logs").join("ui.log");
            append_line(&log_path, "line-one");
            append_line(&log_path, "line-two");
            assert_eq!(
                std::fs::read_to_string(&log_path).unwrap(),
                "line-one\nline-two\n"
            );
            let _ = std::fs::remove_dir_all(&root);
        }
    };

    (application) => {
        #[test]
        fn each_configured_window_belongs_to_one_process() {
            let config: serde_json::Value =
                serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
            for window in config["app"]["windows"].as_array().unwrap() {
                let label = window["label"].as_str().unwrap();
                assert_eq!(crate::owns_window(true, label), label == "settings");
                assert_eq!(crate::owns_window(false, label), label != "settings");
            }
        }

        #[cfg(windows)]
        #[test]
        fn settings_wakeup_receives_posted_message_and_drops_cleanly() {
            use super::*;
            use std::cell::RefCell;
            use std::rc::Rc;
            use std::time::Duration;
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, IsWindow, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
            };
            const PEER: &str = "YIVACY_TEST_MESSAGE_CLASS";
            if let Ok(class_name) = std::env::var(PEER) {
                let (hwnd, owner) = wakeup::find(&class_name).unwrap();
                assert_ne!(owner, std::process::id());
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
                assert!(wakeup::post(hwnd, wakeup::RELOAD));
                assert!(wakeup::post(hwnd, wakeup::STOP));
                return;
            }
            let class_name = format!("YivacyUiWakeTest{}", std::process::id());
            let received = Rc::new(RefCell::new(Vec::new()));
            let received_clone = Rc::clone(&received);
            let wakeup = wakeup::MessageWindow::create_with_class(&class_name, move |target| {
                received_clone.borrow_mut().push(target);
            })
            .expect("test wakeup window should be created");
            let hwnd = HWND(wakeup.hwnd_raw() as *mut std::ffi::c_void);
            // Use a separate process so only the named message window connects the two sides.
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "application::tests::settings_wakeup_receives_posted_message_and_drops_cleanly",
                ])
                .env(PEER, &class_name)
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            let pump = || unsafe {
                // SAFETY: pumps messages queued for this thread's test wakeup window.
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            };
            pump();
            let expected = [
                wakeup::Signal::Open(SettingsWakeTarget::Settings),
                wakeup::Signal::Open(SettingsWakeTarget::Guide),
                wakeup::Signal::Reload,
                wakeup::Signal::Stop,
            ];
            assert_eq!(received.borrow().as_slice(), expected.as_slice());
            drop(wakeup);
            // Draining `WM_CLOSE` / `WM_DESTROY` posted by `Drop` destroys the window.
            pump();
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        }
    };
}

pub(crate) use yivacy_tests;

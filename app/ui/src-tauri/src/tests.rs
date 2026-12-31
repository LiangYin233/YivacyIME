macro_rules! yivacy_tests {
    (candidate_native) => {
        use super::*;
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        use windows::Win32::UI::WindowsAndMessaging::{
            CWP_SKIPDISABLED, ChildWindowFromPointEx, CreateWindowExW, DestroyWindow, GW_HWNDPREV,
            SW_SHOWNOACTIVATE, ShowWindow, WA_INACTIVE, WINDOW_EX_STYLE, WM_ACTIVATE, WS_CHILD,
            WS_EX_TOPMOST, WS_VISIBLE,
        };
        use windows::core::w;

        // Both popup tests manipulate the same desktop Z-order and popup surfaces.
        static POPUP_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

        thread_local! {
            static ACTIVATED: Cell<bool> = const { Cell::new(false) };
            static LEAKED_INPUT: Cell<bool> = const { Cell::new(false) };
            static POINTER_EVENTS: RefCell<Vec<(usize, PopupPointer)>> = const { RefCell::new(Vec::new()) };
        }

        unsafe extern "system" fn track_inner(
            hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize,
        ) -> LRESULT {
            if msg == WM_ACTIVATE && wp.0 as u16 != WA_INACTIVE as u16 {
                ACTIVATED.set(true);
            }
            if matches!(
                msg,
                WM_LBUTTONDOWN
                    | WM_LBUTTONDBLCLK
                    | WM_LBUTTONUP
                    | WM_RBUTTONDOWN
                    | WM_RBUTTONDBLCLK
                    | WM_RBUTTONUP
                    | WM_MBUTTONDOWN
                    | WM_MBUTTONDBLCLK
                    | WM_MBUTTONUP
                    | WM_XBUTTONDOWN
                    | WM_XBUTTONDBLCLK
                    | WM_XBUTTONUP
                    | WM_CONTEXTMENU
            ) {
                LEAKED_INPUT.set(true);
            }
            if msg == WM_DESTROY {
                // SAFETY: remove our own test subclass on window destruction.
                let _ = unsafe { RemoveWindowSubclass(hwnd, Some(track_inner), id) };
            }
            // SAFETY: forward the original subclass arguments.
            unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
        }

        fn observe_popup(window: HWND, popup: Popup) {
            // SAFETY: the test owns the window and both subclasses on this thread.
            unsafe {
                // Install inner observer before `observe` so comctl32 runs `window_proc`
                // first and any unswallowed button message reaches `track_inner`.
                SetWindowSubclass(window, Some(track_inner), 2, 0).ok().unwrap();
                for _ in 0..2 {
                    CreateWindowExW(WINDOW_EX_STYLE::default(), w!("STATIC"), None,
                        WS_CHILD | WS_VISIBLE, 0, 0, 8, 8, Some(window), None, None, None).unwrap();
                }
                observe(window, popup, Rc::new(move |event| {
                    POINTER_EVENTS.with_borrow_mut(|events| events.push((popup as usize, event)));
                })).unwrap();
            }
        }

        #[test]
        fn light_dismiss_tracks_only_visible_changes() {
            let first = RECT {
                left: 1,
                top: 2,
                right: 11,
                bottom: 12,
            };
            let moved = RECT {
                top: 4,
                bottom: 14,
                ..first
            };
            let resized = RECT { right: 20, ..moved };
            assert_eq!(transition(None, None), None);
            assert_eq!(transition(None, Some(first)), Some(EVENT_OBJECT_IME_SHOW));
            assert_eq!(transition(Some(first), Some(first)), None);
            assert_eq!(
                transition(Some(first), Some(moved)),
                Some(EVENT_OBJECT_IME_CHANGE)
            );
            assert_eq!(
                transition(Some(moved), Some(resized)),
                Some(EVENT_OBJECT_IME_CHANGE)
            );
            assert_eq!(transition(Some(resized), None), Some(EVENT_OBJECT_IME_HIDE));
        }

        #[test]
        fn native_popup_normalizes_styles_hittests_insets_and_emits_candidate_ime_events_only() {
            use windows::Win32::System::Threading::GetCurrentThreadId;
            use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
            use windows::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
                WINEVENT_OUTOFCONTEXT,
            };
            thread_local! {
                static EVENTS: std::cell::RefCell<Vec<(HWND, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            unsafe extern "system" fn record(_: HWINEVENTHOOK, event: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
                EVENTS.with_borrow_mut(|events| events.push((hwnd, event)));
            }
            let _guard = POPUP_TEST.lock().unwrap();
            ACTIVATED.set(false);
            LEAKED_INPUT.set(false);
            // SAFETY: observe only this test thread and display non-activating, offscreen popups.
            unsafe {
                // Start with Tao-like top-level styles so normalization is exercised end to end.
                let tao_style = WS_CAPTION | WS_SYSMENU | WS_CLIPSIBLINGS;
                let tao_ex = WS_EX_APPWINDOW | WS_EX_WINDOWEDGE;
                let window = CreateWindowExW(tao_ex, w!("STATIC"), None,
                    tao_style, -30000, -30000, 80, 60, None, None, None, None).unwrap();
                observe_popup(window, Popup::Candidate);
                let menu = CreateWindowExW(tao_ex, w!("STATIC"), None,
                    tao_style, -30000, -30000, 60, 40, None, None, None, None).unwrap();
                set_owner(menu, window).unwrap();
                observe_popup(menu, Popup::Menu);

                for (name, hwnd) in [("candidate", window), ("menu", menu)] {
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
                    assert_eq!(style & (WS_POPUP.0 | WS_CLIPSIBLINGS.0), WS_POPUP.0 | WS_CLIPSIBLINGS.0, "{name} style={style:#x}");
                    assert_eq!(style & (WS_CAPTION.0 | WS_SYSMENU.0 | WS_THICKFRAME.0), 0, "{name} style={style:#x}");
                    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
                    let required_ex = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
                    assert_eq!(ex & required_ex, required_ex, "{name} ex={ex:#x} required={required_ex:#x}");
                    assert_eq!(ex & (WS_EX_APPWINDOW.0 | WS_EX_WINDOWEDGE.0), 0, "{name} ex={ex:#x}");
                }

                // Children created later (e.g. WebView2 host recreation) are disabled immediately.
                let late_child = CreateWindowExW(
                    WINDOW_EX_STYLE::default(), w!("STATIC"), None,
                    WS_CHILD | WS_VISIBLE, 0, 0, 8, 8, Some(window), None, None, None,
                ).unwrap();
                assert!(!IsWindowEnabled(late_child).as_bool());

                let hook = SetWinEventHook(EVENT_OBJECT_IME_SHOW, EVENT_OBJECT_IME_CHANGE,
                    None, Some(record), std::process::id(), GetCurrentThreadId(), WINEVENT_OUTOFCONTEXT);
                assert!(!hook.is_invalid());
                for (popup, hwnd) in [(Popup::Candidate, window), (Popup::Menu, menu)] {
                    show(hwnd).unwrap();
                    assert!(IsWindowVisible(hwnd).as_bool());
                    assert_ne!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0, 0);
                    let point = POINT { x: 3, y: 5 };
                    assert_eq!(ChildWindowFromPointEx(hwnd, point, CWP_SKIPDISABLED), hwnd);
                    for click in [WM_LBUTTONDOWN, WM_RBUTTONDOWN] {
                        let hit = LPARAM(((click << 16) | HTCLIENT) as isize);
                        let result = SendMessageW(hwnd, WM_MOUSEACTIVATE, Some(WPARAM(hwnd.0 as usize)), Some(hit));
                        assert_eq!(result, LRESULT(MA_NOACTIVATE as isize));
                    }
                    POINTER_EVENTS.take();
                    // Press-without-move still arms leave tracking, and non-left clicks are swallowed.
                    for msg in [
                        WM_LBUTTONDOWN,
                        WM_LBUTTONDBLCLK,
                        WM_LBUTTONUP,
                        WM_RBUTTONDOWN,
                        WM_RBUTTONUP,
                        WM_MBUTTONDOWN,
                        WM_XBUTTONDOWN,
                        WM_CONTEXTMENU,
                        WM_MOUSEMOVE,
                        WM_MOUSELEAVE,
                    ] {
                        SendMessageW(hwnd, msg, None, Some(LPARAM((5 << 16) | 3)));
                        if msg == WM_LBUTTONDOWN {
                            assert!(with_slot(popup, |slot| slot.tracking.get()));
                        }
                    }
                    assert!(!with_slot(popup, |slot| slot.tracking.get()));
                    assert_eq!(POINTER_EVENTS.take(), ["down", "down", "up", "move", "leave"].map(|kind| {
                        (popup as usize, PopupPointer { kind, x: 3, y: 5 })
                    }));
                }

                // WM_NCHITTEST returns HTTRANSPARENT inside shadow insets and during passthrough.
                let mut bounds = RECT::default();
                GetWindowRect(window, &mut bounds).unwrap();
                set_surface_insets(Popup::Candidate, 10, 8, 10, 12);
                let pack = |x: i32, y: i32| LPARAM((((y as i16 as u16 as u32) << 16) | (x as i16 as u16 as u32)) as isize);
                let hit_at = |x, y| SendMessageW(window, WM_NCHITTEST, None, Some(pack(x, y)));
                assert_eq!(hit_at(bounds.left + 2, bounds.top + 2), LRESULT(HTTRANSPARENT as isize));
                assert_eq!(hit_at(bounds.left + 15, bounds.top + 15), LRESULT(HTCLIENT as isize));
                set_passthrough(Popup::Candidate, true);
                assert_eq!(hit_at(bounds.left + 15, bounds.top + 15), LRESULT(HTTRANSPARENT as isize));
                set_passthrough(Popup::Candidate, false);
                assert_eq!(hit_at(bounds.left + 15, bounds.top + 15), LRESULT(HTCLIENT as isize));

                for _ in 0..2 {
                    SetWindowPos(window, None, -29999, -30000, 84, 60, SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
                    SetWindowPos(menu, None, -29995, -30000, 64, 40, SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
                }
                POINTER_EVENTS.take();
                hide(menu).unwrap();
                assert_eq!(GetWindow(menu, GW_OWNER).unwrap(), window);
                hide(window).unwrap();
                assert_eq!(POINTER_EVENTS.take(), [
                    (1, PopupPointer { kind: "leave", x: 0, y: 0 }),
                    (0, PopupPointer { kind: "leave", x: 0, y: 0 }),
                ]);
                let mut msg = MSG::default();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
                while std::time::Instant::now() < deadline {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    if EVENTS.with_borrow(Vec::len) >= 3 { break; }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                assert!(UnhookWinEvent(hook).as_bool());
                assert!(!ACTIVATED.take(), "a popup activated during show, resize or hide");
                assert!(!LEAKED_INPUT.take(), "a mouse button or context menu leaked to DefSubclassProc");
                // Menu lifecycle never emits system IME window events.
                assert_eq!(EVENTS.take(), [
                    (window, EVENT_OBJECT_IME_SHOW),
                    (window, EVENT_OBJECT_IME_CHANGE),
                    (window, EVENT_OBJECT_IME_HIDE),
                ]);
                DestroyWindow(menu).unwrap();
                DestroyWindow(window).unwrap();
            }
        }

        #[test]
        fn topmost_popups_stay_above_normal_and_topmost_hosts_without_foreign_owner() {
            let _guard = POPUP_TEST.lock().unwrap();
            // SAFETY: creates and destroys offscreen test windows on this thread.
            unsafe {
                let create = |ex| {
                    CreateWindowExW(
                        ex,
                        w!("STATIC"),
                        None,
                        WS_POPUP,
                        -30000,
                        -30000,
                        20,
                        20,
                        None,
                        None,
                        None,
                        None,
                    )
                    .unwrap()
                };
                let normal_host = create(WINDOW_EX_STYLE::default());
                let topmost_host = create(WS_EX_TOPMOST);
                let _ = ShowWindow(normal_host, SW_SHOWNOACTIVATE);
                let _ = ShowWindow(topmost_host, SW_SHOWNOACTIVATE);

                let window = create(WINDOW_EX_STYLE::default());
                observe_popup(window, Popup::Candidate);
                let menu = create(WINDOW_EX_STYLE::default());
                set_owner(menu, window).unwrap();
                observe_popup(menu, Popup::Menu);

                let is_above = |popup, other| {
                    std::iter::successors(Some(other), |&hwnd| GetWindow(hwnd, GW_HWNDPREV).ok())
                        .any(|hwnd| hwnd == popup)
                };
                ACTIVATED.set(false);
                assert!(GetWindow(window, GW_OWNER).is_err());
                assert_eq!(GetWindow(menu, GW_OWNER).unwrap(), window);

                show(window).unwrap();
                show(menu).unwrap();
                assert!(is_above(window, normal_host), "candidate is behind normal host");
                assert!(is_above(window, topmost_host), "candidate is behind topmost host");
                assert!(is_above(menu, window), "menu is behind candidate");

                // Re-raising a topmost host and calling show() reasserts topmost ordering.
                SetWindowPos(
                    topmost_host,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                )
                .unwrap();
                show(window).unwrap();
                show(menu).unwrap();
                assert!(is_above(window, topmost_host), "candidate failed to reassert above topmost host");
                assert!(is_above(menu, window), "menu is behind candidate after reassert");

                hide(menu).unwrap();
                hide(window).unwrap();
                assert!(!IsWindowVisible(menu).as_bool());
                assert!(!IsWindowVisible(window).as_bool());
                assert!(GetWindow(window, GW_OWNER).is_err());
                assert_eq!(GetWindow(menu, GW_OWNER).unwrap(), window);
                assert!(!ACTIVATED.take(), "popup stole focus");

                for hwnd in [menu, window, topmost_host, normal_host] {
                    DestroyWindow(hwnd).unwrap();
                }
            }
        }
    };

    (outside_click) => {
        use super::*;

        #[test]
        fn dismiss_watcher_ignores_held_buttons_and_dismisses_on_outside_press_or_grace() {
            let t0 = Instant::now();
            let mut watcher = DismissWatcher::new(0b0000_0001);
            // A button already held when the menu opened does not trigger dismissal.
            assert!(!watcher.poll(0b0000_0001, false, t0));
            // Releasing and pressing inside keeps the menu open and resets rest timing.
            assert!(!watcher.poll(0, true, t0 + Duration::from_millis(200)));
            assert!(!watcher.poll(0b0000_0001, true, t0 + Duration::from_millis(250)));
            assert!(!watcher.poll(0, true, t0 + Duration::from_millis(300)));
            // A fresh press outside dismisses immediately.
            assert!(watcher.poll(0b0000_0010, false, t0 + Duration::from_millis(310)));

            // Resting outside cancels if the pointer returns inside before OUTSIDE_GRACE.
            let mut rest = DismissWatcher::new(0);
            assert!(!rest.poll(0, false, t0));
            assert!(!rest.poll(0, false, t0 + OUTSIDE_GRACE - Duration::from_millis(1)));
            assert!(!rest.poll(0, true, t0 + OUTSIDE_GRACE));
            let t1 = t0 + OUTSIDE_GRACE + Duration::from_millis(50);
            assert!(!rest.poll(0, false, t1));
            assert!(!rest.poll(0, false, t1 + OUTSIDE_GRACE - Duration::from_millis(1)));
            assert!(rest.poll(0, false, t1 + OUTSIDE_GRACE));
        }
    };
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
        fn popup_stays_on_the_caret_display_across_mixed_dpi_and_negative_origins() {
            for (work_area, scale_factor) in [
                (screen(0, 0, 1920, 1080), 1.0),
                (screen(-2560, -360, 0, 1080), 1.5),
                (screen(0, -2160, 3840, 0), 2.0),
            ] {
                let anchor = screen(
                    work_area.right - 12,
                    work_area.bottom - 30,
                    work_area.right - 10,
                    work_area.bottom - 8,
                );
                let display = CandidateDisplay { work_area, anchor, scale_factor };
                let size = candidate_physical_size(320, 150, display);
                let position = candidate_window_position(anchor, work_area, size, scale_factor);
                assert_eq!(size.width, (320.0 * scale_factor) as u32);
                assert_eq!(position.x + size.width as i32, work_area.right);
                assert!(position.x >= work_area.left);
                assert!(position.y >= work_area.top && position.y < anchor.top);
                assert!(position.y + size.height as i32 <= work_area.bottom);
            }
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

        fn opening(menu_id: u64) -> PendingMenu {
            PendingMenu {
                target: CandidateMenuTarget {
                    candidate_id: 11,
                    text: "一".into(),
                    snapshot_revision: 4,
                    actionable: true,
                    user_entry: false,
                    pinned: false,
                    max_width: 0.0,
                    max_height: 0.0,
                    menu_id,
                },
                anchor_x: 0.0,
                anchor_y: 0.0,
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
            assert_eq!(routing.set_server(Some(sender_a)), None);
            assert_eq!(routing.apply_snapshot(&snapshot(1, true, true)), Some(1));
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
                immediate: false,
                visible: true,
                selectable,
                anchor,
            };
            assert!(routing.apply_state(state_update(true)).is_none());
            let new_layout = routing.apply_state(state_update(false)).unwrap();
            assert_eq!(routing.layout_revision(), new_layout);
            assert_eq!(routing.snapshot_revision(), snap_rev);
            // Disconnect drops the snapshot; reconnect clears again and only a connected route accepts one.
            assert_eq!(routing.set_server(None), Some(new_layout + 1));
            assert!(routing.snapshot().is_none());
            assert!(routing.apply_snapshot(&snapshot(2, true, true)).is_none());
            assert_eq!(routing.set_server(Some(sender_b)), None);
            assert_eq!(routing.apply_snapshot(&snapshot(3, true, true)), Some(new_layout + 2));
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
            routing.set_server(Some(sender));
            routing.apply_snapshot(&snapshot(7, true, true));
            let snap_rev = routing.snapshot_revision();
            let anchor = snapshot(7, true, true).anchor;
            let state_update = |selectable| CandidateStateUpdate {
                immediate: false,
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
            assert!(measured_snapshot(Some(&visible), 5, 6, 5).is_some());
            assert!(measured_snapshot(Some(&visible), 5, 6, 6).is_some());
            // Prior layout generations and future revisions are rejected.
            assert!(measured_snapshot(Some(&visible), 5, 6, 4).is_none());
            assert!(measured_snapshot(Some(&visible), 5, 6, 7).is_none());
            let hidden = CandidateSnapshot {
                visible: false,
                ..visible.clone()
            };
            assert!(measured_snapshot(Some(&hidden), 5, 5, 5).is_none());
            let mut empty = CandidateSnapshot {
                candidates: Vec::new(),
                ..visible.clone()
            };
            empty.selected_id = None;
            assert!(measured_snapshot(Some(&empty), 5, 5, 5).is_none());
            assert!(measured_snapshot(None, 5, 5, 5).is_none());
            // Empty and invisible lists always hide.
            assert!(snapshot_should_hide(&empty));
            assert!(snapshot_should_hide(&snapshot(true, false, Vec::new())));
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
            assert_eq!(existing.settings_theme, SettingsTheme::System);
            let dark_theme: UiPreferences =
                serde_json::from_str(r#"{"settings_theme":"dark"}"#).unwrap();
            assert_eq!(dark_theme.settings_theme, SettingsTheme::Dark);
            assert_eq!(serde_json::to_value(&dark_theme).unwrap()["settings_theme"], "dark");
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
                r#"{"settings_theme":"sepia"}"#,
            ] {
                assert!(serde_json::from_str::<UiPreferences>(invalid).is_err());
            }
        }
    };

    (diagnostics) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        #[test]
        fn saved_level_tracks_runtime_config() {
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
            for (name, expected) in [
                ("debug", LevelFilter::Debug),
                ("warn", LevelFilter::Warn),
                ("error", LevelFilter::Error),
                ("info", LevelFilter::Info),
                ("trace", LevelFilter::Off),
            ] {
                let path = cfg(name, &format!(r#"{{"log_level":"{name}"}}"#));
                assert_eq!(saved_level(&path), expected);
            }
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
                let poster = wakeup::find_message_window(&class_name).unwrap();
                assert_ne!(poster.process_id(), std::process::id());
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
                assert!(poster.post(wakeup::STOP));
                return;
            }
            let class_name = format!("YivacyUiWakeTest{}", std::process::id());
            let received = Rc::new(RefCell::new(Vec::new()));
            let received_clone = Rc::clone(&received);
            let wakeup = wakeup::create_signal_window(&class_name, move |target| {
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
                wakeup::Signal::Stop,
            ];
            assert_eq!(received.borrow().as_slice(), expected.as_slice());
            drop(wakeup);
            pump();
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        }
    };
}

pub(crate) use yivacy_tests;

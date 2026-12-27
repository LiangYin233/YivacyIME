macro_rules! yivacy_tests {
    (display_attributes) => {
        use super::*;

        #[test]
        fn composition_display_attribute_info_and_enumerator_implement_com_contract() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let before = LIVE_COM_OBJECTS.load(Ordering::SeqCst);
            {
                let info: ITfDisplayAttributeInfo = CompositionAttributeInfo {
                    _lifetime: ObjectLifetime::new(),
                }
                .into();
                unsafe {
                    assert_eq!(info.GetGUID().unwrap(), GUID_YIVACY_COMPOSITION_ATTRIBUTE);
                    let mut attr = TF_DISPLAYATTRIBUTE::default();
                    info.GetAttributeInfo(&mut attr).unwrap();
                    assert_eq!(attr.lsStyle, TF_LS_SOLID);
                    assert!(info.GetAttributeInfo(std::ptr::null_mut()).is_err());
                }
                let enum_info: IEnumTfDisplayAttributeInfo = CompositionAttributeEnumerator {
                    yielded: Cell::new(false),
                    _lifetime: ObjectLifetime::new(),
                }
                .into();
                unsafe {
                    let mut fetched = 0u32;
                    let mut slot = [None];
                    assert!(enum_info.Next(&mut slot, &mut fetched).is_ok());
                    assert_eq!(fetched, 1);
                    assert!(slot[0].is_some());
                    slot = [None];
                    assert!(enum_info.Next(&mut slot, &mut fetched).is_ok());
                    assert_eq!(fetched, 0);
                }
            }
            assert_eq!(LIVE_COM_OBJECTS.load(Ordering::SeqCst), before);
        }
    };
    (key_routing) => {
        use super::*;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use yivacy_ipc::engine::key_codes::{VK_0, VK_9, VK_A};

        #[test]
        fn key_normalization_modifier_and_virtual_key_fallback_contracts() {
            let key_a_down = LPARAM(((0x1Eu32 << 16) | (1u32 << 30)) as isize);
            let stroke = normalize_key(WPARAM(0x41), key_a_down);
            assert_eq!((stroke.virtual_key, stroke.scan_code), (0x41, 0x1e));
            assert!(!stroke.extended && stroke.repeat);
            let ext_up = LPARAM(((0x4du32 << 16) | (1u32 << 24) | (1u32 << 31)) as isize);
            let up_stroke = normalize_key(WPARAM(0x27), ext_up);
            assert!(up_stroke.extended && !up_stroke.repeat);
            // Key-up, repeat, and extended bits share one identity only when scan code
            // and extended flag agree.
            let down = LPARAM((0x2au32 << 16) as isize);
            let up = LPARAM(((0x2au32 << 16) | (1u32 << 30) | (1u32 << 31)) as isize);
            let shift_down = key_identity(WPARAM(0xA0), down);
            assert_eq!(shift_down, key_identity(WPARAM(0xA0), up));
            let right = LPARAM(((0x2au32 << 16) | (1u32 << 24)) as isize);
            assert_ne!(shift_down, key_identity(WPARAM(0xA0), right));
            // Modifier keys never carry a translated character.
            assert_eq!(normalize_key(WPARAM(0xA0), down).unicode, None);
            let shift_keys = [VK_SHIFT, VK_LSHIFT, VK_RSHIFT];
            let command_keys = [VK_CONTROL, VK_LCONTROL, VK_RCONTROL];
            let alt_win_keys = [VK_MENU, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN];
            for key in 0..=u16::MAX {
                let virtual_key = VIRTUAL_KEY(key);
                let expected = shift_keys.contains(&virtual_key)
                    || command_keys.contains(&virtual_key)
                    || alt_win_keys.contains(&virtual_key);
                assert_eq!(is_modifier_key(key), expected);
            }
            assert_eq!(digit_from_virtual_key(VK_0), Some('0'));
            assert_eq!(digit_from_virtual_key(VK_9), Some('9'));
            assert_eq!(letter_from_virtual_key(VK_A, false, false), Some('a'));
            assert_eq!(letter_from_virtual_key(VK_A, true, false), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, false, true), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, true, true), Some('a'));
        }
    };
    (candidate_navigation) => {
        use super::*;
        use yivacy_ipc::{CandidateNav, HostCandidateBatch, HostCandidateItem};

        fn nav_batch(generation: u64, count: u32) -> HostCandidateBatch {
            HostCandidateBatch {
                generation,
                selectable: true,
                candidates: (1..=count)
                    .map(|id| HostCandidateItem {
                        id,
                        text: format!("候{id}"),
                    })
                    .collect(),
            }
        }

        #[test]
        fn host_candidate_list_paginates_validates_set_pages_and_projects_viewport() {
            let mut list = HostCandidateList::default();
            list.replace(nav_batch(2, 10));
            assert_eq!(list.page_starts(), &[0, 7]);
            assert!(list.set_pages(&[0, 3, 8]).is_ok());
            assert!(list.select(4).is_ok());
            assert_eq!((list.page(), list.selected_candidate_id()), (1, Some(5)));
            let ctx = list.key_context(true).unwrap();
            assert_eq!(ctx.generation, 2);
            assert_eq!((ctx.page_start, ctx.page_len), (3, 5));
            assert_eq!(ctx.selected_index, Some(1));
            assert!(list.key_context(false).is_none());
            list.navigate(CandidateNav::Page { delta: 1 });
            assert_eq!((list.page(), list.selection()), (2, None));
            list.navigate(CandidateNav::Move { delta: 1 });
            assert_eq!(list.selection(), Some(9));
            // Page tables must cover the list exactly once, starting at zero.
            for invalid in [vec![], vec![1, 3], vec![0, 5, 5], vec![0, 10]] {
                assert!(list.set_pages(&invalid).is_err());
            }
        }
    };
    (candidate_presenter) => {
        use super::*;
        use super::super::COM_TEST_LOCK;
        use windows::Win32::UI::TextServices::{IEnumTfUIElements, ITfUIElement, ITfUIElementMgr_Impl};
        use yivacy_ipc::{HostCandidateBatch, HostCandidateItem};

        #[implement(ITfUIElementMgr)]
        struct TestManager(Option<bool>, Rc<Trace>);

        #[derive(Default)]
        struct Trace {
            element: RefCell<Option<ITfUIElement>>,
            flags: RefCell<Vec<u32>>,
            ends: Cell<u32>,
        }

        fn presenter_with_notifier() -> (Rc<CandidatePresenter>, crate::notify::ThreadNotifier) {
            let presenter = CandidatePresenter::new();
            let weak = Rc::downgrade(&presenter);
            let notifier = crate::notify::ThreadNotifier::create(move || {
                if let Some(presenter) = weak.upgrade() {
                    presenter.finish_hidden();
                }
            }).unwrap();
            presenter.set_waker(Some(notifier.waker()));
            (presenter, notifier)
        }

        impl ITfUIElementMgr_Impl for TestManager_Impl {
            fn BeginUIElement(&self, element: windows::core::Ref<ITfUIElement>, show: *mut windows::core::BOOL, id: *mut u32) -> windows::core::Result<()> {
                let allow = self.0.ok_or(E_FAIL)?;
                self.1.element.replace(Some(element.ok()?.clone()));
                // SAFETY: begin_ui supplies both output slots.
                unsafe {
                    *show = allow.into();
                    *id = 1;
                }
                Ok(())
            }
            fn UpdateUIElement(&self, _: u32) -> windows::core::Result<()> {
                let list = self.1.element.borrow().as_ref().unwrap().cast::<ITfCandidateListUIElementBehavior>()?;
                // SAFETY: the mock manager holds the registered element.
                self.1.flags.borrow_mut().push(unsafe { list.GetUpdatedFlags()? });
                Ok(())
            }
            fn EndUIElement(&self, _: u32) -> windows::core::Result<()> {
                self.1.ends.set(self.1.ends.get() + 1);
                self.1.element.take();
                Ok(())
            }
            fn GetUIElement(&self, _: u32) -> windows::core::Result<ITfUIElement> { Err(E_FAIL.into()) }
            fn EnumUIElements(&self) -> windows::core::Result<IEnumTfUIElements> { Err(E_FAIL.into()) }
        }

        #[test]
        fn negotiation_requires_a_manager_permission_and_an_owner() {
            let _lock = COM_TEST_LOCK.lock().unwrap();
            let (presenter, _notifier) = presenter_with_notifier();
            presenter.ensure_negotiated();
            assert_eq!(presenter.presentation(|| Some(42)), CandidatePresentation::Hidden);
            presenter.begin_ui(TestManager(None, Rc::default()).into());
            assert_eq!(presenter.presentation(|| Some(42)), CandidatePresentation::Hidden);
            assert!(!presenter.navigate_host(CandidateNav::Move { delta: 1 }));
            assert!(presenter.host_key_context(true).is_none());
            let trace = Rc::<Trace>::default();
            presenter.begin_ui(TestManager(Some(true), trace.clone()).into());
            assert_eq!(presenter.presentation(|| None), CandidatePresentation::Hidden);
            assert!(matches!(presenter.presentation(|| Some(42)), CandidatePresentation::Custom(_)));
            assert!(trace.flags.borrow().is_empty());
            presenter.clear();
            assert_eq!(trace.ends.get(), 1);
            assert_eq!(presenter.presentation(|| Some(42)), CandidatePresentation::Hidden);
        }

        #[test]
        fn shown_follows_the_native_window_during_layout_and_exit() {
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, RemovePropW, SW_HIDE, SW_SHOWNOACTIVATE,
                SetPropW, ShowWindow, WINDOW_EX_STYLE, WS_POPUP, RegisterClassW, WNDCLASSW, DefWindowProcW, UnregisterClassW,
            };
            use windows::core::w;
            let _lock = COM_TEST_LOCK.lock().unwrap();
            let (presenter, notifier) = presenter_with_notifier();
            let trace = Rc::<Trace>::default();
            presenter.begin_ui(TestManager(Some(true), trace.clone()).into());
            let element = trace.element.borrow().clone().unwrap();
            // SAFETY: both offscreen test windows belong to this thread.
            unsafe {
                let class = w!("YivacyCandidateWindow");
                assert_ne!(RegisterClassW(&WNDCLASSW {
                    lpszClassName: class,
                    lpfnWndProc: Some(proc),
                    ..Default::default()
                }), 0);
                unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
                    // SAFETY: forward all messages for the test class unchanged.
                    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
                }
                let create = |owner: Option<HWND>| CreateWindowExW(
                    WINDOW_EX_STYLE::default(), if owner.is_some() { class } else { w!("STATIC") }, None, WS_POPUP,
                    -30000, -30000, 8, 8, owner, None, None, None,
                ).unwrap();
                let host = create(None);
                let popup = create(Some(host));
                let CandidatePresentation::Custom(target) = presenter.presentation(|| Some(host.0 as u32)) else {
                    panic!("expected permission to show the popup");
                };
                let property = w!("YivacyIME.Element");
                SetPropW(popup, property, Some(HANDLE(target.element as usize as *mut _))).unwrap();
                let source = w!("YivacyIME.Source");
                SetPropW(popup, source, Some(HANDLE(notifier.waker().hwnd().0))).unwrap();
                assert!(!element.IsShown().unwrap().as_bool());
                let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);
                assert!(element.IsShown().unwrap().as_bool());
                SetPropW(popup, source, Some(HANDLE(host.0))).unwrap();
                assert!(!element.IsShown().unwrap().as_bool());
                SetPropW(popup, source, Some(HANDLE(notifier.waker().hwnd().0))).unwrap();
                let _ = presenter.presentation(|| Some(42));
                assert!(element.IsShown().unwrap().as_bool());
                element.Show(false).unwrap();
                assert!(GetPropW(notifier.waker().hwnd(), w!("YivacyIME.Grant")).0.is_null());
                assert_eq!(*trace.flags.borrow(), [UPDATED]);
                presenter.clear();
                assert_eq!(trace.ends.get(), 0);
                assert!(element.IsShown().unwrap().as_bool());
                let _ = ShowWindow(popup, SW_HIDE);
                assert!(!element.IsShown().unwrap().as_bool());
                use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PeekMessageW, PM_REMOVE, WM_TIMER};
                let mut msg = MSG::default();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
                while trace.ends.get() == 0 && std::time::Instant::now() < deadline {
                    if PeekMessageW(&mut msg, Some(notifier.waker().hwnd()), WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                assert_eq!(trace.ends.get(), 1);
                RemovePropW(popup, source).unwrap();
                RemovePropW(popup, property).unwrap();
                DestroyWindow(popup).unwrap();
                DestroyWindow(host).unwrap();
                UnregisterClassW(class, None).unwrap();
            }
        }

        #[test]
        fn returning_to_custom_ui_keeps_the_registration_and_drops_host_rows() {
            let _lock = COM_TEST_LOCK.lock().unwrap();
            let (presenter, notifier) = presenter_with_notifier();
            let trace = Rc::<Trace>::default();
            presenter.begin_ui(TestManager(Some(false), trace.clone()).into());
            assert_eq!(*trace.flags.borrow(), [UPDATED]);
            let lifetime = presenter.lifetime_id.get();
            assert_eq!(presenter.presentation(|| None), CandidatePresentation::Host);
            assert!(presenter.take_presentation_dirty());
            assert!(!presenter.take_presentation_dirty());
            presenter.apply_host_candidates(HostCandidateBatch::default());
            assert_eq!(presenter.lifetime_id.get(), lifetime);
            presenter.apply_host_candidates(HostCandidateBatch {
                generation: 7,
                selectable: true,
                candidates: (101..=110)
                    .map(|id| HostCandidateItem {
                        id,
                        text: format!("候{id}"),
                    })
                    .collect(),
            });
            let ctx = presenter.host_key_context(true).unwrap();
            assert_eq!((ctx.page_start, ctx.page_len), (0, 7));
            assert_eq!(ctx.selected_index, None);
            assert!(presenter.navigate_host(CandidateNav::Move { delta: 1 }));
            assert!(presenter.navigate_host(CandidateNav::Page { delta: 1 }));
            let page2 = presenter.host_key_context(true).unwrap();
            assert_eq!((page2.page_start, page2.page_len), (7, 3));
            presenter.show_host_ui(true);
            presenter.show_host_ui(false);
            assert_eq!(presenter.presentation(|| None), CandidatePresentation::Host);
            assert_eq!(presenter.host_key_context(true), Some(page2));
            presenter.show_host_ui(true);
            presenter.apply_host_candidates(HostCandidateBatch::default());
            assert_eq!(presenter.lifetime_id.get(), lifetime);
            assert!(matches!(presenter.presentation(|| Some(42)), CandidatePresentation::Custom(_)));
            assert_eq!(presenter.host.borrow().count(), 0);
            assert!(presenter.host_key_context(true).is_none());
            presenter.set_waker(None);
            assert_eq!(presenter.presentation(|| Some(42)), CandidatePresentation::Hidden);
            // SAFETY: the test still owns the notifier and its message window.
            unsafe {
                assert!(GetPropW(notifier.waker().hwnd(), w!("YivacyIME.Grant")).0.is_null());
                assert!(GetPropW(notifier.waker().hwnd(), w!("YivacyIME.Owner")).0.is_null());
            }
        }
    };
    (com_server) => {
        use super::*;

        #[test]
        fn com_class_factory_and_unload_probe_enforce_lifetime_and_locks() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                assert_eq!(
                    DllGetClassObject(std::ptr::null(), &IClassFactory::IID, std::ptr::null_mut()),
                    E_POINTER
                );
                let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
                assert_eq!(
                    DllGetClassObject(&GUID::zeroed(), &IClassFactory::IID, &mut out),
                    CLASS_E_CLASSNOTAVAILABLE
                );
                assert_eq!(
                    DllGetClassObject(&CLSID_YIVACY_IME, &IClassFactory::IID, &mut out),
                    S_OK
                );
                let factory: IClassFactory = windows::core::Interface::from_raw(out);
                factory.LockServer(true).unwrap();
                assert_eq!(DllCanUnloadNow(), S_FALSE);
                let service: windows::Win32::UI::TextServices::ITfTextInputProcessorEx =
                    factory.CreateInstance(None).unwrap();
                assert_eq!(DllCanUnloadNow(), S_FALSE);
                drop(service);
                factory.LockServer(false).unwrap();
                drop(factory);
                // The last live COM object and server lock are both released.
                assert_eq!(DllCanUnloadNow(), S_OK);
            }
        }
    };
    (service) => {
        use super::composition::EndSessionDisposition;
        use super::*;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use yivacy_ipc::engine::{key_codes, KeyModifiers};

        #[test]
        fn shared_state_tracks_teardown_focus_and_callback_cleanup() {
            let state = SharedState::new();
            let end_cached = |key, clear, reason| {
                state.end_session(key, EndSessionDisposition::TeardownCached, clear, reason);
            };
            let shift_id = key_identity(WPARAM(0x10), LPARAM((0x2au32 << 16) as isize));
            let a_id = key_identity(WPARAM(0x41), LPARAM((0x1eu32 << 16) as isize));
            // Armed local toggles cancel on repeat or chorded non-self keys.
            for (identity, repeat, remains_armed) in [
                (shift_id, true, false),
                (a_id, false, false),
                (shift_id, false, true),
            ] {
                state.tap_release.set(Some(shift_id));
                state.mark_tap_chorded(identity, repeat);
                assert_eq!(state.tap_release.get(), remains_armed.then_some(shift_id));
            }
            let panic = guard_com("test_panic_boundary", || -> windows::core::Result<()> {
                panic!("simulated com panic")
            });
            assert!(panic.is_err());
            // A stale context key must not tear down the active context's state; a
            // matching key clears the armed toggle and prepared key.
            state.tap_release.set(Some(shift_id));
            state.prepared_key.set(Some(PreparedKey {
                identity: a_id,
                context_key: 0x1234,
                stroke: None,
            }));
            end_cached(Some(0x1234), true, "stale");
            assert!(state.tap_release.get().is_some());
            assert!(state.prepared_key.get().is_some());
            end_cached(None, false, "test");
            assert!(state.tap_release.get().is_none());
            assert!(state.prepared_key.get().is_none());
            // Disconnects compare as generation zero; reconnects compare by generation.
            assert_eq!(state.generation.get(), 0);
            let slot = Rc::new(RefCell::new(CompositionSlot::default()));
            assert!(!state.should_run_async_edit(0x1234, &slot, 0, false));
            assert!(state.should_run_async_edit(0x1234, &slot, 0, true));
            slot.borrow_mut().generation = 1;
            assert!(!state.should_run_async_edit(0x1234, &slot, 0, true));
            assert!(state.should_run_async_edit(0x1234, &slot, 1, true));
            let key_stroke = |virtual_key: u16, modifiers: u16, unicode: Option<char>| {
                yivacy_ipc::engine::KeyStroke {
                    virtual_key,
                    modifiers: KeyModifiers(modifiers),
                    unicode,
                    ..Default::default()
                }
            };
            // A modifier leaves the prior digit state intact (Shift before `:`).
            state.last_key_was_digit.set(true);
            let shift = key_stroke(key_codes::VK_SHIFT, KeyModifiers::SHIFT, None);
            state.note_unclaimed_key_down(&shift, false);
            assert!(state.last_key_was_digit.get());
            // Numpad digits with a character arm it; navigation keys, letters, and
            // composing digits clear it.
            for (virtual_key, unicode, composing, expected) in [
                (key_codes::VK_3, Some('3'), false, true),
                (key_codes::VK_NUMPAD7, Some('7'), false, true),
                (key_codes::VK_NUMPAD7, None, false, false),
                (key_codes::VK_A, Some('a'), false, false),
                (key_codes::VK_3, Some('3'), true, false),
                (key_codes::VK_3, Some('3'), false, true),
            ] {
                let stroke = key_stroke(virtual_key, 0, unicode);
                state.note_unclaimed_key_down(&stroke, composing);
                assert_eq!(state.last_key_was_digit.get(), expected);
            }
            end_cached(None, false, "reset");
            assert!(!state.last_key_was_digit.get());
            // Disabled input requested inside a callback is cancelled only once the
            // outermost callback exits, clearing an armed tap toggle.
            state.tap_release.set(Some(a_id));
            {
                let _callback = state.enter_callback();
                state.request_disabled_input_cancellation();
                assert!(state.pending_disabled_cancellation.get());
            }
            assert!(!state.pending_disabled_cancellation.get());
            assert!(state.tap_release.get().is_none());
        }
    };
    (composition) => {
        use super::*;
        use yivacy_ipc::engine::TeardownPolicy;

        #[test]
        fn failed_update_teardown_preserves_commit_or_tears_down_preedit() {
            let incoming_commit = TextEdit {
                preedit: "ni".into(),
                ..TextEdit::literal_commit("你".into(), 2)
            };
            let td = failed_update_teardown(None, &incoming_commit).unwrap();
            assert_eq!(td.commit.as_deref(), Some("你"));
            // The commit caret clamps to the one UTF-16 unit of `你`.
            assert_eq!(td.cursor_utf16, 1);
            assert!(td.end_composition);
            let composing = |preedit: &str, teardown_policy| TextEdit {
                composing: true,
                preedit: preedit.into(),
                cursor_utf16: preedit.encode_utf16().count() as u32,
                commit: None,
                end_composition: false,
                teardown_policy,
            };
            let prev = composing("ni", TeardownPolicy::CommitPreedit);
            let incoming_cancel = composing("a", TeardownPolicy::CancelComposition);
            let td_ext = failed_update_teardown(Some(&prev), &incoming_cancel).unwrap();
            assert!(td_ext.commit.is_none());
            assert!(td_ext.end_composition);
            let td_ended = failed_update_teardown(Some(&prev), &TextEdit::ended()).unwrap();
            assert_eq!(td_ended.commit.as_deref(), Some("ni"));
        }
    };
    (runtime) => {
        use super::*;

        #[test]
        fn runtime_launch_gate_enforces_single_flight_and_cooldown() {
            let mut gate = RuntimeLaunchGate::new();
            let t0 = Instant::now();
            let cooldown = Some(RUNTIME_RETRY_COOLDOWN);
            assert!(gate.try_begin(t0, None));
            assert!(!gate.try_begin(t0, None));
            assert!(!gate.try_begin(t0, cooldown));
            gate.finish(t0 + Duration::from_millis(50));
            assert!(!gate.try_begin(t0 + Duration::from_millis(500), cooldown));
            assert!(gate.try_begin(t0 + Duration::from_millis(500), None));
            gate.cancel_spawn();
            assert!(!gate.try_begin(t0 + Duration::from_secs(1), cooldown));
            assert!(gate.try_begin(t0 + Duration::from_secs(3), cooldown));
        }
    };
    (edit_session) => {
        use super::*;
        use windows::Win32::UI::TextServices::{
            IS_ALPHANUMERIC_PIN, IS_CHINESE_FULLWIDTH, IS_CHINESE_HALFWIDTH, IS_DEFAULT,
            IS_NUMERIC_PASSWORD, IS_PASSWORD, IS_PRIVATE, IS_TEXT, TF_LC_CHANGE, TF_LC_CREATE,
            TF_LC_DESTROY,
        };

        fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
            RECT {
                left,
                top,
                right,
                bottom,
            }
        }

        fn can_anchor(
            layout_code: TfLayoutCode,
            composing: bool,
            in_own_edit: bool,
            pending: bool,
        ) -> bool {
            can_request_anchor_on_layout_change(layout_code, composing, in_own_edit, pending)
        }

        fn resolve(
            caret: Option<RECT>,
            previous: RECT,
            full_range: Option<RECT>,
            cursor: Option<RECT>,
        ) -> Option<RECT> {
            resolve_anchor(
                caret,
                previous,
                || full_range,
                || cursor,
                is_valid_anchor_rect,
            )
        }

        #[test]
        fn surrounding_text_reads_one_public_scope_and_drops_cut_utf16() {
            assert!(is_public_text_scope(&[IS_TEXT]));
            assert!(is_public_text_scope(&[IS_CHINESE_FULLWIDTH]));
            assert!(is_public_text_scope(&[IS_CHINESE_HALFWIDTH]));
            assert!(!is_public_text_scope(&[]));
            // Password, PIN, private, default, and mixed scopes fail closed.
            for scope in [
                IS_DEFAULT,
                IS_PASSWORD,
                IS_NUMERIC_PASSWORD,
                IS_PRIVATE,
                IS_ALPHANUMERIC_PIN,
            ] {
                assert!(!is_public_text_scope(&[scope]));
                assert!(!is_public_text_scope(&[IS_TEXT, scope]));
            }
            // A fixed UTF-16 window may split a surrogate pair; only a leading low
            // surrogate is dropped, while malformed and embedded-object text is rejected.
            let mut cut = vec![0xdc00];
            cut.extend("旧𠀀词".encode_utf16());
            assert_eq!(decode_prefix(&cut).as_deref(), Some("旧𠀀词"));
            assert_eq!(decode_prefix(&[0xd800]), None);
            assert_eq!(decode_prefix(&[0]), None);
            assert_eq!(decode_prefix(&[0xfffc]), None);
        }

        #[test]
        fn edit_session_gates_lock_policy_layout_anchors_and_own_edits() {
            for (kind, teardown, force_async) in [
                (EditKind::Update { force_async: false }, false, false),
                (EditKind::Update { force_async: true }, false, true),
                (EditKind::Teardown, true, true),
                (EditKind::CancelDisabled, true, false),
            ] {
                assert_eq!(kind.is_teardown(), teardown);
                assert_eq!(kind.force_async(), force_async);
            }
            // A queued teardown must leave a new selection in the document alone.
            assert!(!EditKind::Teardown.place_commit_caret(|| false));
            assert!(EditKind::Teardown.place_commit_caret(|| true));
            for force_async in [false, true] {
                assert!(EditKind::Update { force_async }.place_commit_caret(|| {
                    panic!("explicit commits do not need a selection query")
                }));
            }
            // Anchor refreshes skip destroyed compositions, our own edit sessions,
            // and a refresh that is already pending.
            for (layout_code, composing, in_own_edit, pending, expected) in [
                (TF_LC_CHANGE, false, false, false, false),
                (TF_LC_CHANGE, true, false, false, true),
                (TF_LC_CREATE, true, false, false, true),
                (TF_LC_DESTROY, true, false, false, false),
                (TF_LC_CHANGE, true, true, false, false),
                (TF_LC_CHANGE, true, false, true, false),
            ] {
                assert_eq!(
                    can_anchor(layout_code, composing, in_own_edit, pending),
                    expected
                );
            }
            let slot = RefCell::new(CompositionSlot::default());
            assert!(!slot.borrow().in_own_edit);
            {
                let _outer = enter_own_edit(&slot);
                {
                    let _nested = enter_own_edit(&slot);
                    assert!(slot.borrow().in_own_edit);
                }
                assert!(slot.borrow().in_own_edit);
            }
            assert!(!slot.borrow().in_own_edit);
            let zero = RECT::default();
            let caret = rect(100, 200, 100, 220);
            let previous = rect(80, 180, 80, 200);
            let full = rect(40, 180, 120, 200);
            let cursor = rect(300, 400, 301, 401);
            assert!(!is_valid_anchor_rect(zero) && !is_valid_anchor_rect(rect(50, 50, 40, 60)));
            assert!(is_valid_anchor_rect(caret));
            // Caret, then previous anchor, then full range, then cursor; unusable
            // rects are skipped. A failed caret measurement must not jump to the
            // composition start while the previous caret anchor is valid.
            for (caret, previous, full_range, cursor, expected) in [
                (Some(caret), previous, Some(full), Some(cursor), Some(caret)),
                (None, zero, Some(full), Some(cursor), Some(full)),
                (None, zero, Some(zero), Some(cursor), Some(cursor)),
                (None, zero, None, Some(zero), None),
            ] {
                assert_eq!(resolve(caret, previous, full_range, cursor), expected);
            }
            let mut full_called = false;
            assert_eq!(
                resolve_anchor(
                    Some(zero),
                    previous,
                    || {
                        full_called = true;
                        Some(full)
                    },
                    || Some(cursor),
                    is_valid_anchor_rect,
                ),
                Some(previous)
            );
            assert!(!full_called);
        }
    };
    (key_preflight) => {
        use super::KeyPreflightAction as Action;
        use super::*;
        use yivacy_ipc::engine::key_codes::{
            VK_0, VK_1, VK_A, VK_BACK, VK_NUMPAD7, VK_OEM_COMMA, VK_SHIFT, VK_SPACE,
        };
        use yivacy_ipc::engine::{
            KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
        };

        fn pattern(
            virtual_key: u16,
            unicode: Option<char>,
            modifiers: u16,
            when_composing: Option<bool>,
        ) -> KeyPattern {
            KeyPattern {
                virtual_key,
                scan_code: None,
                extended: None,
                unicode,
                modifiers: KeyModifiers(modifiers),
                input_mode: Some(InputMode::Chinese),
                when_composing,
            }
        }

        fn down(
            virtual_key: u16,
            unicode: Option<char>,
            modifiers: u16,
            when_composing: Option<bool>,
            output: KeyOutput,
        ) -> KeyMapping {
            KeyMapping {
                key: pattern(virtual_key, unicode, modifiers, when_composing),
                trigger: KeyMappingTrigger::Down,
                output,
            }
        }

        fn composing(virtual_key: u16, output: KeyOutput) -> KeyMapping {
            down(virtual_key, None, 0, Some(true), output)
        }

        fn tap(
            virtual_key: u16,
            modifiers: u16,
            unicode: Option<char>,
            output: KeyOutput,
        ) -> KeyMapping {
            KeyMapping {
                key: pattern(virtual_key, unicode, modifiers, None),
                trigger: KeyMappingTrigger::Tap,
                output,
            }
        }

        fn stroke(virtual_key: u16, unicode: Option<char>, modifiers: u16) -> KeyStroke {
            KeyStroke {
                virtual_key,
                scan_code: 0,
                extended: false,
                repeat: false,
                caps_lock: false,
                unicode,
                modifiers: KeyModifiers(modifiers),
            }
        }

        fn preflight_from(mappings: Vec<KeyMapping>) -> Vec<KeyPreflightRule> {
            mappings.iter().map(KeyMapping::preflight_rule).collect()
        }

        #[test]
        fn letters_claim_only_unshifted_chinese_input() {
            let insert_a = || KeyOutput::InsertCode {
                text: "a".to_owned(),
            };
            let preflight = preflight_from(vec![
                down(VK_A, Some('a'), 0, Some(false), insert_a()),
                down(VK_A, None, 0, Some(true), insert_a()),
                down(VK_A, None, KeyModifiers::SHIFT, Some(true), insert_a()),
            ]);
            let (consume, pass) = (Action::Consume, Action::PassThrough);
            let chinese = InputMode::Chinese;
            let shift = KeyModifiers::SHIFT;
            let check = |stroke: KeyStroke, mode: InputMode, composing: bool| {
                classify_preflight(&preflight, &stroke, mode, composing, false)
            };
            let plain = stroke(VK_A, Some('a'), 0);
            let upper = stroke(VK_A, Some('A'), 0);
            let shifted = stroke(VK_A, Some('A'), shift);
            assert_eq!(check(plain, chinese, false), consume);
            // Shift types an uppercase scalar that only composing rules match; Caps
            // Lock is a pass-through unless a composing rule matches.
            assert_eq!(check(shifted, chinese, false), pass);
            assert_eq!(check(upper, chinese, false), pass);
            assert_eq!(check(shifted, chinese, true), consume);
        }

        #[test]
        fn composition_state_controls_digits_editing_outputs_and_explicit_passthrough() {
            let (consume, pass) = (Action::Consume, Action::PassThrough);
            let chinese = InputMode::Chinese;
            let select_first = KeyOutput::SelectCandidateAt { ordinal: 1 };
            let digits = preflight_from(vec![
                composing(VK_1, select_first),
                composing(VK_0, KeyOutput::Consume),
            ]);
            let check = |stroke: KeyStroke, composing: bool| {
                classify_preflight(&digits, &stroke, chinese, composing, false)
            };
            for (key, character) in [(VK_1, Some('1')), (VK_0, Some('0'))] {
                assert_eq!(check(stroke(key, character, 0), false), pass);
                assert_eq!(check(stroke(key, character, 0), true), consume);
            }
            let comma = KeyOutput::CommitTextAfterComposition {
                text: "，".to_owned(),
            };
            let editing = preflight_from(vec![
                down(VK_OEM_COMMA, None, 0, None, comma),
                composing(VK_BACK, KeyOutput::Backspace),
                down(VK_SPACE, None, 0, None, KeyOutput::Commit),
            ]);
            let check = |stroke: KeyStroke, composing: bool| {
                classify_preflight(&editing, &stroke, chinese, composing, false)
            };
            // An unconditional punctuation commit is claimed in both states.
            assert_eq!(check(stroke(VK_OEM_COMMA, Some(','), 0), false), consume);
            // Backspace and space are claimed only while composing.
            for (key, character) in [(VK_BACK, None), (VK_SPACE, Some(' '))] {
                assert_eq!(check(stroke(key, character, 0), false), pass);
                assert_eq!(check(stroke(key, character, 0), true), consume);
            }
            // PassThrough still claims the key while composing so the engine commits
            // raw input before releasing it to the host.
            let explicit = preflight_from(vec![composing(VK_1, KeyOutput::PassThrough)]);
            let check = |stroke: KeyStroke, composing: bool| {
                classify_preflight(&explicit, &stroke, chinese, composing, false)
            };
            assert_eq!(check(stroke(VK_1, Some('1'), 0), true), consume);
            assert_eq!(check(stroke(VK_1, Some('1'), 0), false), pass);
        }

        #[test]
        fn tap_toggle_stays_non_eating_and_extension_mode_only_claims_mapped_keys() {
            let shift = KeyModifiers::SHIFT;
            let preflight = preflight_from(vec![
                tap(VK_SHIFT, shift, None, KeyOutput::ToggleInputMode),
                tap(VK_0, 0, Some('0'), KeyOutput::Commit),
            ]);
            let chinese = InputMode::Chinese;
            let (consume, pass, toggle) = (Action::Consume, Action::PassThrough, Action::TapToggle);
            let check = |stroke: KeyStroke, composing: bool, extension: bool| {
                classify_preflight(&preflight, &stroke, chinese, composing, extension)
            };
            let control = KeyModifiers::CONTROL;
            let shift_stroke = stroke(VK_SHIFT, None, shift);
            for extension in [false, true] {
                // Extension mode must not hijack the Shift-tap toggle into eating Shift.
                assert_eq!(check(shift_stroke, false, extension), toggle);
            }
            // Non-toggle Tap mappings stay claimed.
            assert_eq!(check(stroke(VK_0, Some('0'), 0), false, false), consume);
            // Unmapped text keys and modifier shortcuts pass through without a false claim.
            assert_eq!(check(stroke(VK_A, Some('a'), 0), false, true), pass);
            assert_eq!(check(stroke(VK_A, Some('a'), control), false, true), pass);
            // Extension mode claims unmodified numpad keys only.
            assert_eq!(check(stroke(VK_NUMPAD7, None, 0), true, true), consume);
            assert_eq!(check(stroke(VK_NUMPAD7, None, control), true, true), pass);
        }

        #[test]
        fn default_and_first_matching_rules_keep_common_paths() {
            let config = yivacy_host::RuntimeConfig::default();
            let preflight = preflight_from(yivacy_host::key_mappings::build_key_mappings(
                &config.toggle_input_shortcuts,
                &config.paging_shortcuts,
            ));
            let (consume, pass) = (Action::Consume, Action::PassThrough);
            let (chinese, english) = (InputMode::Chinese, InputMode::English);
            let check = |stroke: KeyStroke, mode: InputMode, composing: bool| {
                classify_preflight(&preflight, &stroke, mode, composing, false)
            };
            let plain = stroke(VK_A, Some('a'), 0);
            let digit = stroke(VK_1, Some('1'), 0);
            let space = stroke(VK_SPACE, Some(' '), 0);
            let control = KeyModifiers::CONTROL;
            assert_eq!(check(plain, chinese, false), consume);
            assert_eq!(check(plain, english, false), pass);
            assert_eq!(check(digit, chinese, true), consume);
            let ctrl = stroke(VK_A, Some('a'), control);
            assert_eq!(check(ctrl, chinese, false), pass);
            assert_eq!(check(space, chinese, true), consume);
            // The first matching rule decides: an idle Commit rule passes through
            // even when a later duplicate rule would consume.
            let first = preflight_from(vec![
                down(VK_SPACE, None, 0, None, KeyOutput::Commit),
                down(VK_SPACE, None, 0, None, KeyOutput::Consume),
            ]);
            assert_eq!(
                classify_preflight(&first, &space, chinese, false, false),
                pass
            );
        }
    };
    (language_bar) => {
        use super::super::{COM_TEST_LOCK, LIVE_COM_OBJECTS};
        use super::*;
        use std::sync::atomic::Ordering;
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::TextServices::{
            ITfCompartment, ITfCompartmentEventSink, ITfCompartment_Impl, ITfSource,
            ITfSource_Impl, TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_FULLSHAPE,
        };

        #[implement(ITfCompartment, ITfSource)]
        struct MockCompartment {
            guid: GUID,
            value: Cell<i32>,
            sink: RefCell<Option<ITfCompartmentEventSink>>,
            reject_advise: bool,
            _lifetime: ObjectLifetime,
        }

        impl MockCompartment {
            fn new(guid: GUID, initial: i32) -> Self {
                Self {
                    guid,
                    value: Cell::new(initial),
                    sink: RefCell::new(None),
                    reject_advise: false,
                    _lifetime: ObjectLifetime::new(),
                }
            }
        }

        impl ITfCompartment_Impl for MockCompartment_Impl {
            fn SetValue(&self, _tid: u32, pvarvalue: *const VARIANT) -> windows::core::Result<()> {
                // SAFETY: caller provides a valid `VARIANT` pointer per COM contract.
                let variant = unsafe { &*pvarvalue };
                let next = i32::try_from(variant)?;
                self.value.set(next);
                let sink = self.sink.borrow().clone();
                if let Some(sink) = sink {
                    // Mimic msctf.dll dispatching synchronous `OnChange` during `SetValue`.
                    unsafe { sink.OnChange(&self.guid)? };
                }
                Ok(())
            }
            fn GetValue(&self) -> windows::core::Result<VARIANT> {
                Ok(variant_i4(self.value.get()))
            }
        }

        impl ITfSource_Impl for MockCompartment_Impl {
            fn AdviseSink(
                &self,
                _riid: *const GUID,
                punk: Ref<IUnknown>,
            ) -> windows::core::Result<u32> {
                if self.reject_advise {
                    return Err(E_FAIL.into());
                }
                self.sink.borrow_mut().replace(punk.ok()?.clone().cast()?);
                Ok(1)
            }
            fn UnadviseSink(&self, cookie: u32) -> windows::core::Result<()> {
                if cookie != 1 {
                    return Err(E_INVALIDARG.into());
                }
                self.sink.borrow_mut().take();
                Ok(())
            }
        }

        #[test]
        fn polling_uses_live_handles_after_one_advise_fails() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let [conversion_guid, open_guid] = LANGUAGE_BAR_COMPARTMENTS;
            let conversion: ITfCompartment = MockCompartment::new(conversion_guid, 0).into();
            let mut open = MockCompartment::new(open_guid, 1);
            open.reject_advise = true;
            let open: ITfCompartment = open.into();
            let mut watch = CompartmentWatch::new(LANGUAGE_BAR_COMPARTMENTS);
            watch.attach_compartments([Some(conversion.clone()), Some(open)], |_| {
                panic!("failed subscription group must unadvise its other sink");
            });
            // A failed second subscription drops the whole group and falls back to polling.
            assert!(!watch.is_event_driven());
            unsafe { conversion.SetValue(1, &variant_i4(1)) }.unwrap();
            assert_eq!(watch.value(0), Some(0));
            let [conversion_handle, _] = watch.compartments();
            let live = conversion_handle.as_ref().and_then(compartment_value);
            assert_eq!(live, Some(1));
            let values = watch.prepare_refresh(Some(conversion_guid)).read();
            watch.apply_refresh(values);
            assert_eq!(watch.value(0), Some(1));
            assert_eq!(watch.value(1), Some(1));
        }

        #[test]
        fn language_bar_toggle_survives_synchronous_compartment_onchange() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let before = LIVE_COM_OBJECTS.load(Ordering::SeqCst);
            {
                let state = Rc::new(LanguageBarState::default());
                let native = TF_CONVERSIONMODE_NATIVE as i32;
                let alpha = TF_CONVERSIONMODE_ALPHANUMERIC as i32;
                let fullshape = TF_CONVERSIONMODE_FULLSHAPE as i32;
                let conversion_mock =
                    MockCompartment::new(GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, native);
                let conversion: ITfCompartment = conversion_mock.into();
                let open_mock = MockCompartment::new(GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, 1);
                let open: ITfCompartment = open_mock.into();
                state.reset(1, conversion.clone(), open, Weak::new());
                assert!(state.is_event_driven());
                assert_eq!(state.mode(), InputMode::Chinese);
                // Toggling writes the compartment; the synchronous OnChange re-enters
                // state before the write returns and must not lose the toggle.
                state.toggle().unwrap();
                assert_eq!(state.mode(), InputMode::English);
                assert_eq!(compartment_value(&conversion), Some(alpha));
                state.toggle().unwrap();
                assert_eq!(state.mode(), InputMode::Chinese);
                assert_eq!(compartment_value(&conversion), Some(native));
                // Non-NATIVE conversion bits such as FULLSHAPE are preserved on toggle.
                let set_fullshape = variant_i4(native | fullshape);
                unsafe { conversion.SetValue(1, &set_fullshape) }.unwrap();
                state.toggle().unwrap();
                assert_eq!(compartment_value(&conversion), Some(alpha | fullshape));
                state.toggle().unwrap();
                assert_eq!(compartment_value(&conversion), Some(native | fullshape));
                state.clear();
            }
            assert_eq!(LIVE_COM_OBJECTS.load(Ordering::SeqCst), before);
        }
    };
}

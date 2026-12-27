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
        use super::super::{COM_TEST_LOCK, LIVE_COM_OBJECTS};
        use std::sync::atomic::Ordering;
        use windows::Win32::UI::TextServices::{IEnumTfUIElements, ITfUIElement, ITfUIElementMgr_Impl};
        use yivacy_ipc::{HostCandidateBatch, HostCandidateItem};

        #[implement(ITfUIElementMgr)]
        struct TestManager(Option<bool>, Rc<Trace>);

        #[derive(Default)]
        struct Trace {
            element: RefCell<Option<ITfUIElement>>,
            flags: RefCell<Vec<u32>>,
            ends: Cell<u32>,
            live_on_end: Cell<u32>,
        }

        fn presenter_with_notifier() -> (Rc<CandidatePresenter>, crate::notify::ThreadNotifier) {
            let presenter = CandidatePresenter::new();
            let notifier = crate::notify::ThreadNotifier::create(|| {}).unwrap();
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
                if let Some(element) = self.1.element.borrow().as_ref() {
                    let list = element.cast::<ITfCandidateListUIElementBehavior>()?;
                    // SAFETY: the mock manager holds the registered element.
                    self.1.flags.borrow_mut().push(unsafe { list.GetUpdatedFlags()? });
                }
                Ok(())
            }
            fn EndUIElement(&self, _: u32) -> windows::core::Result<()> {
                self.1.live_on_end.set(LIVE_COM_OBJECTS.load(Ordering::SeqCst));
                self.1.ends.set(self.1.ends.get() + 1);
                self.1.element.take();
                Ok(())
            }
            fn GetUIElement(&self, _: u32) -> windows::core::Result<ITfUIElement> { Err(E_FAIL.into()) }
            fn EnumUIElements(&self) -> windows::core::Result<IEnumTfUIElements> { Err(E_FAIL.into()) }
        }

        #[test]
        fn negotiation_separates_tip_ownership_from_visibility_and_keeps_element_alive_on_end() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let before = LIVE_COM_OBJECTS.load(Ordering::SeqCst);
            {
                let (presenter, _notifier) = presenter_with_notifier();
                presenter.ensure_negotiated();
                assert_eq!(presenter.presentation(), CandidatePresentation::Hidden);
                presenter.begin_ui(TestManager(None, Rc::default()).into());
                assert_eq!(presenter.presentation(), CandidatePresentation::Hidden);
                assert!(!presenter.navigate_host(CandidateNav::Move { delta: 1 }));
                assert!(presenter.host_key_context(true).is_none());

                let trace = Rc::<Trace>::default();
                presenter.begin_ui(TestManager(Some(true), trace.clone()).into());
                let element = trace.element.borrow().clone().unwrap();
                assert_eq!(presenter.presentation(), CandidatePresentation::Custom);
                assert!(trace.flags.borrow().is_empty());
                assert!(presenter.take_presentation_dirty());
                // SAFETY: `element` is the live registered COM interface.
                unsafe {
                    assert!(element.IsShown().unwrap().as_bool());
                    // Show(false) hides TIP UI without switching ownership to host UI.
                    element.Show(false).unwrap();
                    assert_eq!(presenter.presentation(), CandidatePresentation::Hidden);
                    assert!(!element.IsShown().unwrap().as_bool());
                    assert!(!presenter.host_ui());
                    assert!(trace.flags.borrow().is_empty());
                    assert!(presenter.take_presentation_dirty());
                    element.Show(true).unwrap();
                    assert_eq!(presenter.presentation(), CandidatePresentation::Custom);
                    assert!(element.IsShown().unwrap().as_bool());
                }
                drop(element);

                // Re-negotiating ends the previous registration before starting the next one.
                let replacement = Rc::<Trace>::default();
                presenter.begin_ui(TestManager(Some(true), replacement.clone()).into());
                assert_eq!(trace.ends.get(), 1);
                // Drop the mock manager's reference so Registration::_element is sole owner.
                replacement.element.take();
                assert!(LIVE_COM_OBJECTS.load(Ordering::SeqCst) > before);
                presenter.clear();
                assert_eq!(replacement.ends.get(), 1);
                assert!(replacement.live_on_end.get() > before);
                assert_eq!(presenter.presentation(), CandidatePresentation::Hidden);
            }
            assert_eq!(LIVE_COM_OBJECTS.load(Ordering::SeqCst), before);
        }

        #[test]
        fn host_ui_mode_preserves_host_ownership_across_show_and_updates_rows() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let (presenter, _notifier) = presenter_with_notifier();
            let trace = Rc::<Trace>::default();
            presenter.begin_ui(TestManager(Some(false), trace.clone()).into());
            let element = trace.element.borrow().clone().unwrap();
            assert_eq!(*trace.flags.borrow(), [UPDATED]);
            let lifetime = presenter.lifetime_id.get();
            assert_eq!(presenter.presentation(), CandidatePresentation::Host);
            // SAFETY: `element` is the live registered COM interface.
            unsafe {
                assert!(!element.IsShown().unwrap().as_bool());
            }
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
            // SAFETY: `element` is the live registered COM interface.
            unsafe {
                assert!(element.IsShown().unwrap().as_bool());
                element.Show(false).unwrap();
                assert_eq!(presenter.presentation(), CandidatePresentation::Hidden);
                assert!(!element.IsShown().unwrap().as_bool());
                assert!(presenter.host_ui());
                assert_eq!(presenter.host_key_context(true), Some(page2));
                // Show(true) in UIless mode restores Host presentation, never Custom.
                element.Show(true).unwrap();
                assert_eq!(presenter.presentation(), CandidatePresentation::Host);
                assert!(element.IsShown().unwrap().as_bool());
                assert_eq!(presenter.host_key_context(true), Some(page2));
            }
            presenter.clear();
            assert_eq!(trace.ends.get(), 1);
            assert_eq!(presenter.presentation(), CandidatePresentation::Hidden);
            assert_eq!(presenter.host.borrow().count(), 0);
            assert!(presenter.host_key_context(true).is_none());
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
    (service_interfaces) => {
        use super::*;
        use yivacy_ipc::engine::key_codes::VK_CONTROL;

        #[test]
        fn ctrl_tap_finishes_once_and_mouse_or_key_chords_cancel_it() {
            let state = SharedState::new();
            let key = WPARAM(usize::from(VK_CONTROL));
            let scan = LPARAM(0x1d << 16);
            let ctrl = key_identity(key, scan);
            state.arm_local_toggle(ctrl);
            assert!(state.take_local_toggle_release(key, scan));
            assert!(!state.take_local_toggle_release(key, scan));
            state.arm_local_toggle(ctrl);
            MOUSE_CHORDED.set(true);
            assert!(!state.take_local_toggle_release(key, scan));
            state.arm_local_toggle(ctrl);
            state.mark_tap_chorded(key_identity(WPARAM(0x43), LPARAM(0)), false);
            assert!(!state.take_local_toggle_release(key, scan));
            assert!(state.ctrl_mouse.take().is_none());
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
                action: None,
            }));
            end_cached(Some(0x1234), true, "stale");
            assert!(state.tap_release.get().is_some());
            let retained = state.prepared_key.take().expect("unrelated context preserved");
            state.prepared_key.set(Some(retained));
            end_cached(None, false, "test");
            assert!(state.tap_release.get().is_none());
            assert!(state.prepared_key.take().is_none());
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

        mod backspace {
            use super::*;
            use windows::core::{BOOL, PCWSTR, PWSTR, Result};
            use windows::Win32::System::Com::IDataObject;
            use windows::Win32::UI::TextServices::{
                IEnumTfContextViews, IEnumTfProperties, ITfContext_Impl, ITfRange_Impl, ITfRangeBackup,
                ITfReadOnlyProperty, TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_E_SYNCHRONOUS, TF_HALTCOND,
                TS_STATUS, TfAnchor, TfGravity, TfShiftDir,
            };

            #[derive(Default)]
            struct Trace {
                deny_lock: Cell<bool>,
                selected: Cell<bool>,
                requests: RefCell<Vec<TF_CONTEXT_EDIT_CONTEXT_FLAGS>>,
                selections: Cell<u32>,
                deletions: Cell<u32>,
                moved: Cell<bool>,
                changed: Cell<bool>,
                defer: Cell<bool>,
                queued: RefCell<Option<ITfEditSession>>,
            }

            #[implement(ITfContext)]
            struct Context(Rc<Trace>);

            impl ITfContext_Impl for Context_Impl {
                fn RequestEditSession(&self, _: u32, session: Ref<ITfEditSession>, flags: TF_CONTEXT_EDIT_CONTEXT_FLAGS) -> Result<HRESULT> {
                    self.0.requests.borrow_mut().push(flags);
                    if self.0.deny_lock.get() { return Ok(TF_E_SYNCHRONOUS); }
                    if self.0.defer.get() {
                        self.0.queued.replace(Some(session.ok()?.clone()));
                        return Ok(TF_S_ASYNC);
                    }
                    // The test session runs synchronously with one cookie for all range operations.
                    unsafe { session.ok()?.DoEditSession(1)? };
                    Ok(S_OK)
                }
                fn GetSelection(&self, _: u32, _: u32, count: u32, out: *mut TF_SELECTION, fetched: *mut u32) -> Result<()> {
                    if count != 1 { return Err(E_FAIL.into()); }
                    // The caller supplied space for one selection and its count.
                    unsafe {
                        *out = TF_SELECTION {
                            range: std::mem::ManuallyDrop::new(Some(Range(Rc::clone(&self.0)).into())),
                            style: TF_SELECTIONSTYLE { ase: TF_AE_NONE, fInterimChar: false.into() },
                        };
                        *fetched = 1;
                    }
                    Ok(())
                }
                fn SetSelection(&self, _: u32, _: u32, _: *const TF_SELECTION) -> Result<()> {
                    self.0.selections.set(self.0.selections.get() + 1);
                    Ok(())
                }
                fn InWriteSession(&self, _: u32) -> Result<BOOL> { Err(E_FAIL.into()) }
                fn GetStart(&self, _: u32) -> Result<ITfRange> { Err(E_FAIL.into()) }
                fn GetEnd(&self, _: u32) -> Result<ITfRange> { Err(E_FAIL.into()) }
                fn GetActiveView(&self) -> Result<ITfContextView> { Err(E_FAIL.into()) }
                fn EnumViews(&self) -> Result<IEnumTfContextViews> { Err(E_FAIL.into()) }
                fn GetStatus(&self) -> Result<TS_STATUS> { Err(E_FAIL.into()) }
                fn GetProperty(&self, _: *const GUID) -> Result<ITfProperty> { Err(E_FAIL.into()) }
                fn GetAppProperty(&self, _: *const GUID) -> Result<ITfReadOnlyProperty> { Err(E_FAIL.into()) }
                fn TrackProperties(&self, _: *const *const GUID, _: u32, _: *const *const GUID, _: u32) -> Result<ITfReadOnlyProperty> { Err(E_FAIL.into()) }
                fn EnumProperties(&self) -> Result<IEnumTfProperties> { Err(E_FAIL.into()) }
                fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> { Err(E_FAIL.into()) }
                fn CreateRangeBackup(&self, _: u32, _: Ref<ITfRange>) -> Result<ITfRangeBackup> { Err(E_FAIL.into()) }
            }

            #[implement(ITfRange)]
            struct Range(Rc<Trace>);

            impl ITfRange_Impl for Range_Impl {
                fn IsEmpty(&self, _: u32) -> Result<BOOL> { Ok((!self.0.selected.get()).into()) }
                fn ShiftStart(&self, _: u32, delta: i32, shifted: *mut i32, _: *const TF_HALTCOND) -> Result<()> {
                    // Both callers supply a writable shift count.
                    unsafe { *shifted = delta; }
                    Ok(())
                }
                fn ShiftEnd(&self, ec: u32, delta: i32, shifted: *mut i32, halt: *const TF_HALTCOND) -> Result<()> {
                    self.ShiftStart(ec, delta, shifted, halt)
                }
                fn GetText(&self, _: u32, _: u32, text: PWSTR, count: u32, read: *mut u32) -> Result<()> {
                    if count != 2 { return Err(E_FAIL.into()); }
                    // The caller passed a two-unit buffer and the output length.
                    unsafe {
                        let (open, close) = if self.0.changed.get() { ('「', '」') } else { ('【', '】') };
                        text.0.write(open as u16);
                        text.0.add(1).write(close as u16);
                        *read = 2;
                    }
                    Ok(())
                }
                fn SetText(&self, _: u32, _: u32, _: &PCWSTR, count: i32) -> Result<()> {
                    if count != 0 { return Err(E_FAIL.into()); }
                    self.0.deletions.set(self.0.deletions.get() + 1);
                    Ok(())
                }
                fn GetFormattedText(&self, _: u32) -> Result<IDataObject> { Err(E_FAIL.into()) }
                fn GetEmbedded(&self, _: u32, _: *const GUID, _: *const GUID) -> Result<IUnknown> { Err(E_FAIL.into()) }
                fn InsertEmbedded(&self, _: u32, _: u32, _: Ref<IDataObject>) -> Result<()> { Err(E_FAIL.into()) }
                fn ShiftStartToRange(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> Result<()> { Err(E_FAIL.into()) }
                fn ShiftEndToRange(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> Result<()> { Err(E_FAIL.into()) }
                fn ShiftStartRegion(&self, _: u32, _: TfShiftDir) -> Result<BOOL> { Err(E_FAIL.into()) }
                fn ShiftEndRegion(&self, _: u32, _: TfShiftDir) -> Result<BOOL> { Err(E_FAIL.into()) }
                fn Collapse(&self, _: u32, _: TfAnchor) -> Result<()> { Err(E_FAIL.into()) }
                fn IsEqualStart(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> Result<BOOL> { Err(E_FAIL.into()) }
                fn IsEqualEnd(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> Result<BOOL> { Err(E_FAIL.into()) }
                fn CompareStart(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> Result<i32> { Ok(i32::from(self.0.moved.get())) }
                fn CompareEnd(&self, _: u32, _: Ref<ITfRange>, _: TfAnchor) -> Result<i32> { Ok(i32::from(self.0.moved.get())) }
                fn AdjustForInsert(&self, _: u32, _: u32) -> Result<BOOL> { Err(E_FAIL.into()) }
                fn GetGravity(&self, _: *mut TfGravity, _: *mut TfGravity) -> Result<()> { Err(E_FAIL.into()) }
                fn SetGravity(&self, _: u32, _: TfGravity, _: TfGravity) -> Result<()> { Err(E_FAIL.into()) }
                fn Clone(&self) -> Result<ITfRange> { Err(E_FAIL.into()) }
                fn GetContext(&self) -> Result<ITfContext> { Err(E_FAIL.into()) }
            }

            #[test]
            fn probing_alone_never_selects_or_deletes_and_refused_keys_stay_with_host() {
                let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let state = SharedState::new();
                let trace = Rc::new(Trace::default());
                let context: ITfContext = Context(Rc::clone(&trace)).into();
                for (deny, selected, claimed) in [(true, false, false), (false, true, false), (false, false, true)] {
                    trace.deny_lock.set(deny);
                    trace.selected.set(selected);
                    assert_eq!(probe_empty_pair(&state, &context).is_some(), claimed);
                    assert_eq!(trace.requests.take(), [TF_ES_READWRITE | TF_ES_SYNC]);
                    assert_eq!((trace.selections.get(), trace.deletions.get()), (0, 0));
                }
                state.begin_pending_edit();
                assert!(probe_empty_pair(&state, &context).is_none());
                state.finish_pending_edit();
                assert!(trace.requests.borrow().is_empty());
            }

            #[test]
            fn actual_backspace_requires_the_same_pair_and_caret_and_deletes_once() {
                let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let state = SharedState::new();
                let trace = Rc::new(Trace::default());
                let context: ITfContext = Context(Rc::clone(&trace)).into();
                for change in [&trace.selected, &trace.moved, &trace.changed, &trace.deny_lock] {
                    let pair = probe_empty_pair(&state, &context).unwrap();
                    change.set(true);
                    assert!(!delete_empty_pair(&state, &context, pair));
                    assert_eq!((trace.selections.get(), trace.deletions.get()), (0, 0));
                    assert!(!state.has_pending_edits());
                    change.set(false);
                }
                let pair = probe_empty_pair(&state, &context).unwrap();
                assert!(delete_empty_pair(&state, &context, pair));
                assert_eq!((trace.selections.get(), trace.deletions.get()), (0, 1));
                assert!(!state.has_pending_edits());

                let pair = probe_empty_pair(&state, &context).unwrap();
                trace.defer.set(true);
                assert!(delete_empty_pair(&state, &context, pair));
                assert!(state.has_pending_edits());
                // This mock has no focused document. A delayed write must not
                // touch the old context after focus is lost.
                let queued = trace.queued.take().unwrap();
                unsafe { queued.DoEditSession(2) }.unwrap();
                assert!(!state.has_pending_edits());
                assert_eq!(trace.deletions.get(), 1);
            }
        }

        #[test]
        fn wrapping_rolls_back_only_an_inserted_closer_and_never_replays_on_caret_failure() {
            let close = '】' as u16;
            let writes = RefCell::new(Vec::new());
            let write_end = |text: &[u16]| {
                writes.borrow_mut().push(text.to_vec());
                Ok(())
            };
            let result = write_wrapped_selection(close, |_| Err(E_FAIL.into()),
                || panic!("must not insert opener"), || panic!("must not move caret"));
            assert_eq!(result.unwrap_err().code(), E_FAIL);

            let result = write_wrapped_selection(close, write_end, || Err(E_FAIL.into()),
                || panic!("must not move caret after rollback"));
            assert_eq!(result.unwrap_err().code(), E_FAIL);
            assert_eq!(writes.take(), [vec![close], vec![]]);

            write_wrapped_selection(close, write_end, || Ok(()), || Err(E_FAIL.into())).unwrap();
            assert_eq!(writes.take(), [vec![close]]);
        }

        #[test]
        fn caret_moves_require_the_requested_distance_in_both_directions() {
            for delta in [-1, 1] {
                assert!(checked_caret_shift(delta, delta).is_ok());
                assert!(checked_caret_shift(delta, 0).is_err());
                assert!(checked_caret_shift(delta, -delta).is_err());
            }
        }

        #[test]
        fn paired_symbols_distinguish_openers_closers_and_symmetric_keys() {
            for (open, close) in PAIRS {
                let check = |symbol: char, next: Option<char>, expected: &str, delta| {
                    let mut text = format!("𠮷{symbol}").encode_utf16().collect();
                    assert_eq!(adjust_symbol_commit(&mut text, symbol, || next.map(|c| c as u16)), delta);
                    assert_eq!(String::from_utf16(&text).unwrap(), expected);
                };
                let pair = format!("𠮷{open}{close}");
                check(open, None, &pair, -1);
                check(close, Some(close), "𠮷", 1);
                check(close, None, &format!("𠮷{close}"), 0);
                if matches!(open, '‘' | '“') {
                    check(open, Some(close), "𠮷", 1);
                } else {
                    check(open, Some(close), &pair, -1);
                }
                assert!(is_empty_pair([open as u16, close as u16]));
                assert!(!is_empty_pair([open as u16, '字' as u16]));
                assert!(!is_empty_pair([close as u16, open as u16]));
            }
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
            // Moving the caret outside the composition skips SetSelection on both
            // updates and teardowns; unknown selection falls back to !is_teardown().
            for (kind, selection_inside, expected) in [
                (EditKind::Update { force_async: false }, Some(true), true),
                (EditKind::Update { force_async: false }, Some(false), false),
                (EditKind::Update { force_async: false }, None, true),
                (EditKind::Update { force_async: true }, Some(true), true),
                (EditKind::Update { force_async: true }, Some(false), false),
                (EditKind::Update { force_async: true }, None, true),
                (EditKind::Teardown, Some(true), true),
                (EditKind::Teardown, Some(false), false),
                (EditKind::Teardown, None, false),
                (EditKind::CancelDisabled, Some(true), true),
                (EditKind::CancelDisabled, Some(false), false),
                (EditKind::CancelDisabled, None, false),
            ] {
                assert_eq!(should_place_caret(kind, selection_inside), expected);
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
        fn grouped_modifier_taps_and_paired_symbols_follow_settings() {
            use yivacy_host::key_mappings::{ToggleModifier, build_key_mappings};
            use yivacy_ipc::engine::key_codes::{
                VK_CONTROL, VK_LCONTROL, VK_RCONTROL, VK_OEM_4, VK_OEM_7,
            };
            let rules = preflight_from(build_key_mappings(&ToggleModifier::Ctrl.keys(), &[], true));
            let classify = |stroke, composing| classify_preflight(&rules, &stroke, InputMode::Chinese, composing, false);
            for vk in [VK_CONTROL, VK_LCONTROL, VK_RCONTROL] {
                let tap = stroke(vk, None, KeyModifiers::CONTROL);
                assert_eq!(classify(tap, false), Action::TapToggle);
                assert_eq!(classify_preflight(&rules, &tap, InputMode::English, false, false), Action::TapToggle);
            }
            assert_eq!(classify(stroke(VK_SHIFT, None, KeyModifiers::SHIFT), false), Action::PassThrough);
            assert_eq!(classify(stroke(VK_A, None, KeyModifiers::CONTROL), true), Action::PassThrough);
            let back = stroke(VK_BACK, None, 0);
            assert_eq!(classify(back, false), Action::ProbeEmptyPair);
            assert_eq!(classify(back, true), Action::Consume);
            assert_eq!(classify(stroke(VK_BACK, None, KeyModifiers::CONTROL), false), Action::PassThrough);
            assert_eq!(classify_preflight(&rules, &back, InputMode::English, false, false), Action::PassThrough);
            let quote = stroke(VK_OEM_7, Some('\''), 0);
            assert_eq!(classify(quote, false), Action::PairedSymbol('‘'));
            assert_eq!(classify(quote, true), Action::Consume);
            let bracket = stroke(VK_OEM_4, Some('['), 0);
            assert_eq!(classify(bracket, false), Action::PairedSymbol('【'));
            assert_eq!(classify_preflight(&rules, &bracket, InputMode::English, false, false), Action::PassThrough);
        }

        #[test]
        fn default_and_first_matching_rules_keep_common_paths() {
            let config = yivacy_host::RuntimeConfig::default();
            let preflight = preflight_from(yivacy_host::key_mappings::build_key_mappings(
                &config.toggle_input_shortcuts,
                &config.paging_shortcuts,
                config.paired_symbols,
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

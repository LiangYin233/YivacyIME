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
                    assert_eq!(info.GetDescription().unwrap().to_string(), "Yivacy composition");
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
                    let cloned = enum_info.Clone().unwrap();
                    let mut fetched = 0u32;
                    let mut slot = [None];
                    assert!(enum_info.Next(&mut slot, &mut fetched).is_ok());
                    assert_eq!(fetched, 1);
                    assert!(slot[0].is_some());
                    slot = [None];
                    assert!(enum_info.Next(&mut slot, &mut fetched).is_ok());
                    assert_eq!(fetched, 0);
                    assert!(slot[0].is_none());
                    // Cloned enumerator starts before yielding the single element.
                    let mut cloned_fetched = 0u32;
                    let mut cloned_slot = [None];
                    assert!(cloned.Next(&mut cloned_slot, &mut cloned_fetched).is_ok());
                    assert_eq!(cloned_fetched, 1);

                    let mut invalid_slots = [None, None];
                    assert_eq!(
                        enum_info
                            .Next(&mut invalid_slots, std::ptr::null_mut())
                            .unwrap_err()
                            .code(),
                        E_POINTER
                    );
                }
            }
            assert_eq!(LIVE_COM_OBJECTS.load(Ordering::SeqCst), before);
        }
    };
    (key_routing) => {
        use super::*;
        use windows::Win32::Foundation::{LPARAM, WPARAM};

        #[test]
        fn modifier_membership_matches_the_previous_key_set() {
            let modifiers = [
                VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_CONTROL, VK_LCONTROL, VK_RCONTROL,
                VK_MENU, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN,
            ];
            for key in 0..=u16::MAX {
                assert_eq!(is_modifier_key(key), modifiers.contains(&VIRTUAL_KEY(key)));
            }
        }

        #[test]
        fn normalize_key_extracts_vk_scan_extended_and_repeat() {
            let key_a_down = LPARAM(((0x1Eu32 << 16) | (1u32 << 30)) as isize);
            let stroke = normalize_key(WPARAM(0x41), key_a_down);
            assert_eq!(stroke.virtual_key, 0x41);
            assert_eq!(stroke.scan_code, 0x1e);
            assert!(!stroke.extended);
            assert!(stroke.repeat);

            let ext_up = LPARAM(((0x4du32 << 16) | (1u32 << 24) | (1u32 << 31)) as isize);
            let up_stroke = normalize_key(WPARAM(0x27), ext_up);
            assert!(up_stroke.extended);
            assert!(!up_stroke.repeat);
        }

        #[test]
        fn key_up_shares_the_identity_of_its_key_down() {
            let down = LPARAM((0x2au32 << 16) as isize);
            let up = LPARAM(((0x2au32 << 16) | (1u32 << 30) | (1u32 << 31)) as isize);
            assert_eq!(
                key_identity(WPARAM(0xA0), down),
                key_identity(WPARAM(0xA0), up)
            );
            let right = LPARAM(((0x2au32 << 16) | (1u32 << 24)) as isize);
            assert_ne!(
                key_identity(WPARAM(0xA0), down),
                key_identity(WPARAM(0xA0), right)
            );
        }

        #[test]
        fn modifier_keys_carry_no_character() {
            let shift_down = LPARAM((0x2au32 << 16) as isize);
            let stroke = normalize_key(WPARAM(0xA0), shift_down);
            assert_eq!(stroke.unicode, None);
        }

        #[test]
        fn virtual_key_fallback_helpers_enforce_contracts() {
            use yivacy_ipc::engine::key_codes::{VK_0, VK_9, VK_A, VK_Z};
            assert_eq!(digit_from_virtual_key(VK_0), Some('0'));
            assert_eq!(digit_from_virtual_key(VK_9), Some('9'));
            assert_eq!(digit_from_virtual_key(VK_A), None);
            assert_eq!(digit_from_virtual_key(0x20), None);

            assert_eq!(letter_from_virtual_key(VK_A, false, false), Some('a'));
            assert_eq!(letter_from_virtual_key(VK_Z, false, false), Some('z'));
            assert_eq!(letter_from_virtual_key(VK_A, true, false), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, false, true), Some('A'));
            assert_eq!(letter_from_virtual_key(VK_A, true, true), Some('a'));
            assert_eq!(letter_from_virtual_key(VK_0, false, false), None);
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
            assert_eq!(list.count(), 10);
            assert_eq!(list.page_starts(), &[0, 7]);
            assert_eq!(list.candidate_text(0), Some("候1"));

            assert!(list.set_pages(&[0, 3, 8]).is_ok());
            assert!(list.select(4).is_ok());
            assert_eq!(list.page(), 1);
            assert_eq!(list.selected_candidate_id(), Some(5));

            let ctx = list.key_context(true).expect("host viewport when composing");
            assert_eq!(ctx.generation, 2);
            assert_eq!(ctx.page_start, 3);
            assert_eq!(ctx.page_len, 5);
            assert_eq!(ctx.selected_index, Some(1));
            assert!(list.key_context(false).is_none());

            list.navigate(CandidateNav::Page { delta: 1 });
            assert_eq!(list.page(), 2);
            assert_eq!(list.selection(), None);
            list.navigate(CandidateNav::Move { delta: 1 });
            assert_eq!(list.selection(), Some(9));

            assert!(list.set_pages(&[]).is_err());
            assert!(list.set_pages(&[1, 3]).is_err());
            assert!(list.set_pages(&[0, 5, 5]).is_err());
            assert!(list.set_pages(&[0, 10]).is_err());
        }
    };
    (candidate_presenter) => {
        use super::*;
        use yivacy_ipc::{HostCandidateBatch, HostCandidateItem};

        #[test]
        fn presenter_defaults_to_custom_ui_and_drives_uiless_navigation_when_disabled() {
            let presenter = CandidatePresenter::new();
            assert!(presenter.custom_ui());
            assert!(!presenter.navigate_host(CandidateNav::Move { delta: 1 }));
            assert!(presenter.host_key_context(true).is_none());

            presenter.show_host_ui(false);
            assert!(!presenter.custom_ui());
            assert!(presenter.take_presentation_dirty());
            assert!(!presenter.take_presentation_dirty());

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
            let ctx = presenter.host_key_context(true).expect("UIless key context");
            assert_eq!(ctx.generation, 7);
            assert_eq!(ctx.page_start, 0);
            assert_eq!(ctx.page_len, 7);
            assert_eq!(ctx.selected_index, None);

            assert!(presenter.navigate_host(CandidateNav::Move { delta: 1 }));
            assert!(presenter.navigate_host(CandidateNav::Page { delta: 1 }));
            let page2 = presenter.host_key_context(true).expect("second UIless page");
            assert_eq!(page2.page_start, 7);
            assert_eq!(page2.page_len, 3);

            presenter.clear();
            assert!(presenter.custom_ui());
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

                let service: windows::Win32::UI::TextServices::ITfTextInputProcessorEx = factory.CreateInstance(None).unwrap();
                assert_eq!(DllCanUnloadNow(), S_FALSE);
                drop(service);
                factory.LockServer(false).unwrap();
                drop(factory);
                assert_eq!(DllCanUnloadNow(), S_OK);
            }
        }
    };
    (service) => {
        use super::composition::EndSessionDisposition;
        use super::*;
        use windows::Win32::Foundation::{LPARAM, WPARAM};

        #[test]
        fn shared_state_tracks_teardown_and_focus_cleanup() {
            let state = SharedState::new();
            assert!(state.presenter.custom_ui());
            assert!(state.mode.input_open());
            state.presenter.show_host_ui(false);
            assert!(!state.presenter.custom_ui());
            state.presenter.clear();
            assert!(state.presenter.custom_ui());

            let shift_lparam = LPARAM((0x2au32 << 16) as isize);
            let shift_id = key_identity(WPARAM(0x10), shift_lparam);
            let a_id = key_identity(WPARAM(0x41), LPARAM((0x1eu32 << 16) as isize));

            // Armed local toggles cancel on repeat or chorded non-self keys.
            state.tap_release.set(Some(shift_id));
            state.mark_tap_chorded(shift_id, true);
            assert!(state.tap_release.get().is_none());

            state.tap_release.set(Some(shift_id));
            state.mark_tap_chorded(a_id, false);
            assert!(state.tap_release.get().is_none());

            state.tap_release.set(Some(shift_id));
            state.mark_tap_chorded(shift_id, false);
            assert_eq!(state.tap_release.get(), Some(shift_id));

            assert!(
                guard_com("test_panic_boundary", || -> windows::core::Result<()> {
                    panic!("simulated com panic")
                })
                .is_err()
            );

            state.tap_release.set(Some(shift_id));
            state.prepared_key.set(Some(PreparedKey {
                identity: a_id,
                context_key: 0x1234,
                stroke: None,
            }));
            state.end_session(Some(0x1234), EndSessionDisposition::TeardownCached, true, "stale");
            assert!(state.tap_release.get().is_some());
            assert!(state.prepared_key.get().is_some());

            state.end_session(None, EndSessionDisposition::TeardownCached, false, "test");
            assert!(state.tap_release.get().is_none());
            assert!(state.prepared_key.get().is_none());

            assert!(connection_changed(1, 1, false));
            assert!(!connection_changed(0, 1, false));
            assert!(connection_changed(1, 2, true));
            assert!(!connection_changed(2, 2, true));

            let preedit = "ni".to_owned();
            let lit = TextEdit::literal_commit(preedit.clone(), 99);
            assert!(!lit.composing);
            assert!(lit.end_composition);
            assert_eq!(lit.cursor_utf16, 2);
            assert_eq!(lit.commit, Some(preedit));

            let slot = Rc::new(RefCell::new(CompositionSlot::default()));
            assert!(!state.should_run_async_edit(0x1234, &slot, 0, false));
            assert!(state.should_run_async_edit(0x1234, &slot, 0, true));
            slot.borrow_mut().generation = 1;
            assert!(!state.should_run_async_edit(0x1234, &slot, 0, true));
            assert!(state.should_run_async_edit(0x1234, &slot, 1, true));

            let key_stroke =
                |vk: u16, modifiers: u16, unicode: Option<char>| yivacy_ipc::engine::KeyStroke {
                virtual_key: vk,
                modifiers: yivacy_ipc::engine::KeyModifiers(modifiers),
                unicode,
                ..Default::default()
            };
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_3, 0, Some('3')),
                false,
            );
            assert!(state.last_key_was_digit.get());
            // Modifier keys leave `last_key_was_digit` intact (e.g. Shift before `:`).
            state.note_unclaimed_key_down(
                &key_stroke(
                    yivacy_ipc::engine::key_codes::VK_SHIFT,
                    yivacy_ipc::engine::KeyModifiers::SHIFT,
                    None,
                ),
                false,
            );
            assert!(state.last_key_was_digit.get());
            // NumLock-on numpad digits arm `last_key_was_digit`, while navigation
            // keys with no translated character do not.
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_NUMPAD7, 0, Some('7')),
                false,
            );
            assert!(state.last_key_was_digit.get());
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_NUMPAD7, 0, None),
                false,
            );
            assert!(!state.last_key_was_digit.get());
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_A, 0, Some('a')),
                false,
            );
            assert!(!state.last_key_was_digit.get());
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_3, 0, Some('3')),
                true,
            );
            assert!(!state.last_key_was_digit.get());
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_3, 0, Some('3')),
                false,
            );
            assert!(state.last_key_was_digit.get());
            state.end_session(None, EndSessionDisposition::TeardownCached, false, "reset");
            assert!(!state.last_key_was_digit.get());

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
                composing: false,
                preedit: "ni".into(),
                cursor_utf16: 2,
                commit: Some("你".into()),
                end_composition: true,
                teardown_policy: TeardownPolicy::CommitPreedit,
            };
            let td = failed_update_teardown(None, &incoming_commit).unwrap();
            assert_eq!(td.commit.as_deref(), Some("你"));
            assert!(td.end_composition);

            let prev = TextEdit {
                composing: true,
                preedit: "ni".into(),
                cursor_utf16: 2,
                commit: None,
                end_composition: false,
                teardown_policy: TeardownPolicy::CommitPreedit,
            };
            let incoming_cancel = TextEdit {
                composing: true,
                preedit: "a".into(),
                cursor_utf16: 1,
                commit: None,
                end_composition: false,
                teardown_policy: TeardownPolicy::CancelComposition,
            };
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
        #[test]
        fn teardown_and_disabled_cancellation_keep_distinct_lock_policy() {
            for (kind, teardown, force_async) in [
                (EditKind::Update { force_async: false }, false, false),
                (EditKind::Update { force_async: true }, false, true),
                (EditKind::Teardown, true, true),
                (EditKind::CancelDisabled, true, false),
            ] {
                assert_eq!(kind.is_teardown(), teardown);
                assert_eq!(kind.force_async(), force_async);
            }
        }

        #[test]
        fn surrounding_text_requires_one_explicit_public_text_scope() {
            use windows::Win32::UI::TextServices::{
                IS_ALPHANUMERIC_PIN, IS_CHINESE_FULLWIDTH, IS_CHINESE_HALFWIDTH, IS_DEFAULT,
                IS_NUMERIC_PASSWORD, IS_PASSWORD, IS_PRIVATE, IS_TEXT,
            };
            assert!(is_public_text_scope(&[IS_TEXT]));
            assert!(is_public_text_scope(&[IS_CHINESE_FULLWIDTH]));
            assert!(is_public_text_scope(&[IS_CHINESE_HALFWIDTH]));
            assert!(!is_public_text_scope(&[]));
            for scope in [IS_DEFAULT, IS_PASSWORD, IS_NUMERIC_PASSWORD, IS_PRIVATE, IS_ALPHANUMERIC_PIN] {
                assert!(!is_public_text_scope(&[scope]));
                assert!(!is_public_text_scope(&[IS_TEXT, scope]));
            }
        }

        #[test]
        fn surrounding_text_decodes_cut_utf16_but_rejects_malformed_or_embedded_text() {
            let mut cut = vec![0xdc00];
            cut.extend("旧𠀀词".encode_utf16());
            assert_eq!(decode_prefix(&cut).as_deref(), Some("旧𠀀词"));
            assert_eq!(decode_prefix(&[0xd800]), None);
            assert_eq!(decode_prefix(&[0]), None);
            assert_eq!(decode_prefix(&[0xfffc]), None);
        }
        use super::*;
        use windows::Win32::UI::TextServices::{TF_LC_CHANGE, TF_LC_CREATE, TF_LC_DESTROY};

        #[test]
        fn layout_change_gate_skips_destroy_own_edit_and_duplicate_pending_anchor() {
            assert!(!can_request_anchor_on_layout_change(
                TF_LC_CHANGE,
                false,
                false,
                false
            ));
            assert!(can_request_anchor_on_layout_change(
                TF_LC_CHANGE,
                true,
                false,
                false
            ));
            assert!(can_request_anchor_on_layout_change(
                TF_LC_CREATE,
                true,
                false,
                false
            ));
            assert!(!can_request_anchor_on_layout_change(
                TF_LC_DESTROY,
                true,
                false,
                false
            ));
            assert!(!can_request_anchor_on_layout_change(
                TF_LC_CHANGE,
                true,
                true,
                false
            ));
            assert!(!can_request_anchor_on_layout_change(
                TF_LC_CHANGE,
                true,
                false,
                true
            ));

            let slot = RefCell::new(CompositionSlot::default());
            assert!(!slot.borrow().in_own_edit);
            {
                let _guard = enter_own_edit(&slot);
                {
                    let _nested = enter_own_edit(&slot);
                    assert!(slot.borrow().in_own_edit);
                }
                assert!(slot.borrow().in_own_edit);
            }
            assert!(!slot.borrow().in_own_edit);
        }

        #[test]
        fn anchor_validation_and_fallback_chain_skip_degenerate_rects() {
            let zero = RECT::default();
            let valid = RECT {
                left: 100,
                top: 200,
                right: 100,
                bottom: 220,
            };
            let previous = RECT {
                left: 80,
                top: 180,
                right: 80,
                bottom: 200,
            };
            let full = RECT {
                left: 40,
                top: 180,
                right: 120,
                bottom: 200,
            };
            let cursor = RECT {
                left: 300,
                top: 400,
                right: 301,
                bottom: 401,
            };

            assert!(!is_valid_anchor_rect(zero));
            assert!(!is_valid_anchor_rect(RECT {
                left: 50,
                top: 50,
                right: 40,
                bottom: 60,
            }));
            assert!(is_valid_anchor_rect(valid));

            assert_eq!(
                resolve_anchor(
                    Some(valid),
                    previous,
                    || Some(full),
                    || Some(cursor),
                    is_valid_anchor_rect,
                ),
                Some(valid)
            );
            // Transient caret measurement failures keep the previous caret anchor instead of
            // falling back to the composition start (`full_range.left`).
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
            assert_eq!(
                resolve_anchor(
                    None,
                    previous,
                    || Some(full),
                    || Some(cursor),
                    is_valid_anchor_rect,
                ),
                Some(previous)
            );
            assert_eq!(
                resolve_anchor(
                    None,
                    zero,
                    || Some(full),
                    || Some(cursor),
                    is_valid_anchor_rect,
                ),
                Some(full)
            );
            assert_eq!(
                resolve_anchor(
                    None,
                    zero,
                    || Some(zero),
                    || Some(cursor),
                    is_valid_anchor_rect,
                ),
                Some(cursor)
            );
            assert_eq!(
                resolve_anchor(
                    None,
                    zero,
                    || None,
                    || Some(zero),
                    is_valid_anchor_rect,
                ),
                None
            );
        }
    };
    (key_preflight) => {
        use super::*;
        use yivacy_ipc::engine::{
            KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
        };
        use yivacy_ipc::engine::key_codes::{
            VK_0, VK_1, VK_A, VK_BACK, VK_NUMPAD7, VK_OEM_COMMA, VK_RETURN, VK_SHIFT, VK_SPACE,
        };

        fn preflight_from(mappings: Vec<KeyMapping>) -> Vec<KeyPreflightRule> {
            mappings
                .iter()
                .map(KeyMapping::preflight_rule)
                .collect()
        }

        fn eats(
            rules: &[KeyPreflightRule],
            stroke: &KeyStroke,
            mode: InputMode,
            composing: bool,
            num_extension_mode: bool,
        ) -> bool {
            classify_preflight(rules, stroke, mode, composing, num_extension_mode)
                == KeyPreflightAction::Consume
        }

        fn pattern(
            virtual_key: u16,
            modifiers: u16,
            unicode: Option<char>,
            input_mode: Option<InputMode>,
            when_composing: Option<bool>,
        ) -> KeyPattern {
            KeyPattern {
                virtual_key,
                scan_code: None,
                extended: None,
                unicode,
                modifiers: KeyModifiers(modifiers),
                input_mode,
                when_composing,
            }
        }

        fn mapping(
            key: KeyPattern,
            trigger: KeyMappingTrigger,
            output: KeyOutput,
        ) -> KeyMapping {
            KeyMapping {
                key,
                trigger,
                output,
            }
        }

        fn down(key: KeyPattern, output: KeyOutput) -> KeyMapping {
            mapping(key, KeyMappingTrigger::Down, output)
        }

        fn stroke(
            virtual_key: u16,
            unicode: Option<char>,
            modifiers: u16,
        ) -> KeyStroke {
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

        fn letters() -> Vec<KeyMapping> {
            vec![
                down(
                    pattern(VK_A, 0, Some('a'), Some(InputMode::Chinese), Some(false)),
                    KeyOutput::InsertCode {
                        text: "a".to_owned(),
                    },
                ),
                down(
                    pattern(VK_A, 0, None, Some(InputMode::Chinese), Some(true)),
                    KeyOutput::InsertCode {
                        text: "a".to_owned(),
                    },
                ),
                down(
                    pattern(VK_A, KeyModifiers::SHIFT, None, Some(InputMode::Chinese), Some(true)),
                    KeyOutput::InsertCode {
                        text: "a".to_owned(),
                    },
                ),
            ]
        }

        #[test]
        fn chinese_letters_are_eaten_only_unshifted_and_without_caps() {
            let preflight = preflight_from(letters());
            let chinese = InputMode::Chinese;

            assert!(eats(&preflight, &stroke(VK_A, Some('a'), 0), chinese, false, false));
            // Shift produces an uppercase scalar and only composing rules match it.
            assert!(!eats(&preflight, 
                &stroke(VK_A, Some('A'), KeyModifiers::SHIFT),
                chinese,
                false,
                false
            ));
            // Caps Lock is a pass-through uppercase scalar outside a composition.
            assert!(!eats(&preflight, &stroke(VK_A, Some('A'), 0), chinese, false, false));
            assert!(eats(&preflight, 
                &stroke(VK_A, Some('A'), KeyModifiers::SHIFT),
                chinese,
                true,
                false
            ));
        }

        #[test]
        fn digits_are_eaten_only_while_composing() {
            let preflight = preflight_from(vec![
                down(
                    pattern(VK_1, 0, None, Some(InputMode::Chinese), Some(true)),
                    KeyOutput::SelectCandidateAt { ordinal: 1 },
                ),
                down(
                    pattern(VK_0, 0, None, Some(InputMode::Chinese), Some(true)),
                    KeyOutput::Consume,
                ),
            ]);
            let chinese = InputMode::Chinese;

            assert!(!eats(&preflight, &stroke(VK_1, Some('1'), 0), chinese, false, false));
            assert!(!eats(&preflight, &stroke(VK_0, Some('0'), 0), chinese, false, false));
            assert!(eats(&preflight, &stroke(VK_1, Some('1'), 0), chinese, true, false));
            assert!(eats(&preflight, &stroke(VK_0, Some('0'), 0), chinese, true, false));
        }

        #[test]
        fn english_mode_and_command_modifiers_pass_through() {
            let preflight = preflight_from(letters());
            let stroke_a = stroke(VK_A, Some('a'), 0);

            assert!(!eats(&preflight, &stroke_a, InputMode::English, false, false));
            assert!(!eats(&preflight, 
                &stroke(VK_A, Some('a'), KeyModifiers::CONTROL),
                InputMode::Chinese,
                false,
                false
            ));
            assert!(!eats(&preflight, 
                &stroke(VK_A, Some('a'), KeyModifiers::ALT),
                InputMode::Chinese,
                false,
                false
            ));
        }

        #[test]
        fn editing_outputs_follow_the_composition_state() {
            let preflight = preflight_from(vec![
                down(
                    pattern(VK_OEM_COMMA, 0, None, Some(InputMode::Chinese), None),
                    KeyOutput::CommitTextAfterComposition {
                        text: "，".to_owned(),
                    },
                ),
                down(
                    pattern(VK_BACK, 0, None, Some(InputMode::Chinese), Some(true)),
                    KeyOutput::Backspace,
                ),
                down(
                    pattern(VK_SPACE, 0, None, Some(InputMode::Chinese), None),
                    KeyOutput::Commit,
                ),
                down(
                    pattern(VK_RETURN, 0, None, Some(InputMode::Chinese), None),
                    KeyOutput::Commit,
                ),
            ]);
            let chinese = InputMode::Chinese;

            assert!(eats(&preflight, &stroke(VK_OEM_COMMA, Some(','), 0), chinese, false, false));
            assert!(!eats(&preflight, &stroke(VK_BACK, None, 0), chinese, false, false));
            assert!(eats(&preflight, &stroke(VK_BACK, None, 0), chinese, true, false));
            assert!(!eats(&preflight, &stroke(VK_SPACE, Some(' '), 0), chinese, false, false));
            assert!(eats(&preflight, &stroke(VK_SPACE, Some(' '), 0), chinese, true, false));
            assert!(!eats(&preflight, &stroke(VK_RETURN, None, 0), chinese, false, false));
            assert!(eats(&preflight, &stroke(VK_RETURN, None, 0), chinese, true, false));
        }

        #[test]
        fn tap_toggle_stays_non_eating_and_extension_mode_only_claims_mapped_keys() {
            let preflight = preflight_from(vec![
                mapping(
                    pattern(VK_SHIFT, KeyModifiers::SHIFT, None, None, None),
                    KeyMappingTrigger::Tap,
                    KeyOutput::ToggleInputMode,
                ),
                mapping(
                    pattern(VK_0, 0, Some('0'), None, None),
                    KeyMappingTrigger::Tap,
                    KeyOutput::Commit,
                ),
            ]);

            assert_eq!(
                classify_preflight(&preflight, 
                    &stroke(VK_SHIFT, None, KeyModifiers::SHIFT),
                    InputMode::Chinese,
                    false,
                    false
                ),
                KeyPreflightAction::TapToggle
            );
            assert!(!eats(&preflight, 
                &stroke(VK_SHIFT, None, KeyModifiers::SHIFT),
                InputMode::Chinese,
                false,
                false
            ));
            // Extension mode does not hijack Shift-tap toggle into eating Shift.
            assert_eq!(
                classify_preflight(&preflight, 
                    &stroke(VK_SHIFT, None, KeyModifiers::SHIFT),
                    InputMode::Chinese,
                    false,
                    true
                ),
                KeyPreflightAction::TapToggle
            );
            // Non-toggle Tap mappings stay claimed.
            assert_eq!(
                classify_preflight(&preflight, &stroke(VK_0, Some('0'), 0), InputMode::Chinese, false, false),
                KeyPreflightAction::Consume
            );
            // Unmapped text keys and modifier shortcuts pass through without a false claim.
            assert_eq!(
                classify_preflight(&preflight, 
                    &stroke(VK_A, Some('a'), 0),
                    InputMode::Chinese,
                    false,
                    true
                ),
                KeyPreflightAction::PassThrough
            );
            assert!(!eats(&preflight, 
                &stroke(VK_A, Some('a'), KeyModifiers::CONTROL),
                InputMode::Chinese,
                false,
                true
            ));
            assert!(!eats(&preflight, 
                &stroke(VK_A, Some('a'), KeyModifiers::ALT),
                InputMode::Chinese,
                false,
                true
            ));
            assert_eq!(
                classify_preflight(&preflight, &stroke(VK_NUMPAD7, None, 0), InputMode::Chinese, true, true),
                KeyPreflightAction::Consume
            );
            assert_eq!(
                classify_preflight(&preflight, 
                    &stroke(VK_NUMPAD7, None, KeyModifiers::CONTROL),
                    InputMode::Chinese,
                    true,
                    true
                ),
                KeyPreflightAction::PassThrough
            );
        }

        #[test]
        fn explicit_passthrough_outputs_are_claimed_only_while_composing() {
            let preflight = preflight_from(vec![down(
                pattern(VK_1, 0, None, Some(InputMode::Chinese), Some(true)),
                KeyOutput::PassThrough,
            )]);
            // Composing claims the key so the engine commits the raw input
            // before releasing it to the host.
            assert!(eats(&preflight, 
                &stroke(VK_1, Some('1'), 0),
                InputMode::Chinese,
                true,
                false
            ));
            assert!(!eats(&preflight, 
                &stroke(VK_1, Some('1'), 0),
                InputMode::Chinese,
                false,
                false
            ));
        }

        #[test]
        fn default_mappings_keep_the_common_paths() {
            let config = yivacy_host::RuntimeConfig::default();
            let preflight = preflight_from(yivacy_host::key_mappings::build_key_mappings(
                &config.toggle_input_shortcuts,
                &config.paging_shortcuts,
            ));
            let chinese = InputMode::Chinese;

            assert!(eats(&preflight, &stroke(VK_A, Some('a'), 0), chinese, false, false));
            assert!(!eats(&preflight, &stroke(VK_A, Some('a'), 0), InputMode::English, false, false));
            assert!(!eats(&preflight, &stroke(VK_1, Some('1'), 0), chinese, false, false));
            assert!(eats(&preflight, &stroke(VK_1, Some('1'), 0), chinese, true, false));
            assert!(!eats(&preflight, 
                &stroke(VK_A, Some('a'), KeyModifiers::CONTROL),
                chinese,
                false,
                false
            ));
            assert!(!eats(&preflight, &stroke(VK_SPACE, Some(' '), 0), chinese, false, false));
            assert!(eats(&preflight, &stroke(VK_SPACE, Some(' '), 0), chinese, true, false));
        }

        #[test]
        fn first_matching_rule_determines_consumption() {
            let preflight = preflight_from(vec![
                down(
                    pattern(VK_SPACE, 0, None, Some(InputMode::Chinese), None),
                    KeyOutput::Commit,
                ),
                down(
                    pattern(VK_SPACE, 0, None, Some(InputMode::Chinese), None),
                    KeyOutput::Consume,
                ),
            ]);
            // While idle, Commit passes through even if a later duplicate rule would Consume.
            assert!(!eats(&preflight, 
                &stroke(VK_SPACE, Some(' '), 0),
                InputMode::Chinese,
                false,
                false
            ));
        }
    };
    (language_bar) => {
        use super::super::{COM_TEST_LOCK, LIVE_COM_OBJECTS};
        use super::*;
        use std::sync::atomic::Ordering;
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::TextServices::{
            ITfCompartment, ITfCompartmentEventSink, ITfCompartment_Impl, ITfSource,
            ITfSource_Impl, TF_CONVERSIONMODE_ALPHANUMERIC,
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
            fn SetValue(
                &self,
                _tid: u32,
                pvarvalue: *const VARIANT,
            ) -> windows::core::Result<()> {
                if pvarvalue.is_null() {
                    return Err(E_POINTER.into());
                }
                // SAFETY: caller provides a valid `VARIANT` pointer per COM contract.
                let variant = unsafe { &*pvarvalue };
                let next = (variant.vt() == VT_I4)
                    .then(|| i32::try_from(variant).ok())
                    .flatten()
                    .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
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
                riid: *const GUID,
                punk: Ref<IUnknown>,
            ) -> windows::core::Result<u32> {
                if riid.is_null() || unsafe { *riid } != ITfCompartmentEventSink::IID {
                    return Err(E_NOINTERFACE.into());
                }
                if self.reject_advise {
                    return Err(E_FAIL.into());
                }
                self.sink.borrow_mut().replace(punk.ok()?.clone().cast()?);
                Ok(1)
            }

            fn UnadviseSink(&self, cookie: u32) -> windows::core::Result<()> {
                if cookie == 1 {
                    let old = self.sink.borrow_mut().take();
                    drop(old);
                    Ok(())
                } else {
                    Err(E_INVALIDARG.into())
                }
            }
        }

        #[test]
        fn polling_uses_live_handles_after_one_advise_fails() {
            let _lock = COM_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
            let [conversion_guid, open_guid] = LANGUAGE_BAR_COMPARTMENTS;
            let conversion: ITfCompartment = MockCompartment::new(conversion_guid, 0).into();
            let open: ITfCompartment = MockCompartment {
                reject_advise: true,
                ..MockCompartment::new(open_guid, 1)
            }.into();
            let mut watch = CompartmentWatch::new(LANGUAGE_BAR_COMPARTMENTS);
            watch.attach_compartments([Some(conversion.clone()), Some(open)], |_| {
                panic!("failed subscription group must unadvise its other sink");
            });
            assert!(!watch.is_event_driven());
            unsafe { conversion.SetValue(1, &variant_i4(1)) }.unwrap();
            assert_eq!(watch.value(0), Some(0));
            let [conversion_handle, _] = watch.compartments();
            assert_eq!(conversion_handle.as_ref().and_then(compartment_value), Some(1));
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
                let conversion: ITfCompartment = MockCompartment::new(
                    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
                    TF_CONVERSIONMODE_NATIVE as i32,
                )
                .into();
                let open: ITfCompartment =
                    MockCompartment::new(GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, 1).into();

                state.reset(1, conversion.clone(), open, Weak::new());
                assert!(state.is_event_driven());
                assert_eq!(state.mode(), InputMode::Chinese);
                assert!(state.input_open());
                let gen0 = state.generation();

                state.toggle().unwrap();
                assert_eq!(state.mode(), InputMode::English);
                assert_eq!(
                    compartment_value(&conversion),
                    Some(TF_CONVERSIONMODE_ALPHANUMERIC as i32)
                );
                let gen1 = state.generation();
                assert!(gen1 > gen0);

                state.toggle().unwrap();
                assert_eq!(state.mode(), InputMode::Chinese);
                assert_eq!(
                    compartment_value(&conversion),
                    Some(TF_CONVERSIONMODE_NATIVE as i32)
                );
                assert!(state.generation() > gen1);

                // Non-NATIVE conversion bits such as FULLSHAPE are preserved on toggle.
                let fullshape = windows::Win32::UI::TextServices::TF_CONVERSIONMODE_FULLSHAPE as i32;
                let set_fullshape = variant_i4(TF_CONVERSIONMODE_NATIVE as i32 | fullshape);
                unsafe { conversion.SetValue(1, &set_fullshape) }.unwrap();
                state.toggle().unwrap();
                assert_eq!(
                    compartment_value(&conversion),
                    Some(TF_CONVERSIONMODE_ALPHANUMERIC as i32 | fullshape)
                );
                state.toggle().unwrap();
                assert_eq!(
                    compartment_value(&conversion),
                    Some(TF_CONVERSIONMODE_NATIVE as i32 | fullshape)
                );

                let button: windows::Win32::UI::TextServices::ITfLangBarItemButton =
                    LanguageBarItem {
                        state: Rc::clone(&state),
                        _lifetime: ObjectLifetime::new(),
                    }
                    .into();
                let item: windows::Win32::UI::TextServices::ITfLangBarItem = button.into();
                let mut info = TF_LANGBARITEMINFO::default();
                unsafe { item.GetInfo(&mut info) }.unwrap();
                assert_eq!(info.dwStyle, TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_SHOWNINTRAY);
                assert_eq!(unsafe { item.GetStatus() }.unwrap(), 0);
                state.toggle().unwrap();
                assert_eq!(unsafe { item.GetStatus() }.unwrap(), 0);
                state.toggle().unwrap();

                assert!(select_ico_frame(ICON_ZH_BYTES, 16).is_some());
                assert!(select_ico_frame(ICON_EN_BYTES, 16).is_some());
                assert!(select_ico_frame(&[], 16).is_none());
                assert!(select_ico_frame(&[0, 0, 2, 0, 1, 0], 16).is_none());

                state.clear();
            }
            assert_eq!(LIVE_COM_OBJECTS.load(Ordering::SeqCst), before);
        }
    };
}

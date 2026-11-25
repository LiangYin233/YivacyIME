macro_rules! yivacy_tests {
    (registration) => {
        use super::*;

        #[test]
        fn guid_registry_formatting_uses_uppercase_braced_layout() {
            let formatted = guid_registry_text(&CLSID_YIVACY_IME);
            assert_eq!(formatted, "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}");
        }
    };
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
                }
            }
            assert_eq!(LIVE_COM_OBJECTS.load(Ordering::SeqCst), before);
        }
    };
    (key_routing) => {
        use super::*;
        use windows::Win32::Foundation::{LPARAM, WPARAM};

        #[test]
        fn normalize_key_extracts_vk_scan_extended_phase_and_repeat() {
            let key_a_down = LPARAM(((0x1Eu32 << 16) | (1u32 << 30)) as isize);
            let (stroke, phase) = normalize_key(WPARAM(0x41), key_a_down);
            assert_eq!(phase, KeyEventPhase::Down);
            assert_eq!(stroke.virtual_key, 0x41);
            assert_eq!(stroke.scan_code, 0x1e);
            assert!(!stroke.extended);
            assert!(stroke.repeat);

            let ext_up = LPARAM(((0x4du32 << 16) | (1u32 << 24) | (1u32 << 31)) as isize);
            let (up_stroke, up_phase) = normalize_key(WPARAM(0x27), ext_up);
            assert_eq!(up_phase, KeyEventPhase::Up);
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
            let (stroke, _) = normalize_key(WPARAM(0xA0), shift_down);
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
    (candidate_refresh) => {
        use super::*;

        #[test]
        fn refresh_scheduler_coalesces_single_flight_and_mailbox_tracks_cancellation() {
            let mut sched = CandidateRefresh::default();
            assert!(!sched.pending());
            sched.schedule();
            let first = sched.start().unwrap();
            assert_eq!(sched.running(), Some(first));
            sched.schedule();
            // Cannot start second concurrent refresh until first completes.
            assert_eq!(sched.start(), None);
            assert!(sched.complete(first));
            assert!(!sched.complete(first));
            let second = sched.start().unwrap();
            assert!(sched.matches(second));
            sched.cancel();
            assert!(!sched.pending());

            let coord = CandidateRefreshCoordinator::default();
            let mut s = CandidateRefresh::default();
            s.schedule();
            let target_id = s.start().unwrap();
            coord.set_scheduler(s);
            assert_eq!(coord.scheduler().running(), Some(target_id));

            let token = Arc::new(AtomicBool::new(false));
            coord.set_cancellation(Some(Arc::clone(&token)));
            assert!(coord.cancellation().is_some());

            CandidateRefreshCoordinator::publish_test_completion(coord.mailbox(), 1, target_id);
            coord.push_test_completion(2, 99);
            let popped = coord.pop_current_for_test().unwrap();
            assert_eq!(popped.key, 1);
            assert_eq!(popped.id(), target_id);
            coord.clear_mailbox_for_test();
            assert!(coord.pop_current_for_test().is_none());
        }

        #[test]
        fn pop_current_delivers_preview_before_terminal_completion_when_both_are_queued() {
            let coord = CandidateRefreshCoordinator::default();
            let mut sched = CandidateRefresh::default();
            sched.schedule();
            let id = sched.start().unwrap();
            coord.set_scheduler(sched);

            {
                let mut mailbox = coord.mailbox().lock().unwrap();
                mailbox.completions.push_back(RefreshCompletion::for_test(1, id, false));
                mailbox.completions.push_back(RefreshCompletion::for_test(1, id, true));
            }

            let first = coord.pop_current_for_test().expect("preview must not be dropped");
            assert!(!first.finished);
            assert_eq!(first.id(), id);

            let second = coord.pop_current_for_test().expect("terminal completion follows preview");
            assert!(second.finished);
            assert_eq!(second.id(), id);
            assert!(coord.pop_current_for_test().is_none());
        }
    };
    (candidate_navigation) => {
        use super::*;

        fn nav_snapshot(generation: u64, count: u32) -> Arc<CandidateSnapshot> {
            Arc::new(CandidateSnapshot {
                revision: generation,
                generation,
                selected_id: Some(1),
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: (1..=count)
                    .map(|id| yivacy_ipc::CandidateItem {
                        id,
                        text: format!("候{id}"),
                        annotation: None,
                    })
                    .collect(),
            })
        }

        #[test]
        fn accept_custom_viewport_rejects_stale_generation_and_invalid_page_bounds() {
            let mut nav = CandidateNavigationState::default();
            nav.update(nav_snapshot(2, 4));
            let initial_pages = nav.page_starts().to_vec();
            let initial_selection = nav.selection();

            // Stale generation (even with navigation_id = 0 and valid bounds) must be rejected.
            assert!(!nav.accept_custom_viewport(CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 0,
                page_index: 1,
                generation: 1,
                selected_index: Some(0),
            }));
            assert_eq!(nav.page_starts(), initial_pages);
            assert_eq!(nav.selection(), initial_selection);

            // Out-of-bounds page_index or selected_index on the current generation must be rejected.
            assert!(!nav.accept_custom_viewport(CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 0,
                page_index: 2,
                generation: 2,
                selected_index: Some(0),
            }));
            assert!(!nav.accept_custom_viewport(CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 0,
                page_index: 0,
                generation: 2,
                selected_index: Some(2),
            }));
            assert_eq!(nav.page_starts(), initial_pages);

            // Matching generation with valid page bounds is accepted.
            assert!(nav.accept_custom_viewport(CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 0,
                page_index: 0,
                generation: 2,
                selected_index: Some(1),
            }));
            assert_eq!(nav.page_starts(), &[0, 2]);
            assert_eq!(nav.selection(), Some(1));
        }

        #[test]
        fn state_updates_and_appends_reuse_shared_base_snapshot_without_cow_cloning() {
            let base = nav_snapshot(5, 2);
            let mut nav = CandidateNavigationState::default();
            nav.update(Arc::clone(&base));

            nav.set_visible(false);
            assert!(!nav.visible());
            assert!(nav.update_anchor(ScreenRect {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4,
            }));
            assert!(nav.update_state(CandidateStateUpdate {
                visible: true,
                selectable: true,
                anchor: ScreenRect {
                    left: 5,
                    top: 6,
                    right: 7,
                    bottom: 8,
                },
            }));
            let extra: Arc<[CandidateItem]> = Arc::from([CandidateItem {
                id: 3,
                text: "候3".into(),
                annotation: None,
            }]);
            nav.append(extra);
            assert_eq!(nav.count(), 3);
            assert_eq!(nav.candidate_text(2), Some("候3"));
            assert!(nav.contains_candidate(3));

            let custom = nav.custom_snapshot(true);
            assert!(Arc::ptr_eq(&custom.base, &base));
            assert_eq!(custom.extra_candidates.len(), 1);
            assert_eq!(custom.state.anchor.left, 5);
        }
    };
    (candidate_presenter) => {
        use super::*;

        #[test]
        fn presenter_follows_candidate_navigation_fixture_and_tracks_visibility() {
            let raw = include_str!("../../../../tests/fixtures/candidate-navigation.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
            let snapshot: CandidateSnapshot = serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let candidate_ids: Vec<u32> = snapshot.candidates.iter().map(|item| item.id).collect();
            let initial: CandidateViewport = serde_json::from_value(doc["initial"].clone()).unwrap();

            let presenter = CandidatePresenter::new();
            assert!(!presenter.is_visible());
            assert!(presenter.present(CandidatePresentation::Replace(Arc::new(snapshot))));
            assert!(presenter.is_visible());

            presenter.apply_viewport_for_test(initial.clone(), true);
            for step in doc["steps"].as_array().unwrap() {
                let intent: CandidateIntent = serde_json::from_value(step["intent"].clone()).unwrap();
                let expected: CandidateViewport = serde_json::from_value(step["expected"].clone()).unwrap();
                let page_start = expected.page_starts[expected.page_index as usize] as usize;
                let expected_id = expected
                    .selected_index
                    .map(|index| candidate_ids[page_start + index as usize]);
                let (nav_id, selected_id) = presenter
                    .project_custom_navigation_for_test(intent.nav)
                    .expect("navigation projects inside snapshot bounds");
                assert_eq!(nav_id, intent.navigation_id);
                assert_eq!(selected_id, expected_id);
            }

            presenter.set_visible_for_test(false);
            assert!(!presenter.is_visible());
        }

        #[test]
        fn key_context_projects_the_measured_page_span_and_relative_highlight() {
            let candidate = |id: u32| yivacy_ipc::CandidateItem {
                id,
                text: format!("候{id}"),
                annotation: None,
            };
            let snapshot = CandidateSnapshot {
                revision: 1,
                generation: 7,
                selected_id: Some(103),
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: (101..=110).map(candidate).collect(),
            };
            let session = SessionMeta {
                text: crate::windows_tsf::TextEdit {
                    composing: true,
                    preedit: "n".into(),
                    cursor_utf16: 1,
                    commit: None,
                    end_composition: false,
                    teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                },
                candidates_selectable: true,
                generation: 7,
            };

            let presenter = CandidatePresenter::new();
            assert!(presenter.present(CandidatePresentation::Replace(Arc::new(snapshot))));
            let context = presenter
                .key_context(Some(&session))
                .expect("first page context");
            assert_eq!(context.generation, 7);
            assert_eq!(context.page_start, 0);
            assert_eq!(context.page_len, 7);
            assert_eq!(context.selected_index, Some(2));

            presenter.navigate(CandidateNav::Page { delta: 1 }, true);
            let context = presenter
                .key_context(Some(&session))
                .expect("second page context");
            assert_eq!(context.page_start, 7);
            assert_eq!(context.page_len, 3);
            assert_eq!(context.selected_index, None);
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
    (mod) => {
        use super::composition::EndSessionDisposition;
        use super::*;
        use windows::Win32::Foundation::{LPARAM, WPARAM};

        #[test]
        fn shared_state_tracks_teardown_and_focus_cleanup() {
            let state = SharedState::new("tsf-mod-test".into());
            assert!(!state.presenter.is_visible());
            assert_eq!(state.mode.input_open(), true);
            state.presenter.set_visible_for_test(true);
            state.presenter.on_document_focus(false);
            assert!(!state.presenter.is_visible());

            let shift_lparam = LPARAM((0x2au32 << 16) as isize);
            let shift_id = key_identity(WPARAM(0x10), shift_lparam);
            let a_id = key_identity(WPARAM(0x41), LPARAM((0x1eu32 << 16) as isize));

            state.tap_release.set(Some(TapRelease {
                identity: shift_id,
                chorded: false,
            }));
            state.mark_tap_chorded(a_id, false);
            assert!(state.awaits_release(WPARAM(0x10), shift_lparam));
            assert_eq!(
                state.take_awaited_release(WPARAM(0x10), shift_lparam),
                Some(TapRelease {
                    identity: shift_id,
                    chorded: true,
                })
            );
            assert!(!state.awaits_release(WPARAM(0x10), shift_lparam));

            state.tap_release.set(Some(TapRelease {
                identity: shift_id,
                chorded: false,
            }));
            state.prepared_key.set(Some(PreparedKey {
                identity: a_id,
                context_key: 0x1234,
                stroke: None,
            }));
            state.presenter.set_visible_for_test(true);
            state.end_session(Some(0x1234), EndSessionDisposition::TeardownCached, true, "stale");
            assert!(state.tap_release.get().is_some());
            assert!(state.prepared_key.get().is_some());
            assert!(state.presenter.is_visible());

            state.end_session(None, EndSessionDisposition::TeardownCached, false, "test");
            assert!(state.tap_release.get().is_none());
            assert!(state.prepared_key.get().is_none());
            assert!(!state.presenter.is_visible());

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

            let mut active = SessionView {
                composing: true,
                preedit: String::new(),
                cursor_utf16: 0,
                commit: None,
                end_composition: false,
                teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                candidates_selectable: true,
                generation: 0,
                candidate_update: yivacy_ipc::engine::CandidateUpdateKind::Replace,
                candidates: vec![yivacy_ipc::CandidateItem {
                    id: 7,
                    text: "你".into(),
                    annotation: None,
                }],
            };
            let anchor = yivacy_ipc::ScreenRect {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            };
            let snap = candidate_snapshot_from(&mut active, anchor);
            assert!(snap.visible);
            assert!(snap.selectable);
            assert_eq!(snap.anchor, anchor);
            assert_eq!(snap.candidates.len(), 1);

            let slot = Rc::new(RefCell::new(CompositionSlot::default()));
            assert!(!state.should_run_async_edit(0x1234, &slot, 0, false));
            assert!(state.should_run_async_edit(0x1234, &slot, 0, true));
            slot.borrow_mut().generation = 1;
            assert!(!state.should_run_async_edit(0x1234, &slot, 0, true));
            assert!(state.should_run_async_edit(0x1234, &slot, 1, true));

            let key_stroke = |vk: u16, modifiers: u16| yivacy_ipc::engine::KeyStrokeView {
                virtual_key: vk,
                modifiers: yivacy_ipc::engine::KeyModifiers(modifiers),
                ..Default::default()
            };
            state.note_unclaimed_key_down(&key_stroke(yivacy_ipc::engine::key_codes::VK_3, 0), false);
            assert!(state.last_key_was_digit.get());
            // Modifier keys leave `last_key_was_digit` intact (e.g. Shift before `:`).
            state.note_unclaimed_key_down(
                &key_stroke(
                    yivacy_ipc::engine::key_codes::VK_SHIFT,
                    yivacy_ipc::engine::KeyModifiers::SHIFT,
                ),
                false,
            );
            assert!(state.last_key_was_digit.get());
            // Numpad digits while idle also arm `last_key_was_digit`; composing/non-digit/teardown clears it.
            state.note_unclaimed_key_down(
                &key_stroke(yivacy_ipc::engine::key_codes::VK_NUMPAD7, 0),
                false,
            );
            assert!(state.last_key_was_digit.get());
            state.note_unclaimed_key_down(&key_stroke(yivacy_ipc::engine::key_codes::VK_A, 0), false);
            assert!(!state.last_key_was_digit.get());
            state.note_unclaimed_key_down(&key_stroke(yivacy_ipc::engine::key_codes::VK_3, 0), true);
            assert!(!state.last_key_was_digit.get());
            state.note_unclaimed_key_down(&key_stroke(yivacy_ipc::engine::key_codes::VK_3, 0), false);
            assert!(state.last_key_was_digit.get());
            state.end_session(None, EndSessionDisposition::TeardownCached, false, "reset");
            assert!(!state.last_key_was_digit.get());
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
                let _guard = OwnEditGuard::enter(&slot, true);
                assert!(slot.borrow().in_own_edit);
            }
            assert!(!slot.borrow().in_own_edit);
        }
    };
    (key_preflight) => {
        use super::*;
        use yivacy_ipc::engine::{
            KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
        };
        use yivacy_ipc::engine::key_codes::{
            VK_0, VK_1, VK_A, VK_BACK, VK_OEM_COMMA, VK_RETURN, VK_SHIFT, VK_SPACE,
        };

        fn preflight_from(mappings: Vec<KeyMapping>) -> KeyPreflight {
            KeyPreflight::new(Arc::from(
                mappings
                    .iter()
                    .map(KeyMapping::preflight_rule)
                    .collect::<Vec<_>>(),
            ))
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
        ) -> KeyStrokeView {
            KeyStrokeView {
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

            assert!(preflight.eats(&stroke(VK_A, Some('a'), 0), chinese, false, false));
            // Shift produces an uppercase scalar and only composing rules match it.
            assert!(!preflight.eats(
                &stroke(VK_A, Some('A'), KeyModifiers::SHIFT),
                chinese,
                false,
                false
            ));
            // Caps Lock is a pass-through uppercase scalar outside a composition.
            assert!(!preflight.eats(&stroke(VK_A, Some('A'), 0), chinese, false, false));
            assert!(preflight.eats(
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

            assert!(!preflight.eats(&stroke(VK_1, Some('1'), 0), chinese, false, false));
            assert!(!preflight.eats(&stroke(VK_0, Some('0'), 0), chinese, false, false));
            assert!(preflight.eats(&stroke(VK_1, Some('1'), 0), chinese, true, false));
            assert!(preflight.eats(&stroke(VK_0, Some('0'), 0), chinese, true, false));
        }

        #[test]
        fn english_mode_and_command_modifiers_pass_through() {
            let preflight = preflight_from(letters());
            let stroke_a = stroke(VK_A, Some('a'), 0);

            assert!(!preflight.eats(&stroke_a, InputMode::English, false, false));
            assert!(!preflight.eats(
                &stroke(VK_A, Some('a'), KeyModifiers::CONTROL),
                InputMode::Chinese,
                false,
                false
            ));
            assert!(!preflight.eats(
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

            assert!(preflight.eats(&stroke(VK_OEM_COMMA, Some(','), 0), chinese, false, false));
            assert!(!preflight.eats(&stroke(VK_BACK, None, 0), chinese, false, false));
            assert!(preflight.eats(&stroke(VK_BACK, None, 0), chinese, true, false));
            assert!(!preflight.eats(&stroke(VK_SPACE, Some(' '), 0), chinese, false, false));
            assert!(preflight.eats(&stroke(VK_SPACE, Some(' '), 0), chinese, true, false));
            assert!(!preflight.eats(&stroke(VK_RETURN, None, 0), chinese, false, false));
            assert!(preflight.eats(&stroke(VK_RETURN, None, 0), chinese, true, false));
        }

        #[test]
        fn tap_mappings_stay_claimed_and_extension_mode_claims_every_key() {
            let preflight = preflight_from(vec![mapping(
                pattern(VK_SHIFT, KeyModifiers::SHIFT, None, None, None),
                KeyMappingTrigger::Tap,
                KeyOutput::ToggleInputMode,
            )]);

            assert!(preflight.eats(
                &stroke(VK_SHIFT, None, KeyModifiers::SHIFT),
                InputMode::Chinese,
                false,
                false
            ));
            // An unmapped key still reaches the engine to cancel an extension mode.
            assert!(preflight.eats(&stroke(VK_A, Some('a'), 0), InputMode::Chinese, false, true));
        }

        #[test]
        fn explicit_passthrough_outputs_are_claimed_only_while_composing() {
            let preflight = preflight_from(vec![down(
                pattern(VK_1, 0, None, Some(InputMode::Chinese), Some(true)),
                KeyOutput::PassThrough,
            )]);
            // Composing claims the key so the engine commits the raw input
            // before releasing it to the host.
            assert!(preflight.eats(
                &stroke(VK_1, Some('1'), 0),
                InputMode::Chinese,
                true,
                false
            ));
            assert!(!preflight.eats(
                &stroke(VK_1, Some('1'), 0),
                InputMode::Chinese,
                false,
                false
            ));
        }

        #[test]
        fn default_mappings_keep_the_common_paths() {
            let preflight = preflight_from(yivacy_host::RuntimeConfig::default().key_mappings);
            let chinese = InputMode::Chinese;

            assert!(preflight.eats(&stroke(VK_A, Some('a'), 0), chinese, false, false));
            assert!(!preflight.eats(&stroke(VK_A, Some('a'), 0), InputMode::English, false, false));
            assert!(!preflight.eats(&stroke(VK_1, Some('1'), 0), chinese, false, false));
            assert!(preflight.eats(&stroke(VK_1, Some('1'), 0), chinese, true, false));
            assert!(!preflight.eats(
                &stroke(VK_A, Some('a'), KeyModifiers::CONTROL),
                chinese,
                false,
                false
            ));
            assert!(!preflight.eats(&stroke(VK_SPACE, Some(' '), 0), chinese, false, false));
            assert!(preflight.eats(&stroke(VK_SPACE, Some(' '), 0), chinese, true, false));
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
            assert!(!preflight.eats(
                &stroke(VK_SPACE, Some(' '), 0),
                InputMode::Chinese,
                false,
                false
            ));
        }
    };
}

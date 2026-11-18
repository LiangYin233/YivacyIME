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
            assert_eq!(coord.running_id(), Some(target_id));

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
    };
    (candidate_presenter) => {
        use super::*;

        #[test]
        fn presenter_follows_candidate_navigation_fixture_and_tracks_visibility() {
            let raw = include_str!("../../../../tests/fixtures/candidate-navigation.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
            let snapshot: CandidateSnapshot = serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let initial: CandidateViewport = serde_json::from_value(doc["initial"].clone()).unwrap();

            let presenter = CandidatePresenter::new();
            assert!(!presenter.is_visible());
            assert!(presenter.present(CandidatePresentation::Snapshot(snapshot)));
            assert!(presenter.is_visible());

            presenter.apply_viewport_for_test(initial.clone(), true);
            for step in doc["steps"].as_array().unwrap() {
                let intent: CandidateIntent = serde_json::from_value(step["intent"].clone()).unwrap();
                let expected: CandidateViewport = serde_json::from_value(step["expected"].clone()).unwrap();
                let (nav_id, selected_id) = presenter
                    .project_custom_navigation_for_test(intent.nav)
                    .expect("navigation projects inside snapshot bounds");
                assert_eq!(nav_id, intent.navigation_id);
                assert_eq!(selected_id, expected.selected_id);
            }

            presenter.set_visible_for_test(false);
            assert!(!presenter.is_visible());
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
        use super::*;

        #[test]
        fn shared_state_tracks_teardown_and_focus_cleanup() {
            let state = SharedState::new("tsf-mod-test".into());
            assert!(!state.presenter.is_visible());
            assert_eq!(state.mode.input_open(), true);
            state.presenter.set_visible_for_test(true);
            state.presenter.on_document_focus(false);
            assert!(!state.presenter.is_visible());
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
}

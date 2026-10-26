macro_rules! yivacy_tests {
    (display_attributes) => {
        use super::*;

        fn provider() -> ITfDisplayAttributeProvider {
            TextService {
                state: SharedState::new("display-attribute-lifetime".to_owned()),
                notifier: RefCell::new(None),
                _lifetime: ObjectLifetime::new(),
            }
            .into()
        }

        #[test]
        fn display_attribute_com_objects_keep_the_dll_loaded_independently() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            assert_eq!(DllCanUnloadNow(), S_OK);

            let owner = provider();
            let enumerator = unsafe { owner.EnumDisplayAttributeInfo() }.unwrap();
            drop(owner);
            assert_eq!(DllCanUnloadNow(), S_FALSE);

            let clone = unsafe { enumerator.Clone() }.unwrap();
            drop(enumerator);
            assert_eq!(DllCanUnloadNow(), S_FALSE);

            let mut values = [None];
            let mut fetched = 0;
            unsafe {
                clone.Next(&mut values, &mut fetched).unwrap();
            }
            assert_eq!(fetched, 1);
            let info = values[0].take().unwrap();
            drop(clone);
            assert_eq!(DllCanUnloadNow(), S_FALSE);
            assert_eq!(unsafe { info.GetGUID() }.unwrap(), GUID_YIVACY_COMPOSITION_ATTRIBUTE);
            drop(info);
            assert_eq!(DllCanUnloadNow(), S_OK);

            let owner = provider();
            let direct_info =
                unsafe { owner.GetDisplayAttributeInfo(&GUID_YIVACY_COMPOSITION_ATTRIBUTE) }
                    .unwrap();
            drop(owner);
            assert_eq!(DllCanUnloadNow(), S_FALSE);
            drop(direct_info);
            assert_eq!(DllCanUnloadNow(), S_OK);
        }
    };
    (service_interfaces) => {
        use super::*;

        #[test]
        fn all_virtual_keys_preserve_both_edges_with_distinct_identities() {
            let keys: Vec<_> = all_preserved_keys().collect();
            assert_eq!(keys.len(), 255 * 2);
            for (index, key) in keys.iter().enumerate() {
                assert_eq!(usize::from(key.virtual_key), index / 2 + 1);
                assert!(!keys[..index].iter().any(|prior| prior.guid() == key.guid()));
                let flags = key.key().uModifiers;
                assert_eq!(flags & TF_MOD_IGNORE_ALL_MODIFIER, TF_MOD_IGNORE_ALL_MODIFIER);
                assert_eq!(flags & TF_MOD_ON_KEYUP != 0, key.phase == KeyEventPhase::Up);
            }
        }

        #[test]
        fn preserved_keys_retain_native_sides_extended_bits_and_edges() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let state = SharedState::new("preserved-native-keys".to_owned());
            state.preserved_keys.borrow_mut().extend(all_preserved_keys());
            let trace: ITfKeyTraceEventSink = TextService {
                _lifetime: ObjectLifetime::new(),
                state: state.clone(),
                notifier: RefCell::new(None),
            }.into();
            for (virtual_key, bits, scan_code, extended, repeat, phase) in [
                (0x10, 0x002a0001u32, 0x2a, false, false, KeyEventPhase::Down),
                (0x10, 0x00360001, 0x36, false, false, KeyEventPhase::Down),
                (0x11, 0x001d0001, 0x1d, false, false, KeyEventPhase::Down),
                (0x11, 0x011d0001, 0x1d, true, false, KeyEventPhase::Down),
                (0x12, 0x00380001, 0x38, false, false, KeyEventPhase::Down),
                (0x12, 0x01380001, 0x38, true, false, KeyEventPhase::Down),
                (0x0d, 0x001c0001, 0x1c, false, false, KeyEventPhase::Down),
                (0x0d, 0x011c0001, 0x1c, true, false, KeyEventPhase::Down),
                (0x20, 0x40390001, 0x39, false, true, KeyEventPhase::Down),
                (0x10, 0xc0360001, 0x36, false, false, KeyEventPhase::Up),
                (0x0d, 0xc11c0001, 0x1c, true, false, KeyEventPhase::Up),
            ] {
                let key = PreservedKey { virtual_key, phase };
                assert!(state.take_preserved_key(&key.guid()).is_none());
                unsafe {
                    match phase {
                        KeyEventPhase::Down => trace.OnKeyTraceDown(WPARAM(usize::from(virtual_key)), LPARAM(bits as isize)),
                        KeyEventPhase::Up => trace.OnKeyTraceUp(WPARAM(usize::from(virtual_key)), LPARAM(bits as isize)),
                    }.unwrap();
                }
                assert!(state.take_preserved_key(&GUID_YIVACY_PINYIN_PROFILE).is_none());
                let (wparam, lparam) = state.take_preserved_key(&key.guid()).unwrap();
                let event = normalize_key(wparam, lparam);
                assert_eq!(
                    (event.virtual_key, event.scan_code, event.extended, event.repeat, event.phase),
                    (virtual_key, scan_code, extended, repeat, phase)
                );
                assert!(state.take_preserved_key(&key.guid()).is_none());
            }
        }

        #[test]
        fn key_traces_are_discarded_by_native_callbacks_and_focus_loss() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let state = SharedState::new("preserved-native-focus".to_owned());
            state.preserved_keys.borrow_mut().extend(all_preserved_keys());
            let trace: ITfKeyTraceEventSink = TextService {
                _lifetime: ObjectLifetime::new(),
                state: state.clone(),
                notifier: RefCell::new(None),
            }.into();
            let key = PreservedKey { virtual_key: 0x10, phase: KeyEventPhase::Down };
            let keys: ITfKeyEventSink = trace.cast().unwrap();
            unsafe {
                trace.OnKeyTraceDown(WPARAM(0x10), LPARAM(0x00360001)).unwrap();
                assert!(!keys.OnKeyDown(None, WPARAM(0x10), LPARAM(0x00360001)).unwrap().as_bool());
                assert!(state.take_preserved_key(&key.guid()).is_none());
                trace.OnKeyTraceDown(WPARAM(0x10), LPARAM(0x00360001)).unwrap();
            }
            state.on_service_focus_lost();
            assert!(state.take_preserved_key(&key.guid()).is_none());
        }
    };
    (candidate_ui) => {
        use super::*;
        use windows::Win32::UI::TextServices::{
            IEnumTfUIElements, ITfCandidateListUIElement, ITfUIElement, ITfUIElementMgr_Impl,
        };
        use yivacy_ipc::CandidateItem;

        fn state() -> Rc<SharedState> {
            SharedState::new("uielement-test".into())
        }

        #[implement(ITfUIElementMgr)]
        struct Host {
            draw: bool,
            element: RefCell<Option<ITfUIElement>>,
            events: Rc<RefCell<Vec<&'static str>>>,
        }

        impl ITfUIElementMgr_Impl for Host_Impl {
            fn BeginUIElement(
                &self,
                element: Ref<ITfUIElement>,
                show: *mut windows::core::BOOL,
                id: *mut u32,
            ) -> windows::core::Result<()> {
                let element = element.ok()?.clone();
                let list: ITfCandidateListUIElement = element.cast()?;
                assert_eq!(unsafe { list.GetCount()? }, 16);
                self.element.replace(Some(element));
                self.events.borrow_mut().push("begin");
                unsafe {
                    *show = (!self.draw).into();
                    *id = 42;
                }
                Ok(())
            }
            fn UpdateUIElement(&self, _: u32) -> windows::core::Result<()> {
                self.events.borrow_mut().push("update");
                Ok(())
            }
            fn EndUIElement(&self, _: u32) -> windows::core::Result<()> {
                self.events.borrow_mut().push("end");
                self.element.borrow_mut().take();
                Ok(())
            }
            fn GetUIElement(&self, _: u32) -> windows::core::Result<ITfUIElement> {
                self.element.borrow().clone().ok_or_else(|| E_FAIL.into())
            }
            fn EnumUIElements(&self) -> windows::core::Result<IEnumTfUIElements> {
                Err(E_FAIL.into())
            }
        }

        #[test]
        fn host_negotiates_queries_selects_and_releases_the_candidate_element() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            for draw in [true, false] {
                let owner = state();
                *owner.candidate_ui.model.borrow_mut() = model();
                let events = Rc::new(RefCell::new(Vec::new()));
                let manager: ITfUIElementMgr = Host {
                    draw,
                    element: RefCell::new(None),
                    events: events.clone(),
                }
                .into();
                owner.begin_candidate_ui(manager.clone());
                assert_eq!(owner.custom_candidate_ui(), !draw);
                let element = unsafe { manager.GetUIElement(42).unwrap() };
                let behavior: ITfCandidateListUIElementBehavior = element.cast().unwrap();
                let list: ITfCandidateListUIElement = element.cast().unwrap();
                assert_eq!(unsafe { list.GetUpdatedFlags().unwrap() }, UPDATED);
                let mut selection = u32::MAX;
                let result = unsafe {
                    (Interface::vtable(&list).GetSelection)(Interface::as_raw(&list), &mut selection)
                };
                assert_eq!(result, S_FALSE);
                assert_eq!(selection, u32::MAX);
                unsafe {
                    element.Show(false).unwrap();
                    assert!(!element.IsShown().unwrap().as_bool());
                    list.SetPageIndex(&[0, 4, 10]).unwrap();
                    behavior.SetSelection(8).unwrap();
                    assert_eq!(list.GetSelection().unwrap(), 8);
                    assert_eq!(list.GetString(8).unwrap().to_string(), "candidate 8");
                    assert_eq!(list.GetCurrentPage().unwrap(), 1);
                    let mut pages = [0; 3];
                    let mut count = 0;
                    list.GetPageIndex(&mut pages, &mut count).unwrap();
                    assert_eq!(pages, [0, 4, 10]);
                    assert_eq!(count, 3);
                    behavior.Finalize().unwrap();
                }
                assert!(matches!(
                    owner.candidate_ui.actions.borrow().front(),
                    Some((_, CandidateAction::Select { candidate_id: 108 }))
                ));
                owner.candidate_ui.actions.borrow_mut().clear();
                owner.candidate_ui.model.borrow_mut().snapshot.selectable = false;
                assert!(unsafe { behavior.Finalize() }.is_err());
                unsafe {
                    behavior.Abort().unwrap();
                }
                assert!(matches!(
                    owner.candidate_ui.actions.borrow().front(),
                    Some((_, CandidateAction::Cancel))
                ));
                owner.notify_candidate_ui(UPDATED);
                assert!(owner.navigate_host_candidates(CandidateNav::Move { delta: 1 }));
                unsafe {
                    assert_eq!(list.GetUpdatedFlags().unwrap() & TF_CLUIE_STRING, 0);
                    assert_eq!(list.GetSelection().unwrap(), 9);
                    let shown = owner.candidate_ui.model.borrow().custom_snapshot(true);
                    assert_eq!(shown.selected_id, Some(109));
                    assert!(shown.visible);
                    assert!(
                        !owner
                            .candidate_ui
                            .model
                            .borrow()
                            .custom_snapshot(false)
                            .visible
                    );
                    assert_eq!(list.GetCurrentPage().unwrap(), 1);
                    let mut pages = [0; 3];
                    let mut count = 0;
                    list.GetPageIndex(&mut pages, &mut count).unwrap();
                    assert_eq!(pages, [0, 4, 10]);
                }
                unsafe {
                    element.Show(true).unwrap();
                    assert!(owner.custom_candidate_ui());
                    assert!(list.SetPageIndex(&[0, 4, 10]).is_err());
                    element.Show(false).unwrap();
                    assert!(!owner.custom_candidate_ui());
                }
                owner.end_candidate_ui();
                owner.end_candidate_ui();
                assert!(unsafe { list.GetCount() }.is_err());
                assert!(unsafe { behavior.Finalize() }.is_err());
                assert!(owner.candidate_ui.actions.borrow().is_empty());
                assert_eq!(&*events.borrow(), &["begin", "update", "update", "end"]);
            }
        }

        fn model() -> CandidateModel {
            let mut model = CandidateModel::default();
            model.update(CandidateSnapshot {
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: (0..16)
                    .map(|index| CandidateItem {
                        id: 100 + index,
                        ordinal: index as u16 + 1,
                        text: format!("candidate {index}"),
                        annotation: None,
                    })
                    .collect(),
            });
            model
        }

        #[test]
        fn custom_viewport_requires_complete_pages_before_marking_the_ui_shown() {
            let owner = state();
            *owner.candidate_ui.model.borrow_mut() = model();
            let mut viewport = owner.candidate_ui.model.borrow().viewport();
            viewport.page_starts.clear();
            assert!(!owner.accept_custom_viewport(&viewport));
            assert!(!owner.candidate_ui.shown.get());
            assert_eq!(owner.candidate_ui.model.borrow().pages, [0, 7, 14]);
            viewport.page_starts = vec![0, 7, 14];
            viewport.visible_ids.reverse();
            assert!(!owner.accept_custom_viewport(&viewport));
            assert!(!owner.candidate_ui.shown.get());
            viewport.page_index = 2;
            viewport.visible_ids = vec![114, 115];
            viewport.selected_id = Some(115);
            assert!(owner.accept_custom_viewport(&viewport));
            assert!(owner.candidate_ui.shown.get());
            let model = owner.candidate_ui.model.borrow();
            assert_eq!((model.page, model.selection), (2, Some(15)));
        }

        #[test]
        fn snapshot_selection_restores_its_page() {
            let mut model = model();
            let mut snapshot = model.snapshot.clone();
            snapshot.selected_id = Some(115);
            model.update(snapshot);
            assert_eq!((model.page, model.selection), (2, Some(15)));
        }

        #[test]
        fn custom_snapshot_highlights_the_first_candidate_without_changing_host_selection() {
            let model = model();
            assert_eq!(model.selection, None);
            assert_eq!(model.custom_snapshot(true).selected_id, Some(100));
            assert_eq!(model.viewport().selected_id, None);
            assert_eq!(
                CandidateModel::default().custom_snapshot(true).selected_id,
                None
            );
        }

        #[test]
        fn host_pagination_uses_absolute_indices_and_stable_candidate_ids() {
            let mut model = model();
            assert_eq!(model.pages, [0, 7, 14]);
            model.set_pages(&[0, 3, 8]).unwrap();
            model.select(9).unwrap();
            let viewport = model.viewport();
            assert_eq!(viewport.page_index, 2);
            assert_eq!(viewport.selected_id, Some(109));
            assert_eq!(viewport.visible_ids, (108..116).collect::<Vec<_>>());
            assert_eq!(viewport.page_starts, [0, 3, 8]);
        }

        #[test]
        fn host_navigation_crosses_pages_and_clamps_at_list_boundaries() {
            let mut model = model();
            model.select(6).unwrap();
            model.navigate(CandidateNav::Move { delta: 1 });
            assert_eq!((model.page, model.selection), (1, Some(7)));
            model.navigate(CandidateNav::Page { delta: 1 });
            assert_eq!((model.page, model.selection), (2, None));
            model.navigate(CandidateNav::Move { delta: -1 });
            assert_eq!((model.page, model.selection), (1, Some(13)));
            model.select(15).unwrap();
            model.navigate(CandidateNav::Move { delta: 1 });
            assert_eq!(model.selection, Some(15));
        }

        #[test]
        fn custom_navigation_projects_the_measured_page_before_the_ui_ack() {
            let owner = state();
            *owner.candidate_ui.model.borrow_mut() = model();
            owner.candidate_ui.model.borrow_mut().set_pages(&[0, 2, 5, 12]).unwrap();
            owner.candidate_ui.model.borrow_mut().select(1).unwrap();
            let viewport = owner.project_candidate_navigation(CandidateNav::Move { delta: 1 }, 1);
            assert_eq!(viewport.page_index, 1);
            assert_eq!(viewport.selected_id, Some(owner.candidate_ui.model.borrow().snapshot.candidates[2].id));
            let viewport = owner.project_candidate_navigation(CandidateNav::Page { delta: 1 }, 2);
            assert_eq!(viewport.page_index, 2);
            assert_eq!(viewport.selected_id, Some(owner.candidate_ui.model.borrow().snapshot.candidates[5].id));
            let viewport = owner.project_candidate_navigation(CandidateNav::Move { delta: 1 }, 3);
            assert_eq!(viewport.selected_id, Some(owner.candidate_ui.model.borrow().snapshot.candidates[6].id));
        }

        #[test]
        fn host_rejects_invalid_pages_and_selection_without_changing_state() {
            let mut model = model();
            for pages in [&[][..], &[1][..], &[0, 0][..], &[0, 8, 4][..], &[0, 16][..]] {
                assert!(model.set_pages(pages).is_err());
                assert_eq!(model.pages, [0, 7, 14]);
            }
            assert!(model.select(16).is_err());
            assert_eq!(model.selection, None);
        }
    };
    (input_context) => {
        use super::*;
        use windows::Win32::System::Com::IEnumGUID;
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::TextServices::{
            ITfCompartment, ITfCompartmentMgr_Impl, ITfCompartment_Impl,
        };

        #[implement(ITfCompartment)]
        struct TestCompartment {
            value: Option<i32>,
        }

        impl ITfCompartment_Impl for TestCompartment_Impl {
            fn GetValue(&self) -> windows::core::Result<VARIANT> {
                Ok(self.value.map(VARIANT::from).unwrap_or_default())
            }
            fn SetValue(&self, _: u32, _: *const VARIANT) -> windows::core::Result<()> {
                Err(E_FAIL.into())
            }
        }

        #[implement(ITfCompartmentMgr)]
        struct TestCompartments {
            disabled: Option<i32>,
            empty: Option<i32>,
            missing_disabled: bool,
        }

        impl ITfCompartmentMgr_Impl for TestCompartments_Impl {
            fn GetCompartment(&self, guid: *const GUID) -> windows::core::Result<ITfCompartment> {
                let guid = unsafe { *guid };
                let value = if guid == GUID_COMPARTMENT_KEYBOARD_DISABLED {
                    if self.missing_disabled {
                        return Err(E_FAIL.into());
                    }
                    self.disabled
                } else if guid == GUID_COMPARTMENT_EMPTYCONTEXT {
                    self.empty
                } else {
                    return Err(E_FAIL.into());
                };
                Ok(TestCompartment { value }.into())
            }
            fn ClearCompartment(&self, _: u32, _: *const GUID) -> windows::core::Result<()> {
                Err(E_FAIL.into())
            }
            fn EnumCompartments(&self) -> windows::core::Result<IEnumGUID> {
                Err(E_FAIL.into())
            }
        }

        #[test]
        fn password_context_flags_are_independent_and_unset_values_allow_editors() {
            for (disabled, empty, missing_disabled, expected) in [
                (Some(1), Some(0), false, true),
                (Some(0), Some(1), false, true),
                (Some(-1), None, false, true),
                (Some(0), Some(0), false, false),
                (None, None, false, false),
                (None, Some(1), true, true),
                (None, None, true, false),
            ] {
                let manager: ITfCompartmentMgr = TestCompartments {
                    disabled,
                    empty,
                    missing_disabled,
                }
                .into();
                assert_eq!(compartments_disable_input(&manager), expected);
            }
        }
    };
    (edit_session) => {
        use super::preedit_cursor_offset;

        #[test]
        fn preedit_cursor_offset_uses_utf16_units_and_clamps_to_text() {
            let text = "a😀b".encode_utf16().collect::<Vec<_>>();
            assert_eq!(text.len(), 4);
            assert_eq!(preedit_cursor_offset(0, &text), 0);
            assert_eq!(preedit_cursor_offset(1, &text), 1);
            assert_eq!(preedit_cursor_offset(3, &text), 3);
            assert_eq!(preedit_cursor_offset(4, &text), 4);
            assert_eq!(preedit_cursor_offset(5, &text), 4);
        }
    };
    (windows_tsf) => {
        use super::candidate_refresh::{
            publish_refresh_completion, refresh_result_is_current, RefreshCompletion, RefreshTarget,
        };
        use super::edit_session::should_skip_edit_without_composition;
        use super::registration::guid_registry_text;
        use super::*;
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::{S_FALSE, S_OK};
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};

        fn pump_until(done: impl Fn() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() && Instant::now() < deadline {
                let mut message = MSG::default();
                // SAFETY: dispatch only messages obtained on the owning thread.
                if unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        DispatchMessageW(&message);
                    }
                } else {
                    std::thread::yield_now();
                }
            }
            assert!(done(), "the expected wake was not delivered");
        }

        #[test]
        fn a_nested_wake_is_reposted_after_the_outer_callback_returns() {
            let state = SharedState::new("refresh-test".into());
            let runs = Rc::new(Cell::new(0));
            let counter = Rc::clone(&runs);
            let notifier = ThreadNotifier::create(move || counter.set(counter.get() + 1)).unwrap();
            state.set_action_waker(Some(notifier.waker()));
            let outer = state.enter_callback();
            let inner = state.enter_callback();
            state.apply_woken_candidate_actions();
            drop(inner);
            assert!(state.busy.get());
            assert!(state.wake_pending.get());
            assert_eq!(runs.get(), 0);
            drop(outer);
            assert!(!state.busy.get());
            pump_until(|| runs.get() >= 1);
            assert_eq!(runs.get(), 1);
        }

        #[test]
        fn refresh_completion_uses_the_current_notifier_after_reactivation() {
            let state = SharedState::new("notifier-test".into());
            let old_runs = Rc::new(Cell::new(0));
            let old_counter = Rc::clone(&old_runs);
            let old = ThreadNotifier::create(move || old_counter.set(old_counter.get() + 1)).unwrap();
            state.set_action_waker(Some(old.waker()));
            state.set_action_waker(None);
            drop(old);
            let mailbox = Arc::clone(&state.refresh_mailbox);
            std::thread::spawn(move || {
                publish_refresh_completion(
                    &mailbox,
                    RefreshCompletion {
                        finished: true,
                        key: 1,
                        refresh: RefreshTarget {
                            id: 1,
                            preedit_utf16: vec![115],
                            cursor_utf16: 1,
                        },
                        result: None,
                    },
                )
            })
            .join()
            .unwrap();
            let runs = Rc::new(Cell::new(0));
            let counter = Rc::clone(&runs);
            let notifier = ThreadNotifier::create(move || counter.set(counter.get() + 1)).unwrap();
            state.set_action_waker(Some(notifier.waker()));
            pump_until(|| runs.get() >= 1);
            assert_eq!(runs.get(), 1);
            assert_eq!(old_runs.get(), 0);
            state.refresh_mailbox.lock().unwrap().completion.take();
            // A worker finishing after reactivation also wakes the new window.
            let mailbox = Arc::clone(&state.refresh_mailbox);
            std::thread::spawn(move || {
                publish_refresh_completion(
                    &mailbox,
                    RefreshCompletion {
                        finished: true,
                        key: 1,
                        refresh: RefreshTarget {
                            id: 2,
                            preedit_utf16: vec![115],
                            cursor_utf16: 1,
                        },
                        result: None,
                    },
                )
            })
            .join()
            .unwrap();
            pump_until(|| runs.get() >= 2);
            assert_eq!(runs.get(), 2);
            assert_eq!(old_runs.get(), 0);
        }

        #[test]
        fn a_detached_context_completion_releases_the_worker_for_the_latest_target() {
            let state = SharedState::new("refresh-test".into());
            let mut scheduler = CandidateRefresh::default();
            scheduler.schedule();
            let old = scheduler.start().unwrap();
            scheduler.cancel();
            scheduler.schedule();
            state.candidate_refresh.set(scheduler);
            state.refresh_mailbox.lock().unwrap().completion = Some(RefreshCompletion {
                        finished: true,
                key: 1,
                refresh: RefreshTarget {
                    id: old,
                    preedit_utf16: vec![115],
                    cursor_utf16: 1,
                },
                result: None,
            });
            state.apply_refresh_completion();
            let mut scheduler = state.candidate_refresh.get();
            assert_eq!(scheduler.running(), None);
            assert_eq!(scheduler.start(), Some(old + 1));
            state.candidate_refresh.set(scheduler);
            let token = Arc::new(AtomicBool::new(false));
            state.refresh_cancellation.replace(Some(Arc::clone(&token)));
            publish_refresh_completion(
                &state.refresh_mailbox,
                RefreshCompletion {
                        finished: true,
                    key: 1,
                    refresh: RefreshTarget {
                        id: old,
                        preedit_utf16: vec![115],
                        cursor_utf16: 1,
                    },
                    result: None,
                },
            );
            assert!(state.take_refresh_completion().is_none());
            assert_eq!(state.candidate_refresh.get().running(), Some(old + 1));
            assert!(Arc::ptr_eq(
                state.refresh_cancellation.borrow().as_ref().unwrap(),
                &token
            ));
        }

        #[test]
        fn clsid_and_profile_are_stable_and_empty_server_unloads() {
            let _guard = super::COM_TEST_LOCK.lock().unwrap();
            assert_eq!(CLSID_YIVACY_IME.data1, 0x81071ad1);
            assert_eq!(GUID_YIVACY_PINYIN_PROFILE.data1, 0xd2a68c89);
            assert_eq!(
                guid_registry_text(&CLSID_YIVACY_IME),
                "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
            );
            assert_eq!(DllCanUnloadNow(), S_OK);
            assert_ne!(DllCanUnloadNow(), S_FALSE);
        }

        #[test]
        fn language_bar_item_keeps_the_dll_loaded_until_its_last_reference_drops() {
            let _guard = super::COM_TEST_LOCK.lock().unwrap();
            assert_eq!(DllCanUnloadNow(), S_OK);

            let item: ITfLangBarItemButton = LanguageBarItem {
                state: Rc::new(LanguageBarState::default()),
                _lifetime: ObjectLifetime::new(),
            }
            .into();
            assert_eq!(DllCanUnloadNow(), S_FALSE);
            drop(item);
            assert_eq!(DllCanUnloadNow(), S_OK);
        }

        #[test]
        fn literal_focus_commit_does_not_recreate_a_host_terminated_composition() {
            assert!(should_skip_edit_without_composition(true, false));
            assert!(!should_skip_edit_without_composition(true, true));
            assert!(!should_skip_edit_without_composition(false, false));
        }

        #[test]
        fn late_refresh_results_are_rejected_after_new_input_or_composition_end() {
            let mut refresh_state = CandidateRefresh::default();
            refresh_state.schedule();
            let refresh = RefreshTarget {
                id: refresh_state.start().unwrap(),
                cursor_utf16: 3,
                preedit_utf16: "shu".encode_utf16().collect(),
            };
            let view = SessionView {
                composing: true,
                preedit_utf16: "shu".encode_utf16().collect(),
                cursor_utf16: 3,
                commit_utf16: None,
                end_composition: false,
                candidates_selectable: false,
                candidates: Vec::new(),
            };
            assert!(refresh_result_is_current(
                1,
                &refresh,
                true,
                1,
                &refresh_state,
                Some(&view)
            ));
            for stale_view in [
                SessionView {
                    preedit_utf16: "shua".encode_utf16().collect(),
                    cursor_utf16: 4,
                    ..view.clone()
                },
                SessionView {
                    cursor_utf16: 2,
                    ..view.clone()
                },
                SessionView {
                    composing: false,
                    ..view.clone()
                },
            ] {
                assert!(!refresh_result_is_current(
                    1,
                    &refresh,
                    true,
                    1,
                    &refresh_state,
                    Some(&stale_view)
                ));
            }
            refresh_state.cancel();
            assert!(!refresh_result_is_current(
                1,
                &refresh,
                false,
                1,
                &refresh_state,
                Some(&view)
            ));
            // Reattaching the same context and input still has a new refresh ID.
            refresh_state.schedule();
            assert!(!refresh_result_is_current(
                1,
                &refresh,
                true,
                1,
                &refresh_state,
                Some(&view)
            ));
        }
    };
    (com_server) => {
        use super::*;
        use std::sync::mpsc::{channel, Receiver, Sender};
        use std::time::{Duration, Instant};

        struct ExitGate {
            entered: Sender<()>,
            release: Receiver<()>,
        }

        impl Drop for ExitGate {
            fn drop(&mut self) {
                let _ = self.entered.send(());
                let _ = self.release.recv();
            }
        }

        std::thread_local! {
            static WORKER_EXIT_GATE: RefCell<Option<ExitGate>> = const { RefCell::new(None) };
        }

        #[test]
        fn unload_waits_for_worker_body_tls_destructor_and_os_thread_exit() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            assert_eq!(DllCanUnloadNow(), S_OK);

            let (body_started_tx, body_started_rx) = channel();
            let (body_release_tx, body_release_rx) = channel();
            let (exit_entered_tx, exit_entered_rx) = channel();
            let (exit_release_tx, exit_release_rx) = channel();
            spawn_background_task("com-unload-test", move || {
                WORKER_EXIT_GATE.with(|gate| {
                    *gate.borrow_mut() = Some(ExitGate {
                        entered: exit_entered_tx,
                        release: exit_release_rx,
                    });
                });
                body_started_tx.send(()).unwrap();
                let _ = body_release_rx.recv();
            })
            .unwrap();

            body_started_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker body did not start");
            assert_eq!(DllCanUnloadNow(), S_FALSE);

            body_release_tx.send(()).unwrap();
            exit_entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker TLS destructor did not start");
            assert_eq!(DllCanUnloadNow(), S_FALSE);

            exit_release_tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while DllCanUnloadNow() != S_OK && Instant::now() < deadline {
                std::thread::yield_now();
            }
            assert_eq!(DllCanUnloadNow(), S_OK);
        }
    };
}

#[allow(unused_macros)]
macro_rules! not_implemented_range_methods {
    ($($name:ident($($argument:ident: $type:ty),*) -> $result:ty;)*) => {
        $(
            #[allow(unused_variables)]
            fn $name(&self, $($argument: $type),*) -> windows::core::Result<$result> {
                Err(windows::Win32::Foundation::E_NOTIMPL.into())
            }
        )*
    };
}

macro_rules! yivacy_tests {
    (registration) => {
        use super::*;

        #[test]
        fn input_settings_profile_list_uses_the_registered_language_and_guids() {
            let list = current_user_profile_list();
            assert_eq!(list.last(), Some(&0));
            assert_eq!(
                String::from_utf16(&list[..list.len() - 1]).unwrap(),
                "0x0804:{81071AD1-BCF4-4EE4-A598-93CC8954DC01}{D2A68C89-6CC1-4CFF-B287-3824632B346A}"
            );
        }

        #[test]
        fn failed_profile_steps_retain_the_hresult_and_identify_the_api() {
            let error = registration_step::<()>(
                "ActivateProfile",
                Err(windows::core::Error::new(E_FAIL, "profile fixture failure")),
            )
            .unwrap_err();
            assert_eq!(error.code(), E_FAIL);
            assert_eq!(error.message(), "ActivateProfile failed: profile fixture failure");
        }
    };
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

        #[test]
        fn display_attribute_enumerator_obeys_hresult_and_cursor_contract() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            assert_eq!(DllCanUnloadNow(), S_OK);

            let owner = provider();
            let enumerator = unsafe { owner.EnumDisplayAttributeInfo() }.unwrap();
            drop(owner);
            let vtable = Interface::vtable(&enumerator);
            let this = Interface::as_raw(&enumerator);

            let empty = unsafe {
                (vtable.Next)(this, 0, std::ptr::null_mut(), std::ptr::null_mut())
            };
            assert_eq!(empty, S_OK);

            let mut clone_raw = std::ptr::null_mut();
            assert_eq!(unsafe { (vtable.Clone)(this, &mut clone_raw) }, S_OK);
            let clone = unsafe { IEnumTfDisplayAttributeInfo::from_raw(clone_raw) };
            let clone_vtable = Interface::vtable(&clone);
            let clone_this = Interface::as_raw(&clone);

            let mut values = [std::ptr::null_mut(); 2];
            let mut fetched = u32::MAX;
            let partial = unsafe { (vtable.Next)(this, 2, values.as_mut_ptr(), &mut fetched) };
            assert_eq!(partial, S_FALSE);
            assert_eq!(fetched, 1);
            assert!(!values[0].is_null());
            assert!(values[1].is_null());
            let info = unsafe { ITfDisplayAttributeInfo::from_raw(values[0]) };
            assert_eq!(unsafe { info.GetGUID() }.unwrap(), GUID_YIVACY_COMPOSITION_ATTRIBUTE);
            drop(info);

            let mut clone_value = [std::ptr::null_mut(); 1];
            fetched = u32::MAX;
            assert_eq!(
                unsafe {
                    (clone_vtable.Next)(clone_this, 1, clone_value.as_mut_ptr(), &mut fetched)
                },
                S_OK
            );
            assert_eq!(fetched, 1);
            let clone_info = unsafe { ITfDisplayAttributeInfo::from_raw(clone_value[0]) };
            drop(clone_info);

            fetched = u32::MAX;
            let exhausted = unsafe {
                (clone_vtable.Next)(clone_this, 1, clone_value.as_mut_ptr(), &mut fetched)
            };
            assert_eq!(exhausted, S_FALSE);
            assert_eq!(fetched, 0);

            assert_eq!(unsafe { (vtable.Reset)(this) }, S_OK);
            let mut one = [std::ptr::null_mut(); 1];
            fetched = 0;
            assert_eq!(
                unsafe { (vtable.Next)(this, 1, one.as_mut_ptr(), &mut fetched) },
                S_OK
            );
            assert_eq!(fetched, 1);
            drop(unsafe { ITfDisplayAttributeInfo::from_raw(one[0]) });

            assert_eq!(unsafe { (vtable.Skip)(this, 0) }, S_OK);
            assert_eq!(unsafe { (vtable.Skip)(this, 1) }, S_FALSE);
            assert_eq!(unsafe { (vtable.Reset)(this) }, S_OK);
            assert_eq!(unsafe { (vtable.Skip)(this, 1) }, S_OK);
            assert_eq!(unsafe { (vtable.Skip)(this, 2) }, S_FALSE);
            assert_eq!(unsafe { (vtable.Reset)(this) }, S_OK);
            assert_eq!(unsafe { (vtable.Skip)(this, 2) }, S_FALSE);
            fetched = u32::MAX;
            assert_eq!(
                unsafe { (vtable.Next)(this, 1, one.as_mut_ptr(), &mut fetched) },
                S_FALSE
            );
            assert_eq!(fetched, 0);
            assert_eq!(unsafe { (vtable.Reset)(this) }, S_OK);

            fetched = u32::MAX;
            assert_eq!(
                unsafe {
                    (vtable.Next)(this, 1, std::ptr::null_mut(), &mut fetched)
                },
                E_POINTER
            );
            assert_eq!(fetched, 0);
            assert_eq!(
                unsafe { (vtable.Next)(this, 1, one.as_mut_ptr(), std::ptr::null_mut()) },
                S_OK
            );
            drop(unsafe { ITfDisplayAttributeInfo::from_raw(one[0]) });

            drop(clone);
            drop(enumerator);
            assert_eq!(DllCanUnloadNow(), S_OK);
        }
    };
    (candidate_refresh) => {
        use super::*;

        #[test]
        fn an_idle_refresh_starts_immediately() {
            let mut refresh = CandidateRefresh::default();
            assert_eq!(refresh.start(), None);
            refresh.schedule();
            let first = refresh.start().unwrap();
            assert!(refresh.matches(first));
            assert_eq!(refresh.start(), None);
            refresh.complete(first);
            refresh.cancel();
            assert!(!refresh.pending());
            refresh.schedule();
            assert_ne!(refresh.start(), Some(first));
        }

        #[test]
        fn edits_coalesce_while_the_previous_worker_finishes() {
            let mut refresh = CandidateRefresh::default();
            refresh.schedule();
            let first = refresh.start().unwrap();
            refresh.schedule();
            refresh.schedule();
            assert!(!refresh.matches(first));
            assert_eq!(refresh.start(), None);
            refresh.complete(first + 10);
            assert_eq!(refresh.running(), Some(first));
            refresh.complete(first);
            let latest = refresh.start().unwrap();
            assert_eq!(latest, first + 2);
            assert!(refresh.matches(latest));
            refresh.complete(first);
            assert_eq!(refresh.running(), Some(latest));
        }

        #[test]
        fn cancelling_a_context_retains_the_running_worker_slot() {
            let mut refresh = CandidateRefresh::default();
            refresh.schedule();
            let first = refresh.start().unwrap();
            refresh.cancel();
            assert!(!refresh.matches(first));
            assert_eq!(refresh.running(), Some(first));
            refresh.schedule();
            assert_eq!(refresh.start(), None);
            refresh.complete(first);
            assert_eq!(refresh.start(), Some(first + 1));
        }

        #[test]
        fn refresh_mailbox_keeps_preview_and_terminal_tail_in_order() {
            let mailbox = Mutex::new(RefreshMailbox::default());
            let refresh = RefreshTarget {
                id: 7,
                preedit_utf16: vec![115],
                cursor_utf16: 1,
            };
            RefreshMailbox::publish(
                &mailbox,
                RefreshCompletion {
                    key: 11,
                    refresh: refresh.clone(),
                    result: None,
                    finished: false,
                },
            );
            RefreshMailbox::publish(
                &mailbox,
                RefreshCompletion {
                    key: 12,
                    refresh,
                    result: None,
                    finished: true,
                },
            );

            let mut mailbox = mailbox.lock().unwrap();
            assert_eq!(mailbox.completions.len(), 2);
            let preview = mailbox.completions.pop_front().unwrap();
            let terminal = mailbox.completions.pop_front().unwrap();
            assert_eq!((preview.key, preview.finished), (11, false));
            assert_eq!((terminal.key, terminal.finished), (12, true));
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
                teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                candidates_selectable: false,
                candidate_update: yivacy_ipc::engine::CandidateUpdateKind::Replace,
                candidates: Vec::new(),
            };
            assert!(refresh_state.is_result_current(1, &refresh, true, 1, Some(&view)));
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
                assert!(!refresh_state.is_result_current(
                    1,
                    &refresh,
                    true,
                    1,
                    Some(&stale_view)
                ));
            }
            refresh_state.cancel();
            assert!(!refresh_state.is_result_current(1, &refresh, false, 1, Some(&view)));
            // Reattaching the same context and input still has a new refresh ID.
            refresh_state.schedule();
            assert!(!refresh_state.is_result_current(1, &refresh, true, 1, Some(&view)));
        }
    };
    (candidate_presenter) => {
        use super::*;
        use crate::windows_tsf::COM_TEST_LOCK;
        use windows::core::Ref;
        use windows::Win32::UI::TextServices::{
            IEnumTfUIElements, ITfCandidateListUIElement, ITfUIElement, ITfUIElementMgr_Impl,
        };
        use yivacy_ipc::CandidateItem;

        fn presenter() -> Rc<CandidatePresenter> {
            CandidatePresenter::new()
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
        fn pending_empty_snapshot_retains_active_ui_until_completed() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let owner = presenter();
            let events = Rc::new(RefCell::new(Vec::new()));
            let manager: ITfUIElementMgr = Host {
                draw: false,
                element: RefCell::new(None),
                events: events.clone(),
            }
            .into();
            owner.ui_element_mgr.replace(Some(manager));

            let empty_snapshot = |selectable| CandidateSnapshot {
                revision: 0,
                selected_id: None,
                visible: true,
                selectable,
                anchor: ScreenRect::default(),
                candidates: Vec::new(),
            };

            owner.update_ui(navigation().custom_snapshot(true));
            assert!(owner.registration.borrow().is_some());
            assert!(owner.custom_ui.get());

            // Switching to extension mode publishes a pending empty snapshot: keep registration open.
            owner.update_ui(empty_snapshot(false));
            assert!(owner.registration.borrow().is_some());
            assert!(owner.custom_ui.get());
            assert!(owner.navigation.borrow().custom_snapshot(owner.custom_ui.get()).visible);

            // Subsequent pending Keep state update also preserves registration.
            owner.update_ui_state(yivacy_ipc::CandidateStateUpdate {
                visible: true,
                selectable: false,
                anchor: ScreenRect::default(),
            });
            assert!(owner.registration.borrow().is_some());

            // Completed empty snapshot closes the UI cleanly.
            owner.update_ui(empty_snapshot(true));
            assert!(owner.registration.borrow().is_none());
            assert!(!owner.custom_ui.get());
            assert_eq!(&*events.borrow(), &["begin", "update", "update", "end"]);
        }

        #[test]
        fn host_negotiates_queries_selects_and_releases_the_candidate_element() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            for draw in [true, false] {
                let owner = presenter();
                *owner.navigation.borrow_mut() = navigation();
                let events = Rc::new(RefCell::new(Vec::new()));
                let manager: ITfUIElementMgr = Host {
                    draw,
                    element: RefCell::new(None),
                    events: events.clone(),
                }
                .into();
                owner.begin_ui(manager.clone());
                assert_eq!(owner.custom_ui.get(), !draw);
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
                    owner.actions.borrow().front(),
                    Some((_, CandidateAction::Select { candidate_id: 108 }))
                ));
                owner.actions.borrow_mut().clear();
                owner.navigation.borrow_mut().update_state(
                    yivacy_ipc::CandidateStateUpdate {
                        visible: true,
                        selectable: false,
                        anchor: ScreenRect::default(),
                    },
                );
                assert!(unsafe { behavior.Finalize() }.is_err());
                unsafe {
                    behavior.Abort().unwrap();
                }
                assert!(matches!(
                    owner.actions.borrow().front(),
                    Some((_, CandidateAction::Cancel))
                ));
                owner.notify_ui(UPDATED);
                assert!(owner.navigate_host(CandidateNav::Move { delta: 1 }));
                unsafe {
                    assert_eq!(list.GetUpdatedFlags().unwrap() & TF_CLUIE_STRING, 0);
                    assert_eq!(list.GetSelection().unwrap(), 9);
                    let shown = owner.navigation.borrow().custom_snapshot(true);
                    assert_eq!(shown.selected_id, Some(109));
                    assert!(shown.visible);
                    assert!(
                        !owner
                            .navigation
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
                    assert!(owner.custom_ui.get());
                    assert!(list.SetPageIndex(&[0, 4, 10]).is_err());
                    element.Show(false).unwrap();
                    assert!(!owner.custom_ui.get());
                }
                owner.end_ui();
                owner.end_ui();
                assert!(unsafe { list.GetCount() }.is_err());
                assert!(unsafe { behavior.Finalize() }.is_err());
                assert!(owner.actions.borrow().is_empty());
                assert_eq!(&*events.borrow(), &["begin", "update", "update", "end"]);
            }
        }

        #[test]
        fn candidate_visibility_follows_content_and_document_focus_events() {
            let owner = presenter();
            owner.on_document_focus(true);
            assert!(!owner.is_visible());

            assert!(owner.present(CandidatePresentation::State {
                composing: true,
                selectable: true,
                anchor: ScreenRect::default(),
                appended: Vec::new(),
            }));
            assert!(owner.is_visible());
            owner.on_document_focus(false);
            assert!(!owner.is_visible());
            // Returning to the old document does not restore the ended surface.
            owner.on_document_focus(true);
            assert!(!owner.is_visible());
            // A later content update starts a fresh visible composition.
            assert!(owner.present(CandidatePresentation::State {
                composing: true,
                selectable: true,
                anchor: ScreenRect::default(),
                appended: Vec::new(),
            }));
            assert!(!owner.present(CandidatePresentation::State {
                composing: false,
                selectable: false,
                anchor: ScreenRect::default(),
                appended: Vec::new(),
            }));
            assert!(!owner.is_visible());
        }

        #[test]
        fn candidate_visibility_host_termination_matches_composition_state() {
            let owner = presenter();
            assert!(owner.present(CandidatePresentation::State {
                composing: true,
                selectable: true,
                anchor: ScreenRect::default(),
                appended: Vec::new(),
            }));
            owner.on_composition_terminated();
            assert!(!owner.is_visible());

            owner.on_document_focus(true);
            assert!(!owner.is_visible());
            owner.hide();
            assert!(!owner.is_visible());
        }

        fn navigation() -> CandidateNavigationState {
            let mut navigation = CandidateNavigationState::default();
            navigation.update(CandidateSnapshot {
                revision: 0,
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: (0..16)
                    .map(|index| CandidateItem {
                        id: 100 + index,
                        text: format!("candidate {index}"),
                        annotation: None,
                    })
                    .collect(),
            });
            navigation
        }

        #[test]
        fn custom_navigation_matches_the_shared_ui_contract() {
            #[derive(serde::Deserialize)]
            struct Step {
                intent: yivacy_ipc::CandidateIntent,
                expected: CandidateViewport,
            }
            #[derive(serde::Deserialize)]
            struct Fixture {
                snapshot: CandidateSnapshot,
                initial: CandidateViewport,
                steps: Vec<Step>,
            }
            let fixture: Fixture = serde_json::from_str(include_str!("../../../../tests/fixtures/candidate-navigation.json")).unwrap();
            let mut navigation = CandidateNavigationState::default();
            navigation.update(fixture.snapshot);
            navigation.set_pages(&fixture.initial.page_starts).unwrap();
            assert_eq!(navigation.page_viewport(), fixture.initial);
            for step in fixture.steps {
                let (navigation_id, _) = navigation
                    .project_custom_navigation(step.intent.nav)
                    .unwrap();
                assert_eq!(navigation_id, step.intent.navigation_id);
                assert_eq!(navigation.current_viewport(), Some(&step.expected));
            }
        }

        #[test]
        fn custom_viewport_requires_complete_pages_before_marking_the_ui_shown() {
            let owner = presenter();
            *owner.navigation.borrow_mut() = navigation();
            let mut viewport = owner.navigation.borrow().page_viewport();
            viewport.page_starts.clear();
            assert!(!owner.accept_custom_viewport(viewport.clone()));
            assert!(!owner.shown.get());
            assert_eq!(owner.navigation.borrow().page_starts(), [0, 7, 14]);
            viewport.page_starts = vec![0, 7, 14];
            viewport.visible_ids.reverse();
            assert!(!owner.accept_custom_viewport(viewport.clone()));
            assert!(!owner.shown.get());
            viewport.navigation_id = 1;
            assert!(!owner.accept_custom_viewport(viewport.clone()));
            viewport.navigation_id = 0;
            viewport.page_index = 2;
            viewport.visible_ids = vec![114, 115];
            viewport.selected_id = Some(115);
            assert!(owner.accept_custom_viewport(viewport));
            assert!(owner.shown.get());
            let navigation = owner.navigation.borrow();
            assert_eq!((navigation.page(), navigation.selection()), (2, Some(15)));
        }

        #[test]
        fn key_context_uses_only_a_current_selectable_composition_viewport() {
            let mut navigation = navigation();
            navigation.project_custom_navigation(CandidateNav::Move { delta: 0 }).unwrap();
            let mut view = crate::bridge::ended_view();
            view.composing = true;
            view.end_composition = false;
            view.candidates_selectable = false;
            assert_eq!(navigation.current_key_context(Some(&view)), None);

            view.candidates_selectable = true;
            assert!(navigation.current_key_context(Some(&view)).is_some());
            navigation.invalidate_viewport();
            assert_eq!(navigation.current_key_context(Some(&view)), None);
            let (id, _) = navigation
                .project_custom_navigation(CandidateNav::Move { delta: 0 })
                .unwrap();
            assert_eq!(navigation.current_viewport().unwrap().navigation_id, id);
            assert_eq!(
                navigation
                    .current_key_context(Some(&view))
                    .unwrap()
                    .selected_id,
                Some(100)
            );
            assert_eq!(navigation.current_key_context(None), None);
        }

        #[test]
        fn snapshot_selection_restores_its_page() {
            let mut navigation = navigation();
            navigation.project_custom_navigation(CandidateNav::Move { delta: 0 }).unwrap();
            assert!(navigation.current_viewport().is_some());
            let mut snapshot = navigation
                .custom_snapshot(true);
            snapshot.selected_id = Some(115);
            navigation.update(snapshot);
            assert_eq!((navigation.page(), navigation.selection()), (2, Some(15)));
            assert_eq!(navigation.current_viewport(), None);
        }

        #[test]
        fn custom_snapshot_highlights_the_first_candidate_without_changing_host_selection() {
            let navigation = navigation();
            assert_eq!(navigation.selection(), None);
            assert_eq!(navigation.custom_snapshot(true).selected_id, Some(100));
            assert_eq!(navigation.page_viewport().selected_id, None);
            assert_eq!(
                CandidateNavigationState::default()
                    .custom_snapshot(true)
                    .selected_id,
                None
            );
        }

        #[test]
        fn metadata_updates_preserve_candidate_rows_layout_and_selection() {
            let mut navigation = navigation();
            navigation.set_pages(&[0, 3, 8]).unwrap();
            navigation.select(9).unwrap();
            let pages = navigation.page_starts().to_vec();

            assert!(navigation.update_state(yivacy_ipc::CandidateStateUpdate {
                visible: false,
                selectable: false,
                anchor: ScreenRect { left: 1, top: 2, right: 3, bottom: 4 },
            }));

            assert_eq!(navigation.count(), 16);
            assert!(!navigation.visible());
            assert_eq!(navigation.page_starts(), pages);
            assert_eq!((navigation.page(), navigation.selection()), (2, Some(9)));
        }

        #[test]
        fn host_pagination_uses_absolute_indices_and_stable_candidate_ids() {
            let mut navigation = navigation();
            assert_eq!(navigation.page_starts(), [0, 7, 14]);
            navigation.set_pages(&[0, 3, 8]).unwrap();
            navigation.select(9).unwrap();
            let viewport = navigation.page_viewport();
            assert_eq!(viewport.page_index, 2);
            assert_eq!(viewport.selected_id, Some(109));
            assert_eq!(viewport.visible_ids, (108..116).collect::<Vec<_>>());
            assert_eq!(viewport.page_starts, [0, 3, 8]);
        }

        #[test]
        fn host_navigation_crosses_pages_and_clamps_at_list_boundaries() {
            let mut navigation = navigation();
            navigation.select(6).unwrap();
            navigation.navigate_host(CandidateNav::Move { delta: 1 });
            assert_eq!((navigation.page(), navigation.selection()), (1, Some(7)));
            navigation.navigate_host(CandidateNav::Page { delta: 1 });
            assert_eq!((navigation.page(), navigation.selection()), (2, None));
            navigation.navigate_host(CandidateNav::Move { delta: -1 });
            assert_eq!((navigation.page(), navigation.selection()), (1, Some(13)));
            navigation.select(15).unwrap();
            navigation.navigate_host(CandidateNav::Move { delta: 1 });
            assert_eq!(navigation.selection(), Some(15));
        }

        #[test]
        fn custom_navigation_uses_default_pages_without_a_ui_connection() {
            let owner = presenter();
            *owner.navigation.borrow_mut() = navigation();
            owner.custom_ui.set(true);
            assert!(owner.transport.borrow().is_none());
            let mut navigation = owner.navigation.borrow_mut();
            navigation
                .project_custom_navigation(CandidateNav::Page { delta: 1 })
                .unwrap();
            assert_eq!(navigation.current_viewport().unwrap().visible_ids, (107..114).collect::<Vec<_>>());
            assert_eq!(navigation.current_viewport().unwrap().selected_id, Some(107));
            navigation
                .project_custom_navigation(CandidateNav::Move { delta: 1 })
                .unwrap();
            assert_eq!(navigation.current_viewport().unwrap().selected_id, Some(108));
            navigation.set_pages(&[0, 3, 8]).unwrap();
            assert_eq!(navigation.page_viewport().selected_id, Some(108));
            assert_eq!(navigation.page(), 2);
        }

        #[test]
        fn appended_custom_candidates_preserve_navigation_until_layout_is_measured() {
            let owner = presenter();
            *owner.navigation.borrow_mut() = navigation();
            owner.custom_ui.set(true);
            {
                let mut navigation = owner.navigation.borrow_mut();
                navigation.select(9).unwrap();
                navigation.set_pages(&[0, 3, 8]).unwrap();
                for _ in 0..7 {
                    navigation
                        .project_custom_navigation(CandidateNav::Move { delta: 0 })
                        .unwrap();
                }
            }
            owner.append_ui(vec![CandidateItem { id: 116, text: "tail".into(), annotation: None }]);
            {
                let mut navigation = owner.navigation.borrow_mut();
                assert_eq!(navigation.current_viewport(), None);
                navigation.project_viewport(true);
                let projected = navigation.current_viewport().unwrap();
                assert_eq!(projected.navigation_id, 7);
                assert_eq!(projected.selected_id, Some(109));
                let measured = CandidateViewport { navigation_id: 7, page_starts: vec![0, 3, 8], page_index: 2, visible_ids: (108..117).collect(), selected_id: Some(109) };
                assert!(navigation.accept_custom_viewport(measured));
                assert_eq!(navigation.current_viewport().unwrap().page_starts, [0, 3, 8]);
            }
        }

        #[test]
        fn custom_navigation_projects_the_measured_page_before_the_ui_ack() {
            let owner = presenter();
            *owner.navigation.borrow_mut() = navigation();
            owner.navigation.borrow_mut().set_pages(&[0, 2, 5, 12]).unwrap();
            owner.navigation.borrow_mut().select(1).unwrap();
            owner
                .navigation
                .borrow_mut()
                .project_custom_navigation(CandidateNav::Move { delta: 1 })
                .unwrap();
            let navigation = owner.navigation.borrow();
            let viewport = navigation.current_viewport().unwrap();
            assert_eq!(viewport.page_index, 1);
            assert_eq!(viewport.selected_id, Some(102));
            drop(navigation);
            owner
                .navigation
                .borrow_mut()
                .project_custom_navigation(CandidateNav::Page { delta: 1 })
                .unwrap();
            let navigation = owner.navigation.borrow();
            let viewport = navigation.current_viewport().unwrap();
            assert_eq!(viewport.page_index, 2);
            assert_eq!(viewport.selected_id, Some(105));
            drop(navigation);
            owner
                .navigation
                .borrow_mut()
                .project_custom_navigation(CandidateNav::Move { delta: 1 })
                .unwrap();
            let navigation = owner.navigation.borrow();
            assert_eq!(navigation.current_viewport().unwrap().selected_id, Some(106));
        }

        #[test]
        fn host_rejects_invalid_pages_and_selection_without_changing_state() {
            let mut navigation = navigation();
            for pages in [&[][..], &[1][..], &[0, 0][..], &[0, 8, 4][..], &[0, 16][..]] {
                assert!(navigation.set_pages(pages).is_err());
                assert_eq!(navigation.page_starts(), [0, 7, 14]);
            }
            assert!(navigation.select(16).is_err());
            assert_eq!(navigation.selection(), None);
        }
    };
    (context) => {
        use super::super::*;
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
        use super::*;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use windows::Win32::UI::TextServices::ITfRange_Impl;

        #[implement(ITfRange)]
        struct CountedRange {
            destroyed: Arc<AtomicBool>,
        }

        impl Drop for CountedRange {
            fn drop(&mut self) {
                self.destroyed.store(true, Ordering::SeqCst);
            }
        }

        impl ITfRange_Impl for CountedRange_Impl {
            not_implemented_range_methods! {
                GetText(ec: u32, flags: u32, text: windows::core::PWSTR, max: u32, fetched: *mut u32) -> ();
                SetText(ec: u32, flags: u32, text: &windows::core::PCWSTR, count: i32) -> ();
                GetFormattedText(ec: u32) -> windows::Win32::System::Com::IDataObject;
                GetEmbedded(ec: u32, service: *const GUID, iid: *const GUID) -> IUnknown;
                InsertEmbedded(ec: u32, flags: u32, data: Ref<windows::Win32::System::Com::IDataObject>) -> ();
                ShiftStart(ec: u32, requested: i32, shifted: *mut i32, halt: *const windows::Win32::UI::TextServices::TF_HALTCOND) -> ();
                ShiftEnd(ec: u32, requested: i32, shifted: *mut i32, halt: *const windows::Win32::UI::TextServices::TF_HALTCOND) -> ();
                ShiftStartToRange(ec: u32, range: Ref<ITfRange>, anchor: windows::Win32::UI::TextServices::TfAnchor) -> ();
                ShiftEndToRange(ec: u32, range: Ref<ITfRange>, anchor: windows::Win32::UI::TextServices::TfAnchor) -> ();
                ShiftStartRegion(ec: u32, direction: windows::Win32::UI::TextServices::TfShiftDir) -> windows::core::BOOL;
                ShiftEndRegion(ec: u32, direction: windows::Win32::UI::TextServices::TfShiftDir) -> windows::core::BOOL;
                IsEmpty(ec: u32) -> windows::core::BOOL;
                Collapse(ec: u32, anchor: windows::Win32::UI::TextServices::TfAnchor) -> ();
                IsEqualStart(ec: u32, range: Ref<ITfRange>, anchor: windows::Win32::UI::TextServices::TfAnchor) -> windows::core::BOOL;
                IsEqualEnd(ec: u32, range: Ref<ITfRange>, anchor: windows::Win32::UI::TextServices::TfAnchor) -> windows::core::BOOL;
                CompareStart(ec: u32, range: Ref<ITfRange>, anchor: windows::Win32::UI::TextServices::TfAnchor) -> i32;
                CompareEnd(ec: u32, range: Ref<ITfRange>, anchor: windows::Win32::UI::TextServices::TfAnchor) -> i32;
                AdjustForInsert(ec: u32, count: u32) -> windows::core::BOOL;
                GetGravity(start: *mut windows::Win32::UI::TextServices::TfGravity, end: *mut windows::Win32::UI::TextServices::TfGravity) -> ();
                SetGravity(ec: u32, start: windows::Win32::UI::TextServices::TfGravity, end: windows::Win32::UI::TextServices::TfGravity) -> ();
                Clone() -> ITfRange;
                GetContext() -> ITfContext;
            }
        }

        fn counted_range() -> (ITfRange, Arc<AtomicBool>) {
            let destroyed = Arc::new(AtomicBool::new(false));
            let range: ITfRange = CountedRange {
                destroyed: Arc::clone(&destroyed),
            }
            .into();
            (range, destroyed)
        }

        fn range_reference_count(range: &ITfRange) -> u32 {
            let vtable = windows::core::Interface::vtable(range);
            let pointer = windows::core::Interface::as_raw(range);
            unsafe {
                let with_temporary_reference = (vtable.base__.AddRef)(pointer);
                (vtable.base__.Release)(pointer);
                with_temporary_reference - 1
            }
        }

        #[test]
        fn async_edit_completion_balances_explicit_finish_and_drop() {
            let state = SharedState::new("edit-scheduling".into());
            assert!(!state.has_pending_edits());

            let pending = PendingEditCompletion::begin(Rc::downgrade(&state));
            let dropped = PendingEditCompletion::begin(Rc::downgrade(&state));

            pending.finish();
            pending.finish();
            assert!(state.has_pending_edits());

            drop(dropped);
            drop(pending);
            assert!(!state.has_pending_edits());
        }

        #[test]
        fn display_attribute_category_registration_needs_no_com_initialization() {
            let (before, atom, after) = std::thread::spawn(|| {
                use windows::Win32::System::Com::{
                    CoGetApartmentType, APTTYPE, APTTYPEQUALIFIER,
                };

                let mut apartment = APTTYPE(0);
                let mut qualifier = APTTYPEQUALIFIER(0);
                let before = unsafe { CoGetApartmentType(&mut apartment, &mut qualifier) }
                    .unwrap_err()
                    .code();
                let atom = register_composition_attribute().unwrap();
                let after = unsafe { CoGetApartmentType(&mut apartment, &mut qualifier) }
                    .unwrap_err()
                    .code();
                (before, atom, after)
            })
            .join()
            .unwrap();

            assert_eq!(before, windows::Win32::Foundation::CO_E_NOTINITIALIZED);
            assert_ne!(atom, 0);
            assert_eq!(after, windows::Win32::Foundation::CO_E_NOTINITIALIZED);
        }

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

        #[test]
        fn set_selection_releases_its_range_on_success_and_error() {
            let (range, destroyed) = counted_range();
            let expected = windows::core::Interface::as_raw(&range);
            let borrowed = range.clone();
            assert_eq!(range_reference_count(&range), 2);

            let result = set_selection_range(borrowed, |selection| {
                assert_eq!(
                    windows::core::Interface::as_raw(selection.range.as_ref().unwrap()),
                    expected
                );
                assert_eq!(range_reference_count(selection.range.as_ref().unwrap()), 2);
                Ok(())
            });

            assert!(result.is_ok());
            assert_eq!(range_reference_count(&range), 1);
            drop(range);
            assert!(destroyed.load(Ordering::SeqCst));

            let (range, destroyed) = counted_range();
            let expected = windows::core::Interface::as_raw(&range);
            let borrowed = range.clone();
            assert_eq!(range_reference_count(&range), 2);

            let result = set_selection_range(borrowed, |selection| {
                assert_eq!(
                    windows::core::Interface::as_raw(selection.range.as_ref().unwrap()),
                    expected
                );
                assert_eq!(range_reference_count(selection.range.as_ref().unwrap()), 2);
                Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_FAIL,
                ))
            });

            assert_eq!(
                result.unwrap_err().code(),
                windows::Win32::Foundation::E_FAIL
            );
            assert_eq!(range_reference_count(&range), 1);
            drop(range);
            assert!(destroyed.load(Ordering::SeqCst));
        }
    };
    (key_routing) => {
    };
    (windows_tsf) => {
        use yivacy_ipc::engine::key_codes::{VK_BACK, VK_OEM_COMMA};
        use super::candidate_presenter::CandidatePresentation;
        use super::candidate_refresh::{CandidateRefresh, CandidateRefreshCoordinator};
        use super::edit_session::should_skip_edit_without_composition;
        use super::registration::guid_registry_text;
        use super::*;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::{S_FALSE, S_OK};
        use windows::Win32::UI::TextServices::ITfSource_Impl;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};

        fn teardown_test_view(
            preedit: &str,
            policy: yivacy_ipc::engine::TeardownPolicy,
        ) -> yivacy_ipc::engine::SessionView {
            let mut view = ended_view();
            view.composing = true;
            view.end_composition = false;
            view.preedit_utf16 = preedit.encode_utf16().collect();
            view.cursor_utf16 = view.preedit_utf16.len() as u32;
            view.teardown_policy = policy;
            view
        }

        fn edit_test_context_state(
            context: ITfContext,
            key: usize,
            view: yivacy_ipc::engine::SessionView,
            composition: Rc<RefCell<CompositionSlot>>,
        ) -> ContextState {
            ContextState {
                key,
                layout_source: context.cast().unwrap(),
                _context: context,
                document_manager: None,
                attached: true,
                view: Some(view),
                composition,
                anchor: Rc::new(RefCell::new(RECT::default())),
                cursor_utf16: Rc::new(Cell::new(0)),
                layout_sink_cookie: 0,
            }
        }

        #[implement(ITfSource)]
        struct ResourceLimitRouteTestSource {
            unadvised: Rc<Cell<u32>>,
            _lifetime: ObjectLifetime,
        }

        impl ITfSource_Impl for ResourceLimitRouteTestSource_Impl {
            fn AdviseSink(
                &self,
                _iid: *const GUID,
                _sink: Ref<IUnknown>,
            ) -> windows::core::Result<u32> {
                Ok(1)
            }

            fn UnadviseSink(&self, _cookie: u32) -> windows::core::Result<()> {
                self.unadvised.set(self.unadvised.get() + 1);
                Ok(())
            }
        }

        struct ComApartment;

        impl Drop for ComApartment {
            fn drop(&mut self) {
                unsafe { windows::Win32::System::Com::CoUninitialize() };
            }
        }

        struct ActiveThreadManager {
            manager: ITfThreadMgr,
            client_id: u32,
            _document: ITfDocumentMgr,
        }

        impl Drop for ActiveThreadManager {
            fn drop(&mut self) {
                let _ = unsafe { self.manager.Deactivate() };
            }
        }

        fn create_tsf_context() -> windows::core::Result<(ComApartment, ActiveThreadManager, ITfContext)> {
            unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
                .ok()?;
            }
            let apartment = ComApartment;
            let manager: ITfThreadMgr = unsafe {
                CoCreateInstance(
                    &windows::Win32::UI::TextServices::CLSID_TF_ThreadMgr,
                    None,
                    CLSCTX_INPROC_SERVER,
                )?
            };
            let client_id = unsafe { manager.Activate()? };
            let document = unsafe { manager.CreateDocumentMgr()? };
            let mut context = None;
            let mut edit_cookie = 0;
            unsafe {
                document.CreateContext(
                    client_id,
                    0,
                    None::<&IUnknown>,
                    &mut context,
                    &mut edit_cookie,
                )?;
            }
            Ok((
                apartment,
                ActiveThreadManager { manager, client_id, _document: document },
                context.expect("CreateContext should return an ITfContext"),
            ))
        }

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
        fn external_closed_mode_passes_both_key_edges_without_attaching() {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::System::Variant::VARIANT;
            use windows::Win32::UI::TextServices::GUID_COMPARTMENT_KEYBOARD_OPENCLOSE;

            let _guard = COM_TEST_LOCK.lock().unwrap();
            let (_apartment, manager, context) = create_tsf_context().unwrap();
            let compartments: ITfCompartmentMgr = manager.manager.cast().unwrap();
            let conversion = unsafe {
                compartments.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)
            }.unwrap();
            let open = unsafe {
                compartments.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
            }.unwrap();
            let state = SharedState::new("external-closed-mode".into());
            state.mode.reset(manager.client_id, conversion.clone(), open.clone());
            unsafe {
                conversion.SetValue(manager.client_id, &VARIANT::from(0i32)).unwrap();
                open.SetValue(manager.client_id, &VARIANT::from(0i32)).unwrap();
            }
            let sink: ITfKeyEventSink = TextService {
                state: Rc::clone(&state), notifier: RefCell::new(None),
                _lifetime: ObjectLifetime::new(),
            }.into();
            let backspace = WPARAM(usize::from(VK_BACK));
            unsafe {
                assert!(!sink.OnTestKeyDown(&context, backspace, LPARAM(0x000e0001)).unwrap().as_bool());
                assert!(!sink.OnKeyDown(&context, backspace, LPARAM(0x000e0001)).unwrap().as_bool());
                assert!(!sink.OnTestKeyUp(&context, backspace, LPARAM(0xc00e0001)).unwrap().as_bool());
                assert!(!sink.OnKeyUp(&context, backspace, LPARAM(0xc00e0001)).unwrap().as_bool());
            }
            assert_eq!(state.mode.mode(), crate::bridge::InputMode::English);
            assert!(!state.mode.input_open());
            assert!(state.active_context.borrow().is_none());
        }

        #[test]
        fn host_termination_forgets_preedit_and_ignores_an_unrelated_context() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let (_apartment, _thread_manager, context) = create_tsf_context().unwrap();
            let key = edit_session::context_key(&context);
            let state = SharedState::new("host-termination".into());
            state.active_context.borrow_mut().replace(edit_test_context_state(
                context, key,
                teardown_test_view("nihao", yivacy_ipc::engine::TeardownPolicy::CommitPreedit),
                Rc::new(RefCell::new(CompositionSlot::default())),
            ));
            state.refresh.schedule(true, false, None);

            state.on_composition_terminated(key.wrapping_add(1));
            assert!(state.composing(key));
            assert!(state.refresh.scheduler().pending());

            state.on_composition_terminated(key);
            let active = state.active_context.borrow();
            let active = active.as_ref().unwrap();
            assert!(!active.attached);
            assert!(active.view.is_none());
            assert!(!state.refresh.scheduler().pending());
            assert!(!state.presenter.is_visible());
        }

        #[test]
        fn deferred_edits_preserve_commit_order_and_reject_terminated_compositions() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let (_apartment, _thread_manager, context) = create_tsf_context().unwrap();
            let key = edit_session::context_key(&context);
            let state = SharedState::new("deferred-composition-identity".into());
            let composition = Rc::new(RefCell::new(CompositionSlot::default()));
            state.active_context.borrow_mut().replace(edit_test_context_state(
                context,
                key,
                teardown_test_view(
                    "ni",
                    yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                ),
                Rc::clone(&composition),
            ));

            // A queued commit can clear the slot before the following queued
            // key runs; the slot generation stays stable for service edits.
            assert!(state.should_run_async_edit(key, &composition, 0, false));
            composition.borrow_mut().composition = None;
            assert!(state.should_run_async_edit(key, &composition, 0, false));

            // The host's termination sink advances the generation, making
            // queued edits from the terminated composition stale.
            composition.borrow_mut().generation = 1;
            assert!(!state.should_run_async_edit(key, &composition, 0, false));
            assert!(!state.should_run_async_edit(key, &composition, 0, true));
            assert!(state.should_run_async_edit(key, &composition, 1, false));

            let replacement = Rc::new(RefCell::new(CompositionSlot::default()));
            state
                .active_context
                .borrow_mut()
                .as_mut()
                .unwrap()
                .composition = replacement;
            assert!(!state.should_run_async_edit(key, &composition, 1, false));
            assert!(state.should_run_async_edit(key, &composition, 1, true));
        }

        #[test]
        fn stale_async_failure_does_not_detach_a_newer_view() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let (_apartment, _thread_manager, context) = create_tsf_context().unwrap();
            let key = edit_session::context_key(&context);
            let state = SharedState::new("stale-async-failure".into());
            let composition = Rc::new(RefCell::new(CompositionSlot::default()));
            let newer = teardown_test_view(
                "nihao",
                yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
            );
            state.active_context.borrow_mut().replace(edit_test_context_state(
                context,
                key,
                newer.clone(),
                Rc::clone(&composition),
            ));
            let stale = teardown_test_view(
                "ni",
                yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
            );

            assert!(state.complete_async_edit(
                key,
                &composition,
                0,
                &stale,
                RECT::default(),
                false,
            ).is_none());

            let active = state.active_context.borrow();
            let active = active.as_ref().unwrap();
            assert!(active.attached);
            assert_eq!(active.view.as_ref(), Some(&newer));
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
            let mailbox = Arc::clone(state.refresh.mailbox());
            std::thread::spawn(move || {
                CandidateRefreshCoordinator::publish_test_completion(&mailbox, 1, 1);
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
            state.refresh.clear_mailbox_for_test();
            // A worker finishing after reactivation also wakes the new window.
            let mailbox = Arc::clone(state.refresh.mailbox());
            std::thread::spawn(move || {
                CandidateRefreshCoordinator::publish_test_completion(&mailbox, 1, 2);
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
            state.refresh.set_scheduler(scheduler);
            state.refresh.push_test_completion(1, old);
            state.apply_refresh_completion();
            let mut scheduler = state.refresh.scheduler();
            assert_eq!(scheduler.running(), None);
            assert_eq!(scheduler.start(), Some(old + 1));
            state.refresh.set_scheduler(scheduler);
            let token = Arc::new(AtomicBool::new(false));
            state.refresh.set_cancellation(Some(Arc::clone(&token)));
            CandidateRefreshCoordinator::publish_test_completion(
                state.refresh.mailbox(),
                1,
                old,
            );
            assert!(state.refresh.pop_current_for_test().is_none());
            assert_eq!(state.refresh.scheduler().running(), Some(old + 1));
            assert!(Arc::ptr_eq(
                state.refresh.cancellation().as_ref().unwrap(),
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
        fn failed_normal_update_commits_the_incoming_preedit() {
            use yivacy_ipc::engine::TeardownPolicy;
            let previous = teardown_test_view("tim", TeardownPolicy::CommitPreedit);
            let incoming = teardown_test_view("time", TeardownPolicy::CommitPreedit);

            let update = super::composition::failed_update_teardown(Some(&previous), incoming)
                .unwrap();

            assert_eq!(update.commit_utf16, Some("time".encode_utf16().collect()));
            assert!(update.end_composition);
        }

        #[test]
        fn failed_extension_entry_uses_the_incoming_cancel_policy() {
            use yivacy_ipc::engine::TeardownPolicy;
            let previous = teardown_test_view("time", TeardownPolicy::CommitPreedit);
            let incoming = teardown_test_view("time\\", TeardownPolicy::CancelComposition);

            let update = super::composition::failed_update_teardown(Some(&previous), incoming)
                .unwrap();

            assert_eq!(update.commit_utf16, None);
            assert!(update.preedit_utf16.is_empty());
            assert!(update.end_composition);
        }

        #[test]
        fn failed_confirmations_use_the_authoritative_commit_text() {
            use yivacy_ipc::engine::TeardownPolicy;
            for (preedit, policy, text) in [
                ("nihao", TeardownPolicy::CommitPreedit, "你好"),
                ("time\\query", TeardownPolicy::CancelComposition, "时间"),
            ] {
                let previous = teardown_test_view(preedit, policy);
                let mut incoming = ended_view();
                incoming.commit_utf16 = Some(text.encode_utf16().collect());

                let update = super::composition::failed_update_teardown(Some(&previous), incoming)
                    .unwrap();

                assert_eq!(update.commit_utf16, Some(text.encode_utf16().collect()));
                assert!(update.end_composition);
            }
        }

        #[test]
        fn failed_extension_end_cancels_cached_command_without_replaying_ended_composition() {
            use yivacy_ipc::engine::TeardownPolicy;
            let previous = teardown_test_view("time\\query", TeardownPolicy::CancelComposition);

            let update = super::composition::failed_update_teardown(Some(&previous), ended_view())
                .unwrap();

            assert_eq!(update.commit_utf16, None);
            assert!(update.preedit_utf16.is_empty());
            assert!(update.end_composition);
            assert!(should_skip_edit_without_composition(true, false));
        }

        #[test]
        fn candidate_tail_updates_retain_the_active_navigation_epoch() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            let (_apartment, _thread_manager, context) = create_tsf_context().unwrap();
            let state = SharedState::new("append-navigation".into());
            let key = 0xfeed;
            let row = |id| yivacy_ipc::CandidateItem {
                id, text: format!("候选{id}"), annotation: None,
            };
            let mut view = ended_view();
            view.composing = true;
            view.end_composition = false;
            view.preedit_utf16 = vec![110, 105];
            view.cursor_utf16 = 2;
            view.candidates_selectable = true;
            view.candidates = vec![row(100)];
            state.presenter.present(CandidatePresentation::Snapshot(
                crate::bridge::candidate_snapshot(&view, ScreenRect::default()),
            ));
            let mut navigation_id = 0;
            for _ in 0..7 {
                navigation_id = state
                    .presenter
                    .project_custom_navigation_for_test(CandidateNav::Move { delta: 0 })
                    .unwrap()
                    .0;
            }
            state.active_context.borrow_mut().replace(ContextState {
                key,
                layout_source: context.cast().unwrap(),
                _context: context,
                document_manager: None,
                attached: true,
                view: Some(view.clone()),
                composition: Rc::new(RefCell::new(CompositionSlot::default())),
                anchor: Rc::new(RefCell::new(RECT::default())),
                cursor_utf16: Rc::new(Cell::new(2)),
                layout_sink_cookie: 0,
            });
            view.candidate_update = yivacy_ipc::engine::CandidateUpdateKind::Append;
            view.teardown_policy = yivacy_ipc::engine::TeardownPolicy::CancelComposition;
            view.candidates = vec![row(101)];
            assert_eq!(state.store_view(key, view), Some(vec![row(101)]));
            {
                let active = state.active_context.borrow();
                let active = active.as_ref().unwrap();
                assert_eq!(active.view.as_ref().unwrap().candidates, vec![row(100), row(101)]);
                assert_eq!(
                    active.view.as_ref().unwrap().teardown_policy,
                    yivacy_ipc::engine::TeardownPolicy::CancelComposition
                );
                assert_eq!(state.presenter.key_context(active.view.as_ref()), None);
            }
            assert_eq!(
                state
                    .presenter
                    .project_custom_navigation_for_test(CandidateNav::Move { delta: 0 })
                    .unwrap()
                    .0,
                navigation_id + 1
            );
            let mut retained = state
                .active_context
                .borrow()
                .as_ref()
                .unwrap()
                .view
                .clone()
                .unwrap();
            retained.candidate_update = yivacy_ipc::engine::CandidateUpdateKind::Keep;
            retained.candidates.clear();
            retained.teardown_policy = yivacy_ipc::engine::TeardownPolicy::CommitPreedit;
            assert_eq!(state.store_view(key, retained), None);
            {
                let active = state.active_context.borrow();
                let active = active.as_ref().unwrap();
                assert_eq!(active.view.as_ref().unwrap().candidates, vec![row(100), row(101)]);
                assert_eq!(
                    active.view.as_ref().unwrap().teardown_policy,
                    yivacy_ipc::engine::TeardownPolicy::CommitPreedit
                );
            }

            let mut replaced = state
                .active_context
                .borrow()
                .as_ref()
                .unwrap()
                .view
                .clone()
                .unwrap();
            replaced.candidate_update = yivacy_ipc::engine::CandidateUpdateKind::Replace;
            replaced.candidates = vec![row(102)];
            replaced.teardown_policy = yivacy_ipc::engine::TeardownPolicy::CancelComposition;
            let snapshot = crate::bridge::candidate_snapshot(&replaced, ScreenRect::default());
            assert_eq!(state.store_view(key, replaced), None);
            state.presenter.present(CandidatePresentation::Snapshot(snapshot));

            // A delayed report can share the reset navigation ID but still name the old page.
            let mut viewport = yivacy_ipc::CandidateViewport {
                navigation_id: 0,
                page_index: 0,
                page_starts: vec![0],
                visible_ids: vec![100],
                selected_id: Some(100),
            };
            state.presenter.apply_viewport_for_test(viewport.clone(), true);
            let active = state.active_context.borrow();
            let current_view = active.as_ref().unwrap().view.as_ref();
            assert_eq!(
                current_view.unwrap().candidates,
                vec![row(102)]
            );
            assert_eq!(
                current_view.unwrap().teardown_policy,
                yivacy_ipc::engine::TeardownPolicy::CancelComposition
            );
            let context = state.presenter.key_context(current_view).unwrap();
            assert_eq!(context.visible_ids, vec![102]);
            assert_eq!(context.selected_id, None);
            drop(active);

            viewport.visible_ids = vec![102];
            viewport.selected_id = Some(102);
            state.presenter.apply_viewport_for_test(viewport, true);
            let active = state.active_context.borrow();
            let context = state
                .presenter
                .key_context(active.as_ref().unwrap().view.as_ref())
                .unwrap();
            assert_eq!(context.selected_id, Some(102));
        }

        #[test]
        fn resource_limit_key_routing_preserves_the_live_composition() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            assert_eq!(DllCanUnloadNow(), S_OK);

            fn read_request(stream: &mut PipeStream) -> EngineRequest {
                let frame = read_frame_timeout(stream, Duration::from_secs(3))
                    .unwrap()
                    .expect("engine request should arrive");
                yivacy_ipc::engine::decode_engine_request(&frame).unwrap()
            }

            fn write_response(stream: &mut PipeStream, response: &EngineResponse) {
                let frame = yivacy_ipc::engine::encode_engine_response(response).unwrap();
                write_frame_timeout(stream, &frame, Duration::from_secs(3)).unwrap();
            }

            let server = std::thread::spawn(|| {
                let mut stream = PipeStream::server(ENGINE_PIPE_NAME, true).unwrap();
                assert!(matches!(read_request(&mut stream), EngineRequest::Hello(_)));
                write_response(
                    &mut stream,
                    &EngineResponse::Hello(yivacy_ipc::engine::HelloResponse { started_ms: 1 }),
                );

                let EngineRequest::RouteKeyEvent(down) = read_request(&mut stream) else {
                    panic!("expected key-down route request");
                };
                assert_eq!(down.phase, KeyEventPhase::Down);
                write_response(
                    &mut stream,
                    &EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                        code: yivacy_ipc::engine::error_code::RESOURCE_LIMIT,
                    }),
                );

                let EngineRequest::RouteKeyEvent(up) = read_request(&mut stream) else {
                    panic!("expected key-up route request");
                };
                assert_eq!(up.phase, KeyEventPhase::Up);
                write_response(
                    &mut stream,
                    &EngineResponse::KeyDecision(yivacy_ipc::engine::KeyDecisionResponse {
                        disposition: yivacy_ipc::engine::KeyDisposition::Consume,
                        effect: None,
                        view: None,
                    }),
                );
            });

            let (apartment, thread_manager, context) = create_tsf_context()
                .expect("TSF should create a document manager context");
            let state = SharedState::new("resource-limit-key-route".to_owned());
            let client = EngineClient::start("resource-limit-key-route").unwrap();
            assert!(client.wait_connected(Duration::from_secs(2)));
            *state.engine.borrow_mut() = Some(client);

            let key = 0xfeedusize;
            let preedit_utf16: Vec<u16> = "ni".encode_utf16().collect();
            let unadvised = Rc::new(Cell::new(0));
            let layout_source: ITfSource = ResourceLimitRouteTestSource {
                unadvised: Rc::clone(&unadvised),
                _lifetime: ObjectLifetime::new(),
            }
            .into();
            state.active_context.borrow_mut().replace(ContextState {
                key,
                _context: context,
                document_manager: None,
                attached: true,
                view: Some(SessionView {
                    composing: true,
                    preedit_utf16: preedit_utf16.clone(),
                    cursor_utf16: 2,
                    commit_utf16: None,
                    end_composition: false,
                    teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
                    candidates_selectable: false,
                    candidate_update: yivacy_ipc::engine::CandidateUpdateKind::Replace,
                    candidates: Vec::new(),
                }),
                composition: Rc::new(RefCell::new(CompositionSlot::default())),
                anchor: Rc::new(RefCell::new(RECT::default())),
                cursor_utf16: Rc::new(Cell::new(2)),
                layout_source,
                layout_sink_cookie: 1,
            });
            state.presenter.set_visible_for_test(true);

            let make_request = |phase| {
                EngineRequest::RouteKeyEvent(yivacy_ipc::engine::KeyRouteRequest {
                    stroke: yivacy_ipc::engine::KeyStrokeView {
                        virtual_key: VK_OEM_COMMA,
                        scan_code: 0,
                        extended: false,
                        repeat: false,
                        caps_lock: false,
                        unicode: Some(','),
                        modifiers: yivacy_ipc::engine::KeyModifiers(0),
                    },
                    phase,
                    context: yivacy_ipc::engine::KeyContext {
                        input_mode: yivacy_ipc::engine::InputMode::Chinese,
                        viewport: None,
                        navigation_pending: false,
                    },
                })
            };

            assert!(state.route_key_event(key, make_request(KeyEventPhase::Down)));
            assert!(state.route_key_event(key, make_request(KeyEventPhase::Up)));

            {
                let active = state.active_context.borrow();
                let active = active.as_ref().unwrap();
                assert!(active.attached);
                assert_eq!(active.view.as_ref().unwrap().preedit_utf16, preedit_utf16);
                assert!(active.composing());
                assert!(state.presenter.is_visible());
                assert_eq!(unadvised.get(), 0);
            }

            state.engine.borrow_mut().take();
            state.active_context.borrow_mut().take();
            assert_eq!(unadvised.get(), 1);
            drop(state);
            server.join().unwrap();
            assert_eq!(DllCanUnloadNow(), S_OK);
            drop(thread_manager);
            drop(apartment);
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
    (language_bar) => {
        use super::{InputMode, LanguageBarState};
        use windows::Win32::UI::TextServices::{
            TF_CONVERSIONMODE_ALPHANUMERIC, TF_CONVERSIONMODE_NATIVE,
        };

        #[test]
        fn missing_compartment_values_keep_the_chinese_open_defaults() {
            let state = LanguageBarState::default();

            assert!(!state.update_from_values(None, None));
            assert_eq!(state.mode(), InputMode::Chinese);
            assert!(state.input_open());
            assert_eq!(state.generation(), 0);
        }

        #[test]
        fn conversion_and_open_values_refresh_independently() {
            let state = LanguageBarState::default();

            assert!(state.update_from_values(Some(TF_CONVERSIONMODE_NATIVE as i32), Some(0)));
            assert_eq!(state.mode(), InputMode::Chinese);
            assert!(!state.input_open());
            assert_eq!(state.generation(), 1);

            assert!(state.update_from_values(
                Some(TF_CONVERSIONMODE_ALPHANUMERIC as i32),
                Some(1)
            ));
            assert_eq!(state.mode(), InputMode::English);
            assert!(state.input_open());
            assert_eq!(state.generation(), 2);
        }

        #[test]
        fn an_unavailable_compartment_value_preserves_the_last_observed_state() {
            let state = LanguageBarState::default();
            state.update_from_values(None, Some(0));

            assert!(!state.update_from_values(None, None));
            assert_eq!(state.mode(), InputMode::Chinese);
            assert!(!state.input_open());
        }
    };
}

macro_rules! yivacy_tests {
    (candidate_ui) => {
        use super::*;
        use yivacy_ipc::CandidateItem;
        use windows::Win32::UI::TextServices::{IEnumTfUIElements, ITfUIElement, ITfUIElementMgr_Impl, ITfCandidateListUIElement};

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
            fn BeginUIElement(&self, element: Ref<ITfUIElement>, show: *mut windows::core::BOOL, id: *mut u32) -> windows::core::Result<()> {
                let element = element.ok()?.clone();
                let list: ITfCandidateListUIElement = element.cast()?;
                assert_eq!(unsafe { list.GetCount()? }, 16);
                self.element.replace(Some(element));
                self.events.borrow_mut().push("begin");
                unsafe { *show = (!self.draw).into(); *id = 42; }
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
            fn EnumUIElements(&self) -> windows::core::Result<IEnumTfUIElements> { Err(E_FAIL.into()) }
        }

        #[test]
        fn host_negotiates_queries_selects_and_releases_the_candidate_element() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            for draw in [true, false] {
                let owner = state();
                *owner.candidate_ui.model.borrow_mut() = model();
                let events = Rc::new(RefCell::new(Vec::new()));
                let manager: ITfUIElementMgr = Host { draw, element: RefCell::new(None), events: events.clone() }.into();
                owner.begin_candidate_ui(manager.clone());
                assert_eq!(owner.custom_candidate_ui(), !draw);
                let element = unsafe { manager.GetUIElement(42).unwrap() };
                let behavior: ITfCandidateListUIElementBehavior = element.cast().unwrap();
                let list: ITfCandidateListUIElement = element.cast().unwrap();
                assert_eq!(unsafe { list.GetUpdatedFlags().unwrap() }, UPDATED);
                let mut selection = u32::MAX;
                let result = unsafe { (Interface::vtable(&list).GetSelection)(Interface::as_raw(&list), &mut selection) };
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
                assert!(matches!(owner.candidate_ui.actions.borrow().front(), Some((_, CandidateAction::Select { candidate_id: 108 }))));
                owner.candidate_ui.actions.borrow_mut().clear();
                owner.candidate_ui.model.borrow_mut().snapshot.selectable = false;
                assert!(unsafe { behavior.Finalize() }.is_err());
                unsafe { behavior.Abort().unwrap(); }
                assert!(matches!(owner.candidate_ui.actions.borrow().front(), Some((_, CandidateAction::Cancel))));
                owner.notify_candidate_ui(UPDATED);
                assert!(owner.navigate_host_candidates(CandidateNav::Move { delta: 1 }));
                unsafe {
                    assert_eq!(list.GetUpdatedFlags().unwrap() & TF_CLUIE_STRING, 0);
                    assert_eq!(list.GetSelection().unwrap(), 9);
                    let shown = owner.candidate_ui.model.borrow().custom_snapshot(true);
                    assert_eq!(shown.selected_id, Some(109));
                    assert!(shown.visible);
                    assert!(!owner.candidate_ui.model.borrow().custom_snapshot(false).visible);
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

        #[test]
        fn text_service_exposes_extended_and_ordinary_activation_interfaces() {
            let _guard = COM_TEST_LOCK.lock().unwrap();
            use windows::Win32::UI::TextServices::{ITfTextInputProcessorEx, ITfTextInputProcessor};
            let service: ITfTextInputProcessorEx = TextService { _lifetime: ObjectLifetime::new(), state: state(), notifier: RefCell::new(None) }.into();
            assert!(service.cast::<ITfTextInputProcessor>().is_ok());
        }

        fn model() -> CandidateModel {
            let mut model = CandidateModel::default();
            model.update(CandidateSnapshot {
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect::default(),
                candidates: (0..16).map(|index| CandidateItem {
                    id: 100 + index,
                    ordinal: index as u16 + 1,
                    text: format!("candidate {index}"),
                    annotation: None,
                }).collect(),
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
            assert_eq!(CandidateModel::default().custom_snapshot(true).selected_id, None);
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
            ITfCompartment, ITfCompartment_Impl, ITfCompartmentMgr_Impl,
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
                }.into();
                assert_eq!(compartments_disable_input(&manager), expected);
            }
        }
    };
    (data) => {
        use super::ensure_layout;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn temporary_data_root() -> std::path::PathBuf {
            std::env::temp_dir().join(format!(
                "yivacy-tsf-data-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
        }

        #[test]
        fn layout_creates_data_directories_without_config_or_runtime() {
            let root = temporary_data_root();
            ensure_layout(&root).unwrap();

            for name in ["dictionaries", "logs", "tmp"] {
                assert!(root.join(name).is_dir());
            }
            assert!(!root.join("runtime").exists());
            assert!(!root.join("config").exists());

            std::fs::remove_dir_all(root).unwrap();
        }

    };
    (bridge) => {
        use super::{
            ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
            letter_from_virtual_key, literal_commit_view, virtual_key, CandidateRefresh,
            CandidateNavigation, CandidateVisibility, TsfKeyEvent,
        };
        use yivacy_ipc::engine::{KeyEventPhase, SessionView};
        use yivacy_ipc::{CandidateItem, CandidateViewport, ScreenRect};

        fn candidate(id: u32, ordinal: u16, text: &str) -> CandidateItem {
            CandidateItem {
                id,
                ordinal,
                text: text.to_owned(),
                annotation: None,
            }
        }

        fn view(composing: bool, candidates: Vec<CandidateItem>) -> SessionView {
            let preedit_utf16 = if composing {
                "shu".encode_utf16().collect()
            } else {
                Vec::new()
            };
            SessionView {
                composing,
                cursor_utf16: preedit_utf16.len() as u32,
                preedit_utf16,
                commit_utf16: None,
                end_composition: !composing,
                candidates_selectable: true,
                candidates,
            }
        }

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
        fn navigation_waits_for_the_new_page_before_resolving_enter_or_digits() {
            let old = CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 0, page_index: 0, page_count: 2,
                visible_ids: vec![1, 2], selected_id: Some(2),
            };
            let mut navigation = CandidateNavigation::default();
            navigation.begin(1);
            let enter = TsfKeyEvent { virtual_key: virtual_key::ENTER, ..Default::default() };
            assert!(navigation.push(enter));
            let typed_down = TsfKeyEvent::text('1');
            assert!(navigation.push(typed_down));
            let typed_up = TsfKeyEvent {
                phase: KeyEventPhase::Up,
                ..typed_down
            };
            assert!(navigation.push(typed_up));
            assert!(navigation.has_queued_key_down(typed_up));
            let shifted_down = TsfKeyEvent {
                phase: KeyEventPhase::Down,
                virtual_key: 0xbc,
                unicode: Some('<'),
                modifiers: yivacy_ipc::engine::KeyModifiers(yivacy_ipc::engine::KeyModifiers::SHIFT),
                ..Default::default()
            };
            assert!(navigation.push(shifted_down));
            let shift_up = TsfKeyEvent {
                phase: KeyEventPhase::Up,
                virtual_key: virtual_key::SHIFT,
                ..Default::default()
            };
            assert!(navigation.has_queued_shifted_key_down());
            assert!(navigation.push(shift_up));
            assert!(!navigation.acknowledge(old.navigation_id));
            assert!(navigation.take_ready_keys().is_empty());

            let new = CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 1, page_index: 1, visible_ids: vec![10, 11],
                selected_id: Some(11), ..old.clone()
            };
            assert!(navigation.acknowledge(new.navigation_id));
            let keys = navigation.take_ready_keys();
            assert_eq!(
                keys,
                vec![enter, typed_down, typed_up, shifted_down, shift_up]
            );
            assert_eq!(navigation.current_viewport(Some(&new)), Some(&new));

            navigation.begin(2);
            assert!(!navigation.acknowledge(new.navigation_id));
            assert_eq!(navigation.current_viewport(Some(&new)), None);
            assert!(navigation.acknowledge(2));
        }

        #[test]
        fn deferred_keys_stay_ordered_across_view_updates_and_are_bounded() {
            let mut navigation = CandidateNavigation::default();
            navigation.begin(1);
            for _ in 0..64 { assert!(navigation.push(TsfKeyEvent::text('a'))); }
            assert!(!navigation.push(TsfKeyEvent::text('b')));
            assert!(navigation.take_ready_keys().is_empty());
            assert!(navigation.acknowledge(1));
            navigation.reset_view();
            assert_eq!(navigation.take_ready_keys(), vec![TsfKeyEvent::text('a'); 64]);
            navigation.begin(1);
            assert!(navigation.push(TsfKeyEvent::text('b')));
            navigation.clear();
            assert!(navigation.take_ready_keys().is_empty());
            assert!(!navigation.pending());
        }

        #[test]
        fn a_literal_commit_inserts_the_pending_preedit_verbatim() {
            let preedit: Vec<u16> = "shu".encode_utf16().collect();
            let view = literal_commit_view(preedit.clone(), 3);
            assert!(view.validate().is_ok());
            assert_eq!(view.commit_utf16, Some(preedit.clone()));
            assert_eq!(view.preedit_utf16, preedit);
            assert!(view.end_composition);
            assert!(!view.composing);
            assert_eq!(view.cursor_utf16, 3);
            // The document write is the same pre-edit, so ending a composition never
            // loses what the user typed, and the surface hides with it.
            let snapshot = candidate_snapshot(&view, ScreenRect::default());
            assert!(!snapshot.visible);

            // A cursor past the pre-edit cannot produce an invalid update.
            let clamped = literal_commit_view("shu".encode_utf16().collect(), 99);
            assert_eq!(clamped.cursor_utf16, 3);
            assert!(clamped.validate().is_ok());
        }

        #[test]
        fn letter_case_follows_the_uppercase_state() {
            assert_eq!(letter_from_virtual_key(0x41, false, false), Some('a'));
            assert_eq!(letter_from_virtual_key(0x41, true, false), Some('A'));
            assert_eq!(letter_from_virtual_key(0x41, false, true), Some('A'));
            assert_eq!(letter_from_virtual_key(0x41, true, true), Some('a'));
            assert_eq!(letter_from_virtual_key(b'1' as u16, true, true), None);
            assert_eq!(ascii_from_virtual_key(0x41), Some('a'));
            assert_eq!(ascii_from_virtual_key(b'7' as u16), Some('7'));
            assert_eq!(ascii_from_virtual_key(0xbb), None);
        }

        #[test]
        fn an_ended_view_hides_the_candidate_surface() {
            let view = ended_view();
            assert!(view.validate().is_ok());
            let snapshot = candidate_snapshot(&view, ScreenRect::default());
            assert!(!snapshot.visible);
            assert!(snapshot.candidates.is_empty());
        }

        #[test]
        fn candidate_snapshot_preserves_candidate_ids_anchor_and_visibility() {
            let snapshot = candidate_snapshot(
                &view(true, vec![candidate(4, 1, "书"), candidate(5, 2, "数")]),
                ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
            );
            assert!(snapshot.visible);
            assert_eq!(snapshot.candidates[0].id, 4);
            assert_eq!(snapshot.anchor.bottom, 40);

            let empty_page = candidate_snapshot(&view(true, Vec::new()), ScreenRect::default());
            assert!(empty_page.visible, "an empty page still permits display once content arrives");
            assert!(empty_page.candidates.is_empty());
            assert!(empty_page.selectable);

            let waiting_view = SessionView {
                candidates_selectable: false,
                ..view(true, vec![candidate(4, 1, "旧候选")])
            };
            let waiting = candidate_snapshot(&waiting_view, ScreenRect::default());
            assert!(waiting.visible);
            assert!(!waiting.selectable);

            let ended = candidate_snapshot(&view(false, Vec::new()), ScreenRect::default());
            assert!(!ended.visible);
        }

        #[test]
        fn candidate_visibility_follows_content_and_document_focus_events() {
            let mut visibility = CandidateVisibility::default();
            assert!(!visibility.on_document_focus(true));

            assert!(visibility.on_view_update(true));
            assert!(!visibility.on_document_focus(false));
            // Returning to the old document does not restore the ended surface.
            assert!(!visibility.on_document_focus(true));
            // A later content update starts a fresh visible composition.
            assert!(visibility.on_view_update(true));
            assert!(!visibility.on_view_update(false));
        }

        #[test]
        fn candidate_visibility_host_termination_matches_composition_state() {
            let mut visibility = CandidateVisibility::default();
            assert!(visibility.on_view_update(true));
            assert!(visibility.on_composition_terminated(true));
            assert!(!visibility.on_composition_terminated(false));

            assert!(!visibility.on_document_focus(true));
            assert!(!visibility.on_service_focus_lost());
        }

        #[test]
        fn cached_state_is_only_valid_for_the_same_live_connection() {
            assert!(!connection_changed(3, 3, true));
            assert!(connection_changed(3, 3, false));
            assert!(connection_changed(3, 4, true));
            assert!(connection_changed(0, 1, true));
        }

    };
    (engine_client) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::time::Instant;
        use yivacy_ipc::engine::{
            decode_engine_request, encode_engine_response, EngineStatus, HelloResponse,
            InputInterruptRequest, InputInterruptResponse, InputMode, KeyContext,
            KeyDecisionResponse, KeyDisposition, KeyEventPhase, KeyRouteRequest, KeyStrokeView,
            SessionView, StatusResponse, UpdateResponse,
        };

        #[test]
        fn default_engine_request_timeout_is_five_seconds() {
            assert_eq!(DEFAULT_REQUEST_TIMEOUT, Duration::from_secs(5));
            assert_eq!(KEY_ROUTE_TIMEOUT, Duration::from_secs(5));
        }

        #[test]
        fn paged_candidate_response_over_real_pipe_restores_the_full_ordered_view() {
            use yivacy_ipc::engine::{
                AttachRequest, CandidatePageResponse, EngineResponse, UpdateResponse,
            };
            use yivacy_ipc::CandidateItem;

            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Attach(_)));

                let candidates: Vec<_> = (1..=5_422)
                    .map(|id| CandidateItem {
                        id,
                        ordinal: (id % u32::from(u16::MAX)) as u16,
                        text: format!("候选词条{id:05}内容扩展"),
                        annotation: Some("shufupack".to_owned()),
                    })
                    .collect();
                let oversized = EngineResponse::Update(UpdateResponse {
                    view: SessionView {
                        composing: true,
                        preedit_utf16: vec![115, 104, 117],
                        cursor_utf16: 3,
                        commit_utf16: None,
                        end_composition: false,
                        candidates_selectable: true,
                        candidates: candidates.clone(),
                    },
                });
                assert!(encode_engine_response(&oversized).is_err());

                let page_size = yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
                for page in candidates[..candidates.len() - candidates.len() % page_size]
                    .chunks(page_size)
                {
                    write_response(
                        &mut stream,
                        &EngineResponse::CandidatePage(CandidatePageResponse {
                            candidates: page.to_vec(),
                        }),
                    );
                }
                let tail_start = candidates.len() - candidates.len() % page_size;
                write_response(
                    &mut stream,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: true,
                            preedit_utf16: vec![115, 104, 117],
                            cursor_utf16: 3,
                            commit_utf16: None,
                            end_composition: false,
                            candidates_selectable: true,
                            candidates: candidates[tail_start..].to_vec(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe(
                "candidate-pages-test",
                Duration::from_secs(4),
                name,
            )
            .expect("start engine client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let response = client
                .request(&EngineRequest::Attach(AttachRequest {}))
                .expect("candidate response pages are assembled");
            let EngineResponse::Update(update) = response else {
                panic!("expected update response");
            };
            assert_eq!(update.view.candidates.len(), 5_422);
            assert_eq!(update.view.candidates[0].id, 1);
            assert_eq!(update.view.candidates[5_421].id, 5_422);
            assert_eq!(update.view.candidates[2_000].text, "候选词条02001内容扩展");
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn interrupted_candidate_pages_are_discarded_before_reconnect() {
            use yivacy_ipc::engine::{
                AttachRequest, CandidatePageResponse, EngineResponse, UpdateResponse,
            };
            use yivacy_ipc::CandidateItem;

            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Attach(_)));
                write_response(
                    &mut first,
                    &EngineResponse::CandidatePage(CandidatePageResponse {
                        candidates: vec![CandidateItem {
                            id: 777,
                            ordinal: 777,
                            text: "旧页候选".to_owned(),
                            annotation: None,
                        }],
                    }),
                );
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Attach(_)));
                write_response(
                    &mut second,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: false,
                            preedit_utf16: Vec::new(),
                            cursor_utf16: 0,
                            commit_utf16: None,
                            end_composition: true,
                            candidates_selectable: true,
                            candidates: Vec::new(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe(
                "candidate-pages-interrupt-test",
                Duration::from_secs(2),
                name,
            )
            .expect("start engine client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(client
                .request(&EngineRequest::Attach(AttachRequest {}))
                .is_err());
            assert!(client.wait_connected(Duration::from_secs(2)));
            let response = client
                .request(&EngineRequest::Attach(AttachRequest {}))
                .expect("reconnected request");
            let EngineResponse::Update(update) = response else {
                panic!("expected update response");
            };
            assert!(update.view.candidates.is_empty());
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn poisoned_connection_is_recovered_before_the_next_greeting() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
            });

            let shared = Arc::new(Shared {
                pipe_name: name,
                client_id: "poison-recovery-test".to_owned(),
                connection: Mutex::new(None),
                interrupt_connection: Mutex::new(None),
                connected: std::sync::atomic::AtomicBool::new(false),
                generation: AtomicU64::new(0),
                stop: std::sync::atomic::AtomicBool::new(false),
                active_stream: Mutex::new(None),
            });

            super::greet(&shared);
            assert!(shared.connected.load(Ordering::Acquire));
            assert_eq!(shared.generation.load(Ordering::Acquire), 1);

            let poison_shared = Arc::clone(&shared);
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _guard = poison_shared.connection.lock().unwrap();
                panic!("poison connection mutex for recovery test");
            }));
            assert!(panic.is_err());
            assert!(shared.connection.is_poisoned());

            super::probe(&shared);
            assert!(!shared.connection.is_poisoned());
            assert!(!shared.connected.load(Ordering::Acquire));

            super::greet(&shared);
            assert!(shared.connected.load(Ordering::Acquire));
            assert_eq!(shared.generation.load(Ordering::Acquire), 2);
            server.join().unwrap();
        }

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

        fn pipe_name() -> String {
            let id = NEXT_PIPE.fetch_add(1, Ordering::Relaxed);
            format!(
                r"\\.\pipe\YivacyEngineClientTest-{}-{id}",
                std::process::id()
            )
        }

        fn accept(name: &str, first: bool) -> PipeStream {
            PipeStream::server(name, first).expect("create test named pipe")
        }

        fn read_request(stream: &mut PipeStream) -> EngineRequest {
            let frame = read_frame_timeout(stream, Duration::from_secs(3))
                .expect("read request frame")
                .expect("request frame is present");
            decode_engine_request(&frame).expect("decode request")
        }

        fn write_response(stream: &mut PipeStream, response: &EngineResponse) {
            let bytes = encode_engine_response(response).expect("encode response");
            write_frame_timeout(stream, &bytes, Duration::from_secs(3)).expect("write response frame");
        }

        fn greet(stream: &mut PipeStream) {
            assert!(matches!(read_request(stream), EngineRequest::Hello(_)));
            write_response(
                stream,
                &EngineResponse::Hello(HelloResponse {
                    started_ms: 1,
                }),
            );
        }

        fn status(generation: u64) -> EngineResponse {
            EngineResponse::Status(StatusResponse {
                status: EngineStatus {
                    engine_commit: "abcdef0".to_owned(),
                    started_ms: 1,
                    config_generation: generation,
                    learning_available: true,
                    learning_accepted: 0,
                    learning_persisted: 0,
                    learning_pending: 0,
                    pack_id: None,
                    dictionary_size: 0,
                    session_count: 0,
                    clients: Vec::new(),
                },
            })
        }

        fn hello_required() -> EngineResponse {
            EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                code: error_code::HELLO_REQUIRED,
            })
        }

        #[test]
        fn mismatched_response_type_is_rejected() {
            let input = EngineRequest::Input(yivacy_ipc::engine::InputRequest {
                action: yivacy_ipc::engine::EngineAction::Backspace,
            });
            assert!(matches!(
                validate_response(&input, EngineResponse::Ack),
                Err(EngineClientError::Contract(_))
            ));
            assert!(matches!(
                validate_response(
                    &EngineRequest::Apply(yivacy_ipc::engine::RuntimeConfig {
                        dictionary_ids: Vec::new(),
                        default_dictionary_enabled: true,
                        learning_enabled: true,
                        max_correction_edits: 1,
                        log_level: "info".to_owned(),
                        key_mappings: Vec::new(),
                    }),
                    EngineResponse::Ack
                ),
                Err(EngineClientError::Contract(_))
            ));
        }

        #[test]
        fn key_route_client_forwards_both_phases_and_accepts_engine_dispositions() {
            let name = pipe_name();
            let server_name = name.clone();
            let make_request = |phase| {
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    stroke: KeyStrokeView {
                        virtual_key: 0xbc,
                        scan_code: 0x33,
                        extended: false,
                        repeat: false,
                        caps_lock: false,
                        unicode: Some('<'),
                        modifiers: yivacy_ipc::engine::KeyModifiers(
                            yivacy_ipc::engine::KeyModifiers::SHIFT,
                        ),
                    },
                    phase,
                    context: KeyContext {
                        input_mode: InputMode::Chinese,
                        viewport: None,
                        navigation_pending: false,
                    },
                })
            };
            let server_down = make_request(KeyEventPhase::Down);
            let server_up = make_request(KeyEventPhase::Up);
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                for expected in [server_down, server_up] {
                    assert_eq!(read_request(&mut stream), expected);
                    write_response(
                        &mut stream,
                        &EngineResponse::KeyDecision(KeyDecisionResponse {
                            disposition: KeyDisposition::Consume,
                            effect: None,
                            view: None,
                        }),
                    );
                }
            });

            let client = EngineClient::start_on_pipe(
                "key-phase-test",
                Duration::from_secs(2),
                name,
            )
            .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                assert_eq!(
                    client.route_key(&make_request(phase)).unwrap(),
                    EngineResponse::KeyDecision(KeyDecisionResponse {
                        disposition: KeyDisposition::Consume,
                        effect: None,
                        view: None,
                    })
                );
            }

            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn sideband_interrupt_runs_while_a_refresh_owns_the_main_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                assert!(matches!(
                    read_request(&mut main),
                    EngineRequest::RefreshCandidates { refresh_id: 9 }
                ));

                let mut sideband = accept(&server_name, false);
                assert_eq!(
                    read_request(&mut sideband),
                    EngineRequest::InputInterrupt(InputInterruptRequest {
                        composing: true,
                        client_id: "sideband-test".to_owned(),
                        refresh_id: 9,
                        stroke: KeyStrokeView {
                            virtual_key: u16::from(b'A'),
                            unicode: Some('a'),
                            ..KeyStrokeView::default()
                        },
                        input_mode: InputMode::Chinese,
                        phase: KeyEventPhase::Down,
                    })
                );
                write_response(
                    &mut sideband,
                    &EngineResponse::InputInterrupt(InputInterruptResponse {
                        invalidates_refresh: true,
                        cancellation_requested: true,
                    }),
                );
                write_response(
                    &mut main,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: true,
                            preedit_utf16: "shu".encode_utf16().collect(),
                            cursor_utf16: 3,
                            commit_utf16: None,
                            end_composition: false,
                            candidates_selectable: false,
                            candidates: Vec::new(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe(
                "sideband-test",
                Duration::from_secs(2),
                name,
            )
            .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let handle = client.request_handle();
            let refresh = thread::spawn(move || {
                handle.request(&EngineRequest::RefreshCandidates { refresh_id: 9 })
            });

            let interrupted = client
                .interrupt_input(
                    9,
                    KeyStrokeView {
                        virtual_key: u16::from(b'A'),
                        unicode: Some('a'),
                        ..KeyStrokeView::default()
                    },
                    InputMode::Chinese,
                    KeyEventPhase::Down,
                    true,
                )
                .expect("sideband request should bypass the refresh lock");
            assert!(interrupted.invalidates_refresh);
            assert!(interrupted.cancellation_requested);
            assert!(matches!(refresh.join().unwrap(), Ok(EngineResponse::Update(_))));

            drop(client);
            server.join().unwrap();
        }

        fn probe_until_disconnected(client: &EngineClient) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while client.health().connected && Instant::now() < deadline {
                // The monitor may briefly own the connection, causing probe to skip.
                probe(&client.shared);
                thread::yield_now();
            }
            assert!(!client.health().connected);
        }

        fn wait_for_generation(client: &EngineClient, generation: u64) -> bool {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                let health = client.health();
                if health.connected && health.generation >= generation {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        }

        #[test]
        fn hanging_request_times_out_and_drops_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let (received_tx, received_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                received_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });

            let client = EngineClient::start_on_pipe("hang-test", Duration::from_millis(80), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let started = Instant::now();
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Timeout)
            ));
            assert!(started.elapsed() < Duration::from_millis(500));
            received_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(!client.health().connected);

            release_tx.send(()).unwrap();
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn late_reply_on_timed_out_pipe_cannot_answer_the_next_request() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Status));
                thread::sleep(Duration::from_millis(180));
                let _ = write_frame_timeout(
                    &mut first,
                    &encode_engine_response(&status(1)).unwrap(),
                    Duration::from_secs(1),
                );
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Status));
                write_response(&mut second, &status(2));
            });

            let client = EngineClient::start_on_pipe("late-test", Duration::from_millis(70), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Timeout)
            ));
            assert!(wait_for_generation(&client, 2));
            let response = client
                .request(&EngineRequest::Status)
                .expect("second request");
            let EngineResponse::Status(response) = response else {
                panic!("expected status response");
            };
            assert_eq!(response.status.config_generation, 2);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn malformed_probe_response_disconnects_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                write_frame_timeout(&mut stream, b"{", Duration::from_secs(1)).unwrap();
            });

            let client = EngineClient::start_on_pipe("probe-format-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            probe_until_disconnected(&client);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn hello_required_probe_response_disconnects_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                write_response(&mut stream, &hello_required());
            });

            let client = EngineClient::start_on_pipe("probe-hello-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            probe_until_disconnected(&client);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn hello_required_response_disconnects_and_monitor_greets_again() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Status));
                write_response(&mut first, &hello_required());
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Status));
                write_response(&mut second, &status(2));
            });

            let client = EngineClient::start_on_pipe("hello-required-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Backend(error_code::HELLO_REQUIRED))
            ));
            assert!(!client.health().connected);
            assert!(wait_for_generation(&client, 2));
            let response = client
                .request(&EngineRequest::Status)
                .expect("request after greeting");
            assert!(matches!(response, EngineResponse::Status(_)));
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn drop_cancels_a_monitor_probe_waiting_for_the_server() {
            let name = pipe_name();
            let server_name = name.clone();
            let (probe_tx, probe_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                probe_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });

            let client = EngineClient::start_on_pipe("drop-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(probe_rx.recv_timeout(Duration::from_secs(4)).is_ok());
            let started = Instant::now();
            drop(client);
            assert!(started.elapsed() < Duration::from_secs(1));
            release_tx.send(()).unwrap();
            server.join().unwrap();
        }

    };
    (notify) => {
        use super::ThreadNotifier;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };

        /// Dispatches the messages this thread already has, then yields briefly.
        fn pump_once() {
            let mut message = MSG::default();
            let mut dispatched = false;
            // SAFETY: the message is written by this call before it is dispatched.
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                // SAFETY: the message came from this thread's queue.
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                dispatched = true;
            }
            if !dispatched {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        #[test]
        fn a_posted_wake_runs_the_callback_on_the_owning_thread() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");

            assert!(notifier.waker().wake());
            let deadline = Instant::now() + Duration::from_secs(5);
            while runs.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                pump_once();
            }
            assert_eq!(runs.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn a_dropped_notifier_stops_its_callback() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");
            let waker = notifier.waker();
            drop(notifier);

            assert!(!waker.wake(), "a destroyed window cannot be woken");
            pump_once();
            assert_eq!(runs.load(Ordering::SeqCst), 0);
        }

    };
    (transport) => {
        use super::{CandidateTransport, OutboundMessage, OutboundQueue, QueuePush};
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::sync::mpsc::{self, Receiver};
        use std::sync::Arc;
        use std::thread::{self, JoinHandle};
        use std::time::{Duration, Instant};
        use yivacy_ipc::{
            decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
            CandidateNav, CandidateSnapshot, CandidateViewport, ScreenRect, UiMessage,
        };
        use yivacy_winpipe::{read_frame, write_frame, PipeError, PipeStream};

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

        struct UiListener {
            stop: Arc<AtomicBool>,
            accepted: Receiver<PipeStream>,
            worker: Option<JoinHandle<()>>,
        }

        impl UiListener {
            fn start(name: String) -> Self {
                let stop = Arc::new(AtomicBool::new(false));
                let worker_stop = Arc::clone(&stop);
                let (accepted_tx, accepted) = mpsc::channel();
                let worker = thread::spawn(move || {
                    let mut first_instance = true;
                    while !worker_stop.load(Ordering::Acquire) {
                        match PipeStream::server_timeout(&name, first_instance, Duration::from_millis(100))
                        {
                            Ok(stream) => {
                                first_instance = false;
                                if accepted_tx.send(stream).is_err() {
                                    break;
                                }
                            }
                            Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut => {}
                            Err(_) if worker_stop.load(Ordering::Acquire) => break,
                            Err(_) => thread::sleep(Duration::from_millis(20)),
                        }
                    }
                });
                Self {
                    stop,
                    accepted,
                    worker: Some(worker),
                }
            }

            fn accept(&self) -> UiPeer {
                let stream = self
                    .accepted
                    .recv_timeout(Duration::from_secs(4))
                    .expect("TSF client connects to the UI listener");
                UiPeer::new(stream)
            }
        }

        impl Drop for UiListener {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
            }
        }

        struct UiPeer {
            stream: PipeStream,
            client_id: String,
        }

        impl UiPeer {
            fn new(mut stream: PipeStream) -> Self {
                let hello = read_message(&mut stream);
                let client_id = match hello {
                    UiMessage::Hello { client_id } => {
                        assert!(client_id.starts_with("tsf-"));
                        client_id
                    }
                    other => panic!("expected TSF Hello, got {other:?}"),
                };
                Self { stream, client_id }
            }

            fn send(&mut self, message: CandidateMessage) -> Result<(), PipeError> {
                let bytes = encode_ui_message(&UiMessage::Candidate(message)).unwrap();
                write_frame(&mut self.stream, &bytes)
            }

            fn receive(&mut self) -> CandidateMessage {
                match read_message(&mut self.stream) {
                    UiMessage::Candidate(message) => message,
                    other => panic!("expected candidate message, got {other:?}"),
                }
            }
        }

        fn read_message(stream: &mut PipeStream) -> UiMessage {
            let frame = read_frame(stream)
                .expect("pipe frame reads")
                .expect("peer is connected");
            decode_ui_message(&frame).expect("valid UI protocol frame")
        }

        fn pipe_name() -> String {
            format!(
                r"\\.\pipe\YivacyTest.Candidate.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn snapshot() -> CandidateSnapshot {
            CandidateSnapshot {
                selected_id: None,
                visible: true,
                selectable: true,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: vec![yivacy_ipc::CandidateItem {
                    id: 4,
                    ordinal: 1,
                    text: "书".to_owned(),
                    annotation: None,
                }],
            }
        }

        fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if predicate() {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(predicate(), "condition was not reached before timeout");
        }

        #[test]
        fn large_candidate_snapshots_are_sent_as_ordered_transfer_pages() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).unwrap();
            let mut ui = listener.accept();
            let mut state = snapshot();
            state.candidates = (1..=4_096).map(|id| yivacy_ipc::CandidateItem {
                id,
                ordinal: id as u16,
                text: "字".to_owned(),
                annotation: None,
            }).collect();
            assert!(transport.send_snapshot(state.clone()));
            let mut received = Vec::new();
            loop {
                match ui.receive() {
                    CandidateMessage::CandidatePage { candidates } => {
                        assert_eq!(candidates.len(), yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                        received.extend(candidates);
                    }
                    CandidateMessage::Snapshot { mut snapshot } => {
                        received.append(&mut snapshot.candidates);
                        snapshot.candidates = received;
                        assert_eq!(snapshot, state);
                        break;
                    }
                    other => panic!("unexpected candidate transfer: {other:?}"),
                }
            }
        }

        #[test]
        fn connects_to_ui_and_exchanges_snapshots_intents_actions_and_viewports() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, bound) = CandidateTransport::start_at(&name).expect("client starts");
            assert_eq!(bound, name);
            let mut ui = listener.accept();
            let client_id = ui.client_id.clone();

            assert!(transport.send_snapshot(snapshot()));
            match ui.receive() {
                CandidateMessage::Snapshot { snapshot } => assert!(snapshot.visible),
                other => panic!("unexpected frame {other:?}"),
            }

            let intent = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            assert!(transport.send_intent(intent.clone()));
            assert_eq!(
                ui.receive(),
                CandidateMessage::Intent {
                    intent: intent.clone()
                }
            );

            let woken = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&woken);
            transport.set_action_waker(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            let action = CandidateAction::Select {
                candidate_id: 4,
            };
            ui.send(CandidateMessage::Action {
                action: action.clone(),
            })
            .unwrap();
            wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 1);
            assert_eq!(transport.drain_actions(), vec![action]);
            assert!(transport.drain_actions().is_empty());

            let viewport = CandidateViewport {
                page_starts: vec![0],
                navigation_id: 0,
                page_index: 0,
                page_count: 1,
                visible_ids: vec![4],
                selected_id: Some(4),
            };
            ui.send(CandidateMessage::Viewport {
                viewport: viewport.clone(),
            })
            .unwrap();
            let mut received = Vec::new();
            wait_until(Duration::from_secs(2), || {
                received = transport.drain_viewports();
                !received.is_empty()
            });
            assert_eq!(received, vec![viewport]);
            wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 2);

            drop(transport);
            drop(ui);
            drop(listener);
            assert!(!client_id.is_empty());
        }

        #[test]
        fn reconnect_replays_the_latest_snapshot_after_the_ui_disconnects() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");

            let mut first = listener.accept();
            assert!(transport.send_snapshot(snapshot()));
            assert!(matches!(
                first.receive(),
                CandidateMessage::Snapshot { snapshot } if snapshot.visible
            ));
            let anchor = ScreenRect { left: 50, top: 60, right: 70, bottom: 80 };
            assert!(transport.send_anchor(anchor));
            assert_eq!(first.receive(), CandidateMessage::Anchor { anchor });
            let first_client_id = first.client_id.clone();
            let disconnected_at = Instant::now();
            drop(first);

            let mut second = listener.accept();
            assert!(disconnected_at.elapsed() >= Duration::from_millis(100));
            assert_eq!(first_client_id, second.client_id);
            assert!(matches!(
                second.receive(),
                CandidateMessage::Snapshot { snapshot } if snapshot.visible && snapshot.anchor == anchor
            ));
        }

        #[test]
        fn dropping_a_client_closes_its_connection_and_the_same_pipe_can_be_reused() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("first client starts");
            let mut first = listener.accept();
            drop(transport);

            let started = Instant::now();
            let closed = read_frame(&mut first.stream);
            assert!(matches!(closed, Ok(None)) || closed.is_err());
            assert!(started.elapsed() < Duration::from_secs(1));

            let (_second_transport, _) = CandidateTransport::start_at(&name).expect("second client starts");
            let second = listener.accept();
            assert_ne!(first.client_id, second.client_id);
        }

        #[test]
        fn a_slow_ui_does_not_block_snapshot_publication_on_the_tsf_thread() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let _ui = listener.accept(); // Keep the pipe open without reading any frames.

            let large_candidates = (0..48)
                .map(|index| yivacy_ipc::CandidateItem {
                    id: index + 1,
                    ordinal: (index + 1) as u16,
                    text: "x".repeat(900),
                    annotation: None,
                })
                .collect::<Vec<_>>();
            let started = Instant::now();
            for _ in 0..64 {
                let mut value = snapshot();
                value.candidates = large_candidates.clone();
                let _ = transport.send_snapshot(value);
            }
            assert!(started.elapsed() < Duration::from_secs(1));
        }

        #[test]
        fn overflowing_the_action_queue_preserves_accepted_actions() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut ui = listener.accept();
            let woken = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&woken);
            transport.set_action_waker(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });

            for candidate_id in 0..33 {
                let action = CandidateAction::Select {
                    candidate_id,
                };
                let _ = ui.send(CandidateMessage::Action { action });
            }
            wait_until(Duration::from_secs(2), || {
                woken.load(Ordering::SeqCst) >= 32
            });
            let accepted = transport.drain_actions();
            assert_eq!(accepted.len(), 32);
            assert!(matches!(
                accepted[0],
                CandidateAction::Select {
                    candidate_id: 0,
                    ..
                }
            ));
            assert!(matches!(
                accepted[31],
                CandidateAction::Select {
                    candidate_id: 31,
                    ..
                }
            ));
        }

        #[test]
        fn viewport_updates_keep_latest_arrival_across_navigation_reset() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut ui = listener.accept();

            for navigation_id in 0..=2 {
                ui.send(CandidateMessage::Viewport {
                    viewport: CandidateViewport {
                        page_starts: vec![0],
                        navigation_id,
                        page_index: 0,
                        page_count: 1,
                        visible_ids: vec![1],
                        selected_id: Some(1),
                    },
                })
                .unwrap();
            }
            // A new candidate view restarts navigation at zero. Its viewport
            // must replace a delayed viewport from the previous view.
            ui.send(CandidateMessage::Viewport {
                viewport: CandidateViewport {
                    page_starts: vec![0],
                    navigation_id: 0,
                    page_index: 0,
                    page_count: 1,
                    visible_ids: vec![1],
                    selected_id: Some(1),
                },
            })
            .unwrap();
            thread::sleep(Duration::from_millis(100));
            let received = transport.drain_viewports();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].navigation_id, 0);
            assert_eq!(received[0].selected_id, Some(1));
        }

        #[test]
        fn snapshot_coalescing_preserves_intent_order_and_visibility_boundaries() {
            let queue = OutboundQueue::new();
            let first = snapshot();
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(first.clone()))),
                QueuePush::Accepted
            );

            let intent = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            assert_eq!(
                queue.push(OutboundMessage::Intent(intent.clone())),
                QueuePush::Accepted
            );

            // Geometry changes after an intent must remain after it.
            let mut geometry_update = first.clone();
            geometry_update.anchor.left = 99;
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(geometry_update.clone()))),
                QueuePush::Accepted
            );

            let stop = AtomicBool::new(false);
            let disconnected = AtomicBool::new(false);
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == first
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Intent(value)) if value == intent
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == geometry_update
            ));

            // Visibility transitions remain ordering boundaries rather than being
            // folded into the newest visible snapshot.
            let mut hidden = snapshot();
            hidden.visible = false;
            let resumed = snapshot();
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(snapshot()))),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(hidden.clone()))),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(resumed.clone()))),
                QueuePush::Accepted
            );
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if value.visible
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == hidden
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == resumed
            ));
        }

        #[test]
        fn outbound_overflow_keeps_queued_intents_for_reconnect_to_discard() {
            let queue = OutboundQueue::new();
            for navigation_id in 1..=32 {
                assert_eq!(
                    queue.push(OutboundMessage::Intent(CandidateIntent::new(
                        navigation_id,
                        CandidateNav::Move { delta: 1 },
                    ))),
                    QueuePush::Accepted
                );
            }
            assert_eq!(
                queue.push(OutboundMessage::Snapshot(Arc::new(snapshot()))),
                QueuePush::Overflow
            );
            assert_eq!(queue.state.lock().unwrap().messages.len(), 32);
            assert!(queue
                .state
                .lock()
                .unwrap()
                .messages
                .iter()
                .all(|message| matches!(message, OutboundMessage::Intent(_))));
            assert!(queue
                .pop(&AtomicBool::new(false), &AtomicBool::new(false))
                .is_none());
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
                    unsafe { DispatchMessageW(&message); }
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
            std::thread::spawn(move || publish_refresh_completion(&mailbox, RefreshCompletion {
                key: 1,
                refresh: RefreshTarget { id: 1, preedit_utf16: vec![115], cursor_utf16: 1 },
                result: None,
            })).join().unwrap();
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
            std::thread::spawn(move || publish_refresh_completion(&mailbox, RefreshCompletion {
                key: 1,
                refresh: RefreshTarget { id: 2, preedit_utf16: vec![115], cursor_utf16: 1 },
                result: None,
            })).join().unwrap();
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
                key: 1,
                refresh: RefreshTarget { id: old, preedit_utf16: vec![115], cursor_utf16: 1 },
                result: None,
            });
            state.apply_refresh_completion();
            let mut scheduler = state.candidate_refresh.get();
            assert_eq!(scheduler.running(), None);
            assert_eq!(scheduler.start(), Some(old + 1));
            state.candidate_refresh.set(scheduler);
            let token = Arc::new(AtomicBool::new(false));
            state.refresh_cancellation.replace(Some(Arc::clone(&token)));
            publish_refresh_completion(&state.refresh_mailbox, RefreshCompletion {
                key: 1,
                refresh: RefreshTarget { id: old, preedit_utf16: vec![115], cursor_utf16: 1 },
                result: None,
            });
            assert!(state.take_refresh_completion().is_none());
            assert_eq!(state.candidate_refresh.get().running(), Some(old + 1));
            assert!(Arc::ptr_eq(state.refresh_cancellation.borrow().as_ref().unwrap(), &token));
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
            assert!(refresh_result_is_current(1, &refresh, true, 1, &refresh_state, Some(&view)));
            for stale_view in [
                SessionView { preedit_utf16: "shua".encode_utf16().collect(), cursor_utf16: 4, ..view.clone() },
                SessionView { cursor_utf16: 2, ..view.clone() },
                SessionView { composing: false, ..view.clone() },
            ] {
                assert!(!refresh_result_is_current(1, &refresh, true, 1, &refresh_state, Some(&stale_view)));
            }
            refresh_state.cancel();
            assert!(!refresh_result_is_current(1, &refresh, false, 1, &refresh_state, Some(&view)));
            // Reattaching the same context and input still has a new refresh ID.
            refresh_state.schedule();
            assert!(!refresh_result_is_current(1, &refresh, true, 1, &refresh_state, Some(&view)));
        }

    };
}

macro_rules! yivacy_tests {
    (host) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_engine::{
            ConfigInputMode as InputMode, ConfigKeyMapping as KeyMapping, KeyDisposition,
            KeyEventPhase,
        };
        use yivacy_ipc::engine::{
            CandidateAction, CandidateActionRequest, CandidateOverrideKind,
            CandidateOverridePageResponse, KeyRouteRequest, KeyRoutingContext, KeyStroke,
            UserDictionaryClearScope,
            UserDictionaryDeleteRequest, UserDictionaryLayer, UserDictionaryPageRequest,
            UserDictionaryPageResponse, UserDictionarySort,
        };
        use yivacy_ipc::{CandidateNav, CandidateSnapshot};

        impl HostOptions {
            pub fn new(data_dir: PathBuf) -> Self {
                Self {
                    data_dir,
                    ..Self::default()
                }
            }
        }

        impl EngineHost {
            pub fn new(
                engine: Engine,
                pack_id: Option<String>,
                engine_commit: impl Into<String>,
            ) -> Self {
                Self {
                    engine,
                    pack_id,
                    engine_commit: engine_commit.into(),
                    session: None,
                    clients: HashMap::new(),
                    ui_connection: None,
                    pending_ui_target: None,
                    needs_dictionary_guide: false,
                    guide_prompted: false,
                    key_mappings: Vec::new(),
                    key_preflight: Vec::new(),
                    debug_logging: false,
                    learning: None,
                    learning_enabled: false,
                    next_query_id: 1,
                    next_snapshot_revision: 1,
                }
            }

            pub fn with_key_mappings(mut self, mappings: Vec<ConfigKeyMapping>) -> Self {
                self.key_preflight = mappings
                    .iter()
                    .map(ConfigKeyMapping::preflight_rule)
                    .collect();
                self.key_mappings = mappings;
                self
            }

            pub fn open(options: HostOptions) -> Self {
                let root = DataRoot::from_path(&options.data_dir).unwrap();
                let transaction = root.transaction();
                transaction.ensure_layout().unwrap();
                Self::open_with_transaction(options, &transaction).unwrap()
            }

            /// Synchronously drives one validated request for unit tests.
            pub fn handle(
                &mut self,
                connection: ConnectionId,
                request: EngineRequest,
            ) -> EngineResponse {
                let mut step = self.handle_with_step(connection, request);
                if let Some(index) = step
                    .replies
                    .iter()
                    .position(|(target, _)| target.connection == connection && target.request_id == 1)
                {
                    step.replies.swap_remove(index).1
                } else {
                    EngineResponse::Ack
                }
            }

            pub(crate) fn handle_with_step(
                &mut self,
                connection: ConnectionId,
                request: EngineRequest,
            ) -> HostStep {
                let mut step = self.handle_request(1, connection, pid(), request);
                let mut all_pushes = std::mem::take(&mut step.pushes);
                let mut all_closes = std::mem::take(&mut step.close_connections);
                let mut spawn_ui = step.spawn_ui;
                let shutdown = step.shutdown;
                loop {
                    if step.work.is_none() {
                        step.pushes = all_pushes;
                        step.close_connections = all_closes;
                        step.spawn_ui = spawn_ui;
                        step.shutdown = shutdown;
                        return step;
                    }
                    let work = step.work.take().expect("work checked");
                    let mut next = self.finish_query(work.owner, work.query_id, work.query.run());
                    all_pushes.append(&mut next.pushes);
                    all_closes.append(&mut next.close_connections);
                    spawn_ui = spawn_ui.or(next.spawn_ui);
                    next.replies.extend(step.replies);
                    step = next;
                }
            }

            pub(crate) fn learning_store(&self) -> Arc<LearningStore> {
                self.learning
                    .clone()
                    .expect("host opened with learning database")
            }
        }

        fn pid() -> u32 {
            std::process::id()
        }

        fn error(code: u32) -> EngineResponse {
            EngineResponse::Error { code }
        }

        fn target(connection: ConnectionId, request_id: u64) -> ReplyTarget {
            ReplyTarget {
                connection,
                request_id,
            }
        }

        fn hello(role: ClientRole) -> EngineRequest {
            EngineRequest::Hello { role }
        }

        fn hello_tsf() -> EngineRequest {
            hello(ClientRole::Tsf)
        }

        fn hello_ui() -> EngineRequest {
            hello(ClientRole::Ui)
        }

        fn hello_control() -> EngineRequest {
            hello(ClientRole::Control)
        }

        fn test_dict() -> MemoryDictionary {
            MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 2_000),
            ])
        }

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-srv-host-{label}-{}-{}",
                    pid(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
            fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        const VK_SPACE: u16 = 0x20;
        const VK_DOWN: u16 = 0x28;

        fn anchor(left: i32, top: i32) -> ScreenRect {
            ScreenRect {
                left,
                top,
                right: left + 10,
                bottom: top + 20,
            }
        }

        fn presentation(left: i32, top: i32, custom_ui: bool) -> EngineRequest {
            EngineRequest::UpdatePresentation {
                anchor: anchor(left, top),
                presentation: if custom_ui {
                    CandidatePresentation::Custom
                } else {
                    CandidatePresentation::Host
                },
            }
        }

        fn key_event(virtual_key: u16, unicode: Option<char>) -> KeyRouteRequest {
            KeyRouteRequest {
                left_context: None,
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key,
                    unicode,
                    ..Default::default()
                },
                context: KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    ..Default::default()
                },
            }
        }

        fn route_key(
            virtual_key: u16,
            unicode: Option<char>,
            input_mode: InputMode,
        ) -> EngineRequest {
            EngineRequest::RouteKeyEvent(KeyRouteRequest {
                context: KeyRoutingContext {
                    input_mode,
                    ..Default::default()
                },
                ..key_event(virtual_key, unicode)
            })
        }

        fn route_text(ch: char) -> EngineRequest {
            EngineRequest::RouteKeyEvent(key_event(ch.to_ascii_uppercase() as u16, Some(ch)))
        }

        fn test_key_mappings() -> Vec<KeyMapping> {
            yivacy_host::key_mappings::build_key_mappings(
                &yivacy_host::key_mappings::default_toggle_input_shortcuts(),
                &yivacy_host::key_mappings::default_paging_shortcuts(),
                false,
            )
        }

        fn attach_tsf(host: &mut EngineHost) {
            let _ = host.handle(1, hello_tsf());
            let _ = host.handle(1, EngineRequest::Attach);
        }

        fn attached_host(label: &str) -> EngineHost {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, label)
                .with_key_mappings(test_key_mappings());
            attach_tsf(&mut host);
            host
        }

        fn ui_host(label: &str) -> EngineHost {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, label)
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(2, hello_ui());
            attach_tsf(&mut host);
            host
        }

        fn decision(response: &EngineResponse) -> &KeyDecisionResponse {
            match response {
                EngineResponse::KeyDecision(decision) => decision,
                other => panic!("expected KeyDecision, got {other:?}"),
            }
        }

        fn key_decision(replies: &[(ReplyTarget, EngineResponse)]) -> &KeyDecisionResponse {
            match replies {
                [(_, response)] => decision(response),
                other => panic!("expected one KeyDecision reply, got {other:?}"),
            }
        }

        fn ui_snapshot(pushes: &[HostPush]) -> &CandidateSnapshot<Arc<[CandidateItem]>> {
            match pushes {
                [HostPush::Ui {
                    push: UiPush::Snapshot(snapshot),
                    ..
                }] => snapshot,
                other => panic!("expected one UiPush::Snapshot, got {other:?}"),
            }
        }

        fn ui_state(pushes: &[HostPush]) -> &CandidateStateUpdate {
            match pushes {
                [HostPush::Ui {
                    push: UiPush::State(state),
                    ..
                }] => state,
                other => panic!("expected one UiPush::State, got {other:?}"),
            }
        }

        fn dictionary_page(
            host: &mut EngineHost,
            connection: ConnectionId,
            layer: UserDictionaryLayer,
        ) -> UserDictionaryPageResponse {
            match host.handle(
                connection,
                EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                    layer,
                    offset: 0,
                    page_size: 8,
                    sort: UserDictionarySort::Alphabetical,
                    search: String::new(),
                }),
            ) {
                EngineResponse::UserDictionaryPage(page) => page,
                other => panic!("unexpected dictionary page response: {other:?}"),
            }
        }

        fn only_row(page: &UserDictionaryPageResponse) -> (String, String, Option<u64>) {
            assert_eq!(page.total_count, 1);
            let [entry] = page.entries.as_slice() else {
                panic!("expected exactly one row");
            };
            (entry.code.clone(), entry.text.clone(), entry.frequency)
        }

        #[test]
        fn brackets_page_only_with_candidates_and_preserve_quoted_pinyin() {
            use yivacy_host::key_mappings::{PagingShortcut, build_key_mappings};
            use yivacy_ipc::engine::key_codes::{VK_OEM_4, VK_OEM_6, VK_OEM_7};
            use yivacy_ipc::engine::KeyModifiers;
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "brackets")
                .with_key_mappings(build_key_mappings(&[], &[PagingShortcut::Brackets], true));
            attach_tsf(&mut host);
            let key = |vk| EngineRequest::RouteKeyEvent(key_event(vk, None));
            let response = host.handle(1, key(VK_OEM_4));
            assert_eq!(decision(&response).edit.as_ref().unwrap().commit.as_deref(), Some("【"));
            host.handle(1, route_text('n'));
            host.handle(1, route_text('i'));
            let step = host.handle_with_step(1, presentation(1, 2, false));
            let [HostPush::Tsf { response: EngineResponse::PushHostCandidates(batch), .. }] =
                step.pushes.as_slice() else { panic!("expected a visible host page") };
            let page = yivacy_ipc::candidate::key_candidate_viewport(
                &[0], batch.candidates.len(), batch.generation, 0, Some(0),
            ).unwrap();
            for (vk, delta) in [(VK_OEM_4, -1), (VK_OEM_6, 1)] {
                let mut route = key_event(vk, None);
                route.context.viewport = Some(page);
                let response = host.handle(1, EngineRequest::RouteKeyEvent(route));
                assert_eq!(decision(&response).effect,
                    Some(KeyEffect::Navigate { nav: CandidateNav::Page { delta } }));
                assert!(decision(&response).edit.is_none());
            }
            let mut shifted = key_event(VK_OEM_4, Some('{'));
            shifted.stroke.modifiers = KeyModifiers(KeyModifiers::SHIFT);
            let response = host.handle(1, EngineRequest::RouteKeyEvent(shifted));
            assert_eq!(decision(&response).edit.as_ref().unwrap().commit.as_deref(), Some("你「"));
            host.handle(1, route_text('n'));
            host.handle(1, route_text('i'));
            let response = host.handle(1, EngineRequest::RouteKeyEvent(key_event(VK_OEM_7, Some('\''))));
            assert!(decision(&response).edit.as_ref().unwrap().composing);
        }

        #[test]
        fn brackets_commit_without_a_visible_current_page() {
            use yivacy_host::key_mappings::{PagingShortcut, build_key_mappings};
            use yivacy_ipc::engine::key_codes::VK_OEM_4;
            for renderer in [None, Some(CandidatePresentation::Hidden),
                Some(CandidatePresentation::Custom), Some(CandidatePresentation::Host)] {
                let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "hidden-brackets")
                    .with_key_mappings(build_key_mappings(&[], &[PagingShortcut::Brackets], true));
                attach_tsf(&mut host);
                host.handle(1, route_text('n'));
                host.handle(1, route_text('i'));
                let mut route = key_event(VK_OEM_4, Some('['));
                if let Some(presentation) = renderer {
                    host.handle(1, EngineRequest::UpdatePresentation { anchor: anchor(1, 2), presentation });
                }
                if renderer == Some(CandidatePresentation::Hidden) {
                    // A hidden host can retain its last page for when it is shown again.
                    let active = host.session.as_ref().unwrap();
                    route.context.viewport = active.projection.key_context(active.session.snapshot(), true);
                    assert!(route.context.viewport.is_some());
                }
                let reply = host.handle(1, EngineRequest::RouteKeyEvent(route));
                let result = decision(&reply);
                assert!(result.effect.is_none(), "{renderer:?}");
                assert_eq!(result.edit.as_ref().unwrap().commit.as_deref(), Some("你【"), "{renderer:?}");
            }
        }

        #[test]
        fn hidden_host_page_keeps_ordinal_and_highlight_for_commits() {
            use yivacy_host::key_mappings::{PagingShortcut, build_key_mappings};
            use yivacy_ipc::engine::key_codes::{VK_1, VK_OEM_4, VK_OEM_COMMA, VK_SPACE};
            for shortcuts in [&[][..], &[PagingShortcut::Brackets][..]] {
                for (key, suffix) in [(VK_1, ""), (VK_SPACE, ""), (VK_OEM_COMMA, "，"), (VK_OEM_4, "【")] {
                    let dict = MemoryDictionary::new([
                        DictionaryEntry::from_syllables("你", ["ni"], 2000),
                        DictionaryEntry::from_syllables("拟", ["ni"], 1000),
                    ]);
                    let mut host = EngineHost::new(Engine::with_dictionary(dict), None, "hidden-selection")
                        .with_key_mappings(build_key_mappings(&[], shortcuts, false));
                    attach_tsf(&mut host);
                    host.handle(1, route_text('n'));
                    host.handle(1, route_text('i'));
                    let shown = host.handle_with_step(1, presentation(1, 2, false));
                    let [HostPush::Tsf { response: EngineResponse::PushHostCandidates(batch), .. }] =
                        shown.pushes.as_slice() else { panic!("missing host candidates") };
                    let mut route = key_event(key, None);
                    route.context.viewport = yivacy_ipc::candidate::key_candidate_viewport(
                        &[0, 1], batch.candidates.len(), batch.generation, 1, Some(1),
                    );
                    let expected = format!("{}{suffix}", batch.candidates[1].text);
                    host.handle(1, EngineRequest::UpdatePresentation {
                        anchor: anchor(1, 2), presentation: CandidatePresentation::Hidden,
                    });
                    let response = host.handle(1, EngineRequest::RouteKeyEvent(route));
                    let result = decision(&response);
                    assert!(result.effect.is_none());
                    assert_eq!(result.edit.as_ref().unwrap().commit.as_ref(), Some(&expected),
                        "key={key} shortcuts={shortcuts:?}");
                }
            }
        }

        #[test]
        fn brackets_page_in_the_custom_window_only_while_visible() {
            use yivacy_host::key_mappings::{PagingShortcut, build_key_mappings};
            use yivacy_ipc::engine::key_codes::VK_OEM_6;
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "ui-brackets")
                .with_key_mappings(build_key_mappings(&[], &[PagingShortcut::Brackets], false));
            attach_tsf(&mut host);
            host.handle(2, hello_ui());
            host.handle(1, route_text('n'));
            host.handle(1, route_text('i'));
            host.handle(1, presentation(1, 2, true));
            let press = || EngineRequest::RouteKeyEvent(key_event(VK_OEM_6, Some(']')));
            let step = host.handle_with_step(1, press());
            assert!(key_decision(&step.replies).edit.is_none());
            assert!(matches!(step.pushes.as_slice(), [HostPush::Ui { push: UiPush::Intent(_), .. }]));
            host.handle(1, EngineRequest::UpdatePresentation {
                anchor: anchor(1, 2), presentation: CandidatePresentation::Hidden,
            });
            let result = host.handle(1, press());
            assert_eq!(decision(&result).edit.as_ref().unwrap().commit.as_deref(), Some("你】"));
        }

        #[test]
        fn hidden_presentation_sends_no_rows_and_republishes_when_shown_again() {
            let mut host = ui_host("hidden");
            let update = |presentation| EngineRequest::UpdatePresentation {
                anchor: anchor(10, 20),
                presentation,
            };
            let _ = host.handle_with_step(1, route_text('n'));
            let hidden = host.handle_with_step(1, update(CandidatePresentation::Hidden));
            assert!(hidden.pushes.is_empty());
            assert!(host.handle_with_step(1, route_text('i')).pushes.is_empty());
            let first = host.handle_with_step(1, update(CandidatePresentation::Custom));
            assert!(ui_snapshot(&first.pushes).visible);
            let moved = host.handle_with_step(1, EngineRequest::UpdatePresentation {
                anchor: anchor(20, 30),
                presentation: CandidatePresentation::Custom,
            });
            assert_eq!(ui_state(&moved.pushes).anchor, anchor(20, 30));
            let hidden = host.handle_with_step(1, update(CandidatePresentation::Hidden));
            assert_eq!(hidden.pushes.len(), 1);
            assert!(!ui_state(&hidden.pushes).visible);
            assert!(ui_state(&hidden.pushes).immediate);
            let resumed = host.handle_with_step(1, update(CandidatePresentation::Custom));
            assert!(ui_snapshot(&resumed.pushes).visible);
        }

        #[test]
        fn presentation_buffers_until_anchor_then_supports_ui_navigation_flip_and_reconnect() {
            let mut host = ui_host("nav");

            // Typing without UpdatePresentation buffers UI pushes (no (0,0) flicker).
            assert!(host.handle_with_step(1, route_text('n')).pushes.is_empty());
            assert!(host.handle_with_step(1, route_text('i')).pushes.is_empty());

            // Negotiating custom UI flushes a snapshot at the new anchor.
            let pres = host.handle_with_step(1, presentation(50, 60, true));
            let snapshot = ui_snapshot(&pres.pushes);
            assert!(snapshot.visible && snapshot.selectable);
            assert_eq!(snapshot.anchor, anchor(50, 60));
            let generation = snapshot.generation;

            // Down emits UiPush::Intent to the UI and clears decision.effect for TSF.
            let nav =
                host.handle_with_step(1, EngineRequest::RouteKeyEvent(key_event(VK_DOWN, None)));
            assert!(key_decision(&nav.replies).effect.is_none());
            let [HostPush::Ui {
                push: UiPush::Intent(intent),
                ..
            }] = nav.pushes.as_slice()
            else {
                panic!("expected UiPush::Intent, got {:?}", nav.pushes);
            };
            assert_eq!(intent.navigation_id, 1);
            assert_eq!(intent.nav, CandidateNav::Move { delta: 1 });

            // Switching to host rendering hides the UI and pushes a compact host batch.
            let uiless = host.handle_with_step(1, presentation(50, 60, false));
            let [HostPush::Ui {
                push: UiPush::State(state),
                ..
            }, HostPush::Tsf {
                response: EngineResponse::PushHostCandidates(batch),
                ..
            }] = uiless.pushes.as_slice()
            else {
                panic!("expected State + PushHostCandidates, got {:?}", uiless.pushes);
            };
            assert!(!state.visible);
            assert_eq!(batch.generation, generation);
            assert!(batch.selectable && !batch.candidates.is_empty());

            // In UIless mode, Down keeps KeyEffect::Navigate for TSF.
            let response =
                host.handle(1, EngineRequest::RouteKeyEvent(key_event(VK_DOWN, None)));
            assert_eq!(
                decision(&response).effect,
                Some(KeyEffect::Navigate {
                    nav: CandidateNav::Move { delta: 1 }
                })
            );

            // Flipping back clears the host list; a reconnecting UI closes the old one and replays the snapshot.
            let resumed = host.handle_with_step(1, presentation(50, 60, true));
            assert_eq!(resumed.pushes.len(), 1);
            assert!(ui_snapshot(&resumed.pushes).visible);
            let reconnect = host.handle_with_step(3, hello_ui());
            assert_eq!(reconnect.close_connections, vec![2]);
            let snapshot = ui_snapshot(&reconnect.pushes);
            assert!(snapshot.visible);
            assert_eq!(snapshot.anchor, anchor(50, 60));
        }

        #[test]
        fn rapid_typing_coalesces_queries_and_ui_select_pushes_edit_and_respects_fifo() {
            let mut host = ui_host("coal");
            let _ = host.handle(1, presentation(10, 20, true));

            // First key starts a query; the next key does not queue a concurrent job.
            let mut step = host.handle_request(10, 1, pid(), route_text('n'));
            let work1 = step.work.take().expect("first query scheduled");
            assert!(host
                .handle_request(11, 1, pid(), route_text('i'))
                .work
                .is_none());

            // Completing the stale work1 emits the coalesced work2.
            let step = host.finish_query(work1.owner, work1.query_id, work1.query.run());
            let work2 = step.work.expect("coalesced query scheduled");
            let step = host.finish_query(work2.owner, work2.query_id, work2.query.run());
            let snapshot = ui_snapshot(&step.pushes);
            let projection = &host.session.as_ref().unwrap().projection;
            assert!(Arc::ptr_eq(&snapshot.candidates, &projection.candidates));
            let (cand_id, rev) = (snapshot.candidates[0].id, snapshot.revision);

            // UiSelect emits PushEdit to TSF and hides UI; a repeated stale UiSelect is ignored.
            let select = host.handle_request(
                0,
                2,
                pid(),
                EngineRequest::UiSelect {
                    candidate_id: cand_id,
                    snapshot_revision: rev,
                },
            );
            assert!(select.replies.is_empty());
            let [HostPush::Tsf {
                connection: 1,
                response: EngineResponse::PushEdit(edit),
            }, HostPush::Ui {
                connection: 2,
                push: UiPush::State(state),
            }] = select.pushes.as_slice()
            else {
                panic!("expected PushEdit + hidden State, got {:?}", select.pushes);
            };
            assert_eq!(edit.commit.as_deref(), Some("你"));
            assert!(!state.visible);
            let stale = host.handle_request(
                0,
                2,
                pid(),
                EngineRequest::UiSelect {
                    candidate_id: cand_id,
                    snapshot_revision: rev,
                },
            );
            assert!(stale.pushes.is_empty());
        }

        #[test]
        fn composition_end_clears_presentation_so_next_composition_waits_for_new_anchor() {
            let mut host = ui_host("pres-reset");
            let _ = host.handle(1, presentation(50, 60, true));

            // First composition shows at anchor1, then ends via Space commit.
            let step = host.handle_with_step(1, route_text('n'));
            assert_eq!(ui_snapshot(&step.pushes).anchor, anchor(50, 60));
            let commit = host.handle_with_step(
                1,
                EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))),
            );
            assert!(!ui_state(&commit.pushes).visible);
            assert!(!ui_state(&commit.pushes).immediate);

            // A second composition buffers until TSF sends the new anchor.
            assert!(host.handle_with_step(1, route_text('h')).pushes.is_empty());
            let flushed = host.handle_with_step(1, presentation(420, 260, true));
            let snapshot = ui_snapshot(&flushed.pushes);
            assert!(snapshot.visible);
            assert_eq!(snapshot.anchor, anchor(420, 260));

            // Cancel also clears presentation so the following composition waits for anchor3.
            let cancel = host.handle_with_step(1, EngineRequest::Cancel);
            assert!(!ui_state(&cancel.pushes).visible);
            assert!(host.handle_with_step(1, route_text('n')).pushes.is_empty());
            let flushed = host.handle_with_step(1, presentation(700, 300, true));
            assert_eq!(ui_snapshot(&flushed.pushes).anchor, anchor(700, 300));
        }

        #[test]
        fn hello_gate_session_takeover_open_settings_and_shutdown_work() {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "commit-1")
                .with_key_mappings(test_key_mappings());
            host.debug_logging = true;

            assert_eq!(
                host.handle(1, EngineRequest::Attach),
                error(error_code::HELLO_REQUIRED)
            );
            let EngineResponse::Hello(hello) = host.handle(1, hello_tsf()) else {
                panic!("expected Hello");
            };
            assert!(hello.debug_logging);
            assert_eq!(hello.key_preflight.len(), test_key_mappings().len());
            assert!(matches!(host.handle(2, hello_tsf()), EngineResponse::Hello(_)));

            // OpenSettings before UI connects flags spawn_ui and replays once UI connects.
            let open_before = host.handle_with_step(1, EngineRequest::OpenSettings);
            assert_eq!(open_before.spawn_ui, Some(UiOpenTarget::Settings));
            let ui_hello = host.handle_with_step(3, hello_ui());
            assert!(matches!(
                ui_hello.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 3,
                    push: UiPush::OpenSettings
                }]
            ));
            let open_after = host.handle_with_step(1, EngineRequest::OpenSettings);
            assert_eq!(open_after.spawn_ui, None);
            assert!(matches!(
                open_after.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 3,
                    push: UiPush::OpenSettings
                }]
            ));

            // Session takeover drops conn 1's active session.
            let _ = host.handle(1, EngineRequest::Attach);
            assert!(decision(&host.handle(1, route_text('n')))
                .edit
                .as_ref()
                .is_some_and(|e| e.preedit == "n"));
            assert!(matches!(
                host.handle(2, EngineRequest::Attach),
                EngineResponse::Update(ref e) if e.end_composition
            ));
            for request in [
                EngineRequest::Cancel,
                EngineRequest::CommitCandidate { candidate_id: 1 },
                route_text('i'),
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect::default(),
                    presentation: CandidatePresentation::Custom,
                },
            ] {
                assert_eq!(
                    host.handle(1, request),
                    error(error_code::NO_ACTIVE_SESSION)
                );
            }
            assert!(matches!(
                host.handle(2, EngineRequest::Cancel),
                EngineResponse::Update(_)
            ));

            let restart_only = host.handle_request(
                10,
                3,
                pid(),
                EngineRequest::Shutdown { include_ui: false },
            );
            assert!(restart_only.shutdown);
            assert_eq!(
                restart_only.replies,
                [(target(3, 10), EngineResponse::Shutdown)]
            );
            assert!(restart_only.pushes.is_empty());

            let full_stop = host.handle_request(
                0,
                1,
                pid(),
                EngineRequest::Shutdown { include_ui: true },
            );
            assert!(full_stop.shutdown && full_stop.replies.is_empty());
            assert!(matches!(
                full_stop.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 3,
                    push: UiPush::Shutdown
                }]
            ));
        }

        #[test]
        fn control_import_merges_and_manages_context_bigrams() {
            let dir = TempDir::new("bigram-import");
            let mut host = EngineHost::open(HostOptions::new(dir.path().join("root")));
            host.handle(1, hello_tsf());
            host.handle(2, hello_control());
            let path = dir.path().join("backup.json");
            let import = EngineRequest::UserDataImport {
                path: path.to_string_lossy().into_owned(),
            };
            let invalid = ProtocolErrorCode::InvalidPayload.as_u32();
            assert_eq!(host.handle(1, import.clone()), error(invalid));
            assert_eq!(host.handle(2, import.clone()), error(ErrorCode::Io.as_u32()));
            std::fs::File::create(&path)
                .unwrap()
                .set_len(EngineHost::MAX_IMPORT_BYTES + 1)
                .unwrap();
            assert_eq!(
                host.handle(2, import.clone()),
                error(ErrorCode::ResourceLimit.as_u32())
            );
            std::fs::write(&path, b"{}").unwrap();
            assert_eq!(
                host.handle(2, import.clone()),
                error(ErrorCode::Parse.as_u32())
            );
            std::fs::write(&path, br#"{"entries":[],"context_bigrams":[
                {"previous_word":"left","next_word":"right","frequency":3,"effective_frequency":3}
            ]}"#).unwrap();
            assert!(matches!(host.handle(2, import.clone()), EngineResponse::UserDataImported(r) if r.context_bigrams.added == 1));
            assert!(matches!(host.handle(2, import), EngineResponse::UserDataImported(r) if r.context_bigrams.unchanged == 1));
            let page = |page_size| EngineRequest::UserContextBigramPage {
                offset: 0, page_size, sort: Default::default(), search: "right".into(),
            };
            assert!(matches!(host.handle(2, page(0)), EngineResponse::UserContextBigramPage(p) if p.total_count == 1 && p.entries.is_empty()));
            assert!(matches!(host.handle(2, page(1)), EngineResponse::UserContextBigramPage(p) if p.entries[0].frequency == 3));
            let delete = EngineRequest::UserContextBigramDelete {
                previous_word: "left".into(), next_word: "right".into(),
            };
            for request in [
                page(1),
                delete.clone(),
                EngineRequest::UserDictionaryClear { scope: UserDictionaryClearScope::ContextBigram },
                EngineRequest::UserDictionaryClear { scope: UserDictionaryClearScope::All },
            ] {
                assert_eq!(host.handle(1, request), error(invalid));
            }
            assert!(matches!(host.handle(2, page(0)), EngineResponse::UserContextBigramPage(p) if p.total_count == 1));
            assert_eq!(host.handle(2, delete), EngineResponse::Ack);
            assert!(matches!(host.handle(2, page(0)), EngineResponse::UserContextBigramPage(p) if p.total_count == 0));
        }

        #[test]
        fn data_root_dictionary_layers_export_delete_and_clear() {
            fn delete(host: &mut EngineHost, layer: UserDictionaryLayer) {
                assert_eq!(
                    host.handle(
                        1,
                        EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest {
                            layer,
                            code: "nihao".into(),
                            text: "你好".into(),
                        }),
                    ),
                    EngineResponse::Ack
                );
            }

            let dir = TempDir::new("dictionary-layers");
            let (mut host, _, _) = host_with_candidate(&dir);
            host.handle(2, hello_control());
            let learning = host.learning_store();
            for (layer, count) in [
                (UserDictionaryLayer::Frequency, 5),
                (UserDictionaryLayer::Permanent, 3),
            ] {
                learning
                    .adjust_dictionary_frequency(layer, "nihao".into(), "你好".into(), count)
                    .unwrap();
            }
            let learned = ("nihao".to_owned(), "你好".to_owned(), Some(5));
            let permanent = ("nihao".to_owned(), "你好".to_owned(), Some(3));
            assert_eq!(
                only_row(&dictionary_page(&mut host, 1, UserDictionaryLayer::Frequency)),
                learned
            );
            assert_eq!(
                only_row(&dictionary_page(&mut host, 1, UserDictionaryLayer::Permanent)),
                permanent
            );

            // Export is a Control-only request and writes the export file.
            let export_path = dir.path().join("backup.json");
            let export = EngineRequest::UserDataExport {
                path: export_path.to_string_lossy().into_owned(),
            };
            assert_eq!(
                host.handle(1, export.clone()),
                error(ProtocolErrorCode::InvalidPayload.as_u32())
            );
            assert!(!export_path.exists());
            assert_eq!(host.handle(2, export), EngineResponse::Ack);
            assert!(export_path.is_file());

            // Deleting one layer leaves the other untouched, and repeated deletes are idempotent.
            delete(&mut host, UserDictionaryLayer::Permanent);
            assert_eq!(
                dictionary_page(&mut host, 1, UserDictionaryLayer::Permanent).total_count,
                0
            );
            assert_eq!(
                only_row(&dictionary_page(&mut host, 1, UserDictionaryLayer::Frequency)),
                learned
            );
            delete(&mut host, UserDictionaryLayer::Permanent);
            assert_eq!(
                dictionary_page(&mut host, 1, UserDictionaryLayer::Permanent).total_count,
                0
            );
            assert_eq!(
                only_row(&dictionary_page(&mut host, 1, UserDictionaryLayer::Frequency)),
                learned
            );

            learning
                .adjust_dictionary_frequency(
                    UserDictionaryLayer::Permanent,
                    "nihao".into(),
                    "你好".into(),
                    3,
                )
                .unwrap();
            delete(&mut host, UserDictionaryLayer::Frequency);
            assert_eq!(
                dictionary_page(&mut host, 1, UserDictionaryLayer::Frequency).total_count,
                0
            );
            assert_eq!(
                only_row(&dictionary_page(&mut host, 1, UserDictionaryLayer::Permanent)),
                permanent
            );
            // Clear is a Control-only request that removes both layers.
            assert_eq!(
                host.handle(
                    2,
                    EngineRequest::UserDictionaryClear {
                        scope: UserDictionaryClearScope::All,
                    },
                ),
                EngineResponse::Ack
            );
            assert_eq!(
                dictionary_page(&mut host, 1, UserDictionaryLayer::Frequency).total_count,
                0
            );
            assert_eq!(
                dictionary_page(&mut host, 1, UserDictionaryLayer::Permanent).total_count,
                0
            );
        }

        fn host_with_candidate(dir: &TempDir) -> (EngineHost, u32, u64) {
            let root = DataRoot::from_path(dir.path().join("root")).unwrap();
            root.ensure_layout().unwrap();
            std::fs::write(
                root.dictionary_dir().join("base.dict.yaml"),
                "nihao\t你好\t10\n",
            )
            .unwrap();
            root.transaction()
                .write_dictionary_build(test_dict().to_image_bytes(), b"{}")
                .unwrap();
            let mut host = EngineHost::open(HostOptions::new(root.path().to_owned()))
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(2, hello_ui());
            attach_tsf(&mut host);
            let _ = host.handle(1, presentation(10, 20, true));

            let mut pushed = None;
            for ch in ['n', 'i', 'h', 'a', 'o'] {
                for push in host.handle_with_step(1, route_text(ch)).pushes {
                    if let HostPush::Ui {
                        push: UiPush::Snapshot(snapshot),
                        ..
                    } = push
                    {
                        pushed = Some(snapshot);
                    }
                }
            }
            let snapshot = pushed.expect("composition publishes a candidate snapshot");
            let candidate = snapshot
                .candidates
                .iter()
                .find(|item| item.text == "你好")
                .expect("nihao recalls 你好");
            (host, candidate.id, snapshot.revision)
        }

        #[test]
        fn ui_candidate_actions_store_overrides_republish_and_adjust_counts() {
            fn ui_action(
                host: &mut EngineHost,
                candidate_id: u32,
                snapshot_revision: u64,
                action: CandidateAction,
            ) -> HostStep {
                host.handle_request(
                    0,
                    2,
                    pid(),
                    EngineRequest::UiCandidateAction(CandidateActionRequest {
                        candidate_id,
                        snapshot_revision,
                        action,
                    }),
                )
            }
            fn republished(step: &HostStep) -> CandidateSnapshot<Arc<[CandidateItem]>> {
                step.pushes
                    .iter()
                    .find_map(|push| match push {
                        HostPush::Ui {
                            push: UiPush::Snapshot(snapshot),
                            ..
                        } => Some(snapshot.clone()),
                        _ => None,
                    })
                    .expect("expected republished snapshot")
            }
            fn overrides(host: &mut EngineHost) -> CandidateOverridePageResponse {
                match host.handle(
                    1,
                    EngineRequest::CandidateOverridePage {
                        offset: 0,
                        page_size: 8,
                    },
                ) {
                    EngineResponse::CandidateOverridePage(page) => page,
                    other => panic!("unexpected override page response: {other:?}"),
                }
            }

            let dir = TempDir::new("candidate-actions");
            let (mut host, candidate_id, revision) = host_with_candidate(&dir);

            // Pinning keeps the candidate; adjusting counts feeds the dynamic frequency layer only.
            let pinned = republished(&ui_action(
                &mut host,
                candidate_id,
                revision,
                CandidateAction::Pin,
            ));
            let pinned_candidate = pinned
                .candidates
                .iter()
                .find(|item| item.text == "你好")
                .expect("pinning keeps the candidate");
            let adjusted = republished(&ui_action(
                &mut host,
                pinned_candidate.id,
                pinned.revision,
                CandidateAction::AdjustCount { delta: 2 },
            ));
            let candidate = adjusted
                .candidates
                .iter()
                .find(|item| item.text == "你好")
                .expect("adjusting keeps the candidate");
            let dynamic = dictionary_page(&mut host, 1, UserDictionaryLayer::Frequency);
            assert_eq!(dynamic.total_count, 1);
            assert_eq!(
                (
                    dynamic.entries[0].code.as_str(),
                    dynamic.entries[0].text.as_str(),
                    dynamic.entries[0].frequency
                ),
                ("nihao", "你好", Some(2))
            );
            assert_eq!(
                dictionary_page(&mut host, 1, UserDictionaryLayer::Permanent).total_count,
                0
            );

            // Only the subscribed UI may act; blocking republishes without the candidate and stores an override.
            let from_tsf = host.handle_request(
                0,
                1,
                pid(),
                EngineRequest::UiCandidateAction(CandidateActionRequest {
                    candidate_id: candidate.id,
                    snapshot_revision: adjusted.revision,
                    action: CandidateAction::Block,
                }),
            );
            assert!(from_tsf.pushes.is_empty());
            let blocked = ui_action(
                &mut host,
                candidate.id,
                adjusted.revision,
                CandidateAction::Block,
            );
            assert!(blocked.pushes.iter().any(|push| matches!(
                push,
                HostPush::Tsf {
                    connection: 1,
                    response: EngineResponse::PushEdit(_),
                }
            )));
            assert!(blocked.pushes.iter().any(|push| matches!(
                push,
                HostPush::Ui {
                    connection: 2,
                    push: UiPush::Snapshot(republished),
                } if republished.revision != adjusted.revision
                    && republished.candidates.iter().all(|item| item.text != "你好")
            )));
            let page = overrides(&mut host);
            assert_eq!(page.total_count, 1);
            assert_eq!(
                (
                    page.entries[0].code.as_str(),
                    page.entries[0].text.as_str(),
                    page.entries[0].kind
                ),
                ("nihao", "你好", CandidateOverrideKind::Blocked)
            );

            // The republished list moved the revision on, so the old one is stale.
            assert!(ui_action(
                &mut host,
                candidate.id,
                adjusted.revision,
                CandidateAction::Pin
            )
            .pushes
            .is_empty());

            assert_eq!(
                host.handle(
                    1,
                    EngineRequest::CandidateOverrideClear {
                        code: "nihao".into(),
                        text: "你好".into(),
                    },
                ),
                EngineResponse::Ack
            );
            assert_eq!(overrides(&mut host).total_count, 0);
            assert_eq!(
                host.handle(1, EngineRequest::CandidateOverrideClearAll),
                EngineResponse::Ack
            );
            assert_eq!(overrides(&mut host).total_count, 0);
        }

        #[test]
        fn deferred_keys_wait_for_fresh_queries_failure_and_session_loss() {
            let mut host = attached_host("deferred");

            let mut first_key = key_event(b'N' as u16, Some('n'));
            first_key.left_context = Some("host prefix".into());
            let mut step = host.handle_request(
                10,
                1,
                pid(),
                EngineRequest::RouteKeyEvent(first_key),
            );
            let work1 = step.work.take().expect("first query scheduled");

            // A rapid second key cancels work1 and advances the session revision.
            assert!(host
                .handle_request(11, 1, pid(), route_text('i'))
                .work
                .is_none());

            // Space while stale work1 is in flight defers instead of computing sync and drops host context.
            let mut space = key_event(VK_SPACE, Some(' '));
            space.left_context = Some("must not survive deferral".into());
            let step = host.handle_request(12, 1, pid(), EngineRequest::RouteKeyEvent(space));
            assert!(step.replies.is_empty() && step.work.is_none());
            let Some(DeferredRequest::Key { route: deferred, .. }) =
                host.session.as_ref().unwrap().deferred_keys.front()
            else {
                panic!("expected deferred Space key");
            };
            assert!(deferred.left_context.is_none());

            // Completing stale work1 re-parks Space and launches one fresh query for `ni`.
            let step = host.finish_query(work1.owner, work1.query_id, work1.query.run());
            assert!(step.replies.is_empty());
            let work2 = step.work.expect("fresh query scheduled for latest revision");

            // Completing work2 replays the deferred Space key and commits "你".
            let step = host.finish_query(work2.owner, work2.query_id, work2.query.run());
            assert_eq!(
                key_decision(&step.replies)
                    .edit
                    .as_ref()
                    .and_then(|e| e.commit.as_deref()),
                Some("你")
            );

            // A deferred key still replies when the current-revision query fails.
            attach_tsf(&mut host);
            let mut step = host.handle_request(20, 1, pid(), route_text('n'));
            let work = step.work.take().expect("query scheduled");
            let step = host.handle_request(
                21,
                1,
                pid(),
                EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))),
            );
            assert!(step.replies.is_empty());
            let step = host.finish_query(
                work.owner,
                work.query_id,
                Err(YivacyError::new(yivacy_engine::ErrorCode::Internal)),
            );
            assert!(matches!(
                step.replies.as_slice(),
                [(ReplyTarget { request_id: 21, .. }, EngineResponse::KeyDecision(_))]
            ));

            // Disconnect fails a deferred key with NO_ACTIVE_SESSION.
            attach_tsf(&mut host);
            let mut step = host.handle_request(30, 1, pid(), route_text('n'));
            let _ = step.work.take().expect("query scheduled");
            let deferred = host.handle_request(
                31,
                1,
                pid(),
                EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))),
            );
            assert!(deferred.replies.is_empty());
            let disconnected = host.disconnect(1);
            assert_eq!(
                disconnected.replies,
                [(target(1, 31), error(error_code::NO_ACTIVE_SESSION))]
            );

            // Detach fails the deferred key and still acknowledges the detach.
            attach_tsf(&mut host);
            let mut step = host.handle_request(40, 1, pid(), route_text('n'));
            let _ = step.work.take().expect("query scheduled");
            let _ = host.handle_request(
                41,
                1,
                pid(),
                EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))),
            );
            let detached = host.handle_request(42, 1, pid(), EngineRequest::Detach);
            assert_eq!(
                detached.replies,
                [
                    (target(1, 41), error(error_code::NO_ACTIVE_SESSION)),
                    (target(1, 42), EngineResponse::Ack)
                ]
            );
        }

        #[test]
        fn rapid_typing_space_commit_and_followup_keys_preserve_strict_fifo_order() {
            let mut host = ui_host("strict-fifo");
            let _ = host.handle(1, presentation(10, 20, true));

            // Type "ni": work1 starts for "n", "i" cancels work1 and stays coalesced.
            let mut step = host.handle_request(10, 1, pid(), route_text('n'));
            let work1 = step.work.take().expect("query for n");
            let rev_n = work1.query.revision();
            let step_i = host.handle_request(11, 1, pid(), route_text('i'));
            assert!(step_i.work.is_none());
            assert!(work1.query.is_cancelled());

            // Press Space, then immediately type "hao" and a second Space.
            // Every subsequent key MUST wait behind the first Space in FIFO order.
            assert!(host
                .handle_request(12, 1, pid(), EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))))
                .replies
                .is_empty());
            for (req_id, ch) in [(13, 'h'), (14, 'a'), (15, 'o')] {
                let queued = host.handle_request(req_id, 1, pid(), route_text(ch));
                assert!(queued.replies.is_empty(), "key {ch} jumped ahead of Space");
                assert!(queued.work.is_none());
            }
            assert!(host
                .handle_request(16, 1, pid(), EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))))
                .replies
                .is_empty());

            // Finishing stale work1 schedules work2 strictly for "ni" (not "nihao").
            let step = host.finish_query(work1.owner, work1.query_id, work1.query.run());
            assert!(step.replies.is_empty());
            let work2 = step.work.expect("fresh query for ni");
            assert!(work2.query.revision() > rev_n);

            // Completing work2 commits "你", applies h/a/o in order, parks Space2, and schedules one query for "hao".
            let step = host.finish_query(work2.owner, work2.query_id, work2.query.run());
            let reply_ids: Vec<u64> = step.replies.iter().map(|(t, _)| t.request_id).collect();
            assert_eq!(reply_ids, vec![12, 13, 14, 15]);
            assert_eq!(
                decision(&step.replies[0].1).edit.as_ref().and_then(|e| e.commit.as_deref()),
                Some("你")
            );
            assert_eq!(decision(&step.replies[1].1).edit.as_ref().unwrap().preedit, "h");
            assert_eq!(decision(&step.replies[2].1).edit.as_ref().unwrap().preedit, "ha");
            assert_eq!(decision(&step.replies[3].1).edit.as_ref().unwrap().preedit, "hao");
            let work3 = step.work.expect("one coalesced query for hao");

            // Completing work3 commits "好" via Space2.
            let step = host.finish_query(work3.owner, work3.query_id, work3.query.run());
            assert_eq!(step.replies.len(), 1);
            assert_eq!(step.replies[0].0.request_id, 16);
            assert_eq!(
                decision(&step.replies[0].1).edit.as_ref().and_then(|e| e.commit.as_deref()),
                Some("好")
            );
            assert!(host.session.as_ref().unwrap().deferred_keys.is_empty());
            assert!(host.session.as_ref().unwrap().query_in_flight.is_none());
        }

        #[test]
        fn continuous_backspace_cancel_retype_and_deferred_cancel_never_overwrite_with_stale() {
            let mut host = ui_host("bksp-cancel-retype");
            let _ = host.handle(1, presentation(10, 20, true));

            // Rapid typing "nihao" followed by continuous backspaces to "ni".
            let mut step = host.handle_request(1, 1, pid(), route_text('n'));
            let stale_n = step.work.take().expect("initial query");
            for (req_id, ch) in [(2, 'i'), (3, 'h'), (4, 'a'), (5, 'o')] {
                let s = host.handle_request(req_id, 1, pid(), route_text(ch));
                assert!(s.work.is_none());
                assert_eq!(s.replies.len(), 1);
            }
            for (req_id, expected_preedit) in [(6, "niha"), (7, "nih"), (8, "ni")] {
                let s = host.handle_request(
                    req_id,
                    1,
                    pid(),
                    EngineRequest::RouteKeyEvent(key_event(0x08, None)),
                );
                assert!(s.work.is_none());
                assert_eq!(
                    key_decision(&s.replies).edit.as_ref().unwrap().preedit,
                    expected_preedit
                );
            }

            // Cancel and immediately retype "hao" before stale_n finishes.
            let cancel_step = host.handle_request(9, 1, pid(), EngineRequest::Cancel);
            assert!(matches!(
                cancel_step.replies.as_slice(),
                [(_, EngineResponse::Update(edit))] if edit.end_composition
            ));
            let _ = host.handle(1, presentation(10, 20, true));
            for (req_id, ch) in [(10, 'h'), (11, 'a'), (12, 'o')] {
                let s = host.handle_request(req_id, 1, pid(), route_text(ch));
                assert!(s.work.is_none());
            }

            // Late stale result for "n" must NOT publish or overwrite "hao".
            let after_stale = host.finish_query(stale_n.owner, stale_n.query_id, stale_n.query.run());
            assert!(after_stale.pushes.is_empty());
            let work_hao = after_stale.work.expect("fresh query for hao");
            let done = host.finish_query(work_hao.owner, work_hao.query_id, work_hao.query.run());
            let snapshot = ui_snapshot(&done.pushes);
            assert_eq!(snapshot.candidates[0].text, "好");

            // Deferred Space followed by Cancel must execute Space first, then Cancel.
            let _ = host.handle_request(19, 1, pid(), EngineRequest::Cancel);
            let mut s = host.handle_request(20, 1, pid(), route_text('n'));
            let work_n = s.work.take().expect("query for n");
            assert!(host
                .handle_request(21, 1, pid(), EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))))
                .replies
                .is_empty());
            assert!(host
                .handle_request(22, 1, pid(), EngineRequest::Cancel)
                .replies
                .is_empty());
            let done = host.finish_query(work_n.owner, work_n.query_id, work_n.query.run());
            assert_eq!(
                done.replies.iter().map(|(t, _)| t.request_id).collect::<Vec<_>>(),
                vec![21, 22]
            );
            assert_eq!(
                decision(&done.replies[0].1).edit.as_ref().and_then(|e| e.commit.as_deref()),
                Some("你")
            );
            assert!(matches!(done.replies[1].1, EngineResponse::Update(_)));
        }

        #[test]
        fn deferred_space_retries_same_revision_cancel_once_without_looping() {
            let mut host = attached_host("retry-once");
            let mut step = host.handle_request(1, 1, pid(), route_text('n'));
            let work1 = step.work.take().expect("initial query");
            assert!(host
                .handle_request(2, 1, pid(), EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))))
                .replies
                .is_empty());

            // First Ok(None) on the same revision schedules exactly one worker retry.
            let retry_step = host.finish_query(work1.owner, work1.query_id, Ok(None));
            assert!(retry_step.replies.is_empty());
            let work2 = retry_step.work.expect("single retry query");

            // Second Ok(None) on the same revision marks it failed and lets Space reply cleanly.
            let fallback_step = host.finish_query(work2.owner, work2.query_id, Ok(None));
            assert!(fallback_step.work.is_none());
            assert_eq!(fallback_step.replies.len(), 1);
            assert_eq!(fallback_step.replies[0].0.request_id, 2);
            assert!(matches!(fallback_step.replies[0].1, EngineResponse::KeyDecision(_)));
        }

        #[test]
        fn commit_candidate_respects_deferred_fifo_order_and_disconnect() {
            let mut host = attached_host("commit-fifo");
            let mut step = host.handle_request(1, 1, pid(), route_text('n'));
            let work1 = step.work.take().expect("initial query");
            let stale_id = host.handle_request(2, 1, pid(), route_text('i'));
            assert!(stale_id.work.is_none());
            assert!(host
                .handle_request(
                    3,
                    1,
                    pid(),
                    EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))),
                )
                .replies
                .is_empty());

            // CommitCandidate behind queued Space must wait in FIFO order instead of jumping ahead.
            let commit_step = host.handle_request(
                4,
                1,
                pid(),
                EngineRequest::CommitCandidate { candidate_id: 1 },
            );
            assert!(commit_step.replies.is_empty());
            assert!(commit_step.work.is_none());

            let step = host.finish_query(work1.owner, work1.query_id, work1.query.run());
            assert!(step.replies.is_empty());
            let work2 = step.work.expect("fresh query for ni");
            let done = host.finish_query(work2.owner, work2.query_id, work2.query.run());
            assert_eq!(
                done.replies.iter().map(|(t, _)| t.request_id).collect::<Vec<_>>(),
                vec![3, 4]
            );
            assert_eq!(
                decision(&done.replies[0].1).edit.as_ref().and_then(|e| e.commit.as_deref()),
                Some("你")
            );
            assert_eq!(
                done.replies[1].1,
                error(ErrorCode::CandidateOutOfRange.as_u32())
            );

            // Disconnect fails a deferred CommitCandidate with NO_ACTIVE_SESSION.
            let mut step = host.handle_request(10, 1, pid(), route_text('n'));
            let _ = step.work.take().expect("query scheduled");
            let _ = host.handle_request(
                11,
                1,
                pid(),
                EngineRequest::RouteKeyEvent(key_event(VK_SPACE, Some(' '))),
            );
            let _ = host.handle_request(
                12,
                1,
                pid(),
                EngineRequest::CommitCandidate { candidate_id: 1 },
            );
            let disconnected = host.disconnect(1);
            assert_eq!(
                disconnected.replies,
                [
                    (target(1, 11), error(error_code::NO_ACTIVE_SESSION)),
                    (target(1, 12), error(error_code::NO_ACTIVE_SESSION)),
                ]
            );
        }

        #[test]
        fn finish_query_hides_ui_when_composition_ends() {
            let mut host = ui_host("finish-hide");
            let _ = host.handle(1, presentation(10, 20, true));
            let _ = host.handle(1, EngineRequest::Cancel);

            let active = host.session.as_mut().unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let query = active.session.prepare_candidate_query(cancel).unwrap();
            let revision = query.revision();
            active.query_in_flight = Some(InFlightQuery { id: 99, revision });
            active.presentation = Some(PresentationState {
                anchor: anchor(10, 20),
                renderer: CandidatePresentation::Custom,
            });
            active.delivered_ui = Some(DeliveredUi {
                snapshot_revision: 1,
                selectable: true,
                anchor: anchor(10, 20),
            });

            let step = host.finish_query(1, 99, query.run());
            let state = ui_state(&step.pushes);
            assert!(!state.visible && !state.selectable);
            let active = host.session.as_ref().unwrap();
            assert!(active.delivered_ui.is_none());
            assert!(active.presentation.is_none());
        }

        #[test]
        fn prepare_query_failure_marks_revision_failed_and_drains_deferred_keys() {
            let mut host = attached_host("prepare-fail");
            let _ = host.handle_request(1, 1, pid(), route_text('n'));
            let active = host.session.as_mut().unwrap();
            let rev = active.session.revision();
            active.query_in_flight = None;
            active.deferred_keys.push_back(DeferredRequest::Key {
                request_id: 2,
                route: key_event(VK_SPACE, Some(' ')),
            });

            // Move the session to another thread so prepare_candidate_query fails owner-thread check.
            let step = std::thread::spawn(move || {
                let mut step = HostStep::default();
                host.reconcile_active_session(&mut step);
                let active = host.session.as_ref().unwrap();
                assert_eq!(active.query_retry, QueryRetry::Failed(rev));
                assert!(active.query_in_flight.is_none());
                assert!(active.deferred_keys.is_empty());
                step
            })
            .join()
            .unwrap();
            assert_eq!(
                step.replies,
                [(target(1, 2), error(ErrorCode::InvalidHandle.as_u32()))]
            );
        }

        #[test]
        fn dictionary_guide_triggers_once_replays_and_respects_dictionary_sources() {
            // Missing dictionary cache opens cleanly when no dictionary sources exist.
            let dir = TempDir::new("guide-empty");
            let mut host = EngineHost::open(HostOptions::new(dir.path().join("root")))
                .with_key_mappings(test_key_mappings());
            let EngineResponse::Hello(hello) = host.handle(1, hello_tsf()) else {
                panic!("expected Hello");
            };
            assert!(hello.needs_dictionary_guide);
            let _ = host.handle(1, EngineRequest::Attach);

            // English input and Chinese punctuation commits do not enter composition or trigger the guide.
            let english = host.handle_with_step(
                1,
                route_key(b'N' as u16, Some('n'), InputMode::English),
            );
            assert_eq!(english.spawn_ui, None);
            let english = key_decision(&english.replies);
            assert_eq!(english.disposition, KeyDisposition::PassThrough);
            assert!(!english.guide_triggered);
            let comma = host.handle_with_step(1, route_key(0xBC, Some(','), InputMode::Chinese));
            assert_eq!(comma.spawn_ui, None);
            let comma = key_decision(&comma.replies);
            assert!(!comma.guide_triggered);
            let edit = comma.edit.as_ref().unwrap();
            assert_eq!(edit.commit.as_deref(), Some("，"));
            assert!(!edit.composing);

            // First Chinese composition keystroke triggers the guide and cancels preedit.
            let guide_step = host.handle_with_step(1, route_text('n'));
            assert_eq!(guide_step.spawn_ui, Some(UiOpenTarget::Guide));
            assert!(guide_step.work.is_none() && guide_step.pushes.is_empty());
            let guided = key_decision(&guide_step.replies);
            assert_eq!(guided.disposition, KeyDisposition::Consume);
            assert!(guided.effect.is_none() && guided.guide_triggered);
            let edit = guided.edit.as_ref().unwrap();
            assert!(!edit.composing && edit.preedit.is_empty() && edit.commit.is_none());

            // Pending OpenGuide replays as soon as the UI connects.
            let ui_hello = host.handle_with_step(2, hello_ui());
            assert!(matches!(
                ui_hello.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 2,
                    push: UiPush::OpenGuide,
                }]
            ));

            // Later composition in the same EngineHost lifetime does not re-trigger the guide.
            let EngineResponse::Hello(hello) = host.handle(3, hello_tsf()) else {
                panic!("expected Hello");
            };
            assert!(!hello.needs_dictionary_guide);
            let _ = host.handle(1, EngineRequest::Attach);
            let follow = host.handle_with_step(1, route_text('i'));
            assert_eq!(follow.spawn_ui, None);
            assert!(!follow
                .pushes
                .iter()
                .any(|push| matches!(push, HostPush::Ui { push: UiPush::OpenGuide, .. })));
            let follow = key_decision(&follow.replies);
            assert!(!follow.guide_triggered);
            assert_eq!(follow.edit.as_ref().unwrap().preedit, "i");

            // An existing dictionary source suppresses the guide.
            let dir = TempDir::new("guide-sources");
            let data_dir = dir.path().join("root");
            let root = DataRoot::from_path(&data_dir).unwrap();
            root.ensure_layout().unwrap();
            std::fs::write(root.dictionary_dir().join("custom.dict.yaml"), "a\t啊\t1\n").unwrap();
            let mut host = EngineHost::open(HostOptions::new(data_dir))
                .with_key_mappings(test_key_mappings());
            let EngineResponse::Hello(hello) = host.handle(1, hello_tsf()) else {
                panic!("expected Hello");
            };
            assert!(!hello.needs_dictionary_guide);
            let _ = host.handle(1, EngineRequest::Attach);
            let step = host.handle_with_step(1, route_text('n'));
            assert_eq!(step.spawn_ui, None);
            assert!(!key_decision(&step.replies).guide_triggered);
        }
    };
    (projection) => {
        use super::*;

        #[test]
        fn candidate_projection_matches_candidate_navigation_fixture() {
            let doc: serde_json::Value = serde_json::from_str(include_str!(
                "../../../../../tests/fixtures/candidate-navigation.json"
            ))
            .unwrap();
            let snapshot: CandidateSnapshot = serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let initial: CandidateViewport = serde_json::from_value(doc["initial"].clone()).unwrap();

            let mut proj = CandidateProjection {
                generation: snapshot.generation,
                candidates: snapshot.candidates.clone().into(),
                selectable: snapshot.selectable,
                ..Default::default()
            };
            assert_eq!(proj.visible(), snapshot.visible);
            assert!(proj.accept_viewport(initial));
            assert_eq!(proj.selected_id(), snapshot.selected_id);

            for step in doc["steps"].as_array().unwrap() {
                let intent: CandidateIntent = serde_json::from_value(step["intent"].clone()).unwrap();
                let expected: CandidateViewport =
                    serde_json::from_value(step["expected"].clone()).unwrap();
                assert_eq!(proj.project_navigation(intent.nav), Some(intent));
                let page = usize::from(expected.page_index);
                assert_eq!(proj.page, page);
                let expected_id = expected.selected_index.map(|idx| {
                    snapshot.candidates[(expected.page_starts[page] + idx) as usize].id
                });
                assert_eq!(proj.selected_id(), expected_id);
            }
        }
    };
    (view) => {
        use super::*;
        use yivacy_engine::{
            Candidate, CandidateAttribute, CandidateSource, CommitResult, Snapshot, SnapshotStatus,
            TeardownPolicy,
        };

        #[test]
        fn utf8_projection_and_annotations_preserve_surrogates() {
            let snapshot = Snapshot {
                preedit: "😀ab".into(),
                cursor_utf16: 3,
                candidates: vec![Candidate {
                    id: 7,
                    text: "你好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 10,
                    attributes: vec![
                        CandidateAttribute::Abbreviation,
                        CandidateAttribute::Correction,
                        CandidateAttribute::Gram,
                        CandidateAttribute::Onnx,
                        CandidateAttribute::User,
                    ],
                    annotation: Some("hint".into()),
                }],
                generation: 7,
                status: SnapshotStatus::CandidateVisible,
                committed: Some(CommitResult {
                    text: "😀".into(),
                    source: CandidateSource::Generated,
                    candidate_id: 7,
                }),
            };

            let edit = text_edit(&snapshot, TeardownPolicy::CommitPreedit);
            assert_eq!(edit.preedit, "😀ab");
            assert_eq!(edit.cursor_utf16, 3);
            assert_eq!(edit.commit.as_deref(), Some("😀"));

            let items = candidate_items(&snapshot);
            assert_eq!(
                items[0].tags,
                vec![
                    yivacy_ipc::CandidateTag::Correction,
                    yivacy_ipc::CandidateTag::Gram,
                    yivacy_ipc::CandidateTag::Onnx,
                    yivacy_ipc::CandidateTag::User,
                ]
            );
            assert_eq!(items[0].annotation.as_deref(), Some("hint"));
            let host = host_candidates(&items, snapshot.generation, true);
            assert_eq!(host.candidates[0].text, "你好");
            assert_eq!(host.generation, 7);
            assert!(host.selectable);
        }
    };
}

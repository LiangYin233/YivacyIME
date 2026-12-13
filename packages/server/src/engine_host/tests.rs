macro_rules! yivacy_tests {
    (support) => {
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};

        fn test_dict() -> MemoryDictionary {
            MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 2_000),
            ])
        }

        #[allow(dead_code)]
        struct TempDir(std::path::PathBuf);
        impl TempDir {
            #[allow(dead_code)]
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-srv-host-{label}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
            #[allow(dead_code)]
            fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    };
    (host) => {
        yivacy_tests!(support);
        use super::*;
        use yivacy_engine::{
            ConfigInputMode as InputMode, ConfigKeyMapping as KeyMapping,
            ConfigKeyMappingTrigger as KeyMappingTrigger, ConfigKeyModifiers as KeyModifiers,
            ConfigKeyOutput as KeyOutput, ConfigKeyPattern as KeyPattern, KeyEventPhase,
        };
        use yivacy_ipc::engine::{
            CandidateAction, CandidateActionRequest, CandidateOverrideKind, KeyCandidateViewport,
            KeyRouteRequest, KeyRoutingContext, KeyStroke, UserDictionaryClearScope,
            UserDictionaryDeleteRequest, UserDictionaryLayer, UserDictionaryPageRequest,
            UserDictionarySort,
        };
        const VK_SPACE: u16 = 0x20;
        const VK_DOWN: u16 = 0x28;

        fn route_text(ch: char) -> EngineRequest {
            EngineRequest::RouteKeyEvent(KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: ch.to_ascii_uppercase() as u16,
                    unicode: Some(ch),
                    ..Default::default()
                },
                context: KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    ..Default::default()
                },
            })
        }

        fn test_key_mappings() -> Vec<KeyMapping> {
            let mut mappings: Vec<KeyMapping> = ['n', 'i', 'h', 'a', 'o']
                .into_iter()
                .map(|ch| KeyMapping {
                    key: KeyPattern {
                        virtual_key: ch.to_ascii_uppercase() as u16,
                        scan_code: None,
                        extended: None,
                        unicode: Some(ch),
                        modifiers: KeyModifiers(0),
                        input_mode: Some(InputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::InsertCode {
                        text: ch.to_string(),
                    },
                })
                .collect();
            mappings.push(KeyMapping {
                key: KeyPattern {
                    virtual_key: VK_SPACE,
                    scan_code: None,
                    extended: None,
                    unicode: Some(' '),
                    modifiers: KeyModifiers(0),
                    input_mode: None,
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::Commit,
            });
            mappings.push(KeyMapping {
                key: KeyPattern {
                    virtual_key: VK_DOWN,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(0),
                    input_mode: None,
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::Navigate {
                    nav: CandidateNav::Move { delta: 1 },
                },
            });
            mappings.push(KeyMapping {
                key: KeyPattern {
                    virtual_key: 0x31,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::SelectCandidateAt { ordinal: 1 },
            });
            mappings
        }

        fn route_space() -> KeyRouteRequest {
            KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: VK_SPACE,
                    unicode: Some(' '),
                    ..Default::default()
                },
                context: KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    ..Default::default()
                },
            }
        }

        fn route_down() -> KeyRouteRequest {
            KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: VK_DOWN,
                    unicode: None,
                    ..Default::default()
                },
                context: KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    ..Default::default()
                },
            }
        }

        fn route_digit_one(viewport: Option<KeyCandidateViewport>) -> KeyRouteRequest {
            KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: 0x31,
                    unicode: Some('1'),
                    ..Default::default()
                },
                context: KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport,
                    ..Default::default()
                },
            }
        }

        #[test]
        fn presentation_buffers_until_anchor_then_supports_ui_navigation_flip_and_reconnect() {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "nav")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);

            // Typing without UpdatePresentation runs query internally and buffers UI pushes (no (0,0) flicker).
            let mut s1 = host.handle_with_step(1, route_text('n'));
            assert!(s1.pushes.is_empty());
            s1 = host.handle_with_step(1, route_text('i'));
            assert!(s1.pushes.is_empty());

            // Now TSF sends UpdatePresentation(custom_ui = true) -> snapshot flushes immediately.
            let pres_step = host.handle_with_step(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 50,
                        top: 60,
                        right: 60,
                        bottom: 80,
                    },
                    custom_ui: true,
                },
            );
            let generation = match pres_step.pushes.as_slice() {
                [HostPush::Ui {
                    push: UiPush::Snapshot(s),
                    ..
                }] => {
                    assert!(s.visible && s.selectable && s.anchor.left == 50);
                    s.generation
                }
                _ => panic!("expected flushed UiPush::Snapshot"),
            };

            // Down arrow emits UiPush::Intent to UI and clears decision.effect for TSF.
            let nav_step = host.handle_with_step(1, EngineRequest::RouteKeyEvent(route_down()));
            assert!(matches!(
                nav_step.replies.as_slice(),
                [(ReplyTarget { request_id: 1, .. }, EngineResponse::KeyDecision(ref d))]
                    if d.effect.is_none()
            ));
            assert!(matches!(
                nav_step.pushes.as_slice(),
                [HostPush::Ui {
                    push: UiPush::Intent(intent),
                    ..
                }] if intent.navigation_id == 1 && intent.nav == CandidateNav::Move { delta: 1 }
            ));

            // Flipping to custom_ui = false hides UI and pushes compact HostCandidateBatch to TSF.
            let flip_uiless = host.handle_with_step(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 50,
                        top: 60,
                        right: 60,
                        bottom: 80,
                    },
                    custom_ui: false,
                },
            );
            assert!(matches!(
                flip_uiless.pushes.as_slice(),
                [
                    HostPush::Ui {
                        push: UiPush::State(state),
                        ..
                    },
                    HostPush::Tsf {
                        response: EngineResponse::PushHostCandidates(batch),
                        ..
                    }
                ] if !state.visible && batch.generation == generation && batch.selectable && !batch.candidates.is_empty()
            ));

            // In UIless mode, Down keeps KeyEffect::Navigate for TSF.
            let host_nav = host.handle(1, EngineRequest::RouteKeyEvent(route_down()));
            assert!(matches!(
                host_nav,
                EngineResponse::KeyDecision(ref d)
                    if matches!(d.effect, Some(KeyEffect::Navigate { nav: CandidateNav::Move { delta: 1 } }))
            ));

            // Flipping back to custom_ui = true clears host list and restores UI snapshot;
            // reconnecting UI replays the live snapshot too.
            let _ = host.handle_with_step(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 50,
                        top: 60,
                        right: 60,
                        bottom: 80,
                    },
                    custom_ui: true,
                },
            );
            let reconnect = host.handle_with_step(
                3,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            assert_eq!(reconnect.close_connections, vec![2]);
            assert!(matches!(
                reconnect.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 3,
                    push: UiPush::Snapshot(s)
                }] if s.visible && s.anchor.left == 50
            ));
            assert_eq!(host.status().ui_pid, Some(std::process::id()));
        }

        #[test]
        fn candidate_projection_matches_candidate_navigation_fixture_and_deferred_digit() {
            let candidate_ids = [101u32, 102, 103, 104, 105];
            let initial = CandidateViewport {
                page_starts: vec![0, 2, 4],
                navigation_id: 0,
                page_index: 0,
                generation: 1,
                selected_index: Some(1),
            };
            let steps = [
                (1u32, CandidateNav::Move { delta: 1 }, 1u16, Some(0u32)),
                (2, CandidateNav::Page { delta: 1 }, 2, Some(0)),
                (3, CandidateNav::Move { delta: 1 }, 2, Some(0)),
                (4, CandidateNav::Page { delta: 1 }, 2, Some(0)),
                (5, CandidateNav::Move { delta: -4 }, 0, Some(0)),
                (6, CandidateNav::Page { delta: -1 }, 0, Some(0)),
                (7, CandidateNav::Move { delta: 3 }, 1, Some(1)),
                (8, CandidateNav::Page { delta: -1 }, 0, Some(0)),
                (9, CandidateNav::Move { delta: -1 }, 0, Some(0)),
            ];

            let mut proj = CandidateProjection::default();
            proj.generation = 1;
            proj.candidates = candidate_ids
                .iter()
                .map(|&id| CandidateItem {
                    id,
                    text: id.to_string(),
                    tags: Vec::new(),
                    annotation: None,
                    actionable: true,
                    pinned: false,
                })
                .collect();
            proj.visible = true;
            proj.selectable = true;
            assert!(proj.accept_viewport(initial));

            for (nav_id, nav, page_index, selected_index) in steps {
                let emitted = proj.project_navigation(nav).expect("valid nav");
                assert_eq!(emitted.navigation_id, nav_id);
                let page_starts = [0usize, 2, 4];
                let expected_id = selected_index
                    .map(|idx| candidate_ids[page_starts[page_index as usize] + idx as usize]);
                assert_eq!(proj.selected_id(), expected_id);
            }

            // Deferred digit key replays with stale generation on server.
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "digit")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "c".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);
            let _ = host.handle_with_step(1, route_text('n'));
            let mut s2 = host.handle_request(51, 1, std::process::id(), route_text('i'));
            let work = s2.work.take().expect("expected background query");
            let host_step = host.handle_request(
                52,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_digit_one(Some(KeyCandidateViewport {
                    generation: 999,
                    page_start: 0,
                    page_len: 1,
                    selected_index: None,
                }))),
            );
            assert!(host_step.replies.is_empty());
            let finished = host.finish_query(work.owner, work.query_id, work.query.run());
            assert!(matches!(
                finished.replies.as_slice(),
                [(ReplyTarget { request_id: 52, .. }, EngineResponse::KeyDecision(ref d))]
                    if d.edit.as_ref().and_then(|e| e.commit.as_deref()) == Some("你")
            ));
        }

        #[test]
        fn rapid_typing_coalesces_queries_and_ui_select_pushes_edit_and_respects_fifo() {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "coal")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);
            let _ = host.handle(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 10,
                        top: 20,
                        right: 30,
                        bottom: 40,
                    },
                    custom_ui: true,
                },
            );

            // First key starts a query (`step1.work` is Some).
            let mut step1 = host.handle_request(10, 1, std::process::id(), route_text('n'));
            let work1 = step1.work.take().expect("first query scheduled");
            // Second key before `work1` completes does NOT queue a second concurrent job.
            let step2 = host.handle_request(11, 1, std::process::id(), route_text('i'));
            assert!(step2.work.is_none());

            // Completing stale `work1` emits the coalesced `work2`.
            let step3 = host.finish_query(work1.owner, work1.query_id, work1.query.run());
            let work2 = step3.work.expect("coalesced query scheduled");
            let step4 = host.finish_query(work2.owner, work2.query_id, work2.query.run());
            let (cand_id, rev) = match step4.pushes.as_slice() {
                [HostPush::Ui {
                    push: UiPush::Snapshot(s),
                    ..
                }] => (s.candidates[0].id, s.revision),
                other => panic!("expected coalesced UiPush::Snapshot, got {other:?}"),
            };

            // UiSelect emits PushEdit to TSF and hides UI; subsequent stale UiSelect is ignored.
            let select_step = host.handle_request(
                0,
                2,
                std::process::id(),
                EngineRequest::UiSelect {
                    candidate_id: cand_id,
                    snapshot_revision: rev,
                },
            );
            assert!(matches!(
                select_step.pushes.as_slice(),
                [
                    HostPush::Tsf {
                        connection: 1,
                        response: EngineResponse::PushEdit(edit),
                    },
                    HostPush::Ui {
                        connection: 2,
                        push: UiPush::State(state),
                    }
                ] if edit.commit.as_deref() == Some("你") && !state.visible
            ));
            let stale_select = host.handle_request(
                0,
                2,
                std::process::id(),
                EngineRequest::UiSelect {
                    candidate_id: cand_id,
                    snapshot_revision: rev,
                },
            );
            assert!(stale_select.pushes.is_empty());
        }

        #[test]
        fn composition_end_clears_presentation_so_next_composition_waits_for_new_anchor() {
            let anchor = |left, top| ScreenRect {
                left,
                top,
                right: left + 10,
                bottom: top + 20,
            };
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "pres-reset")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);

            let anchor1 = anchor(50, 60);
            let _ = host.handle(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: anchor1,
                    custom_ui: true,
                },
            );

            // First composition shows at anchor1, then ends via Space commit.
            let step1 = host.handle_with_step(1, route_text('n'));
            assert!(matches!(
                step1.pushes.as_slice(),
                [HostPush::Ui {
                    push: UiPush::Snapshot(s),
                    ..
                }] if s.anchor == anchor1
            ));
            let commit_step = host.handle_with_step(1, EngineRequest::RouteKeyEvent(route_space()));
            assert!(matches!(
                commit_step.pushes.as_slice(),
                [HostPush::Ui {
                    push: UiPush::State(state),
                    ..
                }] if !state.visible
            ));

            // Starting a second composition in the same session buffers until TSF sends the new anchor.
            let next_comp = host.handle_with_step(1, route_text('h'));
            assert!(next_comp.pushes.is_empty());

            let anchor2 = anchor(420, 260);
            let flushed = host.handle_with_step(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: anchor2,
                    custom_ui: true,
                },
            );
            assert!(matches!(
                flushed.pushes.as_slice(),
                [HostPush::Ui {
                    push: UiPush::Snapshot(s),
                    ..
                }] if s.visible && s.anchor == anchor2
            ));

            // Cancel also clears presentation so the following composition waits for anchor3.
            let cancel_step = host.handle_with_step(1, EngineRequest::Cancel);
            assert!(matches!(
                cancel_step.pushes.as_slice(),
                [HostPush::Ui {
                    push: UiPush::State(state),
                    ..
                }] if !state.visible
            ));
            assert!(host.handle_with_step(1, route_text('n')).pushes.is_empty());
            let anchor3 = anchor(700, 300);
            let flushed_after_cancel = host.handle_with_step(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: anchor3,
                    custom_ui: true,
                },
            );
            assert!(matches!(
                flushed_after_cancel.pushes.as_slice(),
                [HostPush::Ui {
                    push: UiPush::Snapshot(s),
                    ..
                }] if s.visible && s.anchor == anchor3
            ));
        }

        #[test]
        fn hello_gate_session_takeover_open_settings_and_shutdown_work() {
            let engine = Engine::with_dictionary(test_dict());
            let mut host = EngineHost::new(engine, None, "commit-1")
                .with_debug_logging(true)
                .with_key_mappings(test_key_mappings());

            assert!(matches!(
                host.handle(1, EngineRequest::Attach),
                EngineResponse::Error {
                    code: error_code::HELLO_REQUIRED
                }
            ));
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::Hello {
                        client_id: "BAD ID".into(),
                        role: ClientRole::Tsf,
                    },
                ),
                EngineResponse::Error { code } if code == ProtocolErrorCode::InvalidPayload.as_u32()
            ));
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::Hello {
                        client_id: "tsf-1".into(),
                        role: ClientRole::Tsf,
                    },
                ),
                EngineResponse::Hello(ref hello)
                    if hello.debug_logging && hello.key_preflight.len() == test_key_mappings().len()
            ));
            assert!(matches!(
                host.handle(
                    2,
                    EngineRequest::Hello {
                        client_id: "tsf-2".into(),
                        role: ClientRole::Tsf,
                    },
                ),
                EngineResponse::Hello(_)
            ));

            // OpenSettings before UI connects flags spawn_ui and replays once UI connects.
            let open_before = host.handle_with_step(1, EngineRequest::OpenSettings);
            assert_eq!(open_before.spawn_ui, Some(UiOpenTarget::Settings));
            let ui_hello = host.handle_with_step(
                3,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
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
            assert!(matches!(
                host.handle(1, route_text('n')),
                EngineResponse::KeyDecision(ref d)
                    if d.edit.as_ref().is_some_and(|e| e.preedit == "n")
            ));
            assert!(matches!(
                host.handle(2, EngineRequest::Attach),
                EngineResponse::Update(ref e) if e.end_composition
            ));
            assert!(matches!(
                host.handle(1, EngineRequest::Cancel),
                EngineResponse::Error {
                    code: error_code::NO_ACTIVE_SESSION
                }
            ));

            let restart_only = host.handle_request(
                10,
                3,
                std::process::id(),
                EngineRequest::Shutdown { include_ui: false },
            );
            assert_eq!(restart_only.shutdown_connection, Some(3));
            assert!(restart_only.pushes.is_empty());

            let full_stop = host.handle_request(
                11,
                1,
                std::process::id(),
                EngineRequest::Shutdown { include_ui: true },
            );
            assert_eq!(full_stop.shutdown_connection, Some(1));
            assert!(matches!(
                full_stop.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 3,
                    push: UiPush::Shutdown
                }]
            ));
        }

        #[test]
        fn transfers_a_large_dictionary_and_updates_frequency_and_candidates() {
            use yivacy_host::USER_DICTIONARY_TRANSFER_FILE;
            use yivacy_ipc::engine::{
                UserDictionaryImportBatch, UserDictionaryImportReport, UserDictionaryTransferRow,
            };

            let dir = TempDir::new("dictionary-transfer");
            let root = DataRoot::from_path(dir.path().join("root")).unwrap();
            root.ensure_layout().unwrap();
            root.transaction().write_dictionary_build(test_dict().to_image_bytes(), b"{}").unwrap();
            let mut host = EngineHost::open(HostOptions::new(root.path().to_owned())).unwrap();
            let stage = root.stage_resource().unwrap();
            let name = stage.directory().file_name().unwrap().to_str().unwrap().to_owned();
            let payload = stage.directory().join(USER_DICTIONARY_TRANSFER_FILE);
            let row = |text: &str, reading: &[&str], weight| UserDictionaryTransferRow {
                text: text.into(),
                code: reading.concat(),
                reading: reading.iter().map(|token| (*token).into()).collect(),
                weight,
            };
            let frequency_matches = 16_000;
            let frequency_weight = 7;
            let mut batch = UserDictionaryImportBatch {
                entries: vec![row("你好", &["ni", "hao"], frequency_weight); frequency_matches],
                unsupported: 2,
            };
            batch.entries.extend([
                row("你好", &["ni", "hao"], 1),
                row("你", &["ni"], 0),
                row("好", &["hao"], i64::MAX),
                row("泥嚎", &["ni", "hao"], 12),
                row("泥嚎", &["ni", "hao"], 99),
                row("你好", &["ni", "he"], 6),
            ]);
            let bytes = serde_json::to_vec(&batch).unwrap();
            assert!(bytes.len() > yivacy_ipc::MAX_REQUEST_BYTES);
            std::fs::write(&payload, bytes).unwrap();
            host.handle(1, EngineRequest::Hello {
                client_id: "settings-test".into(), role: ClientRole::Control,
            });
            let import = EngineRequest::UserDictionaryImport { stage: name.clone() };
            assert_eq!(host.handle(1, import.clone()), EngineResponse::UserDictionaryImported(
                UserDictionaryImportReport { added: 2, frequency_updates: frequency_matches as u64 + 2, duplicates: 1, unsupported: 2 },
            ));
            let learning = host.learning_store();
            let first_page = learning.dictionary_page(UserDictionaryLayer::Frequency, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(first_page.total_count, 2);
            let first = first_page.entries.iter().find(|entry| entry.code == "nihao").unwrap();
            assert_eq!(first.text, "你好");
            let imported_frequency = frequency_matches as u64 * frequency_weight as u64 + 1;
            assert_eq!(first.frequency, Some(imported_frequency));
            let first_bonus = learning.context_score_snapshot().unwrap().phrase_bonus_q16("nihao", "你好");
            assert!(first_bonus > 0);
            assert_eq!(host.handle(1, import), EngineResponse::UserDictionaryImported(
                UserDictionaryImportReport { added: 0, frequency_updates: frequency_matches as u64 + 1, duplicates: 3, unsupported: 2 },
            ));
            let second_page = learning.dictionary_page(UserDictionaryLayer::Frequency, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(second_page.entries.iter().find(|entry| entry.code == "nihao").unwrap().frequency, Some(2 * imported_frequency));
            let capped = second_page.entries.iter().find(|entry| entry.code == "hao").unwrap();
            assert_eq!(capped.frequency, Some(1_000_000));
            assert!(learning.context_score_snapshot().unwrap().phrase_bonus_q16("nihao", "你好") > first_bonus);
            assert_eq!(host.handle(1, EngineRequest::UserDictionaryExport { stage: name }), EngineResponse::Ack);
            let rows = host.learning_store().dictionary_page(UserDictionaryLayer::Permanent, 0, 8, UserDictionarySort::Alphabetical, String::new()).unwrap();
            assert_eq!(rows.total_count, 2);
            assert_eq!(rows.entries.iter().find(|entry| entry.text == "泥嚎").unwrap().frequency, Some(12));
            assert!(std::fs::read_to_string(&payload).unwrap().contains("泥嚎"));
            let result = host.engine.new_session().handle(Action::InsertText("nihao".into())).unwrap();
            assert!(result.candidates.iter().any(|candidate| candidate.text == "泥嚎"));
        }

        #[test]
        fn open_data_dir_user_data_export_and_dictionary_ops_work() {
            let dir = TempDir::new("open");
            let not_a_dir = dir.path().join("blocker");
            std::fs::write(&not_a_dir, b"file").unwrap();
            let err = EngineHost::open(HostOptions::new(not_a_dir)).err().unwrap();
            assert!(matches!(err, HostError::DataLayout | HostError::DataRoot));
            assert!(!HostError::DataRoot.to_string().is_empty());

            let data_dir = dir.path().join("root");
            let root = yivacy_host::DataRoot::from_path(&data_dir).unwrap();
            root.ensure_layout().unwrap();
            std::fs::write(
                root.dictionary_dir().join("base.dict.yaml"),
                "nihao\t你好\t10\n",
            )
            .unwrap();
            root.transaction()
                .write_dictionary_build(test_dict().to_image_bytes(), b"{}")
                .unwrap();

            let mut host = EngineHost::open(HostOptions::new(data_dir))
                .unwrap()
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "cli".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);

            for ch in ['n', 'i', 'h', 'a', 'o'] {
                let _ = host.handle(1, route_text(ch));
            }
            let commit_resp = host.handle(1, EngineRequest::RouteKeyEvent(route_space()));
            assert!(matches!(
                commit_resp,
                EngineResponse::KeyDecision(ref d)
                    if d.edit.as_ref().and_then(|e| e.commit.as_ref()).is_some()
            ));
            host.learning_store().flush().unwrap();

            let page = host.handle(
                1,
                EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                    layer: UserDictionaryLayer::Frequency,
                    offset: 0,
                    page_size: 8,
                    sort: UserDictionarySort::Alphabetical,
                    search: String::new(),
                }),
            );
            assert!(matches!(
                page,
                EngineResponse::UserDictionaryPage(ref p) if p.total_count >= 1
            ));

            let export_path = dir.path().join("backup.json");
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDataExport {
                        path: export_path.to_string_lossy().into_owned(),
                    },
                ),
                EngineResponse::Ack
            ));
            assert!(export_path.is_file());

            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest {
                        layer: UserDictionaryLayer::Frequency,
                        code: "nihao".into(),
                        text: "你好".into(),
                    }),
                ),
                EngineResponse::Ack
            ));

            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDictionaryClear {
                        scope: UserDictionaryClearScope::All,
                    },
                ),
                EngineResponse::Ack
            ));
            let cleared = host.handle(
                1,
                EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                    layer: UserDictionaryLayer::Frequency,
                    offset: 0,
                    page_size: 8,
                    sort: UserDictionarySort::Alphabetical,
                    search: String::new(),
                }),
            );
            assert!(matches!(
                cleared,
                EngineResponse::UserDictionaryPage(ref p) if p.total_count == 0
            ));
        }

        #[test]
        fn user_dictionary_delete_only_touches_the_requested_layer() {
            use yivacy_ipc::engine::UserDictionaryPageResponse;

            fn page(
                host: &mut EngineHost,
                layer: UserDictionaryLayer,
            ) -> UserDictionaryPageResponse {
                match host.handle(
                    1,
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
            fn only_row(page: &UserDictionaryPageResponse) -> (String, String, Option<u64>) {
                assert_eq!(page.total_count, 1);
                let [entry] = page.entries.as_slice() else {
                    panic!("expected exactly one row");
                };
                (entry.code.clone(), entry.text.clone(), entry.frequency)
            }

            let dir = TempDir::new("dictionary-delete-layer");
            let root = DataRoot::from_path(dir.path().join("root")).unwrap();
            root.ensure_layout().unwrap();
            root.transaction()
                .write_dictionary_build(test_dict().to_image_bytes(), b"{}")
                .unwrap();
            let mut host = EngineHost::open(HostOptions::new(root.path().to_owned())).unwrap();
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "settings-test".into(),
                    role: ClientRole::Control,
                },
            );

            let learning = host.learning_store();
            learning
                .adjust_dictionary_frequency(
                    UserDictionaryLayer::Frequency,
                    "nihao".into(),
                    "你好".into(),
                    5,
                )
                .unwrap();
            learning
                .adjust_dictionary_frequency(
                    UserDictionaryLayer::Permanent,
                    "nihao".into(),
                    "你好".into(),
                    3,
                )
                .unwrap();
            let pair = ("nihao".to_owned(), "你好".to_owned());
            assert_eq!(
                only_row(&page(&mut host, UserDictionaryLayer::Frequency)),
                (pair.0.clone(), pair.1.clone(), Some(5))
            );
            assert_eq!(
                only_row(&page(&mut host, UserDictionaryLayer::Permanent)),
                (pair.0.clone(), pair.1.clone(), Some(3))
            );

            delete(&mut host, UserDictionaryLayer::Permanent);
            assert_eq!(page(&mut host, UserDictionaryLayer::Permanent).total_count, 0);
            assert_eq!(
                only_row(&page(&mut host, UserDictionaryLayer::Frequency)),
                (pair.0.clone(), pair.1.clone(), Some(5))
            );
            delete(&mut host, UserDictionaryLayer::Permanent);
            assert_eq!(page(&mut host, UserDictionaryLayer::Permanent).total_count, 0);
            assert_eq!(
                only_row(&page(&mut host, UserDictionaryLayer::Frequency)),
                (pair.0.clone(), pair.1.clone(), Some(5))
            );

            learning
                .adjust_dictionary_frequency(
                    UserDictionaryLayer::Permanent,
                    pair.0.clone(),
                    pair.1.clone(),
                    3,
                )
                .unwrap();
            delete(&mut host, UserDictionaryLayer::Frequency);
            assert_eq!(page(&mut host, UserDictionaryLayer::Frequency).total_count, 0);
            assert_eq!(
                only_row(&page(&mut host, UserDictionaryLayer::Permanent)),
                (pair.0.clone(), pair.1.clone(), Some(3))
            );
            delete(&mut host, UserDictionaryLayer::Frequency);
            assert_eq!(page(&mut host, UserDictionaryLayer::Frequency).total_count, 0);
            assert_eq!(
                only_row(&page(&mut host, UserDictionaryLayer::Permanent)),
                (pair.0, pair.1, Some(3))
            );
        }

        #[test]
        fn ui_candidate_action_stores_an_override_and_republishes_the_list() {
            let dir = TempDir::new("candidate-action");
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
                .unwrap()
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);
            let _ = host.handle(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 10,
                        top: 20,
                        right: 30,
                        bottom: 40,
                    },
                    custom_ui: true,
                },
            );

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
            let action = |candidate_id, snapshot_revision, action| {
                EngineRequest::UiCandidateAction(CandidateActionRequest {
                    candidate_id,
                    snapshot_revision,
                    action,
                })
            };

            // A connection that is not the subscribed UI cannot act on candidates.
            let from_tsf = host.handle_request(
                0,
                1,
                std::process::id(),
                action(candidate.id, snapshot.revision, CandidateAction::Block),
            );
            assert!(from_tsf.pushes.is_empty());

            let blocked = host.handle_request(
                0,
                2,
                std::process::id(),
                action(candidate.id, snapshot.revision, CandidateAction::Block),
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
                } if republished.revision != snapshot.revision
                    && republished.candidates.iter().all(|item| item.text != "你好")
            )));

            let page = host.handle(
                1,
                EngineRequest::CandidateOverridePage {
                    offset: 0,
                    page_size: 8,
                },
            );
            assert!(matches!(
                page,
                EngineResponse::CandidateOverridePage(ref page)
                    if page.total_count == 1
                        && page.entries[0].code == "nihao"
                        && page.entries[0].text == "你好"
                        && page.entries[0].kind == CandidateOverrideKind::Blocked
            ));

            // The republished list moved the revision on, so the old one is stale.
            let stale = host.handle_request(
                0,
                2,
                std::process::id(),
                action(candidate.id, snapshot.revision, CandidateAction::Pin),
            );
            assert!(stale.pushes.is_empty());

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
            let page = host.handle(
                1,
                EngineRequest::CandidateOverridePage {
                    offset: 0,
                    page_size: 8,
                },
            );
            assert!(matches!(
                page,
                EngineResponse::CandidateOverridePage(ref page) if page.total_count == 0
            ));

            assert_eq!(
                host.handle(1, EngineRequest::CandidateOverrideClearAll),
                EngineResponse::Ack
            );
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::CandidateOverridePage {
                        offset: 0,
                        page_size: 8,
                    },
                ),
                EngineResponse::CandidateOverridePage(ref page) if page.total_count == 0
            ));
        }

        #[test]
        fn ui_candidate_action_reports_overrides_and_adjusts_counts() {
            let dir = TempDir::new("candidate-action-restore");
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
                .unwrap()
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);
            let _ = host.handle(
                1,
                EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 10,
                        top: 20,
                        right: 30,
                        bottom: 40,
                    },
                    custom_ui: true,
                },
            );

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

            let mut act = |candidate_id, snapshot_revision, action| {
                host.handle_request(
                    0,
                    2,
                    std::process::id(),
                    EngineRequest::UiCandidateAction(CandidateActionRequest {
                        candidate_id,
                        snapshot_revision,
                        action,
                    }),
                )
            };
            let republished = |step: &HostStep| {
                step.pushes.iter().find_map(|push| match push {
                    HostPush::Ui {
                        push: UiPush::Snapshot(snapshot),
                        ..
                    } => Some(snapshot.clone()),
                    _ => None,
                })
            };

            let pinned = act(candidate.id, snapshot.revision, CandidateAction::Pin);
            let pinned = republished(&pinned).expect("pinning republishes the list");
            let pinned_candidate = pinned
                .candidates
                .iter()
                .find(|item| item.text == "你好")
                .expect("pinning keeps the candidate");

            // A dictionary word counts in the dynamic frequency layer.
            let adjusted = act(
                pinned_candidate.id,
                pinned.revision,
                CandidateAction::AdjustCount { delta: 2 },
            );
            republished(&adjusted).expect("adjusting republishes the list");
            let mut frequency = |layer| {
                host.handle(
                    1,
                    EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                        layer,
                        offset: 0,
                        page_size: 8,
                        sort: yivacy_ipc::engine::UserDictionarySort::default(),
                        search: String::new(),
                    }),
                )
            };
            assert!(matches!(
                frequency(yivacy_ipc::engine::UserDictionaryLayer::Frequency),
                EngineResponse::UserDictionaryPage(ref page)
                    if page.total_count == 1
                        && page.entries[0].code == "nihao"
                        && page.entries[0].text == "你好"
                        && page.entries[0].frequency == Some(2)
            ));
            assert!(matches!(
                frequency(yivacy_ipc::engine::UserDictionaryLayer::Permanent),
                EngineResponse::UserDictionaryPage(ref page) if page.total_count == 0
            ));
        }

        #[test]
        fn disconnect_detach_and_attach_takeover_fail_deferred_key() {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "c")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "c1".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);
            let _ = host.handle_request(10, 1, std::process::id(), route_text('n'));
            let deferred = host.handle_request(
                11,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
            );
            assert!(deferred.replies.is_empty());

            let disc = host.disconnect(1);
            assert!(matches!(
                disc.replies.as_slice(),
                [(
                    ReplyTarget { request_id: 11, .. },
                    EngineResponse::Error {
                        code: error_code::NO_ACTIVE_SESSION
                    }
                )]
            ));

            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "c1".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);
            let _ = host.handle_request(20, 1, std::process::id(), route_text('n'));
            let _ = host.handle_request(
                21,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
            );
            let detach_step =
                host.handle_request(22, 1, std::process::id(), EngineRequest::Detach);
            assert!(matches!(
                detach_step.replies.as_slice(),
                [
                    (
                        ReplyTarget { request_id: 21, .. },
                        EngineResponse::Error {
                            code: error_code::NO_ACTIVE_SESSION
                        }
                    ),
                    (ReplyTarget { request_id: 22, .. }, EngineResponse::Ack)
                ]
            ));
        }

        #[test]
        fn blind_typing_defers_space_across_cancelled_query_and_commits_after_fresh_query() {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "blind")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "c1".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);

            let mut step1 = host.handle_request(10, 1, std::process::id(), route_text('n'));
            let work1 = step1.work.take().expect("first query scheduled");

            // Rapid second key cancels `work1` and advances the session revision.
            let step2 = host.handle_request(11, 1, std::process::id(), route_text('i'));
            assert!(step2.work.is_none());

            // Space while stale `work1` is still in flight must defer instead of computing sync.
            let step3 = host.handle_request(
                12,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
            );
            assert!(step3.replies.is_empty());
            assert!(step3.work.is_none());

            // Completing stale `work1` re-parks Space and launches one fresh query for `ni`.
            let step4 = host.finish_query(work1.owner, work1.query_id, work1.query.run());
            assert!(step4.replies.is_empty());
            let work2 = step4.work.expect("fresh query scheduled for latest revision");

            // Completing `work2` replays the deferred Space key and commits "你".
            let step5 = host.finish_query(work2.owner, work2.query_id, work2.query.run());
            assert!(matches!(
                step5.replies.as_slice(),
                [(ReplyTarget { request_id: 12, .. }, EngineResponse::KeyDecision(ref d))]
                    if d.edit.as_ref().and_then(|e| e.commit.as_deref()) == Some("你")
            ));
        }

        #[test]
        fn deferred_key_still_replies_when_current_revision_query_fails() {
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "err")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "c1".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = host.handle(1, EngineRequest::Attach);

            let mut step1 = host.handle_request(10, 1, std::process::id(), route_text('n'));
            let work1 = step1.work.take().expect("first query scheduled");

            let step2 = host.handle_request(
                11,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
            );
            assert!(step2.replies.is_empty());

            let step3 = host.finish_query(
                work1.owner,
                work1.query_id,
                Err(YivacyError::new(yivacy_engine::ErrorCode::Internal)),
            );
            assert!(matches!(
                step3.replies.as_slice(),
                [(ReplyTarget { request_id: 11, .. }, EngineResponse::KeyDecision(_))]
            ));
        }

        #[test]
        fn missing_dictionary_guide_triggers_once_when_chinese_composition_begins() {
            let dir = TempDir::new("guide-empty");
            let data_dir = dir.path().join("root");
            let mut mappings = test_key_mappings();
            mappings.push(KeyMapping {
                key: KeyPattern {
                    virtual_key: 0xBC,
                    scan_code: None,
                    extended: None,
                    unicode: Some(','),
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing: None,
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::CommitTextAfterComposition {
                    text: "，".to_owned(),
                },
            });

            // Missing dictionary cache opens cleanly when no dictionary sources exist.
            let mut host = EngineHost::open(HostOptions::new(data_dir))
                .unwrap()
                .with_key_mappings(mappings);
            let hello = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            assert!(matches!(
                hello,
                EngineResponse::Hello(EngineHello {
                    needs_dictionary_guide: true,
                    ..
                })
            ));
            let _ = host.handle(1, EngineRequest::Attach);

            // English input does not enter composition or trigger the guide.
            let english_step = host.handle_with_step(
                1,
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStroke {
                        virtual_key: b'N' as u16,
                        unicode: Some('n'),
                        ..Default::default()
                    },
                    context: KeyRoutingContext {
                        input_mode: InputMode::English,
                        ..Default::default()
                    },
                }),
            );
            assert_eq!(english_step.spawn_ui, None);
            assert!(matches!(
                english_step.replies.as_slice(),
                [(
                    _,
                    EngineResponse::KeyDecision(KeyDecisionResponse {
                        disposition: yivacy_engine::KeyDisposition::PassThrough,
                        guide_triggered: false,
                        ..
                    })
                )]
            ));

            // Chinese punctuation commit without entering preedit does not trigger the guide.
            let comma_step = host.handle_with_step(
                1,
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStroke {
                        virtual_key: 0xBC,
                        unicode: Some(','),
                        ..Default::default()
                    },
                    context: KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        ..Default::default()
                    },
                }),
            );
            assert_eq!(comma_step.spawn_ui, None);
            assert!(matches!(
                comma_step.replies.as_slice(),
                [(
                    _,
                    EngineResponse::KeyDecision(KeyDecisionResponse {
                        guide_triggered: false,
                        edit: Some(edit),
                        ..
                    })
                )] if edit.commit.as_deref() == Some("，") && !edit.composing
            ));

            // First Chinese composition keystroke triggers the guide and cancels preedit.
            let guide_step = host.handle_with_step(1, route_text('n'));
            assert_eq!(guide_step.spawn_ui, Some(UiOpenTarget::Guide));
            assert!(guide_step.work.is_none());
            assert!(guide_step.pushes.is_empty());
            assert!(matches!(
                guide_step.replies.as_slice(),
                [(
                    _,
                    EngineResponse::KeyDecision(KeyDecisionResponse {
                        disposition: yivacy_engine::KeyDisposition::Consume,
                        effect: None,
                        guide_triggered: true,
                        edit: Some(edit),
                        ..
                    })
                )] if !edit.composing && edit.preedit.is_empty() && edit.commit.is_none()
            ));

            // Pending OpenGuide replays as soon as the UI connects.
            let ui_hello = host.handle_with_step(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            assert!(matches!(
                ui_hello.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 2,
                    push: UiPush::OpenGuide,
                }]
            ));

            // Later composition in the same EngineHost lifetime does not re-trigger the guide.
            let second_hello = host.handle(
                3,
                EngineRequest::Hello {
                    client_id: "tsf-2".into(),
                    role: ClientRole::Tsf,
                },
            );
            assert!(matches!(
                second_hello,
                EngineResponse::Hello(EngineHello {
                    needs_dictionary_guide: false,
                    ..
                })
            ));
            let _ = host.handle(1, EngineRequest::Attach);
            let follow_step = host.handle_with_step(1, route_text('i'));
            assert_eq!(follow_step.spawn_ui, None);
            assert!(!follow_step
                .pushes
                .iter()
                .any(|push| matches!(push, HostPush::Ui { push: UiPush::OpenGuide, .. })));
            assert!(matches!(
                follow_step.replies.as_slice(),
                [(
                    _,
                    EngineResponse::KeyDecision(KeyDecisionResponse {
                        guide_triggered: false,
                        edit: Some(edit),
                        ..
                    })
                )] if edit.preedit == "i"
            ));
        }

        #[test]
        fn dictionary_source_suppresses_guide_and_connected_ui_receives_open_guide_push() {
            let dir = TempDir::new("guide-sources");
            let data_dir = dir.path().join("root");
            let root = yivacy_host::DataRoot::from_path(&data_dir).unwrap();
            root.ensure_layout().unwrap();
            std::fs::write(root.dictionary_dir().join("custom.dict.yaml"), "a\t啊\t1\n").unwrap();

            let mut host = EngineHost::open(HostOptions::new(data_dir))
                .unwrap()
                .with_key_mappings(test_key_mappings());
            let hello = host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            assert!(matches!(
                hello,
                EngineResponse::Hello(EngineHello {
                    needs_dictionary_guide: false,
                    ..
                })
            ));
            let _ = host.handle(1, EngineRequest::Attach);
            let step = host.handle_with_step(1, route_text('n'));
            assert_eq!(step.spawn_ui, None);
            assert!(matches!(
                step.replies.as_slice(),
                [(
                    _,
                    EngineResponse::KeyDecision(KeyDecisionResponse {
                        guide_triggered: false,
                        ..
                    })
                )]
            ));

            // When UI is already connected, triggering the guide pushes UiPush::OpenGuide directly.
            let mut connected_host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "commit")
                .with_key_mappings(test_key_mappings())
                .with_dictionary_guide(true);
            let _ = connected_host.handle(
                2,
                EngineRequest::Hello {
                    client_id: "ui".into(),
                    role: ClientRole::Ui,
                },
            );
            let _ = connected_host.handle(
                1,
                EngineRequest::Hello {
                    client_id: "tsf".into(),
                    role: ClientRole::Tsf,
                },
            );
            let _ = connected_host.handle(1, EngineRequest::Attach);
            let triggered = connected_host.handle_with_step(1, route_text('n'));
            assert_eq!(triggered.spawn_ui, None);
            assert!(matches!(
                triggered.pushes.as_slice(),
                [HostPush::Ui {
                    connection: 2,
                    push: UiPush::OpenGuide,
                }]
            ));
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

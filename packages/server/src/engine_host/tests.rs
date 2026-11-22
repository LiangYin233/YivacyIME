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
            fn path(&self) -> &std::path::Path { &self.0 }
        }
        impl Drop for TempDir {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
    };
    (host) => {
        yivacy_tests!(support);
        use super::*;
        use std::sync::atomic::AtomicBool;
        use yivacy_ipc::engine::{
            AttachRequest, EditAction, EditRequest, EngineAction, HelloRequest, InputRequest,
            KeyContext, KeyRouteRequest, KeyStrokeView, UserDataExportRequest, UserDataMergeRequest,
            UserDictionaryClearRequest, UserDictionaryClearScope, UserDictionaryDeleteRequest,
            UserDictionaryLayer, UserDictionaryPageRequest,
        };
        use yivacy_engine::{
            ConfigInputMode as InputMode, ConfigKeyMapping as KeyMapping,
            ConfigKeyMappingTrigger as KeyMappingTrigger, ConfigKeyModifiers as KeyModifiers,
            ConfigKeyOutput as KeyOutput, ConfigKeyPattern as KeyPattern, KeyEventPhase,
        };
        const VK_SPACE: u16 = 0x20;

        #[test]
        fn hello_gate_probe_session_takeover_and_shutdown_enforce_protocol() {
            let engine = Engine::with_dictionary(test_dict());
            let mut host = EngineHost::new(engine, None, "commit-1");

            // Attach before Hello is rejected with HELLO_REQUIRED.
            assert!(matches!(
                host.handle(1, EngineRequest::Attach(AttachRequest {})),
                EngineResponse::Error(e) if e.code == error_code::HELLO_REQUIRED
            ));

            assert!(matches!(
                host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "tsf-1".into() })),
                EngineResponse::Hello(_)
            ));
            assert!(matches!(
                host.handle(2, EngineRequest::Hello(HelloRequest { client_id: "tsf-2".into() })),
                EngineResponse::Hello(_)
            ));

            // Probe succeeds for matching client_id + PID, fails for unknown id with HELLO_REQUIRED.
            assert!(matches!(
                host.handle(99, EngineRequest::Probe { client_id: "tsf-1".into() }),
                EngineResponse::Ack
            ));
            assert!(matches!(
                host.handle(99, EngineRequest::Probe { client_id: "unknown".into() }),
                EngineResponse::Error(e) if e.code == error_code::HELLO_REQUIRED
            ));

            // Attach on conn 1, type "ni", then conn 2 takes over the session.
            assert!(matches!(
                host.handle(1, EngineRequest::Attach(AttachRequest {})),
                EngineResponse::Update(_)
            ));
            assert!(matches!(
                host.handle(1, EngineRequest::Input(InputRequest { action: EngineAction::Key(KeyStrokeView::text('n')) })),
                EngineResponse::Update(ref u) if u.view.preedit_utf16 == vec![b'n' as u16]
            ));
            assert!(matches!(
                host.handle(2, EngineRequest::Attach(AttachRequest {})),
                EngineResponse::Update(ref u) if u.view.end_composition
            ));
            // Connection 1 now lost the active session.
            assert!(matches!(
                host.handle(1, EngineRequest::Input(InputRequest { action: EngineAction::Commit })),
                EngineResponse::Error(e) if e.code == error_code::NO_ACTIVE_SESSION
            ));

            let step = host.handle_request(10, 2, std::process::id(), EngineRequest::Shutdown, None);
            assert!(step.shutdown_requested);
            assert!(matches!(step.replies.as_slice(), [(10, EngineResponse::Shutdown)]));
        }

        #[test]
        fn open_data_dir_user_data_export_merge_and_dictionary_ops_work() {
            let dir = TempDir::new("open");
            // Passing a regular file as data_dir fails cleanly with DataLayout (or DataRoot).
            let not_a_dir = dir.path().join("blocker");
            std::fs::write(&not_a_dir, b"file").unwrap();
            let err = EngineHost::open(HostOptions::new(not_a_dir)).err().unwrap();
            assert!(matches!(err, HostError::DataLayout | HostError::DataRoot));
            assert!(!HostError::DataRoot.to_string().is_empty());

            let data_dir = dir.path().join("root");
            let root = yivacy_host::DataRoot::from_path(&data_dir).unwrap();
            root.ensure_layout().unwrap();
            root.transaction()
                .write_dictionary_build(test_dict().to_image_bytes(), b"{}")
                .unwrap();

            let mut host = EngineHost::open(HostOptions::new(data_dir)).unwrap();
            assert!(matches!(
                host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "cli".into() })),
                EngineResponse::Hello(_)
            ));
            assert!(matches!(
                host.handle(1, EngineRequest::Attach(AttachRequest {})),
                EngineResponse::Update(_)
            ));

            // Commit a phrase so LearningStore records an entry.
            for ch in ['n', 'i', 'h', 'a', 'o'] {
                let _ = host.handle(1, EngineRequest::Input(InputRequest { action: EngineAction::Key(KeyStrokeView::text(ch)) }));
            }
            let commit_resp = host.handle(1, EngineRequest::Input(InputRequest { action: EngineAction::Commit }));
            assert!(matches!(commit_resp, EngineResponse::Update(ref u) if u.view.commit_utf16.is_some()));
            host.learning_store().flush().unwrap();

            // User dictionary pagination, export, validation of merge paths, async merge, busy lock, delete & clear.
            let page = host.handle(
                1,
                EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                    layer: UserDictionaryLayer::Frequency,
                    offset: 0,
                    page_size: 8,
                }),
            );
            assert!(matches!(page, EngineResponse::UserDictionaryPage(ref p) if p.total_count >= 1));

            let export_path = dir.path().join("backup.json");
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDataExport(UserDataExportRequest {
                        path: export_path.to_string_lossy().into_owned(),
                    }),
                ),
                EngineResponse::Ack
            ));

            // Relative merge path or wrong db path is rejected with INVALID_INPUT.
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDataMerge(UserDataMergeRequest {
                        database_path: root.user_db().to_string_lossy().into_owned(),
                        input_path: "relative.json".into(),
                    }),
                ),
                EngineResponse::Error(e) if e.code == error_code::INVALID_INPUT
            ));

            // Clear then merge backup back via async HostWork::Merge.
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDictionaryClear(UserDictionaryClearRequest {
                        scope: UserDictionaryClearScope::All,
                    }),
                ),
                EngineResponse::Ack
            ));

            let merge_step = host.handle_request(
                5,
                1,
                std::process::id(),
                EngineRequest::UserDataMerge(UserDataMergeRequest {
                    database_path: root.user_db().to_string_lossy().into_owned(),
                    input_path: export_path.to_string_lossy().into_owned(),
                }),
                None,
            );
            // Concurrent merge while maintenance_running fails with MAINTENANCE_BUSY.
            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDataMerge(UserDataMergeRequest {
                        database_path: root.user_db().to_string_lossy().into_owned(),
                        input_path: export_path.to_string_lossy().into_owned(),
                    }),
                ),
                EngineResponse::Error(e) if e.code == error_code::MAINTENANCE_BUSY
            ));

            let HostWork::Merge { request_id, input_path, learning } = merge_step.work.into_iter().next().unwrap() else {
                panic!("expected HostWork::Merge");
            };
            let merge_resp = run_merge(&learning, &input_path);
            let done_step = host.finish_merge(request_id, merge_resp);
            assert!(matches!(
                done_step.replies.as_slice(),
                [(5, EngineResponse::UserDataMerged(r))] if r.frequency.added >= 1
            ));

            // Delete single entry succeeds cleanly.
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
        }

        #[test]
        fn async_refresh_cancellation_and_synchronous_key_route_complete_cleanly() {
            let mappings = vec![KeyMapping {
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
            }];
            let engine = Engine::with_dictionary(test_dict());
            let mut host = EngineHost::new(engine, None, "commit-2").with_key_mappings(mappings);
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));

            // Deferred edit leaves candidates stale until RefreshCandidates completes.
            assert!(matches!(
                host.handle(1, EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text('n')) })),
                EngineResponse::Update(ref u) if !u.view.candidates_selectable
            ));

            // Pre-cancelled RefreshCandidates returns retained Update without scheduling work.
            let cancelled = Arc::new(AtomicBool::new(true));
            let cancelled_step = host.handle_request(
                20,
                1,
                std::process::id(),
                EngineRequest::RefreshCandidates { refresh_id: 1 },
                Some(cancelled),
            );
            assert!(matches!(
                cancelled_step.replies.as_slice(),
                [(20, EngineResponse::Update(ref u))] if !u.view.candidates_selectable
            ));
            assert!(cancelled_step.work.is_empty());
            assert!(matches!(
                host.handle_with_refresh_cancellation(
                    1,
                    std::process::id(),
                    EngineRequest::RefreshCandidates { refresh_id: 2 },
                    Some(Arc::new(AtomicBool::new(true))),
                ),
                EngineResponse::Update(ref u) if !u.view.candidates_selectable
            ));

            // RouteKeyEvent computes the candidates it needs and replies in the same step.
            for ch in ['i', 'h', 'a', 'o'] {
                let _ = host.handle(1, EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text(ch)) }));
            }
            let route_step = host.handle_request(
                30,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStrokeView { virtual_key: VK_SPACE, ..KeyStrokeView::text(' ') },
                    context: KeyContext {
                        input_mode: InputMode::Chinese,
                        viewport: None,
                        navigation_pending: false,
                        tap_chorded: false,
                    },
                }),
                None,
            );
            assert!(route_step.work.is_empty());
            assert!(matches!(
                route_step.replies.as_slice(),
                [(30, EngineResponse::KeyDecision(ref d))]
                    if d.view.as_ref().and_then(|v| v.commit_utf16.as_ref()).is_some()
            ));

            // When a background refresh is already in flight for the current revision,
            // RouteKeyEvent joins that query and completes when finish_query runs.
            for ch in ['n', 'i', 'h', 'a', 'o'] {
                let _ = host.handle(1, EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text(ch)) }));
            }
            let mut bg_step = host.handle_request(
                40,
                1,
                std::process::id(),
                EngineRequest::RefreshCandidates { refresh_id: 3 },
                None,
            );
            assert!(bg_step.replies.is_empty());
            assert_eq!(bg_step.work.len(), 1);
            let joined_step = host.handle_request(
                41,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStrokeView { virtual_key: VK_SPACE, ..KeyStrokeView::text(' ') },
                    context: KeyContext {
                        input_mode: InputMode::Chinese,
                        viewport: None,
                        navigation_pending: false,
                        tap_chorded: false,
                    },
                }),
                None,
            );
            assert!(joined_step.replies.is_empty());
            assert!(joined_step.work.is_empty());
            let Some(HostWork::Query {
                owner,
                query_id,
                request_id,
                query,
            }) = bg_step.work.pop()
            else {
                panic!("expected background query work");
            };
            let finished_step = host.finish_query(owner, query_id, request_id, query.run());
            assert_eq!(finished_step.replies.len(), 2);
            assert_eq!(finished_step.replies[0].0, 40);
            assert!(matches!(
                &finished_step.replies[1],
                (41, EngineResponse::KeyDecision(ref d))
                    if d.view.as_ref().and_then(|v| v.commit_utf16.as_ref()).is_some()
            ));
        }

        #[test]
        fn disconnect_detach_and_attach_takeover_fail_deferred_key_and_clear_query_tracker() {
            let mappings = vec![KeyMapping {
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
            }];
            let route_space = || KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStrokeView {
                    virtual_key: VK_SPACE,
                    ..KeyStrokeView::text(' ')
                },
                context: KeyContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                    tap_chorded: false,
                },
            };

            // 1. disconnect while holding a deferred_key fails it with NO_ACTIVE_SESSION.
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "c")
                .with_key_mappings(mappings.clone());
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c1".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));
            let _ = host.handle(1, EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text('n')) }));
            let mut bg = host.handle_request(10, 1, std::process::id(), EngineRequest::RefreshCandidates { refresh_id: 1 }, None);
            let deferred = host.handle_request(11, 1, std::process::id(), EngineRequest::RouteKeyEvent(route_space()), None);
            assert!(deferred.replies.is_empty());

            let disc = host.disconnect(1);
            assert!(matches!(
                disc.replies.as_slice(),
                [(11, EngineResponse::Error(e))] if e.code == error_code::NO_ACTIVE_SESSION
            ));
            let HostWork::Query { owner, query_id, request_id, query } = bg.work.pop().unwrap() else {
                panic!("expected query");
            };
            let finished = host.finish_query(owner, query_id, request_id, query.run());
            assert!(matches!(
                finished.replies.as_slice(),
                [(10, EngineResponse::Error(e))] if e.code == error_code::NO_ACTIVE_SESSION
            ));

            // 2. Detach fails deferred_key and clears QueryTracker so re-attach refresh_id=1 is not superseded.
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c1".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));
            let _ = host.handle(1, EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text('n')) }));
            let _ = host.handle_request(20, 1, std::process::id(), EngineRequest::RefreshCandidates { refresh_id: 5 }, None);
            let _ = host.handle_request(21, 1, std::process::id(), EngineRequest::RouteKeyEvent(route_space()), None);
            let detach_step = host.handle_request(22, 1, std::process::id(), EngineRequest::Detach, None);
            assert!(matches!(
                detach_step.replies.as_slice(),
                [(21, EngineResponse::Error(e)), (22, EngineResponse::Ack)] if e.code == error_code::NO_ACTIVE_SESSION
            ));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));
            let _ = host.handle(1, EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text('n')) }));
            let next_bg = host.handle_request(23, 1, std::process::id(), EngineRequest::RefreshCandidates { refresh_id: 1 }, None);
            assert_eq!(next_bg.work.len(), 1);

            // 3. Attach takeover by another connection fails old owner's deferred_key.
            let _ = host.handle(2, EngineRequest::Hello(HelloRequest { client_id: "c2".into() }));
            let _ = host.handle_request(24, 1, std::process::id(), EngineRequest::RouteKeyEvent(route_space()), None);
            let takeover = host.handle_request(25, 2, std::process::id(), EngineRequest::Attach(AttachRequest {}), None);
            assert!(matches!(
                takeover.replies.as_slice(),
                [(24, EngineResponse::Error(e)), (25, EngineResponse::Update(_))] if e.code == error_code::NO_ACTIVE_SESSION
            ));
        }
    };
    (view) => {
        use super::*;
        use yivacy_engine::{
            Candidate, CandidateAttribute, CandidateSource, CommitResult, Snapshot, SnapshotStatus,
            TeardownPolicy,
        };
        use yivacy_ipc::engine::CandidateUpdateKind;

        #[test]
        fn utf16_projection_annotations_and_edit_actions_preserve_surrogates() {
            let snapshot = Snapshot {
                preedit: "😀ab".into(),
                cursor_utf16: 3, // 😀 (2 UTF-16 units) + 'a' (1)
                segments: Vec::new(),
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
                        CandidateAttribute::User,
                    ],
                    annotation: Some("hint".into()),
                }],
                status: SnapshotStatus::CandidateVisible,
                committed: Some(CommitResult {
                    text: "😀".into(),
                    source: CandidateSource::Generated,
                    candidate_id: 7,
                }),
            };

            let view = session_view(&snapshot, true, TeardownPolicy::CommitPreedit);
            assert_eq!(view.preedit_utf16, "😀ab".encode_utf16().collect::<Vec<_>>());
            assert_eq!(view.cursor_utf16, 3);
            assert_eq!(view.commit_utf16.as_deref(), Some("😀".encode_utf16().collect::<Vec<_>>().as_slice()));
            assert_eq!(view.candidate_update, CandidateUpdateKind::Replace);
            assert_eq!(view.candidates[0].annotation.as_deref(), Some("纠错 · gram · user · hint"));

            let retained = retained_session_view(&snapshot, false, TeardownPolicy::CancelComposition);
            assert_eq!(retained.candidate_update, CandidateUpdateKind::Keep);
            assert!(retained.candidates.is_empty());
            assert_eq!(retained.teardown_policy, TeardownPolicy::CancelComposition);

            assert_eq!(edit_action(EditAction::Backspace), Action::Backspace);
            assert_eq!(edit_action(EditAction::Delete), Action::Delete);
        }
    };
}

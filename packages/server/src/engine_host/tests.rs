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
            AttachRequest, EngineAction, HelloRequest, InputRequest, KeyCandidateViewport,
            KeyContext, KeyRouteRequest, KeyStrokeView, UserDataExportRequest,
            UserDictionaryClearRequest, UserDictionaryClearScope, UserDictionaryDeleteRequest,
            UserDictionaryLayer, UserDictionaryPageRequest,
        };
        use yivacy_engine::{
            ConfigInputMode as InputMode, ConfigKeyMapping as KeyMapping,
            ConfigKeyMappingTrigger as KeyMappingTrigger, ConfigKeyModifiers as KeyModifiers,
            ConfigKeyOutput as KeyOutput, ConfigKeyPattern as KeyPattern, KeyEventPhase,
        };
        const VK_SPACE: u16 = 0x20;

        fn route_text(ch: char) -> EngineRequest {
            EngineRequest::RouteKeyEvent(KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStrokeView {
                    virtual_key: ch.to_ascii_uppercase() as u16,
                    unicode: Some(ch),
                    ..Default::default()
                },
                context: KeyContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                    tap_chorded: false,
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
            mappings
        }

        fn route_space() -> KeyRouteRequest {
            KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStrokeView {
                    virtual_key: VK_SPACE,
                    unicode: Some(' '),
                    ..Default::default()
                },
                context: KeyContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                    tap_chorded: false,
                },
            }
        }

        fn numbered_key_mappings() -> Vec<KeyMapping> {
            let mut mappings = test_key_mappings();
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

        fn route_digit_one(generation: u64) -> KeyRouteRequest {
            KeyRouteRequest {
                phase: KeyEventPhase::Down,
                stroke: KeyStrokeView {
                    virtual_key: 0x31,
                    unicode: Some('1'),
                    ..Default::default()
                },
                context: KeyContext {
                    input_mode: InputMode::Chinese,
                    viewport: Some(KeyCandidateViewport {
                        generation,
                        seats: vec![0],
                        selected_index: None,
                    }),
                    navigation_pending: false,
                    tap_chorded: false,
                },
            }
        }

        #[test]
        fn deferred_digit_key_replays_with_stale_generation_and_commits_candidate() {
            let engine = Engine::with_dictionary(test_dict());
            let mut host = EngineHost::new(engine, None, "commit-digit")
                .with_key_mappings(numbered_key_mappings());
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));

            // The first letter publishes a candidate batch and its generation.
            let _ = host.handle(1, route_text('n'));
            let mut first = host.handle_request(
                50,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c".into(),
                    refresh_id: 1,
                },
                None,
            );
            let work = first.work.take().expect("expected the first query work");
            let finished =
                host.finish_query(work.owner, work.query_id, work.request_id, work.query.run());
            let generation = match &finished.replies[0].1 {
                EngineResponse::Update(update) => update.view.generation,
                other => panic!("expected an update, got {other:?}"),
            };

            // The next letter invalidates that page and starts a new query.
            let _ = host.handle(1, route_text('i'));
            let mut second = host.handle_request(
                51,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c".into(),
                    refresh_id: 2,
                },
                None,
            );
            let work = second.work.take().expect("expected the second query work");

            // The digit joins the in-flight query and is replayed with the stale page.
            let deferred = host.handle_request(
                52,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_digit_one(generation)),
                None,
            );
            assert!(deferred.replies.is_empty());

            let finished =
                host.finish_query(work.owner, work.query_id, work.request_id, work.query.run());
            assert_eq!(finished.replies.len(), 2);
            let committed = match &finished.replies[1].1 {
                EngineResponse::KeyDecision(decision) => decision
                    .view
                    .as_ref()
                    .and_then(|view| view.commit_utf16.clone()),
                other => panic!("expected a key decision, got {other:?}"),
            };
            assert_eq!(
                committed,
                Some("你".encode_utf16().collect::<Vec<_>>()),
                "the replay must commit the fresh first candidate, never the raw code plus digit"
            );
        }

        #[test]
        fn hello_gate_probe_session_takeover_and_shutdown_enforce_protocol() {
            let engine = Engine::with_dictionary(test_dict());
            let mut host = EngineHost::new(engine, None, "commit-1").with_key_mappings(test_key_mappings());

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

            // Attach on conn 1, type "n", then conn 2 takes over the session.
            assert!(matches!(
                host.handle(1, EngineRequest::Attach(AttachRequest {})),
                EngineResponse::Update(_)
            ));
            assert!(matches!(
                host.handle(1, route_text('n')),
                EngineResponse::KeyDecision(ref d)
                    if d.view.as_ref().is_some_and(|v| v.preedit_utf16 == vec![b'n' as u16])
            ));
            assert!(matches!(
                host.handle(2, EngineRequest::Attach(AttachRequest {})),
                EngineResponse::Update(ref u) if u.view.end_composition
            ));
            // Connection 1 now lost the active session.
            assert!(matches!(
                host.handle(1, EngineRequest::Input(InputRequest { action: EngineAction::Cancel })),
                EngineResponse::Error(e) if e.code == error_code::NO_ACTIVE_SESSION
            ));

            let step = host.handle_request(10, 2, std::process::id(), EngineRequest::Shutdown, None);
            assert!(step.shutdown_requested);
            assert!(matches!(step.replies.as_slice(), [(10, EngineResponse::Shutdown)]));
        }

        #[test]
        fn open_data_dir_user_data_export_and_dictionary_ops_work() {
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

            let mut host = EngineHost::open(HostOptions::new(data_dir))
                .unwrap()
                .with_key_mappings(test_key_mappings());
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
                let _ = host.handle(1, route_text(ch));
            }
            let commit_resp = host.handle(1, EngineRequest::RouteKeyEvent(route_space()));
            assert!(matches!(
                commit_resp,
                EngineResponse::KeyDecision(ref d)
                    if d.view.as_ref().and_then(|v| v.commit_utf16.as_ref()).is_some()
            ));
            host.learning_store().flush().unwrap();

            // User dictionary pagination, export, delete & clear.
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
            assert!(export_path.is_file());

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

            assert!(matches!(
                host.handle(
                    1,
                    EngineRequest::UserDictionaryClear(UserDictionaryClearRequest {
                        scope: UserDictionaryClearScope::All,
                    }),
                ),
                EngineResponse::Ack
            ));
            let cleared = host.handle(
                1,
                EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                    layer: UserDictionaryLayer::Frequency,
                    offset: 0,
                    page_size: 8,
                }),
            );
            assert!(matches!(cleared, EngineResponse::UserDictionaryPage(ref p) if p.total_count == 0));
        }

        #[test]
        fn async_refresh_cancellation_and_synchronous_key_route_complete_cleanly() {
            let engine = Engine::with_dictionary(test_dict());
            let mut host =
                EngineHost::new(engine, None, "commit-2").with_key_mappings(test_key_mappings());
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));

            // Deferred edit leaves candidates stale until QueryCandidates completes.
            assert!(matches!(
                host.handle(1, route_text('n')),
                EngineResponse::KeyDecision(ref d)
                    if d.view.as_ref().is_some_and(|v| !v.candidates_selectable)
            ));

            // Pre-cancelled QueryCandidates returns retained Update without scheduling work.
            let cancelled = Arc::new(AtomicBool::new(true));
            let cancelled_step = host.handle_request(
                20,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c".into(),
                    refresh_id: 1,
                },
                Some(cancelled),
            );
            assert!(matches!(
                cancelled_step.replies.as_slice(),
                [(20, EngineResponse::Update(ref u))] if !u.view.candidates_selectable
            ));
            assert!(cancelled_step.work.is_none());
            assert!(matches!(
                host.handle_with_refresh_cancellation(
                    1,
                    std::process::id(),
                    EngineRequest::QueryCandidates {
                        client_id: "c".into(),
                        refresh_id: 2,
                    },
                    Some(Arc::new(AtomicBool::new(true))),
                ),
                EngineResponse::Update(ref u) if !u.view.candidates_selectable
            ));

            // RouteKeyEvent computes the candidates it needs and replies in the same step.
            for ch in ['i', 'h', 'a', 'o'] {
                let _ = host.handle(1, route_text(ch));
            }
            let route_step = host.handle_request(
                30,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
                None,
            );
            assert!(route_step.work.is_none());
            assert!(matches!(
                route_step.replies.as_slice(),
                [(30, EngineResponse::KeyDecision(ref d))]
                    if d.view.as_ref().and_then(|v| v.commit_utf16.as_ref()).is_some()
            ));

            // When a background refresh is already in flight for the current revision,
            // RouteKeyEvent joins that query and completes when finish_query runs.
            for ch in ['n', 'i', 'h', 'a', 'o'] {
                let _ = host.handle(1, route_text(ch));
            }
            let mut bg_step = host.handle_request(
                40,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c".into(),
                    refresh_id: 3,
                },
                None,
            );
            assert!(bg_step.replies.is_empty());
            let work = bg_step.work.take().expect("expected background query work");
            let joined_step = host.handle_request(
                41,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
                None,
            );
            assert!(joined_step.replies.is_empty());
            assert!(joined_step.work.is_none());

            let finished_step =
                host.finish_query(work.owner, work.query_id, work.request_id, work.query.run());
            assert_eq!(finished_step.replies.len(), 2);
            assert_eq!(finished_step.replies[0].0, 40);
            assert!(matches!(
                &finished_step.replies[1],
                (41, EngineResponse::KeyDecision(ref d))
                    if d.view.as_ref().and_then(|v| v.commit_utf16.as_ref()).is_some()
            ));
        }

        #[test]
        fn disconnect_detach_and_attach_takeover_fail_deferred_key_and_clear_refresh_state() {
            // 1. disconnect while holding a deferred_key fails it with NO_ACTIVE_SESSION.
            let mut host = EngineHost::new(Engine::with_dictionary(test_dict()), None, "c")
                .with_key_mappings(test_key_mappings());
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c1".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));
            let _ = host.handle(1, route_text('n'));
            let mut bg = host.handle_request(
                10,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c1".into(),
                    refresh_id: 1,
                },
                None,
            );
            let deferred = host.handle_request(
                11,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
                None,
            );
            assert!(deferred.replies.is_empty());

            let disc = host.disconnect(1);
            assert!(matches!(
                disc.replies.as_slice(),
                [(11, EngineResponse::Error(e))] if e.code == error_code::NO_ACTIVE_SESSION
            ));
            let work = bg.work.take().expect("expected query");
            let finished =
                host.finish_query(work.owner, work.query_id, work.request_id, work.query.run());
            assert!(matches!(
                finished.replies.as_slice(),
                [(10, EngineResponse::Error(e))] if e.code == error_code::NO_ACTIVE_SESSION
            ));

            // 2. Detach fails deferred_key and clears refresh state so re-attach refresh_id=1 is not superseded.
            let _ = host.handle(1, EngineRequest::Hello(HelloRequest { client_id: "c1".into() }));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));
            let _ = host.handle(1, route_text('n'));
            let _ = host.handle_request(
                20,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c1".into(),
                    refresh_id: 5,
                },
                None,
            );
            let _ = host.handle_request(
                21,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
                None,
            );
            let detach_step = host.handle_request(22, 1, std::process::id(), EngineRequest::Detach, None);
            assert!(matches!(
                detach_step.replies.as_slice(),
                [(21, EngineResponse::Error(e)), (22, EngineResponse::Ack)] if e.code == error_code::NO_ACTIVE_SESSION
            ));
            let _ = host.handle(1, EngineRequest::Attach(AttachRequest {}));
            let _ = host.handle(1, route_text('n'));
            let next_bg = host.handle_request(
                23,
                1,
                std::process::id(),
                EngineRequest::QueryCandidates {
                    client_id: "c1".into(),
                    refresh_id: 1,
                },
                None,
            );
            assert!(next_bg.work.is_some());

            // 3. Attach takeover by another connection fails old owner's deferred_key.
            let _ = host.handle(2, EngineRequest::Hello(HelloRequest { client_id: "c2".into() }));
            let _ = host.handle_request(
                24,
                1,
                std::process::id(),
                EngineRequest::RouteKeyEvent(route_space()),
                None,
            );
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
        fn utf16_projection_and_annotations_preserve_surrogates() {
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
                generation: 7,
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
        }
    };
}

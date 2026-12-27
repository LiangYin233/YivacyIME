macro_rules! yivacy_tests {
    (temp_dir) => {
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-srv-main-{label}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
            fn path(&self) -> &Path {
                &self.0
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    };

    (main) => {
        use super::*;
        yivacy_tests!(temp_dir);

        #[test]
        fn calendar_fields_follow_the_unix_epoch_and_offset() {
            let time = yivacy_engine::LocalDateTime::from_unix_seconds(1_700_000_000, 480);
            assert_eq!(
                (time.year, time.month, time.day, time.hour, time.minute, time.second),
                (2023, 11, 15, 6, 13, 20)
            );
            assert_eq!((time.weekday, time.unix_seconds), (3, 1_700_000_000));
            assert_eq!(yivacy_engine::LocalDateTime::from_unix_seconds(0, 0).weekday, 4);
        }

        #[test]
        fn cli_parse_validate_octagram_and_extension_loading_enforce_contracts() {
            let parsed = parse(vec![
                "--dictionary".into(),
                "d.bin".into(),
                "--log".into(),
                "s.log".into(),
                "--data-dir".into(),
                "data".into(),
            ])
            .unwrap();
            assert_eq!(parsed.dictionary, Some(PathBuf::from("d.bin")));
            assert_eq!(parsed.log, Some(PathBuf::from("s.log")));
            assert_eq!(parsed.data_dir, Some(PathBuf::from("data")));
            assert!(parse(vec!["--dictionary".into()])
                .err()
                .unwrap()
                .contains("--dictionary"));
            assert!(parse(vec!["--help".into()]).err().unwrap().contains("usage:"));
            assert!(parse(vec!["--bogus".into()]).is_err());

            let dir = TempDir::new("oct");
            assert_eq!(validate_octagram_arguments(&[]), ExitCode::from(EXIT_USAGE));
            let missing = dir.path().join("missing.gram");
            assert_eq!(
                validate_octagram_arguments(&[missing.to_string_lossy().into_owned()]),
                ExitCode::from(EXIT_OCTAGRAM)
            );
            let mut minimal = vec![0u8; 52];
            minimal[..17].copy_from_slice(b"Rime::Grammar/1.0");
            minimal[36..52].copy_from_slice(
                &[
                    2u32.to_le_bytes(),
                    4i32.to_le_bytes(),
                    0u32.to_le_bytes(),
                    1u32.to_le_bytes(),
                ]
                .concat(),
            );
            let valid_gram = dir.path().join("valid.gram");
            std::fs::write(&valid_gram, &minimal).unwrap();
            assert_eq!(
                validate_octagram_arguments(&[valid_gram.to_string_lossy().into_owned()]),
                ExitCode::SUCCESS
            );

            let missing_emoji = dir.path().join("no_emoji.json");
            let missing_symbol = dir.path().join("no_symbol.json");
            let loaded = load_extension_resources(&missing_emoji, &missing_symbol).unwrap();
            let emoji_cfg = yivacy_engine::ExtensionConfig {
                emoji_enabled: true,
                symbol_enabled: false,
                ..yivacy_engine::ExtensionConfig::default()
            };
            let symbol_cfg = yivacy_engine::ExtensionConfig {
                emoji_enabled: false,
                symbol_enabled: true,
                ..yivacy_engine::ExtensionConfig::default()
            };
            assert!(!loaded
                .presentation_candidates("kaixin", 0, emoji_cfg, None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(!loaded
                .presentation_candidates("jia", 0, symbol_cfg, None)
                .unwrap()
                .unwrap()
                .is_empty());

            let write = |name: &str, body: &str| {
                let path = dir.path().join(name);
                std::fs::write(&path, body).unwrap();
                path
            };
            let user_emoji = write(
                "emoji.json",
                r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#,
            );
            let user_symbol = write(
                "symbol.json",
                r#"[{"codes":["symtest"],"symbol":"§","label":null}]"#,
            );
            let overridden = load_extension_resources(&user_emoji, &user_symbol).unwrap();
            assert_eq!(
                overridden
                    .presentation_candidates("tagtest", 0, emoji_cfg, None)
                    .unwrap()
                    .unwrap()[0]
                    .text,
                "✨"
            );
            assert_eq!(
                overridden
                    .presentation_candidates("symtest", 0, symbol_cfg, None)
                    .unwrap()
                    .unwrap()[0]
                    .text,
                "§"
            );

            let bad = write("bad.json", "{not json");
            assert!(load_extension_resources(&bad, &missing_symbol).is_err());
            assert!(load_extension_resources(&missing_emoji, &bad).is_err());
        }
    };
    (server) => {
        use crate::host::HostOptions;
        use super::*;
        use std::path::Path;
        yivacy_tests!(temp_dir);
        use yivacy_ipc::engine::{
            decode_engine_response_frame, encode_framed_engine_request_into, ClientRole,
        };
        use yivacy_ipc::{ScreenRect, UiPush};
        use yivacy_winpipe::{read_frame_timeout, write_preframed_timeout, PipeStream};

        #[test]
        fn user_data_round_trips_on_the_control_pipe() {
            use yivacy_host::DataRoot;
            use yivacy_winpipe::engine::{exchange, handshake};

            let dir = TempDir::new("dictionary-pipe");
            let root = DataRoot::from_path(dir.path().join("root")).unwrap();
            let host = EngineHost::open(HostOptions::new(root.path().to_owned()));
            let backup = dir.path().join("backup.json");
            std::fs::write(&backup, br#"{"entries":[],"context_bigrams":[{"previous_word":"a","next_word":"b","frequency":2,"effective_frequency":2}]}"#).unwrap();

            let timeout = Duration::from_secs(5);
            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.Dictionary.{}", std::process::id());
            let thread = thread::spawn({
                let pipe_name = pipe_name.clone();
                move || {
                    let mut core = ServerCore::new(
                        Duration::from_millis(
                            yivacy_host::ServerParameters::DEFAULT.shutdown_ack_timeout_ms,
                        ),
                        host,
                    ).unwrap();
                    PipeReactor::run(
                        ReactorConfig {
                            pipe_name,
                            first_instance: true,
                            accept_retry: Duration::from_millis(20),
                            first_frame_timeout: Some(timeout),
                            inter_frame_timeout: Some(timeout),
                            write_timeout: timeout,
                        },
                        &mut core,
                    ).unwrap();
                }
            });
            let deadline = std::time::Instant::now() + timeout;
            let mut control = PipeStream::connect(&pipe_name, timeout).unwrap();
            handshake(&mut control, deadline).unwrap();
            let output = dir.path().join("restored.json");
            let imported = exchange(&mut control, &EngineRequest::UserDataImport { path: backup.to_string_lossy().into_owned() }, deadline);
            let exported = exchange(&mut control, &EngineRequest::UserDataExport { path: output.to_string_lossy().into_owned() }, deadline);
            let shut_down = exchange(&mut control, &EngineRequest::Shutdown { include_ui: false }, deadline);
            assert_eq!(shut_down.unwrap(), EngineResponse::Shutdown);
            thread.join().unwrap();
            assert!(matches!(imported.unwrap(), EngineResponse::UserDataImported(report) if report.context_bigrams.added == 1));
            assert_eq!(exported.unwrap(), EngineResponse::Ack);
            let restored: serde_json::Value = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
            assert_eq!(restored["context_bigrams"], serde_json::json!([{
                "previous_word": "a", "next_word": "b", "frequency": 2, "effective_frequency": 2.0
            }]));
        }

        #[test]
        fn iocp_server_multiplexes_tsf_and_ui_on_one_pipe_and_honors_shutdown() {
            use std::sync::atomic::AtomicBool;
            use yivacy_engine::{
                ConfigInputMode as InputMode, KeyEventPhase, LearningEvent, LearningSink,
            };
            use yivacy_ipc::engine::{KeyRouteRequest, KeyRoutingContext, KeyStroke};

            struct DropSentinelSink(Arc<AtomicBool>);
            impl LearningSink for DropSentinelSink {
                fn record(&self, _event: LearningEvent) -> bool {
                    false
                }
            }
            impl Drop for DropSentinelSink {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }

            let mappings = yivacy_host::key_mappings::build_key_mappings(
                &yivacy_host::key_mappings::default_toggle_input_shortcuts(),
                &yivacy_host::key_mappings::default_paging_shortcuts(),
            );
            let preflight_len = mappings.len();
            let host_dropped = Arc::new(AtomicBool::new(false));
            let dict = yivacy_dict::MemoryDictionary::new([
                yivacy_dict::DictionaryEntry::from_syllables("你", ["ni"], 1_000),
            ]);
            let engine = yivacy_engine::Engine::with_dictionary(dict)
                .with_learning_sink(Arc::new(DropSentinelSink(Arc::clone(&host_dropped))));
            let host = EngineHost::new(engine, None, "test-commit").with_key_mappings(mappings);
            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.SrvIocp.{}", std::process::id());
            let mut core = ServerCore::new(
                Duration::from_millis(
                    yivacy_host::ServerParameters::DEFAULT.shutdown_ack_timeout_ms,
                ),
                host,
            )
            .unwrap();
            let server_thread = thread::spawn({
                let pipe_name = pipe_name.clone();
                move || {
                    PipeReactor::run(
                        ReactorConfig {
                            pipe_name,
                            first_instance: true,
                            accept_retry: Duration::from_millis(20),
                            first_frame_timeout: Some(Duration::from_secs(2)),
                            inter_frame_timeout: Some(Duration::from_secs(2)),
                            write_timeout: Duration::from_secs(2),
                        },
                        &mut core,
                    )
                    .unwrap();
                    core.host.is_none()
                }
            });

            let send = |stream: &mut PipeStream, id: u64, req: &EngineRequest| {
                let mut buf = Vec::new();
                encode_framed_engine_request_into(id, req, &mut buf).unwrap();
                write_preframed_timeout(stream, &buf, Duration::from_secs(2)).unwrap();
            };
            let recv = |stream: &mut PipeStream| {
                let bytes = read_frame_timeout(stream, Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
                decode_engine_response_frame(&bytes).unwrap()
            };

            let mut ui = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
            send(&mut ui, 1, &EngineRequest::Hello { role: ClientRole::Ui });
            assert!(matches!(recv(&mut ui), (1, EngineResponse::Hello(_))));

            let mut tsf = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
            send(&mut tsf, 1, &EngineRequest::Hello { role: ClientRole::Tsf });
            assert!(matches!(
                recv(&mut tsf),
                (1, EngineResponse::Hello(ref hello))
                    if !hello.debug_logging && hello.key_preflight.len() == preflight_len
            ));

            send(&mut tsf, 2, &EngineRequest::Attach);
            assert!(matches!(recv(&mut tsf), (2, EngineResponse::Update(_))));

            send(
                &mut tsf,
                0,
                &EngineRequest::UpdatePresentation {
                    anchor: ScreenRect {
                        left: 100,
                        top: 200,
                        right: 110,
                        bottom: 220,
                    },
                    presentation: yivacy_ipc::CandidatePresentation::Custom(yivacy_ipc::CandidateTarget { owner: 42, source: 100, element: 7 }),
                },
            );
            for (req_id, vk, ch) in [(3u64, b'N' as u16, 'n'), (4u64, b'I' as u16, 'i')] {
                send(
                    &mut tsf,
                    req_id,
                    &EngineRequest::RouteKeyEvent(KeyRouteRequest {
                        left_context: (req_id == 3).then(|| "host prefix".into()),
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: vk,
                            unicode: Some(ch),
                            ..Default::default()
                        },
                        context: KeyRoutingContext {
                            input_mode: InputMode::Chinese,
                            ..Default::default()
                        },
                    }),
                );
                assert!(matches!(
                    recv(&mut tsf),
                    (request_id, EngineResponse::KeyDecision(_)) if request_id == req_id
                ));
            }

            let (cand_id, rev) = match recv(&mut ui) {
                (0, EngineResponse::UiPush(UiPush::Snapshot(s))) => {
                    assert!(s.visible && s.selectable);
                    (s.candidates[0].id, s.revision)
                }
                other => panic!("expected UiPush::Snapshot, got {other:?}"),
            };

            // UI selects candidate -> TSF receives PushEdit(request_id == 0) + UI receives hidden State.
            send(
                &mut ui,
                0,
                &EngineRequest::UiSelect {
                    candidate_id: cand_id,
                    snapshot_revision: rev,
                },
            );
            assert!(matches!(
                recv(&mut tsf),
                (0, EngineResponse::PushEdit(ref edit))
                    if edit.commit.as_deref() == Some("你") && edit.end_composition
            ));
            assert!(matches!(
                recv(&mut ui),
                (0, EngineResponse::UiPush(UiPush::State(ref state))) if !state.visible
            ));

            send(&mut tsf, 6, &EngineRequest::Shutdown { include_ui: true });
            assert_eq!(recv(&mut tsf), (6, EngineResponse::Shutdown));
            assert!(matches!(
                recv(&mut ui),
                (0, EngineResponse::UiPush(UiPush::Shutdown))
            ));
            assert!(host_dropped.load(Ordering::SeqCst));
            assert!(server_thread.join().unwrap());
        }

        #[test]
        fn query_worker_coalesces_unstarted_work() {
            use std::time::Instant;
            use yivacy_ipc::engine::KeyStroke;

            let dict = yivacy_dict::MemoryDictionary::new([
                yivacy_dict::DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                yivacy_dict::DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                yivacy_dict::DictionaryEntry::from_syllables("你好", ["ni", "hao"], 3_000),
            ]);
            let engine = yivacy_engine::Engine::with_dictionary(dict);
            let mut session = engine.new_session();

            // Submit directly to an unspawned worker so coalescing is deterministic.
            let unspawned = QueryWorker {
                state: Mutex::new(QueryWorkerState {
                    pending: None,
                    latest: None,
                    completed: None,
                    shutdown: false,
                }),
                notify: Condvar::new(),
                waker: OnceLock::new(),
            };
            let mut tokens = Vec::new();
            let mut last_work = None;
            for (query_id, ch) in [(1u64, 'n'), (2, 'i'), (3, 'h'), (4, 'a'), (5, 'o')] {
                let _ = session
                    .edit(yivacy_engine::Action::Key(KeyStroke {
                        virtual_key: ch.to_ascii_uppercase() as u16,
                        unicode: Some(ch),
                        ..Default::default()
                    }))
                    .unwrap();
                let tok = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let query = session.prepare_candidate_query(Arc::clone(&tok)).unwrap();
                tokens.push(tok);
                let work = HostWork {
                    owner: 1,
                    query_id,
                    query,
                };
                if let Some(prev) = last_work.replace(work) {
                    unspawned.submit(prev);
                }
            }
            unspawned.submit(last_work.take().unwrap());
            for (i, tok) in tokens[..4].iter().enumerate() {
                assert!(
                    tok.load(AtomicOrdering::Acquire),
                    "superseded pending job {i} was not cancelled"
                );
            }
            assert!(!tokens[4].load(AtomicOrdering::Acquire));
            assert_eq!(unspawned.state.lock().unwrap().latest, Some((1, 5)));

            // Cancel clears latest and cancels the queued job; shutdown rejects new work.
            unspawned.cancel_pending_for(1);
            assert!(tokens[4].load(AtomicOrdering::Acquire));
            assert_eq!(unspawned.state.lock().unwrap().latest, None);
            unspawned.shutdown();
            let rejected_tok = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let rejected_query = session
                .prepare_candidate_query(Arc::clone(&rejected_tok))
                .unwrap();
            unspawned.submit(HostWork {
                owner: 1,
                query_id: 6,
                query: rejected_query,
            });
            assert!(rejected_tok.load(AtomicOrdering::Acquire));

            // Spawned worker executes submitted work and delivers the result.
            let worker = QueryWorker::spawn().unwrap();
            let final_tok = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let final_query = session
                .prepare_candidate_query(Arc::clone(&final_tok))
                .unwrap();
            worker.submit(HostWork {
                owner: 1,
                query_id: 7,
                query: final_query,
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            let completed = loop {
                if let Some(item) = worker.take_completed() {
                    break item;
                }
                assert!(Instant::now() < deadline, "query worker timed out");
                thread::yield_now();
            };
            assert_eq!(completed.query_id, 7);
            let applied = session
                .apply_candidate_query(completed.result.unwrap().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(applied.candidates[0].text, "你好");
            assert!(worker.take_completed().is_none());
            worker.shutdown();
        }
    };
}

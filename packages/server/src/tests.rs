macro_rules! yivacy_tests {
    (main) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(PathBuf);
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
            fn path(&self) -> &Path { &self.0 }
        }
        impl Drop for TempDir {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }

        #[test]
        fn cli_parse_validate_octagram_and_extension_loading_enforce_contracts() {
            let parsed = parse(vec![
                "--dictionary".into(), "d.bin".into(),
                "--log".into(), "s.log".into(),
                "--data-dir".into(), "data".into(),
            ])
            .unwrap();
            assert_eq!(parsed.dictionary, Some(PathBuf::from("d.bin")));
            assert_eq!(parsed.log, Some(PathBuf::from("s.log")));
            assert_eq!(parsed.data_dir, Some(PathBuf::from("data")));

            assert!(parse(vec!["--dictionary".into()]).err().unwrap().contains("--dictionary"));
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
                &[2u32.to_le_bytes(), 4i32.to_le_bytes(), 0u32.to_le_bytes(), 1u32.to_le_bytes()]
                    .concat(),
            );
            let valid_gram = dir.path().join("valid.gram");
            std::fs::write(&valid_gram, &minimal).unwrap();
            assert_eq!(
                validate_octagram_arguments(&[valid_gram.to_string_lossy().into_owned()]),
                ExitCode::SUCCESS
            );

            // Extension resources: missing user overrides still load builtin; user override merges; bad JSON fails.
            let missing_emoji = dir.path().join("no_emoji.json");
            let missing_symbol = dir.path().join("no_symbol.json");
            let loaded = load_extension_resources(&missing_emoji, &missing_symbol).unwrap();
            assert!(!loaded.emoji_table.lookup("kaixin").is_empty());
            assert!(!loaded.symbol_table.lookup("jia").is_empty());

            let user_emoji = dir.path().join("emoji.json");
            std::fs::write(&user_emoji, r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#.as_bytes()).unwrap();
            let user_symbol = dir.path().join("symbol.json");
            std::fs::write(&user_symbol, r#"[{"codes":["symtest"],"symbol":"§","label":null}]"#.as_bytes()).unwrap();
            let with_override = load_extension_resources(&user_emoji, &user_symbol).unwrap();
            assert_eq!(with_override.emoji_table.lookup("tagtest")[0].emoji, "✨");
            assert_eq!(with_override.symbol_table.lookup("symtest")[0].symbol, "§");

            let bad_emoji = dir.path().join("bad.json");
            std::fs::write(&bad_emoji, b"{not json").unwrap();
            assert!(load_extension_resources(&bad_emoji, &missing_symbol).is_err());
            assert!(load_extension_resources(&missing_emoji, &bad_emoji).is_err());
        }
    };
    (server) => {
        use super::*;
        use yivacy_ipc::engine::{decode_engine_response, CandidateUpdateKind, SessionView};
        use yivacy_ipc::CandidateItem;
        use yivacy_winpipe::read_frame_timeout;

        fn sample_view(count: usize, selectable: bool, commit: Option<&str>) -> SessionView {
            SessionView {
                composing: true,
                preedit: "a".into(),
                cursor_utf16: 1,
                commit: commit.map(str::to_owned),
                end_composition: false,
                teardown_policy: yivacy_engine::TeardownPolicy::CommitPreedit,
                candidates_selectable: selectable,
                generation: 0,
                candidate_update: CandidateUpdateKind::Replace,
                candidates: (1..=count as u32)
                    .map(|id| CandidateItem {
                        id,
                        text: format!("候{id}"),
                        annotation: None,
                    })
                    .collect(),
            }
        }

        #[test]
        fn write_response_frames_streams_preview_and_tail_for_query_candidates() {
            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.SrvFrames.{}", std::process::id());
            let cli_handle = std::thread::spawn({
                let pipe_name = pipe_name.clone();
                move || PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap()
            });
            let mut srv_stream =
                PipeStream::server_timeout(&pipe_name, true, Duration::from_secs(2)).unwrap();
            let mut cli_stream = cli_handle.join().unwrap();

            // 130 candidates on QueryCandidates -> 64 CandidatePreview + 66 Update (Append).
            let total = CANDIDATES_PER_TRANSFER_PAGE * 2 + 2;
            write_response_frames(
                EngineResponse::Update(sample_view(total, true, None)),
                &mut srv_stream,
                Duration::from_secs(2),
                true,
            )
            .unwrap();
            let first = decode_engine_response(
                &read_frame_timeout(&mut cli_stream, Duration::from_secs(2))
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            let last = decode_engine_response(
                &read_frame_timeout(&mut cli_stream, Duration::from_secs(2))
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            assert!(matches!(
                first,
                EngineResponse::CandidatePreview(ref v)
                    if v.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
                        && v.candidate_update == CandidateUpdateKind::Replace
            ));
            assert!(matches!(
                last,
                EngineResponse::Update(ref v)
                    if v.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE + 2
                        && v.candidate_update == CandidateUpdateKind::Append
            ));

            // Commit responses or non-query responses emit a single Update frame.
            write_response_frames(
                EngineResponse::Update(sample_view(
                    CANDIDATES_PER_TRANSFER_PAGE + 1,
                    true,
                    Some("x"),
                )),
                &mut srv_stream,
                Duration::from_secs(2),
                true,
            )
            .unwrap();
            let single = decode_engine_response(
                &read_frame_timeout(&mut cli_stream, Duration::from_secs(2))
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            assert!(matches!(
                single,
                EngineResponse::Update(v)
                    if v.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE + 1
                        && v.candidate_update == CandidateUpdateKind::Replace
            ));
        }

        #[test]
        fn run_host_dispatches_requests_and_honors_shutdown() {
            let dict = yivacy_dict::MemoryDictionary::default();
            let engine = yivacy_engine::Engine::with_dictionary(dict);
            let host = EngineHost::new(engine, Some("pack-1".into()), "test-commit");
            let (tx, rx) = mpsc::channel::<HostMessage>();
            let (comp_tx, comp_rx) = mpsc::channel::<HostMessage>();
            let (reply_tx, reply_rx) = mpsc::channel::<EngineResponse>();

            // Create an isolated loopback pipe just to satisfy HostReply::stream without touching product pipes.
            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.SrvHost.{}", std::process::id());
            let cli_handle = std::thread::spawn({
                let pipe_name = pipe_name.clone();
                move || PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap()
            });
            let srv_stream = PipeStream::server_timeout(&pipe_name, true, Duration::from_secs(2)).unwrap();
            let _cli_stream = cli_handle.join().unwrap();

            let host_thread = std::thread::spawn(move || {
                run_host(
                    yivacy_host::ServerParameters::DEFAULT,
                    host,
                    rx,
                    Logger::new(None, "warn"),
                    comp_tx,
                )
            });

            tx.send(HostMessage::Request {
                connection: 1,
                process_id: std::process::id(),
                request: EngineRequest::Hello {
                    client_id: "srv-test".into(),
                },
                refresh_cancellation: None,
                reply: HostReply {
                    sender: reply_tx.clone(),
                    stream: srv_stream,
                },
                shutdown_written: None,
            })
            .unwrap();
            assert!(matches!(
                reply_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                EngineResponse::Ack
            ));

            drop(tx);
            let _ = comp_rx.try_recv();
            assert!(!host_thread.join().unwrap());
        }

        #[test]
        fn run_host_fails_deferred_key_and_clears_pending_replies_when_owner_pipe_closes() {
            use yivacy_engine::{
                ConfigKeyMapping as KeyMapping, ConfigKeyMappingTrigger as KeyMappingTrigger,
                ConfigKeyModifiers as KeyModifiers, ConfigKeyOutput as KeyOutput,
                ConfigKeyPattern as KeyPattern, KeyEventPhase,
            };
            use yivacy_ipc::engine::{KeyContext, KeyRouteRequest, KeyStrokeView};

            let mappings = vec![
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: b'N' as u16,
                        scan_code: None,
                        extended: None,
                        unicode: Some('n'),
                        modifiers: KeyModifiers(0),
                        input_mode: Some(yivacy_engine::ConfigInputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::InsertCode { text: "n".into() },
                },
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: 0x20,
                        scan_code: None,
                        extended: None,
                        unicode: Some(' '),
                        modifiers: KeyModifiers(0),
                        input_mode: None,
                        when_composing: Some(true),
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::Commit,
                },
            ];
            let dict = yivacy_dict::MemoryDictionary::new([
                yivacy_dict::DictionaryEntry::from_syllables("你", ["ni"], 1_000),
            ]);
            let engine = yivacy_engine::Engine::with_dictionary(dict);
            let host = EngineHost::new(engine, None, "test-commit").with_key_mappings(mappings);
            let (tx, rx) = mpsc::channel::<HostMessage>();
            let (comp_tx, comp_rx) = mpsc::channel::<HostMessage>();

            let open_pipe = |suffix: &str| {
                let pipe_name = format!(
                    r"\\.\pipe\YivacyIme.Test.SrvDeferred.{suffix}.{}",
                    std::process::id()
                );
                let cli_handle = std::thread::spawn({
                    let pipe_name = pipe_name.clone();
                    move || PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap()
                });
                let srv = PipeStream::server_timeout(&pipe_name, true, Duration::from_secs(2)).unwrap();
                let cli = cli_handle.join().unwrap();
                (srv, cli)
            };
            let (srv_owner, cli_owner) = open_pipe("owner");
            let (srv_aux, _cli_aux) = open_pipe("aux");

            let host_thread = std::thread::spawn(move || {
                run_host(
                    yivacy_host::ServerParameters::DEFAULT,
                    host,
                    rx,
                    Logger::new(None, "warn"),
                    comp_tx,
                )
            });

            let send_req = |conn: ConnectionId, stream: &PipeStream, req: EngineRequest| {
                let (reply_tx, reply_rx) = mpsc::channel::<EngineResponse>();
                tx.send(HostMessage::Request {
                    connection: conn,
                    process_id: std::process::id(),
                    request: req,
                    refresh_cancellation: None,
                    reply: HostReply {
                        sender: reply_tx,
                        stream: stream.clone(),
                    },
                    shutdown_written: None,
                })
                .unwrap();
                reply_rx
            };

            let _ = send_req(1, &srv_owner, EngineRequest::Hello { client_id: "c1".into() })
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            let _ = send_req(1, &srv_owner, EngineRequest::Attach)
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            let _ = send_req(
                1,
                &srv_owner,
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStrokeView {
                        virtual_key: b'N' as u16,
                        unicode: Some('n'),
                        ..Default::default()
                    },
                    context: KeyContext {
                        input_mode: yivacy_engine::ConfigInputMode::Chinese,
                        viewport: None,
                        tap_chorded: false,
                    },
                }),
            )
            .recv_timeout(Duration::from_secs(2))
            .unwrap();

            // Auxiliary connection starts background query; completion goes to comp_rx so we control ordering.
            let aux_query_rx = send_req(
                2,
                &srv_aux,
                EngineRequest::QueryCandidates {
                    client_id: "c1".into(),
                    refresh_id: 1,
                },
            );
            let query_complete = comp_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            // Owner queues a deferred_key while QueryComplete is still buffered in comp_rx.
            let key_rx = send_req(
                1,
                &srv_owner,
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStrokeView {
                        virtual_key: 0x20,
                        unicode: Some(' '),
                        ..Default::default()
                    },
                    context: KeyContext {
                        input_mode: yivacy_engine::ConfigInputMode::Chinese,
                        viewport: None,
                        tap_chorded: false,
                    },
                }),
            );
            // Synchronize FIFO queue so RouteKeyEvent is registered before closing owner's pipe.
            assert!(matches!(
                send_req(3, &srv_aux, EngineRequest::Hello { client_id: "aux-sync".into() })
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap(),
                EngineResponse::Ack
            ));

            drop(cli_owner);
            assert!(!srv_owner.is_connected());
            tx.send(query_complete).unwrap();

            assert!(matches!(
                key_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                EngineResponse::Error { code: error_code::NO_ACTIVE_SESSION }
            ));
            assert!(matches!(
                aux_query_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                EngineResponse::Error { code: error_code::NO_ACTIVE_SESSION }
            ));

            drop(tx);
            assert!(!host_thread.join().unwrap());
        }

        #[test]
        fn run_host_shuts_down_host_before_sending_shutdown_reply() {
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::Arc;
            use yivacy_engine::{LearningEvent, LearningSink};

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

            let host_dropped = Arc::new(AtomicBool::new(false));
            let engine = yivacy_engine::Engine::with_dictionary(yivacy_dict::MemoryDictionary::default())
                .with_learning_sink(Arc::new(DropSentinelSink(Arc::clone(&host_dropped))));
            let host = EngineHost::new(engine, None, "test-commit");
            let (tx, rx) = mpsc::channel::<HostMessage>();
            let (comp_tx, _comp_rx) = mpsc::channel::<HostMessage>();
            let (reply_tx, reply_rx) = mpsc::channel::<EngineResponse>();
            let (written_tx, written_rx) = mpsc::channel::<()>();

            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.SrvShutdown.{}", std::process::id());
            let cli_handle = std::thread::spawn({
                let pipe_name = pipe_name.clone();
                move || PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap()
            });
            let srv_stream = PipeStream::server_timeout(&pipe_name, true, Duration::from_secs(2)).unwrap();
            let _cli_stream = cli_handle.join().unwrap();

            let host_thread = std::thread::spawn(move || {
                run_host(
                    yivacy_host::ServerParameters::DEFAULT,
                    host,
                    rx,
                    Logger::new(None, "warn"),
                    comp_tx,
                )
            });

            let (hello_tx, hello_rx) = mpsc::channel::<EngineResponse>();
            tx.send(HostMessage::Request {
                connection: 1,
                process_id: std::process::id(),
                request: EngineRequest::Hello {
                    client_id: "srv-shutdown-test".into(),
                },
                refresh_cancellation: None,
                reply: HostReply {
                    sender: hello_tx,
                    stream: srv_stream.clone(),
                },
                shutdown_written: None,
            })
            .unwrap();
            assert!(matches!(
                hello_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                EngineResponse::Ack
            ));

            tx.send(HostMessage::Request {
                connection: 1,
                process_id: std::process::id(),
                request: EngineRequest::Shutdown,
                refresh_cancellation: None,
                reply: HostReply {
                    sender: reply_tx,
                    stream: srv_stream,
                },
                shutdown_written: Some(written_rx),
            })
            .unwrap();

            assert!(matches!(
                reply_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                EngineResponse::Shutdown
            ));
            assert!(
                host_dropped.load(Ordering::SeqCst),
                "host.shutdown() must finish before Shutdown response is sent"
            );
            let _ = written_tx.send(());
            assert!(host_thread.join().unwrap());
        }
    };
}

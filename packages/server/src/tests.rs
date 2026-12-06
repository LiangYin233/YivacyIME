macro_rules! yivacy_tests {
    (temp_dir) => {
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
            assert!(!loaded.emoji_table.lookup("kaixin").is_empty());
            assert!(!loaded.symbol_table.lookup("jia").is_empty());

            let user_emoji = dir.path().join("emoji.json");
            std::fs::write(
                &user_emoji,
                r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#.as_bytes(),
            )
            .unwrap();
            let user_symbol = dir.path().join("symbol.json");
            std::fs::write(
                &user_symbol,
                r#"[{"codes":["symtest"],"symbol":"§","label":null}]"#.as_bytes(),
            )
            .unwrap();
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
        use std::path::Path;
        yivacy_tests!(temp_dir);
        use yivacy_ipc::engine::{
            decode_engine_response_envelope, encode_framed_engine_request_into, ClientRole,
            EngineResponseEnvelope,
        };
        use yivacy_ipc::{
            CandidateItem, CandidateSnapshot, ScreenRect, UiPush, FRAME_HEADER_BYTES,
        };
        use yivacy_winpipe::{read_frame_timeout, write_preframed_timeout, PipeStream};

        fn sample_snapshot(count: usize, visible: bool) -> CandidateSnapshot {
            CandidateSnapshot {
                revision: 5,
                generation: 2,
                selected_id: Some(1),
                visible,
                selectable: true,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: (1..=count as u32)
                    .map(|id| CandidateItem {
                        id,
                        text: format!("候{id}"),
                        tags: Vec::new(),
                        annotation: None,
                    })
                    .collect(),
            }
        }

        fn decode_framed_envelope(bytes: &[u8]) -> (EngineResponseEnvelope, usize) {
            let len = u32::from_be_bytes(bytes[..FRAME_HEADER_BYTES].try_into().unwrap()) as usize;
            let env = decode_engine_response_envelope(
                &bytes[FRAME_HEADER_BYTES..FRAME_HEADER_BYTES + len],
            )
            .unwrap();
            (env, FRAME_HEADER_BYTES + len)
        }

        #[test]
        fn encode_ui_push_frames_into_streams_snapshot_and_append_for_large_batches() {
            let total = CANDIDATES_PER_TRANSFER_PAGE * 2 + 2;
            let mut out = Vec::new();
            encode_ui_push_frames_into(&UiPush::Snapshot(sample_snapshot(total, true)), &mut out)
                .unwrap();
            let (first, used) = decode_framed_envelope(&out);
            let (last, used2) = decode_framed_envelope(&out[used..]);
            assert_eq!(used + used2, out.len());
            assert_eq!(first.request_id, 0);
            assert_eq!(last.request_id, 0);
            assert!(matches!(
                first.response,
                EngineResponse::UiPush(UiPush::Snapshot(ref s))
                    if s.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
            ));
            assert!(matches!(
                last.response,
                EngineResponse::UiPush(UiPush::Append { ref candidates })
                    if candidates.len() == CANDIDATES_PER_TRANSFER_PAGE + 2
            ));

            encode_ui_push_frames_into(
                &UiPush::Snapshot(sample_snapshot(CANDIDATES_PER_TRANSFER_PAGE, true)),
                &mut out,
            )
            .unwrap();
            let (single, single_used) = decode_framed_envelope(&out);
            assert_eq!(single_used, out.len());
            assert_eq!(single.request_id, 0);
            assert!(matches!(
                single.response,
                EngineResponse::UiPush(UiPush::Snapshot(ref s))
                    if s.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
            ));
        }

        #[test]
        fn dictionary_transfer_replies_on_the_control_pipe() {
            use yivacy_host::{DataRoot, USER_DICTIONARY_TRANSFER_FILE};
            use yivacy_ipc::engine::UserDictionaryImportReport;
            use yivacy_winpipe::engine::{exchange, handshake};

            let dir = TempDir::new("dictionary-pipe");
            let root = DataRoot::from_path(dir.path().join("root")).unwrap();
            let host = EngineHost::open(HostOptions::new(root.path().to_owned())).unwrap();
            let stage = root.stage_resource().unwrap();
            let stage_name = stage.directory().file_name().unwrap().to_str().unwrap().to_owned();
            let stage_file = stage.directory().join(USER_DICTIONARY_TRANSFER_FILE);
            std::fs::write(&stage_file, br#"{"entries":[],"unsupported":2}"#).unwrap();

            let timeout = Duration::from_secs(5);
            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.Dictionary.{}", std::process::id());
            let thread = thread::spawn({
                let pipe_name = pipe_name.clone();
                move || {
                    let mut core = ServerCore::new(
                        yivacy_host::ServerParameters::DEFAULT, None, host, Logger::new(None, "warn"),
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
            handshake(&mut control, "settings-test", deadline).unwrap();
            let imported = exchange(&mut control, &EngineRequest::UserDictionaryImport {
                stage: stage_name.clone(),
            }, deadline);
            let exported = exchange(&mut control, &EngineRequest::UserDictionaryExport {
                stage: stage_name,
            }, deadline);
            let shut_down = exchange(&mut control, &EngineRequest::Shutdown { include_ui: false }, deadline);
            assert_eq!(shut_down.unwrap(), EngineResponse::Shutdown);
            thread.join().unwrap();
            assert_eq!(imported.unwrap(), EngineResponse::UserDictionaryImported(
                UserDictionaryImportReport { added: 0, duplicates: 0, unsupported: 2 },
            ));
            assert_eq!(exported.unwrap(), EngineResponse::Ack);
            assert_eq!(std::fs::read(stage_file).unwrap(), b"[]");
        }

        #[test]
        fn iocp_server_multiplexes_tsf_and_ui_on_one_pipe_and_honors_shutdown() {
            use std::sync::atomic::AtomicBool;
            use yivacy_engine::{
                ConfigKeyMapping as KeyMapping, ConfigKeyMappingTrigger as KeyMappingTrigger,
                ConfigKeyModifiers as KeyModifiers, ConfigKeyOutput as KeyOutput,
                ConfigKeyPattern as KeyPattern, KeyEventPhase, LearningEvent, LearningSink,
            };
            use yivacy_ipc::engine::{KeyContext, KeyRouteRequest, KeyStrokeView};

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
                        virtual_key: b'I' as u16,
                        scan_code: None,
                        extended: None,
                        unicode: Some('i'),
                        modifiers: KeyModifiers(0),
                        input_mode: Some(yivacy_engine::ConfigInputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::InsertCode { text: "i".into() },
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
            let host_dropped = Arc::new(AtomicBool::new(false));
            let dict = yivacy_dict::MemoryDictionary::new([
                yivacy_dict::DictionaryEntry::from_syllables("你", ["ni"], 1_000),
            ]);
            let engine = yivacy_engine::Engine::with_dictionary(dict)
                .with_learning_sink(Arc::new(DropSentinelSink(Arc::clone(&host_dropped))));
            let host = EngineHost::new(engine, None, "test-commit").with_key_mappings(mappings);
            let pipe_name = format!(r"\\.\pipe\YivacyIme.Test.SrvIocp.{}", std::process::id());
            let mut core = ServerCore::new(
                yivacy_host::ServerParameters::DEFAULT,
                None,
                host,
                Logger::new(None, "warn"),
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
                decode_engine_response_envelope(&bytes).unwrap()
            };

            let mut ui = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
            send(
                &mut ui,
                1,
                &EngineRequest::Hello {
                    client_id: "ui-1".into(),
                    role: ClientRole::Ui,
                },
            );
            assert!(matches!(
                recv(&mut ui),
                EngineResponseEnvelope {
                    request_id: 1,
                    response: EngineResponse::Hello(_)
                }
            ));

            let mut tsf = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
            send(
                &mut tsf,
                1,
                &EngineRequest::Hello {
                    client_id: "tsf-1".into(),
                    role: ClientRole::Tsf,
                },
            );
            assert!(matches!(
                recv(&mut tsf),
                EngineResponseEnvelope {
                    request_id: 1,
                    response: EngineResponse::Hello(ref hello),
                } if !hello.debug_logging && hello.key_preflight.len() == 3
            ));

            send(&mut tsf, 2, &EngineRequest::Attach);
            assert!(matches!(
                recv(&mut tsf),
                EngineResponseEnvelope {
                    request_id: 2,
                    response: EngineResponse::Update(_)
                }
            ));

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
                    custom_ui: true,
                },
            );
            for (req_id, vk, ch) in [(3u64, b'N' as u16, 'n'), (4u64, b'I' as u16, 'i')] {
                send(
                    &mut tsf,
                    req_id,
                    &EngineRequest::RouteKeyEvent(KeyRouteRequest {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStrokeView {
                            virtual_key: vk,
                            unicode: Some(ch),
                            ..Default::default()
                        },
                        context: KeyContext {
                            input_mode: yivacy_engine::ConfigInputMode::Chinese,
                            ..Default::default()
                        },
                    }),
                );
                assert!(matches!(
                    recv(&mut tsf),
                    EngineResponseEnvelope {
                        request_id,
                        response: EngineResponse::KeyDecision(_)
                    } if request_id == req_id
                ));
            }

            let push_env = recv(&mut ui);
            let (cand_id, rev) = match push_env {
                EngineResponseEnvelope {
                    request_id: 0,
                    response: EngineResponse::UiPush(UiPush::Snapshot(s)),
                } => {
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
            let tsf_push = recv(&mut tsf);
            assert!(matches!(
                tsf_push,
                EngineResponseEnvelope {
                    request_id: 0,
                    response: EngineResponse::PushEdit(ref edit),
                } if edit.commit.as_deref() == Some("你") && edit.end_composition
            ));
            let ui_hide = recv(&mut ui);
            assert!(matches!(
                ui_hide,
                EngineResponseEnvelope {
                    request_id: 0,
                    response: EngineResponse::UiPush(UiPush::State(ref state)),
                } if !state.visible
            ));

            send(&mut tsf, 6, &EngineRequest::Shutdown { include_ui: true });
            assert_eq!(
                recv(&mut tsf),
                EngineResponseEnvelope {
                    request_id: 6,
                    response: EngineResponse::Shutdown
                }
            );
            assert!(matches!(
                recv(&mut ui),
                EngineResponseEnvelope {
                    request_id: 0,
                    response: EngineResponse::UiPush(UiPush::Shutdown)
                }
            ));
            assert!(host_dropped.load(Ordering::SeqCst));
            assert!(server_thread.join().unwrap());
        }
    };
}

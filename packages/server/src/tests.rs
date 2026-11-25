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
        use yivacy_ipc::engine::{
            decode_engine_response_envelope, encode_framed_engine_request_into,
            CandidateUpdateKind, EngineResponseEnvelope, SessionView,
        };
        use yivacy_ipc::{CandidateItem, FRAME_HEADER_BYTES};
        use yivacy_winpipe::{read_frame_timeout, write_preframed_timeout, PipeStream};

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

        fn decode_framed_envelope(bytes: &[u8]) -> (EngineResponseEnvelope, usize) {
            let len = u32::from_be_bytes(bytes[..FRAME_HEADER_BYTES].try_into().unwrap()) as usize;
            let env = decode_engine_response_envelope(
                &bytes[FRAME_HEADER_BYTES..FRAME_HEADER_BYTES + len],
            )
            .unwrap();
            (env, FRAME_HEADER_BYTES + len)
        }

        #[test]
        fn encode_response_frames_into_streams_preview_and_tail_for_query_candidates() {
            let total = CANDIDATES_PER_TRANSFER_PAGE * 2 + 2;
            let mut out = Vec::new();
            encode_response_frames_into(
                11,
                &EngineResponse::Update(sample_view(total, true, None)),
                true,
                &mut out,
            )
            .unwrap();
            let (first, used) = decode_framed_envelope(&out);
            let (last, used2) = decode_framed_envelope(&out[used..]);
            assert_eq!(used + used2, out.len());
            assert_eq!(first.request_id, 11);
            assert_eq!(last.request_id, 11);
            assert!(matches!(
                first.response,
                EngineResponse::CandidatePreview(ref v)
                    if v.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
                        && v.candidate_update == CandidateUpdateKind::Replace
            ));
            assert!(matches!(
                last.response,
                EngineResponse::Update(ref v)
                    if v.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE + 2
                        && v.candidate_update == CandidateUpdateKind::Append
            ));

            // Commit responses or non-query responses emit a single Update frame.
            encode_response_frames_into(
                12,
                &EngineResponse::Update(sample_view(
                    CANDIDATES_PER_TRANSFER_PAGE + 1,
                    true,
                    Some("x"),
                )),
                true,
                &mut out,
            )
            .unwrap();
            let (single, single_used) = decode_framed_envelope(&out);
            assert_eq!(single_used, out.len());
            assert_eq!(single.request_id, 12);
            assert!(matches!(
                single.response,
                EngineResponse::Update(v)
                    if v.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE + 1
                        && v.candidate_update == CandidateUpdateKind::Replace
            ));
        }

        #[test]
        fn iocp_server_multiplexes_query_and_keys_on_one_pipe_and_honors_shutdown() {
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

            let mut client = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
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

            send(&mut client, 1, &EngineRequest::Hello { client_id: "c1".into() });
            assert!(matches!(
                recv(&mut client),
                EngineResponseEnvelope {
                    request_id: 1,
                    response: EngineResponse::Hello(ref hello),
                } if !hello.debug_logging && hello.key_preflight.len() == 2
            ));

            send(&mut client, 2, &EngineRequest::Attach);
            assert!(matches!(recv(&mut client), EngineResponseEnvelope { request_id: 2, response: EngineResponse::Update(_) }));

            send(
                &mut client,
                3,
                &EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStrokeView {
                        virtual_key: b'N' as u16,
                        unicode: Some('n'),
                        ..Default::default()
                    },
                    context: KeyContext {
                        input_mode: yivacy_engine::ConfigInputMode::Chinese,
                        ..Default::default()
                    },
                }),
            );
            assert!(matches!(recv(&mut client), EngineResponseEnvelope { request_id: 3, response: EngineResponse::KeyDecision(_) }));

            // Send QueryCandidates (id 4) and Space RouteKeyEvent (id 5) back-to-back on the SAME pipe.
            send(&mut client, 4, &EngineRequest::QueryCandidates { client_id: "c1".into(), refresh_id: 1 });
            send(
                &mut client,
                5,
                &EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStrokeView {
                        virtual_key: 0x20,
                        unicode: Some(' '),
                        ..Default::default()
                    },
                    context: KeyContext {
                        input_mode: yivacy_engine::ConfigInputMode::Chinese,
                        ..Default::default()
                    },
                }),
            );
            let r_a = recv(&mut client);
            let r_b = recv(&mut client);
            let mut responses = std::collections::HashMap::new();
            responses.insert(r_a.request_id, r_a.response);
            responses.insert(r_b.request_id, r_b.response);
            assert!(matches!(responses.get(&4), Some(EngineResponse::Update(v)) if v.candidates_selectable));
            assert!(matches!(responses.get(&5), Some(EngineResponse::KeyDecision(d)) if d.view.as_ref().and_then(|v| v.commit.as_deref()) == Some("你")));

            send(&mut client, 6, &EngineRequest::Shutdown);
            assert_eq!(recv(&mut client), EngineResponseEnvelope { request_id: 6, response: EngineResponse::Shutdown });
            assert!(host_dropped.load(Ordering::SeqCst));
            assert!(server_thread.join().unwrap());
        }
    };
}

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
            assert!(!loaded.emoji_table.lookup("kaixin").is_empty());
            assert!(!loaded.symbol_table.lookup("jia").is_empty());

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
            assert_eq!(overridden.emoji_table.lookup("tagtest")[0].text, "✨");
            assert_eq!(overridden.symbol_table.lookup("symtest")[0].text, "§");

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
                    custom_ui: true,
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
        fn query_worker_coalesces_unstarted_work_and_measures_scheduling_latencies() {
            use std::time::Instant;
            use yivacy_engine::{ConfigInputMode as InputMode, KeyEventPhase};
            use yivacy_ipc::engine::{KeyRouteRequest, KeyRoutingContext, KeyStroke};

            fn percentile_us(samples: &mut [u128], pct: usize) -> u128 {
                assert!(!samples.is_empty());
                samples.sort_unstable();
                let idx = (samples.len() - 1) * pct / 100;
                samples[idx]
            }

            let dict = yivacy_dict::MemoryDictionary::new([
                yivacy_dict::DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                yivacy_dict::DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                yivacy_dict::DictionaryEntry::from_syllables("你好", ["ni", "hao"], 3_000),
                yivacy_dict::DictionaryEntry::from_syllables("世", ["shi"], 900),
                yivacy_dict::DictionaryEntry::from_syllables("界", ["jie"], 900),
                yivacy_dict::DictionaryEntry::from_syllables("世界", ["shi", "jie"], 2_800),
                yivacy_dict::DictionaryEntry::from_syllables("我", ["wo"], 1_200),
                yivacy_dict::DictionaryEntry::from_syllables("们", ["men"], 1_100),
                yivacy_dict::DictionaryEntry::from_syllables("我们", ["wo", "men"], 3_200),
                yivacy_dict::DictionaryEntry::from_syllables("中", ["zhong"], 1_050),
                yivacy_dict::DictionaryEntry::from_syllables("国", ["guo"], 1_050),
                yivacy_dict::DictionaryEntry::from_syllables("中国", ["zhong", "guo"], 3_100),
                yivacy_dict::DictionaryEntry::from_syllables("测", ["ce"], 800),
                yivacy_dict::DictionaryEntry::from_syllables("试", ["shi"], 800),
                yivacy_dict::DictionaryEntry::from_syllables("测试", ["ce", "shi"], 2_900),
            ]);

            // Part 1: Direct QueryWorker coalescing and queue-wait verification.
            let engine = yivacy_engine::Engine::with_dictionary(dict);
            let completions = Arc::new(Mutex::new(VecDeque::new()));
            let worker = QueryWorker::spawn(Arc::clone(&completions)).unwrap();
            let mut session = engine.new_session();
            let mut all_tokens = Vec::new();
            let latest_start = {
                let mut state = worker.state.lock().unwrap();
                let mut start = Instant::now();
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
                    all_tokens.push(tok);
                    state
                        .latest_submitted
                        .insert(1, (query_id, query.revision()));
                    if let Some(replaced) = state.pending.replace(HostWork {
                        owner: 1,
                        query_id,
                        query,
                    }) {
                        replaced
                            .query
                            .cancellation_token()
                            .store(true, AtomicOrdering::Release);
                    }
                    start = Instant::now();
                }
                worker.notify.notify_one();
                start
            };
            // Every superseded unstarted token must already be cancelled.
            for (i, tok) in all_tokens[..4].iter().enumerate() {
                assert!(
                    tok.load(AtomicOrdering::Acquire),
                    "superseded pending job {i} was not cancelled"
                );
            }
            assert!(!all_tokens[4].load(AtomicOrdering::Acquire));

            let deadline = Instant::now() + Duration::from_secs(2);
            let only_completion = loop {
                if let Some(item) = completions.lock().unwrap().pop_front() {
                    break item;
                }
                assert!(Instant::now() < deadline, "coalesced query timed out");
                thread::yield_now();
            };
            let coalesce_wait_us = latest_start.elapsed().as_micros();
            assert_eq!(only_completion.query_id, 5, "only latest coalesced query may complete");
            let applied = session
                .apply_candidate_query(only_completion.result.unwrap().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(applied.candidates[0].text, "你好");
            assert!(completions.lock().unwrap().is_empty());
            worker.shutdown();

            // Part 2: End-to-end named-pipe stress & latency measurement across all 4 scenarios.
            let mappings = yivacy_host::key_mappings::build_key_mappings(
                &yivacy_host::key_mappings::default_toggle_input_shortcuts(),
                &yivacy_host::key_mappings::default_paging_shortcuts(),
            );
            let host = EngineHost::new(engine, None, "bench-commit").with_key_mappings(mappings);
            let pipe_name = format!(
                r"\\.\pipe\YivacyIme.Test.Latency.{}",
                std::process::id()
            );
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
                            accept_retry: Duration::from_millis(10),
                            first_frame_timeout: Some(Duration::from_secs(5)),
                            inter_frame_timeout: Some(Duration::from_secs(5)),
                            write_timeout: Duration::from_secs(5),
                        },
                        &mut core,
                    )
                    .unwrap();
                }
            });

            let send = |stream: &mut PipeStream, id: u64, req: &EngineRequest| {
                let mut buf = Vec::new();
                encode_framed_engine_request_into(id, req, &mut buf).unwrap();
                write_preframed_timeout(stream, &buf, Duration::from_secs(5)).unwrap();
            };
            let recv = |stream: &mut PipeStream| {
                let bytes = read_frame_timeout(stream, Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                decode_engine_response_frame(&bytes).unwrap()
            };
            let key_req = |vk: u16, ch: Option<char>| {
                EngineRequest::RouteKeyEvent(KeyRouteRequest {
                    left_context: None,
                    phase: KeyEventPhase::Down,
                    stroke: KeyStroke {
                        virtual_key: vk,
                        unicode: ch,
                        ..Default::default()
                    },
                    context: KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        ..Default::default()
                    },
                })
            };

            let mut ui = PipeStream::connect(&pipe_name, Duration::from_secs(5)).unwrap();
            send(&mut ui, 1, &EngineRequest::Hello { role: ClientRole::Ui });
            assert!(matches!(recv(&mut ui), (1, EngineResponse::Hello(_))));
            let ui_thread = thread::spawn(move || {
                let mut last_rev = 0u64;
                let mut last_gen = 0u64;
                let mut snapshots = 0usize;
                loop {
                    let frame = match read_frame_timeout(&mut ui, Duration::from_secs(5)) {
                        Ok(Some(bytes)) => bytes,
                        _ => break,
                    };
                    let (rid, resp) = decode_engine_response_frame(&frame).unwrap();
                    assert_eq!(rid, 0);
                    match resp {
                        EngineResponse::UiPush(UiPush::Snapshot(s)) => {
                            assert!(
                                s.revision > last_rev,
                                "stale or duplicate UI snapshot revision: {} <= {}",
                                s.revision,
                                last_rev
                            );
                            assert!(
                                s.generation >= last_gen,
                                "stale UI snapshot generation: {} < {}",
                                s.generation,
                                last_gen
                            );
                            last_rev = s.revision;
                            last_gen = s.generation;
                            snapshots += 1;
                        }
                        EngineResponse::UiPush(UiPush::Shutdown) => break,
                        _ => {}
                    }
                }
                snapshots
            });

            let mut tsf = PipeStream::connect(&pipe_name, Duration::from_secs(5)).unwrap();
            send(&mut tsf, 1, &EngineRequest::Hello { role: ClientRole::Tsf });
            assert!(matches!(recv(&mut tsf), (1, EngineResponse::Hello(_))));
            send(&mut tsf, 2, &EngineRequest::Attach);
            assert!(matches!(recv(&mut tsf), (2, EngineResponse::Update(_))));

            let send_presentation = |tsf: &mut PipeStream| {
                send(
                    tsf,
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
            };

            let mut next_id = 10u64;
            let mut key_latencies_us = Vec::new();
            let mut cand_latencies_us = Vec::new();
            let mut cancel_latencies_us = Vec::new();
            let mut queue_waits_us = vec![coalesce_wait_us];

            let words = [
                ("nihao", "你好"),
                ("shijie", "世界"),
                ("women", "我们"),
                ("zhongguo", "中国"),
                ("ceshi", "测试"),
            ];
            for _round in 0..8 {
                for &(code, expected) in &words {
                    send_presentation(&mut tsf);
                    let mut last_key_start = Instant::now();
                    for ch in code.chars() {
                        let id = next_id;
                        next_id += 1;
                        let start = Instant::now();
                        send(&mut tsf, id, &key_req(ch.to_ascii_uppercase() as u16, Some(ch)));
                        let (rid, resp) = recv(&mut tsf);
                        assert_eq!(rid, id, "missing or out-of-order key reply");
                        assert!(matches!(resp, EngineResponse::KeyDecision(_)));
                        key_latencies_us.push(start.elapsed().as_micros());
                        last_key_start = start;
                    }
                    // Immediately press Space to commit without waiting for UI snapshot.
                    let space_id = next_id;
                    next_id += 1;
                    let space_start = Instant::now();
                    send(&mut tsf, space_id, &key_req(0x20, Some(' ')));
                    let (rid, resp) = recv(&mut tsf);
                    assert_eq!(rid, space_id);
                    let committed = match resp {
                        EngineResponse::KeyDecision(d) => d.edit.and_then(|e| e.commit),
                        other => panic!("expected KeyDecision, got {other:?}"),
                    };
                    assert_eq!(committed.as_deref(), Some(expected), "wrong commit for {code}");
                    let ready_us = last_key_start.elapsed().as_micros();
                    cand_latencies_us.push(ready_us);
                    queue_waits_us.push(space_start.elapsed().as_micros());
                }

                // Continuous backspace + cancel + retype.
                send_presentation(&mut tsf);
                for ch in "nihaoxx".chars() {
                    let id = next_id;
                    next_id += 1;
                    let start = Instant::now();
                    send(&mut tsf, id, &key_req(ch.to_ascii_uppercase() as u16, Some(ch)));
                    let (rid, _) = recv(&mut tsf);
                    assert_eq!(rid, id);
                    key_latencies_us.push(start.elapsed().as_micros());
                }
                for _ in 0..4 {
                    let id = next_id;
                    next_id += 1;
                    let start = Instant::now();
                    send(&mut tsf, id, &key_req(0x08, None));
                    let (rid, _) = recv(&mut tsf);
                    assert_eq!(rid, id);
                    key_latencies_us.push(start.elapsed().as_micros());
                }
                let cancel_id = next_id;
                next_id += 1;
                let cancel_start = Instant::now();
                send(&mut tsf, cancel_id, &EngineRequest::Cancel);
                let (rid, resp) = recv(&mut tsf);
                assert_eq!(rid, cancel_id);
                assert!(matches!(resp, EngineResponse::Update(ref e) if e.end_composition));
                cancel_latencies_us.push(cancel_start.elapsed().as_micros());

                // Retype immediately after cancel and commit "我们".
                send_presentation(&mut tsf);
                for ch in "women".chars() {
                    let id = next_id;
                    next_id += 1;
                    send(&mut tsf, id, &key_req(ch.to_ascii_uppercase() as u16, Some(ch)));
                    let (rid, _) = recv(&mut tsf);
                    assert_eq!(rid, id);
                }
                let commit_id = next_id;
                next_id += 1;
                send(&mut tsf, commit_id, &key_req(0x20, Some(' ')));
                let (rid, resp) = recv(&mut tsf);
                assert_eq!(rid, commit_id);
                let committed = match resp {
                    EngineResponse::KeyDecision(d) => d.edit.and_then(|e| e.commit),
                    other => panic!("expected KeyDecision, got {other:?}"),
                };
                assert_eq!(committed.as_deref(), Some("我们"));
            }

            let shut_id = next_id;
            send(&mut tsf, shut_id, &EngineRequest::Shutdown { include_ui: true });
            assert_eq!(recv(&mut tsf), (shut_id, EngineResponse::Shutdown));
            server_thread.join().unwrap();
            let ui_snapshots = ui_thread.join().unwrap();

            let key_p50 = percentile_us(&mut key_latencies_us, 50);
            let key_p99 = percentile_us(&mut key_latencies_us, 99);
            let key_max = *key_latencies_us.last().unwrap();
            let cand_p50 = percentile_us(&mut cand_latencies_us, 50);
            let cand_p99 = percentile_us(&mut cand_latencies_us, 99);
            let cand_max = *cand_latencies_us.last().unwrap();
            let queue_p99 = percentile_us(&mut queue_waits_us, 99);
            let queue_max = *queue_waits_us.last().unwrap();
            let cancel_p99 = percentile_us(&mut cancel_latencies_us, 99);
            let cancel_max = *cancel_latencies_us.last().unwrap();
            eprintln!(
                "LATENCY_SUMMARY key_p50_us={key_p50} key_p99_us={key_p99} key_max_us={key_max} \
                 cand_p50_us={cand_p50} cand_p99_us={cand_p99} cand_max_us={cand_max} \
                 queue_p99_us={queue_p99} queue_max_us={queue_max} \
                 cancel_p99_us={cancel_p99} cancel_max_us={cancel_max} \
                 samples_key={} samples_cand={} samples_cancel={} ui_snapshots={ui_snapshots}",
                key_latencies_us.len(),
                cand_latencies_us.len(),
                cancel_latencies_us.len(),
            );
        }
    };
}

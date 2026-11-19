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
            let loaded = load_extension_resources(&missing_emoji).unwrap();
            assert!(!loaded.emoji_table.lookup("kaixin").is_empty());

            let user_emoji = dir.path().join("emoji.json");
            std::fs::write(&user_emoji, r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#.as_bytes()).unwrap();
            let with_override = load_extension_resources(&user_emoji).unwrap();
            assert_eq!(with_override.emoji_table.lookup("tagtest")[0].emoji, "✨");

            let bad_emoji = dir.path().join("bad.json");
            std::fs::write(&bad_emoji, b"{not json").unwrap();
            assert!(load_extension_resources(&bad_emoji).is_err());
        }
    };
    (server) => {
        use super::*;
        use yivacy_ipc::engine::{
            decode_engine_response, CandidateUpdateKind, SessionView, UpdateResponse,
        };
        use yivacy_ipc::CandidateItem;

        fn sample_view(count: usize, selectable: bool, commit: Option<Vec<u16>>) -> SessionView {
            SessionView {
                composing: true,
                preedit_utf16: vec![b'a' as u16],
                cursor_utf16: 1,
                commit_utf16: commit,
                end_composition: false,
                teardown_policy: yivacy_engine::TeardownPolicy::CommitPreedit,
                candidates_selectable: selectable,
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
        fn encode_response_frames_splits_selectable_updates_into_preview_page_and_append() {
            // 130 candidates -> 64 CandidatePreview + 64 CandidatePage + 2 Update (Append).
            let total = CANDIDATES_PER_TRANSFER_PAGE * 2 + 2;
            let frames = encode_response_frames(EngineResponse::Update(UpdateResponse {
                view: sample_view(total, true, None),
            }))
            .unwrap();
            assert_eq!(frames.len(), 3);

            let first = decode_engine_response(&frames[0]).unwrap();
            let middle = decode_engine_response(&frames[1]).unwrap();
            let last = decode_engine_response(&frames[2]).unwrap();

            assert!(matches!(
                first,
                EngineResponse::CandidatePreview(ref u)
                    if u.view.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
                        && u.view.candidate_update == CandidateUpdateKind::Replace
            ));
            assert!(matches!(
                middle,
                EngineResponse::CandidatePage(ref p) if p.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
            ));
            assert!(matches!(
                last,
                EngineResponse::Update(ref u)
                    if u.view.candidates.len() == 2
                        && u.view.candidate_update == CandidateUpdateKind::Append
            ));

            // Commit responses do NOT emit CandidatePreview and retain Replace on the final Update.
            let commit_frames = encode_response_frames(EngineResponse::Update(UpdateResponse {
                view: sample_view(CANDIDATES_PER_TRANSFER_PAGE + 1, true, Some(vec![b'x' as u16])),
            }))
            .unwrap();
            assert_eq!(commit_frames.len(), 2);
            assert!(matches!(
                decode_engine_response(&commit_frames[0]).unwrap(),
                EngineResponse::CandidatePage(p) if p.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
            ));
            assert!(matches!(
                decode_engine_response(&commit_frames[1]).unwrap(),
                EngineResponse::Update(u)
                    if u.view.candidates.len() == 1
                        && u.view.candidate_update == CandidateUpdateKind::Replace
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
                request: EngineRequest::Hello(yivacy_ipc::engine::HelloRequest {
                    client_id: "srv-test".into(),
                }),
                refresh_cancellation: None,
                reply: HostReply {
                    sender: reply_tx.clone(),
                    stream: srv_stream,
                    process_id: std::process::id(),
                },
                shutdown_written: None,
            })
            .unwrap();
            assert!(matches!(
                reply_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                EngineResponse::Hello(_)
            ));

            drop(tx);
            let _ = comp_rx.try_recv();
            assert!(!host_thread.join().unwrap());
        }

        #[test]
        fn key_routes_and_user_data_merges_wait_without_a_reply_timeout() {
            let route = EngineRequest::RouteKeyEvent(yivacy_ipc::engine::KeyRouteRequest {
                phase: yivacy_ipc::engine::KeyEventPhase::Down,
                stroke: yivacy_ipc::engine::KeyStrokeView::text('a'),
                context: yivacy_ipc::engine::KeyContext {
                    input_mode: yivacy_ipc::engine::InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                },
            });
            let merge = EngineRequest::UserDataMerge(yivacy_ipc::engine::UserDataMergeRequest {
                database_path: "user.db".into(),
                input_path: "merge.json".into(),
            });
            assert!(waits_without_reply_timeout(&route));
            assert!(waits_without_reply_timeout(&merge));
            assert!(!waits_without_reply_timeout(&EngineRequest::Status));
            assert!(!waits_without_reply_timeout(&EngineRequest::Attach(
                yivacy_ipc::engine::AttachRequest {}
            )));
            assert!(!waits_without_reply_timeout(&EngineRequest::Detach));
        }
    };
}

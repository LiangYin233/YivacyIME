#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, error_code, AttachRequest, EngineAction,
    EngineRequest, EngineResponse, HelloRequest, InputRequest, KeyStrokeView, RuntimeConfig,
};
use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream};

struct Server(Child);

#[test]
fn independent_queries_keep_the_owner_and_immediate_confirmation_commits_once() {
    use yivacy_ipc::engine::{
        EditAction, EditRequest, InputMode, KeyContext, KeyEventPhase, KeyRouteRequest,
    };
    let serial = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!(r"\\.\pipe\YivacyInputFlow-{}-{serial}", std::process::id());
    let path =
        std::env::temp_dir().join(format!("yivacy-input-flow-{}-{serial}", std::process::id()));
    let root = yivacy_host::DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    let mut config = yivacy_host::default_runtime_config().unwrap();
    let mut parameters = yivacy_host::EngineParameters::default();
    parameters.learning.enabled = false;
    root.write_engine_parameters(&parameters).unwrap();
    config.dictionary_ids = vec!["flow".into()];
    let pack_path = root.dictionary_pack("flow").unwrap();
    std::fs::create_dir_all(pack_path.parent().unwrap()).unwrap();
    let dictionary = yivacy_engine::MemoryDictionary::new([
        yivacy_engine::DictionaryEntry::from_syllables("书", ["shu"], 100),
        yivacy_engine::DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
        yivacy_engine::DictionaryEntry::from_syllables("你", ["ni"], 100),
        yivacy_engine::DictionaryEntry::from_syllables("你".repeat(253), ["ma"], 100),
        yivacy_engine::DictionaryEntry::from_syllables("好".repeat(771), ["hao"], 100),
    ]);
    std::fs::write(pack_path, yivacy_dict::pack::encode(&dictionary)).unwrap();
    root.write_runtime_config(&config).unwrap();
    let mut server = Server::start(&name, &path);
    let mut main = connect(&name);
    exchange(&mut main, EngineRequest::Attach(AttachRequest {}));
    let mut probe = PipeStream::connect(&name, Duration::from_secs(2)).unwrap();
    assert_eq!(
        exchange(
            &mut probe,
            EngineRequest::Probe {
                client_id: "communication-test".into()
            }
        ),
        EngineResponse::Ack
    );
    let edit_code = |main: &mut PipeStream, code: &str| {
        for ch in code.chars() {
            let response = exchange(
                main,
                EngineRequest::Edit(EditRequest {
                    action: EditAction::Key(KeyStrokeView::text(ch)),
                }),
            );
            assert!(
                matches!(response, EngineResponse::Update(update) if !update.view.candidates_selectable)
            );
        }
    };
    edit_code(&mut main, "shu");
    let mut query = PipeStream::connect(&name, Duration::from_secs(2)).unwrap();
    let query = std::thread::spawn(move || {
        exchange(
            &mut query,
            EngineRequest::QueryCandidates {
                client_id: "communication-test".into(),
                refresh_id: 1,
            },
        )
    });
    let up = exchange(
        &mut main,
        EngineRequest::RouteKeyEvent(KeyRouteRequest {
            stroke: KeyStrokeView {
                virtual_key: 85,
                unicode: Some('u'),
                ..KeyStrokeView::default()
            },
            phase: KeyEventPhase::Up,
            context: KeyContext {
                input_mode: InputMode::Chinese,
                viewport: None,
                navigation_pending: false,
            },
        }),
    );
    assert!(matches!(up, EngineResponse::KeyDecision(_)));
    let EngineResponse::Update(update) = query.join().unwrap() else {
        panic!("query view");
    };
    let expected = update
        .view
        .candidates
        .first()
        .unwrap()
        .text
        .encode_utf16()
        .collect::<Vec<_>>();
    assert!(update.view.candidates_selectable);
    assert_eq!(expected, "书".encode_utf16().collect::<Vec<_>>());
    exchange(
        &mut main,
        EngineRequest::Input(InputRequest {
            action: EngineAction::Cancel,
        }),
    );
    edit_code(&mut main, "shu");
    let request = |virtual_key, unicode, phase| {
        EngineRequest::RouteKeyEvent(KeyRouteRequest {
            stroke: KeyStrokeView {
                virtual_key,
                unicode,
                ..KeyStrokeView::default()
            },
            phase,
            context: KeyContext {
                input_mode: InputMode::Chinese,
                viewport: None,
                navigation_pending: false,
            },
        })
    };
    let EngineResponse::KeyDecision(committed) =
        exchange(&mut main, request(32, Some(' '), KeyEventPhase::Down))
    else {
        panic!("commit decision");
    };
    assert_eq!(committed.view.unwrap().commit_utf16, Some(expected));
    let EngineResponse::KeyDecision(released) =
        exchange(&mut main, request(32, Some(' '), KeyEventPhase::Up))
    else {
        panic!("key release");
    };
    assert!(released.view.is_none());
    let EngineResponse::KeyDecision(next) =
        exchange(&mut main, request(78, Some('n'), KeyEventPhase::Down))
    else {
        panic!("next input");
    };
    assert_eq!(next.view.unwrap().preedit_utf16, vec![110]);
    exchange(
        &mut main,
        EngineRequest::Input(InputRequest {
            action: EngineAction::Cancel,
        }),
    );
    edit_code(&mut main, "womenni");
    let EngineResponse::Update(ready) = exchange(
        &mut main,
        EngineRequest::RefreshCandidates { refresh_id: 2 },
    ) else {
        panic!("partial candidates");
    };
    let prefix = ready
        .view
        .candidates
        .iter()
        .find(|candidate| candidate.text == "我们")
        .unwrap()
        .id;
    let EngineRequest::RouteKeyEvent(mut comma) = request(188, Some(','), KeyEventPhase::Down)
    else {
        unreachable!();
    };
    comma.context.viewport = Some(yivacy_ipc::engine::KeyCandidateViewport {
        visible_ids: vec![prefix],
        selected_id: Some(prefix),
    });
    let EngineResponse::KeyDecision(completed) =
        exchange(&mut main, EngineRequest::RouteKeyEvent(comma))
    else {
        panic!("punctuation commit");
    };
    assert_eq!(
        completed.view.unwrap().commit_utf16,
        Some("我们你，".encode_utf16().collect())
    );
    for (code, expected) in [("womenni", "我们你，"), ("womenvv", "我们vv，")] {
        edit_code(&mut main, code);
        let EngineResponse::KeyDecision(completed) =
            exchange(&mut main, request(188, Some(','), KeyEventPhase::Down))
        else {
            panic!("punctuation before candidates are ready");
        };
        assert_eq!(
            completed.view.unwrap().commit_utf16,
            Some(expected.encode_utf16().collect()),
            "{code}"
        );
    }

    let prefix = "你".repeat(253);
    let suffix = "好".repeat(771);
    edit_code(&mut main, "mahao");
    let EngineResponse::Update(ready) = exchange(
        &mut main,
        EngineRequest::RefreshCandidates { refresh_id: 3 },
    ) else {
        panic!("long partial candidates");
    };
    let prefix_id = ready
        .view
        .candidates
        .iter()
        .find(|candidate| candidate.text == prefix)
        .unwrap()
        .id;
    let EngineRequest::RouteKeyEvent(mut comma) = request(188, Some(','), KeyEventPhase::Down)
    else {
        unreachable!();
    };
    comma.context.viewport = Some(yivacy_ipc::engine::KeyCandidateViewport {
        visible_ids: vec![prefix_id],
        selected_id: Some(prefix_id),
    });
    let EngineResponse::KeyDecision(partial) =
        exchange(&mut main, EngineRequest::RouteKeyEvent(comma))
    else {
        panic!("oversized mapped suffix should retain the partial decision");
    };
    assert_eq!(
        partial.disposition,
        yivacy_ipc::engine::KeyDisposition::Consume
    );
    let partial_view = partial.view.unwrap();
    assert_eq!(
        partial_view.preedit_utf16,
        format!("{prefix}hao").encode_utf16().collect::<Vec<_>>()
    );
    assert_eq!(partial_view.commit_utf16, None);
    assert!(!partial_view.candidates_selectable);

    let EngineResponse::KeyDecision(released) =
        exchange(&mut main, request(188, Some(','), KeyEventPhase::Up))
    else {
        panic!("comma key-up");
    };
    assert_eq!(
        released.disposition,
        yivacy_ipc::engine::KeyDisposition::Consume
    );
    assert!(released.view.is_none());

    let EngineResponse::Update(refreshed) = exchange(
        &mut main,
        EngineRequest::RefreshCandidates { refresh_id: 4 },
    ) else {
        panic!("refresh after rejected mapped suffix");
    };
    assert!(refreshed.view.candidates_selectable);
    let EngineResponse::KeyDecision(committed) =
        exchange(&mut main, request(32, Some(' '), KeyEventPhase::Down))
    else {
        panic!("ordinary commit after rejected mapped suffix");
    };
    assert_eq!(
        committed.view.unwrap().commit_utf16,
        Some(format!("{prefix}{suffix}").encode_utf16().collect())
    );
    assert_eq!(format!("{prefix}{suffix}").encode_utf16().count(), 1024);

    assert_eq!(
        exchange(&mut main, EngineRequest::Shutdown),
        EngineResponse::Shutdown
    );
    server.wait_stopped();
    std::fs::remove_dir_all(path).unwrap();
}

impl Server {
    fn start(pipe: &str, root: &std::path::Path) -> Self {
        let runtime_dir = root.join("runtime");
        let extensions_dir = runtime_dir.join("assets/extensions");
        std::fs::create_dir_all(&extensions_dir).unwrap();
        let source_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let server_exe = runtime_dir.join("yivacy-server.exe");
        std::fs::copy(env!("CARGO_BIN_EXE_yivacy-server"), &server_exe).unwrap();
        for name in ["emoji.json", "LICENSES"] {
            std::fs::copy(
                source_root.join("assets/extensions").join(name),
                extensions_dir.join(name),
            )
            .unwrap();
        }
        Self(
            Command::new(server_exe)
                .args(["--pipe", pipe, "--data-dir"])
                .arg(root)
                .creation_flags(0x0800_0000)
                .spawn()
                .unwrap(),
        )
    }

    fn wait_stopped(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "server must exit after sending shutdown acknowledgement"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn exchange(pipe: &mut PipeStream, request: EngineRequest) -> EngineResponse {
    write_frame_timeout(
        pipe,
        &encode_engine_request(&request).unwrap(),
        Duration::from_secs(2),
    )
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut candidates = Vec::new();
    loop {
        let frame = read_frame_timeout(
            pipe,
            deadline.saturating_duration_since(std::time::Instant::now()),
        )
        .unwrap()
        .unwrap();
        match decode_engine_response(&frame).unwrap() {
            EngineResponse::CandidatePage(page) => candidates.extend(page.candidates),
            mut response if !candidates.is_empty() => {
                let tail = match &mut response {
                    EngineResponse::Update(update) => Some(&mut update.view.candidates),
                    EngineResponse::KeyDecision(decision) => {
                        decision.view.as_mut().map(|view| &mut view.candidates)
                    }
                    _ => None,
                }
                .expect("candidate pages precede a session-view response");
                assert!(tail.len() <= yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE);
                candidates.append(tail);
                *tail = candidates;
                return response;
            }
            response => return response,
        }
    }
}

fn connect(name: &str) -> PipeStream {
    let mut pipe = PipeStream::connect(name, Duration::from_secs(5)).unwrap();
    assert!(matches!(
        exchange(
            &mut pipe,
            EngineRequest::Hello(HelloRequest {
                client_id: "communication-test".into(),
            })
        ),
        EngineResponse::Hello(_)
    ));
    pipe
}

fn config(ids: &[&str]) -> RuntimeConfig {
    RuntimeConfig {
        dictionary_ids: ids.iter().map(|id| (*id).into()).collect(),
        default_dictionary_enabled: true,
        learning_enabled: false,
        max_correction_edits: 2,
        log_level: "warn".into(),
        key_mappings: Vec::new(),
        extensions: yivacy_ipc::engine::ExtensionConfig::default(),
    }
}

fn install_correction_pack(root: &yivacy_host::DataRoot) {
    let path = root.dictionary_pack("typo").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let dictionary =
        yivacy_engine::MemoryDictionary::new([yivacy_engine::DictionaryEntry::from_syllables(
            "是",
            ["shi"],
            100,
        )]);
    std::fs::write(path, yivacy_dict::pack::encode(&dictionary)).unwrap();
}

#[test]
fn direct_settings_apply_is_transactional_and_survives_server_restart() {
    let serial = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!(
        r"\\.\pipe\YivacyTest.Server.{}.{serial}",
        std::process::id()
    );
    let path = std::env::temp_dir().join(format!(
        "yivacy-communication-{}-{serial}",
        std::process::id()
    ));
    let root = yivacy_host::DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    // Start the settings transaction test from its persisted profile state.
    root.write_runtime_config(&yivacy_host::default_runtime_config().unwrap())
        .unwrap();
    install_correction_pack(&root);
    let mut server = Server::start(&name, &path);
    let mut bridge = connect(&name);
    assert!(matches!(
        exchange(&mut bridge, EngineRequest::Attach(AttachRequest {})),
        EngineResponse::Update(_)
    ));

    // An ungreeted shutdown must be rejected without terminating the listener.
    let mut stranger = PipeStream::connect(&name, Duration::from_secs(2)).unwrap();
    assert!(matches!(exchange(&mut stranger, EngineRequest::Shutdown),
        EngineResponse::Error(error) if error.code == error_code::HELLO_REQUIRED));
    match read_frame_timeout(&mut stranger, Duration::from_secs(2)) {
        Ok(None) => {}
        Err(yivacy_winpipe::PipeError::Io(error)) => {
            assert_ne!(error.kind(), std::io::ErrorKind::TimedOut)
        }
        other => panic!("rejected connection must close: {other:?}"),
    }
    let mut settings = connect(&name);
    let original_pid = server.0.id();
    assert!(matches!(
        exchange(&mut settings, EngineRequest::Apply(config(&["missing"]))),
        EngineResponse::Error(_)
    ));
    let unchanged = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(unchanged.generation, 0);
    assert_eq!(
        unchanged.key_mappings,
        yivacy_host::default_runtime_config().unwrap().key_mappings
    );
    assert!(
        matches!(exchange(&mut bridge, EngineRequest::Status), EngineResponse::Status(status) if status.status.session_count == 1)
    );
    assert_eq!(
        exchange(&mut settings, EngineRequest::Apply(config(&["typo"]))),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(server.0.id(), original_pid);
    assert!(server.0.try_wait().unwrap().is_none());
    let persisted = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(persisted.generation, 1);
    assert_eq!(
        root.read_engine_parameters()
            .unwrap()
            .unwrap()
            .pinyin
            .max_correction_edits,
        2
    );
    assert!(
        matches!(exchange(&mut bridge, EngineRequest::Status), EngineResponse::Error(error) if error.code == error_code::HELLO_REQUIRED)
    );
    let mut fresh = connect(&name);
    assert!(
        matches!(exchange(&mut fresh, EngineRequest::Status), EngineResponse::Status(status) if status.status.config_generation == 1 && status.status.session_count == 0)
    );
    assert_eq!(
        exchange(&mut fresh, EngineRequest::Shutdown),
        EngineResponse::Shutdown
    );
    server.wait_stopped();
    drop((bridge, settings, fresh, stranger));

    let mut restarted = Server::start(&name, &path);
    let mut fresh = connect(&name);
    assert!(
        matches!(exchange(&mut fresh, EngineRequest::Status), EngineResponse::Status(status) if status.status.config_generation == 1)
    );
    let attached = exchange(&mut fresh, EngineRequest::Attach(AttachRequest {}));
    let mut view = match attached {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an attached view, got {other:?}"),
    };
    for ch in "dji".chars() {
        let response = exchange(
            &mut fresh,
            EngineRequest::Input(InputRequest {
                action: EngineAction::Key(KeyStrokeView::text(ch)),
            }),
        );
        view = match response {
            EngineResponse::Update(update) => update.view,
            other => panic!("expected an input view, got {other:?}"),
        };
    }
    let correction_id = view
        .candidates
        .iter()
        .find(|candidate| candidate.annotation.as_deref() == Some("纠错"))
        .map(|candidate| candidate.id)
        .expect("stored correction setting should apply after server restart");
    let committed = exchange(
        &mut fresh,
        EngineRequest::Input(InputRequest {
            action: EngineAction::CommitCandidateId {
                candidate_id: correction_id,
            },
        }),
    );
    assert!(matches!(committed, EngineResponse::Update(update)
        if update.view.commit_utf16 == Some("是".encode_utf16().collect())));
    assert_eq!(
        exchange(&mut fresh, EngineRequest::Shutdown),
        EngineResponse::Shutdown
    );
    restarted.wait_stopped();
}

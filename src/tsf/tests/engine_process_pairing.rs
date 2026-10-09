//! Bridges the real client and the real backend process.
//!
//! This is the production pairing minus the COM layer: the same key policy, the
//! same engine client, and the same `yivacy-engine.exe` the TSF host talks to.
//! It proves the split end to end on a machine where the DLL cannot be reloaded,
//! because the registered bridge is mapped in long-running host processes.
//!
//! The test skips itself when the backend binary has not been built yet
//! (`cargo build --workspace` or `cargo test --workspace` produces it).

#![cfg(windows)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    AttachRequest, EngineRequest, EngineResponse, InputRequest, SessionView,
    ENGINE_PROTOCOL_VERSION,
};
use yivacy_tsf::engine_client::EngineClient;
use yivacy_tsf::{action_for_key, consumes, TsfAction, TsfKeyEvent};

/// Request budget for the tests.
///
/// The bridge uses the 100 ms key-press deadline in production; a scripted test
/// must not fail just because a loaded machine needed longer to answer.
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

static PIPE_SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn engine_binary() -> Option<PathBuf> {
    let mut directory = std::env::current_exe().ok()?;
    directory.pop();
    if directory.ends_with("deps") {
        directory.pop();
    }
    let candidate = directory.join("yivacy-engine.exe");
    candidate.is_file().then_some(candidate)
}

struct Backend {
    child: Child,
    pipe_name: String,
}

impl Backend {
    fn start(exe: &PathBuf) -> Self {
        let pipe_name = format!(
            r"\\.\pipe\YivacyIME-Engine-pairing-{}-{}",
            std::process::id(),
            PIPE_SEQUENCE.fetch_add(1, Ordering::SeqCst)
        );
        let child = Command::new(exe)
            .args(["--pipe", &pipe_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("backend should start");
        Self { child, pipe_name }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn update(response: EngineResponse) -> SessionView {
    match response {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an update, got {other:?}"),
    }
}

#[test]
fn bridge_client_drives_the_real_backend_through_a_full_composition() {
    let Some(exe) = engine_binary() else {
        eprintln!("skipping: build yivacy-engine first (cargo build --workspace)");
        return;
    };
    let backend = Backend::start(&exe);
    let client = EngineClient::start_with_timeout(
        "pairing-test",
        Some(backend.pipe_name.clone()),
        TEST_TIMEOUT,
    )
    .expect("client should start");
    assert!(
        client.wait_connected(Duration::from_secs(10)),
        "backend never accepted the connection"
    );
    let health = client.health();
    assert_eq!(health.generation, 1);
    assert_eq!(ENGINE_PROTOCOL_VERSION, 1);

    let context_id = "pairing-0000000000000001".to_owned();
    let attached = update(
        client
            .request(&EngineRequest::Attach(AttachRequest {
                context_id: context_id.clone(),
                profile_id: "pinyin".to_owned(),
            }))
            .expect("attach should be answered"),
    );
    assert_eq!(attached.revision, 0);

    let mut revision = attached.revision;
    let mut last = attached;
    for ch in ['s', 'h', 'u'] {
        let action = action_for_key(TsfKeyEvent::text(ch)).expect("text keys map to an action");
        assert!(consumes(action, last.composing));
        last = update(
            client
                .request(&EngineRequest::Input(InputRequest {
                    context_id: context_id.clone(),
                    revision,
                    action: action.into_action(),
                }))
                .expect("input should be answered"),
        );
        revision = last.revision;
        assert!(last.validate().is_ok());
    }
    assert_eq!(last.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert!(last.composing);
    assert!(!last.candidates.is_empty());

    let select = action_for_key(TsfKeyEvent {
        virtual_key: b'2' as u16,
        ..TsfKeyEvent::default()
    })
    .expect("digit keys map to a selection");
    assert!(matches!(select, TsfAction::SelectCandidate { ordinal: 2 }));
    let selected = update(
        client
            .request(&EngineRequest::Input(InputRequest {
                context_id: context_id.clone(),
                revision,
                action: select.into_action(),
            }))
            .expect("selection should be answered"),
    );
    assert!(selected.selected_candidate_id.is_some());

    let commit = action_for_key(TsfKeyEvent {
        virtual_key: 0x0d,
        ..TsfKeyEvent::default()
    })
    .expect("enter maps to commit");
    let committed = update(
        client
            .request(&EngineRequest::Input(InputRequest {
                context_id: context_id.clone(),
                revision: selected.revision,
                action: commit.into_action(),
            }))
            .expect("commit should be answered"),
    );
    assert!(committed.end_composition);
    assert!(!committed.composing);
    assert_eq!(
        committed.commit_utf16,
        Some("数".encode_utf16().collect::<Vec<_>>())
    );
    assert!(committed.candidates.is_empty());

    let status = client
        .request(&EngineRequest::Status)
        .expect("status should be answered");
    match status {
        EngineResponse::Status(status) => {
            assert_eq!(status.status.session_count, 1);
            assert_eq!(status.status.clients[0].client_id, "pairing-test");
        }
        other => panic!("expected status, got {other:?}"),
    }

    client
        .request(&EngineRequest::Detach(yivacy_ipc::engine::DetachRequest {
            context_id: context_id.clone(),
        }))
        .expect("detach should be answered");
}

#[test]
fn a_restart_requires_the_bridge_to_reattach_its_contexts() {
    let Some(exe) = engine_binary() else {
        eprintln!("skipping: build yivacy-engine first (cargo build --workspace)");
        return;
    };
    let mut backend = Backend::start(&exe);
    let client = EngineClient::start_with_timeout(
        "pairing-test",
        Some(backend.pipe_name.clone()),
        TEST_TIMEOUT,
    )
    .expect("client should start");
    assert!(client.wait_connected(Duration::from_secs(10)));

    let context_id = "pairing-0000000000000002".to_owned();
    update(
        client
            .request(&EngineRequest::Attach(AttachRequest {
                context_id: context_id.clone(),
                profile_id: "pinyin".to_owned(),
            }))
            .expect("attach should be answered"),
    );
    let view = update(
        client
            .request(&EngineRequest::Input(InputRequest {
                context_id: context_id.clone(),
                revision: 0,
                action: action_for_key(TsfKeyEvent::text('s'))
                    .expect("key maps")
                    .into_action(),
            }))
            .expect("input should be answered"),
    );
    assert_eq!(view.revision, 1);

    let _ = backend.child.kill();
    let _ = backend.child.wait();
    backend.child = Command::new(&exe)
        .args(["--pipe", &backend.pipe_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("backend restarts");

    let deadline = Instant::now() + Duration::from_secs(10);
    while client.health().generation < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        client.health().generation >= 2,
        "the client never reported a new generation after the restart"
    );

    let reattached = update(
        client
            .request(&EngineRequest::Attach(AttachRequest {
                context_id: context_id.clone(),
                profile_id: "pinyin".to_owned(),
            }))
            .expect("re-attach should be answered"),
    );
    assert_eq!(reattached.revision, 0);
    assert!(!reattached.composing);
}

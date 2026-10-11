//! Bridges the real HTTP engine client and the real backend process.
//!
//! This is the production pairing minus the COM layer: the same key policy, the
//! same `EngineClient`, and the same `yivacy-server.exe` the TSF host talks to.
//! It proves the split end to end on a machine where the DLL cannot be reloaded,
//! because the registered bridge is mapped in long-running host processes.

#![cfg(windows)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    AttachRequest, DetachRequest, EngineAction, EngineRequest, EngineResponse, HelloRequest,
    InputRequest, KeyStrokeView, SessionView, ENGINE_PROTOCOL_VERSION,
};
use yivacy_ipc::CandidateNav;
use yivacy_tsf::engine_client::{EngineClient, EngineClientError};
use yivacy_tsf::{route_for_key, virtual_key, CompositionState, KeyRoute, TsfAction, TsfKeyEvent};

/// The policy state of one composing session as the sink caches it.
fn composing(page: &SessionView, selected_ordinal: u16) -> CompositionState {
    CompositionState {
        composing: page.composing,
        page_ordinals: page
            .candidates
            .iter()
            .map(|candidate| candidate.ordinal)
            .max()
            .unwrap_or(0),
        selected_ordinal,
    }
}

/// Keeps the channel budget generous so a loaded machine cannot flake the test.
const TEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Returns a port the OS just reported as free.
///
/// Only tests that deliberately use one fixed address call this, and no other
/// test binds a caller-chosen port, so the probe result stays free.
fn unused_address() -> String {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port is available");
    let port = probe.local_addr().expect("probe address").port();
    drop(probe);
    format!("127.0.0.1:{port}")
}

fn server_binary() -> Option<PathBuf> {
    let mut directory = std::env::current_exe().ok()?;
    directory.pop();
    if directory.ends_with("deps") {
        directory.pop();
    }
    let candidate = directory.join("yivacy-server.exe");
    candidate.is_file().then_some(candidate)
}

fn fixture_pack(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "yivacy-tsf-pairing-{label}-{}-{}.yvp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let dictionary = yivacy_dict::MemoryDictionary::new([
        yivacy_dict::DictionaryEntry::new("书", "shu", 100),
        yivacy_dict::DictionaryEntry::new("数", "shu", 90),
        yivacy_dict::DictionaryEntry::new("树", "shu", 80),
        yivacy_dict::DictionaryEntry::new("输入法", "shurufa", 120),
    ]);
    yivacy_pack::write_atomic(&path, &dictionary).expect("pairing fixture pack should write");
    path
}

/// A private data root per backend.
///
/// Without it the server would open the machine's real learning store, and a
/// candidate that a previous run committed would outrank the fixture dictionary
/// on the next run, so the assertions below would depend on machine history.
fn fixture_data_root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-tsf-pairing-{label}-data-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

struct Backend {
    child: Child,
    address: String,
}

impl Backend {
    /// Starts the backend on an OS-assigned port and remembers that address.
    ///
    /// Letting the engine pick and report its port removes the probe race that
    /// fixed test ports suffer from.
    fn start(exe: &PathBuf, pack: &Path, data_root: &Path) -> Self {
        let mut child = Command::new(exe)
            .args(["--address", "127.0.0.1:0", "--pack"])
            .arg(pack)
            .arg("--data-dir")
            .arg(data_root)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("backend should start");
        let stdout = child.stdout.take().expect("backend stdout is piped");
        let address = read_ready_address(stdout, &mut child);
        Self { child, address }
    }

    /// Starts the backend on a fixed address, as the packaged product does.
    fn start_at(exe: &PathBuf, address: &str, pack: &Path, data_root: &Path) -> Self {
        let child = Command::new(exe)
            .args(["--address", address, "--pack"])
            .arg(pack)
            .arg("--data-dir")
            .arg(data_root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("backend should start");
        Self {
            child,
            address: address.to_owned(),
        }
    }

    fn restart_at(&mut self, exe: &PathBuf, address: &str, pack: &Path, data_root: &Path) {
        self.stop();
        // A killed process can keep answering for a moment, so wait for the old
        // endpoint to go away before the replacement binds the same address.
        wait_until_closed(address, Duration::from_secs(10));
        *self = Self::start_at(exe, address, pack, data_root);
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Blocks until nothing accepts connections at `address`, or the deadline passes.
fn wait_until_closed(address: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let closed = match address.parse::<std::net::SocketAddr>() {
            Ok(socket) => {
                std::net::TcpStream::connect_timeout(&socket, Duration::from_millis(100)).is_err()
            }
            Err(_) => true,
        };
        if closed || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Reads backend output until the authoritative listening address appears, then
/// drains the rest so the child never blocks on a full pipe.
fn read_ready_address(stdout: ChildStdout, child: &mut Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut lines = BufReader::new(stdout).lines();
    loop {
        assert!(
            Instant::now() < deadline,
            "backend never reported a listening address"
        );
        match lines.next() {
            Some(Ok(line)) => {
                if let Some((_, address)) = line.rsplit_once("listening on HTTP ") {
                    let address = address.trim().to_owned();
                    std::thread::spawn(move || for _ in lines {});
                    return address;
                }
            }
            Some(Err(error)) => panic!("backend output could not be read: {error}"),
            None => {
                let status = child.wait().expect("backend exit status");
                panic!("backend exited before reporting its address ({status})");
            }
        }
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
    let Some(exe) = server_binary() else {
        eprintln!("skipping: build yivacy-server first (cargo build --workspace)");
        return;
    };
    let pack = fixture_pack("composition");
    let data_root = fixture_data_root("composition");
    let backend = Backend::start(&exe, &pack, &data_root);
    let client = EngineClient::start_with_timeout(
        "pairing-test",
        Some(backend.address.clone()),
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
        let route = route_for_key(TsfKeyEvent::text(ch), composing(&last, 0));
        let KeyRoute::Action(TsfAction::Key(stroke)) = route else {
            panic!("a lowercase letter must be claimed");
        };
        last = update(
            client
                .request(&EngineRequest::Input(InputRequest {
                    context_id: context_id.clone(),
                    revision,
                    action: EngineAction::Key(stroke),
                }))
                .expect("input should be answered"),
        );
        revision = last.revision;
        assert!(last.validate().is_ok());
    }
    assert_eq!(last.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert!(last.composing);
    assert!(!last.candidates.is_empty());

    // An arrow forwards a navigation intent to the window, which owns the
    // highlight and reports the viewport back.
    let route = route_for_key(
        TsfKeyEvent {
            virtual_key: virtual_key::DOWN,
            ..TsfKeyEvent::default()
        },
        composing(&last, 0),
    );
    assert_eq!(
        route,
        KeyRoute::Action(TsfAction::Navigate {
            nav: CandidateNav::Move { delta: 1 }
        })
    );

    // Enter resolves the highlighted row against the view and commits it by id.
    let route = route_for_key(
        TsfKeyEvent {
            virtual_key: virtual_key::ENTER,
            ..TsfKeyEvent::default()
        },
        composing(&last, 2),
    );
    let KeyRoute::Action(TsfAction::CommitCandidate { ordinal }) = route else {
        panic!("enter commits the highlighted row");
    };
    assert_eq!(ordinal, 2);
    let candidate_id = last.candidates[usize::from(ordinal - 1)].id;
    let committed = update(
        client
            .request(&EngineRequest::Input(InputRequest {
                context_id: context_id.clone(),
                revision,
                action: EngineAction::CommitCandidateId { candidate_id },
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

    // A number key commits its candidate directly, resolving the ordinal the
    // same way the sink does.
    let mut last = committed;
    revision = last.revision;
    for ch in ['s', 'h', 'u'] {
        let route = route_for_key(TsfKeyEvent::text(ch), composing(&last, 0));
        let KeyRoute::Action(TsfAction::Key(stroke)) = route else {
            panic!("a lowercase letter must be claimed");
        };
        last = update(
            client
                .request(&EngineRequest::Input(InputRequest {
                    context_id: context_id.clone(),
                    revision,
                    action: EngineAction::Key(stroke),
                }))
                .expect("input should be answered"),
        );
        revision = last.revision;
    }
    let route = route_for_key(
        TsfKeyEvent {
            virtual_key: b'1' as u16,
            ..TsfKeyEvent::default()
        },
        composing(&last, 0),
    );
    let KeyRoute::Action(TsfAction::CommitCandidate { ordinal }) = route else {
        panic!("a number key commits the candidate it numbers");
    };
    assert_eq!(ordinal, 1);
    let candidate_id = last
        .candidates
        .iter()
        .find(|candidate| candidate.ordinal == ordinal)
        .expect("the page numbers that candidate")
        .id;
    let committed = update(
        client
            .request(&EngineRequest::Input(InputRequest {
                context_id: context_id.clone(),
                revision,
                action: EngineAction::CommitCandidateId { candidate_id },
            }))
            .expect("commit should be answered"),
    );
    assert!(committed.end_composition);
    // A number key commits whichever candidate the view numbers `ordinal`,
    // which here is the row the previous commit promoted: learning moves a
    // committed candidate to the front, so this asserts the ordinal -> id ->
    // text path rather than a fixed dictionary order.
    assert_eq!(
        committed.commit_utf16,
        Some("数".encode_utf16().collect::<Vec<_>>())
    );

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
        .request(&EngineRequest::Detach(DetachRequest {
            context_id: context_id.clone(),
        }))
        .expect("detach should be answered");
}

#[test]
fn a_restart_requires_the_bridge_to_reattach_its_contexts() {
    let Some(exe) = server_binary() else {
        eprintln!("skipping: build yivacy-server first (cargo build --workspace)");
        return;
    };
    // The packaged product keeps one fixed engine address across restarts, so the
    // client can reconnect to the replacement without being reconfigured.
    let address = unused_address();
    let pack = fixture_pack("restart");
    let data_root = fixture_data_root("restart");
    let mut backend = Backend::start_at(&exe, &address, &pack, &data_root);
    let client =
        EngineClient::start_with_timeout("pairing-test", Some(address.clone()), TEST_TIMEOUT)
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
                action: EngineAction::Key(KeyStrokeView::text('s')),
            }))
            .expect("input should be answered"),
    );
    assert_eq!(view.revision, 1);

    backend.restart_at(&exe, &address, &pack, &data_root);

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

#[test]
fn requests_without_a_backend_report_not_connected() {
    // Nothing is listening on a freshly probed port, which is what this asserts.
    let unused = unused_address();
    let client = EngineClient::start_with_timeout("pairing-test", Some(unused), TEST_TIMEOUT)
        .expect("client should start");
    assert!(!client.wait_connected(Duration::from_millis(300)));
    assert!(!client.health().connected);
    assert!(matches!(
        client.request(&EngineRequest::Status),
        Err(EngineClientError::NotConnected)
    ));
    // A hello is still attempted so the client can discover a late backend, but
    // with nothing listening it must fail rather than report a healthy channel.
    assert!(client
        .request(&EngineRequest::Hello(HelloRequest {
            protocol_version: ENGINE_PROTOCOL_VERSION,
            client_id: "pairing-test".to_owned(),
            client_build: "test".to_owned(),
        }))
        .is_err());
}

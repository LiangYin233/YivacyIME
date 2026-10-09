//! Engine-client behaviour tests against a scripted local pipe server.
//!
//! The fake server speaks the engine channel directly, which makes the two
//! failure modes the TSF bridge depends on deterministic: a stalled backend must
//! surface as a timeout that breaks the connection, and a reconnect must publish
//! a new generation so the bridge re-attaches its contexts.

#![cfg(windows)]

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, EngineAction, EngineRequest, EngineResponse,
    HelloResponse, KeyStrokeView, SessionView, StatusResponse, UpdateResponse,
    ENGINE_FRAME_DELIMITER, ENGINE_PROTOCOL_VERSION,
};
use yivacy_tsf::engine_client::{EngineClient, EngineClientError, EngineHealth};

/// Request budget for the tests.
///
/// The bridge uses the 100 ms key-press deadline in production; a scripted test
/// must not fail just because a loaded machine needed longer to answer.
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

const BEHAVIOUR_RESPOND: u8 = 0;
const BEHAVIOUR_STALL: u8 = 1;

struct FakeEngine {
    pipe_name: String,
    behaviour: Arc<AtomicU8>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl FakeEngine {
    fn start(label: &str) -> Self {
        let pipe_name = format!(
            r"\\.\pipe\YivacyIME-Engine-fake-{}-{label}",
            std::process::id()
        );
        let behaviour = Arc::new(AtomicU8::new(BEHAVIOUR_RESPOND));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = thread::Builder::new()
            .name("fake-engine".to_owned())
            .spawn({
                let pipe_name = pipe_name.clone();
                let behaviour = Arc::clone(&behaviour);
                let stop = Arc::clone(&stop);
                move || serve(&pipe_name, &behaviour, &stop)
            })
            .expect("fake engine thread starts");
        Self {
            pipe_name,
            behaviour,
            stop,
            worker: Some(worker),
        }
    }

    fn stall(&self) {
        self.behaviour.store(BEHAVIOUR_STALL, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.behaviour.store(BEHAVIOUR_RESPOND, Ordering::SeqCst);
    }
}

impl Drop for FakeEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve(pipe_name: &str, behaviour: &AtomicU8, stop: &AtomicBool) {
    let mut first = true;
    while !stop.load(Ordering::SeqCst) {
        let Some(pipe) = create_pipe(pipe_name, first) else {
            return;
        };
        first = false;
        match connect(&pipe) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(_) => return,
        }
        serve_connection(pipe, behaviour, stop);
    }
}

fn serve_connection(pipe: std::fs::File, behaviour: &AtomicU8, stop: &AtomicBool) {
    let Ok(reader_source) = pipe.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_source);
    let mut writer = pipe;
    loop {
        let mut line = Vec::new();
        match reader.read_until(ENGINE_FRAME_DELIMITER, &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        while line
            .last()
            .is_some_and(|byte| *byte == ENGINE_FRAME_DELIMITER || *byte == b'\r')
        {
            line.pop();
        }
        let Ok(request) = decode_engine_request(&line) else {
            return;
        };
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if behaviour.load(Ordering::SeqCst) == BEHAVIOUR_STALL {
            // Outlive the client's request timeout, then drop the connection.
            thread::sleep(Duration::from_millis(600));
            return;
        }
        let response = match request {
            EngineRequest::Hello(_) => EngineResponse::Hello(HelloResponse {
                protocol_version: ENGINE_PROTOCOL_VERSION,
                engine_build: "fake".to_owned(),
                started_ms: 7,
            }),
            EngineRequest::Input(_) => EngineResponse::Update(UpdateResponse {
                context_id: "ctx".to_owned(),
                view: SessionView {
                    revision: 5,
                    composing: true,
                    preedit_utf16: "s".encode_utf16().collect(),
                    cursor_utf16: 1,
                    commit_utf16: None,
                    end_composition: false,
                    page_index: 0,
                    page_count: 1,
                    selected_candidate_id: None,
                    candidates: vec![yivacy_ipc::CandidateItem {
                        id: 1,
                        ordinal: 1,
                        text: "书".to_owned(),
                        annotation: None,
                    }],
                },
            }),
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: yivacy_ipc::engine::EngineStatus {
                    engine_build: "fake".to_owned(),
                    started_ms: 7,
                    protocol_version: ENGINE_PROTOCOL_VERSION,
                    profile_id: "pinyin".to_owned(),
                    pack_id: None,
                    dictionary_size: 1,
                    session_count: 0,
                    clients: Vec::new(),
                },
            }),
            EngineRequest::Shutdown => EngineResponse::Shutdown,
            _ => EngineResponse::Ack,
        };
        let Ok(mut bytes) = encode_engine_response(&response) else {
            return;
        };
        bytes.push(ENGINE_FRAME_DELIMITER);
        if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
            return;
        }
    }
}

fn create_pipe(name: &str, first: bool) -> Option<std::fs::File> {
    let name: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            pipe_mode,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return None;
    }
    // SAFETY: the handle is a fresh, owned pipe instance.
    Some(unsafe { std::fs::File::from_raw_handle(handle.0) })
}

fn connect(pipe: &std::fs::File) -> Result<bool, ()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
    let handle = HANDLE(pipe.as_raw_handle() as _);
    match unsafe { ConnectNamedPipe(handle, None) } {
        Ok(()) => Ok(true),
        Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(true),
        Err(_) => Err(()),
    }
}

fn wait_for_generation(client: &EngineClient, expected: u64) -> EngineHealth {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let health = client.health();
        if health.connected && health.generation >= expected {
            return health;
        }
        assert!(
            Instant::now() < deadline,
            "client never reached generation {expected} (health {health:?})"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn client_round_trips_requests_after_the_greeting() {
    let server = FakeEngine::start("round-trip");
    let client = EngineClient::start_with_timeout(
        "bridge-test",
        Some(server.pipe_name.clone()),
        TEST_TIMEOUT,
    )
    .expect("client should start");
    let health = wait_for_generation(&client, 1);
    assert_eq!(health.generation, 1);
    assert!(client.wait_connected(Duration::from_secs(5)));

    let response = client
        .request(&EngineRequest::Input(yivacy_ipc::engine::InputRequest {
            context_id: "ctx-1".to_owned(),
            revision: 0,
            action: EngineAction::Key(KeyStrokeView::text('s')),
        }))
        .expect("input should be answered");
    match response {
        EngineResponse::Update(update) => {
            assert_eq!(update.view.revision, 5);
            assert!(update.view.composing);
            assert_eq!(update.view.candidates[0].text, "书");
        }
        other => panic!("expected an update, got {other:?}"),
    }
    assert!(matches!(
        client.request(&EngineRequest::Status).expect("status"),
        EngineResponse::Status(_)
    ));
}

#[test]
fn a_stalled_backend_times_out_breaks_the_connection_and_reconnects() {
    let server = FakeEngine::start("stall");
    let client = EngineClient::start_with_timeout(
        "bridge-test",
        Some(server.pipe_name.clone()),
        TEST_TIMEOUT,
    )
    .expect("client should start");
    wait_for_generation(&client, 1);

    server.stall();
    let error = client
        .request(&EngineRequest::Input(yivacy_ipc::engine::InputRequest {
            context_id: "ctx-1".to_owned(),
            revision: 0,
            action: EngineAction::Commit,
        }))
        .expect_err("a stalled backend must not answer");
    assert!(
        matches!(error, EngineClientError::Timeout | EngineClientError::Io(_)),
        "unexpected error {error:?}"
    );
    assert_eq!(client.health().generation, 1);
    assert!(!client.health().connected);

    server.resume();
    let health = wait_for_generation(&client, 2);
    assert!(health.generation >= 2);
    assert!(client
        .request(&EngineRequest::Input(yivacy_ipc::engine::InputRequest {
            context_id: "ctx-1".to_owned(),
            revision: 5,
            action: EngineAction::Commit,
        }))
        .is_ok());
}

#[test]
fn requests_without_a_backend_report_not_connected() {
    let client = EngineClient::start_with_timeout(
        "bridge-test",
        Some(format!(
            r"\\.\pipe\YivacyIME-Engine-missing-{}",
            std::process::id()
        )),
        TEST_TIMEOUT,
    )
    .expect("client should start");
    assert!(!client.health().connected);
    assert!(matches!(
        client.request(&EngineRequest::Status),
        Err(EngineClientError::NotConnected)
    ));
}

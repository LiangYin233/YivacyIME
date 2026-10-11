//! End-to-end engine-channel test against the real backend over local HTTP.
//!
//! The test spawns `yivacy-server.exe` on an OS-assigned HTTP port, drives the
//! documented request/response sequence over one keep-alive connection, and
//! checks the restart path the TSF bridge relies on: a restarted engine has no
//! sessions, so a stale context must be re-attached before it accepts input
//! again.
//!
//! It runs only on Windows, where the server binary is built.

#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, AttachRequest, EngineAction, EngineRequest,
    EngineResponse, HelloRequest, InputRequest, KeyStrokeView, SessionView,
    ENGINE_PROTOCOL_VERSION, MAX_ENGINE_FRAME_BYTES,
};

/// Generous budget so a loaded machine cannot flake a test.
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

struct Harness {
    child: Child,
    address: String,
    stream: TcpStream,
}

impl Harness {
    fn start() -> Self {
        let (child, address) = spawn_engine();
        let stream = connect(&address);
        let mut harness = Self {
            child,
            address,
            stream,
        };
        harness.wait_ready();
        harness
    }

    /// Restarts the engine and reconnects on a fresh OS-assigned port.
    fn restart(&mut self) {
        let previous = self.address.clone();
        self.stop();
        // A killed process can keep answering for a moment, so wait for the old
        // endpoint to go away before a replacement is started.
        wait_until_closed(&previous, Duration::from_secs(10));
        let (child, address) = spawn_engine();
        self.child = child;
        self.stream = connect(&address);
        self.address = address;
        self.wait_ready();
    }

    fn wait_ready(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let hello = self.hello_request();
            if matches!(self.send(&hello), Ok(EngineResponse::Hello(_))) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "engine HTTP {} never answered a hello",
                self.address
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn hello_request(&self) -> EngineRequest {
        EngineRequest::Hello(HelloRequest {
            protocol_version: ENGINE_PROTOCOL_VERSION,
            client_id: "integration".to_owned(),
            client_build: "test".to_owned(),
        })
    }

    fn request(&mut self, request: &EngineRequest) -> EngineResponse {
        self.send(request)
            .unwrap_or_else(|error| panic!("engine must answer every request: {error}"))
    }

    fn hello(&mut self) -> EngineResponse {
        let request = self.hello_request();
        self.request(&request)
    }

    fn attach(&mut self, context_id: &str) -> EngineResponse {
        self.request(&EngineRequest::Attach(AttachRequest {
            context_id: context_id.to_owned(),
            profile_id: "pinyin".to_owned(),
        }))
    }

    fn key(&mut self, context_id: &str, revision: u64, ch: char) -> EngineResponse {
        self.request(&EngineRequest::Input(InputRequest {
            context_id: context_id.to_owned(),
            revision,
            action: EngineAction::Key(KeyStrokeView::text(ch)),
        }))
    }

    /// Sends one request and reads exactly one response on the reused connection.
    fn send(&mut self, request: &EngineRequest) -> Result<EngineResponse, String> {
        let body = encode_engine_request(request).map_err(|error| format!("{error:?}"))?;
        let head = format!(
            "POST /engine HTTP/1.1\r\nHost: localhost\r\nX-Yivacy-Client: integration\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        self.stream
            .write_all(head.as_bytes())
            .and_then(|()| self.stream.write_all(&body))
            .and_then(|()| self.stream.flush())
            .map_err(|error| format!("write: {error}"))?;
        let response = read_response(&mut self.stream, TEST_TIMEOUT)?;
        decode_engine_response(&response).map_err(|error| format!("{error:?}"))
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stop();
    }
}

fn connect(address: &str) -> TcpStream {
    let socket: SocketAddr = address.parse().expect("test address parses");
    let stream = TcpStream::connect_timeout(&socket, Duration::from_secs(10))
        .expect("engine endpoint accepts a connection");
    stream
        .set_nodelay(true)
        .expect("test connection disables Nagle");
    stream
        .set_read_timeout(Some(TEST_TIMEOUT))
        .expect("test connection sets a read timeout");
    stream
        .set_write_timeout(Some(TEST_TIMEOUT))
        .expect("test connection sets a write timeout");
    stream
}

/// Reads one `Content-Length`-framed response, leaving the connection reusable.
fn read_response(stream: &mut TcpStream, timeout: Duration) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + timeout;
    let mut headers = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match stream.read(&mut byte) {
            Ok(1) => headers.push(byte[0]),
            Ok(_) => return Err("connection closed before a response".to_owned()),
            Err(error) if retryable(&error) => {
                if Instant::now() >= deadline {
                    return Err("response header timeout".to_owned());
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(error) => return Err(format!("read: {error}")),
        }
        if headers.ends_with(b"\r\n\r\n") {
            break;
        }
        if headers.len() > 16 * 1024 {
            return Err("response header too large".to_owned());
        }
    }
    let text = String::from_utf8_lossy(&headers).into_owned();
    if !text.starts_with("HTTP/1.1 200") {
        return Err(format!(
            "status {}",
            text.lines().next().unwrap_or_default()
        ));
    }
    let length = text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .ok_or_else(|| "missing content length".to_owned())?;
    if length > MAX_ENGINE_FRAME_BYTES {
        return Err("response too large".to_owned());
    }
    let mut body = vec![0u8; length];
    let mut filled = 0;
    while filled < length {
        match stream.read(&mut body[filled..]) {
            Ok(0) => return Err("connection closed inside the body".to_owned()),
            Ok(read) => filled += read,
            Err(error) if retryable(&error) => {
                if Instant::now() >= deadline {
                    return Err("response body timeout".to_owned());
                }
            }
            Err(error) => return Err(format!("read: {error}")),
        }
    }
    Ok(body)
}

fn retryable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// A private data root per server.
///
/// The server would otherwise open the machine's real learning store, which
/// makes a test depend on what earlier runs committed.
fn temp_data_root() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-server-http-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Starts one engine on an OS-assigned port and returns it with that address.
///
/// Asking the engine to bind port 0 and report the chosen address removes the
/// port-probe race that fixed test ports suffer from.
fn spawn_engine() -> (Child, String) {
    let data_root = temp_data_root();
    let mut child = Command::new(env!("CARGO_BIN_EXE_yivacy-server"))
        .args(["--address", "127.0.0.1:0", "--data-dir"])
        .arg(&data_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("engine binary should start");
    let stdout = child.stdout.take().expect("engine stdout is piped");
    let address = read_ready_address(stdout, &mut child);
    (child, address)
}

/// Reads engine output until the authoritative listening address appears.
///
/// The remaining output is drained on a detached thread so the engine never
/// blocks on a full pipe or dies from a broken one.
fn read_ready_address(stdout: ChildStdout, child: &mut Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut lines = BufReader::new(stdout).lines();
    loop {
        assert!(
            Instant::now() < deadline,
            "engine never reported a listening address"
        );
        match lines.next() {
            Some(Ok(line)) => {
                if let Some((_, address)) = line.rsplit_once("listening on HTTP ") {
                    let address = address.trim().to_owned();
                    std::thread::spawn(move || for _ in lines {});
                    return address;
                }
            }
            Some(Err(error)) => panic!("engine output could not be read: {error}"),
            None => {
                let status = child.wait().expect("engine exit status");
                panic!("engine exited before reporting its address ({status})");
            }
        }
    }
}

/// Blocks until nothing accepts connections at `address`, or the deadline passes.
fn wait_until_closed(address: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let closed = match address.parse::<SocketAddr>() {
            Ok(socket) => TcpStream::connect_timeout(&socket, Duration::from_millis(100)).is_err(),
            Err(_) => true,
        };
        if closed || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn update(response: EngineResponse) -> SessionView {
    match response {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an update, got {other:?}"),
    }
}

fn error_code(response: EngineResponse) -> u32 {
    match response {
        EngineResponse::Error(error) => error.code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn engine_process_serves_the_documented_request_sequence() {
    let mut harness = Harness::start();
    match harness.hello() {
        EngineResponse::Hello(hello) => {
            assert_eq!(hello.protocol_version, ENGINE_PROTOCOL_VERSION);
            assert!(!hello.engine_build.is_empty());
        }
        other => panic!("expected hello, got {other:?}"),
    }

    let attached = update(harness.attach("integration-0000000000000001"));
    assert_eq!(attached.revision, 0);
    assert!(!attached.composing);

    let mut revision = attached.revision;
    for ch in ['s', 'h', 'u'] {
        let view = update(harness.key("integration-0000000000000001", revision, ch));
        revision = view.revision;
        assert!(view.composing);
        assert!(view.validate().is_ok());
    }
    assert_eq!(revision, 3);

    let status = match harness.request(&EngineRequest::Status) {
        EngineResponse::Status(status) => status.status,
        other => panic!("expected status, got {other:?}"),
    };
    assert_eq!(status.protocol_version, ENGINE_PROTOCOL_VERSION);
    assert_eq!(status.profile_id, "pinyin");
    assert_eq!(status.session_count, 1);
    assert_eq!(status.clients.len(), 1);
    assert_eq!(status.clients[0].client_id, "integration");

    assert_eq!(
        error_code(harness.request(&EngineRequest::Input(InputRequest {
            context_id: "integration-missing".to_owned(),
            revision: 0,
            action: EngineAction::Commit,
        }))),
        yivacy_ipc::engine::error_code::UNKNOWN_CONTEXT
    );
}

#[test]
fn engine_restart_drops_sessions_and_requires_reattach() {
    let mut harness = Harness::start();
    harness.hello();
    let context_id = "integration-0000000000000002";
    update(harness.attach(context_id));
    let view = update(harness.key(context_id, 0, 's'));
    assert_eq!(view.revision, 1);

    harness.restart();

    assert_eq!(
        error_code(harness.request(&EngineRequest::Input(InputRequest {
            context_id: context_id.to_owned(),
            revision: 1,
            action: EngineAction::Key(KeyStrokeView::text('h')),
        }))),
        yivacy_ipc::engine::error_code::UNKNOWN_CONTEXT
    );
    let reattached = update(harness.attach(context_id));
    assert_eq!(reattached.revision, 0);
    let view = update(harness.key(context_id, 0, 'h'));
    assert_eq!(view.revision, 1);
    assert_eq!(view.preedit_utf16, "h".encode_utf16().collect::<Vec<_>>());
}

#[test]
fn second_engine_on_the_same_address_reports_a_busy_endpoint() {
    let harness = Harness::start();
    let status = Command::new(env!("CARGO_BIN_EXE_yivacy-server"))
        .args(["--address", &harness.address])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("second engine starts");
    assert_eq!(status.code(), Some(3));
}

#[test]
fn shutdown_ends_the_process_after_the_reply() {
    let mut harness = Harness::start();
    harness.hello();
    assert!(matches!(
        harness.request(&EngineRequest::Shutdown),
        EngineResponse::Shutdown
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let exited = loop {
        match harness.child.try_wait().expect("child status") {
            Some(status) => break status.code(),
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            None => panic!("engine did not exit after shutdown"),
        }
    };
    assert_eq!(exited, Some(0));
}

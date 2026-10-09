//! End-to-end engine-channel test against the real backend process.
//!
//! The test spawns `yivacy-engine.exe` on a private pipe name, drives the
//! documented request/response sequence, and checks the restart path the TSF
//! bridge relies on: a restarted engine has no sessions, so a stale context must
//! be re-attached before it accepts input again.
//!
//! It runs only on Windows, where the pipe transport exists.

#![cfg(windows)]

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, AttachRequest, EngineAction, EngineRequest,
    EngineResponse, HelloRequest, InputRequest, KeyStrokeView, SessionView, ENGINE_FRAME_DELIMITER,
    ENGINE_PROTOCOL_VERSION,
};

static PIPE_SEQUENCE: AtomicU32 = AtomicU32::new(0);

struct Harness {
    child: Child,
    pipe_name: String,
    reader: BufReader<std::fs::File>,
    writer: BufWriter<std::fs::File>,
}

impl Harness {
    fn start() -> Self {
        let pipe_name = format!(
            r"\\.\pipe\YivacyIME-Engine-test-{}-{}",
            std::process::id(),
            PIPE_SEQUENCE.fetch_add(1, Ordering::SeqCst)
        );
        let child = Command::new(env!("CARGO_BIN_EXE_yivacy-engine"))
            .args(["--pipe", &pipe_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("engine binary should start");
        let mut harness = Self {
            child,
            pipe_name,
            reader: BufReader::new(std::fs::File::open("NUL").expect("NUL opens")),
            writer: BufWriter::new(std::fs::File::open("NUL").expect("NUL opens")),
        };
        let (reader, writer) = harness.connect();
        harness.reader = reader;
        harness.writer = writer;
        harness
    }

    fn connect(&self) -> (BufReader<std::fs::File>, BufWriter<std::fs::File>) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(pipe) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.pipe_name)
            {
                let reader = BufReader::new(pipe.try_clone().expect("pipe clones"));
                let writer = BufWriter::new(pipe);
                return (reader, writer);
            }
            assert!(
                Instant::now() < deadline,
                "engine pipe {} never became available",
                self.pipe_name
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn reconnect(&mut self) {
        let (reader, writer) = self.connect();
        self.reader = reader;
        self.writer = writer;
    }

    fn request(&mut self, request: &EngineRequest) -> EngineResponse {
        let mut bytes = encode_engine_request(request).expect("test requests must be encodable");
        bytes.push(ENGINE_FRAME_DELIMITER);
        self.writer.write_all(&bytes).expect("request write");
        self.writer.flush().expect("request flush");
        let mut line = Vec::new();
        let read = self.reader.read_until(ENGINE_FRAME_DELIMITER, &mut line);
        assert!(
            read.expect("response read") > 0,
            "engine closed the connection without a response"
        );
        while line
            .last()
            .is_some_and(|byte| *byte == ENGINE_FRAME_DELIMITER || *byte == b'\r')
        {
            line.pop();
        }
        decode_engine_response(&line).expect("responses must satisfy the contract")
    }

    fn hello(&mut self) -> EngineResponse {
        self.request(&EngineRequest::Hello(HelloRequest {
            protocol_version: ENGINE_PROTOCOL_VERSION,
            client_id: "integration".to_owned(),
            client_build: "test".to_owned(),
        }))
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

    harness.stop();
    let mut restarted = Harness {
        child: Command::new(env!("CARGO_BIN_EXE_yivacy-engine"))
            .args(["--pipe", &harness.pipe_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("engine restarts"),
        pipe_name: harness.pipe_name.clone(),
        reader: BufReader::new(std::fs::File::open("NUL").expect("NUL opens")),
        writer: BufWriter::new(std::fs::File::open("NUL").expect("NUL opens")),
    };
    restarted.reconnect();
    restarted.hello();

    assert_eq!(
        error_code(restarted.request(&EngineRequest::Input(InputRequest {
            context_id: context_id.to_owned(),
            revision: 1,
            action: EngineAction::Key(KeyStrokeView::text('h')),
        }))),
        yivacy_ipc::engine::error_code::UNKNOWN_CONTEXT
    );
    let reattached = update(restarted.attach(context_id));
    assert_eq!(reattached.revision, 0);
    let view = update(restarted.key(context_id, 0, 'h'));
    assert_eq!(view.revision, 1);
    assert_eq!(view.preedit_utf16, "h".encode_utf16().collect::<Vec<_>>());
}

#[test]
fn second_engine_on_the_same_pipe_reports_a_busy_endpoint() {
    let mut harness = Harness::start();
    harness.hello();
    let status = Command::new(env!("CARGO_BIN_EXE_yivacy-engine"))
        .args(["--pipe", &harness.pipe_name])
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

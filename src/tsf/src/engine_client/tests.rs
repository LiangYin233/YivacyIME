#![cfg(windows)]

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Instant;
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, EngineStatus, HelloResponse, SessionView,
    StatusResponse, UpdateResponse,
};

static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

fn pipe_name() -> String {
    let id = NEXT_PIPE.fetch_add(1, Ordering::Relaxed);
    format!(
        r"\\.\pipe\YivacyEngineClientTest-{}-{id}",
        std::process::id()
    )
}

fn accept(name: &str, first: bool) -> PipeStream {
    PipeStream::server(name, first).expect("create test named pipe")
}

fn read_request(stream: &mut PipeStream) -> EngineRequest {
    let frame = read_frame_timeout(stream, Duration::from_secs(3))
        .expect("read request frame")
        .expect("request frame is present");
    decode_engine_request(&frame).expect("decode request")
}

fn write_response(stream: &mut PipeStream, response: &EngineResponse) {
    let bytes = encode_engine_response(response).expect("encode response");
    write_frame_timeout(stream, &bytes, Duration::from_secs(3)).expect("write response frame");
}

fn greet(stream: &mut PipeStream) {
    assert!(matches!(read_request(stream), EngineRequest::Hello(_)));
    write_response(
        stream,
        &EngineResponse::Hello(HelloResponse {
            protocol_version: ENGINE_PROTOCOL_VERSION,
            engine_build: "test-engine".to_owned(),
            started_ms: 1,
        }),
    );
}

fn status(generation: u64) -> EngineResponse {
    EngineResponse::Status(StatusResponse {
        status: EngineStatus {
            engine_build: "test-engine".to_owned(),
            started_ms: 1,
            protocol_version: ENGINE_PROTOCOL_VERSION,
            config_generation: generation,
            profile_id: "pinyin".to_owned(),
            pack_id: None,
            dictionary_size: 0,
            session_count: 0,
            clients: Vec::new(),
        },
    })
}

fn hello_required() -> EngineResponse {
    EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
        context_id: None,
        code: error_code::HELLO_REQUIRED,
    })
}

#[test]
fn mismatched_response_type_or_context_is_rejected() {
    let input = EngineRequest::Input(yivacy_ipc::engine::InputRequest {
        context_id: "context-a".to_owned(),
        revision: 1,
        action: yivacy_ipc::engine::EngineAction::Backspace,
    });
    let wrong_context = EngineResponse::Update(UpdateResponse {
        context_id: "context-b".to_owned(),
        view: SessionView {
            revision: 2,
            composing: false,
            preedit_utf16: Vec::new(),
            cursor_utf16: 0,
            commit_utf16: None,
            end_composition: false,
            candidates: Vec::new(),
        },
    });
    assert!(matches!(
        validate_response(&input, wrong_context),
        Err(EngineClientError::Contract(_))
    ));
    assert!(matches!(
        validate_response(
            &EngineRequest::Apply(yivacy_ipc::engine::RuntimeConfig {
                profile_id: "pinyin".to_owned(),
                dictionary_ids: Vec::new(),
                learning_enabled: true,
                log_level: "info".to_owned(),
            }),
            EngineResponse::Ack
        ),
        Err(EngineClientError::Contract(_))
    ));
}

fn wait_for_generation(client: &EngineClient, generation: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let health = client.health();
        if health.connected && health.generation >= generation {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn hanging_request_times_out_and_drops_the_connection() {
    let name = pipe_name();
    let server_name = name.clone();
    let (received_tx, received_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut stream = accept(&server_name, true);
        greet(&mut stream);
        assert!(matches!(read_request(&mut stream), EngineRequest::Status));
        received_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(3));
    });

    let client = EngineClient::start_on_pipe("hang-test", Duration::from_millis(80), name)
        .expect("start client");
    assert!(client.wait_connected(Duration::from_secs(2)));
    let started = Instant::now();
    assert!(matches!(
        client.request(&EngineRequest::Status),
        Err(EngineClientError::Timeout)
    ));
    assert!(started.elapsed() < Duration::from_millis(500));
    received_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(!client.health().connected);

    release_tx.send(()).unwrap();
    drop(client);
    server.join().unwrap();
}

#[test]
fn late_reply_on_timed_out_pipe_cannot_answer_the_next_request() {
    let name = pipe_name();
    let server_name = name.clone();
    let server = thread::spawn(move || {
        let mut first = accept(&server_name, true);
        greet(&mut first);
        assert!(matches!(read_request(&mut first), EngineRequest::Status));
        thread::sleep(Duration::from_millis(180));
        let _ = write_frame_timeout(
            &mut first,
            &encode_engine_response(&status(1)).unwrap(),
            Duration::from_secs(1),
        );
        drop(first);

        let mut second = accept(&server_name, false);
        greet(&mut second);
        assert!(matches!(read_request(&mut second), EngineRequest::Status));
        write_response(&mut second, &status(2));
    });

    let client = EngineClient::start_on_pipe("late-test", Duration::from_millis(70), name)
        .expect("start client");
    assert!(client.wait_connected(Duration::from_secs(2)));
    assert!(matches!(
        client.request(&EngineRequest::Status),
        Err(EngineClientError::Timeout)
    ));
    assert!(wait_for_generation(&client, 2));
    let response = client
        .request(&EngineRequest::Status)
        .expect("second request");
    let EngineResponse::Status(response) = response else {
        panic!("expected status response");
    };
    assert_eq!(response.status.config_generation, 2);
    drop(client);
    server.join().unwrap();
}

#[test]
fn malformed_probe_response_disconnects_the_connection() {
    let name = pipe_name();
    let server_name = name.clone();
    let server = thread::spawn(move || {
        let mut stream = accept(&server_name, true);
        greet(&mut stream);
        assert!(matches!(read_request(&mut stream), EngineRequest::Status));
        write_frame_timeout(&mut stream, b"{", Duration::from_secs(1)).unwrap();
    });

    let client = EngineClient::start_on_pipe("probe-format-test", Duration::from_secs(1), name)
        .expect("start client");
    assert!(client.wait_connected(Duration::from_secs(2)));
    probe(&client.shared);
    assert!(!client.health().connected);
    drop(client);
    server.join().unwrap();
}

#[test]
fn hello_required_probe_response_disconnects_the_connection() {
    let name = pipe_name();
    let server_name = name.clone();
    let server = thread::spawn(move || {
        let mut stream = accept(&server_name, true);
        greet(&mut stream);
        assert!(matches!(read_request(&mut stream), EngineRequest::Status));
        write_response(&mut stream, &hello_required());
    });

    let client = EngineClient::start_on_pipe("probe-hello-test", Duration::from_secs(1), name)
        .expect("start client");
    assert!(client.wait_connected(Duration::from_secs(2)));
    probe(&client.shared);
    assert!(!client.health().connected);
    drop(client);
    server.join().unwrap();
}

#[test]
fn hello_required_response_disconnects_and_monitor_greets_again() {
    let name = pipe_name();
    let server_name = name.clone();
    let server = thread::spawn(move || {
        let mut first = accept(&server_name, true);
        greet(&mut first);
        assert!(matches!(read_request(&mut first), EngineRequest::Status));
        write_response(&mut first, &hello_required());
        drop(first);

        let mut second = accept(&server_name, false);
        greet(&mut second);
        assert!(matches!(read_request(&mut second), EngineRequest::Status));
        write_response(&mut second, &status(2));
    });

    let client = EngineClient::start_on_pipe("hello-required-test", Duration::from_secs(1), name)
        .expect("start client");
    assert!(client.wait_connected(Duration::from_secs(2)));
    assert!(matches!(
        client.request(&EngineRequest::Status),
        Err(EngineClientError::Backend(error_code::HELLO_REQUIRED))
    ));
    assert!(!client.health().connected);
    assert!(wait_for_generation(&client, 2));
    let response = client
        .request(&EngineRequest::Status)
        .expect("request after greeting");
    assert!(matches!(response, EngineResponse::Status(_)));
    drop(client);
    server.join().unwrap();
}

#[test]
fn drop_cancels_a_monitor_probe_waiting_for_the_server() {
    let name = pipe_name();
    let server_name = name.clone();
    let (probe_tx, probe_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut stream = accept(&server_name, true);
        greet(&mut stream);
        assert!(matches!(read_request(&mut stream), EngineRequest::Status));
        probe_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(3));
    });

    let client = EngineClient::start_on_pipe("drop-test", Duration::from_secs(1), name)
        .expect("start client");
    assert!(client.wait_connected(Duration::from_secs(2)));
    assert!(probe_rx.recv_timeout(Duration::from_secs(4)).is_ok());
    let started = Instant::now();
    drop(client);
    assert!(started.elapsed() < Duration::from_secs(1));
    release_tx.send(()).unwrap();
    server.join().unwrap();
}

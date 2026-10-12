#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, error_code, AttachRequest, EngineRequest,
    EngineResponse, HelloRequest, RuntimeConfig, ENGINE_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream};

struct Server(Child);

impl Server {
    fn start(pipe: &str, root: &std::path::Path) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_yivacy-server"))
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
    let frame = read_frame_timeout(pipe, Duration::from_secs(10))
        .unwrap()
        .unwrap();
    decode_engine_response(&frame).unwrap()
}

fn connect(name: &str) -> PipeStream {
    let mut pipe = PipeStream::connect(name, Duration::from_secs(5)).unwrap();
    assert!(matches!(
        exchange(
            &mut pipe,
            EngineRequest::Hello(HelloRequest {
                protocol_version: ENGINE_PROTOCOL_VERSION,
                client_id: "communication-test".into(),
                client_build: "test".into(),
            })
        ),
        EngineResponse::Hello(_)
    ));
    pipe
}

fn config(ids: &[&str]) -> RuntimeConfig {
    RuntimeConfig {
        profile_id: "pinyin".into(),
        dictionary_ids: ids.iter().map(|id| (*id).into()).collect(),
        learning_enabled: false,
        log_level: "warn".into(),
    }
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
    let root = yivacy_engine::DataRoot::from_path(&path).unwrap();
    let mut server = Server::start(&name, &path);
    let mut bridge = connect(&name);
    assert!(matches!(
        exchange(
            &mut bridge,
            EngineRequest::Attach(AttachRequest {
                context_id: "ctx-1".into(),
                profile_id: "pinyin".into(),
            })
        ),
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
    assert!(root.read_runtime_config().unwrap().is_none());
    assert!(
        matches!(exchange(&mut bridge, EngineRequest::Status), EngineResponse::Status(status) if status.status.session_count == 1)
    );
    assert_eq!(
        exchange(&mut settings, EngineRequest::Apply(config(&[]))),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(server.0.id(), original_pid);
    assert!(server.0.try_wait().unwrap().is_none());
    assert_eq!(root.read_runtime_config().unwrap().unwrap().generation, 1);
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
    assert_eq!(
        exchange(&mut fresh, EngineRequest::Shutdown),
        EngineResponse::Shutdown
    );
    restarted.wait_stopped();
}

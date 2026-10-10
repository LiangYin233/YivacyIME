//! Local control endpoint owned by the TSF runtime supervisor.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use yivacy_data::{DataRoot, RuntimeConfig as DataRuntimeConfig};
use yivacy_ipc::engine::ENGINE_HTTP_ADDR;
use yivacy_ipc::runtime_control::{
    decode_request, ControlCommand, ControlResponse, ControlStatus, CONTROL_HTTP_ADDR,
    CONTROL_PROTOCOL_VERSION,
};

pub const CONTROL_ADDR: &str = CONTROL_HTTP_ADDR;

pub fn start(module_directory: &Path) {
    let directory = module_directory.to_path_buf();
    let _ = thread::Builder::new()
        .name("yivacy-runtime-control".into())
        .spawn(move || {
            let Ok(listener) = TcpListener::bind(CONTROL_ADDR) else {
                return;
            };
            for stream in listener.incoming().flatten() {
                let directory = directory.clone();
                let _ = thread::Builder::new()
                    .name("yivacy-runtime-control-request".into())
                    .spawn(move || serve(stream, &directory));
            }
        });
}

fn serve(mut stream: TcpStream, directory: &Path) {
    let mut bytes = Vec::new();
    if stream.read_to_end(&mut bytes).is_err() {
        return;
    }
    let Some(body) = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| &bytes[index + 4..])
    else {
        return;
    };
    let response = match decode_request(body) {
        Ok(request) => match request.command {
            ControlCommand::Apply { request_id, config } => apply(directory, request_id, config),
            ControlCommand::Status { request_id } => ControlResponse {
                protocol_version: CONTROL_PROTOCOL_VERSION,
                request_id,
                status: ControlStatus::Ready,
                operation_id: None,
                generation: 0,
                error: None,
            },
        },
        Err(error) => ControlResponse {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            request_id: "invalid".into(),
            status: ControlStatus::Failed,
            operation_id: None,
            generation: 0,
            error: Some(error),
        },
    };
    let payload = serde_json::to_vec(&response).unwrap_or_else(|_| b"{}".to_vec());
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(&payload);
}

fn apply(
    directory: &Path,
    request_id: String,
    config: yivacy_ipc::runtime_control::RuntimeConfig,
) -> ControlResponse {
    let root = DataRoot::default_for_current_user();
    if root.ensure_layout().is_err() {
        return failed(request_id, config.generation);
    }
    let data_config = DataRuntimeConfig {
        protocol_version: yivacy_data::RUNTIME_CONFIG_VERSION,
        generation: config.generation,
        profile_id: config.profile_id.clone(),
        dictionary_ids: config.dictionary_ids.clone(),
        learning_enabled: config.learning_enabled,
        log_level: config.log_level.clone(),
    };
    if root.write_runtime_config(&data_config).is_err() {
        return failed(request_id, config.generation);
    }
    let _ = stop_engine();
    wait_engine(false, Duration::from_secs(2));
    let engine_path = directory.join("yivacy-engine.exe");
    if !engine_path.is_file() {
        return failed(request_id, config.generation);
    }
    let log_path = root.logs_dir().join("engine.log");
    let mut command = Command::new(engine_path);
    command
        .arg("--profile")
        .arg(&config.profile_id)
        .arg("--data-dir")
        .arg(root.path())
        .arg("--config-generation")
        .arg(config.generation.to_string())
        .arg("--log")
        .arg(&log_path);
    for dictionary_id in &config.dictionary_ids {
        command.arg("--dictionary-id").arg(dictionary_id);
    }
    let spawned = command
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn();
    if spawned.is_err() {
        return failed(request_id, config.generation);
    }
    if !wait_engine(true, Duration::from_secs(3)) {
        return failed(request_id, config.generation);
    }
    ControlResponse {
        protocol_version: CONTROL_PROTOCOL_VERSION,
        request_id,
        status: ControlStatus::Ready,
        operation_id: Some(format!("restart-{}", config.generation)),
        generation: config.generation,
        error: None,
    }
}

fn failed(request_id: String, generation: u64) -> ControlResponse {
    ControlResponse {
        protocol_version: CONTROL_PROTOCOL_VERSION,
        request_id,
        status: ControlStatus::Failed,
        operation_id: None,
        generation,
        error: Some(yivacy_ipc::ProtocolErrorCode::InvalidRequest),
    }
}

fn wait_engine(ready: bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let connected = TcpStream::connect_timeout(
            &ENGINE_HTTP_ADDR.parse().expect("engine address is valid"),
            Duration::from_millis(80),
        )
        .is_ok();
        if connected == ready {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(40));
    }
}
fn stop_engine() -> std::io::Result<()> {
    let mut stream = TcpStream::connect(ENGINE_HTTP_ADDR)?;
    let body = br#"{"kind":"shutdown"}"#;
    write!(stream, "POST /engine HTTP/1.1\r\nHost: localhost\r\nX-Yivacy-Client: runtime-control\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())?;
    stream.write_all(body)
}

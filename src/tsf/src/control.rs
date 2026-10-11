//! Runtime supervisor commands routed through the multiplexed UI pipe.
#![cfg(windows)]

use crate::data::{self, RuntimeConfig as DataRuntimeConfig};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, HelloRequest, ENGINE_PIPE_NAME,
    ENGINE_PROTOCOL_VERSION,
};
use yivacy_ipc::runtime_control::{
    ControlCommand, ControlRequest, ControlResponse, ControlStatus, CONTROL_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame, write_frame, PipeStream};

static MODULE_DIRECTORY: OnceLock<PathBuf> = OnceLock::new();

pub fn start(module_directory: &Path) {
    let _ = MODULE_DIRECTORY.set(module_directory.to_path_buf());
}

pub fn handle_ui_request(request: &ControlRequest, _client_id: &str) -> Option<ControlResponse> {
    let directory = MODULE_DIRECTORY.get()?.clone();
    Some(match &request.command {
        ControlCommand::Apply { request_id, config } => {
            apply(&directory, request_id.clone(), config.clone())
        }
        ControlCommand::Status { request_id } => ControlResponse {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            request_id: request_id.clone(),
            status: ControlStatus::Ready,
            operation_id: None,
            generation: 0,
            error: None,
        },
    })
}

fn apply(
    directory: &Path,
    request_id: String,
    config: yivacy_ipc::runtime_control::RuntimeConfig,
) -> ControlResponse {
    let root = data::root();
    if data::ensure_layout(&root).is_err() {
        return failed(request_id, config.generation);
    }
    let data_config = DataRuntimeConfig {
        protocol_version: data::RUNTIME_CONFIG_VERSION,
        generation: config.generation,
        profile_id: &config.profile_id,
        dictionary_ids: &config.dictionary_ids,
        learning_enabled: config.learning_enabled,
        log_level: &config.log_level,
    };
    if data::write_runtime_config(&root, &data_config).is_err() {
        return failed(request_id, config.generation);
    }
    let _ = stop_server();
    wait_server(false, Duration::from_secs(2));
    let server_path = directory.join("yivacy-server.exe");
    if !server_path.is_file() {
        return failed(request_id, config.generation);
    }
    let log_path = data::logs_dir(&root).join("server.log");
    let mut command = Command::new(server_path);
    command
        .arg("--profile")
        .arg(&config.profile_id)
        .arg("--data-dir")
        .arg(root.as_path())
        .arg("--config-generation")
        .arg(config.generation.to_string())
        .arg("--log")
        .arg(&log_path);
    for dictionary_id in &config.dictionary_ids {
        command.arg("--dictionary-id").arg(dictionary_id);
    }
    if command
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .is_err()
    {
        return failed(request_id, config.generation);
    }
    if !wait_server(true, Duration::from_secs(3)) {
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

fn wait_server(ready: bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let connected = PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(80)).is_ok();
        if connected == ready {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(40));
    }
}

fn stop_server() -> std::io::Result<()> {
    let mut stream = PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(500))
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let hello = EngineRequest::Hello(HelloRequest {
        protocol_version: ENGINE_PROTOCOL_VERSION,
        client_id: "runtime-control".to_owned(),
        client_build: env!("CARGO_PKG_VERSION").to_owned(),
    });
    let hello = encode_engine_request(&hello)
        .map_err(|error| std::io::Error::other(error.as_u32().to_string()))?;
    write_frame(&mut stream, &hello).map_err(|error| std::io::Error::other(error.to_string()))?;
    let _ = read_frame(&mut stream);
    let shutdown = encode_engine_request(&EngineRequest::Shutdown)
        .map_err(|error| std::io::Error::other(error.as_u32().to_string()))?;
    write_frame(&mut stream, &shutdown)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let _ = read_frame(&mut stream).and_then(|frame| {
        frame
            .ok_or(yivacy_winpipe::PipeError::InvalidFrame)
            .and_then(|frame| {
                decode_engine_response(&frame)
                    .map(|_| ())
                    .map_err(|_| yivacy_winpipe::PipeError::InvalidFrame)
            })
    });
    Ok(())
}

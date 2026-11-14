//! Engine greetings and request exchanges over the shared framed transport.

use crate::{
    read_frame_after_idle, read_frame_timeout, write_frame_timeout, PipeError, PipeStream,
};
use std::time::{Duration, Instant};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, HelloRequest,
    HelloResponse, ENGINE_PIPE_NAME,
};
use yivacy_ipc::ProtocolErrorCode;

#[derive(Debug)]
pub enum ExchangeError {
    Connect(PipeError),
    Encode(ProtocolErrorCode),
    Write(PipeError),
    Read(PipeError),
    Disconnected,
    Decode(ProtocolErrorCode),
    Rejected(u32),
    UnexpectedGreeting,
}

impl std::fmt::Display for ExchangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(error) => write!(formatter, "engine connect failed: {error}"),
            Self::Encode(code) => write!(formatter, "invalid engine request: {code:?}"),
            Self::Write(error) => write!(formatter, "engine write failed: {error}"),
            Self::Read(error) => write!(formatter, "engine read failed: {error}"),
            Self::Disconnected => write!(formatter, "engine disconnected"),
            Self::Decode(code) => write!(formatter, "invalid engine response: {code:?}"),
            Self::Rejected(code) => write!(formatter, "engine greeting rejected ({code})"),
            Self::UnexpectedGreeting => write!(formatter, "unexpected engine greeting response"),
        }
    }
}

impl std::error::Error for ExchangeError {}

impl From<ExchangeError> for std::io::Error {
    fn from(error: ExchangeError) -> Self {
        match error {
            ExchangeError::Connect(PipeError::Io(error))
            | ExchangeError::Read(PipeError::Io(error))
            | ExchangeError::Write(PipeError::Io(error)) => error,
            ExchangeError::Disconnected => Self::new(std::io::ErrorKind::UnexpectedEof, error),
            ExchangeError::Connect(_) | ExchangeError::Read(_) | ExchangeError::Write(_) => {
                Self::other(error)
            }
            _ => Self::new(std::io::ErrorKind::InvalidData, error),
        }
    }
}

fn remaining(deadline: Instant) -> Result<Duration, PipeError> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| PipeError::Io(std::io::Error::from(std::io::ErrorKind::TimedOut)))
}

pub fn write_request(
    stream: &mut PipeStream,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<(), ExchangeError> {
    let payload = encode_engine_request(request).map_err(ExchangeError::Encode)?;
    write_frame_timeout(
        stream,
        &payload,
        remaining(deadline).map_err(ExchangeError::Write)?,
    )
    .map_err(ExchangeError::Write)
}

fn decode_response(bytes: Option<Vec<u8>>) -> Result<EngineResponse, ExchangeError> {
    let bytes = bytes.ok_or(ExchangeError::Disconnected)?;
    decode_engine_response(&bytes).map_err(ExchangeError::Decode)
}

pub fn read_response(
    stream: &mut PipeStream,
    deadline: Instant,
) -> Result<EngineResponse, ExchangeError> {
    decode_response(
        read_frame_timeout(stream, remaining(deadline).map_err(ExchangeError::Read)?)
            .map_err(ExchangeError::Read)?,
    )
}

/// Long management operations can wait for the first response byte indefinitely.
pub fn read_response_after_idle(
    stream: &mut PipeStream,
    frame_timeout: Duration,
) -> Result<EngineResponse, ExchangeError> {
    decode_response(read_frame_after_idle(stream, frame_timeout).map_err(ExchangeError::Read)?)
}

/// Both directions use the caller's single absolute deadline.
pub fn exchange(
    stream: &mut PipeStream,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<EngineResponse, ExchangeError> {
    write_request(stream, request, deadline)?;
    read_response(stream, deadline)
}

pub fn handshake(
    stream: &mut PipeStream,
    client_id: &str,
    deadline: Instant,
) -> Result<HelloResponse, ExchangeError> {
    match exchange(
        stream,
        &EngineRequest::Hello(HelloRequest {
            client_id: client_id.to_owned(),
        }),
        deadline,
    )? {
        EngineResponse::Hello(hello) => Ok(hello),
        EngineResponse::Error(error) => Err(ExchangeError::Rejected(error.code)),
        _ => Err(ExchangeError::UnexpectedGreeting),
    }
}

/// Opens the local engine Named Pipe and completes the `Hello` handshake.
pub fn connect(
    client_id: &str,
    connect_timeout: Duration,
    handshake_timeout: Duration,
) -> Result<PipeStream, ExchangeError> {
    connect_on(
        ENGINE_PIPE_NAME,
        client_id,
        connect_timeout,
        Instant::now() + handshake_timeout,
    )
}

/// Connects, handshakes, and performs one request/response exchange on the engine pipe.
pub fn exchange_once(
    client_id: &str,
    request: &EngineRequest,
    connect_timeout: Duration,
    exchange_timeout: Duration,
) -> Result<EngineResponse, ExchangeError> {
    exchange_once_on(
        ENGINE_PIPE_NAME,
        client_id,
        request,
        connect_timeout,
        exchange_timeout,
    )
}

/// Checks whether the engine Named Pipe accepts a connection and `Hello` greeting within `timeout`.
pub fn probe_ready(client_id: &str, timeout: Duration) -> bool {
    probe_ready_on(ENGINE_PIPE_NAME, client_id, timeout)
}

fn connect_on(
    pipe_name: &str,
    client_id: &str,
    connect_timeout: Duration,
    handshake_deadline: Instant,
) -> Result<PipeStream, ExchangeError> {
    let mut stream =
        PipeStream::connect(pipe_name, connect_timeout).map_err(ExchangeError::Connect)?;
    handshake(&mut stream, client_id, handshake_deadline)?;
    Ok(stream)
}

fn exchange_once_on(
    pipe_name: &str,
    client_id: &str,
    request: &EngineRequest,
    connect_timeout: Duration,
    exchange_timeout: Duration,
) -> Result<EngineResponse, ExchangeError> {
    let deadline = Instant::now() + exchange_timeout;
    let mut stream = connect_on(pipe_name, client_id, connect_timeout, deadline)?;
    exchange(&mut stream, request, deadline)
}

fn probe_ready_on(pipe_name: &str, client_id: &str, timeout: Duration) -> bool {
    connect_on(pipe_name, client_id, timeout, Instant::now() + timeout).is_ok()
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(engine);
}

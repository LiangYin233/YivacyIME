//! Engine greetings and request exchanges over the shared framed transport.

use crate::{PipeError, PipeStream, read_frame_timeout_into, write_preframed_timeout};
use std::time::{Duration, Instant};
use yivacy_ipc::ProtocolErrorCode;
use yivacy_ipc::engine::{
    ClientRole, ENGINE_PIPE_NAME, EngineHello, EngineRequest, EngineResponse,
    decode_engine_response_frame, encode_framed_engine_request_into,
};

const SINGLE_REQUEST_ID: u64 = 1;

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

/// Both directions use the caller's single absolute deadline.
pub fn exchange(
    stream: &mut PipeStream,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<EngineResponse, ExchangeError> {
    let mut buf = Vec::new();
    encode_framed_engine_request_into(SINGLE_REQUEST_ID, request, &mut buf)
        .map_err(ExchangeError::Encode)?;
    write_preframed_timeout(
        stream,
        &buf,
        remaining(deadline).map_err(ExchangeError::Write)?,
    )
    .map_err(ExchangeError::Write)?;

    let timeout = remaining(deadline).map_err(ExchangeError::Read)?;
    if !read_frame_timeout_into(stream, timeout, &mut buf).map_err(ExchangeError::Read)? {
        return Err(ExchangeError::Disconnected);
    }
    let (request_id, response) =
        decode_engine_response_frame(&buf).map_err(ExchangeError::Decode)?;
    if request_id != SINGLE_REQUEST_ID {
        return Err(ExchangeError::Decode(ProtocolErrorCode::InvalidPayload));
    }
    Ok(response)
}

pub fn handshake_with_role(
    stream: &mut PipeStream,
    role: ClientRole,
    deadline: Instant,
) -> Result<EngineHello, ExchangeError> {
    match exchange(stream, &EngineRequest::Hello { role }, deadline)? {
        EngineResponse::Hello(hello) => Ok(hello),
        EngineResponse::Error { code } => Err(ExchangeError::Rejected(code)),
        _ => Err(ExchangeError::UnexpectedGreeting),
    }
}

pub fn handshake(stream: &mut PipeStream, deadline: Instant) -> Result<EngineHello, ExchangeError> {
    handshake_with_role(stream, ClientRole::Control, deadline)
}

/// Connects, handshakes, and performs one request/response exchange on the engine pipe.
pub fn exchange_once(
    request: &EngineRequest,
    connect_timeout: Duration,
    exchange_timeout: Duration,
) -> Result<EngineResponse, ExchangeError> {
    exchange_once_on(ENGINE_PIPE_NAME, request, connect_timeout, exchange_timeout)
}

fn exchange_once_on(
    pipe_name: &str,
    request: &EngineRequest,
    connect_timeout: Duration,
    exchange_timeout: Duration,
) -> Result<EngineResponse, ExchangeError> {
    let deadline = Instant::now() + exchange_timeout;
    let mut stream =
        PipeStream::connect(pipe_name, connect_timeout).map_err(ExchangeError::Connect)?;
    let _ = handshake(&mut stream, deadline)?;
    exchange(&mut stream, request, deadline)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine);
}

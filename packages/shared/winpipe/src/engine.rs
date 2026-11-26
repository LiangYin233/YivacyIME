//! Engine greetings and request exchanges over the shared framed transport.

use crate::{read_frame_timeout_into, write_preframed_timeout, PipeError, PipeStream};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use yivacy_ipc::engine::{
    decode_engine_response_envelope, encode_framed_engine_request_into, ClientRole, EngineHello,
    EngineRequest, EngineResponse, EngineResponseEnvelope, ENGINE_PIPE_NAME,
};
use yivacy_ipc::ProtocolErrorCode;

const SINGLE_REQUEST_ID: u64 = 1;

thread_local! {
    static THREAD_IO_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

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

/// Writes a multiplexed engine request frame using `buf` as scratch space.
pub fn write_request_with_id(
    stream: &mut PipeStream,
    request_id: u64,
    request: &EngineRequest,
    deadline: Instant,
    buf: &mut Vec<u8>,
) -> Result<(), ExchangeError> {
    buf.clear();
    encode_framed_engine_request_into(request_id, request, buf).map_err(ExchangeError::Encode)?;
    write_preframed_timeout(
        stream,
        buf,
        remaining(deadline).map_err(ExchangeError::Write)?,
    )
    .map_err(ExchangeError::Write)
}

pub fn write_request(
    stream: &mut PipeStream,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<(), ExchangeError> {
    THREAD_IO_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        write_request_with_id(stream, SINGLE_REQUEST_ID, request, deadline, &mut buf)
    })
}

/// Reads and decodes one multiplexed engine response envelope using `buf` as scratch space.
pub fn read_response_envelope_into(
    stream: &mut PipeStream,
    deadline: Instant,
    buf: &mut Vec<u8>,
) -> Result<EngineResponseEnvelope, ExchangeError> {
    let timeout = remaining(deadline).map_err(ExchangeError::Read)?;
    if !read_frame_timeout_into(stream, timeout, buf).map_err(ExchangeError::Read)? {
        return Err(ExchangeError::Disconnected);
    }
    decode_engine_response_envelope(buf).map_err(ExchangeError::Decode)
}

pub fn read_response(
    stream: &mut PipeStream,
    deadline: Instant,
) -> Result<EngineResponse, ExchangeError> {
    let envelope = THREAD_IO_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        read_response_envelope_into(stream, deadline, &mut buf)
    })?;
    if envelope.request_id != SINGLE_REQUEST_ID {
        return Err(ExchangeError::Decode(ProtocolErrorCode::InvalidPayload));
    }
    Ok(envelope.response)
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

pub fn handshake_with_role(
    stream: &mut PipeStream,
    client_id: &str,
    role: ClientRole,
    deadline: Instant,
) -> Result<EngineHello, ExchangeError> {
    match exchange(
        stream,
        &EngineRequest::Hello {
            client_id: client_id.to_owned(),
            role,
        },
        deadline,
    )? {
        EngineResponse::Hello(hello) => Ok(hello),
        EngineResponse::Error { code } => Err(ExchangeError::Rejected(code)),
        _ => Err(ExchangeError::UnexpectedGreeting),
    }
}

pub fn handshake(
    stream: &mut PipeStream,
    client_id: &str,
    deadline: Instant,
) -> Result<EngineHello, ExchangeError> {
    handshake_with_role(stream, client_id, ClientRole::Control, deadline)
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
    let _ = handshake(&mut stream, client_id, handshake_deadline)?;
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
    yivacy_tests!(engine);
}

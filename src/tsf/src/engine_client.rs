//! Blocking engine-channel client owned by the TSF bridge.
//!
//! One client instance owns one pipe connection and is used from the TSF thread
//! that created the text service: each key event performs exactly one
//! request/response round trip. A monitor thread owns reconnection, so an engine
//! restart never blocks or fails a caller: the connection generation changes and
//! the bridge re-attaches its contexts on the next key.
//!
//! Requests are bounded by [`DEFAULT_REQUEST_TIMEOUT`]; a timeout marks the
//! connection broken instead of reusing a stream whose response could still
//! arrive later and desynchronize the pairing.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::PeekNamedPipe;

use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, HelloRequest,
    ENGINE_FRAME_DELIMITER, ENGINE_PIPE_NAME, ENGINE_PROTOCOL_VERSION, MAX_ENGINE_FRAME_BYTES,
};

use crate::debug;

/// Retry interval while the backend process is not listening.
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
/// Bounded wait for one key-event round trip.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_millis(100);
/// Budget for the greeting of a fresh connection.
///
/// This runs on the monitor thread, never in the key path, so it can be far
/// more patient than a request: a backend that is still starting up should not
/// cost a reconnect cycle.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll step used to bound a response wait.
const POLL_STEP: Duration = Duration::from_millis(5);
/// Wait passed to `WaitNamedPipeW` before one connection attempt.
const PIPE_WAIT_MS: u32 = 100;

/// Connection health observed by the bridge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineHealth {
    /// True while a greeted connection is published for requests.
    pub connected: bool,
    /// Incremented on every successful connection; sessions do not survive it.
    pub generation: u64,
}

/// Failures reported to the bridge, which always degrades to host passthrough.
#[derive(Debug)]
pub enum EngineClientError {
    /// No greeted connection is published.
    NotConnected,
    /// The backend did not answer inside the request timeout.
    Timeout,
    /// The backend speaks a different engine protocol version.
    Protocol { bridge: u16, engine: u16 },
    /// The backend answered with a runtime error code.
    Backend(u32),
    /// The connection failed; the monitor thread will reconnect.
    Io(std::io::Error),
    /// A frame violated the engine-channel contract.
    Contract(u32),
}

impl std::fmt::Display for EngineClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected => write!(formatter, "engine is not connected"),
            Self::Timeout => write!(formatter, "engine request timed out"),
            Self::Protocol { bridge, engine } => {
                write!(
                    formatter,
                    "engine protocol mismatch (bridge {bridge}, engine {engine})"
                )
            }
            Self::Backend(code) => write!(formatter, "engine error {code}"),
            Self::Io(error) => write!(formatter, "engine transport failed: {error}"),
            Self::Contract(code) => write!(formatter, "engine frame rejected ({code})"),
        }
    }
}

struct Connection {
    reader: BufReader<std::fs::File>,
    writer: std::fs::File,
    /// Raw handle of the pipe instance, stored as an integer so the connection
    /// can live behind a `Mutex` shared with the monitor thread.
    handle: isize,
}

struct Shared {
    pipe_name: String,
    client_id: String,
    client_build: String,
    connection: Mutex<Option<Connection>>,
    generation: AtomicU64,
    stop: AtomicBool,
}

/// Blocking client for the engine channel.
pub struct EngineClient {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
    request_timeout: Duration,
}

impl EngineClient {
    /// Starts the monitor thread. Connection failures are not fatal: the bridge
    /// keeps passing keys to the host until the backend is available again.
    pub fn start(client_id: impl Into<String>, pipe_name: Option<String>) -> std::io::Result<Self> {
        Self::start_with_timeout(client_id, pipe_name, request_timeout())
    }

    /// Starts the monitor thread with an explicit request budget.
    ///
    /// The TSF adapter uses [`Self::start`], where the budget is the key-press
    /// deadline. A caller that drives the channel outside the input hot path -
    /// a scripted test, or a tool - can wait longer instead of racing a loaded
    /// machine.
    pub fn start_with_timeout(
        client_id: impl Into<String>,
        pipe_name: Option<String>,
        request_timeout: Duration,
    ) -> std::io::Result<Self> {
        let client_build = env!("CARGO_PKG_VERSION").to_owned();
        let shared = Arc::new(Shared {
            pipe_name: pipe_name.unwrap_or_else(|| ENGINE_PIPE_NAME.to_owned()),
            client_id: client_id.into(),
            client_build,
            connection: Mutex::new(None),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("yivacy-engine-client".to_owned())
            .spawn(move || monitor(worker_shared))?;
        Ok(Self {
            shared,
            worker: Some(worker),
            request_timeout,
        })
    }

    /// Returns the client identifier reported to the backend.
    pub fn client_id(&self) -> &str {
        &self.shared.client_id
    }

    /// Returns the current connection health.
    ///
    /// A published connection is probed before it is reported as healthy: the
    /// bridge decides whether to claim a key from this value, and a backend that
    /// died while a composition was open must be detected before the next key is
    /// claimed, not after the request for it fails.
    pub fn health(&self) -> EngineHealth {
        let Ok(mut guard) = self.shared.connection.lock() else {
            return self.generation_health(false);
        };
        if let Some(connection) = guard.as_ref() {
            if !pipe_alive(connection.handle) {
                *guard = None;
                debug::log("engine", "connection lost");
            }
        }
        self.generation_health(guard.is_some())
    }

    fn generation_health(&self, connected: bool) -> EngineHealth {
        EngineHealth {
            connected,
            generation: self.shared.generation.load(Ordering::Acquire),
        }
    }

    /// Waits until a greeted connection is published or the deadline passes.
    pub fn wait_connected(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.health().connected {
                return true;
            }
            thread::sleep(POLL_STEP);
        }
        self.health().connected
    }

    /// Performs one request/response round trip.
    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        let bytes = encode_engine_request(request)
            .map_err(|error| EngineClientError::Contract(error.as_u32()))?;
        let Ok(mut guard) = self.shared.connection.lock() else {
            return Err(EngineClientError::NotConnected);
        };
        let Some(connection) = guard.as_mut() else {
            return Err(EngineClientError::NotConnected);
        };
        if let Err(error) = write_frame(&mut connection.writer, &bytes) {
            *guard = None;
            return Err(EngineClientError::Io(error));
        }
        let frame = match read_frame(
            &mut connection.reader,
            connection.handle,
            self.request_timeout,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                *guard = None;
                return Err(error);
            }
        };
        decode_engine_response(&frame).map_err(|error| EngineClientError::Contract(error.as_u32()))
    }
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

fn request_timeout() -> Duration {
    std::env::var("YIVACY_ENGINE_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0 && *value <= 5_000)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_REQUEST_TIMEOUT)
}

fn monitor(shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Acquire) {
        let connected = shared
            .connection
            .lock()
            .map(|connection| connection.is_some())
            .unwrap_or(true);
        if connected {
            sleep_or_stop(&shared, CONNECT_RETRY);
            continue;
        }
        match connect(&shared) {
            Ok(connection) => {
                let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
                match shared.connection.lock() {
                    Ok(mut slot) => {
                        *slot = Some(connection);
                        debug::log("engine", &format!("connected (generation {generation})"));
                    }
                    Err(_) => return,
                }
            }
            Err(reason) => {
                debug::log("engine", &format!("not connected: {reason}"));
                sleep_or_stop(&shared, CONNECT_RETRY);
            }
        }
    }
}

fn connect(shared: &Shared) -> Result<Connection, EngineClientError> {
    if !wait_named_pipe(&shared.pipe_name) {
        return Err(EngineClientError::NotConnected);
    }
    let pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&shared.pipe_name)
        .map_err(EngineClientError::Io)?;
    let reader_source = pipe.try_clone().map_err(EngineClientError::Io)?;
    let handle = pipe.as_raw_handle() as isize;
    let mut connection = Connection {
        reader: BufReader::new(reader_source),
        writer: pipe,
        handle,
    };
    let hello = EngineRequest::Hello(HelloRequest {
        protocol_version: ENGINE_PROTOCOL_VERSION,
        client_id: shared.client_id.clone(),
        client_build: shared.client_build.clone(),
    });
    let bytes = encode_engine_request(&hello)
        .map_err(|error| EngineClientError::Contract(error.as_u32()))?;
    write_frame(&mut connection.writer, &bytes).map_err(EngineClientError::Io)?;
    let frame = read_frame(&mut connection.reader, connection.handle, HANDSHAKE_TIMEOUT)?;
    match decode_engine_response(&frame) {
        Ok(EngineResponse::Hello(hello)) => {
            if hello.protocol_version != ENGINE_PROTOCOL_VERSION {
                return Err(EngineClientError::Protocol {
                    bridge: ENGINE_PROTOCOL_VERSION,
                    engine: hello.protocol_version,
                });
            }
            debug::log(
                "engine",
                &format!("greeted by engine build {}", hello.engine_build),
            );
            Ok(connection)
        }
        Ok(EngineResponse::Error(error)) => Err(EngineClientError::Backend(error.code)),
        Ok(other) => {
            debug::log("engine", "unexpected greeting response");
            let _ = other;
            Err(EngineClientError::Contract(
                yivacy_ipc::ProtocolErrorCode::InvalidEngineMessage.as_u32(),
            ))
        }
        Err(error) => Err(EngineClientError::Contract(error.as_u32())),
    }
}

fn write_frame(writer: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    writer.write_all(bytes)?;
    writer.write_all(&[ENGINE_FRAME_DELIMITER])?;
    writer.flush()
}

fn read_frame(
    reader: &mut BufReader<std::fs::File>,
    handle: isize,
    timeout: Duration,
) -> Result<Vec<u8>, EngineClientError> {
    let deadline = Instant::now() + timeout;
    let handle = HANDLE(handle as _);
    while reader.buffer().is_empty() {
        let mut available = 0u32;
        // SAFETY: the handle belongs to this connection and stays open for the call.
        let peeked = unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) };
        if peeked.is_err() {
            return Err(EngineClientError::Io(std::io::Error::other(
                "engine pipe is no longer readable",
            )));
        }
        if available > 0 {
            break;
        }
        if Instant::now() >= deadline {
            return Err(EngineClientError::Timeout);
        }
        thread::sleep(POLL_STEP);
    }
    let mut frame = Vec::new();
    let read = reader
        .read_until(ENGINE_FRAME_DELIMITER, &mut frame)
        .map_err(EngineClientError::Io)?;
    if read == 0 {
        return Err(EngineClientError::Io(std::io::Error::other(
            "engine closed the connection",
        )));
    }
    if frame.len() > MAX_ENGINE_FRAME_BYTES {
        return Err(EngineClientError::Contract(
            yivacy_ipc::ProtocolErrorCode::RequestTooLarge.as_u32(),
        ));
    }
    while frame
        .last()
        .is_some_and(|byte| *byte == ENGINE_FRAME_DELIMITER || *byte == b'\r')
    {
        frame.pop();
    }
    Ok(frame)
}

/// Returns true while the pipe instance is still usable.
fn pipe_alive(handle: isize) -> bool {
    let mut available = 0u32;
    // SAFETY: the handle belongs to a live connection and stays open for the call.
    unsafe {
        PeekNamedPipe(
            HANDLE(handle as _),
            None,
            0,
            None,
            Some(&mut available),
            None,
        )
    }
    .is_ok()
}

fn wait_named_pipe(pipe_name: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Pipes::WaitNamedPipeW;

    let path: Vec<u16> = std::ffi::OsStr::new(pipe_name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: `path` is a NUL-terminated UTF-16 buffer owned by this call.
    unsafe { WaitNamedPipeW(PCWSTR(path.as_ptr()), PIPE_WAIT_MS) }.as_bool()
}

fn sleep_or_stop(shared: &Shared, duration: Duration) {
    let mut remaining = duration;
    while remaining > Duration::ZERO && !shared.stop.load(Ordering::Acquire) {
        let step = remaining.min(Duration::from_millis(25));
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
}

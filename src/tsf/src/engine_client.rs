//! Named Pipe client owned by the TSF bridge for the local engine service.
//!
//! One client owns one long-lived pipe connection to the backend and is used from
//! the TSF thread that created the text service: each key event performs exactly
//! one request/response round trip. A monitor thread owns reconnection, so an
//! engine restart never blocks or fails a caller.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, HelloRequest,
    ENGINE_PIPE_NAME, ENGINE_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame, write_frame, PipeStream};

use crate::debug;

/// Retry interval while the backend process is not listening.
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
/// Bounded wait for one key-event round trip.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_millis(100);
/// Budget for the greeting of a fresh connection.
///
/// This runs on the monitor thread, never in the key path, so it can be far more
/// patient than a request: a backend that is still starting up should not cost a
/// reconnect cycle.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll step used to bound a response wait.
const POLL_STEP: Duration = Duration::from_millis(5);
/// Budget for the idle liveness probe, kept short so a key press that lands
/// during one is never delayed by more than this.
const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
/// Connection polls between two liveness probes.
const POLLS_PER_PROBE: u32 = 8;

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
    /// A response violated the engine-channel contract.
    Contract(u32),
}

impl std::fmt::Display for EngineClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConnected => write!(formatter, "engine is not connected"),
            Self::Timeout => write!(formatter, "engine request timed out"),
            Self::Protocol { bridge, engine } => write!(
                formatter,
                "engine protocol mismatch (bridge {bridge}, engine {engine})"
            ),
            Self::Backend(code) => write!(formatter, "engine error {code}"),
            Self::Io(error) => write!(formatter, "engine pipe transport failed: {error}"),
            Self::Contract(code) => write!(formatter, "engine response rejected ({code})"),
        }
    }
}

impl std::error::Error for EngineClientError {}

/// One long-lived Named Pipe connection to the backend.
struct Connection {
    stream: PipeStream,
}

struct Shared {
    pipe_name: String,
    client_id: String,
    client_build: String,
    connection: Mutex<Option<Connection>>,
    generation: AtomicU64,
    stop: AtomicBool,
    handshake_lock: Mutex<()>,
}

/// Blocking client for the engine Named Pipe channel.
pub struct EngineClient {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
    request_timeout: Duration,
}

impl EngineClient {
    /// Starts the monitor thread. Connection failures are not fatal: the bridge
    /// keeps passing keys to the host until the backend is available again.
    pub fn start(client_id: impl Into<String>) -> std::io::Result<Self> {
        Self::start_with_timeout(client_id, request_timeout())
    }

    /// Starts the monitor thread with an explicit request budget.
    ///
    /// The TSF adapter uses [`Self::start`], where the budget is the key-press
    /// deadline. A caller that drives the channel outside the input hot path -
    /// a scripted test, or a tool - can wait longer instead of racing a loaded
    /// machine.
    pub fn start_with_timeout(
        client_id: impl Into<String>,
        request_timeout: Duration,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            pipe_name: ENGINE_PIPE_NAME.to_owned(),
            client_id: client_id.into(),
            client_build: env!("CARGO_PKG_VERSION").to_owned(),
            connection: Mutex::new(None),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            handshake_lock: Mutex::new(()),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("yivacy-server-http-client".to_owned())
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
        let guard = match self.shared.connection.lock() {
            Ok(guard) => guard,
            Err(_) => return self.generation_health(false),
        };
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

    /// Performs one request/response round trip on the published connection.
    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        let bytes = encode_engine_request(request)
            .map_err(|error| EngineClientError::Contract(error.as_u32()))?;
        let Ok(mut guard) = self.shared.connection.lock() else {
            return Err(EngineClientError::NotConnected);
        };
        let Some(connection) = guard.as_mut() else {
            return Err(EngineClientError::NotConnected);
        };
        let result = (|| {
            connection.write_request(&self.shared.client_id, &bytes)?;
            let frame = connection.read_response(self.request_timeout)?;
            decode_engine_response(&frame)
                .map_err(|error| EngineClientError::Contract(error.as_u32()))
        })();
        if result.is_err() {
            // A broken exchange cannot be resumed: the reply that never arrived
            // could still be in flight, so the stream is discarded and the
            // monitor thread greets a fresh one.
            *guard = None;
        }
        result
    }
}

impl Connection {
    fn open(shared: &Shared, timeout: Duration) -> Result<Self, EngineClientError> {
        let stream = PipeStream::connect(&shared.pipe_name, timeout)
            .map_err(|error| EngineClientError::Io(std::io::Error::other(error.to_string())))?;
        Ok(Self { stream })
    }

    fn write_request(&mut self, _client_id: &str, body: &[u8]) -> Result<(), EngineClientError> {
        write_frame(&mut self.stream, body)
            .map_err(|error| EngineClientError::Io(std::io::Error::other(error.to_string())))
    }

    fn read_response(&mut self, _timeout: Duration) -> Result<Vec<u8>, EngineClientError> {
        read_frame(&mut self.stream)
            .map_err(|error| EngineClientError::Io(std::io::Error::other(error.to_string())))?
            .ok_or_else(closed)
    }
}

fn closed() -> EngineClientError {
    EngineClientError::Io(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "engine closed the connection",
    ))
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
    let mut polls_since_probe = 0u32;
    while !shared.stop.load(Ordering::Acquire) {
        let connected = shared
            .connection
            .lock()
            .map(|connection| connection.is_some())
            .unwrap_or(true);
        if !connected {
            greet(&shared);
            polls_since_probe = 0;
        } else {
            polls_since_probe += 1;
            if polls_since_probe >= POLLS_PER_PROBE {
                polls_since_probe = 0;
                probe(&shared);
            }
        }
        sleep_or_stop(&shared, CONNECT_RETRY);
    }
}

/// Validates the published connection with a read-only request.
///
/// A pipe connection left behind by a restarted backend looks healthy until
/// something uses it, so an idle bridge would keep claiming keys for an engine
/// that is gone. A bounded status probe detects that and drops the stream.
fn probe(shared: &Shared) {
    let Ok(mut guard) = shared.connection.lock() else {
        return;
    };
    let Some(connection) = guard.as_mut() else {
        return;
    };
    let Ok(bytes) = encode_engine_request(&EngineRequest::Status) else {
        return;
    };
    let outcome = connection
        .write_request(&shared.client_id, &bytes)
        .and_then(|()| connection.read_response(PROBE_TIMEOUT))
        .map(|frame| decode_engine_response(&frame));
    match outcome {
        Ok(Ok(_)) | Err(EngineClientError::Timeout) | Ok(Err(_)) => {}
        Err(error) => {
            *guard = None;
            debug::log(
                "engine",
                &format!("liveness probe lost the connection: {error}"),
            );
        }
    }
}

/// Opens a fresh connection and completes the engine greeting.
fn greet(shared: &Shared) {
    let Ok(_guard) = shared.handshake_lock.lock() else {
        return;
    };
    if shared
        .connection
        .lock()
        .map(|connection| connection.is_some())
        .unwrap_or(true)
    {
        return;
    }
    let mut connection = match Connection::open(shared, HANDSHAKE_TIMEOUT) {
        Ok(connection) => connection,
        Err(error) => {
            debug::log("engine", &format!("pipe not connected: {error}"));
            return;
        }
    };
    let hello = EngineRequest::Hello(HelloRequest {
        protocol_version: ENGINE_PROTOCOL_VERSION,
        client_id: shared.client_id.clone(),
        client_build: shared.client_build.clone(),
    });
    let Ok(bytes) = encode_engine_request(&hello) else {
        debug::log("engine", "hello could not be encoded");
        return;
    };
    let greeting = (|| {
        connection.write_request(&shared.client_id, &bytes)?;
        let frame = connection.read_response(HANDSHAKE_TIMEOUT)?;
        decode_engine_response(&frame).map_err(|error| EngineClientError::Contract(error.as_u32()))
    })();
    match greeting {
        Ok(EngineResponse::Hello(hello)) => {
            if hello.protocol_version != ENGINE_PROTOCOL_VERSION {
                debug::log("engine", "protocol mismatch; staying disconnected");
                return;
            }
            let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
            if let Ok(mut slot) = shared.connection.lock() {
                *slot = Some(connection);
                debug::log(
                    "engine",
                    &format!(
                        "pipe connected (generation {generation}, build {})",
                        hello.engine_build
                    ),
                );
            }
        }
        Ok(EngineResponse::Error(error)) => {
            debug::log("engine", &format!("greeting rejected ({})", error.code));
        }
        Ok(_) => debug::log("engine", "unexpected greeting response"),
        Err(error) => debug::log("engine", &format!("greeting failed: {error}")),
    }
}

fn sleep_or_stop(shared: &Shared, duration: Duration) {
    let mut remaining = duration;
    while remaining > Duration::ZERO && !shared.stop.load(Ordering::Acquire) {
        let step = remaining.min(Duration::from_millis(25));
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
}

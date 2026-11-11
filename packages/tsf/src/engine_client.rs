//! Named Pipe client owned by the TSF bridge for the local engine service.
//!
//! The TSF thread uses a long-lived main connection for session and key requests.
//! Candidate queries and liveness probes use separate connections. A monitor
//! reconnects the main channel while foreground exchanges keep their deadlines.

use parking_lot::{Condvar, Mutex as ConnectionMutex, MutexGuard};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    error_code, CandidatePageResponse, CandidateUpdateKind, EngineRequest, EngineResponse,
    ENGINE_PIPE_NAME,
};
use yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
use yivacy_winpipe::{engine as engine_transport, PipeError, PipeStream};

use crate::debug;

/// Retry interval while the backend process is not listening.
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
/// Default bounded wait for one engine request.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Synchronous budget for one key decision on the host input callback.
///
/// A key decision can legitimately wait for a candidate refresh (space,
/// punctuation, or navigation while composing), so this must cover a whole
/// candidate query rather than one pipe round trip. It still stays far below
/// the request budget: a late decision degrades to host passthrough.
pub const KEY_ROUTE_TIMEOUT: Duration = Duration::from_secs(1);
/// Budget for the greeting of a fresh connection.
///
/// This runs on the monitor thread, never in the key path, so it can be more
/// patient than a request while the backend is starting up.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// Budget for the idle liveness probe.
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
    generation: u64,
}

struct Shared {
    pipe_name: String,
    client_id: String,
    connection: ConnectionMutex<Option<Connection>>,
    probe_connection: ConnectionMutex<Option<Connection>>,
    query_connection: ConnectionMutex<Option<Connection>>,
    connection_changed: Condvar,
    /// Lets health checks return promptly even while a request or probe owns the pipe.
    connected: AtomicBool,
    generation: AtomicU64,
    stop: AtomicBool,
    /// A clone of the active stream lets Drop cancel an in-flight monitor operation.
    active_stream: Mutex<Option<PipeStream>>,
    query_stream: Mutex<Option<PipeStream>>,
    probe_stream: Mutex<Option<PipeStream>>,
    connection_waker: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    fn is_connected_to(&self, generation: u64) -> bool {
        self.connected.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
    }

    fn cancel_query(&self) {
        if let Some(stream) = self.query_stream.lock().expect("query stream").take() {
            stream.shutdown();
        }
    }
}

/// Blocking client for the engine Named Pipe channel.
pub struct EngineClient {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
    request_timeout: Duration,
}

/// Cloneable request handle for candidate refresh worker threads.
#[derive(Clone)]
pub struct EngineRequestHandle {
    shared: Arc<Shared>,
    generation: u64,
    request_timeout: Duration,
}

impl EngineClient {
    /// Starts the monitor thread. Connection failures are not fatal: the bridge
    /// keeps passing keys to the host until the backend is available again.
    pub fn start(client_id: impl Into<String>) -> std::io::Result<Self> {
        Self::start_on_pipe(client_id, request_timeout(), ENGINE_PIPE_NAME.to_owned())
    }

    fn start_on_pipe(
        client_id: impl Into<String>,
        request_timeout: Duration,
        pipe_name: String,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            pipe_name,
            client_id: client_id.into(),
            connection: ConnectionMutex::new(None),
            probe_connection: ConnectionMutex::new(None),
            query_connection: ConnectionMutex::new(None),
            connection_changed: Condvar::new(),
            connected: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            active_stream: Mutex::new(None),
            query_stream: Mutex::new(None),
            probe_stream: Mutex::new(None),
            connection_waker: Mutex::new(None),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new().spawn(move || monitor(worker_shared))?;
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

    pub fn set_connection_waker(&self, wake: impl Fn() + Send + Sync + 'static) {
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        *self
            .shared
            .connection_waker
            .lock()
            .expect("connection waker lock") = Some(Arc::clone(&wake));
        if self.health().connected {
            wake();
        }
    }

    /// Returns the current connection health without waiting for pipe I/O.
    pub fn health(&self) -> EngineHealth {
        EngineHealth {
            connected: self.shared.connected.load(Ordering::Acquire),
            generation: self.shared.generation.load(Ordering::Acquire),
        }
    }

    /// Waits until a greeted connection is published or the deadline passes.
    pub fn wait_connected(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let Some(mut slot) = self.shared.connection.try_lock_until(deadline) else {
            return self.health().connected;
        };
        while !self.health().connected && !self.shared.stop.load(Ordering::Acquire) {
            if self
                .shared
                .connection_changed
                .wait_until(&mut slot, deadline)
                .timed_out()
            {
                break;
            }
        }
        self.health().connected
    }

    /// Performs one request/response round trip on the published connection.
    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        self.request_until(request, Instant::now() + self.request_timeout)
    }

    /// Performs a key decision within the foreground callback budget.
    pub fn route_key(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        self.request_until(request, Instant::now() + KEY_ROUTE_TIMEOUT)
    }

    /// Binds background candidate queries to the current engine connection.
    pub fn request_handle(&self) -> EngineRequestHandle {
        EngineRequestHandle {
            shared: Arc::clone(&self.shared),
            generation: self.shared.generation.load(Ordering::Acquire),
            request_timeout: self.request_timeout,
        }
    }

    pub fn cancel_query(&self) {
        self.shared.cancel_query();
    }

    /// Performs a request within the caller's absolute deadline.
    pub fn request_until(
        &self,
        request: &EngineRequest,
        deadline: Instant,
    ) -> Result<EngineResponse, EngineClientError> {
        request_shared(&self.shared, request, deadline)
    }
}

impl EngineRequestHandle {
    pub fn query_candidates_with_preview(
        &self,
        refresh_id: u64,
        mut preview: impl FnMut(yivacy_ipc::engine::SessionView),
    ) -> Result<EngineResponse, EngineClientError> {
        let generation = self.generation;
        if !self.shared.is_connected_to(generation) {
            return Err(EngineClientError::NotConnected);
        }
        let request = EngineRequest::QueryCandidates {
            client_id: self.shared.client_id.clone(),
            refresh_id,
        };
        let deadline = Instant::now() + self.request_timeout;
        let mut slot = lock_until(&self.shared.query_connection, deadline)?;
        if !self.shared.is_connected_to(generation) {
            return Err(EngineClientError::NotConnected);
        }
        let connection = Connection::for_generation(&mut slot, &self.shared, generation, deadline)?;
        {
            let mut active = self.shared.query_stream.lock().expect("query stream");
            if !self.shared.is_connected_to(generation) {
                return Err(EngineClientError::NotConnected);
            }
            *active = Some(connection.stream.clone());
        }
        let result = connection
            .round_trip_engine_with_preview(&request, deadline, |view| {
                if self.shared.is_connected_to(generation) {
                    preview(view);
                }
            })
            .and_then(|response| validate_response(&request, response));
        self.shared
            .query_stream
            .lock()
            .expect("query stream")
            .take();
        if result.is_err() || !self.shared.is_connected_to(generation) {
            if let Some(connection) = slot.take() {
                connection.stream.shutdown();
            }
            return result.and(Err(EngineClientError::NotConnected));
        }
        result
    }

    /// Performs one bounded request on the shared main engine connection.
    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        let deadline = Instant::now() + self.request_timeout;
        request_shared(&self.shared, request, deadline)
    }
}

fn request_shared(
    shared: &Shared,
    request: &EngineRequest,
    deadline: Instant,
) -> Result<EngineResponse, EngineClientError> {
    let mut guard = lock_connection_until(shared, deadline)?;
    let Some(connection) = guard.as_mut() else {
        return Err(EngineClientError::NotConnected);
    };

    let result = connection
        .round_trip_engine(request, deadline)
        .and_then(|response| validate_response(request, response));
    match result {
        Ok(EngineResponse::Error(error)) if error.code == error_code::HELLO_REQUIRED => {
            disconnect(shared, &mut guard);
            Err(EngineClientError::Backend(error.code))
        }
        Ok(response) => Ok(response),
        Err(error) => {
            // A failed exchange cannot be resumed: a late reply could
            // otherwise be mistaken for the answer to the next request.
            disconnect(shared, &mut guard);
            Err(error)
        }
    }
}

impl Connection {
    fn open(
        shared: &Shared,
        timeout: Duration,
        generation: u64,
    ) -> Result<Self, EngineClientError> {
        let stream = PipeStream::connect(&shared.pipe_name, timeout).map_err(map_pipe_error)?;
        Ok(Self { stream, generation })
    }

    /// Auxiliary pipes are reusable only while their greeted main connection is current.
    fn for_generation<'a>(
        slot: &'a mut Option<Self>,
        shared: &Shared,
        generation: u64,
        deadline: Instant,
    ) -> Result<&'a mut Self, EngineClientError> {
        if let Some(previous) = slot.take_if(|connection| connection.generation != generation) {
            previous.stream.shutdown();
        }
        if slot.is_none() {
            *slot = Some(Self::open(shared, remaining(deadline)?, generation)?);
        }
        Ok(slot.as_mut().expect("connection opened"))
    }

    fn round_trip_engine(
        &mut self,
        request: &EngineRequest,
        deadline: Instant,
    ) -> Result<EngineResponse, EngineClientError> {
        let mut first_batch = Vec::new();
        let mut response = self.round_trip_engine_with_preview(request, deadline, |view| {
            first_batch = view.candidates;
        })?;
        merge_query_preview(&mut response, &mut first_batch)?;
        Ok(response)
    }

    fn round_trip_engine_with_preview(
        &mut self,
        request: &EngineRequest,
        deadline: Instant,
        mut preview: impl FnMut(yivacy_ipc::engine::SessionView),
    ) -> Result<EngineResponse, EngineClientError> {
        engine_transport::write_request(&mut self.stream, request, deadline)
            .map_err(map_exchange_error)?;
        let mut paged_candidates = Vec::new();
        let mut preview_sent = false;
        loop {
            let response = engine_transport::read_response(&mut self.stream, deadline)
                .map_err(map_exchange_error)?;
            match response {
                EngineResponse::CandidatePreview(update) => {
                    if preview_sent
                        || !paged_candidates.is_empty()
                        || update.view.candidate_update != CandidateUpdateKind::Replace
                    {
                        return Err(invalid_engine_response());
                    }
                    preview_sent = true;
                    preview(update.view);
                }
                EngineResponse::CandidatePage(CandidatePageResponse { candidates: page }) => {
                    paged_candidates.extend(page);
                }
                EngineResponse::Error(_) if preview_sent || !paged_candidates.is_empty() => {
                    return Err(invalid_engine_response());
                }
                mut response if preview_sent || !paged_candidates.is_empty() => {
                    let view =
                        response_view_mut(&mut response).ok_or_else(invalid_engine_response)?;
                    let expected = if preview_sent {
                        CandidateUpdateKind::Append
                    } else {
                        CandidateUpdateKind::Replace
                    };
                    if view.candidate_update != expected {
                        return Err(invalid_engine_response());
                    }
                    let tail = &mut view.candidates;
                    if tail.len() > CANDIDATES_PER_TRANSFER_PAGE {
                        return Err(invalid_engine_response());
                    }
                    paged_candidates.append(tail);
                    *tail = paged_candidates;
                    return Ok(response);
                }
                EngineResponse::Update(update)
                    if update.view.candidate_update == CandidateUpdateKind::Append =>
                {
                    return Err(invalid_engine_response());
                }
                response => return Ok(response),
            }
        }
    }
}

fn invalid_engine_response() -> EngineClientError {
    EngineClientError::Contract(yivacy_ipc::ProtocolErrorCode::InvalidEngineMessage.as_u32())
}

fn response_view_mut(
    response: &mut EngineResponse,
) -> Option<&mut yivacy_ipc::engine::SessionView> {
    match response {
        EngineResponse::Update(update) | EngineResponse::CandidatePreview(update) => {
            Some(&mut update.view)
        }
        EngineResponse::KeyDecision(decision) => decision.view.as_mut(),
        _ => None,
    }
}

fn merge_query_preview(
    response: &mut EngineResponse,
    first_batch: &mut Vec<yivacy_ipc::CandidateItem>,
) -> Result<(), EngineClientError> {
    let Some(view) = response_view_mut(response) else {
        return if first_batch.is_empty() {
            Ok(())
        } else {
            Err(invalid_engine_response())
        };
    };
    if view.candidate_update == CandidateUpdateKind::Append {
        first_batch.append(&mut view.candidates);
        view.candidates = std::mem::take(first_batch);
        view.candidate_update = CandidateUpdateKind::Replace;
    } else if !first_batch.is_empty() {
        return Err(invalid_engine_response());
    }
    Ok(())
}

fn lock_until<'a, T>(
    mutex: &'a ConnectionMutex<T>,
    deadline: Instant,
) -> Result<MutexGuard<'a, T>, EngineClientError> {
    mutex
        .try_lock_until(deadline)
        .ok_or(EngineClientError::Timeout)
}

fn lock_connection_until<'a>(
    shared: &'a Shared,
    deadline: Instant,
) -> Result<MutexGuard<'a, Option<Connection>>, EngineClientError> {
    lock_until(&shared.connection, deadline)
}

fn remaining(deadline: Instant) -> Result<Duration, EngineClientError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(EngineClientError::Timeout)
    } else {
        Ok(remaining)
    }
}

fn map_pipe_error(error: PipeError) -> EngineClientError {
    match error {
        PipeError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            EngineClientError::Timeout
        }
        PipeError::Io(error) => EngineClientError::Io(error),
        error => EngineClientError::Io(std::io::Error::other(error.to_string())),
    }
}

fn map_exchange_error(error: engine_transport::ExchangeError) -> EngineClientError {
    match error {
        engine_transport::ExchangeError::Encode(code)
        | engine_transport::ExchangeError::Decode(code) => {
            EngineClientError::Contract(code.as_u32())
        }
        engine_transport::ExchangeError::Read(error)
        | engine_transport::ExchangeError::Write(error) => map_pipe_error(error),
        engine_transport::ExchangeError::Disconnected => closed(),
        engine_transport::ExchangeError::Rejected(code) => EngineClientError::Backend(code),
        engine_transport::ExchangeError::UnexpectedGreeting => invalid_engine_response(),
    }
}

fn closed() -> EngineClientError {
    EngineClientError::Io(std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "engine closed the connection",
    ))
}

fn validate_response(
    request: &EngineRequest,
    response: EngineResponse,
) -> Result<EngineResponse, EngineClientError> {
    if matches!(&response, EngineResponse::Error(_)) {
        return Ok(response);
    }
    let valid = matches!(
        (request, &response),
        (EngineRequest::Hello(_), EngineResponse::Hello(_))
            | (EngineRequest::Attach(_), EngineResponse::Update(_))
            | (EngineRequest::Input(_), EngineResponse::Update(_))
            | (EngineRequest::Edit(_), EngineResponse::Update(_))
            | (
                EngineRequest::RefreshCandidates { .. },
                EngineResponse::Update(_)
            )
            | (
                EngineRequest::QueryCandidates { .. },
                EngineResponse::Update(_)
            )
            | (
                EngineRequest::Detach | EngineRequest::ResetKeyState,
                EngineResponse::Ack
            )
            | (EngineRequest::Status, EngineResponse::Status(_))
            | (
                EngineRequest::RouteKeyEvent(_),
                EngineResponse::KeyDecision(_)
            )
            | (EngineRequest::Shutdown, EngineResponse::Shutdown)
    );
    if valid {
        Ok(response)
    } else {
        Err(EngineClientError::Contract(
            yivacy_ipc::ProtocolErrorCode::InvalidEngineMessage.as_u32(),
        ))
    }
}

fn set_active_stream(shared: &Shared, stream: Option<PipeStream>) {
    if let Ok(mut active) = shared.active_stream.lock() {
        *active = stream;
    }
}

fn disconnect(shared: &Shared, slot: &mut Option<Connection>) {
    shared.connected.store(false, Ordering::Release);
    shared.cancel_query();
    if let Some(connection) = slot.take() {
        connection.stream.shutdown();
    }
    set_active_stream(shared, None);
}

fn lock_connection(shared: &Shared) -> MutexGuard<'_, Option<Connection>> {
    shared.connection.lock()
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.cancel_query();
        self.shared.connection_changed.notify_all();
        if let Some(worker) = self.worker.as_ref() {
            worker.thread().unpark();
        }
        if let Ok(probe) = self.shared.probe_stream.lock() {
            if let Some(stream) = probe.as_ref() {
                stream.shutdown();
            }
        }
        if let Ok(active) = self.shared.active_stream.lock() {
            if let Some(stream) = active.as_ref() {
                stream.shutdown();
            }
        }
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
        if !shared.connected.load(Ordering::Acquire) {
            greet(&shared);
            polls_since_probe = 0;
        } else {
            polls_since_probe += 1;
            if polls_since_probe >= POLLS_PER_PROBE {
                polls_since_probe = 0;
                probe(&shared);
            }
        }
        sleep_or_stop(CONNECT_RETRY);
    }
}

/// Validates the published connection with a read-only request.
///
/// A pipe connection left behind by a restarted backend looks healthy until
/// something uses it, so an idle bridge would keep claiming keys for an engine
/// that is gone. A bounded status probe detects that and drops the stream.
fn probe(shared: &Shared) {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let Some(mut slot) = shared.probe_connection.try_lock() else {
        return;
    };
    let generation = shared.generation.load(Ordering::Acquire);
    let outcome = (|| {
        let connection = Connection::for_generation(&mut slot, shared, generation, deadline)?;
        *shared.probe_stream.lock().expect("probe stream") = Some(connection.stream.clone());
        engine_transport::exchange(
            &mut connection.stream,
            &EngineRequest::Probe {
                client_id: shared.client_id.clone(),
            },
            deadline,
        )
        .map_err(map_exchange_error)
    })();
    if !matches!(outcome, Ok(EngineResponse::Ack)) {
        if let Some(connection) = slot.take() {
            connection.stream.shutdown();
        }
        shared.probe_stream.lock().expect("probe stream").take();
        shared.connected.store(false, Ordering::Release);
        if let Ok(active) = shared.active_stream.lock() {
            if let Some(stream) = active.as_ref() {
                stream.shutdown();
            }
        }
        debug::log("engine", "liveness probe lost the main client");
    }
}

/// Opens a fresh connection and completes the engine greeting.
fn greet(shared: &Shared) {
    if shared.stop.load(Ordering::Acquire) {
        return;
    }
    let mut slot = lock_connection(shared);
    if !shared.connected.load(Ordering::Acquire) {
        disconnect(shared, &mut slot);
    }
    let already_connected = slot.is_some();
    drop(slot);
    if already_connected {
        return;
    }
    let generation = shared.generation.load(Ordering::Acquire) + 1;
    let mut connection = match Connection::open(shared, CONNECT_RETRY, generation) {
        Ok(connection) => connection,
        Err(error) => {
            debug::log("engine", &format!("pipe not connected: {error}"));
            return;
        }
    };
    set_active_stream(shared, Some(connection.stream.clone()));
    if shared.stop.load(Ordering::Acquire) {
        connection.stream.shutdown();
        set_active_stream(shared, None);
        return;
    }
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let greeting = engine_transport::handshake(&mut connection.stream, &shared.client_id, deadline)
        .map_err(map_exchange_error);
    match greeting {
        Ok(_) => {
            if shared.stop.load(Ordering::Acquire) {
                connection.stream.shutdown();
                set_active_stream(shared, None);
                return;
            }
            let mut slot = lock_connection(shared);
            if slot.is_some() || shared.stop.load(Ordering::Acquire) {
                connection.stream.shutdown();
                set_active_stream(shared, None);
                return;
            }
            set_active_stream(shared, Some(connection.stream.clone()));
            shared.generation.store(generation, Ordering::Release);
            *slot = Some(connection);
            shared.connected.store(true, Ordering::Release);
            shared.connection_changed.notify_all();
            drop(slot);
            let wake = shared
                .connection_waker
                .lock()
                .ok()
                .and_then(|slot| slot.clone());
            if let Some(wake) = wake {
                wake();
            }
            debug::log(
                "engine",
                &format!("pipe connected (generation {generation})"),
            );
        }
        Err(error) => {
            connection.stream.shutdown();
            set_active_stream(shared, None);
            debug::log("engine", &format!("greeting failed: {error}"));
        }
    }
}

fn sleep_or_stop(duration: Duration) {
    thread::park_timeout(duration);
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine_client);
}

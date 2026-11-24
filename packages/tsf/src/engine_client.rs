//! Named Pipe client owned by the TSF bridge for the local engine service.
//!
//! The TSF thread uses a long-lived main connection for session and key requests.
//! Candidate queries use a separate connection bound to the main connection's
//! generation. A monitor thread reconnects on demand when disconnected; every
//! request blocks until its reply or a transport error.

#[cfg(test)]
use parking_lot::Condvar;
use parking_lot::Mutex as ConnectionMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    error_code, CandidateUpdateKind, EngineRequest, EngineResponse, SessionView, ENGINE_PIPE_NAME,
};
use yivacy_winpipe::{engine as engine_transport, PipeError, PipeStream};

use crate::debug;

/// Retry interval while the backend process is not listening.
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
/// Effectively unbounded exchange budget: the pipe transport caps one wait at
/// `u32::MAX - 1` ms, so requests keep waiting for their reply instead of
/// giving up, as weasel and qingjian do.
const REQUEST_WAIT: Duration = Duration::from_millis(u32::MAX as u64 - 1);
/// Budget for the greeting of a fresh connection.
///
/// This runs on the monitor thread, never in the key path, so it can be more
/// patient than a request while the backend is starting up.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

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
    /// The transport wait expired before the backend answered.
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
    query_connection: ConnectionMutex<Option<Connection>>,
    #[cfg(test)]
    connection_changed: Condvar,
    /// Lets health checks return promptly even while a request owns the pipe.
    connected: AtomicBool,
    generation: AtomicU64,
    stop: AtomicBool,
    /// A clone of the active stream lets Drop or check_connected inspect/cancel it.
    active_stream: Mutex<Option<PipeStream>>,
    query_stream: Mutex<Option<PipeStream>>,
    worker_thread: Mutex<Option<thread::Thread>>,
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

    fn unpark_monitor(&self) {
        if let Ok(slot) = self.worker_thread.lock() {
            if let Some(thread) = slot.as_ref() {
                thread.unpark();
            }
        }
    }

    fn notify_connection_changed(&self) {
        #[cfg(test)]
        self.connection_changed.notify_all();
    }
}

/// Blocking client for the engine Named Pipe channel.
pub struct EngineClient {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

/// Cloneable request handle for candidate refresh worker threads.
#[derive(Clone)]
pub struct EngineRequestHandle {
    shared: Arc<Shared>,
    generation: u64,
}

impl EngineClient {
    /// Starts the monitor thread. Connection failures are not fatal: the bridge
    /// keeps passing keys to the host until the backend is available again.
    pub fn start(client_id: impl Into<String>) -> std::io::Result<Self> {
        Self::start_on_pipe(client_id, ENGINE_PIPE_NAME.to_owned())
    }

    fn start_on_pipe(client_id: impl Into<String>, pipe_name: String) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            pipe_name,
            client_id: client_id.into(),
            connection: ConnectionMutex::new(None),
            query_connection: ConnectionMutex::new(None),
            #[cfg(test)]
            connection_changed: Condvar::new(),
            connected: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            active_stream: Mutex::new(None),
            query_stream: Mutex::new(None),
            worker_thread: Mutex::new(None),
            connection_waker: Mutex::new(None),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new().spawn(move || monitor(worker_shared))?;
        *shared.worker_thread.lock().expect("worker thread") = Some(worker.thread().clone());
        Ok(Self {
            shared,
            worker: Some(worker),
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

    /// Checks whether the published pipe handle is still alive on the OS kernel
    /// side and triggers reconnection immediately if the backend exited.
    pub fn check_connected(&self) -> bool {
        if !self.shared.connected.load(Ordering::Acquire) {
            return false;
        }
        let connected = self
            .shared
            .active_stream
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(PipeStream::is_connected))
            .unwrap_or(false);
        if !connected {
            self.shared.connected.store(false, Ordering::Release);
            self.shared.cancel_query();
            shutdown_slot(&self.shared.active_stream);
            self.shared.unpark_monitor();
            debug::log("engine", "pipe disconnected on health check");
        }
        connected
    }

    /// Waits until a greeted connection is published or the deadline passes.
    #[cfg(test)]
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
    ///
    /// The call blocks until the reply arrives; only a transport error ends it
    /// early.
    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        request_shared(&self.shared, request)
    }

    /// Binds background candidate queries to the current engine connection.
    pub fn request_handle(&self) -> EngineRequestHandle {
        EngineRequestHandle {
            shared: Arc::clone(&self.shared),
            generation: self.shared.generation.load(Ordering::Acquire),
        }
    }

    pub fn cancel_query(&self) {
        self.shared.cancel_query();
    }
}

impl EngineRequestHandle {
    pub fn query_candidates_with_preview(
        &self,
        refresh_id: u64,
        mut preview: impl FnMut(SessionView),
    ) -> Result<EngineResponse, EngineClientError> {
        let generation = self.generation;
        if !self.shared.is_connected_to(generation) {
            return Err(EngineClientError::NotConnected);
        }
        let request = EngineRequest::QueryCandidates {
            client_id: self.shared.client_id.clone(),
            refresh_id,
        };
        let mut slot = self.shared.query_connection.lock();
        if !self.shared.is_connected_to(generation) {
            return Err(EngineClientError::NotConnected);
        }
        let connection =
            Connection::for_generation(&mut slot, &self.shared, generation, REQUEST_WAIT)?;
        {
            let mut active = self.shared.query_stream.lock().expect("query stream");
            if !self.shared.is_connected_to(generation) {
                return Err(EngineClientError::NotConnected);
            }
            *active = Some(connection.stream.clone());
        }
        let mut on_preview = |view| {
            if self.shared.is_connected_to(generation) {
                preview(view);
            }
        };
        let result = connection
            .round_trip_engine(
                &request,
                Instant::now() + REQUEST_WAIT,
                Some(&mut on_preview),
            )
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
}

fn request_shared(
    shared: &Shared,
    request: &EngineRequest,
) -> Result<EngineResponse, EngineClientError> {
    let mut guard = shared.connection.lock();
    let Some(connection) = guard.as_mut() else {
        return Err(EngineClientError::NotConnected);
    };

    let result = connection
        .round_trip_engine(request, Instant::now() + REQUEST_WAIT, None)
        .and_then(|response| validate_response(request, response));
    match result {
        Ok(EngineResponse::Error { code }) if code == error_code::HELLO_REQUIRED => {
            disconnect(shared, &mut guard);
            Err(EngineClientError::Backend(code))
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
        connect_timeout: Duration,
    ) -> Result<&'a mut Self, EngineClientError> {
        if let Some(previous) = slot.take_if(|connection| connection.generation != generation) {
            previous.stream.shutdown();
        }
        if slot.is_none() {
            *slot = Some(Self::open(shared, connect_timeout, generation)?);
        }
        Ok(slot.as_mut().expect("connection opened"))
    }

    fn round_trip_engine(
        &mut self,
        request: &EngineRequest,
        deadline: Instant,
        mut on_preview: Option<&mut dyn FnMut(SessionView)>,
    ) -> Result<EngineResponse, EngineClientError> {
        engine_transport::write_request(&mut self.stream, request, deadline)
            .map_err(map_exchange_error)?;
        let mut preview_sent = false;
        loop {
            let response = engine_transport::read_response(&mut self.stream, deadline)
                .map_err(map_exchange_error)?;
            match response {
                EngineResponse::CandidatePreview(view) => {
                    let Some(preview) = on_preview.as_deref_mut() else {
                        return Err(invalid_engine_response());
                    };
                    if preview_sent || view.candidate_update != CandidateUpdateKind::Replace {
                        return Err(invalid_engine_response());
                    }
                    preview_sent = true;
                    preview(view);
                }
                EngineResponse::Error { .. } if preview_sent => {
                    return Err(invalid_engine_response());
                }
                EngineResponse::Update(ref view) if preview_sent => {
                    if view.candidate_update != CandidateUpdateKind::Append {
                        return Err(invalid_engine_response());
                    }
                    return Ok(response);
                }
                _ if preview_sent => return Err(invalid_engine_response()),
                EngineResponse::Update(ref view)
                    if view.candidate_update == CandidateUpdateKind::Append =>
                {
                    return Err(invalid_engine_response());
                }
                response => return Ok(response),
            }
        }
    }
}

fn invalid_engine_response() -> EngineClientError {
    EngineClientError::Contract(yivacy_ipc::ProtocolErrorCode::InvalidPayload.as_u32())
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
        engine_transport::ExchangeError::Connect(error)
        | engine_transport::ExchangeError::Read(error)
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
    if matches!(&response, EngineResponse::Error { .. }) {
        return Ok(response);
    }
    let valid = matches!(
        (request, &response),
        (EngineRequest::Hello { .. }, EngineResponse::Ack)
            | (EngineRequest::Attach, EngineResponse::Update(_))
            | (EngineRequest::Cancel, EngineResponse::Update(_))
            | (
                EngineRequest::CommitCandidate { .. },
                EngineResponse::Update(_)
            )
            | (
                EngineRequest::QueryCandidates { .. },
                EngineResponse::Update(_)
            )
            | (EngineRequest::Detach, EngineResponse::Ack)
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
            yivacy_ipc::ProtocolErrorCode::InvalidPayload.as_u32(),
        ))
    }
}

fn set_active_stream(shared: &Shared, stream: Option<PipeStream>) {
    if let Ok(mut active) = shared.active_stream.lock() {
        *active = stream;
    }
}

/// Shuts down the stream currently published in one auxiliary slot.
fn shutdown_slot(slot: &Mutex<Option<PipeStream>>) {
    if let Ok(slot) = slot.lock() {
        if let Some(stream) = slot.as_ref() {
            stream.shutdown();
        }
    }
}

fn disconnect(shared: &Shared, slot: &mut Option<Connection>) {
    shared.connected.store(false, Ordering::Release);
    shared.cancel_query();
    if let Some(connection) = slot.take() {
        connection.stream.shutdown();
    }
    set_active_stream(shared, None);
    shared.unpark_monitor();
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.cancel_query();
        self.shared.notify_connection_changed();
        if let Some(worker) = self.worker.as_ref() {
            worker.thread().unpark();
        }
        shutdown_slot(&self.shared.active_stream);
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

fn monitor(shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Acquire) {
        if !shared.connected.load(Ordering::Acquire) {
            greet(&shared);
            if !shared.connected.load(Ordering::Acquire) && !shared.stop.load(Ordering::Acquire) {
                thread::park_timeout(CONNECT_RETRY);
            }
        } else {
            thread::park();
        }
    }
}

/// Opens a fresh connection and completes the engine greeting.
fn greet(shared: &Shared) {
    if shared.stop.load(Ordering::Acquire) {
        return;
    }
    {
        let mut slot = shared.connection.lock();
        if !shared.connected.load(Ordering::Acquire) {
            disconnect(shared, &mut slot);
        } else if slot.is_some() {
            return;
        }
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
        Ok(()) => {
            let mut slot = shared.connection.lock();
            if slot.is_some() || shared.stop.load(Ordering::Acquire) {
                connection.stream.shutdown();
                set_active_stream(shared, None);
                return;
            }
            shared.generation.store(generation, Ordering::Release);
            *slot = Some(connection);
            shared.connected.store(true, Ordering::Release);
            shared.notify_connection_changed();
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine_client);
}

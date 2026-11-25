//! Multiplexed Named Pipe client owned by the TSF bridge for the local engine service.
//!
//! Each `EngineClient` maintains one long-lived duplex connection and one reader
//! thread (`yivacy-engine-client`). Synchronous key/session requests and
//! asynchronous `QueryCandidates` refreshes multiplex over that single pipe using
//! per-request IDs.

use parking_lot::{Condvar, Mutex as ConnectionMutex};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    decode_engine_response_envelope, encode_framed_engine_request_into, error_code,
    CandidateUpdateKind, EngineRequest, EngineResponse, SessionView, ENGINE_PIPE_NAME,
};
use yivacy_winpipe::{
    engine as engine_transport, read_frame_after_idle_into, write_preframed_timeout, PipeError,
    PipeStream,
};

use crate::debug;
use crate::notify::ThreadWaker;

/// Retry interval while the backend process is not listening.
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
/// Effectively unbounded exchange budget: the pipe transport caps one wait at
/// `u32::MAX - 1` ms, so requests keep waiting for their reply instead of
/// giving up, as weasel and qingjian do.
const REQUEST_WAIT: Duration = Duration::from_millis(u32::MAX as u64 - 1);
/// Budget for the greeting of a fresh connection.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const HELLO_REQUEST_ID: u64 = 1;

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

/// Streaming updates emitted for an asynchronous `QueryCandidates` request.
pub enum QueryEvent {
    Preview(SessionView),
    Finished(Result<EngineResponse, EngineClientError>),
}

struct ActiveWrite {
    stream: PipeStream,
    generation: u64,
    write_buf: Vec<u8>,
}

struct SyncWaiter {
    slot: ConnectionMutex<Option<Result<EngineResponse, EngineClientError>>>,
    ready: Condvar,
}

impl SyncWaiter {
    fn new() -> Self {
        Self {
            slot: ConnectionMutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn reset(&self) {
        *self.slot.lock() = None;
    }

    fn deliver(&self, result: Result<EngineResponse, EngineClientError>) {
        *self.slot.lock() = Some(result);
        self.ready.notify_one();
    }

    fn wait(&self) -> Result<EngineResponse, EngineClientError> {
        let mut slot = self.slot.lock();
        while slot.is_none() {
            self.ready.wait(&mut slot);
        }
        slot.take().expect("sync waiter populated")
    }
}

enum PendingRequest {
    Sync,
    Query {
        generation: u64,
        preview_sent: bool,
        on_event: Box<dyn FnMut(QueryEvent) + Send>,
    },
}

struct Shared {
    pipe_name: String,
    client_id: String,
    write_state: ConnectionMutex<Option<ActiveWrite>>,
    sync_call_lock: ConnectionMutex<()>,
    sync_waiter: SyncWaiter,
    pending: Mutex<HashMap<u64, PendingRequest>>,
    next_request_id: AtomicU64,
    #[cfg(test)]
    wait_lock: ConnectionMutex<()>,
    #[cfg(test)]
    connection_changed: Condvar,
    /// Lets health checks return promptly even while a request writes.
    connected: AtomicBool,
    generation: AtomicU64,
    stop: AtomicBool,
    /// Clone of the active stream lets Drop or check_connected inspect/cancel it.
    active_stream: Mutex<Option<PipeStream>>,
    connection_waker: Mutex<Option<ThreadWaker>>,
}

impl Shared {
    fn is_connected_to(&self, generation: u64) -> bool {
        self.connected.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
    }

    fn notify_connection_changed(&self) {
        #[cfg(test)]
        self.connection_changed.notify_all();
    }

    fn shutdown_if_generation(&self, generation: u64) {
        let mut write_guard = self.write_state.lock();
        if write_guard
            .as_ref()
            .is_some_and(|active| active.generation == generation)
        {
            disconnect_locked(self, &mut write_guard);
        }
    }
}

/// Multiplexing Named Pipe client for the engine channel.
pub struct EngineClient {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

impl EngineClient {
    /// Starts the client monitor/reader thread. Connection failures are not fatal:
    /// the bridge keeps passing keys to the host until the backend is available again.
    pub fn start(client_id: impl Into<String>) -> std::io::Result<Self> {
        Self::start_on_pipe(client_id, ENGINE_PIPE_NAME.to_owned())
    }

    fn start_on_pipe(client_id: impl Into<String>, pipe_name: String) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            pipe_name,
            client_id: client_id.into(),
            write_state: ConnectionMutex::new(None),
            sync_call_lock: ConnectionMutex::new(()),
            sync_waiter: SyncWaiter::new(),
            pending: Mutex::new(HashMap::new()),
            next_request_id: AtomicU64::new(HELLO_REQUEST_ID + 1),
            #[cfg(test)]
            wait_lock: ConnectionMutex::new(()),
            #[cfg(test)]
            connection_changed: Condvar::new(),
            connected: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            active_stream: Mutex::new(None),
            connection_waker: Mutex::new(None),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("yivacy-engine-client".to_owned())
            .spawn(move || run_client_loop(worker_shared))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Returns the client identifier reported to the backend.
    pub fn client_id(&self) -> &str {
        &self.shared.client_id
    }

    pub fn set_connection_waker(&self, waker: Option<ThreadWaker>) {
        *self
            .shared
            .connection_waker
            .lock()
            .expect("connection waker lock") = waker;
        if let Some(waker) = waker.filter(|_| self.health().connected) {
            let _ = waker.wake();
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
            shutdown_slot(&self.shared.active_stream);
            debug::log("engine", "pipe disconnected on health check");
        }
        connected
    }

    /// Waits until a greeted connection is published or the deadline passes.
    #[cfg(test)]
    pub fn wait_connected(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut slot = self.shared.wait_lock.lock();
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

    /// Performs one synchronous request/response round trip on the multiplexed pipe.
    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        let _call_guard = self.shared.sync_call_lock.lock();
        let request_id = self.shared.next_request_id.fetch_add(1, Ordering::Relaxed);
        self.shared.sync_waiter.reset();
        let generation = send_request(&self.shared, request_id, request, |_| PendingRequest::Sync)?;

        let response = self.shared.sync_waiter.wait()?;
        match validate_response(request, response) {
            Ok(EngineResponse::Error { code }) if code == error_code::HELLO_REQUIRED => {
                self.shared.shutdown_if_generation(generation);
                Err(EngineClientError::Backend(code))
            }
            Ok(valid) => Ok(valid),
            Err(error) => {
                self.shared.shutdown_if_generation(generation);
                Err(error)
            }
        }
    }

    /// Sends a `QueryCandidates` request on the multiplexed pipe and streams its
    /// optional `CandidatePreview` and terminal `Update` via `on_event`.
    pub fn start_query_candidates(
        &self,
        refresh_id: u64,
        on_event: impl FnMut(QueryEvent) + Send + 'static,
    ) -> Result<(), EngineClientError> {
        if !self.shared.connected.load(Ordering::Acquire) {
            return Err(EngineClientError::NotConnected);
        }
        let request = EngineRequest::QueryCandidates {
            client_id: self.shared.client_id.clone(),
            refresh_id,
        };
        let request_id = self.shared.next_request_id.fetch_add(1, Ordering::Relaxed);
        send_request(&self.shared, request_id, &request, |generation| {
            PendingRequest::Query {
                generation,
                preview_sent: false,
                on_event: Box::new(on_event),
            }
        })
        .map(|_| ())
    }
}

fn send_request(
    shared: &Shared,
    request_id: u64,
    request: &EngineRequest,
    make_pending: impl FnOnce(u64) -> PendingRequest,
) -> Result<u64, EngineClientError> {
    let mut write_guard = shared.write_state.lock();
    let Some(active) = write_guard.as_mut() else {
        return Err(EngineClientError::NotConnected);
    };
    if !shared.is_connected_to(active.generation) {
        return Err(EngineClientError::NotConnected);
    }
    let generation = active.generation;
    shared
        .pending
        .lock()
        .expect("pending requests lock")
        .insert(request_id, make_pending(generation));

    active.write_buf.clear();
    if let Err(code) = encode_framed_engine_request_into(request_id, request, &mut active.write_buf)
    {
        shared
            .pending
            .lock()
            .expect("pending requests lock")
            .remove(&request_id);
        return Err(EngineClientError::Contract(code.as_u32()));
    }
    if let Err(error) = write_preframed_timeout(&mut active.stream, &active.write_buf, REQUEST_WAIT)
    {
        shared
            .pending
            .lock()
            .expect("pending requests lock")
            .remove(&request_id);
        disconnect_locked(shared, &mut write_guard);
        return Err(map_pipe_error(error));
    }
    Ok(generation)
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
        Err(invalid_engine_response())
    }
}

fn set_active_stream(shared: &Shared, stream: Option<PipeStream>) {
    if let Ok(mut active) = shared.active_stream.lock() {
        *active = stream;
    }
}

fn shutdown_slot(slot: &Mutex<Option<PipeStream>>) {
    if let Ok(slot) = slot.lock() {
        if let Some(stream) = slot.as_ref() {
            stream.shutdown();
        }
    }
}

fn disconnect_locked(shared: &Shared, slot: &mut Option<ActiveWrite>) {
    shared.connected.store(false, Ordering::Release);
    if let Some(active) = slot.take() {
        active.stream.shutdown();
    }
    set_active_stream(shared, None);
}

fn fail_all_pending(shared: &Shared) {
    let drained: Vec<PendingRequest> = {
        let mut pending = shared.pending.lock().expect("pending requests lock");
        pending.drain().map(|(_, entry)| entry).collect()
    };
    for entry in drained {
        match entry {
            PendingRequest::Sync => shared.sync_waiter.deliver(Err(closed())),
            PendingRequest::Query { mut on_event, .. } => {
                on_event(QueryEvent::Finished(Err(closed())));
            }
        }
    }
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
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

fn run_client_loop(shared: Arc<Shared>) {
    let mut read_buf = Vec::with_capacity(4096);
    while !shared.stop.load(Ordering::Acquire) {
        if let Some(mut stream) = greet(&shared) {
            run_reader(&shared, &mut stream, &mut read_buf);
            {
                let mut slot = shared.write_state.lock();
                disconnect_locked(&shared, &mut slot);
            }
            fail_all_pending(&shared);
        }
        if !shared.stop.load(Ordering::Acquire) {
            thread::park_timeout(CONNECT_RETRY);
        }
    }
}

fn run_reader(shared: &Shared, stream: &mut PipeStream, read_buf: &mut Vec<u8>) {
    while !shared.stop.load(Ordering::Acquire) {
        match read_frame_after_idle_into(stream, REQUEST_WAIT, read_buf) {
            Ok(true) => {}
            Ok(false) | Err(_) => break,
        }
        let Ok(envelope) = decode_engine_response_envelope(read_buf) else {
            break;
        };
        let entry = {
            let mut pending = shared.pending.lock().expect("pending requests lock");
            pending.remove(&envelope.request_id)
        };
        let Some(entry) = entry else {
            continue;
        };
        match entry {
            PendingRequest::Sync => {
                shared.sync_waiter.deliver(Ok(envelope.response));
            }
            PendingRequest::Query {
                generation: query_gen,
                mut preview_sent,
                mut on_event,
            } => match envelope.response {
                EngineResponse::CandidatePreview(view) => {
                    if preview_sent || view.candidate_update != CandidateUpdateKind::Replace {
                        on_event(QueryEvent::Finished(Err(invalid_engine_response())));
                        break;
                    }
                    preview_sent = true;
                    on_event(QueryEvent::Preview(view));
                    if !shared.is_connected_to(query_gen) {
                        on_event(QueryEvent::Finished(Err(closed())));
                        break;
                    }
                    shared
                        .pending
                        .lock()
                        .expect("pending requests lock")
                        .insert(
                            envelope.request_id,
                            PendingRequest::Query {
                                generation: query_gen,
                                preview_sent,
                                on_event,
                            },
                        );
                }
                EngineResponse::Error { code } => {
                    if preview_sent {
                        on_event(QueryEvent::Finished(Err(invalid_engine_response())));
                        break;
                    }
                    on_event(QueryEvent::Finished(Ok(EngineResponse::Error { code })));
                }
                EngineResponse::Update(ref view) if preview_sent => {
                    if view.candidate_update != CandidateUpdateKind::Append {
                        on_event(QueryEvent::Finished(Err(invalid_engine_response())));
                        break;
                    }
                    on_event(QueryEvent::Finished(Ok(envelope.response)));
                }
                EngineResponse::Update(ref view)
                    if view.candidate_update != CandidateUpdateKind::Append =>
                {
                    on_event(QueryEvent::Finished(Ok(envelope.response)));
                }
                _ => {
                    on_event(QueryEvent::Finished(Err(invalid_engine_response())));
                    break;
                }
            },
        }
    }
}

/// Opens a fresh connection and completes the engine greeting.
fn greet(shared: &Shared) -> Option<PipeStream> {
    if shared.stop.load(Ordering::Acquire) {
        return None;
    }
    let generation = shared.generation.load(Ordering::Acquire) + 1;
    let mut stream = match PipeStream::connect(&shared.pipe_name, CONNECT_RETRY) {
        Ok(stream) => stream,
        Err(error) => {
            debug::log("engine", &format!("pipe not connected: {error}"));
            return None;
        }
    };
    set_active_stream(shared, Some(stream.clone()));
    if shared.stop.load(Ordering::Acquire) {
        stream.shutdown();
        set_active_stream(shared, None);
        return None;
    }
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let greeting = engine_transport::handshake(&mut stream, &shared.client_id, deadline)
        .map_err(map_exchange_error);
    match greeting {
        Ok(()) => {
            let reader_stream = stream.clone();
            {
                let mut slot = shared.write_state.lock();
                if slot.is_some() || shared.stop.load(Ordering::Acquire) {
                    stream.shutdown();
                    set_active_stream(shared, None);
                    return None;
                }
                shared.generation.store(generation, Ordering::Release);
                *slot = Some(ActiveWrite {
                    stream,
                    generation,
                    write_buf: Vec::with_capacity(512),
                });
                shared.connected.store(true, Ordering::Release);
                shared.notify_connection_changed();
            }
            let wake = shared.connection_waker.lock().ok().and_then(|slot| *slot);
            if let Some(wake) = wake {
                let _ = wake.wake();
            }
            debug::log(
                "engine",
                &format!("pipe connected (generation {generation})"),
            );
            Some(reader_stream)
        }
        Err(error) => {
            stream.shutdown();
            set_active_stream(shared, None);
            debug::log("engine", &format!("greeting failed: {error}"));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine_client);
}

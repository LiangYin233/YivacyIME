//! Single-pipe multiplexed client owned by the TSF bridge for the engine server.
//!
//! Each `EngineClient` maintains one long-lived duplex connection on
//! [`ENGINE_PIPE_NAME`]. Synchronous requests carry `request_id >= 2`, while
//! one-way notifications and server pushes (`PushEdit`, `PushHostCandidates`)
//! travel with `request_id == 0`.

use parking_lot::{Condvar, Mutex as ConnectionMutex};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use yivacy_ipc::engine::{
    decode_engine_response_envelope, encode_framed_engine_request_into, error_code, ClientRole,
    EngineRequest, EngineResponse, KeyPreflightRule, TextEdit, ENGINE_PIPE_NAME,
};
use yivacy_ipc::HostCandidateBatch;
use yivacy_winpipe::{
    engine as engine_transport, read_frame_after_idle_into, write_preframed_timeout, PipeError,
    PipeStream,
};

use crate::debug;
use crate::notify::ThreadWaker;

/// Retry interval while the backend process is not listening.
pub const CONNECT_RETRY: Duration = Duration::from_millis(250);
const REQUEST_WAIT: Duration = Duration::from_millis(u32::MAX as u64 - 1);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const FIRST_SYNC_REQUEST_ID: u64 = 2;

/// Connection health observed by the bridge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineHealth {
    pub connected: bool,
    pub generation: u64,
}

/// Async server push delivered to TSF with `request_id == 0`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TsfPush {
    Edit(TextEdit),
    HostCandidates(HostCandidateBatch),
}

/// Failures reported to the bridge, which degrades cleanly to host passthrough.
#[derive(Debug)]
pub enum EngineClientError {
    NotConnected,
    Timeout,
    Backend(u32),
    Io(std::io::Error),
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

struct ActiveWrite {
    stream: PipeStream,
    generation: u64,
    write_buf: Vec<u8>,
}

type WaiterState = (
    Option<u64>,
    Option<Result<EngineResponse, EngineClientError>>,
);

struct SyncWaiter {
    state: ConnectionMutex<WaiterState>,
    ready: Condvar,
}

impl SyncWaiter {
    fn new() -> Self {
        Self {
            state: ConnectionMutex::new((None, None)),
            ready: Condvar::new(),
        }
    }

    fn arm(&self, request_id: u64) {
        *self.state.lock() = (Some(request_id), None);
    }

    fn deliver(&self, request_id: u64, result: Result<EngineResponse, EngineClientError>) -> bool {
        let mut guard = self.state.lock();
        if guard.0 != Some(request_id) {
            return false;
        }
        guard.0 = None;
        guard.1 = Some(result);
        self.ready.notify_one();
        true
    }

    fn abort_all(&self, make_err: impl Fn() -> EngineClientError) {
        let mut guard = self.state.lock();
        if guard.0.take().is_some() {
            guard.1 = Some(Err(make_err()));
            self.ready.notify_one();
        }
    }

    fn wait(&self) -> Result<EngineResponse, EngineClientError> {
        let mut guard = self.state.lock();
        while guard.1.is_none() {
            self.ready.wait(&mut guard);
        }
        guard
            .1
            .take()
            .unwrap_or(Err(EngineClientError::NotConnected))
    }
}

struct Shared {
    pipe_name: String,
    client_id: String,
    write_state: ConnectionMutex<Option<ActiveWrite>>,
    sync_call_lock: ConnectionMutex<()>,
    sync_waiter: SyncWaiter,
    pushes: Mutex<VecDeque<TsfPush>>,
    next_request_id: AtomicU64,
    #[cfg(test)]
    wait_lock: ConnectionMutex<()>,
    #[cfg(test)]
    connection_changed: Condvar,
    connected: AtomicBool,
    generation: AtomicU64,
    preflight_rules: Mutex<Arc<[KeyPreflightRule]>>,
    needs_dictionary_guide: AtomicBool,
    stop: AtomicBool,
    active_stream: Mutex<Option<PipeStream>>,
    action_waker: Mutex<Option<ThreadWaker>>,
}

impl Shared {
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

    fn wake(&self) {
        let wake = self.action_waker.lock().ok().and_then(|slot| *slot);
        if let Some(wake) = wake {
            let _ = wake.wake();
        }
    }
}

/// Multiplexed single-pipe client for the engine server.
pub struct EngineClient {
    shared: Arc<Shared>,
    worker: Option<thread::JoinHandle<()>>,
}

impl EngineClient {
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
            pushes: Mutex::new(VecDeque::new()),
            next_request_id: AtomicU64::new(FIRST_SYNC_REQUEST_ID),
            #[cfg(test)]
            wait_lock: ConnectionMutex::new(()),
            #[cfg(test)]
            connection_changed: Condvar::new(),
            connected: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            preflight_rules: Mutex::new(Arc::from([])),
            needs_dictionary_guide: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            active_stream: Mutex::new(None),
            action_waker: Mutex::new(None),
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

    pub fn client_id(&self) -> &str {
        &self.shared.client_id
    }

    pub fn set_action_waker(&self, waker: Option<ThreadWaker>) {
        *self
            .shared
            .action_waker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = waker;
        if let Some(waker) = waker.filter(|_| self.health().connected) {
            let _ = waker.wake();
        }
    }

    pub fn health(&self) -> EngineHealth {
        EngineHealth {
            connected: self.shared.connected.load(Ordering::Acquire),
            generation: self.shared.generation.load(Ordering::Acquire),
        }
    }

    pub fn preflight_rules(&self) -> Arc<[KeyPreflightRule]> {
        self.shared
            .preflight_rules
            .lock()
            .map(|rules| Arc::clone(&rules))
            .unwrap_or_else(|_| Arc::from([]))
    }

    pub fn needs_dictionary_guide(&self) -> bool {
        self.shared.needs_dictionary_guide.load(Ordering::Acquire)
    }

    pub fn drain_pushes(&self) -> Vec<TsfPush> {
        self.shared
            .pushes
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default()
    }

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

    pub fn send_notification(&self, request: &EngineRequest) -> Result<(), EngineClientError> {
        write_frame(&self.shared, 0, request).map(|_| ())
    }

    pub fn request(&self, request: &EngineRequest) -> Result<EngineResponse, EngineClientError> {
        let _call_guard = self.shared.sync_call_lock.lock();
        let request_id = self.shared.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request_id = request_id.max(FIRST_SYNC_REQUEST_ID);
        self.shared.sync_waiter.arm(request_id);
        let generation = match write_frame(&self.shared, request_id, request) {
            Ok(gen) => gen,
            Err(error) => {
                self.shared
                    .sync_waiter
                    .abort_all(|| EngineClientError::NotConnected);
                return Err(error);
            }
        };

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
}

fn write_frame(
    shared: &Shared,
    request_id: u64,
    request: &EngineRequest,
) -> Result<u64, EngineClientError> {
    let mut write_guard = shared.write_state.lock();
    let Some(active) = write_guard.as_mut() else {
        return Err(EngineClientError::NotConnected);
    };
    let generation = active.generation;
    active.write_buf.clear();
    if let Err(code) = encode_framed_engine_request_into(request_id, request, &mut active.write_buf)
    {
        return Err(EngineClientError::Contract(code.as_u32()));
    }
    if let Err(error) = write_preframed_timeout(&mut active.stream, &active.write_buf, REQUEST_WAIT)
    {
        let mapped = map_pipe_error(error);
        disconnect_locked(shared, &mut write_guard);
        return Err(mapped);
    }
    Ok(generation)
}

impl Drop for EngineClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.notify_connection_changed();
        {
            let mut guard = self.shared.write_state.lock();
            disconnect_locked(&self.shared, &mut guard);
        }
        if let Ok(mut stream) = self.shared.active_stream.lock() {
            if let Some(active) = stream.take() {
                active.shutdown();
            }
        }
        if let Some(worker) = self.worker.take() {
            crate::windows_tsf::track_background_worker(worker);
        }
    }
}

fn disconnect_locked(shared: &Shared, write_guard: &mut Option<ActiveWrite>) {
    shared.connected.store(false, Ordering::Release);
    shared.notify_connection_changed();
    if let Some(active) = write_guard.take() {
        active.stream.shutdown();
    }
    shared
        .sync_waiter
        .abort_all(|| EngineClientError::NotConnected);
}

fn set_active_stream(shared: &Shared, stream: Option<PipeStream>) {
    if let Ok(mut guard) = shared.active_stream.lock() {
        *guard = stream;
    }
}

fn map_pipe_error(error: PipeError) -> EngineClientError {
    match error {
        PipeError::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
            EngineClientError::Timeout
        }
        PipeError::Io(io) => EngineClientError::Io(io),
        PipeError::FrameTooLarge | PipeError::InvalidFrame => {
            EngineClientError::Contract(yivacy_ipc::ProtocolErrorCode::InvalidPayload.as_u32())
        }
        PipeError::Unsupported => EngineClientError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "named pipes unsupported",
        )),
    }
}

fn map_exchange_error(error: engine_transport::ExchangeError) -> EngineClientError {
    match error {
        engine_transport::ExchangeError::Connect(err)
        | engine_transport::ExchangeError::Write(err)
        | engine_transport::ExchangeError::Read(err) => map_pipe_error(err),
        engine_transport::ExchangeError::Disconnected => {
            EngineClientError::Io(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
        engine_transport::ExchangeError::Encode(code)
        | engine_transport::ExchangeError::Decode(code) => {
            EngineClientError::Contract(code.as_u32())
        }
        engine_transport::ExchangeError::Rejected(code) => EngineClientError::Backend(code),
        engine_transport::ExchangeError::UnexpectedGreeting => {
            EngineClientError::Contract(yivacy_ipc::ProtocolErrorCode::InvalidPayload.as_u32())
        }
    }
}

fn validate_response(
    request: &EngineRequest,
    response: EngineResponse,
) -> Result<EngineResponse, EngineClientError> {
    let valid = matches!(
        (request, &response),
        (_, EngineResponse::Error { .. })
            | (
                EngineRequest::Attach
                    | EngineRequest::Cancel
                    | EngineRequest::CommitCandidate { .. },
                EngineResponse::Update(_),
            )
            | (
                EngineRequest::RouteKeyEvent(_),
                EngineResponse::KeyDecision(_)
            )
            | (EngineRequest::Status, EngineResponse::Status(_))
            | (EngineRequest::Shutdown { .. }, EngineResponse::Shutdown)
            | (
                EngineRequest::OpenSettings | EngineRequest::Detach,
                EngineResponse::Ack
            )
    );
    if valid {
        Ok(response)
    } else {
        Err(EngineClientError::Contract(
            yivacy_ipc::ProtocolErrorCode::InvalidPayload.as_u32(),
        ))
    }
}

fn run_client_loop(shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Acquire) {
        let Some(mut stream) = greet(&shared) else {
            thread::sleep(CONNECT_RETRY);
            continue;
        };
        read_connection(&shared, &mut stream);
        let mut write_guard = shared.write_state.lock();
        disconnect_locked(&shared, &mut write_guard);
        set_active_stream(&shared, None);
        drop(write_guard);
        shared.wake();
    }
}

fn read_connection(shared: &Arc<Shared>, stream: &mut PipeStream) {
    let mut frame = Vec::with_capacity(512);
    while !shared.stop.load(Ordering::Acquire) {
        frame.clear();
        match read_frame_after_idle_into(stream, REQUEST_WAIT, &mut frame) {
            Ok(true) => {}
            Ok(false) => {
                debug::debug_log!("engine", "pipe closed by backend");
                break;
            }
            Err(error) => {
                debug::debug_log!("engine", "pipe read failed: {error}");
                break;
            }
        }
        let Ok(envelope) = decode_engine_response_envelope(&frame) else {
            debug::debug_log!("engine", "rejected response envelope");
            break;
        };
        if envelope.request_id == 0 {
            match envelope.response {
                EngineResponse::PushEdit(edit) => {
                    if let Ok(mut queue) = shared.pushes.lock() {
                        queue.push_back(TsfPush::Edit(edit));
                    }
                    shared.wake();
                }
                EngineResponse::PushHostCandidates(batch) => {
                    if let Ok(mut queue) = shared.pushes.lock() {
                        queue.push_back(TsfPush::HostCandidates(batch));
                    }
                    shared.wake();
                }
                _ => {
                    debug::debug_log!("engine", "ignored unexpected push response");
                }
            }
            continue;
        }
        let _ = shared
            .sync_waiter
            .deliver(envelope.request_id, Ok(envelope.response));
    }
}

fn greet(shared: &Shared) -> Option<PipeStream> {
    if shared.stop.load(Ordering::Acquire) {
        return None;
    }
    let generation = shared.generation.load(Ordering::Acquire) + 1;
    let mut stream = match PipeStream::connect(&shared.pipe_name, CONNECT_RETRY) {
        Ok(stream) => stream,
        Err(error) => {
            debug::debug_log!("engine", "pipe not connected: {error}");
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
    let greeting = engine_transport::handshake_with_role(
        &mut stream,
        &shared.client_id,
        ClientRole::Tsf,
        deadline,
    )
    .map_err(map_exchange_error);
    match greeting {
        Ok(hello) => {
            let reader_stream = stream.clone();
            debug::set_enabled(hello.debug_logging);
            *shared
                .preflight_rules
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::from(hello.key_preflight);
            {
                let mut slot = shared.write_state.lock();
                if slot.is_some() || shared.stop.load(Ordering::Acquire) {
                    stream.shutdown();
                    set_active_stream(shared, None);
                    return None;
                }
                if let Ok(mut queue) = shared.pushes.lock() {
                    queue.clear();
                }
                shared.generation.store(generation, Ordering::Release);
                shared
                    .needs_dictionary_guide
                    .store(hello.needs_dictionary_guide, Ordering::Release);
                *slot = Some(ActiveWrite {
                    stream,
                    generation,
                    write_buf: Vec::with_capacity(512),
                });
                shared.connected.store(true, Ordering::Release);
                shared.notify_connection_changed();
            }
            shared.wake();
            debug::debug_log!("engine", "pipe connected (generation {generation})");
            Some(reader_stream)
        }
        Err(error) => {
            stream.shutdown();
            set_active_stream(shared, None);
            debug::debug_log!("engine", "greeting failed: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine_client);
}

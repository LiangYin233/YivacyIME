//! Windows Named Pipe transport for the engine host.
//!
//! The portable engine facade owns the host state. This process handles one
//! long-lived pipe connection per TSF bridge and short-lived settings/tool
//! connections, accepting bounded frames and routing them to that host.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

#[path = "engine_host/mod.rs"]
pub(crate) mod engine_host;

use engine_host::ConnectionId;
pub use engine_host::{Backend, BackendError, BackendOptions};
use yivacy_engine::ConfigKeyMapping;
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, error_code, CandidatePageResponse,
    EngineRequest, EngineResponse, InputInterruptRequest, InputInterruptResponse,
};
use yivacy_ipc::transport::{
    read_frame_timeout, write_frame_timeout, PipeStream, ENGINE_PIPE_NAME,
};
use yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;

const HOST_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct RefreshControl {
    active: Mutex<std::collections::HashMap<String, (u64, Arc<AtomicBool>)>>,
    mappings: RwLock<Vec<ConfigKeyMapping>>,
}

impl RefreshControl {
    pub(super) fn new(mappings: Vec<ConfigKeyMapping>) -> Self {
        Self {
            active: Mutex::new(std::collections::HashMap::new()),
            mappings: RwLock::new(mappings),
        }
    }

    pub(super) fn register(&self, client_id: &str, refresh_id: u64) -> Arc<AtomicBool> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((current_id, token)) = active.get(client_id) {
            if *current_id == refresh_id {
                return Arc::clone(token);
            }
            if *current_id > refresh_id {
                // A delayed worker must not replace a newer refresh slot.
                return Arc::new(AtomicBool::new(true));
            }
        }
        let token = Arc::new(AtomicBool::new(false));
        if let Some((_, previous)) =
            active.insert(client_id.to_owned(), (refresh_id, Arc::clone(&token)))
        {
            previous.store(true, Ordering::Release);
        }
        token
    }

    pub(super) fn interrupt(&self, request: InputInterruptRequest) -> InputInterruptResponse {
        let mappings = self
            .mappings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let invalidates_refresh = engine_host::input_invalidates_refresh(
            &mappings,
            request.stroke,
            request.input_mode,
            request.phase,
            request.composing,
        );
        drop(mappings);
        let cancellation_requested = if invalidates_refresh {
            let mut active = self
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let current = active
                .get(&request.client_id)
                .map(|(current_id, token)| (*current_id, Arc::clone(token)));
            match current {
                Some((current_id, token)) if current_id == request.refresh_id => {
                    token.store(true, Ordering::Release);
                    true
                }
                Some((current_id, _)) if current_id > request.refresh_id => false,
                _ => {
                    let token = Arc::new(AtomicBool::new(true));
                    if let Some((_, previous)) =
                        active.insert(request.client_id, (request.refresh_id, token))
                    {
                        previous.store(true, Ordering::Release);
                    }
                    true
                }
            }
        } else {
            false
        };
        InputInterruptResponse {
            invalidates_refresh,
            cancellation_requested,
        }
    }

    fn finish(&self, client_id: &str, refresh_id: u64) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active
            .get(client_id)
            .is_some_and(|(current, _)| *current == refresh_id)
        {
            active.remove(client_id);
        }
    }

    fn disconnect(&self, client_id: &str) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, token)) = active.remove(client_id) {
            token.store(true, Ordering::Release);
        }
    }

    fn set_mappings(&self, mappings: Vec<ConfigKeyMapping>) {
        *self
            .mappings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = mappings;
    }
}

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// Named Pipe name. Empty uses [`ENGINE_PIPE_NAME`].
    pub pipe_name: String,
    pub log_path: Option<PathBuf>,
    pub log_level: String,
}

#[derive(Debug)]
pub enum ServerError {
    HostStopped,
    Io(std::io::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostStopped => write!(formatter, "engine host thread stopped unexpectedly"),
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<std::io::Error> for ServerError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone)]
struct Logger {
    path: Option<PathBuf>,
    max_level: Arc<AtomicU8>,
}

impl Logger {
    fn new(path: Option<PathBuf>, level: &str) -> Self {
        Self {
            path,
            max_level: Arc::new(AtomicU8::new(log_level_value(level))),
        }
    }

    fn set_level(&self, level: &str) {
        self.max_level
            .store(log_level_value(level), Ordering::Relaxed);
    }

    fn log(&self, severity: LogSeverity, message: &str) {
        if severity as u8 > self.max_level.load(Ordering::Relaxed) {
            return;
        }
        let line = crate::log_timestamp::timestamped(&format!("Yivacy server {message}"));
        self.write_line(&line, &mut std::io::stdout().lock());
    }

    fn write_line(&self, line: &str, console: &mut impl std::io::Write) {
        if let Some(path) = &self.path {
            let written = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut file| {
                    use std::io::Write;
                    writeln!(file, "{line}")
                });
            // Runtime launchers also capture stdout in the log file. Use a
            // single destination, falling back to stdout if file output fails.
            if written.is_ok() {
                return;
            }
        }
        let _ = writeln!(console, "{line}");
    }
}

#[derive(Clone, Copy)]
enum LogSeverity {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

fn log_level_value(level: &str) -> u8 {
    match level {
        "error" => LogSeverity::Error as u8,
        "info" => LogSeverity::Info as u8,
        "debug" => LogSeverity::Debug as u8,
        _ => LogSeverity::Warn as u8,
    }
}

enum HostMessage {
    Request {
        connection: ConnectionId,
        request: EngineRequest,
        refresh_cancellation: Option<Arc<AtomicBool>>,
        reply: Sender<EngineResponse>,
        shutdown_written: Option<Receiver<()>>,
    },
    Disconnect {
        connection: ConnectionId,
    },
}

pub fn serve(backend: Backend, options: ServerOptions) -> Result<(), ServerError> {
    let refresh_control = Arc::new(RefreshControl::new(backend.key_mappings().to_vec()));
    let logger = Logger::new(options.log_path, &options.log_level);
    let pipe_name = if options.pipe_name.is_empty() {
        ENGINE_PIPE_NAME.to_owned()
    } else {
        options.pipe_name
    };
    logger.log(
        LogSeverity::Info,
        &format!("listening on engine pipe {pipe_name}"),
    );

    let (host_tx, host_rx) = mpsc::channel::<HostMessage>();
    let (done_tx, done_rx) = mpsc::channel::<bool>();
    let host_logger = logger.clone();
    let host_refresh_control = Arc::clone(&refresh_control);
    thread::Builder::new()
        .name("yivacy-server-host".to_owned())
        .spawn(move || {
            let clean = run_backend(backend, host_rx, host_logger, host_refresh_control);
            let _ = done_tx.send(clean);
        })?;

    let accept_tx = host_tx.clone();
    let accept_logger = logger.clone();
    let accept_refresh_control = Arc::clone(&refresh_control);
    thread::Builder::new()
        .name("yivacy-server-pipe".to_owned())
        .spawn(move || {
            accept_connections(&pipe_name, accept_tx, accept_logger, accept_refresh_control)
        })?;

    match done_rx.recv() {
        Ok(true) => Ok(()),
        Ok(false) | Err(_) => Err(ServerError::HostStopped),
    }
}

fn accept_connections(
    pipe_name: &str,
    tx: Sender<HostMessage>,
    logger: Logger,
    refresh_control: Arc<RefreshControl>,
) {
    let mut first_instance = true;
    let mut next_connection: ConnectionId = 1;
    loop {
        let stream = match PipeStream::server(pipe_name, first_instance) {
            Ok(stream) => stream,
            Err(error) => {
                logger.log(
                    LogSeverity::Error,
                    &format!("engine pipe accept failed ({error})"),
                );
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        first_instance = false;
        let connection = next_connection;
        next_connection = next_connection.wrapping_add(1).max(1);
        let connection_tx = tx.clone();
        let connection_logger = logger.clone();
        let connection_refresh_control = Arc::clone(&refresh_control);
        let _ = thread::Builder::new()
            .name("yivacy-server-pipe-client".to_owned())
            .spawn(move || {
                serve_connection(
                    stream,
                    connection,
                    connection_tx,
                    connection_logger,
                    connection_refresh_control,
                )
            });
    }
}

fn serve_connection(
    mut stream: PipeStream,
    connection: ConnectionId,
    tx: Sender<HostMessage>,
    logger: Logger,
    refresh_control: Arc<RefreshControl>,
) {
    let mut client_id: Option<String> = None;
    loop {
        let frame = match read_frame_timeout(&mut stream, Duration::from_secs(30)) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                logger.log(
                    LogSeverity::Warn,
                    &format!("connection {connection} frame read failed ({error})"),
                );
                break;
            }
        };
        let request = match decode_engine_request(&frame) {
            Ok(request) => request,
            Err(error) => {
                logger.log(
                    LogSeverity::Warn,
                    &format!(
                        "connection {connection} rejected frame ({})",
                        error.as_u32()
                    ),
                );
                break;
            }
        };
        if let EngineRequest::InputInterrupt(interrupt) = &request {
            let response =
                EngineResponse::InputInterrupt(refresh_control.interrupt(interrupt.clone()));
            let payload = match encode_engine_response(&response) {
                Ok(payload) => payload,
                Err(error) => {
                    logger.log(
                        LogSeverity::Warn,
                        &format!(
                            "connection {connection} interrupt response rejected ({})",
                            error.as_u32()
                        ),
                    );
                    break;
                }
            };
            if let Err(error) = write_frame_timeout(&mut stream, &payload, Duration::from_secs(1)) {
                logger.log(
                    LogSeverity::Warn,
                    &format!("connection {connection} interrupt response write failed ({error})"),
                );
                break;
            }
            continue;
        }
        let greeted_client = match &request {
            EngineRequest::Hello(hello) => Some(hello.client_id.clone()),
            _ => None,
        };
        let refresh_id = match &request {
            EngineRequest::RefreshCandidates { refresh_id } => Some(*refresh_id),
            _ => None,
        };
        let refresh_cancellation = client_id
            .as_deref()
            .zip(refresh_id)
            .map(|(client_id, refresh_id)| refresh_control.register(client_id, refresh_id));
        let shutdown = matches!(request, EngineRequest::Shutdown);
        let (written_tx, written_rx) = if shutdown {
            let (tx, rx) = mpsc::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx
            .send(HostMessage::Request {
                connection,
                request,
                refresh_cancellation,
                reply: reply_tx,
                shutdown_written: written_rx,
            })
            .is_err()
        {
            break;
        }
        let response = match reply_rx.recv_timeout(HOST_REPLY_TIMEOUT) {
            Ok(response) => response,
            Err(_) => {
                logger.log(
                    LogSeverity::Warn,
                    &format!("connection {connection} timed out"),
                );
                break;
            }
        };
        if let Some(greeted_client) = greeted_client {
            client_id = Some(greeted_client);
        }
        if let (Some(client_id), Some(refresh_id)) = (client_id.as_deref(), refresh_id) {
            refresh_control.finish(client_id, refresh_id);
        }
        let close_after_response = matches!(
            &response,
            EngineResponse::Shutdown
                | EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                    code: error_code::HELLO_REQUIRED,
                })
        );
        let payloads = match encode_response_frames(response) {
            Ok(payloads) => payloads,
            Err(error) => {
                logger.log(
                    LogSeverity::Warn,
                    &format!(
                        "connection {connection} response rejected ({})",
                        error.as_u32()
                    ),
                );
                break;
            }
        };
        if let Err(error) = payloads.iter().try_for_each(|payload| {
            write_frame_timeout(&mut stream, payload, Duration::from_secs(1))
        }) {
            logger.log(
                LogSeverity::Warn,
                &format!("connection {connection} frame write failed ({error})"),
            );
            break;
        }
        if let Some(written) = written_tx {
            let _ = written.send(());
        }
        if close_after_response {
            break;
        }
    }
    if let Some(client_id) = client_id.as_deref() {
        refresh_control.disconnect(client_id);
    }
    let _ = tx.send(HostMessage::Disconnect { connection });
}

fn encode_response_frames(
    mut response: EngineResponse,
) -> Result<Vec<Vec<u8>>, yivacy_ipc::ProtocolErrorCode> {
    let mut frames = Vec::new();
    let candidates = match &mut response {
        EngineResponse::Update(update) => Some(&mut update.view.candidates),
        EngineResponse::KeyDecision(decision) => {
            decision.view.as_mut().map(|view| &mut view.candidates)
        }
        _ => None,
    };
    if let Some(candidates) = candidates {
        let mut rows = std::mem::take(candidates).into_iter();
        while rows.len() > CANDIDATES_PER_TRANSFER_PAGE {
            frames.push(encode_engine_response(&EngineResponse::CandidatePage(
                CandidatePageResponse {
                    candidates: rows.by_ref().take(CANDIDATES_PER_TRANSFER_PAGE).collect(),
                },
            ))?);
        }
        *candidates = rows.collect();
    }
    frames.push(encode_engine_response(&response)?);
    Ok(frames)
}

fn run_backend(
    mut backend: Backend,
    rx: Receiver<HostMessage>,
    logger: Logger,
    refresh_control: Arc<RefreshControl>,
) -> bool {
    loop {
        let Ok(message) = rx.recv() else {
            let teardown = backend.shutdown();
            logger.log(
                LogSeverity::Error,
                &format!(
                    "the request channel closed; released {} session(s); learning {:?}",
                    teardown.sessions_closed, teardown.learning
                ),
            );
            return false;
        };
        match message {
            HostMessage::Disconnect { connection } => backend.disconnect(connection),
            HostMessage::Request {
                connection,
                request,
                refresh_cancellation,
                reply,
                shutdown_written,
            } => {
                let applied_mappings = match &request {
                    EngineRequest::Apply(config) => Some(config.key_mappings.clone()),
                    _ => None,
                };
                let requested_log_level = match &request {
                    EngineRequest::Apply(config) => Some(config.log_level.clone()),
                    _ => None,
                };
                let response = backend.handle_with_refresh_cancellation(
                    connection,
                    request,
                    refresh_cancellation,
                );
                if matches!(&response, EngineResponse::Applied { .. }) {
                    if applied_mappings.is_some() {
                        refresh_control.set_mappings(backend.key_mappings().to_vec());
                    }
                    if let Some(level) = requested_log_level.as_deref() {
                        logger.set_level(level);
                    }
                }
                if matches!(response, EngineResponse::Shutdown) {
                    let teardown = backend.shutdown();
                    logger.log(
                        LogSeverity::Info,
                        &format!(
                            "shutdown requested by a client; released {} session(s); learning {:?}",
                            teardown.sessions_closed, teardown.learning
                        ),
                    );
                    let _ = reply.send(response);
                    if let Some(written) = shutdown_written {
                        let _ = written.recv_timeout(Duration::from_secs(2));
                    }
                    return true;
                }
                let _ = reply.send(response);
            }
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

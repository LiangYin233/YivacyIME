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
use yivacy_ipc::engine::ENGINE_PIPE_NAME;

#[path = "engine_host/mod.rs"]
pub(crate) mod engine_host;

use engine_host::ConnectionId;
pub use engine_host::{Backend, BackendError, BackendOptions};
use yivacy_engine::ConfigKeyMapping;
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, error_code, CandidatePageResponse,
    EngineRequest, EngineResponse, InputInterruptRequest, InputInterruptResponse,
};
use yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
use yivacy_winpipe::{read_frame_after_idle, read_frame_timeout, write_frame_timeout, PipeStream};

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
    pub parameters: yivacy_host::ServerParameters,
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
    ApplyComplete {
        result: Result<engine_host::PreparedConfig, EngineResponse>,
        log_level: String,
        reply: Sender<EngineResponse>,
    },
    QueryComplete {
        client_id: String,
        result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
        reply: Option<Sender<EngineResponse>>,
    },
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
    let completion_tx = host_tx.clone();
    let host_parameters = options.parameters.clone();
    thread::Builder::new()
        .name("yivacy-server-host".to_owned())
        .spawn(move || {
            let clean = run_backend(
                host_parameters,
                backend,
                host_rx,
                host_logger,
                host_refresh_control,
                completion_tx,
            );
            let _ = done_tx.send(clean);
        })?;

    let accept_tx = host_tx.clone();
    let accept_logger = logger.clone();
    let accept_refresh_control = Arc::clone(&refresh_control);
    thread::Builder::new()
        .name("yivacy-server-pipe".to_owned())
        .spawn(move || {
            accept_connections(
                options.parameters,
                &pipe_name,
                accept_tx,
                accept_logger,
                accept_refresh_control,
            )
        })?;

    match done_rx.recv() {
        Ok(true) => Ok(()),
        Ok(false) | Err(_) => Err(ServerError::HostStopped),
    }
}

fn accept_connections(
    parameters: yivacy_host::ServerParameters,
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
                thread::sleep(Duration::from_millis(parameters.accept_retry_ms));
                continue;
            }
        };
        first_instance = false;
        let connection = next_connection;
        next_connection = next_connection.wrapping_add(1).max(1);
        let connection_tx = tx.clone();
        let connection_logger = logger.clone();
        let connection_refresh_control = Arc::clone(&refresh_control);
        let connection_parameters = parameters.clone();
        let _ = thread::Builder::new()
            .name("yivacy-server-pipe-client".to_owned())
            .spawn(move || {
                serve_connection(
                    connection_parameters,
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
    parameters: yivacy_host::ServerParameters,
    mut stream: PipeStream,
    connection: ConnectionId,
    tx: Sender<HostMessage>,
    logger: Logger,
    refresh_control: Arc<RefreshControl>,
) {
    let frame_timeout = Duration::from_millis(parameters.frame_timeout_ms);
    let mut client_id: Option<String> = None;
    let mut first_frame = true;
    loop {
        let frame = if first_frame {
            read_frame_timeout(&mut stream, frame_timeout)
        } else {
            read_frame_after_idle(&mut stream, frame_timeout)
        };
        let frame = match frame {
            Ok(Some(frame)) => {
                first_frame = false;
                frame
            }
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
            if let Err(error) = write_frame_timeout(
                &mut stream,
                &payload,
                Duration::from_millis(parameters.write_timeout_ms),
            ) {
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
            EngineRequest::RefreshCandidates { refresh_id }
            | EngineRequest::QueryCandidates { refresh_id, .. } => Some(*refresh_id),
            _ => None,
        };
        let query_client = match &request {
            EngineRequest::QueryCandidates { client_id, .. } => Some(client_id.clone()),
            _ => client_id.clone(),
        };
        let refresh_cancellation = query_client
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
        let response =
            match reply_rx.recv_timeout(Duration::from_millis(parameters.host_reply_timeout_ms)) {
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
        if let (Some(client_id), Some(refresh_id)) = (query_client.as_deref(), refresh_id) {
            refresh_control.finish(client_id, refresh_id);
        }
        let close_after_response = matches!(
            &response,
            EngineResponse::Shutdown
                | EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                    code: error_code::HELLO_REQUIRED,
                })
        );
        if let Err(error) = encode_response_frames(response).try_for_each(|payload| {
            let payload = payload.map_err(|error| format!("encode {}", error.as_u32()))?;
            write_frame_timeout(
                &mut stream,
                &payload,
                Duration::from_millis(parameters.write_timeout_ms),
            )
            .map_err(|error| error.to_string())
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
) -> impl Iterator<Item = Result<Vec<u8>, yivacy_ipc::ProtocolErrorCode>> {
    let mut rows = Vec::new().into_iter();
    let mut preview = None;
    let page = EngineResponse::CandidatePage(CandidatePageResponse {
        candidates: Vec::new(),
    });
    let mut error = (|| {
        response.validate()?;
        rows = match &mut response {
            EngineResponse::Update(update) => Some(&mut update.view.candidates),
            EngineResponse::KeyDecision(decision) => {
                decision.view.as_mut().map(|view| &mut view.candidates)
            }
            _ => None,
        }
        .map(std::mem::take)
        .unwrap_or_default()
        .into_iter();
        let terminal_capacity = candidate_frame_capacity(&response, rows.as_slice())?;
        for row in rows.as_slice() {
            if candidate_frame_capacity(&page, std::slice::from_ref(row))? == 0 {
                return Err(yivacy_ipc::ProtocolErrorCode::RequestTooLarge);
            }
        }
        if let EngineResponse::Update(update) = &response {
            if update.view.candidates_selectable
                && update.view.commit_utf16.is_none()
                && rows.len() > terminal_capacity
            {
                let frame = EngineResponse::CandidatePreview(update.clone());
                let count = candidate_frame_capacity(&frame, rows.as_slice())?;
                if count > 0 {
                    preview = Some((frame, count));
                }
            }
        }
        Ok::<_, yivacy_ipc::ProtocolErrorCode>(())
    })()
    .err();
    let mut response = Some(response);
    std::iter::from_fn(move || {
        if let Some(error) = error.take() {
            response = None;
            return Some(Err(error));
        }
        response.as_ref()?;
        let result = (|| {
            if let Some((mut frame, count)) = preview.take() {
                set_response_candidates(&mut frame, rows.by_ref().take(count).collect());
                return encode_engine_response(&frame);
            }
            let count = candidate_frame_capacity(response.as_ref().unwrap(), rows.as_slice())?;
            if count == rows.len() {
                let mut frame = response.take().unwrap();
                set_response_candidates(&mut frame, rows.by_ref().collect());
                return encode_engine_response(&frame);
            }
            let count = candidate_frame_capacity(&page, rows.as_slice())?;
            encode_engine_response(&EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: rows.by_ref().take(count).collect(),
            }))
        })();
        if result.is_err() {
            response = None;
        }
        Some(result)
    })
}

fn set_response_candidates(
    response: &mut EngineResponse,
    candidates: Vec<yivacy_ipc::CandidateItem>,
) {
    match response {
        EngineResponse::Update(update) | EngineResponse::CandidatePreview(update) => {
            update.view.candidates = candidates
        }
        EngineResponse::KeyDecision(decision) => {
            if let Some(view) = &mut decision.view {
                view.candidates = candidates;
            }
        }
        _ => {}
    }
}

fn candidate_frame_capacity(
    empty_response: &EngineResponse,
    candidates: &[yivacy_ipc::CandidateItem],
) -> Result<usize, yivacy_ipc::ProtocolErrorCode> {
    let empty_frame = serde_json::to_vec(empty_response)
        .map_err(|_| yivacy_ipc::ProtocolErrorCode::InvalidEngineMessage)?;
    if empty_frame.len() > yivacy_ipc::MAX_REQUEST_BYTES {
        return Err(yivacy_ipc::ProtocolErrorCode::RequestTooLarge);
    }
    let mut frame_bytes = empty_frame.len();
    let mut count = 0;
    for candidate in candidates.iter().take(CANDIDATES_PER_TRANSFER_PAGE) {
        let candidate_bytes = serde_json::to_vec(candidate)
            .map_err(|_| yivacy_ipc::ProtocolErrorCode::InvalidEngineMessage)?
            .len();
        let added_bytes = candidate_bytes + usize::from(count != 0);
        if frame_bytes.saturating_add(added_bytes) > yivacy_ipc::MAX_REQUEST_BYTES {
            break;
        }
        frame_bytes += added_bytes;
        count += 1;
    }
    Ok(count)
}

type PendingTextReply = (
    String,
    ConnectionId,
    yivacy_ipc::engine::KeyDecisionResponse,
    Sender<EngineResponse>,
);

fn start_candidate_query(
    backend: &mut Backend,
    client_id: &str,
    cancellation: Arc<AtomicBool>,
    completion_tx: &Sender<HostMessage>,
    reply: Option<Sender<EngineResponse>>,
) -> Result<(), EngineResponse> {
    let query = backend.prepare_query(client_id, cancellation)?;
    let client_id = client_id.to_owned();
    let tx = completion_tx.clone();
    thread::Builder::new()
        .name("yivacy-engine-query".into())
        .spawn(move || {
            let result = query.run();
            let _ = tx.send(HostMessage::QueryComplete {
                client_id,
                result,
                reply,
            });
        })
        .map(|_| ())
        .map_err(|_| {
            EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                code: error_code::INTERNAL,
            })
        })
}

fn defer_pending_text(
    backend: &mut Backend,
    connection: ConnectionId,
    response: &EngineResponse,
    reply: &Sender<EngineResponse>,
    completion_tx: &Sender<HostMessage>,
    pending: &mut Vec<PendingTextReply>,
) -> bool {
    let (Some(client_id), EngineResponse::KeyDecision(decision)) =
        (backend.pending_text_client(connection), response)
    else {
        return false;
    };
    let token = Arc::new(AtomicBool::new(false));
    match start_candidate_query(backend, &client_id, token, completion_tx, None) {
        Ok(()) => {
            pending.push((client_id, connection, decision.clone(), reply.clone()));
        }
        Err(response) => {
            let _ = reply.send(response);
        }
    }
    true
}

fn run_backend(
    parameters: yivacy_host::ServerParameters,
    mut backend: Backend,
    rx: Receiver<HostMessage>,
    logger: Logger,
    refresh_control: Arc<RefreshControl>,
    completion_tx: Sender<HostMessage>,
) -> bool {
    let mut pending_keys: Vec<(String, ConnectionId, EngineRequest, Sender<EngineResponse>)> =
        Vec::new();
    let mut pending_text_replies: Vec<PendingTextReply> = Vec::new();
    let mut applying = false;
    let mut queued_applies = std::collections::VecDeque::new();
    loop {
        let queued = if applying {
            None
        } else {
            queued_applies.pop_front()
        };
        let Some(message) = queued.or_else(|| rx.recv().ok()) else {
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
            HostMessage::ApplyComplete {
                result,
                log_level,
                reply,
            } => {
                let response = match result {
                    Ok(prepared) => backend.finish_apply(prepared),
                    Err(response) => response,
                };
                if matches!(response, EngineResponse::Applied { .. }) {
                    refresh_control.set_mappings(backend.key_mappings().to_vec());
                    logger.set_level(&log_level);
                    for (_, _, _, response_tx) in pending_text_replies.drain(..) {
                        let _ = response_tx.send(EngineResponse::Error(
                            yivacy_ipc::engine::ErrorResponse {
                                code: error_code::HELLO_REQUIRED,
                            },
                        ));
                    }
                    for (_, _, _, response_tx) in pending_keys.drain(..) {
                        let _ = response_tx.send(EngineResponse::Error(
                            yivacy_ipc::engine::ErrorResponse {
                                code: error_code::HELLO_REQUIRED,
                            },
                        ));
                    }
                }
                let _ = reply.send(response);
                applying = false;
            }
            HostMessage::QueryComplete {
                client_id,
                result,
                reply,
            } => {
                let response = backend.finish_query(&client_id, result);
                let failed = matches!(response, EngineResponse::Error(_)).then(|| response.clone());
                for (pending_client, connection, mut decision, response_tx) in
                    std::mem::take(&mut pending_text_replies)
                {
                    if pending_client != client_id
                        || (backend.pending_text_client(connection).is_some() && failed.is_none())
                    {
                        pending_text_replies.push((
                            pending_client,
                            connection,
                            decision,
                            response_tx,
                        ));
                        continue;
                    }
                    let completed = match &response {
                        EngineResponse::Update(update) => {
                            decision.view = Some(update.view.clone());
                            EngineResponse::KeyDecision(decision)
                        }
                        EngineResponse::Error(error)
                            if error.code == error_code::RESOURCE_LIMIT =>
                        {
                            // The partial selection was accepted before the suffix failed.
                            EngineResponse::KeyDecision(decision)
                        }
                        response => response.clone(),
                    };
                    let _ = response_tx.send(completed);
                }
                if let Some(reply) = reply {
                    let _ = reply.send(response);
                }
                for (pending_client, connection, mut request, response_tx) in
                    std::mem::take(&mut pending_keys)
                {
                    if pending_client != client_id
                        || (backend.deferred_key_client(connection, &request).is_some()
                            && failed.is_none())
                    {
                        pending_keys.push((pending_client, connection, request, response_tx));
                        continue;
                    }
                    // The newly computed list starts on its first page.
                    if let EngineRequest::RouteKeyEvent(route) = &mut request {
                        route.context.viewport = None;
                    }
                    let response = failed.clone().unwrap_or_else(|| {
                        backend.handle_with_refresh_cancellation(connection, request, None)
                    });
                    if !defer_pending_text(
                        &mut backend,
                        connection,
                        &response,
                        &response_tx,
                        &completion_tx,
                        &mut pending_text_replies,
                    ) {
                        let _ = response_tx.send(response);
                    }
                }
            }
            HostMessage::Disconnect { connection } => backend.disconnect(connection),
            HostMessage::Request {
                connection,
                request,
                refresh_cancellation,
                reply,
                shutdown_written,
            } => {
                if let EngineRequest::Apply(config) = &request {
                    if applying {
                        queued_applies.push_back(HostMessage::Request {
                            connection,
                            request,
                            refresh_cancellation,
                            reply,
                            shutdown_written,
                        });
                        continue;
                    }
                    if !backend.has_client(connection) {
                        let _ =
                            reply.send(EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                                code: error_code::HELLO_REQUIRED,
                            }));
                        continue;
                    }
                    match backend.prepare_apply(config.clone()) {
                        Ok(task) => {
                            let tx = completion_tx.clone();
                            let log_level = config.log_level.clone();
                            let worker_reply = reply.clone();
                            applying = true;
                            if thread::Builder::new()
                                .name("yivacy-config-prepare".into())
                                .spawn(move || {
                                    let result = task.run();
                                    let _ = tx.send(HostMessage::ApplyComplete {
                                        result,
                                        log_level,
                                        reply: worker_reply,
                                    });
                                })
                                .is_err()
                            {
                                applying = false;
                                let _ = reply.send(EngineResponse::Error(
                                    yivacy_ipc::engine::ErrorResponse {
                                        code: error_code::INTERNAL,
                                    },
                                ));
                            }
                        }
                        Err(response) => {
                            let _ = reply.send(response);
                        }
                    }
                    continue;
                }
                if let Some(client_id) = backend.deferred_key_client(connection, &request) {
                    if backend.query_pending(&client_id) {
                        pending_keys.push((client_id, connection, request, reply));
                        continue;
                    }
                    let token = Arc::new(AtomicBool::new(false));
                    match start_candidate_query(
                        &mut backend,
                        &client_id,
                        token,
                        &completion_tx,
                        None,
                    ) {
                        Ok(()) => pending_keys.push((client_id, connection, request, reply)),
                        Err(response) => {
                            let _ = reply.send(response);
                        }
                    }
                    continue;
                }
                let query_client = match &request {
                    EngineRequest::QueryCandidates { client_id, .. } => Some(Ok(client_id.clone())),
                    EngineRequest::RefreshCandidates { .. } => {
                        Some(backend.refresh_client(connection))
                    }
                    _ => None,
                };
                if let Some(query_client) = query_client {
                    let client_id = match query_client {
                        Ok(client_id) => client_id,
                        Err(response) => {
                            let _ = reply.send(response);
                            continue;
                        }
                    };
                    let cancellation =
                        refresh_cancellation.expect("query cancellation registered by pipe");
                    if let Err(response) = start_candidate_query(
                        &mut backend,
                        &client_id,
                        cancellation,
                        &completion_tx,
                        Some(reply.clone()),
                    ) {
                        let _ = reply.send(response);
                    }
                    continue;
                }
                let response = backend.handle_with_refresh_cancellation(
                    connection,
                    request,
                    refresh_cancellation,
                );
                if defer_pending_text(
                    &mut backend,
                    connection,
                    &response,
                    &reply,
                    &completion_tx,
                    &mut pending_text_replies,
                ) {
                    continue;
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
                        let _ = written.recv_timeout(Duration::from_millis(
                            parameters.shutdown_ack_timeout_ms,
                        ));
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

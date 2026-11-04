//! Windows Named Pipe transport for the engine host.
//!
//! The portable engine facade owns the host state. This process handles one
//! long-lived pipe connection per TSF bridge and short-lived settings/tool
//! connections, accepting bounded frames and routing them to that host.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use yivacy_ipc::engine::ENGINE_PIPE_NAME;

#[path = "engine_host/mod.rs"]
pub(crate) mod engine_host;

use engine_host::ConnectionId;
pub use engine_host::{Backend, BackendError, BackendOptions};
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, error_code, CandidatePageResponse,
    CandidateUpdateKind, EngineRequest, EngineResponse, KeyDecisionResponse, KeyDisposition,
    KeyRouteRequest,
};
use yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
use yivacy_winpipe::{read_frame_after_idle, read_frame_timeout, write_frame_timeout, PipeStream};

#[derive(Default)]
pub(super) struct RefreshControl {
    active: Mutex<std::collections::HashMap<String, (u64, Arc<AtomicBool>)>>,
}

impl RefreshControl {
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
}

#[derive(Clone)]
struct HostReply {
    sender: Sender<EngineResponse>,
    stream: PipeStream,
}

impl HostReply {
    fn send(&self, response: EngineResponse) -> Result<(), mpsc::SendError<EngineResponse>> {
        self.sender.send(response)
    }

    fn is_connected(&self) -> bool {
        self.stream.is_connected()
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
    max_level: u8,
}

impl Logger {
    fn new(path: Option<PathBuf>, level: &str) -> Self {
        Self {
            path,
            max_level: log_level_value(level),
        }
    }

    fn log(&self, severity: LogSeverity, message: &str) {
        if severity as u8 > self.max_level {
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
    MergeComplete {
        response: EngineResponse,
        reply: HostReply,
    },
    QueryComplete {
        client_id: String,
        result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
        reply: Option<HostReply>,
        resume_key: Option<PendingKeyRoute>,
    },
    Request {
        connection: ConnectionId,
        request: EngineRequest,
        refresh_cancellation: Option<Arc<AtomicBool>>,
        reply: HostReply,
        shutdown_written: Option<Receiver<()>>,
    },
    Disconnect {
        connection: ConnectionId,
    },
}

pub fn serve(backend: Backend, options: ServerOptions) -> Result<(), ServerError> {
    let refresh_control = Arc::new(RefreshControl::default());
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
    let completion_tx = host_tx.clone();
    let host_parameters = options.parameters.clone();
    let host_refresh_control = Arc::clone(&refresh_control);
    thread::Builder::new()
        .name("yivacy-server-host".to_owned())
        .spawn(move || {
            let clean = run_backend(
                host_parameters,
                backend,
                host_rx,
                host_logger,
                completion_tx,
                &host_refresh_control,
            );
            let _ = done_tx.send(clean);
        })?;

    let accept_tx = host_tx;
    let accept_logger = logger;
    thread::Builder::new()
        .name("yivacy-server-pipe".to_owned())
        .spawn(move || {
            accept_connections(
                options.parameters,
                &pipe_name,
                accept_tx,
                accept_logger,
                refresh_control,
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
        let query_cancellation = refresh_cancellation.clone();
        let shutdown = matches!(request, EngineRequest::Shutdown);
        let long_operation = matches!(request, EngineRequest::UserDataMerge(_));
        let (written_tx, written_rx) = if shutdown {
            let (tx, rx) = mpsc::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        let sent = tx.send(HostMessage::Request {
            connection,
            request,
            refresh_cancellation,
            reply: HostReply {
                sender: reply_tx,
                stream: stream.clone(),
            },
            shutdown_written: written_rx,
        });
        if sent.is_err() {
            if let (Some(client_id), Some(refresh_id)) = (query_client.as_deref(), refresh_id) {
                if let Some(cancellation) = query_cancellation.as_ref() {
                    cancellation.store(true, Ordering::Release);
                }
                refresh_control.finish(client_id, refresh_id);
            }
            break;
        }
        let response = if long_operation {
            reply_rx
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            reply_rx.recv_timeout(Duration::from_millis(parameters.host_reply_timeout_ms))
        };
        if let (Some(client_id), Some(refresh_id)) = (query_client.as_deref(), refresh_id) {
            if response.is_err() {
                if let Some(cancellation) = query_cancellation.as_ref() {
                    cancellation.store(true, Ordering::Release);
                }
            }
            refresh_control.finish(client_id, refresh_id);
        }
        let response = match response {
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
    stream.shutdown();
    let _ = tx.send(HostMessage::Disconnect { connection });
}

fn encode_response_frames(
    mut response: EngineResponse,
) -> impl Iterator<Item = Result<Vec<u8>, yivacy_ipc::ProtocolErrorCode>> {
    let mut rows = Vec::new().into_iter();
    let mut preview = None;
    let mut error = response.validate().err();
    if error.is_none() {
        let selectable_preview = matches!(
            &response,
            EngineResponse::Update(update)
                if update.view.candidates_selectable && update.view.commit_utf16.is_none()
        );
        if let Some(view) = response_view_mut(&mut response).filter(|view| {
            view.candidate_update == CandidateUpdateKind::Replace
                && view.candidates.len() > CANDIDATES_PER_TRANSFER_PAGE
        }) {
            rows = std::mem::take(&mut view.candidates).into_iter();
            if selectable_preview {
                let first_page = view.clone();
                preview = Some(yivacy_ipc::engine::UpdateResponse { view: first_page });
                view.candidate_update = CandidateUpdateKind::Append;
            }
        }
    }
    let mut response = Some(response);
    std::iter::from_fn(move || {
        if let Some(error) = error.take() {
            response = None;
            return Some(Err(error));
        }
        response.as_ref()?;
        let result = if let Some(mut first_page) = preview.take() {
            first_page.view.candidates = rows.by_ref().take(CANDIDATES_PER_TRANSFER_PAGE).collect();
            encode_engine_response(&EngineResponse::CandidatePreview(first_page))
        } else if rows.len() > CANDIDATES_PER_TRANSFER_PAGE {
            encode_engine_response(&EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: rows.by_ref().take(CANDIDATES_PER_TRANSFER_PAGE).collect(),
            }))
        } else {
            let mut terminal = response.take().unwrap();
            if rows.len() > 0 {
                response_view_mut(&mut terminal).unwrap().candidates = rows.by_ref().collect();
            }
            encode_engine_response(&terminal)
        };
        if result.is_err() {
            response = None;
        }
        Some(result)
    })
}

fn response_view_mut(
    response: &mut EngineResponse,
) -> Option<&mut yivacy_ipc::engine::SessionView> {
    match response {
        EngineResponse::Update(update) => Some(&mut update.view),
        EngineResponse::KeyDecision(decision) => decision.view.as_mut(),
        _ => None,
    }
}

type PendingTextReply = (
    String,
    ConnectionId,
    yivacy_ipc::engine::KeyDecisionResponse,
    HostReply,
);

struct PendingKeyRoute {
    connection: ConnectionId,
    route: KeyRouteRequest,
    reply: HostReply,
}

fn start_candidate_query(
    backend: &mut Backend,
    client_id: &str,
    cancellation: Arc<AtomicBool>,
    completion_tx: &Sender<HostMessage>,
    reply: Option<HostReply>,
    resume_key: Option<PendingKeyRoute>,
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
                resume_key,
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
    reply: &HostReply,
    completion_tx: &Sender<HostMessage>,
    pending: &mut Vec<PendingTextReply>,
) -> bool {
    let (Some(client_id), EngineResponse::KeyDecision(decision)) =
        (backend.pending_text_client(connection), response)
    else {
        return false;
    };
    let token = Arc::new(AtomicBool::new(false));
    match start_candidate_query(backend, &client_id, token, completion_tx, None, None) {
        Ok(()) => {
            pending.push((client_id, connection, decision.clone(), reply.clone()));
        }
        Err(response) => {
            let _ = reply.send(response);
        }
    }
    true
}

fn disconnect_closed_query_owners(
    backend: &mut Backend,
    client_id: &str,
    pending_text_replies: &[PendingTextReply],
    resume_key: Option<&PendingKeyRoute>,
) {
    for (pending_client, connection, _, reply) in pending_text_replies {
        if pending_client == client_id && !reply.is_connected() {
            backend.disconnect(*connection);
        }
    }
    if let Some(pending_key) = resume_key.filter(|pending_key| !pending_key.reply.is_connected()) {
        backend.disconnect(pending_key.connection);
    }
}

fn run_backend(
    parameters: yivacy_host::ServerParameters,
    mut backend: Backend,
    rx: Receiver<HostMessage>,
    logger: Logger,
    completion_tx: Sender<HostMessage>,
    refresh_control: &RefreshControl,
) -> bool {
    let mut pending_text_replies: Vec<PendingTextReply> = Vec::new();
    let mut key_query_owner = None;
    let mut maintenance = false;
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
            HostMessage::MergeComplete { response, reply } => {
                maintenance = false;
                let _ = reply.send(response);
            }
            HostMessage::QueryComplete {
                client_id,
                result,
                reply,
                resume_key,
            } => {
                disconnect_closed_query_owners(
                    &mut backend,
                    &client_id,
                    &pending_text_replies,
                    resume_key.as_ref(),
                );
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
                if let Some(pending_key) = resume_key {
                    if key_query_owner == Some(pending_key.connection) {
                        key_query_owner = None;
                    }
                    let key_response = match &response {
                        EngineResponse::Update(update)
                            if update.view.candidate_update == CandidateUpdateKind::Replace
                                && update.view.candidates_selectable =>
                        {
                            backend.handle_with_refresh_cancellation(
                                pending_key.connection,
                                EngineRequest::RouteKeyEvent(pending_key.route),
                                None,
                            )
                        }
                        EngineResponse::Error(_) => response.clone(),
                        _ => stale_key_response(),
                    };
                    if !defer_pending_text(
                        &mut backend,
                        pending_key.connection,
                        &key_response,
                        &pending_key.reply,
                        &completion_tx,
                        &mut pending_text_replies,
                    ) {
                        let _ = pending_key.reply.send(key_response);
                    }
                }
                if let Some(reply) = reply {
                    let _ = reply.send(response);
                }
            }
            HostMessage::Disconnect { connection } => {
                if let Ok(client_id) = backend.refresh_client(connection) {
                    refresh_control.disconnect(&client_id);
                }
                backend.disconnect(connection);
            }
            HostMessage::Request {
                connection,
                request,
                refresh_cancellation,
                reply,
                shutdown_written,
            } => {
                let management = matches!(
                    &request,
                    EngineRequest::UserDataMerge(_)
                        | EngineRequest::UserDataExport(_)
                        | EngineRequest::UserDictionaryPage(_)
                        | EngineRequest::UserDictionaryDelete(_)
                        | EngineRequest::UserDictionaryClear(_)
                        | EngineRequest::Shutdown
                );
                if maintenance && management {
                    let _ = reply.send(EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                        code: error_code::MAINTENANCE_BUSY,
                    }));
                    continue;
                }
                if let EngineRequest::UserDataMerge(merge) = &request {
                    let learning = match backend.prepare_merge(connection, merge) {
                        Ok(learning) => learning,
                        Err(response) => {
                            let _ = reply.send(response);
                            continue;
                        }
                    };
                    let input = merge.input_path.clone();
                    let completed = completion_tx.clone();
                    let worker_reply = reply.clone();
                    match thread::Builder::new()
                        .name("yivacy-user-merge".into())
                        .spawn(move || {
                            let result = std::fs::read(input)
                                .map_err(|_| {
                                    yivacy_engine::YivacyError::new(yivacy_engine::ErrorCode::Io)
                                })
                                .and_then(|bytes| learning.merge_json(&bytes));
                            let response = match result {
                                Ok(report) => {
                                    let counts = |value: yivacy_engine::MergeCounts| {
                                        yivacy_ipc::engine::MergeCounts {
                                            added: value.added,
                                            updated: value.updated,
                                            unchanged: value.unchanged,
                                        }
                                    };
                                    EngineResponse::UserDataMerged(
                                        yivacy_ipc::engine::UserDataMergeReport {
                                            permanent: counts(report.permanent),
                                            frequency: counts(report.frequency),
                                            context_unigrams: counts(report.context_unigrams),
                                            context_bigrams: counts(report.context_bigrams),
                                            reading_conflicts: report.reading_conflicts,
                                        },
                                    )
                                }
                                Err(error) => {
                                    EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                                        code: error.code().as_u32(),
                                    })
                                }
                            };
                            let _ = completed.send(HostMessage::MergeComplete {
                                response,
                                reply: worker_reply,
                            });
                        }) {
                        Ok(_) => maintenance = true,
                        Err(_) => {
                            let _ = reply.send(EngineResponse::Error(
                                yivacy_ipc::engine::ErrorResponse {
                                    code: error_code::INTERNAL,
                                },
                            ));
                        }
                    }
                    continue;
                }
                let pending_key = match &request {
                    EngineRequest::RouteKeyEvent(route)
                        if !route.context.navigation_pending
                            && backend.key_requires_candidates(connection, route) =>
                    {
                        Some(route.clone())
                    }
                    _ => None,
                };
                if let Some(route) = pending_key {
                    let client_id = match backend.refresh_client(connection) {
                        Ok(client_id) => client_id,
                        Err(response) => {
                            let _ = reply.send(response);
                            continue;
                        }
                    };
                    let resume_key = PendingKeyRoute {
                        connection,
                        route,
                        reply: reply.clone(),
                    };
                    match start_candidate_query(
                        &mut backend,
                        &client_id,
                        Arc::new(AtomicBool::new(false)),
                        &completion_tx,
                        None,
                        Some(resume_key),
                    ) {
                        Ok(()) => key_query_owner = Some(connection),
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
                    let key_query_active = key_query_owner
                        .into_iter()
                        .chain(pending_text_replies.iter().map(|(_, owner, _, _)| *owner))
                        .any(|owner| {
                            backend.refresh_client(owner).as_deref() == Ok(client_id.as_str())
                        });
                    if key_query_active || cancellation.load(Ordering::Acquire) {
                        // Only live background work can replace a query, and keys take priority.
                        let _ = reply.send(backend.finish_query(&client_id, Ok(None)));
                        continue;
                    }
                    if let Err(response) = start_candidate_query(
                        &mut backend,
                        &client_id,
                        cancellation,
                        &completion_tx,
                        Some(reply.clone()),
                        None,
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

fn stale_key_response() -> EngineResponse {
    EngineResponse::KeyDecision(KeyDecisionResponse {
        disposition: KeyDisposition::Consume,
        effect: None,
        view: None,
    })
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(server);
}

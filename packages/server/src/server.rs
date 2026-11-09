//! Windows Named Pipe transport for the engine host.
//!
//! The portable engine facade owns the host state. This process handles one
//! long-lived pipe connection per TSF bridge and short-lived settings/tool
//! connections, accepting bounded frames and routing them to that host.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use yivacy_ipc::engine::ENGINE_PIPE_NAME;

#[path = "engine_host/mod.rs"]
pub(crate) mod engine_host;

use engine_host::ConnectionId;
pub use engine_host::{Backend, BackendOptions};
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, error_code, CandidatePageResponse,
    CandidateUpdateKind, EngineRequest, EngineResponse, KeyDecisionResponse, KeyDisposition,
    KeyRouteRequest,
};
use yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
use yivacy_winpipe::{read_frame_after_idle, read_frame_timeout, write_frame_timeout, PipeStream};

#[derive(Clone)]
struct HostReply {
    sender: Sender<EngineResponse>,
    stream: PipeStream,
    process_id: u32,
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
        owner: ConnectionId,
        result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
        refresh_cancellation: Option<Arc<AtomicBool>>,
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
    let logger = Logger::new(options.log_path, &options.log_level);
    logger.log(
        LogSeverity::Info,
        &format!("listening on engine pipe {ENGINE_PIPE_NAME}"),
    );

    let (host_tx, host_rx) = mpsc::channel::<HostMessage>();
    let (done_tx, done_rx) = mpsc::channel::<bool>();
    let host_logger = logger.clone();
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
                completion_tx,
            );
            let _ = done_tx.send(clean);
        })?;

    let accept_tx = host_tx;
    let accept_logger = logger;
    thread::Builder::new()
        .name("yivacy-server-pipe".to_owned())
        .spawn(move || accept_connections(options.parameters, accept_tx, accept_logger))?;

    match done_rx.recv() {
        Ok(true) => Ok(()),
        Ok(false) | Err(_) => Err(ServerError::HostStopped),
    }
}

fn accept_connections(
    parameters: yivacy_host::ServerParameters,
    tx: Sender<HostMessage>,
    logger: Logger,
) {
    let mut first_instance = true;
    let mut next_connection: ConnectionId = 1;
    loop {
        let stream = match PipeStream::server(ENGINE_PIPE_NAME, first_instance) {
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
) {
    let process_id = match stream.client_process_id() {
        Ok(process_id) => process_id,
        Err(error) => {
            logger.log(
                LogSeverity::Warn,
                &format!("connection {connection} client process unavailable ({error})"),
            );
            return;
        }
    };
    let frame_timeout = Duration::from_millis(parameters.frame_timeout_ms);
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
        let query_cancellation = matches!(
            request,
            EngineRequest::RefreshCandidates { .. } | EngineRequest::QueryCandidates { .. }
        )
        .then(|| Arc::new(AtomicBool::new(false)));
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
            refresh_cancellation: query_cancellation.clone(),
            reply: HostReply {
                sender: reply_tx,
                stream: stream.clone(),
                process_id,
            },
            shutdown_written: written_rx,
        });
        if sent.is_err() {
            break;
        }
        let response = if long_operation {
            reply_rx
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            reply_rx.recv_timeout(Duration::from_millis(parameters.host_reply_timeout_ms))
        };
        let response = match response {
            Ok(response) => response,
            Err(_) => {
                if let Some(cancellation) = query_cancellation {
                    cancellation.store(true, Ordering::Release);
                }
                logger.log(
                    LogSeverity::Warn,
                    &format!("connection {connection} timed out"),
                );
                break;
            }
        };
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
    owner: ConnectionId,
    cancellation: Arc<AtomicBool>,
    completion_tx: &Sender<HostMessage>,
    reply: Option<HostReply>,
    resume_key: Option<PendingKeyRoute>,
) -> Result<(), EngineResponse> {
    let refresh_cancellation = reply.as_ref().map(|_| Arc::clone(&cancellation));
    let query = backend.prepare_query(owner, cancellation)?;
    let tx = completion_tx.clone();
    thread::Builder::new()
        .name("yivacy-engine-query".into())
        .spawn(move || {
            let result = query.run();
            let _ = tx.send(HostMessage::QueryComplete {
                owner,
                result,
                refresh_cancellation,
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
    pending: &mut PendingText,
) -> bool {
    let EngineResponse::KeyDecision(decision) = response else {
        return false;
    };
    if !backend.has_pending_text(connection) {
        return false;
    }
    let token = Arc::new(AtomicBool::new(false));
    match start_candidate_query(backend, connection, token, completion_tx, None, None) {
        Ok(()) => {
            pending.defer((connection, decision.clone(), reply.clone()));
        }
        Err(response) => {
            let _ = reply.send(response);
        }
    }
    true
}

fn disconnect_closed_query_owners(
    backend: &mut Backend,
    owner: ConnectionId,
    pending_text_replies: &[PendingTextReply],
    resume_key: Option<&PendingKeyRoute>,
) {
    for (connection, _, reply) in pending_text_replies {
        if *connection == owner && !reply.is_connected() {
            backend.disconnect(*connection);
        }
    }
    if let Some(pending_key) = resume_key.filter(|pending_key| !pending_key.reply.is_connected()) {
        backend.disconnect(pending_key.connection);
    }
}

/// In-flight candidate work and the one key query that owns its connection.
///
/// `refreshes` orders background refreshes per connection so a superseded
/// reply cannot replace a newer one, and its token lets a completing query
/// remove only its own entry.
#[derive(Default)]
struct QueryTracker {
    refreshes: HashMap<ConnectionId, (u64, Arc<AtomicBool>)>,
    key_owner: Option<ConnectionId>,
}

impl QueryTracker {
    /// True when live work already covers a later refresh than `refresh_id`.
    fn is_superseded(&self, owner: ConnectionId, refresh_id: u64) -> bool {
        self.refreshes
            .get(&owner)
            .is_some_and(|(current, _)| *current >= refresh_id)
    }

    fn begin_refresh(
        &mut self,
        owner: ConnectionId,
        refresh_id: u64,
        cancellation: Arc<AtomicBool>,
    ) {
        self.refreshes.insert(owner, (refresh_id, cancellation));
    }

    /// Drops the entry only when the completing query still owns it.
    fn finish(&mut self, owner: ConnectionId, cancellation: Option<&Arc<AtomicBool>>) {
        if let Some(cancellation) = cancellation {
            if self
                .refreshes
                .get(&owner)
                .is_some_and(|(_, current)| Arc::ptr_eq(current, cancellation))
            {
                self.refreshes.remove(&owner);
            }
        }
    }

    fn claim_key(&mut self, owner: ConnectionId) {
        self.key_owner = Some(owner);
    }

    fn release_key(&mut self, owner: ConnectionId) {
        if self.key_owner == Some(owner) {
            self.key_owner = None;
        }
    }

    fn key_active(&self, owner: ConnectionId) -> bool {
        self.key_owner == Some(owner)
    }

    /// Forgets in-flight work for a closed connection. Its key query, if any,
    /// releases itself when its completion arrives.
    fn drop_connection(&mut self, connection: ConnectionId) {
        self.refreshes.remove(&connection);
    }
}

/// Text replies that wait for the candidate query their connection started.
#[derive(Default)]
struct PendingText {
    replies: Vec<PendingTextReply>,
}

impl PendingText {
    fn as_slice(&self) -> &[PendingTextReply] {
        &self.replies
    }

    fn holds(&self, connection: ConnectionId) -> bool {
        self.replies
            .iter()
            .any(|(pending, _, _)| *pending == connection)
    }

    fn defer(&mut self, entry: PendingTextReply) {
        self.replies.push(entry);
    }

    /// Hands back the replies owned by `owner` that are ready to answer.
    ///
    /// `keep_owner` decides whether a reply owned by `owner` stays queued; other
    /// connections always keep theirs.
    fn take_completed(&mut self, owner: ConnectionId, keep_owner: bool) -> Vec<PendingTextReply> {
        let mut completed = Vec::new();
        for entry in std::mem::take(&mut self.replies) {
            if entry.0 != owner || keep_owner {
                self.replies.push(entry);
            } else {
                completed.push(entry);
            }
        }
        completed
    }
}

/// One long-running management task owns the backend until it reports back.
#[derive(Default)]
struct Maintenance {
    running: bool,
}

impl Maintenance {
    fn is_busy(&self) -> bool {
        self.running
    }

    fn begin(&mut self) {
        self.running = true;
    }

    fn finish(&mut self) {
        self.running = false;
    }
}

/// Shapes a deferred text reply once its candidate query settled.
fn deferred_text_reply(
    response: &EngineResponse,
    mut decision: KeyDecisionResponse,
) -> EngineResponse {
    match response {
        EngineResponse::Update(update) => {
            decision.view = Some(update.view.clone());
            EngineResponse::KeyDecision(decision)
        }
        // The partial selection was accepted before the suffix failed.
        EngineResponse::Error(error) if error.code == error_code::RESOURCE_LIMIT => {
            EngineResponse::KeyDecision(decision)
        }
        response => response.clone(),
    }
}

/// Reads and merges one export on a worker thread.
fn spawn_merge_worker(
    connection: ConnectionId,
    merge: &yivacy_ipc::engine::UserDataMergeRequest,
    backend: &mut Backend,
    reply: &HostReply,
    completion_tx: &Sender<HostMessage>,
) -> Result<(), EngineResponse> {
    let learning = backend.prepare_merge(connection, merge)?;
    let input = merge.input_path.clone();
    let completed = completion_tx.clone();
    let worker_reply = reply.clone();
    thread::Builder::new()
        .name("yivacy-user-merge".into())
        .spawn(move || {
            let result = std::fs::read(input)
                .map_err(|_| yivacy_engine::YivacyError::new(yivacy_engine::ErrorCode::Io))
                .and_then(|bytes| learning.merge_json(&bytes));
            let response = match result {
                Ok(report) => {
                    let counts =
                        |value: yivacy_engine::MergeCounts| yivacy_ipc::engine::MergeCounts {
                            added: value.added,
                            updated: value.updated,
                            unchanged: value.unchanged,
                        };
                    EngineResponse::UserDataMerged(yivacy_ipc::engine::UserDataMergeReport {
                        permanent: counts(report.permanent),
                        frequency: counts(report.frequency),
                        context_unigrams: counts(report.context_unigrams),
                        context_bigrams: counts(report.context_bigrams),
                        reading_conflicts: report.reading_conflicts,
                    })
                }
                Err(error) => EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                    code: error.code().as_u32(),
                }),
            };
            let _ = completed.send(HostMessage::MergeComplete {
                response,
                reply: worker_reply,
            });
        })
        .map(|_| ())
        .map_err(|_| {
            EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                code: error_code::INTERNAL,
            })
        })
}

fn run_backend(
    parameters: yivacy_host::ServerParameters,
    mut backend: Backend,
    rx: Receiver<HostMessage>,
    logger: Logger,
    completion_tx: Sender<HostMessage>,
) -> bool {
    let mut queries = QueryTracker::default();
    let mut pending_text = PendingText::default();
    let mut maintenance = Maintenance::default();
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
                maintenance.finish();
                let _ = reply.send(response);
            }
            HostMessage::QueryComplete {
                owner,
                result,
                refresh_cancellation,
                reply,
                resume_key,
            } => {
                queries.finish(owner, refresh_cancellation.as_ref());
                disconnect_closed_query_owners(
                    &mut backend,
                    owner,
                    pending_text.as_slice(),
                    resume_key.as_ref(),
                );
                let response = backend.finish_query(owner, result);
                let stalled = backend.has_pending_text(owner)
                    && !matches!(response, EngineResponse::Error(_));
                for (_, decision, response_tx) in pending_text.take_completed(owner, stalled) {
                    let _ = response_tx.send(deferred_text_reply(&response, decision));
                }
                if let Some(pending_key) = resume_key {
                    queries.release_key(pending_key.connection);
                    let key_response = match &response {
                        EngineResponse::Update(update)
                            if update.view.candidate_update == CandidateUpdateKind::Replace
                                && update.view.candidates_selectable =>
                        {
                            backend.handle_request(
                                pending_key.connection,
                                pending_key.reply.process_id,
                                EngineRequest::RouteKeyEvent(pending_key.route),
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
                        &mut pending_text,
                    ) {
                        let _ = pending_key.reply.send(key_response);
                    }
                }
                if let Some(reply) = reply {
                    let _ = reply.send(response);
                }
            }
            HostMessage::Disconnect { connection } => {
                queries.drop_connection(connection);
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
                if maintenance.is_busy() && management {
                    let _ = reply.send(EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                        code: error_code::MAINTENANCE_BUSY,
                    }));
                    continue;
                }
                if let EngineRequest::UserDataMerge(merge) = &request {
                    match spawn_merge_worker(
                        connection,
                        merge,
                        &mut backend,
                        &reply,
                        &completion_tx,
                    ) {
                        Ok(()) => maintenance.begin(),
                        Err(response) => {
                            let _ = reply.send(response);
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
                    let resume_key = PendingKeyRoute {
                        connection,
                        route,
                        reply: reply.clone(),
                    };
                    match start_candidate_query(
                        &mut backend,
                        connection,
                        Arc::new(AtomicBool::new(false)),
                        &completion_tx,
                        None,
                        Some(resume_key),
                    ) {
                        Ok(()) => queries.claim_key(connection),
                        Err(response) => {
                            let _ = reply.send(response);
                        }
                    }
                    continue;
                }
                let query = match &request {
                    EngineRequest::QueryCandidates {
                        client_id,
                        refresh_id,
                    } => Some((
                        backend.query_owner(reply.process_id, client_id),
                        *refresh_id,
                    )),
                    EngineRequest::RefreshCandidates { refresh_id } => {
                        Some((backend.refresh_owner(connection), *refresh_id))
                    }
                    _ => None,
                };
                if let Some((query_owner, refresh_id)) = query {
                    let owner = match query_owner {
                        Ok(owner) => owner,
                        Err(response) => {
                            let _ = reply.send(response);
                            continue;
                        }
                    };
                    let cancellation =
                        refresh_cancellation.expect("pipe created a query cancellation token");
                    let key_query_active = queries.key_active(owner) || pending_text.holds(owner);
                    if key_query_active
                        || cancellation.load(Ordering::Acquire)
                        || queries.is_superseded(owner, refresh_id)
                    {
                        // Only live background work can replace a query, and keys take priority.
                        let _ = reply.send(backend.finish_query(owner, Ok(None)));
                        continue;
                    }
                    match start_candidate_query(
                        &mut backend,
                        owner,
                        Arc::clone(&cancellation),
                        &completion_tx,
                        Some(reply.clone()),
                        None,
                    ) {
                        Ok(()) => queries.begin_refresh(owner, refresh_id, cancellation),
                        Err(response) => {
                            let _ = reply.send(response);
                        }
                    }
                    continue;
                }
                let response = backend.handle_request(connection, reply.process_id, request);
                if defer_pending_text(
                    &mut backend,
                    connection,
                    &response,
                    &reply,
                    &completion_tx,
                    &mut pending_text,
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

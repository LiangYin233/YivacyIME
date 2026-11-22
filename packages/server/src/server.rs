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

use engine_host::{error_response, ConnectionId, HostStep, HostWork, QueryId, RequestId};
pub use engine_host::{EngineHost, HostOptions};
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, error_code, CandidatePageResponse,
    CandidateUpdateKind, EngineRequest, EngineResponse,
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

    /// Logs a warning prefixed with the connection that produced it.
    fn connection_warn(&self, connection: ConnectionId, message: fmt::Arguments<'_>) {
        self.log(
            LogSeverity::Warn,
            &format!("connection {connection} {message}"),
        );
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
        request_id: RequestId,
        response: EngineResponse,
    },
    QueryComplete {
        owner: ConnectionId,
        query_id: QueryId,
        request_id: RequestId,
        result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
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

pub fn serve(host: EngineHost, options: ServerOptions) -> Result<(), ServerError> {
    let logger = Logger::new(options.log_path, &options.log_level);
    logger.log(
        LogSeverity::Info,
        &format!("listening on engine pipe {ENGINE_PIPE_NAME}"),
    );

    let (host_tx, host_rx) = mpsc::channel::<HostMessage>();
    let (done_tx, done_rx) = mpsc::channel::<bool>();
    let host_logger = logger.clone();
    let completion_tx = host_tx.clone();
    let host_parameters = options.parameters;
    thread::Builder::new()
        .name("yivacy-server-host".to_owned())
        .spawn(move || {
            let clean = run_host(host_parameters, host, host_rx, host_logger, completion_tx);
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
    yivacy_winpipe::serve_pipe_connections(
        ENGINE_PIPE_NAME,
        Duration::from_millis(parameters.accept_retry_ms),
        |error| {
            logger.log(
                LogSeverity::Error,
                &format!("engine pipe accept failed ({error})"),
            );
        },
        |connection, stream| {
            let connection_tx = tx.clone();
            let connection_logger = logger.clone();
            let connection_parameters = parameters;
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
        },
    );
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
            logger.connection_warn(
                connection,
                format_args!("client process unavailable ({error})"),
            );
            return;
        }
    };
    let frame_timeout = Duration::from_millis(parameters.frame_timeout_ms);
    let write_timeout = Duration::from_millis(parameters.write_timeout_ms);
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
                logger.connection_warn(connection, format_args!("frame read failed ({error})"));
                break;
            }
        };
        let request = match decode_engine_request(&frame) {
            Ok(request) => request,
            Err(error) => {
                logger.connection_warn(
                    connection,
                    format_args!("rejected frame ({})", error.as_u32()),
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
        let Ok(response) = reply_rx.recv() else {
            if let Some(cancellation) = query_cancellation {
                cancellation.store(true, Ordering::Release);
            }
            logger.connection_warn(connection, format_args!("host channel closed"));
            break;
        };
        let close_after_response = matches!(
            &response,
            EngineResponse::Shutdown
                | EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                    code: error_code::HELLO_REQUIRED,
                })
        );
        let encoded =
            encode_response_frames(response).map_err(|error| format!("encode {}", error.as_u32()));
        if let Err(error) = encoded.and_then(|frames| {
            frames.into_iter().try_for_each(|payload| {
                write_frame_timeout(&mut stream, &payload, write_timeout)
                    .map_err(|error| error.to_string())
            })
        }) {
            logger.connection_warn(connection, format_args!("frame write failed ({error})"));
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
) -> Result<Vec<Vec<u8>>, yivacy_ipc::ProtocolErrorCode> {
    let selectable_preview = matches!(
        &response,
        EngineResponse::Update(update)
            if update.view.candidates_selectable && update.view.commit_utf16.is_none()
    );
    let mut preview = None;
    let mut rows = Vec::new().into_iter();
    if let Some(view) = response_view_mut(&mut response).filter(|view| {
        view.candidate_update == CandidateUpdateKind::Replace
            && view.candidates.len() > CANDIDATES_PER_TRANSFER_PAGE
    }) {
        rows = std::mem::take(&mut view.candidates).into_iter();
        if selectable_preview {
            preview = Some(yivacy_ipc::engine::UpdateResponse { view: view.clone() });
            view.candidate_update = CandidateUpdateKind::Append;
        }
    }
    let mut frames = Vec::new();
    if let Some(mut first_page) = preview {
        first_page.view.candidates = rows.by_ref().take(CANDIDATES_PER_TRANSFER_PAGE).collect();
        frames.push(encode_engine_response(&EngineResponse::CandidatePreview(
            first_page,
        ))?);
    }
    while rows.len() > CANDIDATES_PER_TRANSFER_PAGE {
        frames.push(encode_engine_response(&EngineResponse::CandidatePage(
            CandidatePageResponse {
                candidates: rows.by_ref().take(CANDIDATES_PER_TRANSFER_PAGE).collect(),
            },
        ))?);
    }
    if rows.len() > 0 {
        response_view_mut(&mut response)
            .expect("a paged response exposes its view")
            .candidates = rows.collect();
    }
    frames.push(encode_engine_response(&response)?);
    Ok(frames)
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

fn disconnect_closed_query_owners(
    host: &mut EngineHost,
    owner: ConnectionId,
    pending_replies: &mut HashMap<RequestId, (ConnectionId, HostReply)>,
) {
    if pending_replies
        .values()
        .any(|(connection, reply)| *connection == owner && !reply.is_connected())
    {
        let step = host.disconnect(owner);
        dispatch_replies(step.replies, pending_replies);
        pending_replies.retain(|_, (connection, _)| *connection != owner);
    }
}

fn dispatch_replies(
    replies: Vec<(RequestId, EngineResponse)>,
    pending_replies: &mut HashMap<RequestId, (ConnectionId, HostReply)>,
) {
    for (request_id, response) in replies {
        if let Some((_, reply)) = pending_replies.remove(&request_id) {
            let _ = reply.send(response);
        }
    }
}

struct QueryJob {
    owner: ConnectionId,
    query_id: QueryId,
    request_id: RequestId,
    query: yivacy_engine::CandidateQuery,
}

struct QueryWorker {
    tx: Option<Sender<QueryJob>>,
    completion_tx: Sender<HostMessage>,
}

impl QueryWorker {
    fn new(completion_tx: Sender<HostMessage>) -> Self {
        Self {
            tx: None,
            completion_tx,
        }
    }

    fn submit(&mut self, mut job: QueryJob) -> bool {
        if let Some(tx) = &self.tx {
            match tx.send(job) {
                Ok(()) => return true,
                Err(mpsc::SendError(unsent)) => {
                    job = unsent;
                    self.tx = None;
                }
            }
        }
        let (tx, rx) = mpsc::channel::<QueryJob>();
        let completion_tx = self.completion_tx.clone();
        if thread::Builder::new()
            .name("yivacy-engine-query".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = job.query.run();
                    if completion_tx
                        .send(HostMessage::QueryComplete {
                            owner: job.owner,
                            query_id: job.query_id,
                            request_id: job.request_id,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .is_err()
        {
            return false;
        }
        if tx.send(job).is_err() {
            return false;
        }
        self.tx = Some(tx);
        true
    }
}

fn dispatch_step(
    host: &mut EngineHost,
    mut step: HostStep,
    pending_replies: &mut HashMap<RequestId, (ConnectionId, HostReply)>,
    query_worker: &mut QueryWorker,
    completion_tx: &Sender<HostMessage>,
) {
    while !step.replies.is_empty() || !step.work.is_empty() {
        dispatch_replies(std::mem::take(&mut step.replies), pending_replies);
        for work in std::mem::take(&mut step.work) {
            match work {
                HostWork::Query {
                    owner,
                    query_id,
                    request_id,
                    query,
                } => {
                    if !query_worker.submit(QueryJob {
                        owner,
                        query_id,
                        request_id,
                        query,
                    }) {
                        let recovery = host.finish_query(
                            owner,
                            query_id,
                            request_id,
                            Err(yivacy_engine::YivacyError::new(
                                yivacy_engine::ErrorCode::Internal,
                            )),
                        );
                        step.replies.extend(recovery.replies);
                        step.work.extend(recovery.work);
                    }
                }
                HostWork::Merge {
                    request_id,
                    input_path,
                    learning,
                } => {
                    let tx = completion_tx.clone();
                    if thread::Builder::new()
                        .name("yivacy-user-merge".into())
                        .spawn(move || {
                            let response = engine_host::run_merge(&learning, &input_path);
                            let _ = tx.send(HostMessage::MergeComplete {
                                request_id,
                                response,
                            });
                        })
                        .is_err()
                    {
                        let recovery =
                            host.finish_merge(request_id, error_response(error_code::INTERNAL));
                        step.replies.extend(recovery.replies);
                        step.work.extend(recovery.work);
                    }
                }
            }
        }
    }
}

fn run_host(
    parameters: yivacy_host::ServerParameters,
    mut host: EngineHost,
    rx: Receiver<HostMessage>,
    logger: Logger,
    completion_tx: Sender<HostMessage>,
) -> bool {
    let mut next_request_id: RequestId = 1;
    let mut pending_replies: HashMap<RequestId, (ConnectionId, HostReply)> = HashMap::new();
    let mut query_worker = QueryWorker::new(completion_tx.clone());
    loop {
        let Ok(message) = rx.recv() else {
            let teardown = host.shutdown();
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
            HostMessage::MergeComplete {
                request_id,
                response,
            } => {
                let step = host.finish_merge(request_id, response);
                dispatch_replies(step.replies, &mut pending_replies);
            }
            HostMessage::QueryComplete {
                owner,
                query_id,
                request_id,
                result,
            } => {
                disconnect_closed_query_owners(&mut host, owner, &mut pending_replies);
                let step = host.finish_query(owner, query_id, request_id, result);
                dispatch_step(
                    &mut host,
                    step,
                    &mut pending_replies,
                    &mut query_worker,
                    &completion_tx,
                );
            }
            HostMessage::Disconnect { connection } => {
                let step = host.disconnect(connection);
                dispatch_replies(step.replies, &mut pending_replies);
                pending_replies
                    .retain(|_, (pending_connection, _)| *pending_connection != connection);
            }
            HostMessage::Request {
                connection,
                request,
                refresh_cancellation,
                reply,
                shutdown_written,
            } => {
                let request_id = next_request_id;
                next_request_id = next_request_id.wrapping_add(1).max(1);
                let process_id = reply.process_id;
                pending_replies.insert(request_id, (connection, reply));
                let step = host.handle_request(
                    request_id,
                    connection,
                    process_id,
                    request,
                    refresh_cancellation,
                );
                if step.shutdown_requested {
                    let teardown = host.shutdown();
                    logger.log(
                        LogSeverity::Info,
                        &format!(
                            "shutdown requested by a client; released {} session(s); learning {:?}",
                            teardown.sessions_closed, teardown.learning
                        ),
                    );
                    dispatch_replies(step.replies, &mut pending_replies);
                    if let Some(written) = shutdown_written {
                        let _ = written.recv_timeout(Duration::from_millis(
                            parameters.shutdown_ack_timeout_ms,
                        ));
                    }
                    return true;
                }
                dispatch_step(
                    &mut host,
                    step,
                    &mut pending_replies,
                    &mut query_worker,
                    &completion_tx,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(server);
}

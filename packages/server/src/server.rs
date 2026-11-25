//! Windows Named Pipe transport for the engine host.
//!
//! Runs a single-thread IOCP pipe reactor that multiplexes requests per client
//! connection directly on the host thread, offloading only background candidate
//! computation to a dedicated worker thread.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
#[path = "engine_host/mod.rs"]
pub(crate) mod engine_host;

use engine_host::{ConnectionId, HostWork, QueryId, RequestId};
pub use engine_host::{EngineHost, HostOptions};
use yivacy_ipc::engine::{
    decode_engine_request_envelope, encode_framed_candidate_append_into,
    encode_framed_candidate_preview_into, encode_framed_engine_response_into, error_code,
    CandidateUpdateKind, EngineRequest, EngineResponse, ENGINE_PIPE_NAME,
};
use yivacy_ipc::CANDIDATES_PER_TRANSFER_PAGE;
use yivacy_winpipe::iocp::{
    PipeReactor, ReactorConfig, ReactorControl, ReactorHandler, ReactorWaker,
};
use yivacy_winpipe::PipeError;

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    pub log_path: Option<PathBuf>,
    pub log_level: String,
    pub parameters: yivacy_host::ServerParameters,
}

#[derive(Debug)]
pub enum ServerError {
    Io(std::io::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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

impl From<PipeError> for ServerError {
    fn from(error: PipeError) -> Self {
        match error {
            PipeError::Io(io) => Self::Io(io),
            other => Self::Io(std::io::Error::other(other.to_string())),
        }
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

struct QueryComplete {
    owner: ConnectionId,
    query_id: QueryId,
    request_id: RequestId,
    result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
}

struct QueryJob {
    owner: ConnectionId,
    query_id: QueryId,
    request_id: RequestId,
    query: yivacy_engine::CandidateQuery,
}

struct QueryWorker {
    tx: Sender<QueryJob>,
    waker: OnceLock<ReactorWaker>,
}

impl QueryWorker {
    fn spawn(
        completions: Arc<Mutex<VecDeque<QueryComplete>>>,
    ) -> Result<Arc<Self>, std::io::Error> {
        let (tx, rx) = mpsc::channel::<QueryJob>();
        let worker = Arc::new(Self {
            tx,
            waker: OnceLock::new(),
        });
        let worker_ref = Arc::clone(&worker);
        thread::Builder::new()
            .name("yivacy-engine-query".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let result = job.query.run();
                    if let Ok(mut queue) = completions.lock() {
                        queue.push_back(QueryComplete {
                            owner: job.owner,
                            query_id: job.query_id,
                            request_id: job.request_id,
                            result,
                        });
                    }
                    if let Some(waker) = worker_ref.waker.get() {
                        waker.wake();
                    }
                }
            })?;
        Ok(worker)
    }

    fn init_waker(&self, waker: impl FnOnce() -> ReactorWaker) {
        if self.waker.get().is_none() {
            let _ = self.waker.set(waker());
        }
    }

    fn submit(&self, work: HostWork) -> bool {
        self.tx
            .send(QueryJob {
                owner: work.owner,
                query_id: work.query_id,
                request_id: work.request_id,
                query: work.query,
            })
            .is_ok()
    }
}

struct PendingReply {
    connection: ConnectionId,
    wire_request_id: u64,
    allow_preview: bool,
    cancellation: Option<Arc<AtomicBool>>,
}

pub(crate) fn encode_response_frames_into(
    wire_request_id: u64,
    response: &EngineResponse,
    allow_preview: bool,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    out.clear();
    if allow_preview {
        if let EngineResponse::Update(view) = response {
            if view.candidates_selectable
                && view.commit.is_none()
                && view.candidate_update == CandidateUpdateKind::Replace
                && view.candidates.len() > CANDIDATES_PER_TRANSFER_PAGE
            {
                let (head, tail) = view.candidates.split_at(CANDIDATES_PER_TRANSFER_PAGE);
                encode_framed_candidate_preview_into(wire_request_id, view, head, out)
                    .map_err(|error| format!("encode {}", error.as_u32()))?;
                encode_framed_candidate_append_into(wire_request_id, view, tail, out)
                    .map_err(|error| format!("encode {}", error.as_u32()))?;
                return Ok(());
            }
        }
    }
    encode_framed_engine_response_into(wire_request_id, response, out)
        .map_err(|error| format!("encode {}", error.as_u32()))
}

struct ServerCore {
    parameters: yivacy_host::ServerParameters,
    host: Option<EngineHost>,
    logger: Logger,
    query_worker: Arc<QueryWorker>,
    completed_queries: Arc<Mutex<VecDeque<QueryComplete>>>,
    next_request_id: RequestId,
    pending_replies: HashMap<RequestId, PendingReply>,
    connections: HashMap<ConnectionId, u32>,
    encode_buf: Vec<u8>,
}

impl ServerCore {
    fn new(
        parameters: yivacy_host::ServerParameters,
        host: EngineHost,
        logger: Logger,
    ) -> Result<Self, ServerError> {
        let completed_queries = Arc::new(Mutex::new(VecDeque::new()));
        let query_worker = QueryWorker::spawn(Arc::clone(&completed_queries)).map_err(|error| {
            logger.log(
                LogSeverity::Error,
                "failed to spawn background candidate query worker",
            );
            ServerError::Io(error)
        })?;
        Ok(Self {
            parameters,
            host: Some(host),
            logger,
            query_worker,
            completed_queries,
            next_request_id: 1,
            pending_replies: HashMap::new(),
            connections: HashMap::new(),
            encode_buf: Vec::with_capacity(2048),
        })
    }

    fn allocate_request_id(&mut self) -> RequestId {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        id
    }

    fn send_reply(
        &mut self,
        connection: ConnectionId,
        wire_request_id: u64,
        allow_preview: bool,
        response: &EngineResponse,
        control: &mut ReactorControl<'_>,
    ) {
        let close_after_response = matches!(
            response,
            EngineResponse::Error {
                code: error_code::HELLO_REQUIRED,
            }
        );
        match encode_response_frames_into(
            wire_request_id,
            response,
            allow_preview,
            &mut self.encode_buf,
        ) {
            Ok(()) => {
                if !control.send(connection, &self.encode_buf) {
                    self.logger
                        .connection_warn(connection, format_args!("frame write failed (closed)"));
                    return;
                }
                if close_after_response {
                    control.close_after_write(connection);
                }
            }
            Err(error) => {
                self.logger
                    .connection_warn(connection, format_args!("frame write failed ({error})"));
                control.close(connection);
            }
        }
    }

    fn dispatch_request_replies(
        &mut self,
        host_request_id: RequestId,
        connection: ConnectionId,
        wire_request_id: u64,
        allow_preview: bool,
        replies: Vec<(RequestId, EngineResponse)>,
        control: &mut ReactorControl<'_>,
    ) -> bool {
        let mut current_replied = false;
        for (reply_id, response) in replies {
            if reply_id == host_request_id {
                current_replied = true;
                self.send_reply(
                    connection,
                    wire_request_id,
                    allow_preview,
                    &response,
                    control,
                );
            } else if let Some(pending) = self.pending_replies.remove(&reply_id) {
                self.send_reply(
                    pending.connection,
                    pending.wire_request_id,
                    pending.allow_preview,
                    &response,
                    control,
                );
            }
        }
        current_replied
    }

    fn dispatch_pending_replies(
        &mut self,
        replies: Vec<(RequestId, EngineResponse)>,
        control: &mut ReactorControl<'_>,
    ) {
        for (request_id, response) in replies {
            if let Some(pending) = self.pending_replies.remove(&request_id) {
                self.send_reply(
                    pending.connection,
                    pending.wire_request_id,
                    pending.allow_preview,
                    &response,
                    control,
                );
            }
        }
    }

    fn dispatch_query_work(&mut self, work: Option<HostWork>, control: &mut ReactorControl<'_>) {
        if let Some(work) = work {
            let (owner, query_id, request_id) = (work.owner, work.query_id, work.request_id);
            if !self.query_worker.submit(work) {
                if let Some(host) = self.host.as_mut() {
                    let recovery = host.finish_query(
                        owner,
                        query_id,
                        request_id,
                        Err(yivacy_engine::YivacyError::new(
                            yivacy_engine::ErrorCode::Internal,
                        )),
                    );
                    self.dispatch_pending_replies(recovery.replies, control);
                }
            }
        }
    }

    fn drain_completed_queries(&mut self, control: &mut ReactorControl<'_>) {
        loop {
            let next = self
                .completed_queries
                .lock()
                .ok()
                .and_then(|mut queue| queue.pop_front());
            let Some(completed) = next else {
                break;
            };
            if !self.connections.contains_key(&completed.owner) {
                continue;
            }
            let Some(host) = self.host.as_mut() else {
                break;
            };
            let step = host.finish_query(
                completed.owner,
                completed.query_id,
                completed.request_id,
                completed.result,
            );
            self.dispatch_pending_replies(step.replies, control);
            self.dispatch_query_work(step.work, control);
        }
    }
}

impl ReactorHandler for ServerCore {
    fn on_connect(&mut self, connection: u64, client_pid: u32, control: &mut ReactorControl<'_>) {
        self.query_worker.init_waker(|| control.waker());
        self.connections.insert(connection, client_pid);
    }

    fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
        let envelope = match decode_engine_request_envelope(frame) {
            Ok(envelope) => envelope,
            Err(error) => {
                self.logger.connection_warn(
                    connection,
                    format_args!("rejected frame ({})", error.as_u32()),
                );
                control.close(connection);
                return;
            }
        };
        let Some(&process_id) = self.connections.get(&connection) else {
            control.close(connection);
            return;
        };
        let allow_preview = matches!(envelope.request, EngineRequest::QueryCandidates { .. });
        let cancellation = allow_preview.then(|| Arc::new(AtomicBool::new(false)));
        let host_request_id = self.allocate_request_id();
        let Some(host) = self.host.as_mut() else {
            control.close(connection);
            return;
        };
        let step = host.handle_request(
            host_request_id,
            connection,
            process_id,
            envelope.request,
            cancellation.clone(),
        );
        if step.shutdown_requested {
            let teardown = self.host.take().expect("host checked").shutdown();
            self.logger.log(
                LogSeverity::Info,
                &format!(
                    "shutdown requested by a client; released {} session(s); learning {:?}",
                    teardown.sessions_closed, teardown.learning
                ),
            );
            self.dispatch_request_replies(
                host_request_id,
                connection,
                envelope.request_id,
                false,
                step.replies,
                control,
            );
            control.shutdown_after_flush(
                connection,
                Duration::from_millis(self.parameters.shutdown_ack_timeout_ms),
            );
            return;
        }

        let current_replied = self.dispatch_request_replies(
            host_request_id,
            connection,
            envelope.request_id,
            allow_preview,
            step.replies,
            control,
        );
        if !current_replied {
            self.pending_replies.insert(
                host_request_id,
                PendingReply {
                    connection,
                    wire_request_id: envelope.request_id,
                    allow_preview,
                    cancellation,
                },
            );
        }
        self.dispatch_query_work(step.work, control);
    }

    fn on_disconnect(&mut self, connection: u64, control: &mut ReactorControl<'_>) {
        self.connections.remove(&connection);
        self.pending_replies.retain(|_, pending| {
            if pending.connection == connection {
                if let Some(cancellation) = &pending.cancellation {
                    cancellation.store(true, Ordering::Release);
                }
                false
            } else {
                true
            }
        });
        if let Some(host) = self.host.as_mut() {
            let step = host.disconnect(connection);
            self.dispatch_pending_replies(step.replies, control);
        }
    }

    fn on_wake(&mut self, control: &mut ReactorControl<'_>) {
        self.drain_completed_queries(control);
    }

    fn on_accept_error(&mut self, error: &PipeError) {
        self.logger.log(
            LogSeverity::Error,
            &format!("engine pipe accept failed ({error})"),
        );
    }
}

pub fn serve(host: EngineHost, options: ServerOptions) -> Result<(), ServerError> {
    let logger = Logger::new(options.log_path, &options.log_level);
    logger.log(
        LogSeverity::Info,
        &format!("listening on engine pipe {ENGINE_PIPE_NAME}"),
    );

    let frame_timeout = Duration::from_millis(options.parameters.frame_timeout_ms);
    let config = ReactorConfig {
        pipe_name: ENGINE_PIPE_NAME.to_owned(),
        first_instance: true,
        accept_retry: Duration::from_millis(options.parameters.accept_retry_ms),
        first_frame_timeout: Some(frame_timeout),
        inter_frame_timeout: Some(frame_timeout),
        write_timeout: Duration::from_millis(options.parameters.write_timeout_ms),
    };
    let mut core = ServerCore::new(options.parameters, host, logger.clone())?;
    let result = PipeReactor::run(config, &mut core);
    if let Err(error) = result {
        if let Some(host) = core.host.take() {
            let teardown = host.shutdown();
            logger.log(
                LogSeverity::Error,
                &format!(
                    "engine pipe reactor exited ({error}); released {} session(s); learning {:?}",
                    teardown.sessions_closed, teardown.learning
                ),
            );
        }
        return Err(ServerError::from(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(server);
}

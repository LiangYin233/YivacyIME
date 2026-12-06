//! Windows Named Pipe transport for the engine host.
//!
//! Runs a single-thread IOCP pipe reactor that multiplexes TSF, UI, and control
//! connections directly on the host thread, offloading candidate computation
//! and bulk dictionary transfers.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
#[path = "engine_host/mod.rs"]
pub(crate) mod engine_host;

use engine_host::{ConnectionId, HostPush, HostStep, HostWork, QueryId, RequestId};
pub use engine_host::{EngineHost, HostOptions, UiOpenTarget};
use yivacy_ipc::engine::{
    decode_engine_request_envelope, encode_framed_engine_response_into,
    encode_framed_ui_push_append_into, encode_framed_ui_push_snapshot_into, error_code, ClientRole,
    EngineRequest, EngineResponse, ENGINE_PIPE_NAME,
};
use yivacy_ipc::{ProtocolErrorCode, UiPush, CANDIDATES_PER_TRANSFER_PAGE};
use yivacy_winpipe::iocp::{
    PipeReactor, ReactorConfig, ReactorControl, ReactorHandler, ReactorWaker,
};
#[cfg(not(test))]
use yivacy_winpipe::process_image_path;
use yivacy_winpipe::{is_process_app_container, PipeError};

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    pub log_path: Option<PathBuf>,
    pub logs_dir: Option<PathBuf>,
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
    result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
}

struct QueryJob {
    owner: ConnectionId,
    query_id: QueryId,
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
                query: work.query,
            })
            .is_ok()
    }
}

struct PendingReply {
    connection: ConnectionId,
    wire_request_id: u64,
}

struct DictionaryTransfer {
    request_id: RequestId,
    response: mpsc::Receiver<EngineResponse>,
    worker: thread::JoinHandle<()>,
}

pub(crate) fn encode_ui_push_frames_into(push: &UiPush, out: &mut Vec<u8>) -> Result<(), String> {
    out.clear();
    if let UiPush::Snapshot(snapshot) = push {
        if snapshot.visible && snapshot.candidates.len() > CANDIDATES_PER_TRANSFER_PAGE {
            let (head, tail) = snapshot.candidates.split_at(CANDIDATES_PER_TRANSFER_PAGE);
            encode_framed_ui_push_snapshot_into(snapshot, head, out)
                .map_err(|error| format!("encode {}", error.as_u32()))?;
            encode_framed_ui_push_append_into(tail, out)
                .map_err(|error| format!("encode {}", error.as_u32()))?;
            return Ok(());
        }
    }
    encode_framed_engine_response_into(0, &EngineResponse::UiPush(push.clone()), out)
        .map_err(|error| format!("encode {}", error.as_u32()))
}

fn verify_ui_client_identity(pid: u32) -> bool {
    if !matches!(is_process_app_container(pid), Ok(false)) {
        return false;
    }
    #[cfg(not(test))]
    {
        let Ok(client_path) = process_image_path(pid) else {
            return false;
        };
        let Some(expected) = crate::sibling_ui_executable() else {
            return false;
        };
        paths_match(&client_path, &expected)
    }
    #[cfg(test)]
    true
}

#[cfg(not(test))]
fn paths_match(left: &std::path::Path, right: &std::path::Path) -> bool {
    let left_canon = std::fs::canonicalize(left);
    let right_canon = std::fs::canonicalize(right);
    match (left_canon, right_canon) {
        (Ok(a), Ok(b)) => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => left
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy()),
    }
}

struct ServerCore {
    parameters: yivacy_host::ServerParameters,
    logs_dir: Option<PathBuf>,
    host: Option<EngineHost>,
    logger: Logger,
    query_worker: Arc<QueryWorker>,
    completed_queries: Arc<Mutex<VecDeque<QueryComplete>>>,
    dictionary_transfer: Option<DictionaryTransfer>,
    next_request_id: RequestId,
    pending_replies: HashMap<RequestId, PendingReply>,
    connections: HashMap<ConnectionId, u32>,
    encode_buf: Vec<u8>,
}

impl ServerCore {
    fn new(
        parameters: yivacy_host::ServerParameters,
        logs_dir: Option<PathBuf>,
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
            logs_dir,
            host: Some(host),
            logger,
            query_worker,
            completed_queries,
            dictionary_transfer: None,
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

    fn join_dictionary_transfer(&mut self) {
        if let Some(transfer) = self.dictionary_transfer.take() {
            let _ = transfer.worker.join();
        }
    }

    fn send_response(
        &mut self,
        connection: ConnectionId,
        wire_request_id: u64,
        response: &EngineResponse,
        control: &mut ReactorControl<'_>,
    ) {
        if !self.connections.contains_key(&connection) {
            return;
        }
        let close_after_response = matches!(
            response,
            EngineResponse::Error {
                code: error_code::HELLO_REQUIRED,
            }
        );
        self.encode_buf.clear();
        match encode_framed_engine_response_into(wire_request_id, response, &mut self.encode_buf) {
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
                self.logger.connection_warn(
                    connection,
                    format_args!("frame write failed ({})", error.as_u32()),
                );
                control.close(connection);
            }
        }
    }

    fn send_pushes(&mut self, pushes: Vec<HostPush>, control: &mut ReactorControl<'_>) {
        for push in pushes {
            match push {
                HostPush::Tsf {
                    connection,
                    response,
                } => {
                    self.send_response(connection, 0, &response, control);
                }
                HostPush::Ui { connection, push } => {
                    if !self.connections.contains_key(&connection) {
                        continue;
                    }
                    match encode_ui_push_frames_into(&push, &mut self.encode_buf) {
                        Ok(()) => {
                            if !control.send(connection, &self.encode_buf) {
                                self.logger.connection_warn(
                                    connection,
                                    format_args!("ui push write failed (closed)"),
                                );
                            }
                        }
                        Err(error) => {
                            self.logger.connection_warn(
                                connection,
                                format_args!("ui push encode failed ({error})"),
                            );
                            control.close(connection);
                        }
                    }
                }
            }
        }
    }

    fn dispatch_step(
        &mut self,
        current: Option<(RequestId, ConnectionId, u64)>,
        step: HostStep,
        control: &mut ReactorControl<'_>,
    ) {
        if step.shutdown_requested {
            if let Some(host) = self.host.take() {
                let teardown = host.shutdown();
                self.logger.log(
                    LogSeverity::Info,
                    &format!(
                        "shutdown requested by a client; released {} session(s); learning {:?}",
                        teardown.sessions_closed, teardown.learning
                    ),
                );
            }
            self.send_pushes(step.pushes, control);
            for (reply_id, response) in step.replies {
                if let Some((host_request_id, conn, wire_id)) = current {
                    if reply_id == host_request_id && wire_id != 0 {
                        self.send_response(conn, wire_id, &response, control);
                    }
                }
            }
            if let Some((_, conn, _)) = current {
                control.shutdown_after_flush(
                    conn,
                    Duration::from_millis(self.parameters.shutdown_ack_timeout_ms),
                );
            }
            return;
        }

        let mut current_replied = false;
        for (reply_id, response) in step.replies {
            if let Some((host_request_id, conn, wire_id)) = current {
                if reply_id == host_request_id {
                    current_replied = true;
                    if wire_id != 0 {
                        self.send_response(conn, wire_id, &response, control);
                    }
                    continue;
                }
            }
            if let Some(pending) = self.pending_replies.remove(&reply_id) {
                if pending.wire_request_id != 0 {
                    self.send_response(
                        pending.connection,
                        pending.wire_request_id,
                        &response,
                        control,
                    );
                }
            }
        }
        if let Some((host_request_id, connection, wire_request_id)) = current {
            if !current_replied && wire_request_id != 0 {
                self.pending_replies.insert(
                    host_request_id,
                    PendingReply {
                        connection,
                        wire_request_id,
                    },
                );
            }
        }

        self.send_pushes(step.pushes, control);
        for conn in step.close_connections {
            self.connections.remove(&conn);
            self.pending_replies
                .retain(|_, pending| pending.connection != conn);
            control.close(conn);
        }
        if let Some(target) = step.spawn_ui {
            crate::spawn_ui_process(self.logs_dir.as_deref(), Some(target));
        }
        if let Some(work) = step.work {
            let (owner, query_id) = (work.owner, work.query_id);
            if !self.query_worker.submit(work) {
                if let Some(host) = self.host.as_mut() {
                    let recovery = host.finish_query(
                        owner,
                        query_id,
                        Err(yivacy_engine::YivacyError::new(
                            yivacy_engine::ErrorCode::Internal,
                        )),
                    );
                    self.dispatch_step(None, recovery, control);
                }
            }
        }
        if let (Some(transfer), Some((request_id, _, wire_id))) =
            (step.dictionary_transfer, current)
        {
            if wire_id == 0 {
                return;
            }
            let failure = if self.dictionary_transfer.is_some() {
                error_code::RESOURCE_LIMIT
            } else {
                let (sender, response) = mpsc::channel();
                let waker = control.waker();
                let worker = thread::Builder::new()
                    .name("yivacy-dictionary-transfer".into())
                    .spawn(move || {
                        let _ = sender.send(transfer.run());
                        waker.wake();
                    });
                match worker {
                    Ok(worker) => {
                        self.dictionary_transfer = Some(DictionaryTransfer {
                            request_id,
                            response,
                            worker,
                        });
                        return;
                    }
                    Err(_) => error_code::INTERNAL,
                }
            };
            self.reply_to_transfer(request_id, EngineResponse::Error { code: failure }, control);
        }
    }

    fn reply_to_transfer(
        &mut self,
        request_id: RequestId,
        response: EngineResponse,
        control: &mut ReactorControl<'_>,
    ) {
        if let Some(reply) = self.pending_replies.remove(&request_id) {
            self.send_response(reply.connection, reply.wire_request_id, &response, control);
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
            let step = host.finish_query(completed.owner, completed.query_id, completed.result);
            self.dispatch_step(None, step, control);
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
        if matches!(
            envelope.request,
            EngineRequest::Hello {
                role: ClientRole::Ui,
                ..
            }
        ) && !verify_ui_client_identity(process_id)
        {
            self.logger.connection_warn(
                connection,
                format_args!("rejected UI hello from pid {process_id}"),
            );
            let response = EngineResponse::Error {
                code: ProtocolErrorCode::InvalidPayload.as_u32(),
            };
            if envelope.request_id != 0 {
                self.send_response(connection, envelope.request_id, &response, control);
            }
            self.connections.remove(&connection);
            control.close_after_write(connection);
            return;
        }
        let host_request_id = self.allocate_request_id();
        let Some(host) = self.host.as_mut() else {
            control.close(connection);
            return;
        };
        let step = host.handle_request(host_request_id, connection, process_id, envelope.request);
        self.dispatch_step(
            Some((host_request_id, connection, envelope.request_id)),
            step,
            control,
        );
    }

    fn on_disconnect(&mut self, connection: u64, control: &mut ReactorControl<'_>) {
        self.connections.remove(&connection);
        self.pending_replies
            .retain(|_, pending| pending.connection != connection);
        if let Some(host) = self.host.as_mut() {
            let step = host.disconnect(connection);
            self.dispatch_step(None, step, control);
        }
    }

    fn on_wake(&mut self, control: &mut ReactorControl<'_>) {
        self.drain_completed_queries(control);
        let ready = self.dictionary_transfer.as_ref().and_then(|transfer| {
            match transfer.response.try_recv() {
                Ok(response) => Some(response),
                Err(mpsc::TryRecvError::Disconnected) => Some(EngineResponse::Error {
                    code: error_code::INTERNAL,
                }),
                Err(mpsc::TryRecvError::Empty) => None,
            }
            .map(|response| (transfer.request_id, response))
        });
        if let Some((request_id, response)) = ready {
            self.reply_to_transfer(request_id, response, control);
            self.join_dictionary_transfer();
        }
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
    let mut core = ServerCore::new(options.parameters, options.logs_dir, host, logger.clone())?;
    let result = PipeReactor::run(config, &mut core);
    // The reactor has completed its bounded flush and shutdown before this wait.
    core.join_dictionary_transfer();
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

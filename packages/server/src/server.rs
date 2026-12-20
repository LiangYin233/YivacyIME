//! Windows Named Pipe transport for the engine host.
//!
//! Runs a single-thread IOCP pipe reactor that multiplexes TSF, UI, and control
//! connections directly on the host thread, offloading candidate computation.

use crate::host::{ConnectionId, EngineHost, HostPush, HostStep, HostWork, QueryId, ReplyTarget};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use yivacy_ipc::engine::{
    decode_engine_request_frame, encode_framed_engine_response_into, encode_ui_push_frames_into,
    error_code, ClientRole, EngineRequest, EngineResponse, ENGINE_PIPE_NAME,
};
use yivacy_ipc::ProtocolErrorCode;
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

/// Flattens one [`PipeError`] into the `io::Error` reported by [`serve`].
fn pipe_to_io(error: PipeError) -> io::Error {
    match error {
        PipeError::Io(io) => io,
        other => io::Error::other(other.to_string()),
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

struct QueryWorkerState {
    pending: Option<HostWork>,
    latest_submitted: HashMap<ConnectionId, (QueryId, u64)>,
    shutdown: bool,
}

struct QueryWorker {
    state: Mutex<QueryWorkerState>,
    notify: Condvar,
    waker: OnceLock<ReactorWaker>,
}

impl QueryWorker {
    fn spawn(
        completions: Arc<Mutex<VecDeque<QueryComplete>>>,
    ) -> Result<Arc<Self>, std::io::Error> {
        let worker = Arc::new(Self {
            state: Mutex::new(QueryWorkerState {
                pending: None,
                latest_submitted: HashMap::new(),
                shutdown: false,
            }),
            notify: Condvar::new(),
            waker: OnceLock::new(),
        });
        let worker_ref = Arc::clone(&worker);
        thread::Builder::new()
            .name("yivacy-engine-query".into())
            .spawn(move || loop {
                let work = {
                    let mut state = worker_ref.state.lock().expect("query worker lock poisoned");
                    loop {
                        if let Some(work) = state.pending.take() {
                            break work;
                        }
                        if state.shutdown {
                            return;
                        }
                        state = worker_ref
                            .notify
                            .wait(state)
                            .expect("query worker lock poisoned");
                    }
                };
                let (owner, query_id) = (work.owner, work.query_id);
                let result = if work.query.is_cancelled() {
                    Ok(None)
                } else {
                    work.query.run()
                };
                let should_deliver = {
                    let state = worker_ref.state.lock().expect("query worker lock poisoned");
                    state
                        .latest_submitted
                        .get(&owner)
                        .is_some_and(|&(latest_id, _)| latest_id == query_id)
                };
                if !should_deliver {
                    continue;
                }
                if let Ok(mut queue) = completions.lock() {
                    queue.push_back(QueryComplete {
                        owner,
                        query_id,
                        result,
                    });
                }
                if let Some(waker) = worker_ref.waker.get() {
                    waker.wake();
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
        let mut state = self.state.lock().expect("query worker lock poisoned");
        if state.shutdown {
            work.query
                .cancellation_token()
                .store(true, AtomicOrdering::Release);
            return false;
        }
        state
            .latest_submitted
            .insert(work.owner, (work.query_id, work.query.revision()));
        if let Some(replaced) = state.pending.replace(work) {
            replaced
                .query
                .cancellation_token()
                .store(true, AtomicOrdering::Release);
        }
        self.notify.notify_one();
        true
    }

    fn cancel_pending_for(&self, owner: ConnectionId) {
        let mut state = self.state.lock().expect("query worker lock poisoned");
        state.latest_submitted.remove(&owner);
        if state
            .pending
            .as_ref()
            .is_some_and(|work| work.owner == owner)
        {
            if let Some(pending) = state.pending.take() {
                pending
                    .query
                    .cancellation_token()
                    .store(true, AtomicOrdering::Release);
            }
        }
    }

    fn shutdown(&self) {
        let mut state = self.state.lock().expect("query worker lock poisoned");
        state.shutdown = true;
        state.latest_submitted.clear();
        if let Some(pending) = state.pending.take() {
            pending
                .query
                .cancellation_token()
                .store(true, AtomicOrdering::Release);
        }
        self.notify.notify_all();
    }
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
    connections: HashMap<ConnectionId, u32>,
    encode_buf: Vec<u8>,
}

impl ServerCore {
    fn new(
        parameters: yivacy_host::ServerParameters,
        logs_dir: Option<PathBuf>,
        host: EngineHost,
        logger: Logger,
    ) -> Result<Self, io::Error> {
        let completed_queries = Arc::new(Mutex::new(VecDeque::new()));
        let query_worker =
            QueryWorker::spawn(Arc::clone(&completed_queries)).inspect_err(|_| {
                logger.log(
                    LogSeverity::Error,
                    "failed to spawn background candidate query worker",
                );
            })?;
        Ok(Self {
            parameters,
            logs_dir,
            host: Some(host),
            logger,
            query_worker,
            completed_queries,
            connections: HashMap::new(),
            encode_buf: Vec::with_capacity(2048),
        })
    }

    fn send_encoded(
        &mut self,
        connection: ConnectionId,
        control: &mut ReactorControl<'_>,
        write_failure: &str,
        encode_failure: &str,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), ProtocolErrorCode>,
    ) -> bool {
        if !self.connections.contains_key(&connection) {
            return false;
        }
        if let Err(error) = encode(&mut self.encode_buf) {
            self.logger.connection_warn(
                connection,
                format_args!("{encode_failure} ({})", error.as_u32()),
            );
            control.close(connection);
            return false;
        }
        if !control.send(connection, &self.encode_buf) {
            self.logger
                .connection_warn(connection, format_args!("{write_failure} (closed)"));
            return false;
        }
        true
    }

    fn send_response(
        &mut self,
        connection: ConnectionId,
        wire_request_id: u64,
        response: &EngineResponse,
        control: &mut ReactorControl<'_>,
    ) {
        let close_after_response = matches!(
            response,
            EngineResponse::Error {
                code: error_code::HELLO_REQUIRED,
            }
        );
        if self.send_encoded(
            connection,
            control,
            "frame write failed",
            "frame write failed",
            |out| {
                out.clear();
                encode_framed_engine_response_into(wire_request_id, response, out)
            },
        ) && close_after_response
        {
            control.close_after_write(connection);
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
                    self.send_encoded(
                        connection,
                        control,
                        "ui push write failed",
                        "ui push encode failed",
                        |out| encode_ui_push_frames_into(&push, out),
                    );
                }
            }
        }
    }

    fn send_replies(
        &mut self,
        replies: Vec<(ReplyTarget, EngineResponse)>,
        control: &mut ReactorControl<'_>,
    ) {
        for (target, response) in replies {
            self.send_response(target.connection, target.request_id, &response, control);
        }
    }

    fn dispatch_step(&mut self, step: HostStep, control: &mut ReactorControl<'_>) {
        if step.shutdown {
            self.query_worker.shutdown();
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
            self.send_replies(step.replies, control);
            control.shutdown_after_flush(Duration::from_millis(
                self.parameters.shutdown_ack_timeout_ms,
            ));
            return;
        }
        self.send_replies(step.replies, control);
        self.send_pushes(step.pushes, control);
        for conn in step.close_connections {
            self.query_worker.cancel_pending_for(conn);
            self.connections.remove(&conn);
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
                    self.dispatch_step(recovery, control);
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
            let step = host.finish_query(completed.owner, completed.query_id, completed.result);
            self.dispatch_step(step, control);
        }
    }
}

impl ReactorHandler for ServerCore {
    fn on_connect(&mut self, connection: u64, client_pid: u32, control: &mut ReactorControl<'_>) {
        self.query_worker.init_waker(|| control.waker());
        self.connections.insert(connection, client_pid);
    }

    fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
        let (wire_request_id, request) = match decode_engine_request_frame(frame) {
            Ok(decoded) => decoded,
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
            request,
            EngineRequest::Hello {
                role: ClientRole::Ui,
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
            if wire_request_id != 0 {
                self.send_response(connection, wire_request_id, &response, control);
            }
            self.connections.remove(&connection);
            control.close_after_write(connection);
            return;
        }
        let Some(host) = self.host.as_mut() else {
            control.close(connection);
            return;
        };
        let step = host.handle_request(wire_request_id, connection, process_id, request);
        self.dispatch_step(step, control);
    }

    fn on_disconnect(&mut self, connection: u64, control: &mut ReactorControl<'_>) {
        self.query_worker.cancel_pending_for(connection);
        self.connections.remove(&connection);
        if let Some(host) = self.host.as_mut() {
            let step = host.disconnect(connection);
            self.dispatch_step(step, control);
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

pub fn serve(host: EngineHost, options: ServerOptions) -> Result<(), io::Error> {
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
    if let Err(error) = result {
        core.query_worker.shutdown();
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
        return Err(pipe_to_io(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(server);
}

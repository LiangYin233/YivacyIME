//! Windows Named Pipe transport for the engine host.
//!
//! Runs a single-thread IOCP pipe reactor that multiplexes TSF, UI, and control
//! connections directly on the host thread, offloading candidate computation.

use crate::host::{ConnectionId, EngineHost, HostPush, HostStep, HostWork, QueryId, ReplyTarget};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use yivacy_ipc::ProtocolErrorCode;
use yivacy_ipc::engine::{
    ClientRole, ENGINE_PIPE_NAME, EngineRequest, EngineResponse, decode_engine_request_frame,
    encode_framed_engine_response_into, encode_ui_push_frames_into, error_code,
};
use yivacy_winpipe::iocp::{
    PipeReactor, ReactorConfig, ReactorControl, ReactorHandler, ReactorWaker,
};
#[cfg(not(test))]
use yivacy_winpipe::process_image_path;
use yivacy_winpipe::{PipeError, is_process_app_container};

/// Flattens one [`PipeError`] into the `io::Error` reported by [`serve`].
fn pipe_to_io(error: PipeError) -> io::Error {
    match error {
        PipeError::Io(io) => io,
        other => io::Error::other(other.to_string()),
    }
}

struct QueryComplete {
    owner: ConnectionId,
    query_id: QueryId,
    result: Result<Option<yivacy_engine::CandidateQueryResult>, yivacy_engine::YivacyError>,
}

struct QueryWorkerState {
    pending: Option<HostWork>,
    latest: Option<(ConnectionId, QueryId)>,
    completed: Option<QueryComplete>,
    shutdown: bool,
}

struct QueryWorker {
    state: Mutex<QueryWorkerState>,
    notify: Condvar,
    waker: OnceLock<ReactorWaker>,
}

fn cancel(work: HostWork) {
    work.query
        .cancellation_token()
        .store(true, AtomicOrdering::Release);
}

impl QueryWorker {
    fn spawn() -> Result<Arc<Self>, std::io::Error> {
        let worker = Arc::new(Self {
            state: Mutex::new(QueryWorkerState {
                pending: None,
                latest: None,
                completed: None,
                shutdown: false,
            }),
            notify: Condvar::new(),
            waker: OnceLock::new(),
        });
        let worker_ref = Arc::clone(&worker);
        thread::Builder::new()
            .name("yivacy-engine-query".into())
            .spawn(move || {
                loop {
                    let work = {
                        let mut state =
                            worker_ref.state.lock().expect("query worker lock poisoned");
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
                    let delivered = {
                        let mut state =
                            worker_ref.state.lock().expect("query worker lock poisoned");
                        if state.latest == Some((owner, query_id)) {
                            state.completed = Some(QueryComplete {
                                owner,
                                query_id,
                                result,
                            });
                            true
                        } else {
                            false
                        }
                    };
                    if delivered && let Some(waker) = worker_ref.waker.get() {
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

    fn submit(&self, work: HostWork) {
        let mut state = self.state.lock().expect("query worker lock poisoned");
        if state.shutdown {
            cancel(work);
            return;
        }
        state.latest = Some((work.owner, work.query_id));
        state.completed = None;
        if let Some(replaced) = state.pending.replace(work) {
            cancel(replaced);
        }
        self.notify.notify_one();
    }

    fn take_completed(&self) -> Option<QueryComplete> {
        self.state.lock().ok()?.completed.take()
    }

    fn cancel_pending_for(&self, owner: ConnectionId) {
        let mut state = self.state.lock().expect("query worker lock poisoned");
        if state
            .latest
            .is_some_and(|(latest_owner, _)| latest_owner == owner)
        {
            state.latest = None;
        }
        if state
            .completed
            .as_ref()
            .is_some_and(|done| done.owner == owner)
        {
            state.completed = None;
        }
        if state
            .pending
            .as_ref()
            .is_some_and(|work| work.owner == owner)
            && let Some(pending) = state.pending.take()
        {
            cancel(pending);
        }
    }

    fn shutdown(&self) {
        let mut state = self.state.lock().expect("query worker lock poisoned");
        state.shutdown = true;
        state.latest = None;
        state.completed = None;
        if let Some(pending) = state.pending.take() {
            cancel(pending);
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
    shutdown_ack_timeout: Duration,
    host: Option<EngineHost>,
    query_worker: Arc<QueryWorker>,
    connections: HashMap<ConnectionId, u32>,
    encode_buf: Vec<u8>,
}

impl ServerCore {
    fn new(shutdown_ack_timeout: Duration, host: EngineHost) -> Result<Self, io::Error> {
        let query_worker = QueryWorker::spawn().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("failed to start candidate worker: {error}"),
            )
        })?;
        Ok(Self {
            shutdown_ack_timeout,
            host: Some(host),
            query_worker,
            connections: HashMap::new(),
            encode_buf: Vec::with_capacity(2048),
        })
    }

    fn send_encoded(
        &mut self,
        connection: ConnectionId,
        control: &mut ReactorControl<'_>,
        message: &str,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), ProtocolErrorCode>,
    ) -> bool {
        if let Err(error) = encode(&mut self.encode_buf) {
            log::warn!(
                "failed to encode {message} connection={connection} code={}",
                error.as_u32()
            );
            control.close(connection);
            return false;
        }
        if !control.send(connection, &self.encode_buf) {
            log::warn!("failed to send {message} connection={connection} reason=closed");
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
        if self.send_encoded(connection, control, "response", |out| {
            out.clear();
            encode_framed_engine_response_into(wire_request_id, response, out)
        }) && close_after_response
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
                    self.send_encoded(connection, control, "UI update", |out| {
                        encode_ui_push_frames_into(&push, out)
                    });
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
                log::info!(
                    "client requested shutdown sessions_closed={} learning={:?}",
                    teardown.sessions_closed,
                    teardown.learning
                );
            }
            self.send_pushes(step.pushes, control);
            self.send_replies(step.replies, control);
            control.shutdown_after_flush(self.shutdown_ack_timeout);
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
            crate::spawn_ui_process(Some(target));
        }
        if let Some(work) = step.work {
            self.query_worker.submit(work);
        }
    }

    fn drain_completed_queries(&mut self, control: &mut ReactorControl<'_>) {
        if let Some(completed) = self.query_worker.take_completed()
            && let Some(host) = self.host.as_mut()
        {
            let step = host.finish_query(completed.owner, completed.query_id, completed.result);
            self.dispatch_step(step, control);
        }
    }
}

impl ReactorHandler for ServerCore {
    fn on_connect(&mut self, connection: u64, client_pid: u32, control: &mut ReactorControl<'_>) {
        self.query_worker.init_waker(|| control.waker());
        self.connections.insert(connection, client_pid);
        log::debug!("client connected connection={connection} client_pid={client_pid}");
    }

    fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
        let (wire_request_id, request) = match decode_engine_request_frame(frame) {
            Ok(decoded) => decoded,
            Err(error) => {
                log::warn!(
                    "rejected request frame connection={connection} code={}",
                    error.as_u32()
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
            log::warn!("rejected UI handshake connection={connection} client_pid={process_id}");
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
        log::debug!("client disconnected connection={connection}");
        if let Some(host) = self.host.as_mut() {
            let step = host.disconnect(connection);
            self.dispatch_step(step, control);
        }
    }

    fn on_wake(&mut self, control: &mut ReactorControl<'_>) {
        self.drain_completed_queries(control);
    }

    fn on_accept_error(&mut self, error: &PipeError) {
        log::error!("failed to accept pipe connection: {error}");
    }
}

pub fn serve(host: EngineHost, parameters: yivacy_host::ServerParameters) -> Result<(), io::Error> {
    let frame_timeout = Duration::from_millis(parameters.frame_timeout_ms);
    let config = ReactorConfig {
        pipe_name: ENGINE_PIPE_NAME.to_owned(),
        first_instance: true,
        accept_retry: Duration::from_millis(parameters.accept_retry_ms),
        first_frame_timeout: Some(frame_timeout),
        inter_frame_timeout: Some(frame_timeout),
        write_timeout: Duration::from_millis(parameters.write_timeout_ms),
    };
    let mut core = ServerCore::new(
        Duration::from_millis(parameters.shutdown_ack_timeout_ms),
        host,
    )?;
    log::info!("starting pipe listener pipe={ENGINE_PIPE_NAME}");
    let result = PipeReactor::run(config, &mut core);
    // The reactor has completed its bounded flush and shutdown before this wait.
    if let Err(error) = result {
        core.query_worker.shutdown();
        if let Some(host) = core.host.take() {
            let teardown = host.shutdown();
            log::info!(
                "engine shutdown after listener failure sessions_closed={} learning={:?}",
                teardown.sessions_closed,
                teardown.learning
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

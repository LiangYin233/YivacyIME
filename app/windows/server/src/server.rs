//! Windows Named Pipe transport for the engine host.
//!
//! Runs an accept thread and per-connection reader/writer threads that funnel
//! events over `mpsc` to the single-threaded [`EngineHost`], offloading
//! candidate computation to a dedicated worker thread.

use crate::host::{ConnectionId, EngineHost, HostPush, HostStep, HostWork, QueryId, ReplyTarget};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use yivacy_ipc::ProtocolErrorCode;
use yivacy_ipc::engine::{
    ENGINE_PIPE_NAME, EngineResponse, decode_engine_request_frame,
    encode_framed_engine_response_into, encode_ui_push_frames_into,
};
use yivacy_winpipe::{
    PipeError, PipeListener, PipeStream, read_frame_after_idle_into, read_frame_timeout_into,
    write_preframed_batch_timeout,
};

const WRITE_QUEUE_CAPACITY: usize = 64;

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
    shutdown: bool,
}

struct QueryWorker {
    state: Mutex<QueryWorkerState>,
    notify: Condvar,
}

fn cancel(work: HostWork) {
    work.query
        .cancellation_token()
        .store(true, AtomicOrdering::Release);
}

impl QueryWorker {
    fn spawn(events: Sender<ServerEvent>) -> Result<Arc<Self>, io::Error> {
        let worker = Arc::new(Self {
            state: Mutex::new(QueryWorkerState {
                pending: None,
                latest: None,
                shutdown: false,
            }),
            notify: Condvar::new(),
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
                    let deliver = {
                        let state = worker_ref.state.lock().expect("query worker lock poisoned");
                        !state.shutdown && state.latest == Some((owner, query_id))
                    };
                    if deliver {
                        let _ = events.send(ServerEvent::QueryDone(QueryComplete {
                            owner,
                            query_id,
                            result,
                        }));
                    }
                }
            })?;
        Ok(worker)
    }

    fn submit(&self, work: HostWork) {
        let mut state = self.state.lock().expect("query worker lock poisoned");
        if state.shutdown {
            cancel(work);
            return;
        }
        state.latest = Some((work.owner, work.query_id));
        if let Some(replaced) = state.pending.replace(work) {
            cancel(replaced);
        }
        self.notify.notify_one();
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
        if let Some(pending) = state.pending.take() {
            cancel(pending);
        }
        self.notify.notify_all();
    }
}

enum WriteCmd {
    Batch(Vec<u8>),
    CloseAfterWrite,
}

enum ServerEvent {
    Connected {
        connection: ConnectionId,
        client_pid: u32,
        stream: PipeStream,
        writer: SyncSender<WriteCmd>,
        reader_thread: JoinHandle<()>,
        writer_thread: JoinHandle<()>,
    },
    Frame {
        connection: ConnectionId,
        payload: Vec<u8>,
    },
    Disconnected {
        connection: ConnectionId,
    },
    QueryDone(QueryComplete),
    AcceptError(PipeError),
}

struct ActiveConnection {
    stream: PipeStream,
    writer: Option<SyncSender<WriteCmd>>,
    reader_thread: Option<JoinHandle<()>>,
    writer_thread: Option<JoinHandle<()>>,
}

impl ActiveConnection {
    fn send_batch(&mut self, bytes: Vec<u8>) -> bool {
        let Some(writer) = &self.writer else {
            return false;
        };
        match writer.try_send(WriteCmd::Batch(bytes)) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                log::warn!("disconnecting slow pipe client (write queue full)");
                self.close_now();
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                self.close_now();
                false
            }
        }
    }

    fn close_after_write(&mut self) {
        if let Some(writer) = self.writer.take()
            && writer.try_send(WriteCmd::CloseAfterWrite).is_err()
        {
            self.stream.shutdown();
        }
    }

    fn close_now(&mut self) {
        self.writer.take();
        self.stream.shutdown();
    }
}

fn spawn_connection_threads(
    connection: ConnectionId,
    stream: PipeStream,
    events: Sender<ServerEvent>,
    frame_timeout: Duration,
    write_timeout: Duration,
) -> io::Result<(SyncSender<WriteCmd>, JoinHandle<()>, JoinHandle<()>)> {
    let (write_tx, write_rx) = mpsc::sync_channel::<WriteCmd>(WRITE_QUEUE_CAPACITY);
    let mut writer_stream = stream.clone();
    let writer_thread = thread::Builder::new()
        .name(format!("yivacy-pipe-w{connection}"))
        .spawn(move || {
            for cmd in write_rx {
                match cmd {
                    WriteCmd::Batch(bytes) => {
                        if let Err(error) =
                            write_preframed_batch_timeout(&mut writer_stream, &bytes, write_timeout)
                        {
                            log::debug!("pipe write failed connection={connection}: {error}");
                            writer_stream.shutdown();
                            break;
                        }
                    }
                    WriteCmd::CloseAfterWrite => {
                        writer_stream.shutdown();
                        break;
                    }
                }
            }
        })?;

    let mut reader_stream = stream;
    let reader_thread = thread::Builder::new()
        .name(format!("yivacy-pipe-r{connection}"))
        .spawn(move || {
            let mut buf = Vec::with_capacity(512);
            let mut first = true;
            loop {
                let read = if first {
                    first = false;
                    read_frame_timeout_into(&mut reader_stream, frame_timeout, &mut buf)
                } else {
                    read_frame_after_idle_into(&mut reader_stream, frame_timeout, &mut buf)
                };
                match read {
                    Ok(true) => {
                        let payload = std::mem::take(&mut buf);
                        if events
                            .send(ServerEvent::Frame {
                                connection,
                                payload,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Ok(false) => break,
                    Err(error) => {
                        log::debug!("pipe read ended connection={connection}: {error}");
                        break;
                    }
                }
            }
            reader_stream.shutdown();
            let _ = events.send(ServerEvent::Disconnected { connection });
        })?;

    Ok((write_tx, reader_thread, writer_thread))
}

struct ServerCore {
    host: Option<EngineHost>,
    query_worker: Arc<QueryWorker>,
    connections: HashMap<ConnectionId, ActiveConnection>,
    encode_buf: Vec<u8>,
    shutting_down: bool,
}

impl ServerCore {
    fn new(host: EngineHost, query_worker: Arc<QueryWorker>) -> Self {
        Self {
            host: Some(host),
            query_worker,
            connections: HashMap::new(),
            encode_buf: Vec::with_capacity(2048),
            shutting_down: false,
        }
    }

    fn send_encoded(
        &mut self,
        connection: ConnectionId,
        message: &str,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), ProtocolErrorCode>,
    ) {
        if let Err(error) = encode(&mut self.encode_buf) {
            log::warn!(
                "failed to encode {message} connection={connection} code={}",
                error.as_u32()
            );
            self.close_connection(connection);
            return;
        }
        let Some(active) = self.connections.get_mut(&connection) else {
            return;
        };
        let bytes = std::mem::take(&mut self.encode_buf);
        let ok = active.send_batch(bytes);
        if !ok {
            log::warn!("failed to send {message} connection={connection} reason=closed");
        }
    }

    fn send_response(
        &mut self,
        connection: ConnectionId,
        wire_request_id: u64,
        response: &EngineResponse,
    ) {
        self.send_encoded(connection, "response", |out| {
            out.clear();
            encode_framed_engine_response_into(wire_request_id, response, out)
        });
    }

    fn send_pushes(&mut self, pushes: Vec<HostPush>) {
        for push in pushes {
            match push {
                HostPush::Tsf {
                    connection,
                    response,
                } => {
                    self.send_response(connection, 0, &response);
                }
                HostPush::Ui { connection, push } => {
                    self.send_encoded(connection, "UI update", |out| {
                        encode_ui_push_frames_into(&push, out)
                    });
                }
            }
        }
    }

    fn send_replies(&mut self, replies: Vec<(ReplyTarget, EngineResponse)>) {
        for (target, response) in replies {
            self.send_response(target.connection, target.request_id, &response);
        }
    }

    fn close_connection(&mut self, connection: ConnectionId) {
        self.query_worker.cancel_pending_for(connection);
        if let Some(active) = self.connections.get_mut(&connection) {
            active.close_now();
        }
    }

    fn dispatch_step(&mut self, step: HostStep) {
        if step.shutdown {
            self.shutting_down = true;
            self.query_worker.shutdown();
            if let Some(host) = self.host.take() {
                let teardown = host.shutdown();
                log::info!(
                    "client requested shutdown sessions_closed={} learning={:?}",
                    teardown.sessions_closed,
                    teardown.learning
                );
            }
            self.send_pushes(step.pushes);
            self.send_replies(step.replies);
            return;
        }
        self.send_replies(step.replies);
        self.send_pushes(step.pushes);
        for conn in step.close_connections {
            self.close_connection(conn);
        }
        for conn in step.close_after_write {
            self.query_worker.cancel_pending_for(conn);
            if let Some(active) = self.connections.get_mut(&conn) {
                active.close_after_write();
            }
        }
        if let Some(target) = step.spawn_ui {
            crate::spawn_ui_process(Some(target));
        }
        if let Some(work) = step.work {
            self.query_worker.submit(work);
        }
    }

    fn handle_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::Connected {
                connection,
                client_pid,
                stream,
                writer,
                reader_thread,
                writer_thread,
            } => {
                self.connections.insert(
                    connection,
                    ActiveConnection {
                        stream,
                        writer: Some(writer),
                        reader_thread: Some(reader_thread),
                        writer_thread: Some(writer_thread),
                    },
                );
                if let Some(host) = self.host.as_mut() {
                    host.connect(connection, client_pid);
                }
                log::debug!("client connected connection={connection} client_pid={client_pid}");
            }
            ServerEvent::Frame {
                connection,
                payload,
            } => {
                let (wire_request_id, request) = match decode_engine_request_frame(&payload) {
                    Ok(decoded) => decoded,
                    Err(error) => {
                        log::warn!(
                            "rejected request frame connection={connection} code={}",
                            error.as_u32()
                        );
                        self.close_connection(connection);
                        return;
                    }
                };
                let Some(host) = self.host.as_mut() else {
                    self.close_connection(connection);
                    return;
                };
                let step = host.handle_request(wire_request_id, connection, request);
                self.dispatch_step(step);
            }
            ServerEvent::Disconnected { connection } => {
                self.query_worker.cancel_pending_for(connection);
                if let Some(mut active) = self.connections.remove(&connection) {
                    active.writer.take();
                    active.stream.shutdown();
                    if let Some(handle) = active.reader_thread.take() {
                        let _ = handle.join();
                    }
                    if let Some(handle) = active.writer_thread.take() {
                        let _ = handle.join();
                    }
                }
                log::debug!("client disconnected connection={connection}");
                if let Some(host) = self.host.as_mut() {
                    let step = host.disconnect(connection);
                    self.dispatch_step(step);
                }
            }
            ServerEvent::QueryDone(completed) => {
                if let Some(host) = self.host.as_mut() {
                    let step =
                        host.finish_query(completed.owner, completed.query_id, completed.result);
                    self.dispatch_step(step);
                }
            }
            ServerEvent::AcceptError(error) => {
                log::error!("failed to accept pipe connection: {error}");
            }
        }
    }

    fn flush_and_close_all(&mut self, flush_timeout: Duration) {
        let deadline = Instant::now() + flush_timeout;
        let mut writers = Vec::new();
        let mut readers = Vec::new();
        let mut streams = Vec::new();
        for (_, mut active) in self.connections.drain() {
            // Drop writer senders so writer threads flush queued frames and exit naturally.
            active.writer.take();
            if let Some(writer) = active.writer_thread.take() {
                writers.push((writer, active.stream.clone()));
            }
            if let Some(reader) = active.reader_thread.take() {
                readers.push(reader);
            }
            streams.push(active.stream);
        }
        for (writer, stream) in writers {
            while !writer.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if !writer.is_finished() {
                stream.shutdown();
            }
            let _ = writer.join();
        }
        for stream in streams {
            stream.shutdown();
        }
        for reader in readers {
            let _ = reader.join();
        }
    }
}

pub fn serve(host: EngineHost, parameters: yivacy_host::ServerParameters) -> Result<(), io::Error> {
    serve_on(host, ENGINE_PIPE_NAME.to_owned(), parameters)
}

pub(crate) fn serve_on(
    host: EngineHost,
    pipe_name: String,
    parameters: yivacy_host::ServerParameters,
) -> Result<(), io::Error> {
    let mut listener = PipeListener::bind(pipe_name.clone(), true).map_err(pipe_to_io)?;
    let stop = listener.stop_handle();
    let (event_tx, event_rx): (Sender<ServerEvent>, Receiver<ServerEvent>) = mpsc::channel();
    let query_worker = QueryWorker::spawn(event_tx.clone()).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("failed to start candidate worker: {error}"),
        )
    })?;
    let frame_timeout = Duration::from_millis(parameters.frame_timeout_ms);
    let write_timeout = Duration::from_millis(parameters.write_timeout_ms);
    let accept_retry = Duration::from_millis(parameters.accept_retry_ms);
    let shutdown_ack_timeout = Duration::from_millis(parameters.shutdown_ack_timeout_ms);

    let accept_tx = event_tx.clone();
    let accept_thread = thread::Builder::new()
        .name("yivacy-pipe-accept".into())
        .spawn(move || {
            let mut next_id: ConnectionId = 1;
            loop {
                match listener.accept() {
                    Ok(Some(stream)) => {
                        let client_pid = stream.client_process_id().unwrap_or(0);
                        let connection = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        match spawn_connection_threads(
                            connection,
                            stream.clone(),
                            accept_tx.clone(),
                            frame_timeout,
                            write_timeout,
                        ) {
                            Ok((writer, reader_thread, writer_thread)) => {
                                if let Err(mpsc::SendError(ServerEvent::Connected {
                                    stream,
                                    writer,
                                    reader_thread,
                                    writer_thread,
                                    ..
                                })) = accept_tx.send(ServerEvent::Connected {
                                    connection,
                                    client_pid,
                                    stream,
                                    writer,
                                    reader_thread,
                                    writer_thread,
                                }) {
                                    drop(writer);
                                    stream.shutdown();
                                    let _ = reader_thread.join();
                                    let _ = writer_thread.join();
                                    break;
                                }
                            }
                            Err(error) => {
                                stream.shutdown();
                                let _ =
                                    accept_tx.send(ServerEvent::AcceptError(PipeError::Io(error)));
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = accept_tx.send(ServerEvent::AcceptError(error));
                        thread::sleep(accept_retry);
                    }
                }
            }
        })?;
    drop(event_tx);

    let mut core = ServerCore::new(host, query_worker);
    log::info!("starting pipe listener pipe={pipe_name}");
    for event in &event_rx {
        core.handle_event(event);
        if core.shutting_down {
            break;
        }
    }

    stop.stop();
    let _ = accept_thread.join();
    for event in event_rx.try_iter() {
        if let ServerEvent::Connected {
            stream,
            writer,
            reader_thread,
            writer_thread,
            ..
        } = event
        {
            drop(writer);
            stream.shutdown();
            let _ = reader_thread.join();
            let _ = writer_thread.join();
        }
    }
    core.flush_and_close_all(shutdown_ack_timeout);
    core.query_worker.shutdown();
    if let Some(host) = core.host.take() {
        let teardown = host.shutdown();
        log::info!(
            "engine shutdown after listener exit sessions_closed={} learning={:?}",
            teardown.sessions_closed,
            teardown.learning
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(server);
}

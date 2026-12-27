use std::sync::{Arc, Mutex, mpsc};
#[cfg(windows)]
use std::time::Duration;

use yivacy_ipc::engine::{CandidateAction, CandidateActionRequest, EngineRequest};
#[cfg(windows)]
use yivacy_ipc::engine::{
    ClientRole, ENGINE_PIPE_NAME, EngineResponse, decode_engine_response_frame,
    encode_framed_engine_request_into,
};
use yivacy_ipc::{
    CandidateIntent, CandidateSnapshot, CandidateStateUpdate, CandidateViewport, UiPush,
};
#[cfg(windows)]
use yivacy_winpipe::{
    PipeStream, engine::handshake_with_role, read_frame_after_idle_into, write_preframed_timeout,
};

#[cfg(windows)]
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(windows)]
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(windows)]
const READ_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const WRITE_TIMEOUT: Duration = Duration::from_millis(100);
#[cfg(windows)]
const RECONNECT_RETRY: Duration = Duration::from_millis(200);
#[cfg(any(windows, test))]
const OUTBOUND_QUEUE: usize = 32;

enum UiSink {
    #[cfg(windows)]
    Pipe(mpsc::SyncSender<Vec<u8>>),
    #[cfg(test)]
    Test(mpsc::SyncSender<EngineRequest>),
}

#[derive(Clone)]
pub struct UiSender {
    sink: Arc<Mutex<Option<UiSink>>>,
}

impl UiSender {
    #[cfg(windows)]
    fn pipe(tx: mpsc::SyncSender<Vec<u8>>) -> Self {
        Self {
            sink: Arc::new(Mutex::new(Some(UiSink::Pipe(tx)))),
        }
    }

    #[cfg(test)]
    pub(crate) fn test(tx: mpsc::SyncSender<EngineRequest>) -> Self {
        Self {
            sink: Arc::new(Mutex::new(Some(UiSink::Test(tx)))),
        }
    }

    #[cfg(windows)]
    fn close(&self) {
        if let Ok(mut guard) = self.sink.lock() {
            guard.take();
        }
    }

    fn send(&self, request: EngineRequest) -> Result<(), RoutingError> {
        let guard = self.sink.lock().map_err(|_| RoutingError::Disconnected)?;
        let Some(sink) = guard.as_ref() else {
            return Err(RoutingError::Disconnected);
        };
        match sink {
            #[cfg(windows)]
            UiSink::Pipe(tx) => {
                let mut framed = Vec::with_capacity(64);
                encode_framed_engine_request_into(0, &request, &mut framed)
                    .map_err(|_| RoutingError::Invalid)?;
                tx.try_send(framed).map_err(try_send_error)
            }
            #[cfg(test)]
            UiSink::Test(tx) => tx.try_send(request).map_err(try_send_error),
        }
    }
}

#[cfg(any(windows, test))]
fn try_send_error<T>(error: mpsc::TrySendError<T>) -> RoutingError {
    match error {
        mpsc::TrySendError::Full(_) => RoutingError::Full,
        mpsc::TrySendError::Disconnected(_) => RoutingError::Disconnected,
    }
}

#[derive(Default)]
pub struct CandidateRouting {
    revision: u64,
    layout_revision: u64,
    snapshot_revision: u64,
    snapshot: Option<CandidateSnapshot>,
    server: Option<UiSender>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RoutingError {
    Invalid,
    Unavailable,
    Stale,
    Full,
    Disconnected,
}

impl CandidateRouting {
    pub fn append_candidates(&mut self, candidates: &[yivacy_ipc::CandidateItem]) -> Option<u64> {
        self.snapshot
            .as_mut()?
            .candidates
            .extend_from_slice(candidates);
        // Extending the tail keeps the opened layout generation current.
        self.revision += 1;
        Some(self.revision)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns the revision that opened the current layout generation.
    pub fn layout_revision(&self) -> u64 {
        self.layout_revision
    }

    /// Identifies the current list across caret moves and tail appends.
    pub fn snapshot_revision(&self) -> u64 {
        self.snapshot_revision
    }

    pub fn snapshot(&self) -> Option<&CandidateSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn hide_active_snapshot(&mut self) -> Option<u64> {
        let snapshot = self.snapshot.as_mut()?;
        if !snapshot.visible && !snapshot.selectable {
            return None;
        }
        snapshot.visible = false;
        snapshot.selectable = false;
        self.publish_layout_change();
        Some(self.revision)
    }

    /// A new connection invalidates the old layout. Only visible rows need a hide event.
    pub fn set_server(&mut self, server: Option<UiSender>) -> Option<u64> {
        self.server = server;
        let visible = self.snapshot.take()?.visible;
        self.publish_layout_change();
        visible.then_some(self.revision)
    }

    fn publish_layout_change(&mut self) {
        self.revision += 1;
        self.layout_revision = self.revision;
    }

    pub fn publish_snapshot(&mut self, snapshot: &CandidateSnapshot) -> u64 {
        self.publish_layout_change();
        self.snapshot_revision = self.revision;
        self.snapshot = Some(snapshot.clone());
        self.snapshot_revision
    }

    pub fn apply_snapshot(&mut self, snapshot: &CandidateSnapshot) -> Option<u64> {
        self.server.as_ref()?;
        Some(self.publish_snapshot(snapshot))
    }

    pub fn apply_state(&mut self, state: CandidateStateUpdate) -> Option<u64> {
        self.server.as_ref()?;
        let snapshot = self.snapshot.as_mut()?;
        if snapshot.visible == state.visible
            && snapshot.selectable == state.selectable
            && snapshot.anchor == state.anchor
        {
            return None;
        }
        snapshot.visible = state.visible;
        snapshot.selectable = state.selectable;
        snapshot.anchor = state.anchor;
        self.publish_layout_change();
        Some(self.revision)
    }

    pub fn route_intent(&self, intent: CandidateIntent) -> Option<CandidateIntent> {
        self.snapshot()
            .filter(|snapshot| snapshot.visible)
            .map(|_| intent)
    }

    pub(super) fn active_candidate_snapshot(
        &self,
        candidate_id: u32,
        snapshot_revision: u64,
    ) -> Result<(&CandidateSnapshot, &yivacy_ipc::CandidateItem), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if !snapshot.visible || !snapshot.selectable || snapshot_revision != self.snapshot_revision
        {
            return Err(RoutingError::Stale);
        }
        let item = snapshot
            .candidates
            .iter()
            .find(|item| item.id == candidate_id)
            .ok_or(RoutingError::Invalid)?;
        Ok((snapshot, item))
    }

    /// Validates the window's active list before sending selection to `yivacy-server`.
    pub fn send_candidate_select(
        &self,
        candidate_id: u32,
        snapshot_revision: u64,
    ) -> Result<(), RoutingError> {
        let (snapshot, _) = self.active_candidate_snapshot(candidate_id, snapshot_revision)?;
        self.send_engine_request(EngineRequest::UiSelect {
            candidate_id,
            snapshot_revision: snapshot.revision,
        })
    }

    /// Validates the window's active list before sending one user action to `yivacy-server`.
    pub fn send_candidate_action(
        &self,
        candidate_id: u32,
        snapshot_revision: u64,
        action: CandidateAction,
    ) -> Result<(), RoutingError> {
        let (snapshot, _) = self.active_candidate_snapshot(candidate_id, snapshot_revision)?;
        self.send_engine_request(EngineRequest::UiCandidateAction(CandidateActionRequest {
            candidate_id,
            snapshot_revision: snapshot.revision,
            action,
        }))
    }

    pub fn send_candidate_viewport(&self, viewport: CandidateViewport) -> Result<(), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if !snapshot.visible {
            return Err(RoutingError::Unavailable);
        }
        if viewport.generation != snapshot.generation {
            return Err(RoutingError::Stale);
        }
        if viewport.resolve(snapshot.candidates.len()).is_none() {
            return Err(RoutingError::Invalid);
        }
        self.send_engine_request(EngineRequest::UiViewport(viewport))
    }

    fn send_engine_request(&self, request: EngineRequest) -> Result<(), RoutingError> {
        let sender = self.server.as_ref().ok_or(RoutingError::Unavailable)?;
        sender.send(request)
    }
}

#[cfg(windows)]
pub enum CandidatePipeEvent {
    Connection(Option<UiSender>),
    Push(UiPush),
}

#[cfg(windows)]
pub fn start_client(
    callback: impl Fn(CandidatePipeEvent) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use std::thread;

    thread::Builder::new()
        .name("yivacy-ui-pipe".to_owned())
        .spawn(move || {
            loop {
                let Ok(mut stream) = PipeStream::connect(ENGINE_PIPE_NAME, CONNECT_TIMEOUT) else {
                    thread::sleep(RECONNECT_RETRY);
                    continue;
                };
                if handshake_with_role(
                    &mut stream,
                    ClientRole::Ui,
                    std::time::Instant::now() + HANDSHAKE_TIMEOUT,
                )
                .is_err()
                {
                    thread::sleep(RECONNECT_RETRY);
                    continue;
                }

                let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(OUTBOUND_QUEUE);
                let mut writer_stream = stream.clone();
                let writer_handle = thread::Builder::new()
                    .name("yivacy-ui-pipe-writer".to_owned())
                    .spawn(move || {
                        while let Ok(frame) = rx.recv() {
                            if write_preframed_timeout(&mut writer_stream, &frame, WRITE_TIMEOUT)
                                .is_err()
                            {
                                break;
                            }
                        }
                    });

                let sender = UiSender::pipe(tx);
                callback(CandidatePipeEvent::Connection(Some(sender.clone())));

                let mut stop_process = false;
                let mut frame = Vec::new();
                while let Ok(true) =
                    read_frame_after_idle_into(&mut stream, READ_FRAME_TIMEOUT, &mut frame)
                {
                    let Ok((request_id, response)) = decode_engine_response_frame(&frame) else {
                        break;
                    };
                    if request_id == 0
                        && let EngineResponse::UiPush(push) = response
                    {
                        let is_shutdown = matches!(push, UiPush::Shutdown);
                        callback(CandidatePipeEvent::Push(push));
                        if is_shutdown {
                            stop_process = true;
                            break;
                        }
                    }
                }

                sender.close();
                drop(stream);
                if let Ok(handle) = writer_handle {
                    let _ = handle.join();
                }
                callback(CandidatePipeEvent::Connection(None));
                if stop_process {
                    break;
                }
                thread::sleep(RECONNECT_RETRY);
            }
        })
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_pipe);
}

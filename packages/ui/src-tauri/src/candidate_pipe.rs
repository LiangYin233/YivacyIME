use std::sync::{mpsc, Arc, Mutex};
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use yivacy_ipc::engine::{
    decode_engine_response_frame, encode_framed_engine_request_into, ClientRole, EngineResponse,
    ENGINE_PIPE_NAME,
};
use yivacy_ipc::engine::{CandidateAction, CandidateActionRequest, EngineRequest};
use yivacy_ipc::{
    CandidateIntent, CandidateSnapshot, CandidateStateUpdate, CandidateViewport, UiPush,
};
#[cfg(windows)]
use yivacy_winpipe::{
    engine::handshake_with_role, read_frame_after_idle, write_preframed_timeout, PipeStream,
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

#[derive(Clone)]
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

    pub fn set_local_snapshot(&mut self, snapshot: &CandidateSnapshot) -> u64 {
        self.publish_snapshot(snapshot);
        self.snapshot_revision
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

    fn clear_snapshot(&mut self) -> bool {
        if self.snapshot.is_none() {
            return false;
        }
        let had_visible = self.snapshot.as_ref().is_some_and(|s| s.visible);
        self.publish_layout_change();
        self.snapshot = None;
        had_visible
    }

    fn publish_layout_change(&mut self) {
        self.revision += 1;
        self.layout_revision = self.revision;
    }

    fn publish_snapshot(&mut self, snapshot: &CandidateSnapshot) {
        self.publish_layout_change();
        self.snapshot_revision = self.revision;
        self.snapshot = Some(snapshot.clone());
    }

    pub fn connected(&mut self, sender: UiSender) -> bool {
        self.server = Some(sender);
        self.clear_snapshot()
    }

    pub fn disconnected(&mut self) -> bool {
        self.server = None;
        self.clear_snapshot()
    }

    pub fn apply_snapshot(&mut self, snapshot: &CandidateSnapshot) -> bool {
        if self.server.is_none() {
            return false;
        }
        self.publish_snapshot(snapshot);
        true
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

    /// Validates the window's active list before sending selection to `yivacy-server`.
    pub fn send_candidate_select(
        &self,
        candidate_id: u32,
        snapshot_revision: u64,
    ) -> Result<(), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if !snapshot.visible || !snapshot.selectable {
            return Err(RoutingError::Stale);
        }
        if snapshot_revision != self.snapshot_revision {
            return Err(RoutingError::Stale);
        }
        if !snapshot
            .candidates
            .iter()
            .any(|item| item.id == candidate_id)
        {
            return Err(RoutingError::Invalid);
        }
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
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if !snapshot.visible || !snapshot.selectable {
            return Err(RoutingError::Stale);
        }
        if snapshot_revision != self.snapshot_revision {
            return Err(RoutingError::Stale);
        }
        if !snapshot
            .candidates
            .iter()
            .any(|item| item.id == candidate_id)
        {
            return Err(RoutingError::Invalid);
        }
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
        let count = snapshot.candidates.len();
        let page_index = usize::from(viewport.page_index);
        let valid = !viewport.page_starts.is_empty()
            && viewport.page_starts.windows(2).all(|w| w[0] < w[1])
            && viewport
                .page_starts
                .get(page_index)
                .is_some_and(|&page_start| {
                    let page_start = page_start as usize;
                    let next_start = viewport
                        .page_starts
                        .get(page_index + 1)
                        .map_or(count, |&next| next as usize);
                    page_start < count
                        && next_start <= count
                        && next_start > page_start
                        && viewport
                            .selected_index
                            .is_none_or(|index| (index as usize) < next_start - page_start)
                });
        if !valid {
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
    Connected(UiSender),
    Push(UiPush),
    Disconnected,
}

#[cfg(windows)]
pub fn start_client(
    callback: impl Fn(CandidatePipeEvent) + Send + Sync + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use std::thread;

    let callback = Arc::new(callback);
    let client_id = format!("ui-{}", std::process::id());
    thread::Builder::new()
        .name("yivacy-ui-pipe".to_owned())
        .spawn(move || loop {
            let Ok(mut stream) = PipeStream::connect(ENGINE_PIPE_NAME, CONNECT_TIMEOUT) else {
                thread::sleep(RECONNECT_RETRY);
                continue;
            };
            if handshake_with_role(
                &mut stream,
                &client_id,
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
            callback(CandidatePipeEvent::Connected(sender.clone()));

            let mut stop_process = false;
            while let Ok(Some(frame)) = read_frame_after_idle(&mut stream, READ_FRAME_TIMEOUT) {
                let Ok((request_id, response)) = decode_engine_response_frame(&frame) else {
                    break;
                };
                if request_id == 0 {
                    if let EngineResponse::UiPush(push) = response {
                        let is_shutdown = matches!(push, UiPush::Shutdown);
                        callback(CandidatePipeEvent::Push(push));
                        if is_shutdown {
                            stop_process = true;
                            break;
                        }
                    }
                }
            }

            sender.close();
            drop(stream);
            if let Ok(handle) = writer_handle {
                let _ = handle.join();
            }
            callback(CandidatePipeEvent::Disconnected);
            if stop_process {
                break;
            }
            thread::sleep(RECONNECT_RETRY);
        })
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_pipe);
}

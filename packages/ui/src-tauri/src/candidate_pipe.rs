use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use yivacy_ipc::UiClientMessage;
#[cfg(windows)]
use yivacy_ipc::{
    decode_ui_client_message, encode_framed_ui_server_into, validate_identifier, CandidateIntent,
};
#[cfg(not(windows))]
use yivacy_ipc::{CandidateIntent, UiClientMessage};
use yivacy_ipc::{CandidateSnapshot, CandidateStateUpdate, CandidateViewport, UiServerMessage};
#[cfg(windows)]
use yivacy_winpipe::iocp::{
    PipeReactor, ReactorConfig, ReactorControl, ReactorHandler, ReactorWaker,
};
#[cfg(windows)]
use yivacy_winpipe::PipeError;

#[cfg(windows)]
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(windows)]
const WRITE_TIMEOUT: Duration = Duration::from_millis(100);
#[cfg(windows)]
const LISTENER_RETRY: Duration = Duration::from_millis(200);
const OUTBOUND_QUEUE: usize = 32;

#[cfg(windows)]
type OutboundQueue = Arc<Mutex<VecDeque<(u64, Vec<u8>)>>>;

#[derive(Clone)]
enum PeerSink {
    #[cfg(windows)]
    Pipe {
        connection: u64,
        outbound: OutboundQueue,
        waker: ReactorWaker,
    },
    #[cfg(test)]
    Test(std::sync::mpsc::SyncSender<UiServerMessage>),
}

#[derive(Clone)]
pub struct PeerSender {
    pub connection: u64,
    pub client_id: String,
    sender: Arc<Mutex<Option<PeerSink>>>,
}

#[derive(Default)]
pub struct CandidateRouting {
    revision: u64,
    layout_revision: u64,
    snapshot_revision: u64,
    snapshot: Option<CandidateSnapshot>,
    snapshot_owner: Option<PeerSender>,
    current_connections: HashMap<String, u64>,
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
    pub fn append_candidates(
        &mut self,
        peer: &PeerSender,
        candidates: &[yivacy_ipc::CandidateItem],
    ) -> Option<u64> {
        if self.owner_connection() != Some(peer.connection) {
            return None;
        }
        self.snapshot
            .as_mut()?
            .candidates
            .extend_from_slice(candidates);
        // A tail append extends the list without replacing the pages the
        // window already measured, so it keeps the layout generation open.
        self.revision += 1;
        Some(self.revision)
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns the revision that opened the current layout generation.
    ///
    /// A size report measured at or after this revision still describes the
    /// page the window shows; anything older measured a page that no longer
    /// exists.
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
        self.snapshot_owner = None;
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

    fn owner_connection(&self) -> Option<u64> {
        self.snapshot_owner.as_ref().map(|owner| owner.connection)
    }

    fn visible_owner(&self) -> Option<&PeerSender> {
        self.snapshot().filter(|snapshot| snapshot.visible)?;
        self.snapshot_owner.as_ref()
    }

    fn clear_snapshot(&mut self) {
        self.publish_layout_change();
        self.snapshot = None;
        self.snapshot_owner = None;
    }

    /// Advances the revision and opens a new layout generation.
    ///
    /// Every change that can invalidate a measured page goes through here: a
    /// replaced candidate list, presentation metadata, the anchor, and the
    /// owner. Appending tail rows only advances the revision so the page the
    /// window already measured stays current while the bridge keeps streaming.
    fn publish_layout_change(&mut self) {
        self.revision += 1;
        self.layout_revision = self.revision;
    }

    fn publish_snapshot(&mut self, snapshot: &CandidateSnapshot) {
        self.publish_layout_change();
        self.snapshot_revision = self.revision;
        self.snapshot = Some(snapshot.clone());
    }

    /// Records the live connection for a stable TSF client identity. A reconnect
    /// replaces the old pipe before any snapshots from the new pipe are routed.
    pub fn connected(&mut self, peer: &PeerSender) -> bool {
        let previous = self
            .current_connections
            .insert(peer.client_id.clone(), peer.connection);
        if previous.is_some_and(|previous| previous != peer.connection)
            && previous == self.owner_connection()
        {
            self.clear_snapshot();
            true
        } else {
            false
        }
    }

    /// Applies an inbound snapshot and updates the candidate owner atomically.
    /// A hidden snapshot is accepted only from the peer that owns the visible
    /// candidate surface. Snapshots from the current connection are processed
    /// in pipe arrival order.
    pub fn apply_snapshot(&mut self, peer: &PeerSender, snapshot: &CandidateSnapshot) -> bool {
        if self.current_connections.get(&peer.client_id) != Some(&peer.connection) {
            return false;
        }
        if !snapshot.visible
            && self.visible_owner().map(|owner| owner.connection) != Some(peer.connection)
        {
            return false;
        }
        self.publish_snapshot(snapshot);
        self.snapshot_owner = Some(peer.clone());
        true
    }

    /// Applies metadata while preserving the current rows and their owner.
    pub fn apply_state(&mut self, peer: &PeerSender, state: CandidateStateUpdate) -> Option<u64> {
        if self.owner_connection() != Some(peer.connection) {
            return None;
        }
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

    pub fn route_intent(
        &self,
        peer: &PeerSender,
        intent: &CandidateIntent,
    ) -> Option<CandidateIntent> {
        (self.visible_owner()?.connection == peer.connection).then(|| intent.clone())
    }

    /// Checks the window's list before addressing the bridge's copy of it.
    pub fn send_candidate_select(
        &self,
        candidate_id: u32,
        snapshot_revision: u64,
    ) -> Result<(), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if snapshot_revision != self.snapshot_revision {
            return Err(RoutingError::Stale);
        }
        if !snapshot.selectable {
            return Err(RoutingError::Stale);
        }
        if !snapshot
            .candidates
            .iter()
            .any(|item| item.id == candidate_id)
        {
            return Err(RoutingError::Invalid);
        }
        self.send_ui_message(UiServerMessage::Select {
            candidate_id,
            snapshot_revision: snapshot.revision,
        })
    }

    pub fn send_candidate_viewport(&self, viewport: CandidateViewport) -> Result<(), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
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
        self.send_ui_message(UiServerMessage::Viewport(viewport))
    }

    fn send_ui_message(&self, message: UiServerMessage) -> Result<(), RoutingError> {
        let active = self.visible_owner().ok_or(RoutingError::Unavailable)?;
        let sender = active
            .sender
            .lock()
            .map_err(|_| RoutingError::Disconnected)?;
        let Some(sink) = sender.as_ref() else {
            return Err(RoutingError::Disconnected);
        };
        match sink {
            #[cfg(windows)]
            PeerSink::Pipe {
                connection,
                outbound,
                waker,
            } => {
                let mut framed = Vec::with_capacity(64);
                encode_framed_ui_server_into(&message, &mut framed)
                    .map_err(|_| RoutingError::Invalid)?;
                let mut queue = outbound.lock().map_err(|_| RoutingError::Disconnected)?;
                if queue.len() >= OUTBOUND_QUEUE {
                    return Err(RoutingError::Full);
                }
                queue.push_back((*connection, framed));
                drop(queue);
                waker.wake();
                Ok(())
            }
            #[cfg(test)]
            PeerSink::Test(tx) => tx.try_send(message).map_err(|error| match error {
                std::sync::mpsc::TrySendError::Full(_) => RoutingError::Full,
                std::sync::mpsc::TrySendError::Disconnected(_) => RoutingError::Disconnected,
            }),
        }
    }

    /// Clears routing state only when the disconnected connection owns it.
    pub fn disconnected(&mut self, connection: u64, client_id: &str) -> bool {
        if self.current_connections.get(client_id) != Some(&connection) {
            return false;
        }
        self.current_connections.remove(client_id);
        if self.owner_connection() == Some(connection) {
            self.clear_snapshot();
            true
        } else {
            false
        }
    }
}

#[cfg(windows)]
pub enum CandidatePipeEvent {
    Connected {
        peer: PeerSender,
    },
    Message {
        peer: PeerSender,
        message: UiClientMessage,
    },
    Disconnected {
        connection: u64,
        client_id: String,
    },
}

#[cfg(windows)]
struct CandidatePipeHandler {
    callback: Arc<dyn Fn(CandidatePipeEvent) + Send + Sync>,
    outbound: OutboundQueue,
    client_connections: HashMap<String, u64>,
    greeted_peers: HashMap<u64, PeerSender>,
}

#[cfg(windows)]
impl ReactorHandler for CandidatePipeHandler {
    fn on_connect(
        &mut self,
        _connection: u64,
        _client_pid: u32,
        _control: &mut ReactorControl<'_>,
    ) {
    }

    fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
        let Ok(message) = decode_ui_client_message(frame) else {
            control.close(connection);
            return;
        };

        if let Some(peer) = self.greeted_peers.get(&connection).cloned() {
            match message {
                UiClientMessage::Snapshot(_)
                | UiClientMessage::Append { .. }
                | UiClientMessage::State(_)
                | UiClientMessage::Intent(_)
                | UiClientMessage::SettingsOpen
                | UiClientMessage::Shutdown => {
                    (self.callback)(CandidatePipeEvent::Message { peer, message });
                }
                UiClientMessage::Hello { .. } => {
                    control.close(connection);
                }
            }
            return;
        }

        let UiClientMessage::Hello { client_id } = message else {
            control.close(connection);
            return;
        };
        if !validate_identifier(&client_id) {
            control.close(connection);
            return;
        }
        if self
            .client_connections
            .get(&client_id)
            .is_some_and(|&current| current > connection)
        {
            control.close(connection);
            return;
        }

        let replaced = self
            .client_connections
            .insert(client_id.clone(), connection);
        let peer = PeerSender {
            connection,
            client_id: client_id.clone(),
            sender: Arc::new(Mutex::new(Some(PeerSink::Pipe {
                connection,
                outbound: Arc::clone(&self.outbound),
                waker: control.waker(),
            }))),
        };
        self.greeted_peers.insert(connection, peer.clone());
        (self.callback)(CandidatePipeEvent::Connected { peer });
        if let Some(old_connection) = replaced {
            if old_connection != connection {
                control.close(old_connection);
                if let Some(old_peer) = self.greeted_peers.remove(&old_connection) {
                    if let Ok(mut sender) = old_peer.sender.lock() {
                        sender.take();
                    }
                    (self.callback)(CandidatePipeEvent::Disconnected {
                        connection: old_connection,
                        client_id: old_peer.client_id,
                    });
                }
            }
        }
    }

    fn on_disconnect(&mut self, connection: u64, _control: &mut ReactorControl<'_>) {
        let Some(peer) = self.greeted_peers.remove(&connection) else {
            return;
        };
        if let Ok(mut sender) = peer.sender.lock() {
            sender.take();
        }
        if self
            .client_connections
            .get(&peer.client_id)
            .is_some_and(|&current| current == connection)
        {
            self.client_connections.remove(&peer.client_id);
        }
        (self.callback)(CandidatePipeEvent::Disconnected {
            connection,
            client_id: peer.client_id,
        });
    }

    fn on_wake(&mut self, control: &mut ReactorControl<'_>) {
        loop {
            let next = self
                .outbound
                .lock()
                .ok()
                .and_then(|mut queue| queue.pop_front());
            let Some((connection, framed)) = next else {
                break;
            };
            control.send(connection, &framed);
        }
    }

    fn on_accept_error(&mut self, _error: &PipeError) {}
}

#[cfg(windows)]
pub fn start_listener(
    pipe_name: impl Into<String>,
    callback: impl Fn(CandidatePipeEvent) + Send + Sync + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use std::thread;

    let pipe_name = pipe_name.into();
    let callback = Arc::new(callback);
    thread::Builder::new()
        .name("yivacy-ui-pipe".to_owned())
        .spawn(move || {
            let config = ReactorConfig {
                pipe_name,
                first_instance: true,
                accept_retry: LISTENER_RETRY,
                first_frame_timeout: Some(HELLO_TIMEOUT),
                inter_frame_timeout: None,
                write_timeout: WRITE_TIMEOUT,
            };
            let handler = CandidatePipeHandler {
                callback,
                outbound: Arc::new(Mutex::new(VecDeque::with_capacity(OUTBOUND_QUEUE))),
                client_connections: HashMap::new(),
                greeted_peers: HashMap::new(),
            };
            if let Err(error) = PipeReactor::run(config, handler) {
                crate::diagnostics::ui_debug(&format!("candidate pipe reactor stopped: {error}"));
            }
        })
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_pipe);
}

use std::collections::HashMap;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use yivacy_ipc::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
    CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect, UiMessage,
    MAX_CANDIDATES,
};
use yivacy_winpipe::{read_frame, read_frame_timeout, write_frame_timeout, PipeStream};

const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_millis(100);
const LISTENER_RETRY: Duration = Duration::from_millis(200);
const OUTBOUND_QUEUE: usize = 32;

#[derive(Clone)]
pub struct PeerSender {
    pub connection: u64,
    pub client_id: String,
    sender: Arc<Mutex<Option<SyncSender<UiMessage>>>>,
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

    pub fn apply_anchor(&mut self, peer: &PeerSender, anchor: ScreenRect) -> bool {
        if self.visible_owner().map(|owner| owner.connection) != Some(peer.connection) {
            return false;
        }
        let Some(snapshot) = self.snapshot.as_mut() else {
            return false;
        };
        if snapshot.anchor == anchor {
            return false;
        }
        snapshot.anchor = anchor;
        self.publish_layout_change();
        true
    }

    pub fn route_intent(
        &self,
        peer: &PeerSender,
        intent: &CandidateIntent,
    ) -> Option<CandidateIntent> {
        (self.visible_owner()?.connection == peer.connection).then(|| intent.clone())
    }

    /// Checks the window's list before addressing the bridge's copy of it.
    pub fn send_candidate_action(
        &self,
        action: CandidateAction,
        revision: u64,
    ) -> Result<(), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if revision != self.snapshot_revision {
            return Err(RoutingError::Stale);
        }
        if let CandidateAction::Select { candidate_id } = action {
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
        }
        self.send_candidate_message(CandidateMessage::Action {
            action,
            snapshot_revision: snapshot.revision,
        })
    }

    pub fn send_candidate_viewport(&self, viewport: CandidateViewport) -> Result<(), RoutingError> {
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        if viewport.generation != snapshot.generation {
            return Err(RoutingError::Stale);
        }
        let count = u32::try_from(snapshot.candidates.len()).unwrap_or(u32::MAX);
        let valid = !viewport.seats.is_empty()
            && viewport.seats.len() <= MAX_CANDIDATES
            && viewport.seats.iter().all(|seat| *seat < count)
            && viewport
                .selected_index
                .is_none_or(|index| (index as usize) < viewport.seats.len());
        if !valid {
            return Err(RoutingError::Invalid);
        }
        self.send_candidate_message(CandidateMessage::Viewport { viewport })
    }

    fn send_candidate_message(&self, message: CandidateMessage) -> Result<(), RoutingError> {
        let active = self.visible_owner().ok_or(RoutingError::Unavailable)?;
        let sender = active
            .sender
            .lock()
            .map_err(|_| RoutingError::Disconnected)?;
        let Some(sender) = sender.as_ref() else {
            return Err(RoutingError::Disconnected);
        };
        match sender.try_send(UiMessage::Candidate(message)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(RoutingError::Full),
            Err(TrySendError::Disconnected(_)) => Err(RoutingError::Disconnected),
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

pub enum CandidatePipeEvent {
    Connected {
        peer: PeerSender,
    },
    Message {
        peer: PeerSender,
        message: CandidateMessage,
    },
    Disconnected {
        connection: u64,
        client_id: String,
    },
}

#[cfg(windows)]
pub fn start_listener(
    pipe_name: impl Into<String>,
    callback: impl Fn(CandidatePipeEvent) + Send + Sync + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use std::thread;

    let pipe_name = pipe_name.into();
    let callback = Arc::new(callback);
    let peers = Arc::new(Mutex::new(HashMap::<String, (u64, PipeStream)>::new()));
    thread::Builder::new()
        .name("yivacy-ui-pipe-listener".to_owned())
        .spawn(move || {
            yivacy_winpipe::serve_pipe_connections(
                &pipe_name,
                LISTENER_RETRY,
                |_| {},
                |connection, stream| {
                    let handler = Arc::clone(&callback);
                    let registry = Arc::clone(&peers);
                    if let Err(error) = thread::Builder::new()
                        .name(format!("yivacy-ui-peer-{connection}"))
                        .spawn(move || serve_peer(connection, stream, registry, handler))
                    {
                        crate::diagnostics::ui_debug(&format!(
                            "could not start candidate peer {connection}: {error}"
                        ));
                    }
                },
            );
        })
}

#[cfg(not(windows))]
pub fn start_listener(
    _pipe_name: impl Into<String>,
    _callback: impl Fn(CandidatePipeEvent) + Send + Sync + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "named pipe listener is only available on Windows",
    ))
}

#[cfg(windows)]
fn forget_peer(
    peers: &Mutex<HashMap<String, (u64, PipeStream)>>,
    client_id: &str,
    connection: u64,
) {
    if let Ok(mut peers) = peers.lock() {
        if peers
            .get(client_id)
            .is_some_and(|(current, _)| *current == connection)
        {
            peers.remove(client_id);
        }
    }
}

#[cfg(windows)]
fn serve_peer(
    connection: u64,
    mut stream: PipeStream,
    peers: Arc<Mutex<HashMap<String, (u64, PipeStream)>>>,
    callback: Arc<dyn Fn(CandidatePipeEvent) + Send + Sync>,
) {
    let Ok(Some(hello_frame)) = read_frame_timeout(&mut stream, HELLO_TIMEOUT) else {
        stream.shutdown();
        return;
    };
    let Ok(UiMessage::Hello { client_id }) = decode_ui_message(&hello_frame) else {
        stream.shutdown();
        return;
    };
    let replaced = {
        let Ok(mut peers) = peers.lock() else {
            stream.shutdown();
            return;
        };
        // A delayed Hello from an older accepted pipe must not reclaim a
        // stable client ID after its reconnect has already registered.
        if peers
            .get(&client_id)
            .is_some_and(|(current, _)| *current > connection)
        {
            stream.shutdown();
            return;
        }
        peers.insert(client_id.clone(), (connection, stream.clone()))
    };
    let (sender, receiver) = mpsc::sync_channel(OUTBOUND_QUEUE);
    let peer = PeerSender {
        connection,
        client_id: client_id.clone(),
        sender: Arc::new(Mutex::new(Some(sender))),
    };
    let mut writer_stream = stream.clone();
    let writer = std::thread::Builder::new()
        .name(format!("yivacy-ui-writer-{connection}"))
        .spawn(move || {
            while let Ok(message) = receiver.recv() {
                let Ok(payload) = encode_ui_message(&message) else {
                    break;
                };
                if write_frame_timeout(&mut writer_stream, &payload, WRITE_TIMEOUT).is_err() {
                    break;
                }
            }
            writer_stream.shutdown();
        });
    let writer = match writer {
        Ok(writer) => writer,
        Err(_) => {
            stream.shutdown();
            if let Some((_, old_stream)) = replaced {
                old_stream.shutdown();
            }
            forget_peer(&peers, &client_id, connection);
            return;
        }
    };

    callback(CandidatePipeEvent::Connected { peer: peer.clone() });
    if let Some((_, old_stream)) = replaced {
        old_stream.shutdown();
    }

    while let Some(UiMessage::Candidate(
        message @ (CandidateMessage::Snapshot { .. }
        | CandidateMessage::CandidatePage { .. }
        | CandidateMessage::State { .. }
        | CandidateMessage::Anchor { .. }
        | CandidateMessage::Intent { .. }
        | CandidateMessage::SettingsOpen
        | CandidateMessage::Shutdown),
    )) = read_frame(&mut stream)
        .ok()
        .flatten()
        .and_then(|frame| decode_ui_message(&frame).ok())
    {
        callback(CandidatePipeEvent::Message {
            peer: peer.clone(),
            message,
        });
    }

    stream.shutdown();
    if let Ok(mut sender) = peer.sender.lock() {
        sender.take();
    }
    let _ = writer.join();
    forget_peer(&peers, &client_id, connection);
    callback(CandidatePipeEvent::Disconnected {
        connection,
        client_id,
    });
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_pipe);
}

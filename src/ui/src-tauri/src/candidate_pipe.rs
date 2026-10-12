use std::collections::HashMap;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use yivacy_ipc::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
    CandidateSnapshot, UiMessage, UI_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame, read_frame_timeout, write_frame_timeout, PipeStream};

const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const WRITER_POLL: Duration = Duration::from_millis(25);
const WRITE_TIMEOUT: Duration = Duration::from_millis(100);
const LISTENER_RETRY: Duration = Duration::from_millis(200);
const OUTBOUND_QUEUE: usize = 32;

#[derive(Clone)]
pub struct PeerSender {
    pub connection: u64,
    pub client_id: String,
    sender: SyncSender<UiMessage>,
}

#[derive(Clone)]
pub struct CandidatePeer {
    pub connection: u64,
    /// Revision supplied by the owning TSF instance.
    pub revision: u64,
    sender: PeerSender,
}

#[derive(Default)]
pub struct CandidateRouting {
    snapshot: Option<CandidateSnapshot>,
    /// Display revisions remain unique across peer switches and reconnects.
    display_revision: u64,
    snapshot_owner: Option<u64>,
    active_peer: Option<CandidatePeer>,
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
    pub fn snapshot(&self) -> Option<&CandidateSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn set_local_snapshot(
        &mut self,
        snapshot: CandidateSnapshot,
    ) -> Result<CandidateSnapshot, RoutingError> {
        snapshot.validate().map_err(|_| RoutingError::Invalid)?;
        let snapshot = self.publish_snapshot(snapshot)?;
        self.snapshot_owner = None;
        self.active_peer = None;
        Ok(snapshot)
    }

    fn publish_snapshot(
        &mut self,
        mut snapshot: CandidateSnapshot,
    ) -> Result<CandidateSnapshot, RoutingError> {
        let revision = self
            .display_revision
            .checked_add(1)
            .ok_or(RoutingError::Invalid)?;
        snapshot.revision = revision;
        self.display_revision = revision;
        self.snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Records the live connection for a stable TSF client identity. A reconnect
    /// replaces the old pipe before any snapshots from the new pipe are routed.
    pub fn connected(&mut self, peer: &PeerSender) -> bool {
        let previous = self
            .current_connections
            .insert(peer.client_id.clone(), peer.connection);
        if previous.is_some_and(|previous| previous != peer.connection)
            && previous == self.snapshot_owner
        {
            self.snapshot = None;
            self.snapshot_owner = None;
            self.active_peer = None;
            true
        } else {
            false
        }
    }

    /// Applies an inbound snapshot and updates the candidate owner atomically.
    /// A hidden snapshot is accepted only from the peer that owns the visible
    /// candidate surface and does not describe an older composition revision.
    pub fn apply_snapshot(
        &mut self,
        peer: &PeerSender,
        snapshot: CandidateSnapshot,
    ) -> Result<bool, RoutingError> {
        snapshot.validate().map_err(|_| RoutingError::Invalid)?;
        if self.current_connections.get(&peer.client_id) != Some(&peer.connection) {
            return Ok(false);
        }
        if snapshot.visible {
            let source_revision = snapshot.revision;
            self.publish_snapshot(snapshot)?;
            self.snapshot_owner = Some(peer.connection);
            self.active_peer = Some(CandidatePeer {
                connection: peer.connection,
                revision: source_revision,
                sender: peer.clone(),
            });
            return Ok(true);
        }

        let Some(active) = self.active_peer.as_ref() else {
            return Ok(false);
        };
        if active.connection != peer.connection || snapshot.revision < active.revision {
            return Ok(false);
        }
        self.publish_snapshot(snapshot)?;
        self.snapshot_owner = Some(peer.connection);
        self.active_peer = None;
        Ok(true)
    }

    pub fn route_intent(
        &self,
        peer: &PeerSender,
        intent: &CandidateIntent,
    ) -> Option<CandidateIntent> {
        if self.current_connections.get(&peer.client_id) != Some(&peer.connection) {
            return None;
        }
        let active = self.active_peer.as_ref()?;
        let snapshot = self.snapshot.as_ref()?;
        if active.connection != peer.connection
            || active.revision != intent.revision
            || !snapshot.visible
        {
            return None;
        }
        let mut intent = intent.clone();
        intent.revision = snapshot.revision;
        Some(intent)
    }

    /// Sends a candidate action or viewport only to the current snapshot owner.
    pub fn send_candidate_message(
        &self,
        mut message: CandidateMessage,
    ) -> Result<(), RoutingError> {
        let revision = match &message {
            CandidateMessage::Action { action } => {
                if let CandidateAction::Select { candidate_id, .. } = action {
                    let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
                    if !snapshot
                        .candidates
                        .iter()
                        .any(|candidate| candidate.id == *candidate_id)
                    {
                        return Err(RoutingError::Invalid);
                    }
                }
                match action {
                    CandidateAction::Select { revision, .. }
                    | CandidateAction::Cancel { revision } => *revision,
                }
            }
            CandidateMessage::Viewport { viewport } => viewport.revision,
            _ => return Err(RoutingError::Invalid),
        };
        message.validate().map_err(|_| RoutingError::Invalid)?;
        let snapshot = self.snapshot.as_ref().ok_or(RoutingError::Unavailable)?;
        let active = self.active_peer.as_ref().ok_or(RoutingError::Unavailable)?;
        if !snapshot.visible || snapshot.revision != revision {
            return Err(RoutingError::Stale);
        }
        if let CandidateMessage::Viewport { viewport } = &message {
            if viewport.visible_ids.iter().any(|id| {
                !snapshot
                    .candidates
                    .iter()
                    .any(|candidate| candidate.id == *id)
            }) || viewport
                .selected_id
                .is_some_and(|id| !viewport.visible_ids.contains(&id))
            {
                return Err(RoutingError::Invalid);
            }
        }
        // WebView operations name a display revision. Only after validating it
        // against the current snapshot do we translate to the owning TSF view.
        match &mut message {
            CandidateMessage::Action { action } => match action {
                CandidateAction::Select { revision, .. } | CandidateAction::Cancel { revision } => {
                    *revision = active.revision;
                }
            },
            CandidateMessage::Viewport { viewport } => viewport.revision = active.revision,
            _ => return Err(RoutingError::Invalid),
        }
        match active.sender.sender.try_send(UiMessage::Candidate(message)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(RoutingError::Full),
            Err(TrySendError::Disconnected(_)) => Err(RoutingError::Disconnected),
        }
    }

    /// Clears routing state only when the disconnected connection owns it.
    pub fn disconnected(&mut self, connection: u64, client_id: &str) -> bool {
        let current_connection = self.current_connections.get(client_id) == Some(&connection);
        if current_connection {
            self.current_connections.remove(client_id);
        }
        let owns_snapshot = current_connection && self.snapshot_owner == Some(connection);
        let owns_route = self
            .active_peer
            .as_ref()
            .is_some_and(|active| current_connection && active.connection == connection);
        if owns_snapshot || owns_route {
            self.snapshot = None;
            self.snapshot_owner = None;
            self.active_peer = None;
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    let pipe_name = pipe_name.into();
    let callback = Arc::new(callback);
    let peers = Arc::new(Mutex::new(HashMap::<String, (u64, PipeStream)>::new()));
    thread::Builder::new()
        .name("yivacy-ui-pipe-listener".to_owned())
        .spawn(move || {
            let next_connection = AtomicU64::new(1);
            let mut first_instance = true;
            loop {
                match PipeStream::server(&pipe_name, first_instance) {
                    Ok(stream) => {
                        first_instance = false;
                        let connection = next_connection.fetch_add(1, Ordering::Relaxed);
                        let handler = Arc::clone(&callback);
                        let registry = Arc::clone(&peers);
                        let _ = thread::Builder::new()
                            .name(format!("yivacy-ui-peer-{connection}"))
                            .spawn(move || serve_peer(connection, stream, registry, handler));
                    }
                    Err(_) => thread::sleep(LISTENER_RETRY),
                }
            }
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
    let Ok(UiMessage::Hello {
        protocol_version,
        client_id,
    }) = decode_ui_message(&hello_frame)
    else {
        stream.shutdown();
        return;
    };
    if protocol_version != UI_PROTOCOL_VERSION {
        stream.shutdown();
        return;
    }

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
        sender,
    };
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer_closed = Arc::clone(&closed);
    let mut writer_stream = stream.clone();
    let writer = std::thread::Builder::new()
        .name(format!("yivacy-ui-writer-{connection}"))
        .spawn(move || {
            use std::sync::atomic::Ordering;
            while !writer_closed.load(Ordering::Acquire) {
                let message = match receiver.recv_timeout(WRITER_POLL) {
                    Ok(message) => message,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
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
            if let Ok(mut peers) = peers.lock() {
                if peers
                    .get(&client_id)
                    .is_some_and(|(current, _)| *current == connection)
                {
                    peers.remove(&client_id);
                }
            }
            return;
        }
    };

    callback(CandidatePipeEvent::Connected { peer: peer.clone() });
    if let Some((_, old_stream)) = replaced {
        old_stream.shutdown();
    }

    loop {
        let message = match read_frame(&mut stream)
            .ok()
            .flatten()
            .and_then(|frame| decode_ui_message(&frame).ok())
        {
            Some(UiMessage::Candidate(
                message @ (CandidateMessage::Snapshot { .. }
                | CandidateMessage::Intent { .. }
                | CandidateMessage::SettingsOpen),
            )) => message,
            Some(UiMessage::Candidate(CandidateMessage::Action { .. }))
            | Some(UiMessage::Candidate(CandidateMessage::Viewport { .. }))
            | Some(UiMessage::Hello { .. })
            | None => break,
        };
        callback(CandidatePipeEvent::Message {
            peer: peer.clone(),
            message,
        });
    }

    use std::sync::atomic::Ordering;
    closed.store(true, Ordering::Release);
    stream.shutdown();
    // Shutdown cancels a pending frame write; the writer's queue poll is bounded.
    let _ = writer.join();
    if let Ok(mut peers) = peers.lock() {
        if peers
            .get(&client_id)
            .is_some_and(|(current, _)| *current == connection)
        {
            peers.remove(&client_id);
        }
    }
    callback(CandidatePipeEvent::Disconnected {
        connection,
        client_id,
    });
}

#[cfg(all(test, windows))]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_pipe);
}

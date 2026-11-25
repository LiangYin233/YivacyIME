//! Candidate-window channel between the TSF bridge and the UI process.
//!
//! The UI owns the named-pipe listener. Each TSF text service connects as a
//! client, sends its current candidate state, and receives selections and
//! viewports on the same single-thread full-duplex connection.

use crate::debug;
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use yivacy_ipc::UI_PIPE_NAME;
use yivacy_ipc::{
    decode_ui_server_message, encode_framed_ui_append_into, encode_framed_ui_intent_into,
    encode_framed_ui_snapshot_parts_into, encode_framed_ui_state_into, CandidateIntent,
    CandidateItem, CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect,
    UiServerMessage,
};
use yivacy_winpipe::{
    ui as ui_transport, write_preframed_timeout, OverlappedFrameReader, PipeStream, PipeWakeEvent,
    WaitOutcome,
};

const ACTION_QUEUE_CAPACITY: usize = 32;
const OUTBOUND_QUEUE_CAPACITY: usize = 32;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
const RECONNECT_DELAY: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);

type ActionWaker = Arc<dyn Fn() + Send + Sync>;

enum OutboundMessage {
    Append(Arc<[CandidateItem]>),
    Snapshot {
        revision: u64,
        visible: bool,
        selectable: bool,
        anchor: ScreenRect,
        selected_id: Option<u32>,
        base: Arc<CandidateSnapshot>,
        extra_candidates: Vec<Arc<[CandidateItem]>>,
    },
    State(CandidateStateUpdate),
    Intent(CandidateIntent),
}

struct LatestSnapshot {
    revision: u64,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    selected_id: Option<u32>,
    base: Arc<CandidateSnapshot>,
    extra_candidates: Vec<Arc<[CandidateItem]>>,
}

impl LatestSnapshot {
    fn to_outbound(&self) -> OutboundMessage {
        OutboundMessage::Snapshot {
            revision: self.revision,
            visible: self.visible,
            selectable: self.selectable,
            anchor: self.anchor,
            selected_id: self.selected_id,
            base: Arc::clone(&self.base),
            extra_candidates: self.extra_candidates.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QueuePush {
    Accepted,
    Overflow,
    Closed,
}

struct OutboundState {
    messages: VecDeque<OutboundMessage>,
    closed: bool,
    disconnected: bool,
}

struct OutboundQueue {
    state: Mutex<OutboundState>,
    wake: PipeWakeEvent,
}

impl OutboundQueue {
    fn new() -> io::Result<Self> {
        Ok(Self {
            state: Mutex::new(OutboundState {
                messages: VecDeque::with_capacity(OUTBOUND_QUEUE_CAPACITY),
                closed: false,
                disconnected: false,
            }),
            wake: PipeWakeEvent::new()?,
        })
    }

    fn wake_event(&self) -> &PipeWakeEvent {
        &self.wake
    }

    fn push(&self, message: OutboundMessage) -> QueuePush {
        let Ok(mut state) = self.state.lock() else {
            return QueuePush::Closed;
        };
        if state.closed || state.disconnected {
            return QueuePush::Closed;
        }
        // Intents and visibility transitions keep their ordering boundaries.
        let replace_tail = match (state.messages.back(), &message) {
            (
                Some(OutboundMessage::Snapshot {
                    visible: queued_visible,
                    ..
                }),
                OutboundMessage::Snapshot { visible, .. },
            ) => queued_visible == visible,
            (Some(OutboundMessage::State(queued)), OutboundMessage::State(state)) => {
                queued.visible == state.visible
            }
            _ => false,
        };
        if replace_tail {
            state.messages.pop_back();
        }
        if state.messages.len() == OUTBOUND_QUEUE_CAPACITY {
            state.disconnected = true;
            state.messages.clear();
            self.wake.signal();
            return QueuePush::Overflow;
        }
        state.messages.push_back(message);
        self.wake.signal();
        QueuePush::Accepted
    }

    fn reset_for_reconnect(&self, snapshot: Option<&LatestSnapshot>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.closed {
            return;
        }
        state.messages.clear();
        state.disconnected = false;
        if let Some(snapshot) = snapshot {
            state.messages.push_back(snapshot.to_outbound());
            self.wake.signal();
        } else {
            self.wake.reset();
        }
    }

    fn try_pop(&self, stop: &AtomicBool) -> Option<OutboundMessage> {
        let mut state = self.state.lock().ok()?;
        if state.closed || state.disconnected || stop.load(Ordering::Acquire) {
            self.wake.reset();
            return None;
        }
        if let Some(message) = state.messages.pop_front() {
            Some(message)
        } else {
            self.wake.reset();
            None
        }
    }

    fn is_disconnected(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.closed || state.disconnected)
    }

    fn disconnect_current(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.disconnected = true;
            state.messages.clear();
        }
        self.wake.signal();
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            state.messages.clear();
        }
        self.wake.signal();
    }
}

/// One TSF text service's candidate-channel client.
pub struct CandidateTransport {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    snapshot: Mutex<Option<LatestSnapshot>>,
    selects: Mutex<VecDeque<(u64, u32)>>,
    viewports: Mutex<VecDeque<CandidateViewport>>,
    outbound: OutboundQueue,
    wake: Mutex<Option<ActionWaker>>,
    active: Mutex<Option<PipeStream>>,
    stop: AtomicBool,
    reconnected: AtomicBool,
}

impl Shared {
    fn new() -> io::Result<Self> {
        Ok(Self {
            snapshot: Mutex::new(None),
            selects: Mutex::new(VecDeque::with_capacity(ACTION_QUEUE_CAPACITY)),
            viewports: Mutex::new(VecDeque::with_capacity(1)),
            outbound: OutboundQueue::new()?,
            wake: Mutex::new(None),
            active: Mutex::new(None),
            stop: AtomicBool::new(false),
            reconnected: AtomicBool::new(false),
        })
    }
}

impl CandidateTransport {
    pub fn append_candidates(&self, candidates: Arc<[CandidateItem]>) -> bool {
        let Ok(mut latest) = self.shared.snapshot.lock() else {
            return false;
        };
        let Some(snapshot) = latest.as_mut() else {
            return false;
        };
        snapshot.extra_candidates.push(Arc::clone(&candidates));
        let result = self
            .shared
            .outbound
            .push(OutboundMessage::Append(candidates));
        drop(latest);
        self.finish_outbound_push(result)
    }

    pub fn start(client_id: impl Into<String>) -> io::Result<Self> {
        Self::start_at(UI_PIPE_NAME, client_id).map(|(transport, _)| transport)
    }

    pub fn start_at(pipe_name: &str, client_id: impl Into<String>) -> io::Result<(Self, String)> {
        let shared = Arc::new(Shared::new()?);
        let name = pipe_name.to_owned();
        let worker_name = name.clone();
        let client_id = client_id.into();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("yivacy-candidate-client".to_owned())
            .spawn(move || {
                while !worker_shared.stop.load(Ordering::Acquire) {
                    match PipeStream::connect(&worker_name, CONNECT_TIMEOUT) {
                        Ok(stream) => {
                            if worker_shared.stop.load(Ordering::Acquire) {
                                stream.shutdown();
                                break;
                            }
                            serve_connection(stream, &client_id, Arc::clone(&worker_shared));
                            if !worker_shared.stop.load(Ordering::Acquire) {
                                wait_for_retry(&worker_shared.stop);
                            }
                        }
                        Err(error) => {
                            debug::debug_log!("transport", "UI pipe connect failed: {error}");
                            wait_for_retry(&worker_shared.stop);
                        }
                    }
                }
            })?;

        Ok((
            Self {
                shared,
                worker: Some(worker),
            },
            name,
        ))
    }

    pub fn set_action_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.shared.wake.lock() {
            *slot = Some(Arc::new(waker));
        }
    }

    /// Stores the newest snapshot and queues it for asynchronous delivery without cloning candidates.
    #[cfg(test)]
    pub fn send_snapshot(&self, snapshot: Arc<CandidateSnapshot>) -> bool {
        let visible = snapshot.visible;
        let selectable = snapshot.selectable;
        let anchor = snapshot.anchor;
        let selected_id = snapshot.selected_id;
        self.send_snapshot_with_overrides(
            snapshot,
            Vec::new(),
            visible,
            selectable,
            anchor,
            selected_id,
        )
    }

    /// Stores the newest snapshot with presentation overrides without cloning candidates.
    pub fn send_snapshot_with_overrides(
        &self,
        base: Arc<CandidateSnapshot>,
        extra_candidates: Vec<Arc<[CandidateItem]>>,
        visible: bool,
        selectable: bool,
        anchor: ScreenRect,
        selected_id: Option<u32>,
    ) -> bool {
        let Ok(mut latest) = self.shared.snapshot.lock() else {
            return false;
        };
        let revision = latest.as_ref().map_or(1, |previous| previous.revision + 1);
        let stored = LatestSnapshot {
            revision,
            visible,
            selectable,
            anchor,
            selected_id,
            base,
            extra_candidates,
        };
        let message = stored.to_outbound();
        *latest = Some(stored);
        let result = self.shared.outbound.push(message);
        drop(latest);
        self.finish_outbound_push(result)
    }

    /// Updates display metadata while preserving the current candidate list.
    pub fn send_state(&self, state: CandidateStateUpdate) -> bool {
        let Ok(mut latest) = self.shared.snapshot.lock() else {
            return false;
        };
        let Some(snapshot) = latest.as_mut() else {
            return false;
        };
        if snapshot.visible == state.visible
            && snapshot.selectable == state.selectable
            && snapshot.anchor == state.anchor
        {
            return true;
        }
        snapshot.visible = state.visible;
        snapshot.selectable = state.selectable;
        snapshot.anchor = state.anchor;
        let result = self.shared.outbound.push(OutboundMessage::State(state));
        drop(latest);
        self.finish_outbound_push(result)
    }

    /// Queues a navigation intent without waiting for the UI pipe.
    pub fn send_intent(&self, intent: CandidateIntent) -> bool {
        let result = self.shared.outbound.push(OutboundMessage::Intent(intent));
        self.finish_outbound_push(result)
    }

    pub fn remember_selection(&self, selected_id: Option<u32>) {
        if let Ok(mut latest) = self.shared.snapshot.lock() {
            if let Some(snapshot) = latest.as_mut() {
                snapshot.selected_id = selected_id;
            }
        }
    }

    pub fn take_reconnected(&self) -> bool {
        self.shared.reconnected.swap(false, Ordering::AcqRel)
    }

    fn finish_outbound_push(&self, result: QueuePush) -> bool {
        match result {
            QueuePush::Accepted => true,
            QueuePush::Closed => false,
            QueuePush::Overflow => {
                debug::debug_log!(
                    "transport",
                    "candidate outbound queue overflow; reconnecting to replay latest snapshot"
                );
                if let Ok(active) = self.shared.active.lock() {
                    if let Some(stream) = active.as_ref() {
                        stream.shutdown();
                    }
                }
                false
            }
        }
    }

    pub fn drain_selects(&self) -> Vec<(u64, u32)> {
        self.shared
            .selects
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn is_current_snapshot(&self, revision: u64) -> bool {
        self.shared.snapshot.lock().is_ok_and(|snapshot| {
            snapshot
                .as_ref()
                .is_some_and(|current| current.revision == revision)
        })
    }

    pub fn is_connected(&self) -> bool {
        self.shared
            .active
            .lock()
            .is_ok_and(|stream| stream.is_some())
    }

    pub fn drain_viewports(&self) -> Vec<CandidateViewport> {
        self.shared
            .viewports
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default()
    }
}

impl Drop for CandidateTransport {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.outbound.close();
        if let Ok(active) = self.shared.active.lock() {
            if let Some(stream) = active.as_ref() {
                stream.shutdown();
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve_connection(mut stream: PipeStream, client_id: &str, shared: Arc<Shared>) {
    reset_inbound_for_reconnect(&shared);
    shared.reconnected.store(true, Ordering::Release);
    let Ok(mut current) = shared.active.lock() else {
        return;
    };
    *current = Some(stream.clone());
    drop(current);

    if ui_transport::handshake(&mut stream, client_id, WRITE_TIMEOUT).is_err()
        || shared.stop.load(Ordering::Acquire)
    {
        stream.shutdown();
        clear_active(&shared);
        return;
    }

    // Lock order matches send_snapshot: snapshot, then outbound queue. This
    // makes the replay a precise boundary between old and newly published state.
    if let Ok(latest) = shared.snapshot.lock() {
        shared.outbound.reset_for_reconnect(latest.as_ref());
    } else {
        stream.shutdown();
        clear_active(&shared);
        return;
    }

    let Ok(mut reader) = OverlappedFrameReader::new(stream.clone()) else {
        stream.shutdown();
        clear_active(&shared);
        return;
    };
    let mut write_buf = Vec::with_capacity(1024);

    'conn: while !shared.stop.load(Ordering::Acquire) && !shared.outbound.is_disconnected() {
        while let Some(outbound) = shared.outbound.try_pop(&shared.stop) {
            if encode_outbound_into(&outbound, &mut write_buf).is_err()
                || write_preframed_timeout(&mut stream, &write_buf, WRITE_TIMEOUT).is_err()
            {
                break 'conn;
            }
        }

        loop {
            let frame = match reader.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(_) => break 'conn,
            };
            let Ok(message) = decode_ui_server_message(frame) else {
                break 'conn;
            };
            if !handle_inbound_message(&shared, message) {
                break 'conn;
            }
        }

        if shared.stop.load(Ordering::Acquire) || shared.outbound.is_disconnected() {
            break;
        }
        match reader.wait_or_wake(shared.outbound.wake_event()) {
            Ok(WaitOutcome::Readable) | Ok(WaitOutcome::Woken) => {}
            Ok(WaitOutcome::Eof) | Err(_) => break,
        }
    }

    shared.outbound.disconnect_current();
    drop(reader);
    stream.shutdown();
    clear_active(&shared);
}

fn encode_outbound_into(
    outbound: &OutboundMessage,
    out: &mut Vec<u8>,
) -> Result<(), yivacy_ipc::ProtocolErrorCode> {
    out.clear();
    match outbound {
        OutboundMessage::Append(candidates) => encode_framed_ui_append_into(candidates, out),
        OutboundMessage::Snapshot {
            revision,
            visible,
            selectable,
            anchor,
            selected_id,
            base,
            extra_candidates,
        } => {
            let extra_slices: Vec<&[CandidateItem]> =
                extra_candidates.iter().map(|chunk| &chunk[..]).collect();
            encode_framed_ui_snapshot_parts_into(
                *revision,
                base.generation,
                *selected_id,
                *visible,
                *selectable,
                *anchor,
                &base.candidates,
                &extra_slices,
                out,
            )
        }
        OutboundMessage::State(state) => encode_framed_ui_state_into(state, out),
        OutboundMessage::Intent(intent) => encode_framed_ui_intent_into(intent, out),
    }
}

fn handle_inbound_message(shared: &Shared, message: UiServerMessage) -> bool {
    match message {
        UiServerMessage::Select {
            candidate_id,
            snapshot_revision,
        } => {
            let inserted = shared
                .selects
                .lock()
                .map(|mut queue| {
                    if queue.len() == ACTION_QUEUE_CAPACITY {
                        false
                    } else {
                        queue.push_back((snapshot_revision, candidate_id));
                        true
                    }
                })
                .unwrap_or(false);
            if !inserted {
                // Preserve accepted actions; close this connection to make
                // overflow visible instead of silently replacing an action.
                return false;
            }
            wake_owner(shared);
            true
        }
        UiServerMessage::Viewport(viewport) => {
            let inserted = if let Ok(mut queue) = shared.viewports.lock() {
                // Navigation IDs restart with each candidate view. The
                // pipe preserves message order, so the latest viewport
                // wins and the TSF thread validates its ID against its
                // current navigation state before accepting it.
                queue.clear();
                queue.push_back(viewport);
                true
            } else {
                false
            };
            if inserted {
                wake_owner(shared);
            }
            true
        }
    }
}

fn reset_inbound_for_reconnect(shared: &Shared) {
    if let Ok(mut selects) = shared.selects.lock() {
        selects.clear();
    }
    if let Ok(mut viewports) = shared.viewports.lock() {
        viewports.clear();
    }
}

fn clear_active(shared: &Shared) {
    if let Ok(mut slot) = shared.active.lock() {
        *slot = None;
    }
}

fn wake_owner(shared: &Shared) {
    let waker = shared.wake.lock().ok().and_then(|slot| slot.clone());
    if let Some(waker) = waker {
        waker();
    }
}

fn wait_for_retry(stop: &AtomicBool) {
    let deadline = std::time::Instant::now() + RECONNECT_DELAY;
    while !stop.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(transport);
}

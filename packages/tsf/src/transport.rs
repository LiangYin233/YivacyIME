//! Candidate-window channel between the TSF bridge and the UI process.
//!
//! The UI owns the named-pipe listener. Each TSF text service connects as a
//! client, sends its current candidate state, and receives actions and
//! viewports on the same long-lived connection.

use crate::debug;
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use yivacy_ipc::UI_PIPE_NAME;
use yivacy_ipc::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
    CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect, UiMessage,
};
use yivacy_winpipe::{read_frame, write_frame_timeout, PipeStream};

const ACTION_QUEUE_CAPACITY: usize = 32;
const OUTBOUND_QUEUE_CAPACITY: usize = 32;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
const RECONNECT_DELAY: Duration = Duration::from_millis(200);
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);

type ActionWaker = Arc<dyn Fn() + Send + Sync>;

enum OutboundMessage {
    Append(Vec<yivacy_ipc::CandidateItem>),
    Snapshot(Arc<CandidateSnapshot>),
    State(CandidateStateUpdate),
    Anchor(ScreenRect),
    Intent(CandidateIntent),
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
    overflowed: bool,
    disconnected: bool,
}

struct OutboundQueue {
    state: Mutex<OutboundState>,
    changed: Condvar,
}

impl OutboundQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(OutboundState {
                messages: VecDeque::with_capacity(OUTBOUND_QUEUE_CAPACITY),
                closed: false,
                overflowed: false,
                disconnected: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn push(&self, message: OutboundMessage) -> QueuePush {
        let Ok(mut state) = self.state.lock() else {
            return QueuePush::Closed;
        };
        if state.closed || state.overflowed {
            return QueuePush::Closed;
        }
        // Intents and visibility transitions keep their ordering boundaries.
        let replace_tail = match (state.messages.back(), &message) {
            (Some(OutboundMessage::Snapshot(queued)), OutboundMessage::Snapshot(snapshot)) => {
                queued.visible == snapshot.visible
            }
            (Some(OutboundMessage::State(queued)), OutboundMessage::State(state)) => {
                queued.visible == state.visible
            }
            (Some(OutboundMessage::Anchor(_)), OutboundMessage::Anchor(_)) => true,
            _ => false,
        };
        if replace_tail {
            state.messages.pop_back();
        }
        if state.messages.len() == OUTBOUND_QUEUE_CAPACITY {
            state.overflowed = true;
            self.changed.notify_all();
            return QueuePush::Overflow;
        }
        state.messages.push_back(message);
        self.changed.notify_one();
        QueuePush::Accepted
    }

    fn reset_for_reconnect(&self, snapshot: Option<Arc<CandidateSnapshot>>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.closed {
            return;
        }
        state.messages.clear();
        state.overflowed = false;
        state.disconnected = false;
        if let Some(snapshot) = snapshot {
            state
                .messages
                .push_back(OutboundMessage::Snapshot(snapshot));
        }
        self.changed.notify_one();
    }

    fn pop(&self, stop: &AtomicBool) -> Option<OutboundMessage> {
        let mut state = self.state.lock().ok()?;
        loop {
            if state.closed
                || state.overflowed
                || stop.load(Ordering::Acquire)
                || state.disconnected
            {
                return None;
            }
            if let Some(message) = state.messages.pop_front() {
                return Some(message);
            }
            state = self.changed.wait(state).ok()?;
        }
    }

    fn disconnect_current(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.disconnected = true;
            state.messages.clear();
            self.changed.notify_all();
        }
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            state.messages.clear();
        }
        self.changed.notify_all();
    }
}

/// One TSF text service's candidate-channel client.
pub struct CandidateTransport {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    snapshot: Mutex<Option<Arc<CandidateSnapshot>>>,
    actions: Mutex<VecDeque<(u64, CandidateAction)>>,
    viewports: Mutex<VecDeque<CandidateViewport>>,
    outbound: OutboundQueue,
    wake: Mutex<Option<ActionWaker>>,
    active: Mutex<Option<PipeStream>>,
    stop: AtomicBool,
    reconnected: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            snapshot: Mutex::new(None),
            actions: Mutex::new(VecDeque::with_capacity(ACTION_QUEUE_CAPACITY)),
            viewports: Mutex::new(VecDeque::with_capacity(1)),
            outbound: OutboundQueue::new(),
            wake: Mutex::new(None),
            active: Mutex::new(None),
            stop: AtomicBool::new(false),
            reconnected: AtomicBool::new(false),
        }
    }
}

impl CandidateTransport {
    pub fn append_candidates(&self, candidates: Vec<yivacy_ipc::CandidateItem>) -> bool {
        let Ok(mut latest) = self.shared.snapshot.lock() else {
            return false;
        };
        let Some(snapshot) = latest.as_mut() else {
            return false;
        };
        Arc::make_mut(snapshot)
            .candidates
            .extend_from_slice(&candidates);
        let result = self
            .shared
            .outbound
            .push(OutboundMessage::Append(candidates));
        drop(latest);
        self.finish_outbound_push(result)
    }
    pub fn start() -> io::Result<Self> {
        Self::start_at(UI_PIPE_NAME).map(|(transport, _)| transport)
    }

    pub fn start_at(pipe_name: &str) -> io::Result<(Self, String)> {
        let shared = Arc::new(Shared::new());
        let name = pipe_name.to_owned();
        let worker_name = name.clone();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("yivacy-candidate-client".to_owned())
            .spawn(move || {
                let client_id = next_client_id();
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
                            debug::log("transport", &format!("UI pipe connect failed: {error}"));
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

    /// Stores the newest state and queues it for asynchronous delivery.
    pub fn send_snapshot(&self, mut snapshot: CandidateSnapshot) -> bool {
        let Ok(mut latest) = self.shared.snapshot.lock() else {
            return false;
        };
        snapshot.revision = latest.as_ref().map_or(1, |previous| previous.revision + 1);
        let snapshot = Arc::new(snapshot);
        *latest = Some(Arc::clone(&snapshot));
        let result = self
            .shared
            .outbound
            .push(OutboundMessage::Snapshot(snapshot));
        drop(latest);
        self.finish_outbound_push(result)
    }

    /// Queues a caret anchor update in order with candidate snapshots and intents.
    pub fn send_anchor(&self, anchor: ScreenRect) -> bool {
        let Ok(mut latest) = self.shared.snapshot.lock() else {
            return false;
        };
        if let Some(snapshot) = latest.as_mut() {
            Arc::make_mut(snapshot).anchor = anchor;
        }
        let result = self.shared.outbound.push(OutboundMessage::Anchor(anchor));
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
        let current = Arc::make_mut(snapshot);
        current.visible = state.visible;
        current.selectable = state.selectable;
        current.anchor = state.anchor;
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
                Arc::make_mut(snapshot).selected_id = selected_id;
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
                debug::log(
                    "transport",
                    "candidate outbound queue overflow; reconnecting to replay latest snapshot",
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

    pub fn drain_actions(&self) -> Vec<(u64, CandidateAction)> {
        self.shared
            .actions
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

fn serve_connection(mut reader: PipeStream, client_id: &str, shared: Arc<Shared>) {
    reset_inbound_for_reconnect(&shared);
    shared.reconnected.store(true, Ordering::Release);
    let Ok(mut current) = shared.active.lock() else {
        return;
    };
    *current = Some(reader.clone());
    drop(current);

    let hello = UiMessage::Hello {
        client_id: client_id.to_owned(),
    };
    let Ok(hello) = encode_ui_message(&hello) else {
        reader.shutdown();
        clear_active(&shared);
        return;
    };
    if write_frame_timeout(&mut reader, &hello, WRITE_TIMEOUT).is_err()
        || shared.stop.load(Ordering::Acquire)
    {
        reader.shutdown();
        clear_active(&shared);
        return;
    }

    // Lock order matches send_snapshot: snapshot, then outbound queue. This
    // makes the replay a precise boundary between old and newly published state.
    if let Ok(latest) = shared.snapshot.lock() {
        shared.outbound.reset_for_reconnect(latest.clone());
    } else {
        reader.shutdown();
        clear_active(&shared);
        return;
    }

    let writer_pipe = reader.clone();
    let writer_shared = Arc::clone(&shared);
    let writer = thread::Builder::new()
        .name("yivacy-candidate-writer".to_owned())
        .spawn(move || {
            run_writer(writer_pipe, writer_shared);
        });

    let Ok(writer) = writer else {
        reader.shutdown();
        clear_active(&shared);
        return;
    };

    while !shared.stop.load(Ordering::Acquire) {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => break,
        };
        let Ok(message) = decode_ui_message(&frame) else {
            break;
        };
        match message {
            UiMessage::Candidate(CandidateMessage::Action {
                action,
                snapshot_revision,
            }) => {
                let inserted = shared
                    .actions
                    .lock()
                    .map(|mut queue| {
                        if queue.len() == ACTION_QUEUE_CAPACITY {
                            false
                        } else {
                            queue.push_back((snapshot_revision, action));
                            true
                        }
                    })
                    .unwrap_or(false);
                if !inserted {
                    // Preserve accepted actions; close this connection to make
                    // overflow visible instead of silently replacing an action.
                    break;
                }
                wake_owner(&shared);
            }
            UiMessage::Candidate(CandidateMessage::Viewport { viewport }) => {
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
                    wake_owner(&shared);
                }
            }
            UiMessage::Hello { .. } | UiMessage::Candidate(_) => break,
        }
    }

    shared.outbound.disconnect_current();
    reader.shutdown();
    let _ = writer.join();
    clear_active(&shared);
}

fn reset_inbound_for_reconnect(shared: &Shared) {
    if let Ok(mut actions) = shared.actions.lock() {
        actions.clear();
    }
    if let Ok(mut viewports) = shared.viewports.lock() {
        viewports.clear();
    }
}

fn run_writer(mut stream: PipeStream, shared: Arc<Shared>) {
    while let Some(message) = shared.outbound.pop(&shared.stop) {
        let messages = match message {
            OutboundMessage::Append(candidates) => {
                CandidateSnapshot::candidate_pages(candidates.into_iter())
            }
            OutboundMessage::Snapshot(snapshot) => (*snapshot).clone().into_messages(),
            OutboundMessage::State(state) => vec![CandidateMessage::State { state }],
            OutboundMessage::Intent(intent) => vec![CandidateMessage::Intent { intent }],
            OutboundMessage::Anchor(anchor) => vec![CandidateMessage::Anchor { anchor }],
        };
        for message in messages {
            let encoded = encode_ui_message(&UiMessage::Candidate(message));
            let Ok(encoded) = encoded else {
                shared.outbound.disconnect_current();
                stream.shutdown();
                return;
            };
            if write_frame_timeout(&mut stream, &encoded, WRITE_TIMEOUT).is_err() {
                shared.outbound.disconnect_current();
                stream.shutdown();
                return;
            }
        }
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

fn next_client_id() -> String {
    static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);
    format!(
        "tsf-{:x}-{:x}",
        std::process::id(),
        NEXT_CLIENT.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(transport);
}

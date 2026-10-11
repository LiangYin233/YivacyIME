//! Named Pipe channel between the TSF bridge and the candidate window.
//!
//! The bridge listens and the window connects. Frames are length-prefixed JSON
//! (`yivacy_ipc::CandidateMessage`). The bridge pushes snapshots, navigation
//! intents, and the settings-open signal; the window pushes viewport and action
//! messages back.

use crate::debug;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use yivacy_ipc::{
    CandidateAction, CandidateIntent, CandidateMessage, CandidateSnapshot, CandidateViewport,
    UiMessage, UI_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame, write_frame, PipeStream, UI_PIPE_NAME};

const ACTION_QUEUE_CAPACITY: usize = 32;
const VIEWPORT_QUEUE_CAPACITY: usize = 32;

type ActionWaker = Arc<dyn Fn() + Send + Sync>;
type ClientWriter = Arc<Mutex<PipeStream>>;

pub struct CandidateTransport {
    snapshot: Arc<Mutex<Option<CandidateSnapshot>>>,
    actions: Arc<Mutex<VecDeque<CandidateAction>>>,
    viewports: Arc<Mutex<VecDeque<CandidateViewport>>>,
    clients: Arc<Mutex<Vec<(u64, ClientWriter)>>>,
    wake: Arc<Mutex<Option<ActionWaker>>>,
    stop: Arc<AtomicBool>,
    pipe_name: String,
    worker: Option<thread::JoinHandle<()>>,
}

impl CandidateTransport {
    pub fn start() -> std::io::Result<Self> {
        Self::start_at(UI_PIPE_NAME).map(|(transport, _)| transport)
    }

    pub fn start_at(pipe_name: &str) -> std::io::Result<(Self, String)> {
        let snapshot = Arc::new(Mutex::new(None));
        let actions = Arc::new(Mutex::new(VecDeque::with_capacity(ACTION_QUEUE_CAPACITY)));
        let viewports = Arc::new(Mutex::new(VecDeque::with_capacity(VIEWPORT_QUEUE_CAPACITY)));
        let clients: Arc<Mutex<Vec<(u64, ClientWriter)>>> = Arc::new(Mutex::new(Vec::new()));
        let wake: Arc<Mutex<Option<ActionWaker>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_snapshot = Arc::clone(&snapshot);
        let worker_actions = Arc::clone(&actions);
        let worker_viewports = Arc::clone(&viewports);
        let worker_clients = Arc::clone(&clients);
        let worker_wake = Arc::clone(&wake);
        let worker_stop = Arc::clone(&stop);
        let name = pipe_name.to_owned();
        let worker_name = name.clone();
        let worker = thread::Builder::new()
            .name("yivacy-candidate-pipe".to_owned())
            .spawn(move || {
                let mut first_instance = true;
                let mut next_client: u64 = 0;
                while !worker_stop.load(Ordering::Acquire) {
                    let stream = match PipeStream::server(&worker_name, first_instance) {
                        Ok(stream) => stream,
                        Err(error) => {
                            debug::log("transport", &format!("pipe accept failed: {error}"));
                            thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                    };
                    first_instance = false;
                    let id = next_client;
                    next_client = next_client.wrapping_add(1);
                    let snapshot = Arc::clone(&worker_snapshot);
                    let actions = Arc::clone(&worker_actions);
                    let viewports = Arc::clone(&worker_viewports);
                    let clients = Arc::clone(&worker_clients);
                    let wake = Arc::clone(&worker_wake);
                    let _ = thread::Builder::new()
                        .name("yivacy-candidate-conn".to_owned())
                        .spawn(move || {
                            debug::log("transport", &format!("connection {id} accepted"));
                            serve_connection(
                                id, stream, &snapshot, &actions, &viewports, &clients, &wake,
                            );
                            debug::log("transport", &format!("connection {id} ended"));
                        });
                }
            })?;
        Ok((
            Self {
                snapshot,
                actions,
                viewports,
                clients,
                wake,
                stop,
                pipe_name: name.clone(),
                worker: Some(worker),
            },
            name,
        ))
    }

    pub fn set_action_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.wake.lock() {
            *slot = Some(Arc::new(waker));
        }
    }

    pub fn send_snapshot(&self, snapshot: CandidateSnapshot) -> bool {
        if let Ok(mut slot) = self.snapshot.lock() {
            *slot = Some(snapshot.clone());
        }
        self.broadcast(&UiMessage::Candidate(CandidateMessage::Snapshot {
            snapshot,
        }));
        true
    }

    pub fn send_intent(&self, intent: CandidateIntent) -> bool {
        self.broadcast(&UiMessage::Candidate(CandidateMessage::Intent { intent }));
        true
    }

    pub fn drain_actions(&self) -> Vec<CandidateAction> {
        self.actions
            .lock()
            .map(|mut actions| actions.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn drain_viewports(&self) -> Vec<CandidateViewport> {
        self.viewports
            .lock()
            .map(|mut viewports| viewports.drain(..).collect())
            .unwrap_or_default()
    }

    fn broadcast(&self, message: &UiMessage) {
        if let Ok(mut clients) = self.clients.lock() {
            clients.retain(|(_, writer)| write_to(writer, message));
        }
    }
}

fn write_to(writer: &ClientWriter, message: &UiMessage) -> bool {
    let Ok(payload) = yivacy_ipc::encode_ui_message(message) else {
        return false;
    };
    let Ok(mut stream) = writer.lock() else {
        return false;
    };
    write_frame(&mut *stream, &payload).is_ok()
}

fn serve_connection(
    id: u64,
    mut stream: PipeStream,
    snapshot: &Arc<Mutex<Option<CandidateSnapshot>>>,
    actions: &Arc<Mutex<VecDeque<CandidateAction>>>,
    viewports: &Arc<Mutex<VecDeque<CandidateViewport>>>,
    clients: &Arc<Mutex<Vec<(u64, ClientWriter)>>>,
    wake: &Arc<Mutex<Option<ActionWaker>>>,
) {
    let hello = match read_frame(&mut stream)
        .ok()
        .flatten()
        .and_then(|frame| yivacy_ipc::decode_ui_message(&frame).ok())
    {
        Some(UiMessage::Hello {
            protocol_version,
            client_id,
        }) if protocol_version == UI_PROTOCOL_VERSION => {
            debug::log("transport", &format!("ui hello accepted {client_id}"));
            client_id
        }
        _ => {
            debug::log("transport", "ui pipe hello rejected");
            return;
        }
    };
    let Ok(writer_stream) = clone_pipe(&stream) else {
        return;
    };
    let writer = Arc::new(Mutex::new(writer_stream));
    if let Ok(mut list) = clients.lock() {
        list.push((id, Arc::clone(&writer)));
    }
    if let Some(current) = snapshot.lock().ok().and_then(|slot| slot.clone()) {
        let _ = write_to(
            &writer,
            &UiMessage::Candidate(CandidateMessage::Snapshot { snapshot: current }),
        );
    }

    loop {
        match read_frame(&mut stream)
            .map_err(|_error| yivacy_ipc::ProtocolErrorCode::InvalidCandidateMessage)
            .and_then(|frame| {
                debug::log("transport", "ui frame received");
                frame
                    .ok_or(yivacy_ipc::ProtocolErrorCode::InvalidCandidateMessage)
                    .and_then(|frame| yivacy_ipc::decode_ui_message(&frame))
                    .map(Some)
            }) {
            Ok(Some(UiMessage::Candidate(CandidateMessage::Action { action }))) => {
                if let Ok(mut queue) = actions.lock() {
                    if queue.len() >= ACTION_QUEUE_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(action);
                }
                wake_listener(wake);
                continue;
            }
            Ok(Some(UiMessage::Candidate(CandidateMessage::Viewport { viewport }))) => {
                if let Ok(mut queue) = viewports.lock() {
                    if queue.len() >= VIEWPORT_QUEUE_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(viewport);
                }
                wake_listener(wake);
                continue;
            }
            Ok(Some(UiMessage::Candidate(CandidateMessage::SettingsOpen))) => {
                debug::log("transport", "settings open received");
                let peers = clients
                    .try_lock()
                    .map(|clients| {
                        clients
                            .iter()
                            .map(|(_, peer)| Arc::clone(peer))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                for peer in peers {
                    let sent =
                        write_to(&peer, &UiMessage::Candidate(CandidateMessage::SettingsOpen));
                    debug::log("transport", &format!("settings broadcast sent={sent}"));
                }
                continue;
            }
            Ok(Some(UiMessage::Control(request))) => {
                if let Some(response) = crate::control::handle_ui_request(&request, &hello) {
                    let _ = write_to(&writer, &UiMessage::ControlResult(response));
                }
                continue;
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break,
        }
    }

    if let Ok(mut list) = clients.lock() {
        list.retain(|(client_id, _)| *client_id != id);
    }
}

fn clone_pipe(stream: &PipeStream) -> Result<PipeStream, std::io::Error> {
    stream
        .duplicate()
        .map_err(|error| std::io::Error::other(error.to_string()))
}

fn wake_listener(wake: &Arc<Mutex<Option<ActionWaker>>>) {
    let listener = wake.lock().ok().and_then(|slot| slot.clone());
    if let Some(listener) = listener {
        listener();
    }
}

impl Drop for CandidateTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = PipeStream::connect(&self.pipe_name, Duration::from_millis(100));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;

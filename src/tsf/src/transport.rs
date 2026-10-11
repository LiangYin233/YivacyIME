//! Loopback socket channel between the TSF bridge and the candidate window.
//!
//! The bridge listens and the window connects. Frames are length-prefixed JSON
//! ([`yivacy_ipc::CandidateMessage`]). The bridge pushes snapshots, navigation
//! intents, and the settings-open signal; the window pushes the viewport it
//! shows plus any commit or cancel verdict.
//!
//! One blocking reader thread per connection owns the read half. Everything the
//! bridge sends goes through a shared, mutex-guarded write half, so a push never
//! races the reader and never needs a second thread that could leak.

use crate::debug;
use std::collections::VecDeque;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use yivacy_ipc::{
    read_candidate_frame, write_candidate_frame, CandidateAction, CandidateIntent,
    CandidateMessage, CandidateSnapshot, CandidateViewport, CANDIDATE_SOCKET_ADDR,
};

const ACTION_QUEUE_CAPACITY: usize = 32;
const VIEWPORT_QUEUE_CAPACITY: usize = 32;

/// Callback the socket worker runs after it queues one candidate action.
type ActionWaker = Arc<dyn Fn() + Send + Sync>;

/// One connected window's write half.
type ClientWriter = Arc<Mutex<TcpStream>>;

pub struct CandidateTransport {
    snapshot: Arc<Mutex<Option<CandidateSnapshot>>>,
    actions: Arc<Mutex<VecDeque<CandidateAction>>>,
    viewports: Arc<Mutex<VecDeque<CandidateViewport>>>,
    clients: Arc<Mutex<Vec<(u64, ClientWriter)>>>,
    wake: Arc<Mutex<Option<ActionWaker>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl CandidateTransport {
    /// Binds the product endpoint used by the candidate window.
    pub fn start() -> std::io::Result<Self> {
        Self::start_at(CANDIDATE_SOCKET_ADDR).map(|(transport, _)| transport)
    }

    /// Binds an explicit address and reports where it listens.
    ///
    /// `start` uses the product endpoint; this entry point lets a test bind an
    /// OS-assigned port instead of racing whatever else owns the fixed one.
    pub fn start_at(address: &str) -> std::io::Result<(Self, std::net::SocketAddr)> {
        let listener = TcpListener::bind(address)?;
        let bound = listener.local_addr()?;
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
        let worker = thread::Builder::new()
            .name("yivacy-candidate-socket".to_owned())
            .spawn(move || {
                listener.set_nonblocking(true).ok();
                let mut next_client: u64 = 0;
                while !worker_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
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
                                    serve_connection(
                                        id, stream, &snapshot, &actions, &viewports, &clients,
                                        &wake,
                                    );
                                });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(error) => {
                            debug::log("transport", &format!("socket accept failed: {error}"));
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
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
                worker: Some(worker),
            },
            bound,
        ))
    }

    /// Installs the callback the socket worker runs after it queues an action.
    ///
    /// A click arrives on a connection thread, while the edit session it needs may
    /// only run on the TSF thread. This hook is what turns that click into work on
    /// the owning thread instead of waiting for the next key press.
    pub fn set_action_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.wake.lock() {
            *slot = Some(Arc::new(waker));
        }
    }

    /// Stores the newest snapshot and pushes it to every connected window.
    pub fn send_snapshot(&self, snapshot: CandidateSnapshot) -> bool {
        if let Ok(mut slot) = self.snapshot.lock() {
            *slot = Some(snapshot.clone());
        }
        self.broadcast(&CandidateMessage::Snapshot { snapshot });
        true
    }

    /// Pushes one navigation intent to every connected window.
    pub fn send_intent(&self, intent: CandidateIntent) -> bool {
        self.broadcast(&CandidateMessage::Intent { intent });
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

    /// Sends one frame to every live window, pruning the ones that no longer read.
    fn broadcast(&self, message: &CandidateMessage) {
        if let Ok(mut clients) = self.clients.lock() {
            clients.retain(|(_, writer)| write_to(writer, message));
        }
    }
}

/// Writes one frame to one client, reporting whether the peer still reads.
fn write_to(writer: &ClientWriter, message: &CandidateMessage) -> bool {
    let Ok(mut stream) = writer.lock() else {
        return false;
    };
    write_candidate_frame(&mut *stream, message).is_ok()
}

/// Serves one window connection until it closes.
fn serve_connection(
    id: u64,
    stream: TcpStream,
    snapshot: &Arc<Mutex<Option<CandidateSnapshot>>>,
    actions: &Arc<Mutex<VecDeque<CandidateAction>>>,
    viewports: &Arc<Mutex<VecDeque<CandidateViewport>>>,
    clients: &Arc<Mutex<Vec<(u64, ClientWriter)>>>,
    wake: &Arc<Mutex<Option<ActionWaker>>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let Ok(writer) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(writer));
    if let Ok(mut list) = clients.lock() {
        list.push((id, Arc::clone(&writer)));
    }
    // A fresh window renders immediately from the newest snapshot.
    if let Some(current) = snapshot.lock().ok().and_then(|slot| slot.clone()) {
        let _ = write_to(&writer, &CandidateMessage::Snapshot { snapshot: current });
    }

    let mut reader = stream;
    loop {
        match read_candidate_frame(&mut reader) {
            Ok(Some(CandidateMessage::Action { action })) => {
                if let Ok(mut queue) = actions.lock() {
                    if queue.len() >= ACTION_QUEUE_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(action);
                }
                wake_listener(wake);
            }
            Ok(Some(CandidateMessage::Viewport { viewport })) => {
                if let Ok(mut queue) = viewports.lock() {
                    if queue.len() >= VIEWPORT_QUEUE_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(viewport);
                }
                // The key path resolves numbers against the cached viewport, so a
                // fresh report must reach the owning thread without waiting for a key.
                wake_listener(wake);
            }
            // A window asking for the settings surface is a signal the bridge
            // rebroadcasts; it is how the language-bar menu reaches the window.
            Ok(Some(CandidateMessage::SettingsOpen)) => {
                if let Ok(clients) = clients.lock() {
                    for (_, peer) in clients.iter() {
                        let _ = write_to(peer, &CandidateMessage::SettingsOpen);
                    }
                }
            }
            // The window never sends snapshots or intents.
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) => {
                debug::log("transport", &format!("candidate frame rejected: {error:?}"));
                break;
            }
        }
    }

    if let Ok(mut list) = clients.lock() {
        list.retain(|(client_id, _)| *client_id != id);
    }
    let _ = reader.shutdown(std::net::Shutdown::Both);
}

/// Notifies the listener without holding its lock across the callback.
fn wake_listener(wake: &Arc<Mutex<Option<ActionWaker>>>) {
    let listener = wake.lock().ok().and_then(|slot| slot.clone());
    if let Some(listener) = listener {
        listener();
    }
}

impl Drop for CandidateTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CandidateTransport;
    use std::io::Write;
    use std::net::TcpStream;
    use std::time::Duration;
    use yivacy_ipc::{
        read_candidate_frame, write_candidate_frame, CandidateAction, CandidateIntent,
        CandidateMessage, CandidateNav, CandidateSnapshot, CandidateViewport, ScreenRect,
        CANDIDATE_PROTOCOL_VERSION,
    };

    /// One connected window, as the Tauri client would be.
    struct Window {
        stream: TcpStream,
    }

    impl Window {
        fn connect(address: &str) -> Self {
            let stream = TcpStream::connect(address).expect("candidate endpoint accepts");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            Self { stream }
        }

        fn send(&mut self, message: &CandidateMessage) {
            write_candidate_frame(&mut self.stream, message).expect("frame writes");
            self.stream.flush().expect("flush");
        }

        fn recv(&mut self) -> CandidateMessage {
            read_candidate_frame(&mut self.stream)
                .expect("frame reads")
                .expect("a frame")
        }
    }

    fn snapshot(revision: u64) -> CandidateSnapshot {
        CandidateSnapshot {
            protocol_version: CANDIDATE_PROTOCOL_VERSION,
            context_id: "ctx-1".to_owned(),
            revision,
            visible: true,
            anchor: ScreenRect {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            },
            candidates: vec![yivacy_ipc::CandidateItem {
                id: 4,
                ordinal: 1,
                text: "书".to_owned(),
                annotation: None,
            }],
        }
    }

    #[test]
    fn snapshots_and_intents_are_pushed_to_a_connected_window() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("socket server starts");
        let mut window = Window::connect(&bound.to_string());
        assert!(transport.send_snapshot(snapshot(2)));
        match window.recv() {
            CandidateMessage::Snapshot { snapshot } => assert_eq!(snapshot.revision, 2),
            other => panic!("unexpected frame {other:?}"),
        }
        assert!(transport.send_intent(CandidateIntent::new(
            "ctx-1".to_owned(),
            2,
            CandidateNav::Move { delta: 1 }
        )));
        match window.recv() {
            CandidateMessage::Intent { intent } => {
                assert_eq!(intent.nav, CandidateNav::Move { delta: 1 })
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }

    #[test]
    fn a_fresh_window_receives_the_newest_snapshot_on_connect() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("socket server starts");
        assert!(transport.send_snapshot(snapshot(7)));
        let mut window = Window::connect(&bound.to_string());
        match window.recv() {
            CandidateMessage::Snapshot { snapshot } => assert_eq!(snapshot.revision, 7),
            other => panic!("unexpected frame {other:?}"),
        }
    }

    #[test]
    fn window_actions_reach_the_queue_and_wake_the_owner() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("socket server starts");
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&woken);
        transport.set_action_waker(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        let mut window = Window::connect(&bound.to_string());
        let action = CandidateAction::Select {
            context_id: "ctx-1".to_owned(),
            revision: 3,
            candidate_id: 4,
        };
        window.send(&CandidateMessage::Action {
            action: action.clone(),
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while woken.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(woken.load(Ordering::SeqCst), 1, "one action wakes once");
        assert_eq!(transport.drain_actions(), vec![action]);
        assert!(transport.drain_actions().is_empty(), "drained once");
    }

    #[test]
    fn window_viewports_reach_the_queue() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("socket server starts");
        let mut window = Window::connect(&bound.to_string());
        let viewport = CandidateViewport {
            context_id: "ctx-1".to_owned(),
            revision: 3,
            page_index: 0,
            page_count: 1,
            visible_ids: vec![4],
            selected_id: Some(4),
        };
        window.send(&CandidateMessage::Viewport {
            viewport: viewport.clone(),
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut received = Vec::new();
        while received.is_empty() && std::time::Instant::now() < deadline {
            received = transport.drain_viewports();
            if received.is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(received, vec![viewport]);
    }

    #[test]
    fn a_window_settings_request_is_rebroadcast() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("socket server starts");
        let _transport = transport;
        let mut asker = Window::connect(&bound.to_string());
        let mut listener = Window::connect(&bound.to_string());
        asker.send(&CandidateMessage::SettingsOpen);
        assert_eq!(listener.recv(), CandidateMessage::SettingsOpen);
    }
}

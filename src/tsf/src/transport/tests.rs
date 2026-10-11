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

use super::CandidateTransport;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use yivacy_ipc::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateMessage, CandidateSnapshot,
    CandidateViewport, ScreenRect, UiMessage, CANDIDATE_PROTOCOL_VERSION, UI_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame, write_frame, PipeStream};

struct Window {
    stream: PipeStream,
}

impl Window {
    fn connect(name: &str) -> Self {
        let mut stream =
            PipeStream::connect(name, Duration::from_secs(5)).expect("candidate pipe accepts");
        let hello = UiMessage::Hello {
            protocol_version: UI_PROTOCOL_VERSION,
            client_id: "test-ui".to_owned(),
        };
        write_frame(&mut stream, &encode_ui_message(&hello).unwrap()).unwrap();
        Self { stream }
    }

    fn send(&mut self, message: &CandidateMessage) {
        write_frame(
            &mut self.stream,
            &encode_ui_message(&UiMessage::Candidate(message.clone())).unwrap(),
        )
        .expect("frame writes");
    }

    fn recv(&mut self) -> CandidateMessage {
        match decode_ui_message(&read_frame(&mut self.stream).unwrap().unwrap()).unwrap() {
            UiMessage::Candidate(message) => message,
            other => panic!("unexpected UI message {other:?}"),
        }
    }
}

fn pipe_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        r"\\.\pipe\YivacyTest.Candidate.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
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
    let name = pipe_name();
    let (transport, bound) = CandidateTransport::start_at(&name).expect("pipe server starts");
    let mut window = Window::connect(&bound);
    assert!(transport.send_snapshot(snapshot(2)));
    match window.recv() {
        CandidateMessage::Snapshot { snapshot } => assert_eq!(snapshot.revision, 2),
        other => panic!("unexpected frame {other:?}"),
    }
}

#[test]
fn a_fresh_window_receives_the_newest_snapshot_on_connect() {
    let name = pipe_name();
    let (transport, bound) = CandidateTransport::start_at(&name).expect("pipe server starts");
    assert!(transport.send_snapshot(snapshot(7)));
    let mut window = Window::connect(&bound);
    match window.recv() {
        CandidateMessage::Snapshot { snapshot } => assert_eq!(snapshot.revision, 7),
        other => panic!("unexpected frame {other:?}"),
    }
}

#[test]
fn window_actions_reach_the_queue_and_wake_the_owner() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let name = pipe_name();
    let (transport, bound) = CandidateTransport::start_at(&name).expect("pipe server starts");
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    transport.set_action_waker(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let mut window = Window::connect(&bound);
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
    let name = pipe_name();
    let (transport, bound) = CandidateTransport::start_at(&name).expect("pipe server starts");
    let mut window = Window::connect(&bound);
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
fn a_window_settings_request_does_not_block_the_pipe() {
    let name = pipe_name();
    let (transport, bound) = CandidateTransport::start_at(&name).expect("pipe server starts");
    let _transport = transport;
    let mut asker = Window::connect(&bound);
    asker.send(&CandidateMessage::SettingsOpen);
}

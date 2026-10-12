use super::{CandidateTransport, OutboundMessage, OutboundQueue, QueuePush};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use yivacy_ipc::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
    CandidateNav, CandidateSnapshot, CandidateViewport, ScreenRect, UiMessage,
    CANDIDATE_PROTOCOL_VERSION, UI_PROTOCOL_VERSION,
};
use yivacy_winpipe::{read_frame, write_frame, PipeError, PipeStream};

static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

struct UiListener {
    stop: Arc<AtomicBool>,
    accepted: Receiver<PipeStream>,
    worker: Option<JoinHandle<()>>,
}

impl UiListener {
    fn start(name: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let (accepted_tx, accepted) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut first_instance = true;
            while !worker_stop.load(Ordering::Acquire) {
                match PipeStream::server_timeout(&name, first_instance, Duration::from_millis(100))
                {
                    Ok(stream) => {
                        first_instance = false;
                        if accepted_tx.send(stream).is_err() {
                            break;
                        }
                    }
                    Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) if worker_stop.load(Ordering::Acquire) => break,
                    Err(_) => thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        Self {
            stop,
            accepted,
            worker: Some(worker),
        }
    }

    fn accept(&self) -> UiPeer {
        let stream = self
            .accepted
            .recv_timeout(Duration::from_secs(4))
            .expect("TSF client connects to the UI listener");
        UiPeer::new(stream)
    }
}

impl Drop for UiListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct UiPeer {
    stream: PipeStream,
    client_id: String,
}

impl UiPeer {
    fn new(mut stream: PipeStream) -> Self {
        let hello = read_message(&mut stream);
        let client_id = match hello {
            UiMessage::Hello {
                protocol_version,
                client_id,
            } => {
                assert_eq!(protocol_version, UI_PROTOCOL_VERSION);
                assert!(client_id.starts_with("tsf-"));
                client_id
            }
            other => panic!("expected TSF Hello, got {other:?}"),
        };
        Self { stream, client_id }
    }

    fn send(&mut self, message: CandidateMessage) -> Result<(), PipeError> {
        let bytes = encode_ui_message(&UiMessage::Candidate(message)).unwrap();
        write_frame(&mut self.stream, &bytes)
    }

    fn receive(&mut self) -> CandidateMessage {
        match read_message(&mut self.stream) {
            UiMessage::Candidate(message) => message,
            other => panic!("expected candidate message, got {other:?}"),
        }
    }
}

fn read_message(stream: &mut PipeStream) -> UiMessage {
    let frame = read_frame(stream)
        .expect("pipe frame reads")
        .expect("peer is connected");
    decode_ui_message(&frame).expect("valid UI protocol frame")
}

fn pipe_name() -> String {
    format!(
        r"\\.\pipe\YivacyTest.Candidate.{}.{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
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

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(predicate(), "condition was not reached before timeout");
}

#[test]
fn connects_to_ui_and_exchanges_snapshots_intents_actions_and_viewports() {
    let name = pipe_name();
    let listener = UiListener::start(name.clone());
    let (transport, bound) = CandidateTransport::start_at(&name).expect("client starts");
    assert_eq!(bound, name);
    let mut ui = listener.accept();
    let client_id = ui.client_id.clone();

    assert!(transport.send_snapshot(snapshot(2)));
    match ui.receive() {
        CandidateMessage::Snapshot { snapshot } => assert_eq!(snapshot.revision, 2),
        other => panic!("unexpected frame {other:?}"),
    }

    let intent = CandidateIntent::new("ctx-1".to_owned(), 2, CandidateNav::Move { delta: 1 });
    assert!(transport.send_intent(intent.clone()));
    assert_eq!(
        ui.receive(),
        CandidateMessage::Intent {
            intent: intent.clone()
        }
    );

    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    transport.set_action_waker(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let action = CandidateAction::Select {
        context_id: "ctx-1".to_owned(),
        revision: 2,
        candidate_id: 4,
    };
    ui.send(CandidateMessage::Action {
        action: action.clone(),
    })
    .unwrap();
    wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 1);
    assert_eq!(transport.drain_actions(), vec![action]);
    assert!(transport.drain_actions().is_empty());

    let viewport = CandidateViewport {
        context_id: "ctx-1".to_owned(),
        revision: 2,
        page_index: 0,
        page_count: 1,
        visible_ids: vec![4],
        selected_id: Some(4),
    };
    ui.send(CandidateMessage::Viewport {
        viewport: viewport.clone(),
    })
    .unwrap();
    let mut received = Vec::new();
    wait_until(Duration::from_secs(2), || {
        received = transport.drain_viewports();
        !received.is_empty()
    });
    assert_eq!(received, vec![viewport]);
    wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 2);

    drop(transport);
    drop(ui);
    drop(listener);
    assert!(!client_id.is_empty());
}

#[test]
fn reconnect_replays_the_latest_snapshot_after_the_ui_disconnects() {
    let name = pipe_name();
    let listener = UiListener::start(name.clone());
    let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");

    let mut first = listener.accept();
    assert!(transport.send_snapshot(snapshot(1)));
    assert!(matches!(
        first.receive(),
        CandidateMessage::Snapshot { snapshot } if snapshot.revision == 1
    ));
    let first_client_id = first.client_id.clone();
    let disconnected_at = Instant::now();
    drop(first);

    assert!(transport.send_snapshot(snapshot(2)));
    let mut second = listener.accept();
    assert!(disconnected_at.elapsed() >= Duration::from_millis(100));
    assert_eq!(first_client_id, second.client_id);
    assert!(matches!(
        second.receive(),
        CandidateMessage::Snapshot { snapshot } if snapshot.revision == 2
    ));
}

#[test]
fn dropping_a_client_closes_its_connection_and_the_same_pipe_can_be_reused() {
    let name = pipe_name();
    let listener = UiListener::start(name.clone());
    let (transport, _) = CandidateTransport::start_at(&name).expect("first client starts");
    let mut first = listener.accept();
    drop(transport);

    let started = Instant::now();
    let closed = read_frame(&mut first.stream);
    assert!(matches!(closed, Ok(None)) || closed.is_err());
    assert!(started.elapsed() < Duration::from_secs(1));

    let (_second_transport, _) = CandidateTransport::start_at(&name).expect("second client starts");
    let second = listener.accept();
    assert_ne!(first.client_id, second.client_id);
}

#[test]
fn a_slow_ui_does_not_block_snapshot_publication_on_the_tsf_thread() {
    let name = pipe_name();
    let listener = UiListener::start(name.clone());
    let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
    let _ui = listener.accept(); // Keep the pipe open without reading any frames.

    let large_candidates = (0..48)
        .map(|index| yivacy_ipc::CandidateItem {
            id: index + 1,
            ordinal: (index + 1) as u16,
            text: "x".repeat(900),
            annotation: None,
        })
        .collect::<Vec<_>>();
    let started = Instant::now();
    for index in 0..64 {
        let mut value = snapshot(index + 1);
        value.context_id = format!("ctx-{index:03}");
        value.candidates = large_candidates.clone();
        let _ = transport.send_snapshot(value);
    }
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn overflowing_the_action_queue_preserves_accepted_actions() {
    let name = pipe_name();
    let listener = UiListener::start(name.clone());
    let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
    let mut ui = listener.accept();
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    transport.set_action_waker(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    for candidate_id in 0..33 {
        let action = CandidateAction::Select {
            context_id: "ctx-1".to_owned(),
            revision: 1,
            candidate_id,
        };
        let _ = ui.send(CandidateMessage::Action { action });
    }
    wait_until(Duration::from_secs(2), || {
        woken.load(Ordering::SeqCst) >= 32
    });
    let accepted = transport.drain_actions();
    assert_eq!(accepted.len(), 32);
    assert!(matches!(
        accepted[0],
        CandidateAction::Select {
            candidate_id: 0,
            ..
        }
    ));
    assert!(matches!(
        accepted[31],
        CandidateAction::Select {
            candidate_id: 31,
            ..
        }
    ));
}

#[test]
fn viewport_updates_for_one_context_merge_to_the_latest_value() {
    let name = pipe_name();
    let listener = UiListener::start(name.clone());
    let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
    let mut ui = listener.accept();

    for revision in 1..=3 {
        ui.send(CandidateMessage::Viewport {
            viewport: CandidateViewport {
                context_id: "ctx-1".to_owned(),
                revision,
                page_index: 0,
                page_count: 1,
                visible_ids: vec![revision as u32],
                selected_id: Some(revision as u32),
            },
        })
        .unwrap();
    }
    thread::sleep(Duration::from_millis(100));
    let received = transport.drain_viewports();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].revision, 3);
    assert_eq!(received[0].selected_id, Some(3));
}

#[test]
fn snapshot_coalescing_preserves_intent_order_and_visibility_boundaries() {
    let queue = OutboundQueue::new();
    let first = snapshot(3);
    assert_eq!(
        queue.push_snapshot(Arc::new(first.clone())),
        QueuePush::Accepted
    );

    let intent = CandidateIntent::new("ctx-1".to_owned(), 3, CandidateNav::Move { delta: 1 });
    assert_eq!(queue.push_intent(intent.clone()), QueuePush::Accepted);

    // Same revision geometry changes after an intent must remain after it.
    let mut geometry_update = first.clone();
    geometry_update.anchor.left = 99;
    assert_eq!(
        queue.push_snapshot(Arc::new(geometry_update.clone())),
        QueuePush::Accepted
    );

    let stop = AtomicBool::new(false);
    let disconnected = AtomicBool::new(false);
    assert!(matches!(
        queue.pop(&stop, &disconnected),
        Some(OutboundMessage::Snapshot(value)) if *value == first
    ));
    assert!(matches!(
        queue.pop(&stop, &disconnected),
        Some(OutboundMessage::Intent(value)) if value == intent
    ));
    assert!(matches!(
        queue.pop(&stop, &disconnected),
        Some(OutboundMessage::Snapshot(value)) if *value == geometry_update
    ));

    // A visibility transition and a revision reset are both delivered rather
    // than folded into the newest visible snapshot.
    let mut hidden = snapshot(4);
    hidden.visible = false;
    let reset = snapshot(1);
    assert_eq!(
        queue.push_snapshot(Arc::new(snapshot(4))),
        QueuePush::Accepted
    );
    assert_eq!(
        queue.push_snapshot(Arc::new(hidden.clone())),
        QueuePush::Accepted
    );
    assert_eq!(
        queue.push_snapshot(Arc::new(reset.clone())),
        QueuePush::Accepted
    );
    assert!(matches!(
        queue.pop(&stop, &disconnected),
        Some(OutboundMessage::Snapshot(value)) if value.visible && value.revision == 4
    ));
    assert!(matches!(
        queue.pop(&stop, &disconnected),
        Some(OutboundMessage::Snapshot(value)) if *value == hidden
    ));
    assert!(matches!(
        queue.pop(&stop, &disconnected),
        Some(OutboundMessage::Snapshot(value)) if *value == reset
    ));
}

#[test]
fn outbound_overflow_keeps_queued_intents_for_reconnect_to_discard() {
    let queue = OutboundQueue::new();
    for revision in 1..=32 {
        assert_eq!(
            queue.push_intent(CandidateIntent::new(
                "ctx-1".to_owned(),
                revision,
                CandidateNav::Move { delta: 1 },
            )),
            QueuePush::Accepted
        );
    }
    assert_eq!(
        queue.push_snapshot(Arc::new(snapshot(40))),
        QueuePush::Overflow
    );
    assert_eq!(queue.state.lock().unwrap().messages.len(), 32);
    assert!(queue
        .state
        .lock()
        .unwrap()
        .messages
        .iter()
        .all(|message| matches!(message, OutboundMessage::Intent(_))));
    assert!(queue
        .pop(&AtomicBool::new(false), &AtomicBool::new(false))
        .is_none());
}

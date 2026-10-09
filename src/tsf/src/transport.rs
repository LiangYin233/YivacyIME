//! Non-blocking Windows named-pipe transport for the Tauri candidate window.

use crate::debug;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

fn transport_debug(message: &str) {
    debug::log("transport", message);
}
use yivacy_ipc::{
    decode_candidate_message, encode_candidate_message, CandidateAction, CandidateSnapshot,
    CandidateWireMessage, CANDIDATE_PIPE_NAME, MAX_REQUEST_BYTES,
};

const SNAPSHOT_QUEUE_CAPACITY: usize = 8;
const ACTION_QUEUE_CAPACITY: usize = 32;

pub struct CandidateTransport {
    snapshots: Arc<SnapshotQueue>,
    actions: Arc<Mutex<VecDeque<CandidateAction>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

struct SnapshotQueue {
    values: Mutex<VecDeque<CandidateSnapshot>>,
    wake: Condvar,
}

impl SnapshotQueue {
    fn new() -> Self {
        Self {
            values: Mutex::new(VecDeque::with_capacity(SNAPSHOT_QUEUE_CAPACITY)),
            wake: Condvar::new(),
        }
    }

    fn push(&self, snapshot: CandidateSnapshot) {
        let Ok(mut values) = self.values.lock() else {
            return;
        };
        if values.len() >= SNAPSHOT_QUEUE_CAPACITY {
            values.pop_front();
        }
        values.push_back(snapshot);
        self.wake.notify_one();
    }

    fn pop_timeout(&self, timeout: Duration) -> Option<CandidateSnapshot> {
        let mut values = self.values.lock().ok()?;
        if values.is_empty() {
            let (guard, _) = self.wake.wait_timeout(values, timeout).ok()?;
            values = guard;
        }
        values.pop_front()
    }

    fn wake_all(&self) {
        self.wake.notify_all();
    }
}

impl CandidateTransport {
    /// Starts the pipe worker against the default candidate endpoint.
    ///
    /// Thread creation failure is recoverable: the IME keeps processing text and
    /// simply runs without the candidate surface.
    pub fn start() -> std::io::Result<Self> {
        Self::start_with_pipe(candidate_pipe_name())
    }

    /// Starts the pipe worker against an explicit endpoint.
    ///
    /// The TSF adapter uses [`Self::start`]; this entry point exists so the send
    /// path can be exercised against a local listener.
    pub fn start_with_pipe(pipe_name: String) -> std::io::Result<Self> {
        let snapshots = Arc::new(SnapshotQueue::new());
        let actions = Arc::new(Mutex::new(VecDeque::with_capacity(ACTION_QUEUE_CAPACITY)));
        let action_queue = Arc::clone(&actions);
        let snapshot_queue = Arc::clone(&snapshots);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("yivacy-candidate-pipe".to_owned())
            .spawn(move || {
                transport_worker(pipe_name, snapshot_queue, action_queue, worker_stop);
            })?;
        Ok(Self {
            snapshots,
            actions,
            stop,
            worker: Some(worker),
        })
    }

    /// Never waits for the UI process or pipe connection.
    pub fn send_snapshot(&self, snapshot: CandidateSnapshot) -> bool {
        self.snapshots.push(snapshot);
        true
    }

    /// Drains validated candidate actions on the TSF-owned thread.
    pub fn drain_actions(&self) -> Vec<CandidateAction> {
        let Ok(mut actions) = self.actions.lock() else {
            return Vec::new();
        };
        actions.drain(..).collect()
    }
}

impl Drop for CandidateTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.snapshots.wake_all();
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

fn transport_worker(
    pipe_name: String,
    snapshot_queue: Arc<SnapshotQueue>,
    actions: Arc<Mutex<VecDeque<CandidateAction>>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        let Some(pipe) = connect_pipe(&pipe_name) else {
            sleep_or_stop(&stop, Duration::from_millis(250));
            continue;
        };
        transport_debug("pipe connected");
        let Ok(writer) = pipe.try_clone() else {
            sleep_or_stop(&stop, Duration::from_millis(250));
            continue;
        };
        let connected = Arc::new(AtomicBool::new(true));
        let writer_connected = Arc::clone(&connected);
        let writer_snapshots = Arc::clone(&snapshot_queue);
        let writer_stop = Arc::clone(&stop);
        let writer_thread = match thread::Builder::new()
            .name("yivacy-candidate-pipe-writer".to_owned())
            .spawn(move || {
                let mut writer = writer;
                while writer_connected.load(Ordering::Acquire)
                    && !writer_stop.load(Ordering::Acquire)
                {
                    match writer_snapshots.pop_timeout(Duration::from_millis(100)) {
                        Some(snapshot) => {
                            let message = CandidateWireMessage::Snapshot(snapshot);
                            let Ok(mut bytes) = encode_candidate_message(&message) else {
                                continue;
                            };
                            bytes.push(b'\n');
                            use std::io::Write;
                            if writer.write_all(&bytes).is_err() {
                                transport_debug("snapshot write failed");
                                writer_connected.store(false, Ordering::Release);
                                break;
                            }
                            transport_debug("snapshot written");
                        }
                        None => {}
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(_) => {
                sleep_or_stop(&stop, Duration::from_millis(250));
                continue;
            }
        };

        read_actions(pipe, &actions, &connected, &stop);
        connected.store(false, Ordering::Release);
        let _ = writer_thread.join();
    }
}

fn read_actions(
    mut pipe: std::fs::File,
    actions: &Arc<Mutex<VecDeque<CandidateAction>>>,
    connected: &AtomicBool,
    stop: &AtomicBool,
) {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::PeekNamedPipe;

    let handle = HANDLE(pipe.as_raw_handle() as _);
    let mut pending = Vec::with_capacity(1024);
    let mut chunk = vec![0u8; MAX_REQUEST_BYTES + 1];
    while connected.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
        let mut available = 0u32;
        if unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) }.is_err() {
            break;
        }
        if available == 0 {
            sleep_or_stop(stop, Duration::from_millis(25));
            continue;
        }
        let length = usize::try_from(available)
            .unwrap_or(MAX_REQUEST_BYTES + 1)
            .min(chunk.len());
        let Ok(read) = pipe.read(&mut chunk[..length]) else {
            break;
        };
        if read == 0 {
            break;
        }
        pending.extend_from_slice(&chunk[..read]);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let mut line = pending.drain(..=end).collect::<Vec<_>>();
            while line
                .last()
                .is_some_and(|byte| *byte == b'\n' || *byte == b'\r')
            {
                line.pop();
            }
            if let Ok(CandidateWireMessage::Action(action)) = decode_candidate_message(&line) {
                if let Ok(mut queue) = actions.lock() {
                    if queue.len() >= ACTION_QUEUE_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(action);
                }
            }
        }
        if pending.len() > MAX_REQUEST_BYTES {
            pending.clear();
        }
    }
}

fn sleep_or_stop(stop: &AtomicBool, duration: Duration) {
    let mut remaining = duration;
    while remaining > Duration::ZERO && !stop.load(Ordering::Acquire) {
        let step = remaining.min(Duration::from_millis(25));
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
}

/// Candidate endpoint used by [`CandidateTransport::start`].
///
/// `YIVACY_CANDIDATE_PIPE` overrides it for local experiments that need a
/// private endpoint; the contract constant stays the default.
fn candidate_pipe_name() -> String {
    std::env::var("YIVACY_CANDIDATE_PIPE").unwrap_or_else(|_| CANDIDATE_PIPE_NAME.to_owned())
}

fn connect_pipe(pipe_name: &str) -> Option<std::fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Pipes::WaitNamedPipeW;

    let path: Vec<u16> = std::ffi::OsStr::new(pipe_name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    if !unsafe { WaitNamedPipeW(PCWSTR(path.as_ptr()), 100) }.as_bool() {
        return None;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe_name)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::{CandidateTransport, SnapshotQueue};
    use std::time::Duration;
    use yivacy_ipc::{CandidateItem, CandidateSnapshot, ScreenRect, CANDIDATE_PROTOCOL_VERSION};

    #[test]
    fn snapshot_queue_is_non_blocking_and_bounded() {
        let transport = CandidateTransport::start().expect("candidate worker starts");
        let snapshot = CandidateSnapshot {
            protocol_version: CANDIDATE_PROTOCOL_VERSION,
            context_id: "ctx-1".to_owned(),
            revision: 1,
            visible: true,
            page_index: 0,
            page_count: 1,
            selected_candidate_id: None,
            anchor: ScreenRect::default(),
            candidates: vec![CandidateItem {
                id: 1,
                ordinal: 1,
                text: "书".to_owned(),
                annotation: None,
            }],
        };
        for _ in 0..8 {
            assert!(transport.send_snapshot(snapshot.clone()));
        }
        assert!(transport.send_snapshot(snapshot));
    }

    #[test]
    fn snapshot_queue_evicts_oldest_revision_when_full() {
        let queue = SnapshotQueue::new();
        for revision in 1..=9 {
            queue.push(CandidateSnapshot {
                protocol_version: CANDIDATE_PROTOCOL_VERSION,
                context_id: "ctx-1".to_owned(),
                revision,
                visible: true,
                page_index: 0,
                page_count: 1,
                selected_candidate_id: None,
                anchor: ScreenRect::default(),
                candidates: vec![],
            });
        }
        let first = queue
            .pop_timeout(Duration::ZERO)
            .expect("queue retains newest snapshots");
        assert_eq!(first.revision, 2);
    }

    /// Plays the candidate-window side of the pipe and checks the frame the
    /// bridge writes, so the snapshot path is covered without the UI process.
    #[test]
    fn transport_writes_a_decodable_snapshot_frame() {
        use super::CandidateTransport;
        use std::io::{BufRead, BufReader};
        use std::sync::atomic::{AtomicU32, Ordering};
        use yivacy_ipc::{
            decode_candidate_message, CandidateWireMessage, CANDIDATE_PROTOCOL_VERSION,
        };

        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let pipe_name = format!(
            r"\\.\pipe\YivacyIME-Candidate-test-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::SeqCst)
        );
        let listener_name = pipe_name.clone();
        let listener = std::thread::spawn(move || {
            use std::os::windows::ffi::OsStrExt;
            use std::os::windows::io::FromRawHandle;
            use windows::core::PCWSTR;
            use windows::Win32::Storage::FileSystem::{
                FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
            };
            use windows::Win32::System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
            };

            let name: Vec<u16> = std::ffi::OsStr::new(&listener_name)
                .encode_wide()
                .chain(Some(0))
                .collect();
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(name.as_ptr()),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    64 * 1024,
                    64 * 1024,
                    0,
                    None,
                )
            };
            assert!(!handle.is_invalid(), "test listener should create its pipe");
            // SAFETY: the handle is a fresh, owned pipe instance.
            let pipe = unsafe { std::fs::File::from_raw_handle(handle.0) };
            let connected =
                unsafe { ConnectNamedPipe(windows::Win32::Foundation::HANDLE(handle.0), None) };
            assert!(
                connected.is_ok(),
                "the bridge should connect to the test endpoint"
            );
            let mut reader = BufReader::new(pipe);
            let mut line = Vec::new();
            reader
                .read_until(b'\n', &mut line)
                .expect("the bridge should write one snapshot frame");
            assert!(line.last().is_some_and(|byte| *byte == b'\n'));
            line.pop();
            decode_candidate_message(&line).expect("the frame must satisfy the candidate contract")
        });

        let transport =
            CandidateTransport::start_with_pipe(pipe_name).expect("candidate worker starts");
        let snapshot = CandidateSnapshot {
            protocol_version: CANDIDATE_PROTOCOL_VERSION,
            context_id: "ctx-frame".to_owned(),
            revision: 9,
            visible: true,
            page_index: 0,
            page_count: 1,
            selected_candidate_id: Some(3),
            anchor: ScreenRect {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4,
            },
            candidates: vec![CandidateItem {
                id: 3,
                ordinal: 1,
                text: "数".to_owned(),
                annotation: Some("test".to_owned()),
            }],
        };
        assert!(transport.send_snapshot(snapshot.clone()));
        match listener.join().expect("listener thread should finish") {
            CandidateWireMessage::Snapshot(received) => assert_eq!(received, snapshot),
            other => panic!("expected a snapshot frame, got {other:?}"),
        }
    }
}

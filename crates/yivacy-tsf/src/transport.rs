//! Non-blocking Windows named-pipe transport for the Tauri candidate window.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

fn transport_debug(message: &str) {
    let Some(path) = std::env::var_os("YIVACY_TSF_DEBUG_FILE") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "Yivacy transport {message}");
    }
}
use yivacy_settings::{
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
    /// Starts the pipe worker. Thread creation failure is recoverable: the IME
    /// keeps processing text and simply runs without the candidate surface.
    pub fn start() -> std::io::Result<Self> {
        let snapshots = Arc::new(SnapshotQueue::new());
        let actions = Arc::new(Mutex::new(VecDeque::with_capacity(ACTION_QUEUE_CAPACITY)));
        let action_queue = Arc::clone(&actions);
        let snapshot_queue = Arc::clone(&snapshots);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("yivacy-candidate-pipe".to_owned())
            .spawn(move || transport_worker(snapshot_queue, action_queue, worker_stop))?;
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
    snapshot_queue: Arc<SnapshotQueue>,
    actions: Arc<Mutex<VecDeque<CandidateAction>>>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        let Some(pipe) = connect_pipe() else {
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

fn connect_pipe() -> Option<std::fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Pipes::WaitNamedPipeW;

    let path: Vec<u16> = std::ffi::OsStr::new(CANDIDATE_PIPE_NAME)
        .encode_wide()
        .chain(Some(0))
        .collect();
    if !unsafe { WaitNamedPipeW(PCWSTR(path.as_ptr()), 100) }.as_bool() {
        return None;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(CANDIDATE_PIPE_NAME)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::{CandidateTransport, SnapshotQueue};
    use std::time::Duration;
    use yivacy_settings::{CandidateItem, CandidateSnapshot, ScreenRect, PROTOCOL_VERSION};

    #[test]
    fn snapshot_queue_is_non_blocking_and_bounded() {
        let transport = CandidateTransport::start().expect("candidate worker starts");
        let snapshot = CandidateSnapshot {
            protocol_version: PROTOCOL_VERSION,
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
                protocol_version: PROTOCOL_VERSION,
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
}

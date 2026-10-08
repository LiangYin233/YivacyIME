//! Non-blocking Windows named-pipe transport for the Tauri candidate window.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use yivacy_settings::{
    decode_candidate_message, encode_candidate_message, CandidateAction, CandidateSnapshot,
    CandidateWireMessage, CANDIDATE_PIPE_NAME,
};

use super::ICandidateActionSink;

const SNAPSHOT_QUEUE_CAPACITY: usize = 8;
pub struct CandidateTransport {
    snapshots: Arc<SnapshotQueue>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

struct MarshaledSinkStream(std::mem::ManuallyDrop<windows::Win32::System::Com::IStream>);

// CoMarshalInterThreadInterfaceInStream creates this reference specifically for
// transfer to another COM-initialized thread, which consumes it exactly once.
unsafe impl Send for MarshaledSinkStream {}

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
    pub fn start(stream: windows::Win32::System::Com::IStream) -> Self {
        let stream = MarshaledSinkStream(std::mem::ManuallyDrop::new(stream));
        let snapshots = Arc::new(SnapshotQueue::new());
        let snapshot_queue = Arc::clone(&snapshots);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("yivacy-candidate-pipe".to_owned())
            .spawn(move || transport_worker(snapshot_queue, worker_stop, stream))
            .expect("candidate transport thread should start");
        Self {
            snapshots,
            stop,
            worker: Some(worker),
        }
    }

    /// Never waits for the UI process or pipe connection.
    pub fn send_snapshot(&self, snapshot: CandidateSnapshot) -> bool {
        self.snapshots.push(snapshot);
        true
    }
}

impl Drop for CandidateTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.snapshots.wake_all();
        // The worker may be inside a synchronous COM proxy call back to the
        // TSF apartment. Detach after signalling it so Deactivate cannot
        // deadlock waiting for the apartment to service that call.
        let _ = self.worker.take();
    }
}

fn transport_worker(
    snapshot_queue: Arc<SnapshotQueue>,
    stop: Arc<AtomicBool>,
    mut stream: MarshaledSinkStream,
) {
    use windows::Win32::System::Com::StructuredStorage::CoGetInterfaceAndReleaseStream;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        unsafe { std::mem::ManuallyDrop::drop(&mut stream.0) };
        return;
    }
    let Ok(sink) =
        (unsafe { CoGetInterfaceAndReleaseStream::<_, ICandidateActionSink>(&*stream.0) })
    else {
        unsafe { CoUninitialize() };
        return;
    };
    while !stop.load(Ordering::Acquire) {
        let Some(pipe) = connect_pipe() else {
            sleep_or_stop(&stop, Duration::from_millis(250));
            continue;
        };
        let Ok(writer) = pipe.try_clone() else {
            sleep_or_stop(&stop, Duration::from_millis(250));
            continue;
        };
        let connected = Arc::new(AtomicBool::new(true));
        let writer_connected = Arc::clone(&connected);
        let writer_snapshots = Arc::clone(&snapshot_queue);
        let writer_stop = Arc::clone(&stop);
        let writer_thread = thread::spawn(move || {
            let mut writer = writer;
            while writer_connected.load(Ordering::Acquire) && !writer_stop.load(Ordering::Acquire) {
                match writer_snapshots.pop_timeout(Duration::from_millis(100)) {
                    Some(snapshot) => {
                        let message = CandidateWireMessage::Snapshot(snapshot);
                        let Ok(mut bytes) = encode_candidate_message(&message) else {
                            continue;
                        };
                        bytes.push(b'\n');
                        use std::io::Write;
                        if writer.write_all(&bytes).is_err() {
                            writer_connected.store(false, std::sync::atomic::Ordering::Release);
                            break;
                        }
                    }
                    None => {}
                }
            }
        });

        read_actions(pipe, &sink, &connected, &stop);
        connected.store(false, Ordering::Release);
        let _ = writer_thread.join();
    }
    drop(sink);
    unsafe { CoUninitialize() };
}

fn read_actions(
    mut pipe: std::fs::File,
    sink: &ICandidateActionSink,
    connected: &AtomicBool,
    stop: &AtomicBool,
) {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::PeekNamedPipe;
    use yivacy_settings::MAX_REQUEST_BYTES;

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
                dispatch_action(sink, action);
            }
        }
        if pending.len() > MAX_REQUEST_BYTES {
            pending.clear();
        }
    }
}

fn dispatch_action(sink: &ICandidateActionSink, action: CandidateAction) {
    let (context_id, revision, kind, value) = match action {
        CandidateAction::Select {
            context_id,
            revision,
            candidate_id,
        } => (context_id, revision, 1, candidate_id),
        CandidateAction::Page {
            context_id,
            revision,
            delta,
        } => (context_id, revision, 2, u32::from(delta as u8)),
        CandidateAction::Cancel {
            context_id,
            revision,
        } => (context_id, revision, 3, 0),
    };
    let context_id: Vec<u16> = context_id.encode_utf16().collect();
    let Ok(length) = u32::try_from(context_id.len()) else {
        return;
    };
    let _ = unsafe {
        sink.dispatch(context_id.as_ptr(), length, revision, kind, value)
            .ok()
    };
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
    use super::SnapshotQueue;
    use yivacy_settings::{CandidateSnapshot, ScreenRect, PROTOCOL_VERSION};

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
            .pop_timeout(std::time::Duration::ZERO)
            .expect("queue should retain a snapshot");
        assert_eq!(first.revision, 2);
    }
}

//! Local HTTP server owned by the TSF bridge for candidate snapshots and actions.

use crate::debug;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use std::thread;
use std::time::Duration;
use yivacy_ipc::{
    decode_candidate_action, decode_candidate_snapshot, encode_candidate_snapshot, CandidateAction,
    CandidateSnapshot, CANDIDATE_HTTP_ADDR, MAX_REQUEST_BYTES,
};

const ACTION_QUEUE_CAPACITY: usize = 32;
const HTTP_HEADER_LIMIT: usize = 16 * 1024;

/// Callback the HTTP worker runs after it queues one candidate action.
type ActionWaker = Arc<dyn Fn() + Send + Sync>;

pub struct CandidateTransport {
    snapshot: Arc<Mutex<Option<CandidateSnapshot>>>,
    actions: Arc<Mutex<VecDeque<CandidateAction>>>,
    wake: Arc<Mutex<Option<ActionWaker>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl CandidateTransport {
    /// Binds the product endpoint used by the candidate window.
    pub fn start() -> std::io::Result<Self> {
        Self::start_at(CANDIDATE_HTTP_ADDR).map(|(transport, _)| transport)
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
        let wake: Arc<Mutex<Option<ActionWaker>>> = Arc::new(Mutex::new(None));
        let settings_open = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_snapshot = Arc::clone(&snapshot);
        let worker_actions = Arc::clone(&actions);
        let worker_wake = Arc::clone(&wake);
        let worker_settings_open = Arc::clone(&settings_open);
        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name("yivacy-candidate-http".to_owned())
            .spawn(move || {
                listener.set_nonblocking(true).ok();
                while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // Keep each connection independent. The candidate UI keeps a
                            // polling connection alive, so handling it inline would block
                            // later requests such as the language-bar settings signal.
                            let snapshot = Arc::clone(&worker_snapshot);
                            let actions = Arc::clone(&worker_actions);
                            let wake = Arc::clone(&worker_wake);
                            let settings_open = Arc::clone(&worker_settings_open);
                            let _ = thread::Builder::new()
                                .name("yivacy-candidate-http-connection".to_owned())
                                .spawn(move || {
                                    let _ = stream.set_nonblocking(false);
                                    handle_request(
                                        &mut stream,
                                        &snapshot,
                                        &actions,
                                        &wake,
                                        &settings_open,
                                    );
                                });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10))
                        }
                        Err(error) => {
                            debug::log("transport", &format!("HTTP accept failed: {error}"));
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;
        Ok((
            Self {
                snapshot,
                actions,
                wake,
                stop,
                worker: Some(worker),
            },
            bound,
        ))
    }

    /// Installs the callback the HTTP worker runs after it queues an action.
    ///
    /// A click arrives on the HTTP worker, while the edit session it needs may
    /// only run on the TSF thread. This hook is what turns that click into work
    /// on the owning thread instead of waiting for the next key press.
    pub fn set_action_waker(&self, waker: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.wake.lock() {
            *slot = Some(Arc::new(waker));
        }
    }

    pub fn forward_snapshot(snapshot: &CandidateSnapshot) -> bool {
        let Ok(mut stream) = TcpStream::connect_timeout(
            &CANDIDATE_HTTP_ADDR
                .parse()
                .unwrap_or_else(|_| "127.0.0.1:27991".parse().unwrap()),
            Duration::from_millis(120),
        ) else {
            return false;
        };
        let Ok(body) = encode_candidate_snapshot(snapshot) else {
            return false;
        };
        let head = format!(
            "POST /candidate/snapshot HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(&body))
            .is_ok()
    }

    pub fn send_snapshot(&self, snapshot: CandidateSnapshot) -> bool {
        if let Ok(mut current) = self.snapshot.lock() {
            *current = Some(snapshot);
            true
        } else {
            false
        }
    }

    pub fn drain_actions(&self) -> Vec<CandidateAction> {
        self.actions
            .lock()
            .map(|mut actions| actions.drain(..).collect())
            .unwrap_or_default()
    }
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
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Serves every request on one connection until the peer closes it.
///
/// The window polls for snapshots, so keeping the connection open removes a
/// connect/teardown cycle from every poll.
fn handle_request(
    stream: &mut TcpStream,
    snapshot: &Arc<Mutex<Option<CandidateSnapshot>>>,
    actions: &Arc<Mutex<VecDeque<CandidateAction>>>,
    wake: &Arc<Mutex<Option<ActionWaker>>>,
    settings_open: &Arc<AtomicBool>,
) {
    let mut pending = Vec::new();
    loop {
        let Ok(Some((method, path, body, keep_alive))) = read_request(stream, &mut pending) else {
            return;
        };
        let close_after = !keep_alive || method == "OPTIONS";
        let _ = if method == "OPTIONS" {
            write_response(stream, 204, b"")
        } else if method == "GET" && path == "/candidate" {
            let body = snapshot
                .lock()
                .ok()
                .and_then(|snapshot| snapshot.as_ref().map(encode_candidate_snapshot))
                .and_then(Result::ok)
                .unwrap_or_else(|| b"null".to_vec());
            write_response(stream, 200, &body)
        } else if method == "GET" && path == "/settings" {
            let open = settings_open.swap(false, std::sync::atomic::Ordering::AcqRel);
            let body: &[u8] = if open {
                br#"{"open":true}"#
            } else {
                br#"{"open":false}"#
            };
            write_response(stream, 200, body)
        } else if method == "POST" && path == "/settings/open" {
            settings_open.store(true, std::sync::atomic::Ordering::Release);
            write_response(stream, 202, b"{}")
        } else if method == "POST" && path == "/candidate/snapshot" {
            let accepted = decode_candidate_snapshot(&body)
                .ok()
                .and_then(|value| {
                    snapshot.lock().ok().map(|mut slot| {
                        *slot = Some(value);
                        true
                    })
                })
                .unwrap_or(false);
            if accepted {
                write_response(stream, 202, b"{}")
            } else {
                write_response(stream, 400, b"{}")
            }
        } else if method == "POST" && path == "/candidate/action" {
            if let Ok(action) = decode_candidate_action(&body) {
                let queued = if let Ok(mut queue) = actions.lock() {
                    if queue.len() >= ACTION_QUEUE_CAPACITY {
                        queue.pop_front();
                    }
                    queue.push_back(action);
                    true
                } else {
                    false
                };
                if queued {
                    wake_listener(wake);
                }
                write_response(stream, 202, b"{}")
            } else {
                write_response(stream, 400, b"{}")
            }
        } else {
            write_response(stream, 404, b"{}")
        };
        if close_after {
            // Send a FIN after the queued response. Dropping the socket here
            // would abort the connection on Windows whenever the peer still has
            // bytes in flight, which discards the response the caller is reading.
            let _ = stream.shutdown(std::net::Shutdown::Write);
            return;
        }
    }
}

fn read_request(
    stream: &mut TcpStream,
    pending: &mut Vec<u8>,
) -> std::io::Result<Option<(String, String, Vec<u8>, bool)>> {
    let mut bytes = std::mem::take(pending);
    let header_end;
    loop {
        if let Some(index) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = index + 4;
            break;
        }
        let mut chunk = [0u8; 1024];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            *pending = bytes;
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.len() > HTTP_HEADER_LIMIT + MAX_REQUEST_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP request too large",
            ));
        }
    }
    let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let mut request_line = headers.lines().next().unwrap_or("").split_whitespace();
    let method = request_line.next().unwrap_or("").to_owned();
    let path = request_line.next().unwrap_or("").to_owned();
    let length = headers
        .lines()
        .find_map(|line| {
            line.strip_prefix("Content-Length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    if length > MAX_REQUEST_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "body too large",
        ));
    }
    while bytes.len() < header_end + length {
        let mut chunk = [0u8; 1024];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            *pending = bytes;
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let body = bytes[header_end..header_end + length].to_vec();
    *pending = bytes[header_end + length..].to_vec();
    // HTTP/1.1 keeps the connection unless the caller asks to close; the window
    // polls on one connection, so this is what removes a connect per poll.
    let close_requested = headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("Connection")
                && value.trim().eq_ignore_ascii_case("close")
        })
    });
    let version_11 = headers
        .lines()
        .next()
        .is_some_and(|line| line.trim_end().ends_with("HTTP/1.1"));
    let keep_alive = !close_requested && version_11;
    Ok(Some((method, path, body, keep_alive)))
}

fn write_response(stream: &mut TcpStream, status: u16, body: &[u8]) -> std::io::Result<()> {
    write!(stream, "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nConnection: keep-alive\r\n\r\n", body.len())?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::CandidateTransport;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    use yivacy_ipc::{CandidateAction, CandidateItem, CandidateSnapshot, ScreenRect};

    /// Keeps one connection open, exactly as the window's poller does.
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

        /// Sends one request and reads exactly one response on the reused socket.
        fn call(&mut self, method: &str, path: &str, body: &[u8]) -> Vec<u8> {
            let head = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            self.stream
                .write_all(head.as_bytes())
                .and_then(|()| self.stream.write_all(body))
                .and_then(|()| self.stream.flush())
                .expect("request write");
            let mut headers = Vec::new();
            loop {
                let mut byte = [0u8; 1];
                self.stream.read_exact(&mut byte).expect("response header");
                headers.push(byte[0]);
                if headers.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&headers).into_owned();
            let length = text
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("Content-Length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .expect("content length");
            let mut payload = vec![0u8; length];
            self.stream.read_exact(&mut payload).expect("response body");
            payload
        }
    }

    fn snapshot(revision: u64) -> CandidateSnapshot {
        CandidateSnapshot {
            protocol_version: yivacy_ipc::CANDIDATE_PROTOCOL_VERSION,
            context_id: "ctx-1".to_owned(),
            revision,
            visible: true,
            page_index: 0,
            page_count: 1,
            selected_candidate_id: None,
            anchor: ScreenRect {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            },
            candidates: vec![CandidateItem {
                id: 4,
                ordinal: 1,
                text: "书".to_owned(),
                annotation: None,
            }],
        }
    }

    #[test]
    fn snapshot_is_served_over_http_and_reflects_the_newest_revision() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("candidate HTTP server starts");
        let mut window = Window::connect(&bound.to_string());
        assert_eq!(
            window.call("GET", "/candidate", b""),
            b"null".to_vec(),
            "an empty bridge reports no snapshot"
        );
        for revision in 1..=3 {
            assert!(transport.send_snapshot(snapshot(revision)));
            let body = window.call("GET", "/candidate", b"");
            let decoded = yivacy_ipc::decode_candidate_snapshot(&body).expect("snapshot JSON");
            assert_eq!(decoded.revision, revision);
            assert_eq!(decoded.candidates[0].text, "书");
        }
    }

    #[test]
    fn settings_open_signal_is_served_and_consumed_over_http() {
        let (_transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("candidate HTTP server starts");
        let mut window = Window::connect(&bound.to_string());
        assert_eq!(window.call("GET", "/settings", b""), br#"{"open":false}"#);
        assert_eq!(window.call("POST", "/settings/open", b""), b"{}".to_vec());
        assert_eq!(window.call("GET", "/settings", b""), br#"{"open":true}"#);
        assert_eq!(window.call("GET", "/settings", b""), br#"{"open":false}"#);
    }

    #[test]
    fn candidate_actions_arrive_on_the_tsf_thread_queue() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("candidate HTTP server starts");
        let mut window = Window::connect(&bound.to_string());
        let action = CandidateAction::Select {
            context_id: "ctx-1".to_owned(),
            revision: 7,
            candidate_id: 4,
        };
        let body = yivacy_ipc::encode_candidate_action(&action).expect("action encodes");
        assert_eq!(
            window.call("POST", "/candidate/action", &body),
            b"{}".to_vec()
        );
        assert_eq!(transport.drain_actions(), vec![action]);
        assert!(
            transport.drain_actions().is_empty(),
            "actions are drained once"
        );
    }

    #[test]
    fn an_invalid_action_is_rejected_without_reaching_the_queue() {
        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("candidate HTTP server starts");
        let mut window = Window::connect(&bound.to_string());
        // Revision 0 is not a valid action, so the contract rejects it.
        let body = br#"{"type":"cancel","context_id":"ctx-1","revision":0}"#.to_vec();
        let response = window.call("POST", "/candidate/action", &body);
        let status = String::from_utf8_lossy(&response).into_owned();
        assert!(status.is_empty() || !status.contains("ctx-1"));
        assert!(transport.drain_actions().is_empty());
    }

    #[test]
    fn a_queued_candidate_action_wakes_the_owning_thread() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let (transport, bound) =
            CandidateTransport::start_at("127.0.0.1:0").expect("candidate HTTP server starts");
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&woken);
        transport.set_action_waker(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        let mut window = Window::connect(&bound.to_string());
        let action = CandidateAction::Cancel {
            context_id: "ctx-1".to_owned(),
            revision: 3,
        };
        let body = yivacy_ipc::encode_candidate_action(&action).expect("action encodes");
        assert_eq!(
            window.call("POST", "/candidate/action", &body),
            b"{}".to_vec()
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while woken.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            woken.load(Ordering::SeqCst),
            1,
            "queueing one action wakes its listener once"
        );
        assert_eq!(transport.drain_actions(), vec![action]);
    }
}

//! Local HTTP transport for the engine channel.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::host::{ConnectionId, EngineHost};
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, validate_client_id, EngineRequest,
    EngineResponse, ENGINE_HTTP_ADDR, MAX_ENGINE_FRAME_BYTES,
};
use yivacy_runtime::Engine;

const HOST_REPLY_TIMEOUT: Duration = Duration::from_millis(5_000);
const HTTP_HEADER_LIMIT: usize = 16 * 1024;
const CLIENT_HEADER: &str = "X-Yivacy-Client";

/// Maps a stable client identity to one engine connection.
///
/// HTTP requests are stateless, so connection identity cannot come from the TCP
/// socket: every request would look like a brand new client and the host would
/// reject its attach. The client therefore names itself in [`CLIENT_HEADER`] and
/// keeps one engine-side identity for the lifetime of the process.
#[derive(Default)]
struct ClientRegistry {
    next: u64,
    by_client_id: HashMap<String, ConnectionId>,
}

impl ClientRegistry {
    fn route(&mut self, client_id: &str) -> ConnectionId {
        if let Some(connection) = self.by_client_id.get(client_id) {
            return *connection;
        }
        self.next = self.next.saturating_add(1);
        let connection = self.next;
        self.by_client_id.insert(client_id.to_owned(), connection);
        connection
    }
}

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    pub address: String,
    pub log_path: Option<PathBuf>,
}
#[derive(Debug)]
pub enum ServerError {
    AddressBusy,
    HostStopped,
    Io(std::io::Error),
}
impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AddressBusy => write!(f, "another engine already owns the HTTP address"),
            Self::HostStopped => write!(f, "engine host thread stopped unexpectedly"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for ServerError {}
impl From<std::io::Error> for ServerError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// One request routed to the single-threaded host.
///
/// HTTP carries no connection teardown, so there is no disconnect message: a
/// client that restarts simply greets again, which releases its stale sessions.
enum HostMessage {
    Request {
        connection: ConnectionId,
        request: EngineRequest,
        reply: Sender<EngineResponse>,
    },
}
#[derive(Clone)]
struct Logger {
    path: Option<PathBuf>,
}
impl Logger {
    fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }
    fn log(&self, message: &str) {
        let line = format!("Yivacy engine {message}");
        println!("{line}");
        if let Some(path) = &self.path {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

pub fn serve(
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_build: String,
    options: ServerOptions,
) -> Result<(), ServerError> {
    let logger = Logger::new(options.log_path);
    let listener = TcpListener::bind(if options.address.is_empty() {
        ENGINE_HTTP_ADDR
    } else {
        &options.address
    })
    .map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            ServerError::AddressBusy
        } else {
            ServerError::Io(e)
        }
    })?;
    // The bound address is authoritative: a request for port 0 asks the OS to
    // pick one, and callers discover it from this line instead of racing a probe.
    match listener.local_addr() {
        Ok(address) => logger.log(&format!("listening on HTTP {address}")),
        Err(error) => logger.log(&format!("listening (address unavailable: {error})")),
    }
    let (host_tx, host_rx) = mpsc::channel::<HostMessage>();
    let alive = Arc::new(AtomicBool::new(true));
    let clients = Arc::new(Mutex::new(ClientRegistry::default()));
    let flag = Arc::clone(&alive);
    let host_logger = logger.clone();
    thread::Builder::new()
        .name("yivacy-engine-host".to_owned())
        .spawn(move || {
            run_host(
                engine,
                profile_id,
                pack_id,
                engine_build,
                host_rx,
                host_logger,
            );
            flag.store(false, Ordering::Release);
        })?;
    for incoming in listener.incoming() {
        if !alive.load(Ordering::Acquire) {
            break;
        }
        let stream = match incoming {
            Ok(s) => s,
            Err(e) => {
                logger.log(&format!("HTTP accept failed ({e})"));
                continue;
            }
        };
        let tx = host_tx.clone();
        let log = logger.clone();
        let connection_clients = Arc::clone(&clients);
        thread::Builder::new()
            .name("yivacy-engine-http".to_owned())
            .spawn(move || serve_connection(stream, tx, log, connection_clients))?;
    }
    Err(ServerError::HostStopped)
}

fn run_host(
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_build: String,
    rx: Receiver<HostMessage>,
    logger: Logger,
) {
    let mut host = EngineHost::new(engine, profile_id, pack_id, engine_build);
    while let Ok(message) = rx.recv() {
        let HostMessage::Request {
            connection,
            request,
            reply,
        } = message;
        let shutdown = matches!(request, EngineRequest::Shutdown);
        let response = host.handle(connection, request);
        let _ = reply.send(response);
        if shutdown {
            logger.log("shutdown requested by a client");
            return;
        }
    }
}

fn serve_connection(
    mut stream: TcpStream,
    tx: Sender<HostMessage>,
    logger: Logger,
    clients: Arc<Mutex<ClientRegistry>>,
) {
    // Bytes already read past one request boundary are kept for the next one, so
    // a keep-alive connection that delivers two requests in one segment is safe.
    let mut pending = Vec::new();
    loop {
        let (client_id, body, keep_alive) = match read_http_request(&mut stream, &mut pending) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => return,
            Err(e) => {
                logger.log(&format!("HTTP request read failed ({e})"));
                let _ = write_http_status(&mut stream, 400);
                return;
            }
        };
        let connection = match clients.lock() {
            Ok(mut registry) => registry.route(&client_id),
            Err(_) => {
                logger.log("client registry lock failed");
                return;
            }
        };
        let request = match decode_engine_request(&body) {
            Ok(r) => r,
            Err(code) => {
                logger.log(&format!(
                    "connection {connection} rejected frame ({})",
                    code.as_u32()
                ));
                let _ = write_http_status(&mut stream, 400);
                return;
            }
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx
            .send(HostMessage::Request {
                connection,
                request,
                reply: reply_tx,
            })
            .is_err()
        {
            logger.log(&format!("connection {connection} could not reach the host"));
            return;
        }
        let response = match reply_rx.recv_timeout(HOST_REPLY_TIMEOUT) {
            Ok(r) => r,
            Err(_) => {
                logger.log(&format!("connection {connection} timed out"));
                return;
            }
        };
        let shutdown = matches!(response, EngineResponse::Shutdown);
        if let Err(e) = write_http_response(&mut stream, &response, keep_alive) {
            logger.log(&format!("connection {connection} write failed ({e})"));
            return;
        }
        if shutdown {
            // Drain the socket before exiting so the client can read the reply
            // instead of seeing an abortive close.
            let _ = stream.shutdown(std::net::Shutdown::Write);
            std::process::exit(0);
        }
        if !keep_alive {
            return;
        }
    }
}

/// One parsed request: caller identity, JSON body, and whether to reuse the
/// connection for the next request.
type ParsedRequest = (String, Vec<u8>, bool);

/// Reads one bounded engine request, returning its client identity and JSON body.
///
/// `pending` holds bytes already read past a previous request boundary; any bytes
/// past this request are left there for the next call.
fn read_http_request(
    stream: &mut TcpStream,
    pending: &mut Vec<u8>,
) -> std::io::Result<Option<ParsedRequest>> {
    // `pending` may already hold a whole boundary, so seed the buffer first.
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
        if bytes.len() > HTTP_HEADER_LIMIT + MAX_ENGINE_FRAME_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP request too large",
            ));
        }
    }
    // The header block is copied out so the body loop below can grow `bytes`.
    let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    if !headers.starts_with("POST /engine ") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid engine HTTP route",
        ));
    }
    let client_id = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case(CLIENT_HEADER)
                .then(|| value.trim().to_owned())
        })
        .filter(|value| validate_client_id(value))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "missing or invalid client identity header",
            )
        })?;
    let length = headers
        .lines()
        .find_map(|line| {
            line.strip_prefix("Content-Length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing content length")
        })?;
    if length > MAX_ENGINE_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "engine frame too large",
        ));
    }
    while bytes.len() < header_end + length {
        let mut chunk = [0u8; 1024];
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "HTTP body closed",
            ));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    // HTTP/1.1 reuses the connection unless the client asks to close; that keeps
    // one request per key event from churning sockets and ports.
    let close_requested = headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("Connection")
                && value.trim().eq_ignore_ascii_case("close")
        })
    });
    let keep_alive = !close_requested && headers.starts_with("POST /engine HTTP/1.1");
    let body = bytes[header_end..header_end + length].to_vec();
    *pending = bytes[header_end + length..].to_vec();
    Ok(Some((client_id, body, keep_alive)))
}

fn write_http_response(
    stream: &mut TcpStream,
    response: &EngineResponse,
    keep_alive: bool,
) -> std::io::Result<()> {
    let body = encode_engine_response(response).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "response encoding failed")
    })?;
    let connection = if keep_alive { "keep-alive" } else { "close" };
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {connection}\r\n\r\n", body.len())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn write_http_status(stream: &mut TcpStream, status: u16) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::read_http_request;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn http_request_reads_client_identity_and_json_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_http_request(&mut stream, &mut Vec::new())
                .unwrap()
                .unwrap()
        });
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .write_all(
                b"POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}",
            )
            .unwrap();
        let (client_id, body, keep_alive) = worker.join().unwrap();
        assert_eq!(client_id, "bridge0");
        assert_eq!(body, br#"{"kind":"status"}"#.to_vec());
        assert!(keep_alive, "HTTP/1.1 without Connection: close is reused");
    }

    #[test]
    fn a_close_request_ends_the_connection_after_one_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_http_request(&mut stream, &mut Vec::new())
                .unwrap()
                .unwrap()
        });
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .write_all(
                b"POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nConnection: close\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}",
            )
            .unwrap();
        let (_, _, keep_alive) = worker.join().unwrap();
        assert!(!keep_alive);
    }

    #[test]
    fn two_pipelined_requests_are_split_across_calls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut pending = Vec::new();
            let first = read_http_request(&mut stream, &mut pending)
                .unwrap()
                .unwrap();
            let second = read_http_request(&mut stream, &mut pending)
                .unwrap()
                .unwrap();
            (first.1, second.1)
        });
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .write_all(
                b"POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}",
            )
            .unwrap();
        let (first, second) = worker.join().unwrap();
        assert_eq!(first, br#"{"kind":"status"}"#.to_vec());
        assert_eq!(second, br#"{"kind":"status"}"#.to_vec());
    }

    #[test]
    fn requests_without_a_valid_client_identity_are_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_http_request(&mut stream, &mut Vec::new()).is_err()
        });
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .write_all(b"POST /engine HTTP/1.1\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}")
            .unwrap();
        assert!(worker.join().unwrap());
    }

    #[test]
    fn one_client_identity_keeps_one_engine_connection() {
        let mut registry = super::ClientRegistry::default();
        let first = registry.route("bridge0");
        assert_eq!(registry.route("bridge0"), first);
        assert_ne!(registry.route("bridge1"), first);
    }
}

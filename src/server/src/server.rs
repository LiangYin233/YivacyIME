//! Windows Named Pipe transport for the engine host.
//!
//! The server owns the engine host and one long-lived pipe connection per TSF
//! bridge and short-lived settings/tool connections. The wire contract stays
//! in `yivacy-ipc`; this module only accepts
//! bounded frames and routes them to the single host thread.

use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

#[path = "engine_host/mod.rs"]
mod engine_host;

use engine_host::ConnectionId;
pub use engine_host::{Backend, BackendError, BackendOptions};
use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, error_code, EngineRequest, EngineResponse,
};
use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream, ENGINE_PIPE_NAME};

const HOST_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// Named Pipe name. Empty uses [`ENGINE_PIPE_NAME`].
    pub pipe_name: String,
    pub log_path: Option<PathBuf>,
}

#[derive(Debug)]
pub enum ServerError {
    HostStopped,
    Io(std::io::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostStopped => write!(formatter, "engine host thread stopped unexpectedly"),
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<std::io::Error> for ServerError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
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
        let line = format!("Yivacy server {message}");
        println!("{line}");
        if let Some(path) = &self.path {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                use std::io::Write;
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

enum HostMessage {
    Request {
        connection: ConnectionId,
        request: EngineRequest,
        reply: Sender<EngineResponse>,
        shutdown_written: Option<Receiver<()>>,
    },
    Disconnect {
        connection: ConnectionId,
    },
}

pub fn serve(backend: Backend, options: ServerOptions) -> Result<(), ServerError> {
    let logger = Logger::new(options.log_path);
    let pipe_name = if options.pipe_name.is_empty() {
        ENGINE_PIPE_NAME.to_owned()
    } else {
        options.pipe_name
    };
    logger.log(&format!("listening on engine pipe {pipe_name}"));

    let (host_tx, host_rx) = mpsc::channel::<HostMessage>();
    let (done_tx, done_rx) = mpsc::channel::<bool>();
    let host_logger = logger.clone();
    thread::Builder::new()
        .name("yivacy-server-host".to_owned())
        .spawn(move || {
            let clean = run_backend(backend, host_rx, host_logger);
            let _ = done_tx.send(clean);
        })?;

    let accept_tx = host_tx.clone();
    let accept_logger = logger.clone();
    thread::Builder::new()
        .name("yivacy-server-pipe".to_owned())
        .spawn(move || accept_connections(&pipe_name, accept_tx, accept_logger))?;

    match done_rx.recv() {
        Ok(true) => Ok(()),
        Ok(false) | Err(_) => Err(ServerError::HostStopped),
    }
}

fn accept_connections(pipe_name: &str, tx: Sender<HostMessage>, logger: Logger) {
    let mut first_instance = true;
    let mut next_connection: ConnectionId = 1;
    loop {
        let stream = match PipeStream::server(pipe_name, first_instance) {
            Ok(stream) => stream,
            Err(error) => {
                logger.log(&format!("engine pipe accept failed ({error})"));
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        first_instance = false;
        let connection = next_connection;
        next_connection = next_connection.wrapping_add(1).max(1);
        let connection_tx = tx.clone();
        let connection_logger = logger.clone();
        let _ = thread::Builder::new()
            .name("yivacy-server-pipe-client".to_owned())
            .spawn(move || serve_connection(stream, connection, connection_tx, connection_logger));
    }
}

fn serve_connection(
    mut stream: PipeStream,
    connection: ConnectionId,
    tx: Sender<HostMessage>,
    logger: Logger,
) {
    loop {
        let frame = match read_frame_timeout(&mut stream, Duration::from_secs(30)) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                logger.log(&format!(
                    "connection {connection} frame read failed ({error})"
                ));
                break;
            }
        };
        let request = match decode_engine_request(&frame) {
            Ok(request) => request,
            Err(error) => {
                logger.log(&format!(
                    "connection {connection} rejected frame ({})",
                    error.as_u32()
                ));
                break;
            }
        };
        let shutdown = matches!(request, EngineRequest::Shutdown);
        let (written_tx, written_rx) = if shutdown {
            let (tx, rx) = mpsc::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx
            .send(HostMessage::Request {
                connection,
                request,
                reply: reply_tx,
                shutdown_written: written_rx,
            })
            .is_err()
        {
            break;
        }
        let response = match reply_rx.recv_timeout(HOST_REPLY_TIMEOUT) {
            Ok(response) => response,
            Err(_) => {
                logger.log(&format!("connection {connection} timed out"));
                break;
            }
        };
        let payload = match encode_engine_response(&response) {
            Ok(payload) => payload,
            Err(error) => {
                logger.log(&format!(
                    "connection {connection} response rejected ({})",
                    error.as_u32()
                ));
                break;
            }
        };
        if let Err(error) = write_frame_timeout(&mut stream, &payload, Duration::from_secs(1)) {
            logger.log(&format!(
                "connection {connection} frame write failed ({error})"
            ));
            break;
        }
        if let Some(written) = written_tx {
            let _ = written.send(());
        }
        if matches!(
            &response,
            EngineResponse::Shutdown
                | EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                    code: error_code::HELLO_REQUIRED,
                    ..
                })
        ) {
            break;
        }
    }
    let _ = tx.send(HostMessage::Disconnect { connection });
}

fn run_backend(mut backend: Backend, rx: Receiver<HostMessage>, logger: Logger) -> bool {
    loop {
        let Ok(message) = rx.recv() else {
            let teardown = backend.shutdown();
            logger.log(&format!(
                "the request channel closed; released {} session(s); learning {:?}",
                teardown.sessions_closed, teardown.learning
            ));
            return false;
        };
        match message {
            HostMessage::Disconnect { connection } => backend.disconnect(connection),
            HostMessage::Request {
                connection,
                request,
                reply,
                shutdown_written,
            } => {
                let response = backend.handle(connection, request);
                if matches!(response, EngineResponse::Shutdown) {
                    let teardown = backend.shutdown();
                    logger.log(&format!(
                        "shutdown requested by a client; released {} session(s); learning {:?}",
                        teardown.sessions_closed, teardown.learning
                    ));
                    let _ = reply.send(response);
                    if let Some(written) = shutdown_written {
                        let _ = written.recv_timeout(Duration::from_secs(2));
                    }
                    return true;
                }
                let _ = reply.send(response);
            }
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

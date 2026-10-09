//! Windows named-pipe transport for the engine channel.
//!
//! One listener thread creates pipe instances and one thread per connection
//! performs strict one-request/one-response round trips against the
//! single-threaded [`EngineHost`](crate::host::EngineHost) that owns the
//! sessions. Nothing here touches algorithm code.
//!
//! [`EngineRequest::Shutdown`] answers the caller and then ends the process: the
//! backend keeps no durable state of its own, so an explicit exit is simpler and
//! safer than unwinding a thread blocked in `ConnectNamedPipe`.

use std::ffi::OsStr;
use std::fmt;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use yivacy_ipc::engine::{
    decode_engine_request, encode_engine_response, EngineRequest, EngineResponse,
    ENGINE_FRAME_DELIMITER, MAX_ENGINE_FRAME_BYTES,
};
use yivacy_runtime::Engine;

use crate::host::{ConnectionId, EngineHost};

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const HOST_REPLY_TIMEOUT: Duration = Duration::from_millis(5_000);

/// Startup options for one engine listener.
#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// Full pipe name, including the `\\.\pipe\` prefix.
    pub pipe_name: String,
    /// Optional diagnostics file; user text is never written.
    pub log_path: Option<PathBuf>,
}

/// Fatal listener failures.
#[derive(Debug)]
pub enum ServerError {
    /// Another process already owns this pipe name.
    PipeBusy,
    /// The host thread stopped before the listener did.
    HostStopped,
    Io(std::io::Error),
    Windows(windows::core::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PipeBusy => write!(formatter, "another engine already owns this pipe"),
            Self::HostStopped => write!(formatter, "engine host thread stopped unexpectedly"),
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Windows(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<std::io::Error> for ServerError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<windows::core::Error> for ServerError {
    fn from(error: windows::core::Error) -> Self {
        Self::Windows(error)
    }
}

enum HostMessage {
    Request {
        connection: ConnectionId,
        request: EngineRequest,
        reply: Sender<EngineResponse>,
    },
    Disconnect {
        connection: ConnectionId,
    },
}

/// Logger that never records pre-edit, candidate, or document text.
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
        let Some(path) = &self.path else {
            return;
        };
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// Runs the listener until a client sends [`EngineRequest::Shutdown`] or a fatal
/// transport failure occurs.
pub fn serve(
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_build: String,
    options: ServerOptions,
) -> Result<(), ServerError> {
    let logger = Logger::new(options.log_path.clone());
    let (host_tx, host_rx) = mpsc::channel::<HostMessage>();
    let host_alive = Arc::new(AtomicBool::new(true));
    let next_connection = Arc::new(AtomicU64::new(1));

    let host_logger = logger.clone();
    let host_flag = Arc::clone(&host_alive);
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
            host_flag.store(false, Ordering::Release);
        })
        .map_err(ServerError::Io)?;

    let mut first_instance = true;
    while host_alive.load(Ordering::Acquire) {
        let pipe = match create_pipe(&options.pipe_name, first_instance) {
            Ok(pipe) => pipe,
            Err(error) if first_instance && is_pipe_busy(&error) => {
                return Err(ServerError::PipeBusy);
            }
            Err(error) => return Err(ServerError::Windows(error)),
        };
        first_instance = false;
        match connect_pipe(&pipe) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                logger.log(&format!(
                    "pipe connect failed (HRESULT 0x{:08x})",
                    error.code().0 as u32
                ));
                continue;
            }
        }
        let connection = next_connection.fetch_add(1, Ordering::SeqCst);
        let connection_tx = host_tx.clone();
        let connection_logger = logger.clone();
        if let Err(error) = thread::Builder::new()
            .name(format!("yivacy-engine-conn-{connection}"))
            .spawn(move || {
                serve_connection(connection, pipe, connection_tx, connection_logger);
            })
        {
            logger.log(&format!("connection thread failed to start ({error})"));
        }
    }
    Err(ServerError::HostStopped)
}

fn run_host(
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_build: String,
    host_rx: Receiver<HostMessage>,
    logger: Logger,
) {
    let mut host = EngineHost::new(engine, profile_id, pack_id, engine_build);
    while let Ok(message) = host_rx.recv() {
        match message {
            HostMessage::Request {
                connection,
                request,
                reply,
            } => {
                let is_shutdown = matches!(request, EngineRequest::Shutdown);
                let response = host.handle(connection, request);
                if reply.send(response).is_err() {
                    logger.log(&format!("connection {connection} closed before its reply"));
                }
                if is_shutdown {
                    logger.log("shutdown requested by a client");
                    return;
                }
            }
            HostMessage::Disconnect { connection } => host.disconnect(connection),
        }
    }
}

fn serve_connection(
    connection: ConnectionId,
    pipe: std::fs::File,
    host_tx: Sender<HostMessage>,
    logger: Logger,
) {
    let reader_source = match pipe.try_clone() {
        Ok(handle) => handle,
        Err(error) => {
            logger.log(&format!("connection {connection} clone failed ({error})"));
            return;
        }
    };
    let mut reader = BufReader::new(reader_source);
    let mut writer = BufWriter::new(pipe);
    let mut greeted = false;
    loop {
        let frame = match read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                logger.log(&format!("connection {connection} read failed ({error})"));
                break;
            }
        };
        let request = match decode_engine_request(&frame) {
            Ok(request) => request,
            Err(code) => {
                logger.log(&format!(
                    "connection {connection} rejected a frame ({})",
                    code.as_u32()
                ));
                break;
            }
        };
        if !greeted {
            if !matches!(request, EngineRequest::Hello(_)) {
                logger.log(&format!(
                    "connection {connection} sent a request before hello"
                ));
                break;
            }
            greeted = true;
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        if host_tx
            .send(HostMessage::Request {
                connection,
                request,
                reply: reply_tx,
            })
            .is_err()
        {
            break;
        }
        let Ok(response) = reply_rx.recv_timeout(HOST_REPLY_TIMEOUT) else {
            logger.log(&format!(
                "connection {connection} timed out waiting for the host"
            ));
            break;
        };
        let shutting_down = matches!(response, EngineResponse::Shutdown);
        if let Err(error) = write_response(&mut writer, &response) {
            logger.log(&format!("connection {connection} write failed ({error})"));
            break;
        }
        if shutting_down {
            let _ = host_tx.send(HostMessage::Disconnect { connection });
            std::process::exit(0);
        }
    }
    let _ = host_tx.send(HostMessage::Disconnect { connection });
}

fn write_response(
    writer: &mut BufWriter<std::fs::File>,
    response: &EngineResponse,
) -> Result<(), ServerError> {
    let mut bytes = encode_engine_response(response)
        .map_err(|_| ServerError::Io(std::io::Error::other("engine response encoding failed")))?;
    bytes.push(ENGINE_FRAME_DELIMITER);
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// Reads one delimiter-terminated frame, refusing to grow past the frame bound.
fn read_frame(reader: &mut impl BufRead) -> std::io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if frame.is_empty() { None } else { Some(frame) });
        }
        match available
            .iter()
            .position(|byte| *byte == ENGINE_FRAME_DELIMITER)
        {
            Some(index) => {
                frame.extend_from_slice(&available[..index]);
                reader.consume(index + 1);
                while frame.last().is_some_and(|byte| *byte == b'\r') {
                    frame.pop();
                }
                return Ok(Some(frame));
            }
            None => {
                let consumed = available.len();
                if frame.len() + consumed > MAX_ENGINE_FRAME_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "engine frame exceeded the bound",
                    ));
                }
                frame.extend_from_slice(available);
                reader.consume(consumed);
            }
        }
    }
}

fn create_pipe(name: &str, first_instance: bool) -> windows::core::Result<std::fs::File> {
    let name: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            pipe_mode,
            PIPE_UNLIMITED_INSTANCES,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    // SAFETY: the handle is a fresh, owned pipe instance and nothing else closes it.
    Ok(unsafe { std::fs::File::from_raw_handle(handle.0 as RawHandle) })
}

fn connect_pipe(pipe: &std::fs::File) -> windows::core::Result<bool> {
    let handle = HANDLE(pipe.as_raw_handle() as _);
    match unsafe { ConnectNamedPipe(handle, None) } {
        Ok(()) => Ok(true),
        Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => Ok(true),
        Err(error) => Err(error),
    }
}

fn is_pipe_busy(error: &windows::core::Error) -> bool {
    error.code() == windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult()
        || error.code() == windows::Win32::Foundation::ERROR_PIPE_BUSY.to_hresult()
}

#[cfg(test)]
mod tests {
    use super::{read_frame, MAX_ENGINE_FRAME_BYTES};
    use std::io::{BufReader, Cursor};

    #[test]
    fn frames_are_split_on_delimiters_and_trimmed() {
        let source = b"{\"kind\":\"status\"}\n{\"kind\":\"shutdown\"}\r\n".to_vec();
        let mut reader = BufReader::new(Cursor::new(source));
        assert_eq!(
            read_frame(&mut reader).unwrap().unwrap(),
            br#"{"kind":"status"}"#.to_vec()
        );
        assert_eq!(
            read_frame(&mut reader).unwrap().unwrap(),
            br#"{"kind":"shutdown"}"#.to_vec()
        );
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn oversized_frames_are_rejected_before_allocation_grows() {
        let source = vec![b'x'; MAX_ENGINE_FRAME_BYTES + 2];
        let mut reader = BufReader::new(Cursor::new(source));
        assert!(read_frame(&mut reader).is_err());
    }
}

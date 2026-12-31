use std::io;
use std::time::Duration;
pub mod engine;
#[cfg(windows)]
pub mod message_window;
#[cfg(windows)]
use windows_pipe::InstantDeadline;

pub use yivacy_ipc::FRAME_HEADER_BYTES;
/// Largest frame accepted on a local pipe. Alias of
/// [`yivacy_ipc::MAX_REQUEST_BYTES`], the single 1 MiB definition.
pub use yivacy_ipc::MAX_REQUEST_BYTES as MAX_FRAME_BYTES;
const PIPE_BUFFER_BYTES: usize = 64 * 1024;

/// Session-scoped mutex that marks the running engine server.
pub const ENGINE_SERVER_MUTEX_NAME: &str = "Local\\YivacyIME-EngineServer";
/// Session-scoped mutex that marks the single settings window.
///
/// The window holds it for its lifetime and the bridge probes it to tell
/// whether that process is already running.
pub const UI_MUTEX_NAME: &str = "Local\\YivacyIME-UI";
/// Session-scoped mutex for the on-demand settings process.
pub const SETTINGS_MUTEX_NAME: &str = "Local\\YivacyIME-Settings";
/// Session-scoped mutex for the TSF runtime supervisor.
pub const RUNTIME_SUPERVISOR_MUTEX_NAME: &str = "Local\\YivacyIME-Runtime";

#[derive(Debug)]
pub enum PipeError {
    Io(io::Error),
    FrameTooLarge,
    InvalidFrame,
    Unsupported,
}

impl std::fmt::Display for PipeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "named pipe I/O failed: {error}"),
            Self::FrameTooLarge => write!(formatter, "named pipe frame is too large"),
            Self::InvalidFrame => write!(formatter, "named pipe frame is invalid"),
            Self::Unsupported => write!(formatter, "named pipes are only available on Windows"),
        }
    }
}

impl std::error::Error for PipeError {}

impl From<io::Error> for PipeError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn validate_frame(frame: &[u8]) -> Result<(), PipeError> {
    let header: [u8; FRAME_HEADER_BYTES] = frame
        .get(..FRAME_HEADER_BYTES)
        .and_then(|slice| slice.try_into().ok())
        .ok_or(PipeError::InvalidFrame)?;
    let length = frame_length_from_header(header)?;
    if frame.len() != FRAME_HEADER_BYTES + length {
        return Err(PipeError::InvalidFrame);
    }
    Ok(())
}

fn validate_frame_batch(mut bytes: &[u8]) -> Result<(), PipeError> {
    if bytes.is_empty() {
        return Err(PipeError::InvalidFrame);
    }
    while !bytes.is_empty() {
        let header: [u8; FRAME_HEADER_BYTES] = bytes
            .get(..FRAME_HEADER_BYTES)
            .and_then(|slice| slice.try_into().ok())
            .ok_or(PipeError::InvalidFrame)?;
        let length = frame_length_from_header(header)?;
        let total = FRAME_HEADER_BYTES
            .checked_add(length)
            .ok_or(PipeError::FrameTooLarge)?;
        if bytes.len() < total {
            return Err(PipeError::InvalidFrame);
        }
        bytes = &bytes[total..];
    }
    Ok(())
}

/// Writes an already length-prefixed frame before `timeout` expires without copying.
pub fn write_preframed_timeout(
    writer: &mut PipeStream,
    frame: &[u8],
    timeout: Duration,
) -> Result<(), PipeError> {
    validate_frame(frame)?;
    write_validated_timeout(writer, frame, timeout)
}

/// Writes one or more concatenated length-prefixed frames before `timeout` expires.
pub fn write_preframed_batch_timeout(
    writer: &mut PipeStream,
    frames: &[u8],
    timeout: Duration,
) -> Result<(), PipeError> {
    validate_frame_batch(frames)?;
    write_validated_timeout(writer, frames, timeout)
}

fn write_validated_timeout(
    writer: &mut PipeStream,
    bytes: &[u8],
    timeout: Duration,
) -> Result<(), PipeError> {
    #[cfg(windows)]
    {
        let deadline = InstantDeadline::after(timeout);
        let result = writer.write_all_until(bytes, deadline);
        if result.is_err() {
            writer.shutdown();
        }
        result
    }
    #[cfg(not(windows))]
    {
        let _ = (writer, timeout, bytes);
        Err(PipeError::Unsupported)
    }
}

#[cfg(any(windows, test))]
fn read_frame_with(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    out: &mut Vec<u8>,
) -> Result<bool, PipeError> {
    let mut header = [0; FRAME_HEADER_BYTES];
    if !read_exact_with(&mut read, &mut header)? {
        return Ok(false);
    }
    let length = frame_length_from_header(header)?;
    out.clear();
    out.resize(length, 0);
    if !read_exact_with(read, out)? {
        return Err(PipeError::InvalidFrame);
    }
    Ok(true)
}

/// Reads one complete frame before `timeout` expires.
///
/// The deadline covers the length prefix and payload as one operation. A peer
/// that sends a frame in fragments cannot extend the budget by sending each
/// fragment just before a fresh timeout. A peer close at a frame boundary is
/// EOF; closing during a header or payload is an invalid frame.
#[cfg(any(test, feature = "test-support"))]
pub fn read_frame_timeout(
    reader: &mut PipeStream,
    timeout: Duration,
) -> Result<Option<Vec<u8>>, PipeError> {
    let mut payload = Vec::new();
    if read_frame_timeout_into(reader, timeout, &mut payload)? {
        Ok(Some(payload))
    } else {
        Ok(None)
    }
}

/// Reads one complete frame into `out` before `timeout` expires.
pub fn read_frame_timeout_into(
    reader: &mut PipeStream,
    timeout: Duration,
    out: &mut Vec<u8>,
) -> Result<bool, PipeError> {
    #[cfg(windows)]
    {
        reader.read_frame_into(false, timeout, out)
    }
    #[cfg(not(windows))]
    {
        let _ = (reader, timeout, out);
        Err(PipeError::Unsupported)
    }
}

/// Waits indefinitely for the first frame byte, then reads the rest into `out` before `timeout`.
pub fn read_frame_after_idle_into(
    reader: &mut PipeStream,
    timeout: Duration,
    out: &mut Vec<u8>,
) -> Result<bool, PipeError> {
    #[cfg(windows)]
    {
        reader.read_frame_into(true, timeout, out)
    }
    #[cfg(not(windows))]
    {
        let _ = (reader, timeout, out);
        Err(PipeError::Unsupported)
    }
}

fn frame_length_from_header(header: [u8; FRAME_HEADER_BYTES]) -> Result<usize, PipeError> {
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(PipeError::FrameTooLarge);
    }
    Ok(length)
}

#[cfg(any(windows, test))]
fn read_exact_with(
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    buffer: &mut [u8],
) -> Result<bool, PipeError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match read(&mut buffer[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(PipeError::InvalidFrame),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe && filled == 0 => {
                return Ok(false);
            }
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                return Err(PipeError::InvalidFrame);
            }
            Err(error) => return Err(PipeError::Io(error)),
        }
    }
    Ok(true)
}

/// Extracts the Win32 error code carried by a `windows` error.
#[cfg(windows)]
fn win32_code(error: &windows::core::Error) -> u32 {
    error.code().0 as u32 & 0xffff
}

/// Takes ownership of a handle returned by a Win32 API.
#[cfg(windows)]
fn own(handle: windows::Win32::Foundation::HANDLE) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::io::FromRawHandle;

    // SAFETY: each handle returned by the Windows APIs in this crate has a
    // single owner, and `OwnedHandle` closes it exactly once on drop.
    unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle.0) }
}

/// Maps an error with no cancellation special case, used by the security and
/// mutex helpers.
#[cfg(windows)]
fn os_error(error: windows::core::Error) -> io::Error {
    io::Error::from_raw_os_error(win32_code(&error) as i32)
}

/// Maps a pipe I/O error, reporting a cancelled operation as
/// [`io::ErrorKind::ConnectionAborted`].
#[cfg(windows)]
fn pipe_io_error(error: windows::core::Error) -> io::Error {
    if win32_code(&error) == windows::Win32::Foundation::ERROR_OPERATION_ABORTED.0 {
        io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "named pipe operation was cancelled",
        )
    } else {
        os_error(error)
    }
}

#[cfg(windows)]
mod pipe_security {
    use super::{os_error, own};
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_GROUPS, TOKEN_QUERY,
        TokenLogonSid,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{PCWSTR, PWSTR};

    pub struct PipeSecurity {
        descriptor: PSECURITY_DESCRIPTOR,
        attributes: SECURITY_ATTRIBUTES,
    }

    // SAFETY: `PipeSecurity` is constructed once and never mutated; Windows
    // reads its `SECURITY_DESCRIPTOR` immutably when creating pipe instances.
    unsafe impl Send for PipeSecurity {}
    // SAFETY: `PipeSecurity` exposes only shared `&SECURITY_ATTRIBUTES` after initialization.
    unsafe impl Sync for PipeSecurity {}

    static CURRENT_LOGON_SECURITY: OnceLock<PipeSecurity> = OnceLock::new();

    impl PipeSecurity {
        pub fn for_current_logon() -> io::Result<&'static Self> {
            if let Some(cached) = CURRENT_LOGON_SECURITY.get() {
                return Ok(cached);
            }
            let built = Self::build_current_logon()?;
            Ok(CURRENT_LOGON_SECURITY.get_or_init(|| built))
        }

        fn build_current_logon() -> io::Result<Self> {
            let mut token = windows::Win32::Foundation::HANDLE::default();
            // SAFETY: GetCurrentProcess returns a pseudo handle valid for this call,
            // and `token` is a writable handle output.
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
                .map_err(os_error)?;
            // SAFETY: OpenProcessToken returned a new owned token handle.
            let token = own(token);

            let mut groups_bytes = 0;
            // The first call obtains the variable-size TokenLogonSid buffer length.
            // SAFETY: a null output buffer with length zero is the documented size query.
            let _ = unsafe {
                GetTokenInformation(
                    windows::Win32::Foundation::HANDLE(token.as_raw_handle()),
                    TokenLogonSid,
                    None,
                    0,
                    &mut groups_bytes,
                )
            };
            let group_bytes = groups_bytes as usize;
            let word_count = group_bytes.div_ceil(std::mem::size_of::<usize>());
            let mut groups = vec![0usize; word_count];
            // SAFETY: `groups` is allocated to the required byte size and its usize
            // elements provide alignment for the TOKEN_GROUPS buffer.
            unsafe {
                GetTokenInformation(
                    windows::Win32::Foundation::HANDLE(token.as_raw_handle()),
                    TokenLogonSid,
                    Some(groups.as_mut_ptr().cast::<u8>().cast()),
                    group_bytes as u32,
                    &mut groups_bytes,
                )
            }
            .map_err(os_error)?;

            if group_bytes < std::mem::size_of::<TOKEN_GROUPS>() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the current logon SID is unavailable",
                ));
            }
            // SAFETY: the successful TokenLogonSid query populated a TOKEN_GROUPS
            // containing the logon SID at the beginning of the aligned buffer.
            let groups = unsafe { &*groups.as_ptr().cast::<TOKEN_GROUPS>() };
            if groups.GroupCount != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the current logon SID is unavailable",
                ));
            }
            let mut sid_text = PWSTR::null();
            // TokenLogonSid returns the logon SID in its first group.
            // SAFETY: the successful token query keeps this SID valid while `groups`
            // remains alive, and the output pointer is writable.
            unsafe { ConvertSidToStringSidW(groups.Groups[0].Sid, &mut sid_text) }
                .map_err(os_error)?;
            // SAFETY: ConvertSidToStringSidW returned a NUL-terminated string.
            let sid = String::from_utf16_lossy(unsafe { sid_text.as_wide() });
            // SAFETY: ConvertSidToStringSidW allocates this string with LocalAlloc.
            unsafe { LocalFree(Some(HLOCAL(sid_text.0.cast()))) };

            // Product pipes must accept connections from AppContainer hosts
            // (Settings, Taskbar Search, UWP) in addition to desktop apps.
            let suffix = "(A;;GRGW;;;AC)(A;;GRGW;;;S-1-15-2-2)S:(ML;;NW;;;LW)";
            let descriptor_text: Vec<u16> = format!("D:P(A;;GA;;;{sid}){suffix}\0")
                .encode_utf16()
                .collect();
            let mut descriptor = PSECURITY_DESCRIPTOR::default();
            // SAFETY: the SDDL input is NUL-terminated and the output pointer is writable.
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(descriptor_text.as_ptr()),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    None,
                )
            }
            .map_err(os_error)?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: false.into(),
            };
            Ok(Self {
                descriptor,
                attributes,
            })
        }

        pub fn attributes(&self) -> &SECURITY_ATTRIBUTES {
            &self.attributes
        }
    }

    impl Drop for PipeSecurity {
        fn drop(&mut self) {
            // SAFETY: the descriptor was allocated by the SDDL conversion API.
            unsafe { LocalFree(Some(HLOCAL(self.descriptor.0))) };
        }
    }
}

#[cfg(windows)]
pub(crate) mod windows_pipe {
    use super::pipe_security::PipeSecurity;
    use super::{PipeError, own, pipe_io_error, read_frame_with, win32_code};
    use std::borrow::Cow;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{
        ERROR_IO_PENDING, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE,
        OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    #[cfg(test)]
    use windows::Win32::System::Pipes::PeekNamedPipe;
    use windows::Win32::System::Pipes::WaitNamedPipeW;
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcessId, INFINITE, ResetEvent, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    const READ_BUFFER_BYTES: usize = 8 * 1024;
    const DIRECT_READ_THRESHOLD: usize = 4 * 1024;

    #[derive(Default)]
    struct ReadBuf {
        buf: Vec<u8>,
        pos: usize,
        len: usize,
    }

    impl ReadBuf {
        fn is_empty(&self) -> bool {
            self.pos >= self.len
        }

        fn consume(&mut self, count: usize) {
            self.pos += count;
            if self.pos >= self.len {
                self.pos = 0;
                self.len = 0;
            }
        }

        fn take_available(&mut self, target: &mut [u8]) -> usize {
            let count = target.len().min(self.len - self.pos);
            if count > 0 {
                target[..count].copy_from_slice(&self.buf[self.pos..self.pos + count]);
                self.consume(count);
            }
            count
        }
    }

    struct PipeHandle {
        raw: OwnedHandle,
        closed: AtomicBool,
        start_lock: Mutex<()>,
        read_buf: Mutex<ReadBuf>,
    }

    #[derive(Clone)]
    pub struct PipeStream {
        handle: Arc<PipeHandle>,
    }

    #[derive(Clone, Copy)]
    pub(super) struct InstantDeadline(Option<Instant>);

    impl InstantDeadline {
        pub(super) fn after(timeout: Duration) -> Self {
            Self(Instant::now().checked_add(timeout))
        }

        pub(super) fn indefinite() -> Self {
            Self(None)
        }

        fn expired(self) -> bool {
            self.0.is_some_and(|deadline| Instant::now() >= deadline)
        }

        fn remaining(self) -> Option<Duration> {
            self.0
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
        }

        fn wait_millis(self) -> u32 {
            self.remaining().map_or(INFINITE, wait_milliseconds)
        }
    }

    /// Converts a remaining duration into whole milliseconds for the Win32
    /// wait calls, rounding up so a waiter never gives up before its deadline.
    ///
    /// [`expired`](InstantDeadline::expired) compares instants, so truncating
    /// here would cancel a wait that still has up to one millisecond left.
    pub(crate) fn wait_milliseconds(remaining: Duration) -> u32 {
        let millis = remaining.as_nanos().div_ceil(1_000_000);
        millis.min(u128::from(u32::MAX - 1)) as u32
    }

    fn raw_handle(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    fn pipe_handle(handle: OwnedHandle) -> Arc<PipeHandle> {
        Arc::new(PipeHandle {
            raw: handle,
            closed: AtomicBool::new(false),
            start_lock: Mutex::new(()),
            read_buf: Mutex::new(ReadBuf::default()),
        })
    }

    fn operation_start_lock(handle: &PipeHandle) -> io::Result<MutexGuard<'_, ()>> {
        let guard = handle
            .start_lock
            .lock()
            .map_err(|_| io::Error::other("named pipe operation lock was poisoned"))?;
        if handle.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "named pipe is shut down",
            ));
        }
        Ok(guard)
    }

    fn timeout_error() -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, "named pipe operation timed out")
    }

    thread_local! {
        static THREAD_IO_EVENT: std::cell::RefCell<Option<OwnedHandle>> =
            const { std::cell::RefCell::new(None) };
    }

    fn event_handle() -> io::Result<OwnedHandle> {
        let event =
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(pipe_io_error)?;
        Ok(own(event))
    }

    fn take_thread_event_handle() -> io::Result<OwnedHandle> {
        if let Some(event) = THREAD_IO_EVENT.with(|slot| slot.borrow_mut().take())
            && unsafe { ResetEvent(raw_handle(&event)) }.is_ok()
        {
            return Ok(event);
        }
        event_handle()
    }

    fn return_thread_event_handle(event: OwnedHandle) {
        THREAD_IO_EVENT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(event);
            }
        });
    }

    fn overlapped(event: &OwnedHandle) -> OVERLAPPED {
        OVERLAPPED {
            hEvent: raw_handle(event),
            ..Default::default()
        }
    }

    fn wait_for_io(
        handle: &PipeHandle,
        event: &OwnedHandle,
        operation: &mut OVERLAPPED,
        deadline: InstantDeadline,
    ) -> io::Result<u32> {
        let raw = raw_handle(&handle.raw);
        let wait = unsafe { WaitForSingleObject(raw_handle(event), deadline.wait_millis()) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0;
            unsafe { GetOverlappedResult(raw, operation, &mut transferred, false) }
                .map_err(pipe_io_error)?;
            return Ok(transferred);
        }
        let wait_error = if wait == WAIT_TIMEOUT {
            timeout_error()
        } else if wait == WAIT_FAILED {
            io::Error::last_os_error()
        } else {
            io::Error::other("unexpected named pipe wait result")
        };
        // Cancellation is asynchronous. Keep the OVERLAPPED and caller's
        // buffer alive until Windows reports completion, even when the
        // operation races with the deadline or cancellation.
        let _ = unsafe { CancelIoEx(raw, Some(operation)) };
        let mut transferred = 0;
        let _ = unsafe { GetOverlappedResult(raw, operation, &mut transferred, true) };
        Err(wait_error)
    }

    /// Pause between failed connect attempts when the deadline is open-ended
    /// or the wait call did not consume it.
    const CONNECT_PAUSE: Duration = Duration::from_millis(10);

    /// Opens the client end of `wide`, the session-scoped pipe path.
    fn try_open(wide: &[u16]) -> Result<PipeStream, windows::core::Error> {
        // SAFETY: `wide` is NUL-terminated for the duration of the call and the
        // returned handle is owned by the stream that wraps it.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        }?;
        Ok(PipeStream {
            handle: pipe_handle(own(handle)),
        })
    }

    /// Waits for a pipe instance to appear, or pauses briefly when the wait
    /// call fails. Returns false once `deadline` has passed, meaning the retry
    /// budget is exhausted.
    fn wait_before_retry(wide: &[u16], deadline: InstantDeadline) -> bool {
        if deadline.expired() {
            return false;
        }
        // SAFETY: `wide` is NUL-terminated for the duration of the call.
        let waited = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), deadline.wait_millis()) };
        if waited.as_bool() {
            return true;
        }
        if deadline.expired() {
            return false;
        }
        let delay = deadline
            .remaining()
            .map_or(CONNECT_PAUSE, |remaining| remaining.min(CONNECT_PAUSE));
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        true
    }

    pub(crate) fn create_server_pipe(
        name: &str,
        wide: &[u16],
        first_instance: bool,
    ) -> io::Result<OwnedHandle> {
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
        };
        use windows::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        };
        let security = pipe_security_for_name(name)?;
        let pipe_mode =
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first_instance {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                open_mode,
                pipe_mode,
                PIPE_UNLIMITED_INSTANCES,
                super::PIPE_BUFFER_BYTES as u32,
                super::PIPE_BUFFER_BYTES as u32,
                0,
                security.map(|security| security.attributes() as *const _),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(own(handle))
    }

    impl PipeStream {
        /// Returns whether the peer still has this pipe connected.
        #[cfg(test)]
        pub(super) fn is_connected(&self) -> bool {
            !self.handle.closed.load(Ordering::Acquire)
                && unsafe { PeekNamedPipe(raw_handle(&self.handle.raw), None, 0, None, None, None) }
                    .is_ok()
        }

        /// Returns the PID connected to this server pipe instance.
        pub fn client_process_id(&self) -> io::Result<u32> {
            use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;

            let mut process_id = 0;
            // SAFETY: the pipe handle is valid while `self` is borrowed and the
            // output pointer refers to a writable local value.
            unsafe { GetNamedPipeClientProcessId(raw_handle(&self.handle.raw), &mut process_id) }
                .map_err(pipe_io_error)?;
            Ok(process_id)
        }

        /// Returns the PID that created the server end of this pipe connection.
        pub fn server_process_id(&self) -> io::Result<u32> {
            use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;

            let mut process_id = 0;
            // SAFETY: the pipe handle is valid while `self` is borrowed and the
            // output pointer refers to a writable local value.
            unsafe { GetNamedPipeServerProcessId(raw_handle(&self.handle.raw), &mut process_id) }
                .map_err(pipe_io_error)?;
            Ok(process_id)
        }

        pub fn connect(name: &str, timeout: Duration) -> Result<Self, PipeError> {
            let wide = session_scoped_name(name)?;
            let deadline = InstantDeadline::after(timeout);
            loop {
                match try_open(&wide) {
                    Ok(stream) => return Ok(stream),
                    Err(error) => {
                        if !wait_before_retry(&wide, deadline) {
                            return Err(PipeError::Io(pipe_io_error(error)));
                        }
                    }
                }
            }
        }

        /// Prevents new I/O and cancels any operation currently pending on this connection.
        ///
        /// The operation-start lock makes shutdown race-safe: an operation that
        /// wins the lock first is visible to `CancelIoEx`, while one that loses
        /// observes the closed state and returns `ConnectionAborted`.
        pub fn shutdown(&self) {
            let _guard = match self.handle.start_lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !self.handle.closed.swap(true, Ordering::AcqRel) {
                let _ = unsafe { CancelIoEx(raw_handle(&self.handle.raw), None) };
            }
        }

        #[cfg(any(test, feature = "test-support"))]
        pub fn server_timeout(
            name: &str,
            first_instance: bool,
            timeout: Duration,
        ) -> Result<Self, PipeError> {
            Self::server_until(name, first_instance, InstantDeadline::after(timeout))
        }

        #[cfg(any(test, feature = "test-support"))]
        fn server_until(
            name: &str,
            first_instance: bool,
            deadline: InstantDeadline,
        ) -> Result<Self, PipeError> {
            use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
            use windows::Win32::System::Pipes::ConnectNamedPipe;
            let wide = session_scoped_name(name)?;
            let handle = pipe_handle(create_server_pipe(name, &wide, first_instance)?);
            let event = event_handle().map_err(PipeError::Io)?;
            let mut operation = overlapped(&event);
            match unsafe { ConnectNamedPipe(raw_handle(&handle.raw), Some(&mut operation)) } {
                Ok(()) => {}
                Err(error) if win32_code(&error) == ERROR_PIPE_CONNECTED.0 => {}
                Err(error) if win32_code(&error) == ERROR_IO_PENDING.0 => {
                    wait_for_io(&handle, &event, &mut operation, deadline)
                        .map_err(PipeError::Io)?;
                }
                Err(error) => return Err(PipeError::Io(pipe_io_error(error))),
            }
            Ok(Self { handle })
        }

        pub(super) fn read_frame_into(
            &self,
            wait_first_indefinitely: bool,
            timeout: Duration,
            out: &mut Vec<u8>,
        ) -> Result<bool, PipeError> {
            let result = self.read_frame_into_inner(wait_first_indefinitely, timeout, out);
            if result.is_err() {
                self.shutdown();
            }
            result
        }

        fn read_frame_into_inner(
            &self,
            wait_first_indefinitely: bool,
            timeout: Duration,
            out: &mut Vec<u8>,
        ) -> Result<bool, PipeError> {
            let mut rb = self
                .handle
                .read_buf
                .lock()
                .map_err(|_| io::Error::other("named pipe read buffer lock was poisoned"))?;

            if wait_first_indefinitely
                && rb.is_empty()
                && !self.refill_read_buf(&mut rb, InstantDeadline::indefinite())?
            {
                return Ok(false);
            }
            let deadline = InstantDeadline::after(timeout);

            read_frame_with(
                |target| {
                    if rb.is_empty() {
                        if target.len() > DIRECT_READ_THRESHOLD {
                            return self.read_until(target, deadline);
                        }
                        if !self.refill_read_buf(&mut rb, deadline)? {
                            return Ok(0);
                        }
                    }
                    Ok(rb.take_available(target))
                },
                out,
            )
        }

        fn refill_read_buf(&self, rb: &mut ReadBuf, deadline: InstantDeadline) -> io::Result<bool> {
            debug_assert!(rb.is_empty());
            if rb.buf.len() < READ_BUFFER_BYTES {
                rb.buf.resize(READ_BUFFER_BYTES, 0);
            }
            loop {
                match self.read_until(&mut rb.buf, deadline) {
                    Ok(0) => return Ok(false),
                    Ok(count) => {
                        rb.pos = 0;
                        rb.len = count;
                        return Ok(true);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
        }

        pub(super) fn read_until(
            &self,
            buffer: &mut [u8],
            deadline: InstantDeadline,
        ) -> io::Result<usize> {
            self.transfer_until(buffer.len(), deadline, |handle, operation| unsafe {
                ReadFile(handle, Some(buffer), None, Some(operation))
            })
        }

        pub(super) fn write_until(
            &self,
            buffer: &[u8],
            deadline: InstantDeadline,
        ) -> io::Result<usize> {
            self.transfer_until(buffer.len(), deadline, |handle, operation| unsafe {
                WriteFile(handle, Some(buffer), None, Some(operation))
            })
        }

        fn transfer_until(
            &self,
            length: usize,
            deadline: InstantDeadline,
            start: impl FnOnce(HANDLE, &mut OVERLAPPED) -> windows::core::Result<()>,
        ) -> io::Result<usize> {
            if length == 0 {
                return Ok(0);
            }
            if deadline.expired() {
                return Err(timeout_error());
            }
            let event = take_thread_event_handle()?;
            let mut operation = overlapped(&event);
            let result = {
                let _guard = operation_start_lock(&self.handle)?;
                start(raw_handle(&self.handle.raw), &mut operation)
            };
            match result {
                Ok(()) => {
                    let mut transferred = 0;
                    let completed = unsafe {
                        GetOverlappedResult(
                            raw_handle(&self.handle.raw),
                            &operation,
                            &mut transferred,
                            false,
                        )
                    };
                    return_thread_event_handle(event);
                    completed.map_err(pipe_io_error)?;
                    return Ok(transferred as usize);
                }
                Err(error) if win32_code(&error) == ERROR_IO_PENDING.0 => {}
                Err(error) => {
                    return_thread_event_handle(event);
                    return Err(pipe_io_error(error));
                }
            }
            let transferred = wait_for_io(&self.handle, &event, &mut operation, deadline)?;
            return_thread_event_handle(event);
            Ok(transferred as usize)
        }

        pub(super) fn write_all_until(
            &self,
            buffer: &[u8],
            deadline: InstantDeadline,
        ) -> Result<(), PipeError> {
            let mut written = 0;
            while written < buffer.len() {
                match self.write_until(&buffer[written..], deadline) {
                    Ok(0) => {
                        return Err(PipeError::Io(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "named pipe accepted no bytes",
                        )));
                    }
                    Ok(count) => written += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(PipeError::Io(error)),
                }
            }
            Ok(())
        }
    }

    /// Cloneable stop handle that wakes a blocking [`PipeListener::accept`].
    #[derive(Clone)]
    pub struct ListenerStop {
        event: Arc<OwnedHandle>,
    }

    impl ListenerStop {
        pub fn stop(&self) {
            use windows::Win32::System::Threading::SetEvent;
            // SAFETY: `self.event` is a valid manual-reset event handle.
            let _ = unsafe { SetEvent(raw_handle(&self.event)) };
        }
    }

    /// Blocking, cancellable Named Pipe acceptor backed by overlapped `ConnectNamedPipe`.
    pub struct PipeListener {
        name: String,
        wide: Cow<'static, [u16]>,
        initial_pipe: Option<OwnedHandle>,
        stop_event: Arc<OwnedHandle>,
    }

    impl PipeListener {
        pub fn bind(name: String, first_instance: bool) -> Result<Self, PipeError> {
            let wide = session_scoped_name(&name)?;
            let stop_event = Arc::new(event_handle().map_err(PipeError::Io)?);
            let initial_pipe =
                create_server_pipe(&name, &wide, first_instance).map_err(PipeError::Io)?;
            Ok(Self {
                name,
                wide,
                initial_pipe: Some(initial_pipe),
                stop_event,
            })
        }

        pub fn stop_handle(&self) -> ListenerStop {
            ListenerStop {
                event: Arc::clone(&self.stop_event),
            }
        }

        /// Creates and accepts the next client connection, returning `Ok(None)` when stopped.
        pub fn accept(&mut self) -> Result<Option<PipeStream>, PipeError> {
            use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, WAIT_OBJECT_0};
            use windows::Win32::System::Pipes::ConnectNamedPipe;
            use windows::Win32::System::Threading::WaitForMultipleObjects;

            let owned = match self.initial_pipe.take() {
                Some(pipe) => pipe,
                None => create_server_pipe(&self.name, &self.wide, false).map_err(PipeError::Io)?,
            };
            let handle = pipe_handle(owned);
            let io_event = event_handle().map_err(PipeError::Io)?;
            let mut operation = overlapped(&io_event);
            // SAFETY: `handle.raw` is a valid overlapped server pipe handle and
            // `operation` remains alive until completion or cancelled wait returns.
            match unsafe { ConnectNamedPipe(raw_handle(&handle.raw), Some(&mut operation)) } {
                Ok(()) => Ok(Some(PipeStream { handle })),
                Err(error) if win32_code(&error) == ERROR_PIPE_CONNECTED.0 => {
                    Ok(Some(PipeStream { handle }))
                }
                Err(error) if win32_code(&error) == ERROR_IO_PENDING.0 => {
                    let wait_handles = [raw_handle(&io_event), raw_handle(&self.stop_event)];
                    let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        let mut transferred = 0;
                        // SAFETY: completion was signaled on `io_event`.
                        unsafe {
                            GetOverlappedResult(
                                raw_handle(&handle.raw),
                                &operation,
                                &mut transferred,
                                false,
                            )
                        }
                        .map_err(|error| PipeError::Io(pipe_io_error(error)))?;
                        Ok(Some(PipeStream { handle }))
                    } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        // SAFETY: cancel pending ConnectNamedPipe and wait for completion
                        // before releasing `operation` and `io_event`.
                        let _ = unsafe { CancelIoEx(raw_handle(&handle.raw), Some(&operation)) };
                        let mut transferred = 0;
                        let _ = unsafe {
                            GetOverlappedResult(
                                raw_handle(&handle.raw),
                                &operation,
                                &mut transferred,
                                true,
                            )
                        };
                        Ok(None)
                    } else if wait == WAIT_FAILED {
                        let err = io::Error::last_os_error();
                        let _ = unsafe { CancelIoEx(raw_handle(&handle.raw), Some(&operation)) };
                        let mut transferred = 0;
                        let _ = unsafe {
                            GetOverlappedResult(
                                raw_handle(&handle.raw),
                                &operation,
                                &mut transferred,
                                true,
                            )
                        };
                        Err(PipeError::Io(err))
                    } else {
                        let _ = unsafe { CancelIoEx(raw_handle(&handle.raw), Some(&operation)) };
                        let mut transferred = 0;
                        let _ = unsafe {
                            GetOverlappedResult(
                                raw_handle(&handle.raw),
                                &operation,
                                &mut transferred,
                                true,
                            )
                        };
                        Err(PipeError::Io(io::Error::other(
                            "unexpected pipe accept wait result",
                        )))
                    }
                }
                Err(error) => Err(PipeError::Io(pipe_io_error(error))),
            }
        }
    }

    pub(crate) fn wide(value: &str) -> Vec<u16> {
        OsStr::new(value).encode_wide().chain(Some(0)).collect()
    }

    /// Reports whether `pid` runs inside a Windows AppContainer.
    pub fn is_process_app_container(pid: u32) -> io::Result<bool> {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(crate::os_error)?;
        let process = own(process);
        token_is_app_container(raw_handle(&process))
    }

    pub fn is_current_process_app_container() -> bool {
        use std::sync::OnceLock;
        use windows::Win32::System::Threading::GetCurrentProcess;
        static CACHED: OnceLock<bool> = OnceLock::new();
        *CACHED
            .get_or_init(|| token_is_app_container(unsafe { GetCurrentProcess() }).unwrap_or(false))
    }

    fn token_is_app_container(process: HANDLE) -> io::Result<bool> {
        use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
        use windows::Win32::System::Threading::OpenProcessToken;
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(crate::os_error)?;
        let token = own(token);
        let mut is_app_container = 0u32;
        let mut bytes = 0u32;
        unsafe {
            GetTokenInformation(
                raw_handle(&token),
                TokenIsAppContainer,
                Some((&mut is_app_container as *mut u32).cast()),
                std::mem::size_of::<u32>() as u32,
                &mut bytes,
            )
        }
        .map_err(crate::os_error)?;
        Ok(is_app_container != 0)
    }

    /// Returns the full image path for `pid`.
    pub fn process_image_path(pid: u32) -> io::Result<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        use windows::core::PWSTR;

        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(crate::os_error)?;
        let process = own(process);
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                raw_handle(&process),
                PROCESS_NAME_FORMAT(0),
                PWSTR(path.as_mut_ptr()),
                &mut length,
            )
        }
        .map_err(crate::os_error)?;
        Ok(std::path::PathBuf::from(std::ffi::OsString::from_wide(
            &path[..length as usize],
        )))
    }

    pub(crate) fn is_product_pipe(name: &str) -> bool {
        name == yivacy_ipc::engine::ENGINE_PIPE_NAME
    }

    pub(crate) fn pipe_security_for_name(name: &str) -> io::Result<Option<&'static PipeSecurity>> {
        if is_product_pipe(name) {
            PipeSecurity::for_current_logon().map(Some)
        } else {
            Ok(None)
        }
    }

    fn current_session_id() -> Result<u32, PipeError> {
        static SESSION_ID: OnceLock<u32> = OnceLock::new();
        if let Some(&id) = SESSION_ID.get() {
            return Ok(id);
        }
        let mut session_id = 0;
        // SAFETY: the current process ID is valid and the output pointer is writable.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) }
            .map_err(|error| PipeError::Io(pipe_io_error(error)))?;
        Ok(*SESSION_ID.get_or_init(|| session_id))
    }

    pub(crate) fn session_scoped_name(name: &str) -> Result<Cow<'static, [u16]>, PipeError> {
        static ENGINE_PIPE_WIDE: OnceLock<Box<[u16]>> = OnceLock::new();

        if name == yivacy_ipc::engine::ENGINE_PIPE_NAME {
            if let Some(cached) = ENGINE_PIPE_WIDE.get() {
                return Ok(Cow::Borrowed(cached));
            }
            let session_id = current_session_id()?;
            let built = wide(&format!("{name}.session-{session_id}")).into_boxed_slice();
            Ok(Cow::Borrowed(ENGINE_PIPE_WIDE.get_or_init(|| built)))
        } else {
            Ok(Cow::Owned(wide(name)))
        }
    }
}

#[cfg(windows)]
mod process_mutex {
    use super::{PipeError, os_error, own, windows_pipe::wide};
    use std::os::windows::io::OwnedHandle;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{
        CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE,
    };
    use windows::core::PCWSTR;

    /// Marks a session-scoped singleton by the presence of a named kernel mutex.
    /// Holding the handle keeps the object alive; nothing waits on or owns it.
    pub struct ProcessMutex {
        _handle: OwnedHandle,
    }

    impl ProcessMutex {
        pub fn acquire(name: &str) -> Result<Option<Self>, PipeError> {
            let wide = wide(name);
            let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
                .map_err(|error| PipeError::Io(os_error(error)))?;
            let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            // SAFETY: CreateMutexW returned a new owned kernel handle. `OwnedHandle`
            // closes it on every path, including the already-exists case below.
            let handle = own(handle);
            if already_exists {
                return Ok(None);
            }
            Ok(Some(Self { _handle: handle }))
        }

        /// Reports whether the named mutex currently exists, which means some
        /// other holder created it.
        ///
        /// Opens the existing object instead of creating one, so a probe can
        /// never make a concurrent `acquire` believe the name is taken.
        pub fn exists(name: &str) -> bool {
            let wide = wide(name);
            match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(wide.as_ptr())) } {
                // SAFETY: OpenMutexW returned a new owned kernel handle.
                Ok(handle) => {
                    drop(own(handle));
                    true
                }
                Err(_) => false,
            }
        }
    }
}

#[cfg(windows)]
pub use process_mutex::ProcessMutex;

#[cfg(not(windows))]
pub struct ProcessMutex;

#[cfg(not(windows))]
impl ProcessMutex {
    pub fn acquire(_name: &str) -> Result<Option<Self>, PipeError> {
        Ok(Some(Self))
    }

    pub fn exists(_name: &str) -> bool {
        false
    }
}

#[cfg(windows)]
pub use windows_pipe::{
    ListenerStop, PipeListener, PipeStream, is_current_process_app_container,
    is_process_app_container, process_image_path,
};

#[cfg(not(windows))]
pub fn is_current_process_app_container() -> bool {
    false
}

#[cfg(not(windows))]
#[derive(Clone)]
pub struct PipeStream;

#[cfg(not(windows))]
#[derive(Clone)]
pub struct ListenerStop;

#[cfg(not(windows))]
impl ListenerStop {
    pub fn stop(&self) {}
}

#[cfg(not(windows))]
pub struct PipeListener;

#[cfg(not(windows))]
impl PipeListener {
    pub fn bind(_name: String, _first_instance: bool) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }

    pub fn stop_handle(&self) -> ListenerStop {
        ListenerStop
    }

    pub fn accept(&mut self) -> Result<Option<PipeStream>, PipeError> {
        Err(PipeError::Unsupported)
    }
}

#[cfg(not(windows))]
pub fn is_process_app_container(_pid: u32) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process tokens are only available on Windows",
    ))
}

#[cfg(not(windows))]
pub fn process_image_path(_pid: u32) -> io::Result<std::path::PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process image paths are only available on Windows",
    ))
}

#[cfg(not(windows))]
impl PipeStream {
    pub fn connect(_name: &str, _timeout: std::time::Duration) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn server_timeout(
        _name: &str,
        _first_instance: bool,
        _timeout: std::time::Duration,
    ) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }

    pub fn client_process_id(&self) -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "named pipe peer PIDs are only available on Windows",
        ))
    }

    pub fn server_process_id(&self) -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "named pipe peer PIDs are only available on Windows",
        ))
    }

    pub fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(lib);
}

use std::io::{self, Read, Write};
use std::time::Duration;
#[cfg(windows)]
use windows_pipe::InstantDeadline;

pub const FRAME_HEADER_BYTES: usize = 4;
pub const MAX_FRAME_BYTES: usize = yivacy_ipc::MAX_REQUEST_BYTES;
const PIPE_BUFFER_BYTES: usize = 64 * 1024;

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

pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), PipeError> {
    let length = frame_length_for_write(payload)?;
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(payload);
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, PipeError> {
    let mut header = [0u8; FRAME_HEADER_BYTES];
    if !read_exact_or_eof(reader, &mut header)? {
        return Ok(None);
    }
    let length = frame_length_from_header(header)?;
    let mut payload = vec![0; length];
    if !read_exact_or_eof(reader, &mut payload)? {
        return Err(PipeError::InvalidFrame);
    }
    Ok(Some(payload))
}

/// Writes one complete frame before `timeout` expires.
///
/// The deadline covers both the length prefix and the payload, including any
/// partial writes. This function is available on every platform so callers can
/// share code; non-Windows builds return [`PipeError::Unsupported`].
pub fn write_frame_timeout(
    writer: &mut PipeStream,
    payload: &[u8],
    timeout: Duration,
) -> Result<(), PipeError> {
    let length = frame_length_for_write(payload)?;
    #[cfg(windows)]
    {
        let deadline = InstantDeadline::after(timeout);
        let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
        frame.extend_from_slice(&length.to_be_bytes());
        frame.extend_from_slice(payload);
        let result = writer.write_all_until(&frame, deadline);
        if result.is_err() {
            writer.shutdown();
        }
        result
    }
    #[cfg(not(windows))]
    {
        let _ = (writer, timeout, length);
        Err(PipeError::Unsupported)
    }
}

/// Reads one complete frame before `timeout` expires.
///
/// The deadline covers the length prefix and payload as one operation. A peer
/// that sends a frame in fragments cannot extend the budget by sending each
/// fragment just before a fresh timeout. A peer close at a frame boundary is
/// EOF; closing during a header or payload is an invalid frame.
pub fn read_frame_timeout(
    reader: &mut PipeStream,
    timeout: Duration,
) -> Result<Option<Vec<u8>>, PipeError> {
    read_frame_timeout_impl(reader, timeout, false)
}

/// Waits indefinitely for the first frame byte, then applies `timeout` to the rest.
///
/// Framing and error handling match [`read_frame_timeout`].
pub fn read_frame_after_idle(
    reader: &mut PipeStream,
    timeout: Duration,
) -> Result<Option<Vec<u8>>, PipeError> {
    read_frame_timeout_impl(reader, timeout, true)
}

fn read_frame_timeout_impl(
    reader: &mut PipeStream,
    timeout: Duration,
    wait_for_first_byte: bool,
) -> Result<Option<Vec<u8>>, PipeError> {
    #[cfg(windows)]
    {
        let result = (|| {
            let mut header = [0u8; FRAME_HEADER_BYTES];
            if wait_for_first_byte
                && !read_exact_until(reader, &mut header[..1], InstantDeadline::indefinite())?
            {
                return Ok(None);
            }
            let deadline = InstantDeadline::after(timeout);
            let header_start = usize::from(wait_for_first_byte);
            if !read_exact_until(reader, &mut header[header_start..], deadline)? {
                return if wait_for_first_byte {
                    Err(PipeError::InvalidFrame)
                } else {
                    Ok(None)
                };
            }
            let length = frame_length_from_header(header)?;
            let mut payload = vec![0; length];
            if !read_exact_until(reader, &mut payload, deadline)? {
                return Err(PipeError::InvalidFrame);
            }
            Ok(Some(payload))
        })();
        if result.is_err() {
            reader.shutdown();
        }
        result
    }
    #[cfg(not(windows))]
    {
        let _ = (reader, timeout, wait_for_first_byte);
        Err(PipeError::Unsupported)
    }
}

fn frame_length_for_write(payload: &[u8]) -> Result<u32, PipeError> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(PipeError::FrameTooLarge);
    }
    u32::try_from(payload.len()).map_err(|_| PipeError::FrameTooLarge)
}

fn frame_length_from_header(header: [u8; FRAME_HEADER_BYTES]) -> Result<usize, PipeError> {
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(PipeError::FrameTooLarge);
    }
    Ok(length)
}

#[cfg(windows)]
fn read_exact_until(
    reader: &mut PipeStream,
    buffer: &mut [u8],
    deadline: InstantDeadline,
) -> Result<bool, PipeError> {
    read_exact_with(|target| reader.read_until(target, deadline), buffer)
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buffer: &mut [u8]) -> Result<bool, PipeError> {
    read_exact_with(|target| reader.read(target), buffer)
}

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

#[cfg(windows)]
mod pipe_security {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenLogonSid, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        TOKEN_GROUPS, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub struct PipeSecurity {
        descriptor: PSECURITY_DESCRIPTOR,
        attributes: SECURITY_ATTRIBUTES,
    }

    impl PipeSecurity {
        pub fn for_current_logon() -> io::Result<Self> {
            let mut token = windows::Win32::Foundation::HANDLE::default();
            // SAFETY: GetCurrentProcess returns a pseudo handle valid for this call,
            // and `token` is a writable handle output.
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
                .map_err(io_error)?;
            // SAFETY: OpenProcessToken returned a new owned token handle.
            let token = unsafe { OwnedHandle::from_raw_handle(token.0) };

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
            .map_err(io_error)?;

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
                .map_err(io_error)?;
            // SAFETY: ConvertSidToStringSidW returned a NUL-terminated string.
            let sid = String::from_utf16_lossy(unsafe { sid_text.as_wide() });
            // SAFETY: ConvertSidToStringSidW allocates this string with LocalAlloc.
            unsafe { LocalFree(Some(HLOCAL(sid_text.0.cast()))) };

            let descriptor_text: Vec<u16> =
                format!("D:P(A;;GA;;;{sid})\0").encode_utf16().collect();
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
            .map_err(io_error)?;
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

    fn io_error(error: windows::core::Error) -> io::Error {
        io::Error::from_raw_os_error((error.code().0 as u32 & 0xffff) as i32)
    }

    #[cfg(test)]
    mod tests {
        use super::PipeSecurity;

        #[test]
        fn current_logon_sid_builds_pipe_security_attributes() {
            let security = PipeSecurity::for_current_logon().unwrap();
            assert!(!security.attributes().lpSecurityDescriptor.is_null());
        }
    }
}

#[cfg(windows)]
mod windows_pipe {
    use super::pipe_security::PipeSecurity;
    use super::PipeError;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcessId, WaitForSingleObject, INFINITE,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    struct PipeHandle {
        raw: OwnedHandle,
        closed: AtomicBool,
        start_lock: Mutex<()>,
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

        fn wait_millis(self) -> u32 {
            let Some(deadline) = self.0 else {
                return INFINITE;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            u32::try_from(remaining.as_millis().min(u128::from(u32::MAX - 1)))
                .unwrap_or(u32::MAX - 1)
        }
    }

    fn raw_handle(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    fn pipe_handle(handle: OwnedHandle) -> Arc<PipeHandle> {
        Arc::new(PipeHandle {
            raw: handle,
            closed: AtomicBool::new(false),
            start_lock: Mutex::new(()),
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

    fn own_handle(handle: HANDLE) -> OwnedHandle {
        // SAFETY: each handle returned by the Windows APIs in this module has a
        // single owner, and `OwnedHandle` closes it exactly once on drop.
        unsafe { OwnedHandle::from_raw_handle(handle.0) }
    }

    fn io_error(error: windows::core::Error) -> io::Error {
        let code = error.code().0 as u32 & 0xffff;
        if code == ERROR_OPERATION_ABORTED.0 {
            io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "named pipe operation was cancelled",
            )
        } else {
            io::Error::from_raw_os_error(code as i32)
        }
    }

    fn timeout_error() -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, "named pipe operation timed out")
    }

    fn event_handle() -> io::Result<OwnedHandle> {
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(io_error)?;
        Ok(own_handle(event))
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
                .map_err(io_error)?;
            return Ok(transferred);
        }
        if wait == WAIT_TIMEOUT {
            // Cancellation is asynchronous. Keep the OVERLAPPED and caller's
            // buffer alive until Windows reports completion, even when the
            // operation races with the deadline or cancellation.
            let _ = unsafe { CancelIoEx(raw, Some(operation)) };
            let mut transferred = 0;
            let _ = unsafe { GetOverlappedResult(raw, operation, &mut transferred, true) };
            return Err(timeout_error());
        }

        let wait_error = if wait == WAIT_FAILED {
            io::Error::last_os_error()
        } else {
            io::Error::other("unexpected named pipe wait result")
        };
        let _ = unsafe { CancelIoEx(raw, Some(operation)) };
        let mut transferred = 0;
        let _ = unsafe { GetOverlappedResult(raw, operation, &mut transferred, true) };
        Err(wait_error)
    }

    impl PipeStream {
        /// Returns whether the peer still has this pipe connected.
        pub fn is_connected(&self) -> bool {
            !self.handle.closed.load(Ordering::Acquire)
                && unsafe { PeekNamedPipe(raw_handle(&self.handle.raw), None, 0, None, None, None) }
                    .is_ok()
        }

        pub fn connect(name: &str, timeout: Duration) -> Result<Self, PipeError> {
            let wide = session_scoped_name(name)?;
            let deadline = Instant::now().checked_add(timeout);
            loop {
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
                };
                match handle {
                    Ok(handle) if !handle.is_invalid() => {
                        return Ok(Self {
                            handle: pipe_handle(own_handle(handle)),
                        });
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                            return Err(PipeError::Io(io_error(error)));
                        }
                        let error = io_error(error);
                        let remaining = deadline
                            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                            .unwrap_or(Duration::MAX);
                        let millis = u32::try_from(remaining.as_millis().min(u128::from(u32::MAX)))
                            .unwrap_or(u32::MAX);
                        let waited = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), millis) };
                        if !waited.as_bool() {
                            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                                return Err(PipeError::Io(error));
                            }
                            let remaining = deadline
                                .map(|deadline| {
                                    deadline
                                        .saturating_duration_since(Instant::now())
                                        .min(Duration::from_millis(10))
                                })
                                .unwrap_or(Duration::from_millis(10));
                            if !remaining.is_zero() {
                                std::thread::sleep(remaining);
                            }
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

        pub fn server(name: &str, first_instance: bool) -> Result<Self, PipeError> {
            Self::server_until(name, first_instance, InstantDeadline::indefinite())
        }

        pub fn server_timeout(
            name: &str,
            first_instance: bool,
            timeout: Duration,
        ) -> Result<Self, PipeError> {
            Self::server_until(name, first_instance, InstantDeadline::after(timeout))
        }

        fn server_until(
            name: &str,
            first_instance: bool,
            deadline: InstantDeadline,
        ) -> Result<Self, PipeError> {
            let wide = session_scoped_name(name)?;
            let security = if is_product_pipe(name) {
                Some(PipeSecurity::for_current_logon().map_err(PipeError::Io)?)
            } else {
                None
            };
            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    open_mode,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    super::PIPE_BUFFER_BYTES as u32,
                    super::PIPE_BUFFER_BYTES as u32,
                    0,
                    security
                        .as_ref()
                        .map(|security| security.attributes() as *const _),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(PipeError::Io(io::Error::last_os_error()));
            }
            let handle = pipe_handle(own_handle(handle));
            let event = event_handle().map_err(PipeError::Io)?;
            let mut operation = overlapped(&event);
            match unsafe { ConnectNamedPipe(raw_handle(&handle.raw), Some(&mut operation)) } {
                Ok(()) => {}
                Err(error) if error.code().0 as u32 & 0xffff == ERROR_PIPE_CONNECTED.0 => {}
                Err(error) if error.code().0 as u32 & 0xffff == ERROR_IO_PENDING.0 => {
                    wait_for_io(&handle, &event, &mut operation, deadline)
                        .map_err(PipeError::Io)?;
                }
                Err(error) => return Err(PipeError::Io(io_error(error))),
            }
            Ok(Self { handle })
        }

        pub(super) fn read_until(
            &self,
            buffer: &mut [u8],
            deadline: InstantDeadline,
        ) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            if deadline.expired() {
                return Err(timeout_error());
            }
            let event = event_handle()?;
            let mut operation = overlapped(&event);
            let result = {
                let _guard = operation_start_lock(&self.handle)?;
                unsafe {
                    ReadFile(
                        raw_handle(&self.handle.raw),
                        Some(buffer),
                        None,
                        Some(&mut operation),
                    )
                }
            };
            match result {
                Ok(()) => {}
                Err(error) if error.code().0 as u32 & 0xffff == ERROR_IO_PENDING.0 => {}
                Err(error) => return Err(io_error(error)),
            }
            let transferred = wait_for_io(&self.handle, &event, &mut operation, deadline)?;
            Ok(transferred as usize)
        }

        pub(super) fn write_until(
            &self,
            buffer: &[u8],
            deadline: InstantDeadline,
        ) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            if deadline.expired() {
                return Err(timeout_error());
            }
            let event = event_handle()?;
            let mut operation = overlapped(&event);
            let result = {
                let _guard = operation_start_lock(&self.handle)?;
                unsafe {
                    WriteFile(
                        raw_handle(&self.handle.raw),
                        Some(buffer),
                        None,
                        Some(&mut operation),
                    )
                }
            };
            match result {
                Ok(()) => {}
                Err(error) if error.code().0 as u32 & 0xffff == ERROR_IO_PENDING.0 => {}
                Err(error) => return Err(io_error(error)),
            }
            let transferred = wait_for_io(&self.handle, &event, &mut operation, deadline)?;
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

    impl io::Read for PipeStream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.read_until(buffer, InstantDeadline::indefinite())
        }
    }

    impl io::Write for PipeStream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.write_until(buffer, InstantDeadline::indefinite())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        OsStr::new(value).encode_wide().chain(Some(0)).collect()
    }

    fn is_product_pipe(name: &str) -> bool {
        name == yivacy_ipc::engine::ENGINE_PIPE_NAME || name == yivacy_ipc::UI_PIPE_NAME
    }

    pub(super) fn session_scoped_name(name: &str) -> Result<Vec<u16>, PipeError> {
        if !is_product_pipe(name) {
            return Ok(wide(name));
        }
        let mut session_id = 0;
        // SAFETY: the current process ID is valid and the output pointer is writable.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) }
            .map_err(|error| PipeError::Io(io_error(error)))?;
        Ok(wide(&format!("{name}.session-{session_id}")))
    }

    #[cfg(test)]
    mod session_name_tests {
        use super::session_scoped_name;
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        use windows::Win32::System::Threading::GetCurrentProcessId;

        fn as_string(name: &str) -> String {
            let mut encoded = session_scoped_name(name).unwrap();
            encoded.pop();
            OsString::from_wide(&encoded).to_string_lossy().into_owned()
        }

        #[test]
        fn default_product_pipes_are_named_per_terminal_session() {
            let mut session_id = 0;
            // SAFETY: the current process ID is valid and the output pointer is writable.
            unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id).unwrap() };
            for name in [
                yivacy_ipc::engine::ENGINE_PIPE_NAME,
                yivacy_ipc::UI_PIPE_NAME,
            ] {
                assert_eq!(as_string(name), format!("{name}.session-{session_id}"));
            }
        }

        #[test]
        fn custom_pipe_names_keep_their_existing_endpoint() {
            let name = r"\\.\pipe\YivacyIme.Custom";
            assert_eq!(as_string(name), name);
        }
    }
}

#[cfg(windows)]
mod process_mutex {
    use super::PipeError;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    pub struct ProcessMutex {
        _handle: OwnedHandle,
    }

    impl ProcessMutex {
        pub fn acquire(name: &str) -> Result<Option<Self>, PipeError> {
            let wide: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
            let handle =
                unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr())) }.map_err(|error| {
                    PipeError::Io(std::io::Error::from_raw_os_error(
                        (error.code().0 as u32 & 0xffff) as i32,
                    ))
                })?;
            let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            // SAFETY: CreateMutexW returned a new owned kernel handle. `OwnedHandle`
            // closes it on every path, including the already-exists case below.
            let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            if already_exists {
                return Ok(None);
            }
            Ok(Some(Self { _handle: handle }))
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
}

#[cfg(windows)]
pub use windows_pipe::PipeStream;

#[cfg(not(windows))]
#[derive(Clone)]
pub struct PipeStream;

#[cfg(not(windows))]
impl PipeStream {
    pub fn connect(_name: &str, _timeout: std::time::Duration) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }

    pub fn server(_name: &str, _first_instance: bool) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }

    pub fn server_timeout(
        _name: &str,
        _first_instance: bool,
        _timeout: std::time::Duration,
    ) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }

    pub fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::{read_frame, write_frame, PipeError, MAX_FRAME_BYTES};
    use std::io::{self, Cursor, Read};

    struct DisconnectingReader(Cursor<Vec<u8>>);

    impl Read for DisconnectingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.0.read(buffer)?;
            if read == 0 {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            } else {
                Ok(read)
            }
        }
    }

    #[test]
    fn peer_close_is_eof_only_at_a_complete_frame_boundary() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, b"complete").unwrap();
        for length in 0..bytes.len() {
            let mut reader = DisconnectingReader(Cursor::new(bytes[..length].to_vec()));
            let result = read_frame(&mut reader);
            if length == 0 {
                assert!(result.unwrap().is_none());
            } else {
                assert!(
                    matches!(result, Err(PipeError::InvalidFrame)),
                    "length {length}: {result:?}"
                );
            }
        }
        let mut reader = DisconnectingReader(Cursor::new(bytes));
        assert_eq!(read_frame(&mut reader).unwrap(), Some(b"complete".to_vec()));
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn bounded_frames_round_trip() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, b"hello").unwrap();
        assert_eq!(
            read_frame(&mut Cursor::new(bytes)).unwrap(),
            Some(b"hello".to_vec())
        );
    }

    #[test]
    fn invalid_lengths_are_rejected() {
        assert!(read_frame(&mut Cursor::new(0u32.to_be_bytes())).is_err());
        assert!(read_frame(&mut Cursor::new(
            ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes()
        ))
        .is_err());
        assert!(write_frame(&mut Vec::new(), &[]).is_err());
    }

    #[cfg(windows)]
    mod windows_tests {
        use crate::{
            read_frame, read_frame_after_idle, read_frame_timeout, write_frame_timeout, PipeError,
            PipeStream, MAX_FRAME_BYTES,
        };
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::thread;
        use std::time::{Duration, Instant};

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

        fn pipe_name() -> String {
            format!(
                r"\\.\pipe\YivacyIme.Winpipe.Test.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn pipe_pair() -> (PipeStream, PipeStream) {
            let name = pipe_name();
            let server_name = name.clone();
            let (accepted_tx, accepted_rx) = mpsc::channel();
            let accept = thread::spawn(move || {
                let accepted = PipeStream::server(&server_name, true).unwrap();
                accepted_tx.send(accepted).unwrap();
            });
            let client = PipeStream::connect(&name, Duration::from_secs(3)).unwrap();
            let server = accepted_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            accept.join().unwrap();
            (server, client)
        }

        fn timed_out(result: &Result<impl Sized, PipeError>) -> bool {
            matches!(result, Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut)
        }

        #[test]
        fn named_pipe_reads_fragmented_frames_within_one_budget() {
            let (mut server, mut client) = pipe_pair();
            let reader =
                thread::spawn(move || read_frame_timeout(&mut server, Duration::from_secs(2)));
            let payload = b"a fragmented named-pipe frame";
            let header = (payload.len() as u32).to_be_bytes();
            client.write_all(&header[..2]).unwrap();
            thread::sleep(Duration::from_millis(25));
            client.write_all(&header[2..]).unwrap();
            thread::sleep(Duration::from_millis(25));
            client.write_all(&payload[..7]).unwrap();
            thread::sleep(Duration::from_millis(25));
            client.write_all(&payload[7..]).unwrap();
            assert_eq!(reader.join().unwrap().unwrap(), Some(payload.to_vec()));
        }

        #[test]
        fn read_timeout_covers_the_entire_frame_and_shuts_down_connection() {
            for read in [read_frame_timeout, read_frame_after_idle] {
                let (mut server, mut client) = pipe_pair();
                let (ready_tx, ready_rx) = mpsc::channel();
                let reader = thread::spawn(move || {
                    let started = Instant::now();
                    ready_tx.send(()).unwrap();
                    let result = read(&mut server, Duration::from_millis(180));
                    (server, result, started.elapsed())
                });
                ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                thread::sleep(Duration::from_millis(20));
                let payload = b"trickled";
                let header = (payload.len() as u32).to_be_bytes();
                client.write_all(&header[..2]).unwrap();
                thread::sleep(Duration::from_millis(110));
                client.write_all(&header[2..]).unwrap();
                client.write_all(&payload[..1]).unwrap();
                thread::sleep(Duration::from_millis(110));
                let _ = client.write_all(&payload[1..]);

                let (mut server, result, elapsed) = reader.join().unwrap();
                assert!(timed_out(&result), "expected timeout, got {result:?}");
                assert!(elapsed < Duration::from_secs(1), "elapsed {elapsed:?}");
                let after_shutdown = read_frame(&mut server);
                assert!(matches!(
                    after_shutdown,
                    Err(PipeError::Io(error))
                        if error.kind() == std::io::ErrorKind::ConnectionAborted
                ));
            }
        }

        #[test]
        fn idle_frame_reader_waits_for_a_frame_after_its_frame_budget() {
            let (mut server, mut client) = pipe_pair();
            let (ready_tx, ready_rx) = mpsc::channel();
            let reader = thread::spawn(move || {
                ready_tx.send(()).unwrap();
                read_frame_after_idle(&mut server, Duration::from_millis(120))
            });
            ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            thread::sleep(Duration::from_millis(180));

            write_frame_timeout(&mut client, b"after idle", Duration::from_secs(1)).unwrap();
            assert_eq!(
                reader.join().unwrap().unwrap(),
                Some(b"after idle".to_vec())
            );
        }

        #[test]
        fn named_pipe_disconnect_unblocks_reader() {
            let (mut server, client) = pipe_pair();
            assert!(server.is_connected());
            drop(client);
            let started = Instant::now();
            let result = read_frame_timeout(&mut server, Duration::from_secs(2));
            assert!(started.elapsed() < Duration::from_secs(1));
            assert!(result.unwrap().is_none(), "a peer close is EOF");
            assert!(!server.is_connected());
        }

        #[test]
        fn peek_detects_disconnect_without_consuming_pending_data() {
            let (mut server, mut client) = pipe_pair();
            assert!(server.is_connected());
            write_frame_timeout(&mut client, b"pending frame", Duration::from_secs(1)).unwrap();
            assert!(server.is_connected());
            assert_eq!(
                read_frame_timeout(&mut server, Duration::from_secs(1)).unwrap(),
                Some(b"pending frame".to_vec())
            );
            drop(client);
            assert!(!server.is_connected());
        }

        #[test]
        fn peer_close_ends_a_pending_read_after_a_complete_frame() {
            let (mut server, mut client) = pipe_pair();
            let (received_tx, received_rx) = mpsc::channel();
            let reader = thread::spawn(move || {
                assert_eq!(
                    read_frame(&mut server).unwrap(),
                    Some(b"status reply".to_vec())
                );
                received_tx.send(()).unwrap();
                read_frame_timeout(&mut server, Duration::from_secs(2))
            });
            write_frame_timeout(&mut client, b"status reply", Duration::from_secs(1)).unwrap();
            received_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            drop(client);
            assert!(reader.join().unwrap().unwrap().is_none());
        }

        #[test]
        fn shutdown_cancels_pending_read_and_prevents_new_operations() {
            let (server, _client) = pipe_pair();
            let mut pending_reader = server.clone();
            let (done_tx, done_rx) = mpsc::channel();
            let reader = thread::spawn(move || {
                let result = read_frame(&mut pending_reader);
                done_tx.send(result).unwrap();
            });
            thread::sleep(Duration::from_millis(40));
            server.shutdown();
            assert!(!server.is_connected());
            let result = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(matches!(
                result,
                Err(PipeError::Io(error))
                    if error.kind() == std::io::ErrorKind::ConnectionAborted
            ));
            reader.join().unwrap();

            let mut after_shutdown = server.clone();
            assert!(matches!(
                read_frame(&mut after_shutdown),
                Err(PipeError::Io(error))
                    if error.kind() == std::io::ErrorKind::ConnectionAborted
            ));
        }

        #[test]
        fn server_accept_timeout_cleans_up_first_pipe_instance() {
            let name = pipe_name();
            for _ in 0..2 {
                let started = Instant::now();
                let result = PipeStream::server_timeout(&name, true, Duration::from_millis(80));
                assert!(
                    timed_out(&result),
                    "expected timeout, got {:?}",
                    result.as_ref().err()
                );
                assert!(started.elapsed() < Duration::from_secs(1));
            }
        }

        #[test]
        fn write_timeout_applies_to_full_frame_when_peer_stops_reading() {
            let (_server, mut client) = pipe_pair();
            let payload = vec![0x5a; MAX_FRAME_BYTES];
            let started = Instant::now();
            let mut saw_timeout = false;
            for _ in 0..8 {
                let result = write_frame_timeout(&mut client, &payload, Duration::from_millis(100));
                if timed_out(&result) {
                    saw_timeout = true;
                    break;
                }
                result.unwrap();
            }
            assert!(saw_timeout, "the pipe buffer never applied backpressure");
            assert!(started.elapsed() < Duration::from_secs(3));
        }
    }
}

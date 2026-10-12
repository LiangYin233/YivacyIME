use std::io::{self, Read, Write};

pub const ENGINE_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Engine.v1";
pub const UI_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Ui.v1";
pub const FRAME_HEADER_BYTES: usize = 4;
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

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
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(PipeError::FrameTooLarge);
    }
    let length = u32::try_from(payload.len()).map_err(|_| PipeError::FrameTooLarge)?;
    writer.write_all(&length.to_be_bytes())?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, PipeError> {
    let mut header = [0u8; FRAME_HEADER_BYTES];
    if !read_exact_or_eof(reader, &mut header)? {
        return Ok(None);
    }
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(PipeError::FrameTooLarge);
    }
    let mut payload = vec![0; length];
    if !read_exact_or_eof(reader, &mut payload)? {
        return Err(PipeError::InvalidFrame);
    }
    Ok(Some(payload))
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buffer: &mut [u8]) -> Result<bool, PipeError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(PipeError::InvalidFrame),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(PipeError::Io(error)),
        }
    }
    Ok(true)
}

#[cfg(windows)]
mod windows_pipe {
    use super::PipeError;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE, OPEN_EXISTING,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    #[derive(Clone)]
    pub struct PipeStream {
        handle: Arc<HANDLE>,
    }

    unsafe impl Send for PipeStream {}

    impl PipeStream {
        pub fn connect(name: &str, timeout: Duration) -> Result<Self, PipeError> {
            let wide = wide(name);
            let deadline = Instant::now() + timeout;
            loop {
                let handle = unsafe {
                    CreateFileW(
                        PCWSTR(wide.as_ptr()),
                        FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                        FILE_SHARE_MODE(0),
                        None,
                        OPEN_EXISTING,
                        Default::default(),
                        None,
                    )
                };
                match handle {
                    Ok(handle) if !handle.is_invalid() => {
                        return Ok(Self {
                            handle: Arc::new(handle),
                        });
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if Instant::now() >= deadline {
                            return Err(PipeError::Io(io::Error::from_raw_os_error(
                                error.code().0,
                            )));
                        }
                    }
                }
                let error = io::Error::last_os_error();
                if Instant::now() >= deadline {
                    return Err(PipeError::Io(error));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                let millis = u32::try_from(remaining.as_millis().min(u128::from(u32::MAX)))
                    .unwrap_or(u32::MAX);
                let waited = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), millis) };
                if !waited.as_bool() && Instant::now() >= deadline {
                    return Err(PipeError::Io(io::Error::last_os_error()));
                }
            }
        }

        pub fn duplicate(&self) -> Result<Self, PipeError> {
            let mut target = HANDLE::default();
            unsafe {
                DuplicateHandle(
                    windows::Win32::System::Threading::GetCurrentProcess(),
                    *self.handle,
                    windows::Win32::System::Threading::GetCurrentProcess(),
                    &mut target,
                    0,
                    false,
                    DUPLICATE_SAME_ACCESS,
                )
                .map_err(|error| PipeError::Io(io::Error::from_raw_os_error(error.code().0)))?;
            }
            Ok(Self {
                handle: Arc::new(target),
            })
        }
        pub fn server(name: &str, first_instance: bool) -> Result<Self, PipeError> {
            let wide = wide(name);
            let mut open_mode = FILE_FLAGS_AND_ATTRIBUTES(0x0000_0003);
            if first_instance {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    open_mode,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    super::MAX_FRAME_BYTES as u32 + 4,
                    super::MAX_FRAME_BYTES as u32 + 4,
                    0,
                    None,
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(PipeError::Io(io::Error::last_os_error()));
            }
            if let Err(error) = unsafe { ConnectNamedPipe(handle, None) } {
                if (error.code().0 as u32 & 0xffff) != 535 {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    return Err(PipeError::Io(io::Error::from_raw_os_error(error.code().0)));
                }
            }
            Ok(Self {
                handle: Arc::new(handle),
            })
        }
    }

    impl io::Read for PipeStream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let mut read = 0u32;
            let size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
            let result = unsafe {
                ReadFile(
                    *self.handle,
                    Some(&mut buffer[..size as usize]),
                    Some(&mut read),
                    None,
                )
            };
            match result {
                Ok(()) => Ok(read as usize),
                Err(_) => Err(io::Error::last_os_error()),
            }
        }
    }

    impl io::Write for PipeStream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            let mut written = 0u32;
            let size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
            let result = unsafe {
                WriteFile(
                    *self.handle,
                    Some(&buffer[..size as usize]),
                    Some(&mut written),
                    None,
                )
            };
            match result {
                Ok(()) => Ok(written as usize),
                Err(_) => Err(io::Error::last_os_error()),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for PipeStream {
        fn drop(&mut self) {
            if Arc::strong_count(&self.handle) == 1 {
                unsafe {
                    let _ = CloseHandle(*self.handle);
                }
            }
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        OsStr::new(value).encode_wide().chain(Some(0)).collect()
    }
}

#[cfg(windows)]
mod process_mutex {
    use super::PipeError;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Arc;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows::Win32::System::Threading::CreateMutexW;

    pub struct ProcessMutex {
        handle: Arc<HANDLE>,
    }

    impl ProcessMutex {
        pub fn acquire(name: &str) -> Result<Option<Self>, PipeError> {
            let wide: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
            let handle =
                unsafe { CreateMutexW(None, true, PCWSTR(wide.as_ptr())) }.map_err(|error| {
                    PipeError::Io(std::io::Error::from_raw_os_error(error.code().0))
                })?;
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Ok(None);
            }
            Ok(Some(Self {
                handle: Arc::new(handle),
            }))
        }
    }

    impl Drop for ProcessMutex {
        fn drop(&mut self) {
            if Arc::strong_count(&self.handle) == 1 {
                unsafe {
                    let _ = CloseHandle(*self.handle);
                }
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

    pub fn duplicate(&self) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }
    pub fn server(_name: &str, _first_instance: bool) -> Result<Self, PipeError> {
        Err(PipeError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::{read_frame, write_frame, MAX_FRAME_BYTES};
    use std::io::Cursor;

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
}

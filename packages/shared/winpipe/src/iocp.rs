//! Single-thread IOCP framed named-pipe server for Windows.

use crate::PipeError;
use std::time::Duration;

/// Configuration for [`PipeReactor::run`].
#[derive(Clone, Debug)]
pub struct ReactorConfig {
    pub pipe_name: String,
    pub first_instance: bool,
    pub accept_retry: Duration,
    pub first_frame_timeout: Option<Duration>,
    pub inter_frame_timeout: Option<Duration>,
    pub write_timeout: Duration,
}

#[cfg(windows)]
mod imp {
    use super::{PipeError, ReactorConfig};
    use crate::windows_pipe::{is_product_pipe, pipe_security_for_name, session_scoped_name};
    use crate::{
        frame_length_from_header, own, pipe_io_error, win32_code, FRAME_HEADER_BYTES,
        PIPE_BUFFER_BYTES,
    };
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::io;
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
        PIPE_ACCESS_DUPLEX,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::IO::{
        CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatus, PostQueuedCompletionStatus,
        OVERLAPPED,
    };

    const ACCEPT_KEY: usize = 0;
    const WAKE_KEY: usize = usize::MAX;
    const READ_CHUNK_BYTES: usize = 8 * 1024;
    const MAX_POOLED_OPS: usize = 32;
    /// Maximum unsent bytes retained for one connection before it is closed.
    const MAX_CONNECTION_PENDING_WRITE_BYTES: usize = crate::MAX_FRAME_BYTES * 4;
    /// Maximum time spent draining cancelled overlapped operations during shutdown.
    const IOCP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

    fn next_pending_write_bytes(current: usize, additional: usize) -> Option<usize> {
        current
            .checked_add(additional)
            .filter(|&total| total <= MAX_CONNECTION_PENDING_WRITE_BYTES)
    }

    struct IocpPort {
        handle: Mutex<Option<OwnedHandle>>,
    }

    impl IocpPort {
        fn new(handle: OwnedHandle) -> Arc<Self> {
            Arc::new(Self {
                handle: Mutex::new(Some(handle)),
            })
        }

        fn raw_handle(&self) -> HANDLE {
            let guard = self.handle.lock().expect("iocp handle lock poisoned");
            guard.as_ref().map_or(INVALID_HANDLE_VALUE, |handle| {
                HANDLE(handle.as_raw_handle())
            })
        }

        fn wake(&self) {
            let Ok(guard) = self.handle.lock() else {
                return;
            };
            let Some(handle) = guard.as_ref() else {
                return;
            };
            // SAFETY: `handle` is a valid IOCP handle protected by `self.handle` until shutdown.
            let _ = unsafe {
                PostQueuedCompletionStatus(HANDLE(handle.as_raw_handle()), 0, WAKE_KEY, None)
            };
        }

        fn close(&self) {
            if let Ok(mut guard) = self.handle.lock() {
                guard.take();
            }
        }
    }

    /// Thread-safe handle that wakes the [`PipeReactor`] event loop via `PostQueuedCompletionStatus`.
    #[derive(Clone)]
    pub struct ReactorWaker {
        port: Arc<IocpPort>,
    }

    impl ReactorWaker {
        pub fn wake(&self) {
            self.port.wake();
        }
    }

    #[derive(Clone, Copy)]
    enum OpKind {
        Accept,
        Read(u64),
        Write(u64),
    }

    #[repr(C)]
    struct IoOperation {
        overlapped: OVERLAPPED,
        kind: OpKind,
        buf: Vec<u8>,
        write_len: usize,
        write_offset: usize,
    }

    impl IoOperation {
        fn new(kind: OpKind) -> Box<Self> {
            Box::new(Self {
                overlapped: OVERLAPPED::default(),
                kind,
                buf: Vec::new(),
                write_len: 0,
                write_offset: 0,
            })
        }

        fn advance_write(&mut self, bytes: usize) -> bool {
            let remaining = self.write_len.saturating_sub(self.write_offset);
            if bytes == 0 || bytes > remaining {
                return false;
            }
            self.write_offset += bytes;
            true
        }

        fn write_complete(&self) -> bool {
            self.write_offset == self.write_len
        }
    }

    struct OpPool {
        #[expect(
            clippy::vec_box,
            reason = "IoOperation must remain heap-pinned for Win32 OVERLAPPED"
        )]
        free: Vec<Box<IoOperation>>,
    }

    impl OpPool {
        fn new() -> Self {
            Self {
                free: Vec::with_capacity(MAX_POOLED_OPS),
            }
        }

        fn take(&mut self, kind: OpKind) -> Box<IoOperation> {
            if let Some(mut op) = self.free.pop() {
                op.overlapped = OVERLAPPED::default();
                op.kind = kind;
                op.write_len = 0;
                op.write_offset = 0;
                op
            } else {
                IoOperation::new(kind)
            }
        }

        fn recycle(&mut self, mut op: Box<IoOperation>) {
            if self.free.len() < MAX_POOLED_OPS {
                op.overlapped = OVERLAPPED::default();
                op.write_len = 0;
                op.write_offset = 0;
                if op.buf.capacity() > 64 * 1024 {
                    op.buf = Vec::new();
                } else {
                    op.buf.clear();
                }
                self.free.push(op);
            }
        }
    }

    struct Connection {
        raw: OwnedHandle,
        read_buf: Vec<u8>,
        first_frame: bool,
        read_deadline: Option<Instant>,
        write_pending: Vec<u8>,
        pending_write_bytes: usize,
        write_deadline: Option<Instant>,
        read_in_flight: bool,
        write_in_flight: bool,
        close_after_write: bool,
        closing: bool,
    }

    impl Connection {
        fn handle(&self) -> HANDLE {
            HANDLE(self.raw.as_raw_handle())
        }
    }

    struct PendingAccept {
        raw: OwnedHandle,
    }

    struct ReactorCore {
        config: ReactorConfig,
        wide_name: std::borrow::Cow<'static, [u16]>,
        port: Arc<IocpPort>,
        port_raw: HANDLE,
        ops: OpPool,
        in_flight_ops: HashSet<*mut OVERLAPPED>,
        next_connection: u64,
        first_instance_pending: bool,
        pending_accept: Option<PendingAccept>,
        accept_retry_at: Option<Instant>,
        connections: HashMap<u64, Connection>,
        draining: HashMap<u64, Connection>,
        pending_disconnects: VecDeque<u64>,
        stopping: bool,
        shutdown_target: Option<(u64, Instant)>,
    }

    /// Control surface passed to [`ReactorHandler`] callbacks.
    pub struct ReactorControl<'a> {
        core: &'a mut ReactorCore,
    }

    impl ReactorControl<'_> {
        pub fn waker(&self) -> ReactorWaker {
            ReactorWaker {
                port: Arc::clone(&self.core.port),
            }
        }

        /// Queues an already-framed message onto `connection` and starts an
        /// overlapped write if idle. Returns `false` if the connection is closed.
        pub fn send(&mut self, connection: u64, framed_bytes: &[u8]) -> bool {
            let Some(conn) = self.core.connections.get_mut(&connection) else {
                return false;
            };
            if conn.closing {
                return false;
            }
            let Some(total) =
                next_pending_write_bytes(conn.pending_write_bytes, framed_bytes.len())
            else {
                self.core.begin_close(connection);
                return false;
            };
            conn.write_pending.extend_from_slice(framed_bytes);
            conn.pending_write_bytes = total;
            if !conn.write_in_flight {
                self.core.start_write(connection);
            }
            true
        }

        /// Marks `connection` for immediate cancellation and teardown.
        pub fn close(&mut self, connection: u64) {
            self.core.begin_close(connection);
        }

        /// Closes `connection` as soon as its queued writes finish, or at once if idle.
        pub fn close_after_write(&mut self, connection: u64) {
            let Some(conn) = self.core.connections.get_mut(&connection) else {
                return;
            };
            if conn.closing {
                return;
            }
            if conn.write_in_flight || !conn.write_pending.is_empty() {
                conn.close_after_write = true;
            } else {
                self.core.begin_close(connection);
            }
        }

        /// Stops accepting new connections, closes idle connections, flushes queued
        /// writes on remaining connections, and exits [`PipeReactor::run`] once
        /// `connection` and any flushing peers finish or `timeout` expires.
        pub fn shutdown_after_flush(&mut self, connection: u64, timeout: Duration) {
            self.core.stopping = true;
            self.core.accept_retry_at = None;
            self.core.cancel_pending_accept();
            let others: Vec<u64> = self
                .core
                .connections
                .keys()
                .copied()
                .filter(|&id| id != connection)
                .collect();
            for other in others {
                let flushing = self.core.connections.get_mut(&other).is_some_and(|conn| {
                    if conn.write_in_flight || !conn.write_pending.is_empty() {
                        conn.close_after_write = true;
                        true
                    } else {
                        false
                    }
                });
                if !flushing {
                    self.core.begin_close(other);
                }
            }
            let deadline = Instant::now() + timeout;
            if let Some(conn) = self.core.connections.get_mut(&connection) {
                if conn.write_in_flight || !conn.write_pending.is_empty() {
                    conn.close_after_write = true;
                    self.core.shutdown_target = Some((connection, deadline));
                    return;
                }
            }
            self.core.shutdown_target = Some((connection, deadline));
            self.core.begin_close(connection);
        }
    }

    /// Application callbacks driven on the [`PipeReactor`] thread.
    pub trait ReactorHandler {
        fn on_connect(
            &mut self,
            connection: u64,
            client_pid: u32,
            control: &mut ReactorControl<'_>,
        );
        fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>);
        fn on_disconnect(&mut self, connection: u64, control: &mut ReactorControl<'_>);
        fn on_wake(&mut self, control: &mut ReactorControl<'_>);
        fn on_accept_error(&mut self, error: &PipeError);
    }

    /// Single-thread IOCP reactor for framed Windows Named Pipes.
    pub struct PipeReactor;

    impl PipeReactor {
        pub fn run(
            config: ReactorConfig,
            mut handler: impl ReactorHandler,
        ) -> Result<(), PipeError> {
            let wide_name = session_scoped_name(&config.pipe_name)?;
            // Prime security cache on product pipes before entering the accept loop.
            if is_product_pipe(&config.pipe_name) {
                let _ = pipe_security_for_name(&config.pipe_name).map_err(PipeError::Io)?;
            }
            // SAFETY: creating a new standalone IOCP handle with valid parameters.
            let raw_port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1) }
                .map_err(|error| PipeError::Io(pipe_io_error(error)))?;
            let port = IocpPort::new(own(raw_port));
            let port_raw = port.raw_handle();

            let mut core = ReactorCore {
                first_instance_pending: config.first_instance,
                config,
                wide_name,
                port,
                port_raw,
                ops: OpPool::new(),
                in_flight_ops: HashSet::new(),
                next_connection: 1,
                pending_accept: None,
                accept_retry_at: None,
                connections: HashMap::new(),
                draining: HashMap::new(),
                pending_disconnects: VecDeque::new(),
                stopping: false,
                shutdown_target: None,
            };

            core.ensure_accepting(&mut handler);

            while !core.should_exit() {
                core.process_timeouts(&mut handler);
                if core.should_exit() {
                    break;
                }
                if !core.stopping && core.pending_accept.is_none() {
                    if let Some(retry_at) = core.accept_retry_at {
                        if Instant::now() >= retry_at {
                            core.accept_retry_at = None;
                            core.ensure_accepting(&mut handler);
                        }
                    }
                }
                if core.should_exit() {
                    break;
                }

                let wait_ms = core.next_wait_millis();
                let mut bytes = 0u32;
                let mut key = 0usize;
                let mut overlapped_ptr: *mut OVERLAPPED = std::ptr::null_mut();
                // SAFETY: `core.port_raw` is valid until `drain_before_exit` closes `core.port`.
                let status = unsafe {
                    GetQueuedCompletionStatus(
                        core.port_raw,
                        &mut bytes,
                        &mut key,
                        &mut overlapped_ptr,
                        wait_ms,
                    )
                };

                if overlapped_ptr.is_null() {
                    match status {
                        Ok(()) => {
                            if key == WAKE_KEY {
                                {
                                    let mut control = ReactorControl { core: &mut core };
                                    handler.on_wake(&mut control);
                                }
                                core.flush_disconnects(&mut handler);
                            }
                        }
                        Err(error) if win32_code(&error) == WAIT_TIMEOUT.0 => {}
                        Err(error) => {
                            core.drain_before_exit();
                            return Err(PipeError::Io(pipe_io_error(error)));
                        }
                    }
                    continue;
                }

                core.complete_in_flight(overlapped_ptr);
                // SAFETY: `IoOperation` has `#[repr(C)]` with `overlapped` at offset 0 and was
                // boxed before being submitted to Win32 overlapped I/O.
                let op = unsafe { Box::from_raw(overlapped_ptr.cast::<IoOperation>()) };
                core.handle_completion(op, bytes as usize, status, &mut handler);
            }

            core.drain_before_exit();
            Ok(())
        }
    }

    impl ReactorCore {
        fn register_in_flight(&mut self, op_ptr: *mut IoOperation) {
            let inserted = self.in_flight_ops.insert(op_ptr.cast::<OVERLAPPED>());
            debug_assert!(inserted, "overlapped operation submitted twice");
        }

        fn complete_in_flight(&mut self, overlapped_ptr: *mut OVERLAPPED) {
            let removed = self.in_flight_ops.remove(&overlapped_ptr);
            debug_assert!(
                removed,
                "completion received for unknown overlapped operation"
            );
        }

        fn should_exit(&self) -> bool {
            if !self.stopping {
                return false;
            }
            if let Some((_, deadline)) = self.shutdown_target {
                if Instant::now() >= deadline {
                    return true;
                }
                if self
                    .connections
                    .values()
                    .any(|conn| conn.write_in_flight || !conn.write_pending.is_empty())
                {
                    return false;
                }
                return true;
            }
            self.connections.is_empty() && self.draining.is_empty() && self.in_flight_ops.is_empty()
        }

        fn next_wait_millis(&self) -> u32 {
            let now = Instant::now();
            let mut earliest: Option<Instant> = self.accept_retry_at;
            if let Some((_, deadline)) = self.shutdown_target {
                earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
            }
            for conn in self.connections.values() {
                if let Some(deadline) = conn.read_deadline {
                    earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
                }
                if let Some(deadline) = conn.write_deadline {
                    earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
                }
            }
            match earliest {
                None => windows::Win32::System::Threading::INFINITE,
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(now);
                    let millis = remaining.as_nanos().div_ceil(1_000_000);
                    u32::try_from(millis.min(u128::from(u32::MAX - 1))).unwrap_or(u32::MAX - 1)
                }
            }
        }

        fn process_timeouts(&mut self, handler: &mut impl ReactorHandler) {
            let now = Instant::now();
            let expired: Vec<u64> = self
                .connections
                .iter()
                .filter_map(|(&id, conn)| {
                    let read_expired = conn.read_deadline.is_some_and(|deadline| now >= deadline);
                    let write_expired = conn.write_deadline.is_some_and(|deadline| now >= deadline);
                    (read_expired || write_expired).then_some(id)
                })
                .collect();
            for id in expired {
                self.begin_close(id);
            }
            self.flush_disconnects(handler);
        }

        fn ensure_accepting(&mut self, handler: &mut impl ReactorHandler) {
            while !self.stopping && self.pending_accept.is_none() && self.accept_retry_at.is_none()
            {
                let security = match pipe_security_for_name(&self.config.pipe_name) {
                    Ok(security) => security,
                    Err(error) => {
                        handler.on_accept_error(&PipeError::Io(error));
                        self.accept_retry_at = Some(Instant::now() + self.config.accept_retry);
                        return;
                    }
                };
                let pipe_mode =
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
                let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
                if self.first_instance_pending {
                    open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
                }
                // SAFETY: `wide_name` is NUL-terminated and `security` (if any) outlives the call.
                let raw_pipe = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(self.wide_name.as_ptr()),
                        open_mode,
                        pipe_mode,
                        PIPE_UNLIMITED_INSTANCES,
                        PIPE_BUFFER_BYTES as u32,
                        PIPE_BUFFER_BYTES as u32,
                        0,
                        security.map(|sec| sec.attributes() as *const _),
                    )
                };
                if raw_pipe == INVALID_HANDLE_VALUE {
                    handler.on_accept_error(&PipeError::Io(io::Error::last_os_error()));
                    self.accept_retry_at = Some(Instant::now() + self.config.accept_retry);
                    return;
                }
                self.first_instance_pending = false;
                let owned_pipe = own(raw_pipe);
                // SAFETY: `owned_pipe` and `self.port_raw` are valid open handles.
                if let Err(error) = unsafe {
                    CreateIoCompletionPort(
                        HANDLE(owned_pipe.as_raw_handle()),
                        Some(self.port_raw),
                        ACCEPT_KEY,
                        0,
                    )
                } {
                    handler.on_accept_error(&PipeError::Io(pipe_io_error(error)));
                    self.accept_retry_at = Some(Instant::now() + self.config.accept_retry);
                    return;
                }

                let mut op = self.ops.take(OpKind::Accept);
                let op_ptr = Box::into_raw(op);
                // SAFETY: `owned_pipe` is an overlapped named pipe handle and `op_ptr` remains
                // pinned on the heap until its completion or synchronous reclaim.
                let connect_result = unsafe {
                    ConnectNamedPipe(
                        HANDLE(owned_pipe.as_raw_handle()),
                        Some(&mut (*op_ptr).overlapped),
                    )
                };
                match connect_result {
                    Err(error) if win32_code(&error) == ERROR_IO_PENDING.0 => {
                        self.register_in_flight(op_ptr.cast::<IoOperation>());
                        self.pending_accept = Some(PendingAccept { raw: owned_pipe });
                    }
                    Err(error) if win32_code(&error) != ERROR_PIPE_CONNECTED.0 => {
                        // SAFETY: non-pending error does not queue an IOCP packet.
                        op = unsafe { Box::from_raw(op_ptr) };
                        self.ops.recycle(op);
                        handler.on_accept_error(&PipeError::Io(pipe_io_error(error)));
                        self.accept_retry_at = Some(Instant::now() + self.config.accept_retry);
                        return;
                    }
                    Ok(()) | Err(_) => {
                        // SAFETY: synchronous completion or ERROR_PIPE_CONNECTED does not queue an IOCP packet.
                        op = unsafe { Box::from_raw(op_ptr) };
                        self.ops.recycle(op);
                        self.accept_connection(owned_pipe, handler);
                    }
                }
            }
        }

        fn accept_connection(&mut self, raw: OwnedHandle, handler: &mut impl ReactorHandler) {
            let mut client_pid = 0u32;
            // SAFETY: `raw` is a connected server pipe handle and `client_pid` is writable.
            if let Err(error) =
                unsafe { GetNamedPipeClientProcessId(HANDLE(raw.as_raw_handle()), &mut client_pid) }
            {
                handler.on_accept_error(&PipeError::Io(pipe_io_error(error)));
                return;
            }
            let connection_id = self.next_connection;
            self.next_connection = self.next_connection.wrapping_add(1).max(1);
            let read_deadline = self
                .config
                .first_frame_timeout
                .map(|timeout| Instant::now() + timeout);
            self.connections.insert(
                connection_id,
                Connection {
                    raw,
                    read_buf: Vec::new(),
                    first_frame: true,
                    read_deadline,
                    write_pending: Vec::new(),
                    pending_write_bytes: 0,
                    write_deadline: None,
                    read_in_flight: false,
                    write_in_flight: false,
                    close_after_write: false,
                    closing: false,
                },
            );
            {
                let mut control = ReactorControl { core: self };
                handler.on_connect(connection_id, client_pid, &mut control);
            }
            if self
                .connections
                .get(&connection_id)
                .is_some_and(|conn| !conn.closing)
            {
                self.start_read(connection_id);
            }
            self.flush_disconnects(handler);
        }

        fn start_read(&mut self, connection_id: u64) {
            let Some(handle) = self
                .connections
                .get(&connection_id)
                .and_then(|conn| (!conn.closing && !conn.read_in_flight).then(|| conn.handle()))
            else {
                return;
            };
            let mut op = self.ops.take(OpKind::Read(connection_id));
            op.buf.resize(READ_CHUNK_BYTES, 0);
            let buf_ptr = op.buf.as_mut_ptr();
            let buf_len = op.buf.len();
            let op_ptr = Box::into_raw(op);
            // SAFETY: `handle` is bound to our IOCP and `op_ptr` + `op_ptr.buf` remain valid
            // until the IOCP completion arrives.
            let result = unsafe {
                let slice = std::slice::from_raw_parts_mut(buf_ptr, buf_len);
                ReadFile(handle, Some(slice), None, Some(&mut (*op_ptr).overlapped))
            };
            match result {
                Err(error) if win32_code(&error) != ERROR_IO_PENDING.0 => {
                    // SAFETY: failure other than ERROR_IO_PENDING does not queue an IOCP packet.
                    let op = unsafe { Box::from_raw(op_ptr) };
                    self.ops.recycle(op);
                    self.begin_close(connection_id);
                }
                Ok(()) | Err(_) => {
                    self.register_in_flight(op_ptr);
                    if let Some(conn) = self.connections.get_mut(&connection_id) {
                        conn.read_in_flight = true;
                    }
                }
            }
        }

        fn start_write(&mut self, connection_id: u64) {
            let should_start = self.connections.get(&connection_id).is_some_and(|conn| {
                !conn.closing && !conn.write_in_flight && !conn.write_pending.is_empty()
            });
            if !should_start {
                return;
            }
            let mut op = self.ops.take(OpKind::Write(connection_id));
            {
                let conn = self
                    .connections
                    .get_mut(&connection_id)
                    .expect("connection remains present while starting a write");
                std::mem::swap(&mut conn.write_pending, &mut op.buf);
                op.write_len = op.buf.len();
                op.write_offset = 0;
            }
            self.submit_write(connection_id, op);
        }

        fn submit_write(&mut self, connection_id: u64, op: Box<IoOperation>) {
            let Some(handle) = self
                .connections
                .get(&connection_id)
                .and_then(|conn| (!conn.closing).then(|| conn.handle()))
            else {
                self.ops.recycle(op);
                return;
            };
            debug_assert!(op.write_offset < op.write_len);
            debug_assert!(op.write_len <= op.buf.len());
            let write_offset = op.write_offset;
            let write_len = op.write_len;
            let op_ptr = Box::into_raw(op);
            // SAFETY: `handle` is bound to our IOCP. The boxed operation and its buffer remain
            // pinned until its completion packet is consumed or all owning handles are closed.
            let result = unsafe {
                let op_ref = &mut *op_ptr;
                let slice = &op_ref.buf[write_offset..write_len];
                WriteFile(handle, Some(slice), None, Some(&mut op_ref.overlapped))
            };
            match result {
                Err(error) if win32_code(&error) != ERROR_IO_PENDING.0 => {
                    // SAFETY: non-pending error does not queue an IOCP packet.
                    let op = unsafe { Box::from_raw(op_ptr) };
                    self.ops.recycle(op);
                    self.begin_close(connection_id);
                }
                Ok(()) | Err(_) => {
                    self.register_in_flight(op_ptr);
                    if let Some(conn) = self.connections.get_mut(&connection_id) {
                        conn.write_in_flight = true;
                        conn.write_deadline = Some(Instant::now() + self.config.write_timeout);
                    }
                }
            }
        }

        fn handle_completion(
            &mut self,
            mut op: Box<IoOperation>,
            bytes: usize,
            status: windows::core::Result<()>,
            handler: &mut impl ReactorHandler,
        ) {
            match op.kind {
                OpKind::Accept => {
                    let pending = self.pending_accept.take();
                    self.ops.recycle(op);
                    if let Some(pending) = pending {
                        match status {
                            Ok(()) if !self.stopping => {
                                self.accept_connection(pending.raw, handler);
                            }
                            Ok(()) => {}
                            Err(error) if win32_code(&error) == ERROR_OPERATION_ABORTED.0 => {}
                            Err(error) => {
                                handler.on_accept_error(&PipeError::Io(pipe_io_error(error)));
                                self.accept_retry_at =
                                    Some(Instant::now() + self.config.accept_retry);
                            }
                        }
                    }
                    self.ensure_accepting(handler);
                }
                OpKind::Read(connection_id) => {
                    if let Some(conn) = self.draining.get_mut(&connection_id) {
                        conn.read_in_flight = false;
                        self.ops.recycle(op);
                        self.reap_draining(connection_id);
                        return;
                    }
                    let Some(conn) = self.connections.get_mut(&connection_id) else {
                        self.ops.recycle(op);
                        return;
                    };
                    conn.read_in_flight = false;
                    let ok = status.is_ok() && bytes > 0;
                    if !ok {
                        self.ops.recycle(op);
                        self.begin_close(connection_id);
                        self.flush_disconnects(handler);
                        return;
                    }
                    self.consume_read_bytes(connection_id, &op.buf[..bytes], handler);
                    self.ops.recycle(op);
                    if self
                        .connections
                        .get(&connection_id)
                        .is_some_and(|conn| !conn.closing)
                    {
                        self.start_read(connection_id);
                    }
                    self.flush_disconnects(handler);
                }
                OpKind::Write(connection_id) => {
                    if let Some(conn) = self.draining.get_mut(&connection_id) {
                        conn.write_in_flight = false;
                        self.ops.recycle(op);
                        self.reap_draining(connection_id);
                        return;
                    }
                    let Some(conn) = self.connections.get_mut(&connection_id) else {
                        self.ops.recycle(op);
                        return;
                    };
                    conn.write_in_flight = false;
                    conn.write_deadline = None;
                    if status.is_err() || !op.advance_write(bytes) {
                        self.ops.recycle(op);
                        self.begin_close(connection_id);
                        self.flush_disconnects(handler);
                        return;
                    }
                    debug_assert!(conn.pending_write_bytes >= bytes);
                    conn.pending_write_bytes -= bytes;
                    let complete = op.write_complete();
                    let continue_write = !complete && !conn.closing;
                    let start_next = complete && !conn.write_pending.is_empty() && !conn.closing;
                    let close_after_write =
                        complete && conn.close_after_write && conn.write_pending.is_empty();
                    if continue_write {
                        self.submit_write(connection_id, op);
                    } else {
                        self.ops.recycle(op);
                        if !complete {
                            self.begin_close(connection_id);
                        } else if start_next {
                            self.start_write(connection_id);
                        } else if close_after_write {
                            self.begin_close(connection_id);
                        }
                    }
                    self.flush_disconnects(handler);
                }
            }
        }

        fn consume_read_bytes(
            &mut self,
            connection_id: u64,
            chunk: &[u8],
            handler: &mut impl ReactorHandler,
        ) {
            let mut buffered = {
                let Some(conn) = self.connections.get_mut(&connection_id) else {
                    return;
                };
                if conn.read_buf.is_empty() {
                    None
                } else {
                    conn.read_buf.extend_from_slice(chunk);
                    Some(std::mem::take(&mut conn.read_buf))
                }
            };

            let data: &[u8] = match buffered.as_deref() {
                Some(buf) => buf,
                None => chunk,
            };
            let mut pos = 0usize;
            while data.len() - pos >= FRAME_HEADER_BYTES {
                let header: [u8; FRAME_HEADER_BYTES] = data[pos..pos + FRAME_HEADER_BYTES]
                    .try_into()
                    .expect("4-byte frame header");
                let Ok(frame_len) = frame_length_from_header(header) else {
                    self.begin_close(connection_id);
                    return;
                };
                if data.len() - pos - FRAME_HEADER_BYTES < frame_len {
                    break;
                }
                let frame_start = pos + FRAME_HEADER_BYTES;
                let frame_end = frame_start + frame_len;
                pos = frame_end;
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.first_frame = false;
                }
                {
                    let mut control = ReactorControl { core: self };
                    handler.on_frame(connection_id, &data[frame_start..frame_end], &mut control);
                }
                if self
                    .connections
                    .get(&connection_id)
                    .is_none_or(|conn| conn.closing)
                {
                    return;
                }
            }

            let Some(conn) = self.connections.get_mut(&connection_id) else {
                return;
            };
            let remaining = data.len() - pos;
            if let Some(mut buf) = buffered.take() {
                if remaining > 0 {
                    buf.copy_within(pos.., 0);
                    buf.truncate(remaining);
                    conn.read_buf = buf;
                }
            } else if remaining > 0 {
                conn.read_buf.extend_from_slice(&chunk[pos..]);
            }

            if conn.first_frame {
                // Keep the initial first-frame deadline until frame 1 completes.
            } else if conn.read_buf.is_empty() {
                conn.read_deadline = None;
            } else {
                conn.read_deadline = self
                    .config
                    .inter_frame_timeout
                    .map(|timeout| Instant::now() + timeout);
            }
        }

        fn begin_close(&mut self, connection_id: u64) {
            if let Some(mut conn) = self.connections.remove(&connection_id) {
                conn.closing = true;
                conn.read_deadline = None;
                conn.write_deadline = None;
                // SAFETY: `conn.handle()` is a valid pipe handle owned by `conn`.
                let _ = unsafe { CancelIoEx(conn.handle(), None) };
                if conn.read_in_flight || conn.write_in_flight {
                    self.draining.insert(connection_id, conn);
                }
                self.pending_disconnects.push_back(connection_id);
            }
        }

        fn flush_disconnects(&mut self, handler: &mut impl ReactorHandler) {
            while let Some(connection_id) = self.pending_disconnects.pop_front() {
                let mut control = ReactorControl { core: self };
                handler.on_disconnect(connection_id, &mut control);
            }
        }

        fn reap_draining(&mut self, connection_id: u64) {
            if let Some(conn) = self.draining.get(&connection_id) {
                if !conn.read_in_flight && !conn.write_in_flight {
                    self.draining.remove(&connection_id);
                }
            }
        }

        fn cancel_pending_accept(&mut self) {
            if let Some(pending) = &self.pending_accept {
                // SAFETY: `pending.raw` is an open pipe handle with an outstanding overlapped ConnectNamedPipe.
                let _ = unsafe { CancelIoEx(HANDLE(pending.raw.as_raw_handle()), None) };
            }
        }

        fn drain_before_exit(&mut self) {
            self.stopping = true;
            self.cancel_pending_accept();
            let active: Vec<u64> = self.connections.keys().copied().collect();
            for id in active {
                self.begin_close(id);
            }
            self.pending_disconnects.clear();
            let deadline = Instant::now() + IOCP_DRAIN_TIMEOUT;
            while !self.in_flight_ops.is_empty() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let mut bytes = 0u32;
                let mut key = 0usize;
                let mut overlapped_ptr: *mut OVERLAPPED = std::ptr::null_mut();
                let wait_ms = remaining
                    .as_millis()
                    .min(u128::from(u32::MAX - 1))
                    .try_into()
                    .unwrap_or(u32::MAX - 1);
                // SAFETY: `self.port_raw` remains open until `self.port.close()` below.
                let _status = unsafe {
                    GetQueuedCompletionStatus(
                        self.port_raw,
                        &mut bytes,
                        &mut key,
                        &mut overlapped_ptr,
                        wait_ms,
                    )
                };
                if overlapped_ptr.is_null() {
                    // A null-overlapped error identifies no operation. Keep polling until the
                    // deadline so every submitted operation is either completed or reclaimed
                    // after its owning handle and the completion port are closed below.
                    continue;
                }
                self.complete_in_flight(overlapped_ptr);
                // SAFETY: `op` was boxed before being queued to Win32 overlapped I/O, and this
                // completion packet is the unique owner handoff back to the reactor.
                let op = unsafe { Box::from_raw(overlapped_ptr.cast::<IoOperation>()) };
                match op.kind {
                    OpKind::Accept => {
                        self.pending_accept.take();
                    }
                    OpKind::Read(id) => {
                        if let Some(conn) = self.draining.get_mut(&id) {
                            conn.read_in_flight = false;
                            self.reap_draining(id);
                        }
                    }
                    OpKind::Write(id) => {
                        if let Some(conn) = self.draining.get_mut(&id) {
                            conn.write_in_flight = false;
                            self.reap_draining(id);
                        }
                    }
                }
                self.ops.recycle(op);
            }

            let active_ops = std::mem::take(&mut self.in_flight_ops);
            self.pending_accept.take();
            self.connections.clear();
            self.draining.clear();
            self.port.close();
            for overlapped_ptr in active_ops {
                // SAFETY: every outstanding operation's owning pipe handle has been dropped and
                // the IOCP handle is closed, so Windows cannot access these OVERLAPPED records.
                // Each pointer was inserted exactly once when its operation was submitted and
                // was not removed by a completion packet during the bounded drain.
                let op = unsafe { Box::from_raw(overlapped_ptr.cast::<IoOperation>()) };
                self.ops.recycle(op);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        include!("tests.rs");
        yivacy_tests!(iocp);
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{PipeError, ReactorConfig};

    #[derive(Clone)]
    pub struct ReactorWaker;

    impl ReactorWaker {
        pub fn wake(&self) {}
    }

    pub struct ReactorControl<'a> {
        _marker: std::marker::PhantomData<&'a mut ()>,
    }

    impl ReactorControl<'_> {
        pub fn waker(&self) -> ReactorWaker {
            ReactorWaker
        }

        pub fn send(&mut self, _connection: u64, _framed_bytes: &[u8]) -> bool {
            false
        }

        pub fn close(&mut self, _connection: u64) {}

        pub fn close_after_write(&mut self, _connection: u64) {}

        pub fn shutdown_after_flush(&mut self, _connection: u64, _timeout: std::time::Duration) {}
    }

    pub trait ReactorHandler {
        fn on_connect(
            &mut self,
            connection: u64,
            client_pid: u32,
            control: &mut ReactorControl<'_>,
        );
        fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>);
        fn on_disconnect(&mut self, connection: u64, control: &mut ReactorControl<'_>);
        fn on_wake(&mut self, control: &mut ReactorControl<'_>);
        fn on_accept_error(&mut self, error: &PipeError);
    }

    pub struct PipeReactor;

    impl PipeReactor {
        pub fn run(_config: ReactorConfig, _handler: impl ReactorHandler) -> Result<(), PipeError> {
            Err(PipeError::Unsupported)
        }
    }
}

pub use imp::{PipeReactor, ReactorControl, ReactorHandler, ReactorWaker};

impl<T: ReactorHandler + ?Sized> ReactorHandler for &mut T {
    fn on_connect(&mut self, connection: u64, client_pid: u32, control: &mut ReactorControl<'_>) {
        (**self).on_connect(connection, client_pid, control);
    }

    fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
        (**self).on_frame(connection, frame, control);
    }

    fn on_disconnect(&mut self, connection: u64, control: &mut ReactorControl<'_>) {
        (**self).on_disconnect(connection, control);
    }

    fn on_wake(&mut self, control: &mut ReactorControl<'_>) {
        (**self).on_wake(control);
    }

    fn on_accept_error(&mut self, error: &PipeError) {
        (**self).on_accept_error(error);
    }
}

macro_rules! yivacy_tests {
    (lib) => {
        use super::*;

        #[cfg(windows)]
        fn unique_name(prefix: &str) -> String {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            format!(
                "{prefix}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
        }

        #[cfg(windows)]
        fn frame_bytes(payload: &[u8]) -> Vec<u8> {
            let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
            frame.extend_from_slice(payload);
            frame
        }

        #[test]
        fn framing_round_trips_and_rejects_oversized_or_torn_frames() {
            use std::io::Read;
            let wire = b"\x00\x00\x00\x05hello";
            validate_frame(wire).unwrap();
            let mut out = Vec::new();
            let mut input = wire.as_slice();
            assert!(read_frame_with(|buf| input.read(&mut buf[..1]), &mut out).unwrap());
            assert_eq!(out, b"hello");
            assert!(!read_frame_with(|buf| input.read(buf), &mut out).unwrap());

            for end in 1..wire.len() {
                let mut partial = &wire[..end];
                assert!(matches!(validate_frame(partial), Err(PipeError::InvalidFrame)));
                assert!(matches!(
                    read_frame_with(|buf| partial.read(buf), &mut out),
                    Err(PipeError::InvalidFrame)
                ));
            }
            for length in [0, MAX_FRAME_BYTES as u32 + 1] {
                let header = length.to_be_bytes();
                let mut input = header.as_slice();
                assert!(matches!(validate_frame(input), Err(PipeError::FrameTooLarge)));
                assert!(matches!(
                    read_frame_with(|buf| input.read(buf), &mut out),
                    Err(PipeError::FrameTooLarge)
                ));
            }
        }

        #[cfg(windows)]
        #[test]
        fn named_pipe_first_instance_timeouts_shutdown_security_and_mutex_work() {
            use crate::pipe_security::PipeSecurity;
            use crate::windows_pipe::session_scoped_name;
            // Security descriptors build cleanly with valid non-null descriptor pointers and are cached.
            let logon_sec = PipeSecurity::for_current_logon().unwrap();
            let logon_sec_2 = PipeSecurity::for_current_logon().unwrap();
            assert!(!logon_sec.attributes().lpSecurityDescriptor.is_null());
            assert!(std::ptr::eq(logon_sec, logon_sec_2));

            let name_a = session_scoped_name(yivacy_ipc::engine::ENGINE_PIPE_NAME).unwrap();
            let name_b = session_scoped_name(yivacy_ipc::engine::ENGINE_PIPE_NAME).unwrap();
            assert!(std::ptr::eq(name_a.as_ptr(), name_b.as_ptr()));

            // ProcessMutex enforces singleton ownership and releases on Drop.
            let mutex_name = unique_name("Local\\YivacyIME-TestMutex");
            assert!(!ProcessMutex::exists(&mutex_name));
            let guard = ProcessMutex::acquire(&mutex_name).unwrap().unwrap();
            assert!(ProcessMutex::exists(&mutex_name));
            assert!(ProcessMutex::acquire(&mutex_name).unwrap().is_none());
            drop(guard);
            assert!(!ProcessMutex::exists(&mutex_name));
            assert!(ProcessMutex::acquire(&mutex_name).unwrap().is_some());

            // Overlapped named pipe exchange, exclusivity, timeout, PID check, and shutdown.
            let pipe_name = unique_name(r"\\.\pipe\YivacyIme.Test.Core");
            let server_ready = std::sync::Arc::new(std::sync::Barrier::new(2));
            let server_ready_bg = std::sync::Arc::clone(&server_ready);
            let pipe_srv = pipe_name.clone();
            let handle = std::thread::spawn(move || {
                let mut srv = PipeStream::server_timeout(&pipe_srv, true, Duration::from_secs(2)).unwrap();
                // Duplicate first_instance server on the same name is rejected.
                assert!(PipeStream::server_timeout(&pipe_srv, true, Duration::from_millis(50)).is_err());
                server_ready_bg.wait();

                let req = read_frame_timeout(&mut srv, Duration::from_secs(2)).unwrap().unwrap();
                assert_eq!(req, b"ping");
                write_preframed_timeout(&mut srv, &frame_bytes(b"pong"), Duration::from_secs(2)).unwrap();

                assert!(srv.is_connected());
                assert_eq!(srv.client_process_id().unwrap(), std::process::id());
            });

            let mut client = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
            server_ready.wait();
            assert_eq!(client.server_process_id().unwrap(), std::process::id());

            write_preframed_timeout(&mut client, &frame_bytes(b"ping"), Duration::from_secs(2)).unwrap();
            let resp = read_frame_timeout(&mut client, Duration::from_secs(2)).unwrap().unwrap();
            assert_eq!(resp, b"pong");
            handle.join().unwrap();

            // Server closing its handle causes client read to observe clean EOF / broken pipe.
            let closed = read_frame_timeout(&mut client, Duration::from_secs(1));
            assert!(matches!(closed, Ok(None) | Err(PipeError::Io(_))));

            // Calling read_frame_timeout when no data arrives times out and shuts down the stream;
            // explicit shutdown() also aborts subsequent reads cleanly.
            let cancel_pipe = unique_name(r"\\.\pipe\YivacyIme.Test.Shutdown");
            let cli = std::thread::spawn({
                let cancel_pipe = cancel_pipe.clone();
                move || PipeStream::connect(&cancel_pipe, Duration::from_secs(2)).unwrap()
            });
            let mut srv = PipeStream::server_timeout(&cancel_pipe, true, Duration::from_secs(2)).unwrap();
            let mut cli_stream = cli.join().unwrap();
            let timed_out = read_frame_timeout(&mut cli_stream, Duration::from_millis(30)).unwrap_err();
            assert!(matches!(timed_out, PipeError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut));
            // Timed-out read closed cli_stream itself.
            let post_timeout = read_frame_timeout(&mut cli_stream, Duration::from_secs(1)).unwrap_err();
            assert!(matches!(post_timeout, PipeError::Io(ref e) if e.kind() == std::io::ErrorKind::ConnectionAborted));

            srv.shutdown();
            let aborted = read_frame_timeout(&mut srv, Duration::from_secs(1)).unwrap_err();
            assert!(matches!(aborted, PipeError::Io(ref e) if e.kind() == std::io::ErrorKind::ConnectionAborted));
        }

        #[cfg(windows)]
        #[test]
        fn buffered_reads_overlapped_wake_and_iocp_reactor_work() {
            use crate::iocp::{PipeReactor, ReactorConfig, ReactorControl, ReactorHandler};
            use std::sync::mpsc;

            // 1. Pipelined back-to-back frames are read cleanly through buffered PipeStream reads.
            let pipe_buf = unique_name(r"\\.\pipe\YivacyIme.Test.Buf");
            let srv = std::thread::spawn({
                let pipe_buf = pipe_buf.clone();
                move || {
                    let s = PipeStream::server_timeout(&pipe_buf, true, Duration::from_secs(2)).unwrap();
                    let mut combined = frame_bytes(b"first");
                    combined.extend_from_slice(&frame_bytes(b"second"));
                    s.write_all_until(&combined, InstantDeadline::after(Duration::from_secs(2))).unwrap();
                    s
                }
            });
            let mut cli = PipeStream::connect(&pipe_buf, Duration::from_secs(2)).unwrap();
            let _srv_stream = srv.join().unwrap();
            let mut scratch = Vec::new();
            assert!(read_frame_after_idle_into(&mut cli, Duration::from_secs(2), &mut scratch).unwrap());
            assert_eq!(scratch, b"first");
            assert!(read_frame_timeout_into(&mut cli, Duration::from_secs(2), &mut scratch).unwrap());
            assert_eq!(scratch, b"second");

            // 2. IOCP PipeReactor echoes frames from multiple clients and exits on shutdown_after_flush.
            struct EchoHandler {
                waker_tx: mpsc::Sender<crate::iocp::ReactorWaker>,
                woken: std::sync::Arc<std::sync::atomic::AtomicBool>,
            }
            impl ReactorHandler for EchoHandler {
                fn on_connect(&mut self, _connection: u64, _client_pid: u32, control: &mut ReactorControl<'_>) {
                    let _ = self.waker_tx.send(control.waker());
                }
                fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
                    let framed = frame_bytes(frame);
                    assert!(control.send(connection, &framed));
                    if frame == b"bye" {
                        control.shutdown_after_flush(Duration::from_secs(1));
                    }
                }
                fn on_disconnect(&mut self, _connection: u64, _control: &mut ReactorControl<'_>) {}
                fn on_wake(&mut self, _control: &mut ReactorControl<'_>) {
                    self.woken.store(true, std::sync::atomic::Ordering::Release);
                }
                fn on_accept_error(&mut self, _error: &PipeError) {}
            }

            let pipe_iocp = unique_name(r"\\.\pipe\YivacyIme.Test.Iocp");
            let (waker_tx, waker_rx) = mpsc::channel();
            let woken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let woken_copy = std::sync::Arc::clone(&woken);
            let reactor_thread = std::thread::spawn({
                let pipe_iocp = pipe_iocp.clone();
                move || {
                    PipeReactor::run(
                        ReactorConfig {
                            pipe_name: pipe_iocp,
                            first_instance: true,
                            accept_retry: Duration::from_millis(20),
                            first_frame_timeout: Some(Duration::from_secs(2)),
                            inter_frame_timeout: Some(Duration::from_secs(2)),
                            write_timeout: Duration::from_secs(2),
                        },
                        EchoHandler {
                            waker_tx,
                            woken: woken_copy,
                        },
                    )
                    .unwrap();
                }
            });

            let mut c1 = PipeStream::connect(&pipe_iocp, Duration::from_secs(2)).unwrap();
            let mut c2 = PipeStream::connect(&pipe_iocp, Duration::from_secs(2)).unwrap();
            let waker = waker_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            waker.wake();

            write_preframed_timeout(&mut c1, &frame_bytes(b"ping-1"), Duration::from_secs(2)).unwrap();
            write_preframed_timeout(&mut c2, &frame_bytes(b"ping-2"), Duration::from_secs(2)).unwrap();
            assert_eq!(read_frame_timeout(&mut c1, Duration::from_secs(2)).unwrap().unwrap(), b"ping-1");
            assert_eq!(read_frame_timeout(&mut c2, Duration::from_secs(2)).unwrap().unwrap(), b"ping-2");

            write_preframed_timeout(&mut c1, &frame_bytes(b"bye"), Duration::from_secs(2)).unwrap();
            assert_eq!(read_frame_timeout(&mut c1, Duration::from_secs(2)).unwrap().unwrap(), b"bye");
            reactor_thread.join().unwrap();
            assert!(woken.load(std::sync::atomic::Ordering::Acquire));
        }
    };
    (iocp) => {
        use super::*;

        #[test]
        fn short_write_advances_and_continues_from_the_unwritten_suffix() {
            let mut op = IoOperation::new(OpKind::Write(7));
            op.buf = b"abcdef".to_vec();
            op.write_len = op.buf.len();

            assert!(op.advance_write(2));
            assert_eq!(op.write_offset, 2);
            assert!(!op.write_complete());
            assert_eq!(&op.buf[op.write_offset..op.write_len], b"cdef");

            assert!(op.advance_write(4));
            assert!(op.write_complete());
            assert!(!op.advance_write(0));
        }

        #[test]
        fn pending_write_bytes_are_bounded_per_connection() {
            assert_eq!(
                next_pending_write_bytes(0, MAX_CONNECTION_PENDING_WRITE_BYTES),
                Some(MAX_CONNECTION_PENDING_WRITE_BYTES)
            );
            assert_eq!(next_pending_write_bytes(MAX_CONNECTION_PENDING_WRITE_BYTES, 1), None);
            assert_eq!(next_pending_write_bytes(usize::MAX, 1), None);
        }
    };
    (engine) => {
        use super::*;
        use crate::{read_frame_timeout, write_preframed_timeout};
        use yivacy_ipc::engine::{
            decode_engine_request_frame, encode_framed_engine_response_into, EngineHello,
            EngineStatus,
        };

        #[cfg(windows)]
        fn unique_pipe(tag: &str) -> String {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            format!(
                r"\\.\pipe\YivacyIme.Test.Eng.{tag}.{}.{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )
        }

        #[cfg(windows)]
        #[test]
        fn exchange_preserves_deadline_and_rejects_wrong_response_id() {
            let pipe = unique_pipe("response-id");
            let server = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&pipe, true, Duration::from_secs(3))
                        .unwrap();
                    let payload = read_frame_timeout(&mut stream, Duration::from_secs(3))
                        .unwrap()
                        .unwrap();
                    let (id, request) = decode_engine_request_frame(&payload).unwrap();
                    assert_eq!(id, SINGLE_REQUEST_ID);
                    assert_eq!(request, EngineRequest::Status);
                    let mut framed = Vec::new();
                    encode_framed_engine_response_into(id + 1, &EngineResponse::Ack, &mut framed)
                        .unwrap();
                    write_preframed_timeout(&mut stream, &framed, Duration::from_secs(3)).unwrap();
                }
            });

            let mut stream = PipeStream::connect(&pipe, Duration::from_secs(3)).unwrap();
            assert!(matches!(
                exchange(
                    &mut stream,
                    &EngineRequest::Status,
                    Instant::now() - Duration::from_secs(1),
                ),
                Err(ExchangeError::Write(PipeError::Io(error)))
                    if error.kind() == std::io::ErrorKind::TimedOut
            ));
            assert!(matches!(
                exchange(
                    &mut stream,
                    &EngineRequest::Status,
                    Instant::now() + Duration::from_secs(3),
                ),
                Err(ExchangeError::Decode(ProtocolErrorCode::InvalidPayload))
            ));
            server.join().unwrap();
        }

        #[cfg(windows)]
        #[test]
        fn engine_pipe_exchange_once_probe_and_rejection_paths_work() {
            let unreachable = unique_pipe("none");
            assert!(!probe_ready_on(&unreachable, Duration::from_millis(30)));

            // 1. Happy path: Hello + Status exchange
            let pipe = unique_pipe("ok");
            let srv = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&pipe, true, Duration::from_secs(2)).unwrap();
                    let (hello_id, hello_req) = decode_engine_request_frame(
                        &read_frame_timeout(&mut stream, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(
                        hello_req,
                        EngineRequest::Hello { role: ClientRole::Control }
                    ));
                    let mut framed = Vec::new();
                    encode_framed_engine_response_into(
                        hello_id,
                        &EngineResponse::Hello(EngineHello::default()),
                        &mut framed,
                    )
                    .unwrap();
                    write_preframed_timeout(&mut stream, &framed, Duration::from_secs(2)).unwrap();

                    let (req_id, req) = decode_engine_request_frame(
                        &read_frame_timeout(&mut stream, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    assert!(matches!(req, EngineRequest::Status));
                    framed.clear();
                    encode_framed_engine_response_into(
                        req_id,
                        &EngineResponse::Status(EngineStatus {
                            engine_version: "0.14.10".into(),
                            engine_commit: "abc".into(),
                            learning_available: true,
                            learning_accepted: 0,
                            learning_persisted: 0,
                            learning_pending: 0,
                            dictionary_size: 1,
                            session_count: 0,
                            ui_pid: None,
                        }),
                        &mut framed,
                    )
                    .unwrap();
                    write_preframed_timeout(&mut stream, &framed, Duration::from_secs(2)).unwrap();
                }
            });

            let resp = exchange_once_on(
                &pipe,
                &EngineRequest::Status,
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .unwrap();
            assert!(matches!(resp, EngineResponse::Status(s) if s.dictionary_size == 1));
            srv.join().unwrap();

            // 2. Rejected greeting and unexpected greeting
            let bad_pipe = unique_pipe("reject");
            let srv2 = std::thread::spawn({
                let bad_pipe = bad_pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&bad_pipe, true, Duration::from_secs(2)).unwrap();
                    let (req_id, _) = decode_engine_request_frame(
                        &read_frame_timeout(&mut stream, Duration::from_secs(2))
                            .unwrap()
                            .unwrap(),
                    )
                    .unwrap();
                    let mut framed = Vec::new();
                    encode_framed_engine_response_into(
                        req_id,
                        &EngineResponse::Error {
                            code: yivacy_ipc::engine::error_code::RESOURCE_LIMIT,
                        },
                        &mut framed,
                    )
                    .unwrap();
                    write_preframed_timeout(&mut stream, &framed, Duration::from_secs(2)).unwrap();
                }
            });
            let err = connect_on(
                &bad_pipe,
                Duration::from_secs(2),
                Instant::now() + Duration::from_secs(2),
            )
            .err()
            .unwrap();
            assert!(matches!(
                err,
                ExchangeError::Rejected(yivacy_ipc::engine::error_code::RESOURCE_LIMIT)
            ));
            srv2.join().unwrap();
        }
    };
}

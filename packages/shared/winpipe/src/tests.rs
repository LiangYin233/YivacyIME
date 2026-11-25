macro_rules! yivacy_tests {
    (lib) => {
        use super::*;
        use std::io::Cursor;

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

        #[test]
        fn framing_round_trips_and_rejects_oversized_or_torn_frames() {
            let mut wire = Vec::new();
            write_frame(&mut wire, b"hello").unwrap();
            assert!(matches!(write_frame(&mut wire, b""), Err(PipeError::FrameTooLarge)));

            let mut reader = Cursor::new(&wire);
            assert_eq!(read_frame(&mut reader).unwrap(), Some(b"hello".to_vec()));
            assert_eq!(read_frame(&mut reader).unwrap(), None);

            // Empty idle stream returns Ok(None); close after 1st header byte is InvalidFrame.
            let mut empty = Cursor::new(b"");
            assert_eq!(
                read_frame_with(|buf| empty.read(buf), [0; FRAME_HEADER_BYTES], 0).unwrap(),
                None
            );
            let mut partial = Cursor::new(b"\x00");
            assert!(matches!(
                read_frame_with(|buf| partial.read(buf), [0; FRAME_HEADER_BYTES], 1),
                Err(PipeError::InvalidFrame)
            ));

            // Truncated payload or oversized header length is rejected.
            assert!(matches!(
                read_frame(&mut Cursor::new(b"\x00\x00\x00\x05abc")),
                Err(PipeError::InvalidFrame)
            ));
            let too_big_len = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
            assert!(matches!(
                read_frame(&mut Cursor::new(&too_big_len)),
                Err(PipeError::FrameTooLarge)
            ));
            assert!(matches!(
                write_frame(&mut Vec::new(), &vec![0u8; MAX_FRAME_BYTES + 1]),
                Err(PipeError::FrameTooLarge)
            ));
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
            let admin_sec = PipeSecurity::for_admin_worker().unwrap();
            let admin_sec_2 = PipeSecurity::for_admin_worker().unwrap();
            assert!(!admin_sec.attributes().lpSecurityDescriptor.is_null());
            assert!(std::ptr::eq(admin_sec, admin_sec_2));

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
                write_frame_timeout(&mut srv, b"pong", Duration::from_secs(2)).unwrap();

                assert!(srv.is_connected());
                assert_eq!(srv.client_process_id().unwrap(), std::process::id());
            });

            let mut client = PipeStream::connect(&pipe_name, Duration::from_secs(2)).unwrap();
            server_ready.wait();
            assert_eq!(client.server_process_id().unwrap(), std::process::id());

            write_frame_timeout(&mut client, b"ping", Duration::from_secs(2)).unwrap();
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
                    let mut combined = frame_bytes(b"first").unwrap();
                    combined.extend_from_slice(&frame_bytes(b"second").unwrap());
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

            // 2. OverlappedFrameReader interleaves pending read with PipeWakeEvent.
            let pipe_wake = unique_name(r"\\.\pipe\YivacyIme.Test.Wake");
            let cli_wake = std::thread::spawn({
                let pipe_wake = pipe_wake.clone();
                move || PipeStream::connect(&pipe_wake, Duration::from_secs(2)).unwrap()
            });
            let srv_wake = PipeStream::server_timeout(&pipe_wake, true, Duration::from_secs(2)).unwrap();
            let mut cli_stream = cli_wake.join().unwrap();
            let wake = PipeWakeEvent::new().unwrap();
            let mut reader = OverlappedFrameReader::new(srv_wake).unwrap();
            wake.signal();
            assert_eq!(reader.wait_or_wake(&wake).unwrap(), WaitOutcome::Woken);
            wake.reset();
            write_frame_timeout(&mut cli_stream, b"hello-wake", Duration::from_secs(2)).unwrap();
            assert_eq!(reader.wait_or_wake(&wake).unwrap(), WaitOutcome::Readable);
            assert_eq!(reader.next_frame().unwrap(), Some(&b"hello-wake"[..]));
            assert_eq!(reader.next_frame().unwrap(), None);
            drop(cli_stream);
            assert_eq!(reader.wait_or_wake(&wake).unwrap(), WaitOutcome::Eof);

            // 3. IOCP PipeReactor echoes frames from multiple clients and exits on shutdown_after_flush.
            struct EchoHandler {
                waker_tx: mpsc::Sender<crate::iocp::ReactorWaker>,
                woken: std::sync::Arc<std::sync::atomic::AtomicBool>,
            }
            impl ReactorHandler for EchoHandler {
                fn on_connect(&mut self, _connection: u64, _client_pid: u32, control: &mut ReactorControl<'_>) {
                    let _ = self.waker_tx.send(control.waker());
                }
                fn on_frame(&mut self, connection: u64, frame: &[u8], control: &mut ReactorControl<'_>) {
                    let framed = frame_bytes(frame).unwrap();
                    assert!(control.send(connection, &framed));
                    if frame == b"bye" {
                        control.shutdown_after_flush(connection, Duration::from_secs(1));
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

            write_frame_timeout(&mut c1, b"ping-1", Duration::from_secs(2)).unwrap();
            write_frame_timeout(&mut c2, b"ping-2", Duration::from_secs(2)).unwrap();
            assert_eq!(read_frame_timeout(&mut c1, Duration::from_secs(2)).unwrap().unwrap(), b"ping-1");
            assert_eq!(read_frame_timeout(&mut c2, Duration::from_secs(2)).unwrap().unwrap(), b"ping-2");

            write_frame_timeout(&mut c1, b"bye", Duration::from_secs(2)).unwrap();
            assert_eq!(read_frame_timeout(&mut c1, Duration::from_secs(2)).unwrap().unwrap(), b"bye");
            reactor_thread.join().unwrap();
            assert!(woken.load(std::sync::atomic::Ordering::Acquire));
        }
    };
    (engine) => {
        use super::*;
        use crate::{read_frame_timeout, write_frame_timeout};
        use yivacy_ipc::engine::{
            decode_engine_request_envelope, encode_engine_response_envelope, EngineHello,
            EngineResponseEnvelope, EngineStatus,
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
        fn engine_pipe_exchange_once_probe_and_rejection_paths_work() {
            let unreachable = unique_pipe("none");
            assert!(!probe_ready_on(&unreachable, "probe", Duration::from_millis(30)));

            // 1. Happy path: Hello + Status exchange
            let pipe = unique_pipe("ok");
            let srv = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&pipe, true, Duration::from_secs(2)).unwrap();
                    let hello = decode_engine_request_envelope(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(hello.request, EngineRequest::Hello { ref client_id } if client_id == "cli-1"));
                    write_frame_timeout(
                        &mut stream,
                        &encode_engine_response_envelope(&EngineResponseEnvelope {
                            request_id: hello.request_id,
                            response: EngineResponse::Hello(EngineHello::default()),
                        })
                        .unwrap(),
                        Duration::from_secs(2),
                    )
                    .unwrap();

                    let req = decode_engine_request_envelope(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(req.request, EngineRequest::Status));
                    write_frame_timeout(
                        &mut stream,
                        &encode_engine_response_envelope(&EngineResponseEnvelope {
                            request_id: req.request_id,
                            response: EngineResponse::Status(EngineStatus {
                                engine_version: "0.14.10".into(),
                                engine_commit: "abc".into(),
                                learning_available: true,
                                learning_accepted: 0,
                                learning_persisted: 0,
                                learning_pending: 0,
                                dictionary_size: 1,
                                session_count: 0,
                            }),
                        })
                        .unwrap(),
                        Duration::from_secs(2),
                    )
                    .unwrap();
                }
            });

            let resp = exchange_once_on(
                &pipe,
                "cli-1",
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
                    let req = decode_engine_request_envelope(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    write_frame_timeout(
                        &mut stream,
                        &encode_engine_response_envelope(&EngineResponseEnvelope {
                            request_id: req.request_id,
                            response: EngineResponse::Error {
                                code: yivacy_ipc::engine::error_code::RESOURCE_LIMIT,
                            },
                        })
                        .unwrap(),
                        Duration::from_secs(2),
                    )
                    .unwrap();
                }
            });
            let err = connect_on(
                &bad_pipe,
                "cli-2",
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
    (ui) => {
        use super::*;
        use crate::read_frame_timeout;
        use yivacy_ipc::{decode_ui_client_message, CandidateStateUpdate, ScreenRect};

        #[cfg(windows)]
        #[test]
        fn ui_handshake_and_candidate_message_transfer_round_trip() {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let pipe = format!(
                r"\\.\pipe\YivacyIme.Test.Ui.{}.{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let srv = std::thread::spawn({
                let pipe = pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&pipe, true, Duration::from_secs(2)).unwrap();
                    let m1 = decode_ui_client_message(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    let m2 = decode_ui_client_message(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    (m1, m2)
                }
            });

            let mut client = PipeStream::connect(&pipe, Duration::from_secs(2)).unwrap();
            handshake(&mut client, "tsf-1", Duration::from_secs(2)).unwrap();
            let update = CandidateStateUpdate {
                visible: true,
                selectable: true,
                anchor: ScreenRect { left: 10, top: 20, right: 30, bottom: 40 },
            };
            write_message(&mut client, &UiClientMessage::State(update), Duration::from_secs(2)).unwrap();
            drop(client);

            let (m1, m2) = srv.join().unwrap();
            assert_eq!(m1, UiClientMessage::Hello { client_id: "tsf-1".into() });
            assert_eq!(m2, UiClientMessage::State(update));
        }
    };
}

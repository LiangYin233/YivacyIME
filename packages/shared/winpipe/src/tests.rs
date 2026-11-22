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
            // Security descriptors build cleanly with valid non-null descriptor pointers.
            let logon_sec = PipeSecurity::for_current_logon().unwrap();
            assert!(!logon_sec.attributes().lpSecurityDescriptor.is_null());
            let admin_sec = PipeSecurity::for_admin_worker().unwrap();
            assert!(!admin_sec.attributes().lpSecurityDescriptor.is_null());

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
    };
    (engine) => {
        use super::*;
        use crate::{read_frame_timeout, write_frame_timeout};
        use yivacy_ipc::engine::{
            decode_engine_request, encode_engine_response, ErrorResponse, HelloResponse,
            StatusResponse, EngineStatus,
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
                    let hello = decode_engine_request(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(hello, EngineRequest::Hello(ref h) if h.client_id == "cli-1"));
                    write_frame_timeout(
                        &mut stream,
                        &encode_engine_response(&EngineResponse::Hello(HelloResponse { started_ms: 42 })).unwrap(),
                        Duration::from_secs(2),
                    )
                    .unwrap();

                    let req = decode_engine_request(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    assert!(matches!(req, EngineRequest::Status));
                    write_frame_timeout(
                        &mut stream,
                        &encode_engine_response(&EngineResponse::Status(StatusResponse {
                            status: EngineStatus {
                                engine_version: "0.14.10".into(),
                                engine_commit: "abc".into(),
                                started_ms: 42,
                                learning_available: true,
                                learning_accepted: 0,
                                learning_persisted: 0,
                                learning_pending: 0,
                                pack_id: None,
                                dictionary_size: 1,
                                session_count: 0,
                                clients: vec![],
                            },
                        }))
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
            assert!(matches!(resp, EngineResponse::Status(s) if s.status.dictionary_size == 1));
            srv.join().unwrap();

            // 2. Rejected greeting and unexpected greeting
            let bad_pipe = unique_pipe("reject");
            let srv2 = std::thread::spawn({
                let bad_pipe = bad_pipe.clone();
                move || {
                    let mut stream = PipeStream::server_timeout(&bad_pipe, true, Duration::from_secs(2)).unwrap();
                    let _ = read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap();
                    write_frame_timeout(
                        &mut stream,
                        &encode_engine_response(&EngineResponse::Error(ErrorResponse {
                            code: yivacy_ipc::engine::error_code::RESOURCE_LIMIT,
                        }))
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
        use yivacy_ipc::{decode_ui_message, CandidateMessage, CandidateStateUpdate, ScreenRect};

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
                    let m1 = decode_ui_message(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    let m2 = decode_ui_message(&read_frame_timeout(&mut stream, Duration::from_secs(2)).unwrap().unwrap()).unwrap();
                    (m1, m2)
                }
            });

            let mut client = PipeStream::connect(&pipe, Duration::from_secs(2)).unwrap();
            handshake(&mut client, "tsf-1", Duration::from_secs(2)).unwrap();
            let update = CandidateMessage::State {
                state: CandidateStateUpdate {
                    visible: true,
                    selectable: true,
                    anchor: ScreenRect { left: 10, top: 20, right: 30, bottom: 40 },
                },
            };
            write_message(&mut client, &UiMessage::Candidate(update.clone()), Duration::from_secs(2)).unwrap();
            drop(client);

            let (m1, m2) = srv.join().unwrap();
            assert_eq!(m1, UiMessage::Hello { client_id: "tsf-1".into() });
            assert_eq!(m2, UiMessage::Candidate(update));
        }
    };
}

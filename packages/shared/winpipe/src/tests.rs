macro_rules! tests {
    (engine) => {
        use super::*;

        #[test]
        fn response_errors_distinguish_disconnect_from_invalid_payload() {
            assert!(matches!(decode_response(None), Err(ExchangeError::Disconnected)));
            assert!(matches!(decode_response(Some(b"invalid".to_vec())), Err(ExchangeError::Decode(_))));
            let error = remaining(Instant::now() - Duration::from_secs(1)).unwrap_err();
            assert!(matches!(error, PipeError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut));
        }

        #[cfg(windows)]
        #[test]
        fn greeting_accepts_hello_and_reports_rejection_or_wrong_response() {
            use std::sync::atomic::{AtomicU64, Ordering};
            use std::thread;
            use yivacy_ipc::engine::{decode_engine_request, encode_engine_response, ErrorResponse};

            static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);
            let responses = [
                EngineResponse::Hello(HelloResponse { started_ms: 42 }),
                EngineResponse::Error(ErrorResponse { code: 7 }),
                EngineResponse::Ack,
            ];
            for (index, response) in responses.into_iter().enumerate() {
                let name = format!(r"\\.\pipe\YivacyIme.EngineExchange.Test.{}.{}", std::process::id(), NEXT_PIPE.fetch_add(1, Ordering::Relaxed));
                let server_name = name.clone();
                let server = thread::spawn(move || {
                    let mut stream = PipeStream::server_timeout(&server_name, true, Duration::from_secs(3)).unwrap();
                    let bytes = read_frame_timeout(&mut stream, Duration::from_secs(3)).unwrap().unwrap();
                    assert_eq!(decode_engine_request(&bytes).unwrap(), EngineRequest::Hello(HelloRequest { client_id: "shared-client".into() }));
                    write_frame_timeout(&mut stream, &encode_engine_response(&response).unwrap(), Duration::from_secs(3)).unwrap();
                });
                let mut stream = PipeStream::connect(&name, Duration::from_secs(3)).unwrap();
                let result = handshake(&mut stream, "shared-client", Instant::now() + Duration::from_secs(3));
                server.join().unwrap();
                match (index, result) {
                    (0, Ok(hello)) => assert_eq!(hello.started_ms, 42),
                    (1, Err(ExchangeError::Rejected(7))) | (2, Err(ExchangeError::UnexpectedGreeting)) => {},
                    (_, result) => panic!("unexpected greeting result: {result:?}"),
                }
            }
        }

        #[cfg(windows)]
        #[test]
        fn one_shot_exchange_and_probe_handle_offline_and_ready_pipes() {
            use std::sync::atomic::{AtomicU64, Ordering};
            use std::thread;
            use yivacy_ipc::engine::{decode_engine_request, encode_engine_response};

            static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);
            let missing = format!(
                r"\\.\pipe\YivacyIme.EngineOneShot.Missing.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            );
            assert!(!probe_ready_on(&missing, "probe-test", Duration::from_millis(20)));
            assert!(matches!(
                exchange_once_on(
                    &missing,
                    "oneshot-test",
                    &EngineRequest::Status,
                    Duration::from_millis(20),
                    Duration::from_secs(1),
                ),
                Err(ExchangeError::Connect(_))
            ));

            let ready_name = format!(
                r"\\.\pipe\YivacyIme.EngineOneShot.Ready.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            );
            let probe_server = ready_name.clone();
            let server = thread::spawn(move || {
                let mut stream = PipeStream::server_timeout(&probe_server, true, Duration::from_secs(3)).unwrap();
                let hello = read_frame_timeout(&mut stream, Duration::from_secs(3)).unwrap().unwrap();
                assert_eq!(
                    decode_engine_request(&hello).unwrap(),
                    EngineRequest::Hello(HelloRequest { client_id: "probe-test".into() })
                );
                write_frame_timeout(
                    &mut stream,
                    &encode_engine_response(&EngineResponse::Hello(HelloResponse { started_ms: 9 })).unwrap(),
                    Duration::from_secs(3),
                )
                .unwrap();
            });
            assert!(probe_ready_on(&ready_name, "probe-test", Duration::from_secs(2)));
            server.join().unwrap();

            let exchange_name = format!(
                r"\\.\pipe\YivacyIme.EngineOneShot.Exchange.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            );
            let exchange_server = exchange_name.clone();
            let server = thread::spawn(move || {
                let mut stream = PipeStream::server_timeout(&exchange_server, true, Duration::from_secs(3)).unwrap();
                let hello = read_frame_timeout(&mut stream, Duration::from_secs(3)).unwrap().unwrap();
                assert_eq!(
                    decode_engine_request(&hello).unwrap(),
                    EngineRequest::Hello(HelloRequest { client_id: "oneshot-test".into() })
                );
                write_frame_timeout(
                    &mut stream,
                    &encode_engine_response(&EngineResponse::Hello(HelloResponse { started_ms: 11 })).unwrap(),
                    Duration::from_secs(3),
                )
                .unwrap();
                let req = read_frame_timeout(&mut stream, Duration::from_secs(3)).unwrap().unwrap();
                assert_eq!(decode_engine_request(&req).unwrap(), EngineRequest::Detach);
                write_frame_timeout(
                    &mut stream,
                    &encode_engine_response(&EngineResponse::Ack).unwrap(),
                    Duration::from_secs(3),
                )
                .unwrap();
            });
            let response = exchange_once_on(
                &exchange_name,
                "oneshot-test",
                &EngineRequest::Detach,
                Duration::from_secs(2),
                Duration::from_secs(2),
            )
            .unwrap();
            assert_eq!(response, EngineResponse::Ack);
            server.join().unwrap();
        }
    };
    (pipe_security) => {
        use super::PipeSecurity;

        #[test]
        fn current_logon_sid_builds_pipe_security_attributes() {
            fn descriptor_sddl(descriptor: *mut std::ffi::c_void) -> String {
                use windows::core::PWSTR;
                use windows::Win32::Foundation::{LocalFree, HLOCAL};
                use windows::Win32::Security::Authorization::{
                    ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
                };
                use windows::Win32::Security::{
                    DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
                };

                assert!(!descriptor.is_null());
                let mut sddl = PWSTR::null();
                unsafe {
                    ConvertSecurityDescriptorToStringSecurityDescriptorW(
                        PSECURITY_DESCRIPTOR(descriptor),
                        SDDL_REVISION_1,
                        DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                        &mut sddl,
                        None,
                    )
                }
                .unwrap();
                let text = String::from_utf16_lossy(unsafe { sddl.as_wide() });
                unsafe { LocalFree(Some(HLOCAL(sddl.0.cast()))) };
                text
            }

            let security = PipeSecurity::for_current_logon().unwrap();
            let sddl_text = descriptor_sddl(security.attributes().lpSecurityDescriptor);
            assert!(
                sddl_text.contains("AC"),
                "expected ALL APPLICATION PACKAGES ACE in {sddl_text}"
            );
            assert!(
                sddl_text.contains("S-1-15-2-2"),
                "expected ALL RESTRICTED APPLICATION PACKAGES ACE in {sddl_text}"
            );
            assert!(
                sddl_text.contains("S:(ML;;NW;;;LW)"),
                "expected Low Mandatory Label SACL in {sddl_text}"
            );

            let admin = PipeSecurity::for_admin_worker().unwrap();
            let admin_sddl_text = descriptor_sddl(admin.attributes().lpSecurityDescriptor);
            assert!(
                !admin_sddl_text.contains("AC") && !admin_sddl_text.contains("S-1-15-2-2"),
                "admin worker pipe must not allow AppContainer access: {admin_sddl_text}"
            );
        }
    };
    (process_mutex) => {
        use super::ProcessMutex;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_NAME: AtomicU64 = AtomicU64::new(1);

        fn test_name() -> String {
            format!(
                "Local\\YivacyImeProcessMutexTest-{}-{}",
                std::process::id(),
                NEXT_NAME.fetch_add(1, Ordering::Relaxed)
            )
        }

        #[test]
        fn a_held_name_rejects_acquirers_and_frees_itself_on_drop() {
            let name = test_name();
            assert!(!ProcessMutex::exists(&name));
            let first = ProcessMutex::acquire(&name).unwrap().expect("first acquisition");
            assert!(ProcessMutex::exists(&name));
            assert!(ProcessMutex::acquire(&name).unwrap().is_none());
            drop(first);
            assert!(!ProcessMutex::exists(&name));
            assert!(ProcessMutex::acquire(&name).unwrap().is_some());
        }
    };
    (windows_pipe) => {
        use super::{session_scoped_name, wait_milliseconds};
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::time::Duration;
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

        #[test]
        fn remaining_time_rounds_up_to_whole_milliseconds() {
            assert_eq!(wait_milliseconds(Duration::ZERO), 0);
            assert_eq!(wait_milliseconds(Duration::from_nanos(1)), 1);
            assert_eq!(wait_milliseconds(Duration::from_micros(900)), 1);
            assert_eq!(wait_milliseconds(Duration::from_millis(1)), 1);
            assert_eq!(wait_milliseconds(Duration::from_micros(1_001)), 2);
            assert_eq!(wait_milliseconds(Duration::from_millis(5)), 5);
            assert_eq!(wait_milliseconds(Duration::MAX), u32::MAX - 1);
        }
    };
    (framing) => {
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
                pipe_pair_with(|name| PipeStream::server(name, true).unwrap())
            }

            /// Connects a client to a server created by `start`.
            fn pipe_pair_with(
                start: impl FnOnce(&str) -> PipeStream + Send + 'static,
            ) -> (PipeStream, PipeStream) {
                let name = pipe_name();
                let server_name = name.clone();
                let (accepted_tx, accepted_rx) = mpsc::channel();
                let accept = thread::spawn(move || {
                    let accepted = start(&server_name);
                    accepted_tx.send(accepted).unwrap();
                });
                let client = PipeStream::connect(&name, Duration::from_secs(3)).unwrap();
                let server = accepted_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                accept.join().unwrap();
                (server, client)
            }

            #[test]
            fn admin_worker_pipe_accepts_its_custom_endpoint_and_exposes_peer_pids() {
                let (server, client) = pipe_pair_with(|name| {
                    PipeStream::server_for_admin_worker(name, true, Duration::from_secs(3)).unwrap()
                });

                assert_eq!(server.client_process_id().unwrap(), std::process::id());
                assert_eq!(client.server_process_id().unwrap(), std::process::id());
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
            fn shutdown_cancels_pending_transfers_and_prevents_new_operations() {
                let transfers: [fn(&mut PipeStream) -> Result<(), PipeError>; 2] = [
                    |stream| read_frame(stream).map(|_| ()),
                    |stream| stream.write_all(&vec![0x5a; MAX_FRAME_BYTES]).map_err(PipeError::Io),
                ];
                for transfer in transfers {
                    let (server, _client) = pipe_pair();
                    let mut pending_stream = server.clone();
                    let (done_tx, done_rx) = mpsc::channel();
                    let worker = thread::spawn(move || {
                        let result = transfer(&mut pending_stream);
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
                    worker.join().unwrap();

                    let mut after_shutdown = server.clone();
                    assert!(matches!(
                        transfer(&mut after_shutdown),
                        Err(PipeError::Io(error))
                            if error.kind() == std::io::ErrorKind::ConnectionAborted
                    ));
                }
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
    };
}

use super::read_http_request;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::thread;

#[test]
fn http_request_reads_client_identity_and_json_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_http_request(&mut stream, &mut Vec::new())
            .unwrap()
            .unwrap()
    });
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .write_all(
            b"POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}",
        )
        .unwrap();
    let (client_id, body, keep_alive) = worker.join().unwrap();
    assert_eq!(client_id, "bridge0");
    assert_eq!(body, br#"{"kind":"status"}"#.to_vec());
    assert!(keep_alive, "HTTP/1.1 without Connection: close is reused");
}

#[test]
fn a_close_request_ends_the_connection_after_one_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_http_request(&mut stream, &mut Vec::new())
            .unwrap()
            .unwrap()
    });
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .write_all(
            b"POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nConnection: close\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}",
        )
        .unwrap();
    let (_, _, keep_alive) = worker.join().unwrap();
    assert!(!keep_alive);
}

#[test]
fn two_pipelined_requests_are_split_across_calls() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut pending = Vec::new();
        let first = read_http_request(&mut stream, &mut pending)
            .unwrap()
            .unwrap();
        let second = read_http_request(&mut stream, &mut pending)
            .unwrap()
            .unwrap();
        (first.1, second.1)
    });
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .write_all(
            b"POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}POST /engine HTTP/1.1\r\nX-Yivacy-Client: bridge0\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}",
        )
        .unwrap();
    let (first, second) = worker.join().unwrap();
    assert_eq!(first, br#"{"kind":"status"}"#.to_vec());
    assert_eq!(second, br#"{"kind":"status"}"#.to_vec());
}

#[test]
fn requests_without_a_valid_client_identity_are_rejected() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_http_request(&mut stream, &mut Vec::new()).is_err()
    });
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .write_all(b"POST /engine HTTP/1.1\r\nContent-Length: 17\r\n\r\n{\"kind\":\"status\"}")
        .unwrap();
    assert!(worker.join().unwrap());
}

#[test]
fn one_client_identity_keeps_one_engine_connection() {
    let mut registry = super::ClientRegistry::default();
    let first = registry.route("bridge0");
    assert_eq!(registry.route("bridge0"), first);
    assert_ne!(registry.route("bridge1"), first);
}

use std::{
    io::{Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use factory_test_support::{Receiver, Response};
use serde_json::json;

const WAIT: Duration = Duration::from_secs(3);

fn send(address: SocketAddr, bytes: &[u8]) -> TcpStream {
    assert!(address.ip().is_loopback());
    let mut stream = TcpStream::connect_timeout(&address, WAIT).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    stream.write_all(bytes).unwrap();
    stream
}

fn read(mut stream: TcpStream) -> String {
    let mut result = String::new();
    stream.read_to_string(&mut result).unwrap();
    result
}

fn disconnected(mut stream: TcpStream) {
    match stream.read(&mut [0]) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("expected EOF or a reset, got {other:?}"),
    }
}

#[test]
fn routes_keep_paths_header_values_and_binary_bodies() {
    let receiver = Receiver::listen(0, 65536, |request, _| {
        Ok(match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/api/public/projects") => Response::json(200, &json!({"data":[]})),
            ("POST", "/v1/traces") => {
                let mut reply = Response::json(429, &json!({}));
                reply.headers.push(("Retry-After".into(), "5".into()));
                reply
            }
            ("PUT", "/archive/Case%20Sensitive?offset=1") => Response::new(204, []),
            ("POST", "/v1/logs") => {
                Response::json(200, &json!({"partialSuccess":{"rejectedLogRecords":"1"}}))
            }
            _ => Response::new(403, "denied"),
        })
    })
    .unwrap();
    let send = |bytes: &[u8]| read(send(receiver.address, bytes));
    assert!(send(b"GET /api/public/projects HTTP/1.1\r\n\r\n").ends_with(r#"{"data":[]}"#));
    let busy = send(b"POST /v1/traces HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}");
    assert!(busy.starts_with("HTTP/1.1 429 ") && busy.contains("Retry-After: 5\r\n"));
    let reply = send(b"PUT /archive/Case%20Sensitive?offset=1 HTTP/1.1\r\nAuthorization: Bearer MiXeD\r\nX-ID: First\r\nX-ID: Second\r\ncontent-length: 4\r\n\r\n\0\xff\r\n");
    assert!(reply.starts_with("HTTP/1.1 204 "));
    assert!(
        send(b"POST /v1/logs HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}")
            .ends_with(r#"{"partialSuccess":{"rejectedLogRecords":"1"}}"#)
    );
    assert!(send(b"GET /private HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 403 "));
    let calls = receiver.into_requests().unwrap();
    assert_eq!(calls.len(), 5);
    let put = &calls[2];
    assert_eq!(put.header("authorization"), Some("Bearer MiXeD"));
    assert_eq!(
        &put.headers[1..3],
        &[
            ("X-ID".into(), "First".into()),
            ("X-ID".into(), "Second".into())
        ]
    );
    assert_eq!(&put.body, b"\0\xff\r\n");
}

#[test]
fn observing_a_request_before_finish_does_not_lose_the_reply() {
    let receiver = Receiver::listen(0, 32, |_, _| {
        let mut response = Response::new(201, "created");
        response.delay = Duration::from_millis(40);
        Ok(response)
    })
    .unwrap();
    let client = send(
        receiver.address,
        b"POST / HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
    );
    receiver.request(WAIT).unwrap();
    receiver.finish();
    assert!(read(client).ends_with("created"));
}

#[test]
fn cancellation_unblocks_partial_reads_and_delays_while_other_clients_can_disconnect() {
    let receiver = Receiver::listen(0, 1024, |request, _| {
        let mut response = Response::new(200, []);
        if request.path == "/wait" {
            response.delay = Duration::from_secs(60);
        } else {
            response.disconnect = true;
        }
        Ok(response)
    })
    .unwrap();
    let address = receiver.address;
    let _partial = send(
        address,
        b"POST /partial HTTP/1.1\r\nContent-Length: 512\r\n\r\na",
    );
    let slow = send(address, b"GET /wait HTTP/1.1\r\n\r\n");
    assert_eq!(receiver.request(WAIT).unwrap().path, "/wait");
    disconnected(send(address, b"GET /disconnect HTTP/1.1\r\n\r\n"));
    let start = Instant::now();
    receiver.cancel();
    assert_eq!(receiver.into_requests().unwrap().len(), 1);
    assert!(start.elapsed() < WAIT);
    disconnected(slow);
    assert!(TcpStream::connect_timeout(&address, WAIT).is_err());
}

#[test]
fn rejects_bad_framing_and_size_before_dispatch() {
    for (body, reason) in [
        ("Content-Length: 65\r\n\r\n".into(), "exceeds 64 bytes"),
        ("Content-Length: 3\r\n\r\nx".into(), "incomplete HTTP body"),
        (
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\nx".into(),
            "invalid Content-Length",
        ),
        (
            "Transfer-Encoding: chunked\r\n\r\n".into(),
            "unsupported Transfer-Encoding",
        ),
        (
            "X-Large: ".to_owned() + &"x".repeat(32768),
            "HTTP headers too large",
        ),
    ] {
        let receiver = Receiver::listen(0, 64, |_, _| panic!("unexpected request")).unwrap();
        let client = send(
            receiver.address,
            format!("POST / HTTP/1.1\r\n{body}").as_bytes(),
        );
        let _ = client.shutdown(Shutdown::Write);
        assert!(receiver.request(WAIT).is_err(), "{reason}");
        let error = receiver.into_requests().unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
}

#[test]
fn second_handler_failure_survives_cancelling_the_first() {
    let receiver = Receiver::listen(0, 32, |request, stop| {
        if request.path == "/wait" {
            assert!(stop.wait_timeout(WAIT));
            anyhow::bail!("first handler cancelled");
        }
        anyhow::bail!("second handler failed")
    })
    .unwrap();
    let first = send(receiver.address, b"GET /wait HTTP/1.1\r\n\r\n");
    assert_eq!(receiver.request(WAIT).unwrap().path, "/wait");
    let _second = send(receiver.address, b"GET /fail HTTP/1.1\r\n\r\n");
    assert_eq!(receiver.request(WAIT).unwrap().path, "/fail");
    let error = receiver.into_requests().unwrap_err();
    assert_eq!(error.to_string(), "second handler failed");
    disconnected(first);
}

#[test]
fn handler_failure_propagates_and_offline_ports_refuse_connections() {
    let receiver = Receiver::listen(0, 32, |_, _| anyhow::bail!("bad route")).unwrap();
    let _client = send(receiver.address, b"GET / HTTP/1.1\r\n\r\n");
    receiver.request(WAIT).unwrap();
    assert_eq!(
        receiver.into_requests().unwrap_err().to_string(),
        "bad route"
    );
    let offline = Receiver::offline().unwrap();
    assert!(TcpStream::connect_timeout(&offline.address, Duration::from_millis(200)).is_err());
    offline.finish();
}

use std::net::TcpStream;

use super::*;
use factory_test_support::Direction;

const KEY: &str = "11001100110011001100110011001100";

fn trace() -> Request {
    Request {
        method: "POST".into(),
        path: "/api/public/otel/v1/traces".into(),
        http_minor: 1,
        headers: vec![("Authorization".into(), "Bearer TRACE_CANARY".into())],
        body: json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
            "name":"workflow.run", "traceId":"0123456789abcdef0123456789abcdef", "spanId":"0123456789abcdef"
        }]}]}]}).to_string().into_bytes(),
    }
}

#[test]
fn empty_envelopes_and_incomplete_spans_are_not_trace_delivery() {
    let mut invalid = vec![
        json!({"resourceSpans":[]}),
        json!({"resourceSpans":[{}]}),
        json!({"resourceSpans":[{"scopeSpans":[]}]}),
        json!({"resourceSpans":[{"scopeSpans":[{"spans":[]}]}]}),
    ];
    for (field, value) in [
        ("traceId", "short"),
        ("spanId", "0000000000000000"),
        ("name", ""),
    ] {
        let mut body: Value = serde_json::from_slice(&trace().body).unwrap();
        body["resourceSpans"][0]["scopeSpans"][0]["spans"][0][field] = json!(value);
        invalid.push(body);
    }
    for body in invalid {
        let mut request = trace();
        request.body = body.to_string().into_bytes();
        assert!(telemetry("traces", KEY, &[Arc::new(request)]).is_err());
    }
}

#[test]
fn credentials_are_confined_to_the_intended_service() {
    let valid = [Arc::new(trace())];
    telemetry("traces", KEY, &valid).unwrap();
    assert!(telemetry("off", KEY, &valid).is_err());
    assert!(private(KEY, &valid, &[]).is_err());
    for (name, value) in [
        ("aUtHoRiZaTiOn", "Bearer TRACE_CANARY"),
        ("Proxy-Authorization", "other"),
        ("X-Identity", KEY),
        ("X-Other", "TRACE_CANARY"),
    ] {
        let mut req = trace();
        req.headers.push((name.into(), value.into()));
        assert!(
            telemetry("traces", KEY, &[Arc::new(req)]).is_err(),
            "{name}"
        );
    }
    for message in [
        json!({"result":KEY}),
        json!({"method":"host.http.send","params":{"request":{"body":KEY.as_bytes()}}}),
    ] {
        let frame = Frame {
            connection: 1,
            direction: Direction::FromSdk,
            bytes: serde_json::to_vec(&message).unwrap(),
        };
        assert!(private(KEY, &[], &[Arc::new(frame)]).is_err());
    }
}

#[test]
fn an_interrupted_request_releases_the_barrier_and_http_service() {
    for cancel in [true, false] {
        let barrier = TcpListener::bind("127.0.0.1:0").unwrap();
        barrier.set_nonblocking(true).unwrap();
        let address = barrier.local_addr().unwrap();
        let listener = handler("revoke", Arc::default(), barrier).unwrap();
        let http = listener.address;
        let mut client = TcpStream::connect_timeout(&http, Duration::from_secs(2)).unwrap();
        client
            .write_all(b"PUT /archive/test/0 HTTP/1.1\r\nContent-Length: 1\r\n\r\nx")
            .unwrap();
        listener.request(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        if cancel {
            listener.cancel();
            listener.into_requests().unwrap();
        } else {
            // Early return from a failing desktop launch drops these guards.
            drop(listener);
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        for socket in [http, address] {
            assert!(TcpStream::connect_timeout(&socket, Duration::from_secs(1)).is_err());
        }
    }
}

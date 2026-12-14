use serde_json::Value;
use std::{sync::mpsc, time::Duration};

// A loopback OTLP/HTTP JSON receiver for synthetic workflows. Each response
// closes its connection. Stop the listener after draining both workers.
pub fn otlp_receiver() -> (String, impl FnOnce() -> Vec<Value>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let (stop, done) = mpsc::channel::<()>();
    server.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        let mut spans = vec![];
        loop {
            let Ok((stream, _)) = server.accept() else {
                if matches!(
                    done.recv_timeout(Duration::from_millis(3)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    continue;
                }
                return spans;
            };
            // On Darwin an accepted connection can inherit the listener's
            // nonblocking mode. The request can arrive in several writes.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut len = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(raw) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = raw.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let payload: Value = serde_json::from_slice(&body).unwrap();
            for span in payload["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap()
            {
                spans.push(span.clone());
            }
            reader.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
        }
    });
    (format!("http://{address}/v1/traces"), move || {
        drop(stop);
        worker.join().unwrap()
    })
}

//! Loopback receiver for the host's OTLP and standalone relay tests.
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::mpsc,
    thread,
    time::Duration,
};

const LIMIT: Duration = Duration::from_secs(5);
// A delivery can make four 4 s attempts with backoff between them.
const DELIVERY_LIMIT: Duration = Duration::from_secs(20);

pub struct Receiver {
    pub address: SocketAddr,
    requests: mpsc::Receiver<(String, Vec<u8>)>,
    worker: thread::JoinHandle<()>,
}

impl Receiver {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, requests) = mpsc::channel();
        let worker = thread::spawn(move || {
            loop {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(LIMIT)).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut head = String::new();
                // A connection can arrive after the client has already timed
                // out. Keep listening for the exporter's next attempt.
                if reader.read_line(&mut head).unwrap() == 0 {
                    continue;
                }
                if head == "STOP\r\n" {
                    break;
                }
                while !head.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut head).unwrap() > 0);
                }
                let head = head.to_ascii_lowercase();
                let size = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                let mut data = vec![0; size];
                reader.read_exact(&mut data).unwrap();
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .unwrap();
                tx.send((head, data)).unwrap();
            }
        });
        Self {
            address,
            requests,
            worker,
        }
    }

    pub fn request(&self) -> (String, Value) {
        let (head, data) = self.request_bytes();
        (head, serde_json::from_slice(&data).unwrap())
    }

    pub fn request_bytes(&self) -> (String, Vec<u8>) {
        self.requests
            .recv_timeout(DELIVERY_LIMIT)
            .expect("missing HTTP request")
    }

    // Batch boundaries depend on worker scheduling. Count spans and completed
    // operations across requests. Each relay span follows its own measurements.
    pub fn collect(
        &self,
        traces: usize,
        completed: usize,
        relayed: usize,
        check: impl Fn(&str, &Value),
    ) -> (Vec<Value>, Vec<Value>) {
        let mut spans = Vec::new();
        let mut rows = Vec::new();
        let mut operations = 0.;
        let mut forwarded = 0;
        while spans.len() < traces || operations < completed as f64 || forwarded < relayed {
            let (head, body) = self.request();
            check(&head, &body);
            if let Some(batch) = body["rows"].as_array() {
                forwarded += batch.iter().filter(|r| r.get("span").is_some()).count();
                rows.extend_from_slice(batch);
            } else if let Some(batch) =
                body["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array()
            {
                spans.extend_from_slice(batch);
            } else {
                let metrics = &body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
                for metric in metrics.as_array().unwrap() {
                    if metric["name"] == "bruk.operation.completed" {
                        for point in metric["sum"]["dataPoints"].as_array().unwrap() {
                            operations += point["asDouble"].as_f64().unwrap();
                        }
                    }
                }
            }
        }
        assert_eq!(
            (spans.len(), operations, forwarded),
            (traces, completed as f64, relayed)
        );
        (spans, rows)
    }

    pub fn finish(self) {
        TcpStream::connect_timeout(&self.address, DELIVERY_LIMIT)
            .unwrap()
            .write_all(b"STOP\r\n")
            .unwrap();
        self.worker.join().unwrap();
        assert!(self.requests.try_recv().is_err(), "unexpected HTTP request");
    }
}

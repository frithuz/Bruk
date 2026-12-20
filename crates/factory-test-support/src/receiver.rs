//! One request per loopback connection, preserving the original path, headers and body.
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use factory_module_api::CancelToken;
use serde_json::Value;
use socket2::{Domain, Socket, Type};

use crate::server::{Budget, Limits, Server};

const MAX_HEAD: usize = 32 * 1024;
const MAX_BODY: usize = 8 * 1024 * 1024;
const IO_LIMIT: Duration = Duration::from_secs(5);
// Four 4 s attempts with backoff between them.
const DELIVERY_LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub http_minor: u8,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn read(
        stream: &mut TcpStream,
        limit: usize,
        timeout: Duration,
        budget: Option<&Budget>,
    ) -> Result<Option<Self>> {
        let deadline = Instant::now() + timeout;
        let mut buffer = [0; MAX_HEAD];
        let mut used = 0;
        let next = |stream: &mut TcpStream, buf: &mut [u8]| -> Result<usize> {
            stream.set_read_timeout(Some(
                deadline
                    .checked_duration_since(Instant::now())
                    .context("loopback read timed out")?,
            ))?;
            Ok(stream.read(buf)?)
        };
        let mut fields = [httparse::EMPTY_HEADER; 64];
        let mut head = httparse::Request::new(&mut fields);
        loop {
            ensure!(used < MAX_HEAD, "HTTP headers too large");
            let count = next(stream, &mut buffer[used..])?;
            if count == 0 && used == 0 {
                // Clients can abandon a connection before sending anything.
                return Ok(None);
            }
            ensure!(count > 0, "incomplete HTTP headers");
            used += count;
            if buffer[..used].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let httparse::Status::Complete(offset) = head.parse(&buffer[..used])? else {
            anyhow::bail!("incomplete HTTP request");
        };
        let mut size = None;
        let mut headers = Vec::new();
        for field in head.headers.iter() {
            let value = std::str::from_utf8(field.value)?;
            ensure!(
                !field.name.eq_ignore_ascii_case("transfer-encoding"),
                "unsupported Transfer-Encoding"
            );
            if field.name.eq_ignore_ascii_case("content-length") {
                ensure!(
                    size.is_none() && value.bytes().all(|b| b.is_ascii_digit()),
                    "invalid Content-Length"
                );
                size = Some(value.parse::<usize>()?);
            }
            headers.push((field.name.to_owned(), value.to_owned()));
        }
        let method = head.method.context("missing method")?;
        ensure!(method == "GET" || size.is_some(), "missing Content-Length");
        let size = size.unwrap_or(0);
        ensure!(size <= limit, "HTTP body exceeds {limit} bytes");
        if let Some(budget) = budget {
            budget.charge(offset + size)?;
        }
        let mut body = buffer[offset..used].to_vec();
        let mut filled = body.len();
        ensure!(filled <= size, "unexpected bytes after HTTP body");
        body.resize(size, 0);
        while filled < size {
            let count = next(stream, &mut body[filled..])?;
            ensure!(count > 0, "incomplete HTTP body");
            filled += count;
        }
        Ok(Some(Self {
            method: method.to_owned(),
            path: head.path.context("missing path")?.to_owned(),
            http_minor: head.version.context("missing HTTP version")?,
            headers,
            body,
        }))
    }
}

/// A controlled response to one request. Delay is interruptible on shutdown.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub delay: Duration,
    pub disconnect: bool,
}

impl Response {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            headers: Vec::new(),
            delay: Duration::ZERO,
            disconnect: false,
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        let mut reply = Self::new(status, value.to_string());
        reply
            .headers
            .push(("Content-Type".into(), "application/json".into()));
        reply
    }

    fn send(self, mut stream: TcpStream, stop: &CancelToken) -> Result<()> {
        if stop.wait_timeout(self.delay) || self.disconnect {
            return Ok(());
        }
        stream.set_write_timeout(Some(IO_LIMIT))?;
        write!(
            stream,
            "HTTP/1.1 {} Response\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.status,
            self.body.len()
        )?;
        for (name, value) in self.headers {
            write!(stream, "{name}: {value}\r\n")?;
        }
        stream.write_all(b"\r\n")?;
        stream.write_all(&self.body)?;
        Ok(())
    }
}

/// Long-running local examples do not record requests. A malformed request,
/// read timeout or disconnected client only closes that connection.
pub struct Listener {
    pub address: SocketAddr,
    server: Server,
}

impl Listener {
    pub fn bind(
        port: u16,
        body_limit: usize,
        timeout: Duration,
        reply: impl Fn(&Request, &CancelToken) -> Result<Response> + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(body_limit <= MAX_BODY, "invalid HTTP body limit");
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(10),
            "invalid HTTP read timeout"
        );
        let (address, server) =
            Server::listen(port, Limits::Walkthrough, move |mut stream, _, cancel| {
                let response = match Request::read(&mut stream, body_limit, timeout, None) {
                    Ok(Some(request)) => reply(&request, cancel)?,
                    Ok(None) => return Ok(()),
                    Err(_) => Response::new(400, []),
                };
                if !crate::interrupt::cancelled() {
                    let _ = response.send(stream, cancel);
                }
                Ok(())
            })?;
        Ok(Self { address, server })
    }

    /// Stop accepting connections and interrupt outstanding reads at shutdown.
    pub fn wait_until(mut self, stopping: impl Fn() -> bool) -> Result<()> {
        self.server.wait_until(stopping)
    }
}

pub struct Receiver {
    pub address: SocketAddr,
    server: Option<Server>,
    _offline: Option<Socket>,
    requests: mpsc::Receiver<Arc<Request>>,
}

impl Receiver {
    pub fn start() -> Self {
        Self::listen(0, MAX_BODY, |_, _| {
            Ok(Response::json(200, &serde_json::json!({})))
        })
        .unwrap()
    }

    /// Bind without listening, reserving a refused port for offline checks.
    pub fn offline() -> Result<Self> {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into())?;
        let address = socket
            .local_addr()?
            .as_socket()
            .context("not a loopback address")?;
        Ok(Self {
            address,
            server: None,
            _offline: Some(socket),
            requests: mpsc::channel().1,
        })
    }

    /// The callback runs concurrently on accepted connections. Keep it bounded.
    /// For barriers and deliberate stalls use the supplied cancellation token.
    pub fn listen(
        port: u16,
        body_limit: usize,
        reply: impl Fn(&Request, &CancelToken) -> Result<Response> + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(body_limit <= MAX_BODY, "invalid HTTP body limit");
        let (tx, requests) = mpsc::channel();
        let budget = Budget::default();
        let (address, server) =
            Server::listen(port, Limits::Capture, move |mut stream, _, cancel| {
                let request = match Request::read(&mut stream, body_limit, IO_LIMIT, Some(&budget))
                {
                    Ok(Some(request)) => Arc::new(request),
                    Ok(None) => return Ok(()),
                    Err(_) if cancel.is_cancelled() => return Ok(()),
                    Err(e) => {
                        let _ = Response::new(400, []).send(stream, cancel);
                        return Err(e);
                    }
                };
                tx.send(request.clone())
                    .map_err(|_| anyhow::anyhow!("receiver closed"))?;
                let response = reply(&request, cancel)?;
                if let Err(e) = response.send(stream, cancel)
                    && !cancel.is_cancelled()
                {
                    return Err(e);
                }
                Ok(())
            })?;
        Ok(Self {
            address,
            server: Some(server),
            _offline: None,
            requests,
        })
    }

    pub fn request(&self, timeout: Duration) -> Result<Arc<Request>> {
        self.requests
            .recv_timeout(timeout)
            .context("missing HTTP request")
    }

    pub fn cancel(&self) {
        if let Some(server) = &self.server {
            server.cancel();
        }
    }

    pub fn into_requests(mut self) -> Result<Vec<Arc<Request>>> {
        if let Some(server) = &mut self.server {
            // An observer can receive a request while its reply is in flight.
            server.finish(Duration::from_secs(1))?;
        }
        Ok(self.requests.try_iter().collect())
    }

    pub fn finish(self) {
        assert!(
            self.into_requests().unwrap().is_empty(),
            "unexpected HTTP request"
        );
    }
    // Batch boundaries depend on worker scheduling. Count spans and completed
    // operations across requests. Each relay span follows its own measurements.
    pub fn collect(
        &self,
        traces: usize,
        completed: usize,
        relayed: usize,
        check: impl Fn(&Request, &Value),
    ) -> (Vec<Value>, Vec<Value>) {
        let mut spans = Vec::new();
        let mut rows = Vec::new();
        let mut operations = 0.;
        let mut forwarded = 0;
        while spans.len() < traces || operations < completed as f64 || forwarded < relayed {
            let head = self.request(DELIVERY_LIMIT).unwrap();
            let body: Value = serde_json::from_slice(&head.body).unwrap();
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
}

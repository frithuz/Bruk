//! A private loopback OTLP endpoint for one packaged Dev scenario.
use std::{
    fs,
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use factory_module_api::CancelToken;
use factory_types::{ChildCommand, PipedChild, kill_process_tree, terminate_process_tree};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{Receiver, Request, Response, interrupt};

#[cfg(test)]
mod tests;

const STARTUP: Duration = Duration::from_secs(15);
const FLUSH: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);
const MAX_CAPTURE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum CollectorMode {
    Export,
    /// Interrupt the real process as soon as it writes its first Logs batch.
    Interrupt,
    /// The real file exporter cannot simulate a per-batch rejection.
    Partial,
}

/// Each value is an entire OTLP request. Preserve delta windows and ordering
/// within each pipeline. No files or temporary paths outlive the endpoint.
#[derive(Default)]
pub struct CollectorCapture {
    pub logs: Vec<Value>,
    pub traces: Vec<Value>,
    pub metrics: Vec<Value>,
}

impl CollectorCapture {
    pub fn into_batches(self) -> Vec<Value> {
        self.logs
            .into_iter()
            .chain(self.traces)
            .chain(self.metrics)
            .collect()
    }
}

pub struct Collector {
    pub address: SocketAddr,
    endpoint: Endpoint,
}

enum Endpoint {
    Contrib(Monitor),
    Partial(Receiver),
}

impl Collector {
    pub fn start(mode: CollectorMode) -> Result<Self> {
        ensure!(!interrupt::cancelled(), "Collector cancelled");
        if mode == CollectorMode::Partial {
            let receiver = Receiver::listen(0, 8 * 1024 * 1024, |request, _| {
                partial_batch(request)?;
                Ok(Response::json(
                    200,
                    &json!({
                        "partialSuccess": {
                            "rejectedLogRecords": "1",
                            "errorMessage": "PRIVATE-REASON"
                        }
                    }),
                ))
            })?;
            return Ok(Self {
                address: receiver.address,
                endpoint: Endpoint::Partial(receiver),
            });
        }

        let process = Process::start(pinned(), STARTUP)?;
        Ok(Self {
            address: process.address,
            endpoint: Endpoint::Contrib(Monitor::start(process, mode)?),
        })
    }

    /// Stop accepting new deliveries, require an orderly flush, and return
    /// only the captured requests. Dropping early aborts the entire fixture.
    pub fn finish(self) -> Result<CollectorCapture> {
        match self.endpoint {
            Endpoint::Contrib(monitor) => monitor.finish(),
            Endpoint::Partial(receiver) => {
                let requests = receiver.into_requests()?;
                ensure!(!requests.is_empty(), "missing partial rejection request");
                let logs = requests
                    .iter()
                    .map(|r| partial_batch(r))
                    .collect::<Result<_>>()?;
                Ok(CollectorCapture {
                    logs,
                    ..Default::default()
                })
            }
        }
    }
}

fn pinned() -> ChildCommand {
    ChildCommand::new(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../node_modules/.bin/otelcol-contrib"),
    )
}

fn partial_batch(request: &Request) -> Result<Value> {
    ensure!(
        request.method == "POST" && request.path == "/v1/logs",
        "unexpected partial rejection endpoint"
    );
    let batch = batch(&request.body, "resourceLogs")?;
    let mut count = 0;
    for resource in batch["resourceLogs"]
        .as_array()
        .context("missing resource logs")?
    {
        for group in resource["scopeLogs"]
            .as_array()
            .context("missing scope logs")?
        {
            let records = group["logRecords"]
                .as_array()
                .context("missing log records")?;
            ensure!(records.iter().all(Value::is_object), "invalid log record");
            count += records.len();
        }
    }
    ensure!(count > 0, "cannot reject a record in an empty batch");
    Ok(batch)
}

fn batch(raw: &[u8], field: &str) -> Result<Value> {
    let value: Value = serde_json::from_slice(raw).context("invalid Collector JSON")?;
    ensure!(
        value.as_object().is_some_and(|fields| fields.len() == 1) && value[field].is_array(),
        "unexpected Collector signal"
    );
    Ok(value)
}

fn config(address: SocketAddr) -> Value {
    let mut config = json!({
        "receivers": {"otlp": {"protocols": {"http": {"endpoint": address.to_string()}}}},
        "service": {"telemetry": {"metrics": {"level": "none"}, "logs": {"level": "warn"}}}
    });
    for signal in ["logs", "traces", "metrics"] {
        let exporter = format!("file/{signal}");
        config["exporters"][&exporter] = json!({
            "path": format!("{signal}.jsonl"), "format": "json", "flush_interval": "25ms"
        });
        config["service"]["pipelines"][signal] =
            json!({"receivers":["otlp"], "exporters":[exporter]});
    }
    config
}

/// A first-write interruption must run while the desktop is still sending.
/// Keep the cleanup guard on the monitor thread so an interrupted Collector
/// and its capture directory disappear even before the desktop returns.
struct Monitor {
    finish: CancelToken,
    abort: CancelToken,
    worker: Option<JoinHandle<Result<CollectorCapture>>>,
}

impl Monitor {
    fn start(process: Process, mode: CollectorMode) -> Result<Self> {
        let finish = CancelToken::new();
        let abort = CancelToken::new();
        let done = finish.clone();
        let stop = abort.clone();
        let worker = thread::Builder::new().spawn(move || process.run(mode, done, stop))?;
        Ok(Self {
            finish,
            abort,
            worker: Some(worker),
        })
    }

    fn finish(mut self) -> Result<CollectorCapture> {
        self.finish.cancel();
        self.worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| anyhow!("Collector monitor panicked"))?
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.abort.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Process {
    child: PipedChild,
    root: TempDir,
    address: SocketAddr,
    drained: mpsc::Receiver<()>,
}

impl Drop for Process {
    fn drop(&mut self) {
        // Even a failed launcher can leave children holding its pipes open.
        // The leader stays unreaped until the whole owned group is stopped.
        kill_process_tree(self.child.pid());
        let _ = self.child.wait_timeout(Duration::from_secs(2));
        let _ = self.drained.recv_timeout(Duration::from_secs(1));
    }
}

impl Process {
    fn start(command: ChildCommand, timeout: Duration) -> Result<Self> {
        let process = Self::spawn(command)?;
        let deadline = Instant::now() + timeout;
        loop {
            process.running()?;
            ensure!(Instant::now() < deadline, "Collector startup timed out");
            if TcpStream::connect_timeout(&process.address, POLL).is_ok() {
                process.running()?;
                return Ok(process);
            }
            process.child.wait_timeout(POLL)?;
        }
    }

    fn spawn(command: ChildCommand) -> Result<Self> {
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let reservation = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = reservation.local_addr()?;
        fs::write(
            root.path().join("otel.yaml"),
            serde_json::to_vec(&config(address))?,
        )?;
        let command = command
            .arg("--config=otel.yaml")
            .env_clear()
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("PATH", "/usr/bin:/bin")
            .env("GOMAXPROCS", "2")
            .current_dir(root.path())
            .new_session()
            .timeout(Duration::from_secs(180))
            .grace(Duration::ZERO);
        drop(reservation);
        let child = command.spawn_piped().context(
            "cannot start workspace Collector Contrib, run pnpm install --frozen-lockfile",
        )?;
        let (sender, drained) = mpsc::channel();
        let mut process = Self {
            child,
            root,
            address,
            drained,
        };
        drop(process.child.stdin.take());
        // Suppress diagnostics that can contain private paths or payloads.
        // Closing both senders signals that both drains have reached EOF.
        let mut stdout = process.child.stdout.take().unwrap();
        let mut stderr = process.child.stderr.take().unwrap();
        let out = sender.clone();
        thread::Builder::new().spawn(move || {
            let _ = io::copy(&mut stdout, &mut io::sink());
            drop(out);
        })?;
        thread::Builder::new().spawn(move || {
            let _ = io::copy(&mut stderr, &mut io::sink());
            drop(sender);
        })?;
        Ok(process)
    }

    fn running(&self) -> Result<()> {
        ensure!(!interrupt::cancelled(), "Collector cancelled");
        ensure!(!self.child.timed_out(), "Collector lifetime exceeded");
        ensure!(
            self.child.try_wait()?.is_none(),
            "Collector exited unexpectedly"
        );
        Ok(())
    }

    fn run(
        self,
        mode: CollectorMode,
        finish: CancelToken,
        abort: CancelToken,
    ) -> Result<CollectorCapture> {
        let logs = self.root.path().join("logs.jsonl");
        let mut finish_requested = None;
        loop {
            self.running()?;
            ensure!(!abort.is_cancelled(), "Collector cancelled");
            if mode == CollectorMode::Interrupt {
                if logs.metadata().is_ok_and(|m| m.len() > 0) {
                    break;
                }
                if finish.is_cancelled() {
                    // The caller can finish just before the file exporter flushes.
                    let start = finish_requested.get_or_insert_with(Instant::now);
                    ensure!(
                        start.elapsed() < Duration::from_secs(1),
                        "Collector never wrote Logs"
                    );
                }
            } else if finish.is_cancelled() {
                break;
            }
            abort.wait_timeout(POLL);
        }
        self.flush(&abort, FLUSH)?;
        let mut budget = MAX_CAPTURE;
        let mut read = |signal: &str, field: &str| {
            let path = self.root.path().join(format!("{signal}.jsonl"));
            read_batches(&path, field, &mut budget)
        };
        let capture = CollectorCapture {
            logs: read("logs", "resourceLogs")?,
            traces: read("traces", "resourceSpans")?,
            metrics: read("metrics", "resourceMetrics")?,
        };
        ensure!(
            mode != CollectorMode::Interrupt || !capture.logs.is_empty(),
            "missing interrupted Logs"
        );
        Ok(capture)
    }

    fn flush(&self, abort: &CancelToken, timeout: Duration) -> Result<()> {
        terminate_process_tree(self.child.pid());
        let deadline = Instant::now() + timeout;
        loop {
            ensure!(
                !interrupt::cancelled() && !abort.is_cancelled(),
                "Collector cancelled"
            );
            ensure!(Instant::now() < deadline, "Collector flush timed out");
            if let Some(status) = self.child.wait_timeout(POLL)? {
                ensure!(
                    status.success() && !self.child.timed_out(),
                    "Collector did not flush"
                );
                return Ok(());
            }
        }
    }
}

fn read_batches(path: &Path, field: &str, budget: &mut u64) -> Result<Vec<Value>> {
    let input = match fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let metadata = input.metadata()?;
    ensure!(metadata.is_file(), "invalid Collector output file");
    ensure!(metadata.len() <= *budget, "Collector capture too large");
    let mut body = String::new();
    input.take(*budget + 1).read_to_string(&mut body)?;
    *budget = budget
        .checked_sub(body.len() as u64)
        .context("Collector capture too large")?;
    body.lines()
        .map(|line| batch(line.as_bytes(), field))
        .collect()
}

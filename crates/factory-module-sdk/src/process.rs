//! Bruk owns the child. Each pipe does one synchronous, bounded transfer at
//! a time so the module's reader or writer supplies the backpressure.

use std::{
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use factory_module_api::{
    CancelRegistration, CancelToken,
    services::{
        PipedProcess, ProcessError, ProcessExit, ProcessOutput, ProcessService, ProcessSpec,
    },
};
use factory_module_protocol::{Callback, MAX_CHUNK, MAX_FRAME, MAX_ID, Peer, RpcError};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

pub(super) struct Process(pub Peer);

const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

fn deadline(spec: &ProcessSpec) -> Duration {
    // A quiet agent can stay connected between turns. Leave the host time
    // to stop the group and return its typed timeout before the RPC expires.
    Duration::from_secs(spec.timeout_secs.unwrap_or(24 * 60 * 60)).saturating_add(CONTROL_TIMEOUT)
}

fn failure(error: RpcError) -> ProcessError {
    if error.code == RpcError::cancelled().code {
        return ProcessError::Cancelled;
    }
    error.decode().unwrap_or_else(|| ProcessError::Io {
        message: error.to_string(),
    })
}

fn arguments(spec: &ProcessSpec) -> Result<Value, ProcessError> {
    // Each byte takes at least two characters in a JSON array. Avoid
    // materializing an oversized array even before the frame size check.
    if spec
        .stdin_bytes
        .as_ref()
        .is_some_and(|b| b.len() > MAX_FRAME / 2)
    {
        return Err(ProcessError::InvalidSpec {
            message: "Process input is too large. Use a piped process instead.".into(),
        });
    }
    let encoded = serde_json::to_value(spec).map_err(|_| ProcessError::InvalidSpec {
        message: "Cannot encode the process path".into(),
    })?;
    let mut args = json!({});
    args["spec"] = encoded;
    Ok(args)
}

impl ProcessService for Process {
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        self.0
            .request(
                "host.process.run",
                arguments(&spec)?,
                cancel,
                deadline(&spec),
            )
            .map_err(failure)
    }

    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError> {
        self.0
            .request(
                "host.process.login_shell_path",
                json!({}),
                &CancelToken::new(),
                CONTROL_TIMEOUT,
            )
            .map_err(failure)
    }

    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.spawn(spec, cancel, None)
    }

    fn spawn_piped_with_exit(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        #[derive(Deserialize)]
        struct Exit {
            pid: u32,
            status: Option<ProcessExit>,
        }
        // The host can observe exit even before returning the spawn reply.
        // Retire the callback on first delivery, independently of wait().
        let report = Mutex::new(Some(report));
        let done = CancelToken::new();
        let retire = done.clone();
        let callback = self
            .0
            .callbacks()
            .register("callback.exit", &done, move |value| {
                let exit: Exit = serde_json::from_value(value).map_err(|_| RpcError::invalid())?;
                let report = report
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or_else(RpcError::invalid)?;
                retire.cancel();
                report(exit.pid, exit.status);
                Ok(Value::Null)
            })
            .map_err(failure)?;
        self.spawn(spec, cancel, Some(callback))
    }
}

#[derive(Deserialize)]
struct Spawned {
    pid: u32,
    child: u64,
    stdin: u64,
    stdout: u64,
    stderr: u64,
}

impl Spawned {
    fn valid(&self) -> bool {
        let ids = [self.child, self.stdin, self.stdout, self.stderr];
        ids.iter()
            .enumerate()
            .all(|(i, id)| (1..=MAX_ID).contains(id) && !ids[..i].contains(id))
    }
}

impl Process {
    fn spawn(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        exit: Option<Callback>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let mut args = arguments(&spec)?;
        if let Some(callback) = &exit {
            args["exit"] = callback.id().into();
        }
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        // Don't abandon a successful spawn reply if cancellation races it.
        // Take ownership first, then close the child if cancellation won.
        let result = self
            .0
            .call(
                "host.process.spawn_piped",
                args,
                &CancelToken::new(),
                CONTROL_TIMEOUT,
            )
            .inspect_err(|error| {
                if error.code == RpcError::timeout().code {
                    // No handles to close. Disconnect to revoke the child.
                    self.0.close();
                }
            })
            .map_err(failure)?;
        let Some(handles) = result
            .is_object()
            .then(|| serde_json::from_value::<Spawned>(result).ok())
            .flatten()
            .filter(Spawned::valid)
        else {
            self.0.close();
            return Err(failure(RpcError::protocol()));
        };
        let remote = Arc::new(Remote {
            peer: self.0.clone(),
            child: handles.child,
            timeout: deadline(&spec),
            stop: CancelToken::new(),
            closed: AtomicBool::new(false),
        });
        let target = remote.clone();
        let child = Child {
            remote,
            pid: handles.pid,
            stdin: AtomicU64::new(handles.stdin),
            stdout: AtomicU64::new(handles.stdout),
            stderr: AtomicU64::new(handles.stderr),
            _exit: exit,
            _cancel: cancel.on_cancel(move || target.cancel()),
        };
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        Ok(Box::new(child))
    }
}

// Kept by taken pipes so dropping the child can wake blocked I/O even if
// the module moved a pipe to another thread.
struct Remote {
    peer: Peer,
    child: u64,
    timeout: Duration,
    stop: CancelToken,
    closed: AtomicBool,
}

impl Remote {
    fn control(&self, method: &str, handle: u64) -> Result<(), RpcError> {
        self.peer.request(
            method,
            json!({"handle": handle}),
            &CancelToken::new(),
            CONTROL_TIMEOUT,
        )
    }

    fn cancel(self: Arc<Self>) {
        self.stop.cancel();
        // A cancellation notification runs hooks on the protocol reader.
        // Let it return to processing replies before waiting for ours.
        let peer = self.peer.clone();
        if thread::Builder::new()
            .name("module process stop".into())
            .spawn(move || {
                // The host may already have revoked this session's children.
                if !self.closed.load(Ordering::Acquire)
                    && let Err(error) = self.control("host.process.terminate", self.child)
                    && error.code != RpcError::invalid().code
                    && !self.closed.load(Ordering::Acquire)
                {
                    self.peer.close();
                }
            })
            .is_err()
        {
            peer.close();
        }
    }

    fn close(&self, handle: u64) {
        if let Err(error) = self.control("host.process.close", handle)
            && error.code != RpcError::invalid().code
        {
            // A lost close could strand a child or keep stdin open.
            self.peer.close();
        }
    }
}

struct Child {
    remote: Arc<Remote>,
    pid: u32,
    stdin: AtomicU64,
    stdout: AtomicU64,
    stderr: AtomicU64,
    _exit: Option<Callback>,
    _cancel: CancelRegistration,
}

impl Child {
    fn take(&self, slot: &AtomicU64) -> Option<Pipe> {
        // Handle zero is reserved, so it can mark an already-taken pipe.
        let handle = slot.swap(0, Ordering::Relaxed);
        (handle != 0).then(|| Pipe {
            remote: self.remote.clone(),
            handle,
            eof: false,
            failed: false,
        })
    }

    fn status<T: DeserializeOwned>(
        &self,
        method: &str,
        timeout: Duration,
    ) -> Result<T, ProcessError> {
        self.remote
            .peer
            .request(
                method,
                json!({"handle": self.remote.child}),
                &self.remote.stop,
                timeout,
            )
            .map_err(failure)
    }
}

impl PipedProcess for Child {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn take_stdin(&self) -> Option<Box<dyn Write + Send>> {
        self.take(&self.stdin).map(|p| Box::new(p) as _)
    }

    fn take_stdout(&self) -> Option<Box<dyn Read + Send>> {
        self.take(&self.stdout).map(|p| Box::new(p) as _)
    }

    fn take_stderr(&self) -> Option<Box<dyn Read + Send>> {
        self.take(&self.stderr).map(|p| Box::new(p) as _)
    }

    fn wait(&self) -> Result<ProcessExit, ProcessError> {
        self.status("host.process.wait", self.remote.timeout)
    }

    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
        self.status("host.process.try_wait", CONTROL_TIMEOUT)
    }

    fn terminate(&self) -> Result<(), ProcessError> {
        self.remote
            .control("host.process.terminate", self.remote.child)
            .map_err(failure)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.remote.closed.store(true, Ordering::Release);
        self.remote.stop.cancel();
        self.remote.close(self.remote.child);
    }
}

struct Pipe {
    remote: Arc<Remote>,
    handle: u64,
    eof: bool,
    failed: bool,
}

impl Pipe {
    fn transfer<T: DeserializeOwned>(&mut self, method: &str, args: Value) -> io::Result<T> {
        if self.failed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        // Until a valid acknowledgement arrives, assume that an unknown
        // number of bytes was transferred. Never resume a damaged stream.
        self.failed = true;
        self.remote
            .peer
            .request(method, args, &self.remote.stop, self.remote.timeout)
            .map_err(|e| io::Error::other(failure(e)))
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.eof {
            return Ok(0);
        }
        let size = buf.len().min(MAX_CHUNK);
        let data: String = self.transfer(
            "host.process.read",
            json!({"handle": self.handle, "size": size}),
        )?;
        let count = STANDARD
            .decode_slice(data, &mut buf[..size])
            .map_err(|_| io::ErrorKind::InvalidData)?;
        self.eof = count == 0;
        self.failed = false;
        Ok(count)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let bytes = &buf[..buf.len().min(MAX_CHUNK)];
        let count: usize = self.transfer(
            "host.process.write",
            json!({"handle": self.handle, "data": STANDARD.encode(bytes)}),
        )?;
        if count > bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.failed = false;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Writes are acknowledged directly by the host's unbuffered pipe.
        Ok(())
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if !self.remote.closed.load(Ordering::Acquire) {
            self.remote.close(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(3);

    fn connect(
        handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Result<Value, RpcError>
        + Send
        + Sync
        + 'static,
    ) -> (Peer, Process) {
        let (host_in, module_out) = io::pipe().unwrap();
        let (module_in, host_out) = io::pipe().unwrap();
        let host = Peer::start(host_in, host_out, handler);
        let module = Peer::start(module_in, module_out, |peer, method, params, _| {
            peer.callbacks().dispatch(method, params)
        });
        (host, Process(module))
    }

    fn handles() -> Value {
        json!({"pid": 42, "child": 1, "stdin": 2, "stdout": 3, "stderr": 4})
    }

    #[test]
    fn exit_can_call_the_host_before_spawn_returns_and_is_retired_immediately() {
        let (tx, rx) = mpsc::channel();
        let (host, service) = connect(move |peer, method, params, cancel| match method {
            "host.process.spawn_piped" => {
                let args = json!({"handle":params["exit"],"value":{"pid":42,"status":null}});
                tx.send(args.clone()).unwrap();
                peer.request::<()>("callback.exit", args, cancel, WAIT)?;
                Ok(handles())
            }
            "host.process.login_shell_path" => Ok(json!(["/agent/bin"])),
            "host.process.close" => Ok(Value::Null),
            _ => Err(RpcError::unknown()),
        });
        let (tx, reports) = mpsc::channel();
        let nested = Process(service.0.clone());
        let child = service
            .spawn_piped_with_exit(
                ProcessSpec::new("tool"),
                &CancelToken::new(),
                Box::new(move |pid, status| {
                    tx.send((pid, status, nested.login_shell_path().unwrap()))
                        .unwrap();
                }),
            )
            .unwrap();
        assert_eq!(
            reports.recv_timeout(WAIT).unwrap(),
            (child.pid(), None, vec![PathBuf::from("/agent/bin")])
        );
        let args = rx.recv_timeout(WAIT).unwrap();
        assert_eq!(
            host.call("callback.exit", args, &CancelToken::new(), WAIT),
            Err(RpcError::invalid())
        );
        // A one-shot callback must give back its registry slot even if the
        // exited child and its pipes are kept indefinitely.
        let _leases: Vec<_> = (0..factory_module_protocol::MAX_PENDING)
            .map(|_| {
                service
                    .0
                    .callbacks()
                    .register("callback.exit", &CancelToken::new(), Ok)
                    .unwrap()
            })
            .collect();
    }

    #[test]
    fn cancellation_racing_a_spawn_closes_the_published_child_and_retires_the_callback() {
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let (tx, closed) = mpsc::channel();
        let (host, service) = connect(move |_, method, params, _| match method {
            "host.process.spawn_piped" => {
                tx.send(params["exit"].clone()).unwrap();
                stop.cancel();
                Ok(handles())
            }
            "host.process.terminate" => Ok(Value::Null),
            "host.process.close" => {
                tx.send(params).unwrap();
                Ok(Value::Null)
            }
            _ => Err(RpcError::unknown()),
        });
        let result =
            service.spawn_piped_with_exit(ProcessSpec::new("tool"), &cancel, Box::new(|_, _| {}));
        assert!(matches!(result, Err(ProcessError::Cancelled)));
        let handle = closed.recv_timeout(WAIT).unwrap();
        assert_eq!(closed.recv_timeout(WAIT).unwrap(), json!({"handle": 1}));
        let args = json!({"handle": handle, "value":{"pid":42,"status":null}});
        assert_eq!(
            host.call("callback.exit", args, &CancelToken::new(), WAIT),
            Err(RpcError::invalid())
        );
    }

    #[test]
    fn partial_writes_and_short_reads_stop_at_the_first_invalid_ack_or_eof() {
        let (tx, calls) = mpsc::channel();
        let (_host, service) = connect(move |_, method, params, _| {
            match method {
                "host.process.spawn_piped" => return Ok(handles()),
                "host.process.close" => return Ok(Value::Null),
                "host.process.read" | "host.process.write" => {}
                _ => return Err(RpcError::unknown()),
            }
            tx.send(params.clone()).unwrap();
            Ok(match params["handle"].as_u64() {
                Some(2) if params["data"] == "AP8=" => json!(1),
                Some(2) => json!(2), // More than the remaining byte.
                Some(3) => json!(""),
                Some(4) => json!("AP8="), // More than the requested byte.
                _ => return Err(RpcError::invalid()),
            })
        });
        let child = service
            .spawn_piped(ProcessSpec::new("tool"), &CancelToken::new())
            .unwrap();
        let mut stdin = child.take_stdin().unwrap();
        let mut stdout = child.take_stdout().unwrap();
        let mut stderr = child.take_stderr().unwrap();
        assert!(
            child.take_stdin().is_none()
                && child.take_stdout().is_none()
                && child.take_stderr().is_none()
        );
        assert_eq!(stdin.write(&[]).unwrap(), 0);
        assert_eq!(
            stdin.write_all(&[0, 255]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            stdin.write(&[1]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(stdout.read(&mut []).unwrap(), 0);
        assert_eq!(stdout.read(&mut vec![0; MAX_CHUNK + 1]).unwrap(), 0);
        assert_eq!(stdout.read(&mut [0]).unwrap(), 0);
        assert_eq!(
            stderr.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            stderr.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            calls.try_iter().collect::<Vec<_>>(),
            [
                json!({"handle": 2, "data":"AP8="}),
                json!({"handle": 2, "data":"/w=="}),
                json!({"handle": 3, "size": MAX_CHUNK}),
                json!({"handle": 4, "size": 1}),
            ]
        );
    }

    #[test]
    fn dropping_a_child_interrupts_a_taken_pipe_and_only_releases_it_once() {
        let (tx, calls) = mpsc::channel();
        let (_host, service) = connect(move |_, method, params, cancel| match method {
            "host.process.spawn_piped" => Ok(handles()),
            "host.process.read" => {
                tx.send(params).unwrap();
                cancel.wait_timeout(WAIT);
                Ok(json!(""))
            }
            "host.process.close" => {
                tx.send(params).unwrap();
                Ok(Value::Null)
            }
            _ => Err(RpcError::unknown()),
        });
        let child = service
            .spawn_piped(ProcessSpec::new("tool"), &CancelToken::new())
            .unwrap();
        let mut stdout = child.take_stdout().unwrap();
        let reader = thread::spawn(move || stdout.read(&mut [0]));
        assert_eq!(
            calls.recv_timeout(WAIT).unwrap(),
            json!({"handle":3, "size":1})
        );
        drop(child);
        assert!(reader.join().unwrap().is_err());
        assert_eq!(calls.try_iter().collect::<Vec<_>>(), [json!({"handle":1})]);
    }

    #[test]
    fn cancelling_an_outer_request_wakes_wait_and_leaves_the_reader_available() {
        let (host_in, module_out) = io::pipe().unwrap();
        let (module_in, host_out) = io::pipe().unwrap();
        let (waiting, started) = mpsc::channel();
        let (stopped, terminated) = mpsc::channel();
        let host = Peer::start(
            host_in,
            host_out,
            move |peer, method, params, cancel| match method {
                "host.process.spawn_piped" => Ok(handles()),
                "host.process.wait" => {
                    waiting.send(cancel.clone()).unwrap();
                    cancel.wait_timeout(WAIT);
                    Err(RpcError::cancelled())
                }
                "host.process.terminate" => {
                    // This nested call would deadlock if the cancellation hook
                    // waited for a termination acknowledgement on the reader.
                    peer.request::<()>("probe", json!({}), cancel, WAIT)?;
                    stopped.send(params).unwrap();
                    Ok(Value::Null)
                }
                "host.process.close" => Ok(Value::Null),
                _ => Err(RpcError::unknown()),
            },
        );
        let (send, children) = mpsc::channel();
        let _module = Peer::start(module_in, module_out, move |peer, method, _, cancel| {
            if method == "probe" {
                return Ok(Value::Null);
            }
            let child = Process(peer.clone())
                .spawn_piped(ProcessSpec::new("tool"), cancel)
                .unwrap();
            let status = child.wait();
            send.send((child, status)).unwrap();
            Ok(Value::Null)
        });
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        let caller = host.clone();
        let request = thread::spawn(move || caller.call("start", json!({}), &stop, WAIT));
        let wait = started.recv_timeout(WAIT).unwrap();
        cancel.cancel();
        assert_eq!(request.join().unwrap(), Err(RpcError::cancelled()));
        let (_child, status) = children.recv_timeout(WAIT).unwrap();
        assert_eq!(status, Err(ProcessError::Cancelled));
        assert!(wait.wait_timeout(WAIT));
        assert_eq!(terminated.recv_timeout(WAIT).unwrap(), json!({"handle": 1}));
    }
}

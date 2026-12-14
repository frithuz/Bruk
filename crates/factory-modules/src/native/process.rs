//! One connection owns its child handles. Only the host process service
//! constructs environments, starts process groups and supervises their exit.
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use factory_module_api::{
    CancelRegistration, CancelToken, ModuleContext,
    services::{PipedProcess, ProcessEnvMode, ProcessError, ProcessSpec},
};
use factory_module_protocol::{MAX_CHUNK, MAX_FRAME, MAX_ID, MAX_PENDING, Peer, RpcError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{environment::SessionEnvRegistry, lock};

const EXIT_TIMEOUT: Duration = Duration::from_secs(30);
type Child = Arc<dyn PipedProcess>;

enum Stream {
    Reader(Box<dyn Read + Send>),
    Writer(Box<dyn Write + Send>),
}

struct Pipe {
    owner: Child,
    stream: Mutex<Stream>,
}

#[derive(Default)]
struct Registry {
    last: u64,
    closed: bool,
    // Reserve four consecutive IDs per child before starting it. None is a
    // reservation and cannot be used by a request racing the spawn.
    children: HashMap<u64, Option<Child>>,
    pipes: HashMap<u64, Arc<Pipe>>,
    sessions: HashMap<u64, CancelRegistration>,
}

impl Registry {
    fn reserve(&mut self) -> Result<u64, RpcError> {
        if self.closed {
            return Err(RpcError::disconnected());
        }
        if self.last > MAX_ID - 4 || self.children.len() >= MAX_PENDING {
            return Err(RpcError::busy());
        }
        let id = self.last + 1;
        self.last += 4;
        self.children.insert(id, None);
        Ok(id)
    }

    fn release(&mut self, id: u64) -> (Option<Child>, [Option<Arc<Pipe>>; 3]) {
        self.sessions.remove(&id);
        let child = self.children.remove(&id).flatten();
        let pipes = [id + 1, id + 2, id + 3].map(|key| self.pipes.remove(&key));
        (child, pipes)
    }
}

#[derive(Default)]
pub(super) struct Processes(Arc<Mutex<Registry>>);

fn failure(error: ProcessError) -> RpcError {
    match error {
        ProcessError::Cancelled => RpcError::cancelled(),
        error => RpcError::typed(&error),
    }
}

fn io_error(error: io::Error) -> RpcError {
    failure(ProcessError::Io {
        message: error.to_string(),
    })
}

fn reply(result: Result<impl Serialize, ProcessError>) -> Result<Value, RpcError> {
    serde_json::to_value(result.map_err(failure)?).map_err(|_| RpcError::protocol())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    spec: ProcessSpec,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    spec: ProcessSpec,
    exit: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handle {
    handle: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadChunk {
    handle: u64,
    size: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteChunk {
    handle: u64,
    data: String,
}

fn args<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|_| RpcError::invalid())
}

// Host termination signals the group immediately. The supervisor owns the
// grace period, escalation and reaping. Never wait from the protocol reader.
fn interrupt(child: &Child, cancel: &CancelToken) -> factory_module_api::CancelRegistration {
    let child = child.clone();
    cancel.on_cancel(move || {
        let _ = child.terminate();
    })
}

impl Processes {
    pub(super) fn shutdown(&self) {
        let (children, pipes) = {
            let mut registry = lock(&self.0);
            registry.closed = true;
            registry.sessions.clear();
            (
                std::mem::take(&mut registry.children),
                std::mem::take(&mut registry.pipes),
            )
        };
        drop(pipes);
        for child in children.into_values().flatten() {
            let _ = child.terminate();
        }
    }

    fn spawn(
        &self,
        ctx: &ModuleContext,
        environments: &SessionEnvRegistry,
        peer: &Peer,
        Spawn { spec, exit }: Spawn,
        cancel: &CancelToken,
    ) -> Result<Value, RpcError> {
        if exit.is_some_and(|handle| !(1..=MAX_ID).contains(&handle)) {
            return Err(RpcError::invalid());
        }
        let id = lock(&self.0).reserve()?;
        let session = match &spec.env_mode {
            ProcessEnvMode::Session(token) => Some(environments.retired(ctx.module_id(), token)),
            _ => None,
        };
        let launched = if let Some(handle) = exit {
            let peer = peer.clone();
            let stop = cancel.clone();
            ctx.process().spawn_piped_with_exit(
                spec,
                cancel,
                Box::new(move |pid, status| {
                    let params = json!({"handle":handle,"value":{"pid":pid,"status":status}});
                    // Exit observation is diagnostic. A missed acknowledgement
                    // must not prevent the supervised child from being reaped.
                    let _ = peer.request::<()>("callback.exit", params, &stop, EXIT_TIMEOUT);
                }),
            )
        } else {
            ctx.process().spawn_piped(spec, cancel)
        };
        let result = launched
            .map_err(failure)
            .and_then(|child| self.publish(id, child));
        if result.is_err() {
            lock(&self.0).children.remove(&id);
            return result;
        }
        // The process service stops the child on cancellation or session
        // retirement. Also retire every handle, even when the provider
        // retains the pipes or never receives the spawn reply.
        let retire = |token: &CancelToken| {
            let registry = Arc::downgrade(&self.0);
            token.on_cancel(move || {
                if let Some(registry) = registry.upgrade() {
                    let released = lock(&registry).release(id);
                    drop(released);
                }
            })
        };
        retire(cancel).keep();
        if let Some(session) = session {
            let watch = retire(&session);
            let mut registry = lock(&self.0);
            if !registry.children.contains_key(&id) {
                return Err(RpcError::cancelled());
            }
            registry.sessions.insert(id, watch);
        }
        result
    }

    fn publish(&self, id: u64, process: Box<dyn PipedProcess>) -> Result<Value, RpcError> {
        let missing = || {
            failure(ProcessError::Io {
                message: "Missing child pipe".into(),
            })
        };
        let streams = [
            Stream::Writer(process.take_stdin().ok_or_else(missing)?),
            Stream::Reader(process.take_stdout().ok_or_else(missing)?),
            Stream::Reader(process.take_stderr().ok_or_else(missing)?),
        ];
        let pid = process.pid();
        let child = Child::from(process);
        let mut registry = lock(&self.0);
        let slot = registry
            .children
            .get_mut(&id)
            .ok_or_else(RpcError::disconnected)?;
        *slot = Some(child.clone());
        let [stdin, stdout, stderr] = [id + 1, id + 2, id + 3];
        for (key, stream) in [stdin, stdout, stderr].into_iter().zip(streams) {
            registry.pipes.insert(
                key,
                Arc::new(Pipe {
                    owner: child.clone(),
                    stream: Mutex::new(stream),
                }),
            );
        }
        Ok(json!({"pid":pid,"child":id,"stdin":stdin,"stdout":stdout,"stderr":stderr}))
    }

    fn close(&self, handle: u64) -> Result<Value, RpcError> {
        let mut registry = lock(&self.0);
        if let Some(pipe) = registry.pipes.remove(&handle) {
            drop(registry);
            // An in-flight syscall still holds the pipe. Closing this last
            // handle must interrupt it, even if the other end never writes.
            if Arc::strong_count(&pipe) > 1 {
                pipe.owner.terminate().map_err(failure)?;
            }
        } else if registry.children.get(&handle).is_some_and(Option::is_some) {
            let (child, pipes) = registry.release(handle);
            drop(registry);
            drop(pipes);
            // Dropping the last child reference stops a running process.
            // A blocked wait or pipe operation can keep a reference alive.
            if let Some(child) = child
                && Arc::strong_count(&child) > 1
            {
                child.terminate().map_err(failure)?;
            }
        } else {
            return Err(RpcError::invalid());
        }
        Ok(Value::Null)
    }

    fn with_pipe(
        &self,
        handle: u64,
        cancel: &CancelToken,
        operation: impl FnOnce(&mut Stream) -> Result<Value, RpcError>,
    ) -> Result<Value, RpcError> {
        let pipe = lock(&self.0)
            .pipes
            .get(&handle)
            .cloned()
            .ok_or_else(RpcError::invalid)?;
        // Never queue multiple chunks for a pipe. The owner must await
        // each acknowledgement, but other streams remain independent.
        let mut stream = pipe.stream.try_lock().map_err(|_| RpcError::busy())?;
        let _hook = interrupt(&pipe.owner, cancel);
        operation(&mut stream)
    }

    pub(super) fn dispatch(
        &self,
        ctx: &ModuleContext,
        environments: &SessionEnvRegistry,
        peer: &Peer,
        method: &str,
        params: Value,
        cancel: &CancelToken,
    ) -> Result<Value, RpcError> {
        if !params.is_object() || (params.get("spec").is_some() && !params["spec"].is_object()) {
            return Err(RpcError::invalid());
        }
        match method {
            "host.process.run" => {
                let Run { spec } = args(params)?;
                let output = ctx.process().run(spec, cancel).map_err(failure)?;
                // Account for JSON escaping and reserve room for the RPC envelope.
                let limit = MAX_FRAME - 64;
                if output.stdout.len() + output.stderr.len() > limit
                    || serde_json::to_vec(&output)
                        .map_err(|_| RpcError::protocol())?
                        .len()
                        > limit
                {
                    return Err(failure(ProcessError::Io {
                        message: "Process output exceeds the module frame limit".into(),
                    }));
                }
                reply(Ok(output))
            }
            "host.process.spawn_piped" => {
                self.spawn(ctx, environments, peer, args(params)?, cancel)
            }
            "host.process.login_shell_path" => {
                if params != json!({}) {
                    return Err(RpcError::invalid());
                }
                reply(ctx.process().login_shell_path())
            }
            "host.process.close" => self.close(args::<Handle>(params)?.handle),
            "host.process.wait" | "host.process.try_wait" | "host.process.terminate" => {
                let Handle { handle } = args(params)?;
                let child = lock(&self.0)
                    .children
                    .get(&handle)
                    .cloned()
                    .flatten()
                    .ok_or_else(RpcError::invalid)?;
                match method {
                    "host.process.wait" => {
                        let _hook = interrupt(&child, cancel);
                        reply(child.wait())
                    }
                    "host.process.try_wait" => reply(child.try_wait()),
                    _ => reply(child.terminate()),
                }
            }
            "host.process.read" => {
                let ReadChunk { handle, size } = args(params)?;
                if !(1..=MAX_CHUNK).contains(&size) {
                    return Err(RpcError::invalid());
                }
                self.with_pipe(handle, cancel, |stream| {
                    let Stream::Reader(reader) = stream else {
                        return Err(RpcError::invalid());
                    };
                    let mut bytes = vec![0; size];
                    let count = reader.read(&mut bytes).map_err(io_error)?;
                    Ok(Value::String(STANDARD.encode(&bytes[..count])))
                })
            }
            "host.process.write" => {
                let WriteChunk { handle, data } = args(params)?;
                if data.len() > MAX_CHUNK.div_ceil(3) * 4 {
                    return Err(RpcError::invalid());
                }
                let bytes = STANDARD.decode(data).map_err(|_| RpcError::invalid())?;
                if bytes.len() > MAX_CHUNK {
                    return Err(RpcError::invalid());
                }
                self.with_pipe(handle, cancel, |stream| {
                    let Stream::Writer(writer) = stream else {
                        return Err(RpcError::invalid());
                    };
                    Ok(json!(writer.write(&bytes).map_err(io_error)?))
                })
            }
            _ => Err(RpcError::unknown()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread};

    use factory_module_api::{
        HostInfo, HostServices, ModuleId,
        services::{ProcessExit, ProcessOutput},
        testing::FakeProcessService,
    };

    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);

    struct Fixture {
        processes: Processes,
        ctx: ModuleContext,
        peer: Peer,
    }

    impl Fixture {
        fn new() -> Self {
            let service = Arc::new(FakeProcessService::new());
            service.stub_any_args(
                "agent",
                ProcessOutput::new(ProcessExit::exited(7), "é", "!"),
            );
            service.respond_with(|spec| {
                (spec.program_name() == "large")
                    .then(|| Ok(ProcessOutput::ok("\0".repeat(MAX_FRAME / 6))))
            });
            Self {
                processes: Processes::default(),
                ctx: ModuleContext::new(
                    ModuleId::from_static("example.process"),
                    HostInfo::new("test"),
                    HostServices::unavailable().with_process(service),
                ),
                peer: Peer::start(io::empty(), io::sink(), |_, _, _, _| {
                    Err(RpcError::unknown())
                }),
            }
        }

        fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
            self.processes.dispatch(
                &self.ctx,
                &SessionEnvRegistry::default(),
                &self.peer,
                method,
                params,
                &CancelToken::new(),
            )
        }

        fn spawn(&self) -> Value {
            self.call(
                "host.process.spawn_piped",
                json!({"spec":{"program":"agent"}}),
            )
            .unwrap()
        }
    }

    #[test]
    fn handles_are_scoped_typed_and_retired_as_a_group() {
        let f = Fixture::new();
        let handles = f.spawn();
        let child = json!({"handle":handles["child"]});
        let stdout = json!({"handle":handles["stdout"],"size":1});
        assert_eq!(
            Fixture::new().call("host.process.wait", child.clone()),
            Err(RpcError::invalid())
        );
        assert_eq!(
            f.call("host.process.wait", child.clone()),
            Ok(json!(ProcessExit::exited(7)))
        );
        for (method, params) in [
            (
                "host.process.read",
                json!({"handle":handles["stdin"],"size":1}),
            ),
            (
                "host.process.write",
                json!({"handle":handles["stdout"],"data":"QQ=="}),
            ),
            (
                "host.process.terminate",
                json!({"handle":handles["stderr"]}),
            ),
            ("host.process.try_wait", json!({"handle":0})),
            ("host.process.close", json!({"handle":u64::MAX})),
        ] {
            assert_eq!(f.call(method, params), Err(RpcError::invalid()));
        }
        for expected in ["ww==", "qQ==", ""] {
            assert_eq!(
                f.call("host.process.read", stdout.clone()),
                Ok(json!(expected))
            );
        }
        let stdin = json!({"handle":handles["stdin"]});
        assert_eq!(f.call("host.process.close", stdin.clone()), Ok(Value::Null));
        assert_eq!(
            f.call("host.process.close", stdin),
            Err(RpcError::invalid())
        );
        assert_eq!(f.call("host.process.close", child.clone()), Ok(Value::Null));
        let next = f.spawn();
        assert_ne!(handles["child"], next["child"]);
        assert_eq!(f.call("host.process.wait", child), Err(RpcError::invalid()));
        assert_eq!(
            f.call("host.process.read", stdout),
            Err(RpcError::invalid())
        );
    }

    #[test]
    fn validate_chunk_sizes_encoding_and_exit_handles_before_use() {
        let f = Fixture::new();
        for exit in [0, MAX_ID + 1] {
            let params = json!({"spec":{"program":"agent"},"exit":exit});
            assert_eq!(
                f.call("host.process.spawn_piped", params),
                Err(RpcError::invalid())
            );
        }
        let handles = f.spawn();
        for size in [0, MAX_CHUNK + 1] {
            let params = json!({"handle":handles["stdout"],"size":size});
            assert_eq!(
                f.call("host.process.read", params),
                Err(RpcError::invalid())
            );
        }
        for data in [
            "QQ".into(),
            "QQ==\n".into(),
            STANDARD.encode(vec![255; MAX_CHUNK + 1]),
            STANDARD.encode(vec![255; MAX_CHUNK + 4]),
        ] {
            let params = json!({"handle":handles["stdin"],"data":data});
            assert_eq!(
                f.call("host.process.write", params),
                Err(RpcError::invalid())
            );
        }
        let params = json!({"handle":handles["stdin"],"data":STANDARD.encode(vec![255;MAX_CHUNK])});
        assert_eq!(f.call("host.process.write", params), Ok(json!(MAX_CHUNK)));
        let err = f
            .call("host.process.run", json!({"spec":{"program":"large"}}))
            .unwrap_err();
        assert!(matches!(err.decode(), Some(ProcessError::Io { .. })));
    }

    #[test]
    fn reserve_before_launch_and_reclaim_a_cancelled_spawn() {
        let f = Fixture::new();
        let cancel = CancelToken::new();
        let handles = f
            .processes
            .dispatch(
                &f.ctx,
                &SessionEnvRegistry::default(),
                &f.peer,
                "host.process.spawn_piped",
                json!({"spec":{"program":"agent"}}),
                &cancel,
            )
            .unwrap();
        cancel.cancel();
        assert_eq!(
            f.call("host.process.wait", json!({"handle":handles["child"]})),
            Err(RpcError::invalid())
        );
        let mut registry = lock(&f.processes.0);
        assert!(registry.pipes.is_empty());
        for _ in 0..MAX_PENDING {
            registry.reserve().unwrap();
        }
        assert_eq!(registry.reserve(), Err(RpcError::busy()));
        registry.children.clear();
        registry.last = MAX_ID - 3;
        assert_eq!(registry.reserve(), Err(RpcError::busy()));
    }

    // Model all three blocking operations. Each holds its stream or child
    // until the host signals termination, never a registry lock.
    #[derive(Clone)]
    struct Blocked {
        entered: mpsc::Sender<()>,
        stopped: CancelToken,
    }

    impl Blocked {
        fn block(&self) {
            self.entered.send(()).unwrap();
            assert!(self.stopped.wait_timeout(LIMIT));
        }
    }

    impl Read for Blocked {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.block();
            Ok(0)
        }
    }

    impl Write for Blocked {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            self.block();
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl PipedProcess for Blocked {
        fn pid(&self) -> u32 {
            42
        }
        fn take_stdin(&self) -> Option<Box<dyn Write + Send>> {
            Some(Box::new(self.clone()))
        }
        fn take_stdout(&self) -> Option<Box<dyn Read + Send>> {
            Some(Box::new(self.clone()))
        }
        fn take_stderr(&self) -> Option<Box<dyn Read + Send>> {
            Some(Box::new(self.clone()))
        }
        fn wait(&self) -> Result<ProcessExit, ProcessError> {
            self.block();
            Ok(ProcessExit::killed(15))
        }
        fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
            Ok(self
                .stopped
                .is_cancelled()
                .then_some(ProcessExit::killed(15)))
        }
        fn terminate(&self) -> Result<(), ProcessError> {
            self.stopped.cancel();
            Ok(())
        }
    }

    fn blocked(f: &Fixture) -> (Value, mpsc::Receiver<()>) {
        let (entered, ready) = mpsc::channel();
        let id = lock(&f.processes.0).reserve().unwrap();
        let handles = f
            .processes
            .publish(
                id,
                Box::new(Blocked {
                    entered,
                    stopped: CancelToken::new(),
                }),
            )
            .unwrap();
        (handles, ready)
    }

    #[test]
    fn cancelling_a_blocked_request_interrupts_the_child_but_keeps_its_handle() {
        let f = Fixture::new();
        for method in [
            "host.process.read",
            "host.process.write",
            "host.process.wait",
        ] {
            let (handles, ready) = blocked(&f);
            let child = json!({"handle":handles["child"]});
            let params = match method {
                "host.process.read" => json!({"handle":handles["stdout"],"size":1}),
                "host.process.write" => json!({"handle":handles["stdin"],"data":"AA=="}),
                _ => child.clone(),
            };
            let cancel = CancelToken::new();
            thread::scope(|threads| {
                let caller = threads.spawn(|| {
                    f.processes.dispatch(
                        &f.ctx,
                        &SessionEnvRegistry::default(),
                        &f.peer,
                        method,
                        params,
                        &cancel,
                    )
                });
                ready.recv_timeout(LIMIT).unwrap();
                cancel.cancel();
                let _ = caller.join().unwrap();
            });
            assert_eq!(
                f.call("host.process.try_wait", child.clone()),
                Ok(json!(ProcessExit::killed(15)))
            );
            f.call("host.process.close", child).unwrap();
            assert_eq!(ready.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
    }

    #[test]
    fn shutdown_releases_all_streams_even_with_a_blocked_read_write_and_wait() {
        let f = Fixture::new();
        let (handles, ready) = blocked(&f);
        let read = json!({"handle":handles["stdout"],"size":8});
        let write = json!({"handle":handles["stdin"],"data":"AA=="});
        let wait = json!({"handle":handles["child"]});
        thread::scope(|threads| {
            let reader = threads.spawn(|| f.call("host.process.read", read.clone()));
            let writer = threads.spawn(|| f.call("host.process.write", write));
            let waiter = threads.spawn(|| f.call("host.process.wait", wait));
            for _ in 0..3 {
                ready.recv_timeout(LIMIT).unwrap();
            }
            assert_eq!(
                f.call("host.process.read", read.clone()),
                Err(RpcError::busy())
            );
            f.processes.shutdown();
            assert_eq!(reader.join().unwrap(), Ok(json!("")));
            assert!(matches!(
                writer.join().unwrap().unwrap_err().decode(),
                Some(ProcessError::Io { .. })
            ));
            assert_eq!(waiter.join().unwrap(), Ok(json!(ProcessExit::killed(15))));
        });
        // The final sender belongs to the last pipe or child to be dropped.
        assert_eq!(ready.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert_eq!(
            lock(&f.processes.0).reserve(),
            Err(RpcError::disconnected())
        );
    }
}

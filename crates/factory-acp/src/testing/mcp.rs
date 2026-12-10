//! The fake agent's MCP client: a stdio MCP server a fake agent process started from what it was
//! given, as a real agent starts one, with a handle for tests to list its tools and call them.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::agent::lock;

/// How long the fake waits for an MCP server to answer.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long a server gets to exit once its stdin is closed, before it's killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// The variables of the test's own environment a started server also gets, as an agent passes on
/// its own.
const PASSED_ON: &[&str] = &["PATH", "HOME", "TMPDIR", "USER", "LANG"];

/// How a server was started: from an ACP `mcpServers` entry, or from `mcp_servers` in
/// `CODEX_CONFIG`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FakeMcpLaunch {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// `"acp"` or `"codex_config"`.
    pub source: &'static str,
}

impl FakeMcpLaunch {
    /// The stdio entries of an ACP `mcpServers` list (those with a `command`).
    pub(crate) fn from_acp(servers: &Value) -> Vec<Self> {
        servers
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|server| {
                let command = server["command"].as_str()?;
                let env = server["env"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|pair| {
                        Some((
                            pair["name"].as_str()?.to_owned(),
                            pair["value"].as_str()?.to_owned(),
                        ))
                    })
                    .collect();
                Some(Self {
                    name: server["name"].as_str().unwrap_or_default().to_owned(),
                    command: command.to_owned(),
                    args: strings(&server["args"]),
                    env,
                    source: "acp",
                })
            })
            .collect()
    }

    /// The stdio servers of `mcp_servers` in a `CODEX_CONFIG` (JSON), as Codex reads them.
    pub(crate) fn from_codex_config(config: &str) -> Vec<Self> {
        let Ok(config) = serde_json::from_str::<Value>(config) else {
            return Vec::new();
        };
        config["mcp_servers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, server)| {
                let command = server["command"].as_str()?;
                let env = server["env"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                    .collect();
                Some(Self {
                    name: name.clone(),
                    command: command.to_owned(),
                    args: strings(&server["args"]),
                    env,
                    source: "codex_config",
                })
            })
            .collect()
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// A call sent to a server, whose answer hasn't been read yet.
#[derive(Debug)]
pub struct FakeMcpCall {
    id: u64,
    answer: mpsc::Receiver<Value>,
}

impl FakeMcpCall {
    /// The request's id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Waits up to `timeout` for the answer: the whole response message, or `None` when none
    /// came (the server didn't answer, or closed).
    pub fn wait(&self, timeout: Duration) -> Option<Value> {
        self.answer.recv_timeout(timeout).ok()
    }
}

struct Exit {
    status: Mutex<Option<ExitStatus>>,
    changed: Condvar,
}

struct Inner {
    launch: FakeMcpLaunch,
    pid: Option<u32>,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    next_id: AtomicU64,
    initialized: Mutex<Option<Value>>,
    tools: Mutex<Vec<Value>>,
    error: Mutex<Option<String>>,
    exit: Exit,
}

/// A stdio MCP server a fake agent process started (see
/// [`FakeAcpAgent::starting_mcp_servers`](super::FakeAcpAgent::starting_mcp_servers)), and the
/// fake's connection to it. Started as a real process with the entry's command, arguments and
/// variables (and `PATH`, `HOME`, `TMPDIR`, `USER` and `LANG` from the test's own environment),
/// then initialized and asked for its tools, as a real agent does.
#[derive(Clone)]
pub struct FakeMcpServer(Arc<Inner>);

impl std::fmt::Debug for FakeMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeMcpServer")
            .field("name", &self.0.launch.name)
            .field("pid", &self.0.pid)
            .finish_non_exhaustive()
    }
}

impl FakeMcpServer {
    /// Starts the server and initializes it. A server that can't be started, or doesn't answer
    /// `initialize`, is kept with its [`error`](Self::error).
    pub(crate) fn start(launch: FakeMcpLaunch) -> Self {
        let mut command = Command::new(&launch.command);
        command
            .args(&launch.args)
            .env_clear()
            .envs(
                PASSED_ON
                    .iter()
                    .filter_map(|name| std::env::var(name).ok().map(|value| (*name, value))),
            )
            .envs(&launch.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let spawned = command.spawn();
        let (child, error) = match spawned {
            Ok(child) => (Some(child), None),
            Err(err) => (
                None,
                Some(format!("couldn't start {}: {err}", launch.command)),
            ),
        };
        let mut child = child;
        let stdin = child.as_mut().and_then(|child| child.stdin.take());
        let stdout = child.as_mut().and_then(|child| child.stdout.take());
        let server = Self(Arc::new(Inner {
            pid: child.as_ref().map(Child::id),
            launch,
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            pending: Mutex::default(),
            next_id: AtomicU64::new(1),
            initialized: Mutex::new(None),
            tools: Mutex::new(Vec::new()),
            error: Mutex::new(error),
            exit: Exit {
                status: Mutex::new(None),
                changed: Condvar::new(),
            },
        }));
        match stdout {
            Some(stdout) => {
                let reader = server.clone();
                thread::Builder::new()
                    .name("fake-mcp-client".to_owned())
                    .spawn(move || reader.read(stdout))
                    .expect("a thread for the MCP server's output");
                server.initialize();
            }
            None => server.mark_exited(None),
        }
        server
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "polls the server's exit, so a kill can take the child meanwhile: a child has no wait that gives up"
    )]
    fn read(&self, stdout: std::process::ChildStdout) {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                continue;
            }
            let sender = message["id"]
                .as_u64()
                .and_then(|id| lock(&self.0.pending).remove(&id));
            if let Some(sender) = sender {
                let _ = sender.send(message);
            }
        }
        // Closed: nothing more will be answered.
        lock(&self.0.pending).clear();
        // Polled, so the process can still be killed meanwhile.
        let status = loop {
            match lock(&self.0.child).as_mut().map(Child::try_wait) {
                Some(Ok(Some(status))) => break Some(status),
                Some(Ok(None)) => {}
                Some(Err(_)) | None => break None,
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.mark_exited(status);
    }

    fn mark_exited(&self, status: Option<ExitStatus>) {
        let mut exit = lock(&self.0.exit.status);
        if exit.is_none() {
            *exit = status.or_else(|| Some(std::os::unix::process::ExitStatusExt::from_raw(0)));
        }
        self.0.exit.changed.notify_all();
    }

    fn initialize(&self) {
        let answer = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "fake-agent", "version": "1.0.0" },
            }),
        );
        let Some(result) = answer.get("result").filter(|result| result.is_object()) else {
            let mut error = lock(&self.0.error);
            if error.is_none() {
                *error = Some(match answer.get("error") {
                    Some(err) => format!("initialize failed: {err}"),
                    None => "the server didn't answer initialize".to_owned(),
                });
            }
            return;
        };
        *lock(&self.0.initialized) = Some(result.clone());
        self.notify("notifications/initialized", json!({}));
        let tools = self.request("tools/list", json!({}));
        *lock(&self.0.tools) = tools["result"]["tools"]
            .as_array()
            .cloned()
            .unwrap_or_default();
    }

    fn send(&self, message: &Value) -> bool {
        let mut stdin = lock(&self.0.stdin);
        let Some(stdin) = stdin.as_mut() else {
            return false;
        };
        stdin
            .write_all(format!("{message}\n").as_bytes())
            .and_then(|()| stdin.flush())
            .is_ok()
    }

    /// Sends a request, without waiting for its answer.
    pub fn start_request(&self, method: &str, params: Value) -> FakeMcpCall {
        let id = self.0.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        lock(&self.0.pending).insert(id, tx);
        if !self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            lock(&self.0.pending).remove(&id);
        }
        FakeMcpCall { id, answer: rx }
    }

    /// Sends a request and waits for its answer: the whole response message, or `null` when
    /// none came.
    pub fn request(&self, method: &str, params: Value) -> Value {
        self.start_request(method, params)
            .wait(PATIENCE)
            .unwrap_or(Value::Null)
    }

    /// Sends a notification.
    pub fn notify(&self, method: &str, params: Value) -> bool {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    /// Calls `tool` with `arguments` and waits for the answer: the whole response message
    /// (`result` or `error`), or `null` when none came.
    pub fn call(&self, tool: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    /// Calls `tool` without waiting for the answer, as an agent that may give up on it.
    pub fn start_call(&self, tool: &str, arguments: Value) -> FakeMcpCall {
        self.start_request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    /// Gives up on a call: `notifications/cancelled`, as every agent sends.
    pub fn cancel(&self, call: &FakeMcpCall) -> bool {
        self.notify(
            "notifications/cancelled",
            json!({ "requestId": call.id, "reason": "the agent gave up" }),
        )
    }

    pub fn name(&self) -> &str {
        &self.0.launch.name
    }

    /// How it was started.
    pub fn launch(&self) -> &FakeMcpLaunch {
        &self.0.launch
    }

    /// The process's id, when it started.
    pub fn pid(&self) -> Option<u32> {
        self.0.pid
    }

    /// `initialize`'s result, when it answered.
    pub fn initialize_result(&self) -> Option<Value> {
        lock(&self.0.initialized).clone()
    }

    /// The `instructions` it gave in `initialize`.
    pub fn instructions(&self) -> Option<String> {
        self.initialize_result()?
            .get("instructions")?
            .as_str()
            .map(str::to_owned)
    }

    /// What `tools/list` answered when it started.
    pub fn tools(&self) -> Vec<Value> {
        lock(&self.0.tools).clone()
    }

    /// Why it isn't usable: it couldn't be started, or didn't answer `initialize`.
    pub fn error(&self) -> Option<String> {
        lock(&self.0.error).clone()
    }

    pub fn has_exited(&self) -> bool {
        lock(&self.0.exit.status).is_some()
    }

    /// Waits up to `timeout` for the process to exit, and says whether it has.
    pub fn wait_for_exit(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut status = lock(&self.0.exit.status);
        while status.is_none() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            status = self
                .0
                .exit
                .changed
                .wait_timeout(status, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(status, _)| status);
        }
        true
    }

    /// Closes its stdin, as an agent ending the session does, and kills it if it hasn't exited
    /// a few seconds later.
    pub(crate) fn stop(&self) {
        lock(&self.0.stdin).take();
        if !self.wait_for_exit(STOP_GRACE)
            && let Some(child) = lock(&self.0.child).as_mut()
        {
            let _ = child.kill();
        }
    }
}

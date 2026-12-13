//! The app's side of Bruk's own MCP server: a Unix socket for each session, in a private folder,
//! that serves the session's tools to the relay its agent starts.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, Permissions},
    io::{self, BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelToken,
    agent::{BRUK_MCP_SERVER, BRUK_MCP_TOKEN_ENV, McpServerConfig, McpServerTransport},
};
use serde_json::{Value, json};

use super::{BrukToolCall, BrukTools, McpRelay};
use crate::lock;

/// The longest a socket's path can be: macOS keeps 104 bytes for it, its last one a NUL.
const MAX_SOCKET_PATH: usize = 103;

/// How long a new connection has to send the token before it's dropped.
const TOKEN_WAIT: Duration = Duration::from_secs(10);

/// The longest token line read: anything longer is wrong anyway.
const MAX_TOKEN_LINE: u64 = 256;

/// The most connections a socket keeps waiting for the token at once, each on a thread of its own
/// for up to [`TOKEN_WAIT`]. More are closed as they come: the relay sends the token at once, so
/// only something else keeps that many waiting.
pub(super) const MAX_UNAUTHENTICATED: usize = 8;

/// The MCP versions the server speaks, newest first. `initialize` answers with the client's when
/// it's one of them, and with the first otherwise, for the client to accept or disconnect.
pub(super) const SUPPORTED_PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Where a host's sessions' sockets go, and how their agents start the relay.
pub(crate) struct BrukMcpHost {
    relay: Option<McpRelay>,
    app_version: String,
    /// The host's folder under `$TMPDIR`, once a session has needed it.
    dir: Mutex<Option<PathBuf>>,
    next_socket: AtomicU64,
}

impl BrukMcpHost {
    pub(crate) fn new(relay: Option<McpRelay>, app_version: impl Into<String>) -> Self {
        Self {
            relay,
            app_version: app_version.into(),
            dir: Mutex::new(None),
            next_socket: AtomicU64::new(1),
        }
    }

    /// Whether agents can be given the server: the host knows how they start the relay.
    pub(crate) fn has_relay(&self) -> bool {
        self.relay.is_some()
    }

    /// Starts serving `tools` to one session: a socket of its own, with a token of its own.
    /// `label` names the session in the log.
    pub(crate) fn open(&self, tools: BrukTools, label: &str) -> Result<BrukMcpEndpoint, String> {
        let relay = self.relay.clone().ok_or_else(|| {
            "this build of Bruk can't serve its own tools to agents (no MCP relay is set up)"
                .to_owned()
        })?;
        let listener = self
            .listen()
            .map_err(|err| format!("Bruk couldn't open a socket for its own tools: {err}"))?;
        let (listener, socket) = listener;
        let token = new_token();
        let shared = Arc::new(Endpoint {
            label: label.to_owned(),
            app_version: self.app_version.clone(),
            token: token.clone(),
            tools,
            closed: AtomicBool::new(false),
            calls: CancelToken::new(),
            connections: Mutex::new(HashMap::new()),
            disconnected: Condvar::new(),
            next_connection: AtomicU64::new(1),
            unauthenticated: AtomicUsize::new(0),
            active_calls: Mutex::new(0),
            calls_done: Condvar::new(),
        });
        let accepting = Arc::clone(&shared);
        thread::Builder::new()
            .name("bruk-mcp-accept".to_owned())
            .spawn(move || accept(&listener, &accepting))
            .map_err(|err| format!("Bruk couldn't serve its own tools: {err}"))?;
        log::info!(
            target: "bruk::mcp",
            "{label} bruk_mcp.listening socket={} tools={}",
            socket.display(),
            shared.tools.tools.len()
        );
        Ok(BrukMcpEndpoint {
            shared,
            socket,
            token,
            relay,
        })
    }

    /// A new socket in the host's folder, which is made (again) when needed, readable and
    /// writable by the user alone.
    fn listen(&self) -> io::Result<(UnixListener, PathBuf)> {
        let mut dir = lock(&self.dir);
        for attempt in 0..2 {
            let folder = match dir.as_ref() {
                Some(folder) => folder.clone(),
                None => dir.insert(create_dir()?).clone(),
            };
            let socket = folder.join(format!(
                "{}.sock",
                self.next_socket.fetch_add(1, Ordering::Relaxed)
            ));
            match UnixListener::bind(&socket) {
                Ok(listener) => {
                    fs::set_permissions(&socket, Permissions::from_mode(0o600))?;
                    return Ok((listener, socket));
                }
                // Something cleaned the temporary folder: make it again.
                Err(err) if err.kind() == io::ErrorKind::NotFound && attempt == 0 => {
                    *dir = None;
                }
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::other("the socket's folder keeps disappearing"))
    }

    /// Removes the host's folder and whatever sockets are left in it: the host is shutting down.
    pub(crate) fn shut_down(&self) {
        if let Some(dir) = lock(&self.dir).take() {
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// The host's folder, once a session has needed it.
    #[cfg(test)]
    pub(crate) fn dir(&self) -> Option<PathBuf> {
        lock(&self.dir).clone()
    }
}

impl Drop for BrukMcpHost {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// A new folder for a host's sockets, `0700`: in `$TMPDIR`, or in `/tmp` when a socket's path
/// there could be too long.
fn create_dir() -> io::Result<PathBuf> {
    // `bruk-` and 8 characters, a `/`, and a socket's name with room to spare.
    const ROOM: usize = "/bruk-01234567/".len() + "1234567890.sock".len();
    let mut last = io::Error::other("no temporary folder is short enough for a socket's path");
    for base in [std::env::temp_dir(), PathBuf::from("/tmp")] {
        if base.as_os_str().len() + ROOM > MAX_SOCKET_PATH {
            continue;
        }
        for _ in 0..8 {
            let name = uuid::Uuid::new_v4().simple().to_string();
            let path = base.join(format!("bruk-{}", &name[..8]));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    // The mode above went through the umask; make it exactly the user's.
                    fs::set_permissions(&path, Permissions::from_mode(0o700))?;
                    return Ok(path);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => {
                    last = err;
                    break;
                }
            }
        }
    }
    Err(last)
}

/// A token for one session: 256 random bits, in hex.
fn new_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Whether two byte strings are the same, taking as long whichever byte differs.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0_u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// One session's socket. Closing it, or dropping it, removes the socket, ends every connection
/// (and so the relays), and cancels the calls still running.
pub(crate) struct BrukMcpEndpoint {
    shared: Arc<Endpoint>,
    socket: PathBuf,
    token: String,
    relay: McpRelay,
}

impl BrukMcpEndpoint {
    /// The session's token, for its redactor.
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    /// The server as the module gets it: the relay, with the socket in its arguments and the
    /// token in its environment.
    pub(crate) fn server_config(&self) -> McpServerConfig {
        McpServerConfig::new(
            BRUK_MCP_SERVER,
            McpServerTransport::Stdio {
                command: self.relay.program().display().to_string(),
                args: self.relay.args_for(&self.socket),
                env: [(BRUK_MCP_TOKEN_ENV.to_owned(), self.token.clone())]
                    .into_iter()
                    .collect(),
            },
        )
    }

    pub(crate) fn close(&self) {
        let shared = &self.shared;
        if shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        shared.calls.cancel();
        let connections: Vec<UnixStream> =
            lock(&shared.connections).drain().map(|(_, c)| c).collect();
        shared.disconnected.notify_all();
        for connection in &connections {
            let _ = connection.shutdown(Shutdown::Both);
        }
        // Wakes the thread waiting for connections, which then sees the socket is closed.
        let _ = UnixStream::connect(&self.socket);
        let _ = fs::remove_file(&self.socket);
        if !shared.tools.tools.is_empty() && shared.next_connection.load(Ordering::Relaxed) == 1 {
            log::warn!(target: "bruk::mcp", "{} bruk_mcp.never_connected", shared.label);
        }
        log::info!(
            target: "bruk::mcp",
            "{} bruk_mcp.closed connections={}",
            shared.label,
            connections.len()
        );
    }
}

impl BrukMcpEndpoint {
    /// Waits up to `timeout` until no relay is connected, nor any connection waiting for the
    /// token, and says whether that's so: a relay that has gone is let go of a moment later, on the
    /// thread that served it. For tests that connect again.
    pub(crate) fn wait_until_disconnected(&self, timeout: Duration) -> bool {
        let shared = &self.shared;
        let deadline = Instant::now() + timeout;
        let mut connections = lock(&shared.connections);
        loop {
            if connections.is_empty() && shared.unauthenticated.load(Ordering::SeqCst) == 0 {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            connections = shared
                .disconnected
                .wait_timeout(connections, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Waits up to `timeout` until no call of the tools runs, its answer sent or left unsent once
    /// cancelled, and says whether that's so. For tests that check what a call answered.
    pub(crate) fn wait_until_calls_done(&self, timeout: Duration) -> bool {
        let shared = &self.shared;
        let deadline = Instant::now() + timeout;
        let mut active = lock(&shared.active_calls);
        loop {
            if *active == 0 {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            active = shared
                .calls_done
                .wait_timeout(active, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for BrukMcpEndpoint {
    fn drop(&mut self) {
        self.close();
    }
}

/// What a session's socket and its connections share.
struct Endpoint {
    label: String,
    app_version: String,
    token: String,
    tools: BrukTools,
    closed: AtomicBool,
    /// Fires when the socket closes, cancelling every call still running.
    calls: CancelToken,
    /// The connection that sent the token, to end when the socket closes: one at a time.
    connections: Mutex<HashMap<u64, UnixStream>>,
    /// Woken, with `connections` locked, as a connection goes, served or waiting for the token.
    disconnected: Condvar,
    next_connection: AtomicU64,
    /// How many connections are waiting for the token ([`MAX_UNAUTHENTICATED`] at most).
    unauthenticated: AtomicUsize,
    /// How many calls of the tools run, from when they're read until they're answered (or not,
    /// once cancelled).
    active_calls: Mutex<usize>,
    /// Woken as the last call running ends.
    calls_done: Condvar,
}

/// A call of the tools that runs, counted in [`Endpoint::active_calls`] until it's dropped.
struct ActiveCall(Arc<Endpoint>);

impl ActiveCall {
    fn new(endpoint: &Arc<Endpoint>) -> Self {
        *lock(&endpoint.active_calls) += 1;
        Self(Arc::clone(endpoint))
    }
}

impl Drop for ActiveCall {
    fn drop(&mut self) {
        let mut active = lock(&self.0.active_calls);
        *active = active.saturating_sub(1);
        if *active == 0 {
            self.0.calls_done.notify_all();
        }
    }
}

/// A connection waiting for the token, counted in [`Endpoint::unauthenticated`] until it's
/// dropped.
struct Unauthenticated(Arc<Endpoint>);

impl Unauthenticated {
    /// Counts a new connection, or `None` when [`MAX_UNAUTHENTICATED`] are waiting already.
    fn admit(endpoint: &Arc<Endpoint>) -> Option<Self> {
        endpoint
            .unauthenticated
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |waiting| {
                (waiting < MAX_UNAUTHENTICATED).then_some(waiting + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(endpoint)))
    }
}

impl Drop for Unauthenticated {
    fn drop(&mut self) {
        self.0.unauthenticated.fetch_sub(1, Ordering::SeqCst);
        // Locked, so a wait can't miss it between its look and its waiting.
        let _connections = lock(&self.0.connections);
        self.0.disconnected.notify_all();
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "backs off after an accept that failed: nothing says when the next one can work"
)]
fn accept(listener: &UnixListener, endpoint: &Arc<Endpoint>) {
    for stream in listener.incoming() {
        if endpoint.closed.load(Ordering::SeqCst) {
            return;
        }
        match stream {
            Ok(stream) => {
                let Some(waiting) = Unauthenticated::admit(endpoint) else {
                    log::warn!(
                        target: "bruk::mcp",
                        "{} bruk_mcp.refused reason=too_many_waiting",
                        endpoint.label
                    );
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                };
                let endpoint = Arc::clone(endpoint);
                let spawned = thread::Builder::new()
                    .name("bruk-mcp-connection".to_owned())
                    .spawn(move || serve(stream, &endpoint, waiting));
                if let Err(err) = spawned {
                    log::warn!(target: "bruk::mcp", "bruk_mcp.connection_failed error={err}");
                }
            }
            Err(err) => {
                log::info!(target: "bruk::mcp", "bruk_mcp.accept_failed error={err}");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Serves one connection: the token first, then MCP messages, one JSON object a line. A connection
/// with the token while another with it is open is refused: the relay connects as soon as the agent
/// starts it, so a process that read the token from the relay's environment later can't get in
/// while it runs.
fn serve(stream: UnixStream, endpoint: &Arc<Endpoint>, waiting: Unauthenticated) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let _ = stream.set_read_timeout(Some(TOKEN_WAIT));
    let mut line = Vec::new();
    let read = (&mut reader)
        .take(MAX_TOKEN_LINE)
        .read_until(b'\n', &mut line);
    drop(waiting);
    let presented = line.strip_suffix(b"\n").unwrap_or(&line);
    let presented = presented.strip_suffix(b"\r").unwrap_or(presented);
    if read.is_err() || !same_secret(presented, endpoint.token.as_bytes()) {
        log::warn!(
            target: "bruk::mcp",
            "{} bruk_mcp.refused reason=wrong_token",
            endpoint.label
        );
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let _ = stream.set_read_timeout(None);
    let id = {
        let mut connections = lock(&endpoint.connections);
        // Closed while the token came: nothing to serve.
        let Ok(kept) = stream.try_clone() else {
            return;
        };
        if endpoint.closed.load(Ordering::SeqCst) {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        if !connections.is_empty() {
            log::warn!(
                target: "bruk::mcp",
                "{} bruk_mcp.refused reason=already_connected",
                endpoint.label
            );
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let id = endpoint.next_connection.fetch_add(1, Ordering::Relaxed);
        connections.insert(id, kept);
        id
    };
    log::info!(target: "bruk::mcp", "{} bruk_mcp.connected id={id}", endpoint.label);
    let connection = Arc::new(Connection {
        writer: Mutex::new(stream),
        calls: Mutex::new(HashMap::new()),
    });
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(&line) {
            Ok(message) => connection.handle(endpoint, &message),
            Err(_) => connection.send(&json!({
                "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": "Parse error" },
            })),
        }
    }
    // The relay went away: its calls have nobody to answer to.
    for (_, call) in lock(&connection.calls).drain() {
        call.cancel();
    }
    lock(&endpoint.connections).remove(&id);
    endpoint.disconnected.notify_all();
    log::info!(target: "bruk::mcp", "{} bruk_mcp.disconnected id={id}", endpoint.label);
}

/// One relay's connection.
struct Connection {
    writer: Mutex<UnixStream>,
    /// The calls running, by request id (as JSON), to cancel.
    calls: Mutex<HashMap<String, CancelToken>>,
}

impl Connection {
    fn send(&self, message: &Value) {
        let mut writer = lock(&self.writer);
        let _ = writer
            .write_all(format!("{message}\n").as_bytes())
            .and_then(|()| writer.flush());
    }

    fn respond(&self, id: &Value, result: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn fail(&self, id: &Value, code: i32, message: &str) {
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message },
        }));
    }

    fn handle(self: &Arc<Self>, endpoint: &Arc<Endpoint>, message: &Value) {
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match (method, message.get("id")) {
            (Some(method), Some(id)) => self.request(endpoint, method, id, &params),
            (Some("notifications/cancelled"), None) => {
                let key = params.get("requestId").map(Value::to_string);
                if let Some(call) = key.and_then(|key| lock(&self.calls).remove(&key)) {
                    call.cancel();
                }
            }
            // Other notifications (`notifications/initialized`), and answers to requests the
            // server never makes.
            _ => {}
        }
    }

    fn request(
        self: &Arc<Self>,
        endpoint: &Arc<Endpoint>,
        method: &str,
        id: &Value,
        params: &Value,
    ) {
        match method {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .and_then(|asked| SUPPORTED_PROTOCOLS.iter().find(|known| **known == asked))
                    .unwrap_or(&SUPPORTED_PROTOCOLS[0]);
                let mut result = json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": BRUK_MCP_SERVER,
                        "title": "Bruk",
                        "version": endpoint.app_version,
                    },
                });
                if let Some(instructions) = &endpoint.tools.instructions {
                    result["instructions"] = json!(instructions);
                }
                self.respond(id, result);
            }
            "ping" => self.respond(id, json!({})),
            "tools/list" => {
                let tools: Vec<Value> = endpoint
                    .tools
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "inputSchema": tool.input_schema,
                            // Claude runs only read-only tools side by side, and hides tools
                            // behind ToolSearch unless they ask to be loaded.
                            "annotations": { "readOnlyHint": true },
                            "_meta": { "anthropic/alwaysLoad": true },
                        })
                    })
                    .collect();
                self.respond(id, json!({ "tools": tools }));
            }
            "tools/call" => self.call(endpoint, id, params),
            _ => self.fail(id, -32601, "Method not found"),
        }
    }

    /// Runs a call on a thread of its own, and answers it unless it's cancelled meanwhile.
    fn call(self: &Arc<Self>, endpoint: &Arc<Endpoint>, id: &Value, params: &Value) {
        let tool = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !endpoint.tools.tools.iter().any(|known| known.name == tool) {
            log::warn!(target: "bruk::mcp", "{} bruk_mcp.call tool=unknown ok=false ms=0 reason=unknown_tool", endpoint.label);
            return self.fail(id, -32602, &format!("Unknown tool: {tool}"));
        }
        let call = BrukToolCall {
            tool: tool.to_owned(),
            arguments: params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({})),
        };
        let cancel = CancelToken::new();
        let key = id.to_string();
        lock(&self.calls).insert(key.clone(), cancel.clone());
        // Counted until the call has answered, or seen that it was cancelled.
        let active = ActiveCall::new(endpoint);
        let connection = Arc::clone(self);
        let label = &endpoint.label;
        let endpoint = Arc::clone(endpoint);
        let answer_to = id.clone();
        let id = id.clone();
        let run = move || {
            let _active = active;
            let closing = endpoint.calls.on_cancel({
                let cancel = cancel.clone();
                move || cancel.cancel()
            });
            let started = Instant::now();
            let handler = Arc::clone(&endpoint.tools.handler);
            let answer = catch_unwind(AssertUnwindSafe(|| handler.call(&call, &cancel)));
            let outcome = match &answer {
                _ if cancel.is_cancelled() => "cancelled",
                Ok(Ok(_)) => "completed",
                Ok(Err(_)) => "handler_failed",
                Err(_) => "panicked",
            };
            let ok = outcome == "completed";
            let level = if ok {
                log::Level::Info
            } else {
                log::Level::Warn
            };
            log::log!(target: "bruk::mcp", level, "{} bruk_mcp.call tool={} ok={ok} ms={} outcome={outcome}",
                endpoint.label, call.tool, started.elapsed().as_millis());
            drop(closing);
            lock(&connection.calls).remove(&key);
            if cancel.is_cancelled() {
                return;
            }
            let (text, failed) = match answer {
                Ok(Ok(text)) => (text, false),
                Ok(Err(error)) => (error, true),
                Err(_) => (
                    format!("Bruk's `{}` tool failed unexpectedly.", call.tool),
                    true,
                ),
            };
            let mut result = json!({ "content": [{ "type": "text", "text": text }] });
            if failed {
                result["isError"] = json!(true);
            }
            connection.respond(&id, result);
        };
        if let Err(err) = thread::Builder::new()
            .name("bruk-mcp-call".to_owned())
            .spawn(run)
        {
            log::warn!(target: "bruk::mcp", "{label} bruk_mcp.call tool={tool} ok=false ms=0 reason=spawn_failed error={err}");
            lock(&self.calls).remove(&answer_to.to_string());
            self.fail(&answer_to, -32603, "Bruk couldn't run the tool");
        }
    }
}

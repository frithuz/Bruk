//! The fake agent: its shared state, its process service, and one agent process.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{BufRead, BufReader, PipeReader, PipeWriter, Read, Write},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelRegistration, CancelToken, HostInfo, HostServices, ModuleContext, ModuleId,
    services::{
        PipedProcess, ProcessError, ProcessExit, ProcessOutput, ProcessService, ProcessSpec,
    },
    testing::MemoryLogService,
};
use serde_json::{Value, json};

use super::mcp::{FakeMcpLaunch, FakeMcpServer};
use crate::client::merge_json;

/// How long the fake agent waits for the client before giving up on something.
const PATIENCE: Duration = Duration::from_secs(30);

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the fake agent answers `authenticate` for one method.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthBehavior {
    /// Signs in at once, like an API key.
    Immediate,
    /// Waits until the client cancels the request with `$/cancel_request`, like Codex's browser
    /// login waiting for its callback, then answers `-32800`.
    UntilCancelled,
    /// Sends `elicitation/create` for `url` with `message`, and signs in when the client accepts
    /// (Codex's device code). A decline ends `authenticate` with "Sign-in did not complete".
    Elicitation { url: String, message: String },
    /// Prints `Please visit <url> to sign in.` (on stderr unless `on_stdout`), as Antigravity's
    /// Google login does. Then, when `signs_in`, it signs in once the test lets it with
    /// [`FakeAcpAgent::release_auth`] (at once if it has already): stderr is read apart from the
    /// answer, so the test can wait for the URL to come through first. Otherwise it waits for
    /// `$/cancel_request` (nobody finished in the browser). A `$/cancel_request` before it signs
    /// in is answered `-32800`.
    PrintsUrl {
        url: String,
        on_stdout: bool,
        signs_in: bool,
    },
    /// Fails at once with this JSON-RPC error.
    Fails { code: i32, message: String },
}

impl AuthBehavior {
    /// [`AuthBehavior::PrintsUrl`] on stderr, signing in once [`FakeAcpAgent::release_auth`]
    /// lets it.
    pub fn prints_url(url: impl Into<String>) -> Self {
        Self::PrintsUrl {
            url: url.into(),
            on_stdout: false,
            signs_in: true,
        }
    }

    /// [`AuthBehavior::PrintsUrl`] on stderr, never signing in.
    pub fn prints_url_and_waits(url: impl Into<String>) -> Self {
        Self::PrintsUrl {
            url: url.into(),
            on_stdout: false,
            signs_in: false,
        }
    }
}

/// A terminal sign-in command: when the client spawns a process with exactly these arguments,
/// it prints a line with `url` on stdout, signs the agent in (when `exit_code` is 0) and exits.
/// One that [`waits`](TerminalLogin::waiting) runs until it's stopped instead, like a login
/// whose browser page was abandoned.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TerminalLogin {
    pub args: Vec<String>,
    pub url: String,
    pub exit_code: i32,
    pub waits: bool,
}

impl TerminalLogin {
    pub fn new<I, S>(args: I, url: impl Into<String>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            args: args.into_iter().map(Into::into).collect(),
            url: url.into(),
            exit_code: 0,
            waits: false,
        }
    }

    #[must_use]
    pub fn with_exit_code(mut self, code: i32) -> Self {
        self.exit_code = code;
        self
    }

    /// Prints the URL, then waits until it's stopped.
    #[must_use]
    pub fn waiting(mut self) -> Self {
        self.waits = true;
        self
    }
}

/// How a fake turn ends.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FakeTurnEnd {
    pub stop_reason: String,
    /// The `usage` of the `session/prompt` answer.
    pub usage: Option<Value>,
    pub meta: Option<Value>,
    /// Answer `session/prompt` with this JSON-RPC error (code and message) instead.
    pub error: Option<(i32, String)>,
    /// The error's `data`, when there is one.
    pub error_data: Option<Value>,
}

impl FakeTurnEnd {
    pub fn new(stop_reason: impl Into<String>) -> Self {
        Self {
            stop_reason: stop_reason.into(),
            usage: None,
            meta: None,
            error: None,
            error_data: None,
        }
    }

    /// Answers `session/prompt` with a JSON-RPC error, as an agent whose turn broke off does.
    pub fn failing(code: i32, message: impl Into<String>) -> Self {
        Self {
            error: Some((code, message.into())),
            ..Self::new("end_turn")
        }
    }

    pub fn end_turn() -> Self {
        Self::new("end_turn")
    }

    pub fn cancelled() -> Self {
        Self::new("cancelled")
    }

    pub fn refusal() -> Self {
        Self::new("refusal")
    }

    #[must_use]
    pub fn with_usage(mut self, usage: Value) -> Self {
        self.usage = Some(usage);
        self
    }

    #[must_use]
    pub fn with_meta(mut self, meta: Value) -> Self {
        self.meta = Some(meta);
        self
    }

    /// The `data` of the error a [`FakeTurnEnd::failing`] turn answers with.
    #[must_use]
    pub fn with_error_data(mut self, data: Value) -> Self {
        self.error_data = Some(data);
        self
    }
}

type TurnHandler = Arc<dyn Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync>;

/// What `auth/status` answers in a process started with these variables, if not the usual.
type StatusForEnv = Arc<dyn Fn(&BTreeMap<String, String>) -> Option<Value> + Send + Sync>;

#[derive(Clone)]
struct Config {
    capabilities: Value,
    auth_methods: Value,
    config_options: Value,
    modes: Option<Value>,
    require_auth: bool,
    auth: HashMap<String, AuthBehavior>,
    push_status_on_initialize: bool,
    deferred_auth_status: bool,
    legacy_status: Option<Value>,
    account_kind: Option<String>,
    status_for_env: Option<StatusForEnv>,
    failing_mcp_server: Option<String>,
    notice_mcp_server: Option<String>,
    hanging_mcp_server: Option<String>,
    ready_mcp_servers: Vec<String>,
    open_error: Option<(i32, String, Option<Value>)>,
    stderr_on_open: Vec<String>,
    hang_opens: bool,
    terminal_login: Option<TerminalLogin>,
    stderr_on_start: Vec<String>,
    /// How `session/set_config_option` fails for an option: with this code and message, or for
    /// `None` by never answering.
    failing_options: Vec<(String, Option<(i32, String)>)>,
    /// The value a session is on after `session/set_config_option` for an option, whatever was asked.
    settled_options: Vec<(String, Value)>,
    /// Boolean options are `on`/`off` selects to a client that doesn't declare
    /// `session.configOptions.boolean`.
    booleans_only_when_declared: bool,
    start_mcp_servers: bool,
    leave_mcp_servers_running: bool,
    /// Every message chunk of a turn's reply carries a `messageId`, one per turn.
    message_ids: bool,
    turn: TurnHandler,
}

#[derive(Debug, Clone, Default)]
struct SessionRecord {
    history: Vec<(String, String)>,
    cost: f64,
    options: Vec<Value>,
    mode: Option<String>,
    /// The folder `session/new` opened it in.
    cwd: Option<PathBuf>,
}

#[derive(Default)]
struct World {
    authenticated: bool,
    sessions: HashMap<String, SessionRecord>,
    next_session: u64,
    received: Vec<(String, Value)>,
    cancelled_requests: Vec<Value>,
    /// The stdout of the process that last opened each session, by session id.
    session_outputs: HashMap<String, Arc<Pipe>>,
    /// The MCP servers each session's last open started, by session id.
    session_mcp: HashMap<String, Vec<FakeMcpServer>>,
    /// Every MCP server any process started, in order.
    mcp_started: Vec<FakeMcpServer>,
    /// Opening or reopening a session waits for [`FakeAcpAgent::release_opens`] before it's answered.
    opens_held: bool,
    /// [`FakeAcpAgent::release_auth`] lets [`AuthBehavior::PrintsUrl`] sign in.
    auth_released: bool,
}

struct Inner {
    config: Mutex<Config>,
    world: Mutex<World>,
    changed: Condvar,
    spawned: Mutex<Vec<ProcessSpec>>,
    next_pid: AtomicU32,
    log: Arc<MemoryLogService>,
}

/// A fake ACP agent and the process service that starts it. See the [module docs](super).
#[derive(Clone)]
pub struct FakeAcpAgent {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for FakeAcpAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeAcpAgent").finish_non_exhaustive()
    }
}

impl Default for FakeAcpAgent {
    fn default() -> Self {
        Self::new()
    }
}

fn default_capabilities() -> Value {
    json!({
        "loadSession": true,
        "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
        "mcpCapabilities": { "http": true, "sse": false },
        "sessionCapabilities": {
            "resume": {}, "close": {}, "additionalDirectories": {}, "systemPrompt": {}
        },
        "auth": { "logout": {} }
    })
}

fn select(id: &str, name: &str, category: Option<&str>, current: &str, values: &[&str]) -> Value {
    let mut option = json!({
        "id": id, "name": name, "type": "select", "currentValue": current,
        "options": values.iter().map(|value| json!({ "value": value, "name": value })).collect::<Vec<_>>(),
    });
    if let Some(category) = category {
        option["category"] = json!(category);
    }
    option
}

/// The options a new session starts with, and a reopened one goes back to (as Codex does).
fn default_config_options() -> Value {
    json!([
        select("mode", "Mode", Some("mode"), "auto", &["auto", "default", "read-only", "workspace-write"]),
        select("model", "Model", Some("model"), "large", &["large", "small"]),
        select("effort", "Effort", Some("thought_level"), "low", &["low", "medium", "high"]),
        { "id": "fast", "name": "Fast", "type": "boolean", "currentValue": false },
    ])
}

fn echo(turn: &mut FakeTurn) -> FakeTurnEnd {
    let text = format!("You said: {}", turn.prompt_text());
    turn.message(&text);
    FakeTurnEnd::end_turn()
}

impl FakeAcpAgent {
    /// An agent that needs no sign-in, offers sessions with mode, model, effort and fast options,
    /// and answers each prompt with "You said: <prompt>".
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                config: Mutex::new(Config {
                    capabilities: default_capabilities(),
                    auth_methods: json!([]),
                    config_options: default_config_options(),
                    modes: None,
                    require_auth: false,
                    auth: HashMap::new(),
                    push_status_on_initialize: false,
                    deferred_auth_status: false,
                    legacy_status: None,
                    account_kind: None,
                    status_for_env: None,
                    failing_mcp_server: None,
                    notice_mcp_server: None,
                    hanging_mcp_server: None,
                    ready_mcp_servers: Vec::new(),
                    open_error: None,
                    stderr_on_open: Vec::new(),
                    hang_opens: false,
                    terminal_login: None,
                    stderr_on_start: Vec::new(),
                    failing_options: Vec::new(),
                    settled_options: Vec::new(),
                    booleans_only_when_declared: false,
                    start_mcp_servers: false,
                    leave_mcp_servers_running: false,
                    message_ids: false,
                    turn: Arc::new(echo),
                }),
                world: Mutex::default(),
                changed: Condvar::new(),
                spawned: Mutex::default(),
                next_pid: AtomicU32::new(4200),
                log: Arc::new(MemoryLogService::new()),
            }),
        }
    }

    fn configure(self, change: impl FnOnce(&mut Config)) -> Self {
        change(&mut lock(&self.inner.config));
        self
    }

    /// Merges `capabilities` into `agentCapabilities` (`null` removes a key's value).
    #[must_use]
    pub fn with_capabilities(self, capabilities: Value) -> Self {
        self.configure(|config| merge_json(&mut config.capabilities, capabilities))
    }

    /// The `authMethods` `initialize` lists.
    #[must_use]
    pub fn with_auth_methods(self, methods: Value) -> Self {
        self.configure(|config| config.auth_methods = methods)
    }

    /// The options sessions start with.
    #[must_use]
    pub fn with_config_options(self, options: Value) -> Self {
        self.configure(|config| config.config_options = options)
    }

    /// Offers the boolean options as `on`/`off` selects, which take `"on"` or `"off"` and not
    /// `true` or `false`, to a client that doesn't declare `session.configOptions.boolean` in
    /// `initialize`, as `claude-agent-acp` 0.114.0 offers `fast` and `ultracode`.
    #[must_use]
    pub fn offering_booleans_only_when_declared(self) -> Self {
        self.configure(|config| config.booleans_only_when_declared = true)
    }

    /// Legacy `modes` (`{currentModeId, availableModes}`) on session answers.
    #[must_use]
    pub fn with_modes(self, modes: Value) -> Self {
        self.configure(|config| config.modes = Some(modes))
    }

    /// Sessions and prompts fail with `-32000` while the agent isn't signed in: until it signs
    /// in, and after it is signed out, there or elsewhere ([`FakeAcpAgent::set_signed_in`]).
    #[must_use]
    pub fn requiring_auth(self) -> Self {
        self.configure(|config| config.require_auth = true)
    }

    /// How `authenticate` behaves for `method_id`; [`AuthBehavior::Immediate`] otherwise.
    #[must_use]
    pub fn with_auth(self, method_id: impl Into<String>, behavior: AuthBehavior) -> Self {
        self.configure(|config| {
            config.auth.insert(method_id.into(), behavior);
        })
    }

    /// Pushes `auth/status_update` right after `initialize`, as Claude does.
    #[must_use]
    pub fn pushing_status_on_initialize(self) -> Self {
        self.configure(|config| config.push_status_on_initialize = true)
    }

    /// Answers auth/status with an initial unknown state, then pushes the account
    /// state, as Codex does while the app-server reads the account.
    #[must_use]
    pub fn with_deferred_auth_status(self) -> Self {
        self.with_capabilities(json!({ "auth": { "status": {} } }))
            .configure(|config| config.deferred_auth_status = true)
    }

    /// Answers `auth/status` (and pushes it) with what `status` says for the variables the process
    /// was started with ([`ProcessSpec::env`]), as Claude reports a key or cloud provider in its
    /// environment. `None` answers as usual, from whether the agent is signed in.
    #[must_use]
    pub fn with_status_for_env<F>(self, status: F) -> Self
    where
        F: Fn(&BTreeMap<String, String>) -> Option<Value> + Send + Sync + 'static,
    {
        self.configure(|config| config.status_for_env = Some(Arc::new(status)))
    }

    /// Report a known login method on signed-in status responses.
    #[must_use]
    pub fn with_account_kind(self, kind: impl Into<String>) -> Self {
        self.configure(|config| config.account_kind = Some(kind.into()))
    }

    /// Also pushes this legacy `_auth/status_update` after `initialize`.
    #[must_use]
    pub fn with_legacy_status(self, status: Value) -> Self {
        self.configure(|config| config.legacy_status = Some(status))
    }

    /// `session/new` fails when the session asks for this MCP server, as Antigravity does.
    #[must_use]
    pub fn failing_mcp_server(self, name: impl Into<String>) -> Self {
        self.configure(|config| config.failing_mcp_server = Some(name.into()))
    }

    /// `session/new`, `session/load` and `session/resume` send a notice that this MCP server
    /// failed to start, as Claude does.
    #[must_use]
    pub fn with_mcp_notice(self, name: impl Into<String>) -> Self {
        self.configure(|config| config.notice_mcp_server = Some(name.into()))
    }

    /// `session/new`, `session/load` and `session/resume` never answer when the session asks for
    /// this MCP server: an open that takes too long while a server hangs. No real agent waits for
    /// its servers before it answers, but this shows the host doesn't put a slow open down to one.
    #[must_use]
    pub fn with_hanging_mcp_server(self, name: impl Into<String>) -> Self {
        self.configure(|config| config.hanging_mcp_server = Some(name.into()))
    }

    /// `session/new`, `session/load` and `session/resume` report that this MCP server connected,
    /// when the session asks for it: a notice titled `MCP server "<name>" connected`, with no
    /// `_meta`, as Claude's MCP notices have none. Call it once for each server.
    #[must_use]
    pub fn with_ready_mcp_server(self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.configure(|config| config.ready_mcp_servers.push(name))
    }

    #[must_use]
    pub fn with_terminal_login(self, login: TerminalLogin) -> Self {
        self.configure(|config| config.terminal_login = Some(login))
    }

    /// Lines the agent prints on stderr when it starts.
    #[must_use]
    pub fn with_stderr_on_start(self, line: impl Into<String>) -> Self {
        self.configure(|config| config.stderr_on_start.push(line.into()))
    }

    /// `session/new` fails with this JSON-RPC error (and `data`, when there is one), as an agent
    /// that refuses to start a session for a reason of its own does.
    #[must_use]
    pub fn failing_opens(self, code: i32, message: impl Into<String>, data: Option<Value>) -> Self {
        self.configure(|config| config.open_error = Some((code, message.into(), data)))
    }

    /// Lines the agent prints on stderr when it gets `session/new`, before it answers.
    #[must_use]
    pub fn with_stderr_on_open(self, line: impl Into<String>) -> Self {
        self.configure(|config| config.stderr_on_open.push(line.into()))
    }

    /// `session/new` never answers, as an agent waiting for someone to finish a sign-in in the
    /// browser.
    #[must_use]
    pub fn with_hanging_opens(self) -> Self {
        self.configure(|config| config.hang_opens = true)
    }

    /// `session/new` isn't answered until [`FakeAcpAgent::release_opens`] (or for 30 seconds), as
    /// an agent slow to open a session, so a test can look at what the client does meanwhile.
    /// Neither is a session reopened.
    #[must_use]
    pub fn with_held_opens(self) -> Self {
        self.hold_opens();
        self
    }

    /// From now on, holds opens as [`FakeAcpAgent::with_held_opens`] does.
    pub fn hold_opens(&self) {
        lock(&self.inner.world).opens_held = true;
    }

    /// Answers the opens [`FakeAcpAgent::with_held_opens`] holds, and later ones without waiting.
    pub fn release_opens(&self) {
        lock(&self.inner.world).opens_held = false;
        self.inner.changed.notify_all();
    }

    /// Lets the sign-ins that [`AuthBehavior::prints_url`] holds sign in, and later ones without
    /// waiting. Call it once the URL has come through, which then can't arrive after the sign-in
    /// has ended.
    pub fn release_auth(&self) {
        lock(&self.inner.world).auth_released = true;
        self.inner.changed.notify_all();
    }

    /// Starts the stdio MCP servers a session is opened with, as a real agent does: each entry of
    /// ACP `mcpServers` with a `command`, and each of `mcp_servers` in a `CODEX_CONFIG` the
    /// process was started with, as real processes, initialized and asked for their tools before
    /// `session/new`, `session/load` or `session/resume` is answered. A turn calls their tools
    /// through [`FakeTurn::mcp_server`]. Closing the session, or the agent's stdin, closes their
    /// stdin. Off by default.
    #[must_use]
    pub fn starting_mcp_servers(self) -> Self {
        self.configure(|config| config.start_mcp_servers = true)
    }

    /// Leaves the MCP servers it started running when a session or the agent closes, as an
    /// agent that doesn't end them would: they stop only by themselves.
    #[must_use]
    pub fn leaving_mcp_servers_running(self) -> Self {
        self.configure(|config| config.leave_mcp_servers_running = true)
    }

    /// Sends every message chunk of a turn's reply ([`FakeTurn::message`]) with a `messageId`,
    /// the same one for the whole turn, as codex-acp does for the model's own text. Without one by
    /// default; [`FakeTurn::message_without_id`] always sends none.
    #[must_use]
    pub fn with_message_ids(self) -> Self {
        self.configure(|config| config.message_ids = true)
    }

    /// The MCP servers the last open of `session_id` started.
    pub fn mcp_servers(&self, session_id: &str) -> Vec<FakeMcpServer> {
        lock(&self.inner.world)
            .session_mcp
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Every MCP server any of the agent's processes started, in order.
    pub fn started_mcp_servers(&self) -> Vec<FakeMcpServer> {
        lock(&self.inner.world).mcp_started.clone()
    }

    /// Runs `handler` for every turn, on a thread of its own.
    #[must_use]
    pub fn on_prompt<F>(self, handler: F) -> Self
    where
        F: Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static,
    {
        self.configure(|config| config.turn = Arc::new(handler))
    }

    /// Signs the agent in or out, as if done elsewhere.
    pub fn set_signed_in(&self, signed_in: bool) {
        lock(&self.inner.world).authenticated = signed_in;
        self.inner.changed.notify_all();
    }

    pub fn is_signed_in(&self) -> bool {
        lock(&self.inner.world).authenticated
    }

    /// From now on, `session/set_config_option` for `option_id` fails, as an agent that won't
    /// leave a mode it switched itself into.
    pub fn refuse_option(&self, option_id: impl Into<String>) {
        let option_id = option_id.into();
        let message = format!("{option_id} can't be changed now");
        self.fail_option(option_id, -32603, message);
    }

    /// From now on, `session/set_config_option` for `option_id` fails with this error.
    pub fn fail_option(&self, option_id: impl Into<String>, code: i32, message: impl Into<String>) {
        lock(&self.inner.config)
            .failing_options
            .push((option_id.into(), Some((code, message.into()))));
    }

    /// From now on, `session/set_config_option` for `option_id` is never answered.
    pub fn hang_option(&self, option_id: impl Into<String>) {
        lock(&self.inner.config)
            .failing_options
            .push((option_id.into(), None));
    }

    /// From now on, `session/set_config_option` for `option_id` works again.
    pub fn allow_option(&self, option_id: &str) {
        lock(&self.inner.config)
            .failing_options
            .retain(|(failing, _)| failing != option_id);
    }

    /// From now on, `session/set_config_option` for `option_id` succeeds but leaves the session on
    /// `value`, as an agent that accepts a model and runs another.
    pub fn settle_option_on(&self, option_id: impl Into<String>, value: impl Into<Value>) {
        lock(&self.inner.config)
            .settled_options
            .push((option_id.into(), value.into()));
    }

    /// Sends a `session/update` with this `update` object for `session_id` now, from the process
    /// that last opened the session, as an agent that reports something between turns does (more
    /// text after a turn's answer, say).
    pub fn send_update(&self, session_id: &str, update: Value) {
        let out = lock(&self.inner.world)
            .session_outputs
            .get(session_id)
            .cloned()
            .expect("no process opened the session");
        out.json(&json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": session_id, "update": update },
        }));
    }

    /// Adds `amount` dollars to `session_id`'s running cost now, between turns, and reports the
    /// new total in a `usage_update` from the process that last opened the session, as Claude
    /// does when its own work after a turn (a background command finishing) costs something.
    pub fn add_cost(&self, session_id: &str, amount: f64, used: u64, size: u64) {
        let total = {
            let mut world = lock(&self.inner.world);
            let session = world.sessions.entry(session_id.to_owned()).or_default();
            session.cost += amount;
            session.cost
        };
        self.send_update(
            session_id,
            json!({
                "sessionUpdate": "usage_update", "used": used, "size": size,
                "cost": { "amount": total, "currency": "USD" }
            }),
        );
    }

    /// A context whose process service is this agent, and whose log is [`FakeAcpAgent::log`].
    /// The other services are unavailable.
    pub fn context(&self) -> ModuleContext {
        ModuleContext::new(
            ModuleId::from_static("bruk.fake-acp"),
            HostInfo::new("0.0.0-test"),
            self.services(HostServices::unavailable()),
        )
    }

    /// `services` with this agent as the process service and [`FakeAcpAgent::log`] as the log.
    pub fn services(&self, services: HostServices) -> HostServices {
        services
            .with_process(Arc::new(self.clone()))
            .with_log(self.inner.log.clone())
    }

    /// What the client logged through [`FakeAcpAgent::context`].
    pub fn log(&self) -> &MemoryLogService {
        &self.inner.log
    }

    /// Waits up to `timeout` for the client to log a line that contains `text`
    /// ([`MemoryLogService::wait_for`]), and says whether it did.
    pub fn wait_for_log(&self, text: &str, timeout: Duration) -> bool {
        self.inner.log.wait_for(text, timeout)
    }

    /// Every process spec the client spawned or ran, in order.
    pub fn spawned(&self) -> Vec<ProcessSpec> {
        lock(&self.inner.spawned).clone()
    }

    /// The params of every message with `method` the client sent, to any of the agent's
    /// processes, in order.
    pub fn received(&self, method: &str) -> Vec<Value> {
        lock(&self.inner.world)
            .received
            .iter()
            .filter(|(received, _)| received == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    /// The method of every message the client sent, in order.
    pub fn received_methods(&self) -> Vec<String> {
        lock(&self.inner.world)
            .received
            .iter()
            .map(|(method, _)| method.clone())
            .collect()
    }

    /// Waits until the client has sent `count` messages with `method`.
    pub fn wait_for(&self, method: &str, count: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut world = lock(&self.inner.world);
        loop {
            if world
                .received
                .iter()
                .filter(|(received, _)| received == method)
                .count()
                >= count
            {
                return true;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            world = self
                .inner
                .changed
                .wait_timeout(world, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(world, _)| world);
        }
    }

    /// The `$/cancel_request` params the client sent.
    pub fn cancelled_requests(&self) -> Vec<Value> {
        lock(&self.inner.world).cancelled_requests.clone()
    }

    /// A session's current value for an option.
    pub fn session_option(&self, session_id: &str, option_id: &str) -> Option<Value> {
        lock(&self.inner.world)
            .sessions
            .get(session_id)?
            .options
            .iter()
            .find(|option| option["id"] == option_id)
            .map(|option| option["currentValue"].clone())
    }

    /// A session's conversation so far: (`"user"` or `"agent"`, text).
    pub fn session_history(&self, session_id: &str) -> Vec<(String, String)> {
        lock(&self.inner.world)
            .sessions
            .get(session_id)
            .map(|session| session.history.clone())
            .unwrap_or_default()
    }

    /// Adds a session the agent kept from before, for loading or resuming.
    pub fn add_session(&self, session_id: &str, history: &[(&str, &str)], cost: f64) {
        let options = lock(&self.inner.config)
            .config_options
            .as_array()
            .cloned()
            .unwrap_or_default();
        lock(&self.inner.world).sessions.insert(
            session_id.to_owned(),
            SessionRecord {
                history: history
                    .iter()
                    .map(|(role, text)| ((*role).to_owned(), (*text).to_owned()))
                    .collect(),
                cost,
                options,
                mode: None,
                cwd: None,
            },
        );
    }

    fn record(&self, method: &str, params: &Value) {
        let mut world = lock(&self.inner.world);
        world.received.push((method.to_owned(), params.clone()));
        if method == "$/cancel_request" {
            world.cancelled_requests.push(params.clone());
        }
        drop(world);
        self.inner.changed.notify_all();
    }

    fn spawn_agent(
        &self,
        spec: &ProcessSpec,
        cancel: &CancelToken,
        report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let io = |err: std::io::Error| ProcessError::Io {
            message: err.to_string(),
        };
        let (stdin_reader, stdin_writer) = std::io::pipe().map_err(io)?;
        let (stdout_reader, stdout_writer) = std::io::pipe().map_err(io)?;
        let (stderr_reader, stderr_writer) = std::io::pipe().map_err(io)?;
        let pid = self.inner.next_pid.fetch_add(1, Ordering::SeqCst);
        let process = Arc::new(Proc {
            agent: self.clone(),
            out: Arc::new(Pipe::new(stdout_writer)),
            err: Arc::new(Pipe::new(stderr_writer)),
            exit: Arc::new(Exit {
                report: Mutex::new(Some(Box::new(move |exit| report(pid, Some(exit))))),
                ..Exit::default()
            }),
            pending: Mutex::default(),
            next_id: AtomicU64::new(1),
            turns: Mutex::default(),
            env: spec.env.clone(),
            mcp: Mutex::default(),
            boolean_options: AtomicBool::new(false),
        });
        for line in lock(&self.inner.config).stderr_on_start.clone() {
            process.err.text(&line);
        }
        let reader = process.clone();
        thread::Builder::new()
            .name("fake-acp-agent".to_owned())
            .spawn(move || reader.run(stdin_reader))
            .map_err(io)?;
        Ok(Box::new(FakeProcess::new(
            pid,
            stdin_writer,
            stdout_reader,
            stderr_reader,
            process.out.clone(),
            process.err.clone(),
            process.exit.clone(),
            cancel,
        )))
    }

    fn spawn_login(
        &self,
        login: TerminalLogin,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let io = |err: std::io::Error| ProcessError::Io {
            message: err.to_string(),
        };
        let (_stdin_reader, stdin_writer) = std::io::pipe().map_err(io)?;
        let (stdout_reader, stdout_writer) = std::io::pipe().map_err(io)?;
        let (stderr_reader, stderr_writer) = std::io::pipe().map_err(io)?;
        let out = Arc::new(Pipe::new(stdout_writer));
        let err = Arc::new(Pipe::new(stderr_writer));
        let exit = Arc::new(Exit::default());
        {
            let (agent, out, err, exit) = (self.clone(), out.clone(), err.clone(), exit.clone());
            thread::spawn(move || {
                out.text(&format!("Opening {} in your browser.", login.url));
                if login.waits {
                    // Until it's stopped.
                    exit.wait_timeout(PATIENCE);
                    return;
                }
                if login.exit_code == 0 {
                    agent.set_signed_in(true);
                    out.text("Login successful.");
                } else {
                    err.text("Login failed: the browser was closed.");
                }
                exit.set(ProcessExit::exited(login.exit_code));
                out.close();
                err.close();
            });
        }
        Ok(Box::new(FakeProcess::new(
            self.inner.next_pid.fetch_add(1, Ordering::SeqCst),
            stdin_writer,
            stdout_reader,
            stderr_reader,
            out,
            err,
            exit,
            cancel,
        )))
    }
}

impl ProcessService for FakeAcpAgent {
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        lock(&self.inner.spawned).push(spec.clone());
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        if spec.args.iter().any(|arg| arg == "--version") {
            return Ok(ProcessOutput::ok("fake-agent 1.0.0\n"));
        }
        Err(ProcessError::NotFound {
            program: spec.program_name(),
        })
    }

    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.spawn_piped_with_exit(spec, cancel, Box::new(|_, _| {}))
    }

    fn spawn_piped_with_exit(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        lock(&self.inner.spawned).push(spec.clone());
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        let login = lock(&self.inner.config).terminal_login.clone();
        match login {
            Some(login) if login.args == spec.args => self.spawn_login(login, cancel),
            _ => self.spawn_agent(&spec, cancel, report),
        }
    }

    fn login_shell_path(&self) -> Result<Vec<std::path::PathBuf>, ProcessError> {
        Ok(Vec::new())
    }
}

/// One end of a pipe the fake writes to, which [`PipedProcess::terminate`] can close.
struct Pipe {
    writer: Mutex<Option<PipeWriter>>,
}

impl Pipe {
    fn new(writer: PipeWriter) -> Self {
        Self {
            writer: Mutex::new(Some(writer)),
        }
    }

    fn text(&self, line: &str) {
        if let Some(writer) = lock(&self.writer).as_mut() {
            let _ = writer
                .write_all(line.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .and_then(|()| writer.flush());
        }
    }

    fn json(&self, value: &Value) {
        self.text(&value.to_string());
    }

    fn close(&self) {
        lock(&self.writer).take();
    }
}

type ExitReport = Box<dyn FnOnce(ProcessExit) + Send>;

#[derive(Default)]
struct Exit {
    status: Mutex<Option<ProcessExit>>,
    report: Mutex<Option<ExitReport>>,
    cond: Condvar,
}

impl Exit {
    fn set(&self, exit: ProcessExit) {
        let mut status = lock(&self.status);
        if status.is_some() {
            return;
        }
        *status = Some(exit);
        drop(status);
        self.cond.notify_all();
        if let Some(report) = lock(&self.report).take() {
            report(exit);
        }
    }

    fn get(&self) -> Option<ProcessExit> {
        *lock(&self.status)
    }

    /// Waits up to `timeout` for the process to exit, and says how it did.
    fn wait_timeout(&self, timeout: Duration) -> Option<ProcessExit> {
        let status = lock(&self.status);
        let (status, _) = self
            .cond
            .wait_timeout_while(status, timeout, |status| status.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        *status
    }
}

struct FakeProcess {
    pid: u32,
    stdin: Mutex<Option<PipeWriter>>,
    stdout: Mutex<Option<PipeReader>>,
    stderr: Mutex<Option<PipeReader>>,
    out: Arc<Pipe>,
    err: Arc<Pipe>,
    exit: Arc<Exit>,
    _on_cancel: CancelRegistration,
}

impl FakeProcess {
    #[allow(clippy::too_many_arguments)]
    fn new(
        pid: u32,
        stdin: PipeWriter,
        stdout: PipeReader,
        stderr: PipeReader,
        out: Arc<Pipe>,
        err: Arc<Pipe>,
        exit: Arc<Exit>,
        cancel: &CancelToken,
    ) -> Self {
        let on_cancel = {
            let (out, err, exit) = (out.clone(), err.clone(), exit.clone());
            cancel.on_cancel(move || {
                exit.set(ProcessExit::killed(9));
                out.close();
                err.close();
            })
        };
        Self {
            pid,
            stdin: Mutex::new(Some(stdin)),
            stdout: Mutex::new(Some(stdout)),
            stderr: Mutex::new(Some(stderr)),
            out,
            err,
            exit,
            _on_cancel: on_cancel,
        }
    }
}

impl PipedProcess for FakeProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn take_stdin(&self) -> Option<Box<dyn Write + Send>> {
        lock(&self.stdin)
            .take()
            .map(|stdin| Box::new(stdin) as Box<dyn Write + Send>)
    }

    fn take_stdout(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stdout)
            .take()
            .map(|stdout| Box::new(stdout) as Box<dyn Read + Send>)
    }

    fn take_stderr(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stderr)
            .take()
            .map(|stderr| Box::new(stderr) as Box<dyn Read + Send>)
    }

    fn wait(&self) -> Result<ProcessExit, ProcessError> {
        let mut status = lock(&self.exit.status);
        loop {
            if let Some(exit) = *status {
                return Ok(exit);
            }
            status = self
                .exit
                .cond
                .wait(status)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
        Ok(self.exit.get())
    }

    fn terminate(&self) -> Result<(), ProcessError> {
        self.exit.set(ProcessExit::killed(15));
        self.out.close();
        self.err.close();
        Ok(())
    }
}

impl Drop for FakeProcess {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[derive(Default)]
struct TurnFlags {
    cancelled: bool,
    steering: VecDeque<String>,
}

#[derive(Default)]
struct TurnSignals {
    flags: Mutex<TurnFlags>,
    cond: Condvar,
}

/// One fake agent process.
struct Proc {
    agent: FakeAcpAgent,
    out: Arc<Pipe>,
    err: Arc<Pipe>,
    exit: Arc<Exit>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    next_id: AtomicU64,
    turns: Mutex<HashMap<String, Arc<TurnSignals>>>,
    /// The variables it was started with.
    env: BTreeMap<String, String>,
    /// The MCP servers it started.
    mcp: Mutex<Vec<FakeMcpServer>>,
    /// The client declared `session.configOptions.boolean` in `initialize`.
    boolean_options: AtomicBool,
}

/// Whether the client has cancelled request `id` with `$/cancel_request`.
fn was_cancelled(world: &World, id: &Value) -> bool {
    world
        .cancelled_requests
        .iter()
        .any(|cancel| cancel["requestId"] == *id)
}

fn text_of(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Proc {
    fn config(&self) -> Config {
        lock(&self.agent.inner.config).clone()
    }

    fn world(&self) -> MutexGuard<'_, World> {
        lock(&self.agent.inner.world)
    }

    fn respond(&self, id: &Value, result: Value) {
        self.out
            .json(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn fail(&self, id: &Value, code: i32, message: &str) {
        self.fail_with(id, code, message, None);
    }

    fn fail_with(&self, id: &Value, code: i32, message: &str, data: Option<Value>) {
        let mut error = json!({ "code": code, "message": message });
        if let Some(data) = data {
            error["data"] = data;
        }
        self.out
            .json(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    fn notify(&self, method: &str, params: Value) {
        self.out
            .json(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn update(&self, session_id: &str, update: Value) {
        self.notify(
            "session/update",
            json!({ "sessionId": session_id, "update": update }),
        );
    }

    /// Adds `amount` dollars to the session's running cost, and returns the new total.
    fn add_cost(&self, session_id: &str, amount: f64) -> f64 {
        let mut world = self.world();
        let session = world.sessions.entry(session_id.to_owned()).or_default();
        session.cost += amount;
        session.cost
    }

    /// Sends the client a request and waits for its answer: the whole response message, or
    /// `null` when none came.
    fn ask(&self, method: &str, params: Value) -> Value {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        lock(&self.pending).insert(id, tx);
        self.out.json(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }));
        rx.recv_timeout(PATIENCE).unwrap_or(Value::Null)
    }

    /// Waits up to `wait` for `ready` to hold of the agent's state, and says whether it did.
    fn wait_until(&self, wait: Duration, ready: impl Fn(&World) -> bool) -> bool {
        let inner = &self.agent.inner;
        let world = lock(&inner.world);
        let (world, _) = inner
            .changed
            .wait_timeout_while(world, wait, |world| !ready(world))
            .unwrap_or_else(PoisonError::into_inner);
        ready(&world)
    }

    /// What `auth/status` answers now.
    fn status(&self) -> Value {
        let config = self.config();
        if let Some(status) = config.status_for_env.and_then(|status| status(&self.env)) {
            return status;
        }
        let state = if self.world().authenticated {
            if let Some(kind) = config.account_kind {
                return json!({"state":"authenticated","accounts":[{"label":"Test login","active":true,"_meta":{"kind":kind}}]});
            }
            "authenticated"
        } else {
            "unauthenticated"
        };
        json!({ "state": state })
    }

    fn push_status(&self) {
        self.notify("auth/status_update", self.status());
    }

    fn run(self: Arc<Self>, stdin: PipeReader) {
        for line in BufReader::new(stdin).lines() {
            let Ok(line) = line else { break };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = message.get("method").and_then(Value::as_str);
            let id = message.get("id").cloned();
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            match (method, id) {
                (None, Some(id)) => {
                    let sender = id.as_u64().and_then(|id| lock(&self.pending).remove(&id));
                    if let Some(sender) = sender {
                        let _ = sender.send(message);
                    }
                }
                (Some(method), Some(id)) => {
                    self.agent.record(method, &params);
                    self.request(method, &id, params);
                }
                (Some(method), None) => {
                    self.agent.record(method, &params);
                    self.notification(method, &params);
                }
                (None, None) => {}
            }
        }
        // Stdin closed: the agent exits, ending the MCP servers it started.
        if !self.config().leave_mcp_servers_running {
            let servers = std::mem::take(&mut *lock(&self.mcp));
            for server in servers {
                server.stop();
            }
        }
        self.exit.set(ProcessExit::exited(0));
        self.out.close();
        self.err.close();
    }

    fn notification(&self, method: &str, params: &Value) {
        if method == "session/cancel"
            && let Some(session_id) = params["sessionId"].as_str()
            && let Some(turn) = lock(&self.turns).get(session_id)
        {
            lock(&turn.flags).cancelled = true;
            turn.cond.notify_all();
        }
    }

    fn request(self: &Arc<Self>, method: &str, id: &Value, params: Value) {
        let config = self.config();
        match method {
            "initialize" => {
                let declared = &params["clientCapabilities"]["session"]["configOptions"]["boolean"];
                self.boolean_options
                    .store(!declared.is_null(), Ordering::SeqCst);
                self.respond(
                    id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": config.capabilities,
                        "authMethods": config.auth_methods,
                        "agentInfo": { "name": "fake-agent", "title": "Fake agent", "version": "1.0.0" },
                    }),
                );
                if config.push_status_on_initialize {
                    self.push_status();
                }
                if let Some(legacy) = config.legacy_status {
                    self.notify("_auth/status_update", legacy);
                }
            }
            "authenticate" => self.authenticate(&config, id, &params),
            "auth/status" if config.deferred_auth_status => {
                self.respond(id, json!({ "state": "unknown" }));
                self.push_status();
            }
            "auth/status" => self.respond(id, self.status()),
            "logout" => {
                self.agent.set_signed_in(false);
                self.respond(id, json!({}));
                self.push_status();
            }
            "session/new" => self.new_session(&config, id, &params),
            "session/load" | "session/resume" => self.reopen(&config, method, id, &params),
            "session/set_config_option" => self.set_option(&config, id, &params),
            "session/set_mode" => {
                let session_id = params["sessionId"].as_str().unwrap_or_default();
                let mode = params["modeId"].as_str().map(str::to_owned);
                match self.world().sessions.get_mut(session_id) {
                    Some(session) => session.mode = mode,
                    None => return self.fail(id, -32602, "Unknown session"),
                }
                self.respond(id, json!({}));
            }
            "session/prompt" => self.prompt(&config, id, params),
            "_session/steering" => {
                let session_id = params["sessionId"].as_str().unwrap_or_default();
                let note = text_of(
                    params["prompt"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                );
                let turn = lock(&self.turns).get(session_id).cloned();
                match turn {
                    Some(turn) => {
                        lock(&turn.flags).steering.push_back(note);
                        turn.cond.notify_all();
                        self.respond(id, json!({ "outcome": "injected" }));
                    }
                    None => self.respond(id, json!({ "outcome": "promptRequired" })),
                }
            }
            "session/close" => {
                let session_id = params["sessionId"].as_str().unwrap_or_default();
                if !config.leave_mcp_servers_running {
                    let servers = self.world().session_mcp.remove(session_id);
                    for server in servers.into_iter().flatten() {
                        server.stop();
                    }
                }
                self.respond(id, json!({}));
            }
            _ => self.fail(id, -32601, "Method not found"),
        }
    }

    fn authenticate(self: &Arc<Self>, config: &Config, id: &Value, params: &Value) {
        let method_id = params["methodId"].as_str().unwrap_or_default();
        let behavior = config
            .auth
            .get(method_id)
            .cloned()
            .unwrap_or(AuthBehavior::Immediate);
        let process = self.clone();
        let id = id.clone();
        let method_id = method_id.to_owned();
        thread::spawn(move || match behavior {
            AuthBehavior::Immediate => {
                process.agent.set_signed_in(true);
                process.respond(&id, json!({}));
                process.push_status();
            }
            AuthBehavior::UntilCancelled => {
                let inner = &process.agent.inner;
                let deadline = Instant::now() + PATIENCE;
                let mut world = lock(&inner.world);
                while !world
                    .cancelled_requests
                    .iter()
                    .any(|cancel| cancel["requestId"] == id)
                {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                        drop(world);
                        return process.fail(&id, -32603, "The browser never came back");
                    };
                    world = inner
                        .changed
                        .wait_timeout(world, left)
                        .map_or_else(|poisoned| poisoned.into_inner().0, |(world, _)| world);
                }
                drop(world);
                process.fail(&id, -32800, "Request cancelled");
            }
            AuthBehavior::PrintsUrl {
                url,
                on_stdout,
                signs_in,
            } => {
                let line = format!("Please visit {url} to sign in.");
                if on_stdout {
                    process.out.text(&line);
                } else {
                    process.err.text(&line);
                }
                // Printed twice, as a login that repeats its URL does.
                process
                    .err
                    .text(&format!("Waiting for the browser at {url}"));
                let cancelled = |world: &World| was_cancelled(world, &id);
                let released = |world: &World| signs_in && world.auth_released;
                process.wait_until(PATIENCE, |world| cancelled(world) || released(world));
                let world = process.world();
                let (cancelled, released) = (cancelled(&world), released(&world));
                drop(world);
                if cancelled {
                    process.fail(&id, -32800, "Request cancelled");
                } else if released {
                    process.agent.set_signed_in(true);
                    process.respond(&id, json!({}));
                    process.push_status();
                } else {
                    process.fail(&id, -32603, "The browser never came back");
                }
            }
            AuthBehavior::Fails { code, message } => process.fail(&id, code, &message),
            AuthBehavior::Elicitation { url, message } => {
                let answer = process.ask(
                    "elicitation/create",
                    json!({
                        "mode": "url", "elicitationId": "sign-in", "url": url,
                        "message": message, "requestId": id,
                    }),
                );
                if answer["result"]["action"] == "accept" {
                    process.agent.set_signed_in(true);
                    process.respond(&id, json!({}));
                    process.push_status();
                } else {
                    // As codex-acp 2.13.0 answers it.
                    process.fail_with(
                        &id,
                        -32000,
                        "Authentication required: Sign-in did not complete",
                        Some(json!({ "methodId": method_id })),
                    );
                }
            }
        });
    }

    /// The options a session starts with, as this process offers them
    /// ([`FakeAcpAgent::offering_booleans_only_when_declared`]).
    fn offered_options(&self, config: &Config) -> Vec<Value> {
        let options = config
            .config_options
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !config.booleans_only_when_declared || self.boolean_options.load(Ordering::SeqCst) {
            return options;
        }
        options
            .into_iter()
            .map(|mut option| {
                if option["type"] == "boolean" {
                    let on = option["currentValue"] == true;
                    option["type"] = json!("select");
                    option["currentValue"] = json!(if on { "on" } else { "off" });
                    option["options"] = json!([
                        { "value": "off", "name": "Off" },
                        { "value": "on", "name": "On" },
                    ]);
                }
                option
            })
            .collect()
    }

    fn session_answer(config: &Config, session_id: Option<&str>, record: &SessionRecord) -> Value {
        let mut answer = json!({ "configOptions": record.options });
        if let Some(session_id) = session_id {
            answer["sessionId"] = json!(session_id);
        }
        if let Some(modes) = &config.modes {
            let mut modes = modes.clone();
            if let Some(mode) = &record.mode {
                modes["currentModeId"] = json!(mode);
            }
            answer["modes"] = modes;
        }
        answer
    }

    fn server_names(params: &Value) -> Vec<String> {
        params["mcpServers"]
            .as_array()
            .map(|servers| {
                servers
                    .iter()
                    .filter_map(|server| server["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn wait_while_opens_are_held(&self) {
        let deadline = Instant::now() + PATIENCE;
        let mut world = self.world();
        while world.opens_held
            && let Some(left) = deadline.checked_duration_since(Instant::now())
        {
            world = self
                .agent
                .inner
                .changed
                .wait_timeout(world, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(world, _)| world);
        }
    }

    fn new_session(&self, config: &Config, id: &Value, params: &Value) {
        if config.require_auth && !self.world().authenticated {
            return self.fail(id, -32000, "Authentication required");
        }
        for line in &config.stderr_on_open {
            self.err.text(line);
        }
        if config.hang_opens {
            return;
        }
        self.wait_while_opens_are_held();
        if let Some((code, message, data)) = &config.open_error {
            return self.fail_with(id, *code, message, data.clone());
        }
        let servers = Self::server_names(params);
        if let Some(failing) = &config.failing_mcp_server
            && servers.contains(failing)
        {
            return self.fail(
                id,
                -32603,
                &format!("failed to construct executor: MCP load failed for {failing}"),
            );
        }
        let record = SessionRecord {
            options: self.offered_options(config),
            cwd: params["cwd"].as_str().map(PathBuf::from),
            ..SessionRecord::default()
        };
        let session_id = {
            let mut world = self.world();
            world.next_session += 1;
            let session_id = format!("sess-{}", world.next_session);
            world.sessions.insert(session_id.clone(), record.clone());
            world
                .session_outputs
                .insert(session_id.clone(), self.out.clone());
            session_id
        };
        self.notice_mcp_server(config, &session_id, &servers);
        if Self::hangs(config, &servers) {
            return;
        }
        self.start_mcp_servers(config, &session_id, params);
        self.respond(id, Self::session_answer(config, Some(&session_id), &record));
    }

    /// Starts the session's stdio MCP servers, when the agent is set to
    /// ([`FakeAcpAgent::starting_mcp_servers`]): ACP `mcpServers` entries, then `CODEX_CONFIG`'s.
    fn start_mcp_servers(&self, config: &Config, session_id: &str, params: &Value) {
        if !config.start_mcp_servers {
            return;
        }
        let mut launches = FakeMcpLaunch::from_acp(&params["mcpServers"]);
        if let Some(codex) = self.env.get("CODEX_CONFIG") {
            launches.extend(FakeMcpLaunch::from_codex_config(codex));
        }
        let servers: Vec<FakeMcpServer> = launches.into_iter().map(FakeMcpServer::start).collect();
        lock(&self.mcp).extend(servers.iter().cloned());
        let mut world = self.world();
        world.mcp_started.extend(servers.iter().cloned());
        world.session_mcp.insert(session_id.to_owned(), servers);
    }

    /// The notices that the configured MCP servers connected, and that the failing one failed to
    /// start, for those the session asks for.
    fn notice_mcp_server(&self, config: &Config, session_id: &str, servers: &[String]) {
        for name in config
            .ready_mcp_servers
            .iter()
            .filter(|name| servers.contains(name))
        {
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "notice", "severity": "info",
                    "title": format!("MCP server \"{name}\" connected"),
                }),
            );
        }
        if let Some(name) = &config.notice_mcp_server
            && servers.contains(name)
        {
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "notice", "severity": "warning",
                    "title": format!("MCP server \"{name}\" failed to start"),
                }),
            );
        }
    }

    /// Whether opening a session with `servers` waits forever for the hanging one.
    fn hangs(config: &Config, servers: &[String]) -> bool {
        config
            .hanging_mcp_server
            .as_ref()
            .is_some_and(|name| servers.contains(name))
    }

    fn reopen(&self, config: &Config, method: &str, id: &Value, params: &Value) {
        self.wait_while_opens_are_held();
        let session_id = params["sessionId"].as_str().unwrap_or_default().to_owned();
        let record = {
            let mut world = self.world();
            let Some(session) = world.sessions.get_mut(&session_id) else {
                drop(world);
                return self.fail(id, -32002, "Session not found");
            };
            // Options go back to the defaults when a session is reopened, as Codex's do.
            session.options = self.offered_options(config);
            session.mode = None;
            let record = session.clone();
            world
                .session_outputs
                .insert(session_id.clone(), self.out.clone());
            record
        };
        let servers = Self::server_names(params);
        self.notice_mcp_server(config, &session_id, &servers);
        if Self::hangs(config, &servers) {
            return;
        }
        self.start_mcp_servers(config, &session_id, params);
        if method == "session/load" {
            for (role, text) in &record.history {
                let kind = if role == "user" {
                    "user_message_chunk"
                } else {
                    "agent_message_chunk"
                };
                self.update(
                    &session_id,
                    json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } }),
                );
            }
            if record.cost > 0.0 {
                self.update(
                    &session_id,
                    json!({
                        "sessionUpdate": "usage_update", "used": 1000, "size": 200_000,
                        "cost": { "amount": record.cost, "currency": "USD" }
                    }),
                );
            }
        }
        self.respond(id, Self::session_answer(config, None, &record));
    }

    fn set_option(&self, config: &Config, id: &Value, params: &Value) {
        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let option_id = params["configId"].as_str().unwrap_or_default();
        let value = params["value"].clone();
        if let Some((_, failure)) = config
            .failing_options
            .iter()
            .find(|(failing, _)| failing == option_id)
        {
            if let Some((code, message)) = failure {
                self.fail(id, *code, message);
            }
            return;
        }
        let mut world = self.world();
        let Some(session) = world.sessions.get_mut(session_id) else {
            drop(world);
            return self.fail(id, -32602, "Unknown session");
        };
        let Some(option) = session
            .options
            .iter_mut()
            .find(|option| option["id"] == option_id)
        else {
            drop(world);
            return self.fail(id, -32602, &format!("Unknown option {option_id}"));
        };
        // As `claude-agent-acp` answers a value of the wrong type.
        let boolean = option["type"] == "boolean";
        if value.is_boolean() != boolean {
            drop(world);
            let wanted = if boolean { "boolean" } else { "string" };
            return self.fail(
                id,
                -32602,
                &format!(
                    "Invalid params: Config option {option_id} takes a {wanted} value, but received: {value}"
                ),
            );
        }
        let valid = boolean
            || option["options"]
                .as_array()
                .is_some_and(|values| values.iter().any(|choice| choice["value"] == value));
        if !valid {
            drop(world);
            return self.fail(
                id,
                -32602,
                &format!("Invalid value for {option_id}: {value}"),
            );
        }
        let settled = config
            .settled_options
            .iter()
            .find(|(id, _)| id == option_id);
        option["currentValue"] = settled.map_or(value, |(_, value)| value.clone());
        let options = session.options.clone();
        drop(world);
        self.respond(id, json!({ "configOptions": options }));
    }

    fn prompt(self: &Arc<Self>, config: &Config, id: &Value, params: Value) {
        let session_id = params["sessionId"].as_str().unwrap_or_default().to_owned();
        if !self.world().sessions.contains_key(&session_id) {
            return self.fail(id, -32602, "Unknown session");
        }
        if config.require_auth && !self.world().authenticated {
            return self.fail(id, -32000, "Authentication required");
        }
        let prompt = params["prompt"].as_array().cloned().unwrap_or_default();
        let signals = Arc::new(TurnSignals::default());
        lock(&self.turns).insert(session_id.clone(), signals.clone());
        let handler = config.turn.clone();
        let message_id = config.message_ids.then(|| format!("reply-{id}"));
        let process = self.clone();
        let id = id.clone();
        thread::spawn(move || {
            let mut turn = FakeTurn {
                process: process.clone(),
                session_id: session_id.clone(),
                prompt,
                signals,
                reply: String::new(),
                message_id,
            };
            let end = handler(&mut turn);
            lock(&process.turns).remove(&session_id);
            if let Some(session) = process.world().sessions.get_mut(&session_id) {
                session
                    .history
                    .push(("user".to_owned(), turn.prompt_text()));
                if !turn.reply.is_empty() {
                    session
                        .history
                        .push(("agent".to_owned(), turn.reply.clone()));
                }
            }
            match end.error {
                Some((code, message)) => process.fail_with(&id, code, &message, end.error_data),
                None => {
                    let mut answer = json!({ "stopReason": end.stop_reason });
                    if let Some(usage) = end.usage {
                        answer["usage"] = usage;
                    }
                    if let Some(meta) = end.meta {
                        answer["_meta"] = meta;
                    }
                    process.respond(&id, answer);
                }
            }
        });
    }
}

/// A turn of the fake agent, handed to the test's [`FakeAcpAgent::on_prompt`] closure.
pub struct FakeTurn {
    process: Arc<Proc>,
    session_id: String,
    prompt: Vec<Value>,
    signals: Arc<TurnSignals>,
    reply: String,
    /// The `messageId` of the reply's chunks ([`FakeAcpAgent::with_message_ids`]).
    message_id: Option<String>,
}

impl std::fmt::Debug for FakeTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeTurn")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl FakeTurn {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The folder the session was opened in (`session/new`'s `cwd`), where its agent works.
    pub fn cwd(&self) -> Option<PathBuf> {
        self.process
            .world()
            .sessions
            .get(&self.session_id)
            .and_then(|session| session.cwd.clone())
    }

    /// The prompt's content blocks.
    pub fn prompt(&self) -> &[Value] {
        &self.prompt
    }

    /// The prompt's text blocks, one per line.
    pub fn prompt_text(&self) -> String {
        text_of(&self.prompt)
    }

    /// The MCP server `name` the session's open started
    /// ([`FakeAcpAgent::starting_mcp_servers`]), to list and call its tools.
    pub fn mcp_server(&self, name: &str) -> Option<FakeMcpServer> {
        self.process
            .world()
            .session_mcp
            .get(&self.session_id)?
            .iter()
            .find(|server| server.name() == name)
            .cloned()
    }

    /// Sends a `session/update` with this `update` object.
    pub fn update(&self, update: Value) {
        self.process.update(&self.session_id, update);
    }

    /// More of the reply, with the turn's `messageId` when the agent gives one
    /// ([`FakeAcpAgent::with_message_ids`]).
    pub fn message(&mut self, text: &str) {
        self.reply.push_str(text);
        let mut update = json!({
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text }
        });
        if let Some(id) = &self.message_id {
            update["messageId"] = json!(id);
        }
        self.update(update);
    }

    /// A message chunk without a `messageId`, whatever the agent gives the reply's, and not part
    /// of the reply the session keeps: as codex-acp sends its own notes, and the error a turn
    /// failed with.
    pub fn message_without_id(&self, text: &str) {
        self.update(json!({
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text }
        }));
    }

    pub fn thought(&self, text: &str) {
        self.update(json!({
            "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": text }
        }));
    }

    /// Starts a tool call: `call` holds `toolCallId`, `title`, `kind` and the rest.
    pub fn tool_call(&self, call: Value) {
        let mut update = json!({ "sessionUpdate": "tool_call" });
        merge_json(&mut update, call);
        self.update(update);
    }

    pub fn tool_call_update(&self, fields: Value) {
        let mut update = json!({ "sessionUpdate": "tool_call_update" });
        merge_json(&mut update, fields);
        self.update(update);
    }

    /// A `usage_update` for the context window, without a cost.
    pub fn context(&self, used: u64, size: u64) {
        self.update(json!({ "sessionUpdate": "usage_update", "used": used, "size": size }));
    }

    /// Adds `amount` dollars to the session's running cost, and reports the new total in a
    /// `usage_update`, as Claude does.
    pub fn add_cost(&self, amount: f64, used: u64, size: u64) {
        let total = self.process.add_cost(&self.session_id, amount);
        self.update(json!({
            "sessionUpdate": "usage_update", "used": used, "size": size,
            "cost": { "amount": total, "currency": "USD" }
        }));
    }

    pub fn notice(&self, severity: &str, title: &str) {
        self.update(json!({ "sessionUpdate": "notice", "severity": severity, "title": title }));
    }

    /// Switches the session to another mode by itself, as an agent leaving the mode it was put in
    /// would: changes its `mode` option (or legacy mode) and sends `current_mode_update`.
    pub fn switch_mode(&self, mode_id: &str) {
        if let Some(session) = self.process.world().sessions.get_mut(&self.session_id) {
            if let Some(option) = session
                .options
                .iter_mut()
                .find(|option| option["id"] == "mode" || option["category"] == "mode")
            {
                option["currentValue"] = json!(mode_id);
            }
            session.mode = Some(mode_id.to_owned());
        }
        self.update(json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode_id }));
    }

    /// Asks for permission and waits for the answer: the chosen option's id, or `None` when the
    /// client cancelled.
    pub fn request_permission(&self, tool_call: Value, options: Value) -> Option<String> {
        let answer = self.process.ask(
            "session/request_permission",
            json!({ "sessionId": self.session_id, "toolCall": tool_call, "options": options }),
        );
        let outcome = &answer["result"]["outcome"];
        (outcome["outcome"] == "selected")
            .then(|| outcome["optionId"].as_str().map(str::to_owned))
            .flatten()
    }

    /// Sends `elicitation/create` for a page to open during the turn, and returns the client's
    /// answer.
    pub fn elicit_url(&self, url: &str, message: &str) -> Value {
        self.process.ask(
            "elicitation/create",
            json!({
                "mode": "url", "elicitationId": "mcp-oauth", "url": url,
                "message": message, "sessionId": self.session_id,
            }),
        )["result"]
            .clone()
    }

    pub fn is_cancelled(&self) -> bool {
        lock(&self.signals.flags).cancelled
    }

    /// Waits for `session/cancel`, up to `timeout`, and says whether it came.
    pub fn wait_for_cancel(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut flags = lock(&self.signals.flags);
        while !flags.cancelled {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            flags = self
                .signals
                .cond
                .wait_timeout(flags, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(flags, _)| flags);
        }
        true
    }

    /// Waits for a `_session/steering` note, up to `timeout`.
    pub fn wait_for_steering(&self, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        let mut flags = lock(&self.signals.flags);
        loop {
            if let Some(note) = flags.steering.pop_front() {
                return Some(note);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            flags = self
                .signals
                .cond
                .wait_timeout(flags, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(flags, _)| flags);
        }
    }

    /// A line on the agent's stderr.
    pub fn stderr(&self, line: &str) {
        self.process.err.text(line);
    }

    /// What the client logged ([`FakeAcpAgent::log`]), to wait for it to have read a line the
    /// turn printed on stderr ([`MemoryLogService::wait_until`]).
    pub fn log(&self) -> &MemoryLogService {
        self.process.agent.log()
    }

    /// The agent process dies with `code`, mid-turn.
    pub fn exit(&self, code: i32) {
        self.process.exit.set(ProcessExit::exited(code));
        self.process.out.close();
        self.process.err.close();
    }
}

//! One agent process and the ACP connection to it.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        Arc, Condvar, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use agent_client_protocol::{
    Agent, Client, RequestCancellationHandle, UntypedMessage, is_connection_terminated,
    is_incoming_transport_closed,
    v1::{self, schema::RequestPermissionResponse},
};
use factory_module_api::{
    CancelToken, ModuleContext,
    agent::{AgentError, AuthEvent},
    services::{LogLevel, PipedProcess, ProcessExit, ProcessSpec, diagnostic_id},
};
use futures::channel::oneshot;
use serde_json::{Value, json};

use super::{
    AcpAdapter, ClientOptions, RpcError,
    auth::{AcpAuthMethod, AcpAuthStatus},
    error::CallError,
    lock,
    session::SessionCore,
    transport::{self, StderrTail, StrayLine},
};

/// The log target for everything the client logs.
pub(crate) const LOG_TARGET: &str = "acp";

/// How often a wait wakes up to see whether the connection is still there.
const LIVENESS_POLL: Duration = Duration::from_millis(250);

/// How long to wait for the dispatch thread to hand back the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the error for an agent that exited waits for the rest of what it printed on stderr: a
/// process it started can keep stderr open after it exits.
const STDERR_EOF_WAIT: Duration = Duration::from_millis(250);

/// How many updates for a session that isn't open yet are kept, and for how many sessions.
const EARLY_UPDATES_PER_SESSION: usize = 512;
const EARLY_SESSIONS: usize = 8;

/// What the agent said about itself in its `initialize` answer.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct AgentInfo {
    /// `agentInfo.name`.
    pub name: Option<String>,
    pub title: Option<String>,
    pub version: Option<String>,
    pub protocol_version: u64,
    /// `session/load`.
    pub load_session: bool,
    /// `session/resume`.
    pub resume_session: bool,
    /// `session/close`.
    pub close_session: bool,
    /// `additionalDirectories` on sessions.
    pub additional_directories: bool,
    /// ACP's `systemPrompt` on sessions.
    pub system_prompt: bool,
    pub prompt_images: bool,
    pub prompt_audio: bool,
    pub prompt_embedded_context: bool,
    pub mcp_http: bool,
    pub mcp_sse: bool,
    /// `auth/status`.
    pub auth_status: bool,
    /// `logout`.
    pub logout: bool,
    pub auth_methods: Vec<AcpAuthMethod>,
    /// The whole `initialize` result, for what the fields above leave out.
    pub raw: Value,
}

impl AgentInfo {
    pub(crate) fn from_initialize(raw: Value) -> Self {
        let flag = |pointer: &str| {
            raw.pointer(pointer)
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let present = |pointer: &str| raw.pointer(pointer).is_some_and(|value| !value.is_null());
        let text = |pointer: &str| {
            raw.pointer(pointer)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let auth_methods = raw
            .get("authMethods")
            .and_then(Value::as_array)
            .map(|methods| {
                methods
                    .iter()
                    .filter_map(AcpAuthMethod::from_json)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            name: text("/agentInfo/name"),
            title: text("/agentInfo/title"),
            version: text("/agentInfo/version"),
            protocol_version: raw
                .get("protocolVersion")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            load_session: flag("/agentCapabilities/loadSession"),
            resume_session: present("/agentCapabilities/sessionCapabilities/resume"),
            close_session: present("/agentCapabilities/sessionCapabilities/close"),
            additional_directories: present(
                "/agentCapabilities/sessionCapabilities/additionalDirectories",
            ),
            system_prompt: present("/agentCapabilities/sessionCapabilities/systemPrompt"),
            prompt_images: flag("/agentCapabilities/promptCapabilities/image"),
            prompt_audio: flag("/agentCapabilities/promptCapabilities/audio"),
            prompt_embedded_context: flag("/agentCapabilities/promptCapabilities/embeddedContext"),
            mcp_http: flag("/agentCapabilities/mcpCapabilities/http"),
            mcp_sse: flag("/agentCapabilities/mcpCapabilities/sse"),
            auth_status: present("/agentCapabilities/auth/status"),
            logout: present("/agentCapabilities/auth/logout"),
            auth_methods,
            raw,
        }
    }

    /// The auth method with this id.
    pub fn auth_method(&self, id: &str) -> Option<&AcpAuthMethod> {
        self.auth_methods.iter().find(|method| method.id == id)
    }
}

/// Wakes a thread waiting for an answer.
pub(crate) enum Wake {
    Answer(Result<Value, agent_client_protocol::Error>),
    /// The caller's [`CancelToken`] fired.
    Cancelled,
    /// The sign-in waiting for the answer has something new to show ([`SignInBridge::send`]).
    SignInEvent,
}

/// A request sent to the agent, waiting for its answer.
pub(crate) struct Pending<'a> {
    connection: &'a AcpConnection,
    rx: mpsc::Receiver<Wake>,
    tx: mpsc::Sender<Wake>,
    cancellation: RequestCancellationHandle,
}

impl Pending<'_> {
    /// Something that wakes [`Pending::wait`] with [`CallError::Cancelled`], for a
    /// [`CancelToken::on_cancel`] hook.
    pub(crate) fn waker(&self) -> impl Fn() + Send + 'static {
        let tx = self.tx.clone();
        move || {
            let _ = tx.send(Wake::Cancelled);
        }
    }

    /// Something that wakes [`Pending::wait`] for a sign-in's event, for a [`SignInBridge`].
    pub(crate) fn sign_in_waker(&self) -> mpsc::Sender<Wake> {
        self.tx.clone()
    }

    /// Waits for the answer, up to `timeout` (`None` waits as long as the connection lives).
    /// `None` when the time ran out first, or a sign-in's event woke it ([`Wake::SignInEvent`]).
    pub(crate) fn wait(&self, timeout: Option<Duration>) -> Option<Result<Value, CallError>> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        loop {
            let slice = match deadline {
                Some(deadline) => match deadline.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left.min(LIVENESS_POLL),
                    _ => return None,
                },
                None => LIVENESS_POLL,
            };
            match self.rx.recv_timeout(slice) {
                Ok(Wake::Answer(answer)) => {
                    return Some(answer.map_err(|err| self.connection.call_error(&err)));
                }
                Ok(Wake::Cancelled) => return Some(Err(CallError::Cancelled)),
                Ok(Wake::SignInEvent) => return None,
                Err(RecvTimeoutError::Timeout) => {
                    if self.connection.has_ended() {
                        // The SDK fails pending requests when the connection ends; give that
                        // answer a moment to arrive before giving up on it.
                        return Some(match self.rx.recv_timeout(LIVENESS_POLL) {
                            Ok(Wake::Answer(Err(err))) => Err(self.connection.call_error(&err)),
                            Ok(Wake::Answer(Ok(value))) => Ok(value),
                            _ => Err(CallError::Closed),
                        });
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Some(Err(CallError::Closed)),
            }
        }
    }

    /// Asks the agent to give up on the request (`$/cancel_request`).
    pub(crate) fn cancel_request(&self) {
        let _ = self.cancellation.cancel();
    }

    /// Waits up to `wait` for the answer, whatever else wakes it meanwhile, and leaves it: gives
    /// an agent asked to stop a moment to answer.
    pub(crate) fn wait_out(&self, wait: Duration) {
        let deadline = Instant::now().checked_add(wait);
        loop {
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) || self.wait(left).is_some() {
                return;
            }
        }
    }

    /// Waits for the answer as an ordinary request would: up to `timeout`, and when `cancel`
    /// fires, asks the agent to stop, gives it `grace` to answer, and reports the cancel.
    pub(crate) fn wait_cancellable(
        self,
        timeout: Option<Duration>,
        cancel: Option<&CancelToken>,
        grace: Duration,
    ) -> Result<Value, CallError> {
        let _registration = cancel.map(|cancel| cancel.on_cancel(self.waker()));
        match self.wait(timeout) {
            Some(Err(CallError::Cancelled)) => {
                // Give the agent a moment to stop, but report the cancel whatever it answers: the
                // caller asked to stop, and moves on.
                self.cancel_request();
                let _ = self.wait(Some(grace));
                Err(CallError::Cancelled)
            }
            Some(answer) => answer,
            None => {
                self.cancel_request();
                Err(CallError::TimedOut(timeout.unwrap_or_default()))
            }
        }
    }
}

/// Updates and requests for a session the client hasn't finished opening.
enum Early {
    Update(Value),
    Permission(Value, Box<v1::Responder<Value>>),
}

#[derive(Default)]
struct Routes {
    live: HashMap<String, Weak<SessionCore>>,
    early: HashMap<String, Vec<Early>>,
}

/// Where a sign-in waiting in [`AcpConnection::authenticate`] gets the URL and device-code
/// requests the agent sends meanwhile, and the URLs it prints.
pub(crate) struct SignInBridge {
    pub(crate) method_id: String,
    pub(crate) events: mpsc::Sender<AuthEvent>,
    pub(crate) cancel: CancelToken,
    /// The URLs shown so far, so one the agent prints again (or prints after asking for it in an
    /// elicitation) is shown once.
    pub(crate) urls: BTreeSet<String>,
    /// Wakes `authenticate` to pass on what `events` gets, once its request is sent.
    pub(crate) wake: Option<mpsc::Sender<Wake>>,
}

impl SignInBridge {
    /// Hands `event` to the sign-in, waking it to pass it on.
    pub(crate) fn send(&self, event: AuthEvent) {
        let _ = self.events.send(event);
        if let Some(wake) = &self.wake {
            let _ = wake.send(Wake::SignInEvent);
        }
    }

    /// Whether `event` shows something new: anything but a URL or device code already shown.
    pub(crate) fn is_new(&mut self, event: &AuthEvent) -> bool {
        match event {
            AuthEvent::OpenUrl { url, .. } => self.urls.insert(url.clone()),
            AuthEvent::DeviceCode {
                verification_url, ..
            } => {
                self.urls.insert(verification_url.clone());
                true
            }
            _ => true,
        }
    }
}

#[derive(Default)]
pub(crate) struct AuthTracker {
    pub(crate) status: Option<AcpAuthStatus>,
    /// Bumped on every status the agent pushes, so waiters can tell a new one came.
    pub(crate) pushes: u64,
    pub(crate) sign_in: Option<SignInBridge>,
}

/// The state the dispatch loop's handlers share with the connection.
pub(crate) struct Shared {
    pub(crate) label: String,
    pub(crate) ctx: ModuleContext,
    pub(crate) adapter: Arc<dyn AcpAdapter>,
    routes: Mutex<Routes>,
    pub(crate) auth: Mutex<AuthTracker>,
    pub(crate) auth_changed: Condvar,
}

impl Shared {
    pub(crate) fn log(&self, level: LogLevel, message: &str) {
        self.ctx
            .log()
            .log(level, LOG_TARGET, &format!("{}: {message}", self.label));
    }

    fn session(&self, session_id: &str) -> Option<Arc<SessionCore>> {
        lock(&self.routes)
            .live
            .get(session_id)
            .and_then(Weak::upgrade)
    }

    /// Keeps `early` for a session that may be about to open, or hands it back when the session
    /// is already open.
    fn keep_early(
        &self,
        session_id: &str,
        early: Early,
    ) -> Result<(), Box<(Arc<SessionCore>, Early)>> {
        let mut routes = lock(&self.routes);
        if let Some(session) = routes.live.get(session_id).and_then(Weak::upgrade) {
            return Err(Box::new((session, early)));
        }
        if !routes.early.contains_key(session_id) && routes.early.len() >= EARLY_SESSIONS {
            return Ok(());
        }
        let kept = routes.early.entry(session_id.to_owned()).or_default();
        if kept.len() < EARLY_UPDATES_PER_SESSION {
            kept.push(early);
        }
        Ok(())
    }

    /// Routes a session's traffic to `core` from now on, and hands it what came for it before.
    /// The caller holds the session's state, so nothing newer is handled before these.
    pub(crate) fn register(&self, session_id: &str, core: &Arc<SessionCore>) -> Vec<EarlyMessage> {
        let mut routes = lock(&self.routes);
        routes
            .live
            .insert(session_id.to_owned(), Arc::downgrade(core));
        routes
            .early
            .remove(session_id)
            .unwrap_or_default()
            .into_iter()
            .map(|early| match early {
                Early::Update(params) => EarlyMessage::Update(params),
                Early::Permission(params, responder) => EarlyMessage::Permission(params, responder),
            })
            .collect()
    }

    /// Routes to `core` the traffic of the one session the agent sent something for that isn't
    /// registered, and hands back its id and what came for it: a `session/new` the agent never
    /// answered, whose id the client never learned. `None` when there's no such session, or more
    /// than one.
    pub(crate) fn claim_unnamed_session(
        &self,
        core: &Arc<SessionCore>,
    ) -> Option<(String, Vec<EarlyMessage>)> {
        let routes = lock(&self.routes);
        let mut unnamed = routes
            .early
            .keys()
            .filter(|id| !routes.live.contains_key(*id));
        let session_id = unnamed.next()?.clone();
        if unnamed.next().is_some() {
            return None;
        }
        drop(routes);
        Some((session_id.clone(), self.register(&session_id, core)))
    }

    pub(crate) fn unregister(&self, session_id: &str) {
        let mut routes = lock(&self.routes);
        routes.live.remove(session_id);
        routes.early.remove(session_id);
    }

    fn on_notification(&self, method: &str, params: Value) {
        match method {
            "session/update" => {
                let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                    return;
                };
                let session_id = session_id.to_owned();
                if let Err(routed) = self.keep_early(&session_id, Early::Update(params))
                    && let (session, Early::Update(params)) = *routed
                {
                    session.on_update(&params);
                }
            }
            "auth/status_update" | "_auth/status_update" => self.on_auth_update(method, &params),
            _ => self.adapter.on_extension_notification(method, &params),
        }
    }

    fn on_request(
        &self,
        method: &str,
        params: Value,
        responder: v1::Responder<Value>,
    ) -> Result<(), agent_client_protocol::Error> {
        match method {
            "session/request_permission" => {
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                match self.keep_early(&session_id, Early::Permission(params, Box::new(responder))) {
                    Err(routed) => {
                        if let (session, Early::Permission(params, responder)) = *routed {
                            session.on_permission(params, *responder);
                        }
                        Ok(())
                    }
                    Ok(()) => Ok(()),
                }
            }
            "elicitation/create" => self.on_elicitation(&params, responder),
            _ => responder.respond_with_error(agent_client_protocol::Error::method_not_found()),
        }
    }

    fn on_elicitation(
        &self,
        params: &Value,
        responder: v1::Responder<Value>,
    ) -> Result<(), agent_client_protocol::Error> {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        let (mode, url, message) = (text("mode"), text("url"), text("message"));
        if mode == "url" && !url.is_empty() {
            let signing_in = lock(&self.auth)
                .sign_in
                .as_ref()
                .map(|bridge| bridge.cancel.is_cancelled());
            if let Some(cancelled) = signing_in {
                if cancelled {
                    return responder.respond(json!({ "action": "decline" }));
                }
                let events = self.adapter.elicitation_auth_events(url, message);
                if let Some(bridge) = lock(&self.auth).sign_in.as_mut() {
                    for event in events {
                        // Shown even when the agent printed the same URL already: a device code
                        // comes with it.
                        bridge.is_new(&event);
                        bridge.send(event);
                    }
                }
                return responder.respond(json!({ "action": "accept" }));
            }
            // A session asks for a page to be opened (an MCP server's OAuth). Bruk has nowhere to
            // show it during a turn yet, so it says so and declines.
            if let Some(session) = self.session(text("sessionId")) {
                session.warn(format!(
                    "{} asked to open {url} to sign in ({}). Bruk can't open sign-in pages during a session yet, so it declined.",
                    self.label,
                    if message.is_empty() { "no reason given" } else { message }
                ));
            }
        }
        responder.respond(json!({ "action": "decline" }))
    }
}

/// What came for a session before it was registered.
pub(crate) enum EarlyMessage {
    Update(Value),
    Permission(Value, Box<v1::Responder<Value>>),
}

/// When the dispatch loop ended, and why.
#[derive(Default)]
struct Ended {
    done: AtomicBool,
    reason: Mutex<Option<String>>,
    /// Signalled, with `reason` locked, when the loop ends.
    changed: Condvar,
}

impl Ended {
    fn end(&self, reason: Option<String>) {
        let mut slot = lock(&self.reason);
        *slot = reason;
        self.done.store(true, Ordering::SeqCst);
        drop(slot);
        self.changed.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let reason = lock(&self.reason);
        let _ = self
            .changed
            .wait_timeout_while(reason, timeout, |_| !self.done.load(Ordering::SeqCst))
            .unwrap_or_else(PoisonError::into_inner);
        self.done.load(Ordering::SeqCst)
    }
}

/// A running agent and the ACP connection to it, over its stdin and stdout.
///
/// [`AcpConnection::spawn`] starts the agent through the host's process service and sends
/// `initialize`. The connection runs on a worker thread of its own, with a small executor; every
/// method here blocks the calling thread instead, so it can be called from any thread. Sessions
/// ([`AcpConnection::open_session`]) share the connection.
///
/// Dropping the last handle (or [`AcpConnection::shutdown`]) closes the agent's stdin, gives it a
/// moment to exit, and stops its process group.
pub struct AcpConnection {
    pub(crate) shared: Arc<Shared>,
    cx: v1::ConnectionTo<Agent>,
    process: Box<dyn PipedProcess>,
    /// Passed to the process service: cancelling it stops the agent's process group.
    process_token: CancelToken,
    pub(crate) spec: ProcessSpec,
    stderr: Arc<StderrTail>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    ended: Arc<Ended>,
    pub(crate) info: AgentInfo,
    pub(crate) options: ClientOptions,
    closed: Arc<AtomicBool>,
}

impl std::fmt::Debug for AcpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpConnection")
            .field("label", &self.shared.label)
            .field("pid", &self.process.pid())
            .field("ended", &self.has_ended())
            .finish_non_exhaustive()
    }
}

/// Why [`AcpConnection::spawn_or_exit`] failed.
#[derive(Debug)]
#[non_exhaustive]
pub struct StartFailure {
    pub error: AgentError,
    /// How the agent's process ended, when it ended by itself, unsuccessfully, before the
    /// connection initialized.
    pub exited: Option<ProcessExit>,
}

impl From<AgentError> for StartFailure {
    fn from(error: AgentError) -> Self {
        Self {
            error,
            exited: None,
        }
    }
}

/// How `process` ended, if it ended unsuccessfully. A process whose pipes have just failed can
/// take a moment to be reaped, so this waits up to half a second for one that's still running.
#[allow(
    clippy::disallowed_methods,
    reason = "polls for the agent's exit for up to half a second: the process service has no wait that gives up"
)]
fn exited_by_itself(process: &dyn PipedProcess) -> Option<ProcessExit> {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match process.try_wait() {
            Ok(Some(exit)) => return (!exit.success()).then_some(exit),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => return None,
        }
    }
}

impl AcpConnection {
    /// Starts the agent with `spec` and initializes the connection.
    ///
    /// `cancel` covers starting up only. The agent gets the client's capabilities from
    /// `options` and always the client name `bruk` (Codex sends it to OpenAI as the
    /// `originator`).
    pub fn spawn(
        ctx: &ModuleContext,
        spec: ProcessSpec,
        options: ClientOptions,
        adapter: Arc<dyn AcpAdapter>,
        cancel: &CancelToken,
    ) -> Result<Arc<Self>, AgentError> {
        Self::spawn_or_exit(ctx, spec, options, adapter, cancel).map_err(|failed| failed.error)
    }

    /// [`Self::spawn`], saying when it failed because the agent's process ended by itself, unsuccessfully,
    /// before the connection initialized: it couldn't start (a runtime missing its libraries).
    pub fn spawn_or_exit(
        ctx: &ModuleContext,
        spec: ProcessSpec,
        options: ClientOptions,
        adapter: Arc<dyn AcpAdapter>,
        cancel: &CancelToken,
    ) -> Result<Arc<Self>, StartFailure> {
        let label = adapter.label().to_owned();
        let shared = Arc::new(Shared {
            label: label.clone(),
            ctx: ctx.clone(),
            adapter,
            routes: Mutex::default(),
            auth: Mutex::default(),
            auth_changed: Condvar::new(),
        });
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled.into());
        }
        let process_token = CancelToken::new();
        let _startup = ctx.log().agent_startup();
        let closed = Arc::new(AtomicBool::new(false));
        let report_exit = {
            let closed = Arc::clone(&closed);
            let ctx = ctx.clone();
            let agent = label.clone();
            Box::new(move |pid, exit: Option<ProcessExit>| {
                let expected = closed.load(Ordering::SeqCst);
                let level = if expected {
                    LogLevel::Info
                } else {
                    LogLevel::Warn
                };
                let code = exit
                    .and_then(|exit| exit.code)
                    .map_or_else(|| "-".to_owned(), |code| code.to_string());
                let signal = exit
                    .and_then(|exit| exit.signal)
                    .map_or_else(|| "-".to_owned(), |signal| signal.to_string());
                ctx.log().log(level, LOG_TARGET,
                    &format!("acp.agent.exited agent={agent} pid={pid} code={code} signal={signal} expected={expected}"));
            })
        };
        let process = ctx
            .process()
            .spawn_piped_with_exit(spec.clone(), &process_token, report_exit)
            .map_err(AgentError::from)?;
        ctx.log().info(
            LOG_TARGET,
            &format!("acp.agent.spawned agent={label} pid={}", process.pid()),
        );

        let hook = {
            let shared = shared.clone();
            Box::new(move |line: StrayLine<'_>| {
                let (text, from_stderr) = match line {
                    StrayLine::Stderr(text) => (text, true),
                    StrayLine::Stdout(text) => (text, false),
                };
                shared.on_sign_in_output(text, from_stderr);
                if let Some(level) = shared.adapter.stray_line_level(text, from_stderr) {
                    let source = if from_stderr { "stderr" } else { "stdout" };
                    shared.log(level, &format!("{source}: {text}"));
                }
            })
        };
        let thread_label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let started = transport::start(&*process, &thread_label, hook);
        let (lines, stderr) = match started {
            Ok(started) => started,
            Err(err) => {
                let exited = exited_by_itself(&*process);
                let _ = process.terminate();
                process_token.cancel();
                return Err(StartFailure {
                    error: AgentError::ProcessFailed {
                        message: format!("couldn't talk to {label}: {err}"),
                        exit_code: None,
                    },
                    exited,
                });
            }
        };

        let (cx_tx, cx_rx) = mpsc::channel::<v1::ConnectionTo<Agent>>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let ended = Arc::new(Ended::default());
        let worker = {
            let ended = ended.clone();
            let on_end = shared.clone();
            let on_request = shared.clone();
            let on_notification = shared.clone();
            let client_name = options.client_name.clone();
            thread::Builder::new()
                .name(format!("bruk-acp-{thread_label}"))
                .spawn(move || {
                    let driver = Client
                        .v1()
                        .name(client_name)
                        .on_receive_request(
                            async move |request: UntypedMessage,
                                        responder: v1::Responder<Value>,
                                        _cx: v1::ConnectionTo<Agent>| {
                                let (method, params) = request.into_parts();
                                on_request.on_request(&method, params, responder)
                            },
                            agent_client_protocol::on_receive_request!(),
                        )
                        .on_receive_notification(
                            async move |notification: UntypedMessage,
                                        _cx: v1::ConnectionTo<Agent>| {
                                let (method, params) = notification.into_parts();
                                on_notification.on_notification(&method, params);
                                Ok(())
                            },
                            agent_client_protocol::on_receive_notification!(),
                        )
                        .connect_with(lines, async move |cx: v1::ConnectionTo<Agent>| {
                            let _ = cx_tx.send(cx.clone());
                            // Run until asked to stop, or the agent closes its stdout.
                            let closed = std::pin::pin!(cx.incoming_closed());
                            let _ = futures::future::select(stop_rx, closed).await;
                            Ok(())
                        });
                    let result = futures::executor::block_on(driver);
                    ended.end(result.err().map(|err| err.to_string()));
                    // Sign-in waits look at whether the connection is still there.
                    on_end.wake_auth_waiters();
                })
        };
        let worker = match worker {
            Ok(worker) => worker,
            Err(err) => {
                let _ = process.terminate();
                process_token.cancel();
                return Err(AgentError::other(format!(
                    "couldn't start the thread for {label}: {err}"
                ))
                .into());
            }
        };
        let cx = match cx_rx.recv_timeout(CONNECT_TIMEOUT) {
            Ok(cx) => cx,
            Err(_) => {
                let exited = exited_by_itself(&*process);
                let _ = process.terminate();
                process_token.cancel();
                let reason = lock(&ended.reason).clone().unwrap_or_default();
                return Err(StartFailure {
                    error: AgentError::ProcessFailed {
                        message: format!("couldn't connect to {label}: {reason}"),
                        exit_code: None,
                    },
                    exited,
                });
            }
        };

        let mut connection = Self {
            shared,
            cx,
            process,
            process_token,
            spec,
            stderr,
            stop: Mutex::new(Some(stop_tx)),
            worker: Mutex::new(Some(worker)),
            ended,
            info: AgentInfo::default(),
            options,
            closed,
        };
        let raw = match connection.initialize(cancel) {
            Ok(raw) => raw,
            Err(err) => {
                ctx.log().warn(
                    LOG_TARGET,
                    &format!(
                        "acp.agent.start_failed agent={label} pid={} err={}",
                        connection.process.pid(),
                        err.kind()
                    ),
                );
                // Before shutting down, which closes its stdin and so ends a healthy agent too.
                let exited = match err {
                    AgentError::Cancelled | AgentError::Timeout { .. } => None,
                    _ => exited_by_itself(&*connection.process),
                };
                connection.shutdown();
                return Err(StartFailure { error: err, exited });
            }
        };
        connection.info = AgentInfo::from_initialize(raw);
        ctx.log().info(
            LOG_TARGET,
            &format!(
                "acp.agent.started agent={label} pid={} version={} protocol={}",
                connection.process.pid(),
                connection
                    .info
                    .version
                    .as_deref()
                    .map_or("unknown", diagnostic_id),
                connection.info.protocol_version
            ),
        );
        if connection.info.protocol_version != 1 {
            let version = connection.info.protocol_version;
            connection.shutdown();
            return Err(AgentError::protocol(format!(
                "{} chose ACP protocol version {version}, and Bruk speaks version 1",
                connection.shared.label
            ))
            .into());
        }
        Ok(Arc::new(connection))
    }

    fn initialize(&self, cancel: &CancelToken) -> Result<Value, AgentError> {
        let options = &self.options;
        let mut capabilities = json!({
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        });
        if options.session_notices {
            capabilities["session"]["notices"] = json!({});
        }
        if options.boolean_config_options {
            capabilities["session"]["configOptions"] = json!({ "boolean": {} });
        }
        if options.elicitation_url {
            capabilities["elicitation"] = json!({ "url": {} });
        }
        let mut meta = options.capabilities_meta.clone();
        if options.terminal_auth {
            meta.insert("terminal-auth".to_owned(), Value::Bool(true));
        }
        if !meta.is_empty() {
            capabilities["_meta"] = Value::Object(meta);
        }
        let mut client_info = json!({
            "name": options.client_name,
            "version": options.client_version,
        });
        if let Some(title) = &options.client_title {
            client_info["title"] = Value::String(title.clone());
        }
        let mut params = json!({
            "protocolVersion": 1,
            "clientCapabilities": capabilities,
            "clientInfo": client_info,
        });
        if !options.initialize_meta.is_empty() {
            params["_meta"] = Value::Object(options.initialize_meta.clone());
        }
        self.request(
            "initialize",
            params,
            Some(options.request_timeout),
            Some(cancel),
        )
    }

    /// What the agent said about itself when the connection started.
    pub fn agent_info(&self) -> &AgentInfo {
        &self.info
    }

    pub fn options(&self) -> &ClientOptions {
        &self.options
    }

    /// The spec the agent was started with, for running its terminal sign-in command the same
    /// way.
    pub fn spec(&self) -> &ProcessSpec {
        &self.spec
    }

    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    /// The last lines the agent printed on stderr.
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lines()
    }

    /// Whether the connection has ended: the agent exited or closed its stdout, or the connection
    /// was shut down.
    pub fn has_ended(&self) -> bool {
        self.ended.done.load(Ordering::SeqCst)
    }

    /// Waits up to `timeout` for the connection to end ([`AcpConnection::has_ended`]), and says
    /// whether it did.
    pub fn wait_for_end(&self, timeout: Duration) -> bool {
        self.ended.wait(timeout)
    }

    /// Sends a request and waits for the answer, for extension methods the crate doesn't wrap.
    /// Errors the agent answers with go through [`classify`](super::classify).
    pub fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
        cancel: Option<&CancelToken>,
    ) -> Result<Value, AgentError> {
        self.send(method, params)
            .and_then(|pending| {
                pending.wait_cancellable(timeout, cancel, self.options.cancel_grace)
            })
            .map_err(|err| self.agent_error(err, method, &[], false))
    }

    /// Sends a notification.
    pub fn notify(&self, method: &str, params: Value) -> Result<(), AgentError> {
        let message =
            UntypedMessage::new(method, params).map_err(|err| AgentError::protocol(err.message))?;
        self.cx
            .send_notification(message)
            .map_err(|err| self.agent_error(self.call_error(&err), method, &[], false))
    }

    pub(crate) fn send(&self, method: &str, params: Value) -> Result<Pending<'_>, CallError> {
        if self.closed.load(Ordering::SeqCst) || self.has_ended() {
            return Err(CallError::Closed);
        }
        let message = UntypedMessage::new(method, params)
            .map_err(|err| CallError::Rpc(RpcError::from_sdk(&err)))?;
        let (tx, rx) = mpsc::channel();
        let prepared = self.cx.prepare_request(message);
        let cancellation = prepared.cancellation_handle();
        let answer = tx.clone();
        prepared
            .on_receiving_result(async move |result| {
                let _ = answer.send(Wake::Answer(result));
                // An error here would end the connection: the caller deals with it instead.
                Ok(())
            })
            .map_err(|err| self.call_error(&err))?;
        Ok(Pending {
            connection: self,
            rx,
            tx,
            cancellation,
        })
    }

    pub(crate) fn call_error(&self, err: &agent_client_protocol::Error) -> CallError {
        if is_incoming_transport_closed(err) || is_connection_terminated(err) || self.has_ended() {
            CallError::Closed
        } else {
            CallError::Rpc(RpcError::from_sdk(err))
        }
    }

    /// Turns a failed call into the error the caller reports.
    pub(crate) fn agent_error(
        &self,
        err: CallError,
        method: &str,
        mcp_servers: &[String],
        opening: bool,
    ) -> AgentError {
        match err {
            CallError::Rpc(error) => super::classify(
                &error,
                &super::ErrorContext {
                    method,
                    mcp_servers,
                    opening,
                },
                &*self.shared.adapter,
            ),
            CallError::Cancelled => AgentError::Cancelled,
            CallError::TimedOut(after) => AgentError::Timeout {
                after_secs: Some(after.as_secs()),
            },
            CallError::Closed => self.exit_error(),
        }
    }

    /// The error for an agent that went away: how it exited, and what it last printed.
    #[allow(
        clippy::disallowed_methods,
        reason = "polls for the agent's exit for up to half a second: the process service has no wait that gives up"
    )]
    pub(crate) fn exit_error(&self) -> AgentError {
        let deadline = Instant::now() + Duration::from_millis(500);
        let exit = loop {
            match self.process.try_wait() {
                Ok(Some(exit)) => break Some(exit),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                _ => break None,
            }
        };
        if exit.is_some() {
            // Stderr is read apart from the protocol: what the agent printed just before it exited
            // can still be on its way.
            self.stderr.wait_for_eof(STDERR_EOF_WAIT);
        }
        let label = &self.shared.label;
        let how = match exit {
            Some(exit) if exit.code.is_some() => {
                format!("{label} exited with code {}", exit.code.unwrap_or_default())
            }
            Some(exit) if exit.signal.is_some() => {
                format!(
                    "{label} was stopped by signal {}",
                    exit.signal.unwrap_or_default()
                )
            }
            _ if self.closed.load(Ordering::SeqCst) => {
                format!("the connection to {label} was closed")
            }
            _ => format!("{label} stopped answering"),
        };
        let message = match self.stderr.summary(5) {
            Some(stderr) => format!("{how}: {stderr}"),
            None => how,
        };
        AgentError::ProcessFailed {
            message,
            exit_code: exit.and_then(|exit| exit.code),
        }
    }

    /// Closes the connection and stops the agent. Sessions on it end too.
    #[allow(
        clippy::disallowed_methods,
        reason = "polls through the agent's grace to exit, and its worker's to end: neither the process service nor a thread's handle has a wait that gives up"
    )]
    pub fn shutdown(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Ending the dispatch loop drops the transport, which closes the agent's stdin.
        if let Some(stop) = lock(&self.stop).take() {
            let _ = stop.send(());
        }
        let deadline = Instant::now() + self.options.shutdown_grace;
        let graceful = loop {
            if matches!(self.process.try_wait(), Ok(Some(_))) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.shared.ctx.log().info(
            LOG_TARGET,
            &format!(
                "acp.agent.shutdown agent={} pid={} forced={}",
                self.shared.label,
                self.process.pid(),
                !graceful
            ),
        );
        // Descendants can remain even when the agent itself exited.
        let _ = self.process.terminate();
        self.process_token.cancel();
        if let Some(worker) = lock(&self.worker).take() {
            let deadline = Instant::now() + Duration::from_secs(1);
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }

    pub(crate) fn respond_permission(
        responder: v1::Responder<Value>,
        response: &RequestPermissionResponse,
    ) {
        let value = serde_json::to_value(response).unwrap_or(Value::Null);
        let _ = responder.respond(value);
    }
}

impl Drop for AcpConnection {
    fn drop(&mut self) {
        self.shutdown();
    }
}

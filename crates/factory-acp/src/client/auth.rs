//! Signing in: the agent's auth methods and status, `authenticate` (with URL elicitations and the
//! URLs the agent prints bridged to [`AuthEvent`]s, and `$/cancel_request` on Cancel), `logout`,
//! running a terminal sign-in command (Claude's `_meta["terminal-auth"]`), and
//! [`AcpConnection::sign_in`], which runs whichever of those a method needs and re-reads the
//! status.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelRegistration, CancelToken, ModuleContext,
    agent::{AgentError, AuthEvent, AuthEventSink, AuthMethod, AuthMethodKind, AuthStatus},
    services::{ProcessExit, ProcessSpec},
};
use serde_json::{Map, Value, json};

use super::{
    AcpConnection,
    connection::{Shared, SignInBridge},
    error::CallError,
    lock,
};

/// A command that signs in from a terminal, from an auth method's `_meta["terminal-auth"]` or
/// an ACP `terminal` auth method. It needs no terminal in practice: Claude's opens the browser
/// and waits for the callback.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TerminalAuthCommand {
    /// The program to run; `None` for the agent's own executable (ACP `terminal` methods).
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub label: Option<String>,
}

impl TerminalAuthCommand {
    fn from_json(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        let program = fields
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.is_empty())
            .map(PathBuf::from);
        Some(Self {
            program,
            args: strings(fields.get("args")),
            env: string_map(fields.get("env")),
            label: fields
                .get("label")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    /// The spec to run the command with: the agent's own spec (its environment, folder and
    /// environment mode, so the login lands where the agent looks for it), with this program,
    /// these arguments and these variables on top.
    pub fn spec(&self, agent: &ProcessSpec) -> ProcessSpec {
        let mut spec = agent.clone();
        if let Some(program) = &self.program {
            spec.program = program.clone();
        }
        spec.args = self.args.clone();
        for (name, value) in &self.env {
            spec.env.insert(name.clone(), value.clone());
        }
        spec.stdin_bytes = None;
        spec
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    match value {
        Some(Value::Object(fields)) => fields
            .iter()
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
            .collect(),
        // ACP's own shape: [{name, value}].
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                Some((
                    item.get("name")?.as_str()?.to_owned(),
                    item.get("value")?.as_str()?.to_owned(),
                ))
            })
            .collect(),
        _ => BTreeMap::new(),
    }
}

/// One of the sign-in methods the agent listed in `initialize`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AcpAuthMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// How to sign in from a terminal, when the method works that way.
    pub terminal: Option<TerminalAuthCommand>,
    pub meta: Option<Map<String, Value>>,
}

impl AcpAuthMethod {
    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        let id = fields.get("id")?.as_str()?.to_owned();
        let meta = fields.get("_meta").and_then(Value::as_object).cloned();
        let terminal = meta
            .as_ref()
            .and_then(|meta| meta.get("terminal-auth"))
            .and_then(TerminalAuthCommand::from_json)
            .or_else(|| {
                (fields.get("type").and_then(Value::as_str) == Some("terminal")).then(|| {
                    TerminalAuthCommand {
                        program: None,
                        args: strings(fields.get("args")),
                        env: string_map(fields.get("env")),
                        label: None,
                    }
                })
            });
        Some(Self {
            name: fields
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned(),
            description: fields
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            id,
            terminal,
            meta,
        })
    }

    /// The method for Bruk's settings page, drawn as `kind`.
    pub fn to_auth_method(&self, kind: AuthMethodKind) -> AuthMethod {
        let method = AuthMethod::new(&self.id, &self.name, kind);
        match &self.description {
            Some(description) => method.with_description(description),
            None => method,
        }
    }
}

/// Whether the agent is signed in, as `auth/status` and `auth/status_update` say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AcpAuthState {
    Authenticated,
    Unauthenticated,
    /// The agent needs no sign-in.
    NotRequired,
    #[default]
    Unknown,
}

impl AcpAuthState {
    fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().replace('-', "_").as_str() {
            "authenticated" | "signed_in" | "logged_in" => Some(Self::Authenticated),
            "unauthenticated" | "signed_out" | "logged_out" | "none" => Some(Self::Unauthenticated),
            "not_required" | "notrequired" => Some(Self::NotRequired),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// An account the agent is signed in to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AcpAccount {
    pub label: String,
    /// More about the account (Claude: `"ANTHROPIC_API_KEY"` for a key from the environment).
    pub description: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    pub organization: Option<String>,
    pub active: Option<bool>,
    /// What kind of login it is, from the agent's `_meta` (Claude's `_meta.claudeCode.kind`:
    /// `account`, `api_key`, `external` for a cloud provider, or `gateway`).
    pub kind: Option<String>,
}

/// Whether the agent is signed in, and to what.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AcpAuthStatus {
    pub state: AcpAuthState,
    pub accounts: Vec<AcpAccount>,
    /// From the legacy `_auth/status_update` (Codex), or the active account's `_meta`:
    /// `account`, `api_key`, `external`, `gateway` or `none`.
    pub account_kind: Option<String>,
    pub plan: Option<String>,
    pub email: Option<String>,
}

/// The `kind` in an account's `_meta`, at its top or under the agent's own key
/// (`_meta.claudeCode.kind`).
fn meta_kind(fields: &Map<String, Value>) -> Option<String> {
    let meta = fields.get("_meta")?.as_object()?;
    let kind = |fields: &Map<String, Value>| text_field(fields, &["kind"]);
    kind(meta).or_else(|| meta.values().filter_map(Value::as_object).find_map(kind))
}

fn text_field(fields: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| fields.get(*key).and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

impl AcpAuthStatus {
    pub fn new(state: AcpAuthState) -> Self {
        Self {
            state,
            ..Self::default()
        }
    }

    pub fn is_signed_in(&self) -> bool {
        matches!(
            self.state,
            AcpAuthState::Authenticated | AcpAuthState::NotRequired
        )
    }

    /// The account in use: the one marked active, or the first.
    pub fn active_account(&self) -> Option<&AcpAccount> {
        self.accounts
            .iter()
            .find(|account| account.active == Some(true))
            .or_else(|| self.accounts.first())
    }

    /// Who is signed in, for display: the email, or the active account's.
    pub fn account_label(&self) -> Option<String> {
        let account = self.active_account();
        self.email.clone().or_else(|| {
            account.map(|account| {
                account
                    .email
                    .clone()
                    .unwrap_or_else(|| account.label.clone())
            })
        })
    }

    /// The status for Bruk, offering `methods` when signed out.
    pub fn to_auth_status(&self, methods: Vec<AuthMethod>) -> AuthStatus {
        match self.state {
            AcpAuthState::Authenticated | AcpAuthState::NotRequired => AuthStatus::SignedIn {
                method_id: None,
                account_label: self.account_label(),
                plan: self.plan.clone(),
                shared_machine_wide: false,
                linked_login: false,
            },
            AcpAuthState::Unauthenticated => AuthStatus::signed_out(methods),
            AcpAuthState::Unknown => AuthStatus::Unknown {
                reason: "the agent didn't say whether it is signed in".to_owned(),
                methods,
            },
        }
    }

    /// Takes in an `auth/status` answer or an `auth/status_update`.
    pub fn merge_standard(&mut self, params: &Value) {
        let Some(fields) = params.as_object() else {
            return;
        };
        if let Some(state) = fields
            .get("state")
            .and_then(Value::as_str)
            .and_then(AcpAuthState::parse)
        {
            self.state = state;
            if state == AcpAuthState::Unauthenticated {
                self.plan = None;
                self.email = None;
                self.account_kind = None;
            }
        }
        if let Some(accounts) = fields.get("accounts").and_then(Value::as_array) {
            self.accounts = accounts
                .iter()
                .filter_map(|account| {
                    let fields = account.as_object()?;
                    Some(AcpAccount {
                        label: text_field(fields, &["label", "name", "email"])?,
                        description: text_field(fields, &["description"]),
                        email: text_field(fields, &["email"]),
                        name: text_field(fields, &["name"]),
                        organization: text_field(fields, &["organization"]),
                        active: fields.get("active").and_then(Value::as_bool),
                        kind: meta_kind(fields),
                    })
                })
                .collect();
            if let Some(kind) = self
                .active_account()
                .and_then(|account| account.kind.clone())
            {
                self.account_kind = Some(kind);
            }
        }
    }

    /// Takes in a legacy `_auth/status_update`: the account kind, plan and email, at the top level
    /// or under `account`, `auth` or `status`.
    pub fn merge_legacy(&mut self, params: &Value) {
        let Some(top) = params.as_object() else {
            return;
        };
        let mut levels = vec![top];
        for key in ["account", "auth", "status"] {
            if let Some(nested) = top.get(key).and_then(Value::as_object) {
                levels.push(nested);
            }
        }
        let find = |keys: &[&str]| levels.iter().find_map(|fields| text_field(fields, keys));
        let kind = find(&["kind", "accountKind", "authKind", "authType", "type"]);
        let state = find(&["state", "status"]).and_then(|state| AcpAuthState::parse(&state));
        let flag = levels
            .iter()
            .find_map(|fields| fields.get("authenticated").and_then(Value::as_bool));
        if let Some(plan) = find(&["plan", "planType", "subscription", "subscriptionType"]) {
            self.plan = Some(plan);
        }
        if let Some(email) = find(&["email", "accountEmail"]) {
            self.email = Some(email);
        }
        let state = state
            .or(flag.map(|flag| {
                if flag {
                    AcpAuthState::Authenticated
                } else {
                    AcpAuthState::Unauthenticated
                }
            }))
            .or(kind.as_deref().map(|kind| {
                if kind == "none" {
                    AcpAuthState::Unauthenticated
                } else {
                    AcpAuthState::Authenticated
                }
            }));
        if let Some(state) = state {
            self.state = state;
        }
        if kind.is_some() {
            self.account_kind = kind;
        }
        if self.state == AcpAuthState::Unauthenticated {
            self.plan = None;
            self.email = None;
        }
    }
}

impl Shared {
    pub(crate) fn on_auth_update(&self, method: &str, params: &Value) {
        let mut auth = lock(&self.auth);
        let status = auth.status.get_or_insert_with(AcpAuthStatus::default);
        if method == "auth/status_update" {
            status.merge_standard(params);
        } else {
            status.merge_legacy(params);
        }
        auth.pushes += 1;
        drop(auth);
        self.auth_changed.notify_all();
    }

    /// Wakes the threads waiting for a status ([`AcpConnection::wait_for_auth_push`], say), to
    /// look again at whether to go on: their token fired, or the connection ended. Taking the lock
    /// first makes sure a waiter that hasn't seen it yet is waiting.
    pub(crate) fn wake_auth_waiters(&self) {
        drop(lock(&self.auth));
        self.auth_changed.notify_all();
    }

    /// A line the agent printed outside the protocol. While `authenticate` runs, what the adapter
    /// finds in it ([`AcpAdapter::sign_in_output_events`](super::AcpAdapter::sign_in_output_events))
    /// goes to the sign-in, each URL once.
    pub(crate) fn on_sign_in_output(&self, line: &str, from_stderr: bool) {
        let method_id = match lock(&self.auth).sign_in.as_ref() {
            Some(bridge) if !bridge.cancel.is_cancelled() => bridge.method_id.clone(),
            _ => return,
        };
        let events = self
            .adapter
            .sign_in_output_events(&method_id, line, from_stderr);
        if events.is_empty() {
            return;
        }
        let mut auth = lock(&self.auth);
        let Some(bridge) = auth.sign_in.as_mut() else {
            return;
        };
        if bridge.method_id != method_id {
            return;
        }
        for event in events {
            if bridge.is_new(&event) {
                bridge.send(event);
            }
        }
    }
}

/// Clears the sign-in bridge when `authenticate` returns.
struct BridgeGuard<'a>(&'a Shared);

impl Drop for BridgeGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.auth).sign_in = None;
    }
}

impl AcpConnection {
    /// The latest status the agent pushed (`auth/status_update` and the legacy
    /// `_auth/status_update`), if it pushed one.
    pub fn pushed_auth_status(&self) -> Option<AcpAuthStatus> {
        lock(&self.shared.auth).status.clone()
    }

    /// Wakes the waits for a status when `cancel` fires, while the registration lives. Register
    /// before taking the lock: a token that fired already runs the hook at once.
    fn wake_auth_on_cancel(&self, cancel: &CancelToken) -> CancelRegistration {
        let shared = self.shared.clone();
        cancel.on_cancel(move || shared.wake_auth_waiters())
    }

    /// Whether the agent is signed in: from `auth/status` when it offers that, and otherwise the
    /// status it pushes, waiting up to `wait` for one (Claude pushes it just after
    /// `initialize`). `None` when the agent says nothing either way.
    pub fn auth_status(
        &self,
        wait: Duration,
        cancel: &CancelToken,
    ) -> Result<Option<AcpAuthStatus>, AgentError> {
        let answer = if self.info.auth_status {
            Some(self.request(
                "auth/status",
                json!({}),
                Some(self.options.request_timeout),
                Some(cancel),
            )?)
        } else {
            None
        };
        self.resolve_auth_status(answer.as_ref(), wait, cancel)
    }

    fn resolve_auth_status(
        &self,
        answer: Option<&Value>,
        wait: Duration,
        cancel: &CancelToken,
    ) -> Result<Option<AcpAuthStatus>, AgentError> {
        let deadline = Instant::now() + wait;
        let _wake = self.wake_auth_on_cancel(cancel);
        let mut auth = lock(&self.shared.auth);
        if let Some(answer) = answer {
            // Codex initially answers "unknown" while it reads the account, then pushes the
            // result. That placeholder can arrive after the push on the dispatch thread.
            let status = auth.status.get_or_insert_with(AcpAuthStatus::default);
            if answer["state"] != "unknown" {
                status.merge_standard(answer);
            }
        }
        while auth
            .status
            .as_ref()
            .is_none_or(|s| s.state == AcpAuthState::Unknown)
            && !cancel.is_cancelled()
            && !self.has_ended()
        {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            auth = self
                .shared
                .auth_changed
                .wait_timeout(auth, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(auth, _)| auth);
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        Ok(auth.status.clone())
    }

    /// Waits up to `wait` for the agent to push a status after the one it pushed last, and
    /// returns the latest. Stops waiting when `cancel` fires or the connection ends.
    pub fn wait_for_auth_push(
        &self,
        after: u64,
        wait: Duration,
        cancel: &CancelToken,
    ) -> Option<AcpAuthStatus> {
        let deadline = Instant::now() + wait;
        let _wake = self.wake_auth_on_cancel(cancel);
        let mut auth = lock(&self.shared.auth);
        while auth.pushes <= after && !self.has_ended() && !cancel.is_cancelled() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            auth = self
                .shared
                .auth_changed
                .wait_timeout(auth, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(auth, _)| auth);
        }
        auth.status.clone()
    }

    /// How many statuses the agent has pushed, for [`AcpConnection::wait_for_auth_push`].
    pub fn auth_pushes(&self) -> u64 {
        lock(&self.shared.auth).pushes
    }

    /// Signs in with `authenticate`, and returns the agent's answer.
    ///
    /// URL elicitations the agent sends meanwhile (Codex's device code) come out of `events` as
    /// the adapter's [`elicitation_auth_events`](super::AcpAdapter::elicitation_auth_events), and
    /// are accepted once shown. So do the URLs it prints on stderr (Antigravity's Google login), as
    /// the adapter's [`sign_in_output_events`](super::AcpAdapter::sign_in_output_events) has them,
    /// each once. When `cancel` fires or `timeout` passes, the request is cancelled with
    /// `$/cancel_request` (which stops Codex's browser login and frees its fixed port), and
    /// elicitations that arrive after that are declined.
    pub fn authenticate(
        &self,
        method_id: &str,
        meta: Option<Map<String, Value>>,
        events: &dyn AuthEventSink,
        timeout: Option<Duration>,
        cancel: &CancelToken,
    ) -> Result<Value, AgentError> {
        let (tx, rx) = mpsc::channel::<AuthEvent>();
        {
            let mut auth = lock(&self.shared.auth);
            if auth.sign_in.is_some() {
                return Err(AgentError::other(format!(
                    "{} is already signing in",
                    self.shared.label
                )));
            }
            auth.sign_in = Some(SignInBridge {
                method_id: method_id.to_owned(),
                events: tx,
                cancel: cancel.clone(),
                urls: BTreeSet::new(),
                wake: None,
            });
        }
        let _bridge = BridgeGuard(&self.shared);
        let mut params = json!({ "methodId": method_id });
        if let Some(meta) = meta {
            params["_meta"] = Value::Object(meta);
        }
        let error = |err| self.agent_error(err, "authenticate", &[], false);
        let pending = self.send("authenticate", params).map_err(error)?;
        // What the bridge gets from now on wakes the wait below; what it got before is passed on
        // first.
        if let Some(bridge) = lock(&self.shared.auth).sign_in.as_mut() {
            bridge.wake = Some(pending.sign_in_waker());
        }
        let _registration = cancel.on_cancel(pending.waker());
        let forward = || {
            while let Ok(event) = rx.try_recv() {
                events.emit(event);
            }
        };
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        loop {
            forward();
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                pending.cancel_request();
                forward();
                return Err(AgentError::Timeout {
                    after_secs: timeout.map(|timeout| timeout.as_secs()),
                });
            }
            match pending.wait(left) {
                // The time ran out, or there is an event to pass on.
                None => {}
                Some(Ok(answer)) => {
                    forward();
                    return Ok(answer);
                }
                Some(Err(CallError::Cancelled)) => {
                    pending.cancel_request();
                    pending.wait_out(self.options.cancel_grace);
                    forward();
                    return Err(AgentError::Cancelled);
                }
                Some(Err(err)) => {
                    forward();
                    return Err(error(err));
                }
            }
        }
    }

    /// Signs out with `logout` (or the older `auth/logout`).
    pub fn logout(&self, cancel: &CancelToken) -> Result<(), AgentError> {
        let timeout = Some(self.options.request_timeout);
        match self.request("logout", json!({}), timeout, Some(cancel)) {
            Err(AgentError::Unsupported { .. }) => self
                .request("auth/logout", json!({}), timeout, Some(cancel))
                .map(drop),
            other => other.map(drop),
        }
    }

    /// Signs in with `method_id`, whichever way the method works, and returns the status
    /// afterwards.
    ///
    /// A method with a terminal command (Claude's `_meta["terminal-auth"]`, or an ACP `terminal`
    /// method) runs it with [`run_terminal_auth`] and the agent's own spec, its URLs reported as
    /// [`SignInOptions::terminal_urls`] says. Any other method goes through
    /// [`AcpConnection::authenticate`] with [`SignInOptions::meta`]. The whole sign-in gives up
    /// when `cancel` fires or [`SignInOptions::timeout`] passes, stopping the login command or
    /// sending `$/cancel_request`.
    ///
    /// The status is then read again: from `auth/status` when the agent offers it, and otherwise
    /// the status it pushes next, waiting up to [`SignInOptions::status_wait`] for it (it may take
    /// a few seconds). An agent that says nothing is taken to be signed in, since the method
    /// succeeded.
    pub fn sign_in(
        &self,
        method_id: &str,
        options: SignInOptions,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AcpAuthStatus, AgentError> {
        let Some(method) = self.info.auth_method(method_id) else {
            return Err(AgentError::Unsupported {
                operation: format!(
                    "signing in to {} with `{method_id}`, which it doesn't offer",
                    self.shared.label
                ),
            });
        };
        let started = Instant::now();
        let deadline = options
            .timeout
            .and_then(|timeout| started.checked_add(timeout));
        let pushes = self.auth_pushes();
        match &method.terminal {
            Some(command) => run_terminal_auth(
                &self.shared.ctx,
                command.spec(&self.spec),
                options.terminal_urls,
                events,
                options.timeout,
                cancel,
            )?,
            None => {
                self.authenticate(method_id, options.meta, events, options.timeout, cancel)?;
            }
        }
        let left = |cap: Duration| match deadline {
            Some(deadline) => deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_default()
                .min(cap),
            None => cap,
        };
        if self.info.auth_status {
            let answer = self
                .request(
                    "auth/status",
                    json!({}),
                    Some(left(self.options.request_timeout).max(Duration::from_millis(1))),
                    Some(cancel),
                )
                .map_err(|err| match err {
                    AgentError::Timeout { .. } => AgentError::Timeout {
                        after_secs: options.timeout.map(|timeout| timeout.as_secs()),
                    },
                    other => other,
                })?;
            return Ok(self
                .resolve_auth_status(Some(&answer), left(options.status_wait), cancel)?
                .unwrap_or_default());
        }
        let pushed = self.wait_for_auth_push(pushes, left(options.status_wait), cancel);
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        Ok(match pushed {
            Some(status) if self.auth_pushes() > pushes => status,
            stale => AcpAuthStatus {
                state: AcpAuthState::Authenticated,
                ..stale.unwrap_or_default()
            },
        })
    }
}

/// How long [`AcpConnection::sign_in`] waits by default for the agent to say how it's signed in
/// afterwards ([`SignInOptions::status_wait`]).
const STATUS_AFTER_SIGN_IN: Duration = Duration::from_secs(5);

/// How [`AcpConnection::sign_in`] signs in.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SignInOptions {
    /// `_meta` for `authenticate` (Codex's API key goes in `_meta["api-key"]`).
    pub meta: Option<Map<String, Value>>,
    /// Who opens the URLs a terminal sign-in command prints. Claude's opens the browser itself.
    pub terminal_urls: UrlOpening,
    /// How long the sign-in may take, re-reading the status included. `None` waits as long as
    /// it takes, which only a caller with a Cancel of its own should do.
    pub timeout: Option<Duration>,
    /// How long, at most, re-reading the status waits for the agent to say how it's signed in:
    /// the status it pushes next, or a known state after an `auth/status` answer of `unknown`.
    /// Five seconds unless set, and never past `timeout`.
    pub status_wait: Duration,
}

impl SignInOptions {
    /// Options for `authenticate` with no `_meta`, whose terminal commands' URLs the host opens,
    /// giving up after `timeout`.
    pub fn new(timeout: Option<Duration>) -> Self {
        Self {
            meta: None,
            terminal_urls: UrlOpening::HostOpens,
            timeout,
            status_wait: STATUS_AFTER_SIGN_IN,
        }
    }

    #[must_use]
    pub fn with_meta(mut self, meta: Map<String, Value>) -> Self {
        self.meta = Some(meta);
        self
    }

    #[must_use]
    pub fn with_terminal_urls(mut self, urls: UrlOpening) -> Self {
        self.terminal_urls = urls;
        self
    }

    #[must_use]
    pub fn with_status_wait(mut self, wait: Duration) -> Self {
        self.status_wait = wait;
        self
    }
}

/// Who opens the URLs a terminal sign-in command prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UrlOpening {
    /// The command opens the default browser itself (Claude's login): the URLs it prints are only
    /// shown, as [`AuthEvent::already_opened_url`].
    AlreadyOpened,
    /// The host opens them ([`AuthEvent::open_url`]).
    HostOpens,
}

/// The URLs in a line the agent printed, as [`AuthEvent::OpenUrl`]s opened as `urls` says.
pub fn url_events(line: &str, urls: UrlOpening) -> Vec<AuthEvent> {
    find_urls(line)
        .into_iter()
        .map(|url| match urls {
            UrlOpening::AlreadyOpened => AuthEvent::already_opened_url(url),
            UrlOpening::HostOpens => AuthEvent::open_url(url),
        })
        .collect()
}

/// The URLs in a line of output.
pub fn find_urls(line: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = line;
    while let Some(start) = [rest.find("https://"), rest.find("http://")]
        .into_iter()
        .flatten()
        .min()
    {
        let candidate = &rest[start..];
        let end = candidate
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(candidate.len());
        let url = candidate[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
        if url.len() > "https://".len() {
            urls.push(url.to_owned());
        }
        rest = &candidate[end..];
    }
    urls
}

/// What wakes a terminal sign-in waiting for its command.
enum LoginOutput {
    /// A line the command printed.
    Line(String),
    /// The caller's token fired.
    Cancelled,
}

/// How often a terminal sign-in looks whether its command has exited, between the lines it
/// prints.
const EXIT_POLL: Duration = Duration::from_millis(50);

fn read_lines(source: Box<dyn Read + Send>, lines: mpsc::Sender<LoginOutput>) {
    let reader = BufReader::new(source);
    for line in reader.split(b'\n') {
        let Ok(line) = line else { break };
        let line = String::from_utf8_lossy(&line).trim().to_owned();
        if !line.is_empty() && lines.send(LoginOutput::Line(line)).is_err() {
            break;
        }
    }
}

/// Runs a terminal sign-in command (`spec`, usually from [`TerminalAuthCommand::spec`]) and waits
/// for it to exit, reporting each URL it prints as an [`AuthEvent::OpenUrl`] and other lines as
/// [`AuthEvent::Status`].
///
/// The command is stopped when `cancel` fires or `timeout` passes. It succeeds when the command
/// exits 0; re-read the agent's status afterwards.
pub fn run_terminal_auth(
    ctx: &ModuleContext,
    spec: ProcessSpec,
    urls: UrlOpening,
    events: &dyn AuthEventSink,
    timeout: Option<Duration>,
    cancel: &CancelToken,
) -> Result<(), AgentError> {
    let program = spec.program_name();
    let token = CancelToken::new();
    let process = ctx.process().spawn_piped(spec, &token)?;
    // Kept open: Claude's login also accepts a code pasted on stdin, and reads EOF as giving up.
    let _stdin = process.take_stdin();
    let (tx, rx) = mpsc::channel::<LoginOutput>();
    let mut readers = Vec::new();
    for source in [process.take_stdout(), process.take_stderr()]
        .into_iter()
        .flatten()
    {
        let tx = tx.clone();
        readers.push(thread::spawn(move || read_lines(source, tx)));
    }
    // Cancel stops the command at once, through the token it was started with, and wakes the wait
    // below. The hook keeps a sender, so the channel stays open once the command closes its
    // output, and the wait still waits.
    let on_cancel = {
        let token = token.clone();
        cancel.on_cancel(move || {
            token.cancel();
            let _ = tx.send(LoginOutput::Cancelled);
        })
    };

    let mut seen = BTreeSet::new();
    let mut tail: Vec<String> = Vec::new();
    let mut report = |line: String| {
        let found = find_urls(&line);
        if found.is_empty() {
            events.emit(AuthEvent::Status {
                message: line.clone(),
            });
        }
        for url in found {
            if seen.insert(url.clone()) {
                events.emit(match urls {
                    UrlOpening::AlreadyOpened => AuthEvent::already_opened_url(url),
                    UrlOpening::HostOpens => AuthEvent::open_url(url),
                });
            }
        }
        if tail.len() == 5 {
            tail.remove(0);
        }
        tail.push(line);
    };
    let stop = |process: &dyn factory_module_api::services::PipedProcess| {
        let _ = process.terminate();
        token.cancel();
    };
    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    let exit: ProcessExit = loop {
        if cancel.is_cancelled() {
            stop(&*process);
            return Err(AgentError::Cancelled);
        }
        let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        if left.is_some_and(|left| left.is_zero()) {
            stop(&*process);
            return Err(AgentError::Timeout {
                after_secs: timeout.map(|timeout| timeout.as_secs()),
            });
        }
        match process.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) => {}
            Err(err) => {
                stop(&*process);
                return Err(err.into());
            }
        }
        let slice = left.map_or(EXIT_POLL, |left| left.min(EXIT_POLL));
        match rx.recv_timeout(slice) {
            Ok(LoginOutput::Line(line)) => report(line),
            Ok(LoginOutput::Cancelled) | Err(RecvTimeoutError::Timeout) => {}
            // Nothing can send any more (the hook has run): wait rather than spin.
            Err(RecvTimeoutError::Disconnected) => {
                cancel.wait_timeout(slice);
            }
        }
    };
    // What it printed just before exiting: the readers end with its output, once the hook's sender
    // has gone.
    drop(on_cancel);
    let drain_until = Instant::now() + Duration::from_millis(500);
    while let Some(left) = drain_until.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(LoginOutput::Line(line)) => report(line),
            Ok(LoginOutput::Cancelled) | Err(_) => break,
        }
    }
    token.cancel();
    // The cancel hook can stop the command between the loop's check and try_wait.
    // Check the caller's token again before treating that exit as a login failure.
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    if exit.success() {
        return Ok(());
    }
    let how = match (exit.code, exit.signal) {
        (Some(code), _) => format!("`{program}` exited with code {code}"),
        (None, Some(signal)) => format!("`{program}` was stopped by signal {signal}"),
        (None, None) => format!("`{program}` failed"),
    };
    let message = if tail.is_empty() {
        how
    } else {
        format!("{how}: {}", tail.join("\n"))
    };
    Err(AgentError::ProcessFailed {
        message,
        exit_code: exit.code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_auth_comes_from_meta_or_the_terminal_type() {
        let claude = AcpAuthMethod::from_json(&json!({
            "id": "claude-ai-login",
            "name": "Claude subscription",
            "_meta": { "terminal-auth": {
                "command": "/opt/claude-agent-acp",
                "args": ["--cli", "auth", "login", "--claudeai"],
                "env": { "NO_COLOR": "1" },
                "label": "Claude Login",
            }}
        }))
        .unwrap();
        let command = claude.terminal.clone().unwrap();
        assert_eq!(
            command.program,
            Some(PathBuf::from("/opt/claude-agent-acp"))
        );
        assert_eq!(command.args, ["--cli", "auth", "login", "--claudeai"]);

        let base = ProcessSpec::new("/opt/claude-agent-acp")
            .with_arg("--acp")
            .with_env("CLAUDE_CONFIG_DIR", "/data/claude");
        let spec = command.spec(&base);
        assert_eq!(spec.args, ["--cli", "auth", "login", "--claudeai"]);
        assert_eq!(
            spec.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/data/claude")
        );
        assert_eq!(spec.env.get("NO_COLOR").map(String::as_str), Some("1"));

        let terminal = AcpAuthMethod::from_json(&json!({
            "id": "login", "name": "Log in", "type": "terminal",
            "args": ["login"], "env": { "A": "b" }
        }))
        .unwrap();
        let command = terminal.terminal.unwrap();
        assert_eq!(command.program, None);
        assert_eq!(
            command.spec(&base).program,
            PathBuf::from("/opt/claude-agent-acp")
        );

        let plain =
            AcpAuthMethod::from_json(&json!({ "id": "api-key", "name": "API key" })).unwrap();
        assert_eq!(plain.terminal, None);
        assert_eq!(AcpAuthMethod::from_json(&json!({ "name": "no id" })), None);
    }

    #[test]
    fn statuses_merge_standard_and_legacy_updates() {
        let mut status = AcpAuthStatus::default();
        status.merge_standard(&json!({
            "state": "authenticated",
            "accounts": [{ "label": "Work", "email": "me@example.com", "active": true }]
        }));
        assert!(status.is_signed_in());
        assert_eq!(status.account_label().as_deref(), Some("me@example.com"));

        status
            .merge_legacy(&json!({ "kind": "account", "plan": "pro", "email": "me@example.com" }));
        assert_eq!(status.account_kind.as_deref(), Some("account"));
        assert_eq!(status.plan.as_deref(), Some("pro"));
        assert_eq!(
            status.to_auth_status(Vec::new()),
            AuthStatus::SignedIn {
                method_id: None,
                account_label: Some("me@example.com".into()),
                plan: Some("pro".into()),
                shared_machine_wide: false,
                linked_login: false,
            }
        );

        status.merge_legacy(&json!({ "account": { "kind": "none" } }));
        assert_eq!(status.state, AcpAuthState::Unauthenticated);
        assert_eq!(status.plan, None);
        let methods = vec![AuthMethod::new(
            "api-key",
            "API key",
            AuthMethodKind::ApiKey,
        )];
        assert_eq!(
            status.to_auth_status(methods.clone()),
            AuthStatus::signed_out(methods)
        );
    }

    #[test]
    fn claudes_status_says_what_kind_of_login_it_is() {
        // claude-agent-acp's `auth/status` with a key in its environment.
        let mut status = AcpAuthStatus::default();
        status.merge_standard(&json!({
            "state": "authenticated",
            "accounts": [{
                "label": "Anthropic API key", "description": "ANTHROPIC_API_KEY", "active": true,
                "_meta": { "claudeCode": { "kind": "api_key", "detail": "ANTHROPIC_API_KEY" } },
            }],
        }));
        let account = status.active_account().unwrap();
        assert_eq!(account.kind.as_deref(), Some("api_key"));
        assert_eq!(account.description.as_deref(), Some("ANTHROPIC_API_KEY"));
        assert_eq!(status.account_kind.as_deref(), Some("api_key"));
        assert_eq!(status.account_label().as_deref(), Some("Anthropic API key"));

        // An account without a kind leaves the one known alone.
        status.merge_standard(&json!({
            "state": "authenticated", "accounts": [{ "label": "AWS Bedrock", "active": true }],
        }));
        assert_eq!(status.active_account().unwrap().kind, None);
        assert_eq!(status.account_kind.as_deref(), Some("api_key"));
        status.merge_standard(&json!({
            "state": "authenticated",
            "accounts": [{ "label": "AWS Bedrock", "_meta": { "kind": "external" } }],
        }));
        assert_eq!(status.account_kind.as_deref(), Some("external"));
    }

    #[test]
    fn urls_are_found_in_output() {
        assert_eq!(
            find_urls("Opening https://claude.ai/oauth/authorize?code=true&x=1 in your browser."),
            ["https://claude.ai/oauth/authorize?code=true&x=1"]
        );
        assert_eq!(
            find_urls("Visit (http://localhost:1455/cb) or \"https://a.example/b\""),
            ["http://localhost:1455/cb", "https://a.example/b"]
        );
        assert!(find_urls("Login successful.").is_empty());
    }
}

//! Sessions: the module API's [`AgentSession`] over an ACP connection.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use agent_client_protocol::v1::{self, schema as acp};
use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentEvent, AgentSession, AgentSessionCallbacks, McpServerState, PromptOutcome,
        PromptRequest, SessionConfigOption, SessionStartRequest, StopReason, UsageReport,
        pins_model_version,
    },
    services::{LogLevel, diagnostic_id},
    settings::SelectChoice,
};
use serde_json::{Map, Value, json};

use super::{
    AcpConnection, ConfigSetting, ConfigValue, EventFilter, OpenKind, SessionOpen,
    adapter::{find_option, is_on_model, offered_choice},
    connection::{EarlyMessage, Shared},
    content,
    error::{CallError, mentions},
    events::{self, EventState, ToolInfo},
    lock, permission,
    usage::{TurnTokens, UsageTracker},
};
use crate::{choices::SessionChoices, instructions};

/// How long closing a session waits for `session/close`.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How a session is opened, beyond the [`SessionStartRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionOptions {
    /// Closing the session also shuts the connection down (one agent process per session). On
    /// by default.
    pub close_connection: bool,
    /// The session's running cost before it was reopened, in millionths of a dollar, when the
    /// module kept it. Without it, a reopened session's first turn has no cost unless the agent
    /// reports its total while reopening.
    pub cost_baseline_micros: Option<u64>,
    /// How long one turn may run. By default
    /// [`SessionStartRequest::timeout_secs`], or as long as it takes.
    pub turn_timeout: Option<Duration>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            close_connection: true,
            cost_baseline_micros: None,
            turn_timeout: None,
        }
    }
}

impl SessionOptions {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_close_connection(mut self, close: bool) -> Self {
        self.close_connection = close;
        self
    }

    #[must_use]
    pub fn with_cost_baseline_micros(mut self, micros: u64) -> Self {
        self.cost_baseline_micros = Some(micros);
        self
    }

    #[must_use]
    pub fn with_turn_timeout(mut self, timeout: Duration) -> Self {
        self.turn_timeout = Some(timeout);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for the open request's answer. A `session/load` without replay drops the
    /// conversation it streams back.
    Opening {
        drop_history: bool,
    },
    Open,
    Closed,
}

struct Turn {
    snapshot: Option<TurnTokens>,
    update_model: Option<String>,
    cancel_requested: bool,
    /// Wakes the thread waiting for the turn's answer.
    wake: Option<Box<dyn Fn() + Send>>,
}

struct Modes {
    current: String,
    available: Vec<String>,
}

struct State {
    phase: Phase,
    events: EventState,
    filter: Option<Box<dyn EventFilter>>,
    options: Vec<SessionConfigOption>,
    boolean_options: HashSet<String>,
    modes: Option<Modes>,
    usage: UsageTracker,
    turn: Option<Turn>,
    /// The agent was seen in another mode than the session's since it was last put back.
    mode_drift_reported: bool,
}

impl State {
    fn set_options(&mut self, options: &[Value], adapter: &dyn super::AcpAdapter) {
        self.options.clear();
        self.boolean_options.clear();
        for (option, boolean) in read_options(options, adapter) {
            if boolean {
                self.boolean_options.insert(option.id.clone());
            }
            self.options.push(option);
        }
    }

    fn set_mode(&mut self, mode_id: &str) {
        if let Some(modes) = &mut self.modes {
            modes.current = mode_id.to_owned();
        }
        if let Some(option) = self
            .options
            .iter_mut()
            .find(|option| option.category.as_deref() == Some("mode") || option.id == "mode")
        {
            option.current_value = mode_id.to_owned();
        }
    }

    /// The agent's current mode, when it has modes.
    fn current_mode(&self) -> Option<String> {
        self.modes
            .as_ref()
            .map(|modes| modes.current.clone())
            .or_else(|| {
                self.options
                    .iter()
                    .find(|option| {
                        option.category.as_deref() == Some("mode") || option.id == "mode"
                    })
                    .map(|option| option.current_value.clone())
            })
    }

    fn option_value(&self, id: &str) -> Option<String> {
        self.options
            .iter()
            .find(|option| option.id == id)
            .map(|option| option.current_value.clone())
    }
}

/// The options an answer lists, as the adapter refines them, each with whether it is a boolean.
/// One option the SDK can't read doesn't hide the others.
fn read_options(
    options: &[Value],
    adapter: &dyn super::AcpAdapter,
) -> Vec<(SessionConfigOption, bool)> {
    options
        .iter()
        .filter_map(|option| {
            serde_json::from_value::<acp::SessionConfigOption>(option.clone()).ok()
        })
        .map(|option| {
            let (mut option, boolean) = config_option(&option);
            adapter.refine_config_option(&mut option);
            (option, boolean)
        })
        .collect()
}

fn category_name(category: &acp::SessionConfigOptionCategory) -> Option<String> {
    serde_json::to_value(category)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
}

/// The module API's option for an ACP one, and whether it is a boolean.
fn config_option(option: &acp::SessionConfigOption) -> (SessionConfigOption, bool) {
    let (current, choices, boolean) = match &option.kind {
        acp::SessionConfigKind::Select(select) => {
            let flat: Vec<&acp::SessionConfigSelectOption> = match &select.options {
                acp::SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
                acp::SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| group.options.iter())
                    .collect(),
                _ => Vec::new(),
            };
            let choices = flat
                .into_iter()
                .map(|choice| {
                    let out = SelectChoice::new(choice.value.0.to_string(), choice.name.clone());
                    match &choice.description {
                        Some(description) => out.with_description(description.clone()),
                        None => out,
                    }
                })
                .collect();
            (select.current_value.0.to_string(), choices, false)
        }
        acp::SessionConfigKind::Boolean(boolean) => (
            boolean.current_value.to_string(),
            vec![
                SelectChoice::new("true", "On"),
                SelectChoice::new("false", "Off"),
            ],
            true,
        ),
        _ => (String::new(), Vec::new(), false),
    };
    let mut out = SessionConfigOption::new(option.id.0.to_string(), option.name.clone(), current);
    if let Some(description) = &option.description {
        out = out.with_description(description.clone());
    }
    if let Some(category) = option.category.as_ref().and_then(category_name) {
        out = out.with_category(category);
    }
    for choice in choices {
        out = out.with_choice(choice);
    }
    (out, boolean)
}

type Slot = Arc<Mutex<Option<v1::Responder<Value>>>>;

#[derive(Default)]
struct Permissions {
    next: u64,
    pending: HashMap<u64, Slot>,
}

/// A session's state, shared by the [`AcpSession`] and the connection's dispatch loop.
pub(crate) struct SessionCore {
    shared: Arc<Shared>,
    id: OnceLock<String>,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    mcp_servers: Vec<String>,
    require_mcp_approval: bool,
    /// The mode the adapter keeps the session in
    /// ([`session_mode`](super::AcpAdapter::session_mode)).
    mode: Option<String>,
    /// The model version the session was asked for by its full ID ([`pins_model_version`]): it's
    /// on that version, or it's sent nothing.
    pinned: Option<String>,
    state: Mutex<State>,
    permissions: Arc<Mutex<Permissions>>,
}

impl SessionCore {
    fn log(&self, level: LogLevel, message: &str) {
        let key = self
            .callbacks
            .session_key()
            .map_or_else(|| "-".to_owned(), |key| key.to_string());
        self.shared.log(
            level,
            &format!(
                "session_key={key} session_id={} {message}",
                diagnostic_id(self.id())
            ),
        );
    }

    /// The error of a session that can't be put on `model`, the version it's pinned to, or left it.
    fn model_unavailable(&self, model: &str, reason: &str) -> AgentError {
        self.log(
            LogLevel::Warn,
            &format!(
                "acp.session.model_unavailable model={} err={reason}",
                diagnostic_id(model)
            ),
        );
        AgentError::ModelUnavailable {
            model: model.to_owned(),
        }
    }

    /// Fails unless the session is on the version it's pinned to, if it is to one, going by the
    /// options the agent last reported.
    fn check_model(&self, state: &State) -> Result<(), AgentError> {
        let Some(model) = self.pinned.as_deref() else {
            return Ok(());
        };
        if find_option(&state.options, &["model"], "model")
            .is_some_and(|option| is_on_model(option, model))
        {
            return Ok(());
        }
        Err(self.model_unavailable(model, "not_selected"))
    }

    fn emit(&self, events: Vec<AgentEvent>) {
        for event in events {
            self.callbacks.on_event(event);
        }
    }

    /// A warning for people, as an event.
    pub(crate) fn warn(&self, message: String) {
        let _state = lock(&self.state);
        self.callbacks.on_event(AgentEvent::warning(message));
    }

    pub(crate) fn on_update(&self, params: &Value) {
        let mut state = lock(&self.state);
        self.handle_update(&mut state, params);
    }

    fn handle_update(&self, state: &mut State, params: &Value) {
        let Some(raw) = params.get("update") else {
            return;
        };
        if state.phase == Phase::Closed {
            return;
        }
        let update = match serde_json::from_value::<acp::SessionUpdate>(raw.clone()) {
            Ok(update) => update,
            Err(err) => {
                self.log(
                    LogLevel::Debug,
                    &format!("acp.session.update_dropped err={:?}", err.classify()),
                );
                return;
            }
        };
        if state.turn.is_some()
            && matches!(&update, acp::SessionUpdate::AgentMessageChunk(_))
            && let Some(id) = raw.get("messageId").and_then(Value::as_str)
        {
            self.callbacks.on_acp_message_id(id);
        }
        let drop_history = state.phase == (Phase::Opening { drop_history: true });
        let mut events = match &update {
            acp::SessionUpdate::UsageUpdate(usage) => {
                if let Some(turn) = state.turn.as_mut()
                    && let Some(meta) = raw.get("_meta").and_then(Value::as_object)
                {
                    let adapter = &self.shared.adapter;
                    if let Some(tokens) =
                        adapter.turn_snapshot(meta).and_then(TurnTokens::from_json)
                    {
                        turn.snapshot = Some(tokens);
                    }
                    if let Some(model) = adapter.usage_model(Some(meta)) {
                        turn.update_model = Some(model);
                    }
                }
                let cost = usage
                    .cost
                    .as_ref()
                    .map(|cost| (cost.amount, cost.currency.as_str()));
                if let Some(warning) = state.usage.cost_warning(cost) {
                    self.log(LogLevel::Warn, warning);
                }
                let (total, after_turn) = state.usage.on_update(usage.used, usage.size, cost);
                let mut events = vec![AgentEvent::Usage(total)];
                events.extend(after_turn.map(AgentEvent::Usage));
                events
            }
            acp::SessionUpdate::CurrentModeUpdate(mode) => {
                let mode_id = mode.current_mode_id.0.to_string();
                state.set_mode(&mode_id);
                vec![AgentEvent::ModeChanged { mode_id }]
            }
            acp::SessionUpdate::ConfigOptionUpdate(_) => {
                let options = raw
                    .get("configOptions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                state.set_options(&options, self.shared.adapter.as_ref());
                vec![AgentEvent::ConfigOptionsUpdated {
                    options: state.options.clone(),
                }]
            }
            acp::SessionUpdate::Notice(notice) => self.notice(notice),
            _ if drop_history => Vec::new(),
            update => events::convert(update, &mut state.events),
        };
        if let Some(filter) = state.filter.as_mut() {
            events = filter.filter(raw, events);
        }
        if matches!(
            update,
            acp::SessionUpdate::CurrentModeUpdate(_) | acp::SessionUpdate::ConfigOptionUpdate(_)
        ) {
            events.extend(self.mode_drift(state));
        }
        // One update can announce a call and supply its result. Put
        // provider metadata between them, once, and never during replay.
        let mut evidence = state.turn.as_ref().and_then(|_| {
            let filter = state.filter.as_ref()?;
            matches!(
                update,
                acp::SessionUpdate::ToolCall(_) | acp::SessionUpdate::ToolCallUpdate(_)
            )
            .then(|| filter.tool_evidence(raw))
            .flatten()
        });
        // A filter can also release earlier events. Attach metadata only to its own call.
        let mcp_server = |id: &str| {
            if raw["toolCallId"].as_str() != Some(id) {
                return None;
            }
            state
                .filter
                .as_ref()
                .and_then(|f| f.mcp_tool_server(raw))
                .or_else(|| state.events.mcp_tools.get(id).cloned())
        };
        for mut event in events {
            match &mut event {
                AgentEvent::ToolCallStarted(call) => call.mcp_server = mcp_server(&call.id),
                AgentEvent::ToolCallUpdated(call) => {
                    call.mcp_server = mcp_server(&call.id);
                    if let Some(detail) = evidence.take() {
                        self.callbacks.on_tool_evidence(&call.id, detail);
                    }
                }
                _ => {}
            }
            self.callbacks.on_event(event);
        }
        if let Some(detail) = evidence
            && let Some(id) = raw["toolCallId"].as_str()
        {
            self.callbacks.on_tool_evidence(id, detail);
        }
    }

    /// A warning, once, when the agent reports another mode than the session's own after the
    /// session opened. The mode is put back before the next turn
    /// ([`AcpSession::restore_mode`]); the host answers every request from the step's mode
    /// meanwhile.
    fn mode_drift(&self, state: &mut State) -> Option<AgentEvent> {
        let mode = self.mode.as_deref()?;
        if state.phase != Phase::Open {
            return None;
        }
        let current = state.current_mode()?;
        if current == mode || state.mode_drift_reported {
            return None;
        }
        state.mode_drift_reported = true;
        let label = &self.shared.label;
        self.log(
            LogLevel::Warn,
            &format!(
                "acp.session.mode_changed from={} to={}",
                diagnostic_id(mode),
                diagnostic_id(&current)
            ),
        );
        Some(AgentEvent::warning(format!(
            "{label} switched itself to `{current}` mode. Bruk still answers its requests from the step's mode, and puts it back in `{mode}` mode before the next turn."
        )))
    }

    /// Report unavailable session servers as failed. Keep other notices as warnings.
    fn notice(&self, notice: &acp::Notice) -> Vec<AgentEvent> {
        let text = match notice.description.as_deref().filter(|d| !d.is_empty()) {
            Some(description) => format!("{}: {description}", notice.title),
            None => notice.title.clone(),
        };
        // Claude reports missing MCP credentials at info severity. Match the quoted name
        // only, since words in the description (such as "tools") can also be server names.
        let needs_auth = notice
            .title
            .trim()
            .strip_prefix("MCP server \"")
            .and_then(|title| title.strip_suffix("\" needs authentication"));
        let lower = text.to_lowercase();
        let failed = lower.contains("mcp")
            && (lower.contains("fail")
                || lower.contains("error")
                || matches!(notice.severity, acp::NoticeSeverity::Error));
        let mut events: Vec<_> = self
            .mcp_servers
            .iter()
            .filter(|server| match needs_auth {
                Some(name) => server.as_str() == name,
                None => failed && mentions(&lower, server),
            })
            .map(|server| AgentEvent::McpServerStatus {
                server_name: server.clone(),
                state: McpServerState::Failed,
                message: Some(text.clone()),
            })
            .collect();
        if events.is_empty() {
            events.push(AgentEvent::warning(text));
        }
        events
    }

    pub(crate) fn on_permission(&self, params: Value, responder: v1::Responder<Value>) {
        let mut state = lock(&self.state);
        self.handle_permission(&mut state, params, responder);
    }

    fn handle_permission(&self, state: &mut State, params: Value, responder: v1::Responder<Value>) {
        let refuse = |responder: v1::Responder<Value>| {
            AcpConnection::respond_permission(responder, &permission::cancelled());
        };
        let Ok(parsed) = serde_json::from_value::<acp::RequestPermissionRequest>(params.clone())
        else {
            self.log(
                LogLevel::Warn,
                "acp.session.permission_refused reason=unreadable",
            );
            return refuse(responder);
        };
        if state.phase == Phase::Closed
            || state
                .turn
                .as_ref()
                .is_some_and(|turn| turn.cancel_requested)
        {
            return refuse(responder);
        }
        let adapter = &self.shared.adapter;
        let id = parsed.tool_call.tool_call_id.0.to_string();
        let known = state.events.tool(&id).cloned();
        let request = permission::request(&parsed, known.as_ref(), adapter.persistent_option_ids());
        let mut request = adapter.refine_permission(&params, request);
        if self.require_mcp_approval {
            adapter.refine_mcp_approval(&params, &mut request);
        }
        let mcp_server = request.tool_name.as_deref().and_then(|tool| {
            let name = factory_module_api::agent::mcp_tool_server(
                tool,
                self.mcp_servers.iter().map(String::as_str),
            )?;
            (!request.mcp_server_unknown && request.is_for_mcp_server(name))
                .then(|| name.to_owned())
        });
        if let Some(server) = &mcp_server {
            state.events.mcp_tools.insert(id.clone(), server.clone());
        }
        if known.is_none() {
            // A call the agent first mentions in its permission request: announce it.
            let info = ToolInfo {
                title: request.title.clone(),
                kind: request.kind,
                raw_input: request.raw_input.clone(),
                locations: request.locations.clone(),
            };
            if state.events.remember_tool(&id, info.clone()) {
                let mut announced = state.events.close_streams();
                let mut call = factory_module_api::agent::ToolCall::new(&id, info.title, info.kind);
                call.mcp_server = mcp_server;
                if let Some(raw) = info.raw_input {
                    call = call.with_raw_input(raw);
                }
                for location in info.locations {
                    call = call.with_location(location);
                }
                for diff in &request.diffs {
                    call = call.with_diff(diff.clone());
                }
                announced.push(AgentEvent::ToolCallStarted(call));
                self.emit(announced);
            }
        }

        let slot: Slot = Arc::new(Mutex::new(Some(responder)));
        let key = {
            let mut permissions = lock(&self.permissions);
            permissions.next += 1;
            let key = permissions.next;
            permissions.pending.insert(key, slot.clone());
            key
        };
        let callbacks = self.callbacks.clone();
        let permissions = self.permissions.clone();
        let answer = {
            let slot = slot.clone();
            move || {
                // The host may ask the user, so this runs off the dispatch loop.
                let decision = callbacks.request_permission(request.clone());
                if let Some(responder) = lock(&slot).take() {
                    AcpConnection::respond_permission(
                        responder,
                        &permission::response(&decision, &request),
                    );
                }
                lock(&permissions).pending.remove(&key);
            }
        };
        if thread::Builder::new()
            .name("bruk-acp-permission".to_owned())
            .spawn(answer)
            .is_err()
        {
            lock(&self.permissions).pending.remove(&key);
            if let Some(responder) = lock(&slot).take() {
                refuse(responder);
            }
        }
    }

    /// Refuses every permission request still waiting for the host.
    fn cancel_permissions(&self) {
        let pending: Vec<Slot> = lock(&self.permissions)
            .pending
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        for slot in pending {
            if let Some(responder) = lock(&slot).take() {
                AcpConnection::respond_permission(responder, &permission::cancelled());
            }
        }
    }

    /// Asks the agent to stop the running turn: `session/cancel`, and every pending permission
    /// request answered as cancelled, as ACP asks of clients.
    fn request_cancel(&self, connection: &AcpConnection) {
        let wake = {
            let mut state = lock(&self.state);
            let Some(turn) = state.turn.as_mut() else {
                return;
            };
            if turn.cancel_requested {
                return;
            }
            turn.cancel_requested = true;
            turn.wake.take()
        };
        if let Some(id) = self.id.get() {
            let _ = connection.notify("session/cancel", json!({ "sessionId": id }));
        }
        self.cancel_permissions();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Ends the running turn: reports what the adapter's filter held back
    /// ([`EventFilter::end_turn`]), closes its streams and reports its usage as an
    /// [`AgentEvent::Usage`], from the answer's `usage` when the agent answered, and from what
    /// the session saw meanwhile (the context window, the change in the running cost) whether it
    /// answered or not, so a turn that fails still counts what it used. Returns the report, or
    /// `None` when no turn was running or the agent reported nothing about it.
    fn end_turn(&self, answer: Option<&Value>) -> Option<UsageReport> {
        let mut state = lock(&self.state);
        let turn = state.turn.take()?;
        let meta = answer
            .and_then(|answer| answer.get("_meta"))
            .and_then(Value::as_object);
        let configured = state.option_value("model");
        let reported = self.shared.adapter.usage_model(meta).or(turn.update_model);
        let final_tokens = answer
            .and_then(|answer| answer.get("usage"))
            .and_then(TurnTokens::from_json);
        let tokens = final_tokens.or(turn.snapshot);
        self.callbacks.on_acp_usage(
            configured.as_deref(),
            reported.as_deref(),
            tokens.is_some(),
            final_tokens.is_none() && turn.snapshot.is_some(),
        );
        // Retain Bruk's existing selector fallback in the Dashboard. Export
        // only a provider-confirmed model as the response model.
        let report = state.usage.finish_turn(tokens, reported.or(configured));
        let mut events = state
            .filter
            .as_mut()
            .map(|filter| filter.end_turn())
            .unwrap_or_default();
        events.extend(state.events.close_streams());
        if let Some(report) = &report {
            events.push(AgentEvent::Usage(report.clone()));
        }
        self.emit(events);
        report
    }

    fn id(&self) -> &str {
        self.id.get().map(String::as_str).unwrap_or_default()
    }
}

/// An open ACP session. See [`AcpConnection::open_session`].
pub struct AcpSession {
    core: Arc<SessionCore>,
    connection: Arc<AcpConnection>,
    close_connection: bool,
    turn_timeout: Option<Duration>,
    closed: AtomicBool,
}

impl std::fmt::Debug for AcpSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpSession")
            .field("session_id", &self.core.id())
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

/// Ends the turn however `prompt` returns, reporting what it used when it fails.
struct TurnGuard<'a>(&'a SessionCore);

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.end_turn(None);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopping {
    Cancelled,
    TimedOut,
}

fn stop_reason(answer: &Value) -> Option<StopReason> {
    Some(match answer.get("stopReason")?.as_str()? {
        "end_turn" => StopReason::EndTurn,
        "max_tokens" => StopReason::MaxTokens,
        "max_turn_requests" => StopReason::MaxTurnRequests,
        "refusal" => StopReason::Refusal,
        "cancelled" => StopReason::Cancelled,
        _ => return None,
    })
}

/// Whether an answer says `word` (`"injected"`, `"promptRequired"`), as itself or in one of its
/// fields.
fn answer_says(answer: &Value, word: &str) -> bool {
    match answer {
        Value::String(text) => text.eq_ignore_ascii_case(word),
        Value::Object(fields) => fields.values().any(|value| answer_says(value, word)),
        _ => false,
    }
}

impl AcpSession {
    pub fn connection(&self) -> &Arc<AcpConnection> {
        &self.connection
    }

    /// The running cost the agent last reported, in millionths of a dollar, for a module that
    /// keeps it to pass as [`SessionOptions::cost_baseline_micros`] when reopening.
    pub fn cost_total_micros(&self) -> Option<u64> {
        lock(&self.core.state).usage.cost_total()
    }

    /// The agent's current mode, when it has modes.
    pub fn current_mode(&self) -> Option<String> {
        lock(&self.core.state).current_mode()
    }

    /// Puts the agent back in the session's mode when it is known to be in another one (a
    /// mode it switched itself into, say), so the step's mode always wins. An agent whose mode
    /// isn't known is left alone: it was put in the session's mode when the session opened.
    fn restore_mode(&self) -> Result<(), AgentError> {
        let core = &self.core;
        let Some(mode) = core.mode.as_deref() else {
            return Ok(());
        };
        let current = lock(&core.state).current_mode();
        match current {
            Some(current) if current != mode => {
                core.log(
                    LogLevel::Info,
                    &format!(
                        "acp.session.restore_mode from={} to={}",
                        diagnostic_id(&current),
                        diagnostic_id(mode)
                    ),
                );
                put_in_mode(&self.connection, core, mode).map_err(|err| {
                    AgentError::other(format!(
                        "{} is in `{current}` mode and couldn't be put back in `{mode}`, so the turn wasn't started: {err}",
                        self.label()
                    ))
                })?;
                lock(&core.state).mode_drift_reported = false;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Sets one of the session's config options, between or during turns.
    pub fn set_config_option(&self, setting: &ConfigSetting) -> Result<(), AgentError> {
        apply_setting(&self.connection, &self.core, setting)
    }

    fn label(&self) -> &str {
        &self.core.shared.label
    }
}

fn set_option_params(core: &SessionCore, setting: &ConfigSetting) -> Value {
    let mut params = json!({ "sessionId": core.id(), "configId": setting.option_id });
    match &setting.value {
        ConfigValue::Bool(value) => {
            params["type"] = json!("boolean");
            params["value"] = json!(value);
        }
        ConfigValue::Id(value) => params["value"] = json!(value),
    }
    params
}

/// Sets one option, keeping the options list the agent answers with. A value the option lists
/// written another way, or a true or false for an option offered as a select, goes as the option
/// writes it ([`as_listed`]).
fn apply_setting(
    connection: &AcpConnection,
    core: &SessionCore,
    setting: &ConfigSetting,
) -> Result<(), AgentError> {
    let listed = as_listed(&lock(&core.state), setting);
    let setting = listed.as_ref().unwrap_or(setting);
    let method = "session/set_config_option";
    let answer = connection
        .send(method, set_option_params(core, setting))
        .and_then(|pending| {
            pending.wait_cancellable(
                Some(connection.options.request_timeout),
                None,
                connection.options.cancel_grace,
            )
        })
        .map_err(|err| connection.agent_error(err, method, &core.mcp_servers, true))?;
    if let Some(options) = answer.get("configOptions").and_then(Value::as_array) {
        lock(&core.state).set_options(options, core.shared.adapter.as_ref());
    }
    Ok(())
}

/// `setting` with its value as its option lists it, when the option lists it written another way:
/// in other letters (`High`), or as the same effort level by its other name, Antigravity's
/// `extra_high` for `xhigh` and the other way round, whichever its option offers (BRUK-138). A
/// true or false for an option the agent offers as a select rather than a boolean goes as the
/// select's `on` or `off` (or `true` or `false`) choice, as `claude-agent-acp` offers its
/// switches to clients that don't declare boolean options (BRUK-227).
/// `None` when it goes as it is: the option lists it so, lists nothing like it, or isn't a choice.
fn as_listed(state: &State, setting: &ConfigSetting) -> Option<ConfigSetting> {
    let option = state
        .options
        .iter()
        .find(|option| option.id == setting.option_id)?;
    if state.boolean_options.contains(&option.id) {
        return None;
    }
    let wanted = match &setting.value {
        ConfigValue::Id(value) if option.choices.iter().any(|choice| choice.value == *value) => {
            return None;
        }
        ConfigValue::Id(value) => vec![listed_name(value)],
        ConfigValue::Bool(true) => vec!["on".to_owned(), "true".to_owned()],
        ConfigValue::Bool(false) => vec!["off".to_owned(), "false".to_owned()],
    };
    let choice = option
        .choices
        .iter()
        .find(|choice| wanted.contains(&listed_name(&choice.value)))?;
    let mut listed = setting.clone();
    listed.value = ConfigValue::Id(choice.value.clone());
    Some(listed)
}

/// A value as [`as_listed`] compares it with an option's: in lower case without `_`, `-` or
/// spaces, and `extra high` as `xhigh`, as other agents call that level.
fn listed_name(value: &str) -> String {
    let name: String = value
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    if name == "extrahigh" {
        "xhigh".to_owned()
    } else {
        name
    }
}

fn set_mode(connection: &AcpConnection, core: &SessionCore, mode: &str) -> Result<(), AgentError> {
    let method = "session/set_mode";
    connection
        .send(method, json!({ "sessionId": core.id(), "modeId": mode }))
        .and_then(|pending| {
            pending.wait_cancellable(
                Some(connection.options.request_timeout),
                None,
                connection.options.cancel_grace,
            )
        })
        .map_err(|err| connection.agent_error(err, method, &core.mcp_servers, true))?;
    lock(&core.state).set_mode(mode);
    Ok(())
}

/// Puts the session in `mode`, with its mode option, or `session/set_mode` for an agent with
/// modes but no mode option.
fn put_in_mode(
    connection: &AcpConnection,
    core: &SessionCore,
    mode: &str,
) -> Result<(), AgentError> {
    let label = &core.shared.label;
    let (mode_option, modes) = {
        let state = lock(&core.state);
        (
            state
                .options
                .iter()
                .find(|option| option.category.as_deref() == Some("mode") || option.id == "mode")
                .map(|option| option.id.clone()),
            state.modes.as_ref().map(|modes| modes.available.clone()),
        )
    };
    match mode_option {
        Some(id) => apply_setting(connection, core, &ConfigSetting::required(id, mode)),
        None if modes
            .as_ref()
            .is_some_and(|modes| modes.iter().any(|m| m == mode)) =>
        {
            set_mode(connection, core, mode)
        }
        None if modes.is_some() => Err(AgentError::other(format!("{label} has no `{mode}` mode"))),
        None => Err(AgentError::other(format!(
            "{label} offers no modes, so the session couldn't be put in `{mode}` mode"
        ))),
    }
}

impl AcpConnection {
    /// What the agent's sessions offer to choose from (BRUK-138): opens a session in
    /// `working_dir` with `session/new`, with no MCP servers and nothing of the adapter's, reads
    /// the models and effort levels its config options list (as the adapter refines them), and
    /// closes it again with `session/close` when the agent has it. Nothing is prompted, and the
    /// connection stays open. For an agent's check, which keeps what this finds
    /// ([`SessionChoices::keep`]).
    pub fn session_choices(
        &self,
        working_dir: &Path,
        cancel: &CancelToken,
    ) -> Result<SessionChoices, AgentError> {
        let method = OpenKind::New.method();
        let answer = self
            .send(method, json!({ "cwd": working_dir, "mcpServers": [] }))
            .and_then(|pending| {
                pending.wait_cancellable(
                    Some(self.options.request_timeout),
                    Some(cancel),
                    self.options.cancel_grace,
                )
            })
            .map_err(|err| self.agent_error(err, method, &[], true))?;
        if let Some(id) = answer.get("sessionId").and_then(Value::as_str) {
            if self.info.close_session && !self.has_ended() {
                let _ = self.request(
                    "session/close",
                    json!({ "sessionId": id }),
                    Some(CLOSE_TIMEOUT),
                    None,
                );
            }
            // Drops what it reported meanwhile.
            self.shared.unregister(id);
        }
        let options: Vec<SessionConfigOption> = answer
            .get("configOptions")
            .and_then(Value::as_array)
            .map(|options| read_options(options, self.shared.adapter.as_ref()))
            .unwrap_or_default()
            .into_iter()
            .map(|(option, _)| option)
            .collect();
        Ok(SessionChoices::from_options(&options))
    }

    /// Opens a session on this connection.
    ///
    /// - A new session uses `session/new`. Reopening one (with
    ///   [`SessionStartRequest::resume_session_id`]) uses `session/resume` when history isn't
    ///   wanted and the agent offers it (Claude and Codex reopen in about a quarter and half a
    ///   second, without replaying anything), and `session/load` otherwise, dropping what it
    ///   replays unless [`SessionStartRequest::replay_history`] asks for it.
    /// - Every open passes the working directory, the extra folders, the MCP servers the agent can
    ///   reach, but for those the adapter takes elsewhere
    ///   ([`mcp_server_over_acp`](super::AcpAdapter::mcp_server_over_acp)), with Bruk's own unless
    ///   the adapter takes it elsewhere too
    ///   ([`bruk_mcp_server_over_acp`](super::AcpAdapter::bruk_mcp_server_over_acp)), the adapter's `_meta` and Bruk's instructions (where the adapter puts them),
    ///   followed by the repository's `CLAUDE.md` or `AGENTS.md` when the request includes them
    ///   and the adapter's [`repo_instructions`](super::AcpAdapter::repo_instructions) has Bruk
    ///   read them (read again on every open, see [`crate::instructions`]).
    /// - Then it sets the adapter's [`session_mode`](super::AcpAdapter::session_mode) (required)
    ///   and its [`config_settings`](super::AcpAdapter::config_settings) with
    ///   `session/set_config_option` (or `session/set_mode` for an agent with modes but no mode
    ///   option), every time: Codex puts them back to the defaults when a session is reopened, and
    ///   Claude starts in `auto`. A setting for the mode option never replaces the adapter's mode,
    ///   and the mode is set again before any turn that finds the agent in another one, with a
    ///   warning when the agent reports switching.
    ///
    /// `cancel` covers opening only. Errors while opening name a failing MCP server as
    /// [`AgentError::McpServerFailed`] with `blocks_session` set. An open the agent doesn't
    /// answer within [`ClientOptions::request_timeout`](super::ClientOptions::request_timeout) is
    /// a plain [`AgentError::Timeout`], whatever its MCP servers are doing: no agent waits for them
    /// before it answers, so a slow open is never a server's fault. What the agent reported
    /// meanwhile, a server's failure included, still reaches `callbacks`.
    pub fn open_session(
        self: &Arc<Self>,
        request: &SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        options: SessionOptions,
        cancel: &CancelToken,
    ) -> Result<Arc<AcpSession>, AgentError> {
        let shared = &self.shared;
        let label = shared.label.clone();
        let info = &self.info;
        if request.workflow_conversation {
            if request.bruk_mcp_server.is_none() {
                return Err(AgentError::other(
                    "This workflow requires Bruk's MCP question tool.",
                ));
            }
            if !info.load_session && !info.resume_session {
                return Err(AgentError::Unsupported {
                    operation: format!("reopening a {label} workflow conversation"),
                });
            }
        }
        let (kind, mut warnings) = match &request.resume_session_id {
            None => (OpenKind::New, Vec::new()),
            Some(_) if !request.replay_history && info.resume_session => {
                (OpenKind::Resume, Vec::new())
            }
            Some(_) if info.load_session => (OpenKind::Load, Vec::new()),
            Some(_) if info.resume_session => (
                OpenKind::Resume,
                vec![format!(
                    "{label} can't replay the conversation, so it was reopened without it."
                )],
            ),
            Some(_) => {
                return Err(AgentError::Unsupported {
                    operation: format!("reopening a {label} session"),
                });
            }
        };

        let adapter = shared.adapter.clone();
        let mut acp_servers: Vec<_> = request
            .mcp_servers
            .iter()
            .filter(|server| adapter.mcp_server_over_acp(request, server))
            .cloned()
            .collect();
        if adapter.bruk_mcp_server_over_acp()
            && let Some(server) = &request.bruk_mcp_server
        {
            acp_servers.push(server.clone());
        }
        let (servers, server_warnings) = content::mcp_servers(&acp_servers, info, &label);
        warnings.extend(server_warnings);
        let mut params = Map::new();
        params.insert("cwd".to_owned(), json!(request.working_dir));
        params.insert("mcpServers".to_owned(), Value::Array(servers));
        if !request.additional_dirs.is_empty() {
            if info.additional_directories {
                params.insert(
                    "additionalDirectories".to_owned(),
                    json!(request.additional_dirs),
                );
            } else {
                warnings.push(format!(
                    "{label} can't be given extra folders, so it can only read the working directory."
                ));
            }
        }
        if let Some(id) = &request.resume_session_id {
            params.insert("sessionId".to_owned(), json!(id));
        }
        // Once per conversation: a reopened session says nothing new.
        if kind == OpenKind::New
            && let Some(warning) = adapter.tool_policy_warning(request)
        {
            warnings.push(warning);
        }
        if kind == OpenKind::New {
            warnings.extend(adapter.repository_settings_warnings(request));
        }
        let meta = adapter.session_meta(&SessionOpen {
            kind,
            request,
            agent: info,
        });
        if !meta.is_empty() {
            params.insert("_meta".to_owned(), Value::Object(meta));
        }
        let (system_prompt, prompt_warnings) =
            instructions::session_system_prompt(&adapter.repo_instructions(), request, &label);
        warnings.extend(prompt_warnings);
        if let Some(text) = system_prompt {
            adapter.apply_system_prompt(&text, &mut params);
        }

        // A failed Bruk server is also a setup failure when the step needs ask_questions.
        let mcp_servers: Vec<String> = request
            .mcp_servers
            .iter()
            .chain(
                request
                    .bruk_mcp_server
                    .iter()
                    .filter(|_| request.workflow_conversation),
            )
            .map(|server| server.name.clone())
            .collect();
        let core = Arc::new(SessionCore {
            shared: shared.clone(),
            id: OnceLock::new(),
            callbacks,
            mcp_servers,
            require_mcp_approval: request.require_mcp_approval,
            mode: adapter.session_mode(request),
            pinned: request
                .model
                .clone()
                .filter(|model| pins_model_version(model)),
            state: Mutex::new(State {
                phase: Phase::Opening {
                    drop_history: kind == OpenKind::Load && !request.replay_history,
                },
                events: EventState::default(),
                filter: adapter.event_filter(request),
                options: Vec::new(),
                boolean_options: HashSet::new(),
                modes: None,
                usage: UsageTracker::new(
                    kind,
                    adapter.input_tokens(),
                    adapter.cost_is_estimate(),
                    options.cost_baseline_micros,
                ),
                turn: None,
                mode_drift_reported: false,
            }),
            permissions: Arc::default(),
        });
        for warning in warnings {
            core.warn(warning);
        }
        let register = |id: &str| {
            let mut state = lock(&core.state);
            let _ = core.id.set(id.to_owned());
            for early in shared.register(id, &core) {
                match early {
                    EarlyMessage::Update(params) => core.handle_update(&mut state, &params),
                    EarlyMessage::Permission(params, responder) => {
                        core.handle_permission(&mut state, params, *responder);
                    }
                }
            }
        };
        // Reopening: the id is known, so the replay reaches the session as it streams.
        if let Some(id) = &request.resume_session_id {
            register(id);
        }

        let method = kind.method();
        if kind == OpenKind::Resume && request.replay_history {
            core.log(
                LogLevel::Info,
                "acp.session.resume_fallback reason=load_unsupported replay=false",
            );
        }
        let answer = self
            .send(method, Value::Object(params))
            .and_then(|pending| {
                pending.wait_cancellable(
                    Some(self.options.request_timeout),
                    Some(cancel),
                    self.options.cancel_grace,
                )
            })
            .map_err(|err| match err {
                CallError::TimedOut(after) => self.open_timed_out(after, &core),
                err => self.agent_error(err, method, &core.mcp_servers, true),
            });
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => {
                if let Some(id) = core.id.get() {
                    shared.unregister(id);
                }
                self.close_after_failed_open(&options);
                return Err(err);
            }
        };
        if kind == OpenKind::New {
            let Some(id) = answer.get("sessionId").and_then(Value::as_str) else {
                self.close_after_failed_open(&options);
                return Err(AgentError::protocol(format!(
                    "{label} didn't say which session it started"
                )));
            };
            register(id);
        }
        {
            let mut state = lock(&core.state);
            if let Some(options) = answer.get("configOptions").and_then(Value::as_array) {
                state.set_options(options, adapter.as_ref());
            }
            if let Some(modes) = answer
                .get("modes")
                .cloned()
                .and_then(|modes| serde_json::from_value::<acp::SessionModeState>(modes).ok())
            {
                state.modes = Some(Modes {
                    current: modes.current_mode_id.0.to_string(),
                    available: modes
                        .available_modes
                        .iter()
                        .map(|mode| mode.id.0.to_string())
                        .collect(),
                });
            }
        }

        let session = Arc::new(AcpSession {
            core: core.clone(),
            connection: self.clone(),
            close_connection: options.close_connection,
            turn_timeout: options
                .turn_timeout
                .or(request.timeout_secs.map(Duration::from_secs)),
            closed: AtomicBool::new(false),
        });
        if let Err(err) = self.configure(&session, request) {
            let _ = session.close();
            return Err(err);
        }
        lock(&core.state).phase = Phase::Open;
        core.log(
            LogLevel::Info,
            &format!("acp.session.opened method={method} pid={}", self.pid()),
        );
        Ok(session)
    }

    /// The error for an open the agent didn't answer within `after`: a plain timeout, whatever
    /// its MCP servers were doing. What the agent reported meanwhile, a server that failed say,
    /// still reaches the session's callbacks first.
    fn open_timed_out(&self, after: Duration, core: &Arc<SessionCore>) -> AgentError {
        // A `session/new` never answered: what the agent reported meanwhile came for a session id
        // the client never learned. The state is held first, so nothing newer is handled before it.
        let mut state = lock(&core.state);
        if core.id.get().is_none()
            && let Some((session_id, early)) = self.shared.claim_unnamed_session(core)
        {
            let _ = core.id.set(session_id);
            for message in early {
                match message {
                    EarlyMessage::Update(params) => core.handle_update(&mut state, &params),
                    // Nothing will run in a session that didn't open.
                    EarlyMessage::Permission(_, responder) => {
                        AcpConnection::respond_permission(*responder, &permission::cancelled());
                    }
                }
            }
        }
        drop(state);
        core.log(
            LogLevel::Warn,
            &format!("didn't open the session within {} s", after.as_secs()),
        );
        AgentError::Timeout {
            after_secs: Some(after.as_secs()),
        }
    }

    fn close_after_failed_open(&self, options: &SessionOptions) {
        if options.close_connection {
            self.shutdown();
        }
    }

    /// The mode first, then everything else.
    fn configure(
        &self,
        session: &AcpSession,
        request: &SessionStartRequest,
    ) -> Result<(), AgentError> {
        let core = &session.core;
        let label = session.label().to_owned();
        let adapter = self.shared.adapter.clone();
        let mode_option = lock(&core.state)
            .options
            .iter()
            .find(|option| option.category.as_deref() == Some("mode") || option.id == "mode")
            .map(|option| option.id.clone());
        if let Some(mode) = core.mode.as_deref() {
            put_in_mode(self, core, mode).map_err(|err| {
                AgentError::other(format!(
                    "{label} couldn't be put in `{mode}` mode, so the session wasn't started: {err}"
                ))
            })?;
        }
        let options = lock(&core.state).options.clone();
        // A session asked for one version of a model runs on that version or not at all.
        let pinned = core.pinned.as_deref();
        let model_option = find_option(&options, &["model"], "model");
        if let Some(model) = pinned
            && model_option
                .and_then(|option| offered_choice(option, model))
                .is_none()
        {
            return Err(core.model_unavailable(model, "not_offered"));
        }
        for setting in adapter.config_settings(request, &options) {
            if mode_option.as_deref() == Some(setting.option_id.as_str()) {
                continue;
            }
            if let Err(err) = apply_setting(self, core, &setting) {
                if let Some(model) = pinned
                    && model_option.is_some_and(|option| option.id == setting.option_id)
                {
                    return Err(match err {
                        // The agent's answer that it won't take the model.
                        AgentError::Other { .. }
                        | AgentError::Protocol { .. }
                        | AgentError::Unsupported { .. } => {
                            core.model_unavailable(model, err.kind())
                        }
                        // The rest say what else is wrong, whichever model it was asked for.
                        _ => err,
                    });
                }
                let value = setting.value.as_text();
                // Configuration overrides can be arbitrary. Only model and effort are identifiers.
                let shown = if request.model.as_ref() == Some(&value)
                    || request.reasoning_effort.as_ref() == Some(&value)
                {
                    diagnostic_id(&value)
                } else {
                    "<redacted>"
                };
                core.log(
                    LogLevel::Warn,
                    &format!(
                        "acp.session.setting_rejected option={} value={shown} err={}",
                        diagnostic_id(&setting.option_id),
                        err.kind()
                    ),
                );
                if setting.required {
                    return Err(AgentError::other(format!(
                        "{label} wouldn't set `{}` to `{value}`, so the session wasn't started: {err}",
                        setting.option_id
                    )));
                }
                core.warn(format!(
                    "{label} wouldn't set `{}` to `{value}`: {err}",
                    setting.option_id
                ));
            }
        }
        // An agent can take the setting and still be on another model, or have moved the alias it
        // was set to. What it reports once everything is set has to be the version itself.
        core.check_model(&lock(&core.state))
    }
}

impl AgentSession for AcpSession {
    fn session_id(&self) -> &str {
        self.core.id()
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        lock(&self.core.state).options.clone()
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        let core = &self.core;
        let connection = &self.connection;
        if self.closed.load(Ordering::SeqCst) {
            return Err(AgentError::other(format!(
                "the {} session is closed",
                self.label()
            )));
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        self.restore_mode()?;
        let (blocks, warnings) = content::prompt_blocks(&request, &connection.info)?;
        for warning in warnings {
            core.warn(warning);
        }
        {
            let mut state = lock(&core.state);
            if state.turn.is_some() {
                return Err(AgentError::other(format!(
                    "a {} turn is already running in this session",
                    self.label()
                )));
            }
            // It can have left the version it's pinned to since the session opened.
            core.check_model(&state)?;
            state.events.begin_turn();
            state.turn = Some(Turn {
                snapshot: None,
                update_model: None,
                cancel_requested: false,
                wake: None,
            });
            state.usage.begin_turn();
        }
        let _turn = TurnGuard(core);
        let method = "session/prompt";
        let pending = connection
            .send(method, json!({ "sessionId": core.id(), "prompt": blocks }))
            .map_err(|err| connection.agent_error(err, method, &core.mcp_servers, false))?;
        if let Some(turn) = lock(&core.state).turn.as_mut() {
            turn.wake = Some(Box::new(pending.waker()));
        }
        let _registration = cancel.on_cancel({
            let core = core.clone();
            let connection = Arc::downgrade(connection);
            move || {
                if let Some(connection) = Weak::upgrade(&connection) {
                    core.request_cancel(&connection);
                }
            }
        });

        let grace = connection.options.cancel_grace;
        let mut deadline = self
            .turn_timeout
            .and_then(|timeout| Instant::now().checked_add(timeout));
        let mut stopping: Option<Stopping> = None;
        let answer = loop {
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            match pending.wait(left) {
                Some(Ok(answer)) => break Ok(answer),
                Some(Err(CallError::Cancelled)) => {
                    if stopping.is_none() {
                        stopping = Some(Stopping::Cancelled);
                        deadline = Instant::now().checked_add(grace);
                    }
                }
                Some(Err(err)) => break Err(err),
                None if stopping.is_none() => {
                    stopping = Some(Stopping::TimedOut);
                    core.request_cancel(connection);
                    deadline = Instant::now().checked_add(grace);
                }
                None => break Err(CallError::Cancelled),
            }
        };
        let timed_out = || AgentError::Timeout {
            after_secs: self.turn_timeout.map(|timeout| timeout.as_secs()),
        };
        // A turn that ends without an answer still reports what it used so far, when `_turn`
        // ends it.
        if let Some(stop) = answer.as_ref().ok().and_then(stop_reason) {
            core.callbacks.on_acp_stop(stop);
        }
        let answer = match (answer, stopping) {
            (Ok(answer), Some(Stopping::TimedOut))
                if stop_reason(&answer) == Some(StopReason::Cancelled) =>
            {
                // It stopped when asked, and its answer says what it used until then.
                let _ = core.end_turn(Some(&answer));
                return Err(timed_out());
            }
            (Ok(answer), _) => answer,
            (Err(_), Some(Stopping::TimedOut)) => return Err(timed_out()),
            (Err(_), Some(Stopping::Cancelled)) => return Err(AgentError::Cancelled),
            (Err(err), None) => {
                return Err(connection.agent_error(err, method, &core.mcp_servers, false));
            }
        };

        let stop = stop_reason(&answer).unwrap_or_else(|| {
            core.log(
                LogLevel::Warn,
                "acp.session.unknown_stop_reason fallback=end_turn",
            );
            StopReason::EndTurn
        });
        let usage = core.end_turn(Some(&answer));
        let outcome = PromptOutcome::new(stop);
        Ok(match usage {
            Some(usage) => outcome.with_usage(usage),
            None => outcome,
        })
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        let core = &self.core;
        {
            let state = lock(&core.state);
            if state.turn.is_none() {
                return Err(AgentError::other(format!(
                    "no {} turn is running, so there's nothing to steer",
                    self.label()
                )));
            }
            core.check_model(&state)?;
        }
        let mut params = json!({
            "sessionId": core.id(),
            "prompt": [{ "type": "text", "text": note }],
        });
        if let Some(meta) = core.shared.adapter.steering_meta() {
            params["_meta"] = Value::Object(meta);
        }
        let answer = self
            .connection
            .request(
                "_session/steering",
                params,
                Some(self.connection.options.request_timeout),
                None,
            )
            .map_err(|err| match err {
                AgentError::Unsupported { .. } => AgentError::Unsupported {
                    operation: "steering".to_owned(),
                },
                other => other,
            })?;
        if answer_says(&answer, "promptRequired") {
            return Err(AgentError::other(format!(
                "the {} turn had already ended, so the note wasn't added",
                self.label()
            )));
        }
        Ok(())
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.core.request_cancel(&self.connection);
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let core = &self.core;
        core.request_cancel(&self.connection);
        lock(&core.state).phase = Phase::Closed;
        core.cancel_permissions();
        if let Some(id) = core.id.get() {
            if self.connection.info.close_session && !self.connection.has_ended() {
                let _ = self.connection.request(
                    "session/close",
                    json!({ "sessionId": id }),
                    Some(CLOSE_TIMEOUT),
                    None,
                );
            }
            core.shared.unregister(id);
        }
        if self.close_connection {
            self.connection.shutdown();
        }
        Ok(())
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_searched_for_their_outcome() {
        assert!(answer_says(&json!("injected"), "injected"));
        assert!(answer_says(
            &json!({ "outcome": "promptRequired" }),
            "promptRequired"
        ));
        assert!(answer_says(
            &json!({ "result": { "status": "PROMPTREQUIRED" } }),
            "promptRequired"
        ));
        assert!(!answer_says(
            &json!({ "outcome": "injected" }),
            "promptRequired"
        ));
    }

    #[test]
    fn config_options_keep_their_choices_and_category() {
        let option: acp::SessionConfigOption = serde_json::from_value(json!({
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": "opus",
            "options": [{ "value": "opus", "name": "Opus" }, { "value": "haiku", "name": "Haiku", "description": "Fast" }]
        }))
        .unwrap();
        let (option, boolean) = config_option(&option);
        assert!(!boolean);
        assert_eq!(option.category.as_deref(), Some("model"));
        assert_eq!(option.current_value, "opus");
        assert_eq!(
            option.choices,
            [
                SelectChoice::new("opus", "Opus"),
                SelectChoice::new("haiku", "Haiku").with_description("Fast")
            ]
        );

        let fast: acp::SessionConfigOption = serde_json::from_value(json!({
            "id": "fast", "name": "Fast mode", "type": "boolean", "currentValue": false
        }))
        .unwrap();
        let (fast, boolean) = config_option(&fast);
        assert!(boolean);
        assert_eq!(fast.current_value, "false");
    }

    #[test]
    fn stop_reasons_map_onto_the_module_api() {
        assert_eq!(
            stop_reason(&json!({ "stopReason": "refusal" })),
            Some(StopReason::Refusal)
        );
        assert_eq!(
            stop_reason(&json!({ "stopReason": "cancelled" })),
            Some(StopReason::Cancelled)
        );
        assert_eq!(stop_reason(&json!({ "stopReason": "later" })), None);
    }
}

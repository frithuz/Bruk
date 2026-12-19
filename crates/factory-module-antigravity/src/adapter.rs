//! What Antigravity does differently from the protocol, for the shared ACP client.

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak},
    thread,
    time::{Duration, Instant},
};

use factory_acp::{
    client::{
        AcpAdapter, AcpConnection, ErrorContext, EventFilter, InputTokens, RpcError, SessionOpen,
        merge_json,
    },
    instructions::{ANTIGRAVITY_FILES, RepoInstructions},
    sandbox::antigravity as sandbox,
    sign_in::antigravity as sign_in,
    tools,
};
use factory_module_api::{
    agent::{
        AgentError, AgentEvent, AuthEvent, McpServerState, PermissionRequest, SessionConfigOption,
        SessionStartRequest,
    },
    services::LogLevel,
};
use serde_json::{Map, Value, json};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the server logs on stderr, followed by the session's id and the exception, when a turn
/// fails (antigravity-acp 1.5.2). It logs it just before it sends its error as the turn's last
/// message.
pub(crate) const ERROR_LINE: &str = "Antigravity SDK error processing prompt for session ";

/// How the server's error starts when the account's quota is used up (antigravity-acp 1.5.2).
pub(crate) const USAGE_LIMIT: &str = "Usage Limit Reached";

/// How long the end of a turn waits for the server's error line when the turn's last message reads
/// like its error but the line hasn't come: the server logs it first, but on stderr, which is read
/// apart from its messages.
const ERROR_LINE_GRACE: Duration = Duration::from_millis(500);

/// An MCP server the server couldn't start, as a turn reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpFailure {
    pub server_name: String,
    pub message: String,
}

impl McpFailure {
    /// The error the host offers **Start without it** for: one failing server keeps every turn of
    /// the session from running.
    pub(crate) fn into_error(self) -> AgentError {
        AgentError::McpServerFailed {
            server_name: self.server_name,
            message: self.message,
            blocks_session: true,
        }
    }
}

/// Where a session's event filter leaves what a turn's reply reported for the session to fail the
/// turn with: an MCP server's failure, or the server's own error. Only a report made during a turn
/// counts: a reopened session's replayed history can hold an old one. It also notes whether the
/// server logged its error line during the turn ([`ERROR_LINE`]), the only sign that the turn's
/// last message is the server's error rather than the model's reply.
#[derive(Debug, Clone, Default)]
pub(crate) struct TurnFailures(Arc<Turns>);

#[derive(Debug, Default)]
struct Turns {
    state: Mutex<TurnState>,
    /// Wakes the end of a turn waiting for the server's error line.
    logged: Condvar,
}

#[derive(Debug, Default)]
struct TurnState {
    in_turn: bool,
    /// The session the turn runs in, which the server's error line names.
    session_id: String,
    /// The server logged its error line during the turn.
    error_logged: bool,
    reported: TurnReport,
}

/// What a turn's reply reported, besides its answer.
#[derive(Debug, Default)]
pub(crate) struct TurnReport {
    /// An MCP server that failed to start.
    pub mcp_failure: Option<McpFailure>,
    /// The server's error, which it sent as the turn's last message.
    pub error: Option<String>,
}

impl TurnFailures {
    fn state(&self) -> MutexGuard<'_, TurnState> {
        lock(&self.0.state)
    }

    /// Keeps what `report` notes for the turn running now. False outside a turn.
    fn record(&self, report: impl FnOnce(&mut TurnReport)) -> bool {
        let mut state = self.state();
        if state.in_turn {
            report(&mut state.reported);
        }
        state.in_turn
    }

    fn in_turn(&self) -> bool {
        self.state().in_turn
    }

    /// A turn starts in session `session_id`.
    pub(crate) fn start_turn(&self, session_id: &str) {
        *self.state() = TurnState {
            in_turn: true,
            session_id: session_id.to_owned(),
            ..TurnState::default()
        };
    }

    /// What the turn reported.
    pub(crate) fn end_turn(&self) -> TurnReport {
        let mut state = self.state();
        state.in_turn = false;
        state.error_logged = false;
        std::mem::take(&mut state.reported)
    }

    /// Notes a line the server printed on stderr, should it be its error line for the turn running
    /// now.
    fn note_stderr(&self, line: &str) {
        let mut state = self.state();
        if state.in_turn && is_error_line(line, &state.session_id) {
            state.error_logged = true;
            self.0.logged.notify_all();
        }
    }

    /// Whether the server logged its error line during the turn running now, waiting up to
    /// `grace` for it.
    fn error_logged(&self, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        let mut state = self.state();
        while state.in_turn && !state.error_logged {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .0
                .logged
                .wait_timeout(state, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(state, _)| state);
        }
        state.in_turn
    }
}

/// Whether `line` is the server's error line for session `id` ([`ERROR_LINE`]), whatever its log
/// format puts before it and the exception after it.
fn is_error_line(line: &str, id: &str) -> bool {
    let is_id = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    line.split_once(ERROR_LINE).is_some_and(|(_, rest)| {
        !id.is_empty()
            && rest
                .strip_prefix(id)
                .is_some_and(|after| !after.starts_with(is_id))
    })
}

/// Watches a session's server for the Google sign-in it starts by itself when it can't refresh
/// its login ([`sign_in::SIGN_IN_PROMPT`] on stderr). The server is given no browser to open
/// ([`sign_in::NO_BROWSER`]), but it would wait up to 300 s for one, so the server is stopped at
/// once and the session finds the login gone. A server for a sign-in or a status check has no
/// connection attached, so its own prompt stops nothing.
#[derive(Debug, Clone, Default)]
pub(crate) struct SignInPrompts(Arc<Mutex<PromptWatch>>);

#[derive(Debug, Default)]
struct PromptWatch {
    connection: Option<Weak<AcpConnection>>,
    seen: bool,
}

impl SignInPrompts {
    /// Stops `connection`'s server should it start a sign-in.
    pub(crate) fn attach(&self, connection: &Arc<AcpConnection>) {
        lock(&self.0).connection = Some(Arc::downgrade(connection));
    }

    /// Whether the server started a sign-in.
    pub(crate) fn seen(&self) -> bool {
        lock(&self.0).seen
    }

    /// The server started a sign-in: stop it, on a thread of its own, since this runs on the
    /// thread that reads its output.
    fn note(&self) {
        let connection = {
            let mut watch = lock(&self.0);
            watch.seen = true;
            watch.connection.as_ref().and_then(Weak::upgrade)
        };
        if let Some(connection) = connection {
            thread::spawn(move || connection.shutdown());
        }
    }
}

/// Antigravity's quirks.
pub(crate) struct AntigravityAdapter {
    failures: TurnFailures,
    prompts: SignInPrompts,
    /// The last stderr line was a Python warning, whose source line comes next.
    after_warning: Mutex<bool>,
    /// How long the end of a turn waits for the server's error line ([`ERROR_LINE_GRACE`]).
    error_line_grace: Duration,
}

impl AntigravityAdapter {
    pub(crate) fn new(failures: TurnFailures, prompts: SignInPrompts) -> Self {
        Self {
            failures,
            prompts,
            after_warning: Mutex::new(false),
            error_line_grace: ERROR_LINE_GRACE,
        }
    }

    /// Waits `grace` for the server's error line at the end of a turn instead, so a test of a
    /// turn whose last message only reads like the server's error doesn't wait for a line that
    /// never comes.
    #[cfg(test)]
    pub(crate) fn with_error_line_grace(mut self, grace: Duration) -> Self {
        self.error_line_grace = grace;
        self
    }
}

impl AcpAdapter for AntigravityAdapter {
    fn label(&self) -> &str {
        "Antigravity"
    }

    // Python prints every `SyntaxWarning` at start-up as two lines: `<file>:<line>: SyntaxWarning:
    // <message>`, then the source line, indented. Neither is worth logging.
    // It also prints the Google sign-in it starts by itself there, and logs a turn's failure.
    fn stray_line_level(&self, line: &str, from_stderr: bool) -> Option<LogLevel> {
        if from_stderr {
            if sign_in::starts_sign_in(line) {
                self.prompts.note();
            }
            self.failures.note_stderr(line);
        }
        let mut after_warning = lock(&self.after_warning);
        if from_stderr && line.contains("SyntaxWarning") {
            *after_warning = true;
            return None;
        }
        let source_line = from_stderr && *after_warning && line.starts_with(char::is_whitespace);
        *after_warning = false;
        (!source_line).then_some(LogLevel::Debug)
    }

    // Its own subagents are off, and Bruk's own MCP server's tools load at once, rather than after
    // the model reads its instructions from a file.
    fn session_meta(&self, open: &SessionOpen<'_>) -> Map<String, Value> {
        sandbox::session_meta(open.request)
    }

    // The server ignores ACP's `systemPrompt`; it appends `_meta.antigravity.systemPrompt.append`
    // to its own.
    fn apply_system_prompt(&self, text: &str, params: &mut Map<String, Value>) {
        let meta = params
            .entry("_meta".to_owned())
            .or_insert_with(|| json!({}));
        merge_json(
            meta,
            json!({ "antigravity": { "systemPrompt": { "append": text } } }),
        );
    }

    // The CLI loads these files when the process can read repository instructions.
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::loaded_when_included(ANTIGRAVITY_FILES)
    }

    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(sandbox::session_mode(request.sandbox_mode).to_owned())
    }

    // The CLI runs without its command sandbox, so every command request is a sandbox escape, which the
    // project's sandbox-escape policy decides in workspace-write steps. An MCP tool call names its
    // server and tool, so the host checks it against the tool lists, and allows calls to Bruk's
    // own.
    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        sandbox::refine_permission(raw, request)
    }

    fn refine_mcp_approval(&self, raw: &Value, request: &mut PermissionRequest) {
        if request.mcp_server.is_some() {
            request.mcp_arguments = request.raw_input.clone();
        } else if raw.pointer("/toolCall/_meta/mcp").is_some()
            || raw.pointer("/_meta/mcp").is_some()
        {
            // Incomplete MCP metadata must never fall through as an ordinary read.
            request.mcp_server_unknown = true;
        }
    }

    // Keep Bruk's permission policy in effect if the CLI offers other session modes.
    fn refine_config_option(&self, option: &mut SessionConfigOption) {
        if option.id == "mode" || option.category.as_deref() == Some("mode") {
            option
                .choices
                .retain(|choice| choice.value == sandbox::MODE_DEFAULT);
        }
    }

    // Antigravity names only its MCP tools, and in `default` only edits, commands and MCP tools
    // ask first.
    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        tools::gaps_by_kind(
            &request.tool_policy,
            tools::antigravity_asks_first(request.sandbox_mode),
            &tools::mcp_servers_used_unasked(request),
        )
        .warning(self.label())
    }

    fn event_filter(&self, request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        Some(Box::new(ReplyReports::new(
            request
                .mcp_servers
                .iter()
                .map(|server| server.name.clone())
                .collect(),
            self.failures.clone(),
            self.error_line_grace,
        )))
    }

    // `antigravity-acp` 1.5.2 counts a turn's input without the tokens read from the cache (the
    // prompt's tokens less the cached ones) and its output with the thinking tokens in it, as Codex
    // does. It never reports cache writes, or a cost.
    fn input_tokens(&self) -> InputTokens {
        InputTokens::ExcludesCached
    }

    fn turn_snapshot<'a>(&self, meta: &'a Map<String, Value>) -> Option<&'a Value> {
        meta.get("antigravity")?.get("turnUsage")
    }

    // The SDK's own wording for an MCP server that failed, should it ever come as an error rather
    // than in the reply; then the server's `-32000`s that signing in doesn't fix.
    fn classify_error(&self, error: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
        let detail = error.detail();
        let mut text = detail.clone();
        if let Some(data) = &error.data {
            text.push(' ');
            text.push_str(&data.to_string());
        }
        match failed_server(&text).and_then(|name| session_server(name, context.mcp_servers)) {
            Some(server) => Some(
                McpFailure {
                    server_name: server,
                    message: detail,
                }
                .into_error(),
            ),
            None => sign_in::classify_error(error, context),
        }
    }

    fn sign_in_output_events(&self, _method_id: &str, line: &str, _: bool) -> Vec<AuthEvent> {
        sign_in::sign_in_output_events(line)
    }
}

/// The server a failure message names: the SDK's `MCP load failed for <name>: <reason>`
/// (`failed to construct executor: MCP load failed for ...`), or the server's rewording of it,
/// `The MCP server '<name>' failed to initialize`. Names are letters, digits, `_` and `-`.
pub(crate) fn failed_server(text: &str) -> Option<&str> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if let Some((_, rest)) = text.split_once("MCP load failed for ") {
        let end = rest.find(|c: char| !is_name(c)).unwrap_or(rest.len());
        if end > 0 {
            return Some(&rest[..end]);
        }
    }
    let (_, rest) = text.split_once("The MCP server '")?;
    let (name, after) = rest.split_once('\'')?;
    (after.starts_with(" failed to initialize") && !name.is_empty() && name.chars().all(is_name))
        .then_some(name)
}

/// `name` as one of the session's servers: exactly, or else ignoring case.
fn session_server(name: &str, servers: &[String]) -> Option<String> {
    servers
        .iter()
        .find(|server| *server == name)
        .or_else(|| {
            servers
                .iter()
                .find(|server| server.eq_ignore_ascii_case(name))
        })
        .cloned()
}

/// What the server reports in the reply and ends the turn as if it had worked, left for the session
/// to fail the turn with. Outside a turn (a reopened session's replayed history), it stays a
/// message.
///
/// - One MCP server that fails to start fails every prompt of the session. The server says so as
///   a message of its own (`The MCP server '<name>' failed to initialize: ... Fix the MCP server,
///   or remove it ...`), which becomes the server's status instead.
/// - Every other failure is a message of its own too, the turn's last, which the server sends just
///   after it logs [`ERROR_LINE`] on stderr: Google's API error (its 401 for a login revoked
///   mid-session, say), `Agent execution error: …`, or `Usage Limit Reached …`. Only that line
///   tells it from the model's reply, which can say the same, and Google's API errors have no
///   wording of their own. So once the line was logged, and whenever a message reads like the
///   server's error, the message is held back until more of the turn follows it; when the turn
///   ends with it and the line was logged during the turn, it's the turn's error, and left out of
///   the reply. Stderr is read apart from the messages, so the line can be read a little before or
///   after the messages around it.
struct ReplyReports {
    servers: Vec<String>,
    failures: TurnFailures,
    /// The turn's latest message, held back while it may be the server's error, with the events
    /// made of it.
    held: Option<(String, Vec<AgentEvent>)>,
    /// The turn's latest message, when it went out as part of the reply (before the server's error
    /// line was read) and nothing of the turn has followed it.
    last_message: Option<String>,
    /// How long the end of a turn waits for the server's error line, when its last message is held.
    error_line_grace: Duration,
}

/// Whether a message reads like the server's error in one of the forms it words itself:
/// [`sign_in::EXECUTION_ERROR`], [`USAGE_LIMIT`], or a login that's gone
/// ([`sign_in::reply_reports_lost_login`]). Google's other API errors have no wording of their
/// own: only the server's error line, logged before them, says they're the server's.
fn reads_like_server_error(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(sign_in::EXECUTION_ERROR)
        || text.starts_with(USAGE_LIMIT)
        || sign_in::reply_reports_lost_login(text)
}

/// Whether an update carries more of the turn, so that a message before it wasn't the turn's last.
fn continues_turn(kind: &str) -> bool {
    matches!(
        kind,
        "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update" | "plan"
    )
}

impl ReplyReports {
    fn new(servers: Vec<String>, failures: TurnFailures, error_line_grace: Duration) -> Self {
        Self {
            servers,
            failures,
            held: None,
            last_message: None,
            error_line_grace,
        }
    }

    /// More of the turn came: the held message, as part of the reply.
    fn release(&mut self) -> Vec<AgentEvent> {
        self.last_message = None;
        self.held
            .take()
            .map(|(_, events)| events)
            .unwrap_or_default()
    }

    /// Notes `error` as the turn's.
    fn fail(&self, error: &str) {
        let error = error.trim().to_owned();
        self.failures.record(|report| report.error = Some(error));
    }
}

impl EventFilter for ReplyReports {
    fn mcp_tool_server(&self, update: &Value) -> Option<String> {
        sandbox::mcp_server(update)
    }

    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let text = update
            .get("content")
            .and_then(|content| content.get("text"))
            .and_then(Value::as_str)
            .filter(|_| kind == "agent_message_chunk");
        let Some(text) = text else {
            if !continues_turn(kind) {
                return events;
            }
            let mut out = self.release();
            out.extend(events);
            return out;
        };
        if let Some(server) =
            failed_server(text).and_then(|name| session_server(name, &self.servers))
        {
            let message = text.trim().to_owned();
            let failure = McpFailure {
                server_name: server.clone(),
                message: message.clone(),
            };
            if !self
                .failures
                .record(|report| report.mcp_failure = Some(failure))
            {
                return events;
            }
            let mut out = self.release();
            out.extend(
                events
                    .into_iter()
                    .filter(|event| !matches!(event, AgentEvent::MessageChunk { .. }))
                    .chain([AgentEvent::McpServerStatus {
                        server_name: server,
                        state: McpServerState::Failed,
                        message: Some(message),
                    }]),
            );
            return out;
        }
        if !self.failures.in_turn() {
            return events;
        }
        let mut out = self.release();
        let may_be_error = !text.trim().is_empty()
            && (self.failures.error_logged(Duration::ZERO) || reads_like_server_error(text));
        if may_be_error {
            self.held = Some((text.to_owned(), events));
        } else {
            self.last_message = Some(text.to_owned());
            out.extend(events);
        }
        out
    }

    fn end_turn(&mut self) -> Vec<AgentEvent> {
        let last_message = self.last_message.take();
        let Some((text, events)) = self.held.take() else {
            // The line was read only after the turn's last message went out, though the server
            // logs it first: the message was its error all the same.
            if let Some(text) = last_message.filter(|text| !text.trim().is_empty())
                && self.failures.error_logged(Duration::ZERO)
            {
                self.fail(&text);
            }
            return Vec::new();
        };
        if !self.failures.error_logged(self.error_line_grace) {
            return events;
        }
        self.fail(&text);
        events
            .into_iter()
            .filter(|event| !matches!(event, AgentEvent::MessageChunk { .. }))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "4f1c2a9e-0b7d-4c55-9a3e-6d2b8f0e1a77";

    fn error_line(session_id: &str) -> String {
        format!("ERROR:root:Antigravity SDK error processing prompt for session {session_id}")
    }

    /// A turn's reply filter, and the adapter that reads the server's stderr, in a turn of
    /// `SESSION`.
    fn turn() -> (ReplyReports, AntigravityAdapter, TurnFailures) {
        turn_waiting(ERROR_LINE_GRACE)
    }

    /// [`turn`], waiting `grace` for the server's error line at its end.
    fn turn_waiting(grace: Duration) -> (ReplyReports, AntigravityAdapter, TurnFailures) {
        let failures = TurnFailures::default();
        failures.start_turn(SESSION);
        let adapter = AntigravityAdapter::new(failures.clone(), SignInPrompts::default());
        (
            ReplyReports::new(Vec::new(), failures.clone(), grace),
            adapter,
            failures,
        )
    }

    /// The events the filter reports for a message chunk of `text`.
    fn message(filter: &mut ReplyReports, text: &str) -> Vec<AgentEvent> {
        let update = json!({
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text }
        });
        filter.filter(&update, vec![AgentEvent::message(text)])
    }

    #[test]
    fn the_servers_error_line_names_the_session() {
        assert!(is_error_line(&error_line(SESSION), SESSION));
        assert!(is_error_line(
            &format!(
                "2026-12-04 10:00:00 | ERROR | {}: boom",
                error_line(SESSION)
            ),
            SESSION
        ));
        assert!(!is_error_line(&error_line("another"), SESSION));
        assert!(!is_error_line(
            &format!("{}0", error_line(SESSION)),
            SESSION
        ));
        assert!(!is_error_line(
            "Antigravity SDK prompt cancelled for session x",
            "x"
        ));

        // Only during a turn.
        let failures = TurnFailures::default();
        let adapter = AntigravityAdapter::new(failures.clone(), SignInPrompts::default());
        adapter.stray_line_level(&error_line(SESSION), true);
        failures.start_turn(SESSION);
        assert!(!failures.error_logged(Duration::ZERO));
        adapter.stray_line_level(&error_line(SESSION), false);
        assert!(!failures.error_logged(Duration::ZERO));
        adapter.stray_line_level(&error_line(SESSION), true);
        assert!(failures.error_logged(Duration::ZERO));
        failures.end_turn();
        failures.start_turn(SESSION);
        assert!(!failures.error_logged(Duration::ZERO));
    }

    #[test]
    fn the_message_after_the_error_line_is_held_and_ends_the_turn_as_its_error() {
        // Google's API error has no wording of its own.
        let (mut filter, adapter, failures) = turn();
        assert_eq!(
            message(&mut filter, "Let me check."),
            [AgentEvent::message("Let me check.")]
        );
        adapter.stray_line_level(&error_line(SESSION), true);
        assert_eq!(message(&mut filter, "The model is overloaded."), []);
        // A usage update in between doesn't make it any less the last.
        let usage = AgentEvent::Usage(
            factory_module_api::agent::UsageReport::new(
                factory_module_api::agent::UsageScope::Turn,
            )
            .with_input_tokens(10),
        );
        assert_eq!(
            filter.filter(
                &json!({ "sessionUpdate": "usage_update" }),
                vec![usage.clone()]
            ),
            [usage]
        );
        assert_eq!(filter.end_turn(), []);
        assert_eq!(
            failures.end_turn().error.as_deref(),
            Some("The model is overloaded.")
        );
    }

    #[test]
    fn a_last_message_read_before_the_error_line_is_the_error_all_the_same() {
        let (mut filter, adapter, failures) = turn();
        assert_eq!(
            message(&mut filter, "The model is overloaded."),
            [AgentEvent::message("The model is overloaded.")]
        );
        adapter.stray_line_level(&error_line(SESSION), true);
        assert_eq!(filter.end_turn(), []);
        assert_eq!(
            failures.end_turn().error.as_deref(),
            Some("The model is overloaded.")
        );
    }

    #[test]
    fn the_servers_words_mid_reply_or_without_its_line_are_only_a_reply() {
        let (mut filter, _adapter, failures) = turn();
        assert_eq!(message(&mut filter, "Agent execution error: boom"), []);
        let thought = AgentEvent::ThoughtChunk {
            text: "Hmm".to_owned(),
        };
        assert_eq!(
            filter.filter(
                &json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "Hmm" } }),
                vec![thought.clone()]
            ),
            [AgentEvent::message("Agent execution error: boom"), thought]
        );
        assert_eq!(
            message(&mut filter, "Done."),
            [AgentEvent::message("Done.")]
        );
        assert_eq!(filter.end_turn(), []);
        assert_eq!(failures.end_turn().error, None);

        // As the turn's last message, with no line: held for a moment (none, here), then a reply.
        let (mut filter, _adapter, failures) = turn_waiting(Duration::ZERO);
        assert_eq!(message(&mut filter, "Usage Limit Reached, it says."), []);
        assert_eq!(
            filter.end_turn(),
            [AgentEvent::message("Usage Limit Reached, it says.")]
        );
        assert_eq!(failures.end_turn().error, None);
    }

    #[test]
    fn a_message_sent_before_the_error_line_but_read_after_it_stays_in_the_reply() {
        let (mut filter, adapter, failures) = turn();
        adapter.stray_line_level(&error_line(SESSION), true);
        assert_eq!(message(&mut filter, "Working on it."), []);
        assert_eq!(
            message(&mut filter, "The model is overloaded."),
            [AgentEvent::message("Working on it.")]
        );
        assert_eq!(filter.end_turn(), []);
        assert_eq!(
            failures.end_turn().error.as_deref(),
            Some("The model is overloaded.")
        );
    }

    #[test]
    fn only_the_servers_own_forms_read_like_its_error() {
        assert!(reads_like_server_error("Agent execution error: boom"));
        assert!(reads_like_server_error(
            "Usage Limit Reached\n\nYou have reached your current quota for this period."
        ));
        assert!(reads_like_server_error(
            "Request had invalid authentication credentials. Expected OAuth 2 access token."
        ));
        assert!(!reads_like_server_error("The model is overloaded."));
        assert!(!reads_like_server_error(
            "I hit an Agent execution error: boom"
        ));
    }

    #[test]
    fn failing_servers_are_found_in_both_wordings() {
        assert_eq!(
            failed_server("failed to construct executor: MCP load failed for linear-dev: EOF"),
            Some("linear-dev")
        );
        assert_eq!(
            failed_server(
                "The MCP server 'my_db' failed to initialize: connection closed. Fix the MCP server, or remove it from your configuration and start a new session, to continue."
            ),
            Some("my_db")
        );
        assert_eq!(failed_server("The MCP server 'x' is ready"), None);
        assert_eq!(failed_server("The model failed to initialize"), None);
        assert_eq!(failed_server("MCP load failed for "), None);
    }

    #[test]
    fn only_the_sessions_servers_count() {
        let servers = ["Linear".to_owned(), "github".to_owned()];
        assert_eq!(
            session_server("github", &servers).as_deref(),
            Some("github")
        );
        assert_eq!(
            session_server("linear", &servers).as_deref(),
            Some("Linear")
        );
        assert_eq!(session_server("browser", &servers), None);
    }

    #[test]
    fn python_warnings_and_their_source_lines_are_left_out_of_the_log() {
        let adapter = AntigravityAdapter::new(TurnFailures::default(), SignInPrompts::default());
        assert_eq!(
            adapter.stray_line_level(
                "/tmp/agy_acp_server.par/x.py:12: SyntaxWarning: invalid escape sequence '\\d'",
                true
            ),
            None
        );
        assert_eq!(
            adapter.stray_line_level("  pattern = re.compile(\"\\d+\")", true),
            None
        );
        assert_eq!(
            adapter.stray_line_level("listening on stdio", true),
            Some(LogLevel::Debug)
        );
        // An indented line that doesn't follow a warning is kept.
        assert_eq!(
            adapter.stray_line_level("  at frame 2", true),
            Some(LogLevel::Debug)
        );
    }
}

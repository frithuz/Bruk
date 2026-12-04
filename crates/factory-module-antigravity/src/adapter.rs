//! What Antigravity does differently from the protocol, for the shared ACP client.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    thread,
};

use factory_acp::{
    client::{
        AcpAdapter, AcpConnection, ConfigSetting, ConfigValue, ErrorContext, EventFilter,
        InputTokens, RpcError, SessionOpen, default_config_settings, merge_json,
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

/// The config option the server takes the thinking level in.
pub(crate) const THINKING_LEVEL_OPTION: &str = "thinking_level";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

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
/// turn with: an MCP server's failure, or the login it used no longer working. Only a report made
/// during a turn counts: a reopened session's replayed history can hold an old one.
#[derive(Debug, Clone, Default)]
pub(crate) struct TurnFailures(Arc<Mutex<TurnState>>);

#[derive(Debug, Default)]
struct TurnState {
    in_turn: bool,
    reported: TurnReport,
}

/// What a turn's reply reported, besides its answer.
#[derive(Debug, Default)]
pub(crate) struct TurnReport {
    /// An MCP server that failed to start.
    pub mcp_failure: Option<McpFailure>,
    /// The server's words for a login that no longer works.
    pub lost_login: Option<String>,
}

impl TurnFailures {
    /// Keeps what `report` notes for the turn running now. False outside a turn.
    fn record(&self, report: impl FnOnce(&mut TurnReport)) -> bool {
        let mut state = lock(&self.0);
        if state.in_turn {
            report(&mut state.reported);
        }
        state.in_turn
    }

    pub(crate) fn start_turn(&self) {
        let mut state = lock(&self.0);
        state.in_turn = true;
        state.reported = TurnReport::default();
    }

    /// What the turn reported.
    pub(crate) fn end_turn(&self) -> TurnReport {
        let mut state = lock(&self.0);
        state.in_turn = false;
        std::mem::take(&mut state.reported)
    }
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
}

impl AntigravityAdapter {
    pub(crate) fn new(failures: TurnFailures, prompts: SignInPrompts) -> Self {
        Self {
            failures,
            prompts,
            after_warning: Mutex::new(false),
        }
    }
}

impl AcpAdapter for AntigravityAdapter {
    fn label(&self) -> &str {
        "Antigravity"
    }

    // Python prints every `SyntaxWarning` at start-up as two lines: `<file>:<line>: SyntaxWarning:
    // <message>`, then the source line, indented. Neither is worth logging.
    // It also prints the Google sign-in it starts by itself there.
    fn stray_line_level(&self, line: &str, from_stderr: bool) -> Option<LogLevel> {
        if from_stderr && sign_in::starts_sign_in(line) {
            self.prompts.note();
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

    // It loads `GEMINI.md` and `AGENTS.md` from the workspace itself, and nothing turns that off.
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::loaded_by_agent(ANTIGRAVITY_FILES)
    }

    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(sandbox::session_mode(request.sandbox_mode).to_owned())
    }

    // It has no command sandbox, so every command it asks to run is a sandbox escape, which the
    // project's sandbox-escape policy decides in workspace-write steps. An MCP tool call names its
    // server and tool, so the host checks it against the tool lists, and allows calls to Bruk's
    // own.
    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        sandbox::refine_permission(raw, request)
    }

    // `auto_edit` approves every edit, wherever it is, without asking the host. Bruk never uses it,
    // so it isn't offered either.
    fn refine_config_option(&self, option: &mut SessionConfigOption) {
        if option.id == "mode" || option.category.as_deref() == Some("mode") {
            option
                .choices
                .retain(|choice| choice.value != sandbox::MODE_AUTO_EDIT);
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

    // Other agents call the thinking level `xhigh`; Antigravity calls it `extra_high`.
    fn config_settings(
        &self,
        request: &SessionStartRequest,
        options: &[SessionConfigOption],
    ) -> Vec<ConfigSetting> {
        default_config_settings(request, options)
            .into_iter()
            .map(|mut setting| {
                if setting.option_id == THINKING_LEVEL_OPTION
                    && setting.value == ConfigValue::from("xhigh")
                {
                    setting.value = ConfigValue::from("extra_high");
                }
                setting
            })
            .collect()
    }

    fn event_filter(&self, request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        Some(Box::new(ReplyReports {
            servers: request
                .mcp_servers
                .iter()
                .map(|server| server.name.clone())
                .collect(),
            failures: self.failures.clone(),
        }))
    }

    // `antigravity-acp` 1.5.2 counts a turn's input without the tokens read from the cache (the
    // prompt's tokens less the cached ones) and its output with the thinking tokens in it, as Codex
    // does. It never reports cache writes, or a cost.
    fn input_tokens(&self) -> InputTokens {
        InputTokens::ExcludesCached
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
/// - A login revoked mid-session fails the turn's model calls, which the server reports as a
///   message of its own ([`sign_in::reply_reports_lost_login`]). It stays in the reply.
struct ReplyReports {
    servers: Vec<String>,
    failures: TurnFailures,
}

impl EventFilter for ReplyReports {
    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
            return events;
        }
        let Some(text) = update
            .get("content")
            .and_then(|content| content.get("text"))
            .and_then(Value::as_str)
        else {
            return events;
        };
        if sign_in::reply_reports_lost_login(text) {
            let message = text.trim().to_owned();
            self.failures
                .record(|report| report.lost_login = Some(message));
            return events;
        }
        let Some(server) = failed_server(text).and_then(|name| session_server(name, &self.servers))
        else {
            return events;
        };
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
        events
            .into_iter()
            .filter(|event| !matches!(event, AgentEvent::MessageChunk { .. }))
            .chain([AgentEvent::McpServerStatus {
                server_name: server,
                state: McpServerState::Failed,
                message: Some(message),
            }])
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

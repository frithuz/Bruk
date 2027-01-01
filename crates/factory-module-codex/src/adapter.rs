use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use factory_acp::{
    client::{AcpAdapter, ErrorContext, EventFilter, InputTokens, RpcError},
    install::AgentLaunch,
    instructions::{CODEX_FILES, RepoInstructions},
    sandbox::codex,
    sign_in::codex as login,
    tools,
};
use factory_module_api::agent::{
    AgentError, AgentEvent, AuthEvent, McpServerConfig, McpServerState, PermissionRequest,
    SessionConfigOption, SessionStartRequest, ToolCallUpdate, ToolEvidence,
};
use serde_json::{Map, Value, json};

/// The connection owns the adapter, keeping this installation and its Node runtime leased
/// until the process is finished.
pub(crate) struct CodexAdapter {
    pub(crate) _launch: AgentLaunch,
    /// Keep the session's private socket root until the adapter process stops.
    pub(crate) temp_dir: Option<tempfile::TempDir>,
    /// The private home and the user's login file it linked when Codex started, when its login
    /// was the user's own: a sign-out codex-acp reports then is that login found dead.
    pub(crate) linked: Option<(PathBuf, PathBuf)>,
    /// Where its sessions' filters leave the error codex-acp ended a turn with.
    pub(crate) failures: TurnFailures,
    /// The session's MCP servers it was given in `CODEX_CONFIG` because the repository's config
    /// also defines them, sorted ([`RepositoryConfig`](crate::home::RepositoryConfig)): they
    /// aren't passed over ACP too.
    pub(crate) moved_servers: Vec<String>,
}

impl AcpAdapter for CodexAdapter {
    fn label(&self) -> &str {
        "Codex"
    }

    // A trusted folder's `AGENTS.md` loads with the repository's config, and a session that leaves
    // the repository out reads none (`home`, `sandbox::codex::session_config`).
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::loaded_when_included(CODEX_FILES)
    }

    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        let mode = codex::session_mode(request.sandbox_mode);
        if self.temp_dir.is_some() && mode == codex::MODE_WORKSPACE_WRITE {
            return Some(codex::SOCKET_MODE.to_owned());
        }
        Some(mode.to_owned())
    }

    fn refine_config_option(&self, option: &mut SessionConfigOption) {
        if option.id == "mode" || option.category.as_deref() == Some("mode") {
            option.choices.retain(|choice| {
                matches!(
                    choice.value.as_str(),
                    codex::MODE_READ_ONLY | codex::MODE_WORKSPACE_WRITE | codex::MODE_FULL_ACCESS
                ) || (self.temp_dir.is_some() && choice.value == codex::SOCKET_MODE)
            });
        }
    }

    // Commands escape its sandbox. An MCP tool approval is an MCP call instead: it names its server
    // and, when it can tell, its tool, so the host checks it against the session's servers and
    // tool lists, and allows calls to Bruk's own.
    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        codex::refine_permission(raw, request)
    }

    fn refine_mcp_approval(&self, _raw: &Value, request: &mut PermissionRequest) {
        if request.mcp_server.is_some() && request.tool_name.is_some() {
            request.mcp_arguments = request
                .raw_input
                .as_ref()
                .and_then(|v| v.get("arguments"))
                .cloned();
        }
    }

    // Bruk's own MCP server goes in `CODEX_CONFIG` (see `home`), where it can be told not to ask.
    fn bruk_mcp_server_over_acp(&self) -> bool {
        false
    }

    // So do the session's servers the repository's config also defines, where they can be told to
    // ask before every call (BRUK-156). An ACP entry would replace them.
    fn mcp_server_over_acp(&self, _: &SessionStartRequest, server: &McpServerConfig) -> bool {
        !self.moved_servers.contains(&server.name)
    }

    // Codex names only its MCP tools, and runs commands in its sandbox (and in workspace-write
    // steps edits files in the workspace) without asking. In full access it asks about nothing.
    // The warning names only the rules the lists write, not the tools an allow list leaves out.
    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        tools::codex_gaps(request).warning(self.label())
    }

    // The repository's rules can approve commands outside the sandbox, which nothing undoes:
    // `codex-acp` trusts every session's folders itself, so they load in read-only sessions and
    // those that leave the repository out as well. And Bruk can't report it if a server the
    // repository's config also defines fails to start (BRUK-156).
    fn repository_settings_warnings(&self, request: &SessionStartRequest) -> Vec<String> {
        [
            crate::home::repository_rules_warning(request),
            crate::home::moved_servers_warning(&self.moved_servers),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn steering_meta(&self) -> Option<Map<String, Value>> {
        Some(Map::from_iter([(
            "steering".into(),
            json!({"idleBehavior":"promptRequired"}),
        )]))
    }

    fn input_tokens(&self) -> InputTokens {
        InputTokens::ExcludesCached
    }

    // A linked login codex-acp logged Codex out of is recorded as dead, so it isn't linked again
    // until the user signs their own Codex in again, which the sign-out says to do (BRUK-157).
    fn classify_error(&self, err: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
        match &self.linked {
            Some((codex_home, user_file)) => {
                login::classify_linked_error(err, context, codex_home, user_file)
            }
            None => login::classify_error(err, context),
        }
    }

    fn sign_in_output_events(&self, method: &str, line: &str, _: bool) -> Vec<AuthEvent> {
        login::sign_in_output_events(method, line)
    }

    fn event_filter(&self, _: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        Some(Box::new(SessionReports {
            startup: StartupReports::default(),
            results: Default::default(),
            failures: FailureReplies::new(self.failures.clone()),
        }))
    }
}

/// What a Codex session reports its own way: MCP servers that failed to start
/// ([`StartupReports`]), and turns that failed ([`FailureReplies`]).
#[derive(Clone, Copy)]
enum ResultSource {
    Terminal,
    Mcp,
}

struct SessionReports {
    results: HashMap<String, ResultSource>,
    startup: StartupReports,
    failures: FailureReplies,
}

impl EventFilter for SessionReports {
    fn mcp_tool_server(&self, update: &Value) -> Option<String> {
        if update["_meta"]["is_mcp_tool_call"] != true {
            return None;
        }
        let input = &update["rawInput"];
        input["server"]
            .as_str()
            .or_else(|| input["serverName"].as_str())
            .map(str::to_owned)
    }

    fn tool_evidence<'a>(&self, update: &'a Value) -> Option<ToolEvidence<'a>> {
        let meta = &update["_meta"];
        if meta["is_mcp_tool_call"] == true {
            return Some(ToolEvidence::Mcp);
        }
        let id = update["toolCallId"].as_str()?;
        let terminal = |key: &str| {
            meta.get(key)
                .filter(|part| part.is_object() && part.get("terminal_id").is_none_or(|v| v == id))
        };
        let delta = terminal("terminal_output_delta")
            .or_else(|| terminal("terminal_output"))
            .and_then(|part| part["data"].as_str());
        let exit_code = terminal("terminal_exit")
            .and_then(|part| part["exit_code"].as_i64())
            .and_then(|code| i32::try_from(code).ok());
        (delta.is_some() || exit_code.is_some() || terminal("terminal_info").is_some())
            .then_some(ToolEvidence::Terminal { delta, exit_code })
    }

    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        let mut events = self.startup.filter(update, events);
        self.results(update, &mut events);
        self.failures.filter(update, events)
    }

    fn end_turn(&mut self) -> Vec<AgentEvent> {
        self.results.clear();
        self.failures.end_turn()
    }
}

impl SessionReports {
    // Only documented terminal bytes for this call, and text blocks
    // from an identified MCP result. Raw errors, links and structured
    // payloads are never a fallback transcript.
    fn results(&mut self, raw: &Value, events: &mut Vec<AgentEvent>) {
        let Some(id) = raw["toolCallId"].as_str() else {
            return;
        };
        let continuing = matches!(self.results.get(id), Some(ResultSource::Terminal));
        let evidence = self.tool_evidence(raw);
        match evidence {
            Some(ToolEvidence::Mcp) => {
                self.results.insert(id.into(), ResultSource::Mcp);
            }
            Some(ToolEvidence::Terminal { delta: Some(_), .. }) => {
                self.results
                    .entry(id.into())
                    .or_insert(ResultSource::Terminal);
            }
            _ => {}
        }
        let source = self.results.get(id).copied();
        let terminal = match evidence {
            Some(ToolEvidence::Terminal { delta, exit_code })
                if !matches!(source, Some(ResultSource::Mcp)) =>
            {
                Some((delta, exit_code))
            }
            _ => None,
        };
        if terminal.is_some_and(|(text, code)| text.is_some() || code.is_some())
            && events
                .iter()
                .any(|e| matches!(e,AgentEvent::ToolCallStarted(c) if c.id==id))
            && !events
                .iter()
                .any(|e| matches!(e,AgentEvent::ToolCallUpdated(u) if u.id==id))
        {
            events.push(AgentEvent::ToolCallUpdated(ToolCallUpdate::new(id)));
        }
        for event in events {
            let AgentEvent::ToolCallUpdated(update) = event else {
                continue;
            };
            if update.id != id {
                continue;
            }
            if let Some((_, code)) = terminal {
                update.exit_code = code;
            }
            match source {
                Some(ResultSource::Terminal) => {
                    // The terminal stream owns the output once it starts.
                    update.output_text = terminal.and_then(|(text, _)| text.map(str::to_owned));
                    update.append_output = continuing;
                    update.unsupported_output = false;
                }
                Some(ResultSource::Mcp) => {
                    if let Some(blocks) = raw["rawOutput"]["result"]["content"].as_array() {
                        let mut output = String::new();
                        let mut available = blocks.is_empty();
                        for block in blocks {
                            if block["type"] == "text"
                                && let Some(text) = block["text"].as_str()
                            {
                                output.push_str(text);
                                available = true;
                            }
                        }
                        update.unsupported_output = !available;
                        update.output_text = available.then_some(output);
                    } else if let Some(blocks) = raw["content"].as_array() {
                        let text: Vec<_> = blocks
                            .iter()
                            .filter_map(|b| {
                                let c = &b["content"];
                                (c["type"] == "text").then(|| c["text"].as_str()).flatten()
                            })
                            .collect();
                        update.output_text =
                            (!text.is_empty() || blocks.is_empty()).then(|| text.join("\n"));
                    }
                }
                None => {}
            }
        }
    }
}

/// Codex reports an MCP server that failed to start, once the session is open, as a failed tool
/// call titled `mcp__<server>__startup`, which becomes the server's failed status rather than a
/// tool call. Remember the id so a later update without a title stays out of the transcript as
/// well.
#[derive(Default)]
struct StartupReports {
    calls: HashMap<String, String>,
}

impl EventFilter for StartupReports {
    fn filter(&mut self, update: &Value, mut events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        if !matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            return events;
        }
        let Some(id) = update["toolCallId"].as_str() else {
            return events;
        };
        if (update["status"] == "failed" || id.starts_with("mcp_startup."))
            && let Some(server) = update["title"]
                .as_str()
                .and_then(|s| s.strip_prefix("mcp__"))
                .and_then(|s| s.strip_suffix("__startup"))
                .filter(|s| !s.is_empty())
        {
            self.calls.insert(id.to_owned(), server.to_owned());
        }
        let Some(server) = self.calls.get(id) else {
            return events;
        };
        let mut message = None;
        events.retain(|event| match event {
            AgentEvent::ToolCallStarted(_) => false,
            AgentEvent::ToolCallUpdated(call) => {
                message = call.output_text.clone();
                false
            }
            _ => true,
        });
        if update["status"] == "failed" {
            events.push(AgentEvent::McpServerStatus {
                server_name: server.clone(),
                state: McpServerState::Failed,
                message,
            });
        }
        events
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How codex-acp 2.13.0 starts one of Codex's warnings, which it sends as a message without a
/// `messageId`.
const WARNING: &str = "Warning: ";

/// How it starts a warning about Codex's configuration, which it sends the same way.
const CONFIG_WARNING: &str = "Config warning: ";

/// What it says, the same way, when Codex has compacted the conversation.
const CONTEXT_COMPACTED: &str = "*Context compacted to fit the model's context window.*";

/// Where a session's event filter leaves the error codex-acp ended the running turn with, for the
/// session to fail the turn with ([`CodexSession`](crate::session::CodexSession)). Only a turn's
/// own counts: what a reopened session replays isn't part of one.
#[derive(Debug, Clone, Default)]
pub(crate) struct TurnFailures(Arc<Mutex<TurnState>>);

#[derive(Debug, Default)]
struct TurnState {
    in_turn: bool,
    /// Codex's error, which codex-acp sent as the turn's last message.
    error: Option<String>,
}

impl TurnFailures {
    pub(crate) fn start_turn(&self) {
        *lock(&self.0) = TurnState {
            in_turn: true,
            error: None,
        };
    }

    /// The error the turn ended with, if it ended with one.
    pub(crate) fn end_turn(&self) -> Option<String> {
        let mut state = lock(&self.0);
        state.in_turn = false;
        state.error.take()
    }

    fn in_turn(&self) -> bool {
        lock(&self.0).in_turn
    }

    /// Notes `error` as the running turn's. Nothing outside a turn.
    fn fail(&self, error: &str) {
        let mut state = lock(&self.0);
        if state.in_turn {
            state.error = Some(error.to_owned());
        }
    }
}

/// Codex's failed turns, which codex-acp 2.13.0 mostly ends as if they had worked (BRUK-151).
///
/// It reports only a sign-in error or a usage limit as the turn's error. Every other failure (a
/// rate limit once Codex's own retries ran out, an overloaded service, a full context window, a
/// provider's error) comes as a message chunk holding Codex's message, and the turn ends
/// `end_turn`. The retries before it come as `session_info_update`s, which Bruk leaves out. That
/// chunk has no `messageId`, while every chunk of the model's own text carries its message's. So
/// a chunk without one that isn't one of codex-acp's own notes ([`is_note`]) is held back until
/// more of the turn follows it: when the turn ends with it, it's the turn's error, and it's left
/// out of the reply. The same words with a `messageId`, or with more of the turn after them, are
/// only a reply.
///
/// codex-acp reports a failure as one, with its kind, only to a client that declares JetBrains'
/// typed session failures (`_meta.jetbrains.air.sessionFailure` among its capabilities), and Bruk
/// doesn't (found 2026-12-04): any `_meta.jetbrains.air` makes codex-acp treat the client as
/// JetBrains Air throughout, which changes its approval requests (in a read-only session, a
/// command that looks read-only could leave the sandbox without asking), changes how it reports
/// tool output, and adds a model call each turn.
struct FailureReplies {
    failures: TurnFailures,
    /// The turn's latest message chunk, held back while it may be Codex's error, with the events
    /// made of it.
    held: Option<(String, Vec<AgentEvent>)>,
}

impl FailureReplies {
    fn new(failures: TurnFailures) -> Self {
        Self {
            failures,
            held: None,
        }
    }

    /// More of the turn came: the held chunk, as part of the reply.
    fn release(&mut self) -> Vec<AgentEvent> {
        self.held
            .take()
            .map(|(_, events)| events)
            .unwrap_or_default()
    }
}

impl EventFilter for FailureReplies {
    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        if !self.failures.in_turn() {
            return events;
        }
        if update["sessionUpdate"] == "agent_message_chunk" {
            let mut out = self.release();
            match possible_error(update) {
                Some(text) => self.held = Some((text.to_owned(), events)),
                None => out.extend(events),
            }
            return out;
        }
        if !events.iter().any(continues_turn) {
            return events;
        }
        let mut out = self.release();
        out.extend(events);
        out
    }

    fn end_turn(&mut self) -> Vec<AgentEvent> {
        let Some((text, events)) = self.held.take() else {
            return Vec::new();
        };
        self.failures.fail(text.trim());
        events
            .into_iter()
            .filter(|event| !matches!(event, AgentEvent::MessageChunk { .. }))
            .collect()
    }
}

/// The text of a message chunk that may be Codex's error: one without a `messageId` whose text
/// isn't one of codex-acp's notes.
fn possible_error(update: &Value) -> Option<&str> {
    let has_id = match update.get("messageId") {
        None | Some(Value::Null) => false,
        Some(Value::String(id)) => !id.is_empty(),
        Some(_) => true,
    };
    let text = update
        .get("content")
        .filter(|content| content["type"] == "text")
        .and_then(|content| content["text"].as_str())?;
    (!has_id && !text.trim().is_empty() && !is_note(text)).then_some(text)
}

/// Whether `text` is one of the notes codex-acp 2.13.0 sends without a `messageId` besides a
/// failed turn's error, to a client that takes no session notices (as Bruk's Codex sessions
/// don't): Codex's warnings ([`WARNING`]) and configuration warnings ([`CONFIG_WARNING`]), that
/// Codex compacted the conversation ([`CONTEXT_COMPACTED`]), and what a hook that blocked or
/// stopped Codex said (`Stop hook stopped the turn: …`, `PreToolUse hook blocked the tool call.`).
fn is_note(text: &str) -> bool {
    let text = text.trim();
    text.starts_with(WARNING)
        || text.starts_with(CONFIG_WARNING)
        || text == CONTEXT_COMPACTED
        || text.split_once(" hook ").is_some_and(|(event, rest)| {
            event.starts_with(|c: char| c.is_ascii_uppercase())
                && event.chars().all(|c| c.is_ascii_alphabetic())
                && (rest.starts_with("blocked ") || rest.starts_with("stopped the turn"))
        })
}

/// Whether an event is more of the turn, so that a message chunk before it wasn't the turn's last.
fn continues_turn(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::MessageChunk { .. }
            | AgentEvent::ThoughtChunk { .. }
            | AgentEvent::ToolCallStarted(_)
            | AgentEvent::ToolCallUpdated(_)
            | AgentEvent::PlanUpdated { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a failed turn's error says, as codex-acp 2.13.0 sends it: Codex's message, then a blank
    /// line.
    const ERROR: &str =
        "exceeded retry limit, last status: 429 Too Many Requests, request id: req_1\n\n";

    /// A filter in a turn, and where it leaves the turn's error.
    fn turn() -> (SessionReports, TurnFailures) {
        let failures = TurnFailures::default();
        failures.start_turn();
        let filter = SessionReports {
            startup: StartupReports::default(),
            results: Default::default(),
            failures: FailureReplies::new(failures.clone()),
        };
        (filter, failures)
    }

    /// The events the filter reports for a message chunk of `text`, with `id` as its
    /// `messageId`.
    fn chunk(filter: &mut SessionReports, text: &str, id: Option<&str>) -> Vec<AgentEvent> {
        let mut update = json!({
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text }
        });
        if let Some(id) = id {
            update["messageId"] = json!(id);
        }
        filter.filter(&update, vec![AgentEvent::message(text)])
    }

    #[test]
    fn a_turns_last_chunk_without_a_message_id_is_codexs_error() {
        let (mut filter, failures) = turn();
        assert_eq!(
            chunk(&mut filter, "Let me look.", Some("msg_1")),
            [AgentEvent::message("Let me look.")]
        );
        // After reasoning, whose boundary comes with it.
        assert_eq!(
            filter.filter(
                &json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "Hm" } }),
                vec![AgentEvent::thought("Hm")]
            ),
            [AgentEvent::thought("Hm")]
        );
        let error = json!({
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": ERROR }
        });
        assert_eq!(
            filter.filter(
                &error,
                vec![AgentEvent::ThoughtBoundary, AgentEvent::message(ERROR)]
            ),
            []
        );
        // Usage after it doesn't make it any less the last.
        let usage = AgentEvent::Usage(
            factory_module_api::agent::UsageReport::new(
                factory_module_api::agent::UsageScope::Turn,
            )
            .with_input_tokens(10),
        );
        assert_eq!(
            filter.filter(
                &json!({ "sessionUpdate": "usage_update", "used": 10, "size": 100 }),
                vec![usage.clone()]
            ),
            [usage]
        );
        // Left out of the reply, but not the boundary that came with it.
        assert_eq!(filter.end_turn(), [AgentEvent::ThoughtBoundary]);
        assert_eq!(
            failures.end_turn().as_deref(),
            Some("exceeded retry limit, last status: 429 Too Many Requests, request id: req_1")
        );

        // A turn with nothing but the error.
        let (mut filter, failures) = turn();
        assert_eq!(chunk(&mut filter, ERROR, None), []);
        assert_eq!(filter.end_turn(), []);
        assert!(failures.end_turn().is_some());
    }

    #[test]
    fn the_same_words_with_a_message_id_or_more_of_the_turn_after_them_are_a_reply() {
        let (mut filter, failures) = turn();
        assert_eq!(
            chunk(&mut filter, ERROR, Some("msg_1")),
            [AgentEvent::message(ERROR)]
        );
        assert_eq!(filter.end_turn(), []);
        assert_eq!(failures.end_turn(), None);

        // Followed by more of the reply, by reasoning or by a tool call.
        let thought = (
            json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "Hm" } }),
            AgentEvent::thought("Hm"),
        );
        let call = (
            json!({ "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "ls" }),
            AgentEvent::ToolCallStarted(factory_module_api::agent::ToolCall::new(
                "c1",
                "ls",
                factory_module_api::agent::ToolKind::Execute,
            )),
        );
        for (update, event) in [thought, call] {
            let (mut filter, failures) = turn();
            assert_eq!(chunk(&mut filter, ERROR, None), []);
            assert_eq!(
                filter.filter(&update, vec![event.clone()]),
                [AgentEvent::message(ERROR), event]
            );
            assert_eq!(filter.end_turn(), []);
            assert_eq!(failures.end_turn(), None);
        }
        let (mut filter, failures) = turn();
        assert_eq!(chunk(&mut filter, ERROR, None), []);
        assert_eq!(
            chunk(&mut filter, "Done.", Some("msg_2")),
            [AgentEvent::message(ERROR), AgentEvent::message("Done.")]
        );
        assert_eq!(filter.end_turn(), []);
        assert_eq!(failures.end_turn(), None);

        // An MCP server that failed to start isn't more of the turn.
        let (mut filter, failures) = turn();
        assert_eq!(chunk(&mut filter, ERROR, None), []);
        let startup = json!({
            "sessionUpdate": "tool_call", "toolCallId": "mcp_startup.docs",
            "title": "mcp__docs__startup", "status": "failed",
        });
        let started = AgentEvent::ToolCallStarted(factory_module_api::agent::ToolCall::new(
            "mcp_startup.docs",
            "mcp__docs__startup",
            factory_module_api::agent::ToolKind::Other,
        ));
        assert!(matches!(
            filter.filter(&startup, vec![started]).as_slice(),
            [AgentEvent::McpServerStatus { .. }]
        ));
        assert_eq!(filter.end_turn(), []);
        assert!(failures.end_turn().is_some());
    }

    #[test]
    fn codex_acps_notes_end_a_turn_as_a_reply() {
        for note in [
            "Warning: Model metadata for `gpt-x` not found.\n\n",
            "Config warning: Ignored unknown key\n\nsandbox_mode_x in config.toml\n\n",
            "*Context compacted to fit the model's context window.*\n\n",
            "UserPromptSubmit hook blocked the prompt: not on main\n\n",
            "Stop hook stopped the turn.\n\n",
        ] {
            let (mut filter, failures) = turn();
            assert_eq!(
                chunk(&mut filter, note, None),
                [AgentEvent::message(note)],
                "{note}"
            );
            assert_eq!(filter.end_turn(), [], "{note}");
            assert_eq!(failures.end_turn(), None, "{note}");
        }
        assert!(!is_note("The stop hook blocked nothing."));
        assert!(!is_note("Warning signs: the model is overloaded."));
    }

    #[test]
    fn what_a_reopened_session_replays_is_never_held() {
        let failures = TurnFailures::default();
        let mut filter = SessionReports {
            startup: StartupReports::default(),
            results: Default::default(),
            failures: FailureReplies::new(failures.clone()),
        };
        assert_eq!(
            chunk(&mut filter, "Exited review mode.\n\n", None),
            [AgentEvent::message("Exited review mode.\n\n")]
        );
        assert_eq!(filter.end_turn(), []);
        failures.start_turn();
        assert_eq!(failures.end_turn(), None);
    }
}

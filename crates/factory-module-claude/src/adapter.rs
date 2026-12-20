//! What Claude does differently from the protocol, for the shared ACP client.

use factory_acp::{
    client::{AcpAdapter, ErrorContext, EventFilter, RpcError, SessionOpen, merge_json},
    instructions::{self, RepoInstructions},
    sandbox::claude::{self as sandbox, ClaudeSandbox},
    sign_in::claude as sign_in,
    tools,
};
use factory_module_api::agent::{
    AgentError, AgentEvent, McpServerState, PermissionRequest, SessionStartRequest,
};
use serde_json::{Map, Value, json};

/// `_meta` key the prompt response names the model that ran under.
pub(crate) const MODEL_META: &str = "_claude/model";

/// Claude's quirks.
pub(crate) struct ClaudeAdapter {
    sandbox: ClaudeSandbox,
    cost_is_estimate: bool,
    native: Option<crate::native::Environment>,
}

impl ClaudeAdapter {
    pub(crate) fn new(sandbox: ClaudeSandbox, cost_is_estimate: bool) -> Self {
        Self {
            sandbox,
            cost_is_estimate,
            native: None,
        }
    }

    pub(crate) fn with_native(mut self, native: Option<crate::native::Environment>) -> Self {
        self.native = native;
        self
    }
}

/// The Agent SDK options for every `session/new`, `session/load` and `session/resume`:
///
/// - `settingSources`: the repository's `project` and `local` settings, with their `CLAUDE.md`,
///   hooks, skills and commands ([`sandbox::PROJECT_SETTING_SOURCES`]), in a session that
///   includes them, and none in one that doesn't. Never `user`: the config folder is Bruk's, so
///   the user's `~/.claude` stays out either way;
/// - `strictMcpConfig: true`: only the session's own MCP servers, never the repository's
///   `.mcp.json`;
/// - `settings.autoMemoryEnabled: false`: no memory notes shared by every session in a repository;
/// - and the sandbox mode's command sandbox, the tools the mode and the session's tool lists deny,
///   the repository's allow rules as ask rules, none of the repository's hooks in a read-only
///   session (`disableAllHooks`), and `allowDangerouslySkipPermissions: false`
///   ([`ClaudeSandbox::session_meta`]).
pub(crate) fn session_options(sandbox: &ClaudeSandbox, request: &SessionStartRequest) -> Value {
    let sources: &[&str] = if request.include_repo_instructions {
        sandbox::PROJECT_SETTING_SOURCES
    } else {
        &[]
    };
    let mut meta = json!({
        "claudeCode": {
            "options": {
                "settingSources": sources,
                "strictMcpConfig": true,
                "settings": { "autoMemoryEnabled": false },
            }
        }
    });
    merge_json(&mut meta, Value::Object(sandbox.session_meta(request)));
    meta
}

impl AcpAdapter for ClaudeAdapter {
    fn label(&self) -> &str {
        "Claude"
    }

    fn session_meta(&self, open: &SessionOpen<'_>) -> Map<String, Value> {
        let mut options = session_options(&self.sandbox, open.request);
        if let Some(native) = &self.native {
            native.pin_options(&mut options);
        }
        match options {
            Value::Object(meta) => meta,
            _ => Map::new(),
        }
    }

    // The repository's `project` settings bring its `CLAUDE.md`, and a session that leaves them
    // out has no `settingSources` (`session_options`).
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::loaded_when_included(instructions::CLAUDE_FILES)
    }

    // Sessions start in `auto` unless the config folder's settings say otherwise, so the mode is
    // always set: `default` or `acceptEdits`, never `plan`, `auto` or `bypassPermissions`, and
    // `default` when the tool lists keep Claude from some commands or the repository's settings
    // add working folders.
    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(self.sandbox.mode_for(request).to_owned())
    }

    // The host checks the session's tool lists against the tool's name.
    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        tools::claude::name_tool(raw, self.sandbox.refine_permission(request))
    }

    fn refine_mcp_approval(&self, raw: &Value, request: &mut PermissionRequest) {
        // An MCP target may itself be called `host`. Explicit MCP identity wins
        // over the inferred SandboxNetworkAccess request in that case.
        if let Some(name) = tools::claude::tool_name(raw)
            && factory_module_api::agent::is_mcp_tool(name)
        {
            request.network_host = None;
            request.tool_name = Some(name.to_owned());
            request.mcp_arguments = request.raw_input.clone();
        }
    }

    // The tool lists are in Claude's settings (`session_options`), and the rest is refused by name.
    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        tools::claude::gaps(&request.tool_policy).warning(self.label())
    }

    // The repository's hooks may approve tool calls or run commands outside the sandbox in a
    // session that isn't read-only, and its skills and commands may allow tools while they run,
    // which nothing undoes.
    fn repository_settings_warnings(&self, request: &SessionStartRequest) -> Vec<String> {
        sandbox::repository_settings_warning(request)
            .into_iter()
            .collect()
    }

    fn event_filter(&self, request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        let servers = request
            .mcp_servers
            .iter()
            .map(|server| server.name.clone())
            .collect();
        Some(Box::new(McpStatus { servers }))
    }

    fn cost_is_estimate(&self) -> bool {
        self.cost_is_estimate
    }

    fn usage_model(&self, response_meta: Option<&Map<String, Value>>) -> Option<String> {
        response_meta?
            .get(MODEL_META)
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
            .map(str::to_owned)
    }

    // Claude's `-32000` for a session it won't start for its organisation isn't a sign-out, and its
    // cloud credentials failing (`-32603`) is.
    fn classify_error(&self, error: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
        sign_in::classify_error(error, context)
    }
}

/// Claude's reports about the session's MCP servers. `claude-agent-acp` 0.114.0 connects them in
/// the background after it answers `session/new`, and reports only those that failed or need
/// signing in, on the first turn that starts once it knows. With `session.notices`, Bruk's
/// ACP client handles `MCP server "x" needs authentication`, `MCP server "x" failed to start`
/// and grouped failures naming the servers in the description.
///
/// Without notices, Claude sends a quoted `agent_message_chunk` with
/// `_meta.claudeCode.kind: "mcpServerStatus"`. Use its `server` or `servers` and `status`
/// to report the result and keep the chunk out of the reply.
///
/// A server reported `connected` is ready, which clears the last error Bruk shows for it. Claude
/// doesn't report those today; this takes them as they come, should it start to, in `_meta` or as
/// a notice titled `MCP server "x" connected`.
struct McpStatus {
    servers: Vec<String>,
}

const MCP_STATUS_KIND: &str = "mcpServerStatus";

/// The status Claude gives a server that started.
const CONNECTED: &str = "connected";

fn claude_meta(value: &Value) -> Option<&Map<String, Value>> {
    value
        .get("_meta")
        .and_then(|meta| meta.get("claudeCode"))
        .and_then(Value::as_object)
}

fn text_field<'a>(fields: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| fields.get(*key).and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
}

fn ready(server: &str) -> AgentEvent {
    AgentEvent::McpServerStatus {
        server_name: server.to_owned(),
        state: McpServerState::Ready,
        message: None,
    }
}

impl McpStatus {
    /// A session server by the name Claude gave it.
    fn server(&self, name: &str) -> Option<&String> {
        self.servers.iter().find(|server| *server == name)
    }

    /// The session's servers `meta` names (`server`, `serverName`, `name` or `servers`).
    fn named(&self, meta: &Map<String, Value>) -> Vec<String> {
        let mut names: Vec<&str> = meta
            .get("servers")
            .and_then(Value::as_array)
            .map(|servers| servers.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        names.extend(text_field(meta, &["serverName", "server", "name"]));
        names
            .into_iter()
            .filter_map(|name| self.server(name))
            .cloned()
            .collect()
    }

    fn status(&self, update: &Value) -> Option<Vec<AgentEvent>> {
        match update.get("sessionUpdate").and_then(Value::as_str)? {
            "notice" => self.notice_status(update),
            "agent_message_chunk" => self.chunk_status(update),
            _ => None,
        }
    }

    /// The servers a notice reports `connected`, as ready. Failures are left to the client.
    fn notice_status(&self, update: &Value) -> Option<Vec<AgentEvent>> {
        let meta = claude_meta(update)
            .filter(|meta| meta.get("kind").and_then(Value::as_str) == Some(MCP_STATUS_KIND));
        let servers = match meta {
            Some(meta) => {
                let status = text_field(meta, &["status", "state"])?;
                if !status.eq_ignore_ascii_case(CONNECTED) {
                    return None;
                }
                self.named(meta)
            }
            None => {
                let title = update.get("title").and_then(Value::as_str)?.trim();
                let name = title
                    .strip_prefix("MCP server \"")?
                    .strip_suffix("\" connected")?;
                vec![self.server(name)?.clone()]
            }
        };
        (!servers.is_empty()).then(|| servers.iter().map(|server| ready(server)).collect())
    }

    /// A report in the reply: the servers' status instead of the message.
    fn chunk_status(&self, update: &Value) -> Option<Vec<AgentEvent>> {
        let content = update.get("content");
        let meta = claude_meta(update).or_else(|| content.and_then(claude_meta))?;
        if meta.get("kind").and_then(Value::as_str) != Some(MCP_STATUS_KIND) {
            return None;
        }
        let text = content
            .and_then(|content| content.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .trim_start_matches('>')
            .trim()
            .to_owned();
        let lower = text.to_lowercase();
        let mut servers = self.named(meta);
        if servers.is_empty()
            && let Some(server) = self
                .servers
                .iter()
                .find(|server| lower.contains(&server.to_lowercase()))
        {
            servers.push(server.clone());
        }
        let state = text_field(meta, &["status", "state"]).map(str::to_lowercase);
        if state.as_deref() == Some(CONNECTED) {
            return Some(servers.iter().map(|server| ready(server)).collect());
        }
        let failed = match state.as_deref() {
            Some(state) => {
                state == "needs-auth" || state.contains("fail") || state.contains("error")
            }
            None => lower.contains("fail") || lower.contains("error"),
        };
        let message = (!text.is_empty()).then(|| text.clone());
        Some(match servers.as_slice() {
            [_, ..] if failed => servers
                .iter()
                .map(|server| AgentEvent::McpServerStatus {
                    server_name: server.clone(),
                    state: McpServerState::Failed,
                    message: message.clone(),
                })
                .collect(),
            // A server that's fine, or one the session didn't ask for: nothing to act on.
            _ if !failed => Vec::new(),
            _ => message.map(AgentEvent::warning).into_iter().collect(),
        })
    }
}

impl EventFilter for McpStatus {
    fn mcp_tool_server(&self, update: &Value) -> Option<String> {
        let meta = claude_meta(update)?;
        if let Some(name) = meta.get("mcpServer").and_then(|s| s["name"].as_str()) {
            return Some(name.to_owned());
        }
        let tool = meta.get("toolName")?.as_str()?;
        factory_module_api::agent::mcp_tool_server(tool, self.servers.iter().map(String::as_str))
            .map(str::to_owned)
    }

    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        match self.status(update) {
            Some(status) => events
                .into_iter()
                .filter(|event| {
                    !matches!(
                        event,
                        AgentEvent::MessageChunk { .. } | AgentEvent::Warning { .. }
                    )
                })
                .chain(status)
                .collect(),
            None => events,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter() -> McpStatus {
        McpStatus {
            servers: vec!["linear".into(), "playwright".into()],
        }
    }

    fn notice(title: &str, meta: Option<Value>) -> Value {
        let mut update = json!({ "sessionUpdate": "notice", "severity": "info", "title": title });
        if let Some(meta) = meta {
            update["_meta"] = meta;
        }
        update
    }

    fn chunk(text: &str, meta: Value) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
            "_meta": meta,
        })
    }

    #[test]
    fn legacy_failures_become_the_server_status() {
        let update = chunk(
            "> MCP server \"linear\" failed to start",
            json!({ "claudeCode": { "kind": "mcpServerStatus" } }),
        );
        let events = filter().filter(
            &update,
            vec![AgentEvent::message(
                "> MCP server \"linear\" failed to start",
            )],
        );
        assert_eq!(
            events,
            [AgentEvent::McpServerStatus {
                server_name: "linear".into(),
                state: McpServerState::Failed,
                message: Some("MCP server \"linear\" failed to start".into()),
            }]
        );

        // The server named in the meta wins.
        let named = chunk(
            "Status changed",
            json!({ "claudeCode": { "kind": "mcpServerStatus", "serverName": "playwright", "status": "failed" } }),
        );
        assert!(matches!(
            &filter().filter(&named, vec![AgentEvent::message("Status changed")])[..],
            [AgentEvent::McpServerStatus { server_name, .. }] if server_name == "playwright"
        ));
        // Servers that failed together come in one report.
        let both = chunk(
            "2 MCP servers failed to start",
            json!({ "claudeCode": { "kind": "mcpServerStatus", "servers": ["linear", "playwright"], "status": "failed" } }),
        );
        let failed: Vec<String> = filter()
            .filter(&both, vec![AgentEvent::message("x")])
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::McpServerStatus {
                    server_name,
                    state: McpServerState::Failed,
                    ..
                } => Some(server_name),
                _ => None,
            })
            .collect();
        assert_eq!(failed, ["linear", "playwright"]);
    }

    #[test]
    fn legacy_needs_auth_is_a_server_failure() {
        let text = "MCP server \"linear\" needs authentication";
        let update = chunk(
            text,
            json!({ "claudeCode": { "kind": "mcpServerStatus", "server": "linear", "status": "needs-auth" } }),
        );
        assert_eq!(
            filter().filter(&update, vec![AgentEvent::message(text)]),
            [AgentEvent::McpServerStatus {
                server_name: "linear".into(),
                state: McpServerState::Failed,
                message: Some(text.into()),
            }]
        );
    }

    #[test]
    fn connected_servers_are_ready() {
        // In the reply, from an older adapter.
        let legacy = chunk(
            "MCP server \"linear\" connected",
            json!({ "claudeCode": { "kind": "mcpServerStatus", "status": "connected" } }),
        );
        assert_eq!(
            filter().filter(&legacy, vec![AgentEvent::message("x")]),
            [ready("linear")]
        );

        // As a notice, with the status in its meta or in its title.
        let with_meta = notice(
            "MCP servers connected",
            Some(
                json!({ "claudeCode": { "kind": "mcpServerStatus", "servers": ["linear", "playwright", "other"], "status": "connected" } }),
            ),
        );
        assert_eq!(
            filter().filter(
                &with_meta,
                vec![AgentEvent::warning("MCP servers connected")]
            ),
            [ready("linear"), ready("playwright")]
        );
        let titled = notice("MCP server \"playwright\" connected", None);
        assert_eq!(
            filter().filter(&titled, vec![AgentEvent::warning("x")]),
            [ready("playwright")]
        );

        // Other notices stay as the client made them: a failure is its status already.
        let failed = notice("MCP server \"linear\" failed to start", None);
        let status = vec![AgentEvent::McpServerStatus {
            server_name: "linear".into(),
            state: McpServerState::Failed,
            message: None,
        }];
        assert_eq!(filter().filter(&failed, status.clone()), status);
        let unknown = notice("MCP server \"other\" connected", None);
        assert_eq!(
            filter().filter(&unknown, vec![AgentEvent::warning("x")]),
            [AgentEvent::warning("x")]
        );
        let disconnected = notice("MCP server \"linear\" disconnected", None);
        assert_eq!(
            filter().filter(&disconnected, vec![AgentEvent::warning("x")]),
            [AgentEvent::warning("x")]
        );
    }

    #[test]
    fn other_chunks_are_left_alone() {
        let reply = chunk("Hello", json!({}));
        let events = vec![AgentEvent::message("Hello")];
        assert_eq!(filter().filter(&reply, events.clone()), events);
        let unknown_server = chunk(
            "MCP server \"other\" failed to start",
            json!({ "claudeCode": { "kind": "mcpServerStatus" } }),
        );
        assert_eq!(
            filter().filter(&unknown_server, vec![AgentEvent::message("x")]),
            [AgentEvent::warning("MCP server \"other\" failed to start")]
        );
    }

    #[test]
    fn the_model_comes_from_the_prompt_response() {
        let adapter = ClaudeAdapter::new(ClaudeSandbox::new(true), true);
        let meta = json!({ "_claude/model": "claude-haiku-5-5" });
        assert_eq!(
            adapter.usage_model(meta.as_object()).as_deref(),
            Some("claude-haiku-5-5")
        );
        assert_eq!(adapter.usage_model(None), None);
    }
}

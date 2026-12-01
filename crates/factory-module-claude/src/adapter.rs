//! What Claude does differently from the protocol, for the shared ACP client.

use factory_acp::{
    client::{AcpAdapter, EventFilter, SessionOpen, merge_json},
    instructions::{self, RepoInstructions},
    sandbox::claude::ClaudeSandbox,
    tools,
};
use factory_module_api::agent::{
    AgentEvent, McpServerState, PermissionRequest, SessionStartRequest,
};
use serde_json::{Map, Value, json};

/// `_meta` key the prompt response names the model that ran under.
pub(crate) const MODEL_META: &str = "_claude/model";

/// Claude's quirks.
pub(crate) struct ClaudeAdapter {
    sandbox: ClaudeSandbox,
    cost_is_estimate: bool,
}

impl ClaudeAdapter {
    pub(crate) fn new(sandbox: ClaudeSandbox, cost_is_estimate: bool) -> Self {
        Self {
            sandbox,
            cost_is_estimate,
        }
    }
}

/// The Agent SDK options for every `session/new`, `session/load` and `session/resume`:
///
/// - `settingSources: []`: no settings file, `CLAUDE.md`, hook, skill, command or MCP server
///   from the user's config folder or the repository (whose hooks and `.mcp.json` servers would
///   otherwise run without asking);
/// - `strictMcpConfig: true`: only the session's own MCP servers;
/// - `settings.autoMemoryEnabled: false`: no memory notes shared by every session in a repository;
/// - and the sandbox mode's command sandbox, the tools the mode and the session's tool lists deny,
///   and `allowDangerouslySkipPermissions: false` ([`ClaudeSandbox::session_meta`]).
pub(crate) fn session_options(sandbox: &ClaudeSandbox, request: &SessionStartRequest) -> Value {
    let mut meta = json!({
        "claudeCode": {
            "options": {
                "settingSources": [],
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
        match session_options(&self.sandbox, open.request) {
            Value::Object(meta) => meta,
            _ => Map::new(),
        }
    }

    // `settingSources: []` keeps Claude from loading the repository's `CLAUDE.md`, so Bruk reads it.
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::read(instructions::CLAUDE_FILES)
    }

    // Sessions start in `auto` unless the config folder's settings say otherwise, so the mode is
    // always set: `default` or `acceptEdits`, never `plan`, `auto` or `bypassPermissions`.
    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(self.sandbox.session_mode(request.sandbox_mode).to_owned())
    }

    // The host checks the session's tool lists against the tool's name.
    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        tools::claude::name_tool(raw, self.sandbox.refine_permission(request))
    }

    // The tool lists are in Claude's settings (`session_options`), and the rest is refused by name.
    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        tools::claude::gaps(&request.tool_policy).warning(self.label())
    }

    fn event_filter(&self, request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        let servers = request
            .mcp_servers
            .iter()
            .map(|server| server.name.clone())
            .collect();
        Some(Box::new(LegacyMcpStatus { servers }))
    }

    fn cost_is_estimate(&self) -> bool {
        self.cost_is_estimate
    }

    // Its `usage_update` carries the session's running cost. Claude sends it before the answer at
    // the end of a turn, but a turn it answers at once when cancelled (one waiting for background
    // subagents) gets its cost after the answer.
    fn reports_cost(&self) -> bool {
        true
    }

    fn usage_model(&self, response_meta: Option<&Map<String, Value>>) -> Option<String> {
        response_meta?
            .get(MODEL_META)
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
            .map(str::to_owned)
    }
}

/// Claude tells a client that doesn't take `session.notices` that an MCP server failed in the
/// reply itself: a quoted `agent_message_chunk` with `_meta.claudeCode.kind: "mcpServerStatus"`.
/// Bruk asks for notices, which the client turns into server statuses itself, but older adapters
/// may still send the message. It becomes the server's status instead of part of the reply.
struct LegacyMcpStatus {
    servers: Vec<String>,
}

const LEGACY_STATUS_KIND: &str = "mcpServerStatus";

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

impl LegacyMcpStatus {
    fn status(&self, update: &Value) -> Option<Vec<AgentEvent>> {
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
            return None;
        }
        let content = update.get("content");
        let meta = claude_meta(update).or_else(|| content.and_then(claude_meta))?;
        if meta.get("kind").and_then(Value::as_str) != Some(LEGACY_STATUS_KIND) {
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
        let named = text_field(meta, &["serverName", "server", "name"]);
        let server = self
            .servers
            .iter()
            .find(|server| Some(server.as_str()) == named)
            .or_else(|| {
                self.servers
                    .iter()
                    .find(|server| lower.contains(&server.to_lowercase()))
            });
        let state = text_field(meta, &["status", "state"]).map(str::to_lowercase);
        let failed = match state.as_deref() {
            Some(state) => state.contains("fail") || state.contains("error"),
            None => lower.contains("fail") || lower.contains("error"),
        };
        let message = (!text.is_empty()).then(|| text.clone());
        Some(match server {
            Some(server) if failed => vec![AgentEvent::McpServerStatus {
                server_name: server.clone(),
                state: McpServerState::Failed,
                message,
            }],
            // A server that started, or one the session didn't ask for: nothing to act on.
            _ if !failed => Vec::new(),
            _ => message.map(AgentEvent::warning).into_iter().collect(),
        })
    }
}

impl EventFilter for LegacyMcpStatus {
    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        match self.status(update) {
            Some(status) => events
                .into_iter()
                .filter(|event| !matches!(event, AgentEvent::MessageChunk { .. }))
                .chain(status)
                .collect(),
            None => events,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter() -> LegacyMcpStatus {
        LegacyMcpStatus {
            servers: vec!["linear".into(), "playwright".into()],
        }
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

        // The server named in the meta wins, and a server that's fine is dropped quietly.
        let named = chunk(
            "Status changed",
            json!({ "claudeCode": { "kind": "mcpServerStatus", "serverName": "playwright", "status": "failed" } }),
        );
        assert!(matches!(
            &filter().filter(&named, vec![AgentEvent::message("Status changed")])[..],
            [AgentEvent::McpServerStatus { server_name, .. }] if server_name == "playwright"
        ));
        let ready = chunk(
            "MCP server \"linear\" connected",
            json!({ "claudeCode": { "kind": "mcpServerStatus", "status": "connected" } }),
        );
        assert!(
            filter()
                .filter(&ready, vec![AgentEvent::message("x")])
                .is_empty()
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

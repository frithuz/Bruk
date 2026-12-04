use std::collections::HashMap;

use factory_acp::{
    client::{AcpAdapter, ErrorContext, EventFilter, InputTokens, RpcError},
    install::AgentLaunch,
    instructions::{CODEX_FILES, RepoInstructions},
    sandbox::codex,
    sign_in::codex as login,
    tools,
};
use factory_module_api::agent::{
    AgentError, AgentEvent, AuthEvent, McpServerState, PermissionRequest, SessionConfigOption,
    SessionStartRequest,
};
use serde_json::{Map, Value, json};

/// The connection owns the adapter, keeping this installation and its Node runtime leased
/// until the process is finished.
pub(crate) struct CodexAdapter {
    pub(crate) _launch: AgentLaunch,
}

impl AcpAdapter for CodexAdapter {
    fn label(&self) -> &str {
        "Codex"
    }

    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::read(CODEX_FILES)
    }

    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(codex::session_mode(request.sandbox_mode).to_owned())
    }

    fn refine_config_option(&self, option: &mut SessionConfigOption) {
        if option.id == "mode" || option.category.as_deref() == Some("mode") {
            option.choices.retain(|choice| {
                matches!(
                    choice.value.as_str(),
                    codex::MODE_READ_ONLY | codex::MODE_WORKSPACE_WRITE | codex::MODE_FULL_ACCESS
                )
            });
        }
    }

    // Commands escape its sandbox. An MCP tool approval is an MCP call instead: it names its server
    // and, when it can tell, its tool, so the host checks it against the session's servers and
    // tool lists, and allows calls to Bruk's own.
    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        codex::refine_permission(raw, request)
    }

    // Bruk's own MCP server goes in `CODEX_CONFIG` (see `home`), where it can be told not to ask.
    fn bruk_mcp_server_over_acp(&self) -> bool {
        false
    }

    // Codex names only its MCP tools, and runs commands in its sandbox (and in workspace-write
    // steps edits files in the workspace) without asking. In full access it asks about nothing.
    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        tools::gaps_by_kind(
            &request.tool_policy,
            tools::codex_asks_first(request.sandbox_mode),
            &tools::mcp_servers_used_unasked(request),
        )
        .warning(self.label())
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

    fn classify_error(&self, err: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
        login::classify_error(err, context)
    }

    fn sign_in_output_events(&self, method: &str, line: &str, _: bool) -> Vec<AuthEvent> {
        login::sign_in_output_events(method, line)
    }

    fn event_filter(&self, _: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        Some(Box::<StartupReports>::default())
    }
}

/// Codex reports a failed MCP startup as a synthetic tool call. Remember the id
/// so a later update without a title stays out of the transcript as well.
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

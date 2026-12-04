use std::{collections::HashMap, path::PathBuf};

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
    /// The private home and the user's login file it linked when Codex started, when its login
    /// was the user's own: a sign-out codex-acp reports then is that login found dead.
    pub(crate) linked: Option<(PathBuf, PathBuf)>,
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
    // The warning names only the rules the lists write, not the tools an allow list leaves out.
    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        tools::codex_gaps(request).warning(self.label())
    }

    // The repository's rules can approve commands outside the sandbox, which nothing undoes:
    // `codex-acp` trusts every session's folders itself, so they load in read-only sessions and
    // those that leave the repository out as well (BRUK-156).
    fn repository_settings_warning(&self, request: &SessionStartRequest) -> Option<String> {
        crate::home::repository_rules_warning(request)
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
        Some(Box::<StartupReports>::default())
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

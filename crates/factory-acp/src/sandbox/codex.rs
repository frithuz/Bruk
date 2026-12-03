//! Codex (`codex-acp`).
//!
//! - New sessions start in `agent` ("Auto review"), where a reviewer model approves actions,
//!   writes outside the workspace included, without asking. Bruk never uses it: the adapter starts
//!   sessions in `read-only` ([`INITIAL_MODE_ENV`]), and the client sets the step's mode after every
//!   open, because a reopened session comes back in its starting mode.
//! - In `read-only` and `workspace-write` the sandbox stops what isn't allowed, and the model asks
//!   to escalate: an `execute` request that, approved, runs the command with no sandbox at all,
//!   not merely with the access it lacked. Every Codex `execute` request is one, so they all get
//!   [`escapes_sandbox`](PermissionRequest::escapes_sandbox) ([`refine_permission`]).
//! - Approving an edit in `read-only` writes the file; the host refuses every edit in a read-only
//!   step.
//! - It asks before calling an MCP tool too, in `read-only` and `workspace-write`, as an `execute`
//!   request with `_meta.is_mcp_tool_approval` (or, from the real model, as an MCP elicitation
//!   whose input names `serverName`). [`refine_permission`] names the server
//!   ([`PermissionRequest::mcp_server`]); a call to Bruk's own server isn't a sandbox escape, and
//!   the host allows it (BRUK-110).
//! - Refusing (`cancel`, its only refuse option) ends the whole turn as cancelled. The module
//!   declares `refusal_cancels_turn`, so the host prompts the agent to carry on without it.
//! - Its own subagents (agent roles and the `collaboration` tools) are off in every session, so
//!   its agent hands work only to the subagents Bruk runs (BRUK-111): see [`session_config`].

use factory_module_api::agent::{
    BRUK_MCP_SERVER, PermissionRequest, SandboxMode, SessionStartRequest, ToolKind,
};
use serde_json::{Map, Value, json};

use crate::bruk_mcp;

/// `read-only`: the sandbox blocks every write; edits and escalations ask first.
pub const MODE_READ_ONLY: &str = "read-only";
/// `workspace-write` ("Workspace access"): edits and shell writes in the workspace, `/tmp` and
/// `$TMPDIR` don't ask; anything else asks to escalate.
pub const MODE_WORKSPACE_WRITE: &str = "workspace-write";
/// `agent-full-access` ("Full access"): nothing asks, nothing is sandboxed.
pub const MODE_FULL_ACCESS: &str = "agent-full-access";
/// `agent` ("Auto review"), where Codex's reviewer model approves actions. Never used.
pub const MODE_AUTO_REVIEW: &str = "agent";

/// The variable that sets the mode new and reopened sessions start in, and the value Bruk gives
/// it, so a session is never in [`MODE_AUTO_REVIEW`] before its mode is set.
pub const INITIAL_MODE_ENV: (&str, &str) = ("INITIAL_AGENT_MODE", MODE_READ_ONLY);

/// The Codex mode for `mode`.
pub fn session_mode(mode: SandboxMode) -> &'static str {
    match mode {
        SandboxMode::ReadOnly => MODE_READ_ONLY,
        SandboxMode::WorkspaceWrite => MODE_WORKSPACE_WRITE,
        SandboxMode::FullAccess => MODE_FULL_ACCESS,
    }
}

/// What a session's adapter process takes in its `CODEX_CONFIG` for the session itself, on top of
/// the module's own configuration:
///
/// - `agents.enabled = false`, which turns Codex's own subagents off: its `collaboration` tools
///   (`spawn_agent`, `wait_agent`, `send_message`, `followup_task`, `interrupt_agent`,
///   `list_agents`) and the "team of agents" instructions go. `features.multi_agent = false`
///   isn't enough, and the setting doesn't apply while `features.multi_agent_v2` is on, which Bruk
///   leaves off (BRUK-109);
/// - Bruk's own MCP server in `mcp_servers`, when the session has it
///   ([`bruk_mcp::codex_mcp_servers`]).
pub fn session_config(request: &SessionStartRequest) -> Map<String, Value> {
    let mut config = Map::new();
    config.insert("agents".to_owned(), json!({ "enabled": false }));
    if let Some(servers) = bruk_mcp::codex_mcp_servers(request) {
        config.insert("mcp_servers".to_owned(), servers);
    }
    config
}

/// The title of the MCP elicitation Codex asks with before calling an MCP tool, from a real model.
pub const MCP_APPROVAL_TITLE: &str = "MCP tool call approval";

/// The MCP server a Codex permission request asks to call a tool of, if it is one: a request with
/// `_meta.is_mcp_tool_approval` (on the tool call or the request), naming the server in the
/// call's input as `server` (`{server, tool, arguments}`, from the tool call announced before it)
/// or `serverName`, or the MCP elicitation ([`MCP_APPROVAL_TITLE`]) with `serverName` in its
/// input. `raw` is the `session/request_permission` params.
pub fn mcp_server(raw: &Value, request: &PermissionRequest) -> Option<String> {
    let approval = [
        "/toolCall/_meta/is_mcp_tool_approval",
        "/_meta/is_mcp_tool_approval",
    ]
    .iter()
    .any(|pointer| raw.pointer(pointer) == Some(&Value::Bool(true)));
    let input = request.raw_input.as_ref()?;
    let named = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    if approval {
        named("server").or_else(|| named("serverName"))
    } else if request.title == MCP_APPROVAL_TITLE {
        named("serverName")
    } else {
        None
    }
}

/// Fits a Codex permission request to the host's policy, for
/// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission). `raw` is the
/// `session/request_permission` params.
///
/// - A request to call an MCP tool names its server ([`mcp_server`]).
/// - Every other command request escapes the sandbox: Codex only asks about a command to run it
///   outside its sandbox. So does an MCP call's `execute` request, unless it's for Bruk's own
///   server, which the host allows rather than treat as one.
pub fn refine_permission(raw: &Value, request: PermissionRequest) -> PermissionRequest {
    let server = mcp_server(raw, &request);
    let bruk = server.as_deref() == Some(BRUK_MCP_SERVER);
    let request = match server {
        Some(server) => request.with_mcp_server(server),
        None => request,
    };
    if request.kind == ToolKind::Execute && !bruk {
        request.with_escapes_sandbox(true)
    } else {
        request
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_bruk_mode_has_its_own_codex_mode_and_none_is_auto_review() {
        let modes = [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ]
        .map(session_mode);
        assert_eq!(modes, ["read-only", "workspace-write", "agent-full-access"]);
        assert!(!modes.contains(&MODE_AUTO_REVIEW));
        assert_eq!(INITIAL_MODE_ENV, ("INITIAL_AGENT_MODE", "read-only"));
    }

    #[test]
    fn every_session_turns_codexs_own_subagents_off_and_gets_bruks_server_when_it_has_it() {
        use factory_module_api::{
            agent::{McpServerConfig, McpServerTransport},
            services::SessionEnvToken,
        };

        let request =
            SessionStartRequest::new("/w", SandboxMode::WorkspaceWrite, SessionEnvToken::new("t"));
        assert_eq!(
            Value::Object(session_config(&request)),
            json!({ "agents": { "enabled": false } })
        );
        let with_server = request.with_bruk_mcp_server(McpServerConfig::new(
            BRUK_MCP_SERVER,
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec!["/tmp/b/1.sock".into()],
                env: Default::default(),
            },
        ));
        let config = session_config(&with_server);
        assert_eq!(config["agents"], json!({ "enabled": false }));
        assert_eq!(config["mcp_servers"]["bruk"]["command"], "/bin/bruk");
        assert!(!config.contains_key("features"));
    }

    #[test]
    fn commands_are_escalations() {
        let raw = json!({});
        let command = PermissionRequest::new("t1", "curl example.com", ToolKind::Execute);
        assert!(refine_permission(&raw, command).escapes_sandbox);
        let edit = PermissionRequest::new("t2", "Edit a.rs", ToolKind::Edit);
        assert!(!refine_permission(&raw, edit).escapes_sandbox);
    }

    #[test]
    fn mcp_tool_approvals_name_their_server_and_bruks_own_isnt_an_escape() {
        // The call announced before the request carries the server; the request only the flag.
        let approval = json!({ "toolCall": { "toolCallId": "c1", "kind": "execute",
            "_meta": { "is_mcp_tool_approval": true } } });
        let call = |server: &str| {
            PermissionRequest::new("c1", format!("mcp.{server}.wait"), ToolKind::Execute)
                .with_raw_input(json!({ "server": server, "tool": "wait", "arguments": {} }))
        };
        let bruk = refine_permission(&approval, call("bruk"));
        assert_eq!(bruk.mcp_server.as_deref(), Some("bruk"));
        assert!(!bruk.escapes_sandbox);
        let linear = refine_permission(&approval, call("linear"));
        assert_eq!(linear.mcp_server.as_deref(), Some("linear"));
        assert!(linear.escapes_sandbox);

        // The real model's elicitation.
        let elicitation = PermissionRequest::new("e1", MCP_APPROVAL_TITLE, ToolKind::Execute)
            .with_raw_input(json!({ "serverName": "bruk", "description": "wait" }));
        let refined = refine_permission(&json!({}), elicitation);
        assert_eq!(refined.mcp_server.as_deref(), Some("bruk"));
        assert!(!refined.escapes_sandbox);

        // A command whose input happens to name a server is still a command.
        let command = PermissionRequest::new("x", "Run ssh", ToolKind::Execute)
            .with_raw_input(json!({ "command": "ssh", "server": "bruk" }));
        let refined = refine_permission(&json!({}), command);
        assert_eq!(refined.mcp_server, None);
        assert!(refined.escapes_sandbox);
    }
}

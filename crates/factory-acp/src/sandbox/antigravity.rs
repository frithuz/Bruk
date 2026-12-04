//! Antigravity (`antigravity-acp`).
//!
//! Its modes are `default` (edits and commands ask first), `auto_edit` (edits don't) and `yolo`
//! (nothing does). It has no read-only mode and no command sandbox, and not every write asks first
//! (after a refused `create_file`, it wrote the file with `edit_file`, which didn't ask). So its
//! module leaves `enforces_read_only` off, and the host checks the workspace after each read-only
//! turn, puts back what changed and fails the step.
//!
//! Workspace-write sessions run in `default` rather than `auto_edit`: the host allows edits inside
//! the working directory and refuses the rest, which it can only do for edits that ask first.
//!
//! With no command sandbox, every command it asks to run would run with the user's full access,
//! so each one counts as escaping the sandbox ([`refine_permission`]), as Claude's do on a machine
//! where its sandbox doesn't work. In a workspace-write step the project's sandbox-escape policy
//! decides them (BRUK-89): refused under the default, asked about when the project says so
//! (BRUK-93). The settings page says so.
//!
//! It asks before every MCP tool call in `default`, and nothing turns that off for one server. The
//! request carries the server in `_meta.mcp.server` and the tool in `_meta.mcp.tool`, which
//! [`refine_permission`] passes on ([`PermissionRequest::mcp_server`], and
//! [`PermissionRequest::tool_name`] as `mcp__<server>__<tool>`), so the host checks the call
//! against the tool lists' rules about that tool (BRUK-121) and allows calls to Bruk's own server
//! (BRUK-110).
//!
//! Its own subagents and workflows are off in every session ([`DISABLED_TOOLS`]), so its agent
//! hands work only to the subagents Bruk runs (BRUK-111).

use factory_module_api::agent::{
    PermissionRequest, SandboxMode, SessionStartRequest, ToolKind, mcp_tool_name,
};
use serde_json::{Map, Value, json};

use crate::{bruk_mcp, client::merge_json};

/// The tools every session turns off (`_meta.antigravity.disabledTools`): `invoke_subagent`,
/// which takes `define_subagent`, `manage_subagents` and `send_message` with it (and its old
/// alias `start_subagent`, with the built-in browser subagent), and `run_workflow` (BRUK-109).
pub const DISABLED_TOOLS: &[&str] = &["invoke_subagent", "run_workflow"];

/// `_meta` for a session's every open (`session/new`, `session/load` and `session/resume`): its
/// own subagents off ([`DISABLED_TOOLS`]), and Bruk's own MCP server's tools loaded at once when
/// it has the server ([`bruk_mcp::antigravity_meta`]). The server keeps the filter with the
/// session, and leaving it out on a reopen keeps the stored one, but Bruk sends it every time.
pub fn session_meta(request: &SessionStartRequest) -> Map<String, Value> {
    let mut meta = Value::Object(bruk_mcp::antigravity_meta(request));
    merge_json(
        &mut meta,
        json!({ "antigravity": { "disabledTools": DISABLED_TOOLS } }),
    );
    match meta {
        Value::Object(meta) => meta,
        _ => Map::new(),
    }
}

/// `default`: edits and commands ask first.
pub const MODE_DEFAULT: &str = "default";
/// `auto_edit`: edits don't ask, wherever they are. Not used.
pub const MODE_AUTO_EDIT: &str = "auto_edit";
/// `yolo`: nothing asks.
pub const MODE_YOLO: &str = "yolo";

/// The Antigravity mode for `mode`.
pub fn session_mode(mode: SandboxMode) -> &'static str {
    match mode {
        SandboxMode::ReadOnly | SandboxMode::WorkspaceWrite => MODE_DEFAULT,
        SandboxMode::FullAccess => MODE_YOLO,
    }
}

/// `_meta.mcp.<field>` of an Antigravity permission request, on the tool call or the request.
fn mcp_field(raw: &Value, field: &str) -> Option<String> {
    ["/toolCall/_meta/mcp", "/_meta/mcp"]
        .iter()
        .find_map(|pointer| raw.pointer(pointer)?.get(field)?.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The MCP server an Antigravity permission request asks to call a tool of: `_meta.mcp.server`,
/// on the tool call or the request. `raw` is the `session/request_permission` params.
pub fn mcp_server(raw: &Value) -> Option<String> {
    mcp_field(raw, "server")
}

/// The MCP tool an Antigravity permission request asks to call, as Claude would name it
/// (`mcp__<server>__<tool>`): `_meta.mcp.tool` of the server [`mcp_server`] names.
pub fn mcp_tool(raw: &Value) -> Option<String> {
    let server = mcp_server(raw)?;
    mcp_field(raw, "tool").map(|tool| mcp_tool_name(&server, &tool))
}

/// Fits an Antigravity permission request to the host's policy, for
/// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission): names the MCP
/// server and tool of a tool call ([`mcp_server`], [`mcp_tool`]), and marks every command
/// request as escaping the sandbox, since Antigravity has no command sandbox and an approved
/// command runs with no sandbox at all. `raw` is the `session/request_permission` params.
pub fn refine_permission(raw: &Value, request: PermissionRequest) -> PermissionRequest {
    let request = match mcp_tool(raw) {
        Some(tool) => request.with_tool_name(tool),
        None => request,
    };
    let request = match mcp_server(raw) {
        Some(server) => request.with_mcp_server(server),
        None => request,
    };
    if request.kind == ToolKind::Execute {
        request.with_escapes_sandbox(true)
    } else {
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_open_turns_its_own_subagents_off_and_loads_bruks_tools_when_it_has_them() {
        use factory_module_api::{
            agent::{BRUK_MCP_SERVER, McpServerConfig, McpServerTransport},
            services::SessionEnvToken,
        };

        let request =
            SessionStartRequest::new("/w", SandboxMode::ReadOnly, SessionEnvToken::new("t"));
        assert_eq!(
            Value::Object(session_meta(&request)),
            json!({ "antigravity": { "disabledTools": ["invoke_subagent", "run_workflow"] } })
        );
        let with_server = request.with_bruk_mcp_server(McpServerConfig::new(
            BRUK_MCP_SERVER,
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec![],
                env: Default::default(),
            },
        ));
        assert_eq!(
            Value::Object(session_meta(&with_server)),
            json!({ "antigravity": {
                "eagerMcpServers": ["bruk"],
                "disabledTools": ["invoke_subagent", "run_workflow"],
            } })
        );
    }

    #[test]
    fn only_full_access_stops_asking() {
        assert_eq!(session_mode(SandboxMode::ReadOnly), "default");
        assert_eq!(session_mode(SandboxMode::WorkspaceWrite), "default");
        assert_eq!(session_mode(SandboxMode::FullAccess), "yolo");
    }

    #[test]
    fn every_command_leaves_the_sandbox() {
        let raw = serde_json::json!({});
        let command = PermissionRequest::new("t1", "npm test", ToolKind::Execute);
        assert!(refine_permission(&raw, command).escapes_sandbox);
        for kind in [ToolKind::Edit, ToolKind::Read, ToolKind::Other] {
            let request = PermissionRequest::new("t2", "Something else", kind);
            assert!(
                !refine_permission(&raw, request).escapes_sandbox,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn mcp_tool_calls_name_their_server_and_tool() {
        let raw = serde_json::json!({ "toolCall": { "toolCallId": "m1", "title": "bruk_wait",
            "kind": "other", "_meta": { "mcp": { "server": "bruk", "tool": "wait" } } } });
        let request = PermissionRequest::new("m1", "bruk_wait", ToolKind::Other);
        let refined = refine_permission(&raw, request);
        assert_eq!(refined.mcp_server.as_deref(), Some("bruk"));
        assert_eq!(refined.tool_name.as_deref(), Some("mcp__bruk__wait"));
        assert!(!refined.escapes_sandbox);
        let project =
            serde_json::json!({ "_meta": { "mcp": { "server": "my.db", "tool": "query" } } });
        assert_eq!(mcp_tool(&project).as_deref(), Some("mcp__my_db__query"));
        // Without the tool, only the server is named.
        let server_only = serde_json::json!({ "_meta": { "mcp": { "server": "linear" } } });
        let refined = refine_permission(
            &server_only,
            PermissionRequest::new("m2", "x", ToolKind::Other),
        );
        assert_eq!(refined.mcp_server.as_deref(), Some("linear"));
        assert_eq!(refined.tool_name, None);
        assert_eq!(
            mcp_server(&serde_json::json!({ "_meta": { "mcp": {} } })),
            None
        );
        assert_eq!(
            mcp_tool(&serde_json::json!({ "_meta": { "mcp": { "tool": "x" } } })),
            None
        );
    }
}

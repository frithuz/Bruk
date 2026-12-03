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
//! request carries the server in `_meta.mcp.server`, which [`refine_permission`] passes on
//! ([`PermissionRequest::mcp_server`]), so the host can allow calls to Bruk's own server
//! (BRUK-110).

use factory_module_api::agent::{PermissionRequest, SandboxMode, ToolKind};
use serde_json::Value;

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

/// The MCP server an Antigravity permission request asks to call a tool of: `_meta.mcp.server`,
/// on the tool call or the request. `raw` is the `session/request_permission` params.
pub fn mcp_server(raw: &Value) -> Option<String> {
    ["/toolCall/_meta/mcp/server", "/_meta/mcp/server"]
        .iter()
        .find_map(|pointer| raw.pointer(pointer).and_then(Value::as_str))
        .map(str::trim)
        .filter(|server| !server.is_empty())
        .map(str::to_owned)
}

/// Fits an Antigravity permission request to the host's policy, for
/// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission): names the MCP
/// server of a tool call ([`mcp_server`]), and marks every command request as escaping the
/// sandbox, since Antigravity has no command sandbox and an approved command runs with no sandbox
/// at all. `raw` is the `session/request_permission` params.
pub fn refine_permission(raw: &Value, request: PermissionRequest) -> PermissionRequest {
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
    fn mcp_tool_calls_name_their_server() {
        let raw = serde_json::json!({ "toolCall": { "toolCallId": "m1", "title": "bruk_wait",
            "kind": "other", "_meta": { "mcp": { "server": "bruk", "tool": "wait" } } } });
        let request = PermissionRequest::new("m1", "bruk_wait", ToolKind::Other);
        let refined = refine_permission(&raw, request);
        assert_eq!(refined.mcp_server.as_deref(), Some("bruk"));
        assert!(!refined.escapes_sandbox);
        assert_eq!(
            mcp_server(&serde_json::json!({ "_meta": { "mcp": {} } })),
            None
        );
    }
}

//! Bruk's own MCP server ([`BRUK_MCP_SERVER`]), which serves a session the tools Bruk gives it
//! (BRUK-110): how Claude, Codex and Antigravity are given it, and how each says a permission
//! request is about it, as measured in BRUK-109.
//!
//! The host starts the server's side for the session and hands the module a stdio entry
//! ([`SessionStartRequest::bruk_mcp_server`]): a helper the agent starts, which relays to the app
//! with the session's token from its environment. Then:
//!
//! | | Claude | Codex | Antigravity |
//! |---|---|---|---|
//! | Where it goes, on every open | ACP `mcpServers` | `mcp_servers.bruk` in `CODEX_CONFIG` ([`codex_mcp_servers`]) | ACP `mcpServers`, with `bruk` in `_meta.antigravity.eagerMcpServers` ([`antigravity_meta`]) |
//! | Not asking about its calls | `permissions.allow: ["mcp__bruk"]` in its settings, without the tool lists' deny rules that could be about it, which would win ([`ClaudeSandbox::session_options`]); a session whose repository's own deny rules cover it goes without the server ([`leave_out_denied_bruk_tools`]) | `default_tools_approval_mode = "approve"` in its entry | Can't be turned off: it asks in `default`, and the host allows |
//! | How a request names it | `toolCall._meta.claudeCode.toolName` (`mcp__bruk__<tool>`, [`tools::claude::name_tool`]) | `_meta.is_mcp_tool_approval`, with the server in the call's input ([`codex::refine_permission`]) | `_meta.mcp.server` ([`antigravity::refine_permission`]) |
//!
//! - Codex's entry also asks for calls side by side and a time limit of
//!   [`BRUK_MCP_TOOL_TIMEOUT_SECS`]: an ACP entry can carry neither, and without them its calls
//!   ran one at a time and asked first. Claude allows a stdio call 30 minutes of silence by itself,
//!   and Antigravity ends every MCP call at 3 minutes whatever it's told, so Bruk's own tools
//!   answer well within that.
//! - Antigravity loads MCP tools lazily by default, and its model then reads the server's
//!   instructions from a file first; `eagerMcpServers` loads Bruk's at once.
//! - The host allows every permission request for the server, in every mode, whatever the
//!   session's tool lists say, so a request that names it never reaches a person.
//!
//! [`ClaudeSandbox::session_options`]: crate::sandbox::claude::ClaudeSandbox::session_options
//! [`leave_out_denied_bruk_tools`]: crate::sandbox::claude::leave_out_denied_bruk_tools
//! [`tools::claude::name_tool`]: crate::tools::claude::name_tool
//! [`codex::refine_permission`]: crate::sandbox::codex::refine_permission
//! [`antigravity::refine_permission`]: crate::sandbox::antigravity::refine_permission

use factory_module_api::agent::{
    BRUK_MCP_SERVER, BRUK_MCP_TOOL_TIMEOUT_SECS, McpServerConfig, McpServerTransport,
    SessionStartRequest,
};
use serde_json::{Map, Value, json};

/// Codex's `mcp_servers` entry for `server`, a stdio server: its command, arguments and
/// environment, with its calls approved without asking, run side by side, and allowed
/// [`BRUK_MCP_TOOL_TIMEOUT_SECS`]. `None` for a server of another transport.
pub fn codex_server(server: &McpServerConfig) -> Option<Value> {
    match &server.transport {
        McpServerTransport::Stdio { command, args, env } => Some(json!({
            "command": command,
            "args": args,
            "env": env,
            "enabled": true,
            "disabled_tools": [],
            "default_tools_approval_mode": "approve",
            "supports_parallel_tool_calls": true,
            "tool_timeout_sec": BRUK_MCP_TOOL_TIMEOUT_SECS,
        })),
        _ => None,
    }
}

/// What goes in `mcp_servers` of a Codex session's `CODEX_CONFIG`: `{"bruk": ...}`
/// ([`codex_server`]) when the session has Bruk's own server, `None` otherwise.
pub fn codex_mcp_servers(request: &SessionStartRequest) -> Option<Value> {
    let entry = codex_server(request.bruk_mcp_server.as_ref()?)?;
    let mut servers = Map::new();
    servers.insert(BRUK_MCP_SERVER.to_owned(), entry);
    Some(Value::Object(servers))
}

/// `_meta` for an Antigravity session's every open: `{"antigravity": {"eagerMcpServers":
/// ["bruk"]}}` when it has Bruk's own server, so its tools load at once. Empty otherwise.
pub fn antigravity_meta(request: &SessionStartRequest) -> Map<String, Value> {
    let mut meta = Map::new();
    if request.bruk_mcp_server.is_some() {
        meta.insert(
            "antigravity".to_owned(),
            json!({ "eagerMcpServers": [BRUK_MCP_SERVER] }),
        );
    }
    meta
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use factory_module_api::{agent::SandboxMode, services::SessionEnvToken};

    use super::*;

    fn server() -> McpServerConfig {
        McpServerConfig::new(
            BRUK_MCP_SERVER,
            McpServerTransport::Stdio {
                command: "/Applications/Bruk.app/Contents/MacOS/Bruk".into(),
                args: vec!["--bruk-mcp-relay".into(), "/tmp/bruk-1/1.sock".into()],
                env: BTreeMap::from([("BRUK_MCP_TOKEN".to_owned(), "tok".to_owned())]),
            },
        )
    }

    fn request() -> SessionStartRequest {
        SessionStartRequest::new("/w", SandboxMode::ReadOnly, SessionEnvToken::new("t"))
    }

    #[test]
    fn codex_gets_the_server_in_its_config_with_what_an_acp_entry_cant_carry() {
        assert_eq!(codex_mcp_servers(&request()), None);
        assert_eq!(
            codex_mcp_servers(&request().with_bruk_mcp_server(server())),
            Some(json!({
                "bruk": {
                    "command": "/Applications/Bruk.app/Contents/MacOS/Bruk",
                    "args": ["--bruk-mcp-relay", "/tmp/bruk-1/1.sock"],
                    "env": { "BRUK_MCP_TOKEN": "tok" },
                    "enabled": true,
                    "disabled_tools": [],
                    "default_tools_approval_mode": "approve",
                    "supports_parallel_tool_calls": true,
                    "tool_timeout_sec": 600,
                }
            }))
        );
        let http = McpServerConfig::new(
            BRUK_MCP_SERVER,
            McpServerTransport::Http {
                url: "http://127.0.0.1:1/mcp".into(),
                headers: BTreeMap::new(),
            },
        );
        assert_eq!(codex_server(&http), None);
    }

    #[test]
    fn antigravity_loads_the_servers_tools_at_once() {
        assert!(antigravity_meta(&request()).is_empty());
        assert_eq!(
            Value::Object(antigravity_meta(&request().with_bruk_mcp_server(server()))),
            json!({ "antigravity": { "eagerMcpServers": ["bruk"] } })
        );
    }
}

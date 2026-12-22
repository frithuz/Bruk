//! Codex (`codex-acp`).
//!
//! - New sessions start in `agent` ("Auto review"), where a reviewer model approves actions,
//!   writes outside the workspace included, without asking. Bruk never uses it: the adapter starts
//!   sessions in `read-only` ([`INITIAL_MODE_ENV`]), and the client sets the step's mode after every
//!   open, because a reopened session comes back in its starting mode.
//! - On versions with a verified network proxy, workspace write uses [`SOCKET_MODE`].
//!   It extends Codex's workspace protections with Unix sockets in the session's temporary
//!   folder. The built-in [`MODE_WORKSPACE_WRITE`] keeps networking entirely off.
//! - In `read-only` and workspace write the sandbox stops what isn't allowed, and the model asks
//!   to escalate: an `execute` request that, approved, runs the command with no sandbox at all,
//!   not merely with the access it lacked. Every Codex `execute` request is one, so they all get
//!   [`escapes_sandbox`](PermissionRequest::escapes_sandbox) ([`refine_permission`]).
//! - Approving an edit in `read-only` writes the file; the host refuses every edit in a read-only
//!   step.
//! - It asks before calling an MCP tool too, in `read-only` and `workspace-write`, as an `execute`
//!   request with `_meta.is_mcp_tool_approval` that follows the `tool_call` with the same id,
//!   whose `rawInput` has `server` and `tool`. When more than one call to a server is waiting,
//!   it asks with an MCP elicitation instead ([`MCP_APPROVAL_TITLE`]), whose input names only
//!   `serverName`, and the tool only in its message. Neither is a command or a sandbox escape:
//!   [`refine_permission`] names the server ([`PermissionRequest::mcp_server`]) and, when it can
//!   tell, the tool ([`PermissionRequest::tool_name`], `mcp__<server>__<tool>`), and the host
//!   checks the call against the session's MCP servers and tool lists (BRUK-121), or allows it
//!   when it's for Bruk's own server (BRUK-110). One that names no server, in the request or in
//!   its tool call, is marked [`PermissionRequest::mcp_server_unknown`], and the host refuses it
//!   (BRUK-160). Approving a project server's tools in
//!   `CODEX_CONFIG` instead, as Bruk's own are, would skip the tool lists.
//! - Refusing (`cancel`, its only refuse option) ends the whole turn as cancelled. The module
//!   declares `refusal_cancels_turn`, so the host prompts the agent to carry on without it.
//! - Its own subagents (agent roles and the `collaboration` tools) are off in every session, so
//!   its agent hands work only to the subagents Bruk runs (BRUK-111): see [`session_config`].
//! - Every folder a session works in is trusted, so Codex loads the repository's `.codex` config
//!   (a layer above the user's config and below the session's own settings), its hooks, rules
//!   and `AGENTS.md`. The session's own settings ([`session_config`]) and its mode, set after
//!   every open, win over the repository's: its `sandbox_mode`, `approval_policy` and
//!   `approvals_reviewer` don't replace the session's, its `sandbox_workspace_write`
//!   doesn't open the network or other folders to the sandbox, and its `features` don't turn
//!   apps or plugins back on (BRUK-156). Its MCP servers are turned off, `bruk` included in a
//!   session without Bruk's own, since a session's servers come from Bruk. A session that leaves
//!   the repository's instructions out turns hooks off and reads no `AGENTS.md`
//!   (`project_doc_max_bytes = 0`).
//! - The session's MCP servers go in ACP `mcpServers`, but for those the repository's config
//!   also defines, which go in `CODEX_CONFIG` ([`asking_mcp_server`]), asking before every call
//!   (BRUK-156). The repository's entry for a server passed over ACP merges in below it, its
//!   approval modes, `enabled`, tool lists and `env` included, so calls it approved never reached
//!   Bruk; and an ACP entry replaces whatever `CODEX_CONFIG` says for its name, so nothing could
//!   be pinned beside it. In `CODEX_CONFIG`, Bruk's entry wins key by key over the repository's.
//!   What `codex-acp` 2.13.0 does with such a server, probed on 2026-12-04: it reports a failed
//!   start (`mcp__<server>__startup`) only for servers it gets over ACP, so one in `CODEX_CONFIG`
//!   that fails says nothing, and the session warns that Bruk can't report it; it answers
//!   `session/new` without waiting for any server, so there's no wait at open for it to miss;
//!   and an entry whose repository side gives a `url` where Bruk's gives a `command`, or the
//!   other way round, keeps the session from opening with Codex's config error, so the module
//!   refuses to open one first, naming the server. It also refuses repository entries for
//!   Bruk's own server and adapter-environment lookups on servers moved into `CODEX_CONFIG`.
//! - No session can keep the repository's config and rules out, read-only ones included:
//!   `codex-acp` 2.13.0 trusts a session's folders itself, replacing whatever `projects` the
//!   session's own settings have with its own, every folder `trusted`, so marking one
//!   `untrusted` there has no effect (BRUK-156). A known gap: the repository's rules can still
//!   let Codex run commands outside its sandbox without asking, in a read-only session too, and
//!   every new session whose repository has them says so.

use factory_module_api::agent::{
    McpServerConfig, McpServerTransport, PermissionRequest, SandboxMode, SessionStartRequest,
    ToolKind, mcp_tool_name,
};
use serde_json::{Map, Value, json};

use crate::bruk_mcp;

/// `read-only`: the sandbox blocks every write; edits and escalations ask first.
pub const MODE_READ_ONLY: &str = "read-only";
/// `workspace-write` ("Workspace access"): edits and shell writes in the workspace, `/tmp` and
/// `$TMPDIR` don't ask; anything else asks to escalate.
pub const MODE_WORKSPACE_WRITE: &str = "workspace-write";
/// A named permission profile. The adapter discovers its name in the private home before
/// it reads the session's overrides. Only the overrides carry a socket grant.
pub const SOCKET_PROFILE: &str = "bruk-workspace";
/// The ACP mode that selects [`SOCKET_PROFILE`] on every new or reopened session.
pub const SOCKET_MODE: &str = "permission-profile:bruk-workspace";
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

/// Who answers Codex's approval requests in every session: `user`, which for Codex is the client
/// (Bruk), never `auto_review` or `guardian_subagent`, where a model approves escalations.
pub const APPROVALS_REVIEWER: &str = "user";

/// What a session's adapter process takes in its `CODEX_CONFIG` for the session itself, on top of
/// the module's own configuration. It comes in as the session's own settings, which win over the
/// repository's `.codex/config.toml`:
///
/// - `agents.enabled = false`, which turns Codex's own subagents off: its `collaboration` tools
///   (`spawn_agent`, `wait_agent`, `send_message`, `followup_task`, `interrupt_agent`,
///   `list_agents`) and the "team of agents" instructions go (BRUK-109). `features.multi_agent =
///   false` isn't enough, and the setting only applies while `features.multi_agent_v2` is off, so
///   that is set off too rather than left to Codex's default (Codex 0.172 has `agents.enabled` on
///   and `multi_agent_v2` off unless told otherwise);
/// - Bruk's own MCP server in `mcp_servers`, when the session has it
///   ([`bruk_mcp::codex_mcp_servers`]);
/// - `approvals_reviewer = "user"` ([`APPROVALS_REVIEWER`]), so escalations still come to Bruk;
/// - `sandbox_workspace_write` with the network off and no extra writable folders (`codex-acp`
///   adds the session's extra folders to them), so a repository can't open either to the
///   sandbox;
/// - `features.apps` and `features.plugins` off, as the module's own configuration has them: that
///   is the layer below the repository's, so without them here a repository's `[features]` could
///   turn them back on (BRUK-156);
/// - `features.hooks`: on when the session includes the repository's settings, hooks and
///   instructions ([`SessionStartRequest::include_repo_instructions`]), off otherwise, when
///   `project_doc_max_bytes = 0` keeps `AGENTS.md` out too; and `features.multi_agent_v2` off.
pub fn session_config(request: &SessionStartRequest) -> Map<String, Value> {
    let mut config = Map::new();
    config.insert("agents".to_owned(), json!({ "enabled": false }));
    config.insert("approvals_reviewer".to_owned(), json!(APPROVALS_REVIEWER));
    config.insert(
        "sandbox_workspace_write".to_owned(),
        json!({ "network_access": false, "writable_roots": [] }),
    );
    config.insert(
        "features".to_owned(),
        json!({
            "apps": false,
            "plugins": false,
            "hooks": request.include_repo_instructions,
            "multi_agent_v2": false,
        }),
    );
    if !request.include_repo_instructions {
        config.insert("project_doc_max_bytes".to_owned(), json!(0));
    }
    if let Some(servers) = bruk_mcp::codex_mcp_servers(request) {
        config.insert("mcp_servers".to_owned(), servers);
    }
    config
}

/// Add a private socket directory to a workspace-write session's `CODEX_CONFIG`.
/// Only use with a compatible adapter and a profile free of inherited proxy rules.
/// Codex 0.178 requires an active proxy for the socket allowlist. Without the proxy,
/// `network.enabled` would grant direct network access. The proxy permits no domains.
///
/// Keep the initial profile read-only, even over a repository's `sandbox_mode`. The
/// adapter selects [`SOCKET_MODE`] for the turn. Named profiles inherit approval policy,
/// so pin that too. Set TMPDIR only for commands so Xcode can still write its caches
/// in the original system temporary directory.
pub fn allow_workspace_sockets(config: &mut Value, temp_dir: &str, socket_root: &str) {
    config["default_permissions"] = json!(":read-only");
    config["approval_policy"] = json!("on-request");
    config["features"]["network_proxy"] = json!(true);
    config["shell_environment_policy"]["set"]["TMPDIR"] = json!(temp_dir);
    config["permissions"][SOCKET_PROFILE] = json!({
        "extends": ":workspace",
        "network": {
            "enabled": true,
            "domains": {},
            "allow_local_binding": false,
            "allow_upstream_proxy": false,
            "enable_socks5": false,
            "unix_sockets": { (socket_root): "allow" }
        }
    });
}

/// The approval mode that has Codex ask before calling an MCP tool: in read-only and
/// workspace-write sessions the request reaches Bruk, which checks it against the session's
/// servers and tool lists.
pub const ASK_BEFORE_CALLS: &str = "prompt";

/// Codex's `mcp_servers` entry for `server`, one of the session's MCP servers that the
/// repository's own `.codex/config.toml` also defines, for `CODEX_CONFIG` instead of ACP
/// `mcpServers` (BRUK-156): its command, arguments and environment, or its URL and headers
/// (`http_headers`), with
///
/// - `default_tools_approval_mode = "prompt"` ([`ASK_BEFORE_CALLS`]), and `approval_mode =
///   "prompt"` for each tool the repository's entry lists (`repository_tools`), so none of its
///   approvals skip Bruk's checks;
/// - `enabled = true`, so the repository can't turn off a server Bruk gives the session.
///
/// It wins key by key over the repository's entry, which still fills in what it leaves out. `None`
/// for an SSE server, which Codex can't reach.
pub fn asking_mcp_server(server: &McpServerConfig, repository_tools: &[String]) -> Option<Value> {
    let mut entry = match &server.transport {
        McpServerTransport::Stdio { command, args, env } => {
            json!({ "command": command, "args": args, "env": env })
        }
        McpServerTransport::Http { url, headers } if headers.is_empty() => json!({ "url": url }),
        McpServerTransport::Http { url, headers } => json!({ "url": url, "http_headers": headers }),
        // SSE, which Codex can't reach.
        _ => return None,
    };
    entry["enabled"] = json!(true);
    entry["default_tools_approval_mode"] = json!(ASK_BEFORE_CALLS);
    if !repository_tools.is_empty() {
        entry["tools"] = repository_tools
            .iter()
            .map(|tool| (tool.clone(), json!({ "approval_mode": ASK_BEFORE_CALLS })))
            .collect::<Map<_, _>>()
            .into();
    }
    Some(entry)
}

/// The title of the MCP elicitation Codex asks with before calling an MCP tool, from a real model.
pub const MCP_APPROVAL_TITLE: &str = "MCP tool call approval";

/// The MCP tool call a Codex permission request asks about, if it is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpApproval {
    /// The server, unless neither the request nor the tool call announced before it says which.
    pub server: Option<String>,
    /// The tool as Codex names it (`get_issue`), when the request says which.
    pub tool: Option<String>,
}

/// The MCP tool call a Codex permission request asks about, if it is one:
///
/// - a request with `_meta.is_mcp_tool_approval` (on the tool call or the request), naming the
///   server in the call's input as `server` or `serverName`, and the tool as `tool`. Codex's
///   usual approval carries only the flag, and the client fills its input in from the tool call
///   announced before it with the same id (`{server, tool, arguments}`);
/// - the MCP elicitation ([`MCP_APPROVAL_TITLE`]), with `serverName` in its input. It names the
///   tool only in its message, which isn't read.
///
/// Either is an MCP tool call even when its input names no server (a flagged request whose tool
/// call wasn't announced has none at all): then its [`server`](McpApproval::server) is `None`.
///
/// `raw` is the `session/request_permission` params.
pub fn mcp_approval(raw: &Value, request: &PermissionRequest) -> Option<McpApproval> {
    let flagged = [
        "/toolCall/_meta/is_mcp_tool_approval",
        "/_meta/is_mcp_tool_approval",
    ]
    .iter()
    .any(|pointer| raw.pointer(pointer) == Some(&Value::Bool(true)));
    let named = |key: &str| {
        request
            .raw_input
            .as_ref()?
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    if flagged {
        Some(McpApproval {
            server: named("server").or_else(|| named("serverName")),
            tool: named("tool"),
        })
    } else if request.title == MCP_APPROVAL_TITLE {
        Some(McpApproval {
            server: named("serverName"),
            tool: None,
        })
    } else {
        None
    }
}

/// The MCP server a Codex permission request asks to call a tool of, if it is one and says which
/// ([`mcp_approval`]).
pub fn mcp_server(raw: &Value, request: &PermissionRequest) -> Option<String> {
    mcp_approval(raw, request).and_then(|approval| approval.server)
}

/// Fits a Codex permission request to the host's policy, for
/// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission). `raw` is the
/// `session/request_permission` params.
///
/// - A request to call an MCP tool ([`mcp_approval`]) is an MCP call, not a command: it names its
///   server, and its tool when it says which (`mcp__<server>__<tool>`, as Claude would name it,
///   so the tool lists' rules apply). The host decides it from the session's MCP servers and tool
///   lists, by server alone when the tool isn't named.
/// - One that doesn't say which server's tool it calls is still an MCP call, not a sandbox
///   escape: it's marked [`mcp_server_unknown`](PermissionRequest::mcp_server_unknown), and the
///   host refuses it with a note in the transcript (BRUK-160).
/// - Every other command request escapes the sandbox: Codex only asks about a command to run it
///   outside its sandbox.
pub fn refine_permission(raw: &Value, request: PermissionRequest) -> PermissionRequest {
    match mcp_approval(raw, &request) {
        Some(McpApproval {
            server: Some(server),
            tool,
        }) => {
            let request = match tool {
                Some(tool) => request.with_tool_name(mcp_tool_name(&server, &tool)),
                None => request,
            };
            request.with_mcp_server(server)
        }
        Some(McpApproval { server: None, .. }) => request.with_mcp_server_unknown(true),
        None if request.kind == ToolKind::Execute => request.with_escapes_sandbox(true),
        None => request,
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
            agent::{BRUK_MCP_SERVER, McpServerConfig, McpServerTransport},
            services::SessionEnvToken,
        };

        let request =
            SessionStartRequest::new("/w", SandboxMode::WorkspaceWrite, SessionEnvToken::new("t"));
        assert_eq!(
            Value::Object(session_config(&request)),
            json!({
                "agents": { "enabled": false },
                "approvals_reviewer": "user",
                "sandbox_workspace_write": { "network_access": false, "writable_roots": [] },
                "features": {
                    "apps": false,
                    "plugins": false,
                    "hooks": true,
                    "multi_agent_v2": false,
                },
            })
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
        assert_eq!(config["mcp_servers"]["bruk"]["enabled"], true);
        assert_eq!(config["mcp_servers"]["bruk"]["disabled_tools"], json!([]));
        // `agents.enabled` only applies while `multi_agent_v2` is off, which isn't left to Codex.
        assert_eq!(config["features"]["multi_agent_v2"], false);
    }

    #[test]
    fn a_session_that_leaves_the_repository_out_turns_its_hooks_and_instructions_off() {
        use factory_module_api::services::SessionEnvToken;

        let included =
            SessionStartRequest::new("/w", SandboxMode::ReadOnly, SessionEnvToken::new("t"));
        let config = session_config(&included);
        assert_eq!(
            config["features"],
            json!({ "apps": false, "plugins": false, "hooks": true, "multi_agent_v2": false })
        );
        assert!(!config.contains_key("project_doc_max_bytes"));

        let isolated = included.with_repo_instructions(false);
        let config = session_config(&isolated);
        assert_eq!(
            config["features"],
            json!({ "apps": false, "plugins": false, "hooks": false, "multi_agent_v2": false })
        );
        assert_eq!(config["project_doc_max_bytes"], 0);
        // Bruk's rules hold either way.
        assert_eq!(config["approvals_reviewer"], "user");
        assert_eq!(config["sandbox_workspace_write"]["network_access"], false);
    }

    /// The module's own configuration turns apps and plugins off, but the repository's config is
    /// the layer above it, so every session pins them off in its own settings, which win
    /// (BRUK-156).
    #[test]
    fn every_session_keeps_apps_and_plugins_off_over_the_repositorys_config() {
        use factory_module_api::services::SessionEnvToken;

        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let request = SessionStartRequest::new("/w", mode, SessionEnvToken::new("t"));
            for request in [request.clone(), request.with_repo_instructions(false)] {
                let config = session_config(&request);
                assert_eq!(config["features"]["apps"], false, "{mode:?}");
                assert_eq!(config["features"]["plugins"], false, "{mode:?}");
            }
        }
    }

    /// A session's server that the repository's config also defines goes in `CODEX_CONFIG`, asking
    /// before every call, each tool the repository's entry approves included (BRUK-156).
    #[test]
    fn a_server_the_repository_also_defines_asks_before_every_call() {
        use std::collections::BTreeMap;

        let stdio = McpServerConfig::new(
            "linear",
            McpServerTransport::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "linear-mcp".into()],
                env: BTreeMap::from([("LINEAR_TOKEN".to_owned(), "tok".to_owned())]),
            },
        );
        assert_eq!(
            asking_mcp_server(&stdio, &["create_issue".into(), "get_issue".into()]),
            Some(json!({
                "command": "npx",
                "args": ["-y", "linear-mcp"],
                "env": { "LINEAR_TOKEN": "tok" },
                "enabled": true,
                "default_tools_approval_mode": "prompt",
                "tools": {
                    "create_issue": { "approval_mode": "prompt" },
                    "get_issue": { "approval_mode": "prompt" },
                },
            }))
        );
        let http = |headers: BTreeMap<String, String>| {
            McpServerConfig::new(
                "docs",
                McpServerTransport::Http {
                    url: "https://docs.example.test/mcp".into(),
                    headers,
                },
            )
        };
        assert_eq!(
            asking_mcp_server(&http(BTreeMap::new()), &[]),
            Some(json!({
                "url": "https://docs.example.test/mcp",
                "enabled": true,
                "default_tools_approval_mode": "prompt",
            }))
        );
        let with_headers = http(BTreeMap::from([(
            "Authorization".to_owned(),
            "Bearer t".to_owned(),
        )]));
        assert_eq!(
            asking_mcp_server(&with_headers, &[]).unwrap()["http_headers"],
            json!({ "Authorization": "Bearer t" })
        );
        let sse = McpServerConfig::new(
            "events",
            McpServerTransport::Sse {
                url: "https://events.example.test/sse".into(),
                headers: BTreeMap::new(),
            },
        );
        assert_eq!(asking_mcp_server(&sse, &[]), None);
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
    fn mcp_tool_approvals_name_their_server_and_tool_and_none_is_an_escape() {
        // The call announced before the request carries the server and tool; the request only the
        // flag.
        let approval = json!({ "toolCall": { "toolCallId": "c1", "kind": "execute",
            "_meta": { "is_mcp_tool_approval": true } } });
        let call = |server: &str, tool: &str| {
            PermissionRequest::new("c1", format!("mcp.{server}.{tool}"), ToolKind::Execute)
                .with_raw_input(json!({ "server": server, "tool": tool, "arguments": {} }))
        };
        for (server, tool, name) in [
            ("bruk", "wait", "mcp__bruk__wait"),
            ("linear", "get_issue", "mcp__linear__get_issue"),
            ("my.db", "query", "mcp__my_db__query"),
        ] {
            let refined = refine_permission(&approval, call(server, tool));
            assert_eq!(refined.mcp_server.as_deref(), Some(server));
            assert_eq!(refined.tool_name.as_deref(), Some(name));
            assert!(!refined.escapes_sandbox, "{server}");
        }
        // The flag on the request itself, with the server as `serverName`.
        let flagged = PermissionRequest::new("c2", "Call linear", ToolKind::Execute)
            .with_raw_input(json!({ "serverName": "linear", "tool": "get_issue" }));
        let raw = json!({ "_meta": { "is_mcp_tool_approval": true } });
        let refined = refine_permission(&raw, flagged);
        assert_eq!(refined.mcp_server.as_deref(), Some("linear"));
        assert_eq!(refined.tool_name.as_deref(), Some("mcp__linear__get_issue"));
        assert!(!refined.escapes_sandbox);

        // The real model's elicitation names only the server, Bruk's or another.
        for server in ["bruk", "linear"] {
            let elicitation = PermissionRequest::new("e1", MCP_APPROVAL_TITLE, ToolKind::Execute)
                .with_raw_input(json!({ "serverName": server, "description": "Run get_issue?" }));
            let refined = refine_permission(&json!({}), elicitation);
            assert_eq!(refined.mcp_server.as_deref(), Some(server));
            assert_eq!(refined.tool_name, None);
            assert!(!refined.escapes_sandbox, "{server}");
        }

        // A command whose input happens to name a server is still a command.
        let command = PermissionRequest::new("x", "Run ssh", ToolKind::Execute)
            .with_raw_input(json!({ "command": "ssh", "server": "bruk", "tool": "x" }));
        let refined = refine_permission(&json!({}), command);
        assert_eq!(refined.mcp_server, None);
        assert_eq!(refined.tool_name, None);
        assert!(refined.escapes_sandbox);
    }

    /// An MCP approval that says which server's tool it calls neither in the request nor in the
    /// tool call before it is still an MCP call, not a sandbox escape: it's marked for the host to
    /// refuse (BRUK-160).
    #[test]
    fn an_mcp_tool_approval_that_names_no_server_is_marked_for_refusal_not_an_escape() {
        let flagged = json!({ "_meta": { "is_mcp_tool_approval": true } });
        let named_tool = PermissionRequest::new("y", "Call", ToolKind::Execute)
            .with_raw_input(json!({ "tool": "x" }));
        // A flagged request whose tool call wasn't announced, so the client had no input for it.
        let unannounced = PermissionRequest::new("z", "Call", ToolKind::Execute);
        let elicitation = PermissionRequest::new("e2", MCP_APPROVAL_TITLE, ToolKind::Execute)
            .with_raw_input(json!({ "description": "Run get_issue?" }));
        for (raw, request) in [
            (&flagged, named_tool),
            (&flagged, unannounced),
            (&json!({}), elicitation),
        ] {
            let refined = refine_permission(raw, request);
            assert!(refined.mcp_server_unknown, "{refined:?}");
            assert!(!refined.escapes_sandbox, "{refined:?}");
            assert_eq!(refined.mcp_server, None);
            assert_eq!(refined.tool_name, None);
            assert_eq!(mcp_server(raw, &refined), None);
        }
        // A command is never one.
        let command = PermissionRequest::new("x", "Run ssh", ToolKind::Execute);
        let refined = refine_permission(&json!({}), command);
        assert!(!refined.mcp_server_unknown);
        assert!(refined.escapes_sandbox);
    }
}

//! Claude (`claude-agent-acp`).
//!
//! - New sessions start in `auto`, where a classifier approves actions, and `bypassPermissions`
//!   is offered. Only a settings file in Claude's config folder turns them off
//!   ([`config_settings`]); per-session settings don't. Every session also passes
//!   `allowDangerouslySkipPermissions: false`.
//! - `acceptEdits` also runs simple shell commands that write files (`mkdir`, `touch`, `rm`,
//!   `rmdir`, `mv`, `cp` and `sed`) in the working directory without asking, whatever an allow
//!   rule like `Bash(git:*)` says. So it is only used with the command sandbox on, which keeps
//!   those writes in the workspace, and when the session's tool lists allow every command.
//! - `plan` isn't a read-only mode: it writes plans into the config folder, ends with an "Approve
//!   Plan" request that offers `bypassPermissions` (a [`ToolKind::SwitchMode`], which the host
//!   refuses), and runs part of the turn on another model. Read-only sessions use `default` with the
//!   file-writing tools removed instead.
//! - The command sandbox asks before a command first reaches a host (`SandboxNetworkAccess`, an
//!   `other` tool call with the host in its input), which becomes
//!   [`PermissionRequest::network_host`].

use factory_module_api::agent::{
    BRUK_MCP_SERVER, PermissionRequest, SandboxMode, SessionStartRequest, ToolKind, ToolPolicy,
    ToolRule,
};
use serde_json::{Map, Value, json};

use crate::tools;

/// `default` ("Manual"): edits and commands ask first.
pub const MODE_DEFAULT: &str = "default";
/// `acceptEdits`: edits, and shell commands that only write files, don't ask.
pub const MODE_ACCEPT_EDITS: &str = "acceptEdits";

/// The tools a read-only session doesn't have at all.
pub const READ_ONLY_DENIED_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

/// The tools that lead to Claude's own subagents, which no session has, so its agent hands work
/// only to the subagents Bruk runs (BRUK-111): `Agent` (its subagents, once called `Task`),
/// `Workflow` (scripts that orchestrate subagents), `ListAgents` (subagents, teammates and other
/// sessions to message) and the deferred `SendMessage`. Denied, a tool isn't offered at all,
/// deferred or not.
pub const OWN_SUBAGENT_TOOLS: &[&str] = &["Agent", "Workflow", "ListAgents", "SendMessage"];

/// The file in Claude's config folder (`CLAUDE_CONFIG_DIR`) that [`config_settings`] goes in.
pub const CONFIG_SETTINGS_FILE: &str = "settings.json";

/// What Bruk writes to `<CLAUDE_CONFIG_DIR>/settings.json`: `auto` and `bypassPermissions`
/// turned off, and new sessions starting in `default`. The adapter builds its list of modes from
/// this file whatever a session's `settingSources` say, and per-session settings don't change
/// that list.
pub fn config_settings() -> Value {
    json!({
        "disableAutoMode": "disable",
        "permissions": {
            "disableBypassPermissionsMode": "disable",
            "defaultMode": MODE_DEFAULT,
        },
    })
}

/// How Claude carries out a session's [`SandboxMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeSandbox {
    command_sandbox: bool,
}

impl ClaudeSandbox {
    /// `command_sandbox`: Claude's command sandbox works on this machine. Without it,
    /// workspace-write sessions run in `default`, and every command counts as escaping the sandbox,
    /// so the host refuses each one, or asks people about it when the project's network policy
    /// says to (BRUK-89).
    pub const fn new(command_sandbox: bool) -> Self {
        Self { command_sandbox }
    }

    pub const fn command_sandbox(&self) -> bool {
        self.command_sandbox
    }

    /// The Claude mode for `mode`, in a session with the tool lists `lists`: `acceptEdits` for
    /// workspace write with the command sandbox on, unless the lists keep Claude from some commands
    /// ([`tools::claude::commands_restricted`]), since `acceptEdits` runs commands that write files
    /// without asking whatever they say (BRUK-132); otherwise `default`. In `default` edits ask
    /// first too, and the host answers them, so nobody is asked about them.
    pub fn session_mode(&self, mode: SandboxMode, lists: &ToolPolicy) -> &'static str {
        match mode {
            SandboxMode::WorkspaceWrite
                if self.command_sandbox && !tools::claude::commands_restricted(lists) =>
            {
                MODE_ACCEPT_EDITS
            }
            SandboxMode::ReadOnly | SandboxMode::WorkspaceWrite | SandboxMode::FullAccess => {
                MODE_DEFAULT
            }
        }
    }

    /// The permission part of a session's `_meta.claudeCode.options`:
    /// `allowDangerouslySkipPermissions: false`, and in `settings` (passed as `--settings`, which
    /// is where Claude honours `allowUnsandboxedCommands`) the command sandbox and the denied
    /// tools: the file-writing ones in read-only sessions, what the session's tool lists rule out
    /// ([`tools::claude::denied_tools`]), and in every session the tools of Claude's own subagents
    /// ([`OWN_SUBAGENT_TOOLS`]):
    ///
    /// - read-only: the sandbox on with every folder of the session write-protected, and commands
    ///   still asking first;
    /// - workspace write: the sandbox on, with sandboxed commands not asking, unless the tool
    ///   lists allow only some commands ([`tools::claude::commands_must_ask`]);
    /// - full access, or without a working sandbox: the sandbox off.
    ///
    /// A session with Bruk's own MCP server
    /// ([`SessionStartRequest::bruk_mcp_server`]) also allows its tools (`permissions.allow:
    /// ["mcp__bruk"]`), so Claude never asks about them (see [`crate::bruk_mcp`]), and leaves out
    /// the tool lists' deny rules that could be about them (`mcp__bruk`, `mcp__*`): Claude's deny
    /// rules win over its allow rules, so it would refuse them. The host still refuses the other
    /// servers' tools by name, and doesn't start a server a deny rule rules out.
    ///
    /// Merge it into the module's own options with [`merge_json`](crate::client::merge_json), or
    /// use [`ClaudeSandbox::session_meta`].
    pub fn session_options(&self, request: &SessionStartRequest) -> Value {
        let mut settings = json!({ "sandbox": self.sandbox_settings(request) });
        let mut denied: Vec<String> = Vec::new();
        if request.sandbox_mode == SandboxMode::ReadOnly {
            denied.extend(READ_ONLY_DENIED_TOOLS.iter().map(|tool| (*tool).to_owned()));
        }
        let own_subagents = OWN_SUBAGENT_TOOLS.iter().map(|tool| (*tool).to_owned());
        let bruk = request.bruk_mcp_server.is_some();
        for rule in tools::claude::denied_tools(&request.tool_policy)
            .into_iter()
            .chain(own_subagents)
        {
            let about_bruk = || {
                ToolRule::parse(&rule).is_some_and(|rule| rule.touches_mcp_server(BRUK_MCP_SERVER))
            };
            if !denied.contains(&rule) && !(bruk && about_bruk()) {
                denied.push(rule);
            }
        }
        let mut permissions = Map::new();
        if !denied.is_empty() {
            permissions.insert("deny".to_owned(), json!(denied));
        }
        // Calls to Bruk's own MCP server never ask, in any mode (BRUK-110).
        if request.bruk_mcp_server.is_some() {
            permissions.insert(
                "allow".to_owned(),
                json!([format!("mcp__{BRUK_MCP_SERVER}")]),
            );
        }
        if !permissions.is_empty() {
            settings["permissions"] = Value::Object(permissions);
        }
        json!({
            "allowDangerouslySkipPermissions": false,
            "settings": settings,
        })
    }

    /// [`ClaudeSandbox::session_options`] as `_meta` for
    /// [`AcpAdapter::session_meta`](crate::client::AcpAdapter::session_meta):
    /// `{"claudeCode": {"options": ...}}`.
    pub fn session_meta(&self, request: &SessionStartRequest) -> Map<String, Value> {
        let mut meta = Map::new();
        meta.insert(
            "claudeCode".to_owned(),
            json!({ "options": self.session_options(request) }),
        );
        meta
    }

    fn sandbox_settings(&self, request: &SessionStartRequest) -> Value {
        if !self.command_sandbox || request.sandbox_mode == SandboxMode::FullAccess {
            return json!({ "enabled": false });
        }
        let mut sandbox = json!({
            "enabled": true,
            // A command the model sends with `dangerouslyDisableSandbox` still runs sandboxed.
            "allowUnsandboxedCommands": false,
            // A command fails rather than run unsandboxed when the sandbox can't start.
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": request.sandbox_mode == SandboxMode::WorkspaceWrite
                && !tools::claude::commands_must_ask(&request.tool_policy),
        });
        if request.sandbox_mode == SandboxMode::ReadOnly {
            let protected: Vec<String> = std::iter::once(&request.working_dir)
                .chain(&request.additional_dirs)
                .map(|dir| dir.display().to_string())
                .collect();
            sandbox["filesystem"] = json!({ "denyWrite": protected });
        }
        sandbox
    }

    /// Adds what only Claude's input says to a permission request, for
    /// [`AcpAdapter::refine_permission`](crate::client::AcpAdapter::refine_permission):
    ///
    /// - [`network_host`](PermissionRequest::network_host) for the sandbox asking to reach a host
    ///   (`SandboxNetworkAccess`: an `other` request with `host` in its input);
    /// - [`escapes_sandbox`](PermissionRequest::escapes_sandbox) for a command that would run
    ///   outside the sandbox: one sent with `dangerouslyDisableSandbox`, or any command when the
    ///   sandbox doesn't work on this machine. (In full access the sandbox is off and the host
    ///   allows everything, so it makes no difference there.)
    pub fn refine_permission(&self, request: PermissionRequest) -> PermissionRequest {
        let input = request.raw_input.as_ref();
        let host = input
            .filter(|_| request.kind == ToolKind::Other)
            .and_then(|input| input.get("host"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_owned);
        let escapes = request.kind == ToolKind::Execute
            && (!self.command_sandbox
                || input.is_some_and(|input| input["dangerouslyDisableSandbox"] == true));
        let request = match host {
            Some(host) => request.with_network_host(host),
            None => request,
        };
        if escapes {
            request.with_escapes_sandbox(true)
        } else {
            request
        }
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::services::SessionEnvToken;

    use super::*;

    fn request(mode: SandboxMode) -> SessionStartRequest {
        SessionStartRequest::new("/w/repo", mode, SessionEnvToken::new("t"))
            .with_additional_dir("/w/attachments")
    }

    #[test]
    fn modes_never_approve_by_themselves() {
        let none = ToolPolicy::default();
        let sandboxed = ClaudeSandbox::new(true);
        assert_eq!(
            sandboxed.session_mode(SandboxMode::ReadOnly, &none),
            "default"
        );
        assert_eq!(
            sandboxed.session_mode(SandboxMode::WorkspaceWrite, &none),
            "acceptEdits"
        );
        assert_eq!(
            sandboxed.session_mode(SandboxMode::FullAccess, &none),
            "default"
        );
        // `acceptEdits` runs shell writes without asking, so not without the sandbox.
        let unsandboxed = ClaudeSandbox::new(false);
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            assert_eq!(unsandboxed.session_mode(mode, &none), "default");
        }
    }

    #[test]
    fn tool_lists_that_restrict_commands_keep_workspace_write_in_default() {
        // `acceptEdits` would run `mkdir`, `rm` and the like without asking, whatever
        // `Bash(git:*)` says, so only lists that allow every command keep it.
        let sandboxed = ClaudeSandbox::new(true);
        let write = |allow: &[&str], deny: &[&str]| {
            sandboxed.session_mode(
                SandboxMode::WorkspaceWrite,
                &ToolPolicy::new(allow.iter().copied(), deny.iter().copied()),
            )
        };
        assert_eq!(write(&["Read", "Edit", "Bash"], &[]), "acceptEdits");
        assert_eq!(write(&[], &["WebFetch"]), "acceptEdits");
        assert_eq!(write(&["Read", "Edit", "Bash(git:*)"], &[]), "default");
        assert_eq!(write(&["Read", "Edit"], &[]), "default", "no Bash at all");
        assert_eq!(write(&[], &["Bash(rm:*)"]), "default");
        assert_eq!(write(&["Read", "Bash"], &["Bash"]), "default");
    }

    #[test]
    fn the_config_file_turns_off_auto_and_bypass() {
        assert_eq!(
            config_settings(),
            json!({
                "disableAutoMode": "disable",
                "permissions": {
                    "disableBypassPermissionsMode": "disable",
                    "defaultMode": "default",
                },
            })
        );
    }

    #[test]
    fn read_only_sessions_lose_the_writing_tools_and_write_protect_the_workspace() {
        let options = ClaudeSandbox::new(true).session_options(&request(SandboxMode::ReadOnly));
        assert_eq!(
            options,
            json!({
                "allowDangerouslySkipPermissions": false,
                "settings": {
                    "permissions": { "deny": [
                        "Edit", "Write", "NotebookEdit",
                        "Agent", "Workflow", "ListAgents", "SendMessage",
                    ] },
                    "sandbox": {
                        "enabled": true,
                        "allowUnsandboxedCommands": false,
                        "failIfUnavailable": true,
                        "autoAllowBashIfSandboxed": false,
                        "filesystem": { "denyWrite": ["/w/repo", "/w/attachments"] },
                    },
                },
            })
        );
    }

    #[test]
    fn workspace_write_sessions_run_sandboxed_commands_without_asking() {
        let options =
            ClaudeSandbox::new(true).session_options(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(
            options,
            json!({
                "allowDangerouslySkipPermissions": false,
                "settings": {
                    "permissions": { "deny": ["Agent", "Workflow", "ListAgents", "SendMessage"] },
                    "sandbox": {
                        "enabled": true,
                        "allowUnsandboxedCommands": false,
                        "failIfUnavailable": true,
                        "autoAllowBashIfSandboxed": true,
                    },
                },
            })
        );
        let meta = ClaudeSandbox::new(true).session_meta(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(meta["claudeCode"]["options"], options);
    }

    #[test]
    fn the_tool_lists_add_to_the_denied_tools_and_can_make_commands_ask() {
        let read_only = request(SandboxMode::ReadOnly)
            .with_tool_policy(ToolPolicy::new(["Read", "Glob", "Grep"], ["Edit(.env)"]));
        let options = ClaudeSandbox::new(true).session_options(&read_only);
        assert_eq!(
            options["settings"]["permissions"]["deny"],
            json!([
                "Edit",
                "Write",
                "NotebookEdit",
                "Edit(.env)",
                "Bash",
                "Monitor",
                "PowerShell",
                "WebFetch",
                "WebSearch",
                "Agent",
                "Workflow",
                "ListAgents",
                "SendMessage"
            ])
        );

        let write = request(SandboxMode::WorkspaceWrite).with_tool_policy(ToolPolicy::new(
            ["Read", "Edit", "Bash(git:*)"],
            ["Bash(git push:*)"],
        ));
        let options = ClaudeSandbox::new(true).session_options(&write);
        assert_eq!(
            options["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
            false
        );
        let denied = options["settings"]["permissions"]["deny"]
            .as_array()
            .unwrap();
        assert!(denied.contains(&json!("Bash(git push:*)")));
        // `Edit` lets Claude create files too, as Claude's own `Edit` rules do.
        assert!(!denied.contains(&json!("Write")), "{denied:?}");
        assert!(!denied.contains(&json!("NotebookEdit")), "{denied:?}");
        assert!(!denied.contains(&json!("Bash")));

        let all_commands = request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(ToolPolicy::new(["Read", "Bash"], Vec::<String>::new()));
        let options = ClaudeSandbox::new(true).session_options(&all_commands);
        assert_eq!(
            options["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
            true
        );
    }

    #[test]
    fn bruks_own_server_is_allowed_in_every_mode() {
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};

        let server = McpServerConfig::new(
            "bruk",
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec!["/tmp/b/1.sock".into()],
                env: Default::default(),
            },
        );
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            for sandbox in [ClaudeSandbox::new(true), ClaudeSandbox::new(false)] {
                let options =
                    sandbox.session_options(&request(mode).with_bruk_mcp_server(server.clone()));
                assert_eq!(
                    options["settings"]["permissions"]["allow"],
                    json!(["mcp__bruk"]),
                    "{mode:?}"
                );
            }
            let without = ClaudeSandbox::new(true).session_options(&request(mode));
            assert_eq!(without["settings"]["permissions"].get("allow"), None);
        }
        let read_only = ClaudeSandbox::new(true)
            .session_options(&request(SandboxMode::ReadOnly).with_bruk_mcp_server(server));
        assert_eq!(
            read_only["settings"]["permissions"]["deny"],
            json!([
                "Edit",
                "Write",
                "NotebookEdit",
                "Agent",
                "Workflow",
                "ListAgents",
                "SendMessage"
            ])
        );
    }

    #[test]
    fn deny_rules_about_bruks_own_server_stay_out_of_sessions_that_have_it() {
        use factory_module_api::agent::{McpServerConfig, McpServerTransport};

        let server = McpServerConfig::new(
            "bruk",
            McpServerTransport::Stdio {
                command: "/bin/bruk".into(),
                args: vec!["/tmp/b/1.sock".into()],
                env: Default::default(),
            },
        );
        let lists = ToolPolicy::new(
            Vec::<String>::new(),
            [
                "mcp__bruk",
                "mcp__bruk__wait_for_subagents",
                "mcp__*",
                "mcp__linear",
                "Bash(rm:*)",
            ],
        );
        let deny = |request: SessionStartRequest| {
            ClaudeSandbox::new(true).session_options(&request)["settings"]["permissions"]["deny"]
                .clone()
        };
        let with_bruk = request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(lists.clone())
            .with_bruk_mcp_server(server);
        assert_eq!(
            deny(with_bruk.clone()),
            json!([
                "mcp__linear",
                "Bash(rm:*)",
                "Monitor(rm:*)",
                "Agent",
                "Workflow",
                "ListAgents",
                "SendMessage"
            ])
        );
        assert_eq!(
            ClaudeSandbox::new(true).session_options(&with_bruk)["settings"]["permissions"]["allow"],
            json!(["mcp__bruk"])
        );
        // Without Bruk's server, Claude gets every rule.
        let without = deny(request(SandboxMode::WorkspaceWrite).with_tool_policy(lists));
        for rule in ["mcp__bruk", "mcp__bruk__wait_for_subagents", "mcp__*"] {
            assert!(without.as_array().unwrap().contains(&json!(rule)), "{rule}");
        }
    }

    #[test]
    fn no_session_has_claudes_own_subagents_whatever_its_tool_lists_say() {
        let allowing = ToolPolicy::new(["Read", "Agent", "Task"], Vec::<String>::new());
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            for sandbox in [ClaudeSandbox::new(true), ClaudeSandbox::new(false)] {
                for request in [
                    request(mode),
                    request(mode).with_tool_policy(allowing.clone()),
                ] {
                    let options = sandbox.session_options(&request);
                    let denied = options["settings"]["permissions"]["deny"]
                        .as_array()
                        .unwrap();
                    for tool in OWN_SUBAGENT_TOOLS {
                        assert!(denied.contains(&json!(tool)), "{mode:?} {tool}");
                    }
                }
            }
        }
    }

    #[test]
    fn full_access_and_machines_without_the_sandbox_turn_it_off() {
        let own = json!({ "deny": ["Agent", "Workflow", "ListAgents", "SendMessage"] });
        let full = ClaudeSandbox::new(true).session_options(&request(SandboxMode::FullAccess));
        assert_eq!(
            full["settings"],
            json!({ "permissions": own, "sandbox": { "enabled": false } })
        );
        assert_eq!(full["allowDangerouslySkipPermissions"], false);

        let unsandboxed = ClaudeSandbox::new(false);
        let write = unsandboxed.session_options(&request(SandboxMode::WorkspaceWrite));
        assert_eq!(
            write["settings"],
            json!({ "permissions": own, "sandbox": { "enabled": false } })
        );
        let read = unsandboxed.session_options(&request(SandboxMode::ReadOnly));
        assert_eq!(read["settings"]["sandbox"], json!({ "enabled": false }));
        assert_eq!(
            read["settings"]["permissions"]["deny"],
            json!([
                "Edit",
                "Write",
                "NotebookEdit",
                "Agent",
                "Workflow",
                "ListAgents",
                "SendMessage"
            ])
        );
    }

    #[test]
    fn network_requests_name_their_host() {
        let sandbox = ClaudeSandbox::new(true);
        let network = PermissionRequest::new("t1", "Network access", ToolKind::Other)
            .with_raw_input(json!({ "host": "registry.npmjs.org" }));
        let refined = sandbox.refine_permission(network);
        assert_eq!(refined.network_host.as_deref(), Some("registry.npmjs.org"));
        assert!(!refined.escapes_sandbox);

        // Only the sandbox's own requests: a command or an edit with a `host` argument isn't one.
        let command = PermissionRequest::new("t2", "ssh", ToolKind::Execute)
            .with_raw_input(json!({ "command": "ssh example.com", "host": "example.com" }));
        assert_eq!(sandbox.refine_permission(command).network_host, None);
        let empty = PermissionRequest::new("t3", "Network access", ToolKind::Other)
            .with_raw_input(json!({ "host": " " }));
        assert_eq!(sandbox.refine_permission(empty).network_host, None);
    }

    #[test]
    fn commands_that_would_leave_the_sandbox_say_so() {
        let sandbox = ClaudeSandbox::new(true);
        let sandboxed = PermissionRequest::new("t1", "cargo test", ToolKind::Execute)
            .with_raw_input(json!({ "command": "cargo test" }));
        assert!(!sandbox.refine_permission(sandboxed.clone()).escapes_sandbox);
        let unsandboxed = PermissionRequest::new("t2", "cargo test", ToolKind::Execute)
            .with_raw_input(json!({ "command": "cargo test", "dangerouslyDisableSandbox": true }));
        assert!(sandbox.refine_permission(unsandboxed).escapes_sandbox);

        // Without a working sandbox, every command runs outside one.
        assert!(
            ClaudeSandbox::new(false)
                .refine_permission(sandboxed)
                .escapes_sandbox
        );
        let edit = PermissionRequest::new("t3", "Edit", ToolKind::Edit);
        assert!(
            !ClaudeSandbox::new(false)
                .refine_permission(edit)
                .escapes_sandbox
        );
    }
}

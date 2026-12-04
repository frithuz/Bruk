//! Bruk's permission policy: how the host answers an agent's permission requests from the step's
//! or chat's [`SandboxMode`] (BRUK-13), its agent's tool lists (BRUK-92) and the project's network
//! policy (BRUK-89).
//!
//! | Mode | Allowed | Asked about | Refused |
//! |---|---|---|---|
//! | Read-only | reads, searches, fetches, other tools, the tools of the MCP servers the session started | — | edits, deletes, moves, commands, network access (`network_host`), sandbox escapes, the tools of other MCP servers |
//! | Workspace write | the above, edits inside the working directory, sandboxed commands, the project's trusted hosts | other hosts and sandbox escapes, when the project's policy says to ask | edits elsewhere or to unnamed files, other hosts and sandbox escapes when it doesn't |
//! | Full access | everything | — | — |
//!
//! A request the policy leaves to people ([`Ruling::Ask`]) is put to them by the host
//! ([`PermissionPrompter`](crate::PermissionPrompter)): allowed once, or refused when they deny
//! it, nobody answers in time, or there is nobody to ask. A read-only session never asks.
//!
//! Every mode refuses [`ToolKind::SwitchMode`]: the step's mode decides what the agent may do,
//! so the agent can't switch itself into another one.
//!
//! Every mode allows a call to a tool of Bruk's own MCP server ([`BRUK_MCP_SERVER`]) in a session
//! the host serves it to (BRUK-110), before anything else is looked at: the tools are Bruk's, so
//! neither the tool lists, nor the read-only rules for MCP servers, nor the network policy apply,
//! and nobody is asked. A request is taken to be for it by
//! [`PermissionRequest::is_for_mcp_server`].
//!
//! A read-only session only starts the MCP servers its agent or step names (BRUK-93), since not
//! every agent asks before calling an MCP tool. When the agent does ask, and names the tool
//! ([`PermissionRequest::tool_name`], as Claude does), a read-only session also refuses the tools
//! of any server it didn't start, in case the agent reached one some other way.
//!
//! Every mode, full access included, also refuses what the agent's tool lists rule out
//! ([`ToolPolicy`]): a tool a deny rule names, or one the allow list leaves out. A request is
//! matched by [`PermissionRequest::tool_name`] when the module fills it in, and by its kind
//! otherwise. Network requests ([`PermissionRequest::network_host`]) are left to the network
//! policy. The tools of an MCP server the agent or step names count as allowed even when the
//! allow list doesn't mention the server, unless a deny rule rules them out: the host widens the
//! lists with those servers before they get here ([`ToolPolicy::allowing_mcp_servers`],
//! BRUK-108).
//!
//! The policy is the same for every agent. Each agent module runs its agent in the mode that
//! asks about what the policy decides, and fills in [`PermissionRequest::network_host`] and
//! [`PermissionRequest::escapes_sandbox`] from the agent's own input; `factory_acp::sandbox` has
//! that mapping for Claude, Codex and Antigravity. The host also marks every command of an agent
//! with no command sandbox of its own
//! ([`supports_command_sandbox`](factory_module_api::agent::AgentCapabilities::supports_command_sandbox)
//! off) as a sandbox escape before the policy sees it, since an approved one runs with no sandbox
//! at all (BRUK-93). The policy reads only a request's
//! structured fields, never its `raw_input`, and never chooses an option that lasts beyond the
//! request: it allows with [`PermissionOptionKind::AllowOnce`] and refuses with
//! [`PermissionOptionKind::RejectOnce`] (or no answer, when the agent offers no such option). A
//! request whose agent offers only to allow it from now on is refused rather than asked about, so
//! nobody is ever offered "allow always".

use std::{
    io,
    path::{Component, Path, PathBuf},
};

use factory_config::{SandboxNetworkPolicy, SandboxRequestAnswer};
use factory_module_api::agent::{
    BRUK_MCP_SERVER, PermissionDecision, PermissionOptionKind, PermissionRequest, SandboxMode,
    ToolCheck, ToolKind, ToolPolicy, is_mcp_tool, is_mcp_tool_of,
};

/// What the policy needs to know about the session.
#[derive(Debug, Clone)]
pub struct PolicyContext {
    sandbox_mode: SandboxMode,
    /// Canonical when it exists.
    working_dir: PathBuf,
    network: SandboxNetworkPolicy,
    tools: ToolPolicy,
    /// The MCP servers the session started, by name.
    mcp_servers: Vec<String>,
    /// The host serves the session Bruk's own MCP server.
    bruk_server: bool,
}

impl PolicyContext {
    /// A session with the default network policy, which refuses every network request and
    /// sandbox escape without asking.
    pub fn new(sandbox_mode: SandboxMode, working_dir: impl Into<PathBuf>) -> Self {
        let working_dir = working_dir.into();
        let working_dir = working_dir.canonicalize().unwrap_or(working_dir);
        Self {
            sandbox_mode,
            working_dir,
            network: SandboxNetworkPolicy::default(),
            tools: ToolPolicy::default(),
            mcp_servers: Vec::new(),
            bruk_server: false,
        }
    }

    /// Whether the host serves the session Bruk's own MCP server, whose calls are always allowed.
    #[must_use]
    pub fn with_bruk_server(mut self, serves: bool) -> Self {
        self.bruk_server = serves;
        self
    }

    /// The MCP servers the session started, whose tools a read-only session may call.
    #[must_use]
    pub fn with_mcp_servers<I, S>(mut self, servers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.mcp_servers = servers.into_iter().map(Into::into).collect();
        self
    }

    pub fn mcp_servers(&self) -> &[String] {
        &self.mcp_servers
    }

    /// Whether the host serves the session Bruk's own MCP server.
    pub fn serves_bruk_server(&self) -> bool {
        self.bruk_server
    }

    /// The agent's tool lists.
    #[must_use]
    pub fn with_tool_policy(mut self, tools: ToolPolicy) -> Self {
        self.tools = tools;
        self
    }

    pub fn tool_policy(&self) -> &ToolPolicy {
        &self.tools
    }

    /// The project's network policy, for workspace-write sessions.
    #[must_use]
    pub fn with_network_policy(mut self, network: SandboxNetworkPolicy) -> Self {
        self.network = network;
        self
    }

    pub fn sandbox_mode(&self) -> SandboxMode {
        self.sandbox_mode
    }

    pub fn network_policy(&self) -> &SandboxNetworkPolicy {
        &self.network
    }

    /// The working directory, canonical when it exists.
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }
}

/// The policy's verdict on a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Refused, with the reason, for the transcript and for the agent's follow-up prompt.
    Refuse(String),
    /// Up to people: what the agent asks for (`network access to registry.npmjs.org`), to word
    /// the reason if it's refused.
    Ask(String),
}

fn kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "reading files",
        ToolKind::Edit => "editing files",
        ToolKind::Delete => "deleting files",
        ToolKind::Move => "moving files",
        ToolKind::Search => "searching",
        ToolKind::Execute => "running commands",
        ToolKind::Think => "thinking",
        ToolKind::Fetch => "fetching",
        ToolKind::SwitchMode => "switching modes",
        _ => "this tool",
    }
}

/// Decides `request` from the session's mode.
pub fn evaluate(request: &PermissionRequest, ctx: &PolicyContext) -> Verdict {
    if ctx.bruk_server && request.is_for_mcp_server(BRUK_MCP_SERVER) {
        return Verdict::Allow;
    }
    if request.kind.always_refused() {
        return Verdict::Refuse(
            "the agent can't switch to another mode: the step's mode decides what it may do"
                .to_owned(),
        );
    }
    if let Some(reason) = tool_list_refusal(request, &ctx.tools) {
        return Verdict::Refuse(reason);
    }
    let mode = ctx.sandbox_mode;
    match mode {
        SandboxMode::FullAccess => Verdict::Allow,
        SandboxMode::ReadOnly => {
            if let Some(reason) = unstarted_mcp_server(request, &ctx.mcp_servers) {
                return Verdict::Refuse(reason);
            }
            if request.kind.changes_things() {
                return Verdict::Refuse(format!(
                    "{} isn't allowed in a read-only step",
                    capitalized(kind_label(request.kind))
                ));
            }
            refuse_network_and_escapes(request, mode).unwrap_or(Verdict::Allow)
        }
        SandboxMode::WorkspaceWrite => {
            if let Some(verdict) = network_and_escapes(request, &ctx.network) {
                return verdict;
            }
            if matches!(
                request.kind,
                ToolKind::Edit | ToolKind::Delete | ToolKind::Move
            ) {
                let paths: Vec<&Path> = request
                    .locations
                    .iter()
                    .map(|location| location.path.as_path())
                    .chain(request.diffs.iter().map(|diff| diff.path.as_path()))
                    .collect();
                if paths.is_empty() {
                    return Verdict::Refuse(format!(
                        "{} without saying which files isn't allowed in a workspace-write step",
                        capitalized(kind_label(request.kind))
                    ));
                }
                if let Some(outside) = paths.iter().find(|path| !is_inside(&ctx.working_dir, path))
                {
                    return Verdict::Refuse(format!(
                        "{} is outside the working directory, and a workspace-write step only changes files inside it",
                        outside.display()
                    ));
                }
            }
            Verdict::Allow
        }
    }
}

/// Why the agent's tool lists rule `request` out, if they do: by the tool's name when the request
/// has one, and by its kind otherwise. Network requests are the network policy's to decide.
fn tool_list_refusal(request: &PermissionRequest, tools: &ToolPolicy) -> Option<String> {
    if tools.is_empty() || request.network_host.is_some() {
        return None;
    }
    let command = request.command.as_deref();
    let (check, what) = match request.tool_name.as_deref() {
        Some(name) => (tools.check(name, command), format!("`{name}`")),
        None => (
            tools.check_kind(request.kind, command),
            kind_label(request.kind).to_owned(),
        ),
    };
    match check {
        ToolCheck::Allowed => None,
        ToolCheck::Denied(rule) => Some(format!("the agent's tool list denies `{rule}`")),
        ToolCheck::NotAllowed => Some(format!("the agent's tool list doesn't allow {what}")),
    }
}

/// Why a read-only session refuses `request`, when it calls a tool of an MCP server the session
/// didn't start. Only requests that name their tool can be told apart.
fn unstarted_mcp_server(request: &PermissionRequest, started: &[String]) -> Option<String> {
    let tool = request
        .tool_name
        .as_deref()
        .filter(|tool| is_mcp_tool(tool))?;
    if started.iter().any(|server| is_mcp_tool_of(tool, server)) {
        return None;
    }
    Some(format!(
        "`{tool}` belongs to an MCP server this read-only step didn't start: read-only steps and chats only use the servers their agent or step names under `mcp:`"
    ))
}

/// Network requests and sandbox escapes in a read-only session: refused, never asked about.
fn refuse_network_and_escapes(request: &PermissionRequest, mode: SandboxMode) -> Option<Verdict> {
    let mode = mode.label().to_ascii_lowercase();
    if let Some(host) = &request.network_host {
        return Some(Verdict::Refuse(format!(
            "network access to {host} isn't allowed in a {mode} step"
        )));
    }
    if request.escapes_sandbox {
        return Some(Verdict::Refuse(format!(
            "running outside the agent's sandbox isn't allowed in a {mode} step"
        )));
    }
    None
}

/// Network requests and sandbox escapes in a workspace-write session, from the project's network
/// policy: a trusted host is allowed, and anything else is refused or asked about as the policy
/// says. A request that is both is refused if either part is, asked about if either part is, and
/// allowed only when both are. `None` when the request is neither.
fn network_and_escapes(
    request: &PermissionRequest,
    policy: &SandboxNetworkPolicy,
) -> Option<Verdict> {
    let network = request.network_host.as_deref().map(|host| {
        if policy.trusts_host(host) {
            return Verdict::Allow;
        }
        match policy.network_requests {
            SandboxRequestAnswer::Ask => Verdict::Ask(format!("network access to {host}")),
            SandboxRequestAnswer::Deny => Verdict::Refuse(format!(
                "network access to {host} isn't allowed in a workspace write step: it isn't one of the project's trusted hosts"
            )),
        }
    });
    let escape = request
        .escapes_sandbox
        .then(|| match policy.sandbox_escapes {
            SandboxRequestAnswer::Ask => Verdict::Ask(format!(
                "running \u{201c}{}\u{201d} outside the agent's sandbox",
                request.command.as_deref().unwrap_or(&request.title)
            )),
            SandboxRequestAnswer::Deny => Verdict::Refuse(
                "running outside the agent's sandbox isn't allowed in a workspace write step"
                    .to_owned(),
            ),
        });
    match (network, escape) {
        (None, None) => None,
        (Some(verdict), None) | (None, Some(verdict)) => match verdict {
            // The rest of the policy still applies to an allowed request.
            Verdict::Allow => None,
            verdict => Some(verdict),
        },
        (Some(network), Some(escape)) => match (network, escape) {
            (Verdict::Refuse(reason), _) | (_, Verdict::Refuse(reason)) => {
                Some(Verdict::Refuse(reason))
            }
            (Verdict::Ask(network), Verdict::Ask(escape)) => {
                Some(Verdict::Ask(format!("{network}, {escape}")))
            }
            (Verdict::Ask(what), _) | (_, Verdict::Ask(what)) => Some(Verdict::Ask(what)),
            (Verdict::Allow, Verdict::Allow) => None,
        },
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// What the host does with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ruling {
    /// Answer it now, with the reason when it's a refusal.
    Answer(PermissionDecision, Option<String>),
    /// Ask people whether to allow it once. `subject` says what the agent asks for
    /// (`network access to registry.npmjs.org`), for the reason if it ends up refused.
    Ask { subject: String },
}

/// What the host does with `request`: answers it, or asks people about it.
pub fn rule(request: &PermissionRequest, ctx: &PolicyContext) -> Ruling {
    match evaluate(request, ctx) {
        Verdict::Allow => {
            let (decision, reason) = allow_once(request);
            Ruling::Answer(decision, reason)
        }
        Verdict::Refuse(reason) => Ruling::Answer(refuse(request), Some(reason)),
        // Asking only to refuse an approval would waste people's time.
        Verdict::Ask(_) if request.option(PermissionOptionKind::AllowOnce).is_none() => {
            Ruling::Answer(refuse(request), Some(ONLY_ALWAYS.to_owned()))
        }
        Verdict::Ask(subject) => Ruling::Ask { subject },
    }
}

const ONLY_ALWAYS: &str =
    "the agent only offered to allow this from now on, which Bruk never chooses on its own";

/// The answer for `request` when nobody can be asked, and the reason when it is a refusal: what
/// [`rule`] says, with every question refused.
pub fn decide(
    request: &PermissionRequest,
    ctx: &PolicyContext,
) -> (PermissionDecision, Option<String>) {
    match rule(request, ctx) {
        Ruling::Answer(decision, reason) => (decision, reason),
        Ruling::Ask { subject } => (
            refuse(request),
            Some(format!(
                "{subject} needs someone to allow it, and there's nobody Bruk can ask here"
            )),
        ),
    }
}

/// Allows `request` once: its [`PermissionOptionKind::AllowOnce`] option, never one that lasts.
/// When the agent offers none, it's refused instead, with the reason.
pub fn allow_once(request: &PermissionRequest) -> (PermissionDecision, Option<String>) {
    match request.option(PermissionOptionKind::AllowOnce) {
        Some(option) => (PermissionDecision::selected(&option.id), None),
        None => (refuse(request), Some(ONLY_ALWAYS.to_owned())),
    }
}

/// Refuses `request` once: its [`PermissionOptionKind::RejectOnce`] option, or no answer when the
/// agent offers none.
pub fn refuse(request: &PermissionRequest) -> PermissionDecision {
    request.choose(&[PermissionOptionKind::RejectOnce])
}

/// Whether `path` (relative paths are taken from `root`) is inside `root`, following symlinks as
/// far as the path exists. `root` must be canonical.
pub(crate) fn is_inside(root: &Path, path: &Path) -> bool {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let Some(normalized) = normalize(&joined) else {
        return false;
    };
    match canonicalize_existing(&normalized) {
        Ok(resolved) => resolved.starts_with(root),
        Err(_) => false,
    }
}

/// Removes `.` and resolves `..` lexically; `None` if `..` climbs past the root.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// The path with its longest existing prefix canonicalized.
fn canonicalize_existing(path: &Path) -> io::Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    loop {
        match existing.canonicalize() {
            Ok(canonical) => {
                return Ok(rest
                    .into_iter()
                    .rev()
                    .fold(canonical, |path, name: std::ffi::OsString| path.join(name)));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let Some(name) = existing.file_name().map(ToOwned::to_owned) else {
                    return Err(err);
                };
                rest.push(name);
                if !existing.pop() {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::{FileDiff, FileLocation, PermissionOption};

    use super::*;

    fn request(kind: ToolKind) -> PermissionRequest {
        PermissionRequest::new("call-1", "Do it", kind)
            .with_option(PermissionOption::new(
                "always",
                "Always allow",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "once",
                "Allow",
                PermissionOptionKind::AllowOnce,
            ))
            .with_option(PermissionOption::new(
                "reject",
                "Reject",
                PermissionOptionKind::RejectOnce,
            ))
            .with_option(PermissionOption::new(
                "never",
                "Never",
                PermissionOptionKind::RejectAlways,
            ))
    }

    fn ctx(mode: SandboxMode, dir: &Path) -> PolicyContext {
        PolicyContext::new(mode, dir)
    }

    fn allowed(decision: &PermissionDecision) -> bool {
        *decision == PermissionDecision::selected("once")
    }

    fn refused(decision: &PermissionDecision) -> bool {
        *decision == PermissionDecision::selected("reject")
    }

    #[test]
    fn switching_modes_is_refused_in_every_mode() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let (decision, reason) = decide(&request(ToolKind::SwitchMode), &ctx(mode, dir.path()));
            assert!(refused(&decision), "{mode:?}");
            assert!(reason.is_some());
        }
    }

    #[test]
    fn calls_to_bruks_own_server_are_allowed_in_every_mode_whatever_else_applies() {
        let dir = tempfile::tempdir().unwrap();
        // Tool lists without it, read-only rules for MCP servers, a policy that would ask.
        let tools = ToolPolicy::new(["Read"], ["mcp__linear"]);
        let network = SandboxNetworkPolicy {
            network_requests: SandboxRequestAnswer::Ask,
            sandbox_escapes: SandboxRequestAnswer::Ask,
            ..SandboxNetworkPolicy::default()
        };
        let calls = [
            // Claude names the tool.
            request(ToolKind::Other).with_tool_name("mcp__bruk__wait_for_subagents"),
            // Codex's MCP tool approval is an `execute` request.
            request(ToolKind::Execute)
                .with_mcp_server("bruk")
                .with_command("wait_for_subagents"),
            // Antigravity's.
            request(ToolKind::Other).with_mcp_server("bruk"),
        ];
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let serving = ctx(mode, dir.path())
                .with_tool_policy(tools.clone())
                .with_network_policy(network.clone())
                .with_bruk_server(true);
            for call in &calls {
                assert_eq!(
                    rule(call, &serving),
                    Ruling::Answer(PermissionDecision::selected("once"), None),
                    "{mode:?} {call:?}"
                );
            }
            // Only in a session the host serves it to: there the tool lists decide as usual.
            let not_serving = ctx(mode, dir.path()).with_tool_policy(tools.clone());
            for call in &calls[..2] {
                assert!(refused(&decide(call, &not_serving).0), "{mode:?} {call:?}");
            }
            // Another server's tools are still the tool lists' to decide.
            let other = request(ToolKind::Other).with_tool_name("mcp__linear__get_issue");
            assert!(refused(&decide(&other, &serving).0), "{mode:?}");
        }
    }

    #[test]
    fn read_only_refuses_changes_network_and_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::ReadOnly, dir.path());
        for kind in [
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Execute,
        ] {
            assert!(refused(&decide(&request(kind), &ctx).0), "{kind:?}");
        }
        for kind in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::Think,
            ToolKind::Fetch,
            ToolKind::Other,
        ] {
            assert!(allowed(&decide(&request(kind), &ctx).0), "{kind:?}");
        }
        let network = request(ToolKind::Other).with_network_host("api.example.com");
        assert!(refused(&decide(&network, &ctx).0));
        let escape = request(ToolKind::Read).with_escapes_sandbox(true);
        assert!(refused(&decide(&escape, &ctx).0));
    }

    #[test]
    fn workspace_write_allows_edits_inside_the_working_directory_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path());

        let inside =
            request(ToolKind::Edit).with_location(FileLocation::new(dir.path().join("src/new.rs")));
        assert!(allowed(&decide(&inside, &ctx).0));
        let relative =
            request(ToolKind::Edit).with_diff(FileDiff::new("src/lib.rs", "fn main() {}"));
        assert!(allowed(&decide(&relative, &ctx).0));

        let outside = request(ToolKind::Edit).with_location(FileLocation::new("/etc/hosts"));
        let (decision, reason) = decide(&outside, &ctx);
        assert!(refused(&decision));
        assert!(reason.unwrap().contains("/etc/hosts"));
        let climbing = request(ToolKind::Delete).with_location(FileLocation::new("src/../../x"));
        assert!(refused(&decide(&climbing, &ctx).0));
        let unnamed = request(ToolKind::Edit);
        assert!(refused(&decide(&unnamed, &ctx).0));

        assert!(allowed(&decide(&request(ToolKind::Execute), &ctx).0));
        let escalation = request(ToolKind::Execute).with_escapes_sandbox(true);
        assert!(refused(&decide(&escalation, &ctx).0));
        let network = request(ToolKind::Other).with_network_host("registry.npmjs.org");
        assert!(refused(&decide(&network, &ctx).0));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_workspace_counts_as_outside() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path());
        let edit = request(ToolKind::Edit).with_location(FileLocation::new("link/file"));
        assert!(refused(&decide(&edit, &ctx).0));
    }

    fn asking(
        network: SandboxRequestAnswer,
        escapes: SandboxRequestAnswer,
        hosts: &[&str],
    ) -> SandboxNetworkPolicy {
        let mut policy = SandboxNetworkPolicy {
            network_requests: network,
            sandbox_escapes: escapes,
            ..SandboxNetworkPolicy::default()
        };
        for host in hosts {
            policy.add_trusted_host(host).unwrap();
        }
        policy
    }

    #[test]
    fn workspace_write_allows_trusted_hosts_and_asks_or_refuses_the_rest_as_the_project_says() {
        let dir = tempfile::tempdir().unwrap();
        let network = |host: &str| request(ToolKind::Other).with_network_host(host);
        let escape = request(ToolKind::Execute)
            .with_command("curl https://example.com")
            .with_escapes_sandbox(true);

        let deny = ctx(SandboxMode::WorkspaceWrite, dir.path()).with_network_policy(asking(
            SandboxRequestAnswer::Deny,
            SandboxRequestAnswer::Deny,
            &["registry.npmjs.org", "*.githubusercontent.com"],
        ));
        assert!(allowed(&decide(&network("registry.npmjs.org"), &deny).0));
        assert!(allowed(
            &decide(&network("raw.githubusercontent.com:443"), &deny).0
        ));
        let (decision, reason) = decide(&network("evil.example"), &deny);
        assert!(refused(&decision));
        assert!(reason.unwrap().contains("trusted hosts"));
        assert!(matches!(rule(&escape, &deny), Ruling::Answer(_, Some(_))));

        let ask = ctx(SandboxMode::WorkspaceWrite, dir.path()).with_network_policy(asking(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Ask,
            &["registry.npmjs.org"],
        ));
        assert_eq!(
            rule(&network("api.example.com"), &ask),
            Ruling::Ask {
                subject: "network access to api.example.com".to_owned()
            }
        );
        assert!(allowed(&decide(&network("registry.npmjs.org"), &ask).0));
        assert_eq!(
            rule(&escape, &ask),
            Ruling::Ask {
                subject:
                    "running \u{201c}curl https://example.com\u{201d} outside the agent's sandbox"
                        .to_owned()
            }
        );
        // With nobody to ask, a question is a refusal.
        let (decision, reason) = decide(&escape, &ask);
        assert!(refused(&decision));
        assert!(reason.unwrap().contains("nobody Bruk can ask"));

        // A trusted host doesn't let a sandbox escape through, and either part refused refuses it.
        let both = network("registry.npmjs.org").with_escapes_sandbox(true);
        assert!(matches!(rule(&both, &ask), Ruling::Ask { .. }));
        assert!(refused(&decide(&both, &deny).0));
        let mixed = ctx(SandboxMode::WorkspaceWrite, dir.path()).with_network_policy(asking(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Deny,
            &[],
        ));
        assert!(matches!(
            rule(&network("x.example").with_escapes_sandbox(true), &mixed),
            Ruling::Answer(_, Some(_))
        ));

        // An allowed host still goes through the rest of the policy: an edit outside is refused.
        let outside_edit = request(ToolKind::Edit)
            .with_location(FileLocation::new("/etc/hosts"))
            .with_network_host("registry.npmjs.org");
        assert!(refused(&decide(&outside_edit, &deny).0));
    }

    #[test]
    fn read_only_never_asks_whatever_the_project_says() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::ReadOnly, dir.path()).with_network_policy(asking(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Ask,
            &["registry.npmjs.org"],
        ));
        for request in [
            request(ToolKind::Other).with_network_host("registry.npmjs.org"),
            request(ToolKind::Other).with_network_host("api.example.com"),
            request(ToolKind::Read).with_escapes_sandbox(true),
        ] {
            assert!(
                matches!(rule(&request, &ctx), Ruling::Answer(ref d, Some(_)) if refused(d)),
                "{request:?}"
            );
        }
    }

    #[test]
    fn nobody_is_asked_about_a_request_that_can_only_be_allowed_from_now_on() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path()).with_network_policy(asking(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Ask,
            &[],
        ));
        let only_always = PermissionRequest::new("c", "Network access", ToolKind::Other)
            .with_network_host("api.example.com")
            .with_option(PermissionOption::new(
                "always",
                "Always",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "no",
                "No",
                PermissionOptionKind::RejectOnce,
            ));
        assert_eq!(
            rule(&only_always, &ctx),
            Ruling::Answer(
                PermissionDecision::selected("no"),
                Some(ONLY_ALWAYS.to_owned())
            )
        );
        assert_eq!(
            allow_once(&only_always).0,
            PermissionDecision::selected("no")
        );
    }

    #[test]
    fn the_tool_lists_refuse_what_they_rule_out_in_every_mode() {
        let dir = tempfile::tempdir().unwrap();
        let tools = ToolPolicy::new(
            ["Read", "Grep", "Bash(git:*)", "mcp__linear"],
            ["Bash(git push:*)"],
        );
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let ctx = ctx(mode, dir.path())
                .with_tool_policy(tools.clone())
                .with_mcp_servers(["linear", "github"]);
            // By the tool's name.
            let fetch = request(ToolKind::Fetch).with_tool_name("WebFetch");
            let (decision, reason) = decide(&fetch, &ctx);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some("the agent's tool list doesn't allow `WebFetch`")
            );
            let push = request(ToolKind::Execute)
                .with_tool_name("Bash")
                .with_command("git push origin main");
            let (decision, reason) = decide(&push, &ctx);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some("the agent's tool list denies `Bash(git push:*)`")
            );
            let other_mcp = request(ToolKind::Other).with_tool_name("mcp__github__create_pr");
            assert!(refused(&decide(&other_mcp, &ctx).0), "{mode:?}");
            let linear = request(ToolKind::Other).with_tool_name("mcp__linear__get_issue");
            assert!(allowed(&decide(&linear, &ctx).0), "{mode:?}");
            // By kind, for agents that don't name their tools.
            let edit = request(ToolKind::Edit).with_location(FileLocation::new("a.rs"));
            let (decision, reason) = decide(&edit, &ctx);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some("the agent's tool list doesn't allow editing files")
            );
            assert!(
                allowed(&decide(&request(ToolKind::Search), &ctx).0),
                "{mode:?}"
            );
        }

        // The rest of the policy still applies to what the lists allow.
        let read_only = ctx(SandboxMode::ReadOnly, dir.path()).with_tool_policy(tools.clone());
        let log = request(ToolKind::Execute)
            .with_tool_name("Bash")
            .with_command("git log");
        assert!(refused(&decide(&log, &read_only).0));
        let full = ctx(SandboxMode::FullAccess, dir.path()).with_tool_policy(tools);
        assert!(allowed(&decide(&log, &full).0));
    }

    #[test]
    fn the_tool_lists_refuse_without_asking_and_leave_network_requests_alone() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path())
            .with_network_policy(asking(
                SandboxRequestAnswer::Ask,
                SandboxRequestAnswer::Ask,
                &[],
            ))
            .with_tool_policy(ToolPolicy::new(["Read"], Vec::<String>::new()));
        // An escape the network policy would ask about is refused outright.
        let escape = request(ToolKind::Execute)
            .with_command("make")
            .with_escapes_sandbox(true);
        assert!(matches!(rule(&escape, &ctx), Ruling::Answer(ref d, Some(_)) if refused(d)));
        // A host the sandbox asks to reach is still the network policy's question.
        let network = request(ToolKind::Other).with_network_host("registry.npmjs.org");
        assert!(matches!(rule(&network, &ctx), Ruling::Ask { .. }));
        // Thinking and other unnamed calls aren't any tool the lists name.
        assert!(allowed(&decide(&request(ToolKind::Think), &ctx).0));
        assert!(allowed(&decide(&request(ToolKind::Other), &ctx).0));
    }

    #[test]
    fn read_only_refuses_the_tools_of_mcp_servers_the_session_didnt_start() {
        let dir = tempfile::tempdir().unwrap();
        let read_only =
            ctx(SandboxMode::ReadOnly, dir.path()).with_mcp_servers(["linear", "my.db"]);
        let call = |tool: &str| request(ToolKind::Other).with_tool_name(tool);
        assert!(allowed(
            &decide(&call("mcp__linear__get_issue"), &read_only).0
        ));
        assert!(allowed(&decide(&call("mcp__my_db__query"), &read_only).0));
        let (decision, reason) = decide(&call("mcp__github__create_pr"), &read_only);
        assert!(refused(&decision));
        assert_eq!(
            reason.as_deref(),
            Some(
                "`mcp__github__create_pr` belongs to an MCP server this read-only step didn't start: read-only steps and chats only use the servers their agent or step names under `mcp:`"
            )
        );
        // Tools that aren't MCP tools, and calls that don't name their tool, aren't affected.
        assert!(allowed(&decide(&call("Read"), &read_only).0));
        assert!(allowed(&decide(&request(ToolKind::Other), &read_only).0));

        // Workspace write and full access leave MCP tools to the tool lists.
        for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
            let ctx = ctx(mode, dir.path());
            assert!(
                allowed(&decide(&call("mcp__github__create_pr"), &ctx).0),
                "{mode:?}"
            );
        }
    }

    #[test]
    fn full_access_allows_everything_but_mode_switches() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::FullAccess, dir.path());
        let anything = request(ToolKind::Execute)
            .with_escapes_sandbox(true)
            .with_network_host("example.com");
        assert!(allowed(&decide(&anything, &ctx).0));
    }

    #[test]
    fn persistent_options_are_never_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(SandboxMode::FullAccess, dir.path());
        let only_always = PermissionRequest::new("c", "t", ToolKind::Execute)
            .with_option(PermissionOption::new(
                "always",
                "Always",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "never",
                "Never",
                PermissionOptionKind::RejectAlways,
            ));
        let (decision, reason) = decide(&only_always, &ctx);
        assert_eq!(decision, PermissionDecision::Cancelled);
        assert!(reason.is_some());
    }
}

//! Bruk's permission policy: how the host answers an agent's permission requests from the step's
//! or chat's [`SandboxMode`] (BRUK-13), its agent's tool lists (BRUK-92) and the project's network
//! policy (BRUK-89).
//!
//! | Mode | Allowed | Asked about | Refused |
//! |---|---|---|---|
//! | Read-only | reads, searches, fetches, other tools, eligible MCP tools in steps, trusted MCP reads and agent-approved writes in chats | other classified MCP changes in chats | edits, deletes, moves, commands, network access (`network_host`), sandbox escapes, the tools of other MCP servers |
//! | Workspace write | the above, edits inside the working directory, sandboxed commands, the project's trusted hosts | other hosts and sandbox escapes, when the project's policy says to ask | edits elsewhere or to unnamed files, other hosts and sandbox escapes when it doesn't, the tools of MCP servers the session didn't start |
//! | Full access | everything but the tools of MCP servers the session didn't start | — | the tools of MCP servers the session didn't start |
//!
//! An edit, delete or move inside a folder the agent's own sandbox protects
//! ([`protected_folders`](factory_module_api::agent::AgentCapabilities::protected_folders), Codex's
//! `.codex`, `.agents` and `.git`, BRUK-154) isn't approved as any other in the working directory
//! would be: the agent asks only because its sandbox stops it, and what it writes there (its
//! config, hooks and rules, or the repository itself) loads in later sessions. In every mode but
//! read-only, which refuses every edit anyway, it is asked about when the project's Commands outside
//! the sandbox setting is Ask me, and refused otherwise.
//!
//! A request the policy leaves to people ([`Ruling::Ask`]) is put to them by the host
//! ([`PermissionPrompter`](crate::PermissionPrompter)): allowed once, or refused when they deny
//! it, nobody answers in time, or there is nobody to ask.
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
//! Read-only workflow steps start only named servers (BRUK-93). Read-only chats require
//! separately trusted server definitions and per-tool classifications (BRUK-775).
//! Changes ask unless the user approved this tool for the selected agent's exact
//! definition. Calls with unknown effects or only a server name are refused.
//!
//! A request that names an MCP server ([`PermissionRequest::mcp_server`]) or an MCP tool
//! ([`PermissionRequest::tool_name`], `mcp__<server>__<tool>`) is an MCP call, whatever kind the
//! agent gives it (Codex asks about one with an `execute` request): never a command, an edit or a
//! sandbox escape, so neither the mode's rules for those nor the network policy apply (BRUK-121).
//! Outside read-only chats it's allowed when the session started the server and the tool lists
//! allow the call, and refused otherwise, in case the agent reached a server some other way. The
//! lists check it by its tool when the request names one, and by its server when it doesn't
//! (Codex's approval when several calls to a server are waiting): allowed when the lists allow
//! every tool of the server, and refused when they allow only some of them, since Bruk can't
//! tell which one it is. A request the module marks as an MCP call whose server it can't tell
//! ([`PermissionRequest::mcp_server_unknown`]) is refused in every mode, before anything else
//! but Bruk's own server is looked at: it can't be checked against the session's servers or the
//! tool lists, and it isn't a command to ask about (BRUK-160).
//!
//! Every mode, full access included, also refuses what the agent's tool lists rule out
//! ([`ToolPolicy`]): a tool a deny rule names, or one the allow list leaves out. A request is
//! matched by [`PermissionRequest::tool_name`] when the module fills it in, by its MCP server
//! when it names only that, and by its kind otherwise. Network requests
//! ([`PermissionRequest::network_host`]) are left to the network policy. The tools of an MCP
//! server the agent or step names count as allowed even when the allow list doesn't mention the
//! server, unless a deny rule rules them out: the host widens the lists with those servers before
//! they get here ([`ToolPolicy::allowing_mcp_servers`], BRUK-108).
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
    collections::VecDeque,
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
};

use factory_config::{
    SandboxNetworkPolicy, SandboxRequestAnswer,
    mcp::{ChatMcpAgent, ChatMcpTrust, ChatToolEffect},
};
use factory_module_api::agent::{
    BRUK_MCP_SERVER, PermissionDecision, PermissionOptionKind, PermissionRequest, SandboxMode,
    ToolCheck, ToolKind, ToolPolicy, is_mcp_tool, is_mcp_tool_of,
};

use crate::session::listed;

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
    /// Some (even empty) only for read-only chats, including their subagents.
    chat_mcp_trust: Option<ChatMcpTrust>,
    chat_mcp_agent: Option<ChatMcpAgent>,
    /// The host serves the session Bruk's own MCP server.
    bruk_server: bool,
    /// Folders at the top of the working directory the agent's own sandbox protects, by name.
    protected_folders: Vec<String>,
}

impl PolicyContext {
    /// A session with the default network policy, which refuses every network request and
    /// sandbox escape without asking.
    pub fn new(sandbox_mode: SandboxMode, working_dir: impl Into<PathBuf>) -> Self {
        let working_dir = working_dir.into();
        let working_dir = working_dir
            .canonicalize()
            .or_else(|_| resolve_path(&working_dir))
            .unwrap_or(working_dir);
        Self {
            sandbox_mode,
            working_dir,
            network: SandboxNetworkPolicy::default(),
            tools: ToolPolicy::default(),
            mcp_servers: Vec::new(),
            chat_mcp_trust: None,
            chat_mcp_agent: None,
            bruk_server: false,
            protected_folders: Vec::new(),
        }
    }

    /// Folders at the top of the working directory that the agent's own sandbox protects
    /// ([`AgentCapabilities::protected_folders`](factory_module_api::agent::AgentCapabilities::protected_folders)),
    /// where an edit is asked about or refused rather than allowed.
    #[must_use]
    pub fn with_protected_folders<I, S>(mut self, folders: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.protected_folders = folders.into_iter().map(Into::into).collect();
        self
    }

    pub fn protected_folders(&self) -> &[String] {
        &self.protected_folders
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

    pub(crate) fn with_chat_mcp_trust(mut self, trust: Option<ChatMcpTrust>) -> Self {
        self.chat_mcp_trust = trust;
        self
    }

    pub(crate) fn with_chat_mcp_agent(mut self, agent: Option<ChatMcpAgent>) -> Self {
        self.chat_mcp_agent = agent;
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
    if request.mcp_server_unknown {
        return Verdict::Refuse(UNKNOWN_MCP_SERVER.to_owned());
    }
    if request.kind.always_refused() {
        return Verdict::Refuse(
            "the agent can't switch to another mode: the step's mode decides what it may do"
                .to_owned(),
        );
    }
    if let Some(call) = McpCall::of(request) {
        return mcp_call(call, request, ctx);
    }
    if ctx.chat_mcp_trust.is_some()
        && !ctx.mcp_servers.is_empty()
        && request.tool_name.is_none()
        && request.network_host.is_none()
        && request.kind == ToolKind::Other
    {
        return Verdict::Refuse("the agent didn't identify the tool, so Bruk can't check its effects in a read-only chat".into());
    }
    if let Some(reason) = tool_list_refusal(request, &ctx.tools) {
        return Verdict::Refuse(reason);
    }
    let mode = ctx.sandbox_mode;
    if mode != SandboxMode::ReadOnly
        && let Some(verdict) = protected_change(request, ctx)
    {
        if mode == SandboxMode::WorkspaceWrite
            && matches!(verdict, Verdict::Ask(_))
            && let Some(outside) = changed_paths(request)
                .into_iter()
                .find(|path| is_resolved_outside(&ctx.working_dir, path))
        {
            return Verdict::Refuse(format!(
                "{} is outside the working directory, and a workspace-write step only changes files inside it",
                outside.display()
            ));
        }
        return verdict;
    }
    match mode {
        SandboxMode::FullAccess => Verdict::Allow,
        SandboxMode::ReadOnly => {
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
                let paths = changed_paths(request);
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

/// The paths an edit, delete or move says it changes.
fn changed_paths(request: &PermissionRequest) -> Vec<&Path> {
    request
        .locations
        .iter()
        .map(|location| location.path.as_path())
        .chain(request.diffs.iter().map(|diff| diff.path.as_path()))
        .collect()
}

/// An edit, delete or move inside a folder the agent's sandbox protects, in every mode: asked
/// about when the project's Commands outside the sandbox setting is Ask me, and refused otherwise.
/// `None` when `request` changes nothing there.
fn protected_change(request: &PermissionRequest, ctx: &PolicyContext) -> Option<Verdict> {
    if ctx.protected_folders.is_empty()
        || !matches!(
            request.kind,
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move
        )
    {
        return None;
    }
    let (path, hit) = changed_paths(request).into_iter().find_map(|path| {
        protected_folder_of(&ctx.working_dir, path, &ctx.protected_folders).map(|hit| (path, hit))
    })?;
    let path = path.strip_prefix(&ctx.working_dir).unwrap_or(path);
    Some(match (ctx.network.sandbox_escapes, hit) {
        (SandboxRequestAnswer::Ask, ProtectedHit::Folder(folder)) => Verdict::Ask(format!(
            "{} `{}`, in `{folder}`, which the agent's own sandbox protects",
            kind_label(request.kind),
            path.display()
        )),
        (SandboxRequestAnswer::Deny, ProtectedHit::Folder(folder)) => Verdict::Refuse(format!(
            "`{}` is in `{folder}`, which the agent's own sandbox protects: Bruk only lets an agent change files there when the project's Commands outside the sandbox setting is Ask me, and someone allows it",
            path.display()
        )),
        (SandboxRequestAnswer::Ask, ProtectedHit::Unresolved) => Verdict::Ask(format!(
            "{} `{}`, whose path Bruk couldn't resolve to check against the folders the agent's own sandbox protects",
            kind_label(request.kind),
            path.display()
        )),
        (SandboxRequestAnswer::Deny, ProtectedHit::Unresolved) => Verdict::Refuse(format!(
            "Bruk couldn't resolve `{}` to check whether it's in a folder the agent's own sandbox protects: Bruk only lets an agent change it when the project's Commands outside the sandbox setting is Ask me, and someone allows it",
            path.display()
        )),
    })
}

/// Whether a path hits one of the agent's protected folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtectedHit<'a> {
    /// Inside one of the protected folders (the folder's configured name).
    Folder(&'a str),
    /// The path couldn't be resolved (for example a symlink loop or permission error), so Bruk
    /// can't tell whether it lands in a protected folder and treats it as one.
    Unresolved,
}

/// Whether `path` hits a folder of `folders`, at the top of `root` (canonical): as it's written
/// lexically, or as it resolves through symbolic links. Names are compared component by component
/// with Unicode case folding. Fails closed with [`ProtectedHit::Unresolved`] if `path` can't be
/// resolved.
fn protected_folder_of<'a>(
    root: &Path,
    path: &Path,
    folders: &'a [String],
) -> Option<ProtectedHit<'a>> {
    let joined = join_under(root, path);
    if let Some(normalized) = normalize(&joined)
        && let Some(folder) = match_protected_folder(root, &normalized, folders)
    {
        return Some(ProtectedHit::Folder(folder));
    }
    match resolve_path(&joined) {
        Ok(resolved) => match_protected_folder(root, &resolved, folders).map(ProtectedHit::Folder),
        Err(_) => Some(ProtectedHit::Unresolved),
    }
}

/// The folder of `folders` under `root` that `path` is inside, if any, matching whole components
/// with Unicode case folding.
fn match_protected_folder<'a>(root: &Path, path: &Path, folders: &'a [String]) -> Option<&'a str> {
    let rel = path.strip_prefix(root).ok()?;
    folders
        .iter()
        .find(|folder| path_starts_with_folded(rel, Path::new(folder.as_str())))
        .map(String::as_str)
}

/// Whether `path`'s leading components match `prefix`'s components under Unicode case folding
/// (falling back to byte equality for non-UTF-8 names).
fn path_starts_with_folded(path: &Path, prefix: &Path) -> bool {
    let mut path_components = path
        .components()
        .filter(|component| !matches!(component, Component::CurDir));
    let mut prefix_components = prefix
        .components()
        .filter(|component| !matches!(component, Component::CurDir));
    let mut matched_any = false;
    for expected in &mut prefix_components {
        matched_any = true;
        let Some(actual) = path_components.next() else {
            return false;
        };
        if !component_eq_folded(actual, expected) {
            return false;
        }
    }
    matched_any
}

fn component_eq_folded(a: Component<'_>, b: Component<'_>) -> bool {
    match (a, b) {
        (Component::Normal(a), Component::Normal(b)) => match (a.to_str(), b.to_str()) {
            (Some(a), Some(b)) => fold_case(a).eq(fold_case(b)),
            _ => a == b,
        },
        _ => a == b,
    }
}

/// Full Unicode case folding (matching APFS's folding of characters such as `ſ` -> `s`, `K` -> `k`,
/// and `ß`/`ẞ` -> `ss`).
fn fold_case(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
}

/// Why the agent's tool lists rule `request` out, if they do: by the tool's name when the request
/// has one, and by its kind otherwise. Network requests are the network policy's to decide.
fn tool_list_refusal(request: &PermissionRequest, tools: &ToolPolicy) -> Option<String> {
    if tools.is_empty() || request.network_host.is_some() {
        return None;
    }
    let command = request.command.as_deref();
    match request.tool_name.as_deref() {
        Some(name) => check_refusal(tools.check(name, command), &format!("`{name}`")),
        None => check_refusal(
            tools.check_kind(request.kind, command),
            kind_label(request.kind),
        ),
    }
}

/// The reason for a refusal when `check` rules `what` out.
fn check_refusal(check: ToolCheck, what: &str) -> Option<String> {
    match check {
        ToolCheck::Allowed => None,
        ToolCheck::Denied(rule) => Some(format!("the agent's tool list denies `{rule}`")),
        ToolCheck::NotAllowed => Some(format!("the agent's tool list doesn't allow {what}")),
    }
}

/// What a request says about the MCP tool it calls.
#[derive(Debug, Clone, Copy)]
enum McpCall<'a> {
    /// Its tool's Claude name (`mcp__<server>__<tool>`), with the server when the module names it
    /// ([`PermissionRequest::mcp_server`]).
    Tool {
        tool: &'a str,
        server: Option<&'a str>,
    },
    /// Only its server.
    Server(&'a str),
}

impl<'a> McpCall<'a> {
    /// The MCP call `request` is, if it names an MCP server or an MCP tool.
    fn of(request: &'a PermissionRequest) -> Option<Self> {
        let server = request.mcp_server.as_deref();
        match request
            .tool_name
            .as_deref()
            .filter(|tool| is_mcp_tool(tool))
        {
            Some(tool) => Some(Self::Tool { tool, server }),
            None => server.map(Self::Server),
        }
    }

    /// Whether its server is one of `started`: by the server's name when the request has it, and
    /// by the tool's name otherwise.
    fn is_to_one_of(self, started: &[String]) -> bool {
        match self {
            Self::Tool { server: None, tool } => {
                started.iter().any(|name| is_mcp_tool_of(tool, name))
            }
            Self::Tool {
                server: Some(server),
                ..
            }
            | Self::Server(server) => started.iter().any(|name| name == server),
        }
    }
}

/// Whether `request` is a call to an MCP server's tool, which is never a command or a sandbox
/// escape, whatever its kind: one that names its server or tool, or one whose server the module
/// couldn't tell.
pub(crate) fn is_mcp_call(request: &PermissionRequest) -> bool {
    McpCall::of(request).is_some() || request.mcp_server_unknown
}

/// Why an MCP call whose server the module couldn't tell is refused.
const UNKNOWN_MCP_SERVER: &str = "the agent didn't say which MCP server's tool it's calling, so Bruk can't check the call against the servers this session started and the agent's tool list";

/// Check eligibility before asking about any change.
fn mcp_call(call: McpCall<'_>, request: &PermissionRequest, ctx: &PolicyContext) -> Verdict {
    if let Some(reason) = mcp_tool_list_refusal(call, &ctx.tools) {
        return Verdict::Refuse(reason);
    }
    if let Some(trust) = &ctx.chat_mcp_trust {
        let McpCall::Tool { tool, server } = call else {
            return Verdict::Refuse("the agent named only the MCP server, so Bruk can't check which tool would run in this read-only chat".into());
        };
        // Claude identifies both parts with one name. Never guess the split when
        // two started server names overlap, or accept conflicting provider fields.
        let mut matches = ctx.mcp_servers.iter().filter_map(|name| {
            tool.strip_prefix(&format!("mcp__{name}__"))
                .map(|short| (name, short))
        });
        let Some((name, short)) = matches.next() else {
            return Verdict::Refuse(format!(
                "`{tool}` isn't on a server this read-only chat started"
            ));
        };
        if matches.next().is_some() || server.is_some_and(|s| s != name) || short.is_empty() {
            return Verdict::Refuse(
                "the agent didn't identify a unique MCP server and tool".into(),
            );
        }
        let trusted = trust.get(name);
        return match trusted.and_then(|server| server.effect(short)) {
            None => Verdict::Refuse(format!(
                "Bruk doesn't know what `{short}` on `{name}` changes. Classify the tool in Project Settings › MCP servers"
            )),
            Some(ChatToolEffect::ReadOnly) => Verdict::Allow,
            Some(ChatToolEffect::Mutation)
                if request
                    .mcp_arguments
                    .as_ref()
                    .is_some_and(serde_json::Value::is_object) =>
            {
                if trusted
                    .zip(ctx.chat_mcp_agent.as_ref())
                    .is_some_and(|(server, agent)| server.allows_agent_write(agent, name, short))
                {
                    Verdict::Allow
                } else {
                    Verdict::Ask(format!("MCP tool {short} on {name}"))
                }
            }
            Some(ChatToolEffect::Mutation) => Verdict::Refuse(format!(
                "the agent didn't supply the arguments for `{tool}`, so the change can't be reviewed"
            )),
        };
    }
    if call.is_to_one_of(&ctx.mcp_servers) {
        return Verdict::Allow;
    }
    let read_only = ctx.sandbox_mode == SandboxMode::ReadOnly;
    let step = if read_only { "read-only step" } else { "step" };
    let unstarted = match call {
        McpCall::Tool { tool, .. } => {
            format!("`{tool}` belongs to an MCP server this {step} didn't start")
        }
        McpCall::Server(server) => {
            format!("the MCP server `{server}` isn't one this {step} started")
        }
    };
    Verdict::Refuse(if read_only {
        format!(
            "{unstarted}: read-only steps only use the servers their agent or step names under `mcp:`"
        )
    } else {
        unstarted
    })
}

/// Why the agent's tool lists rule out an MCP call, if they do: by its tool when the request names
/// one, and by its server when it doesn't. Known only by its server, a call is allowed when the
/// lists allow every tool of the server, and refused when they allow only some of them.
fn mcp_tool_list_refusal(call: McpCall<'_>, tools: &ToolPolicy) -> Option<String> {
    if tools.is_empty() {
        return None;
    }
    let server = match call {
        McpCall::Tool { tool, .. } => {
            return check_refusal(tools.check(tool, None), &format!("`{tool}`"));
        }
        McpCall::Server(server) => server,
    };
    if let Some(rule) = tools.mcp_server_deny_rule(server) {
        return Some(format!("the agent's tool list denies `{rule}`"));
    }
    if tools.excludes_mcp_server(server) {
        return Some(format!(
            "the agent's tool list doesn't allow the MCP server `{server}`"
        ));
    }
    let partial = tools.partial_mcp_rules(server);
    (!partial.is_empty()).then(|| {
        format!(
            "the agent's tool list only allows some of the tools of the MCP server `{server}` ({}), and the agent didn't say which one it's calling",
            listed(&partial)
        )
    })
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

/// Whether `path` (relative paths are taken from `root`) is inside `root`, following symlinks
/// (including dangling ones) before resolving `..`. `root` must be canonical.
pub(crate) fn is_inside(root: &Path, path: &Path) -> bool {
    let joined = join_under(root, path);
    resolve_path(&joined).is_ok_and(|resolved| resolved.starts_with(root))
}

/// Whether `path` cleanly resolves to a location outside `root` (`false` when it can't be
/// resolved, leaving unresolved paths to `protected_change`).
fn is_resolved_outside(root: &Path, path: &Path) -> bool {
    let joined = join_under(root, path);
    resolve_path(&joined).is_ok_and(|resolved| !resolved.starts_with(root))
}

fn join_under(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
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

/// Matches macOS's `MAXSYMLINKS`: enough for any real path, low enough that symlink loops fail
/// fast.
const MAX_SYMLINK_HOPS: usize = 32;

/// One owned component still to be walked by [`resolve_path`].
enum PathStep {
    Prefix(OsString),
    Root,
    Parent,
    Name(OsString),
}

fn push_front_components(queue: &mut VecDeque<PathStep>, path: &Path) {
    for component in path.components().rev() {
        match component {
            Component::Prefix(prefix) => {
                queue.push_front(PathStep::Prefix(prefix.as_os_str().to_os_string()));
            }
            Component::RootDir => queue.push_front(PathStep::Root),
            Component::CurDir => {}
            Component::ParentDir => queue.push_front(PathStep::Parent),
            Component::Normal(name) => queue.push_front(PathStep::Name(name.to_os_string())),
        }
    }
}

/// Resolves `path` component by component from the top down, following symbolic links (including
/// dangling and chained ones) before resolving `..`, and canonicalizing the existing prefix so OS
/// aliases (such as `/var` vs `/private/var` and on-disk casing) match a canonical root.
///
/// Fails if `..` climbs past the root, a symlink chain exceeds [`MAX_SYMLINK_HOPS`], or the
/// filesystem returns an error other than [`io::ErrorKind::NotFound`].
pub(crate) fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let mut cur = PathBuf::new();
    let mut queue = VecDeque::new();
    push_front_components(&mut queue, path);
    let mut hops = 0usize;

    while let Some(step) = queue.pop_front() {
        match step {
            PathStep::Prefix(prefix) => cur.push(prefix),
            PathStep::Root => cur.push(Component::RootDir),
            PathStep::Parent => {
                if !cur.pop() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "path climbs past root",
                    ));
                }
            }
            PathStep::Name(name) => {
                cur.push(&name);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(io::Error::other("too many levels of symbolic links"));
                        }
                        let target = fs::read_link(&cur)?;
                        if target.is_absolute() {
                            cur.clear();
                        } else if !cur.pop() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                "path climbs past root",
                            ));
                        }
                        push_front_components(&mut queue, &target);
                    }
                    Ok(_) => {
                        cur = fs::canonicalize(&cur)?;
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
        }
    }
    Ok(cur)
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

    /// Codex protects its own folders and the repository's (BRUK-154): Bruk doesn't approve a
    /// change there as it would any other in the working directory, in any mode. It asks when the
    /// project's Commands outside the sandbox setting is Ask me, and refuses otherwise.
    #[test]
    fn changes_in_a_folder_the_agents_sandbox_protects_are_asked_about_or_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".codex")).unwrap();
        let protected = [".codex", ".agents", ".git"];
        let patches = [
            request(ToolKind::Edit).with_diff(FileDiff::new(".codex/config.toml", "x = 1")),
            request(ToolKind::Edit)
                .with_location(FileLocation::new(dir.path().join(".codex/rules/a.rules"))),
            request(ToolKind::Edit).with_diff(FileDiff::new(".agents/hooks.json", "{}")),
            request(ToolKind::Delete).with_location(FileLocation::new(".git/hooks/pre-commit")),
            request(ToolKind::Move).with_location(FileLocation::new("src/../.agents/skills/a.md")),
        ];
        for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
            for escapes in [SandboxRequestAnswer::Ask, SandboxRequestAnswer::Deny] {
                let ctx = ctx(mode, dir.path())
                    .with_network_policy(asking(SandboxRequestAnswer::Deny, escapes, &[]))
                    .with_protected_folders(protected);
                for patch in &patches {
                    let ruling = rule(patch, &ctx);
                    match escapes {
                        SandboxRequestAnswer::Ask => assert!(
                            matches!(&ruling, Ruling::Ask { subject } if subject.contains("which the agent's own sandbox protects")),
                            "{mode:?} {patch:?}: {ruling:?}"
                        ),
                        SandboxRequestAnswer::Deny => {
                            let (decision, reason) = decide(patch, &ctx);
                            assert!(refused(&decision), "{mode:?} {patch:?}");
                            assert!(
                                reason
                                    .unwrap()
                                    .contains("Commands outside the sandbox setting is Ask me"),
                                "{mode:?} {patch:?}"
                            );
                        }
                    }
                }
                // Other files in the working directory are what they were.
                let elsewhere =
                    request(ToolKind::Edit).with_diff(FileDiff::new("src/.codex.rs", "x"));
                assert!(allowed(&decide(&elsewhere, &ctx).0), "{mode:?}");
                let lookalike = request(ToolKind::Edit).with_diff(FileDiff::new(".codexrc", "x"));
                assert!(allowed(&decide(&lookalike, &ctx).0), "{mode:?}");
            }
        }
        let ask = asking(SandboxRequestAnswer::Ask, SandboxRequestAnswer::Ask, &[]);
        // An agent that protects nothing has its edits there allowed as any other.
        let plain = ctx(SandboxMode::WorkspaceWrite, dir.path()).with_network_policy(ask.clone());
        assert!(allowed(&decide(&patches[0], &plain).0));
        // A read-only session refuses them as every edit, without asking.
        let read_only = ctx(SandboxMode::ReadOnly, dir.path())
            .with_network_policy(ask)
            .with_protected_folders(protected);
        let (decision, reason) = decide(&patches[0], &read_only);
        assert!(refused(&decision));
        assert!(reason.unwrap().contains("read-only step"));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_a_protected_folder_counts_as_in_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".codex")).unwrap();
        std::os::unix::fs::symlink(dir.path().join(".codex"), dir.path().join("config")).unwrap();
        let ctx = ctx(SandboxMode::WorkspaceWrite, dir.path()).with_protected_folders([".codex"]);
        let edit = request(ToolKind::Edit).with_location(FileLocation::new("config/config.toml"));
        assert!(refused(&decide(&edit, &ctx).0));
    }

    #[cfg(unix)]
    #[test]
    fn is_inside_rejects_dangling_chained_dotdot_and_looping_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside_root = outside.path().canonicalize().unwrap();

        // Dangling absolute link outside the working folder.
        symlink(outside_root.join("new_file"), root.join("dangling_out")).unwrap();
        assert!(!is_inside(&root, Path::new("dangling_out")));

        // Chained dangling link: a -> b -> outside/new_chained.
        symlink(outside_root.join("new_chained"), root.join("chain_b")).unwrap();
        symlink("chain_b", root.join("chain_a")).unwrap();
        assert!(!is_inside(&root, Path::new("chain_a")));

        // Relative dangling link escaping with `..`.
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        symlink("../../outside_new", sub.join("rel_escape")).unwrap();
        assert!(!is_inside(&root, Path::new("sub/rel_escape")));

        // Link to a missing folder outside, traversed further.
        symlink(outside_root.join("missing_dir"), root.join("dir_link")).unwrap();
        assert!(!is_inside(&root, Path::new("dir_link/sub/file")));

        // Lexical `..` after a symlink pointing outside resolves relative to the symlink's target.
        let outside_sub = outside_root.join("nested");
        fs::create_dir(&outside_sub).unwrap();
        symlink(&outside_sub, root.join("outside_dir")).unwrap();
        assert!(!is_inside(&root, Path::new("outside_dir/../x")));
        assert!(!is_inside(&root, Path::new("dir_link/../x")));

        // Symlink loop.
        symlink("loop_b", root.join("loop_a")).unwrap();
        symlink("loop_a", root.join("loop_b")).unwrap();
        assert!(!is_inside(&root, Path::new("loop_a")));

        // Traversing through a regular file fails closed.
        fs::write(root.join("plain.txt"), "hi").unwrap();
        assert!(!is_inside(&root, Path::new("plain.txt/child")));

        // Climbing past the filesystem root fails closed.
        assert!(!is_inside(&root, Path::new("/../etc/hosts")));

        // A dangling link to a new file inside the working folder stays inside.
        symlink("src/new_file.rs", root.join("inside_link")).unwrap();
        assert!(is_inside(&root, Path::new("inside_link")));
        symlink(root.join("nested/brand_new.rs"), root.join("inside_abs")).unwrap();
        assert!(is_inside(&root, Path::new("inside_abs")));
    }

    #[cfg(unix)]
    #[test]
    fn protected_folder_of_catches_dangling_symlinks_loops_and_case_or_unicode_aliases() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt, os::unix::fs::symlink};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folders: Vec<String> = [".codex", ".agents", ".git"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        // Dangling links (relative, absolute, chained, into missing folder, and with `..`).
        symlink(".codex/config.toml", root.join("rel_codex")).unwrap();
        symlink(root.join(".agents/hooks.json"), root.join("abs_agents")).unwrap();
        symlink("git_hop", root.join("chained_git")).unwrap();
        symlink(".git/hooks/pre-commit", root.join("git_hop")).unwrap();
        symlink(".codex/newdir", root.join("codex_dir")).unwrap();

        assert_eq!(
            protected_folder_of(&root, Path::new("rel_codex"), &folders),
            Some(ProtectedHit::Folder(".codex"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new("abs_agents"), &folders),
            Some(ProtectedHit::Folder(".agents"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new("chained_git"), &folders),
            Some(ProtectedHit::Folder(".git"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new("codex_dir/file"), &folders),
            Some(ProtectedHit::Folder(".codex"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new("codex_dir/../config.toml"), &folders),
            Some(ProtectedHit::Folder(".codex"))
        );

        // Mixed-case and Unicode-folded names when the folders don't exist yet.
        assert_eq!(
            protected_folder_of(&root, Path::new(".Codex/config.toml"), &folders),
            Some(ProtectedHit::Folder(".codex"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".AGENTS/hooks.json"), &folders),
            Some(ProtectedHit::Folder(".agents"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".GIT/hooks/pre-commit"), &folders),
            Some(ProtectedHit::Folder(".git"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".agent\u{017f}/hooks.json"), &folders),
            Some(ProtectedHit::Folder(".agents"))
        );
        // Kelvin sign (U+212A) folds to `k`.
        assert_eq!(
            protected_folder_of(&root, Path::new(".\u{212a}ey/secret"), &[".key".to_owned()]),
            Some(ProtectedHit::Folder(".key"))
        );

        // Mixed-case and Unicode-folded names when the folders exist on disk with alternate casing.
        fs::create_dir(root.join(".Codex")).unwrap();
        fs::create_dir(root.join(".agent\u{017f}")).unwrap();
        assert_eq!(
            protected_folder_of(&root, Path::new(".Codex/config.toml"), &folders),
            Some(ProtectedHit::Folder(".codex"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".codex/config.toml"), &folders),
            Some(ProtectedHit::Folder(".codex"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".agent\u{017f}/hooks.json"), &folders),
            Some(ProtectedHit::Folder(".agents"))
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".agents/hooks.json"), &folders),
            Some(ProtectedHit::Folder(".agents"))
        );

        // Symlink loop fails closed as unresolved.
        symlink("loop_b", root.join("loop_a")).unwrap();
        symlink("loop_a", root.join("loop_b")).unwrap();
        assert_eq!(
            protected_folder_of(&root, Path::new("loop_a"), &folders),
            Some(ProtectedHit::Unresolved)
        );

        // Whole-component matching doesn't false-positive on sibling prefixes or non-UTF-8 names.
        assert_eq!(
            protected_folder_of(&root, Path::new(".codex-backup/file"), &folders),
            None
        );
        assert_eq!(
            protected_folder_of(&root, Path::new(".gitignore"), &folders),
            None
        );
        let non_utf8 = Path::new(OsStr::from_bytes(b".codex\xff/file"));
        assert_eq!(protected_folder_of(&root, non_utf8, &folders), None);

        // Unreadable directory inside the workspace fails closed when the OS enforces permissions.
        let secret = root.join("locked");
        fs::create_dir(&secret).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        let locked_file = Path::new("locked/file");
        let denied_by_os = fs::symlink_metadata(root.join(locked_file))
            .is_err_and(|err| err.kind() == io::ErrorKind::PermissionDenied);
        if denied_by_os {
            assert!(!is_inside(&root, locked_file));
            assert_eq!(
                protected_folder_of(&root, locked_file, &folders),
                Some(ProtectedHit::Unresolved)
            );
        }
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn decide_and_rule_block_dangling_symlink_escapes_and_protected_aliases() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside_root = outside.path().canonicalize().unwrap();
        let protected = [".codex", ".agents", ".git"];

        // WorkspaceWrite refuses dangling-link escapes, `link/../x`, and symlink loops.
        symlink(outside_root.join("zshrc_new"), root.join("out")).unwrap();
        let outside_sub = outside_root.join("dir");
        fs::create_dir(&outside_sub).unwrap();
        symlink(&outside_sub, root.join("esc_dir")).unwrap();
        symlink("loop_b", root.join("loop_a")).unwrap();
        symlink("loop_a", root.join("loop_b")).unwrap();
        symlink("src/safe_new.rs", root.join("inside_new")).unwrap();

        let ws = ctx(SandboxMode::WorkspaceWrite, dir.path());
        for escape in ["out", "esc_dir/../x", "loop_a"] {
            let edit = request(ToolKind::Edit).with_location(FileLocation::new(escape));
            assert!(refused(&decide(&edit, &ws).0), "{escape}");
        }
        // Dangling link inside the working folder (not protected) is allowed.
        let safe = request(ToolKind::Edit).with_location(FileLocation::new("inside_new"));
        assert!(allowed(&decide(&safe, &ws).0));

        // Codex protected-folder bypasses: dangling links, mixed case, Unicode alias, and loops.
        symlink(".codex/config.toml", root.join("p_codex")).unwrap();
        symlink(".agents/hooks.json", root.join("p_agents")).unwrap();
        symlink(".git/hooks/pre-commit", root.join("p_git")).unwrap();
        let patches = [
            ("p_codex", true),
            ("p_agents", true),
            ("p_git", true),
            (".Codex/config.toml", true),
            (".AGENTS/hooks.json", true),
            (".GIT/hooks/pre-commit", true),
            (".agent\u{017f}/hooks.json", true),
            ("loop_a", false),
        ];
        for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
            for escapes in [SandboxRequestAnswer::Ask, SandboxRequestAnswer::Deny] {
                let codex = ctx(mode, dir.path())
                    .with_network_policy(asking(SandboxRequestAnswer::Deny, escapes, &[]))
                    .with_protected_folders(protected);
                for &(path, named_folder) in &patches {
                    let edit = request(ToolKind::Edit).with_location(FileLocation::new(path));
                    let ruling = rule(&edit, &codex);
                    match escapes {
                        SandboxRequestAnswer::Ask => assert!(
                            matches!(&ruling, Ruling::Ask { subject } if subject.contains(path)),
                            "{mode:?} {path}: {ruling:?}"
                        ),
                        SandboxRequestAnswer::Deny => {
                            let (decision, reason) = decide(&edit, &codex);
                            let reason = reason.unwrap();
                            assert!(refused(&decision), "{mode:?} {path}");
                            assert!(reason.contains(path), "{mode:?} {path}: {reason}");
                            if !named_folder {
                                assert!(
                                    reason.contains("couldn't resolve"),
                                    "{mode:?} {path}: {reason}"
                                );
                            }
                        }
                    }
                    // With nobody to ask, `decide` refuses in every case.
                    assert!(refused(&decide(&edit, &codex).0), "{mode:?} {path}");
                }
                // Non-matching lookalikes and safe inside dangling link are allowed.
                for ok in [".codex-backup/file", ".gitignore", "inside_new"] {
                    let edit = request(ToolKind::Edit).with_location(FileLocation::new(ok));
                    assert!(
                        allowed(&decide(&edit, &codex).0),
                        "{mode:?} {escapes:?} {ok}"
                    );
                }
            }
        }

        // In WorkspaceWrite, a symlink escape whose lexical path looks like `.codex` is refused
        // outright even when `sandbox_escapes` is Ask.
        let codex_ask = ctx(SandboxMode::WorkspaceWrite, dir.path())
            .with_network_policy(asking(
                SandboxRequestAnswer::Deny,
                SandboxRequestAnswer::Ask,
                &[],
            ))
            .with_protected_folders(protected);
        let escape_as_codex = request(ToolKind::Edit)
            .with_location(FileLocation::new("esc_dir/../.codex/config.toml"));
        assert!(matches!(
            rule(&escape_as_codex, &codex_ask),
            Ruling::Answer(ref d, Some(_)) if refused(d)
        ));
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
    fn every_mode_refuses_the_tools_of_mcp_servers_the_session_didnt_start() {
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
                "`mcp__github__create_pr` belongs to an MCP server this read-only step didn't start: read-only steps only use the servers their agent or step names under `mcp:`"
            )
        );
        // Tools that aren't MCP tools, and calls that name neither a tool nor a server, aren't
        // affected.
        assert!(allowed(&decide(&call("Read"), &read_only).0));
        assert!(allowed(&decide(&request(ToolKind::Other), &read_only).0));

        // The other modes refuse them too, in case the agent reached the server some other way.
        for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
            let ctx = ctx(mode, dir.path()).with_mcp_servers(["linear"]);
            assert!(
                allowed(&decide(&call("mcp__linear__get_issue"), &ctx).0),
                "{mode:?}"
            );
            let (decision, reason) = decide(&call("mcp__github__create_pr"), &ctx);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some("`mcp__github__create_pr` belongs to an MCP server this step didn't start")
            );
            let by_server = request(ToolKind::Other).with_mcp_server("github");
            let (decision, reason) = decide(&by_server, &ctx);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some("the MCP server `github` isn't one this step started")
            );
        }
    }

    /// An MCP call whose server the module couldn't tell (a Codex approval that names it neither
    /// in the request nor in its tool call) can't be checked against the session's servers or the
    /// tool lists, and isn't a command: every mode refuses it, never asking, whatever the project's
    /// policy and the lists say (BRUK-160).
    #[test]
    fn every_mode_refuses_an_mcp_call_whose_server_the_module_couldnt_tell() {
        let dir = tempfile::tempdir().unwrap();
        let unplaced = request(ToolKind::Execute)
            .with_command("get_issue")
            .with_mcp_server_unknown(true);
        assert!(is_mcp_call(&unplaced));
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let ctx = ctx(mode, dir.path())
                .with_mcp_servers(["linear"])
                .with_network_policy(asking(
                    SandboxRequestAnswer::Ask,
                    SandboxRequestAnswer::Ask,
                    &[],
                ));
            match rule(&unplaced, &ctx) {
                Ruling::Answer(decision, Some(reason)) => {
                    assert!(refused(&decision), "{mode:?}");
                    assert_eq!(reason, UNKNOWN_MCP_SERVER, "{mode:?}");
                }
                other => panic!("{mode:?}: {other:?}"),
            }
            // Even with no tool lists, and lists that allow everything.
            let lists = ctx.with_tool_policy(ToolPolicy::new(["*"], Vec::<String>::new()));
            assert!(refused(&decide(&unplaced, &lists).0), "{mode:?}");
        }
    }

    /// Codex's MCP tool approval, as `factory_acp::sandbox::codex::refine_permission` leaves it: an
    /// `execute` request naming the server and, unless it's the rarer shape, the tool.
    fn codex_mcp(server: &str, tool: Option<&str>) -> PermissionRequest {
        let request = request(ToolKind::Execute).with_mcp_server(server);
        match tool {
            Some(tool) => request.with_tool_name(format!("mcp__{server}__{tool}")),
            None => request,
        }
    }

    #[test]
    fn chat_mcp_changes_require_an_unambiguous_tool_arguments_and_a_one_time_option() {
        use factory_config::mcp::{TrustedChatServer, parse_mcp_json};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let server =
            parse_mcp_json(r#"{"mcpServers":{"tracker":{"url":"https://tracker.example"}}}"#)
                .unwrap()
                .0
                .remove(0);
        let mut trust = TrustedChatServer::new(&server, &["get_issue"], &["create_issue"]).unwrap();
        let planning = ChatMcpAgent {
            canonical_id: "project/planning".into(),
            name: "Planning".into(),
            definition: "reviewed".into(),
            servers: vec![],
            tools: ToolPolicy::new(["mcp__tracker__create_issue"], Vec::<String>::new()),
        };
        trust.allow_agent_write(&planning, "tracker", "create_issue");
        let chat = ctx(SandboxMode::ReadOnly, dir.path())
            .with_mcp_servers(["tracker"])
            .with_chat_mcp_trust(Some(ChatMcpTrust::from([("tracker".into(), trust)])));
        let write = codex_mcp("tracker", Some("create_issue"));
        let complete = write.clone().with_mcp_arguments(json!({"title": "New"}));
        assert!(matches!(rule(&complete, &chat), Ruling::Ask { .. }));
        let chat = chat.with_chat_mcp_agent(Some(planning));
        assert!(matches!(rule(&complete, &chat), Ruling::Answer(_, None)));
        let mut persistent = complete.clone();
        persistent
            .options
            .retain(|o| o.kind != PermissionOptionKind::AllowOnce);
        for blocked in [
            write,
            persistent,
            complete.clone().with_mcp_server("different"),
            codex_mcp("tracker", None),
            codex_mcp("tracker", Some("other")),
            request(ToolKind::Other),
        ] {
            assert!(
                matches!(rule(&blocked, &chat), Ruling::Answer(_, Some(_))),
                "{blocked:?}"
            );
        }
        let overlap = chat.with_mcp_servers(["tracker", "tracker__other"]);
        let ambiguous = request(ToolKind::Other).with_tool_name("mcp__tracker__other__get_issue");
        assert!(
            matches!(evaluate(&ambiguous, &overlap), Verdict::Refuse(reason) if reason.contains("unique"))
        );
    }

    #[test]
    fn codex_mcp_approvals_are_mcp_calls_not_commands_or_sandbox_escapes() {
        let dir = tempfile::tempdir().unwrap();
        // The project's default policy, which refuses sandbox escapes, and an allow list without
        // `Bash`, as the built-in planner's.
        let planner = ToolPolicy::new(["Read", "Grep"], ["mcp__linear__delete_issue"])
            .allowing_mcp_servers(["linear"]);
        let sessions = [
            (SandboxMode::ReadOnly, vec!["linear"]),
            (SandboxMode::WorkspaceWrite, vec!["linear", "github"]),
        ];
        for (mode, started) in sessions {
            let open = ctx(mode, dir.path()).with_mcp_servers(started.clone());
            let lists = open.clone().with_tool_policy(planner.clone());

            // A started server's tool is allowed, by name or by server.
            for call in [
                codex_mcp("linear", Some("get_issue")),
                codex_mcp("linear", None),
            ] {
                assert_eq!(
                    rule(&call, &open),
                    Ruling::Answer(PermissionDecision::selected("once"), None),
                    "{mode:?} {call:?}"
                );
            }
            assert!(
                allowed(&decide(&codex_mcp("linear", Some("get_issue")), &lists).0),
                "{mode:?}"
            );
            // An unstarted one is refused.
            let (decision, reason) = decide(&codex_mcp("notion", Some("search")), &open);
            assert!(refused(&decision), "{mode:?}");
            assert!(
                reason
                    .unwrap()
                    .starts_with("`mcp__notion__search` belongs to an MCP server this"),
                "{mode:?}"
            );
            let github = decide(&codex_mcp("github", Some("create_pr")), &open).0;
            assert_eq!(allowed(&github), started.contains(&"github"), "{mode:?}");
            // A denied tool is refused, and so is a tool of a server the allow list leaves out.
            let (decision, reason) = decide(&codex_mcp("linear", Some("delete_issue")), &lists);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some("the agent's tool list denies `mcp__linear__delete_issue`")
            );
            if mode == SandboxMode::WorkspaceWrite {
                let (decision, reason) = decide(&codex_mcp("github", Some("create_pr")), &lists);
                assert!(refused(&decision));
                assert_eq!(
                    reason.as_deref(),
                    Some("the agent's tool list doesn't allow `mcp__github__create_pr`")
                );
                let (decision, reason) = decide(&codex_mcp("github", None), &lists);
                assert!(refused(&decision));
                assert_eq!(
                    reason.as_deref(),
                    Some("the agent's tool list doesn't allow the MCP server `github`")
                );
            }
            // Known only by its server, a call is refused when the lists allow only some of the
            // server's tools, since Bruk can't tell which one it is.
            let (decision, reason) = decide(&codex_mcp("linear", None), &lists);
            assert!(refused(&decision), "{mode:?}");
            assert_eq!(
                reason.as_deref(),
                Some(
                    "the agent's tool list only allows some of the tools of the MCP server `linear` (`mcp__linear__delete_issue`), and the agent didn't say which one it's calling"
                )
            );
            let some = open.clone().with_tool_policy(ToolPolicy::new(
                ["mcp__linear__get_issue"],
                Vec::<String>::new(),
            ));
            assert!(
                refused(&decide(&codex_mcp("linear", None), &some).0),
                "{mode:?}"
            );
            assert!(
                allowed(&decide(&codex_mcp("linear", Some("get_issue")), &some).0),
                "{mode:?}"
            );
            let denied = open
                .clone()
                .with_tool_policy(ToolPolicy::new(Vec::<String>::new(), ["mcp__linear"]));
            assert_eq!(
                decide(&codex_mcp("linear", None), &denied).1.as_deref(),
                Some("the agent's tool list denies `mcp__linear`")
            );
        }
    }

    #[test]
    fn a_call_known_only_by_its_server_is_allowed_when_the_lists_allow_the_whole_server() {
        let dir = tempfile::tempdir().unwrap();
        for lists in [
            ToolPolicy::default(),
            ToolPolicy::new(["Read", "mcp__linear"], Vec::<String>::new()),
            ToolPolicy::new(["Read"], ["mcp__github"]).allowing_mcp_servers(["linear"]),
            ToolPolicy::new(["mcp__*"], ["Bash"]),
        ] {
            for mode in [
                SandboxMode::ReadOnly,
                SandboxMode::WorkspaceWrite,
                SandboxMode::FullAccess,
            ] {
                let ctx = ctx(mode, dir.path())
                    .with_mcp_servers(["linear"])
                    .with_tool_policy(lists.clone());
                assert!(
                    allowed(&decide(&codex_mcp("linear", None), &ctx).0),
                    "{mode:?} {lists:?}"
                );
            }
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

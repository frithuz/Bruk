//! How Claude, Codex and Antigravity are held to their Bruk agent's tool lists (`tools.allow` and
//! `tools.deny`, a [`ToolPolicy`]) (BRUK-92).
//!
//! The host refuses every permission request the lists rule out, by the tool's Claude name when
//! the request has one and by its kind otherwise. What an agent does without asking needs the
//! agent's own help, and what it can't be held to goes in a warning when the session starts
//! ([`AcpAdapter::tool_policy_warning`](crate::client::AcpAdapter::tool_policy_warning)):
//!
//! | | Claude | Codex | Antigravity |
//! |---|---|---|---|
//! | Names its tools in permission requests | yes (`_meta.claudeCode.toolName`) | MCP tools only, from the tool call before the request; its rarer approval names only the server ([`codex::refine_permission`](crate::sandbox::codex::refine_permission)) | MCP tools only (`_meta.mcp`, [`antigravity::refine_permission`](crate::sandbox::antigravity::refine_permission)) |
//! | Asks first about | MCP tools, and the rest as the lists need ([`claude::denied_tools`], [`claude::commands_must_ask`]) | edits in read-only steps, commands that leave its sandbox ([`codex_asks_first`]), and MCP tools, except in full access | edits, commands and MCP tools, except in full access ([`antigravity_asks_first`]) |
//! | Takes the lists itself | `permissions.deny`: the deny rules, and the built-in tools the allow list leaves out | no | no |
//! | Can't be held to | allow rules whose brackets Bruk can't check | whatever it does without asking, rules about some of an MCP server's tools included in full access ([`mcp_servers_used_unasked`]) | the same |
//!
//! The lists are written with Claude's tool names, so an allow list that says nothing about a tool
//! (`WebFetch`, `NotebookEdit`) isn't a rule Codex breaks by using it unasked: Codex's warning
//! names only the rules the lists write that it can't be held to ([`codex_gaps`], BRUK-132), and
//! `Edit` and `Bash` when the allow list leaves out every tool that changes files or every command,
//! since Codex changes files and runs commands all the same (BRUK-160).
//!
//! Every agent is kept from the MCP servers the lists rule out entirely
//! ([`ToolPolicy::excludes_mcp_server`]): the step's context leaves them out, so they never start.
//! A server the agent's or step's `mcp:` list names counts as allowed, so only a deny rule keeps it
//! out, and the lists a session gets already allow its tools
//! ([`ToolPolicy::allowing_mcp_servers`], BRUK-108).

use factory_module_api::agent::{
    COMMAND_TOOLS, EDIT_TOOLS, SandboxMode, SessionStartRequest, ToolKind, ToolPolicy, ToolRule,
    claude_tools_for,
};

/// Each kind of call the tool lists can tell apart, with the kinds that count as it.
const KIND_GROUPS: &[&[ToolKind]] = &[
    &[ToolKind::Execute],
    &[ToolKind::Edit, ToolKind::Delete, ToolKind::Move],
    &[ToolKind::Read],
    &[ToolKind::Search],
    &[ToolKind::Fetch],
];

/// What Codex asks about before doing it, in `mode`: edits in `read-only`. Commands only ask to
/// leave its sandbox, and the ones inside it run without asking in every mode.
pub fn codex_asks_first(mode: SandboxMode) -> &'static [ToolKind] {
    match mode {
        SandboxMode::ReadOnly => &[ToolKind::Edit, ToolKind::Delete, ToolKind::Move],
        _ => &[],
    }
}

/// The session's MCP servers whose tools Codex or Antigravity uses without asking first, so the
/// rules about some of their tools can't be applied: every one in full access, where neither asks
/// about anything, and none in the other modes. There both ask before each MCP tool call and say
/// which tool it is, or at least which server, which the host then decides by server (BRUK-121).
pub fn mcp_servers_used_unasked(request: &SessionStartRequest) -> Vec<String> {
    if request.sandbox_mode != SandboxMode::FullAccess {
        return Vec::new();
    }
    request
        .mcp_servers
        .iter()
        .map(|server| server.name.clone())
        .collect()
}

/// What Antigravity asks about before doing it, in `mode`: edits and commands in `default`,
/// nothing in `yolo` (full access).
pub fn antigravity_asks_first(mode: SandboxMode) -> &'static [ToolKind] {
    match mode {
        SandboxMode::FullAccess => &[],
        _ => &[
            ToolKind::Execute,
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
        ],
    }
}

/// What of a session's tool lists its agent can't be held to, by why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToolGaps {
    /// Held back by the lists, but the agent uses them without asking first.
    pub unasked: Vec<String>,
    /// Held back by the lists, but the agent doesn't say which tool a call is, and the lists allow
    /// another tool of the same kind (`Write` when only `Edit` is allowed).
    pub same_kind: Vec<String>,
    /// Allow rules whose brackets Bruk can't check, so the whole tool is allowed.
    pub loose_allows: Vec<String>,
    /// Deny rules whose brackets Bruk can't check, so the agent isn't held to them.
    pub unchecked_denies: Vec<String>,
    /// Rules about some of an MCP server's tools, for an agent that uses them without asking.
    pub mcp: Vec<String>,
}

impl ToolGaps {
    pub fn is_empty(&self) -> bool {
        self.unasked.is_empty()
            && self.same_kind.is_empty()
            && self.loose_allows.is_empty()
            && self.unchecked_denies.is_empty()
            && self.mcp.is_empty()
    }

    /// The warning a session starts with, or `None` when the agent is held to every rule.
    pub fn warning(&self, agent: &str) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts = vec![format!(
            "Bruk can't hold {agent} to all of the agent definition's tool list."
        )];
        if !self.unasked.is_empty() {
            parts.push(format!(
                "{agent} doesn't ask before using {}, so the list can't stop it.",
                listed(&self.unasked)
            ));
        }
        if !self.same_kind.is_empty() {
            parts.push(format!(
                "{agent} doesn't say which tool it's using, so Bruk can't keep it from {} while the list allows another tool of the same kind.",
                listed(&self.same_kind)
            ));
        }
        if !self.loose_allows.is_empty() {
            parts.push(format!(
                "Bruk can't check what the brackets in {} apply to, so it allows the whole tool.",
                listed(&self.loose_allows)
            ));
        }
        if !self.unchecked_denies.is_empty() {
            parts.push(format!(
                "Bruk can't check what the brackets in {} apply to, so the list can't stop {agent} there.",
                listed(&self.unchecked_denies)
            ));
        }
        if !self.mcp.is_empty() {
            parts.push(format!(
                "{agent} doesn't ask before using MCP tools, so Bruk can't apply {}.",
                listed(&self.mcp)
            ));
        }
        Some(parts.join(" "))
    }

    /// Only what the lists name: leaves out the tools an allow list holds back by saying nothing
    /// about them (`WebFetch` when it allows only `Read`). The deny rules, the tools an allow rule
    /// takes in only in part (`Bash` for `Bash(git:*)`), and the rules with brackets or about an
    /// MCP server's tools all stay.
    #[must_use]
    pub fn named_by(self, policy: &ToolPolicy) -> Self {
        self.named_or_left_out(policy, &[])
    }

    /// [`ToolGaps::named_by`], keeping `left_out` too: tools the allow list leaves out that the
    /// warning names all the same.
    #[must_use]
    pub fn named_or_left_out(mut self, policy: &ToolPolicy, left_out: &[&str]) -> Self {
        let deny: Vec<String> = policy
            .deny_rules()
            .iter()
            .map(|rule| rule.as_str().to_owned())
            .collect();
        let named = |item: &String| deny.contains(item) || policy.allow_mentions(item);
        self.unasked
            .retain(|item| named(item) || left_out.contains(&item.as_str()));
        self.same_kind.retain(named);
        self
    }

    fn push(list: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
        for item in items {
            if !list.contains(&item) {
                list.push(item);
            }
        }
    }
}

/// ``a``, ``a` and `b`` or ``a`, `b` and `c``.
fn listed(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| format!("`{item}`")).collect();
    match quoted.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// What an agent that doesn't name its tools can't be held to, when it asks first about calls of
/// the kinds in `asks_first`, and uses the tools of the MCP servers `mcp_servers` without asking
/// ([`mcp_servers_used_unasked`]).
///
/// For a kind it asks about, the host checks each call by kind: a deny rule about any tool of the
/// kind refuses the call, and so does an allow list with none of them; but an allow list with one
/// of them lets the others through too. A kind it doesn't ask about can't be held back at all.
pub fn gaps_by_kind(
    policy: &ToolPolicy,
    asks_first: &[ToolKind],
    mcp_servers: &[String],
) -> ToolGaps {
    let mut gaps = ToolGaps::default();
    if policy.is_empty() {
        return gaps;
    }
    let deny = policy.deny_rules();
    let allow = policy.allow_rules();
    for kinds in KIND_GROUPS {
        let tools = claude_tools_for(kinds[0]);
        let about = |rule: &&ToolRule| tools.iter().any(|tool| rule.covers(tool));
        if !kinds.iter().any(|kind| asks_first.contains(kind)) {
            ToolGaps::push(&mut gaps.unasked, policy.held_back(tools));
            continue;
        }
        if deny.iter().filter(about).any(ToolRule::is_checkable) {
            continue;
        }
        ToolGaps::push(
            &mut gaps.unchecked_denies,
            deny.iter()
                .filter(about)
                .map(|rule| rule.as_str().to_owned()),
        );
        if allow.iter().any(|rule| about(&rule)) {
            ToolGaps::push(
                &mut gaps.same_kind,
                tools
                    .iter()
                    .filter(|tool| !policy.allow_mentions(tool))
                    .map(|tool| (*tool).to_owned()),
            );
        }
        ToolGaps::push(
            &mut gaps.loose_allows,
            allow
                .iter()
                .filter(about)
                .filter(|rule| !rule.is_checkable())
                .map(|rule| rule.as_str().to_owned()),
        );
    }
    for server in mcp_servers {
        ToolGaps::push(&mut gaps.mcp, policy.partial_mcp_rules(server));
    }
    gaps
}

/// What Codex can't be held to in a session, for its warning: [`gaps_by_kind`] for what it asks
/// about first in the session's mode ([`codex_asks_first`]) and the MCP servers whose tools it uses
/// without asking ([`mcp_servers_used_unasked`]), less the tools an allow list holds back only by
/// saying nothing about them ([`ToolGaps::named_by`], BRUK-132). Those are Claude's tool names, most
/// of which Codex has no tool for (`WebFetch`, `NotebookEdit`), and the built-in agents' allow
/// lists leave them out on purpose, so warning about them on every built-in step said nothing
/// useful. A rule the lists write that Codex can't be held to (a deny rule, or `Bash(git:*)`) is
/// still named.
///
/// So are `Edit` and `Bash`, when the allow list takes in no tool of their kind
/// ([`CODEX_LEFT_OUT_NAMED`]) and Codex uses that kind without asking: an agent allowed only
/// `Read` and `Grep` would otherwise change files and run commands on Codex without a word
/// (BRUK-160).
pub fn codex_gaps(request: &SessionStartRequest) -> ToolGaps {
    let policy = &request.tool_policy;
    let left_out: Vec<&str> = CODEX_LEFT_OUT_NAMED
        .iter()
        .filter(|(_, kind)| !kind.iter().any(|tool| policy.allow_mentions(tool)))
        .map(|(tool, _)| *tool)
        .collect();
    gaps_by_kind(
        policy,
        codex_asks_first(request.sandbox_mode),
        &mcp_servers_used_unasked(request),
    )
    .named_or_left_out(policy, &left_out)
}

/// The tools [`codex_gaps`] names whenever the allow list leaves out every tool of their kind,
/// with that kind's tools: Codex's warning says it changes files and runs commands all the same.
const CODEX_LEFT_OUT_NAMED: [(&str, &[&str]); 2] = [("Bash", COMMAND_TOOLS), ("Edit", EDIT_TOOLS)];

/// Claude.
pub mod claude {
    use factory_module_api::agent::{COMMAND_TOOLS, EDIT_TOOLS, PermissionRequest, ToolPolicy};
    use serde_json::Value;

    use super::ToolGaps;

    /// Claude's built-in tools that read, change or reach something. An allow list that says
    /// nothing about one denies it in Claude's settings, because some never ask first (`Read`,
    /// `Glob`, `Grep`, and `Edit` and sandboxed commands in workspace-write sessions). The rest
    /// (`TodoWrite`, `Agent`, `Skill`, ...) only plan or hand work on, and a subagent's calls
    /// go through the same settings. Tools that ask first and aren't listed here are still
    /// refused by the host.
    pub const BUILT_IN_TOOLS: &[&str] = &[
        "Bash",
        "Monitor",
        "PowerShell",
        "Edit",
        "Write",
        "NotebookEdit",
        "Read",
        "LSP",
        "Glob",
        "Grep",
        "WebFetch",
        "WebSearch",
    ];

    /// The `permissions.deny` rules for a session's tool lists: each deny rule as written (a
    /// `Bash` rule repeated for `Monitor`, which takes the same command patterns, plain `Bash`
    /// also for `PowerShell`, plain `Edit` for `Write` and `NotebookEdit`, and plain `Read` for
    /// `LSP`), then each of [`BUILT_IN_TOOLS`] the allow list has no rule about, where an `Edit`
    /// rule is about `Write` and `NotebookEdit` too, as Claude's own `Edit` rules are. Claude
    /// checks its own rules, brackets included, even for tools that don't ask first.
    pub fn denied_tools(policy: &ToolPolicy) -> Vec<String> {
        let mut denied: Vec<String> = Vec::new();
        let mut add = |rule: String| {
            if !denied.contains(&rule) {
                denied.push(rule);
            }
        };
        for rule in policy.deny_rules() {
            add(rule.as_str().to_owned());
            match (rule.tool(), rule.specifier()) {
                ("Bash", Some(pattern)) => add(format!("Monitor({pattern})")),
                ("Bash", None) => {
                    for tool in &COMMAND_TOOLS[1..] {
                        add((*tool).to_owned());
                    }
                }
                ("Edit", None) => {
                    for tool in &EDIT_TOOLS[1..] {
                        add((*tool).to_owned());
                    }
                }
                ("Read", None) => add("LSP".to_owned()),
                _ => {}
            }
        }
        if !policy.allow_rules().is_empty() {
            for tool in BUILT_IN_TOOLS {
                if !policy.allow_mentions(tool) {
                    add((*tool).to_owned());
                }
            }
        }
        denied
    }

    /// Whether the allow list lets only some commands through (`Bash(git log:*)`), so every
    /// command has to ask first (`autoAllowBashIfSandboxed: false`) for the host to check it.
    pub fn commands_must_ask(policy: &ToolPolicy) -> bool {
        policy.allow_mentions("Bash") && !policy.allows_all_of("Bash")
    }

    /// Whether the lists keep Claude from any command: an allow list that doesn't take in every
    /// command (a `Bash(...)` pattern, or no `Bash` at all), or a deny rule about commands. Its
    /// workspace-write sessions then run in `default`
    /// ([`ClaudeSandbox::session_mode`](crate::sandbox::claude::ClaudeSandbox::session_mode)):
    /// `acceptEdits` runs `mkdir`, `touch`, `rm`, `rmdir`, `mv`, `cp` and `sed` in the working
    /// directory without asking, whatever an allow rule like `Bash(git:*)` says (BRUK-132).
    pub fn commands_restricted(policy: &ToolPolicy) -> bool {
        !policy.allows_all_of("Bash")
            || policy
                .deny_rules()
                .iter()
                .any(|rule| rule.covers(COMMAND_TOOLS[0]))
    }

    /// Fills in [`PermissionRequest::tool_name`] from the request's
    /// `toolCall._meta.claudeCode.toolName`, which the adapter carries over from the tool call it's
    /// about. `raw` is the `session/request_permission` params. A network request is left alone:
    /// the project's network policy decides it.
    pub fn name_tool(raw: &Value, request: PermissionRequest) -> PermissionRequest {
        if request.network_host.is_some() {
            return request;
        }
        match tool_name(raw) {
            Some(name) => request.with_tool_name(name),
            None => request,
        }
    }

    /// Claude's explicit tool identity, independent of the shape of its arguments.
    pub fn tool_name(raw: &Value) -> Option<&str> {
        raw.pointer("/toolCall/_meta/claudeCode/toolName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }

    /// What Claude can't be held to: allow rules whose brackets Bruk can't check. Everything else
    /// is in its settings ([`denied_tools`]), or asks first and is refused by name.
    pub fn gaps(policy: &ToolPolicy) -> ToolGaps {
        ToolGaps {
            loose_allows: policy
                .allow_rules()
                .into_iter()
                .filter(|rule| !rule.is_checkable())
                .map(|rule| rule.as_str().to_owned())
                .collect(),
            ..ToolGaps::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::{PermissionRequest, ToolKind};
    use serde_json::json;

    use super::*;

    fn policy(allow: &[&str], deny: &[&str]) -> ToolPolicy {
        ToolPolicy::new(allow.iter().copied(), deny.iter().copied())
    }

    fn servers(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn claude_denies_the_deny_rules_and_the_built_ins_the_allow_list_leaves_out() {
        let planner = policy(&["Read", "Glob", "Grep"], &[]);
        assert_eq!(
            claude::denied_tools(&planner),
            [
                "Bash",
                "Monitor",
                "PowerShell",
                "Edit",
                "Write",
                "NotebookEdit",
                "WebFetch",
                "WebSearch"
            ],
            "LSP goes with Read"
        );
        let rules = policy(
            &[],
            &["Bash(rm:*)", "Read", "Edit(.env)", "mcp__linear__delete"],
        );
        assert_eq!(
            claude::denied_tools(&rules),
            [
                "Bash(rm:*)",
                "Monitor(rm:*)",
                "Read",
                "LSP",
                "Edit(.env)",
                "mcp__linear__delete"
            ]
        );
        // A server's name goes to Claude as it spells it in tool names.
        assert_eq!(
            claude::denied_tools(&policy(&[], &["mcp__my.db__drop"])),
            ["mcp__my_db__drop"]
        );
        // An `Edit` rule is about every tool that changes files, as Claude's are.
        let edits = policy(&["Read", "Edit", "Bash"], &[]);
        assert_eq!(
            claude::denied_tools(&edits),
            ["Glob", "Grep", "WebFetch", "WebSearch"]
        );
        assert_eq!(
            claude::denied_tools(&policy(&[], &["Edit"])),
            ["Edit", "Write", "NotebookEdit"]
        );
        let commands = policy(&["Bash(git:*)", "mcp__linear"], &["Bash"]);
        let denied = claude::denied_tools(&commands);
        assert!(denied.starts_with(&["Bash".into(), "Monitor".into(), "PowerShell".into()]));
        assert!(!denied.contains(&"Bash(git:*)".to_owned()));
        assert!(claude::denied_tools(&ToolPolicy::default()).is_empty());
    }

    #[test]
    fn claude_commands_ask_when_only_some_are_allowed() {
        assert!(claude::commands_must_ask(&policy(&["Bash(git:*)"], &[])));
        assert!(!claude::commands_must_ask(&policy(
            &["Bash(git:*)", "Bash"],
            &[]
        )));
        assert!(!claude::commands_must_ask(&policy(&["Read"], &[])));
        assert!(!claude::commands_must_ask(&policy(&[], &["Bash(rm:*)"])));
    }

    #[test]
    fn claude_commands_are_restricted_unless_the_lists_allow_every_one() {
        assert!(!claude::commands_restricted(&ToolPolicy::default()));
        assert!(!claude::commands_restricted(&policy(
            &["Read", "Bash"],
            &[]
        )));
        assert!(!claude::commands_restricted(&policy(&[], &["WebFetch"])));
        assert!(claude::commands_restricted(&policy(
            &["Read", "Bash(git:*)"],
            &[]
        )));
        assert!(
            claude::commands_restricted(&policy(&["Read", "Edit"], &[])),
            "no Bash at all"
        );
        assert!(claude::commands_restricted(&policy(&[], &["Bash(rm:*)"])));
        assert!(claude::commands_restricted(&policy(&["Bash"], &["Bash"])));
    }

    #[test]
    fn claude_requests_name_their_tool_unless_they_ask_for_the_network() {
        let raw = json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t1", "_meta": { "claudeCode": { "toolName": "Bash" } } },
        });
        let request = PermissionRequest::new("t1", "ls", ToolKind::Execute);
        assert_eq!(
            claude::name_tool(&raw, request.clone())
                .tool_name
                .as_deref(),
            Some("Bash")
        );
        assert_eq!(
            claude::name_tool(&json!({ "toolCall": {} }), request).tool_name,
            None
        );
        let network = PermissionRequest::new("t1", "example.com", ToolKind::Other)
            .with_network_host("example.com");
        assert_eq!(claude::name_tool(&raw, network).tool_name, None);
    }

    #[test]
    fn claude_is_held_to_everything_but_brackets_bruk_cant_check() {
        assert!(claude::gaps(&policy(&["Read", "Bash(git:*)"], &["Edit(.env)"])).is_empty());
        let gaps = claude::gaps(&policy(&["Edit(src/**)"], &[]));
        assert_eq!(gaps.loose_allows, ["Edit(src/**)"]);
        assert!(
            gaps.warning("Claude")
                .unwrap()
                .contains("brackets in `Edit(src/**)`")
        );
    }

    #[test]
    fn codex_workspace_write_steps_cant_be_held_to_what_it_does_without_asking() {
        let planner = policy(&["Read", "Glob", "Grep"], &[]);
        let gaps = gaps_by_kind(&planner, codex_asks_first(SandboxMode::WorkspaceWrite), &[]);
        assert_eq!(
            gaps.unasked,
            [
                "Bash",
                "Edit",
                "Write",
                "NotebookEdit",
                "WebFetch",
                "WebSearch"
            ]
        );
        assert_eq!(
            gaps.warning("Codex").unwrap(),
            "Bruk can't hold Codex to all of the agent definition's tool list. Codex doesn't ask before using `Bash`, `Edit`, `Write`, `NotebookEdit`, `WebFetch` and `WebSearch`, so the list can't stop it."
        );
        // In read-only steps Codex asks before editing, so the host refuses its edits.
        let read_only = gaps_by_kind(&planner, codex_asks_first(SandboxMode::ReadOnly), &[]);
        assert_eq!(read_only.unasked, ["Bash", "WebFetch", "WebSearch"]);
        assert!(gaps_by_kind(&ToolPolicy::default(), &[], &[]).is_empty());
    }

    #[test]
    fn codex_names_only_the_rules_the_lists_write() {
        use factory_module_api::{
            agent::{McpServerConfig, McpServerTransport},
            services::SessionEnvToken,
        };

        let request = |mode, lists: &ToolPolicy| {
            SessionStartRequest::new("/w", mode, SessionEnvToken::new("t"))
                .with_tool_policy(lists.clone())
        };
        // An allow list that leaves out Claude's other tools, as the built-in agents' do, says
        // nothing Codex breaks: nothing to warn about, in any mode.
        let implementer = policy(&["Read", "Edit", "Write", "Glob", "Grep", "Bash"], &[]);
        for mode in [
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
            SandboxMode::FullAccess,
        ] {
            let gaps = codex_gaps(&request(mode, &implementer));
            assert_eq!(gaps.warning("Codex"), None, "{mode:?}");
        }

        // The rules the lists write that Codex can't be held to are still named.
        let lists = policy(
            &["Read", "Edit", "Bash(git:*)"],
            &["Bash(git push:*)", "WebFetch"],
        );
        let gaps = codex_gaps(&request(SandboxMode::WorkspaceWrite, &lists));
        assert_eq!(gaps.unasked, ["Bash(git push:*)", "Bash", "WebFetch"]);
        assert_eq!(
            gaps.warning("Codex").unwrap(),
            "Bruk can't hold Codex to all of the agent definition's tool list. Codex doesn't ask before using `Bash(git push:*)`, `Bash` and `WebFetch`, so the list can't stop it."
        );
        // An allow list that leaves out `Edit` or `Bash`, and every other tool of its kind, is
        // named whenever Codex uses that kind without asking: it changes files and runs commands
        // all the same (BRUK-160).
        let read_and_grep = policy(&["Read", "Grep"], &[]);
        let gaps = codex_gaps(&request(SandboxMode::WorkspaceWrite, &read_and_grep));
        assert_eq!(gaps.unasked, ["Bash", "Edit"]);
        assert_eq!(
            gaps.warning("Codex").unwrap(),
            "Bruk can't hold Codex to all of the agent definition's tool list. Codex doesn't ask before using `Bash` and `Edit`, so the list can't stop it."
        );
        assert_eq!(
            codex_gaps(&request(SandboxMode::FullAccess, &read_and_grep)).unasked,
            ["Bash", "Edit"]
        );
        // In read-only steps it asks before editing, and the host refuses the edit.
        assert_eq!(
            codex_gaps(&request(SandboxMode::ReadOnly, &read_and_grep)).unasked,
            ["Bash"]
        );
        // Another tool of the kind in the list is one it allows.
        let with_write_and_monitor = policy(&["Read", "Write", "Monitor"], &[]);
        assert!(
            codex_gaps(&request(
                SandboxMode::WorkspaceWrite,
                &with_write_and_monitor
            ))
            .is_empty()
        );
        // A tool of a kind it asks about, which the allow list leaves out, isn't one: only the
        // commands it leaves out are.
        let write_only = policy(&["Read", "Write"], &[]);
        assert_eq!(
            codex_gaps(&request(SandboxMode::ReadOnly, &write_only)),
            ToolGaps {
                unasked: vec!["Bash".to_owned()],
                ..ToolGaps::default()
            }
        );
        // Rules about some of a server's tools stay named in full access, where it doesn't ask.
        let partial = request(
            SandboxMode::FullAccess,
            &policy(&["Read", "mcp__linear__get_issue"], &[]),
        )
        .with_mcp_server(McpServerConfig::new(
            "linear",
            McpServerTransport::Stdio {
                command: "linear-mcp".into(),
                args: vec![],
                env: Default::default(),
            },
        ));
        assert_eq!(codex_gaps(&partial).mcp, ["mcp__linear__get_issue"]);
    }

    #[test]
    fn antigravity_is_held_to_its_commands_and_edits_except_in_full_access() {
        let lists = policy(&["Read", "Glob", "Grep", "Edit", "Bash(git:*)"], &[]);
        let gaps = gaps_by_kind(
            &lists,
            antigravity_asks_first(SandboxMode::WorkspaceWrite),
            &[],
        );
        assert!(gaps.unasked.contains(&"WebFetch".to_owned()));
        assert!(
            !gaps.unasked.contains(&"Bash".to_owned()),
            "commands ask first"
        );
        // `Edit` covers every tool that changes files, so an edit is one it allows.
        assert!(gaps.same_kind.is_empty(), "{:?}", gaps.same_kind);
        let write_only = gaps_by_kind(
            &policy(&["Read", "Write"], &[]),
            antigravity_asks_first(SandboxMode::WorkspaceWrite),
            &[],
        );
        assert_eq!(write_only.same_kind, ["Edit", "NotebookEdit"]);
        let full = gaps_by_kind(&lists, antigravity_asks_first(SandboxMode::FullAccess), &[]);
        assert!(full.unasked.contains(&"Bash".to_owned()));
        // A denied tool of the kind refuses every edit, so nothing gets through.
        let denied = gaps_by_kind(
            &policy(&["Edit"], &["Write"]),
            antigravity_asks_first(SandboxMode::WorkspaceWrite),
            &[],
        );
        assert!(denied.same_kind.is_empty());
        let unchecked = gaps_by_kind(
            &policy(&[], &["Edit(.env)"]),
            antigravity_asks_first(SandboxMode::WorkspaceWrite),
            &[],
        );
        assert_eq!(unchecked.unchecked_denies, ["Edit(.env)"]);
    }

    #[test]
    fn rules_about_some_of_a_servers_tools_cant_be_applied_to_agents_that_use_them_unasked() {
        let lists = policy(&["mcp__linear__get_issue", "mcp__web"], &["mcp__web__post"]);
        let gaps = gaps_by_kind(&lists, &[], &servers(&["linear", "web", "other"]));
        assert_eq!(gaps.mcp, ["mcp__linear__get_issue", "mcp__web__post"]);
        assert!(
            gaps.warning("Codex").unwrap().contains(
                "Codex doesn't ask before using MCP tools, so Bruk can't apply `mcp__linear__get_issue` and `mcp__web__post`."
            )
        );
    }

    #[test]
    fn codex_and_antigravity_use_mcp_tools_unasked_only_in_full_access() {
        use factory_module_api::{
            agent::{McpServerConfig, McpServerTransport},
            services::SessionEnvToken,
        };

        let request = |mode| {
            SessionStartRequest::new("/w", mode, SessionEnvToken::new("t")).with_mcp_server(
                McpServerConfig::new(
                    "linear",
                    McpServerTransport::Stdio {
                        command: "linear-mcp".into(),
                        args: vec![],
                        env: Default::default(),
                    },
                ),
            )
        };
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            assert!(
                mcp_servers_used_unasked(&request(mode)).is_empty(),
                "{mode:?}"
            );
        }
        assert_eq!(
            mcp_servers_used_unasked(&request(SandboxMode::FullAccess)),
            ["linear"]
        );
    }
}

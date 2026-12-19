//! Tool lists: the tools an agent definition lets its agent use and keeps it from (BRUK-92). See
//! [`ToolPolicy`].

use serde::{Deserialize, Serialize};

use super::ToolKind;

/// The tools that run commands. A `Bash` rule covers all of them.
pub const COMMAND_TOOLS: &[&str] = &["Bash", "Monitor", "PowerShell"];

/// The tools that change files. An `Edit` rule covers all of them, as Claude's `Edit` rules do,
/// so an allow list with `Edit` lets the agent create files too (BRUK-132).
pub const EDIT_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

const MCP_PREFIX: &str = "mcp__";

/// The Claude tools a call of `kind` could be, for agents that don't say which tool they use.
/// Kinds that read, change or reach nothing (thinking, mode switches, other tools) have none,
/// and the tool lists leave them alone.
pub fn claude_tools_for(kind: ToolKind) -> &'static [&'static str] {
    match kind {
        ToolKind::Execute => &["Bash"],
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => EDIT_TOOLS,
        ToolKind::Read => &["Read"],
        ToolKind::Search => &["Glob", "Grep"],
        ToolKind::Fetch => &["WebFetch", "WebSearch"],
        _ => &[],
    }
}

/// An MCP server's name as Claude writes it in tool names: anything but ASCII letters, digits,
/// `_` and `-` becomes `_`.
pub fn claude_mcp_server_name(server: &str) -> String {
    server
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Whether the tools of an MCP server named `name` read as tools of the server `server` in
/// Claude's tool names: `server` itself, or a name whose tools Claude would name
/// `mcp__<server>__…` too, as it does a name it spells starting with `<server>__` (`bruk__x`,
/// whose tools are `mcp__bruk__x__<tool>`) or spells `<server>_`.
pub fn mcp_server_name_reads_as(name: &str, server: &str) -> bool {
    format!("{}__", claude_mcp_server_name(name))
        .starts_with(&format!("{}__", claude_mcp_server_name(server)))
}

/// An MCP rule's tool part with the server's name as Claude spells it in tool names
/// ([`claude_mcp_server_name`]): `mcp__my.db__query` is `mcp__my_db__query`. The name runs to
/// the first `__` after `mcp__`, and a `*` in it stays a wildcard. Other tools stay as they are.
fn claude_mcp_rule_tool(tool: &str) -> String {
    let Some(rest) = tool.strip_prefix(MCP_PREFIX) else {
        return tool.to_owned();
    };
    let (server, after) = rest.find("__").map_or((rest, ""), |at| rest.split_at(at));
    let server: Vec<String> = server.split('*').map(claude_mcp_server_name).collect();
    format!("{MCP_PREFIX}{}{after}", server.join("*"))
}

/// The Claude name of the MCP server `server`'s tool `tool`: `mcp__<server>__<tool>`, with the
/// server's name as Claude spells it in tool names ([`claude_mcp_server_name`]), so the tool lists'
/// rules apply to it. For agents that say which server and tool a call is in their own way.
pub fn mcp_tool_name(server: &str, tool: &str) -> String {
    format!("{MCP_PREFIX}{}__{tool}", claude_mcp_server_name(server))
}

/// Whether `tool` (a Claude tool name) is an MCP server's tool: `mcp__<server>__<tool>`.
pub fn is_mcp_tool(tool: &str) -> bool {
    tool.starts_with(MCP_PREFIX)
}

/// Whether `tool` (a Claude tool name) is one of the MCP server `server`'s tools, with the
/// server's name as written or as Claude writes it ([`claude_mcp_server_name`]).
pub fn is_mcp_tool_of(tool: &str, server: &str) -> bool {
    server_prefixes(server)
        .iter()
        .any(|prefix| tool.starts_with(prefix.as_str()))
}

/// Resolve a fully qualified MCP tool identifier against the servers offered to the agent.
/// A server name can itself contain `__`, so never guess between two possible splits.
pub fn mcp_tool_server<'a>(
    tool: &str,
    servers: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let (rest, separator) = if let Some(rest) = tool.strip_prefix(MCP_PREFIX) {
        (rest, "__")
    } else {
        (tool.strip_prefix("mcp.")?, ".")
    };
    let mut matches = servers.into_iter().filter(|name| {
        rest.strip_prefix(*name)
            .and_then(|rest| rest.strip_prefix(separator))
            .is_some_and(|short| {
                !short.is_empty()
                    && short
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            })
    });
    let server = matches.next()?;
    matches.next().is_none().then_some(server)
}

/// One rule from a tool list. See [`ToolPolicy`] for how rules are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRule {
    text: String,
    tool: String,
    specifier: Option<String>,
}

impl ToolRule {
    /// `None` for a blank rule, or brackets that don't close at the end. An MCP server's name in
    /// the rule is read as Claude spells it in tool names, so `mcp__my.db__query` is the rule
    /// `mcp__my_db__query`: written either way, it matches the server's tools, and Claude gets it
    /// in the spelling it matches.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (tool, specifier) = match text.split_once('(') {
            Some((tool, rest)) => {
                let inner = rest.strip_suffix(')')?.trim();
                (tool.trim(), (!inner.is_empty()).then(|| inner.to_owned()))
            }
            None => (text, None),
        };
        if tool.is_empty() || tool.contains(')') {
            return None;
        }
        let claude = claude_mcp_rule_tool(tool);
        let text = if claude == tool {
            text.to_owned()
        } else {
            text.replacen(tool, &claude, 1)
        };
        Some(Self {
            text,
            tool: claude,
            specifier,
        })
    }

    /// The rule as written, trimmed, with an MCP server's name as Claude spells it.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The tool part: `Bash` in `Bash(git log:*)`.
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// What's in the brackets.
    pub fn specifier(&self) -> Option<&str> {
        self.specifier.as_deref()
    }

    /// Whether the rule is about `tool` (a Claude tool name), whatever its brackets say.
    pub fn covers(&self, tool: &str) -> bool {
        let rule = self.tool.as_str();
        if let Some(prefix) = rule.strip_suffix('*') {
            return tool.starts_with(prefix);
        }
        rule == tool
            || (rule == "Bash" && COMMAND_TOOLS.contains(&tool))
            || (rule == "Edit" && EDIT_TOOLS.contains(&tool))
            || (rule == "Read" && tool == "LSP")
            || (rule.starts_with(MCP_PREFIX)
                && !rule[MCP_PREFIX.len()..].contains("__")
                && tool
                    .strip_prefix(rule)
                    .is_some_and(|rest| rest.starts_with("__")))
    }

    /// Whether the brackets hold a command pattern, which Bruk checks itself.
    pub fn is_command_pattern(&self) -> bool {
        self.specifier.is_some() && COMMAND_TOOLS.contains(&self.tool.as_str())
    }

    /// Whether Bruk can tell which calls the rule applies to: it has no brackets, or a command
    /// pattern.
    pub fn is_checkable(&self) -> bool {
        self.specifier.is_none() || self.is_command_pattern()
    }

    /// Whether the rule is about every tool of the MCP server `server`: `mcp__linear`,
    /// `mcp__linear__*`, or a wildcard that takes in all of them (`mcp__*`).
    fn covers_whole_server(&self, server: &str) -> bool {
        self.specifier.is_none()
            && server_prefixes(server).iter().any(|prefix| {
                self.tool == prefix[..prefix.len() - 2]
                    || self
                        .tool
                        .strip_suffix('*')
                        .is_some_and(|start| prefix.starts_with(start))
            })
    }

    /// Whether the rule could be about some tool of the MCP server `server`: one of its tools
    /// (`mcp__linear__get_issue`), all of them (`mcp__linear`), or a wildcard that could take in
    /// any of them (`mcp__*`).
    pub fn touches_mcp_server(&self, server: &str) -> bool {
        server_prefixes(server).iter().any(|prefix| {
            self.tool == prefix[..prefix.len() - 2]
                || self.tool.starts_with(prefix.as_str())
                || self.tool.strip_suffix('*').is_some_and(|start| {
                    prefix.starts_with(start) || start.starts_with(prefix.as_str())
                })
        })
    }
}

/// `mcp__<server>__` for the server's name as written and as Claude writes it.
fn server_prefixes(server: &str) -> Vec<String> {
    let mut prefixes = vec![format!("{MCP_PREFIX}{server}__")];
    let claude = format!("{MCP_PREFIX}{}__", claude_mcp_server_name(server));
    if claude != prefixes[0] {
        prefixes.push(claude);
    }
    prefixes
}

/// The parts of a command line that run on their own: split at `&&`, `||`, `;`, `|` and line
/// breaks, without regard to quotes.
fn command_parts(command: &str) -> Vec<String> {
    command
        .replace("&&", "\n")
        .replace("||", "\n")
        .replace([';', '|'], "\n")
        .lines()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether one part of a command line matches a command pattern.
fn command_matches(pattern: &str, part: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix(":*") {
        let prefix = prefix.trim_end();
        return part == prefix
            || part
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace));
    }
    if pattern.contains('*') {
        return wildcard_matches(pattern, part);
    }
    part == pattern
}

/// `*` matches any run of characters, including none.
fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let mut pieces = pattern.split('*');
    let first = pieces.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let pieces: Vec<&str> = pieces.collect();
    let Some((last, middle)) = pieces.split_last() else {
        return rest.is_empty();
    };
    for piece in middle {
        match rest.find(piece) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// What the lists say about a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCheck {
    Allowed,
    /// A deny rule rules it out: the rule, as written.
    Denied(String),
    /// The allow list doesn't take it in.
    NotAllowed,
}

/// Tool lists: the tools an agent definition lets its agent use (`tools.allow`) and keeps it from
/// (`tools.deny`). Definitions write them with Claude's tool names and permission-rule syntax
/// (BRUK-92).
///
/// Bruk applies them in two places. The host refuses every permission request the lists rule
/// out, whatever the agent: by [`PermissionRequest::tool_name`](super::PermissionRequest::tool_name)
/// when the module fills it in ([`ToolPolicy::check`]), and by the request's [`ToolKind`]
/// otherwise ([`ToolPolicy::check_kind`]). Modules also hand the lists to agents that take them
/// (Claude's `permissions.deny`), which covers the tools that don't ask first, and warn about
/// whatever their agent still can't be held to.
///
/// # Rules
///
/// A rule names a tool, optionally followed by what it applies to in brackets:
///
/// - `Bash`, `Edit`, `WebFetch`: the whole tool. `Bash` also covers `Monitor` and
///   `PowerShell`, which run commands too, `Edit` covers `Write` and `NotebookEdit`, which
///   change files too, as Claude's `Edit` rules do, and `Read` covers `LSP`, which reads code.
/// - `mcp__linear__create_issue`: one MCP tool. `mcp__linear` and `mcp__linear__*`: every tool
///   of the server `linear`. A trailing `*` matches the rest of any name. A server's name reads as
///   Claude spells it in tool names, with anything but letters, digits, `_` and `-` as `_`:
///   `mcp__my.db__query` is `mcp__my_db__query`.
/// - `Bash(git log:*)`: commands starting with `git log`. `Bash(git * main)`: `*` matches
///   anything. `Bash(npm test)`: exactly that command. A command joined with `&&`, `||`, `;` or
///   `|` is checked part by part: it's denied if any part is, and allowed only if every part is.
/// - Brackets on other tools (`Edit(src/**)`, `WebFetch(domain:example.com)`) are for Claude to
///   check. Bruk's own checks can't tell what they apply to, so they leave a deny rule like that to
///   the agent, and treat an allow rule like that as allowing the whole tool.
///
/// The MCP servers an agent's or step's `mcp:` list names count as allowed, even when the allow
/// list doesn't mention them; only a deny rule keeps one out. The host widens a session's lists
/// with them before it applies them or hands them to the module
/// ([`ToolPolicy::allowing_mcp_servers`]).
///
/// Empty lists leave every tool to the sandbox mode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct ToolPolicy {
    /// When it has a rule, the only tools the agent may use.
    pub allow: Vec<String>,
    /// Tools the agent may not use, even ones `allow` names.
    pub deny: Vec<String>,
}

impl ToolPolicy {
    pub fn new<A, D>(allow: A, deny: D) -> Self
    where
        A: IntoIterator,
        A::Item: Into<String>,
        D: IntoIterator,
        D::Item: Into<String>,
    {
        Self {
            allow: allow.into_iter().map(Into::into).collect(),
            deny: deny.into_iter().map(Into::into).collect(),
        }
    }

    /// No rules at all.
    pub fn is_empty(&self) -> bool {
        self.allow_rules().is_empty() && self.deny_rules().is_empty()
    }

    /// The allow list's rules, leaving out ones that don't parse.
    pub fn allow_rules(&self) -> Vec<ToolRule> {
        self.allow
            .iter()
            .filter_map(|rule| ToolRule::parse(rule))
            .collect()
    }

    /// The deny list's rules, leaving out ones that don't parse.
    pub fn deny_rules(&self) -> Vec<ToolRule> {
        self.deny
            .iter()
            .filter_map(|rule| ToolRule::parse(rule))
            .collect()
    }

    /// What the lists say about a call to `tool` (Claude's name for it), running `command` when
    /// it's a command.
    pub fn check(&self, tool: &str, command: Option<&str>) -> ToolCheck {
        self.check_any(&[tool], command)
    }

    /// What the lists say about a call known only by its kind, which could be any of the
    /// [`claude_tools_for`] that kind. It's denied when a deny rule is about any of them, and
    /// allowed when the allow list takes in any of them.
    pub fn check_kind(&self, kind: ToolKind, command: Option<&str>) -> ToolCheck {
        let tools = claude_tools_for(kind);
        if tools.is_empty() {
            return ToolCheck::Allowed;
        }
        self.check_any(tools, command)
    }

    fn check_any(&self, tools: &[&str], command: Option<&str>) -> ToolCheck {
        let parts = command.map(command_parts);
        let about = |rule: &ToolRule| tools.iter().any(|tool| rule.covers(tool));
        for rule in self.deny_rules().into_iter().filter(about) {
            let denied = match rule.specifier() {
                None => true,
                Some(pattern) if rule.is_command_pattern() => match &parts {
                    // A rule about some commands rules out a command Bruk can't see.
                    None => true,
                    Some(parts) => parts.iter().any(|part| command_matches(pattern, part)),
                },
                // Left to the agent.
                Some(_) => false,
            };
            if denied {
                return ToolCheck::Denied(rule.text);
            }
        }
        let allow = self.allow_rules();
        if allow.is_empty() {
            return ToolCheck::Allowed;
        }
        let allowing: Vec<ToolRule> = allow.into_iter().filter(about).collect();
        if allowing.iter().any(|rule| !rule.is_command_pattern()) {
            return ToolCheck::Allowed;
        }
        let patterns: Vec<&str> = allowing.iter().filter_map(ToolRule::specifier).collect();
        match &parts {
            Some(parts)
                if !patterns.is_empty()
                    && !parts.is_empty()
                    && parts.iter().all(|part| {
                        patterns
                            .iter()
                            .any(|pattern| command_matches(pattern, part))
                    }) =>
            {
                ToolCheck::Allowed
            }
            _ => ToolCheck::NotAllowed,
        }
    }

    /// Whether the allow list takes in every call to `tool`: a rule covers it with no brackets,
    /// or with brackets Bruk can't check. A tool only some of whose commands are allowed isn't.
    pub fn allows_all_of(&self, tool: &str) -> bool {
        let allow = self.allow_rules();
        allow.is_empty()
            || allow
                .iter()
                .any(|rule| rule.covers(tool) && !rule.is_command_pattern())
    }

    /// Whether the allow list has a rule about `tool` at all, brackets or not.
    pub fn allow_mentions(&self, tool: &str) -> bool {
        self.allow_rules().iter().any(|rule| rule.covers(tool))
    }

    /// What the lists hold back of `tools`, for warnings: the deny rules about any of them, then
    /// those of them the allow list doesn't take in completely.
    pub fn held_back(&self, tools: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = self
            .deny_rules()
            .into_iter()
            .filter(|rule| tools.iter().any(|tool| rule.covers(tool)))
            .map(|rule| rule.text)
            .collect();
        for tool in tools {
            if !self.allows_all_of(tool) && !out.iter().any(|held| held == tool) {
                out.push((*tool).to_owned());
            }
        }
        out
    }

    /// Whether the lists keep the agent from every tool of the MCP server `server`, so its
    /// session needn't start it: a deny rule about the whole server ([`Self::denies_mcp_server`]),
    /// or an allow list with no rule that could be about any of its tools. Claude's spelling of the
    /// server's name counts too ([`claude_mcp_server_name`]).
    pub fn excludes_mcp_server(&self, server: &str) -> bool {
        if self.denies_mcp_server(server) {
            return true;
        }
        let allow = self.allow_rules();
        !allow.is_empty() && !allow.iter().any(|rule| rule.touches_mcp_server(server))
    }

    /// Whether a deny rule is about every tool of the MCP server `server`: `mcp__linear`,
    /// `mcp__linear__*`, or a wildcard that takes in all of them (`mcp__*`).
    pub fn denies_mcp_server(&self, server: &str) -> bool {
        self.mcp_server_deny_rule(server).is_some()
    }

    /// The first deny rule about every tool of the MCP server `server` ([`Self::denies_mcp_server`]),
    /// as [`ToolRule::as_str`] has it.
    pub fn mcp_server_deny_rule(&self, server: &str) -> Option<String> {
        self.deny_rules()
            .into_iter()
            .find(|rule| rule.covers_whole_server(server))
            .map(|rule| rule.text)
    }

    /// The deny rules that could be about some tool of the MCP server `server`
    /// ([`ToolRule::touches_mcp_server`]), as [`ToolRule::as_str`] has them.
    pub fn deny_rules_about_mcp_server(&self, server: &str) -> Vec<String> {
        self.deny_rules()
            .into_iter()
            .filter(|rule| rule.touches_mcp_server(server))
            .map(|rule| rule.text)
            .collect()
    }

    /// The lists with the MCP servers `servers` allowed: the ones an agent's or a step's `mcp:`
    /// list names, which count as allowed even when the allow list doesn't mention them
    /// (BRUK-108). Each of them the allow list has no rule about gets one for all its tools
    /// (`mcp__<server>__*`, as Claude spells the name). A server the allow list has rules about
    /// keeps just those, and deny rules still win, so one that denies the whole server keeps it
    /// out. An empty allow list already allows every tool, so it stays empty.
    #[must_use]
    pub fn allowing_mcp_servers<I, S>(&self, servers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut lists = self.clone();
        if lists.allow_rules().is_empty() {
            return lists;
        }
        for server in servers {
            let server = server.as_ref();
            if server.trim().is_empty()
                || lists
                    .allow_rules()
                    .iter()
                    .any(|rule| rule.touches_mcp_server(server))
            {
                continue;
            }
            lists
                .allow
                .push(format!("{MCP_PREFIX}{}__*", claude_mcp_server_name(server)));
        }
        lists
    }

    /// The rules about only some tools of the MCP server `server`, which can't be applied to a
    /// call that doesn't say which of its tools it is: its deny rules short of the whole server,
    /// and its allow rules when none takes in the whole server. Empty when the server is excluded
    /// altogether.
    pub fn partial_mcp_rules(&self, server: &str) -> Vec<String> {
        if self.excludes_mcp_server(server) {
            return Vec::new();
        }
        let mut out: Vec<String> = self
            .deny_rules()
            .into_iter()
            .filter(|rule| rule.touches_mcp_server(server) && !rule.covers_whole_server(server))
            .map(|rule| rule.text)
            .collect();
        let allow = self.allow_rules();
        if !allow.is_empty() && !allow.iter().any(|rule| rule.covers_whole_server(server)) {
            out.extend(
                allow
                    .into_iter()
                    .filter(|rule| rule.touches_mcp_server(server))
                    .map(|rule| rule.text),
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(allow: &[&str], deny: &[&str]) -> ToolPolicy {
        ToolPolicy::new(allow.iter().copied(), deny.iter().copied())
    }

    #[test]
    fn rules_parse_a_tool_and_what_its_brackets_say() {
        let rule = ToolRule::parse(" Bash(git log:*) ").unwrap();
        assert_eq!(
            (rule.as_str(), rule.tool(), rule.specifier()),
            ("Bash(git log:*)", "Bash", Some("git log:*"))
        );
        assert!(rule.is_command_pattern());
        let edit = ToolRule::parse("Edit(src/**)").unwrap();
        assert!(!edit.is_checkable());
        assert_eq!(ToolRule::parse("Read()").unwrap().specifier(), None);
        assert_eq!(ToolRule::parse("  "), None);
        assert_eq!(ToolRule::parse("Bash(git"), None);
        assert_eq!(ToolRule::parse("(x)"), None);
    }

    #[test]
    fn mcp_tools_are_told_apart_by_server() {
        assert!(is_mcp_tool("mcp__linear__get_issue"));
        assert!(!is_mcp_tool("Bash") && !is_mcp_tool("mcp_linear"));
        assert!(is_mcp_tool_of("mcp__linear__get_issue", "linear"));
        assert!(!is_mcp_tool_of("mcp__linear_dev__get_issue", "linear"));
        assert!(!is_mcp_tool_of("mcp__linear", "linear"));
        // As Claude writes the server's name.
        assert!(is_mcp_tool_of("mcp__my_db__query", "my.db"));
        assert!(is_mcp_tool_of("mcp__my-db__query", "my-db"));
        assert_eq!(
            mcp_tool_name("linear", "get_issue"),
            "mcp__linear__get_issue"
        );
        assert_eq!(mcp_tool_name("my.db", "query"), "mcp__my_db__query");
        assert!(is_mcp_tool_of(&mcp_tool_name("my.db", "query"), "my.db"));
    }

    #[test]
    fn rules_read_a_servers_name_as_claude_spells_it() {
        let written = ToolRule::parse("mcp__my.db__query").unwrap();
        assert_eq!(written.tool(), "mcp__my_db__query");
        assert_eq!(written.as_str(), "mcp__my_db__query");
        assert!(written.covers("mcp__my_db__query"));
        assert!(!written.covers("mcp__my_db__drop"));
        // The tool's own name stays as written, and so do the brackets.
        let tool = ToolRule::parse("mcp__my.db__get.row(x.y)").unwrap();
        assert_eq!(tool.as_str(), "mcp__my_db__get.row(x.y)");
        assert_eq!(tool.specifier(), Some("x.y"));
        // A wildcard stays one.
        let wildcard = ToolRule::parse("mcp__my.d*").unwrap();
        assert_eq!(wildcard.tool(), "mcp__my_d*");
        assert!(wildcard.covers("mcp__my_db__query"));
        assert_eq!(ToolRule::parse("mcp__*").unwrap().tool(), "mcp__*");
        assert_eq!(ToolRule::parse("Bash(a.b)").unwrap().as_str(), "Bash(a.b)");

        // Allowed, a named server's tools are allowed; denied, they're denied.
        let allowing = policy(&["mcp__my.db__query"], &[]).allowing_mcp_servers(["my.db"]);
        assert_eq!(
            allowing.check("mcp__my_db__query", None),
            ToolCheck::Allowed
        );
        assert_eq!(
            allowing.check("mcp__my_db__drop", None),
            ToolCheck::NotAllowed
        );
        let denying = policy(&[], &["mcp__my.db__drop", "mcp__other.db"]);
        assert_eq!(
            denying.check("mcp__my_db__drop", None),
            ToolCheck::Denied("mcp__my_db__drop".into())
        );
        assert_eq!(denying.check("mcp__my_db__query", None), ToolCheck::Allowed);
        assert!(denying.denies_mcp_server("other.db"));
        assert_eq!(
            denying.mcp_server_deny_rule("other_db").as_deref(),
            Some("mcp__other_db")
        );
    }

    #[test]
    fn deny_rules_about_a_servers_tools_are_found_whole_or_in_part() {
        let lists = policy(
            &["mcp__bruk"],
            &[
                "Bash",
                "mcp__bruk",
                "mcp__bruk__wait_for_subagents",
                "mcp__*",
                "mcp__br*",
                "mcp__brukish",
                "mcp__linear",
            ],
        );
        assert_eq!(
            lists.deny_rules_about_mcp_server("bruk"),
            [
                "mcp__bruk",
                "mcp__bruk__wait_for_subagents",
                "mcp__*",
                "mcp__br*"
            ]
        );
        assert_eq!(
            lists.mcp_server_deny_rule("bruk").as_deref(),
            Some("mcp__bruk")
        );
        assert_eq!(
            lists.mcp_server_deny_rule("linear").as_deref(),
            Some("mcp__*"),
            "the first rule about the whole server"
        );
        assert_eq!(
            policy(&[], &["mcp__bruk__x"]).mcp_server_deny_rule("bruk"),
            None
        );
        assert!(
            policy(&["mcp__bruk"], &[])
                .deny_rules_about_mcp_server("bruk")
                .is_empty()
        );
    }

    #[test]
    fn server_names_whose_tools_claude_would_take_for_anothers_read_as_it() {
        for name in ["bruk", "bruk_", "bruk__x", "bruk___", "bruk__"] {
            assert!(mcp_server_name_reads_as(name, "bruk"), "{name}");
        }
        for name in ["brukish", "bruk-x", "bruk_x", "xbruk", "Bruk", "linear"] {
            assert!(!mcp_server_name_reads_as(name, "bruk"), "{name}");
        }
    }

    #[test]
    fn rules_cover_related_tools_and_mcp_servers() {
        let bash = ToolRule::parse("Bash").unwrap();
        assert!(bash.covers("Bash") && bash.covers("Monitor") && bash.covers("PowerShell"));
        assert!(!bash.covers("BashOutput"));
        assert!(ToolRule::parse("Read").unwrap().covers("LSP"));
        // As Claude's `Edit` rules do, an `Edit` rule covers every tool that changes files.
        let edit = ToolRule::parse("Edit").unwrap();
        assert!(edit.covers("Edit") && edit.covers("Write") && edit.covers("NotebookEdit"));
        assert!(!ToolRule::parse("Write").unwrap().covers("Edit"));
        assert!(!edit.covers("Read"));

        let server = ToolRule::parse("mcp__linear").unwrap();
        assert!(server.covers("mcp__linear__create_issue"));
        assert!(!server.covers("mcp__linear_dev__create_issue"));
        let tool = ToolRule::parse("mcp__linear__create_issue").unwrap();
        assert!(tool.covers("mcp__linear__create_issue"));
        assert!(!tool.covers("mcp__linear__delete_issue"));
        assert!(
            ToolRule::parse("mcp__linear__*")
                .unwrap()
                .covers("mcp__linear__x")
        );
    }

    #[test]
    fn an_edit_rule_covers_creating_files_as_claudes_does() {
        let lists = policy(&["Read", "Edit"], &[]);
        assert_eq!(lists.check("Write", None), ToolCheck::Allowed);
        assert_eq!(lists.check("NotebookEdit", None), ToolCheck::Allowed);
        assert!(lists.allow_mentions("Write") && lists.allows_all_of("Write"));
        assert_eq!(lists.check_kind(ToolKind::Edit, None), ToolCheck::Allowed);
        let denied = policy(&[], &["Edit"]);
        assert_eq!(
            denied.check("Write", None),
            ToolCheck::Denied("Edit".into())
        );
        assert_eq!(
            denied.check_kind(ToolKind::Delete, None),
            ToolCheck::Denied("Edit".into())
        );
        // `Write` alone covers only itself.
        assert_eq!(
            policy(&["Write"], &[]).check("Edit", None),
            ToolCheck::NotAllowed
        );
    }

    #[test]
    fn deny_rules_win_over_the_allow_list() {
        let lists = policy(&["Read", "Bash"], &["Bash"]);
        assert_eq!(lists.check("Read", None), ToolCheck::Allowed);
        assert_eq!(
            lists.check("Bash", Some("ls")),
            ToolCheck::Denied("Bash".into())
        );
        assert_eq!(
            lists.check("Monitor", Some("ls")),
            ToolCheck::Denied("Bash".into())
        );
        assert_eq!(lists.check("Edit", None), ToolCheck::NotAllowed);
        assert_eq!(policy(&[], &[]).check("Edit", None), ToolCheck::Allowed);
        assert!(policy(&[" "], &[]).is_empty());
    }

    #[test]
    fn command_patterns_are_checked_part_by_part() {
        let lists = policy(&["Bash(git log:*)", "Bash(cargo test *)"], &["Bash(rm:*)"]);
        assert_eq!(
            lists.check("Bash", Some("git log --oneline")),
            ToolCheck::Allowed
        );
        assert_eq!(lists.check("Bash", Some("git log")), ToolCheck::Allowed);
        assert_eq!(lists.check("Bash", Some("git logs")), ToolCheck::NotAllowed);
        assert_eq!(
            lists.check("Bash", Some("cargo test -p x 2>&1 | git log")),
            ToolCheck::Allowed
        );
        assert_eq!(
            lists.check("Bash", Some("git log && git push")),
            ToolCheck::NotAllowed
        );
        assert_eq!(
            lists.check("Bash", Some("git log; rm -rf target")),
            ToolCheck::Denied("Bash(rm:*)".into())
        );
        // Without the command, a rule about some commands denies and doesn't allow.
        assert_eq!(
            lists.check("Bash", None),
            ToolCheck::Denied("Bash(rm:*)".into())
        );
        assert_eq!(
            policy(&["Bash(ls)"], &[]).check("Bash", None),
            ToolCheck::NotAllowed
        );
        assert_eq!(
            policy(&["Bash(ls)"], &[]).check("Bash", Some("ls")),
            ToolCheck::Allowed
        );
    }

    #[test]
    fn brackets_bruk_cant_check_are_left_to_the_agent() {
        let lists = policy(&["Edit(src/**)", "Read"], &["Read(.env)"]);
        assert_eq!(lists.check("Read", None), ToolCheck::Allowed);
        assert_eq!(lists.check("Edit", None), ToolCheck::Allowed);
        assert_eq!(lists.check("Write", None), ToolCheck::Allowed);
        assert_eq!(lists.check("Bash", Some("ls")), ToolCheck::NotAllowed);
        assert!(lists.allows_all_of("Edit"));
    }

    #[test]
    fn calls_known_only_by_kind_count_as_any_of_their_tools() {
        let lists = policy(&["Read", "Glob", "Edit"], &["Write"]);
        assert_eq!(lists.check_kind(ToolKind::Search, None), ToolCheck::Allowed);
        assert_eq!(
            lists.check_kind(ToolKind::Edit, None),
            ToolCheck::Denied("Write".into()),
            "a denied tool of the kind refuses the kind"
        );
        assert_eq!(
            lists.check_kind(ToolKind::Execute, Some("ls")),
            ToolCheck::NotAllowed
        );
        assert_eq!(
            lists.check_kind(ToolKind::Fetch, None),
            ToolCheck::NotAllowed
        );
        assert_eq!(lists.check_kind(ToolKind::Think, None), ToolCheck::Allowed);
        assert_eq!(lists.check_kind(ToolKind::Other, None), ToolCheck::Allowed);
        assert_eq!(
            policy(&["Bash(git:*)"], &[]).check_kind(ToolKind::Execute, Some("git status")),
            ToolCheck::Allowed
        );
    }

    #[test]
    fn held_back_names_the_rules_and_tools_behind_a_restriction() {
        let lists = policy(&["Read", "Edit", "Bash(git:*)"], &["Bash(rm:*)"]);
        assert_eq!(lists.held_back(&["Bash"]), ["Bash(rm:*)", "Bash"]);
        assert!(
            lists.held_back(EDIT_TOOLS).is_empty(),
            "Edit covers them all"
        );
        assert_eq!(
            policy(&["Read", "Write"], &[]).held_back(EDIT_TOOLS),
            ["Edit", "NotebookEdit"]
        );
        assert!(lists.held_back(&["Read"]).is_empty());
        assert!(policy(&[], &[]).held_back(&["Bash"]).is_empty());
    }

    #[test]
    fn mcp_servers_the_lists_rule_out_entirely_are_excluded() {
        assert!(!policy(&[], &[]).excludes_mcp_server("linear"));
        assert!(policy(&[], &["mcp__linear"]).excludes_mcp_server("linear"));
        assert!(policy(&[], &["mcp__linear__*"]).excludes_mcp_server("linear"));
        assert!(policy(&[], &["mcp__*"]).excludes_mcp_server("linear"));
        assert!(!policy(&[], &["mcp__linear__delete_issue"]).excludes_mcp_server("linear"));
        // An allow list without any of the server's tools leaves it out.
        assert!(policy(&["Read"], &[]).excludes_mcp_server("linear"));
        assert!(!policy(&["Read", "mcp__linear"], &[]).excludes_mcp_server("linear"));
        assert!(!policy(&["mcp__linear__get_issue"], &[]).excludes_mcp_server("linear"));
        assert!(!policy(&["mcp__lin*"], &[]).excludes_mcp_server("linear"));
        assert!(policy(&["mcp__linear"], &[]).excludes_mcp_server("linear-dev"));
        // Claude's spelling of a server name with dots.
        assert!(!policy(&["mcp__my_db"], &[]).excludes_mcp_server("my.db"));
        assert_eq!(claude_mcp_server_name("my.db server"), "my_db_server");
    }

    #[test]
    fn deny_rules_about_a_whole_server_deny_it() {
        assert!(policy(&[], &["mcp__linear"]).denies_mcp_server("linear"));
        assert!(policy(&[], &["mcp__*"]).denies_mcp_server("linear"));
        assert!(!policy(&[], &["mcp__linear__delete_issue"]).denies_mcp_server("linear"));
        assert!(
            !policy(&["Read"], &[]).denies_mcp_server("linear"),
            "an allow list that leaves a server out doesn't deny it"
        );
    }

    #[test]
    fn servers_an_mcp_list_names_count_as_allowed() {
        let lists = policy(&["Read", "mcp__web__fetch"], &["mcp__denied"]);
        let named = lists.allowing_mcp_servers(["linear", "web", "denied", "my.db"]);
        assert_eq!(
            named.allow,
            [
                "Read",
                "mcp__web__fetch",
                "mcp__linear__*",
                "mcp__denied__*",
                "mcp__my_db__*"
            ],
            "a server the allow list has rules about keeps just those"
        );
        assert!(!named.excludes_mcp_server("linear"));
        assert!(!named.excludes_mcp_server("my.db"));
        assert_eq!(
            named.check("mcp__linear__create_issue", None),
            ToolCheck::Allowed
        );
        assert_eq!(named.check("mcp__my_db__query", None), ToolCheck::Allowed);
        assert_eq!(named.check("mcp__web__fetch", None), ToolCheck::Allowed);
        assert_eq!(named.check("mcp__web__post", None), ToolCheck::NotAllowed);
        // Deny rules still win.
        assert!(named.excludes_mcp_server("denied"));
        assert_eq!(
            named.check("mcp__denied__x", None),
            ToolCheck::Denied("mcp__denied".into())
        );
        // Servers nothing names stay out, and so do the built-in tools the allow list leaves out.
        assert!(named.excludes_mcp_server("github"));
        assert_eq!(named.check("mcp__github__x", None), ToolCheck::NotAllowed);
        assert_eq!(named.check("Bash", Some("ls")), ToolCheck::NotAllowed);
        // An empty allow list allows everything already.
        let open = policy(&[], &["Bash"]).allowing_mcp_servers(["linear"]);
        assert!(open.allow.is_empty());
        assert_eq!(open.check("Edit", None), ToolCheck::Allowed);
    }

    #[test]
    fn rules_about_some_of_a_servers_tools_are_partial() {
        let lists = policy(
            &["Read", "mcp__linear__get_issue", "mcp__web"],
            &["mcp__web__post"],
        );
        assert_eq!(
            lists.partial_mcp_rules("linear"),
            ["mcp__linear__get_issue"]
        );
        assert_eq!(lists.partial_mcp_rules("web"), ["mcp__web__post"]);
        assert!(
            lists.partial_mcp_rules("other").is_empty(),
            "excluded altogether"
        );
    }

    #[test]
    fn policies_round_trip_and_default_to_empty() {
        let lists = policy(&["Read"], &["Bash"]);
        let json = serde_json::to_value(&lists).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "allow": ["Read"], "deny": ["Bash"] })
        );
        assert_eq!(serde_json::from_value::<ToolPolicy>(json).unwrap(), lists);
        assert_eq!(
            serde_json::from_value::<ToolPolicy>(serde_json::json!({})).unwrap(),
            ToolPolicy::default()
        );
    }
}

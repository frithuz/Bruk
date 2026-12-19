//! MCP servers for workflow steps and chats.
//!
//! The repository's MCP file is the only source: `.agents/mcp_config.json`, or the root `.mcp.json`
//! when that file doesn't exist. Never both. Bruk reads it
//! from the step's or chat turn's working directory, so a branch's MCP changes apply on that
//! branch, and keeps no servers of its own.
//!
//! An agent's and a step's `mcp:` lists, taken together, narrow the servers to the ones they
//! name and make those required. Agents over ACP get the chosen servers with every `${VAR}`
//! filled in from their environment ([`acp_session_servers`]), the same way for every agent.
//!
//! Every way a server can fail to reach the agent becomes an [`McpProblem`] the app shows as a
//! notification: an invalid file, a missing `${VAR}`, a server the agent can't reach over its
//! transport, or a server the agent reports as failed once it starts.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use factory_module_api::agent::{
    McpServerConfig, McpServerTransport, ToolCheck, ToolPolicy, mcp_tool_name,
};
use factory_secrets::ResolvedSecrets;
use factory_types::{ProjectId, SecretProblem};

pub use factory_types::{
    AGENTS_MCP_CONFIG_PATH, McpFix, McpOrigin, McpProblem, ProjectMcpFile, ROOT_MCP_JSON_PATH,
    env_references,
};

/// How an MCP server is reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    /// A local command speaking MCP over stdin/stdout.
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// A remote server over streamable HTTP (or the older SSE transport when `sse`).
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sse: bool,
    },
}

impl McpTransport {
    /// `command args…` or the URL, for lists.
    pub fn summary(&self) -> String {
        match self {
            Self::Stdio { command, args, .. } => {
                let mut out = command.clone();
                for arg in args {
                    out.push(' ');
                    out.push_str(arg);
                }
                out
            }
            Self::Http { url, .. } => url.clone(),
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { sse: true, .. } => "sse",
            Self::Http { .. } => "http",
        }
    }

    /// What [`Self::named_values`] lists: `env` for a command, `headers` for a URL.
    pub fn named_values_label(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "env",
            Self::Http { .. } => "headers",
        }
    }

    /// The environment variables (a command) or headers (a URL), by name, each with its value as
    /// the file writes it when the value uses `${VAR}`. Other values are `None`: they're written
    /// out in the file, perhaps a token, so the app shows only their name.
    pub fn named_values(&self) -> Vec<(&str, Option<&str>)> {
        let values = match self {
            Self::Stdio { env, .. } => env,
            Self::Http { headers, .. } => headers,
        };
        values
            .iter()
            .map(|(name, value)| {
                let shown = !env_references(value).is_empty();
                (name.as_str(), shown.then_some(value.as_str()))
            })
            .collect()
    }
}

/// One MCP server definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerDef {
    pub name: String,
    pub transport: McpTransport,
    /// Listed but not loaded (`"disabled": true` in the file).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

/// Local project settings only. Neither the repository's MCP file nor a server's
/// tool annotations can grant permission to start a server or run a tool.
pub type ChatMcpTrust = BTreeMap<String, TrustedChatServer>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatToolEffect {
    ReadOnly,
    Mutation,
}

/// The selected agent's resolved definition, supplied by Bruk, never by a provider.
/// Only an exact allow rule can be offered for a local write exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMcpAgent {
    pub canonical_id: String,
    pub name: String,
    pub definition: String,
    pub servers: Vec<String>,
    pub tools: ToolPolicy,
}

impl ChatMcpAgent {
    pub fn requests(&self, server: &str, tool: &str) -> bool {
        let qualified = mcp_tool_name(server, tool);
        (self.servers.is_empty() || self.servers.iter().any(|s| s == server))
            && self.tools.allow.iter().any(|rule| rule.trim() == qualified)
            && self.tools.check(&qualified, None) == ToolCheck::Allowed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AgentWrites {
    definition: String,
    tools: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedChatServer {
    /// Bind startup to the reviewed name and complete transport, without keeping a
    /// second copy of arguments, headers or credentials in project settings.
    definition: String,
    tools: BTreeMap<String, ChatToolEffect>,
    /// Local exceptions keyed by canonical agent id. Old reviews have none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agent_writes: BTreeMap<String, AgentWrites>,
}

impl TrustedChatServer {
    fn definition(server: &McpServerDef) -> String {
        fingerprint(&serde_json::to_vec(server).expect("MCP definitions serialize to JSON"))
    }

    /// Check the startup target before listing tools as well as before saving trust.
    pub fn check_server(server: &McpServerDef) -> Result<(), String> {
        if server.disabled {
            return Err("This server is disabled.".into());
        }
        match &server.transport {
            McpTransport::Stdio { command, args, .. }
                if !Path::new(command).is_absolute()
                    || command.contains("${")
                    || args.iter().any(|a| a.contains("${")) =>
            {
                return Err("Use an absolute command path and fixed arguments for read-only chats. Put variables in env.".into());
            }
            McpTransport::Http { url, .. } if url.contains("${") => {
                return Err(
                    "Use a fixed URL for read-only chats. Put variables in headers.".into(),
                );
            }
            _ => {}
        }
        Ok(())
    }

    /// Keep each exact selection associated with just one effect.
    pub fn new(server: &McpServerDef, reads: &[&str], mutations: &[&str]) -> Result<Self, String> {
        Self::check_server(server)?;
        let mut tools = BTreeMap::new();
        for (list, effect) in [
            (reads, ChatToolEffect::ReadOnly),
            (mutations, ChatToolEffect::Mutation),
        ] {
            for &tool in list {
                if !valid_tool_name(tool) {
                    return Err("The server supplied an unsupported tool name.".into());
                }
                if tools.insert(tool.to_owned(), effect).is_some() {
                    return Err(format!("List {tool} only once, in one group."));
                }
            }
        }
        if tools.is_empty() {
            return Err(
                "Select at least one tool to trust this server for read-only chats.".into(),
            );
        }
        Ok(Self {
            definition: Self::definition(server),
            tools,
            agent_writes: BTreeMap::new(),
        })
    }

    /// Called when saving the review. An exception cannot enable a blocked tool.
    pub fn allow_agent_write(&mut self, agent: &ChatMcpAgent, server: &str, tool: &str) {
        if self.effect(tool) != Some(ChatToolEffect::Mutation) || !agent.requests(server, tool) {
            return;
        }
        let grant = self
            .agent_writes
            .entry(agent.canonical_id.clone())
            .or_insert_with(|| AgentWrites {
                definition: agent.definition.clone(),
                tools: BTreeSet::new(),
            });
        if grant.definition == agent.definition {
            grant.tools.insert(tool.to_owned());
        }
    }

    pub fn allows_agent_write(&self, agent: &ChatMcpAgent, server: &str, tool: &str) -> bool {
        self.effect(tool) == Some(ChatToolEffect::Mutation)
            && self
                .agent_writes
                .get(&agent.canonical_id)
                .is_some_and(|grant| {
                    grant.definition == agent.definition && grant.tools.contains(tool)
                })
            && agent.requests(server, tool)
    }

    pub fn agent_write_count(&self) -> usize {
        self.agent_writes
            .values()
            .map(|grant| grant.tools.len())
            .sum()
    }

    pub fn matches(&self, server: &McpServerDef) -> bool {
        !server.disabled && self.definition == Self::definition(server)
    }

    pub fn effect(&self, tool: &str) -> Option<ChatToolEffect> {
        self.tools.get(tool).copied()
    }

    pub fn tools(&self) -> &BTreeMap<String, ChatToolEffect> {
        &self.tools
    }
}

/// A name must survive provider tool naming and policy matching literally.
pub fn valid_tool_name(tool: &str) -> bool {
    !tool.is_empty()
        && tool
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

impl McpServerDef {
    /// Whether the session preflight can use a fallback for this variable.
    pub fn has_fallback(&self, var: &str) -> bool {
        server_texts(self)
            .iter()
            .any(|text| reference_has_default(text, var))
    }

    /// The `${VAR}` names this server needs from the agent's environment, in order.
    pub fn env_references(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push_all = |text: &str| {
            for var in env_references(text) {
                if !out.contains(&var) {
                    out.push(var);
                }
            }
        };
        match &self.transport {
            McpTransport::Stdio { command, args, env } => {
                push_all(command);
                args.iter().for_each(|a| push_all(a));
                env.values().for_each(|v| push_all(v));
            }
            McpTransport::Http { url, headers, .. } => {
                push_all(url);
                headers.values().for_each(|v| push_all(v));
            }
        }
        out
    }
}

/// Server names become parts of tool names (`mcp__<name>__<tool>`), so they're limited to
/// letters, digits, `-` and `_`.
pub fn validate_server_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("server name can't be empty".to_owned());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "server name '{name}' can only use letters, digits, '-' and '_'"
        ));
    }
    Ok(())
}

/// Whether `${VAR}` in `text` has a `:-default`, so a missing variable isn't a problem.
fn reference_has_default(text: &str, var: &str) -> bool {
    text.contains(&format!("${{{var}:-"))
}

/// Replaces every `${VAR}` / `${VAR:-default}` in `text` with `lookup`'s value, or else its
/// default. A variable with neither stays as written, and the second value is `false`.
fn replace_references(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut complete = true;
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return (out, complete);
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((n, d)) => (n.trim(), Some(d)),
            None => (inner.trim(), None),
        };
        match lookup(name).or_else(|| default.map(str::to_owned)) {
            Some(value) => out.push_str(&value),
            None => {
                complete = false;
                out.push_str(&rest[start..start + 2 + end + 1]);
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    (out, complete)
}

// ---------------------------------------------------------------------------------------------
// The project file
// ---------------------------------------------------------------------------------------------

/// A server entry in the project file that Bruk couldn't use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidMcpEntry {
    pub name: String,
    pub reason: String,
}

/// The project's MCP servers, read from a step's or chat turn's working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMcpConfig {
    pub file: ProjectMcpFile,
    pub servers: Vec<McpServerDef>,
    pub invalid: Vec<InvalidMcpEntry>,
}

/// What a project has for MCP servers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProjectMcpState {
    /// Neither `.agents/mcp_config.json` nor `.mcp.json` exists.
    #[default]
    Absent,
    Loaded(ProjectMcpConfig),
    /// The file exists but can't be read or isn't valid JSON with an `mcpServers` object.
    Invalid {
        file: ProjectMcpFile,
        /// What's wrong, as a fragment that reads after the file's name (`isn't valid JSON: …`).
        message: String,
        /// The line it's on (counting from 1), when Bruk can tell.
        line: Option<usize>,
    },
}

impl ProjectMcpState {
    pub fn config(&self) -> Option<&ProjectMcpConfig> {
        match self {
            Self::Loaded(config) => Some(config),
            _ => None,
        }
    }

    pub fn file(&self) -> Option<ProjectMcpFile> {
        match self {
            Self::Absent => None,
            Self::Loaded(config) => Some(config.file),
            Self::Invalid { file, .. } => Some(*file),
        }
    }
}

/// Reads the project's MCP servers from `<dir>/.agents/mcp_config.json`, or from
/// `<dir>/.mcp.json` when the first doesn't exist. `dir` is the step's or chat turn's working
/// directory (the project's checkout, or a worktree of it).
pub fn load_project_mcp(dir: &Path) -> ProjectMcpState {
    for &file in ProjectMcpFile::LOOKUP_ORDER {
        let path = dir.join(file.relative_path());
        if !path.is_file() {
            continue;
        }
        return match fs::read(&path) {
            Ok(bytes) => match parse_mcp_json(&String::from_utf8_lossy(&bytes)) {
                Ok((servers, invalid)) => {
                    if !invalid.is_empty() {
                        for entry in &invalid {
                            // A malformed name or map key may contain an entire config value.
                            let (name, reason) = if validate_server_name(&entry.name).is_err() {
                                ("<invalid>", "invalid server name")
                            } else if entry.reason.ends_with("must be a string") {
                                (entry.name.as_str(), "invalid header or environment value")
                            } else {
                                (entry.name.as_str(), entry.reason.as_str())
                            };
                            log::warn!(target: "bruk::mcp",
                                "mcp.project_config.partial path={} servers={} invalid={} server={name} reason={reason}",
                                path.display(), servers.len(), invalid.len()
                            );
                        }
                    } else {
                        log::info!(target: "bruk::mcp",
                            "mcp.project_config.loaded path={} servers={}",
                            path.display(),
                            servers.len()
                        );
                    }
                    ProjectMcpState::Loaded(ProjectMcpConfig {
                        file,
                        servers,
                        invalid,
                    })
                }
                Err(McpFileError { message, line }) => {
                    log::warn!(
                        target: "bruk::mcp", "mcp.project_config.invalid path={} line={line:?} err={message}",
                        path.display()
                    );
                    ProjectMcpState::Invalid {
                        file,
                        message,
                        line,
                    }
                }
            },
            Err(err) => {
                log::warn!(
                    target: "bruk::mcp", "mcp.project_config.read_failed path={} err={:?}",
                    path.display(), err.kind()
                );
                ProjectMcpState::Invalid {
                    file,
                    message: format!("can't be read: {err}"),
                    line: None,
                }
            }
        };
    }
    ProjectMcpState::Absent
}

/// SHA-256 hex digest (MCP problem notifications are named with it).
pub fn fingerprint(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why an MCP file can't be used at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpFileError {
    /// What's wrong, as a fragment that reads after the file's name (`isn't valid JSON: …`).
    pub message: String,
    /// The line it's on (counting from 1), when Bruk can tell.
    pub line: Option<usize>,
}

impl std::fmt::Display for McpFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Parses an `{"mcpServers": {…}}` document (the format shared by `.mcp.json`, Claude Code,
/// Antigravity's `mcp_config.json`, VS Code and Cursor). Remote servers may give their address
/// as `url`, `serverUrl` (Antigravity) or `httpUrl`. Entries Bruk can't use are returned
/// separately instead of failing the whole file.
pub fn parse_mcp_json(
    raw: &str,
) -> Result<(Vec<McpServerDef>, Vec<InvalidMcpEntry>), McpFileError> {
    let doc: Value = serde_json::from_str(raw).map_err(|err| McpFileError {
        message: format!("isn't valid JSON: {err}"),
        line: (err.line() > 0).then_some(err.line()),
    })?;
    let servers = match doc.get("mcpServers") {
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(McpFileError {
                message: "has an 'mcpServers' that isn't an object".to_owned(),
                line: line_of(raw, "\"mcpServers\""),
            });
        }
        None if doc.is_object() => return Ok((Vec::new(), Vec::new())),
        None => {
            return Err(McpFileError {
                message: "isn't a JSON object with 'mcpServers'".to_owned(),
                line: raw
                    .lines()
                    .position(|l| !l.trim().is_empty())
                    .map(|i| i + 1),
            });
        }
    };
    let mut parsed = Vec::new();
    let mut invalid = Vec::new();
    // In name order, whatever order the file lists them in. serde_json's map keeps the file's
    // order only when a dependency turns on its `preserve_order` feature (the ACP SDK does), so
    // relying on its order would make builds disagree.
    let mut entries: Vec<(&String, &Value)> = servers.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    for (name, entry) in entries {
        match parse_server_entry(name, entry) {
            Ok(server) => parsed.push(server),
            Err(reason) => invalid.push(InvalidMcpEntry {
                name: name.clone(),
                reason,
            }),
        }
    }
    Ok((parsed, invalid))
}

/// The first line (counting from 1) of `raw` that has `needle`.
fn line_of(raw: &str, needle: &str) -> Option<usize> {
    raw.lines().position(|l| l.contains(needle)).map(|i| i + 1)
}

fn parse_server_entry(name: &str, entry: &Value) -> Result<McpServerDef, String> {
    validate_server_name(name)?;
    let obj = entry
        .as_object()
        .ok_or_else(|| "must be an object".to_owned())?;
    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let url = ["url", "serverUrl", "httpUrl"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str));
    let command = obj.get("command").and_then(Value::as_str);
    let transport = match (command, url) {
        (Some(_), Some(_)) => return Err("has both 'command' and a URL".to_owned()),
        (Some(command), None) => {
            if command.trim().is_empty() {
                return Err("'command' is empty".to_owned());
            }
            let args = match obj.get("args") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| "'args' must be a list of strings".to_owned())
                    })
                    .collect::<Result<_, _>>()?,
                Some(_) => return Err("'args' must be a list of strings".to_owned()),
            };
            McpTransport::Stdio {
                command: command.to_owned(),
                args,
                env: string_map(obj.get("env"), "env")?,
            }
        }
        (None, Some(url)) => McpTransport::Http {
            url: url.to_owned(),
            headers: string_map(obj.get("headers"), "headers")?,
            sse: kind == "sse",
        },
        (None, None) => return Err("needs a 'command' or a 'url'".to_owned()),
    };
    Ok(McpServerDef {
        name: name.to_owned(),
        transport,
        disabled,
    })
}

fn string_map(value: Option<&Value>, field: &str) -> Result<BTreeMap<String, String>, String> {
    match value {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => Ok((k.clone(), s.clone())),
                Value::Number(n) => Ok((k.clone(), n.to_string())),
                Value::Bool(b) => Ok((k.clone(), b.to_string())),
                _ => Err(format!("'{field}.{k}' must be a string")),
            })
            .collect(),
        Some(_) => Err(format!("'{field}' must be an object")),
    }
}

// ---------------------------------------------------------------------------------------------
// Resolution and preflight
// ---------------------------------------------------------------------------------------------

/// One server that will be handed to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpServer {
    pub def: McpServerDef,
    pub origin: McpOrigin,
    /// The agent or step names it, so it failing stops the step.
    pub required: bool,
}

/// A server the agent or step names that a deny rule in the agent's tool lists keeps out
/// ([`ResolvedMcpSet::leave_out_denied`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeniedMcpServer {
    pub server: String,
    /// The deny rule about every one of its tools (`mcp__linear`, `mcp__*`).
    pub rule: String,
}

/// What a read-only chat may start, including before secrets are resolved.
#[derive(Debug, Clone, Copy)]
pub struct ChatMcpAccess<'a> {
    pub trust: &'a ChatMcpTrust,
    pub supports_approval: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChatMcpExclusion {
    Untrusted,
    NoEligibleTools,
    CannotApprove,
}

/// The servers one step or chat turn gets, and why any others don't reach it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedMcpSet {
    pub servers: Vec<ResolvedMcpServer>,
    pub problems: Vec<McpProblem>,
    /// The project's MCP file, if it has one.
    pub project_file: Option<ProjectMcpFile>,
    /// Servers left out because the step is read-only and neither its agent nor its step
    /// names them ([`ResolvedMcpSet::keep_named_only`]), for the session to say so.
    pub unnamed_left_out: Vec<String>,
    /// Servers withheld before startup in a read-only chat.
    pub chat_left_out: BTreeMap<ChatMcpExclusion, Vec<String>>,
    /// Servers left out because the agent's tool allow list doesn't mention them and neither the
    /// agent nor the step names them ([`ResolvedMcpSet::leave_out_not_allowed`]), for the session
    /// to say so.
    pub not_allowed_left_out: Vec<String>,
    /// Servers the agent or step names that were left out because a deny rule in the agent's tool
    /// lists rules out their every tool ([`ResolvedMcpSet::leave_out_denied`]), for the session to
    /// say so.
    pub denied_left_out: Vec<DeniedMcpServer>,
}

impl ResolvedMcpSet {
    /// Apply before secret preflight, and again at the host boundary. In particular,
    /// never launch a command to find out whether it has any safe tools.
    pub fn keep_trusted_for_chat(&mut self, access: ChatMcpAccess<'_>, policy: &ToolPolicy) {
        let mut excluded = Vec::new();
        for server in &self.servers {
            let name = &server.def.name;
            let reason = match access.trust.get(name).filter(|t| t.matches(&server.def)) {
                _ if !access.supports_approval => ChatMcpExclusion::CannotApprove,
                None => ChatMcpExclusion::Untrusted,
                Some(trusted)
                    if trusted.tools.keys().any(|tool| {
                        policy.check(&mcp_tool_name(name, tool), None) == ToolCheck::Allowed
                    }) =>
                {
                    continue;
                }
                Some(_) => ChatMcpExclusion::NoEligibleTools,
            };
            self.chat_left_out
                .entry(reason)
                .or_default()
                .push(name.clone());
            excluded.push(name.clone());
        }
        self.leave_out(&excluded);
    }

    pub fn has_blocking_problem(&self) -> bool {
        self.problems.iter().any(|p| p.blocking)
    }

    pub fn blocking_summary(&self) -> Option<String> {
        let blocking: Vec<String> = self
            .problems
            .iter()
            .filter(|p| p.blocking)
            .map(McpProblem::title)
            .collect();
        (!blocking.is_empty()).then(|| blocking.join("; "))
    }

    pub fn server(&self, name: &str) -> Option<&ResolvedMcpServer> {
        self.servers.iter().find(|s| s.def.name == name)
    }

    /// Leaves out the servers named in `names` and the problems about them, as if the file
    /// didn't have them, even when the agent or step names them: servers the user chose to
    /// start without.
    pub fn leave_out(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        self.servers.retain(|s| !names.contains(&s.def.name));
        self.problems.retain(|p| {
            p.server
                .as_ref()
                .is_none_or(|server| !names.contains(server))
        });
    }

    /// Leaves out every server neither the agent nor the step names, and the problems about them,
    /// noting their names in [`Self::unnamed_left_out`]. Applies to read-only workflow steps
    /// (BRUK-93). Read-only chats use [`Self::keep_trusted_for_chat`] instead.
    pub fn keep_named_only(&mut self) {
        let unnamed: Vec<String> = self
            .servers
            .iter()
            .filter(|server| !server.required)
            .map(|server| server.def.name.clone())
            .collect();
        self.leave_out(&unnamed);
        for name in unnamed {
            if !self.unnamed_left_out.contains(&name) {
                self.unnamed_left_out.push(name);
            }
        }
    }

    /// Leaves out the servers in `names`, which the agent's tool allow list doesn't mention, and
    /// the problems about them, noting their names in [`Self::not_allowed_left_out`]. A server the
    /// agent or step names counts as allowed (BRUK-108), so these are servers nothing names.
    pub fn leave_out_not_allowed(&mut self, names: &[String]) {
        self.leave_out(names);
        for name in names {
            if !self.not_allowed_left_out.contains(name) {
                self.not_allowed_left_out.push(name.clone());
            }
        }
    }

    /// Leaves out the servers in `denied`, each with the deny rule in the agent's tool lists that
    /// rules out its every tool (`(server, rule)`), and the problems about them. The ones the agent
    /// or step names, which it would otherwise have to have, are noted in
    /// [`Self::denied_left_out`]; leaving out the others is what the rule asks for.
    pub fn leave_out_denied(&mut self, denied: &[(String, String)]) {
        for (server, rule) in denied {
            if self.is_required(server)
                && !self
                    .denied_left_out
                    .iter()
                    .any(|left_out| &left_out.server == server)
            {
                self.denied_left_out.push(DeniedMcpServer {
                    server: server.clone(),
                    rule: rule.clone(),
                });
            }
        }
        let names: Vec<String> = denied.iter().map(|(server, _)| server.clone()).collect();
        self.leave_out(&names);
    }

    /// Short description for a step's inspector (`MCP: linear, playwright`).
    pub fn summary(&self) -> String {
        if self.servers.is_empty() {
            return "MCP: none".to_owned();
        }
        format!(
            "MCP: {}",
            self.servers
                .iter()
                .map(|s| s.def.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    fn is_required(&self, name: &str) -> bool {
        self.server(name).is_some_and(|s| s.required)
    }

    fn push_problem(
        &mut self,
        server: Option<&str>,
        origin: Option<McpOrigin>,
        reason: String,
        fix: McpFix,
    ) {
        let blocking = server.is_some_and(|name| self.is_required(name));
        self.problems.push(McpProblem {
            server: server.map(str::to_owned),
            origin,
            reason,
            fix,
            blocking,
        });
    }

    fn drop_server(&mut self, name: &str) {
        self.servers.retain(|s| s.def.name != name);
    }
}

/// The fix for a server of `origin` that doesn't work.
fn edit_fix(origin: McpOrigin) -> McpFix {
    match origin {
        McpOrigin::Project(file) => McpFix::EditProjectFile(file),
        McpOrigin::RemovedBrukList => McpFix::None,
    }
}

/// Chooses the servers one step or chat turn gets from the project's MCP file.
///
/// `allowlist` is the union of the agent's and the step's `mcp:` names. It narrows the servers
/// to the ones it names, and each of those is required. Empty means every enabled server.
pub fn resolve_mcp_servers(project: &ProjectMcpState, allowlist: &[String]) -> ResolvedMcpSet {
    let mut set = ResolvedMcpSet {
        project_file: project.file(),
        ..Default::default()
    };
    match project {
        ProjectMcpState::Absent => {}
        ProjectMcpState::Invalid { file, message, .. } => {
            set.problems.push(McpProblem {
                server: None,
                origin: Some(McpOrigin::Project(*file)),
                reason: format!(
                    "The project's {} {message}, so none of its MCP servers load.",
                    file.relative_path()
                ),
                fix: McpFix::EditProjectFile(*file),
                blocking: !allowlist.is_empty(),
            });
        }
        ProjectMcpState::Loaded(config) => {
            let origin = McpOrigin::Project(config.file);
            for entry in &config.invalid {
                set.problems.push(McpProblem {
                    server: Some(entry.name.clone()),
                    origin: Some(origin),
                    reason: format!("can't be used: {}", entry.reason),
                    fix: McpFix::EditProjectFile(config.file),
                    blocking: allowlist.contains(&entry.name),
                });
            }
            for server in config.servers.iter().filter(|s| !s.disabled) {
                set.servers.push(ResolvedMcpServer {
                    def: server.clone(),
                    origin,
                    required: false,
                });
            }
        }
    }

    if allowlist.is_empty() {
        return set;
    }
    set.servers.retain_mut(|server| {
        server.required = allowlist.contains(&server.def.name);
        server.required
    });
    for name in allowlist {
        if set.server(name).is_some() {
            continue;
        }
        // A problem with the file or the entry already says why it's missing; now it stops
        // the step.
        let mut reported = false;
        for problem in set
            .problems
            .iter_mut()
            .filter(|p| p.server.is_none() || p.server.as_deref() == Some(name.as_str()))
        {
            problem.blocking = true;
            reported = true;
        }
        if reported {
            continue;
        }
        let disabled = project
            .config()
            .is_some_and(|c| c.servers.iter().any(|s| s.disabled && s.name == *name));
        let reason = match set.project_file {
            Some(file) if disabled => format!(
                "is needed by this step, but it's turned off (\"disabled\": true) in {}.",
                file.relative_path()
            ),
            Some(file) => format!(
                "is needed by this step, but {} has no server with that name.",
                file.relative_path()
            ),
            None => format!(
                "is needed by this step, but the project has no {AGENTS_MCP_CONFIG_PATH} (or {ROOT_MCP_JSON_PATH})."
            ),
        };
        set.problems.push(McpProblem {
            server: Some(name.clone()),
            origin: None,
            reason,
            fix: set
                .project_file
                .map_or(McpFix::None, McpFix::EditProjectFile),
            blocking: true,
        });
    }
    set
}

/// Checks the servers' `${VAR}`s against [`ResolvedSecrets`] (the agent's environment) before
/// the agent starts:
/// - An existing secret record that failed to read (`resolved.failures`) always blocks (never
///   masked by `${VAR:-default}`), and is returned as a dedicated [`SecretProblem`].
/// - A variable that isn't set and has no default drops its server with a problem, which says
///   so when the variable is a secret saved as "MCP servers only" (no longer delivered).
/// - Excluded, unshared or undelivered secrets (`resolved.strip_from_child_env`) never fall
///   through to the host environment.
pub fn preflight_mcp_servers_with_secrets(
    set: &mut ResolvedMcpSet,
    resolved: &ResolvedSecrets,
    project_id: Option<ProjectId>,
) -> Vec<SecretProblem> {
    use secrecy::ExposeSecret;

    type FailedMcpRecord = (String, McpOrigin, Vec<(String, McpFix, bool)>);
    let mut secret_problems: Vec<SecretProblem> = Vec::new();
    let mut failed_mcp: Vec<FailedMcpRecord> = Vec::new();

    for server in &set.servers {
        let mut reasons: Vec<(String, McpFix, bool)> = Vec::new();
        let texts = server_texts(&server.def);
        for var in server.def.env_references() {
            // 1. Fail-stop: an existing secret record that failed to read ALWAYS blocks,
            //    even if `${VAR:-default}` is present or the server is optional.
            if let Some((_, failure)) = resolved
                .failures
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&var))
            {
                let problem = failure.to_problem(project_id);
                reasons.push((problem.reason.clone(), McpFix::None, true));
                if !secret_problems
                    .iter()
                    .any(|p| p.dedupe_key() == problem.dedupe_key())
                {
                    secret_problems.push(problem);
                }
                continue;
            }

            let has_default = texts.iter().any(|t| reference_has_default(t, &var));

            // 2. Exclusion barrier: excluded or unshared App secrets NEVER fall through to host env.
            let is_stripped = resolved
                .strip_from_child_env
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&var));
            let resolved_val = resolved
                .values
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&var))
                .map(|(_, rv)| rv.value.expose_secret());
            let present = if let Some(val) = resolved_val {
                !val.is_empty()
            } else if is_stripped {
                false
            } else {
                std::env::var(&var).is_ok_and(|v| !v.is_empty())
            };

            if !has_default && !present {
                let blocking = set.is_required(&server.def.name);
                let not_delivered = resolved
                    .not_delivered
                    .iter()
                    .find(|k| k.eq_ignore_ascii_case(&var));
                let reason = match not_delivered {
                    Some(name) => format!(
                        "needs {name}, a secret saved as \"MCP servers only\", which Bruk no longer gives to MCP servers. Sign the server in through the agent instead, or switch {name} to \"Agent and steps\" in Environment & Secrets (the agent can see it then)."
                    ),
                    None => format!(
                        "needs {var}, which isn't set. Add it in Project Settings › Environment."
                    ),
                };
                reasons.push((reason, McpFix::SetEnvVar(var.clone()), blocking));
            }
        }
        if !reasons.is_empty() {
            failed_mcp.push((server.def.name.clone(), server.origin, reasons));
        }
    }

    for (name, origin, reasons) in failed_mcp {
        for (reason, fix, blocking) in reasons {
            set.problems.push(McpProblem {
                server: Some(name.clone()),
                origin: Some(origin),
                reason,
                fix,
                blocking,
            });
        }
        set.drop_server(&name);
    }

    secret_problems
}

/// Checks the servers' `${VAR}`s before the agent starts: a server that needs a variable that
/// isn't set (and has no default) is dropped from the set, since the agent would only fail to
/// start it, and recorded as a problem.
///
/// `lookup` resolves variables the way the agent's process will see them (the project's
/// environment, then Bruk's own).
pub fn preflight_mcp_servers(set: &mut ResolvedMcpSet, lookup: &dyn Fn(&str) -> Option<String>) {
    let mut failed = Vec::new();
    for server in &set.servers {
        let texts = server_texts(&server.def);
        let missing: Vec<String> = server
            .def
            .env_references()
            .into_iter()
            .filter(|var| {
                !texts.iter().any(|t| reference_has_default(t, var))
                    && lookup(var).is_none_or(|v| v.is_empty())
            })
            .collect();
        if !missing.is_empty() {
            failed.push((server.def.name.clone(), server.origin, missing));
        }
    }
    for (name, origin, missing) in failed {
        for var in missing {
            set.push_problem(
                Some(&name),
                Some(origin),
                format!("needs {var}, which isn't set. Add it in Project Settings › Environment."),
                McpFix::SetEnvVar(var),
            );
        }
        set.drop_server(&name);
    }
}

fn server_texts(def: &McpServerDef) -> Vec<&str> {
    match &def.transport {
        McpTransport::Stdio { command, args, env } => std::iter::once(command.as_str())
            .chain(args.iter().map(String::as_str))
            .chain(env.values().map(String::as_str))
            .collect(),
        McpTransport::Http { url, headers, .. } => std::iter::once(url.as_str())
            .chain(headers.values().map(String::as_str))
            .collect(),
    }
}

// ---------------------------------------------------------------------------------------------
// Agents over ACP
// ---------------------------------------------------------------------------------------------

/// The servers of `set` as an ACP session takes them, with every `${VAR}` in their command,
/// args, env, URL and headers filled in from `env`: the environment the agent already gets (the
/// project's variables and its "Agent and steps" secrets).
///
/// Names match case-insensitively, like secrets, with an exact match first. A
/// `${VAR:-default}` whose name isn't set gets its default; any other name that isn't set stays
/// as written. Antigravity doesn't expand variables itself, so filling them in here gives every
/// agent the same servers.
pub fn acp_session_servers(
    set: &ResolvedMcpSet,
    env: &BTreeMap<String, String>,
) -> Vec<McpServerConfig> {
    set.servers
        .iter()
        .map(|server| server.def.for_session(env))
        .collect()
}

impl McpServerDef {
    /// The same parameter expansion for an agent and an explicit tools/list request.
    pub fn for_session(&self, env: &BTreeMap<String, String>) -> McpServerConfig {
        let lookup = |name: &str| {
            env.get(name)
                .or_else(|| {
                    env.iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(name))
                        .map(|(_, value)| value)
                })
                .cloned()
        };
        let fill = |text: &str| replace_references(text, &lookup).0;
        let fill_map = |map: &BTreeMap<String, String>| -> BTreeMap<String, String> {
            map.iter().map(|(k, v)| (k.clone(), fill(v))).collect()
        };
        let transport = match &self.transport {
            McpTransport::Stdio {
                command,
                args,
                env: vars,
            } => McpServerTransport::Stdio {
                command: fill(command),
                args: args.iter().map(|a| fill(a)).collect(),
                env: fill_map(vars),
            },
            McpTransport::Http {
                url,
                headers,
                sse: true,
            } => McpServerTransport::Sse {
                url: fill(url),
                headers: fill_map(headers),
            },
            McpTransport::Http { url, headers, .. } => McpServerTransport::Http {
                url: fill(url),
                headers: fill_map(headers),
            },
        };
        McpServerConfig::new(self.name.clone(), transport)
    }
}

// ---------------------------------------------------------------------------------------------
// Failures the agents report once they start
// ---------------------------------------------------------------------------------------------

/// A server the provider reported as failed to start or connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRuntimeFailure {
    pub server: String,
    pub reason: String,
}

/// What an agent's report of a server it couldn't start says, as a fragment that reads after
/// the server's name: `failed to start: …`, or `failed to start or connect` without a reason.
pub fn start_failure_reason(message: Option<&str>) -> String {
    match message.map(str::trim).filter(|message| !message.is_empty()) {
        Some(message) => format!("failed to start: {message}"),
        None => "failed to start or connect".to_owned(),
    }
}

/// Turns a provider's report into a problem for the set the step was given. `None` for servers
/// Bruk didn't hand over (the provider's own), so they don't raise notifications.
pub fn runtime_problem(set: &ResolvedMcpSet, failure: &McpRuntimeFailure) -> Option<McpProblem> {
    let server = set.server(&failure.server)?;
    Some(McpProblem {
        server: Some(server.def.name.clone()),
        origin: Some(server.origin),
        reason: failure.reason.clone(),
        fix: edit_fix(server.origin),
        blocking: server.required,
    })
}

/// Collects runtime failures once per server (an agent can report one several times).
#[derive(Debug, Default)]
pub struct McpFailureTracker {
    seen: BTreeSet<String>,
}

impl McpFailureTracker {
    /// The problem for `failure` the first time a server fails; `None` for repeats and for
    /// servers Bruk didn't hand over.
    pub fn record(
        &mut self,
        set: &ResolvedMcpSet,
        failure: &McpRuntimeFailure,
    ) -> Option<McpProblem> {
        let problem = runtime_problem(set, failure)?;
        self.seen.insert(failure.server.clone()).then_some(problem)
    }

    /// A server of `set` the agent reported ready: it no longer counts as failed, and it comes
    /// back so the errors reported for it before can clear. `None` for servers Bruk didn't hand
    /// over.
    pub fn ready(&mut self, set: &ResolvedMcpSet, name: &str) -> Option<(String, McpOrigin)> {
        let server = set.server(name)?;
        self.seen.remove(name);
        Some((server.def.name.clone(), server.origin))
    }

    /// Servers with no outstanding failure, including those the agent never reported on.
    pub fn healthy(&self, set: &ResolvedMcpSet) -> Vec<(String, McpOrigin)> {
        set.servers
            .iter()
            .filter(|s| !self.seen.contains(&s.def.name))
            .map(|s| (s.def.name.clone(), s.origin))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stdio(name: &str, command: &str) -> McpServerDef {
        McpServerDef {
            name: name.to_owned(),
            transport: McpTransport::Stdio {
                command: command.to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            disabled: false,
        }
    }

    fn loaded(file: ProjectMcpFile, servers: Vec<McpServerDef>) -> ProjectMcpState {
        ProjectMcpState::Loaded(ProjectMcpConfig {
            file,
            servers,
            invalid: Vec::new(),
        })
    }

    fn names(set: &ResolvedMcpSet) -> Vec<&str> {
        set.servers.iter().map(|s| s.def.name.as_str()).collect()
    }

    #[test]
    fn chat_trust_is_for_one_definition_and_exact_tools() {
        let mut server = stdio("local", "from-path");
        assert!(TrustedChatServer::new(&server, &["get_issue"], &[]).is_err());
        server = stdio("local", "/bin/tool");
        for (reads, mutations) in [
            (&[][..], &[][..]),
            (&["*"], &[]),
            (&["get_issue"], &["get_issue"]),
        ] {
            assert!(TrustedChatServer::new(&server, reads, mutations).is_err());
        }
        let trusted = TrustedChatServer::new(&server, &["get_issue"], &["create_issue"]).unwrap();
        assert!(trusted.matches(&server));
        assert_eq!(trusted.effect("get_issue"), Some(ChatToolEffect::ReadOnly));
        assert_eq!(trusted.effect("get_issues"), None);
        assert!(!trusted.matches(&stdio("local", "/bin/replacement")));
        let mut remote = parse_mcp_json(r#"{"mcpServers":{"tracker":{"url":"https://tracker.example/mcp","headers":{"Authorization":"a-token"}}}}"#).unwrap().0.remove(0);
        let trust = TrustedChatServer::new(&remote, &["get_issue"], &["update_issue"]).unwrap();
        let saved = serde_json::to_string(&trust).unwrap();
        assert!(!saved.contains("a-token"));
        let saved: TrustedChatServer = serde_json::from_str(&saved).unwrap();
        assert!(saved.matches(&remote));
        if let McpTransport::Http { headers, .. } = &mut remote.transport {
            headers.insert("Extra".into(), "another-value".into());
        }
        assert!(!saved.matches(&remote));
    }

    #[test]
    fn chat_write_exceptions_need_a_local_grant_and_an_exact_allowed_tool() {
        let server = stdio("tracker", "/bin/demo");
        let original = TrustedChatServer::new(&server, &["get"], &["create", "update"]).unwrap();
        let mut planning = ChatMcpAgent {
            canonical_id: "project/planning".into(),
            name: "Planning".into(),
            definition: "reviewed".into(),
            servers: vec!["tracker".into()],
            tools: ToolPolicy::new(
                [
                    "mcp__tracker__get",
                    "mcp__tracker__create",
                    "mcp__tracker__update",
                    "mcp__tracker__delete",
                ],
                Vec::<String>::new(),
            ),
        };
        let saved = serde_json::to_string(&original).unwrap();
        assert!(!saved.contains("agent_writes"));
        let mut trust: TrustedChatServer = serde_json::from_str(&saved).unwrap();
        assert!(!trust.allows_agent_write(&planning, "tracker", "create"));
        for tool in ["get", "create", "update", "delete"] {
            trust.allow_agent_write(&planning, "tracker", tool);
        }
        let trust: TrustedChatServer =
            serde_json::from_str(&serde_json::to_string(&trust).unwrap()).unwrap();
        assert_eq!(trust.agent_write_count(), 2);
        assert!(trust.allows_agent_write(&planning, "tracker", "create"));
        assert!(trust.allows_agent_write(&planning, "tracker", "update"));
        assert!(!trust.allows_agent_write(&planning, "tracker", "delete"));
        for other in [
            ChatMcpAgent {
                canonical_id: "builtin/planning".into(),
                ..planning.clone()
            },
            ChatMcpAgent {
                definition: "changed".into(),
                ..planning.clone()
            },
            ChatMcpAgent {
                servers: vec!["elsewhere".into()],
                ..planning.clone()
            },
        ] {
            assert!(!trust.allows_agent_write(&other, "tracker", "create"));
        }
        planning.tools.deny.push("mcp__tracker__create".into());
        assert!(!trust.allows_agent_write(&planning, "tracker", "create"));
        planning.tools.deny.clear();
        for rule in ["mcp__tracker", "mcp__tracker__*", "mcp__*"] {
            planning.tools.allow = vec![rule.into()];
            assert!(!trust.allows_agent_write(&planning, "tracker", "create"));
        }
    }

    #[test]
    fn agents_mcp_config_wins_over_root_mcp_json_and_they_never_merge() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"root":{"command":"a"}}}"#,
        )
        .unwrap();
        let state = load_project_mcp(dir.path());
        let config = state.config().unwrap();
        assert_eq!(config.file, ProjectMcpFile::RootMcpJson);
        assert_eq!(config.servers[0].name, "root");

        fs::create_dir_all(dir.path().join(".agents")).unwrap();
        fs::write(
            dir.path().join(".agents/mcp_config.json"),
            r#"{"mcpServers":{"agents":{"serverUrl":"https://x/mcp","headers":{"A":"b"}}}}"#,
        )
        .unwrap();
        let state = load_project_mcp(dir.path());
        let config = state.config().unwrap();
        assert_eq!(config.file, ProjectMcpFile::AgentsMcpConfig);
        assert_eq!(
            config.servers.iter().map(|s| &s.name).collect::<Vec<_>>(),
            ["agents"]
        );
        assert!(matches!(
            config.servers[0].transport,
            McpTransport::Http { ref url, .. } if url == "https://x/mcp"
        ));
    }

    #[test]
    fn missing_project_file_is_absent_and_bad_json_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_project_mcp(dir.path()), ProjectMcpState::Absent);
        fs::write(dir.path().join(".mcp.json"), "{nope").unwrap();
        assert!(matches!(
            load_project_mcp(dir.path()),
            ProjectMcpState::Invalid {
                file: ProjectMcpFile::RootMcpJson,
                ..
            }
        ));
    }

    #[test]
    fn an_invalid_file_says_which_line_is_wrong() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".agents")).unwrap();
        let path = dir.path().join(".agents/mcp_config.json");
        // The comma after "a"'s entry is missing.
        fs::write(
            &path,
            "{\n  \"mcpServers\": {\n    \"a\": {\"command\": \"x\"}\n    \"b\": {\"command\": \"y\"}\n  }\n}\n",
        )
        .unwrap();
        let ProjectMcpState::Invalid {
            file,
            message,
            line,
        } = load_project_mcp(dir.path())
        else {
            panic!("the file should be invalid");
        };
        assert_eq!(file, ProjectMcpFile::AgentsMcpConfig);
        assert_eq!(line, Some(4));
        assert!(message.starts_with("isn't valid JSON: "), "{message}");

        fs::write(&path, "{\n  \"other\": 1,\n  \"mcpServers\": []\n}\n").unwrap();
        assert!(matches!(
            load_project_mcp(dir.path()),
            ProjectMcpState::Invalid { line: Some(3), ref message, .. }
                if message == "has an 'mcpServers' that isn't an object"
        ));

        fs::write(&path, "\n[1, 2]\n").unwrap();
        assert!(matches!(
            load_project_mcp(dir.path()),
            ProjectMcpState::Invalid { line: Some(2), .. }
        ));
    }

    #[test]
    fn env_and_headers_show_only_values_written_with_variables() {
        let (servers, _) = parse_mcp_json(
            r#"{"mcpServers":{
                "cmd":{"command":"x","env":{"TOKEN":"${GITHUB_TOKEN}","LEVEL":"debug","URL":"${HOST:-localhost}/api"}},
                "web":{"url":"https://e/mcp","headers":{"Authorization":"Bearer ${DOCS_TOKEN}","X-Key":"sk-abc"}}
            }}"#,
        )
        .unwrap();
        let cmd = servers.iter().find(|s| s.name == "cmd").unwrap();
        assert_eq!(cmd.transport.named_values_label(), "env");
        assert_eq!(
            cmd.transport.named_values(),
            [
                ("LEVEL", None),
                ("TOKEN", Some("${GITHUB_TOKEN}")),
                ("URL", Some("${HOST:-localhost}/api")),
            ]
        );
        let web = servers.iter().find(|s| s.name == "web").unwrap();
        assert_eq!(web.transport.named_values_label(), "headers");
        assert_eq!(
            web.transport.named_values(),
            [
                ("Authorization", Some("Bearer ${DOCS_TOKEN}")),
                ("X-Key", None),
            ]
        );
    }

    #[test]
    fn parses_antigravity_and_claude_shapes_and_reports_bad_entries() {
        let (servers, invalid) = parse_mcp_json(
            r#"{"mcpServers":{
                "st":{"command":"python3","args":["-I","x.py"],"env":{"TOK":"abc"},"disabled":false},
                "web":{"disabled":true,"headers":{"Authorization":"Bearer x"},"serverUrl":"https://e/mcp"},
                "old":{"type":"sse","url":"https://e/sse"},
                "bad":{"args":["x"]},
                "bad name":{"command":"x"}
            }}"#,
        )
        .unwrap();
        assert_eq!(servers.len(), 3);
        let web = servers.iter().find(|s| s.name == "web").unwrap();
        assert!(web.disabled);
        let old = servers.iter().find(|s| s.name == "old").unwrap();
        assert_eq!(old.transport.kind_label(), "sse");
        assert_eq!(invalid.len(), 2);
    }

    #[test]
    fn the_project_file_loads_as_it_is_without_approval() {
        let mut off = stdio("off", "x");
        off.disabled = true;
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("a", "x"), off, stdio("b", "x")],
        );
        let set = resolve_mcp_servers(&project, &[]);
        assert_eq!(names(&set), ["a", "b"]);
        assert!(set.problems.is_empty());
        assert!(set.servers.iter().all(|s| !s.required));
        assert_eq!(set.summary(), "MCP: a, b");

        let invalid = ProjectMcpState::Invalid {
            file: ProjectMcpFile::RootMcpJson,
            message: "isn't valid JSON".to_owned(),
            line: Some(1),
        };
        let set = resolve_mcp_servers(&invalid, &[]);
        assert!(set.servers.is_empty());
        assert!(!set.has_blocking_problem(), "nothing needed a server");
        let set = resolve_mcp_servers(&invalid, &["a".to_owned()]);
        assert_eq!(set.problems.len(), 1, "{:?}", set.problems);
        assert!(
            set.problems[0].blocking,
            "the step needed one of its servers"
        );

        assert!(
            resolve_mcp_servers(&ProjectMcpState::Absent, &[])
                .problems
                .is_empty()
        );
    }

    #[test]
    fn allowlist_narrows_and_makes_named_servers_required() {
        let mut off = stdio("off", "x");
        off.disabled = true;
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("a", "x"), stdio("b", "x"), off],
        );
        let set = resolve_mcp_servers(&project, &["b".into(), "missing".into(), "off".into()]);
        assert_eq!(names(&set), ["b"]);
        assert!(set.server("b").unwrap().required);
        let reason = |name: &str| {
            let problem = set
                .problems
                .iter()
                .find(|p| p.server.as_deref() == Some(name))
                .unwrap();
            assert!(problem.blocking);
            assert_eq!(
                problem.fix,
                McpFix::EditProjectFile(ProjectMcpFile::AgentsMcpConfig)
            );
            problem.reason.clone()
        };
        assert!(reason("missing").contains("has no server with that name"));
        assert!(reason("off").contains("turned off"));

        let set = resolve_mcp_servers(&ProjectMcpState::Absent, &["a".into()]);
        assert!(set.has_blocking_problem());
        assert_eq!(set.problems[0].fix, McpFix::None);
    }

    #[test]
    fn keeping_named_servers_only_leaves_out_the_rest_and_says_which() {
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("a", "x"), stdio("b", "x")],
        );
        // Without an `mcp:` list nothing is named, so nothing is kept.
        let mut set = resolve_mcp_servers(&project, &[]);
        set.problems.push(McpProblem {
            server: Some("a".to_owned()),
            origin: None,
            reason: "needs a variable".to_owned(),
            fix: McpFix::None,
            blocking: false,
        });
        set.keep_named_only();
        assert!(set.servers.is_empty());
        assert!(set.problems.is_empty(), "{:?}", set.problems);
        assert_eq!(set.unnamed_left_out, ["a", "b"]);
        assert_eq!(set.summary(), "MCP: none");
        set.keep_named_only();
        assert_eq!(set.unnamed_left_out, ["a", "b"], "the names are noted once");

        // Named servers stay.
        let mut set = resolve_mcp_servers(&project, &["b".into()]);
        set.keep_named_only();
        assert_eq!(names(&set), ["b"]);
        assert!(set.unnamed_left_out.is_empty());
    }

    #[test]
    fn servers_the_allow_list_leaves_out_are_noted_once_with_their_problems_gone() {
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("a", "x"), stdio("b", "x")],
        );
        let mut set = resolve_mcp_servers(&project, &[]);
        set.problems.push(McpProblem {
            server: Some("a".to_owned()),
            origin: None,
            reason: "needs a variable".to_owned(),
            fix: McpFix::None,
            blocking: false,
        });
        set.leave_out_not_allowed(&["a".into()]);
        set.leave_out_not_allowed(&["a".into()]);
        assert_eq!(names(&set), ["b"]);
        assert!(set.problems.is_empty(), "{:?}", set.problems);
        assert_eq!(set.not_allowed_left_out, ["a"]);
        assert!(set.unnamed_left_out.is_empty());
    }

    #[test]
    fn denied_servers_are_left_out_and_the_named_ones_noted_with_their_rule() {
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("a", "x"), stdio("b", "x"), stdio("c", "x")],
        );
        let mut set = resolve_mcp_servers(&project, &["a".into(), "b".into()]);
        set.problems.push(McpProblem {
            server: Some("a".to_owned()),
            origin: None,
            reason: "needs a variable".to_owned(),
            fix: McpFix::None,
            blocking: true,
        });
        let denied = [("a".to_owned(), "mcp__a".to_owned())];
        set.leave_out_denied(&denied);
        set.leave_out_denied(&denied);
        assert_eq!(names(&set), ["b"]);
        assert!(set.problems.is_empty(), "{:?}", set.problems);
        assert_eq!(
            set.denied_left_out,
            [DeniedMcpServer {
                server: "a".to_owned(),
                rule: "mcp__a".to_owned(),
            }],
            "noted once"
        );

        // A server nothing names is left out as the rule asks, without a note.
        let mut set = resolve_mcp_servers(&project, &[]);
        set.leave_out_denied(&[("c".to_owned(), "mcp__*".to_owned())]);
        assert_eq!(names(&set), ["a", "b"]);
        assert!(set.denied_left_out.is_empty());
    }

    #[test]
    fn preflight_drops_servers_missing_a_variable_but_doesnt_look_for_commands() {
        let mut env_server = stdio("tok", "sh");
        if let McpTransport::Stdio { env, .. } = &mut env_server.transport {
            env.insert("TOKEN".into(), "${LINEAR_TOKEN}".into());
            env.insert("OPT".into(), "${OPTIONAL:-x}".into());
        }
        assert!(env_server.has_fallback("OPTIONAL"));
        assert!(!env_server.has_fallback("LINEAR_TOKEN"));
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![
                env_server,
                stdio("nocmd", "definitely-not-a-real-binary-xyz"),
                stdio("ok", "sh"),
            ],
        );
        let mut set = resolve_mcp_servers(&project, &["tok".into(), "nocmd".into()]);
        let lookup = |k: &str| (k == "PATH").then(|| "/bin:/usr/bin".to_owned());
        preflight_mcp_servers(&mut set, &lookup);
        assert_eq!(
            names(&set),
            ["nocmd"],
            "the agent reports a command that won't start"
        );
        assert_eq!(set.problems.len(), 1);
        assert!(set.problems[0].blocking);
        assert_eq!(
            set.problems[0].fix,
            McpFix::SetEnvVar("LINEAR_TOKEN".into())
        );
        assert!(
            set.problems[0]
                .title()
                .contains("'tok' (.agents/mcp_config.json)")
        );
    }

    #[test]
    fn a_missing_variable_points_to_the_projects_environment_tab() {
        let mut server = stdio("tok", "sh");
        if let McpTransport::Stdio { env, .. } = &mut server.transport {
            env.insert("TOKEN".into(), "${BRUK_TEST_UNSET_TOKEN_148}".into());
        }
        let project = loaded(ProjectMcpFile::AgentsMcpConfig, vec![server]);
        let expected = "needs BRUK_TEST_UNSET_TOKEN_148, which isn't set. Add it in Project Settings › Environment.";

        let mut set = resolve_mcp_servers(&project, &["tok".into()]);
        preflight_mcp_servers(&mut set, &|_| None);
        assert_eq!(set.problems.len(), 1, "{:?}", set.problems);
        assert_eq!(set.problems[0].reason, expected);

        let mut set = resolve_mcp_servers(&project, &["tok".into()]);
        let secret_problems =
            preflight_mcp_servers_with_secrets(&mut set, &ResolvedSecrets::default(), Some(1));
        assert!(secret_problems.is_empty(), "{secret_problems:?}");
        assert_eq!(set.problems.len(), 1, "{:?}", set.problems);
        assert_eq!(set.problems[0].reason, expected);
        assert_eq!(
            set.problems[0].fix,
            McpFix::SetEnvVar("BRUK_TEST_UNSET_TOKEN_148".into())
        );
    }

    #[test]
    fn servers_come_in_name_order_whatever_the_files_order() {
        let (servers, invalid) = parse_mcp_json(
            r#"{"mcpServers":{"zeta":{"command":"z"},"Bad Name":{"command":"b"},"alpha":{"url":"https://a/mcp"},"mid":{"command":"m"},"Also Bad":{"command":"c"}}}"#,
        )
        .unwrap();
        let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
        assert_eq!(names, ["alpha", "mid", "zeta"]);
        let invalid: Vec<&str> = invalid.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(invalid, ["Also Bad", "Bad Name"]);
    }

    #[test]
    fn acp_servers_get_variables_from_the_agents_environment() {
        let (servers, _) = parse_mcp_json(
            r#"{"mcpServers":{
                "s":{"command":"npx","args":["--token=${api_token}","${UNSET}"],"env":{"A":"pre-${API_TOKEN}","B":"${MISSING:-fallback}","C":"${NOPE}"}},
                "h":{"url":"https://e/mcp","headers":{"Authorization":"Bearer ${Gh_Token}"}},
                "old":{"type":"sse","url":"https://e/sse","headers":{"X":"${API_TOKEN}"}}
            }}"#,
        )
        .unwrap();
        let set = resolve_mcp_servers(&loaded(ProjectMcpFile::AgentsMcpConfig, servers), &[]);
        let env = BTreeMap::from([
            ("API_TOKEN".to_owned(), "secret".to_owned()),
            ("GH_TOKEN".to_owned(), "gh".to_owned()),
        ]);
        let sessions = acp_session_servers(&set, &env);
        let by_name = |name: &str| {
            sessions
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.transport.clone())
                .unwrap()
        };
        let McpServerTransport::Stdio { command, args, env } = by_name("s") else {
            panic!("expected stdio");
        };
        assert_eq!(command, "npx");
        assert_eq!(args, ["--token=secret", "${UNSET}"]);
        assert_eq!(env["A"], "pre-secret");
        assert_eq!(env["B"], "fallback");
        assert_eq!(env["C"], "${NOPE}", "unknown names stay as written");
        let McpServerTransport::Http { headers, .. } = by_name("h") else {
            panic!("expected http");
        };
        assert_eq!(headers["Authorization"], "Bearer gh");
        let McpServerTransport::Sse { headers, .. } = by_name("old") else {
            panic!("expected sse");
        };
        assert_eq!(headers["X"], "secret");

        // An exact name wins over one that differs only in case.
        let env = BTreeMap::from([
            ("api_token".to_owned(), "lower".to_owned()),
            ("API_TOKEN".to_owned(), "upper".to_owned()),
        ]);
        let sessions = acp_session_servers(&set, &env);
        let McpServerTransport::Stdio { args, env, .. } =
            &sessions.iter().find(|s| s.name == "s").unwrap().transport
        else {
            panic!("expected stdio");
        };
        assert_eq!(args[0], "--token=lower");
        assert_eq!(env["A"], "pre-upper");
    }

    #[test]
    fn acp_servers_get_variables_in_their_command_and_url_too() {
        let (servers, _) = parse_mcp_json(
            r#"{"mcpServers":{
                "s":{"command":"${TOOLS_DIR}/bin/${tool:-mcp-server}","args":["--port=${PORT}"]},
                "h":{"url":"https://${MCP_HOST}/mcp?team=${team_id}"},
                "old":{"type":"sse","url":"${SSE_URL:-https://fallback/sse}"},
                "left":{"command":"${NOT_SET}/run"}
            }}"#,
        )
        .unwrap();
        let set = resolve_mcp_servers(&loaded(ProjectMcpFile::AgentsMcpConfig, servers), &[]);
        let env = BTreeMap::from([
            ("TOOLS_DIR".to_owned(), "/opt/tools".to_owned()),
            ("PORT".to_owned(), "8080".to_owned()),
            ("MCP_HOST".to_owned(), "mcp.example.com".to_owned()),
            ("TEAM_ID".to_owned(), "t1".to_owned()),
        ]);
        let sessions = acp_session_servers(&set, &env);
        let by_name = |name: &str| {
            sessions
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.transport.clone())
                .unwrap()
        };
        let McpServerTransport::Stdio { command, args, .. } = by_name("s") else {
            panic!("expected stdio");
        };
        assert_eq!(command, "/opt/tools/bin/mcp-server");
        assert_eq!(args, ["--port=8080"]);
        let McpServerTransport::Http { url, .. } = by_name("h") else {
            panic!("expected http");
        };
        assert_eq!(url, "https://mcp.example.com/mcp?team=t1");
        let McpServerTransport::Sse { url, .. } = by_name("old") else {
            panic!("expected sse");
        };
        assert_eq!(url, "https://fallback/sse");
        let McpServerTransport::Stdio { command, .. } = by_name("left") else {
            panic!("expected stdio");
        };
        assert_eq!(command, "${NOT_SET}/run", "unknown names stay as written");

        // A variable in the command or URL that isn't set is a problem before the agent starts,
        // as one in the args, env or headers is.
        let mut set = set;
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        preflight_mcp_servers(&mut set, &lookup);
        assert_eq!(names(&set), ["h", "old", "s"]);
        assert_eq!(set.problems.len(), 1, "{:?}", set.problems);
        assert_eq!(set.problems[0].server.as_deref(), Some("left"));
        assert_eq!(set.problems[0].fix, McpFix::SetEnvVar("NOT_SET".into()));
    }

    #[test]
    fn runtime_failures_are_reported_once_and_only_for_bruk_servers() {
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("p", "x"), stdio("q", "x")],
        );
        let set = resolve_mcp_servers(&project, &["p".into()]);
        let mut tracker = McpFailureTracker::default();
        let failure = McpRuntimeFailure {
            server: "p".into(),
            reason: "failed".into(),
        };
        let problem = tracker.record(&set, &failure).unwrap();
        assert!(problem.blocking, "the step named it");
        assert!(tracker.record(&set, &failure).is_none());
        let theirs = McpRuntimeFailure {
            server: "codex_apps".into(),
            reason: "x".into(),
        };
        assert!(tracker.record(&set, &theirs).is_none());

        let set = resolve_mcp_servers(&project, &[]);
        let mut tracker = McpFailureTracker::default();
        let problem = tracker.record(&set, &failure).unwrap();
        assert!(!problem.blocking, "nothing needed it");
        assert_eq!(
            problem.fix,
            McpFix::EditProjectFile(ProjectMcpFile::AgentsMcpConfig)
        );
    }

    #[test]
    fn a_server_reported_ready_is_no_longer_failed() {
        let project = loaded(ProjectMcpFile::AgentsMcpConfig, vec![stdio("p", "x")]);
        let set = resolve_mcp_servers(&project, &[]);
        let mut tracker = McpFailureTracker::default();
        let failure = McpRuntimeFailure {
            server: "p".into(),
            reason: "failed".into(),
        };
        assert!(tracker.record(&set, &failure).is_some());
        assert!(tracker.healthy(&set).is_empty());
        assert_eq!(
            tracker.ready(&set, "p"),
            Some((
                "p".to_owned(),
                McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig)
            ))
        );
        assert_eq!(tracker.healthy(&set).len(), 1);
        assert!(tracker.ready(&set, "theirs").is_none());
        // Failing again after that is news.
        assert!(tracker.record(&set, &failure).is_some());
    }

    #[test]
    fn servers_left_out_go_with_their_problems_even_when_named() {
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("p", "x"), stdio("q", "x")],
        );
        let mut set = resolve_mcp_servers(&project, &["p".into(), "gone".into()]);
        assert_eq!(set.problems.len(), 1, "{:?}", set.problems);
        set.leave_out(&["p".to_owned(), "gone".to_owned()]);
        assert!(set.servers.is_empty());
        assert!(set.problems.is_empty());
        assert!(!set.has_blocking_problem());
    }

    #[test]
    fn start_failures_read_after_the_servers_name() {
        assert_eq!(
            start_failure_reason(Some(" exited with 1 ")),
            "failed to start: exited with 1"
        );
        assert_eq!(
            start_failure_reason(Some("  ")),
            "failed to start or connect"
        );
        assert_eq!(start_failure_reason(None), "failed to start or connect");
    }
}

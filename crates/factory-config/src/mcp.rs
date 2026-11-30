//! MCP servers for workflow steps and chats.
//!
//! The repository's MCP file is the only source: `.agents/mcp_config.json` (the file Antigravity
//! reads itself), or the root `.mcp.json` when that file doesn't exist. Never both. Bruk reads it
//! from the step's or chat turn's working directory, so a branch's MCP changes apply on that
//! branch, and keeps no servers of its own.
//!
//! An agent's and a step's `mcp:` lists, taken together, narrow the servers to the ones they
//! name and make those required. Agents over ACP get the chosen servers with every `${VAR}`
//! filled in from their environment ([`acp_session_servers`]), the same way for every agent.
//!
//! Every way a server can fail to reach the agent becomes an [`McpProblem`] the app shows as a
//! notification: an invalid file, a missing `${VAR}`, a server the provider can't take, or a
//! server the provider reports as failed once it starts.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use factory_module_api::agent::{McpServerConfig, McpServerTransport};
use factory_secrets::ResolvedSecrets;
use factory_types::{ProjectId, SecretProblem};

pub use factory_types::{
    AGENTS_MCP_CONFIG_PATH, McpFix, McpOrigin, McpProblem, ProjectMcpFile, ROOT_MCP_JSON_PATH,
    env_references,
};
/// `RUST_LOG` that makes Codex report MCP servers that fail to start on stderr (its JSON event
/// stream doesn't), while keeping the rest of its logging off.
pub const CODEX_MCP_RUST_LOG: &str = "error,codex_mcp=warn";
/// Codex setting that turns off the ChatGPT account's connectors (`codex_apps`), which are the
/// user's own and load even from an isolated `CODEX_HOME`.
pub const CODEX_DISABLE_APPS_ARG: &str = "features.apps=false";
/// File (inside a step's or chat's runtime directory) that Claude gets with `--mcp-config`.
pub const CLAUDE_MCP_CONFIG_FILE: &str = "step-mcp.json";
/// File (inside a step's or chat's runtime directory) Antigravity writes its log to, which is
/// where it reports MCP servers that fail to start.
pub const ANTIGRAVITY_LOG_FILE: &str = "antigravity.log";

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

impl McpServerDef {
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

/// Server names become parts of tool names (`mcp__<name>__<tool>`) and Codex setting keys, so
/// they're limited to letters, digits, `-` and `_`.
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

/// Replaces every `${VAR}` / `${VAR:-default}` in `text` using `lookup`. `None` when a variable
/// without a default isn't set.
fn expand_references(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let (out, complete) = replace_references(text, lookup);
    complete.then_some(out)
}

/// `Some(VAR)` when `text` is exactly one `${VAR}` reference (no default).
fn sole_reference(text: &str) -> Option<&str> {
    let inner = text.trim().strip_prefix("${")?.strip_suffix('}')?;
    (!inner.contains(['$', '{', '}', ':'])).then_some(inner.trim())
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
                        log::warn!(
                            "mcp.project_config.partial path={} servers={} invalid={}",
                            path.display(),
                            servers.len(),
                            invalid.len()
                        );
                    } else {
                        log::debug!(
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
                        "mcp.project_config.invalid path={} line={line:?} err={message}",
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
                    "mcp.project_config.read_failed path={} err={err}",
                    path.display()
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

/// The servers one step or chat turn gets, and why any others don't reach it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedMcpSet {
    pub servers: Vec<ResolvedMcpServer>,
    pub problems: Vec<McpProblem>,
    /// The project's MCP file, if it has one.
    pub project_file: Option<ProjectMcpFile>,
}

impl ResolvedMcpSet {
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
                        "needs {var}, which isn't set. Add it in Project Settings › Environment & Secrets."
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

/// The servers of `set` as an ACP session takes them, with every `${VAR}` in their env, args
/// and headers filled in from `env`: the environment the agent already gets (the project's
/// variables and its "Agent and steps" secrets).
///
/// Names match case-insensitively, like secrets, with an exact match first. A
/// `${VAR:-default}` whose name isn't set gets its default; any other name that isn't set stays
/// as written. Antigravity doesn't expand variables itself, so filling them in here gives every
/// agent the same servers.
pub fn acp_session_servers(
    set: &ResolvedMcpSet,
    env: &BTreeMap<String, String>,
) -> Vec<McpServerConfig> {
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
    set.servers
        .iter()
        .map(|server| {
            let transport = match &server.def.transport {
                McpTransport::Stdio {
                    command,
                    args,
                    env: vars,
                } => McpServerTransport::Stdio {
                    command: command.clone(),
                    args: args.iter().map(|a| fill(a)).collect(),
                    env: fill_map(vars),
                },
                McpTransport::Http {
                    url,
                    headers,
                    sse: true,
                } => McpServerTransport::Sse {
                    url: url.clone(),
                    headers: fill_map(headers),
                },
                McpTransport::Http { url, headers, .. } => McpServerTransport::Http {
                    url: url.clone(),
                    headers: fill_map(headers),
                },
            };
            McpServerConfig::new(server.def.name.clone(), transport)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------------------------

/// The `--mcp-config` document for Claude. `${VAR}`s stay as they are: Claude expands them
/// from its environment, so no secret is written to disk.
pub fn claude_mcp_config(set: &ResolvedMcpSet) -> Value {
    let mut servers = Map::new();
    for server in &set.servers {
        let mut entry = Map::new();
        match &server.def.transport {
            McpTransport::Stdio { command, args, env } => {
                entry.insert("type".into(), "stdio".into());
                entry.insert("command".into(), command.clone().into());
                entry.insert(
                    "args".into(),
                    Value::Array(args.iter().cloned().map(Value::String).collect()),
                );
                if !env.is_empty() {
                    entry.insert("env".into(), string_object(env));
                }
            }
            McpTransport::Http { url, headers, sse } => {
                entry.insert("type".into(), if *sse { "sse" } else { "http" }.into());
                entry.insert("url".into(), url.clone().into());
                if !headers.is_empty() {
                    entry.insert("headers".into(), string_object(headers));
                }
            }
        }
        servers.insert(server.def.name.clone(), Value::Object(entry));
    }
    serde_json::json!({ "mcpServers": servers })
}

fn string_object(map: &BTreeMap<String, String>) -> Value {
    Value::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect(),
    )
}

/// How the servers reach Codex: `-c mcp_servers.<name>={…}` overrides, plus variables Bruk
/// sets in Codex's environment so it can forward them to servers (`env_vars`) without the
/// values appearing in arguments or files. Those values come from the agent's environment, so
/// the agent can see them anyway.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodexMcpDelivery {
    /// `key=value` strings, each passed after `-c`.
    pub config_overrides: Vec<String>,
    /// Variables to set in Codex's own environment.
    pub env: BTreeMap<String, String>,
}

/// Translates the set for Codex, filling `${VAR}`s from the agent's environment (`resolved`)
/// and refusing a server whose env key collides with an existing plain / `AgentAndSteps`
/// variable of another value.
pub fn codex_mcp_delivery_with_secrets(
    set: &mut ResolvedMcpSet,
    resolved: &ResolvedSecrets,
    existing_agent_env: &BTreeMap<String, String>,
) -> CodexMcpDelivery {
    use secrecy::ExposeSecret;
    let lookup = |key: &str| -> Option<String> {
        if let Some((_, rv)) = resolved
            .values
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            return Some(rv.value.expose_secret().to_owned());
        }
        if resolved
            .strip_from_child_env
            .iter()
            .any(|k| k.eq_ignore_ascii_case(key))
            || resolved
                .failures
                .keys()
                .any(|k| k.eq_ignore_ascii_case(key))
        {
            return None;
        }
        std::env::var(key).ok()
    };
    let mut delivery = CodexMcpDelivery::default();
    let mut unsupported: Vec<(String, McpOrigin, String)> = Vec::new();
    for server in &set.servers {
        match codex_server_table_checked(
            &server.def,
            &lookup,
            existing_agent_env,
            &mut delivery.env,
        ) {
            Ok(table) => delivery
                .config_overrides
                .push(format!("mcp_servers.{}={table}", server.def.name)),
            Err(reason) => unsupported.push((server.def.name.clone(), server.origin, reason)),
        }
    }
    for (name, origin, reason) in unsupported {
        set.push_problem(
            Some(&name),
            Some(origin),
            format!("can't be used with Codex: {reason}"),
            edit_fix(origin),
        );
        set.drop_server(&name);
    }
    delivery
}

/// Translates the set for Codex. Servers Codex can't take (a `${VAR}` in a command, argument or
/// URL; SSE; a header that mixes text and a variable other than `Bearer ${VAR}`) are dropped
/// with a problem.
pub fn codex_mcp_delivery(
    set: &mut ResolvedMcpSet,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> CodexMcpDelivery {
    let mut delivery = CodexMcpDelivery::default();
    let empty_agent_env = BTreeMap::new();
    let mut unsupported: Vec<(String, McpOrigin, String)> = Vec::new();
    for server in &set.servers {
        match codex_server_table_checked(&server.def, lookup, &empty_agent_env, &mut delivery.env) {
            Ok(table) => delivery
                .config_overrides
                .push(format!("mcp_servers.{}={table}", server.def.name)),
            Err(reason) => unsupported.push((server.def.name.clone(), server.origin, reason)),
        }
    }
    for (name, origin, reason) in unsupported {
        set.push_problem(
            Some(&name),
            Some(origin),
            format!("can't be used with Codex: {reason}"),
            edit_fix(origin),
        );
        set.drop_server(&name);
    }
    delivery
}

fn codex_server_table_checked(
    def: &McpServerDef,
    lookup: &dyn Fn(&str) -> Option<String>,
    existing_agent_env: &BTreeMap<String, String>,
    process_env: &mut BTreeMap<String, String>,
) -> Result<String, String> {
    let mut fields: Vec<String> = Vec::new();
    match &def.transport {
        McpTransport::Stdio { command, args, env } => {
            if !env_references(command).is_empty() {
                return Err("a ${VAR} in 'command' (Codex doesn't expand variables there)".into());
            }
            if args.iter().any(|a| !env_references(a).is_empty()) {
                return Err(
                    "a ${VAR} in 'args' (Codex doesn't expand variables there; pass it in 'env')"
                        .into(),
                );
            }
            fields.push(format!("command={}", toml_string(command)));
            fields.push(format!(
                "args=[{}]",
                args.iter()
                    .map(|a| toml_string(a))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
            let mut literal = Vec::new();
            let mut forwarded = Vec::new();
            let mut staged_env: Vec<(String, String)> = Vec::new();
            for (key, value) in env {
                let refs = env_references(value);
                if refs.is_empty() {
                    literal.push(format!("{}={}", toml_key(key), toml_string(value)));
                    continue;
                }
                let expanded = expand_references(value, lookup)
                    .ok_or_else(|| format!("'{key}' refers to a variable that isn't set"))?;
                // Reject collision with an existing plain / AgentAndSteps env var instead of clobbering it.
                if let Some(existing) = existing_agent_env.get(key)
                    && *existing != expanded
                {
                    return Err(format!(
                        "env key '{key}' collides with a project/agent environment variable of the same name; Codex shares one environment"
                    ));
                }
                if let Some(existing) = process_env.get(key)
                    && *existing != expanded
                {
                    return Err(format!(
                        "another server sets {key} to a different value; Codex shares one environment between servers"
                    ));
                }
                staged_env.push((key.clone(), expanded));
                forwarded.push(toml_string(key));
            }
            process_env.extend(staged_env);
            if !literal.is_empty() {
                fields.push(format!("env={{{}}}", literal.join(",")));
            }
            if !forwarded.is_empty() {
                fields.push(format!("env_vars=[{}]", forwarded.join(",")));
            }
        }
        McpTransport::Http { url, headers, sse } => {
            if *sse {
                return Err("SSE servers (Codex only speaks streamable HTTP)".into());
            }
            if !env_references(url).is_empty() {
                return Err("a ${VAR} in the URL (Codex doesn't expand variables there)".into());
            }
            fields.push(format!("url={}", toml_string(url)));
            let mut literal = Vec::new();
            let mut from_env = Vec::new();
            for (key, value) in headers {
                if env_references(value).is_empty() {
                    literal.push(format!("{}={}", toml_key(key), toml_string(value)));
                } else if key.eq_ignore_ascii_case("authorization")
                    && let Some(var) = value
                        .trim()
                        .strip_prefix("Bearer ")
                        .and_then(|rest| sole_reference(rest))
                {
                    fields.push(format!("bearer_token_env_var={}", toml_string(var)));
                } else if let Some(var) = sole_reference(value) {
                    from_env.push(format!("{}={}", toml_key(key), toml_string(var)));
                } else {
                    return Err(format!(
                        "header '{key}' mixes text and a variable (Codex takes 'Bearer ${{VAR}}' or a header that is exactly '${{VAR}}')"
                    ));
                }
            }
            if !literal.is_empty() {
                fields.push(format!("http_headers={{{}}}", literal.join(",")));
            }
            if !from_env.is_empty() {
                fields.push(format!("env_http_headers={{{}}}", from_env.join(",")));
            }
        }
    }
    Ok(format!("{{{}}}", fields.join(",")))
}

fn toml_string(raw: &str) -> String {
    // JSON string escaping is valid TOML basic-string escaping.
    serde_json::to_string(raw).unwrap_or_else(|_| format!("\"{raw}\""))
}

fn toml_key(raw: &str) -> String {
    if !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        raw.to_owned()
    } else {
        toml_string(raw)
    }
}

/// Records what doesn't reach Antigravity as problems. The `agy` driver reads
/// `.agents/mcp_config.json` from its working directory itself, so Bruk can't hand it servers,
/// narrow them to the `mcp:` list, or fill in their `${VAR}`s.
pub fn antigravity_mcp_delivery(
    set: &mut ResolvedMcpSet,
    project: &ProjectMcpState,
    allowlist: &[String],
) {
    if let Some(config) = project.config()
        && config.file == ProjectMcpFile::AgentsMcpConfig
    {
        let origin = McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig);
        // Antigravity (`agy` v1.5.16) starts the enabled servers in `.agents/mcp_config.json`
        // on its own and expands no `${VAR}` anywhere, so one that uses a variable would get it
        // as written. Block before spawning `agy` whenever an enabled server there uses one.
        for server in config.servers.iter().filter(|s| !s.disabled) {
            let refs = server.env_references();
            if refs.is_empty() {
                continue;
            }
            set.problems.push(McpProblem {
                server: Some(server.name.clone()),
                origin: Some(origin),
                reason: format!(
                    "uses {} in .agents/mcp_config.json, which Antigravity does not expand and would send literally. Switch this step or chat to Claude or Codex.",
                    refs.iter()
                        .map(|r| format!("${{{r}}}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                fix: McpFix::ChangeProvider,
                blocking: true,
            });
            set.drop_server(&server.name);
        }
        if !allowlist.is_empty()
            && config
                .servers
                .iter()
                .any(|s| !s.disabled && !allowlist.contains(&s.name))
        {
            set.problems.push(McpProblem {
                server: None,
                origin: None,
                reason: "Antigravity loads every server in .agents/mcp_config.json; the agent's or step's `mcp:` list can't narrow them.".to_owned(),
                fix: McpFix::None,
                blocking: false,
            });
        }
    }
    let not_delivered: Vec<(String, McpOrigin)> = set
        .servers
        .iter()
        .filter(|s| s.origin != McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig))
        .map(|s| (s.def.name.clone(), s.origin))
        .collect();
    for (name, origin) in not_delivered {
        set.push_problem(
            Some(&name),
            Some(origin),
            "isn't available to Antigravity, which only reads .agents/mcp_config.json. Move the project's servers there to use them with every provider.".to_owned(),
            edit_fix(origin),
        );
        set.drop_server(&name);
    }
}

// ---------------------------------------------------------------------------------------------
// Failures reported by the providers once they start
// ---------------------------------------------------------------------------------------------

/// A server the provider reported as failed to start or connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRuntimeFailure {
    pub server: String,
    pub reason: String,
}

/// Reads Claude's `system`/`init` event (`"mcp_servers": [{"name", "status"}]`). Claude reports a
/// status but not why.
pub fn claude_init_failures(event: &Value) -> Vec<McpRuntimeFailure> {
    if event.get("type").and_then(Value::as_str) != Some("system")
        || event.get("subtype").and_then(Value::as_str) != Some("init")
    {
        return Vec::new();
    }
    let Some(servers) = event.get("mcp_servers").and_then(Value::as_array) else {
        return Vec::new();
    };
    servers
        .iter()
        .filter_map(|s| {
            let name = s.get("name").and_then(Value::as_str)?;
            let reason = match s.get("status").and_then(Value::as_str)? {
                "connected" | "pending" => return None,
                "needs-auth" => "needs you to sign in to it".to_owned(),
                "failed" => "failed to start or connect".to_owned(),
                other => format!("isn't available ({other})"),
            };
            Some(McpRuntimeFailure {
                server: name.to_owned(),
                reason,
            })
        })
        .collect()
}

/// Reads one line of Codex's stderr (with [`CODEX_MCP_RUST_LOG`]):
/// `… WARN … MCP server startup failed server_name="x" error=No such file or directory (os error 2)`.
pub fn codex_stderr_failure(line: &str) -> Option<McpRuntimeFailure> {
    let rest = &line[line.find("MCP server startup failed")?..];
    let name_start = rest.find("server_name=\"")? + "server_name=\"".len();
    let name_len = rest[name_start..].find('"')?;
    let server = &rest[name_start..name_start + name_len];
    let reason = rest
        .find("error=")
        .map(|i| rest[i + "error=".len()..].trim())
        .filter(|r| !r.is_empty())
        .unwrap_or("failed to start");
    Some(McpRuntimeFailure {
        server: server.to_owned(),
        reason: format!("failed to start: {reason}"),
    })
}

/// Reads Antigravity's log (`… connector.go:131] MCP server x: exec: "y": executable file not
/// found in $PATH`). It only logs servers whose command fails to start.
pub fn antigravity_log_failures(log: &str) -> Vec<McpRuntimeFailure> {
    let mut out: Vec<McpRuntimeFailure> = Vec::new();
    for line in log.lines() {
        let Some(idx) = line.find("] MCP server ") else {
            continue;
        };
        let rest = &line[idx + "] MCP server ".len()..];
        let Some((name, reason)) = rest.split_once(": ") else {
            continue;
        };
        if validate_server_name(name).is_err() || out.iter().any(|f| f.server == name) {
            continue;
        }
        out.push(McpRuntimeFailure {
            server: name.to_owned(),
            reason: format!("failed to start: {}", reason.trim()),
        });
    }
    out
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

/// Collects runtime failures once per server (Codex logs each one several times).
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

    /// The servers of `set` that no failure was recorded for: they reached the agent.
    pub fn healthy(&self, set: &ResolvedMcpSet) -> Vec<(String, McpOrigin)> {
        set.servers
            .iter()
            .filter(|s| !self.seen.contains(&s.def.name))
            .map(|s| (s.def.name.clone(), s.origin))
            .collect()
    }
}

/// `Path` of the Claude MCP config for a runtime directory.
pub fn claude_mcp_config_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(CLAUDE_MCP_CONFIG_FILE)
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
    fn preflight_drops_servers_missing_a_variable_but_doesnt_look_for_commands() {
        let mut env_server = stdio("tok", "sh");
        if let McpTransport::Stdio { env, .. } = &mut env_server.transport {
            env.insert("TOKEN".into(), "${LINEAR_TOKEN}".into());
            env.insert("OPT".into(), "${OPTIONAL:-x}".into());
        }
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
    fn claude_config_keeps_variable_references() {
        let mut def = stdio("a", "npx");
        if let McpTransport::Stdio { env, .. } = &mut def.transport {
            env.insert("T".into(), "${T}".into());
        }
        let set = resolve_mcp_servers(&loaded(ProjectMcpFile::AgentsMcpConfig, vec![def]), &[]);
        let json = claude_mcp_config(&set);
        assert_eq!(json["mcpServers"]["a"]["env"]["T"], "${T}");
        assert_eq!(json["mcpServers"]["a"]["type"], "stdio");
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
    fn codex_delivery_forwards_secrets_through_its_environment() {
        let (servers, _) = parse_mcp_json(
            r#"{"mcpServers":{
                "s":{"command":"npx","args":["-y","pkg"],"env":{"PLAIN":"1","TOKEN":"pre-${SECRET}"}},
                "h":{"url":"https://e/mcp","headers":{"Authorization":"Bearer ${GH}","X-Key":"${KEY}","X-Lit":"v"}},
                "argvar":{"command":"x","args":["--t=${SECRET}"]},
                "sse":{"type":"sse","url":"https://e/sse"}
            }}"#,
        )
        .unwrap();
        let mut set = resolve_mcp_servers(&loaded(ProjectMcpFile::AgentsMcpConfig, servers), &[]);
        let lookup = |k: &str| (k == "SECRET").then(|| "shh".to_owned());
        let delivery = codex_mcp_delivery(&mut set, &lookup);
        assert_eq!(names(&set), ["h", "s"]);
        assert_eq!(
            delivery.env.get("TOKEN").map(String::as_str),
            Some("pre-shh")
        );
        let s = delivery
            .config_overrides
            .iter()
            .find(|o| o.starts_with("mcp_servers.s="))
            .unwrap();
        assert!(s.contains(r#"env={PLAIN="1"}"#) && s.contains(r#"env_vars=["TOKEN"]"#));
        assert!(!s.contains("shh"), "secrets never go in arguments");
        let h = delivery
            .config_overrides
            .iter()
            .find(|o| o.starts_with("mcp_servers.h="))
            .unwrap();
        assert!(h.contains(r#"bearer_token_env_var="GH""#));
        assert!(h.contains(r#"env_http_headers={X-Key="KEY"}"#));
        assert!(h.contains(r#"http_headers={X-Lit="v"}"#));
        assert_eq!(set.problems.len(), 2);
        assert!(
            set.problems
                .iter()
                .all(|p| p.fix == McpFix::EditProjectFile(ProjectMcpFile::AgentsMcpConfig))
        );
    }

    #[test]
    fn antigravity_runs_with_the_project_file_but_not_its_variables_or_root_mcp_json() {
        let project = loaded(
            ProjectMcpFile::AgentsMcpConfig,
            vec![stdio("p", "x"), stdio("q", "x")],
        );
        let mut set = resolve_mcp_servers(&project, &[]);
        antigravity_mcp_delivery(&mut set, &project, &[]);
        assert_eq!(names(&set), ["p", "q"]);
        assert!(set.problems.is_empty(), "{:?}", set.problems);

        // The `mcp:` list can't narrow what Antigravity starts, which is only worth a note.
        let mut set = resolve_mcp_servers(&project, &["p".into()]);
        antigravity_mcp_delivery(&mut set, &project, &["p".into()]);
        assert_eq!(names(&set), ["p"]);
        assert_eq!(set.problems.len(), 1);
        assert!(!set.has_blocking_problem());

        // Antigravity would send a `${VAR}` as written, so it doesn't run at all.
        let (servers, _) =
            parse_mcp_json(r#"{"mcpServers":{"tok":{"command":"x","env":{"T":"${T}"}}}}"#).unwrap();
        let project = loaded(ProjectMcpFile::AgentsMcpConfig, servers);
        let mut set = resolve_mcp_servers(&project, &[]);
        antigravity_mcp_delivery(&mut set, &project, &[]);
        assert!(set.servers.is_empty());
        assert!(
            set.problems
                .iter()
                .any(|p| p.blocking && p.fix == McpFix::ChangeProvider)
        );

        // `.mcp.json` never reaches Antigravity; that only stops a step that needs the server.
        let project = loaded(ProjectMcpFile::RootMcpJson, vec![stdio("r", "x")]);
        for (allowlist, blocking) in [(vec![], false), (vec!["r".to_owned()], true)] {
            let mut set = resolve_mcp_servers(&project, &allowlist);
            antigravity_mcp_delivery(&mut set, &project, &allowlist);
            assert!(set.servers.is_empty());
            assert_eq!(set.has_blocking_problem(), blocking);
            assert_eq!(
                set.problems[0].fix,
                McpFix::EditProjectFile(ProjectMcpFile::RootMcpJson)
            );
        }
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
    fn reads_failures_from_each_provider() {
        let init: Value = serde_json::from_str(
            r#"{"type":"system","subtype":"init","mcp_servers":[{"name":"ok","status":"connected"},{"name":"b","status":"failed"},{"name":"r","status":"needs-auth"}]}"#,
        )
        .unwrap();
        let failures = claude_init_failures(&init);
        assert_eq!(
            failures
                .iter()
                .map(|f| f.server.as_str())
                .collect::<Vec<_>>(),
            ["b", "r"]
        );

        let line = r#"2026-11-24T20:04:36.129318Z  WARN mcp.request: codex_mcp::rmcp_client: MCP server startup failed server_name="broken" error=No such file or directory (os error 2)"#;
        let failure = codex_stderr_failure(line).unwrap();
        assert_eq!(failure.server, "broken");
        assert!(failure.reason.contains("No such file"));
        assert!(codex_stderr_failure("Reading additional input from stdin...").is_none());

        let log = "W1124 15:05:23.830780    1075 connector.go:131] MCP server projbroken: exec: \"nope\": executable file not found in $PATH\nW1124 15:05:21.862157 154 rpcs_plugin_auth.go:110] Not reloading plugin MCP servers: x";
        let failures = antigravity_log_failures(log);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].server, "projbroken");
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

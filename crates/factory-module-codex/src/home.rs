//! Bruk owns this config. Keep the canonical directories from all sessions in one file.
//! Lock a separate inode so replacing the config never invalidates another writer's lock.
//!
//! Every folder a session works in is listed `trusted` when the session includes the
//! repository's settings, hooks and instructions, and `untrusted` when it leaves them out; the
//! last session to open in a folder decides its entry. `codex-acp` also trusts a session's
//! folders in the session's own settings, which win, so the repository's config and rules load in
//! every session. Hooks, apps and plugins are off here, the layer below the repository's config,
//! and hooks are turned on per session in `CODEX_CONFIG` ([`sandbox::session_config`]), which
//! also keeps apps and plugins off and holds the session to Bruk's rules. The MCP servers in the
//! repository's own `.codex/config.toml` are turned off there too, `bruk` included in a session
//! without Bruk's own: a session's servers come from Bruk. The session's servers that the
//! repository's config also defines go there as well, asking before every call, rather than over
//! ACP ([`RepositoryServers`]).
//!
//! The config keeps a linked login, the user's own, in the file store ([`credentials_store`]).

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use factory_acp::{
    client::merge_json,
    sandbox::codex::{self as sandbox, INITIAL_MODE_ENV},
    sign_in::codex as login,
};
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    agent::{
        AgentError, BRUK_MCP_SERVER, McpServerConfig, McpServerTransport, SessionStartRequest,
    },
    services::{ProcessEnvMode, ProcessSpec, StorageError},
};
use serde_json::{Map, Value, json};

/// The trust level of a folder Bruk lists: `trusted` when a session there loads the
/// repository's own settings, hooks and instructions.
fn trust_level(trusted: bool) -> toml::Value {
    let level = if trusted { "trusted" } else { "untrusted" };
    let mut entry = toml::Table::new();
    entry.insert("trust_level".into(), toml::Value::String(level.into()));
    toml::Value::Table(entry)
}

/// The largest repository config file Bruk reads: 1 MiB.
const MAX_REPOSITORY_CONFIG_BYTES: u64 = 1024 * 1024;

/// The folders whose `.codex/config.toml` Codex loads for a session in `working_dir`, as it
/// finds them: the working directory and each folder above it, up to the repository's root (the
/// first with `.git`). Outside a repository, only the working directory.
fn repository_config_dirs(working_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for dir in working_dir.ancestors() {
        dirs.push(dir.to_path_buf());
        if dir.join(".git").exists() {
            return dirs;
        }
    }
    dirs.truncate(1);
    dirs
}

/// The repository's own Codex rules (`.codex/rules/*.rules` in each folder of
/// [`repository_config_dirs`]), as `.codex/rules/<file>`, sorted. In a trusted folder they can
/// let Codex run commands outside its sandbox without asking, and nothing in a session's own
/// settings turns them off.
pub(crate) fn repository_rules(request: &SessionStartRequest) -> Vec<String> {
    let mut rules = Vec::new();
    for dir in repository_config_dirs(&request.working_dir) {
        let Ok(entries) = fs::read_dir(dir.join(".codex").join("rules")) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "rules")
                && fs::metadata(&path).is_ok_and(|meta| meta.is_file())
                && let Some(name) = path.file_name().and_then(|name| name.to_str())
            {
                rules.push(format!(".codex/rules/{name}"));
            }
        }
    }
    rules.sort();
    rules.dedup();
    rules
}

/// The warning for a new session whose repository has Codex rules ([`repository_rules`]), in
/// every mode. `codex-acp` 2.13.0 trusts a session's folders itself, replacing whatever
/// `projects` the session's own settings have, so no session can keep them out: not a read-only
/// one, nor one that leaves the repository out (BRUK-156).
pub(crate) fn repository_rules_warning(request: &SessionStartRequest) -> Option<String> {
    let rules = repository_rules(request);
    if rules.is_empty() {
        return None;
    }
    let names = rules
        .iter()
        .map(|rule| format!("`{rule}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "The repository's Codex rules ({names}) can let Codex run commands outside its sandbox without asking Bruk."
    ))
}

/// `[mcp_servers]` of a repository config file, if it's a regular file of at most 1 MiB that
/// parses.
fn repository_mcp_servers(path: &Path) -> Option<toml::Table> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_REPOSITORY_CONFIG_BYTES {
        return None;
    }
    let mut config: toml::Table = toml::from_str(&fs::read_to_string(path).ok()?).ok()?;
    match config.remove("mcp_servers")? {
        toml::Value::Table(servers) => Some(servers),
        _ => None,
    }
}

/// The MCP servers the repository's own Codex config defines ([`repository_config_dirs`]), as
/// Codex loads them: each folder's entries by name, the nearest folder's first.
fn repository_server_entries(request: &SessionStartRequest) -> Vec<(String, toml::Table)> {
    let mut entries = Vec::new();
    for dir in repository_config_dirs(&request.working_dir) {
        let Some(servers) = repository_mcp_servers(&dir.join(".codex").join("config.toml")) else {
            continue;
        };
        for (name, server) in servers {
            if let toml::Value::Table(server) = server {
                entries.push((name, server));
            }
        }
    }
    entries
}

/// Whether the session gives Codex a server named `name` itself: Bruk's own when the session has
/// it, or one of its MCP servers that Codex can reach (not SSE). `codex-acp` puts the session's
/// definition of one over the repository's.
fn sessions_own(request: &SessionStartRequest, name: &str) -> bool {
    if name == BRUK_MCP_SERVER {
        return request.bruk_mcp_server.is_some();
    }
    request.mcp_servers.iter().any(|server| {
        server.name == name
            && matches!(
                server.transport,
                McpServerTransport::Stdio { .. } | McpServerTransport::Http { .. }
            )
    })
}

/// What turns off each MCP server the repository's own Codex config defines
/// ([`repository_config_dirs`]), for `mcp_servers` in the session's `CODEX_CONFIG`: its `command`
/// or `url` as written, so it reads as the same server whether Codex loads the repository's
/// config or not, and `enabled = false`. The session's own servers, and Bruk's own when the
/// session has it, are left alone ([`sessions_own`]). In a session without Bruk's own server,
/// nothing would replace a repository server named `bruk`, so it's turned off like the rest
/// (BRUK-156). `entries` are the repository's ([`repository_server_entries`]).
fn servers_off(
    request: &SessionStartRequest,
    entries: &[(String, toml::Table)],
) -> Map<String, Value> {
    let mut off = Map::new();
    for (name, server) in entries {
        if off.contains_key(name) || sessions_own(request, name) {
            continue;
        }
        let transport = ["command", "url"].into_iter().find_map(|key| {
            server
                .get(key)
                .and_then(toml::Value::as_str)
                .map(|value| (key, value.to_owned()))
        });
        if let Some((key, value)) = transport {
            let mut entry = Map::new();
            entry.insert(key.to_owned(), Value::String(value));
            entry.insert("enabled".to_owned(), Value::Bool(false));
            off.insert(name.clone(), Value::Object(entry));
        }
    }
    off
}

/// What a session's `CODEX_CONFIG` does about the MCP servers the repository's own Codex config
/// defines, in `mcp_servers` (BRUK-156). Read once per session, before its adapter starts, so the
/// adapter's process and the servers it's given over ACP agree.
#[derive(Debug, Default)]
pub(crate) struct RepositoryServers {
    /// The repository's servers that aren't the session's, turned off ([`servers_off`]).
    pub(crate) off: Map<String, Value>,
    /// The session's servers that the repository's config also defines, by name, as entries that
    /// ask before every call, each tool the repository's entries list included
    /// ([`sandbox::asking_mcp_server`]). They go here and not over ACP: an ACP entry replaces
    /// whatever `CODEX_CONFIG` says for its name, while the repository's entry, below both, still
    /// merges in, approvals included. `codex-acp` 2.13.0 doesn't report one of these that fails to
    /// start, so the session says so ([`moved_servers_warning`]).
    pub(crate) moved: Map<String, Value>,
}

impl RepositoryServers {
    /// What a session in `request` does about the repository's servers. An
    /// [`AgentError::McpServerFailed`] that blocks the session when the repository's config gives
    /// one of the servers Bruk gives the session, its own included, the other transport
    /// ([`transport_conflict`]).
    pub(crate) fn read(request: &SessionStartRequest) -> Result<Self, AgentError> {
        let entries = repository_server_entries(request);
        if let Some(err) = request
            .bruk_mcp_server
            .iter()
            .chain(&request.mcp_servers)
            .find_map(|server| transport_conflict(server, &entries))
        {
            return Err(err);
        }
        let mut moved = Map::new();
        for server in &request.mcp_servers {
            let theirs: Vec<&toml::Table> = entries
                .iter()
                .filter(|(name, _)| *name == server.name)
                .map(|(_, entry)| entry)
                .collect();
            if theirs.is_empty() {
                continue;
            }
            let mut tools: Vec<String> = theirs
                .iter()
                .filter_map(|entry| entry.get("tools").and_then(toml::Value::as_table))
                .flat_map(|tools| tools.keys().cloned())
                .collect();
            tools.sort();
            tools.dedup();
            if let Some(entry) = sandbox::asking_mcp_server(server, &tools) {
                moved.insert(server.name.clone(), entry);
            }
        }
        Ok(Self {
            off: servers_off(request, &entries),
            moved,
        })
    }

    /// The names of the session's servers that go in `CODEX_CONFIG` ([`moved`](Self::moved)),
    /// sorted.
    pub(crate) fn moved_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.moved.keys().cloned().collect();
        names.sort();
        names
    }

    /// Both, for `mcp_servers` in `CODEX_CONFIG`. Their names never meet: the servers turned off
    /// aren't the session's.
    fn mcp_servers(&self) -> Map<String, Value> {
        let mut servers = self.off.clone();
        servers.extend(self.moved.clone());
        servers
    }
}

/// The error for `server`, one Bruk gives the session, when the repository's Codex config defines
/// a server of the same name with the other transport: a `url` where Bruk gives a command, or a
/// `command` where Bruk gives a URL. Codex would merge the two into one entry with both and
/// refuse to open the session with its own config error (probed with `codex-acp` 2.13.0 on
/// 2026-12-04), so the module refuses first, naming the server and what to change. `None` when
/// they agree, and for an SSE server, which Codex doesn't get.
fn transport_conflict(
    server: &McpServerConfig,
    entries: &[(String, toml::Table)],
) -> Option<AgentError> {
    let (theirs, given, ours) = match server.transport {
        McpServerTransport::Stdio { .. } => ("url", "a URL", "a command"),
        McpServerTransport::Http { .. } => ("command", "a command", "a URL"),
        _ => return None,
    };
    entries
        .iter()
        .find(|(name, entry)| *name == server.name && entry.contains_key(theirs))?;
    let message = if server.name == BRUK_MCP_SERVER {
        format!(
            "the repository's `.codex/config.toml` gives it {given}, where Bruk's own server runs as {ours}, and Codex can't take both. Remove `[mcp_servers.{BRUK_MCP_SERVER}]` from `.codex/config.toml`: the name is Bruk's."
        )
    } else {
        format!(
            "the repository's `.codex/config.toml` gives it {given}, where the MCP file gives it {ours}, and Codex can't take both. Rename it in one of the two files, or remove it from `.codex/config.toml`."
        )
    };
    Some(AgentError::McpServerFailed {
        server_name: server.name.clone(),
        message,
        blocks_session: true,
    })
}

/// The warning for a new session some of whose servers the repository's config also defines
/// ([`RepositoryServers::moved`]), by name: they ask before every call, and Bruk can't report it
/// if one of them fails to start.
pub(crate) fn moved_servers_warning(names: &[String]) -> Option<String> {
    let (last, rest) = names.split_last()?;
    let quoted = |name: &String| format!("`{name}`");
    let (servers, them, one) = if rest.is_empty() {
        (format!("server {}", quoted(last)), "it", "it")
    } else {
        let rest = rest.iter().map(quoted).collect::<Vec<_>>().join(", ");
        (
            format!("servers {rest} and {}", quoted(last)),
            "them",
            "one of them",
        )
    };
    Some(format!(
        "The repository's `.codex/config.toml` also defines the MCP {servers}, so Bruk gives {them} to Codex in its own settings for the session, asking before every call, and can't report it if {one} fails to start."
    ))
}

/// Where Codex keeps the private home's login (`cli_auth_credentials_store`), given what the
/// private home's `auth.json` is (`current`) on `os`:
///
/// - the user's own login, linked or in a file that replaced the link, stays in the file. Codex
///   saves refreshed tokens by renaming a new file over the one the link points to, so the link
///   survives, while the keyring store (`keyring`, or `auto` where there's a keyring) would read
///   the keyring instead and delete `auth.json` when it saves;
/// - a login of Bruk's own keeps the store it uses: one in a file stays readable, and with none
///   yet, a new one on macOS goes in the Keychain item scoped to the canonical `CODEX_HOME`.
pub(crate) fn credentials_store(current: &login::PrivateLogin, os: &str) -> &'static str {
    match current {
        user if user.is_user_login() => "file",
        login::PrivateLogin::None if os == "macos" => "keyring",
        _ => "file",
    }
}

pub(crate) struct LockedHome {
    pub path: PathBuf,
    _lock: File,
}

pub(crate) fn storage_error(err: io::Error) -> ModuleError {
    StorageError::from(err).into()
}

impl LockedHome {
    pub fn open(ctx: &ModuleContext, cancel: &CancelToken) -> Result<Self, ModuleError> {
        let dir = ctx
            .storage()
            .data_dir()?
            .canonicalize()
            .map_err(storage_error)?
            .join("codex-home");
        fs::create_dir_all(&dir).map_err(storage_error)?;
        let path = dir.canonicalize().map_err(storage_error)?;
        if path != dir || path.to_str().is_none() {
            return Err(ModuleError::other(
                "The private Codex home must be a UTF-8 directory inside the module’s data folder",
            ));
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.join(".bruk.lock"))
            .map_err(storage_error)?;
        loop {
            if cancel.is_cancelled() {
                return Err(ModuleError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => return Ok(Self { path, _lock: file }),
                Err(fs::TryLockError::WouldBlock) => {
                    cancel.wait_timeout(Duration::from_millis(25));
                }
                Err(fs::TryLockError::Error(err)) => return Err(storage_error(err)),
            }
        }
    }

    pub fn current_login(
        &self,
        user_file: Option<&Path>,
    ) -> Result<login::PrivateLogin, ModuleError> {
        match user_file {
            Some(file) => login::link_user_login(&self.path, file),
            None => login::PrivateLogin::read(&self.path),
        }
        .map_err(storage_error)
    }

    pub fn write_config(
        &self,
        request: Option<&SessionStartRequest>,
        os: &str,
    ) -> Result<(), ModuleError> {
        let path = self.path.join("config.toml");
        let existing = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(storage_error(err)),
        };
        let mut previous: toml::Table = toml::from_str(&existing).map_err(|err| {
            ModuleError::other(format!("Invalid private Codex config: {}", err.message()))
        })?;
        // Only carry forward project names and whether they were trusted. In particular, never
        // inherit MCP servers, features or other settings from a config an older version may
        // have left behind.
        let mut projects = toml::Table::new();
        if let Some(toml::Value::Table(prior)) = previous.remove("projects") {
            for (name, entry) in prior {
                let trusted =
                    entry.get("trust_level").and_then(toml::Value::as_str) == Some("trusted");
                projects.insert(name, trust_level(trusted));
            }
        }
        if let Some(request) = request {
            for dir in std::iter::once(&request.working_dir)
                .chain(&request.project_root)
                .chain(&request.additional_dirs)
            {
                let real = dir.canonicalize().map_err(storage_error)?;
                let name = real
                    .to_str()
                    .ok_or_else(|| ModuleError::other("Codex needs a UTF-8 workspace path"))?;
                projects.insert(
                    name.to_owned(),
                    trust_level(request.include_repo_instructions),
                );
            }
        }
        let mut config = toml::toml! {
            [features]
            apps = false
            plugins = false
            remote_plugin = false
            plugin_sharing = false
            hooks = false
        };
        let login = login::PrivateLogin::read(&self.path).map_err(storage_error)?;
        config.insert(
            "cli_auth_credentials_store".into(),
            toml::Value::String(credentials_store(&login, os).into()),
        );
        config.insert("projects".into(), toml::Value::Table(projects));
        let text = toml::to_string(&config).map_err(|err| ModuleError::other(err.to_string()))?;
        if text != existing {
            let mut staged = tempfile::NamedTempFile::new_in(&self.path).map_err(storage_error)?;
            staged.write_all(text.as_bytes()).map_err(storage_error)?;
            staged
                .persist(path)
                .map_err(|err| storage_error(err.error))?;
        }
        Ok(())
    }

    /// The adapter's process, for a session in `request` when there is one, with `servers` as
    /// [`RepositoryServers::read`] found them for it.
    pub fn process(
        &self,
        spec: ProcessSpec,
        request: Option<&SessionStartRequest>,
        servers: &RepositoryServers,
    ) -> Result<ProcessSpec, ModuleError> {
        let mut exclude: Vec<String> =
            match request.and_then(|r| r.config_overrides.get(crate::settings::EXCLUDE)) {
                Some(value) => serde_json::from_value(value.clone()).map_err(|_| {
                    ModuleError::other(
                        "Shell environment exclusions must be a list of variable names or patterns",
                    )
                })?,
                None => Vec::new(),
            };
        if !exclude.iter().any(|name| name == "CODEX_CONFIG") {
            exclude.push("CODEX_CONFIG".into());
        }
        let mut config = json!({
            "developer_instructions": "",
            "skills": {"include_instructions": false, "bundled": {"enabled": false}},
            "shell_environment_policy": {"exclude": exclude}
        });
        // A session's own part: Codex's own subagents off, Bruk's rules over the repository's
        // config, apps and plugins off, its hooks on or off, and Bruk's own MCP server, with its
        // token, which goes here rather than in ACP: only here can it be told not to ask, to run
        // calls side by side and to wait long enough. The repository's own MCP servers are turned
        // off, and the session's that it also defines come here, asking before every call. The
        // commands Codex runs never see this variable (`exclude` above), secrets and all.
        if let Some(request) = request {
            merge_json(&mut config, Value::Object(sandbox::session_config(request)));
            let servers = servers.mcp_servers();
            if !servers.is_empty() {
                merge_json(&mut config, json!({ "mcp_servers": servers }));
            }
        }
        Ok(spec
            .with_current_dir(&self.path)
            .with_env_mode(request.map_or(ProcessEnvMode::Minimal, |r| {
                ProcessEnvMode::Session(r.env_token.clone())
            }))
            .with_required_env("CODEX_HOME", self.path.display().to_string())
            .with_required_env("CODEX_CONFIG", config.to_string())
            .with_required_env(INITIAL_MODE_ENV.0, INITIAL_MODE_ENV.1)
            .with_required_env("DISABLE_MCP_CONFIG_FILTERING", "true")
            .with_env_remove("CODEX_PATH")
            .with_env_remove("APP_SERVER_LOGS"))
    }
}

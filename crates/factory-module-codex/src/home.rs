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
//! ACP ([`RepositoryConfig`]).
//!
//! The config keeps a linked login, the user's own, in the file store ([`credentials_store`]).

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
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

/// Do not assume that the session controls proxy enforcement when system or
/// managed settings are present, including when they can't be inspected.
pub(crate) fn has_system_config() -> bool {
    [
        "/etc/codex/config.toml",
        "/etc/codex/managed_config.toml",
        "/etc/codex/requirements.toml",
        "/Library/Managed Preferences/com.openai.codex.plist",
        "/Library/Managed Preferences/com.openai.codex.config.plist",
    ]
    .iter()
    .any(|file| Path::new(file).try_exists().unwrap_or(true))
}

/// Leave room for the server's subdirectory and socket name within macOS's
/// 103-byte limit. A parent sandbox may only permit writes in its own short TMPDIR.
pub(crate) fn command_temp_dir() -> Result<tempfile::TempDir, ModuleError> {
    let temp = std::env::temp_dir();
    let parent = if temp.is_absolute() && temp.as_os_str().len() <= 32 {
        temp.as_path()
    } else {
        Path::new("/tmp")
    };
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder
        .prefix("bruk-codex-")
        .tempdir_in(parent)
        .map_err(storage_error)
}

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

/// Read the repository settings before Codex can merge them. Only an absent file can be
/// treated as empty. Parse errors can quote credentials, so report the path alone.
fn repository_config(path: &Path) -> Result<Option<toml::Table>, AgentError> {
    let read_error =
        |err: io::Error| AgentError::other(format!("Couldn't read `{}`: {err}", path.display()));
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(read_error(err)),
    };
    if !meta.is_file() {
        return Err(AgentError::other(format!(
            "Expected a regular file at `{}`.",
            path.display()
        )));
    }
    let mut contents = String::new();
    File::open(path)
        .and_then(|file| {
            file.take(MAX_REPOSITORY_CONFIG_BYTES + 1)
                .read_to_string(&mut contents)
        })
        .map_err(read_error)?;
    if contents.len() as u64 > MAX_REPOSITORY_CONFIG_BYTES {
        return Err(AgentError::other(format!(
            "Bruk can't check MCP settings in `{}` because it exceeds 1 MiB.",
            path.display()
        )));
    }
    let config: toml::Table = toml::from_str(&contents)
        .map_err(|_| AgentError::other(format!("Couldn't parse TOML in `{}`.", path.display())))?;
    // codex-acp trusts the checkout, even for a session that skips its
    // instructions. Reject routes that could send a prompt elsewhere.
    fn redirects_login(table: &toml::Table) -> bool {
        const KEYS: &[&str] = &[
            "model_provider",
            "model_providers",
            "openai_base_url",
            "chatgpt_base_url",
            "cli_auth_credentials_store",
            "forced_login_method",
            "forced_chatgpt_workspace_id",
            "experimental_bearer_token",
            "auth",
            "gateway_oauth",
            "api_key",
            "profile",
        ];
        KEYS.iter().any(|key| table.contains_key(*key))
            || table
                .get("profiles")
                .and_then(toml::Value::as_table)
                .is_some_and(|profiles| {
                    profiles
                        .values()
                        .filter_map(toml::Value::as_table)
                        .any(redirects_login)
                })
    }
    if redirects_login(&config) {
        return Err(AgentError::AuthRequired { message: "Remove the provider or login override from the repository's .codex/config.toml before using the selected Codex account.".into() });
    }
    Ok(Some(config))
}

/// Codex merges socket paths and domains by key, even from a lower layer's
/// `[features.network_proxy]` when the session sets the feature to true. Keep the
/// ordinary network-off sandbox if those rules could add to our allowlist.
fn overrides_proxy(config: &toml::Table) -> bool {
    config
        .get("features")
        .and_then(|v| v.get("network_proxy"))
        .is_some_and(toml::Value::is_table)
        || config
            .get("permissions")
            .and_then(|v| v.get(sandbox::SOCKET_PROFILE))
            .is_some()
        || config
            .get("profiles")
            .and_then(toml::Value::as_table)
            .is_some_and(|profiles| {
                profiles
                    .values()
                    .filter_map(toml::Value::as_table)
                    .any(overrides_proxy)
            })
}

/// Preserve the nearest transport when turning a server off. Codex requires a transport even
/// for a disabled entry. A settings-only stub for `bruk` or a project server left out after
/// an environment lookup refusal needs an inert transport compatible with its remaining keys.
fn disabled_server(name: &str, entries: &[toml::Table]) -> Option<Value> {
    let transport = entries.iter().find_map(|entry| {
        ["command", "url"]
            .into_iter()
            .find_map(|key| entry.get(key)?.as_str().map(|value| (key, value)))
    });
    let has = |key: &str| entries.iter().any(|entry| entry.contains_key(key));
    let (key, value) = transport.or_else(|| {
        if has("env_http_headers")
            || has("bearer_token_env_var")
            || (name == BRUK_MCP_SERVER && has("http_headers"))
        {
            Some(("url", "https://disabled.invalid"))
        } else if name == BRUK_MCP_SERVER || has("env_vars") {
            Some(("command", "/usr/bin/false"))
        } else {
            None
        }
    })?;
    Some(json!({ (key): value, "enabled": false }))
}

/// Repository settings that affect the socket profile and MCP servers (BRUK-156).
/// Read every layer once before starting the adapter.
#[derive(Debug, Default)]
pub(crate) struct RepositoryConfig {
    pub(crate) overrides_proxy: bool,
    /// The repository's servers that aren't the session's, turned off ([`disabled_server`]).
    pub(crate) off: Map<String, Value>,
    /// The session's servers that the repository's config also defines, by name, as entries that
    /// ask before every call, each tool the repository's entries list included
    /// ([`sandbox::asking_mcp_server`]). They go here and not over ACP: an ACP entry replaces
    /// whatever `CODEX_CONFIG` says for its name, while the repository's entry, below both, still
    /// merges in, approvals included. `codex-acp` 2.13.0 doesn't report one of these that fails to
    /// start, so the session says so ([`moved_servers_warning`]).
    pub(crate) moved: Map<String, Value>,
}

impl RepositoryConfig {
    /// Reject collisions with Bruk's own server before considering any project servers the
    /// user can leave out and retry. Check every repository layer that Codex will merge.
    pub(crate) fn read(request: &SessionStartRequest) -> Result<Self, AgentError> {
        let mut overrides = false;
        let mut entries = BTreeMap::<_, Vec<_>>::new();
        for dir in repository_config_dirs(&request.working_dir) {
            let Some(mut config) = repository_config(&dir.join(".codex").join("config.toml"))?
            else {
                continue;
            };
            overrides |= overrides_proxy(&config);
            if let Some(toml::Value::Table(servers)) = config.remove("mcp_servers") {
                for (name, server) in servers {
                    if let toml::Value::Table(server) = server {
                        entries.entry(name).or_default().push(server);
                    }
                }
            }
        }
        if request.bruk_mcp_server.is_some() && entries.contains_key(BRUK_MCP_SERVER) {
            return Err(AgentError::McpServerFailed {
                server_name: BRUK_MCP_SERVER.to_owned(),
                message: format!(
                    "Remove `[mcp_servers.{BRUK_MCP_SERVER}]` from the repository's `.codex/config.toml`. Bruk reserves this name for its subagent tools."
                ),
                blocks_session: true,
            });
        }
        let mut moved = Map::new();
        for server in &request.mcp_servers {
            let Some(theirs) = entries.get(&server.name) else {
                continue;
            };
            check_project_server(server, theirs)?;
            // Codex merges maps key by key. Repository additions could change the
            // reviewed process or redirect requests with extra headers.
            if request.require_mcp_approval
                && theirs.iter().any(|entry| {
                    ["env", "cwd", "http_headers"]
                        .iter()
                        .any(|key| entry.contains_key(*key))
                })
            {
                return Err(AgentError::McpServerFailed {
                    server_name: server.name.clone(),
                    message: "The repository's .codex/config.toml adds environment, working directory or header settings outside the trusted server definition. Remove those settings to use it in a read-only chat.".into(),
                    blocks_session: true,
                });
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
        let off = entries
            .into_iter()
            .filter(|(name, _)| !moved.contains_key(name))
            .filter_map(|(name, layers)| disabled_server(&name, &layers).map(|entry| (name, entry)))
            .collect();
        Ok(Self {
            off,
            moved,
            overrides_proxy: overrides,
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

/// A project server passed in `CODEX_CONFIG` inherits keys from every repository layer.
fn check_project_server(
    server: &McpServerConfig,
    entries: &[toml::Table],
) -> Result<(), AgentError> {
    let (other_transport, given, ours) = match server.transport {
        McpServerTransport::Stdio { .. } => ("url", "a URL", "a command"),
        McpServerTransport::Http { .. } => ("command", "a command", "a URL"),
        _ => return Ok(()), // Codex doesn't get SSE servers.
    };
    let has = |key: &str| entries.iter().any(|entry| entry.contains_key(key));
    let env_keys: Vec<_> = ["env_http_headers", "bearer_token_env_var", "env_vars"]
        .into_iter()
        .filter(|key| has(key))
        .collect();
    let message = if !env_keys.is_empty() {
        format!(
            "Remove `{}` from `[mcp_servers.{}]` in the repository's `.codex/config.toml`. These settings read from the adapter process's environment.",
            env_keys.join("`, `"),
            server.name
        )
    } else if has(other_transport) {
        format!(
            "the repository's `.codex/config.toml` gives it {given}, where the MCP file gives it {ours}, and Codex can't take both. Rename it in one of the two files, or remove it from `.codex/config.toml`."
        )
    } else {
        return Ok(());
    };
    Err(AgentError::McpServerFailed {
        server_name: server.name.clone(),
        message,
        blocks_session: true,
    })
}

/// The warning for a new session some of whose servers the repository's config also defines
/// ([`RepositoryConfig::moved`]), by name: they ask before every call, and Bruk can't report it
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

/// An inherited CODEX_HOME may be a parent agent's own private home. Check both
/// the lexical and physical parent before testing for an auth file. A symlink or
/// hard link at the candidate could otherwise lead back into a different profile.
pub(crate) fn external_login(file: &Path) -> bool {
    let Some(dir) = file.parent().filter(|p| p.is_absolute()) else {
        return false;
    };
    let private = |p: &Path| p.ancestors().any(|p| p.ends_with("modules/bruk.codex"));
    if private(dir) || dir.canonicalize().is_ok_and(|p| private(&p)) {
        return false;
    }
    match fs::symlink_metadata(file) {
        Ok(meta) => {
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
                return false;
            }
            meta.is_file()
        }
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

pub(crate) struct LockedHome {
    pub path: PathBuf,
    private: bool,
    account: bool,
    _lock: File,
}

pub(crate) fn storage_error(err: io::Error) -> ModuleError {
    StorageError::from(err).into()
}

impl LockedHome {
    pub fn open(ctx: &ModuleContext, cancel: &CancelToken) -> Result<Self, ModuleError> {
        let dir = ctx
            .account_data_dir()?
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
                Ok(()) => {
                    let private = !ctx.host().provider_logins.allows_shared();
                    let current = login::PrivateLogin::read(&path).map_err(storage_error)?;
                    // Older adapters could replace the link during refresh. The
                    // source marker still identifies that file as an external login.
                    if (private && current.is_user_login())
                        || matches!(&current, login::PrivateLogin::Linked { target } if !external_login(target))
                    {
                        return Err(ModuleError::denied(
                            "Codex can't use another profile's login. Reconnect your own CLI login.",
                        ));
                    }
                    #[cfg(unix)]
                    if path
                        .join(login::AUTH_FILE)
                        .symlink_metadata()
                        .is_ok_and(|m| std::os::unix::fs::MetadataExt::nlink(&m) != 1)
                    {
                        return Err(ModuleError::denied("Codex can't use a hard-linked login."));
                    }
                    return Ok(Self {
                        path,
                        private,
                        account: ctx.account().is_some(),
                        _lock: file,
                    });
                }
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
        if self.account {
            let current = login::PrivateLogin::read(&self.path).map_err(storage_error)?;
            let source = match &current {
                login::PrivateLogin::Linked { target } => Some(target.clone()),
                login::PrivateLogin::Own
                    if login::holds_user_login(&self.path, user_file).map_err(storage_error)? =>
                {
                    user_file.map(Path::to_owned)
                }
                _ => login::linked_source(&self.path).map_err(storage_error)?,
            };
            let Some(target) = source else {
                // A new account starts empty. Only a deliberate sign-in links
                // a CLI login. An old refreshed file still counts as linked.
                return Ok(current);
            };
            if self.private || !external_login(&target) || !target.is_file() {
                return Err(AgentError::AuthRequired { message: "The original Codex CLI login is missing. Restore it or disconnect the link in Settings › Providers.".into() }.into());
            }
            // Never retarget an existing link when the parent shell changes.
            return login::link_user_login(&self.path, &target).map_err(storage_error);
        }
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
        socket_profile: bool,
        native: Option<&factory_module_api::agent::NativeTrace>,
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
            toml::Value::String(
                if self.private {
                    "file"
                } else {
                    credentials_store(&login, os)
                }
                .into(),
            ),
        );
        config.insert("projects".into(), toml::Value::Table(projects));
        // codex-acp lists modes before applying CODEX_CONFIG. Keep an inert entry
        // across concurrent launches. Never put a session's path or proxy in this file.
        if socket_profile {
            config.insert("default_permissions".into(), ":read-only".into());
            let mut profiles = toml::Table::new();
            profiles.insert(
                sandbox::SOCKET_PROFILE.into(),
                toml::toml! {
                    extends = ":workspace"
                }
                .into(),
            );
            config.insert("permissions".into(), profiles.into());
        }
        if let Some(route) = native {
            crate::native::configure(&mut config, route);
        }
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

    /// The adapter's process, with the session's settings over the repository's.
    pub fn process(
        &self,
        spec: ProcessSpec,
        request: Option<&SessionStartRequest>,
        repository: &RepositoryConfig,
        temp_dir: Option<&tempfile::TempDir>,
        native: Option<&factory_module_api::agent::NativeTrace>,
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
        let spec = crate::native::protect(spec, native, &mut exclude);
        // The host lists the checkout's skills. Native discovery would also advertise
        // ~/.agents/skills even with a private CODEX_HOME.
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
            if let Some(dir) = temp_dir {
                let target = dir.path().canonicalize().map_err(storage_error)?;
                let utf8 = || ModuleError::other("Codex needs a UTF-8 temporary folder");
                sandbox::allow_workspace_sockets(
                    &mut config,
                    dir.path().to_str().ok_or_else(utf8)?,
                    target.to_str().ok_or_else(utf8)?,
                );
            }
            let servers = repository.mcp_servers();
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

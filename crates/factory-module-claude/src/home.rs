//! Where Claude keeps its state, and the environment the adapter runs in.
//!
//! - **The config folder** (`CLAUDE_CONFIG_DIR`) is `<data>/config`, as a canonical path that
//!   never changes: Claude names its keychain item after a hash of the path as written, so the
//!   same login is found every time, and it keeps transcripts there for reopening sessions.
//!   `settings.json` in it is Bruk's ([`sandbox::claude::config_settings`]), written before
//!   every start: only that file turns off `auto` and `bypassPermissions`.
//! - **Temporary files** (`CLAUDE_CODE_TMPDIR`) go in a folder of the module's scratch area for
//!   each process, removed once the process has stopped, rather than `/tmp/claude-<uid>/`.
//!   Claude's command sandbox makes it the `TMPDIR` of the commands it runs, so a workspace-write
//!   session may write in it ([`ClaudeSandbox::with_temp_dir`](sandbox::ClaudeSandbox::with_temp_dir)).
//! - **The environment** keeps `HOME` (the host never changes it; Claude finds the keychain
//!   through it), pins ACP v1, shortens how long a hanging MCP server holds the first prompt, and
//!   never has `CLAUDE_CODE_EXECUTABLE`, which would swap in another `claude` and pass the
//!   session's MCP servers, secrets included, on its command line.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use factory_acp::sandbox::claude as sandbox;
use factory_module_api::{ModuleContext, ModuleError, services::ProcessSpec};

/// The config folder, inside the module's data folder.
pub(crate) const CONFIG_DIR: &str = "config";

/// How long Claude waits for an MCP server to connect, in milliseconds, unless its settings page
/// says otherwise. Its own default is 30 s, which a server that starts but never answers holds
/// the first prompt for.
pub(crate) const DEFAULT_MCP_TIMEOUT_MS: u64 = 5000;

/// Variables the adapter is started with, whatever the session's environment has.
pub(crate) const CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
pub(crate) const TMPDIR_ENV: &str = "CLAUDE_CODE_TMPDIR";
pub(crate) const PROTOCOL_ENV: &str = "CLAUDE_AGENT_ACP_PROTOCOL";
pub(crate) const MCP_TIMEOUT_ENV: &str = "MCP_TIMEOUT";

/// Variables the adapter never gets. `CLAUDE_CODE_EXECUTABLE` puts the session's MCP servers, with
/// their env and headers, on another `claude`'s command line.
pub(crate) const REMOVED_ENV: &[&str] = &["CLAUDE_CODE_EXECUTABLE"];

/// Claude's private config folder, ready to start the adapter with.
#[derive(Debug, Clone)]
pub(crate) struct ClaudeHome {
    config_dir: PathBuf,
}

impl ClaudeHome {
    /// The folder, created when needed, with Bruk's `settings.json` in it.
    pub(crate) fn prepare(ctx: &ModuleContext) -> Result<Self, ModuleError> {
        let home = Self::locate(ctx)?;
        home.write_settings()?;
        Ok(home)
    }

    /// The folder, created when needed, without touching what's in it.
    pub(crate) fn locate(ctx: &ModuleContext) -> Result<Self, ModuleError> {
        let dir = ctx
            .storage()
            .data_dir()?
            .canonicalize()
            .map_err(io_error)?
            .join(CONFIG_DIR);
        fs::create_dir_all(&dir).map_err(io_error)?;
        let config_dir = dir.canonicalize().map_err(io_error)?;
        if config_dir != dir || config_dir.to_str().is_none() {
            return Err(ModuleError::denied(
                "Claude's configuration must stay in this profile.",
            ));
        }
        Ok(Self { config_dir })
    }

    pub(crate) fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// Writes `settings.json` unless it already says exactly what Bruk wants, replacing it in one
    /// step so an adapter starting meanwhile never reads half a file.
    fn write_settings(&self) -> Result<(), ModuleError> {
        let path = self.config_dir.join(sandbox::CONFIG_SETTINGS_FILE);
        let wanted = sandbox::config_settings();
        let current = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        if current.as_ref() == Some(&wanted) {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(&wanted)
            .map_err(|err| ModuleError::other(err.to_string()))?;
        write_atomically(&path, text.as_bytes())
    }

    /// `spec` with the variables the adapter needs and without those it must not have.
    /// `tmp_dir` becomes `CLAUDE_CODE_TMPDIR`, and `mcp_timeout_ms` `MCP_TIMEOUT`.
    pub(crate) fn apply(
        &self,
        spec: ProcessSpec,
        tmp_dir: &Path,
        mcp_timeout_ms: u64,
    ) -> ProcessSpec {
        let spec = spec
            .with_required_env(CONFIG_DIR_ENV, self.config_dir.display().to_string())
            .with_required_env(TMPDIR_ENV, tmp_dir.display().to_string())
            .with_env(PROTOCOL_ENV, "v1")
            .with_env(MCP_TIMEOUT_ENV, mcp_timeout_ms.to_string());
        REMOVED_ENV
            .iter()
            .fold(spec, |spec, name| spec.with_env_remove(*name))
    }
}

/// A folder in the module's scratch area for one process's temporary files, removed when dropped.
/// Drop it only once the process has stopped.
#[derive(Debug)]
pub(crate) struct Scratch {
    path: PathBuf,
}

impl Scratch {
    pub(crate) fn create(ctx: &ModuleContext) -> Result<Self, ModuleError> {
        Ok(Self {
            path: ctx.storage().create_temp_dir("claude-")?,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Writes `bytes` to a file beside `path`, then renames it into place.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), ModuleError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".{name}.{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&temp, bytes).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.map_err(io_error)
}

pub(crate) fn io_error(err: io::Error) -> ModuleError {
    ModuleError::from(factory_module_api::services::StorageError::from(err))
}

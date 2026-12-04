//! The server's private home folder (`GEMINI_HOME`), and the files Bruk keeps in it.
//!
//! - **The folder** is `<data>/gemini-home`, as a canonical path. Without `GEMINI_HOME` the
//!   server would read the user's `~/.gemini`: their settings, the global MCP servers in
//!   `config/mcp_config.json` (always loaded), their global hooks and their trust list.
//! - **`antigravity-acp/settings.json`** says which sign-in method to use (`auth.type`); no
//!   session starts without one. The server records it itself after `authenticate` and clears
//!   it on `logout`, and Bruk does too, so a sign-in it saw succeed always sticks. The
//!   Google Cloud project and location for Gemini Enterprise and Agent Platform (`gcp`) come
//!   from the settings page. Other keys are kept as they are.
//! - **`antigravity-acp/trusted_workspaces.json`** (`{"trusted": [...], "untrusted": [...]}`,
//!   canonical paths) decides whether a workspace's own hooks run. One it doesn't list is
//!   "unknown", and a session there stops to ask whether to trust it. Bruk lists every folder a
//!   session works in (its working directory, the project's own checkout and its extra folders)
//!   as trusted, so the repository's hooks run, or as untrusted when the session leaves the
//!   repository's settings out ([`SessionStartRequest::include_repo_instructions`]). A read-only
//!   session runs none of the repository's hooks (BRUK-155): it lists only its working directory,
//!   where the server reads hooks from, as untrusted, and leaves the other folders' entries as
//!   they are, so a session that can write in the project's checkout meanwhile keeps its hooks.
//!   The last session to open in a folder decides its entry; other folders keep theirs. A session's
//!   throwaway copy ([`SessionStartRequest::is_throwaway_copy`]) loses its entry once the session
//!   closes, and entries for folders that no longer exist go when the module starts
//!   ([`sweep_trust`]), so the list doesn't grow with folders that are gone (BRUK-150).
//! - **The environment** sets `GEMINI_HOME` (the process doesn't start if the host would
//!   override it) and never has `AGY_ACP_DISABLE_WORKSPACE_TRUST` (which trusts every
//!   workspace), `ANTIGRAVITY_HARNESS_PATH` (which swaps in another harness) or
//!   `AGY_ACP_FORCE_FILE_STORAGE` (which would keep a session's login somewhere other than
//!   where signing in put it).
//!
//! Every change to these files happens under a lock on `.bruk.lock` in the folder, read and
//! written whole and replaced in one step, so sessions opening at the same time keep each
//! other's entries.
//!
//! [`SessionStartRequest::include_repo_instructions`]: factory_module_api::agent::SessionStartRequest::include_repo_instructions
//! [`SessionStartRequest::is_throwaway_copy`]: factory_module_api::agent::SessionStartRequest::is_throwaway_copy

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    services::{ProcessSpec, StorageError},
};
use serde_json::{Map, Value, json};

use crate::settings;

/// The home folder, inside the module's data folder.
pub(crate) const HOME_DIR: &str = "gemini-home";
/// The server's own folder inside it.
pub(crate) const ACP_DIR: &str = "antigravity-acp";
pub(crate) const SETTINGS_FILE: &str = "settings.json";
pub(crate) const TRUST_FILE: &str = "trusted_workspaces.json";
const LOCK_FILE: &str = ".bruk.lock";

pub(crate) const HOME_ENV: &str = "GEMINI_HOME";

/// Variables the server never gets: one trusts every workspace, one runs another harness, and
/// one moves the login out of the keychain.
pub(crate) const REMOVED_ENV: &[&str] = &[
    "AGY_ACP_DISABLE_WORKSPACE_TRUST",
    "ANTIGRAVITY_HARNESS_PATH",
    "AGY_ACP_FORCE_FILE_STORAGE",
];

/// The server's private home folder.
#[derive(Debug, Clone)]
pub(crate) struct GeminiHome {
    path: PathBuf,
}

/// Held while Bruk changes the home folder's files.
pub(crate) struct HomeLock<'a> {
    home: &'a GeminiHome,
    _file: File,
}

impl GeminiHome {
    /// The folder, created when needed, without touching what's in it.
    pub(crate) fn locate(ctx: &ModuleContext) -> Result<Self, ModuleError> {
        let dir = ctx
            .storage()
            .data_dir()?
            .canonicalize()
            .map_err(io_error)?
            .join(HOME_DIR);
        fs::create_dir_all(dir.join(ACP_DIR)).map_err(io_error)?;
        let path = dir.canonicalize().map_err(io_error)?;
        if path != dir || path.to_str().is_none() {
            return Err(ModuleError::other(
                "Antigravity's private home must be a UTF-8 folder inside the module's data folder",
            ));
        }
        Ok(Self { path })
    }

    /// The folder, with the settings page's Google Cloud project written into its settings.
    pub(crate) fn prepare(ctx: &ModuleContext, cancel: &CancelToken) -> Result<Self, ModuleError> {
        let home = Self::locate(ctx)?;
        let gcp = settings::google_cloud(ctx);
        home.lock(cancel)?
            .update_settings(|settings| set_gcp(settings, &gcp))?;
        Ok(home)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn settings_path(&self) -> PathBuf {
        self.path.join(ACP_DIR).join(SETTINGS_FILE)
    }

    pub(crate) fn trust_path(&self) -> PathBuf {
        self.path.join(ACP_DIR).join(TRUST_FILE)
    }

    /// Waits for the folder's lock, giving up when `cancel` fires.
    pub(crate) fn lock(&self, cancel: &CancelToken) -> Result<HomeLock<'_>, ModuleError> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.join(LOCK_FILE))
            .map_err(io_error)?;
        loop {
            if cancel.is_cancelled() {
                return Err(ModuleError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => {
                    return Ok(HomeLock {
                        home: self,
                        _file: file,
                    });
                }
                Err(fs::TryLockError::WouldBlock) => {
                    cancel.wait_timeout(Duration::from_millis(25));
                }
                Err(fs::TryLockError::Error(err)) => return Err(io_error(err)),
            }
        }
    }

    /// The sign-in method `settings.json` names, if any.
    pub(crate) fn auth_type(&self) -> Option<String> {
        read_object(&self.settings_path())
            .get("auth")?
            .get("type")?
            .as_str()
            .filter(|method| !method.is_empty())
            .map(str::to_owned)
    }

    /// `spec` with `GEMINI_HOME`, and without the variables that would undo the isolation.
    pub(crate) fn apply(&self, spec: ProcessSpec) -> ProcessSpec {
        let spec = spec.with_required_env(HOME_ENV, self.path.display().to_string());
        REMOVED_ENV
            .iter()
            .fold(spec, |spec, name| spec.with_env_remove(*name))
    }
}

impl HomeLock<'_> {
    /// Records `method_id` as the sign-in method.
    pub(crate) fn remember_sign_in(&self, method_id: &str) -> Result<(), ModuleError> {
        self.update_settings(|settings| {
            let auth = object_entry(settings, "auth");
            auth.insert("type".to_owned(), Value::String(method_id.to_owned()));
        })
    }

    /// Forgets the sign-in method, so the server asks for one again.
    pub(crate) fn forget_sign_in(&self) -> Result<(), ModuleError> {
        self.update_settings(|settings| {
            if let Some(Value::Object(auth)) = settings.get_mut("auth") {
                auth.remove("type");
                if auth.is_empty() {
                    settings.remove("auth");
                }
            }
        })
    }

    /// Lists `dirs` (canonical) as trusted, or as untrusted when `trusted` is false, and keeps
    /// every other folder's entry. A folder listed both ways counts as untrusted.
    pub(crate) fn set_trust<'p>(
        &self,
        dirs: impl IntoIterator<Item = &'p Path>,
        trusted: bool,
    ) -> Result<(), ModuleError> {
        let real = dirs
            .into_iter()
            .map(trust_entry)
            .collect::<Result<Vec<_>, _>>()?;
        self.update_trust(|trusted_dirs, untrusted| {
            untrusted.retain(|dir| !real.contains(dir));
            trusted_dirs.retain(|dir| !real.contains(dir) && !untrusted.contains(dir));
            if trusted {
                trusted_dirs.extend(real);
            } else {
                untrusted.extend(real);
            }
        })
    }

    /// Removes the entries of `dirs` (as [`trust_entry`] names them), trusted or not, and keeps
    /// every other folder's.
    pub(crate) fn forget_trust(&self, dirs: &[String]) -> Result<(), ModuleError> {
        self.update_trust(|trusted, untrusted| {
            for list in [trusted, untrusted] {
                list.retain(|dir| !dirs.contains(dir));
            }
        })
    }

    /// Removes the entries of folders that no longer exist, such as the throwaway copies of
    /// sessions that didn't get to close, and returns how many it removed.
    pub(crate) fn forget_missing(&self) -> Result<usize, ModuleError> {
        let mut removed = 0;
        self.update_trust(|trusted, untrusted| {
            for list in [trusted, untrusted] {
                let before = list.len();
                list.retain(|dir| Path::new(dir).exists());
                removed += before - list.len();
            }
        })?;
        Ok(removed)
    }

    /// Changes the trust list's two lists (trusted, untrusted) with `change`, and writes them back,
    /// sorted, when that changed them.
    fn update_trust(
        &self,
        change: impl FnOnce(&mut Vec<String>, &mut Vec<String>),
    ) -> Result<(), ModuleError> {
        let path = self.home.trust_path();
        let current = read_object(&path);
        let listed = |key: &str| -> Vec<String> {
            current
                .get(key)
                .and_then(Value::as_array)
                .map(|paths| {
                    paths
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut trusted = listed("trusted");
        let mut untrusted = listed("untrusted");
        change(&mut trusted, &mut untrusted);
        for list in [&mut trusted, &mut untrusted] {
            list.sort();
            list.dedup();
        }
        // No list yet, and nothing to put in one.
        if current.is_empty() && trusted.is_empty() && untrusted.is_empty() {
            return Ok(());
        }
        let wanted = json!({ "trusted": trusted, "untrusted": untrusted });
        if Value::Object(current) == wanted {
            return Ok(());
        }
        write_json(&path, &wanted)
    }

    fn update_settings(
        &self,
        change: impl FnOnce(&mut Map<String, Value>),
    ) -> Result<(), ModuleError> {
        let path = self.home.settings_path();
        let current = read_object(&path);
        let mut settings = current.clone();
        change(&mut settings);
        if settings == current && path.exists() {
            return Ok(());
        }
        write_json(&path, &Value::Object(settings))
    }
}

/// `dir` as the trust list names it: canonical, and UTF-8.
fn trust_entry(dir: &Path) -> Result<String, ModuleError> {
    let canonical = dir.canonicalize().map_err(io_error)?;
    canonical
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| ModuleError::other("Antigravity needs a UTF-8 workspace path"))
}

/// The trust entry of a session's throwaway copy, which goes with the copy once the session
/// closes (BRUK-150).
pub(crate) struct CopyTrust {
    ctx: ModuleContext,
    home: GeminiHome,
    /// Until it's removed.
    dir: Mutex<Option<String>>,
}

impl CopyTrust {
    /// The entry of `dir`, the session's copy.
    pub(crate) fn new(
        ctx: &ModuleContext,
        home: &GeminiHome,
        dir: &Path,
    ) -> Result<Self, ModuleError> {
        Ok(Self {
            ctx: ctx.clone(),
            home: home.clone(),
            dir: Mutex::new(Some(trust_entry(dir)?)),
        })
    }

    /// Removes the entry, once.
    pub(crate) fn forget(&self) {
        let Some(dir) = self
            .dir
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let forgotten = self
            .home
            .lock(&CancelToken::new())
            .and_then(|home| home.forget_trust(std::slice::from_ref(&dir)));
        if let Err(err) = forgotten {
            self.ctx.log().warn(
                "trust",
                &format!("couldn't remove the trust entry of the throwaway copy {dir}: {err}"),
            );
        }
    }
}

impl Drop for CopyTrust {
    fn drop(&mut self) {
        self.forget();
    }
}

/// Removes the trust entries of folders that no longer exist, for when the module starts: the
/// throwaway copies of sessions Bruk didn't get to close, before it quit or crashed, are gone by
/// then (BRUK-150). Returns how many it removed.
pub(crate) fn sweep_trust(ctx: &ModuleContext) -> Result<usize, ModuleError> {
    let home = GeminiHome::locate(ctx)?;
    let lock = home.lock(&CancelToken::new())?;
    lock.forget_missing()
}

/// The settings page's Google Cloud project and location.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GoogleCloud {
    pub project: Option<String>,
    pub location: Option<String>,
}

/// Puts `gcp` in `settings`: what the settings page has, and nothing when it has nothing.
fn set_gcp(settings: &mut Map<String, Value>, gcp: &GoogleCloud) {
    let mut block = match settings.remove("gcp") {
        Some(Value::Object(block)) => block,
        _ => Map::new(),
    };
    for (key, value) in [("project", &gcp.project), ("location", &gcp.location)] {
        match value {
            Some(value) => block.insert(key.to_owned(), Value::String(value.clone())),
            None => block.remove(key),
        };
    }
    if !block.is_empty() {
        settings.insert("gcp".to_owned(), Value::Object(block));
    }
}

/// The object `key` holds, made one if it holds anything else.
fn object_entry<'a>(settings: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = settings
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    match entry {
        Value::Object(map) => map,
        _ => unreachable!("just made an object"),
    }
}

/// A JSON object from `path`: empty when the file is missing, unreadable or not an object, as
/// the server treats it.
fn read_object(path: &Path) -> Map<String, Value> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

/// Writes `value` to a file beside `path`, then renames it into place, so a server starting
/// meanwhile never reads half a file.
fn write_json(path: &Path, value: &Value) -> Result<(), ModuleError> {
    let mut text =
        serde_json::to_string_pretty(value).map_err(|err| ModuleError::other(err.to_string()))?;
    text.push('\n');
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
    let written = fs::write(&temp, text).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.map_err(io_error)
}

pub(crate) fn io_error(err: io::Error) -> ModuleError {
    ModuleError::from(StorageError::from(err))
}

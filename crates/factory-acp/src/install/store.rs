//! Installed versions of an agent, side by side under `<data>/versions/<version>/`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use factory_module_api::{ModuleContext, ModuleError};
use serde::{Deserialize, Serialize};

use super::NodeCheck;
use crate::fsutil::{io_error, lock, remove_path, unix_now, write_atomically};

/// The folder in the module's data folder that holds one folder per version.
pub const VERSIONS_DIR: &str = "versions";

/// The file in the module's data folder that records the versions.
pub const STATE_FILE: &str = "install-state.json";

const STAGING_PREFIX: &str = ".staging-";
const LOG_TARGET: &str = "install";

/// One installed version, and how to start it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InstalledVersion {
    pub version: String,
    /// What to run, relative to the version's folder (`"claude-agent-acp"`, or an adapter's entry
    /// script).
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Where it came from: the archive's URL, or a package.
    #[serde(default)]
    pub source: Option<String>,
    /// What it was checked against (`"sha256:<hex>"`, or an npm integrity string).
    #[serde(default)]
    pub checksum: Option<String>,
    /// The registry platform it was installed for (`"darwin-aarch64"`).
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub installed_at_unix: u64,
    /// Packages that came with it, by name, and the version of each (`"@openai/codex"` →
    /// `"0.172.0"`), for the settings page.
    #[serde(default)]
    pub components: BTreeMap<String, String>,
    /// For an agent that runs on Node.js, the Node.js its install was checked against.
    #[serde(default)]
    pub node: Option<NodeCheck>,
}

impl InstalledVersion {
    pub fn new(version: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            source: None,
            checksum: None,
            platform: None,
            installed_at_unix: 0,
            components: BTreeMap::new(),
            node: None,
        }
    }

    #[must_use]
    pub fn with_args<I>(mut self, args: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn with_env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    #[must_use]
    pub fn with_checksum(mut self, checksum: impl Into<String>) -> Self {
        self.checksum = Some(checksum.into());
        self
    }

    #[must_use]
    pub fn with_platform(mut self, platform: impl Into<String>) -> Self {
        self.platform = Some(platform.into());
        self
    }

    #[must_use]
    pub fn with_component(
        mut self,
        package: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        self.components.insert(package.into(), version.into());
        self
    }

    #[must_use]
    pub fn with_node(mut self, node: NodeCheck) -> Self {
        self.node = Some(node);
        self
    }
}

/// Which versions are installed, and which one new sessions start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InstallState {
    /// The version new sessions start. Sessions already running keep the version they started.
    #[serde(default)]
    pub current: Option<String>,
    /// The version before `current`, kept for rolling back.
    #[serde(default)]
    pub previous: Option<String>,
    /// The version people chose to stay on. While it is set, updates don't move the agent off it.
    #[serde(default)]
    pub pinned: Option<String>,
    #[serde(default)]
    pub versions: BTreeMap<String, InstalledVersion>,
}

impl InstallState {
    pub fn current_version(&self) -> Option<&InstalledVersion> {
        self.current
            .as_ref()
            .and_then(|version| self.versions.get(version))
    }

    pub fn is_installed(&self, version: &str) -> bool {
        self.versions.contains_key(version)
    }

    /// The version a rollback goes back to.
    pub fn rollback_version(&self) -> Option<&str> {
        self.previous
            .as_deref()
            .filter(|previous| Some(*previous) != self.current.as_deref())
            .filter(|previous| self.is_installed(previous))
    }

    /// Makes `version` current, keeping the one it replaces as `previous`. Does nothing when
    /// the agent is pinned to another version.
    fn make_current(&mut self, version: &str) {
        if self
            .pinned
            .as_deref()
            .is_some_and(|pinned| pinned != version)
            || self.current.as_deref() == Some(version)
        {
            return;
        }
        self.previous = self.current.replace(version.to_owned());
    }
}

/// Keeps an agent's versions side by side in the module's data folder (or a folder inside it,
/// with [`VersionStore::in_folder`]): the current one, the one before it for rolling back, and a
/// pinned one. Older versions are pruned, except those a running session holds a
/// [`VersionLease`] on.
///
/// A new version is unpacked into a [`StagingDir`] and moved into place by
/// [`VersionStore::commit`], so a version's folder is always complete. The store is meant to
/// live as long as the module; changes are serialised, and the state file is replaced
/// atomically.
#[derive(Debug, Default)]
pub struct VersionStore {
    /// Relative to the data folder; `None` for the data folder itself.
    folder: Option<PathBuf>,
    lock: Mutex<()>,
    leases: Arc<Mutex<BTreeMap<String, usize>>>,
    staging: Arc<Mutex<BTreeSet<PathBuf>>>,
    next_staging: AtomicU64,
}

impl VersionStore {
    /// A store in the module's data folder: `<data>/install-state.json` and `<data>/versions/`.
    pub fn new() -> Self {
        Self::default()
    }

    /// A store in `folder`, a relative path inside the module's data folder
    /// (`"runtimes/node"` for `<data>/runtimes/node/install-state.json` and
    /// `<data>/runtimes/node/versions/`), for keeping something other than the agent.
    pub fn in_folder(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: Some(folder.into()),
            ..Self::default()
        }
    }

    /// The folder holding the state file and the versions: the data folder, or the folder
    /// inside it.
    pub fn root(&self, ctx: &ModuleContext) -> Result<PathBuf, ModuleError> {
        let data = ctx.storage().data_dir()?;
        Ok(match &self.folder {
            Some(folder) => data.join(folder),
            None => data,
        })
    }

    /// `<root>/versions`.
    pub fn versions_dir(&self, ctx: &ModuleContext) -> Result<PathBuf, ModuleError> {
        Ok(self.root(ctx)?.join(VERSIONS_DIR))
    }

    /// `<root>/versions/<version>`, once `version` is known to be usable as a folder name.
    pub fn version_dir(&self, ctx: &ModuleContext, version: &str) -> Result<PathBuf, ModuleError> {
        check_version(version)?;
        Ok(self.versions_dir(ctx)?.join(version))
    }

    /// What is installed. Versions whose folder has gone are left out.
    pub fn load(&self, ctx: &ModuleContext) -> Result<InstallState, ModuleError> {
        let data = self.root(ctx)?;
        let mut state = match fs::read(data.join(STATE_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                ctx.log().warn(
                    LOG_TARGET,
                    &format!("ignoring the unreadable {STATE_FILE}: {err}"),
                );
                InstallState::default()
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => InstallState::default(),
            Err(err) => return Err(io_error(err)),
        };
        let versions = data.join(VERSIONS_DIR);
        state.versions.retain(|version, installed| {
            installed.version == *version
                && check_version(version).is_ok()
                && versions.join(version).is_dir()
        });
        let installed: BTreeSet<String> = state.versions.keys().cloned().collect();
        for slot in [&mut state.current, &mut state.previous] {
            if slot
                .as_ref()
                .is_some_and(|version| !installed.contains(version))
            {
                *slot = None;
            }
        }
        // A pin stays even when its version has gone: updates still mustn't move the agent.
        Ok(state)
    }

    /// A new, empty folder beside the versions to unpack `version` into.
    pub fn stage(&self, ctx: &ModuleContext, version: &str) -> Result<StagingDir, ModuleError> {
        check_version(version)?;
        let versions = self.versions_dir(ctx)?;
        fs::create_dir_all(&versions).map_err(io_error)?;
        let path = loop {
            let number = self.next_staging.fetch_add(1, Ordering::Relaxed);
            let path = versions.join(format!("{STAGING_PREFIX}{version}-{number}"));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(io_error(err)),
            }
        };
        lock(&self.staging).insert(path.clone());
        Ok(StagingDir {
            path,
            staging: self.staging.clone(),
            committed: false,
        })
    }

    /// Moves a staged version into place as `versions/<version>/`, records it, makes it current
    /// (unless the agent is pinned to another version), and prunes. The version itself stays even
    /// when a pin keeps it from being current, so [`VersionStore::pin`] can move the pin to it;
    /// the next change prunes it otherwise.
    pub fn commit(
        &self,
        ctx: &ModuleContext,
        mut staged: StagingDir,
        installed: InstalledVersion,
    ) -> Result<InstallState, ModuleError> {
        let _guard = lock(&self.lock);
        let version = installed.version.clone();
        let target = self.version_dir(ctx, &version)?;
        if self.is_leased(&version) {
            return Err(ModuleError::other(format!(
                "version {version} is in use, so it can't be replaced"
            )));
        }
        // A folder without a record is what's left of an install that didn't finish.
        remove_path(&target).map_err(io_error)?;
        fs::rename(&staged.path, &target).map_err(io_error)?;
        staged.committed = true;
        drop(staged);

        let mut state = self.load(ctx)?;
        let mut installed = installed;
        if installed.installed_at_unix == 0 {
            installed.installed_at_unix = unix_now();
        }
        state.versions.insert(version.clone(), installed);
        state.make_current(&version);
        self.save(ctx, &state)?;
        let _kept = self.lease(&version);
        self.prune_locked(ctx, &mut state)?;
        Ok(state)
    }

    /// Makes an installed version current, unless the agent is pinned to another one.
    pub fn activate(
        &self,
        ctx: &ModuleContext,
        version: &str,
    ) -> Result<InstallState, ModuleError> {
        self.change(ctx, |state| {
            if !state.is_installed(version) {
                return Err(ModuleError::not_found(format!("version {version}")));
            }
            state.make_current(version);
            Ok(())
        })
    }

    /// Pins the agent to an installed version, making it current, or unpins it with `None`.
    /// Unpinning doesn't change the current version; the next update does.
    pub fn pin(
        &self,
        ctx: &ModuleContext,
        version: Option<&str>,
    ) -> Result<InstallState, ModuleError> {
        self.change(ctx, |state| {
            match version {
                Some(version) => {
                    if !state.is_installed(version) {
                        return Err(ModuleError::not_found(format!("version {version}")));
                    }
                    state.pinned = Some(version.to_owned());
                    state.make_current(version);
                }
                None => state.pinned = None,
            }
            Ok(())
        })
    }

    /// Goes back to the previous version and pins it, so the next update doesn't undo the
    /// rollback. The version rolled back from is kept as the previous one.
    pub fn rollback(&self, ctx: &ModuleContext) -> Result<InstallState, ModuleError> {
        self.change(ctx, |state| {
            let target = state
                .rollback_version()
                .map(str::to_owned)
                .ok_or_else(|| ModuleError::not_found("an earlier version to roll back to"))?;
            state.pinned = Some(target.clone());
            state.make_current(&target);
            Ok(())
        })
    }

    /// The current version, its folder, and a lease that keeps it from being pruned while a
    /// session runs it. `None` when nothing is installed.
    pub fn lease_current(
        &self,
        ctx: &ModuleContext,
    ) -> Result<Option<(InstalledVersion, PathBuf, VersionLease)>, ModuleError> {
        let _guard = lock(&self.lock);
        let state = self.load(ctx)?;
        let Some(installed) = state.current_version().cloned() else {
            return Ok(None);
        };
        let dir = self.version_dir(ctx, &installed.version)?;
        let lease = self.lease(&installed.version);
        Ok(Some((installed, dir, lease)))
    }

    /// Keeps `version` from being pruned until the lease is dropped.
    pub fn lease(&self, version: &str) -> VersionLease {
        *lock(&self.leases).entry(version.to_owned()).or_default() += 1;
        VersionLease {
            version: version.to_owned(),
            leases: self.leases.clone(),
        }
    }

    pub fn is_leased(&self, version: &str) -> bool {
        lock(&self.leases).contains_key(version)
    }

    /// Removes every version but the current, previous and pinned ones and those in use, along
    /// with folders left by installs that didn't finish. Returns the versions removed.
    pub fn prune(&self, ctx: &ModuleContext) -> Result<Vec<String>, ModuleError> {
        let _guard = lock(&self.lock);
        let mut state = self.load(ctx)?;
        self.prune_locked(ctx, &mut state)
    }

    fn change(
        &self,
        ctx: &ModuleContext,
        apply: impl FnOnce(&mut InstallState) -> Result<(), ModuleError>,
    ) -> Result<InstallState, ModuleError> {
        let _guard = lock(&self.lock);
        let mut state = self.load(ctx)?;
        let previous = state.current.clone();
        apply(&mut state)?;
        self.save(ctx, &state)?;
        if previous != state.current {
            ctx.log().info(
                LOG_TARGET,
                &format!(
                    "install.version_changed from={} to={}",
                    factory_module_api::services::diagnostic_id(
                        previous.as_deref().unwrap_or("none")
                    ),
                    factory_module_api::services::diagnostic_id(
                        state.current.as_deref().unwrap_or("none")
                    )
                ),
            );
        }
        self.prune_locked(ctx, &mut state)?;
        Ok(state)
    }

    fn save(&self, ctx: &ModuleContext, state: &InstallState) -> Result<(), ModuleError> {
        let root = self.root(ctx)?;
        fs::create_dir_all(&root).map_err(io_error)?;
        let path = root.join(STATE_FILE);
        let bytes = serde_json::to_vec_pretty(state)
            .map_err(|err| ModuleError::other(format!("couldn't record the install: {err}")))?;
        write_atomically(&path, &bytes).map_err(io_error)
    }

    fn prune_locked(
        &self,
        ctx: &ModuleContext,
        state: &mut InstallState,
    ) -> Result<Vec<String>, ModuleError> {
        let versions = self.versions_dir(ctx)?;
        let entries = match fs::read_dir(&versions) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_error(err)),
        };
        let mut keep: BTreeSet<String> = [&state.current, &state.previous, &state.pinned]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        keep.extend(lock(&self.leases).keys().cloned());
        let staging = lock(&self.staging).clone();

        let mut removed = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if staging.contains(&path) || keep.contains(&name) {
                continue;
            }
            match remove_path(&path) {
                Ok(()) if !name.starts_with('.') => removed.push(name),
                Ok(()) => {}
                Err(err) => ctx.log().warn(
                    LOG_TARGET,
                    &format!("couldn't remove {}: {err}", path.display()),
                ),
            }
        }

        let recorded = state.versions.len();
        state.versions.retain(|version, _| keep.contains(version));
        if state.versions.len() != recorded {
            self.save(ctx, state)?;
        }
        if !removed.is_empty() {
            ctx.log().info(
                LOG_TARGET,
                &format!("removed old versions: {}", removed.join(", ")),
            );
        }
        Ok(removed)
    }
}

/// A folder to unpack a new version into, from [`VersionStore::stage`]. Pass it to
/// [`VersionStore::commit`]; dropped without committing, it is removed.
#[derive(Debug)]
pub struct StagingDir {
    path: PathBuf,
    staging: Arc<Mutex<BTreeSet<PathBuf>>>,
    committed: bool,
}

impl StagingDir {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if !self.committed {
            let _ = remove_path(&self.path);
        }
        lock(&self.staging).remove(&self.path);
    }
}

/// Keeps a version from being pruned while a session runs it. Keep it for as long as the agent's
/// process runs, and drop it after; the version is pruned at the next change if it is no longer
/// current, previous or pinned.
#[derive(Debug)]
pub struct VersionLease {
    version: String,
    leases: Arc<Mutex<BTreeMap<String, usize>>>,
}

impl VersionLease {
    pub fn version(&self) -> &str {
        &self.version
    }
}

impl Drop for VersionLease {
    fn drop(&mut self) {
        let mut leases = lock(&self.leases);
        if let Some(count) = leases.get_mut(&self.version) {
            *count -= 1;
            if *count == 0 {
                leases.remove(&self.version);
            }
        }
    }
}

/// Whether `version` can name a folder: letters, digits, `.`, `-`, `_` and `+`, not starting
/// with `.`.
pub(crate) fn check_version(version: &str) -> Result<(), ModuleError> {
    let usable = !version.is_empty()
        && version.len() <= 128
        && !version.starts_with('.')
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    if usable {
        Ok(())
    } else {
        Err(ModuleError::invalid_input(format!(
            "`{version}` can't be used as a version"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_have_to_be_plain_folder_names() {
        for version in [
            "0.113.0",
            "1.5.2",
            "0.0.73+180523.e6179a031de9",
            "2.0.0-beta_1",
        ] {
            check_version(version).unwrap();
        }
        for version in ["", ".", "..", ".hidden", "1/2", "../1", "1 2", "v1\\x"] {
            assert!(check_version(version).is_err(), "{version}");
        }
    }

    #[test]
    fn a_pin_decides_the_current_version() {
        let mut state = InstallState::default();
        state.make_current("1");
        state.make_current("2");
        assert_eq!(
            (state.current.as_deref(), state.previous.as_deref()),
            (Some("2"), Some("1"))
        );
        state.make_current("2");
        assert_eq!(state.previous.as_deref(), Some("1"));

        state.pinned = Some("2".into());
        state.make_current("3");
        assert_eq!(state.current.as_deref(), Some("2"));
    }
}

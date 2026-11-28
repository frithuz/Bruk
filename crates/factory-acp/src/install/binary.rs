//! Installing an agent the ACP Registry distributes as a binary archive.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::Duration,
};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, ProgressReport, ProgressSink,
    agent::{AgentError, DownloadPreview, InstallRequest, InstallStatus},
    services::{Checksum, DownloadRequest, ProcessSpec},
};
use sha2::{Digest, Sha256};

use super::{InstallError, InstalledVersion, VersionLease, VersionStore, store::check_version};
use crate::{
    archive::{self, UnpackLimits},
    fsutil::{io_error, lock, remove_path},
    registry::{Freshness, Platform, RegistryAgent, RegistryClient, RegistrySnapshot},
};

/// The largest archive [`BinaryAgentSpec::new`] allows: 1 GiB. Claude's is about 200 MB.
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;

/// The folder in the module's cache folder that archives are downloaded to.
pub const DOWNLOADS_DIR: &str = "downloads";

const LOG_TARGET: &str = "install";
const REGISTRY_PHASE: &str = "Checking the ACP Registry";

/// Which registry entry an installer installs, and the limits it applies.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BinaryAgentSpec {
    /// The agent's id in the registry (`"claude-acp"`).
    pub registry_id: String,
    /// Shown to people (`"Claude"`).
    pub name: String,
    /// The download's size for the first-launch prompt: the registry doesn't give sizes.
    pub estimated_download_bytes: Option<u64>,
    pub max_download_bytes: u64,
    pub unpack_limits: UnpackLimits,
}

impl BinaryAgentSpec {
    pub fn new(registry_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            registry_id: registry_id.into(),
            name: name.into(),
            estimated_download_bytes: None,
            max_download_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
            unpack_limits: UnpackLimits::default(),
        }
    }

    #[must_use]
    pub fn with_estimated_download_bytes(mut self, bytes: u64) -> Self {
        self.estimated_download_bytes = Some(bytes);
        self
    }

    #[must_use]
    pub fn with_max_download_bytes(mut self, bytes: u64) -> Self {
        self.max_download_bytes = bytes;
        self
    }

    #[must_use]
    pub fn with_unpack_limits(mut self, limits: UnpackLimits) -> Self {
        self.unpack_limits = limits;
        self
    }
}

/// How to start the current version of an agent, from [`BinaryAgentInstaller::launch`].
#[derive(Debug)]
#[non_exhaustive]
pub struct AgentLaunch {
    pub version: String,
    /// The program, an absolute path inside the version's folder.
    pub program: PathBuf,
    /// The registry's arguments for it.
    pub args: Vec<String>,
    /// The registry's variables for it.
    pub env: BTreeMap<String, String>,
    /// The version's folder, which holds everything the archive had.
    pub install_dir: PathBuf,
    /// Keeps the version on disk. Keep it while the agent runs.
    pub lease: VersionLease,
}

impl AgentLaunch {
    /// Starts the program with the registry's arguments and variables. Add the working folder,
    /// the session's environment mode and the module's own variables.
    pub fn process_spec(&self) -> ProcessSpec {
        self.env.iter().fold(
            ProcessSpec::new(&self.program).with_args(self.args.iter().cloned()),
            |spec, (name, value)| spec.with_env(name, value),
        )
    }
}

#[derive(Debug, Clone, Default)]
struct Activity {
    /// The version being installed, and how far it has got.
    installing: Option<(String, Option<ProgressReport>)>,
    /// The last version that failed to install. Cleared when an install succeeds.
    failure: Option<Failure>,
}

#[derive(Debug, Clone)]
struct Failure {
    version: String,
    message: String,
    retryable: bool,
}

/// Installs, updates, pins and rolls back an agent the ACP Registry distributes as a binary
/// archive, for one agent module.
///
/// - **Status.** [`BinaryAgentInstaller::status`] is the agent's [`InstallStatus`]: before the
///   first install, a [`DownloadPreview`] of the archive for this Mac (where from, an estimated
///   size, the license and a link to it); while it installs, its progress; after, the version,
///   any update, the pinned and rollback versions; and after a failed install, the error with
///   whether retrying might help.
/// - **Installing.** The archive for this Mac (`darwin-aarch64` or `darwin-x86_64`) is downloaded
///   through the host's [`HttpService::download_file`] with the registry's SHA-256, checked again
///   before it is unpacked, and unpacked whole into `versions/<version>/` in the module's data
///   folder, so files the program needs beside it stay there.
/// - **Updating.** A new version is installed beside the current one and becomes current when it
///   is complete, so sessions already running keep their version and the next session starts the
///   new one. The previous version is kept for rolling back; older ones are pruned once no
///   session uses them.
///
/// The module needs [`Capability::Storage`] and [`Capability::Network`] for
/// [`REGISTRY_HOST`] plus the hosts the archives come from and redirect to.
///
/// [`HttpService::download_file`]: factory_module_api::services::HttpService::download_file
/// [`Capability::Storage`]: factory_module_api::Capability::Storage
/// [`Capability::Network`]: factory_module_api::Capability::Network
/// [`REGISTRY_HOST`]: crate::registry::REGISTRY_HOST
pub struct BinaryAgentInstaller {
    spec: BinaryAgentSpec,
    registry: Arc<RegistryClient>,
    store: VersionStore,
    installing: Mutex<()>,
    activity: Mutex<Activity>,
}

impl BinaryAgentInstaller {
    /// An installer for `spec`'s agent, reading `registry` (shared with the module's
    /// [`RegistryRefresher`](crate::registry::RegistryRefresher), if it has one).
    pub fn new(spec: BinaryAgentSpec, registry: Arc<RegistryClient>) -> Self {
        Self {
            spec,
            registry,
            store: VersionStore::new(),
            installing: Mutex::default(),
            activity: Mutex::default(),
        }
    }

    pub fn spec(&self) -> &BinaryAgentSpec {
        &self.spec
    }

    pub fn registry(&self) -> &Arc<RegistryClient> {
        &self.registry
    }

    pub fn store(&self) -> &VersionStore {
        &self.store
    }

    /// The agent's install status, for [`AgentStatus::install`]. Uses the registry copy the
    /// client has, fetching one if it is old.
    ///
    /// [`AgentStatus::install`]: factory_module_api::agent::AgentStatus::install
    pub fn status(&self, ctx: &ModuleContext) -> InstallStatus {
        let activity = lock(&self.activity).clone();
        let state = match self.store.load(ctx) {
            Ok(state) => state,
            Err(err) => {
                return InstallStatus::Error {
                    message: err.to_string(),
                    retryable: false,
                    installed_version: None,
                };
            }
        };
        let snapshot = self
            .registry
            .get(ctx, Freshness::Recent, &CancelToken::new());
        let latest = snapshot.as_ref().ok().and_then(|snapshot| {
            snapshot
                .registry
                .agent(&self.spec.registry_id)
                .map(|agent| agent.version.clone())
        });
        // A failure matters while the registry still offers the version that failed.
        let failure = activity.failure.filter(|failure| {
            latest
                .as_deref()
                .is_none_or(|latest| latest == failure.version)
        });

        let Some(current) = state.current.clone() else {
            if let Some((version, progress)) = activity.installing {
                return InstallStatus::Installing {
                    target_version: Some(version),
                    progress,
                };
            }
            if let Some(Failure {
                message, retryable, ..
            }) = failure
            {
                return InstallStatus::Error {
                    message,
                    retryable,
                    installed_version: None,
                };
            }
            let preview = snapshot
                .map_err(InstallError::from)
                .and_then(|snapshot| self.preview(ctx, &snapshot));
            return match preview {
                Ok(preview) => InstallStatus::NotInstalled {
                    download_preview: Some(preview),
                },
                Err(err) => InstallStatus::Error {
                    message: err.to_string(),
                    retryable: err.is_retryable(),
                    installed_version: None,
                },
            };
        };

        if activity.installing.is_none()
            && let Some(Failure {
                message, retryable, ..
            }) = failure
        {
            return InstallStatus::Error {
                message,
                retryable,
                installed_version: Some(current),
            };
        }
        let detail = match &activity.installing {
            Some((version, _)) => {
                format!("Installing {} {version} in the background", self.spec.name)
            }
            None => "From the ACP Registry".to_owned(),
        };
        InstallStatus::Installed {
            available_update: latest.filter(|latest| *latest != current),
            version: current,
            pinned_version: state.pinned.clone(),
            rollback_version: state.rollback_version().map(str::to_owned),
            detail: Some(detail),
        }
    }

    /// Carries out an [`InstallRequest`], for [`AgentProvider::install_or_update`], and returns
    /// the new status.
    ///
    /// - `InstallOrUpdate` installs the registry's latest version, or switches to it when it is
    ///   already here. A pinned agent stays on its pinned version.
    /// - `InstallVersion` installs or switches to that version. The registry only offers its
    ///   latest, so other versions have to be installed already. A pinned agent's pin moves to it.
    /// - `CheckForUpdate` fetches the registry, so the status shows any update.
    ///
    /// One install runs at a time; a second call waits for the first.
    ///
    /// [`AgentProvider::install_or_update`]: factory_module_api::agent::AgentProvider::install_or_update
    pub fn install_or_update(
        &self,
        ctx: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        if matches!(request, InstallRequest::CheckForUpdate) {
            progress.report(ProgressReport::indeterminate(REGISTRY_PHASE));
            self.registry
                .get(ctx, Freshness::Latest, cancel)
                .map_err(InstallError::from)?;
            return Ok(self.status(ctx));
        }

        let _installing = self.wait_to_install(cancel)?;
        let result = self.install(ctx, &request, progress, cancel);
        {
            let mut activity = lock(&self.activity);
            activity.installing = None;
            if result.is_ok() {
                activity.failure = None;
            }
        }
        match result {
            Ok(()) => Ok(self.status(ctx)),
            Err(err) => {
                if err != InstallError::Cancelled {
                    ctx.log().error(LOG_TARGET, &err.to_string());
                }
                Err(err.into())
            }
        }
    }

    /// Pins the agent to an installed version, making it current, or lets it update again with
    /// `None`. For [`AgentProvider::pin_version`].
    ///
    /// [`AgentProvider::pin_version`]: factory_module_api::agent::AgentProvider::pin_version
    pub fn pin_version(
        &self,
        ctx: &ModuleContext,
        version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        if let Some(version) = &version
            && !self.store.load(ctx)?.is_installed(version)
        {
            return Err(InstallError::VersionNotInstalled {
                name: self.spec.name.clone(),
                version: version.clone(),
            }
            .into());
        }
        self.store.pin(ctx, version.as_deref())?;
        lock(&self.activity).failure = None;
        Ok(self.status(ctx))
    }

    /// Goes back to the version installed before the last update and pins it, so updates
    /// leave it there until it is unpinned. For [`AgentProvider::rollback_version`].
    ///
    /// [`AgentProvider::rollback_version`]: factory_module_api::agent::AgentProvider::rollback_version
    pub fn rollback_version(&self, ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        if self.store.load(ctx)?.rollback_version().is_none() {
            return Err(InstallError::NoRollbackVersion {
                name: self.spec.name.clone(),
            }
            .into());
        }
        self.store.rollback(ctx)?;
        lock(&self.activity).failure = None;
        Ok(self.status(ctx))
    }

    /// The current version's program, arguments and variables, for starting a session. Works
    /// offline: it reads what was recorded when the version was installed, not the registry.
    pub fn launch(&self, ctx: &ModuleContext) -> Result<AgentLaunch, AgentError> {
        let name = &self.spec.name;
        let Some((installed, install_dir, lease)) = self.store.lease_current(ctx)? else {
            return Err(AgentError::NotInstalled {
                message: format!("{name} isn't installed yet"),
            });
        };
        let program = install_dir.join(&installed.command);
        if !program.is_file() {
            return Err(AgentError::NotInstalled {
                message: format!(
                    "{name} {} is missing `{}`; install it again",
                    installed.version, installed.command
                ),
            });
        }
        Ok(AgentLaunch {
            version: installed.version,
            program,
            args: installed.args,
            env: installed.env,
            install_dir,
            lease,
        })
    }

    fn wait_to_install(&self, cancel: &CancelToken) -> Result<MutexGuard<'_, ()>, ModuleError> {
        loop {
            match self.installing.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
            if cancel.wait_timeout(Duration::from_millis(100)) {
                return Err(ModuleError::Cancelled);
            }
        }
    }

    fn install(
        &self,
        ctx: &ModuleContext,
        request: &InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), InstallError> {
        let state = self.store.load(ctx)?;
        let (wanted, move_pin) = match request {
            InstallRequest::InstallOrUpdate => (state.pinned.clone(), false),
            InstallRequest::InstallVersion { version } => {
                (Some(version.clone()), state.pinned.is_some())
            }
            _ => return Err(ModuleError::unsupported("this kind of install request").into()),
        };
        if let Some(version) = &wanted
            && state.is_installed(version)
        {
            return self.switch_to(ctx, version, move_pin);
        }

        progress.report(ProgressReport::indeterminate(REGISTRY_PHASE));
        let snapshot = self.registry.get(ctx, Freshness::Latest, cancel)?;
        let agent = self.entry(&snapshot)?;
        let version = wanted.unwrap_or_else(|| agent.version.clone());
        if state.is_installed(&version) {
            return self.switch_to(ctx, &version, move_pin);
        }
        if version != agent.version {
            return Err(InstallError::VersionUnavailable {
                name: self.spec.name.clone(),
                requested: version,
                latest: agent.version.clone(),
            });
        }
        // Remembered for the status, so the agent shows as failed (with Retry) rather than as
        // never installed.
        if let Err(err) = self.download_and_unpack(ctx, agent, progress, cancel) {
            if err != InstallError::Cancelled {
                lock(&self.activity).failure = Some(Failure {
                    version,
                    message: err.to_string(),
                    retryable: err.is_retryable(),
                });
            }
            return Err(err);
        }
        if move_pin {
            self.store.pin(ctx, Some(&version))?;
        }
        Ok(())
    }

    fn switch_to(&self, ctx: &ModuleContext, version: &str, pin: bool) -> Result<(), InstallError> {
        if pin {
            self.store.pin(ctx, Some(version))?;
        } else {
            self.store.activate(ctx, version)?;
        }
        Ok(())
    }

    fn download_and_unpack(
        &self,
        ctx: &ModuleContext,
        agent: &RegistryAgent,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), InstallError> {
        let name = &self.spec.name;
        let version = &agent.version;
        let invalid = |reason: String| InstallError::InvalidEntry {
            name: name.clone(),
            reason,
        };
        check_version(version).map_err(|err| invalid(err.to_string()))?;
        let platform = self.platform(ctx)?;
        let target = agent
            .binary_for(&platform)
            .ok_or_else(|| self.no_build(&platform))?;
        let sha256 = checked_sha256(target.sha256.as_deref())
            .ok_or_else(|| self.missing_checksum(&platform))?;
        let command = command_path(&target.cmd).ok_or_else(|| {
            invalid(format!(
                "its command `{}` isn't a path inside the archive",
                target.cmd
            ))
        })?;

        let label = format!("{name} {version}");
        lock(&self.activity).installing = Some((version.clone(), None));
        let tracked = |phase: Option<String>| Tracked {
            activity: &self.activity,
            inner: progress,
            phase,
        };

        let downloads = ctx.storage().cache_dir()?.join(DOWNLOADS_DIR);
        let archive = downloads.join(download_name(
            &agent.id,
            version,
            &platform,
            &target.archive,
        ));
        // An archive left by an install that didn't finish is used again if it checks out.
        let reusable =
            archive.is_file() && sha256_file(&archive, cancel).is_ok_and(|actual| actual == sha256);
        if !reusable {
            remove_path(&archive).map_err(io_error)?;
            let request = DownloadRequest::new(&target.archive, &archive)
                .with_checksum(Checksum::Sha256Hex(sha256.clone()))
                .with_max_bytes(self.spec.max_download_bytes);
            ctx.http()
                .download_file(
                    request,
                    &tracked(Some(format!("Downloading {label}"))),
                    cancel,
                )
                .map_err(|err| InstallError::download(&label, err))?;
        }

        // The host checked the download; check it again before anything in it runs, since it
        // has sat in the cache folder since.
        tracked(None).report(ProgressReport::indeterminate(format!("Verifying {label}")));
        let actual = sha256_file(&archive, cancel)?;
        if actual != sha256 {
            let _ = remove_path(&archive);
            return Err(InstallError::ChecksumMismatch {
                name: label,
                expected: sha256,
                actual,
            });
        }

        let staged = self.store.stage(ctx, version)?;
        archive::unpack(
            &archive,
            staged.path(),
            self.spec.unpack_limits,
            &format!("Unpacking {label}"),
            &tracked(None),
            cancel,
        )
        .map_err(|err| InstallError::unpack(&label, err))?;
        if !make_runnable(staged.path(), &command) {
            return Err(InstallError::MissingCommand {
                name: label,
                command: target.cmd.clone(),
            });
        }

        let installed = InstalledVersion::new(version, command.to_string_lossy())
            .with_args(target.args.iter().cloned())
            .with_source(&target.archive)
            .with_checksum(format!("sha256:{sha256}"))
            .with_platform(platform.as_str());
        let installed = target
            .env
            .iter()
            .fold(installed, |installed, (key, value)| {
                installed.with_env(key, value)
            });
        self.store.commit(ctx, staged, installed)?;
        let _ = remove_path(&archive);
        ctx.log().info(
            LOG_TARGET,
            &format!("installed {label} from {}", target.archive),
        );
        progress.report(ProgressReport::steps(format!("Installed {label}"), 1, 1));
        Ok(())
    }

    fn entry<'a>(&self, snapshot: &'a RegistrySnapshot) -> Result<&'a RegistryAgent, InstallError> {
        snapshot
            .registry
            .agent(&self.spec.registry_id)
            .ok_or_else(|| InstallError::NotInRegistry {
                id: self.spec.registry_id.clone(),
            })
    }

    fn platform(&self, ctx: &ModuleContext) -> Result<Platform, InstallError> {
        let host = ctx.host();
        Platform::of_host(host).ok_or_else(|| InstallError::UnsupportedHost {
            os: host.os.clone(),
            arch: host.arch.clone(),
        })
    }

    fn no_build(&self, platform: &Platform) -> InstallError {
        InstallError::NoBuildForPlatform {
            name: self.spec.name.clone(),
            platform: platform.to_string(),
        }
    }

    fn missing_checksum(&self, platform: &Platform) -> InstallError {
        InstallError::MissingChecksum {
            name: self.spec.name.clone(),
            platform: platform.to_string(),
        }
    }

    /// What the first-launch prompt shows: only for a download Bruk would go on to install.
    fn preview(
        &self,
        ctx: &ModuleContext,
        snapshot: &RegistrySnapshot,
    ) -> Result<DownloadPreview, InstallError> {
        let agent = self.entry(snapshot)?;
        let platform = self.platform(ctx)?;
        let target = agent
            .binary_for(&platform)
            .ok_or_else(|| self.no_build(&platform))?;
        checked_sha256(target.sha256.as_deref()).ok_or_else(|| self.missing_checksum(&platform))?;
        let mut preview = DownloadPreview::new(&agent.id, &agent.version, &target.archive);
        if let Some(bytes) = self.spec.estimated_download_bytes {
            preview = preview.with_estimated_size_bytes(bytes);
        }
        if let Some(license) = &agent.license {
            preview = preview.with_license_name(license);
        }
        if let Some(url) = &agent.license_url {
            preview = preview.with_license_url(url);
        }
        Ok(preview)
    }
}

/// Passes progress on, naming the phase, and remembers the latest report for
/// [`InstallStatus::Installing`].
struct Tracked<'a> {
    activity: &'a Mutex<Activity>,
    inner: &'a dyn ProgressSink,
    phase: Option<String>,
}

impl ProgressSink for Tracked<'_> {
    fn report(&self, mut report: ProgressReport) {
        if let Some(phase) = &self.phase {
            report.phase.clone_from(phase);
        }
        if let Some((_, progress)) = &mut lock(self.activity).installing {
            *progress = Some(report.clone());
        }
        self.inner.report(report);
    }
}

/// A SHA-256 in lowercase hex, if `value` is one.
fn checked_sha256(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn sha256_file(path: &Path, cancel: &CancelToken) -> Result<String, InstallError> {
    let mut file = File::open(path).map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        if cancel.is_cancelled() {
            return Err(InstallError::Cancelled);
        }
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io_error(err).into()),
        };
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The registry's `cmd` as a path inside the archive (`"./claude-agent-acp"` →
/// `"claude-agent-acp"`).
fn command_path(cmd: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for component in Path::new(cmd).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

/// Whether `command` is a file inside `root` (following links), making it executable.
fn make_runnable(root: &Path, command: &Path) -> bool {
    let (Ok(root), Ok(program)) = (fs::canonicalize(root), fs::canonicalize(root.join(command)))
    else {
        return false;
    };
    if !program.starts_with(&root) || !program.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let Ok(meta) = fs::metadata(&program) else {
            return false;
        };
        let mode = meta.permissions().mode();
        if mode & 0o111 != 0o111
            && fs::set_permissions(&program, fs::Permissions::from_mode(mode | 0o755)).is_err()
        {
            return false;
        }
    }
    true
}

/// `<id>-<version>-<platform>.<extension>`, keeping the archive's extension for people looking
/// in the folder.
fn download_name(id: &str, version: &str, platform: &Platform, url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let file = path.rsplit('/').next().unwrap_or_default();
    let extension = [".tar.gz", ".tgz", ".zip"]
        .into_iter()
        .find(|extension| file.ends_with(extension))
        .unwrap_or(".archive");
    let id: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{id}-{version}-{platform}{extension}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_have_to_be_sha256_hex() {
        let hex = "68064A101b35cb4b671861270909435c083fdcd35701043394d6e376b192b482";
        assert_eq!(
            checked_sha256(Some(hex)).as_deref(),
            Some(hex.to_ascii_lowercase().as_str())
        );
        assert_eq!(checked_sha256(Some("abc")), None);
        assert_eq!(checked_sha256(Some(&"z".repeat(64))), None);
        assert_eq!(checked_sha256(None), None);
    }

    #[test]
    fn commands_are_paths_inside_the_archive() {
        assert_eq!(
            command_path("./claude-agent-acp"),
            Some(PathBuf::from("claude-agent-acp"))
        );
        assert_eq!(command_path("bin/agent"), Some(PathBuf::from("bin/agent")));
        assert_eq!(command_path("../agent"), None);
        assert_eq!(command_path("/usr/bin/env"), None);
        assert_eq!(command_path("./"), None);
    }

    #[test]
    fn downloads_are_named_after_the_entry() {
        let platform = Platform::new("darwin-aarch64");
        assert_eq!(
            download_name(
                "claude-acp",
                "0.113.0",
                &platform,
                "https://github.com/a/b/releases/download/v0.113.0/claude-agent-acp-darwin-arm64.zip"
            ),
            "claude-acp-0.113.0-darwin-aarch64.zip"
        );
        assert_eq!(
            download_name("odd/id", "1", &platform, "https://x.example/get?file=agent"),
            "odd_id-1-darwin-aarch64.archive"
        );
        assert_eq!(
            download_name("a", "1", &platform, "https://x.example/a.tar.gz#x"),
            "a-1-darwin-aarch64.tar.gz"
        );
    }
}

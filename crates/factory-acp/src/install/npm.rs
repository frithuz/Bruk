//! Installing an agent the ACP Registry distributes only as an npm package (Codex's `codex-acp`).

use std::{
    fs, iter,
    path::Path,
    sync::{Arc, Mutex},
};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, ProgressReport, ProgressSink,
    agent::{AgentError, DownloadPreview, InstallRequest, InstallStatus},
    services::ProcessError,
    settings::{InfoRow, SettingActionOutcome, SettingsSection},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AgentLaunch, InstallError, InstalledVersion, StagingDir, VersionStore,
    activity::{Activity, Failure, Tracked},
    binary::command_path,
    store::check_version,
};
use crate::{
    fsutil::{io_error, lock, lock_cancellable},
    registry::{Freshness, Platform, RegistryAgent, RegistryClient, RegistrySnapshot},
    toolchain::{
        NODE_MIN_MAJOR, PnpmFailure, ResolvedTool, Tool, ToolOrigin, Toolchain, Version,
        classify_failure,
    },
};

/// How long `pnpm install` may take by default: half an hour. Codex's is a 160 MB download.
pub const DEFAULT_NPM_INSTALL_TIMEOUT_SECS: u64 = 30 * 60;

/// Roughly what Bruk's copies download when the user's own can't be used, for the first-launch
/// prompt: Node.js's tarball for a Mac, and pnpm's binary.
pub const NODE_DOWNLOAD_ESTIMATE_BYTES: u64 = 50 * 1024 * 1024;
pub const PNPM_DOWNLOAD_ESTIMATE_BYTES: u64 = 25 * 1024 * 1024;

/// The settings sections [`NpmAgentInstaller::settings_sections`] returns.
pub const RUNTIME_SECTION: &str = "npm_runtime";
pub const VERSIONS_SECTION: &str = "npm_versions";

const LOG_TARGET: &str = "install";
const REGISTRY_PHASE: &str = "Checking the ACP Registry";

/// Which Node.js an npm agent's install was checked against: pnpm was given its version as
/// `nodeVersion`, with `engineStrict`, so the `engines` of every package installed accept it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NodeCheck {
    /// The Node.js version the install was checked against.
    pub version: String,
    /// The install was checked against Bruk's copy.
    #[serde(default)]
    pub bruks_copy: bool,
    /// The user's Node.js the install was tried with first, which a package's `engines` refused.
    #[serde(default)]
    pub refused_version: Option<String>,
    /// What pnpm said about it (`Unsupported engine for x@1.0.0: wanted: {"node":">=24"}`).
    #[serde(default)]
    pub refused_reason: Option<String>,
}

impl NodeCheck {
    pub fn new(version: impl Into<String>, bruks_copy: bool) -> Self {
        Self {
            version: version.into(),
            bruks_copy,
            refused_version: None,
            refused_reason: None,
        }
    }

    #[must_use]
    pub fn with_refused(mut self, version: impl Into<String>, reason: impl Into<String>) -> Self {
        self.refused_version = Some(version.into());
        self.refused_reason = Some(reason.into());
        self
    }
}

/// A package that comes with the agent, whose version the settings page shows (Codex's
/// `@openai/codex`, which `codex-acp` asks for with a range).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NpmComponent {
    /// `"Codex"`.
    pub label: String,
    /// `"@openai/codex"`.
    pub package: String,
}

/// Which registry entry an [`NpmAgentInstaller`] installs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct NpmAgentSpec {
    /// The agent's id in the registry (`"codex-acp"`).
    pub registry_id: String,
    /// Shown to people (`"Codex"`).
    pub name: String,
    /// What pnpm downloads, for the first-launch prompt: the registry doesn't give sizes.
    pub estimated_download_bytes: Option<u64>,
    pub components: Vec<NpmComponent>,
    pub install_timeout_secs: u64,
}

impl NpmAgentSpec {
    pub fn new(registry_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            registry_id: registry_id.into(),
            name: name.into(),
            estimated_download_bytes: None,
            components: Vec::new(),
            install_timeout_secs: DEFAULT_NPM_INSTALL_TIMEOUT_SECS,
        }
    }

    #[must_use]
    pub fn with_estimated_download_bytes(mut self, bytes: u64) -> Self {
        self.estimated_download_bytes = Some(bytes);
        self
    }

    /// Shows `package`'s installed version on the settings page, as `label`.
    #[must_use]
    pub fn with_component(mut self, label: impl Into<String>, package: impl Into<String>) -> Self {
        self.components.push(NpmComponent {
            label: label.into(),
            package: package.into(),
        });
        self
    }

    #[must_use]
    pub fn with_install_timeout_secs(mut self, secs: u64) -> Self {
        self.install_timeout_secs = secs;
        self
    }
}

/// Installs, updates, pins and rolls back an agent the ACP Registry distributes only as an npm
/// package, for one agent module, and starts it with Node.js.
///
/// - **Installing.** The registry's package at the registry's version is installed with pnpm
///   (`--ignore-scripts`) into `versions/<version>/` in the module's data folder, with a
///   `package.json` naming it, the [`Toolchain::workspace_settings`], and pnpm's lockfile kept
///   beside it. The Node.js and pnpm come from the [`Toolchain`]: the user's when suitable,
///   Bruk's copies otherwise.
/// - **Node.js `engines`.** pnpm checks every package against the Node.js that will run it. When
///   one refuses the user's Node.js, the install is tried again with Bruk's copy, and that
///   version runs on Bruk's copy; the settings page says why.
/// - **New releases** install as soon as the registry lists them, with whatever they bring.
/// - **Updating, pinning and rolling back** work as for [`BinaryAgentInstaller`]: a new version
///   is installed beside the current one, the previous one is kept, and older ones are pruned
///   once no session uses them.
/// - **Choosing a version.** npm keeps every version published, so
///   [`InstallRequest::InstallVersion`] installs any of them, not only the registry's latest, and
///   pins the agent to it. An agent module that uses this installer can set
///   [`AgentCapabilities::supports_version_choice`].
/// - **Starting.** [`NpmAgentInstaller::launch`] runs the package's entry point (its `bin`) with
///   Node.js directly, not through `npx`.
///
/// The module needs [`Capability::Process`] with the login shell's `PATH`,
/// [`Capability::Storage`], and [`Capability::network`] for [`REGISTRY_HOST`],
/// [`NODE_DIST_HOST`] and [`NPM_REGISTRY_HOST`]. pnpm downloads the packages itself.
///
/// [`AgentCapabilities::supports_version_choice`]: factory_module_api::agent::AgentCapabilities::supports_version_choice
/// [`BinaryAgentInstaller`]: super::BinaryAgentInstaller
/// [`Capability::Process`]: factory_module_api::Capability::Process
/// [`Capability::Storage`]: factory_module_api::Capability::Storage
/// [`Capability::network`]: factory_module_api::Capability::network
/// [`REGISTRY_HOST`]: crate::registry::REGISTRY_HOST
/// [`NODE_DIST_HOST`]: crate::toolchain::NODE_DIST_HOST
/// [`NPM_REGISTRY_HOST`]: crate::toolchain::NPM_REGISTRY_HOST
pub struct NpmAgentInstaller {
    spec: NpmAgentSpec,
    registry: Arc<RegistryClient>,
    toolchain: Arc<Toolchain>,
    store: VersionStore,
    installing: Mutex<()>,
    activity: Mutex<Activity>,
}

/// The registry's npm package for an agent.
struct Package {
    name: String,
    version: String,
}

impl NpmAgentInstaller {
    /// An installer for `spec`'s agent, reading `registry` and getting Node.js and pnpm from
    /// `toolchain` (both shared with the rest of the module).
    pub fn new(
        spec: NpmAgentSpec,
        registry: Arc<RegistryClient>,
        toolchain: Arc<Toolchain>,
    ) -> Self {
        Self {
            spec,
            registry,
            toolchain,
            store: VersionStore::new(),
            installing: Mutex::default(),
            activity: Mutex::default(),
        }
    }

    pub fn spec(&self) -> &NpmAgentSpec {
        &self.spec
    }

    pub fn registry(&self) -> &Arc<RegistryClient> {
        &self.registry
    }

    pub fn toolchain(&self) -> &Arc<Toolchain> {
        &self.toolchain
    }

    pub fn store(&self) -> &VersionStore {
        &self.store
    }

    /// The agent's install status, for [`AgentStatus::install`]. Uses the registry copy the
    /// client has, fetching one if it is old, and looks for the user's Node.js and pnpm the
    /// first time.
    ///
    /// [`AgentStatus::install`]: factory_module_api::agent::AgentStatus::install
    pub fn status(&self, ctx: &ModuleContext) -> InstallStatus {
        let name = &self.spec.name;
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

        let Some(installed) = state.current_version().cloned() else {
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
        let current = installed.version.clone();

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
        let node = self
            .toolchain
            .node(ctx, installed.node.as_ref(), &CancelToken::new());
        let Some(node) = node.selected else {
            if activity.installing.is_none() {
                return InstallStatus::Error {
                    message: format!(
                        "{name} needs Node.js {NODE_MIN_MAJOR} or later, and Bruk's copy isn't downloaded yet. Install {name} again to download it."
                    ),
                    retryable: true,
                    installed_version: None,
                };
            }
            return InstallStatus::Installing {
                target_version: activity.installing.map(|(version, _)| version),
                progress: None,
            };
        };
        let detail = match &activity.installing {
            Some((version, _)) => format!("Installing {name} {version} in the background"),
            None => format!(
                "From the ACP Registry, through npm. Runs on Node.js {}.",
                node.describe()
            ),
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
    ///   already here. A pinned agent stays on its pinned version, which is installed again if it
    ///   has gone.
    /// - `InstallVersion` installs or switches to that version, whichever one npm has, and pins
    ///   the agent to it. When it fails, the version installed and any pin stay as they were.
    /// - `CheckForUpdate` fetches the registry, so the status shows any update.
    ///
    /// Switching to a version that's already installed also gets the Node.js it runs on, if
    /// that's Bruk's copy and it isn't here.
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

        let _installing = lock_cancellable(&self.installing, cancel)?;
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

    /// Goes back to the version installed before the last update and pins it. For
    /// [`AgentProvider::rollback_version`].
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

    /// Node.js, with the current version's entry point as its first argument, for starting a
    /// session. Works offline: it reads what was recorded at install, not the registry, and
    /// downloads nothing.
    pub fn launch(&self, ctx: &ModuleContext) -> Result<AgentLaunch, AgentError> {
        let name = &self.spec.name;
        let Some((installed, install_dir, lease)) = self.store.lease_current(ctx)? else {
            return Err(AgentError::NotInstalled {
                message: format!("{name} isn't installed yet"),
            });
        };
        let script = install_dir.join(&installed.command);
        if !script.is_file() {
            return Err(AgentError::NotInstalled {
                message: format!(
                    "{name} {} is missing `{}`; install it again",
                    installed.version, installed.command
                ),
            });
        }
        let node = self
            .toolchain
            .node(ctx, installed.node.as_ref(), &CancelToken::new())
            .selected
            .ok_or_else(|| AgentError::NotInstalled {
                message: format!(
                    "{name} needs Node.js {NODE_MIN_MAJOR} or later, and Bruk's copy isn't downloaded yet; install {name} again to get it"
                ),
            })?;
        Ok(AgentLaunch {
            version: installed.version,
            program: node.program,
            args: iter::once(script.display().to_string())
                .chain(installed.args)
                .collect(),
            env: installed.env,
            install_dir,
            lease,
            runtime_lease: node.lease,
        })
    }

    /// After the Node.js at `failed` ([`AgentLaunch::program`]) ended before the agent
    /// initialized (`error`): when it was the user's (`bruks_copy` false, no
    /// [`AgentLaunch::runtime_lease`]), looks for their Node.js once more, which runs each
    /// candidate, and launches on the Node.js that finds when it's another one. Otherwise an error
    /// that names the Node.js that failed and says what to do. Call it at most once a launch,
    /// before any session.
    pub fn relaunch_after_failed_start(
        &self,
        ctx: &ModuleContext,
        failed: &Path,
        bruks_copy: bool,
        error: AgentError,
        cancel: &CancelToken,
    ) -> Result<AgentLaunch, AgentError> {
        let name = &self.spec.name;
        let node = failed.display();
        if !bruks_copy {
            ctx.log().warn(
                LOG_TARGET,
                &format!("npm.launch.node_failed agent={name} looking_again=true"),
            );
            self.toolchain.redetect(ctx, cancel);
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            if let Ok(launch) = self.launch(ctx)
                && launch.program != failed
            {
                return Ok(launch);
            }
        }
        Err(AgentError::ProcessFailed {
            message: format!(
                "{error}\n\nThe Node.js at {node} couldn't start {name}, and Bruk found no other Node.js that works. Repair or reinstall it and choose Re-detect in {name}'s settings, choose Use Bruk's copy there, or restart Bruk."
            ),
            exit_code: match error {
                AgentError::ProcessFailed { exit_code, .. } => exit_code,
                _ => None,
            },
        })
    }

    /// The agent's sections for its settings page:
    ///
    /// - [`RUNTIME_SECTION`], "Node.js and pnpm": [`Toolchain::settings_items`], with the
    ///   current version's Node.js.
    /// - [`VERSIONS_SECTION`], "Installed": the adapter's version and each component's.
    ///
    /// Pass the page's actions to [`NpmAgentInstaller::invoke_setting_action`].
    pub fn settings_sections(&self, ctx: &ModuleContext) -> Vec<SettingsSection> {
        let name = &self.spec.name;
        let state = self.store.load(ctx).unwrap_or_default();
        let current = state.current_version();
        let runtime = self
            .toolchain
            .settings_items(ctx, current.and_then(|installed| installed.node.as_ref()))
            .into_iter()
            .fold(
                SettingsSection::new(RUNTIME_SECTION, "Node.js and pnpm").with_description(format!(
                    "{name} comes from npm: it runs on Node.js, and pnpm installs it. Bruk uses yours when they're suitable, and its own copies otherwise."
                )),
                SettingsSection::with_item,
            );
        let mut versions = SettingsSection::new(VERSIONS_SECTION, "Installed");
        match current {
            Some(installed) => {
                let package = installed
                    .source
                    .as_deref()
                    .and_then(|source| source.strip_prefix("npm:"))
                    .map_or(self.spec.registry_id.as_str(), npm_name);
                versions = versions.with_item(InfoRow::new(
                    "npm_adapter",
                    "ACP adapter",
                    format!("{package} {}", installed.version),
                ));
                for (index, component) in self.spec.components.iter().enumerate() {
                    let value = installed.components.get(&component.package).map_or_else(
                        || format!("{} wasn't found", component.package),
                        |version| format!("{} {version}", component.package),
                    );
                    versions = versions.with_item(InfoRow::new(
                        format!("npm_component_{index}"),
                        &component.label,
                        value,
                    ));
                }
            }
            None => {
                versions =
                    versions.with_item(InfoRow::new("npm_adapter", "ACP adapter", "Not installed"));
            }
        }
        vec![runtime, versions]
    }

    /// Runs one of [`NpmAgentInstaller::settings_sections`]' buttons. `None` when `action_id`
    /// isn't one of them.
    pub fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
    ) -> Option<Result<SettingActionOutcome, ModuleError>> {
        self.toolchain.invoke_setting_action(ctx, action_id)
    }

    fn install(
        &self,
        ctx: &ModuleContext,
        request: &InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), InstallError> {
        let state = self.store.load(ctx)?;
        // A version people choose is one to stay on, so it's pinned once it's installed.
        let (wanted, pin) = match request {
            InstallRequest::InstallOrUpdate => (state.pinned.clone(), false),
            InstallRequest::InstallVersion { version } => (Some(self.exact(version)?), true),
            _ => return Err(ModuleError::unsupported("this kind of install request").into()),
        };
        if let Some(version) = &wanted
            && state.is_installed(version)
        {
            return self.switch_to(ctx, version, pin, progress, cancel);
        }

        progress.report(ProgressReport::indeterminate(REGISTRY_PHASE));
        let snapshot = self.registry.get(ctx, Freshness::Latest, cancel)?;
        let agent = self.entry(&snapshot)?;
        let version = wanted.unwrap_or_else(|| agent.version.clone());
        if state.is_installed(&version) {
            return self.switch_to(ctx, &version, pin, progress, cancel);
        }
        if let Err(err) = self.install_package(ctx, agent, &version, progress, cancel) {
            // Remembered for the status, so the agent shows as failed (with Retry) rather than as
            // never installed. Not for a version people chose: Retry would install another one.
            if !pin && err != InstallError::Cancelled {
                lock(&self.activity).failure = Some(Failure {
                    version,
                    message: err.to_string(),
                    retryable: err.is_retryable(),
                });
            }
            return Err(err);
        }
        if pin {
            self.store.pin(ctx, Some(&version))?;
        }
        Ok(())
    }

    /// `version` as npm writes it, when it's one whole version. pnpm would take a range or a tag
    /// too, and install whichever version that means today.
    fn exact(&self, version: &str) -> Result<String, InstallError> {
        Version::parse(version)
            .map(|version| version.to_string())
            .ok_or_else(|| InstallError::InexactVersion {
                name: self.spec.name.clone(),
                requested: version.trim().to_owned(),
            })
    }

    /// Makes an installed version current, and gets the Node.js it runs on if that's Bruk's
    /// copy and it isn't here (or updates it).
    fn switch_to(
        &self,
        ctx: &ModuleContext,
        version: &str,
        pin: bool,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), InstallError> {
        let state = if pin {
            self.store.pin(ctx, Some(version))?
        } else {
            self.store.activate(ctx, version)?
        };
        let check = state
            .current_version()
            .and_then(|installed| installed.node.clone());
        self.toolchain
            .ensure_node(ctx, check.as_ref(), progress, cancel)?;
        Ok(())
    }

    /// Installs `version` of `agent`'s package, which needn't be the one the registry lists. The
    /// registry gives only its latest version's arguments and environment, so others get those.
    fn install_package(
        &self,
        ctx: &ModuleContext,
        agent: &RegistryAgent,
        version: &str,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<(), InstallError> {
        let name = &self.spec.name;
        let package = Package {
            version: version.to_owned(),
            ..self.package(agent)?
        };
        check_version(version).map_err(|err| self.invalid(err.to_string()))?;
        let label = format!("{name} {version}");
        lock(&self.activity).installing = Some((version.to_owned(), None));
        let tracked = Tracked {
            activity: &self.activity,
            inner: progress,
            phase: None,
        };

        let pnpm = self.toolchain.ensure_pnpm(ctx, &tracked, cancel)?;
        let node = self.toolchain.ensure_node(ctx, None, &tracked, cancel)?;
        let (staged, check, node) =
            match self.run_pnpm(ctx, &pnpm, &node, &package, &tracked, cancel) {
                Ok(staged) => {
                    let check = NodeCheck::new(&node.version, node.origin == ToolOrigin::Bruk);
                    (staged, check, node)
                }
                Err(Attempt::Engine(detail)) if node.origin == ToolOrigin::User => {
                    ctx.log().warn(
                        LOG_TARGET,
                        &format!(
                            "{label} doesn't accept Node.js {}, so it gets Bruk's copy: {detail}",
                            node.version
                        ),
                    );
                    let bruks = self
                        .toolchain
                        .ensure_bruks(ctx, Tool::Node, &tracked, cancel)?;
                    match self.run_pnpm(ctx, &pnpm, &bruks, &package, &tracked, cancel) {
                        Ok(staged) => {
                            let check = NodeCheck::new(&bruks.version, true)
                                .with_refused(&node.version, detail);
                            (staged, check, bruks)
                        }
                        Err(Attempt::Engine(detail)) => {
                            return Err(self.unsupported_node(version, &bruks, detail));
                        }
                        Err(Attempt::Failed(err)) => return Err(err),
                    }
                }
                Err(Attempt::Engine(detail)) => {
                    return Err(self.unsupported_node(version, &node, detail));
                }
                Err(Attempt::Failed(err)) => return Err(err),
            };

        let command = entry_point(staged.path(), &package.name).ok_or_else(|| {
            InstallError::MissingCommand {
                name: label.clone(),
                command: format!("node_modules/{}", package.name),
            }
        })?;
        let mut installed = InstalledVersion::new(version, command)
            .with_source(format!("npm:{}@{}", package.name, package.version))
            .with_node(check);
        if let Some(target) = &agent.distribution.npx {
            installed = installed.with_args(target.args.iter().cloned());
            installed = target
                .env
                .iter()
                .fold(installed, |installed, (key, value)| {
                    installed.with_env(key, value)
                });
        }
        if let Some(integrity) = locked_integrity(staged.path(), &package.name, &package.version) {
            installed = installed.with_checksum(integrity);
        }
        if let Some(platform) = Platform::of_host(ctx.host()) {
            installed = installed.with_platform(platform.as_str());
        }
        for component in &self.spec.components {
            match package_version(staged.path(), &package.name, &component.package) {
                Some(found) => installed = installed.with_component(&component.package, found),
                None => ctx.log().warn(
                    LOG_TARGET,
                    &format!("{label} came without {}", component.package),
                ),
            }
        }
        self.store.commit(ctx, staged, installed)?;
        drop(node);
        drop(pnpm);
        ctx.log().info(
            LOG_TARGET,
            &format!(
                "installed {label} from npm ({}@{})",
                package.name, package.version
            ),
        );
        progress.report(ProgressReport::steps(format!("Installed {label}"), 1, 1));
        Ok(())
    }

    /// Installs `package` into a new staging folder with `pnpm`, checked against `node`.
    fn run_pnpm(
        &self,
        ctx: &ModuleContext,
        pnpm: &ResolvedTool,
        node: &ResolvedTool,
        package: &Package,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<StagingDir, Attempt> {
        let label = format!("{} {}", self.spec.name, package.version);
        let staged = self.store.stage(ctx, &package.version).map_err(failed)?;
        let manifest = json!({
            "name": format!("bruk-{}", npm_safe(&self.spec.registry_id)),
            "private": true,
            "description": format!("{label}, installed by Bruk"),
            "dependencies": { &package.name: &package.version },
        });
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
        fs::write(staged.path().join("package.json"), manifest)
            .map_err(|err| failed(io_error(err)))?;
        let settings = self
            .toolchain
            .workspace_settings(ctx, &node.version)
            .map_err(failed)?;
        fs::write(staged.path().join("pnpm-workspace.yaml"), settings)
            .map_err(|err| failed(io_error(err)))?;

        progress.report(ProgressReport::indeterminate(format!(
            "Installing {label} with pnpm {}",
            pnpm.version
        )));
        let spec = self
            .toolchain
            .pnpm_command(ctx, pnpm, staged.path())
            .map_err(failed)?
            .with_args(["install", "--ignore-scripts"])
            .with_timeout_secs(self.spec.install_timeout_secs);
        let output = ctx.process().run(spec, cancel).map_err(|err| {
            Attempt::Failed(match err {
                ProcessError::Cancelled => InstallError::Cancelled,
                ProcessError::TimedOut { after_secs, .. } => InstallError::PackageManager {
                    name: label.clone(),
                    message: format!("it didn't finish within {after_secs} seconds"),
                    retryable: true,
                },
                other => InstallError::Runtime {
                    message: format!("couldn't run pnpm {}: {other}", pnpm.version),
                    retryable: true,
                },
            })
        })?;
        if output.success() {
            return Ok(staged);
        }
        Err(match classify_failure(&output) {
            PnpmFailure::Engine(detail) => Attempt::Engine(detail),
            PnpmFailure::Other { message, retryable } => {
                Attempt::Failed(InstallError::PackageManager {
                    name: label,
                    message,
                    retryable,
                })
            }
        })
    }

    fn unsupported_node(&self, version: &str, node: &ResolvedTool, detail: String) -> InstallError {
        InstallError::UnsupportedNode {
            name: self.spec.name.clone(),
            version: version.to_owned(),
            node_version: node.version.clone(),
            detail,
        }
    }

    fn entry<'a>(&self, snapshot: &'a RegistrySnapshot) -> Result<&'a RegistryAgent, InstallError> {
        snapshot
            .registry
            .agent(&self.spec.registry_id)
            .ok_or_else(|| InstallError::NotInRegistry {
                id: self.spec.registry_id.clone(),
            })
    }

    fn invalid(&self, reason: String) -> InstallError {
        InstallError::InvalidEntry {
            name: self.spec.name.clone(),
            reason,
        }
    }

    /// The entry's npm package, at the entry's version.
    fn package(&self, agent: &RegistryAgent) -> Result<Package, InstallError> {
        let target = agent
            .distribution
            .npx
            .as_ref()
            .ok_or_else(|| self.invalid("it isn't distributed as an npm package".to_owned()))?;
        let (name, version) = target.npm_name_and_version();
        if !is_npm_name(name) {
            return Err(self.invalid(format!("`{name}` isn't an npm package name")));
        }
        let version = version.unwrap_or(&agent.version);
        if version != agent.version {
            return Err(self.invalid(format!(
                "its npm package is at {version}, but the entry is for {}",
                agent.version
            )));
        }
        Ok(Package {
            name: name.to_owned(),
            version: version.to_owned(),
        })
    }

    /// What the first-launch prompt shows: the package, and what Bruk's copies of Node.js and
    /// pnpm add when the user's own can't be used.
    fn preview(
        &self,
        ctx: &ModuleContext,
        snapshot: &RegistrySnapshot,
    ) -> Result<DownloadPreview, InstallError> {
        let agent = self.entry(snapshot)?;
        let package = self.package(agent)?;
        let mut preview = DownloadPreview::new(
            &package.name,
            &package.version,
            format!(
                "https://www.npmjs.com/package/{}/v/{}",
                package.name, package.version
            ),
        );
        let cancel = CancelToken::new();
        let mut bytes = self.spec.estimated_download_bytes;
        if self.toolchain.node(ctx, None, &cancel).selected.is_none() {
            bytes = Some(bytes.unwrap_or(0) + NODE_DOWNLOAD_ESTIMATE_BYTES);
        }
        if self.toolchain.pnpm(ctx, &cancel).selected.is_none() {
            bytes = Some(bytes.unwrap_or(0) + PNPM_DOWNLOAD_ESTIMATE_BYTES);
        }
        if let Some(bytes) = bytes {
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

/// How one `pnpm install` went wrong.
enum Attempt {
    /// A package's `engines` refused the Node.js version, so another one might do.
    Engine(String),
    Failed(InstallError),
}

fn failed(err: ModuleError) -> Attempt {
    Attempt::Failed(err.into())
}

/// Whether `name` is an npm package name Bruk will write into a `package.json`: lowercase,
/// optionally scoped (`@agentclientprotocol/codex-acp`).
fn is_npm_name(name: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '_'])
            && part.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_' | '~')
            })
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, name)| part(scope) && part(name)),
        None => part(name),
    }
}

/// `"@agentclientprotocol/codex-acp@2.12.1"` → `"@agentclientprotocol/codex-acp"`.
fn npm_name(spec: &str) -> &str {
    match spec.get(1..).and_then(|rest| rest.rfind('@')) {
        Some(at) => &spec[..at + 1],
        None => spec,
    }
}

fn npm_safe(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// The package's entry point, relative to the install folder
/// (`node_modules/@agentclientprotocol/codex-acp/dist/index.js`): its `bin` (the one named
/// after the package, or its only one), or else its `main`.
fn entry_point(root: &Path, package: &str) -> Option<String> {
    let dir = Path::new("node_modules").join(package);
    let manifest: Value =
        serde_json::from_slice(&fs::read(root.join(&dir).join("package.json")).ok()?).ok()?;
    let unscoped = package.rsplit('/').next().unwrap_or(package);
    let relative = match &manifest["bin"] {
        Value::String(bin) => Some(bin.as_str()),
        Value::Object(bins) => bins
            .get(unscoped)
            .or_else(|| (bins.len() == 1).then(|| bins.values().next()).flatten())
            .and_then(Value::as_str),
        _ => None,
    }
    .or_else(|| manifest["main"].as_str())?;
    let command = dir.join(command_path(relative)?);
    let root = fs::canonicalize(root).ok()?;
    let script = fs::canonicalize(root.join(&command)).ok()?;
    (script.starts_with(&root) && script.is_file()).then(|| command.to_string_lossy().into_owned())
}

/// The version of `package` that `from` gets, found the way Node.js finds it: in the
/// `node_modules` folders above `from`'s real folder, which for pnpm are its siblings in
/// `node_modules/.pnpm`. Never looks outside `root`.
pub fn package_version(root: &Path, from: &str, package: &str) -> Option<String> {
    let root = fs::canonicalize(root).ok()?;
    let start = fs::canonicalize(root.join("node_modules").join(from)).ok()?;
    if !start.starts_with(&root) {
        return None;
    }
    for folder in start.ancestors() {
        if !folder.starts_with(&root) {
            break;
        }
        if folder
            .file_name()
            .is_some_and(|name| name == "node_modules")
        {
            continue;
        }
        let manifest = folder
            .join("node_modules")
            .join(package)
            .join("package.json");
        if let Ok(bytes) = fs::read(&manifest) {
            let manifest: Value = serde_json::from_slice(&bytes).ok()?;
            return manifest["version"].as_str().map(str::to_owned);
        }
    }
    None
}

/// The integrity hash pnpm's lockfile records for `package@version`.
fn locked_integrity(root: &Path, package: &str, version: &str) -> Option<String> {
    let lockfile = fs::read_to_string(root.join("pnpm-lock.yaml")).ok()?;
    let keys = [
        format!("'{package}@{version}':"),
        format!("{package}@{version}:"),
    ];
    let mut lines = lockfile.lines();
    while let Some(line) = lines.next() {
        if keys.iter().any(|key| line.trim() == key) {
            return lines.take(4).find_map(|line| {
                let (_, rest) = line.split_once("integrity:")?;
                let integrity = rest.trim().trim_end_matches(['}', ',']).trim();
                (!integrity.is_empty()).then(|| integrity.to_owned())
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_are_checked_before_they_reach_package_json() {
        for good in [
            "@agentclientprotocol/codex-acp",
            "droid",
            "a.b-c_d",
            "@s/n~x",
        ] {
            assert!(is_npm_name(good), "{good}");
        }
        for bad in [
            "", "@scope", "@/x", "Upper", "../x", "a b", "@s/n/m", ".hidden", "x\"y",
        ] {
            assert!(!is_npm_name(bad), "{bad}");
        }
        assert_eq!(
            npm_name("@agentclientprotocol/codex-acp@2.12.1"),
            "@agentclientprotocol/codex-acp"
        );
        assert_eq!(npm_name("droid@1.0.0"), "droid");
        assert_eq!(npm_safe("codex-acp"), "codex-acp");
        assert_eq!(npm_safe("Odd/Id"), "odd-id");
    }

    #[test]
    fn the_lockfile_names_the_installed_integrity() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\n\npackages:\n\n  '@agentclientprotocol/codex-acp@2.12.1':\n    resolution: {integrity: sha512-4RGV==}\n    hasBin: true\n\n  zod@4.6.7:\n    resolution: {integrity: sha512-zod==}\n",
        )
        .unwrap();
        assert_eq!(
            locked_integrity(dir.path(), "@agentclientprotocol/codex-acp", "2.12.1").as_deref(),
            Some("sha512-4RGV==")
        );
        assert_eq!(
            locked_integrity(dir.path(), "zod", "4.6.7").as_deref(),
            Some("sha512-zod==")
        );
        assert_eq!(locked_integrity(dir.path(), "zod", "1.0.0"), None);
    }
}

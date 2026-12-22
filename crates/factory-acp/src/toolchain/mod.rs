//! Node.js and pnpm, for the agents the ACP Registry distributes only as npm packages (Codex's
//! `codex-acp`).
//!
//! [`Toolchain`] finds the user's own copies and, when they aren't suitable or the user prefers
//! Bruk's, downloads private ones into the module's data folder:
//!
//! - **Node.js** runs the agent. The user's is looked for on the login shell's `PATH` (an app
//!   started from Finder doesn't have it) and in the folders Homebrew, nvm, fnm, Volta, asdf,
//!   mise and the rest use. Each candidate is run from Bruk's folder, so a repository's
//!   `.nvmrc` doesn't change which version a shim picks, and asked for the real binary behind it,
//!   which Bruk then runs directly. It has to be Node.js [`NODE_MIN_MAJOR`] or later. Bruk's
//!   copy is the latest LTS release from nodejs.org, checked against the release's
//!   `SHASUMS256.txt`.
//! - **pnpm** installs the agent. It has to be pnpm [`PNPM_MAJOR`], which is a native binary
//!   and doesn't need Node.js. Corepack's shims and other major versions are passed over, and a
//!   global install's `cmd-shim` script is followed to the binary it runs. Bruk's copy is the
//!   `@pnpm/exe.<platform>` package of the newest pnpm 12 that's at least a day old, checked
//!   against the npm registry's integrity hash.
//!
//! Every pnpm Bruk runs, its own or the user's, gets the same settings: a `PNPM_CONFIG_HOME` in
//! the module's cache folder, no `pnpm_config_*` or `npm_config_*` variables, and a
//! `pnpm-workspace.yaml` in the install folder with Bruk's own store, no `minimumReleaseAge`, and
//! the Node.js version with `engineStrict` (see [`Toolchain::workspace_settings`]).
//!
//! The module's data folder holds Bruk's copies, each in a [`VersionStore`] of its own:
//!
//! ```text
//! <data>/runtimes/
//! ├── choices.json        "Use mine" or "Use Bruk's copy", for each
//! ├── node/versions/<v>/  Bruk's Node.js
//! └── pnpm/versions/<v>/  Bruk's pnpm
//! ```
//!
//! The module needs [`Capability::Process`] with the login shell's `PATH`, [`Capability::Storage`]
//! and [`Capability::network`] for [`NODE_DIST_HOST`] and [`NPM_REGISTRY_HOST`].
//!
//! [`Capability::Process`]: factory_module_api::Capability::Process
//! [`Capability::Storage`]: factory_module_api::Capability::Storage
//! [`Capability::network`]: factory_module_api::Capability::network

mod detect;
mod node;
mod pnpm;
mod version;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, ProgressReport, ProgressSink,
    services::ProcessSpec,
    settings::{InfoRow, Notice, NoticeTone, SettingAction, SettingActionOutcome, SettingsItem},
};
use serde::{Deserialize, Serialize};

pub use detect::{Detection, FoundTool, PassedOver, SearchConfig};
pub use node::{NODE_DIST_HOST, NODE_INDEX_URL};
pub use pnpm::{NPM_REGISTRY_HOST, PNPM_CACHE_DIR};
pub(crate) use pnpm::{PnpmFailure, classify_failure};
pub(crate) use version::Version;

use crate::{
    fsutil::{io_error, lock, lock_cancellable, unix_now, write_atomically},
    install::{InstallError, NodeCheck, VersionLease, VersionStore},
};

/// The oldest Node.js major version Bruk runs agents on: the oldest LTS line still supported.
pub const NODE_MIN_MAJOR: u64 = 22;

/// The pnpm major version Bruk installs agents with.
pub const PNPM_MAJOR: u64 = 12;

/// The folder in the module's data folder for Bruk's copies and the choices.
pub const RUNTIMES_DIR: &str = "runtimes";

/// The file in [`RUNTIMES_DIR`] recording "Use mine" or "Use Bruk's copy" for each.
pub const CHOICES_FILE: &str = "choices.json";

/// The settings page's buttons, for [`Toolchain::invoke_setting_action`].
pub const NODE_USE_MINE_ACTION: &str = "toolchain_node_use_mine";
pub const NODE_USE_BRUKS_ACTION: &str = "toolchain_node_use_bruks";
pub const PNPM_USE_MINE_ACTION: &str = "toolchain_pnpm_use_mine";
pub const PNPM_USE_BRUKS_ACTION: &str = "toolchain_pnpm_use_bruks";
pub const REDETECT_ACTION: &str = "toolchain_redetect";

const LOG_TARGET: &str = "toolchain";

/// Node.js or pnpm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Node,
    Pnpm,
}

impl Tool {
    /// For people: `"Node.js"`, `"pnpm"`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Node => "Node.js",
            Self::Pnpm => "pnpm",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Pnpm => "pnpm",
        }
    }

    fn folder(self) -> PathBuf {
        Path::new(RUNTIMES_DIR).join(self.id())
    }
}

/// Which copy the user wants Bruk to use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// The user's own when it's suitable, Bruk's copy otherwise.
    #[default]
    Mine,
    /// Always Bruk's copy.
    Bruks,
}

/// Whose copy runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOrigin {
    User,
    Bruk,
}

/// "Use mine" or "Use Bruk's copy", for each.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Choices {
    #[serde(default)]
    pub node: ToolChoice,
    #[serde(default)]
    pub pnpm: ToolChoice,
}

impl Choices {
    pub fn get(&self, tool: Tool) -> ToolChoice {
        match tool {
            Tool::Node => self.node,
            Tool::Pnpm => self.pnpm,
        }
    }

    fn set(&mut self, tool: Tool, choice: ToolChoice) {
        match tool {
            Tool::Node => self.node = choice,
            Tool::Pnpm => self.pnpm = choice,
        }
    }
}

/// A Node.js or pnpm to run, the user's or Bruk's.
#[derive(Debug)]
#[non_exhaustive]
pub struct ResolvedTool {
    pub tool: Tool,
    pub version: String,
    /// The binary, run directly.
    pub program: PathBuf,
    pub origin: ToolOrigin,
    /// Keeps Bruk's copy from being pruned while it runs; `None` for the user's own.
    pub lease: Option<VersionLease>,
}

impl ResolvedTool {
    /// `"22.11.0 (yours)"`, `"26.13.1 (Bruk's copy)"`.
    pub fn describe(&self) -> String {
        match self.origin {
            ToolOrigin::User => format!("{} (yours)", self.version),
            ToolOrigin::Bruk => format!("{} (Bruk's copy)", self.version),
        }
    }
}

/// Which copy of a tool is used, from [`Toolchain::node`] or [`Toolchain::pnpm`].
#[derive(Debug)]
#[non_exhaustive]
pub struct ToolSelection {
    pub tool: Tool,
    pub choice: ToolChoice,
    /// The copy to run: the user's, or Bruk's. `None` when it has to be Bruk's copy and that
    /// isn't downloaded yet ([`Toolchain::ensure_node`] and [`Toolchain::ensure_pnpm`] get it).
    pub selected: Option<ResolvedTool>,
    /// Why it isn't the user's own, though they'd like it to be.
    pub note: Option<String>,
}

/// Finds and provides Node.js and pnpm for a module's npm agents. See the [module docs](self).
///
/// Meant to live as long as the module and to be shared (in an `Arc`) by everything that uses
/// it. It looks for the user's copies once, the first time it's asked, and again on
/// [`Toolchain::redetect`] or when the copy it found has gone.
#[derive(Debug)]
pub struct Toolchain {
    search: SearchConfig,
    node_store: VersionStore,
    pnpm_store: VersionStore,
    detection: Mutex<Option<Detection>>,
    choices: Mutex<()>,
    provisioning: Mutex<()>,
}

impl Default for Toolchain {
    fn default() -> Self {
        Self::new()
    }
}

impl Toolchain {
    /// Looks in the usual folders under Bruk's `HOME` ([`SearchConfig::from_environment`]).
    pub fn new() -> Self {
        Self::with_search(SearchConfig::from_environment())
    }

    pub fn with_search(search: SearchConfig) -> Self {
        Self {
            search,
            node_store: VersionStore::in_folder(Tool::Node.folder()),
            pnpm_store: VersionStore::in_folder(Tool::Pnpm.folder()),
            detection: Mutex::default(),
            choices: Mutex::default(),
            provisioning: Mutex::default(),
        }
    }

    pub fn search(&self) -> &SearchConfig {
        &self.search
    }

    /// Bruk's copies of `tool`.
    pub fn store(&self, tool: Tool) -> &VersionStore {
        match tool {
            Tool::Node => &self.node_store,
            Tool::Pnpm => &self.pnpm_store,
        }
    }

    /// The user's own Node.js and pnpm, looking for them the first time.
    pub fn detect(&self, ctx: &ModuleContext, cancel: &CancelToken) -> Detection {
        if let Some(detection) = lock(&self.detection).clone() {
            return detection;
        }
        self.redetect(ctx, cancel)
    }

    /// Looks for the user's Node.js and pnpm again.
    pub fn redetect(&self, ctx: &ModuleContext, cancel: &CancelToken) -> Detection {
        let detection = detect::detect(ctx, &self.search, cancel);
        if !cancel.is_cancelled() {
            *lock(&self.detection) = Some(detection.clone());
        }
        detection
    }

    /// [`Toolchain::detect`], looking again if a copy it found has gone (uninstalled, or
    /// upgraded into another folder) or the link it was found through points elsewhere now
    /// (Homebrew relinked it to another build, leaving the old one).
    fn current_detection(&self, ctx: &ModuleContext, cancel: &CancelToken) -> Detection {
        let detection = self.detect(ctx, cancel);
        let gone = [&detection.node, &detection.pnpm]
            .into_iter()
            .flatten()
            .any(|found| !found.program.is_file() || found.relinked());
        if gone {
            self.redetect(ctx, cancel)
        } else {
            detection
        }
    }

    /// What the user chose for each. Both are [`ToolChoice::Mine`] until they choose.
    pub fn choices(&self, ctx: &ModuleContext) -> Choices {
        let Ok(path) = self.choices_path(ctx) else {
            return Choices::default();
        };
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                ctx.log().warn(
                    LOG_TARGET,
                    &format!("ignoring the unreadable {CHOICES_FILE}: {err}"),
                );
                Choices::default()
            }),
            Err(_) => Choices::default(),
        }
    }

    /// Records "Use mine" or "Use Bruk's copy" for `tool`.
    pub fn set_choice(
        &self,
        ctx: &ModuleContext,
        tool: Tool,
        choice: ToolChoice,
    ) -> Result<Choices, ModuleError> {
        let _guard = lock(&self.choices);
        let mut choices = self.choices(ctx);
        choices.set(tool, choice);
        let path = self.choices_path(ctx)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let bytes = serde_json::to_vec_pretty(&choices)
            .map_err(|err| ModuleError::other(format!("couldn't record the choice: {err}")))?;
        write_atomically(&path, &bytes).map_err(io_error)?;
        ctx.log().info(
            LOG_TARGET,
            &format!("toolchain.choice tool={} choice={choice:?}", tool.name()),
        );
        Ok(choices)
    }

    fn choices_path(&self, ctx: &ModuleContext) -> Result<PathBuf, ModuleError> {
        Ok(ctx
            .storage()
            .data_dir()?
            .join(RUNTIMES_DIR)
            .join(CHOICES_FILE))
    }

    /// The Node.js that runs (or would run) an agent version installed with `check`, without
    /// downloading anything: the user's when they chose it and it's suitable, Bruk's copy
    /// otherwise. A version whose `engines` refused the user's Node.js runs on Bruk's copy until
    /// the next version is installed; one that was only installed with Bruk's copy (because the
    /// user had none, or chose Bruk's) moves to the user's when they choose it.
    pub fn node(
        &self,
        ctx: &ModuleContext,
        check: Option<&NodeCheck>,
        cancel: &CancelToken,
    ) -> ToolSelection {
        let choice = self.choices(ctx).node;
        let mut note = None;
        if choice == ToolChoice::Mine {
            match check.and_then(|check| {
                check
                    .refused_version
                    .as_deref()
                    .map(|version| (version, check))
            }) {
                Some((version, check)) => {
                    let reason = check.refused_reason.as_deref().unwrap_or("its engines");
                    note = Some(format!(
                        "The installed version doesn't accept your Node.js {version} ({reason}), so it runs on Bruk's copy until the next update."
                    ));
                }
                None => {
                    let detection = self.current_detection(ctx, cancel);
                    if let Some(found) = detection.node {
                        return ToolSelection {
                            tool: Tool::Node,
                            choice,
                            selected: Some(users(found)),
                            note: None,
                        };
                    }
                    note = Some(not_found(Tool::Node, &detection));
                }
            }
        }
        ToolSelection {
            tool: Tool::Node,
            choice,
            selected: self.bruks_copy(ctx, Tool::Node),
            note,
        }
    }

    /// The pnpm the next install runs, without downloading anything.
    pub fn pnpm(&self, ctx: &ModuleContext, cancel: &CancelToken) -> ToolSelection {
        let choice = self.choices(ctx).pnpm;
        let mut note = None;
        if choice == ToolChoice::Mine {
            let detection = self.current_detection(ctx, cancel);
            if let Some(found) = detection.pnpm {
                return ToolSelection {
                    tool: Tool::Pnpm,
                    choice,
                    selected: Some(users(found)),
                    note: None,
                };
            }
            note = Some(not_found(Tool::Pnpm, &detection));
        }
        ToolSelection {
            tool: Tool::Pnpm,
            choice,
            selected: self.bruks_copy(ctx, Tool::Pnpm),
            note,
        }
    }

    /// [`Toolchain::node`], downloading or updating Bruk's copy when that's the one to use.
    pub fn ensure_node(
        &self,
        ctx: &ModuleContext,
        check: Option<&NodeCheck>,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<ResolvedTool, InstallError> {
        match self.node(ctx, check, cancel).selected {
            Some(node) if node.origin == ToolOrigin::User => Ok(node),
            _ => self.ensure_bruks(ctx, Tool::Node, progress, cancel),
        }
    }

    /// [`Toolchain::pnpm`], downloading or updating Bruk's copy when that's the one to use.
    pub fn ensure_pnpm(
        &self,
        ctx: &ModuleContext,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<ResolvedTool, InstallError> {
        match self.pnpm(ctx, cancel).selected {
            Some(pnpm) if pnpm.origin == ToolOrigin::User => Ok(pnpm),
            _ => self.ensure_bruks(ctx, Tool::Pnpm, progress, cancel),
        }
    }

    /// Bruk's copy of `tool`, updated to the latest release (the latest Node.js LTS, the newest
    /// pnpm 12 a day old) when there's a newer one. Offline, the copy Bruk has does.
    pub fn ensure_bruks(
        &self,
        ctx: &ModuleContext,
        tool: Tool,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<ResolvedTool, InstallError> {
        let _provisioning = lock_cancellable(&self.provisioning, cancel)?;
        let name = tool.name();
        progress.report(ProgressReport::indeterminate(format!(
            "Checking for the latest {name}"
        )));
        let store = self.store(tool);
        let latest = match tool {
            Tool::Node => node::latest_lts(ctx, cancel).map(|release| {
                let version = release.version.clone();
                (version, Release::Node(release))
            }),
            Tool::Pnpm => pnpm::latest_pnpm(ctx, unix_now(), cancel).map(|release| {
                let version = release.version.clone();
                (version, Release::Pnpm(release))
            }),
        };
        match latest {
            Ok((version, release)) => {
                if store.load(ctx)?.is_installed(&version) {
                    store.activate(ctx, &version)?;
                } else {
                    match release {
                        Release::Node(release) => {
                            node::install(ctx, store, &release, progress, cancel)?
                        }
                        Release::Pnpm(release) => {
                            pnpm::install(ctx, store, &release, progress, cancel)?
                        }
                    }
                }
            }
            Err(InstallError::Cancelled) => return Err(InstallError::Cancelled),
            Err(err) if self.bruks_copy(ctx, tool).is_some() => ctx.log().warn(
                LOG_TARGET,
                &format!("couldn't check for a newer {name}, so Bruk's copy stays as it is: {err}"),
            ),
            Err(err) => return Err(err),
        }
        self.bruks_copy(ctx, tool)
            .ok_or_else(|| InstallError::Runtime {
                message: format!("Bruk's copy of {name} is missing"),
                retryable: true,
            })
    }

    /// Bruk's current copy of `tool`, if it has one.
    fn bruks_copy(&self, ctx: &ModuleContext, tool: Tool) -> Option<ResolvedTool> {
        let (installed, dir, lease) = self.store(tool).lease_current(ctx).ok().flatten()?;
        let program = dir.join(&installed.command);
        program.is_file().then(|| ResolvedTool {
            tool,
            version: installed.version,
            program,
            origin: ToolOrigin::Bruk,
            lease: Some(lease),
        })
    }

    /// Runs `pnpm` in `dir` with the environment Bruk gives every pnpm: its own
    /// `PNPM_CONFIG_HOME` in the module's cache folder, so the user's global `config.yaml` and
    /// `auth.ini` aren't read, and no `pnpm_config_*` or `npm_config_*` variables. `~/.npmrc`
    /// still applies, so private registries and proxies keep working. Add the arguments
    /// (`--ignore-scripts` for installs).
    pub fn pnpm_command(
        &self,
        ctx: &ModuleContext,
        pnpm: &ResolvedTool,
        dir: &Path,
    ) -> Result<ProcessSpec, ModuleError> {
        pnpm::pnpm_command(ctx, &pnpm.program, dir)
    }

    /// The `pnpm-workspace.yaml` for an install folder:
    ///
    /// - `pmOnFail: ignore`, so pnpm doesn't switch itself to another version;
    /// - `storeDir`: Bruk's own store, in the module's cache folder;
    /// - `minimumReleaseAge: 0`, so a release installs as soon as it's out, transitive
    ///   dependencies included (left out, pnpm 12 applies a day of its own);
    /// - `nodeVersion` with `engineStrict: true`, so the install fails when a package's
    ///   `engines` don't accept the Node.js that will run it.
    pub fn workspace_settings(
        &self,
        ctx: &ModuleContext,
        node_version: &str,
    ) -> Result<String, ModuleError> {
        pnpm::workspace_settings(ctx, node_version)
    }

    /// Rows for the agent's settings page: the Node.js and pnpm in use, with their versions and
    /// paths and why Bruk's copy is used when the user's isn't, **Use mine** or **Use Bruk's
    /// copy** for each, and **Re-detect**. `check` is the installed version's, if any.
    pub fn settings_items(
        &self,
        ctx: &ModuleContext,
        check: Option<&NodeCheck>,
    ) -> Vec<SettingsItem> {
        let cancel = CancelToken::new();
        let mut items = Vec::new();
        for selection in [self.node(ctx, check, &cancel), self.pnpm(ctx, &cancel)] {
            let tool = selection.tool;
            let id = tool.id();
            let name = tool.name();
            match &selection.selected {
                Some(found) => {
                    items.push(
                        InfoRow::new(format!("toolchain_{id}"), name, found.describe()).into(),
                    );
                    items.push(
                        InfoRow::new(
                            format!("toolchain_{id}_path"),
                            format!("{name} path"),
                            found.program.display().to_string(),
                        )
                        .with_monospace(true)
                        .into(),
                    );
                }
                None => items.push(
                    InfoRow::new(
                        format!("toolchain_{id}"),
                        name,
                        "Bruk's copy, downloaded with the next install",
                    )
                    .into(),
                ),
            }
            if let Some(note) = selection.note {
                items.push(
                    Notice::new(
                        format!("toolchain_{id}_note"),
                        NoticeTone::Info,
                        format!("Using Bruk's copy of {name}"),
                        note,
                    )
                    .into(),
                );
            }
            let action = match (tool, selection.choice) {
                (Tool::Node, ToolChoice::Mine) => {
                    SettingAction::new(NODE_USE_BRUKS_ACTION, "Use Bruk's copy")
                        .with_description(format!("Always run on Bruk's own {name}"))
                }
                (Tool::Node, ToolChoice::Bruks) => {
                    SettingAction::new(NODE_USE_MINE_ACTION, "Use mine").with_description(format!(
                        "Run on your {name} when it's {NODE_MIN_MAJOR} or later"
                    ))
                }
                (Tool::Pnpm, ToolChoice::Mine) => {
                    SettingAction::new(PNPM_USE_BRUKS_ACTION, "Use Bruk's copy")
                        .with_description(format!("Always install with Bruk's own {name}"))
                }
                (Tool::Pnpm, ToolChoice::Bruks) => {
                    SettingAction::new(PNPM_USE_MINE_ACTION, "Use mine").with_description(format!(
                        "Install with your {name} when it's {name} {PNPM_MAJOR}"
                    ))
                }
            };
            items.push(action.into());
        }
        items.push(
            SettingAction::new(REDETECT_ACTION, "Re-detect")
                .with_description("Look for your Node.js and pnpm again")
                .into(),
        );
        items
    }

    /// Runs one of [`Toolchain::settings_items`]' buttons. `None` when `action_id` isn't one
    /// of them, so the module can handle its own.
    pub fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
    ) -> Option<Result<SettingActionOutcome, ModuleError>> {
        let (tool, choice) = match action_id {
            NODE_USE_MINE_ACTION => (Tool::Node, ToolChoice::Mine),
            NODE_USE_BRUKS_ACTION => (Tool::Node, ToolChoice::Bruks),
            PNPM_USE_MINE_ACTION => (Tool::Pnpm, ToolChoice::Mine),
            PNPM_USE_BRUKS_ACTION => (Tool::Pnpm, ToolChoice::Bruks),
            REDETECT_ACTION => {
                self.redetect(ctx, &CancelToken::new());
                return Some(Ok(SettingActionOutcome::RefreshSchema));
            }
            _ => return None,
        };
        Some(self.set_choice(ctx, tool, choice).map(|_| {
            if choice == ToolChoice::Mine {
                self.redetect(ctx, &CancelToken::new());
            }
            SettingActionOutcome::RefreshSchema
        }))
    }
}

enum Release {
    Node(node::NodeRelease),
    Pnpm(pnpm::PnpmRelease),
}

fn users(found: FoundTool) -> ResolvedTool {
    ResolvedTool {
        tool: found.tool,
        version: found.version,
        program: found.program,
        origin: ToolOrigin::User,
        lease: None,
    }
}

/// Why the user's own copy of `tool` isn't used, when none was suitable.
fn not_found(tool: Tool, detection: &Detection) -> String {
    let wanted = match tool {
        Tool::Node => format!("Node.js {NODE_MIN_MAJOR} or later"),
        Tool::Pnpm => format!("pnpm {PNPM_MAJOR}"),
    };
    let mut note = format!("Bruk didn't find {wanted} of yours, so it uses its own copy.");
    for passed in detection.passed_over(tool) {
        note.push(' ');
        note.push_str(&passed.describe());
        note.push('.');
    }
    note
}

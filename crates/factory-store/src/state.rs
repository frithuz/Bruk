//! The app state, by domain. Each domain's state is in a signal of its own, so a change to one
//! draws again only what reads that domain. [`AppState`] holds every domain's state at once: what
//! Bruk builds as it opens a Bruk folder or switches Demo Mode, and installs in the signals.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use factory_config::{
    AppPreferences, BrukHome, HomeEnvironment,
    profile::{Launch, Profile},
};
use factory_runner_api::Runner;
use factory_secrets::{MemoryStore, SecretStore, profile_secret_store};
use factory_storage::ProjectDatabase;
use factory_types::{CommandPath, Project, ProjectId};
use factory_workflows::FactoryState;
use nsh_core::prelude::*;

use crate::chats::{Chats, chats};
use crate::dashboard::{Dashboard, dashboard};
use crate::host::{check_agents_async, start_module_host};
use crate::inbox::{Inbox, inbox};
use crate::machines::{MachinesPage, machines_page};
use crate::preferences::appearance::apply_appearance_settings;
use crate::preferences::{PreferencesWindow, preferences_window};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::projects::{ProjectForms, project_forms};
use crate::runs::hold::{HeldRuns, held_runs};
use crate::runs::overview::{RunsOverview, runs_overview};
use crate::runs::sweep_old_run_folders_async;
use crate::runs::view::{RunViews, run_views};
use crate::secrets::keychain::sweep_secret_tombstones_async;
use crate::secrets::{Secrets, secrets};
use crate::shell::{Shell, shell};
use crate::updater::maybe_check_for_updates_on_launch;
use crate::work_queue::{Queues, queues};
use crate::workflow_editor::{WorkflowEditors, workflow_editors};
use crate::workflows_overview::{Workflows, workflows};
use crate::workspace::{Workspace, workspace};

/// The `PATH` helper CLIs Bruk runs itself (`gh`, `git`) are looked up on.
#[derive(Debug, Clone, Default)]
pub enum PathLookup {
    /// Search the current process's `PATH` environment variable (production default).
    #[default]
    SystemPath,
    /// Search only this explicit `PATH` value (used by isolated tests).
    ExplicitPath(OsString),
}

impl PathLookup {
    pub(crate) fn resolve_path_env(&self) -> Option<OsString> {
        match self {
            Self::SystemPath => std::env::var_os("PATH"),
            Self::ExplicitPath(path) => Some(path.clone()),
        }
    }

    /// Where the `PATH` of a project's shell steps and agents comes from (BRUK-225): the login
    /// shell's when the project inherits the host's (`inherit_host_path`), else Bruk's own.
    /// Isolated tests don't ask the user's login shell: their own `PATH` stands in for its answer,
    /// ahead of Bruk's, as a login shell's comes ahead of the system's folders.
    pub(crate) fn command_path(&self, inherit_host_path: bool) -> CommandPath {
        if !inherit_host_path {
            return CommandPath::Bruk;
        }
        match self {
            Self::SystemPath => CommandPath::LoginShell,
            Self::ExplicitPath(path) => {
                let own = std::env::var_os("PATH").unwrap_or_default();
                CommandPath::Given(Ok(std::env::split_paths(path)
                    .chain(std::env::split_paths(&own))
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()))
            }
        }
    }
}

/// What every domain reads: the projects, the database and the Bruk folder, the preferences,
/// whether Demo Mode is on, and the selected project.
#[derive(Clone, Default)]
pub(crate) struct Core {
    pub(crate) pause: crate::pause::ProfilePause,
    pub(crate) deleted_runs: BTreeSet<(ProjectId, u32)>,
    /// Only active projects are eligible for selection, watches and new work.
    pub(crate) factory: FactoryState,
    pub(crate) archived_projects: BTreeMap<ProjectId, Project>,
    pub(crate) db: Option<Arc<Mutex<ProjectDatabase>>>,
    pub(crate) db_path_display: String,
    pub(crate) home: Option<BrukHome>,
    pub(crate) demo_mode: bool,
    pub(crate) using_sample_projects: bool,
    pub(crate) saved_real_preferences: Option<AppPreferences>,
    pub(crate) path_lookup: PathLookup,
    pub(crate) selected_project: Option<ProjectId>,
    pub(crate) preferences: AppPreferences,
    /// The agents a session or turn found signed out (BRUK-117) that no check has answered for
    /// since: their last check says signed out, but only chats and new runs count it yet. Runs
    /// already going count it once a check confirms it (BRUK-125).
    pub(crate) unchecked_sign_outs: BTreeSet<String>,
}

/// The signal that holds [`Core`]: what reads it draws again when it changes, and only then.
pub(crate) fn core() -> Signal<Core> {
    global::<Core>()
}

/// Every domain's state at once: what Bruk builds as it opens a Bruk folder or switches Demo
/// Mode, and installs in the domains' signals ([`install_state`]).
pub(crate) struct AppState {
    pub(crate) core: Core,
    pub(crate) shell: Shell,
    pub(crate) forms: ProjectForms,
    pub(crate) workspace: Workspace,
    pub(crate) runs_overview: RunsOverview,
    pub(crate) run_views: RunViews,
    pub(crate) chats: Chats,
    pub(crate) queues: Queues,
    pub(crate) dashboard: Dashboard,
    pub(crate) inbox: Inbox,
    pub(crate) machines: MachinesPage,
    pub(crate) prefs_window: PreferencesWindow,
    pub(crate) settings: ProjectSettingsState,
    pub(crate) workflows: Workflows,
    pub(crate) editors: WorkflowEditors,
    pub(crate) secrets: Secrets,
    pub(crate) held: HeldRuns,
}

impl AppState {
    /// Every domain's state, borrowed to change together.
    pub(crate) fn as_mut(&mut self) -> AppStateMut<'_> {
        AppStateMut {
            core: &mut self.core,
            shell: &mut self.shell,
            forms: &mut self.forms,
            workspace: &mut self.workspace,
            runs_overview: &mut self.runs_overview,
            run_views: &mut self.run_views,
            chats: &mut self.chats,
            queues: &mut self.queues,
            dashboard: &mut self.dashboard,
            inbox: &mut self.inbox,
            machines: &mut self.machines,
            prefs_window: &mut self.prefs_window,
            settings: &mut self.settings,
            workflows: &mut self.workflows,
            editors: &mut self.editors,
            secrets: &mut self.secrets,
            held: &mut self.held,
        }
    }
}

/// How this Bruk opened its folder. Keep the lease even while reset detaches the old database.
#[derive(Debug, Clone)]
pub(crate) enum OpenedFrom {
    Desktop(Launch),
    /// A specific database outside desktop startup, for tests and tools.
    Database(PathBuf),
}

impl OpenedFrom {
    pub(crate) fn open(self, path_lookup: PathLookup, store: Arc<dyn SecretStore>) -> AppState {
        remember_opening(self.clone());
        match self {
            Self::Desktop(launch) => AppState::from_launch(launch, path_lookup, store),
            Self::Database(path) => AppState::from_database_result_with_path(
                ProjectDatabase::open(&path).map(|mut db| {
                    db.enable_in_memory_audit_store();
                    db
                }),
                Some(BrukHome::with_database_path(path)),
                path_lookup,
                store,
            ),
        }
    }

    pub(crate) fn reopens_after_reset(&self) -> bool {
        match self {
            Self::Desktop(launch) => launch
                .release_environment()
                .is_none_or(|env| env.env_override.is_some()),
            Self::Database(_) => true,
        }
    }

    pub(crate) fn open_after_reset(
        self,
        path_lookup: PathLookup,
        store: Arc<dyn SecretStore>,
    ) -> AppState {
        match self {
            Self::Desktop(launch) => Self::Desktop(launch.after_reset()),
            given => given,
        }
        .open(path_lookup, store)
    }
}

/// The desktop profile, if the surface has an open folder. Injected database files are
/// independent test surfaces and never use a system profile.
pub fn active_profile() -> Option<Profile> {
    try_global::<Opening>()?.with_untracked(|opening| match &opening.0 {
        Some(OpenedFrom::Desktop(launch)) => launch.profile().cloned(),
        _ => None,
    })
}

pub(crate) fn is_isolated() -> bool {
    match opened_from() {
        Some(OpenedFrom::Desktop(launch)) => launch.is_isolated(),
        _ => true,
    }
}

/// Where this Bruk keeps how it was opened.
#[derive(Clone, Default)]
struct Opening(Option<OpenedFrom>);

fn remember_opening(from: OpenedFrom) {
    global::<Opening>().set(Opening(Some(from)));
}

/// How this Bruk was opened, unless the machine has no home folder to open one in.
pub(crate) fn opened_from() -> Option<OpenedFrom> {
    try_global::<Opening>()?.with_untracked(|opening| opening.0.clone())
}

/// Every domain's state borrowed to change together ([`update_app_state`]), for what changes
/// many domains at once: registering or removing a project, Demo Mode, a database that moved.
pub(crate) struct AppStateMut<'a> {
    pub(crate) core: &'a mut Core,
    pub(crate) shell: &'a mut Shell,
    pub(crate) forms: &'a mut ProjectForms,
    pub(crate) workspace: &'a mut Workspace,
    pub(crate) runs_overview: &'a mut RunsOverview,
    pub(crate) run_views: &'a mut RunViews,
    pub(crate) chats: &'a mut Chats,
    pub(crate) queues: &'a mut Queues,
    pub(crate) dashboard: &'a mut Dashboard,
    pub(crate) inbox: &'a mut Inbox,
    pub(crate) machines: &'a mut MachinesPage,
    pub(crate) prefs_window: &'a mut PreferencesWindow,
    pub(crate) settings: &'a mut ProjectSettingsState,
    pub(crate) workflows: &'a mut Workflows,
    pub(crate) editors: &'a mut WorkflowEditors,
    pub(crate) secrets: &'a mut Secrets,
    pub(crate) held: &'a mut HeldRuns,
}

impl AppStateMut<'_> {
    /// Puts `next` in place of every domain's state.
    pub(crate) fn set(&mut self, next: AppState) {
        *self.core = next.core;
        *self.shell = next.shell;
        *self.forms = next.forms;
        *self.workspace = next.workspace;
        *self.runs_overview = next.runs_overview;
        *self.run_views = next.run_views;
        *self.chats = next.chats;
        *self.queues = next.queues;
        *self.dashboard = next.dashboard;
        *self.inbox = next.inbox;
        *self.machines = next.machines;
        *self.prefs_window = next.prefs_window;
        *self.settings = next.settings;
        *self.workflows = next.workflows;
        *self.editors = next.editors;
        *self.secrets = next.secrets;
        *self.held = next.held;
    }
}

/// Takes each signal's value to change in turn, the next one inside the last, and runs `$f` on
/// all of them once every one is taken.
macro_rules! update_each {
    ($f:ident; [$($taken:ident)*]) => {
        $f(&mut AppStateMut { $($taken),* })
    };
    (
        $f:ident; [$($taken:ident)*]
        $name:ident = $signal:expr $(, $rest:ident = $rest_signal:expr)*
    ) => {
        $signal.update(|$name| update_each!($f; [$($taken)* $name] $($rest = $rest_signal),*))
    };
}

/// Changes many domains at once: `f` gets every domain's state, and each is written back once it
/// returns, in one batch, so nothing draws a change half made. Everything that reads any domain
/// draws again, so this is for what changes many of them; a change to one domain updates that
/// domain's signal alone.
pub(crate) fn update_app_state(f: impl FnOnce(&mut AppStateMut<'_>)) {
    batch(|| {
        update_each!(f; []
            core = core(),
            shell = shell(),
            forms = project_forms(),
            workspace = workspace(),
            runs_overview = runs_overview(),
            run_views = run_views(),
            chats = chats(),
            queues = queues(),
            dashboard = dashboard(),
            inbox = inbox(),
            machines = machines_page(),
            prefs_window = preferences_window(),
            settings = project_settings(),
            workflows = workflows(),
            editors = workflow_editors(),
            secrets = secrets(),
            held = held_runs()
        )
    });
}

/// Puts `loaded` in the domains' signals, in one batch.
pub(crate) fn set_app_state(loaded: AppState) {
    // A copied profile awaiting a decision may never start a replacement host.
    crate::host::module_host_slot().stop_artifact_delivery();
    batch(|| {
        core().set(loaded.core);
        shell().set(loaded.shell);
        project_forms().set(loaded.forms);
        workspace().set(loaded.workspace);
        runs_overview().set(loaded.runs_overview);
        run_views().set(loaded.run_views);
        crate::run_page::reset();
        chats().set(loaded.chats);
        queues().set(loaded.queues);
        dashboard().set(loaded.dashboard);
        inbox().set(loaded.inbox);
        machines_page().set(loaded.machines);
        preferences_window().set(loaded.prefs_window);
        project_settings().set(loaded.settings);
        workflows().set(loaded.workflows);
        workflow_editors().set(loaded.editors);
        secrets().set(loaded.secrets);
        held_runs().set(loaded.held);
    });
}

/// Keep the runner with its surface across folder changes. Background work
/// takes a clone on the UI thread before leaving this Bruk's runtime.
pub(crate) fn runner() -> Arc<dyn Runner> {
    global::<Option<Arc<dyn Runner>>>()
        .with_untracked(Clone::clone)
        .expect("store initialized with a workflow runner")
}

fn install_runner(runner: impl Runner + 'static) {
    global::<Option<Arc<dyn Runner>>>().set(Some(Arc::new(runner)));
}

/// Installs an already resolved desktop launch. No path or credential discovery happens
/// before obtaining the ownership proof in `Launch`.
pub fn init_default(launch: Launch, runner: impl Runner + 'static) {
    install_runner(runner);
    let init_span = factory_logging::boot_log::span("boot.store.init_default");
    let store = if launch.is_isolated() {
        isolated_secret_store()
    } else {
        profile_secret_store(
            launch.channel(),
            launch.profile().is_some_and(Profile::is_fresh),
        )
    };
    let lookup = if launch.is_isolated() {
        // Never consult the user's login shell in a desktop fixture.
        PathLookup::ExplicitPath(OsString::new())
    } else {
        PathLookup::SystemPath
    };
    let loaded = OpenedFrom::Desktop(launch).open(lookup, store);
    let appearance = loaded.core.preferences.appearance.clone();
    set_app_state(loaded);
    {
        let span = factory_logging::boot_log::span("boot.store.apply_appearance");
        apply_appearance_settings(&appearance);
        span.finish(format!("mode={:?}", appearance.mode));
    }
    sweep_secret_tombstones_async();
    crate::artifacts::sweep_on_startup();
    crate::tool_output::sweep();
    crate::runs::removal::finish_folders();
    sweep_old_run_folders_async();
    // Bruk's own agents are named before the host has loaded them; the host names the rest.
    crate::agent_pages::remember_builtin_agent_names();
    // The host starts first, so the checks below wait for it rather than finding none.
    start_module_host();
    check_agents_async();
    maybe_check_for_updates_on_launch();
    init_span.finish("");
}

/// Initializes the per-surface store against an explicit SQLite DB path.
pub fn init_with_database_path(path: &Path, runner: impl Runner + 'static) {
    init_with_database_path_and_path_lookup(path, PathLookup::SystemPath, runner);
}

/// Initializes the per-surface store against an explicit SQLite DB path and the `PATH` helper CLIs
/// are looked up on.
/// Uses an isolated in-memory secret store so tests and custom DB paths never touch the OS
/// keychain.
pub fn init_with_database_path_and_path_lookup(
    path: &Path,
    path_lookup: PathLookup,
    runner: impl Runner + 'static,
) {
    install_runner(runner);
    open_from(OpenedFrom::Database(path.to_path_buf()), path_lookup);
}

/// Initializes the per-surface store by resolving the Bruk folder from an explicit environment
/// (first-launch setup runs when no folder is configured there).
pub fn init_with_home_environment(
    environment: HomeEnvironment,
    path_lookup: PathLookup,
    runner: impl Runner + 'static,
) {
    install_runner(runner);
    match Launch::isolated_release(environment) {
        Ok(launch) => open_from(OpenedFrom::Desktop(launch), path_lookup),
        Err(err) => panic!("Could not open isolated Bruk test folder: {err}"),
    }
}

/// Opens the Bruk folder `from` finds, with its secrets off the OS keychain.
fn open_from(from: OpenedFrom, path_lookup: PathLookup) {
    install_state(from.open(path_lookup, isolated_secret_store()));
}

/// The secret store a test put in place of the in-memory one an isolated Bruk keeps its secrets
/// in ([`replace_secret_store`]), if any.
#[derive(Clone, Default)]
struct ReplacedSecretStore(Option<Arc<dyn SecretStore>>);

/// Has this Bruk keep its secrets in `store` instead of a new in-memory store when the store is
/// next initialised against a database path or a home environment, as isolated tests start it.
/// For headless UI tests whose Keychain says something of its own, such as why it can't be
/// reached, called on the app's UI thread before it starts (a UI set's `Registry::setup`, which
/// runs there before the app's root): other Bruks in the process (tests open several) keep their
/// own.
pub fn replace_secret_store(store: Arc<dyn SecretStore>) {
    global::<ReplacedSecretStore>().set(ReplacedSecretStore(Some(store)));
}

/// The secret store an isolated Bruk keeps its secrets in: the one a test put in place
/// ([`replace_secret_store`]), or else a new in-memory one that never reaches the Keychain.
fn isolated_secret_store() -> Arc<dyn SecretStore> {
    try_global::<ReplacedSecretStore>()
        .and_then(|replaced| replaced.with_untracked(|r| r.0.clone()))
        .unwrap_or_else(|| Arc::new(MemoryStore::new()))
}

/// Puts `loaded` in the domains' signals and starts what a newly opened Bruk folder runs.
pub(crate) fn install_state(loaded: AppState) {
    let appearance = loaded.core.preferences.appearance.clone();
    set_app_state(loaded);
    apply_appearance_settings(&appearance);
    sweep_secret_tombstones_async();
    crate::artifacts::sweep_on_startup();
    crate::tool_output::sweep();
    crate::runs::removal::finish_folders();
    sweep_old_run_folders_async();
    // The host starts first, so the checks below wait for it rather than finding none.
    start_module_host();
    check_agents_async();
}

#[test]
fn each_surface_keeps_the_runner_it_installed() {
    use nsh_core::element::Runtime;

    let first = Runtime::default();
    let second = Runtime::default();
    let original = {
        let _entered = first.enter();
        install_runner(factory_runner::LocalRunner);
        runner()
    };
    {
        let _entered = second.enter();
        install_runner(factory_runner::LocalRunner);
        assert!(!Arc::ptr_eq(&original, &runner()));
    }
    let _entered = first.enter();
    assert!(Arc::ptr_eq(&original, &runner()));
}

//! Settings › Modules: the modules the module host loaded, turning them on and off, and their
//! settings panes (`settings.pane`, BRUK-77).
//!
//! The list comes from the host ([`ModuleHost::module_infos`]): each module's manifest (name,
//! version, description, the capabilities it asks for, what it contributes) and whether it is on.
//! Turning a module on or off goes through the host, which keeps the choice in `bruk.db`. A
//! module's settings pane is drawn from the schema its module describes, by the same settings
//! form as an agent's settings page, and saved through the host, which checks it against the
//! schema and the module.
//!
//! Every call that reaches a module runs on a worker thread and its answer is applied on the UI
//! thread. Reading the list doesn't reach a module, so it is read where it is shown.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use factory_module_api::secret::SecretString;
use factory_module_api::settings::{
    FieldProblem, SelectChoice, SettingActionOutcome, SettingsMap, SettingsSchema,
};
use factory_module_api::{AgentProviderId, CancelToken, ModuleManifest, services::SettingsScope};
use factory_modules::{HostError, HostState, HostWaitError, ModuleHost};
pub use factory_modules::{
    ModuleInfo,
    native::{PackageStatus, RestartStatus},
    packages::PackageFailure,
};
use factory_secrets::{CredentialKind, NaiveDate, SecretRecord, local_today};
use factory_types::ProviderLabel;
use nsh_core::prelude::*;

use crate::{
    host::{SettingsSaves, is_current_host, module_host_slot, when_module_host_ready},
    jobs::{WorkerPanicked, run_in_background},
    secrets::secrets,
};

mod packages;
pub(crate) use packages::package_picker_error;
pub use packages::{
    approve_reviewed_package, cancel_module_install, decline_reviewed_package,
    install_module_package, remove_failed_package, rescan_native_modules, restart_module,
    uninstall_module_package,
};

/// What Settings › Modules shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModulesPage {
    /// Why there is no list: the module host hasn't started, or didn't.
    pub unavailable: Option<String>,
    /// Waiting for the module host to start.
    pub loading: bool,
    /// The modules the host knows about, on or off, in load order.
    pub modules: Vec<ModuleInfo>,
    /// Static package information and access decisions, including inactive packages.
    pub packages: Vec<PackageStatus>,
    /// Malformed or incompatible entries have no trustworthy module identity.
    pub invalid_packages: Vec<PackageFailure>,
    /// One package change or scan at a time, including its inventory refresh.
    pub package_busy: bool,
    pub package_cancellable: bool,
    pub package_error: Option<String>,
    pub package_feedback: Option<String>,
    /// The modules that didn't load: their id, when they could say it, and why.
    pub failures: Vec<(Option<String>, String)>,
    /// The module whose details show; the first one when none was chosen.
    pub selected: Option<String>,
    /// Each module's settings pane, and what turning it on or off is doing, by module id.
    pub panes: BTreeMap<String, ModulePane>,
    /// The page waits for the module host to start, to read the list once it has.
    waiting_for_host: bool,
}

impl ModulesPage {
    /// The module whose details show: the one chosen, or the first.
    pub fn selected_module(&self) -> Option<&ModuleInfo> {
        self.selected
            .as_deref()
            .and_then(|id| self.modules.iter().find(|m| m.manifest.id.as_str() == id))
            .or_else(|| self.modules.first())
    }

    pub fn pane(&self, module: &str) -> ModulePane {
        self.panes.get(module).cloned().unwrap_or_default()
    }
}

/// A module's settings pane, and its switch.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModulePane {
    // A reopened pane or a new account invalidates old buttons and action replies,
    // even if the settings and selected module match again when the reply arrives.
    generation: u64,
    pub schema: Option<SettingsSchema>,
    /// What is saved (defaults not filled in).
    pub values: SettingsMap,
    /// Values that weren't saved because they don't fit their fields, or the module refused them.
    pub problems: Vec<FieldProblem>,
    /// The pane is being read from the module.
    pub loading: bool,
    /// The action whose button was pressed and hasn't finished.
    pub action_running: Option<String>,
    /// Turning the module on or off hasn't finished.
    pub switching: bool,
    pub error: Option<String>,
    pub feedback: Option<String>,
}

#[derive(Clone, Default)]
struct Pages {
    page: ModulesPage,
    install: Option<CancelToken>,
}

fn page_signal() -> Signal<Pages> {
    global::<Pages>()
}

/// Forgets Settings › Modules as it was read, for a reset.
pub(crate) fn forget_everything() {
    crate::telemetry::clear();
    crate::preferences::appearance::refresh_themes(&[]);
    page_signal().update(|pages| {
        if let Some(cancel) = pages.install.take() {
            cancel.cancel();
        }
        pages.page = ModulesPage::default();
    });
}

/// Settings › Modules as it stands, including updates from package discovery.
pub fn modules_page() -> ModulesPage {
    page_signal().with(|pages| pages.page.clone())
}

/// Track the package inventory without cloning every module, pane and setting.
pub fn with_module_packages<T>(read: impl FnOnce(&[PackageStatus]) -> T) -> T {
    page_signal().with(|state| read(&state.page.packages))
}

/// Invalidate destination actions on enable, disable or settings changes.
pub(crate) fn observe_module_changes() {
    page_signal().with(|_| ());
}

fn page_untracked() -> ModulesPage {
    page_signal().with_untracked(|pages| pages.page.clone())
}

/// Changes the page, and draws it again only when something changed.
fn update_page(f: impl FnOnce(&mut ModulesPage)) {
    let mut page = page_untracked();
    let before = page.clone();
    f(&mut page);
    if page != before {
        page_signal().update(|pages| pages.page = page);
    }
}

fn update_pane(module: &str, f: impl FnOnce(&mut ModulePane)) {
    update_page(|page| f(page.panes.entry(module.to_owned()).or_default()));
}

/// A host's answer, its error as a sentence for the page.
fn host_answer<T, E: std::fmt::Display>(
    answer: Result<Result<T, E>, WorkerPanicked>,
) -> Result<T, String> {
    match answer {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(sentence(err.to_string())),
        Err(panicked) => Err(sentence(panicked.to_string())),
    }
}

/// `text` starting with a capital, as the page shows errors on their own (`"the Claude module is
/// in use: ..."` reads `"The Claude module is in use: ..."`).
fn sentence(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_lowercase() => first.to_uppercase().chain(chars).collect(),
        _ => text,
    }
}

/// The host, or why the page can't be shown yet.
fn host() -> Result<Arc<ModuleHost>, (bool, String)> {
    match module_host_slot().state() {
        HostState::Ready(host) => Ok(host),
        HostState::Starting => Err((true, "Starting modules\u{2026}".to_owned())),
        HostState::NotRunning => Err((false, HostWaitError::NotRunning.to_string())),
        HostState::Failed(reason) => Err((false, HostWaitError::Failed(reason).to_string())),
    }
}

/// Reads the list again, unless it is being read already (waiting for the host to start). Called
/// each time the page is shown, so it shows the host that is up now.
pub fn ensure_modules_page() {
    if page_untracked().loading {
        return;
    }
    load_modules_page();
}

/// Reads the list of modules from the host again, and the pane of the module that shows.
pub fn load_modules_page() {
    let host = match host() {
        Ok(host) => host,
        Err((true, reason)) => {
            let waiting = page_untracked().waiting_for_host;
            update_page(|page| {
                page.loading = true;
                page.unavailable = Some(reason);
                page.waiting_for_host = true;
            });
            // One wait at a time, for up to [`factory_modules::HOST_START_LIMIT`]: the list is
            // read as soon as the host is up.
            if !waiting {
                when_module_host_ready(|started| match started {
                    Err(err @ HostWaitError::TimedOut(_)) => update_page(|page| {
                        page.waiting_for_host = false;
                        page.loading = false;
                        page.unavailable = Some(err.to_string());
                    }),
                    _ => {
                        update_page(|page| page.waiting_for_host = false);
                        load_modules_page();
                    }
                });
            }
            return;
        }
        Err((false, reason)) => {
            update_page(|page| {
                page.loading = false;
                page.unavailable = Some(reason);
            });
            return;
        }
    };
    refresh_list(&host, true);
}

/// Called on the UI thread for discovery and each change to the running packages. Reading
/// metadata alone must not ask an unselected package (or a built-in) to draw a settings pane.
pub(crate) fn refresh_native_modules(host: &ModuleHost) {
    refresh_list(host, false);
}

fn refresh_list(host: &ModuleHost, opening: bool) {
    let previous = page_untracked();
    // A conflicting external ID must never lend package actions to a built-in's row.
    let (packages, conflicts): (Vec<_>, _) = host
        .native_packages()
        .into_iter()
        .partition(|status| host.is_native(status.package.id().as_str()));
    // Include both sides of a change. Removed modules no longer appear in the host, and an
    // update can keep its id but drop a whole contribution.
    let changes: Vec<_> = previous
        .packages
        .iter()
        .filter(|old| !packages.contains(old))
        .chain(
            packages
                .iter()
                .filter(|new| !previous.packages.contains(new)),
        )
        .collect();
    // Publish package jobs together with their review/removal actions. A crash or
    // recovery of a live module can't wait for an unrelated installation to finish.
    if !opening && previous.package_busy && !changes.iter().any(|p| p.restart.is_some()) {
        return;
    }
    let modules = host.module_infos();
    crate::preferences::appearance::refresh_themes(&modules);
    let changed = |id: &str| changes.iter().any(|p| p.package.id().as_str() == id);
    let failures = host
        .failures()
        .iter()
        .map(|failure| {
            (
                failure.module_id.as_ref().map(|id| id.as_str().to_owned()),
                failure.error.to_string(),
            )
        })
        .chain(
            conflicts
                .into_iter()
                .filter_map(|status| Some((Some(status.package.id().to_string()), status.error?))),
        )
        .collect();
    update_page(|page| {
        page.loading = false;
        page.unavailable = None;
        page.modules = modules;
        page.packages = packages.clone();
        page.invalid_packages = host.package_failures();
        page.failures = failures;
        // A module that went away (another Bruk folder's host) takes its pane with it.
        let ids: Vec<String> = page
            .modules
            .iter()
            .map(|m| m.manifest.id.as_str().to_owned())
            .collect();
        page.panes.retain(|id, _| ids.contains(id) && !changed(id));
        if page.selected.as_ref().is_some_and(|id| !ids.contains(id)) {
            page.selected = None;
        }
    });
    if let Some(module) = page_untracked().selected_module()
        && (opening
            || changed(module.manifest.id.as_str())
            || previous.selected.as_deref().is_some_and(changed))
    {
        load_module_pane(module);
    }
    if !changes.is_empty() {
        crate::inbox::modules::refresh_stopped_modules(&changes, &packages);
        let activated = packages
            .iter()
            .any(|p| p.running && changed(p.package.id().as_str()));
        refresh_contributions(
            changes.iter().map(|p| (p.package.manifest(), p.running)),
            activated,
        );
    }
}

/// A new registration or a removal can change several surfaces at once. A static manifest
/// supplies the off state to the agent picker, but never schedules a status check on its own.
fn refresh_contributions<'a>(
    changes: impl Iterator<Item = (&'a ModuleManifest, bool)>,
    activated: bool,
) {
    let mut agents = BTreeSet::new();
    let mut agent_list = false;
    let mut catalogs = false;
    let mut steps = false;
    let mut sources = BTreeSet::new();
    let mut chrome = false;
    let mut views = BTreeSet::new();
    for (manifest, live) in changes {
        let c = &manifest.contributions;
        agent_list |= !c.agent_providers.is_empty();
        sources.extend(c.issue_sources.iter().map(|id| id.as_str()));
        if !live {
            continue;
        }
        agents.extend(c.agent_providers.iter());
        catalogs |= !c.definitions.is_empty();
        steps |= !c.step_types.is_empty();
        chrome |= c.has_chrome() || !c.views.is_empty();
        if !c.views.is_empty() {
            views.insert(manifest.id.as_str());
        }
    }
    if agent_list {
        if activated && !agents.is_empty() {
            crate::agent_pages::forget_pending_agent_secrets();
        }
        crate::agent_pages::refresh_module_agents();
        for agent in agents {
            crate::agent_pages::agent_module_switched(agent);
        }
    }
    if catalogs || steps {
        crate::workflows_overview::reload_catalogs_for_modules();
    }
    if steps {
        crate::step_types::refresh_step_types();
    }
    if !sources.is_empty() {
        crate::issue_sources::refresh_issue_sources(&sources);
    }
    if chrome {
        crate::commands::refresh_module_commands(&views);
    }
    crate::inbox::modules::refresh_module_notices();
}

/// Shows `module`'s details, reading its settings pane when it has one.
pub fn select_module(module: &str) {
    update_page(|page| page.selected = Some(module.to_owned()));
    if let Some(info) = page_untracked()
        .modules
        .iter()
        .find(|m| m.manifest.id.as_str() == module)
        .cloned()
    {
        load_module_pane(&info);
    }
}

/// A new process with the same module id can publish a different settings schema. Stale
/// completions must not restore the old pane or revive it after a removal or profile reset.
fn pane_is_current(host: &Arc<ModuleHost>, id: &str) -> impl Fn() -> bool + Clone + use<> {
    let owner = Arc::downgrade(host);
    let id = id.to_owned();
    let revision = |id: &str| {
        page_signal().with_untracked(|pages| {
            pages
                .page
                .packages
                .iter()
                .find(|p| p.package.id().as_str() == id)
                .map(|p| p.revision)
        })
    };
    let started = revision(&id);
    move || {
        owner.upgrade().is_some_and(|host| {
            // The crash notification may still be queued on the UI thread.
            is_current_host(&host)
                && started == revision(&id)
                && started == host.native_revision(&id)
        })
    }
}

/// Reads `module`'s settings pane and what is saved on it, when it has one and is on.
fn load_module_pane(module: &ModuleInfo) {
    let id = module.manifest.id.as_str().to_owned();
    if !module.has_settings_pane()
        || !module.enabled
        || page_signal().with_untracked(|s| {
            s.page
                .packages
                .iter()
                .any(|p| p.package.id().as_str() == id && !p.running)
        })
    {
        update_pane(&id, |pane| {
            pane.schema = None;
            pane.loading = false;
        });
        return;
    }
    let Ok(host) = host() else {
        return;
    };
    update_pane(&id, |pane| {
        pane.generation += 1;
        pane.loading = true;
    });
    let module = id.clone();
    let current = pane_is_current(&host, &id);
    run_in_background(
        "Settings › Modules: reading a module's settings",
        move || {
            (
                host.module_settings_schema(&module),
                host.module_settings(&module),
            )
        },
        move |answer| {
            if !current() {
                return;
            }
            let (schema, values) = match answer {
                Ok((schema, values)) => (
                    schema.map_err(|err| err.to_string()),
                    values.map_err(|err| err.to_string()),
                ),
                Err(panicked) => (Err(panicked.to_string()), Err(panicked.to_string())),
            };
            update_pane(&id, |pane| {
                pane.loading = false;
                match schema {
                    Ok(schema) => pane.schema = Some(schema),
                    Err(err) => {
                        pane.schema = None;
                        pane.error = Some(format!("Bruk couldn't read the settings: {err}"));
                    }
                }
                match values {
                    Ok(values) => pane.values = values,
                    Err(err) => {
                        pane.error = Some(format!("Bruk couldn't read the saved settings: {err}"))
                    }
                }
            });
        },
    );
}

/// An install queued in the store may not have reached the host yet.
fn installing_agent(manifest: &ModuleManifest) -> Option<&AgentProviderId> {
    manifest
        .contributions
        .agent_providers
        .iter()
        .find(|agent| crate::agent_pages::installing(agent))
}

/// Turns `module` on or off. The host refuses to turn a module off while one of its agents runs
/// a workflow step or chat turn, installs or signs in; the page then says so.
pub fn set_module_enabled(module: &str, enabled: bool) {
    let Ok(host) = host() else {
        return;
    };
    let page = page_untracked();
    let Some(info) = page
        .modules
        .iter()
        .find(|m| m.manifest.id.as_str() == module)
        .cloned()
    else {
        return;
    };
    if let Some(package) = page
        .packages
        .iter()
        .find(|p| p.package.id().as_str() == module)
    {
        if package.state.as_ref().is_some_and(|s| s.enabled != enabled) {
            packages::switch_package(&info.manifest.id, enabled);
        }
        return;
    }
    if page.pane(module).switching || info.enabled == enabled {
        return;
    }
    // An install the agent's page started runs in the store, not the host: wait for it.
    if !enabled && let Some(agent) = installing_agent(&info.manifest) {
        update_pane(module, |pane| {
            pane.error = Some(format!(
                "{} is installing. Turn {} off once that has finished.",
                agent.label(),
                info.manifest.name
            ));
        });
        return;
    }
    update_pane(module, |pane| {
        pane.generation += 1;
        pane.switching = true;
        pane.error = None;
        pane.feedback = None;
    });
    let id = info.manifest.id.clone();
    let worker_host = Arc::clone(&host);
    run_in_background(
        "Settings › Modules: turning a module on or off",
        move || worker_host.set_module_enabled(id.as_str(), enabled),
        {
            let module = module.to_owned();
            move |answer| {
                if !is_current_host(&host) {
                    return;
                }
                let switched = host_answer(answer);
                update_pane(&module, |pane| {
                    pane.switching = false;
                    match &switched {
                        Ok(()) => {
                            pane.feedback = Some(if enabled {
                                format!("Turned {} on.", info.manifest.name)
                            } else {
                                format!("Turned {} off.", info.manifest.name)
                            });
                        }
                        Err(err) => pane.error = Some(err.clone()),
                    }
                });
                if switched.is_err() {
                    return;
                }
                load_modules_page();
                refresh_contributions(std::iter::once((&info.manifest, true)), enabled);
            }
        },
    );
}

/// This Bruk's saves of modules' settings panes, by module.
#[derive(Clone, Default)]
struct PaneSaves(Arc<SettingsSaves<String>>);

/// This Bruk's saves of modules' settings panes: a sync started right after a change to its
/// source's module's pane waits for the change's save ([`SettingsSaves::wait_for`]), on its worker
/// thread. Call it on the UI thread.
pub(crate) fn pane_saves() -> Arc<SettingsSaves<String>> {
    global::<PaneSaves>().with_untracked(|saves| Arc::clone(&saves.0))
}

/// Sets one field on `module`'s settings pane, or clears it back to its default with `None`,
/// and saves the pane. A value that doesn't fit its field isn't saved; the pane lists the problem
/// instead, as it does what the module refuses.
pub fn set_module_setting(module: &str, field_id: &str, change: crate::SettingChange) {
    let Ok(host) = host() else {
        return;
    };
    let pane = page_untracked().pane(module);
    let Some(schema) = pane.schema.as_ref() else {
        return;
    };
    let mut values = pane.values.clone();
    let pick = match change.apply(schema, field_id, &mut values) {
        Ok(pick) => pick,
        Err(problems) => {
            update_pane(module, |pane| {
                pane.problems.retain(|problem| problem.field != field_id);
                pane.problems.extend(problems);
            });
            return;
        }
    };
    let Some(owner) = host.module_info(module) else {
        return;
    };
    let pick = pick
        .map(|pick| pick.for_module(&host, owner.manifest.id, SettingsScope::Global, "settings"));

    let previous = pane.values.clone();
    update_pane(module, |pane| {
        pane.problems.retain(|problem| problem.field != field_id);
        pane.generation += 1;
        pane.values = values.clone();
        pane.error = None;
        pane.feedback = None;
    });
    let saves = pane_saves();
    saves.queue(module.to_owned(), values, pick);
    let id = module.to_owned();
    let module = module.to_owned();
    let current = pane_is_current(&host, &id);
    run_in_background(
        "Settings › Modules: saving a module's setting",
        move || {
            saves.save_newest(&id, |pending| {
                pending.save(&host, |values| host.save_module_settings(&id, values))
            })
        },
        move |saved| {
            if !current() {
                return;
            }
            let saved = match saved {
                Ok(saved) => saved.map_err(|err| match err {
                    HostError::InvalidSettings(problems) => Ok(problems),
                    other => Err(other.to_string()),
                }),
                Err(panicked) => Err(Err(panicked.to_string())),
            };
            let ok = saved.is_ok();
            update_pane(&module, |pane| match saved {
                Ok(()) => {}
                Err(Ok(problems)) => {
                    // What the module refused isn't saved: show what is.
                    pane.values = previous;
                    pane.problems = problems;
                }
                Err(Err(err)) => {
                    pane.values = previous;
                    pane.error = Some(format!("Bruk couldn't save the settings: {err}"));
                }
            });
            // What a project's page of one of its sources says a field left blank gets.
            if ok {
                crate::issue_sources::reload_issue_source_schema_of(&module);
            }
        },
    );
}

fn showing_settings(id: &str) -> bool {
    crate::preferences::preferences_open()
        && match crate::preferences::preferences_module() {
            Some(module) => module == id,
            None => {
                crate::preferences::preferences_tab() == factory_config::PreferencesTab::Modules
            }
        }
}

impl ModulePane {
    /// Pin this button to the profile, process and saved account it was drawn for.
    pub fn submission(&self, module: &str) -> impl Fn(&str, Option<SecretString>) + Clone + use<> {
        let current = host().ok().map(|h| pane_is_current(&h, module));
        let pane = self.clone();
        let id = module.to_owned();
        move |action, input| {
            let page = page_untracked();
            if current.as_ref().is_some_and(|valid| valid())
                && showing_settings(&id)
                && page
                    .selected_module()
                    .is_some_and(|m| m.manifest.id.as_str() == id)
                && page.pane(&id) == pane
                && !pane.loading
                && !pane.switching
            {
                run_action(&id, action, input);
            }
        }
    }
}

/// Runs one of `module`'s settings pane buttons, with the values on the pane.
pub fn run_module_setting_action(module: &str, action_id: &str) {
    run_action(module, action_id, None);
}

fn run_action(module: &str, action_id: &str, input: Option<SecretString>) {
    let Ok(host) = host() else {
        return;
    };
    let pane = page_untracked().pane(module);
    if pane.action_running.is_some() {
        return;
    }
    let Some(schema) = pane.schema.as_ref() else {
        return;
    };
    let values = schema.resolve(&pane.values);
    let action_id = action_id.to_owned();
    let Some(label) = schema.items().find_map(|item| match item {
        factory_module_api::settings::SettingsItem::Action(action)
            if action.id == action_id
                && action.private_input.is_some() == input.is_some()
                && SettingsSchema::is_visible(item, &values) =>
        {
            Some(action.label.clone())
        }
        _ => None,
    }) else {
        return;
    };
    let revision = host.native_revision(module);
    let sensitive = input.is_some()
        || host
            .module_info(module)
            .is_some_and(|m| m.manifest.contributions.secret_provider.is_some());
    update_pane(module, |pane| {
        pane.action_running = Some(action_id.clone());
        pane.error = None;
        pane.feedback = None;
    });
    let id = module.to_owned();
    let module = module.to_owned();
    let current = pane_is_current(&host, &id);
    let saves = pane_saves();
    run_in_background(
        "Settings › Modules: running a module's setting action",
        move || {
            saves.wait_for(&id);
            match input {
                Some(input) => {
                    host.invoke_private_action(&id, revision, &action_id, &values, input)
                }
                None if host.native_revision(&id) != revision => {
                    Err(factory_module_api::ModuleError::Cancelled.into())
                }
                None => host.invoke_module_setting_action(&id, &action_id, &values),
            }
        },
        move |outcome| {
            if !current() {
                return;
            }
            let page = page_untracked();
            let latest = page.pane(&module);
            if sensitive
                && (!showing_settings(&module)
                    || latest.generation != pane.generation
                    || latest.values != pane.values
                    || page
                        .selected_module()
                        .is_none_or(|m| m.manifest.id.as_str() != module))
            {
                update_pane(&module, |pane| pane.action_running = None);
                return;
            }
            let outcome = host_answer(outcome);
            update_pane(&module, |pane| {
                pane.action_running = None;
                match &outcome {
                    Ok(_) => pane.feedback = Some(format!("{label}: done.")),
                    Err(err) => pane.error = Some(err.clone()),
                }
            });
            if matches!(
                outcome,
                Ok(SettingActionOutcome::RefreshSchema | SettingActionOutcome::RefreshStatus)
            ) && let Some(info) = page_untracked()
                .modules
                .iter()
                .find(|m| m.manifest.id.as_str() == module)
                .cloned()
            {
                load_module_pane(&info);
            }
        },
    );
}

/// The secrets a module's secret picker offers on Settings › Modules: the app's "Agent and
/// steps" secrets and its credentials of every kind, by id (the reference the field keeps), named
/// as Settings › Secrets names them. Never their values.
pub fn pickable_secrets() -> Vec<SelectChoice> {
    secrets().with(|s| secret_picker_choices(&s.secrets, local_today()))
}

/// What a secret picker offers of `records` on `today`: the app's "Agent and steps" secrets
/// under *App secrets*, then the credentials under their kind's heading (*GitHub tokens*, *API
/// keys*, *Other credentials*), each group by name. Beside each name, what it is, its store and
/// whether it expires soon or has expired.
pub(crate) fn secret_picker_choices(
    records: &[SecretRecord],
    today: NaiveDate,
) -> Vec<SelectChoice> {
    let mut pickable: Vec<(Option<CredentialKind>, &SecretRecord)> = records
        .iter()
        .filter(|record| crate::secret_picks::pickable(record))
        .map(|record| (record.credential_kind(), record))
        .collect();
    pickable.sort_by_cached_key(|(kind, record)| (*kind, record.name.to_lowercase()));
    pickable
        .into_iter()
        .map(|(kind, record)| {
            let (group, what) = match kind {
                Some(kind) => (kind.group_label(), kind.label()),
                None => ("App secrets", "App secret"),
            };
            let mut description = Vec::new();
            if let Some(notice) = record.expiry_state(today).notice() {
                description.push(notice);
            }
            description.push(what.to_owned());
            description.push(record.display_label());
            SelectChoice::new(record.id.clone(), record.name.clone())
                .with_description(description.join(" \u{b7} "))
                .with_group(group)
        })
        .collect()
}

/// Bruk's secrets, as the module host reads the ones people picked for modules: through the
/// secret resolver of the Bruk folder the host was started for.
pub(crate) struct PickedFromBruk(pub(crate) Arc<factory_secrets::SecretResolver>);

impl factory_modules::PickedSecrets for PickedFromBruk {
    fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String> {
        if !self
            .0
            .snapshot()
            .find_by_id(reference)
            .is_some_and(crate::secret_picks::pickable)
        {
            return Ok(None);
        }
        self.0
            .resolve_picked(
                &reference.to_owned(),
                &factory_secrets::CancellationToken::new(),
            )
            .map_err(|failure| failure.short_message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn package_changes_reach_settings_and_retire_old_panes() {
        use factory_module_api::CancelToken;
        use factory_modules::{ModuleHostConfig, offline_builtin_modules};
        use nsh_core::element::Runtime;
        use std::{fs, path::Path, sync::mpsc, time::Duration};

        let temp = tempfile::tempdir().unwrap();
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let slot = module_host_slot();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(temp.path()),
            offline_builtin_modules(),
        ));
        slot.started(slot.begin_start(), Arc::clone(&host));
        let builtin_count = host.module_infos().len();
        let package = host
            .install_package(
                Path::new("../../protocol/1.0/examples/acme.notes"),
                &CancelToken::new(),
            )
            .unwrap();
        let id = package.id();
        fs::create_dir(temp.path().join("external/broken")).unwrap();
        host.rescan_native(|| {});
        refresh_native_modules(&host);
        let page = modules_page();
        assert_eq!(page.modules.len(), builtin_count + 1);
        assert_eq!(page.packages[0].package.id(), id);
        assert!(!page.packages[0].running);
        assert!(
            page.invalid_packages
                .iter()
                .any(|failure| failure.path.ends_with("broken"))
        );

        host.approve_package(&host.review_package(id).unwrap())
            .unwrap();
        let (tx, rx) = mpsc::channel();
        host.rescan_native(move || {
            let _ = tx.send(());
        });
        // Static inventory, then the handshake result. No polling a child or sleeping.
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        refresh_native_modules(&host);
        let page = modules_page();
        assert!(page.packages[0].running, "{:?}", page.failures);
        let valid = pane_is_current(&host, id.as_str());
        assert!(valid());
        update_pane(id.as_str(), |p| p.loading = true);

        host.set_package_enabled(id, false).unwrap();
        assert!(
            !valid(),
            "the old process retired before its UI notification"
        );
        host.rescan_native(|| {});
        refresh_native_modules(&host);
        assert!(!valid());
        assert!(!modules_page().pane(id.as_str()).loading);
        assert!(!modules_page().packages[0].running);

        host.uninstall_package(id).unwrap();
        host.rescan_native(|| {});
        refresh_native_modules(&host);
        assert!(modules_page().packages.is_empty());
        assert_eq!(modules_page().modules.len(), builtin_count);

        let valid = pane_is_current(&host, "github");
        assert!(valid());
        let start = slot.begin_start();
        assert!(!valid());
        slot.started(
            start,
            Arc::new(ModuleHost::start(
                ModuleHostConfig::new(temp.path().join("other")),
                vec![],
            )),
        );
        assert!(!valid());
        slot.shutdown();
    }

    /// Pickers list the app's "Agent and steps" secrets, then every credential under its kind's
    /// heading, each group by name, and say beside a name when it expires soon or has expired.
    /// Project secrets and secrets Bruk no longer delivers aren't offered
    /// (BRUK-203).
    #[test]
    fn pickers_group_credentials_by_kind_after_the_app_secrets() {
        use factory_secrets::{EnvScope, Exposure, InternalPurpose, SecretKind, Sharing};

        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        let app = |name: &str, exposure: Exposure| {
            SecretRecord::new_keychain(
                name,
                SecretKind::Env {
                    scope: EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                    exposure,
                },
                0,
            )
        };
        let credential = |name: &str, credential: CredentialKind| {
            SecretRecord::new_keychain(
                name,
                SecretKind::Internal {
                    purpose: InternalPurpose::Credential { credential },
                },
                0,
            )
        };
        let plan_key = credential("It's a Plan", CredentialKind::ApiKey);
        let records = vec![
            credential("Webhook signing", CredentialKind::Other),
            plan_key.with_expiry(NaiveDate::from_ymd_opt(2026, 12, 12)),
            credential("Work GitHub", CredentialKind::GitHubToken)
                .with_expiry(NaiveDate::from_ymd_opt(2026, 12, 1)),
            credential("Bot GitHub", CredentialKind::GitHubToken)
                .with_expiry(NaiveDate::from_ymd_opt(2027, 6, 30)),
            app("SHARED_TOKEN", Exposure::AgentAndSteps),
            app("OLD_MCP_TOKEN", Exposure::RemovedMcpOnly),
            SecretRecord::new_keychain(
                "PROJECT_TOKEN",
                SecretKind::Env {
                    scope: EnvScope::Project(1),
                    exposure: Exposure::AgentAndSteps,
                },
                0,
            ),
        ];

        let choices = secret_picker_choices(&records, today);
        let shown: Vec<(&str, &str, &str)> = choices
            .iter()
            .map(|c| {
                (
                    c.group.as_deref().unwrap(),
                    c.label.as_str(),
                    c.description.as_deref().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            vec![
                ("App secrets", "SHARED_TOKEN", "App secret · Keychain"),
                ("GitHub tokens", "Bot GitHub", "GitHub token · Keychain"),
                (
                    "GitHub tokens",
                    "Work GitHub",
                    "Expired · GitHub token · Keychain"
                ),
                (
                    "API keys",
                    "It's a Plan",
                    "Expires in 4 days · API key · Keychain"
                ),
                ("Other credentials", "Webhook signing", "Other · Keychain"),
            ]
        );
        // Each choice keeps the secret's id, the reference the field saves.
        assert_eq!(choices[3].value, records[1].id);
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(
            sentence("the Claude module is in use".to_owned()),
            "The Claude module is in use"
        );
        assert_eq!(sentence("Bruk couldn't".to_owned()), "Bruk couldn't");
        assert_eq!(sentence(String::new()), "");
    }
}

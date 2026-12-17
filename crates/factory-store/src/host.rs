//! The module host that runs the agent modules, the settings saved through it, and the checks of
//! the agents added in Preferences when Bruk starts.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use factory_module_api::agent::AccountRef;
use factory_module_api::settings::SettingsMap;
use factory_modules::{HOST_START_LIMIT, HostState, HostWaitError, ModuleHost, ModuleHostSlot};
use factory_workflows::{BrukCatalog, ModuleDefinitions};
use nsh_core::prelude::*;

use crate::in_flight::work_in_flight;
use crate::jobs::{
    ThreadChannelTx, WorkerPanicked, run_in_background, spawn_blocking_task, thread_channel,
};
use crate::secret_picks::{PickWrite, PickerEdit};
use crate::secrets::secrets;
use crate::state::core;

/// Where the module host for this Bruk's active Bruk folder is kept, from the moment it starts
/// loading. Each Bruk keeps its own, as it keeps the rest of its state: the app opens one, and
/// tests open several side by side in one process, each with its own database, settings and
/// `PATH`.
#[derive(Clone, Default)]
struct HostSlot(ModuleHostSlot);

/// Starts the module host for the active Bruk folder, loading Bruk's built-in modules on a worker
/// thread. Work that needs the host waits for it from now on (BRUK-91). A host already running
/// for another folder is shut down once the new one is up, and gets no new work meanwhile.
pub(crate) fn start_module_host() {
    // A copied database still has the source's Keychain namespace. Wait until
    // the person opening it has confirmed whether it moved or was copied.
    if secrets().with_untracked(|s| s.db_path_change_pending.is_some()) {
        return;
    }
    let Some((home, secret_store, resolver, db, tool_path, github_settings)) = core()
        .with_untracked(|core| {
            secrets().with_untracked(|secrets| {
                core.home.clone().map(|home| {
                    (
                        home,
                        Arc::clone(&secrets.secret_store),
                        Arc::clone(&secrets.secret_resolver),
                        core.db.clone(),
                        match &core.path_lookup {
                            // Isolated tests look tools such as `gh` up on a PATH of their own,
                            // and modules do too.
                            crate::state::PathLookup::ExplicitPath(path) => {
                                Some(std::env::split_paths(path).collect::<Vec<_>>())
                            }
                            crate::state::PathLookup::SystemPath => None,
                        },
                        crate::issue_sources::github_settings_to_move(core),
                    )
                })
            })
        })
    else {
        return;
    };
    let profile = crate::state::active_profile();
    let isolated = crate::state::is_isolated();
    let slot = module_host_slot();
    // A retiring host can still finish open sessions while its replacement loads.
    if let Some(current) = slot.current() {
        current.cancel_native_restarts();
    }
    crate::module_pages::forget_everything();
    let start = slot.begin_start();
    if let Some(profile) = &profile
        && (profile.home() != &home || db.is_none())
    {
        slot.failed(
            start,
            "Cannot start modules without the active profile’s database.".to_owned(),
        );
        return;
    }
    let starting = slot.clone();
    // Modules' requests to draw a view again come to this window's UI thread.
    let view_refreshes = crate::module_views::start_view_refreshes();
    // What modules with `workspace_read` read is this window's copy of what it shows.
    let window = crate::workspace_read::window();
    // What modules post comes to this window's Inbox and to macOS notifications.
    let notifications = crate::inbox::modules::start_module_notifications();
    // The modules this Bruk loads (a test's, in place of the built-in ones), and the sign-in pages
    // they ask to have opened open in this window.
    let replacements = crate::agent_pages::replaced_modules();
    let scan_packages = !isolated && replacements.is_none() && !crate::reset::resetting_now();
    let modules = replacements.unwrap_or_else(factory_modules::builtin_modules);
    let browser_opener = crate::agent_pages::browser_opener();
    // Busy in this Bruk's work in flight until the host is up or has failed; a test's fake that
    // holds a module's start parks it meanwhile (`wait_outside`).
    let loading = work_in_flight().start("Bruk's modules starting");
    let spawned = std::thread::Builder::new()
        .name("bruk-module-host".to_owned())
        .spawn(move || {
            let _here = loading.mark().enter();
            let _loading = loading;
            let slot = starting;
            let opened = match &profile {
                Some(profile) => factory_modules::ModuleHostConfig::for_profile(profile),
                None => factory_modules::ModuleHostConfig::for_home(&home),
            };
            let mut config = match opened {
                Ok(config) if isolated => config.isolated(),
                Ok(config) => config,
                Err(err) => {
                    log::warn!(target: "bruk::modules", "host.start_failed error={err}");
                    slot.failed(start, err.to_string());
                    return;
                }
            };
            // Modules keep their own secrets (Claude's API key) where Bruk keeps its own, under
            // this database's namespace. Without one, they're kept in memory until Bruk quits.
            match db.as_ref().map(|db| {
                db.lock()
                    .map_err(|_| "the database lock is poisoned".to_owned())
                    .and_then(|db| db.ensure_db_instance_id().map_err(|err| err.to_string()))
            }) {
                Some(Ok(namespace)) => config = config.with_secret_store(secret_store, namespace),
                Some(Err(err)) if profile.is_some() => {
                    slot.failed(
                        start,
                        format!("Cannot open this profile’s module secrets ({err})."),
                    );
                    return;
                }
                Some(Err(err)) => {
                    log::warn!(target: "bruk::modules", "host.secrets_in_memory error={err}");
                }
                None => {}
            }
            // The credentials in Bruk's environment no module should get (`GH_TOKEN`, `OP_*`),
            // which built-in modules could read since they run in Bruk's process, and every app
            // secret Bruk reads, from the moment it's read, are removed from what modules say
            // (BRUK-145).
            config = config
                .with_app_redactor(Arc::new(factory_modules::internal_credentials_redactor(
                    std::env::vars_os().filter_map(|(name, value)| {
                        Some((name.into_string().ok()?, value.into_string().ok()?))
                    }),
                )))
                .with_handled_secrets(resolver.handled_secrets());
            // The secrets people pick for modules on Settings › Modules are read through this
            // folder's resolver.
            config = config.with_picked_secrets(Arc::new(crate::module_pages::PickedFromBruk(
                resolver.clone(),
            )));
            if let Some(path) = tool_path {
                config = config.with_tool_path(path);
            }
            // Agents reach Bruk's own MCP server through this binary in helper mode, for the
            // tools Bruk gives sessions: once its entry point has looked for the relay's flag
            // (`factory-desktop`'s `main`, or `factory-app`'s native module in the builds nsh
            // makes). Without a relay, those sessions start without Bruk's tools and say so.
            match factory_modules::McpRelay::current_exe() {
                Ok(relay) => config = config.with_mcp_relay(relay),
                Err(err) => {
                    log::warn!(target: "bruk::modules", "host.no_mcp_relay error={err}");
                }
            }
            let host = Arc::new(factory_modules::ModuleHost::start_with_keychain(
                config, modules,
            ));
            resolver.set_registry(host.secret_providers());
            host.set_browser_opener(Some(browser_opener));
            // Modules' views, and what modules with `workspace_read` read of the window.
            host.set_view_refresh_sink(Some(view_refreshes));
            host.set_workspace(Some(window));
            host.set_notification_sink(Some(notifications));
            // GitHub Issues was Bruk's own before it was a module: what each project set for it
            // becomes the module's settings for the project, once.
            crate::issue_sources::move_github_settings(&host, github_settings);
            crate::agent_pages::remember_agent_names(&host);
            if let Some(db) = db {
                crate::artifacts::access::watch(&db, slot.clone(), start, &host);
            }
            log::info!(
                target: "bruk::modules",
                "host.started modules={} agents={} failed={}",
                host.modules().len(),
                host.agents().len(),
                host.failures().len()
            );
            slot.started(start, host);
        });
    match spawned {
        // The catalogs read while the folder opened were read before the host was up, so they
        // have none of its modules' definitions.
        Ok(_) => {
            crate::workflows_overview::reload_catalogs_once_modules_start();
            crate::issue_sources::refresh_issue_sources_once_modules_start();
            crate::step_types::refresh_step_types_once_modules_start();
            crate::commands::refresh_module_commands_once_modules_start();
            // What modules posted as they loaded, before they had the window to tell.
            crate::inbox::modules::refresh_module_notices_once_modules_start();
            // Settings › Providers leaves out the agents of the modules that are turned off, and
            // chats whose agent no module that is on provides are frozen.
            wait_for_modules("reading modules' agents once they start", move |started| {
                if let Ok(host) = started
                    && is_current_host(&host)
                {
                    // Publish settings entries and themes without opening any settings panes.
                    crate::module_pages::refresh_native_modules(&host);
                    crate::secrets::refresh_secret_destinations();
                    crate::agent_pages::modules_started();
                    // A different profile may have replaced the one this wait began for.
                    // Publish the built-ins before discovery or any external handshake.
                    if scan_packages
                        && !crate::state::is_isolated()
                        && crate::agent_pages::replaced_modules().is_none()
                    {
                        crate::module_pages::rescan_native_modules();
                    }
                }
            });
        }
        Err(err) => {
            log::warn!(target: "bruk::modules", "host.start_failed error={err}");
            slot.failed(
                start,
                format!("Bruk couldn't start a thread for them: {err}"),
            );
        }
    }
}

/// Results queued by the old host must not change a different profile's window. A reset
/// closes the window's folder before its worker shuts the host down.
pub(crate) fn is_current_host(host: &Arc<ModuleHost>) -> bool {
    !crate::reset::resetting_now()
        && matches!(module_host_slot().state(), HostState::Ready(current) if Arc::ptr_eq(&current, host))
}

/// Bring registration and disconnect notifications to this window's UI thread. A connection
/// may report its exit long after the package scan finished, even after a profile switch.
pub(crate) fn package_changes(host: &Arc<ModuleHost>) -> impl Fn() + Send + Sync + 'static {
    let (tx, rx) = thread_channel("module package changes on their way to the window");
    let owner = Arc::downgrade(host);
    Owner::detached().run(|| {
        spawn(async move {
            while let Some((_, _landing)) = rx.next_batch().await {
                let Some(host) = owner.upgrade().filter(is_current_host) else {
                    break;
                };
                batch(|| crate::module_pages::refresh_native_modules(&host));
            }
        });
    });
    let changes = PackageChanges(tx);
    move || changes.notify()
}

/// The last connection from a scan dropping its callback also ends the window's listener.
struct PackageChanges(ThreadChannelTx<()>);

impl PackageChanges {
    fn notify(&self) {
        self.0.send(());
    }
}

impl Drop for PackageChanges {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The definitions (`definitions`) of the modules that are on, from the module host that is up,
/// without waiting: none while it starts. Every catalog is read again once it has started
/// ([`crate::workflows_overview::reload_catalogs_once_modules_start`]).
pub(crate) fn module_definitions() -> Vec<ModuleDefinitions> {
    module_definitions_in(&module_host_slot())
}

/// [`module_definitions`] from the host in `slot`, for a worker thread, which has to take the
/// slot from the UI thread ([`module_host_slot`]).
pub(crate) fn module_definitions_in(slot: &ModuleHostSlot) -> Vec<ModuleDefinitions> {
    match slot.state() {
        HostState::Ready(host) => host
            .definitions()
            .into_iter()
            .map(|(manifest, bundle)| ModuleDefinitions::new(manifest.id, manifest.name, bundle))
            .collect(),
        _ => Vec::new(),
    }
}

/// A project's catalog, with the definitions of the modules that are on below the repository's
/// own.
pub(crate) fn load_catalog(project_root: &Path) -> BrukCatalog {
    BrukCatalog::load_with_registry(
        project_root,
        &module_definitions(),
        chart_registry(&module_host_slot()).unwrap_or_default(),
    )
}

/// Bruk's built-in definitions and those of the modules that are on, where there's no project's
/// catalog to read (Demo Mode, or no project selected).
pub(crate) fn builtin_catalog() -> BrukCatalog {
    BrukCatalog::builtin_with_modules(&module_definitions())
}

/// Where this Bruk's module host is kept. The runner, chats and agent settings pages take the host
/// from it when they reach an agent, waiting while it starts. Read on the UI thread: work on a
/// worker thread takes the slot with it. Outside the UI (a unit test of the state), no host is
/// kept, so the slot is an empty one.
pub fn module_host_slot() -> ModuleHostSlot {
    try_global::<HostSlot>().map_or_else(ModuleHostSlot::new, |slot| {
        slot.with_untracked(|slot| slot.0.clone())
    })
}

/// The module host that is up, without waiting. While a host for another Bruk folder starts, it
/// is the old one: only for reaching sessions already open on it, such as to answer their
/// permission prompts.
pub fn module_host() -> Option<Arc<factory_modules::ModuleHost>> {
    module_host_slot().current()
}

/// Runs `then` on the UI thread once the module host has started, with the host, or once it
/// can't give one, with why: it didn't start, nothing is starting one, or it was still starting
/// after [`HOST_START_LIMIT`], as long as runs and chats wait for it. A worker thread waits for the
/// host ([`ModuleHostSlot::wait`]), so `then` runs as soon as it is up. Call it on the UI thread.
pub(crate) fn when_module_host_ready(
    then: impl FnOnce(Result<Arc<ModuleHost>, HostWaitError>) + 'static,
) {
    wait_for_modules("waiting for Bruk's modules to start", then);
}

fn wait_for_modules(
    task: &'static str,
    then: impl FnOnce(Result<Arc<ModuleHost>, HostWaitError>) + 'static,
) {
    let slot = module_host_slot();
    run_in_background(
        task,
        move || slot.wait(HOST_START_LIMIT, &|| false),
        move |started| then(started.unwrap_or_else(wait_panicked)),
    );
}

/// [`when_module_host_ready`] for a task on the UI thread to await.
pub(crate) async fn module_host_ready() -> Result<Arc<ModuleHost>, HostWaitError> {
    let slot = module_host_slot();
    spawn_blocking_task(move || slot.wait(HOST_START_LIMIT, &|| false))
        .await
        .unwrap_or_else(wait_panicked)
}

/// What a wait for the host whose worker panicked gives.
fn wait_panicked(panicked: WorkerPanicked) -> Result<Arc<ModuleHost>, HostWaitError> {
    Err(HostWaitError::Failed(panicked.to_string()))
}

/// Checks each added agent through its module on a background thread once the module host has
/// started, without blocking GUI startup.
pub(crate) fn check_agents_async() {
    let added: Vec<AccountRef> = core().with_untracked(|s| {
        if s.demo_mode {
            return Vec::new();
        }
        s.preferences
            .agent_accounts()
            .into_iter()
            .filter_map(|account| AccountRef::new(&account.provider, &account.id).ok())
            .collect()
    });
    for provider in &added {
        crate::agent_pages::check_agent_module_on_launch(provider);
    }
}

/// How long [`SettingsSaves::wait_for`] waits for values queued to be taken to be saved, in case
/// the save meant to take them ended without doing so.
const QUEUED_SAVE_LIMIT: Duration = Duration::from_secs(5);

/// Settings saved through the module host on worker threads: one at a time, so they land in the
/// order they were made, and only the newest values of each `K` waiting, so saves that overtake
/// each other still leave the newest values stored. Each Bruk keeps its own, as it keeps its own
/// host: the values one Bruk waits to save are never another's to save through its host.
pub(crate) struct SettingsSaves<K> {
    state: Mutex<SaveState<K>>,
    /// Signalled when a save has been written.
    changed: Condvar,
}

struct SaveState<K> {
    /// The newest values waiting to be saved, by key.
    pending: BTreeMap<K, PendingSave>,
    /// A save taken off `pending` is being written.
    writing: bool,
}

#[derive(Default)]
pub(crate) struct PendingSave {
    /// Already accepted by the editor, or a revocation after removal.
    writes: Vec<PickWrite>,
    values: Option<SettingsMap>,
    /// Only gestures still represented in the newest settings map.
    picks: BTreeMap<String, PickerEdit>,
}

impl PendingSave {
    fn replace(&mut self, values: SettingsMap, pick: Option<PickerEdit>) {
        self.picks
            .retain(|field, pick| pick.matches(values.get(field)));
        if let Some(pick) = pick {
            self.picks.insert(pick.field.clone(), pick);
        }
        self.values = Some(values);
    }

    /// Keep writes inside the same turn as validation and persistence, before
    /// waiters (a subsequent sync, for example) can use the new settings.
    pub(crate) fn save(
        &self,
        host: &Arc<ModuleHost>,
        save: impl FnOnce(&SettingsMap) -> Result<(), factory_modules::HostError>,
    ) -> Result<(), factory_modules::HostError> {
        for write in &self.writes {
            write.save(host)?;
        }
        if let Some(values) = &self.values {
            save(values)?;
            for pick in self.picks.values() {
                pick.save(host)?;
            }
        }
        Ok(())
    }
}

impl<K> Default for SettingsSaves<K> {
    fn default() -> Self {
        Self {
            state: Mutex::new(SaveState {
                pending: BTreeMap::new(),
                writing: false,
            }),
            changed: Condvar::new(),
        }
    }
}

/// Marks the save being written as done once it ends, however it ends (a panic in it included).
struct Written<'a, K>(&'a SettingsSaves<K>);

impl<K> Drop for Written<'_, K> {
    fn drop(&mut self) {
        self.0.lock().writing = false;
        self.0.changed.notify_all();
    }
}

impl<K> SettingsSaves<K> {
    fn lock(&self) -> MutexGuard<'_, SaveState<K>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K: Ord> SettingsSaves<K> {
    /// Keeps `values` as the newest to save for `key`, in place of any still waiting. Then
    /// [`save_newest`](Self::save_newest) on a worker thread saves them.
    pub(crate) fn queue(&self, key: K, values: SettingsMap, pick: Option<PickerEdit>) {
        self.lock()
            .pending
            .entry(key)
            .or_default()
            .replace(values, pick);
    }

    /// A successful deletion supersedes uncommitted settings for this key.
    /// Keep earlier accepted edits in order, including revocations.
    pub(crate) fn queue_writes(&self, key: K, writes: Vec<PickWrite>) {
        let mut state = self.lock();
        let save = state.pending.entry(key).or_default();
        save.picks.clear();
        save.values = None;
        save.writes.extend(writes);
    }

    /// Saves the newest values waiting for `key` with `save`, once the saves before it have
    /// landed: none, when a save queued after them took them first. On a worker thread.
    pub(crate) fn save_newest<E>(
        &self,
        key: &K,
        save: impl FnOnce(&PendingSave) -> Result<(), E>,
    ) -> Result<(), E> {
        let newest = {
            let mut state = self.lock();
            while state.writing {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            let newest = state.pending.remove(key);
            state.writing = newest.is_some();
            newest
        };
        let Some(values) = newest else {
            return Ok(());
        };
        let _written = Written(self);
        save(&values)
    }

    /// Waits for the saves of `key` that are queued or being written, so work started right after
    /// a change uses it. Gives up on values nothing has taken to save after a few seconds. On a
    /// worker thread.
    pub(crate) fn wait_for(&self, key: &K) {
        self.wait_for_within(key, QUEUED_SAVE_LIMIT);
    }

    /// [`wait_for`](Self::wait_for), giving up on values nothing has taken to save after
    /// `limit`. A save being written is waited for in full.
    fn wait_for_within(&self, key: &K, limit: Duration) {
        let deadline = Instant::now() + limit;
        let mut state = self.lock();
        loop {
            if state.writing {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            } else if state.pending.contains_key(key) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                state = self
                    .changed
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            } else {
                return;
            }
        }
    }
}

/// Collect the live, enabled operations without holding on to a module
/// instance. The executor obtains the provider again at dispatch.
pub(crate) fn chart_registry(
    slot: &ModuleHostSlot,
) -> Result<factory_workflows::registry::Registry, String> {
    let mut registry = factory_workflows::registry::Registry::default();
    if let HostState::Ready(host) = slot.state() {
        for info in host.step_types() {
            let Some(owner) = host.module_for_step_type(&info.uses).filter(|m| m.enabled) else {
                continue;
            };
            registry.module(
                info.module_id,
                &info.descriptor,
                &owner.manifest.capabilities,
            )?;
        }
    }
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use serde_json::json;

    use super::*;

    fn values(effort: &str) -> SettingsMap {
        SettingsMap::from([("effort".to_owned(), json!(effort))])
    }

    #[test]
    fn only_the_newest_values_waiting_for_a_key_are_saved() {
        let saves = SettingsSaves::<String>::default();
        saves.queue("claude".to_owned(), values("low"), None);
        saves.queue("claude".to_owned(), values("high"), None);
        let mut saved = Vec::new();
        let save = |save: &PendingSave| -> Result<(), ()> {
            saved.push(save.values.clone().unwrap());
            Ok(())
        };
        saves.save_newest(&"claude".to_owned(), save).unwrap();
        // The save queued for the first values finds the newest taken already.
        saves
            .save_newest(&"claude".to_owned(), |_| -> Result<(), ()> {
                panic!("nothing is left to save")
            })
            .unwrap();
        assert_eq!(saved, [values("high")]);
    }

    #[test]
    fn waiting_for_a_key_with_nothing_queued_returns_at_once() {
        let saves = SettingsSaves::<String>::default();
        let began = Instant::now();
        saves.wait_for(&"claude".to_owned());
        assert!(began.elapsed() < Duration::from_secs(1));
    }

    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "a write that takes a while, and a wait that has to outlast it, both take real time"
    )]
    fn waiting_for_a_key_lasts_until_its_queued_values_are_written() {
        let saves = Arc::new(SettingsSaves::<String>::default());
        saves.queue("claude".to_owned(), values("high"), None);
        let (release, released) = mpsc::channel::<()>();
        let (written, was_written) = mpsc::channel();
        let saver = thread::spawn({
            let saves = Arc::clone(&saves);
            move || {
                released.recv().unwrap();
                saves
                    .save_newest(&"claude".to_owned(), |values| -> Result<(), ()> {
                        // Still being written, so the wait goes on.
                        thread::sleep(Duration::from_millis(100));
                        written.send(values.values.clone().unwrap()).unwrap();
                        Ok(())
                    })
                    .unwrap();
            }
        });
        let waiter = thread::spawn({
            let saves = Arc::clone(&saves);
            move || saves.wait_for(&"claude".to_owned())
        });
        thread::sleep(Duration::from_millis(100));
        assert!(!waiter.is_finished(), "the values haven't been taken");
        release.send(()).unwrap();
        waiter.join().unwrap();
        assert_eq!(was_written.try_recv(), Ok(values("high")));
        saver.join().unwrap();
    }

    #[test]
    fn waiting_gives_up_on_values_nothing_takes_to_save() {
        let saves = SettingsSaves::<String>::default();
        saves.queue("claude".to_owned(), values("high"), None);
        let began = Instant::now();
        saves.wait_for_within(&"claude".to_owned(), Duration::from_millis(150));
        assert!(began.elapsed() >= Duration::from_millis(150));
        // Another key's queued values aren't waited for.
        let began = Instant::now();
        saves.wait_for_within(&"codex".to_owned(), Duration::from_secs(30));
        assert!(began.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_save_that_panics_still_lets_the_next_one_and_the_waits_go_on() {
        let saves = Arc::new(SettingsSaves::<String>::default());
        saves.queue("claude".to_owned(), values("high"), None);
        let panicked = thread::spawn({
            let saves = Arc::clone(&saves);
            move || {
                saves
                    .save_newest(&"claude".to_owned(), |_| -> Result<(), ()> {
                        panic!("a bug in the save")
                    })
                    .unwrap();
            }
        })
        .join();
        assert!(panicked.is_err());
        let began = Instant::now();
        saves.wait_for(&"claude".to_owned());
        saves.queue("claude".to_owned(), values("low"), None);
        assert_eq!(
            saves.save_newest(&"claude".to_owned(), |_| -> Result<(), ()> { Ok(()) }),
            Ok(())
        );
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}

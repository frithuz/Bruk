//! The module host that runs the agent modules, the settings saved through it, and the checks of
//! the agents added in Preferences when Bruk starts.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use factory_module_api::settings::SettingsMap;
use factory_modules::{HostState, ModuleHostSlot};
use factory_types::AgentProviderId;
use factory_workflows::{BrukCatalog, ModuleDefinitions};
use nsh_core::prelude::*;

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
    let slot = module_host_slot();
    let start = slot.begin_start();
    let starting = slot.clone();
    // Modules' requests to draw a view again come to this window's UI thread.
    let view_refreshes = crate::module_views::start_view_refreshes();
    // What modules with `workspace_read` read is this window's copy of what it shows.
    let window = crate::workspace_read::window();
    // What modules post comes to this window's Inbox and to macOS notifications.
    let notifications = crate::inbox::modules::start_module_notifications();
    let spawned = std::thread::Builder::new()
        .name("bruk-module-host".to_owned())
        .spawn(move || {
            let slot = starting;
            let mut config = match factory_modules::ModuleHostConfig::for_home(&home) {
                Ok(config) => config,
                Err(err) => {
                    log::warn!(target: "bruk::modules", "host.start_failed error={err}");
                    slot.failed(start, err.to_string());
                    return;
                }
            };
            // Modules keep their own secrets (Claude's API key) where Bruk keeps its own, under
            // this database's namespace. Without one, they're kept in memory until Bruk quits.
            match db.map(|db| {
                db.lock()
                    .map_err(|_| "the database lock is poisoned".to_owned())
                    .and_then(|db| db.ensure_db_instance_id().map_err(|err| err.to_string()))
            }) {
                Some(Ok(namespace)) => config = config.with_secret_store(secret_store, namespace),
                Some(Err(err)) => {
                    log::warn!(target: "bruk::modules", "host.secrets_in_memory error={err}");
                }
                None => {}
            }
            // Bruk's own credentials in its environment (`GH_TOKEN`, `OP_*`), which built-in
            // modules could read since they run in Bruk's process, and every app secret Bruk reads,
            // from the moment it's read, are removed from what modules say (BRUK-145).
            config = config
                .with_app_redactor(Arc::new(factory_modules::internal_credentials_redactor(
                    std::env::vars_os().filter_map(|(name, value)| {
                        Some((name.into_string().ok()?, value.into_string().ok()?))
                    }),
                )))
                .with_handled_secrets(resolver.handled_secrets());
            // The secrets people pick for modules on Preferences › Modules are read through this
            // folder's resolver.
            config =
                config.with_picked_secrets(Arc::new(crate::module_pages::PickedFromBruk(resolver)));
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
            let host = Arc::new(factory_modules::ModuleHost::start(
                config,
                crate::agent_pages::modules_to_load(),
            ));
            host.set_browser_opener(Some(crate::agent_pages::browser_opener()));
            // Modules' views, and what modules with `workspace_read` read of the window.
            host.set_view_refresh_sink(Some(view_refreshes));
            host.set_workspace(Some(window));
            host.set_notification_sink(Some(notifications));
            // GitHub Issues was Bruk's own before it was a module: what each project set for it
            // becomes the module's settings for the project, once.
            crate::issue_sources::move_github_settings(&host, github_settings);
            crate::agent_pages::remember_agent_names(&host);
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
            crate::agent_pages::refresh_module_agents_once_modules_start();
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
    BrukCatalog::load_for_project_with_modules(project_root, &module_definitions())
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

/// Checks each added agent through its module on a background thread once the module host has
/// started, without blocking GUI startup.
pub(crate) fn check_agents_async() {
    let added: Vec<AgentProviderId> = core().with_untracked(|s| {
        if s.demo_mode {
            return Vec::new();
        }
        s.preferences
            .agent_accounts()
            .into_iter()
            .map(|account| account.provider.clone())
            .collect()
    });
    for provider in &added {
        crate::agent_pages::check_agent_module_on_launch(provider);
    }
}

/// Settings saved through the module host on worker threads: one at a time, so they land in the
/// order they were made, and only the newest values of each `K` waiting, so saves that overtake
/// each other still leave the newest values stored. Each Bruk keeps its own, as it keeps its own
/// host: the values one Bruk waits to save are never another's to save through its host.
pub(crate) struct SettingsSaves<K> {
    pending: Mutex<BTreeMap<K, SettingsMap>>,
    saving: Mutex<()>,
}

impl<K> Default for SettingsSaves<K> {
    fn default() -> Self {
        Self {
            pending: Mutex::new(BTreeMap::new()),
            saving: Mutex::new(()),
        }
    }
}

impl<K: Ord> SettingsSaves<K> {
    /// Keeps `values` as the newest to save for `key`, in place of any still waiting. Then
    /// [`save_newest`](Self::save_newest) on a worker thread saves them.
    pub(crate) fn queue(&self, key: K, values: SettingsMap) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, values);
    }

    /// Saves the newest values waiting for `key` with `save`, once the saves before it have
    /// landed: none, when a save queued after them took them first. On a worker thread.
    pub(crate) fn save_newest<E>(
        &self,
        key: &K,
        save: impl FnOnce(&SettingsMap) -> Result<(), E>,
    ) -> Result<(), E> {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let newest = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        newest.map_or(Ok(()), |values| save(&values))
    }

    /// Waits for the saves of `key` that are queued or being written, so work started right after
    /// a change uses it. Gives up after a few seconds. On a worker thread.
    pub(crate) fn wait_for(&self, key: &K) {
        for _ in 0..100 {
            let pending = self
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(key);
            if !pending {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // A save taken off the queue is written while this is held.
        drop(self.saving.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

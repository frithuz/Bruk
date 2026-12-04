//! The module host that runs the agent modules, and the checks of the agents added in Preferences
//! when Bruk starts.

use std::{
    path::Path,
    sync::{Arc, LazyLock},
};

use factory_modules::HostState;
use factory_types::AgentProviderId;
use factory_workflows::{BrukCatalog, ModuleDefinitions};

use crate::secrets::secrets;
use crate::state::core;

/// Where the module host for the active Bruk folder is kept, from the moment it starts loading.
pub(crate) static MODULE_HOST: LazyLock<factory_modules::ModuleHostSlot> =
    LazyLock::new(factory_modules::ModuleHostSlot::new);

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
            host.set_workspace(Some(crate::workspace_read::WINDOW.clone()));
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
    match MODULE_HOST.state() {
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

/// Where the module host is kept. The runner, chats and agent settings pages take the host from
/// it when they reach an agent, waiting while it starts.
pub fn module_host_slot() -> factory_modules::ModuleHostSlot {
    MODULE_HOST.clone()
}

/// The module host that is up, without waiting. While a host for another Bruk folder starts, it
/// is the old one: only for reaching sessions already open on it, such as to answer their
/// permission prompts.
pub fn module_host() -> Option<Arc<factory_modules::ModuleHost>> {
    MODULE_HOST.current()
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

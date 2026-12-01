//! The module host: loading modules, their lifecycle, and calls into their agents that aren't
//! sessions (status, settings, installing, signing in).

use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use factory_config::bruk_home::BrukHome;
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, HostInfo, HostServices, Module, ModuleContext,
    ModuleError, ModuleId, ModuleManifest, ProgressSink,
    agent::{
        AgentDescriptor, AgentProvider, AgentStatus, AuthEventSink, AuthStatus, InstallRequest,
        InstallStatus, SignInRequest,
    },
    services::{SettingsScope, StorageError},
    settings::{SettingActionOutcome, SettingsMap, SettingsSchema},
};
use factory_secrets::{MemoryStore, SecretRedactor, SecretStore};

use crate::{
    HostError,
    approval::PermissionBroker,
    environment::{HostEnvironmentService, SessionEnvRegistry},
    gate::{Gate, Gated},
    http::{HostHttpService, HttpTransport, UreqTransport},
    lock,
    log::{ActiveRedactors, HostLogService},
    notification::{HostNotificationService, NotificationCenter, NotificationSink, SetupItem},
    process::{HostProcessService, ProcessTracker},
    secrets::HostSecretsService,
    session::SessionInner,
    settings::{MemorySettings, ModuleSettings, SettingsBackend, SqliteSettings},
    sign_in::{self, BrowserOpener, SignInProgress, SignIns},
    storage::HostStorageService,
};

/// Runs `f`, turning a panic in module code into an error so one module can't take Bruk down.
pub(crate) fn guard<T>(what: &str, f: impl FnOnce() -> T) -> Result<T, ModuleError> {
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|_| ModuleError::other(format!("the module panicked while {what}")))
}

/// How to set up a [`ModuleHost`].
pub struct ModuleHostConfig {
    modules_dir: PathBuf,
    app_version: String,
    settings: Arc<dyn SettingsBackend>,
    secret_store: Arc<dyn SecretStore>,
    secret_namespace: String,
    transport: Option<Arc<dyn HttpTransport>>,
    sign_in_stop_grace: Duration,
}

impl ModuleHostConfig {
    /// Modules keep their files under `modules_dir` (`<Bruk home>/modules`). Settings and secrets
    /// are kept in memory until [`ModuleHostConfig::with_settings`] and
    /// [`ModuleHostConfig::with_secret_store`] say otherwise.
    pub fn new(modules_dir: impl Into<PathBuf>) -> Self {
        Self {
            modules_dir: modules_dir.into(),
            app_version: factory_types::BRUK_APP_VERSION.to_owned(),
            settings: Arc::new(MemorySettings::new()),
            secret_store: Arc::new(MemoryStore::new()),
            secret_namespace: "memory".to_owned(),
            transport: None,
            sign_in_stop_grace: sign_in::STOP_GRACE,
        }
    }

    /// The configuration for a Bruk folder: module files in its `modules/` folder, settings in
    /// its `bruk.db`.
    pub fn for_home(home: &BrukHome) -> Result<Self, StorageError> {
        let settings = SqliteSettings::open(home.database_path())?;
        Ok(Self::new(home.modules_dir()).with_settings(Arc::new(settings)))
    }

    #[must_use]
    pub fn with_settings(mut self, settings: Arc<dyn SettingsBackend>) -> Self {
        self.settings = settings;
        self
    }

    /// Where modules keep their own secrets: Bruk's secret store (the Keychain), under
    /// `namespace`, the Bruk database's instance id, so Bruk folders don't share them.
    #[must_use]
    pub fn with_secret_store(
        mut self,
        store: Arc<dyn SecretStore>,
        namespace: impl Into<String>,
    ) -> Self {
        self.secret_store = store;
        self.secret_namespace = namespace.into();
        self
    }

    #[must_use]
    pub fn with_app_version(mut self, app_version: impl Into<String>) -> Self {
        self.app_version = app_version.into();
        self
    }

    #[cfg(test)]
    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn with_transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// How long a module gets to stop signing in after Cancel or the timeout.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_sign_in_stop_grace(mut self, grace: Duration) -> Self {
        self.sign_in_stop_grace = grace;
        self
    }
}

/// State every module's services share.
pub(crate) struct Shared {
    pub(crate) host_info: HostInfo,
    pub(crate) modules_dir: PathBuf,
    pub(crate) sessions: Arc<SessionEnvRegistry>,
    pub(crate) processes: Arc<ProcessTracker>,
    pub(crate) redactors: Arc<ActiveRedactors>,
    pub(crate) notifications: Arc<NotificationCenter>,
    pub(crate) settings: Arc<dyn SettingsBackend>,
    secret_store: Arc<dyn SecretStore>,
    secret_namespace: String,
    /// Permission questions waiting for people, across sessions.
    pub(crate) permissions: Arc<PermissionBroker>,
    transport: Arc<dyn HttpTransport>,
}

impl Shared {
    /// The context a module gets: its id, the host's facts, and every service behind a check of
    /// the capabilities its manifest asks for.
    fn context_for(&self, manifest: &ModuleManifest) -> ModuleContext {
        let id = manifest.id.clone();
        let grants: Arc<[Capability]> = manifest.capabilities.clone().into();
        let gate = Gate::new(id.clone(), grants.clone());
        let storage = Arc::new(HostStorageService::new(&self.modules_dir, &id));
        let process = HostProcessService::new(
            id.clone(),
            Arc::clone(&self.sessions),
            Arc::clone(&self.processes),
        );
        let http = HostHttpService::new(
            id.clone(),
            grants,
            Arc::clone(&storage),
            Arc::clone(&self.transport),
        );
        let settings = ModuleSettings::new(id.clone(), Arc::clone(&self.settings));
        let environment = HostEnvironmentService::new(id.clone(), Arc::clone(&self.sessions));
        let notifications = HostNotificationService::new(
            id.clone(),
            manifest
                .contributions
                .agent_providers
                .iter()
                .cloned()
                .collect(),
            Arc::clone(&self.notifications),
            Arc::clone(&self.redactors),
        );
        let secrets = HostSecretsService::new(
            id.clone(),
            Arc::clone(&self.secret_store),
            self.secret_namespace.clone(),
            Arc::clone(&self.redactors),
        );
        let services = HostServices::unavailable()
            .with_process(Arc::new(Gated::new(Arc::new(process), gate.clone())))
            .with_storage(Arc::new(Gated::new(storage, gate.clone())))
            .with_http(Arc::new(Gated::new(Arc::new(http), gate.clone())))
            .with_settings(Arc::new(Gated::new(Arc::new(settings), gate.clone())))
            .with_environment(Arc::new(Gated::new(Arc::new(environment), gate.clone())))
            .with_log(Arc::new(HostLogService::new(
                &id,
                Arc::clone(&self.redactors),
            )))
            .with_notifications(Arc::new(Gated::new(Arc::new(notifications), gate.clone())))
            .with_secrets(Arc::new(Gated::new(Arc::new(secrets), gate)));
        ModuleContext::new(id, self.host_info.clone(), services)
    }
}

/// An agent a loaded module provides.
#[derive(Clone)]
pub(crate) struct LoadedAgent {
    pub(crate) module_id: ModuleId,
    pub(crate) provider: Arc<dyn AgentProvider>,
    /// Asked for once, when the module loaded.
    pub(crate) descriptor: AgentDescriptor,
    pub(crate) ctx: ModuleContext,
}

struct LoadedModule {
    manifest: ModuleManifest,
    module: Arc<dyn Module>,
}

/// A module the host didn't load, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleFailure {
    /// `None` when the module couldn't even say who it is.
    pub module_id: Option<ModuleId>,
    pub error: ModuleError,
}

/// An agent the host can run, and the module it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentInfo {
    pub module_id: ModuleId,
    pub descriptor: AgentDescriptor,
}

/// Which status request is the newest for each agent, so answers to older ones are dropped.
#[derive(Default)]
struct StatusGenerations {
    latest: Mutex<BTreeMap<AgentProviderId, u64>>,
}

impl StatusGenerations {
    fn next(&self, provider: &AgentProviderId) -> u64 {
        let mut latest = lock(&self.latest);
        let generation = latest.get(provider).copied().unwrap_or(0) + 1;
        latest.insert(provider.clone(), generation);
        generation
    }

    fn is_current(&self, provider: &AgentProviderId, generation: u64) -> bool {
        lock(&self.latest).get(provider) == Some(&generation)
    }
}

/// Loads Bruk's modules and stands between them and the rest of Bruk.
///
/// The runner, chats and settings pages reach agents only through the host: it opens sessions
/// ([`ModuleHost::open_session`]) and wraps them in Bruk's redaction and permission policy, and
/// routes status, settings, install and sign-in calls to the module that provides each agent.
/// Every call into a module may block; make them from worker threads, never the UI thread.
pub struct ModuleHost {
    pub(crate) shared: Arc<Shared>,
    modules: Vec<LoadedModule>,
    failures: Vec<ModuleFailure>,
    pub(crate) agents: BTreeMap<AgentProviderId, LoadedAgent>,
    status: Arc<StatusGenerations>,
    sign_ins: SignIns,
    pub(crate) sessions: Mutex<Vec<Weak<SessionInner>>>,
    pub(crate) shut_down: AtomicBool,
}

impl ModuleHost {
    /// Starts a host with Bruk's built-in modules.
    pub fn start_builtin(config: ModuleHostConfig) -> Self {
        Self::start(config, crate::builtin_modules())
    }

    /// Starts a host and loads `modules` in order. A module that fails to load is left out and
    /// listed in [`ModuleHost::failures`]; the others load regardless.
    ///
    /// Loading checks the manifest and its API version, gives the module its context and calls
    /// [`Module::init`], then checks that the agents it returns are exactly the ones its manifest
    /// lists and that no other module already provides them.
    pub fn start(config: ModuleHostConfig, modules: Vec<Arc<dyn Module>>) -> Self {
        let transport = config
            .transport
            .unwrap_or_else(|| Arc::new(UreqTransport::new(&config.app_version)));
        let shared = Arc::new(Shared {
            host_info: HostInfo::new(config.app_version),
            modules_dir: config.modules_dir,
            sessions: SessionEnvRegistry::new(),
            processes: Arc::new(ProcessTracker::default()),
            redactors: ActiveRedactors::new(),
            notifications: NotificationCenter::new(),
            settings: config.settings,
            secret_store: config.secret_store,
            secret_namespace: config.secret_namespace,
            permissions: PermissionBroker::new(),
            transport,
        });
        let mut host = Self {
            shared,
            modules: Vec::new(),
            failures: Vec::new(),
            agents: BTreeMap::new(),
            status: Arc::default(),
            sign_ins: SignIns::new(config.sign_in_stop_grace),
            sessions: Mutex::new(Vec::new()),
            shut_down: AtomicBool::new(false),
        };
        for module in modules {
            if let Err(failure) = host.load(module) {
                log::warn!(
                    target: "bruk::modules",
                    "module.failed id={} error={}",
                    failure
                        .module_id
                        .as_ref()
                        .map_or("?", ModuleId::as_str),
                    failure.error
                );
                host.failures.push(failure);
            }
        }
        host
    }

    fn load(&mut self, module: Arc<dyn Module>) -> Result<(), ModuleFailure> {
        let manifest =
            guard("describing itself", || module.manifest()).map_err(|error| ModuleFailure {
                module_id: None,
                error,
            })?;
        let id = manifest.id.clone();
        let fail = |error: ModuleError| ModuleFailure {
            module_id: Some(id.clone()),
            error,
        };
        manifest.validate().map_err(|err| fail(err.into()))?;
        self.shared
            .host_info
            .api_version
            .check_supports(manifest.api_version)
            .map_err(|err| fail(err.into()))?;
        if self.modules.iter().any(|loaded| loaded.manifest.id == id) {
            return Err(fail(ModuleError::InvalidManifest {
                message: format!("another module already uses the id `{id}`"),
            }));
        }

        let ctx = self.shared.context_for(&manifest);
        guard("starting", || module.init(&ctx))
            .and_then(|result| result)
            .map_err(fail)?;
        let agents = match self.collect_agents(module.as_ref(), &manifest, &ctx) {
            Ok(agents) => agents,
            Err(error) => {
                let _ = guard("shutting down", || module.shutdown());
                return Err(fail(error));
            }
        };
        log::info!(
            target: "bruk::modules",
            "module.loaded id={id} version={} api={} agents=[{}]",
            manifest.version,
            manifest.api_version,
            agents
                .iter()
                .map(|agent| agent.descriptor.id.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        for agent in agents {
            self.agents.insert(agent.descriptor.id.clone(), agent);
        }
        self.modules.push(LoadedModule { manifest, module });
        Ok(())
    }

    fn collect_agents(
        &self,
        module: &dyn Module,
        manifest: &ModuleManifest,
        ctx: &ModuleContext,
    ) -> Result<Vec<LoadedAgent>, ModuleError> {
        let invalid = |message: String| ModuleError::InvalidManifest { message };
        let id = &manifest.id;
        let providers = guard("listing its agents", || module.agent_providers())?;
        let mut declared: BTreeSet<&AgentProviderId> =
            manifest.contributions.agent_providers.iter().collect();
        let mut agents: Vec<LoadedAgent> = Vec::new();
        for provider in providers {
            let descriptor = guard("describing an agent", || provider.descriptor())?;
            let agent = descriptor.id.clone();
            if agents.iter().any(|loaded| loaded.descriptor.id == agent) {
                return Err(invalid(format!(
                    "module `{id}` returns agent provider `{agent}` twice"
                )));
            }
            if !declared.remove(&agent) {
                return Err(invalid(format!(
                    "module `{id}` returns agent provider `{agent}`, which its manifest doesn't list"
                )));
            }
            if let Some(other) = self.agents.get(&agent) {
                return Err(invalid(format!(
                    "module `{id}` provides the agent `{agent}`, which module `{}` already provides",
                    other.module_id
                )));
            }
            agents.push(LoadedAgent {
                module_id: id.clone(),
                provider,
                descriptor,
                ctx: ctx.clone(),
            });
        }
        if let Some(missing) = declared.into_iter().next() {
            return Err(invalid(format!(
                "module `{id}` lists agent provider `{missing}` but doesn't return it"
            )));
        }
        Ok(agents)
    }

    /// The manifests of the loaded modules, in load order.
    pub fn modules(&self) -> Vec<ModuleManifest> {
        self.modules
            .iter()
            .map(|loaded| loaded.manifest.clone())
            .collect()
    }

    /// The modules that didn't load, and why.
    pub fn failures(&self) -> &[ModuleFailure] {
        &self.failures
    }

    /// Every agent the loaded modules provide.
    pub fn agents(&self) -> Vec<AgentInfo> {
        self.agents.values().map(info).collect()
    }

    pub fn agent(&self, provider: &str) -> Option<AgentInfo> {
        self.agents.get(provider).map(info)
    }

    /// Whether a loaded module provides `provider` (`"claude"`, `"codex"`, `"antigravity"`).
    pub fn provides(&self, provider: &str) -> bool {
        self.agents.contains_key(provider)
    }

    pub(crate) fn loaded(&self, provider: &str) -> Result<&LoadedAgent, HostError> {
        if self.shut_down.load(Ordering::SeqCst) {
            return Err(HostError::ShutDown);
        }
        self.agents.get(provider).ok_or_else(|| {
            HostError::UnknownAgent(
                AgentProviderId::new(provider)
                    .unwrap_or_else(|_| AgentProviderId::from_static("unknown")),
            )
        })
    }

    /// Where notifications from modules go (macOS notifications, Inbox › Setup refreshes).
    pub fn set_notification_sink(&self, sink: Option<Arc<dyn NotificationSink>>) {
        self.shared.notifications.set_sink(sink);
    }

    /// Problems modules asked people to fix, for Inbox › Setup.
    pub fn setup_items(&self) -> Vec<SetupItem> {
        self.shared.notifications.setup_items()
    }

    /// A redactor for Bruk's own secrets (its internal credentials, say), applied to everything
    /// modules log and post, on top of each live session's.
    pub fn set_app_redactor(&self, redactor: Option<Arc<SecretRedactor>>) {
        self.shared.redactors.set_app(redactor);
    }

    /// Asks the agent of every open session to stop its turn, as Stop does (`session/cancel`, or
    /// stopping the processes of an agent that can't cancel), without waiting for any of them,
    /// and returns how many it asked. For when Bruk quits: it stops what is left of the agents
    /// next, and [`ModuleHost::shutdown`] then closes the sessions.
    pub fn cancel_all_sessions(&self) -> usize {
        let sessions: Vec<_> = lock(&self.sessions)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        sessions
            .iter()
            .filter(|session| session.cancel_unless_closed())
            .count()
    }

    /// Closes every open session, then shuts the modules down in reverse load order. Called when
    /// Bruk quits, and when the host is dropped. Later calls do nothing.
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.sign_ins.cancel_all();
        let sessions: Vec<_> = lock(&self.sessions)
            .drain(..)
            .filter_map(|session| session.upgrade())
            .collect();
        for session in sessions {
            session.close();
        }
        for loaded in self.modules.iter().rev() {
            let id = &loaded.manifest.id;
            if let Err(err) =
                guard("shutting down", || loaded.module.shutdown()).and_then(|result| result)
            {
                log::warn!(target: "bruk::modules", "module.shutdown_failed id={id} error={err}");
            }
            self.shared.notifications.clear_module(id);
        }
        log::info!(target: "bruk::modules", "host.shut_down modules={}", self.modules.len());
    }

    // -----------------------------------------------------------------------------------------
    // Agents: status, settings, installing and signing in
    // -----------------------------------------------------------------------------------------

    fn scrubbed<T>(&self, result: Result<T, ModuleError>) -> Result<T, HostError> {
        result.map_err(|err| HostError::Module(self.shared.redactors.redact_value(err)))
    }

    fn call<T>(
        &self,
        what: &str,
        f: impl FnOnce() -> Result<T, ModuleError>,
    ) -> Result<T, HostError> {
        self.scrubbed(guard(what, f).and_then(|result| result))
    }

    /// Whether the agent is installed and signed in. Blocks; see [`ModuleHost::refresh_status`].
    pub fn status(&self, provider: &str) -> Result<AgentStatus, HostError> {
        let agent = self.loaded(provider)?;
        self.call("checking the agent's status", || {
            agent.provider.status(&agent.ctx)
        })
    }

    /// Checks the agent's status on a worker thread and calls `on_done` with the answer, unless a
    /// newer request for the same agent was made in the meantime, whose answer wins. Returns the
    /// request's number, which grows with every request for the agent.
    pub fn refresh_status(
        &self,
        provider: &str,
        on_done: impl FnOnce(Result<AgentStatus, HostError>) + Send + 'static,
    ) -> Result<u64, HostError> {
        let agent = self.loaded(provider)?.clone();
        let generations = Arc::clone(&self.status);
        let generation = generations.next(&agent.descriptor.id);
        let redactors = Arc::clone(&self.shared.redactors);
        thread::Builder::new()
            .name(format!("bruk-agent-status-{}", agent.descriptor.id))
            .spawn(move || {
                let result = guard("checking the agent's status", || {
                    agent.provider.status(&agent.ctx)
                })
                .and_then(|result| result)
                .map_err(|err| HostError::Module(redactors.redact_value(err)));
                if generations.is_current(&agent.descriptor.id, generation) {
                    on_done(result);
                }
            })
            .map_err(|err| {
                HostError::Module(ModuleError::other(format!(
                    "couldn't start checking the agent's status: {err}"
                )))
            })?;
        Ok(generation)
    }

    /// The agent's settings page, checked with [`SettingsSchema::validate`].
    pub fn settings_schema(&self, provider: &str) -> Result<SettingsSchema, HostError> {
        let agent = self.loaded(provider)?;
        let schema = self.call("describing its settings", || {
            agent.provider.settings_schema(&agent.ctx)
        })?;
        schema.validate().map_err(|err| {
            HostError::Module(ModuleError::invalid_input(format!(
                "the settings page of `{provider}` is malformed: {err}"
            )))
        })?;
        Ok(schema)
    }

    /// The values saved on the agent's settings page for `scope`.
    pub fn settings(&self, provider: &str, scope: SettingsScope) -> Result<SettingsMap, HostError> {
        let agent = self.loaded(provider)?;
        Ok(self.shared.settings.load(&agent.module_id, scope)?)
    }

    /// Saves what people entered on the agent's settings page. Only the page's own fields are
    /// kept, and every value has to fit its field. Values the module stored for itself, or for its
    /// other agents, stay as they are.
    pub fn save_settings(
        &self,
        provider: &str,
        scope: SettingsScope,
        values: &SettingsMap,
    ) -> Result<(), HostError> {
        let agent = self.loaded(provider)?;
        let schema = self.settings_schema(provider)?;
        let own: SettingsMap = values
            .iter()
            .filter(|(id, _)| schema.field(id).is_some())
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        let problems = schema.check_values(&own);
        if !problems.is_empty() {
            return Err(HostError::InvalidSettings(problems));
        }
        let mut stored = self.shared.settings.load(&agent.module_id, scope)?;
        stored.retain(|id, _| schema.field(id).is_none());
        stored.extend(own);
        Ok(self
            .shared
            .settings
            .save(&agent.module_id, scope, &stored)?)
    }

    /// Runs one of the settings page's action buttons with the values on the page.
    pub fn invoke_setting_action(
        &self,
        provider: &str,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, HostError> {
        let agent = self.loaded(provider)?;
        self.call("running a settings action", || {
            agent
                .provider
                .invoke_setting_action(&agent.ctx, action_id, values)
        })
    }

    pub fn install_or_update(
        &self,
        provider: &str,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, HostError> {
        let agent = self.loaded(provider)?;
        self.call("installing the agent", || {
            agent
                .provider
                .install_or_update(&agent.ctx, request, progress, cancel)
        })
    }

    pub fn pin_version(
        &self,
        provider: &str,
        version: Option<String>,
    ) -> Result<InstallStatus, HostError> {
        let agent = self.loaded(provider)?;
        self.call("pinning the agent's version", || {
            agent.provider.pin_version(&agent.ctx, version)
        })
    }

    pub fn rollback_version(&self, provider: &str) -> Result<InstallStatus, HostError> {
        let agent = self.loaded(provider)?;
        self.call("rolling the agent back", || {
            agent.provider.rollback_version(&agent.ctx)
        })
    }

    /// Signs in, and blocks until the sign-in ends; call it from a worker thread.
    ///
    /// One sign-in runs per agent at a time ([`HostError::SignInInProgress`] otherwise). It gives
    /// up after the request's timeout, or [`SignInRequest::DEFAULT_TIMEOUT_SECS`] without one, and
    /// stops when `cancel` fires, [`ModuleHost::cancel_sign_in`] is called or Bruk quits: the
    /// module is told to stop, and if it hasn't a few seconds later the call returns anyway
    /// (`AgentError::Timeout` or `Cancelled`), so the agent can be signed in to again.
    ///
    /// `events` gets what the sign-in shows, with secrets removed (a key typed into the sign-in
    /// form is redacted from everything the module logs or reports meanwhile). With a
    /// [`BrowserOpener`] set, a page the agent didn't open itself is opened once and passed on
    /// as already opened; a URL that isn't `https` (or `http` to this Mac) is never opened.
    pub fn sign_in(
        &self,
        provider: &str,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, HostError> {
        let agent = self.loaded(provider)?;
        let _key = request.secret_input.as_ref().map(|key| {
            self.shared
                .redactors
                .register(Arc::new(SecretRedactor::from_raw_pairs([(
                    "sign_in".to_owned(),
                    key.expose().to_owned(),
                )])))
        });
        sign_in::run(
            &self.sign_ins,
            &self.shared.redactors,
            agent,
            request,
            events,
            cancel,
        )
    }

    /// The agent's sign-in, while one runs: the method, what it has shown, and when it gives up.
    pub fn sign_in_progress(&self, provider: &str) -> Option<SignInProgress> {
        self.sign_ins.progress(provider)
    }

    /// Whether the agent is signing in.
    pub fn is_signing_in(&self, provider: &str) -> bool {
        self.sign_ins.progress(provider).is_some()
    }

    /// Cancels the agent's sign-in (the settings page's Cancel). Says whether one was running.
    /// [`ModuleHost::sign_in`] returns `AgentError::Cancelled` once the module has stopped, or a
    /// few seconds later if it doesn't.
    pub fn cancel_sign_in(&self, provider: &str) -> bool {
        self.sign_ins.cancel(provider)
    }

    /// What opens sign-in pages in the default browser (Bruk's UI). Without one, pages are only
    /// passed on, for the caller to show or open.
    pub fn set_browser_opener(&self, opener: Option<Arc<dyn BrowserOpener>>) {
        self.sign_ins.set_opener(opener);
    }

    pub fn sign_out(&self, provider: &str) -> Result<AuthStatus, HostError> {
        let agent = self.loaded(provider)?;
        self.call("signing out", || agent.provider.sign_out(&agent.ctx))
    }
}

fn info(agent: &LoadedAgent) -> AgentInfo {
    AgentInfo {
        module_id: agent.module_id.clone(),
        descriptor: agent.descriptor.clone(),
    }
}

impl Drop for ModuleHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

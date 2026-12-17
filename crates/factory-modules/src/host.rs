//! The module host: loading modules, their lifecycle (turning them on and off included), and
//! calls into them that aren't sessions (status, settings pages and panes, installing, signing
//! in).

mod private_action;
mod secret_providers;

use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use factory_config::{bruk_home::BrukHome, profile::Profile};
use factory_module_api::{
    AgentProviderId, CancelToken, HostInfo, HostServices, IssueSourceId, Module, ModuleContext,
    ModuleError, ModuleId, ModuleManifest, ModuleSettingsHandler, ProgressReport, ProgressSink,
    ProviderLogins,
    agent::{
        AccountRef, AgentDescriptor, AgentProvider, AgentStatus, AuthEventSink, AuthStatus,
        InstallRequest, InstallStatus, LoginOwnership, SignInRequest,
    },
    commands::CommandHandler,
    definitions::DefinitionBundle,
    services::{SettingsScope, StorageError, diagnostic_id},
    settings::{FieldKind, SelectChoice, SettingActionOutcome, SettingsMap, SettingsSchema},
    views::ViewProvider,
};
use factory_secrets::{HandledSecrets, MemoryStore, SecretRedactor, SecretStore};

#[cfg(any(test, feature = "testing"))]
use crate::FakeClock;
use crate::{
    HostError,
    approval::PermissionBroker,
    bruk_mcp::{BrukMcpHost, McpRelay},
    clock::SharedClock,
    environment::{HostEnvironmentService, SessionEnvRegistry},
    gate::{Gate, Gated},
    http::{HostHttpService, HttpTransport, UreqTransport},
    issues::{LoadedIssueSource, collect_issue_sources},
    lock,
    log::{ActiveRedactors, HostLogService},
    notification::{HostNotificationService, NotificationCenter, NotificationSink, SetupItem},
    process::{HostProcessService, ProcessTracker},
    secrets::{HostSecretsService, PickedSecrets},
    session::SessionInner,
    settings::{MemorySettings, ModuleSettings, SettingsBackend, SqliteSettings},
    sign_in::{self, BrowserOpener, SignInProgress, SignIns},
    steps::{LoadedStepType, collect_step_types},
    storage::HostStorageService,
    views::{HostUiRefreshService, HostWorkspaceService, ViewCenter},
    workspace::{self, AgentFiles, CopiesDir, LiveCopies},
};

/// How long shutting down waits for the throwaway copies of read-only sessions to be removed
/// (BRUK-150): the ones it doesn't get to are swept at the next launch.
pub(crate) const COPY_REMOVAL_WAIT: Duration = Duration::from_secs(3);

/// Runs `f`, turning a panic in module code into an error so one module can't take Bruk down.
pub(crate) fn guard<T>(what: &str, f: impl FnOnce() -> T) -> Result<T, ModuleError> {
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|_| ModuleError::other(format!("the module panicked while {what}")))
}

/// How to set up a [`ModuleHost`].
pub struct ModuleHostConfig {
    provider_logins: ProviderLogins,
    modules_dir: PathBuf,
    app_version: String,
    settings: Arc<dyn SettingsBackend>,
    secret_store: Arc<dyn SecretStore>,
    secret_namespace: String,
    transport: Option<Arc<dyn HttpTransport>>,
    sign_in_stop_grace: Duration,
    /// What sign-ins, and sessions' quiet timeouts, read their timeouts by.
    clock: SharedClock,
    /// Where the host's throwaway copies go ([`CopiesDir`]).
    copies_dir: PathBuf,
    picked_secrets: Option<Arc<dyn PickedSecrets>>,
    tool_path: Option<Arc<[PathBuf]>>,
    mcp_relay: Option<McpRelay>,
    app_redactor: Option<Arc<SecretRedactor>>,
    handled_secrets: Option<Arc<HandledSecrets>>,
}

impl ModuleHostConfig {
    /// Modules keep their files under `modules_dir` (`<Bruk home>/modules`). Settings and secrets
    /// are kept in memory until [`ModuleHostConfig::with_settings`] and
    /// [`ModuleHostConfig::with_secret_store`] say otherwise.
    pub fn new(modules_dir: impl Into<PathBuf>) -> Self {
        let modules_dir = modules_dir.into();
        factory_types::self_host::modules(&modules_dir);
        Self {
            provider_logins: ProviderLogins::Isolated,
            copies_dir: modules_dir.join(".bruk-copies"),
            modules_dir,
            app_version: factory_types::BRUK_APP_VERSION.to_owned(),
            settings: Arc::new(MemorySettings::new()),
            secret_store: Arc::new(MemoryStore::new()),
            secret_namespace: "memory".to_owned(),
            transport: None,
            sign_in_stop_grace: sign_in::STOP_GRACE,
            clock: SharedClock::default(),
            picked_secrets: None,
            tool_path: None,
            mcp_relay: None,
            app_redactor: None,
            handled_secrets: None,
        }
    }

    /// Open settings only while holding the same profile as the main connection.
    pub fn for_profile(profile: &Profile) -> Result<Self, StorageError> {
        let settings = SqliteSettings::for_profile(profile)?;
        let mut config = Self::new(profile.home().modules_dir()).with_settings(Arc::new(settings));
        config.provider_logins = if profile.is_fresh() {
            ProviderLogins::Private
        } else {
            ProviderLogins::Shared
        };
        Ok(config)
    }

    /// Headless fixtures that exercise the guarded desktop path still use only fakes.
    #[must_use]
    pub fn isolated(mut self) -> Self {
        self.provider_logins = ProviderLogins::Isolated;
        self
    }

    /// For explicit headless fixtures with their own database path. No live providers.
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

    /// Where modules read the secrets of Bruk's that people picked for them (secret picker
    /// fields). Without it, modules can't read picked secrets.
    #[must_use]
    pub fn with_picked_secrets(mut self, picked: Arc<dyn PickedSecrets>) -> Self {
        self.picked_secrets = Some(picked);
        self
    }

    /// A redactor for Bruk's own secrets, removed from everything modules log and post from the
    /// moment they load: the app passes one for the credentials in its environment
    /// ([`internal_credentials_redactor`](crate::internal_credentials_redactor)), which built-in
    /// modules could read, since they run in Bruk's process. See [`ModuleHost::set_app_redactor`].
    #[must_use]
    pub fn with_app_redactor(mut self, redactor: Arc<SecretRedactor>) -> Self {
        self.app_redactor = Some(redactor);
        self
    }

    /// The app secrets Bruk has read, which its secret resolvers add to as they read them: each is
    /// removed from everything modules log and post, from the moment it's read until Bruk quits.
    #[must_use]
    pub fn with_handled_secrets(mut self, handled: Arc<HandledSecrets>) -> Self {
        self.handled_secrets = Some(handled);
        self
    }

    /// The folders modules look tools up in (`ProcessService::login_shell_path`), in place of
    /// the login shell's `PATH`: for isolated tests, where `gh` and the like come from a folder
    /// of fakes. Module processes still get Bruk's own `PATH`.
    #[must_use]
    pub fn with_tool_path(mut self, path: impl IntoIterator<Item = PathBuf>) -> Self {
        self.tool_path = Some(path.into_iter().collect());
        self
    }

    /// How agents start the relay to Bruk's own MCP server, for sessions given tools of Bruk's
    /// ([`SessionRequest::with_bruk_tools`](crate::SessionRequest::with_bruk_tools)): the app
    /// passes [`McpRelay::current_exe`] when its binary answers as one. Without one, such a session
    /// opens without them, with a warning that subagents aren't available.
    #[must_use]
    pub fn with_mcp_relay(mut self, relay: McpRelay) -> Self {
        self.mcp_relay = Some(relay);
        self
    }

    #[must_use]
    pub fn with_app_version(mut self, app_version: impl Into<String>) -> Self {
        self.app_version = app_version.into();
        self
    }

    #[cfg(any(test, feature = "testing"))]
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

    /// Reads sign-ins' timeouts, and the grace after them, by `clock` rather than the system's
    /// clock, for tests: a sign-in times out once the clock has been moved on past its timeout. So
    /// do the quiet timeouts of the sessions the host opens from requests given no clock of their
    /// own ([`SessionRequest::with_clock`](crate::SessionRequest::with_clock)), and the subagents
    /// opened from clones of them: a test of a step's or a chat's quiet timeout gives it to the
    /// host it runs on. Native module restart delays and the five-minute attempt window also
    /// advance on this clock.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_clock(mut self, clock: FakeClock) -> Self {
        self.clock = clock.into();
        self
    }

    /// Where the host's throwaway copies go, and the place it sweeps of those that hosts that
    /// have ended left, for tests that prepare their own fixture.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_copies_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.copies_dir = dir.into();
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
    pub(crate) secret_store: Arc<dyn SecretStore>,
    pub(crate) secret_namespace: String,
    /// Permission questions waiting for people, across sessions.
    pub(crate) permissions: Arc<PermissionBroker>,
    pub(crate) transport: Arc<dyn HttpTransport>,
    picked_secrets: Option<Arc<dyn PickedSecrets>>,
    tool_path: Option<Arc<[PathBuf]>>,
    /// What Bruk's window registered for modules' views: where requests to draw one again go, and
    /// what the window shows.
    pub(crate) views: Arc<ViewCenter>,
    /// The sockets of Bruk's own MCP server, one for each session given tools of Bruk's.
    pub(crate) bruk_mcp: BrukMcpHost,
}

/// Only the host can associate an invocation with a project. The module
/// receives just the public context. Cloning it cannot extend this lease.
#[derive(Clone)]
pub(crate) struct HostContext {
    pub(crate) base: ModuleContext,
    picks: Arc<PickerAccess>,
    gate: Arc<Gate>,
    pub(crate) environments: Arc<SessionEnvRegistry>,
    _project: Option<Arc<()>>,
}

struct PickerAccess {
    settings: Arc<dyn SettingsBackend>,
    secrets: HostSecretsService,
}

impl std::ops::Deref for HostContext {
    type Target = ModuleContext;

    fn deref(&self) -> &ModuleContext {
        &self.base
    }
}

impl HostContext {
    pub(crate) fn disconnected(&self) -> Option<&CancelToken> {
        self.gate.disconnected()
    }

    pub(crate) fn check_active(&self) -> Result<(), ModuleError> {
        self.gate.active().map_err(ModuleError::denied)
    }

    pub(crate) fn check_process_access(
        &self,
    ) -> Result<(), factory_module_api::services::ProcessError> {
        self.gate
            .authorize(factory_module_api::CapabilityRequest::Process)
            .map_err(|reason| factory_module_api::services::ProcessError::Denied { reason })
    }

    // Rebuild only the two mutable services. Installer storage, process
    // tracking, permission gates and all redactors belong to the module.
    fn bind_account(&mut self, account: AccountRef, settings_id: &ModuleId) {
        let mut services = self.services().clone();
        if !account.is_legacy() {
            let settings = ModuleSettings::new(settings_id.clone(), self.picks.settings.clone());
            let secrets = self
                .picks
                .secrets
                .clone()
                .for_account(account.id(), settings_id);
            self.picks = Arc::new(PickerAccess {
                settings: self.picks.settings.clone(),
                secrets: secrets.clone(),
            });
            services = services
                .with_settings(Arc::new(Gated::new(Arc::new(settings), self.gate.clone())))
                .with_secrets(Arc::new(Gated::new(Arc::new(secrets), self.gate.clone())));
        }
        self.base = ModuleContext::new(self.module_id().clone(), self.host().clone(), services)
            .with_account(account, false);
    }

    pub(crate) fn for_project(&self, project: Option<u64>) -> Self {
        let Some(project) = project else {
            return self.clone();
        };
        let lease = Arc::new(());
        let secrets = self
            .picks
            .secrets
            .clone()
            .with_bindings(self.picks.settings.clone(), SettingsScope::Project(project));
        let scoped = Gated::new(Arc::new(secrets), self.gate.clone()).while_picking_for(&lease);
        let services = self.services().clone().with_secrets(Arc::new(scoped));
        let mut base = ModuleContext::new(self.module_id().clone(), self.host().clone(), services);
        if let Some(account) = self.account() {
            base = base.with_account(account.clone(), self.automatic());
        }
        Self {
            base,
            picks: self.picks.clone(),
            gate: self.gate.clone(),
            environments: self.environments.clone(),
            _project: Some(lease),
        }
    }
}

impl Shared {
    /// The context a module gets: its id, the host's facts, and every service behind a check of
    /// the capabilities its manifest asks for.
    fn context_for(&self, manifest: &ModuleManifest, gate: Arc<Gate>) -> HostContext {
        let id = manifest.id.clone();
        let storage = Arc::new(HostStorageService::new(&self.modules_dir, &id));
        // A new process for the same module must never redeem tokens from
        // its predecessor, even if an interrupted session is still closing.
        let environments = if gate.external() {
            SessionEnvRegistry::new()
        } else {
            self.sessions.clone()
        };
        let process = HostProcessService::new(
            id.clone(),
            environments.clone(),
            Arc::clone(&self.processes),
        )
        .with_tool_path(self.tool_path.clone());
        let http = HostHttpService::new(
            id.clone(),
            gate.clone(),
            Arc::clone(&storage),
            Arc::clone(&self.transport),
        );
        let settings = ModuleSettings::new(id.clone(), Arc::clone(&self.settings));
        let environment = HostEnvironmentService::new(id.clone(), environments.clone());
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
        )
        .with_picked(self.picked_secrets.clone())
        .with_bindings(self.settings.clone(), SettingsScope::Global);
        let picks = Arc::new(PickerAccess {
            settings: self.settings.clone(),
            secrets: secrets.clone(),
        });
        let workspace =
            HostWorkspaceService::new(Arc::clone(&self.views), Arc::clone(&self.redactors));
        let ui_refresh = HostUiRefreshService::new(
            id.clone(),
            manifest
                .contributions
                .views
                .iter()
                .map(|view| view.id.clone()),
            Arc::clone(&self.views),
        );
        let services = HostServices::unavailable()
            .with_process(Arc::new(Gated::new(Arc::new(process), gate.clone())))
            .with_storage(Arc::new(Gated::new(storage, gate.clone())))
            .with_http(Arc::new(Gated::new(Arc::new(http), gate.clone())))
            .with_settings(Arc::new(Gated::new(Arc::new(settings), gate.clone())))
            .with_environment(Arc::new(Gated::new(Arc::new(environment), gate.clone())))
            .with_log(Arc::new(Gated::new(
                Arc::new(HostLogService::new(&id, Arc::clone(&self.redactors))),
                gate.clone(),
            )))
            .with_notifications(Arc::new(Gated::new(Arc::new(notifications), gate.clone())))
            .with_secrets(Arc::new(Gated::new(Arc::new(secrets), gate.clone())))
            .with_workspace(Arc::new(Gated::new(Arc::new(workspace), gate.clone())))
            .with_ui_refresh(Arc::new(Gated::new(Arc::new(ui_refresh), gate.clone())));
        HostContext {
            base: ModuleContext::new(id, self.host_info.clone(), services),
            picks,
            gate,
            environments,
            _project: None,
        }
    }
}

/// Work in a module that turning it off waits for: sessions opening, installs, sign-ins, steps,
/// syncs and other issue source calls, commands, views and settings pane actions. Open sessions
/// are counted from the host's list of them.
#[derive(Default)]
pub(crate) struct ModuleActivity {
    busy: AtomicUsize,
}

/// One piece of [`ModuleActivity`], until it is dropped.
pub(crate) struct Busy(Arc<ModuleActivity>);

impl Busy {
    pub(crate) fn new(activity: &Arc<ModuleActivity>) -> Self {
        activity.busy.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(activity))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

/// An agent a loaded module provides.
#[derive(Clone)]
pub(crate) struct LoadedAgent {
    pub(crate) module_id: ModuleId,
    pub(crate) provider: Arc<dyn AgentProvider>,
    /// Asked for once, when the module loaded.
    pub(crate) descriptor: AgentDescriptor,
    pub(crate) ctx: HostContext,
    pub(crate) activity: Arc<ModuleActivity>,
    checks: Arc<Mutex<StatusChecks>>,
    // A running adapter must never keep using an earlier login after
    // this account signs out and back in.
    session_login: Option<u64>,
    pub(crate) settings_id: ModuleId,
}

/// A module the host registered: on, or turned off in Settings › Modules.
pub(crate) struct ModuleEntry {
    pub(crate) manifest: ModuleManifest,
    pub(crate) module: Arc<dyn Module>,
    pub(crate) ctx: HostContext,
    pub(crate) activity: Arc<ModuleActivity>,
    /// `None` while the module is off: it hasn't been initialised, or has been shut down.
    pub(crate) running: Mutex<Option<Running>>,
}

/// What a module that is on contributes besides its agents.
pub(crate) struct Running {
    // The registry only borrows this handler. Keeping it here avoids a
    // cycle through the module context's picked-secrets resolver.
    _provider: Option<Arc<dyn factory_module_api::secret_provider::SecretProvider>>,
    pub(crate) artifacts: Option<crate::artifacts::Registration>,
    pub(crate) exporter: Option<Arc<dyn factory_module_api::exporter::Exporter>>,
    settings: Option<Arc<dyn ModuleSettingsHandler>>,
    /// Its definitions (`definitions`), checked against its manifest; `None` when it has none.
    definitions: Option<DefinitionBundle>,
    /// What runs its commands (`command`), when it lists any.
    pub(crate) commands: Option<Arc<dyn CommandHandler>>,
    /// What draws its views, when it lists any.
    pub(crate) views: Option<Arc<dyn ViewProvider>>,
}

impl ModuleEntry {
    pub(crate) fn is_on(&self) -> bool {
        lock(&self.running).is_some()
    }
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

/// A module the host loaded, as Settings › Modules lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleInfo {
    pub manifest: ModuleManifest,
    /// Whether it is on. A module is on until people turn it off.
    pub enabled: bool,
    /// What its agents say about themselves, while it is on. Its manifest lists their ids either
    /// way.
    pub agents: Vec<AgentDescriptor>,
}

impl ModuleInfo {
    /// Whether the module has a settings pane (`settings.pane`).
    pub fn has_settings_pane(&self) -> bool {
        self.manifest.contributions.settings_pane
    }
}

/// A provider's cache belongs to this registration, even if a replacement
/// has the very same ID. Withdrawal retires any outstanding status checks.
#[derive(Default)]
struct StatusChecks {
    retired: bool,
    accounts: BTreeMap<String, AccountCheck>,
    // A legacy provider can only serve one account per profile. A provider
    // with mixed methods can reserve a single non-isolating login as well.
    shared: Option<String>,
}

#[derive(Default)]
struct AccountCheck {
    latest: u64,
    listed: Option<Vec<SelectChoice>>,
    signed_out: bool,
    removed: bool,
    ownership: LoginOwnership,
    method: Option<String>,
    login_generation: u64,
}

/// A reply that cannot be decoded after redaction must never be shown raw.
pub(crate) fn agent_reply<T: serde::Serialize + serde::de::DeserializeOwned>(
    redactors: &ActiveRedactors,
    value: T,
) -> Result<T, HostError> {
    redactors.try_redact_value(&value).ok_or_else(|| {
        HostError::Module(ModuleError::other(
            "Could not safely display the agent's reply.",
        ))
    })
}

impl LoadedAgent {
    pub(crate) fn account_id(&self) -> &str {
        self.ctx
            .account()
            .map_or_else(|| self.descriptor.id.as_str(), AccountRef::id)
    }

    fn bind(mut self, id: &str) -> Result<Self, HostError> {
        use sha2::{Digest, Sha256};
        let account = AccountRef::new(&self.descriptor.id, id)?;
        if !account.is_legacy() {
            // SettingsBackend keys are validated module IDs up to 64 bytes.
            // Include the module as well as the provider and account ID.
            let hash = Sha256::digest(format!("{}:{id}", self.module_id));
            self.settings_id = ModuleId::new(hex::encode(hash)).expect("sha256 in hex");
        }
        self.ctx.bind_account(account, &self.settings_id);
        if !self.descriptor.supports_accounts() && !self.removed() {
            self.reserve_shared()?;
        }
        Ok(self)
    }

    pub(crate) fn removed(&self) -> bool {
        lock(&self.checks)
            .accounts
            .get(self.account_id())
            .is_some_and(|c| c.removed)
    }

    pub(crate) fn reserve_shared(&self) -> Result<bool, HostError> {
        let mut checks = lock(&self.checks);
        let first = checks.shared.is_none();
        let current = checks
            .shared
            .get_or_insert_with(|| self.account_id().to_owned());
        if current != self.account_id() {
            return Err(ModuleError::denied(
                "This sign-in method can only be used by one account.",
            )
            .into());
        }
        Ok(first)
    }

    fn invalidate(&self, signed_out: bool, release: bool) {
        let mut checks = lock(&self.checks);
        if release && checks.shared.as_deref() == Some(self.account_id()) {
            checks.shared = None;
        }
        let check = checks
            .accounts
            .entry(self.account_id().to_owned())
            .or_default();
        check.latest = 0;
        check.login_generation = check.login_generation.wrapping_add(1);
        check.signed_out = signed_out;
        check.ownership = LoginOwnership::Unknown;
        check.method = None;
        check.listed = None;
    }

    pub(crate) fn needs_check(&self, automatic: bool) -> bool {
        let checks = lock(&self.checks);
        let check = checks.accounts.get(self.account_id());
        if check.is_some_and(|c| c.removed) {
            return false;
        }
        if automatic {
            return check.is_none_or(|c| c.ownership != LoginOwnership::Managed);
        }
        // On restart a mixed provider may already be using a non-isolating
        // method. Establish that reservation before opening a session.
        self.descriptor.supports_accounts()
            && self
                .descriptor
                .account_methods
                .iter()
                .any(|m| !m.independent)
            && check.is_none_or(|c| c.listed.is_none() && !c.signed_out)
    }

    fn settings_changed(&self) {
        let mut checks = lock(&self.checks);
        if let Some(c) = checks.accounts.get_mut(self.account_id()) {
            c.latest = 0;
            c.ownership = LoginOwnership::Unknown;
            c.method = None;
            c.listed = None;
        }
    }

    pub(crate) fn login_method(&self) -> Option<String> {
        lock(&self.checks)
            .accounts
            .get(self.account_id())?
            .method
            .clone()
    }

    pub(crate) fn check_dispatch(&self) -> Result<(), HostError> {
        let checks = lock(&self.checks);
        let check = checks.accounts.get(self.account_id());
        let denied = if checks.retired || check.is_some_and(|c| c.signed_out || c.removed) {
            Some("Sign back in to the selected account.")
        } else if self
            .session_login
            .is_some_and(|generation| generation != check.map_or(0, |c| c.login_generation))
        {
            Some("This session's login changed. Reopen it using the original account.")
        } else if self.ctx.automatic()
            && !check.is_some_and(|c| c.ownership == LoginOwnership::Managed)
        {
            Some("Automatic starts require a verified Bruk-managed login for the selected account.")
        } else {
            None
        };
        if let Some(message) = denied {
            return Err(factory_module_api::agent::AgentError::AuthRequired {
                message: message.into(),
            }
            .into());
        }
        Ok(())
    }

    pub(crate) fn for_session(
        mut self,
        provider: &AgentProviderId,
        automatic: bool,
    ) -> Result<Self, HostError> {
        if &self.descriptor.id != provider {
            return Err(ModuleError::invalid_input(
                "The selected account belongs to another provider.",
            )
            .into());
        }
        if automatic {
            let account = self.ctx.account().expect("account bound by host").clone();
            self.ctx.base = self.ctx.base.clone().with_account(account, true);
        }
        self.session_login = Some(
            lock(&self.checks)
                .accounts
                .get(self.account_id())
                .map_or(0, |c| c.login_generation),
        );
        self.check_dispatch()?;
        Ok(self)
    }

    fn check_status(&self, redactors: &ActiveRedactors) -> Result<AgentStatus, HostError> {
        guard("checking the agent's status", || {
            self.provider.status(&self.ctx)
        })
        .and_then(|result| result)
        .map_err(|err| HostError::Module(redactors.redact_value(err)))
        .and_then(|status| agent_reply(redactors, status))
    }

    /// Check freshness and update the model cache in one critical section.
    pub(crate) fn note_status(
        &self,
        generation: u64,
        result: &mut Result<AgentStatus, HostError>,
    ) -> bool {
        let mut checks = lock(&self.checks);
        if checks.retired {
            return false;
        }
        let StatusChecks {
            accounts, shared, ..
        } = &mut *checks;
        let Some(check) = accounts.get_mut(self.account_id()) else {
            return false;
        };
        if check.latest != generation || check.removed {
            return false;
        }
        if let Ok(status) = result {
            if self.descriptor.supports_accounts() {
                let exclusive = matches!(&status.auth, AuthStatus::SignedIn { method_id: Some(id), .. }
                    if self.descriptor.account_method(id).is_some_and(|m| !m.independent));
                if exclusive
                    && shared.get_or_insert_with(|| self.account_id().to_owned())
                        != self.account_id()
                {
                    status.auth = AuthStatus::needs_sign_in(
                        "This login is already used by another account. Choose an independent sign-in.",
                        [],
                    );
                } else if !exclusive
                    && shared.as_deref() == Some(self.account_id())
                    && status.auth.is_signed_in()
                {
                    *shared = None;
                }
            }
            check.listed = Some(status.available_models.clone());
            if !check.signed_out && status.auth.is_signed_out() {
                check.login_generation = check.login_generation.wrapping_add(1);
            }
            check.signed_out = status.auth.is_signed_out();
            check.ownership = self.descriptor.login_ownership(&status.auth);
            check.method = match &status.auth {
                AuthStatus::SignedIn { method_id, .. } => method_id.clone(),
                _ => None,
            };
        } else {
            check.ownership = LoginOwnership::Unknown;
            check.method = None;
        }
        true
    }
}

/// A module's settings pane, ready to be called.
struct Pane {
    ctx: ModuleContext,
    api_version: factory_module_api::ApiVersion,
    handler: Arc<dyn ModuleSettingsHandler>,
    _busy: Busy,
}

/// Loads Bruk's modules and stands between them and the rest of Bruk.
///
/// The runner, chats and settings pages reach agents only through the host: it opens sessions
/// ([`ModuleHost::open_session`]) and wraps them in Bruk's redaction and permission policy, and
/// routes status, settings, install and sign-in calls to the module that provides each agent.
/// Settings › Modules lists the modules ([`ModuleHost::module_infos`]), turns them on and off
/// ([`ModuleHost::set_module_enabled`]) and draws their settings panes
/// ([`ModuleHost::module_settings_schema`]).
/// Every call into a module may block; make them from worker threads, never the UI thread.
pub struct ModuleHost {
    secret_providers: Arc<secret_providers::Registry>,
    pub(crate) artifact_grants: Arc<crate::artifacts::Grants>,
    pub telemetry: crate::telemetry::Telemetry,
    pub(crate) native: crate::native::Processes,
    pub(crate) registry: crate::native::Registry,
    pub(crate) shared: Arc<Shared>,
    pub(crate) modules: Vec<Arc<ModuleEntry>>,
    failures: Vec<ModuleFailure>,
    /// The agents of the modules that are on.
    agents: RwLock<BTreeMap<AgentProviderId, LoadedAgent>>,
    /// The issue sources (`issues.backend`) of the modules that are on.
    issue_sources: RwLock<BTreeMap<IssueSourceId, LoadedIssueSource>>,
    /// The step types (`step.type`) of the modules that are on, by `<module id>/<step type id>`.
    step_types: RwLock<BTreeMap<String, LoadedStepType>>,
    /// One module is turned on or off at a time.
    pub(crate) toggling: Mutex<()>,
    next_status: AtomicU64,
    sign_ins: SignIns,
    /// What the quiet timeouts of sessions given no clock of their own read
    /// ([`ModuleHostConfig::with_clock`]).
    pub(crate) clock: SharedClock,
    pub(crate) sessions: Mutex<Vec<Weak<SessionInner>>>,
    /// The files agents write in the folders their open sessions work in, deleted once no
    /// session writes them there (BRUK-139).
    pub(crate) agent_files: Arc<AgentFiles>,
    /// Where the host's throwaway copies go, in a folder of its own.
    pub(crate) copies_dir: CopiesDir,
    /// The throwaway copies of read-only sessions that haven't gone yet, removed as the host shuts
    /// down at the latest (BRUK-150).
    pub(crate) copies: LiveCopies,
    pub(crate) shut_down: AtomicBool,
    /// Fires when the host shuts down, cancelling the commands still running.
    pub(crate) quit: CancelToken,
}

impl ModuleHost {
    /// Starts a host with Bruk's built-in modules.
    pub fn start_builtin(config: ModuleHostConfig) -> Self {
        Self::start_with_keychain(config, crate::builtin_modules())
    }

    /// Start the app with the profile's scoped platform store. Tests can
    /// supply their own other modules without replacing this destination.
    pub fn start_with_keychain(config: ModuleHostConfig, modules: Vec<Arc<dyn Module>>) -> Self {
        let keychain: Arc<dyn Module> = Arc::new(factory_secrets::KeychainModule::new(
            config.secret_store.clone(),
            config.secret_namespace.clone(),
        ));
        Self::start_modules(config, modules, Some(keychain))
    }

    /// Starts a host and loads `modules` in order. A module that fails to load is left out and
    /// listed in [`ModuleHost::failures`]; the others load regardless.
    ///
    /// Loading checks the manifest and its API version, gives the module its context and calls
    /// [`Module::init`], then checks that the agents it returns are exactly the ones its manifest
    /// lists and that no other module already provides them, that it returns a settings handler
    /// exactly when its manifest lists a settings pane, that the definitions it returns are
    /// exactly the ones its manifest lists, that the issue sources it returns are exactly the
    /// ones its manifest lists and no other module already provides them, that the step types it
    /// returns are exactly the ones its manifest lists, each with a valid descriptor and a form
    /// that edits only its inputs, that it returns a command handler exactly when its manifest
    /// lists commands, and a view provider exactly when it lists views. A module people turned
    /// off is checked as far as its manifest and kept, but not initialised until it is turned on.
    pub fn start(config: ModuleHostConfig, modules: Vec<Arc<dyn Module>>) -> Self {
        Self::start_modules(config, modules, None)
    }

    fn start_modules(
        config: ModuleHostConfig,
        modules: Vec<Arc<dyn Module>>,
        keychain: Option<Arc<dyn Module>>,
    ) -> Self {
        // What a host that has ended left of read-only sessions' throwaway copies goes first, so
        // that modules starting find the folders gone (BRUK-150). A running host's are left
        // alone, another Bruk's or this one's.
        let copies_dir = CopiesDir::new(config.copies_dir);
        let swept = workspace::sweep_left_over_copies(&copies_dir);
        if swept > 0 {
            log::info!(target: "bruk::modules", "host.copies_swept count={swept}");
        }
        let transport = config
            .transport
            .unwrap_or_else(|| Arc::new(UreqTransport::new(&config.app_version)));
        let disabled = config.settings.disabled_modules().unwrap_or_else(|err| {
            log::warn!(target: "bruk::modules", "module_state.load_failed error={err}");
            BTreeSet::new()
        });
        let bruk_mcp = BrukMcpHost::new(config.mcp_relay, config.app_version.clone());
        // Bruk's own secrets are removed from what modules say from the moment they load.
        let redactors = ActiveRedactors::new();
        redactors.set_app(config.app_redactor);
        redactors.set_handled(config.handled_secrets);
        let telemetry = crate::telemetry::Telemetry::with_redactors(
            &config.app_version,
            &config.modules_dir,
            config.clock.clone(),
            redactors.clone(),
        );
        let shared = Arc::new(Shared {
            host_info: HostInfo::new(config.app_version)
                .with_provider_logins(config.provider_logins),
            modules_dir: config.modules_dir,
            sessions: SessionEnvRegistry::new(),
            processes: Arc::new(ProcessTracker::default()),
            redactors,
            notifications: NotificationCenter::new(),
            settings: config.settings,
            secret_store: config.secret_store,
            secret_namespace: config.secret_namespace,
            permissions: PermissionBroker::new(),
            transport,
            picked_secrets: config.picked_secrets,
            tool_path: config.tool_path,
            views: ViewCenter::new(),
            bruk_mcp,
        });
        let mut host = Self {
            secret_providers: Arc::default(),
            artifact_grants: Arc::new(crate::artifacts::Grants::new(shared.settings.as_ref())),
            telemetry,
            native: Default::default(),
            registry: Default::default(),
            shared,
            modules: Vec::new(),
            failures: Vec::new(),
            agents: RwLock::default(),
            issue_sources: RwLock::default(),
            step_types: RwLock::default(),
            toggling: Mutex::default(),
            next_status: AtomicU64::new(1),
            sign_ins: SignIns::new(config.sign_in_stop_grace, config.clock.clone()),
            clock: config.clock,
            sessions: Mutex::new(Vec::new()),
            agent_files: Arc::default(),
            copies_dir,
            copies: LiveCopies::default(),
            shut_down: AtomicBool::new(false),
            quit: CancelToken::new(),
        };
        for (module, platform) in modules
            .into_iter()
            .map(|m| (m, false))
            .chain(keychain.map(|m| (m, true)))
        {
            if let Err(failure) = host.load(module, &disabled, platform) {
                log::warn!(
                    target: "bruk::modules",
                    "module.failed id={} error={}",
                    failure
                        .module_id
                        .as_ref()
                        .map_or("?", ModuleId::as_str),
                    failure.error.kind()
                );
                host.failures.push(failure);
            }
        }
        host.restore_telemetry();
        host
    }

    fn load(
        &mut self,
        module: Arc<dyn Module>,
        disabled: &BTreeSet<ModuleId>,
        platform: bool,
    ) -> Result<(), ModuleFailure> {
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
        if id.as_str() == factory_secrets::KEYCHAIN_MODULE && !platform {
            return Err(fail(ModuleError::InvalidManifest {
                message: "This module ID is reserved for Keychain.".into(),
            }));
        }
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

        let entry = ModuleEntry {
            ctx: self
                .shared
                .context_for(&manifest, Gate::new(&manifest, None)),
            manifest,
            module,
            activity: Arc::default(),
            running: Mutex::new(None),
        };
        if disabled.contains(&id)
            || ((entry.manifest.contributions.exporter.is_some()
                || entry.manifest.contributions.artifact_exporter.is_some())
                && !self
                    .shared
                    .settings
                    .explicitly_enabled(&id)
                    .unwrap_or(false))
        {
            log::info!(
                target: "bruk::modules",
                "module.off id={id} version={}",
                entry.manifest.version
            );
        } else {
            self.turn_on(&entry, || {}).map_err(fail)?;
        }
        self.modules.push(Arc::new(entry));
        Ok(())
    }

    /// Initialises a module and adds what it contributes.
    pub(crate) fn turn_on(
        &self,
        entry: &ModuleEntry,
        publish: impl FnOnce(),
    ) -> Result<(), ModuleError> {
        let manifest = &entry.manifest;
        let id = &manifest.id;
        guard("starting", || entry.module.init(&entry.ctx)).and_then(|result| result)?;
        let contributions = self.collect_agents(entry).and_then(|agents| {
            Ok((
                agents,
                self.collect_settings_handler(entry)?,
                Self::collect_definitions(entry)?,
                self.collect_issue_sources(entry)?,
                Self::collect_step_types(entry)?,
                Self::collect_command_handler(entry)?,
                Self::collect_view_provider(entry)?,
                crate::artifacts::Registration::collect(entry)?,
                secret_providers::collect(entry)?,
                {
                    let exporter = guard("listing its exporter", || entry.module.exporter())?;
                    if exporter.is_some() != manifest.contributions.exporter.is_some() {
                        return Err(ModuleError::InvalidManifest {
                            message: format!(
                                "module `{id}` did not match its exporter declaration"
                            ),
                        });
                    }
                    exporter
                },
            ))
        });
        let (
            agents,
            settings,
            definitions,
            sources,
            step_types,
            commands,
            views,
            artifacts,
            provider,
            exporter,
        ) = match contributions {
            Ok(contributions) => contributions,
            Err(error) => {
                let _ = guard("shutting down", || entry.module.shutdown());
                return Err(error);
            }
        };
        log::info!(
            target: "bruk::modules",
            "module.loaded id={id} version={} api={} agents=[{}] settings_pane={} definitions={} issue_sources=[{}] step_types=[{}] commands={} menu_items={} toolbar_items={} statusbar_items={} views={}",
            manifest.version,
            manifest.api_version,
            agents
                .iter()
                .map(|agent| agent.descriptor.id.as_str())
                .collect::<Vec<_>>()
                .join(","),
            settings.is_some(),
            definitions.as_ref().map_or(0, DefinitionBundle::len),
            sources
                .iter()
                .map(|source| source.info.descriptor.id.as_str())
                .collect::<Vec<_>>()
                .join(","),
            step_types
                .iter()
                .map(LoadedStepType::uses)
                .collect::<Vec<_>>()
                .join(","),
            manifest.contributions.commands.len(),
            manifest.contributions.menu_items.len(),
            manifest.contributions.toolbar_items.len(),
            manifest.contributions.statusbar_items.len(),
            manifest.contributions.views.len()
        );
        let mut map = self.agents_mut();
        let mut source_map = self.issue_sources_mut();
        let mut step_map = self.step_types_mut();
        for agent in agents {
            map.insert(agent.descriptor.id.clone(), agent);
        }
        for source in sources {
            source_map.insert(source.info.descriptor.id.clone(), source);
        }
        for step_type in step_types {
            step_map.insert(step_type.uses().to_owned(), step_type);
        }
        *lock(&entry.running) = Some(Running {
            _provider: provider.clone(),
            artifacts,
            exporter,
            settings,
            definitions,
            commands,
            views,
        });
        // Keep all three contribution maps locked until the registry also
        // exposes the entry. Publishing performs no module calls.
        publish();
        drop((map, source_map, step_map));
        if let Some(provider) = provider {
            self.secret_providers
                .register(entry, &provider, self.shared.redactors.clone());
            self.shared.notifications.secret_providers_changed();
        }
        Ok(())
    }

    /// The module's view provider, which it returns exactly when its manifest lists views.
    fn collect_view_provider(
        entry: &ModuleEntry,
    ) -> Result<Option<Arc<dyn ViewProvider>>, ModuleError> {
        let id = &entry.manifest.id;
        let provider = guard("listing its views", || entry.module.view_provider())?;
        match (
            entry.manifest.contributions.views.is_empty(),
            provider.is_some(),
        ) {
            (false, false) => Err(ModuleError::InvalidManifest {
                message: format!("module `{id}` lists views but doesn't return a view provider"),
            }),
            (true, true) => Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{id}` returns a view provider, but its manifest lists no views"
                ),
            }),
            _ => Ok(provider),
        }
    }

    /// The module's command handler, which it returns exactly when its manifest lists commands.
    fn collect_command_handler(
        entry: &ModuleEntry,
    ) -> Result<Option<Arc<dyn CommandHandler>>, ModuleError> {
        let id = &entry.manifest.id;
        let handler = guard("listing its commands", || entry.module.command_handler())?;
        match (
            entry.manifest.contributions.commands.is_empty(),
            handler.is_some(),
        ) {
            (false, false) => Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{id}` lists commands but doesn't return a command handler"
                ),
            }),
            (true, true) => Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{id}` returns a command handler, but its manifest lists no commands"
                ),
            }),
            _ => Ok(handler),
        }
    }

    /// The module's definitions, once they're checked against its manifest; `None` when it has
    /// none.
    fn collect_definitions(entry: &ModuleEntry) -> Result<Option<DefinitionBundle>, ModuleError> {
        let manifest = &entry.manifest;
        let definitions = guard("listing its definitions", || entry.module.definitions())?;
        manifest
            .contributions
            .definitions
            .check(&manifest.id, definitions.as_ref())?;
        Ok(definitions.filter(|bundle| !bundle.is_empty()))
    }

    fn collect_agents(&self, entry: &ModuleEntry) -> Result<Vec<LoadedAgent>, ModuleError> {
        let invalid = |message: String| ModuleError::InvalidManifest { message };
        let manifest = &entry.manifest;
        let id = &manifest.id;
        let providers = guard("listing its agents", || entry.module.agent_providers())?;
        let mut declared: BTreeSet<&AgentProviderId> =
            manifest.contributions.agent_providers.iter().collect();
        let mut agents: Vec<LoadedAgent> = Vec::new();
        for provider in providers {
            let descriptor = guard("describing an agent", || provider.descriptor())?;
            // Redacting in place could change an ID or a workspace path.
            if self.shared.redactors.try_redact_value(&descriptor).as_ref() != Some(&descriptor) {
                return Err(invalid(format!(
                    "module `{id}` returned sensitive agent metadata"
                )));
            }
            let mut methods = BTreeSet::new();
            if descriptor
                .account_methods
                .iter()
                .any(|m| m.id.trim().is_empty() || !methods.insert(&m.id))
            {
                return Err(invalid(format!(
                    "module `{id}` declared an invalid or repeated sign-in method"
                )));
            }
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
            if let Some(other) = self.agents_ref().get(&agent) {
                return Err(invalid(format!(
                    "module `{id}` provides the agent `{agent}`, which module `{}` already provides",
                    other.module_id
                )));
            }
            agents.push(LoadedAgent {
                module_id: id.clone(),
                provider,
                descriptor,
                ctx: entry.ctx.clone(),
                activity: Arc::clone(&entry.activity),
                checks: Arc::default(),
                session_login: None,
                settings_id: id.clone(),
            });
        }
        if let Some(missing) = declared.into_iter().next() {
            return Err(invalid(format!(
                "module `{id}` lists agent provider `{missing}` but doesn't return it"
            )));
        }
        Ok(agents)
    }

    fn collect_settings_handler(
        &self,
        entry: &ModuleEntry,
    ) -> Result<Option<Arc<dyn ModuleSettingsHandler>>, ModuleError> {
        let id = &entry.manifest.id;
        let handler = guard("listing its settings pane", || {
            entry.module.settings_handler()
        })?;
        match (
            entry.manifest.contributions.settings_pane,
            handler.is_some(),
        ) {
            (true, false) => Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{id}` lists a settings pane but doesn't return a settings handler"
                ),
            }),
            (false, true) => Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{id}` returns a settings handler, but its manifest doesn't list a settings pane"
                ),
            }),
            _ => Ok(handler),
        }
    }

    fn collect_issue_sources(
        &self,
        entry: &ModuleEntry,
    ) -> Result<Vec<LoadedIssueSource>, ModuleError> {
        let manifest = &entry.manifest;
        let providers = guard("listing its issue sources", || entry.module.issue_sources())?;
        let loaded = self.issue_sources_ref();
        collect_issue_sources(
            &manifest.id,
            &manifest.name,
            &manifest.contributions.issue_sources,
            providers,
            &entry.ctx,
            &entry.activity,
            |id| loaded.get(id).map(|source| source.info.module_id.clone()),
        )
    }

    fn collect_step_types(entry: &ModuleEntry) -> Result<Vec<LoadedStepType>, ModuleError> {
        let manifest = &entry.manifest;
        let handlers = guard("listing its step types", || entry.module.step_handlers())?;
        collect_step_types(
            &manifest.id,
            &manifest.name,
            &manifest.contributions.step_types,
            handlers,
            &entry.ctx,
            &entry.activity,
        )
    }

    pub(crate) fn step_types_ref(&self) -> RwLockReadGuard<'_, BTreeMap<String, LoadedStepType>> {
        self.step_types
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn step_types_mut(&self) -> RwLockWriteGuard<'_, BTreeMap<String, LoadedStepType>> {
        self.step_types
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn issue_sources_ref(
        &self,
    ) -> RwLockReadGuard<'_, BTreeMap<IssueSourceId, LoadedIssueSource>> {
        self.issue_sources
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn issue_sources_mut(
        &self,
    ) -> RwLockWriteGuard<'_, BTreeMap<IssueSourceId, LoadedIssueSource>> {
        self.issue_sources
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn is_shut_down(&self) -> bool {
        self.shut_down.load(Ordering::SeqCst)
    }

    fn agents_ref(&self) -> RwLockReadGuard<'_, BTreeMap<AgentProviderId, LoadedAgent>> {
        self.agents
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn agents_mut(&self) -> RwLockWriteGuard<'_, BTreeMap<AgentProviderId, LoadedAgent>> {
        self.agents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Services for a verified external peer. Drop its access by cancelling
    /// `disconnected` before closing or replacing the connection.
    pub fn external_context(
        &self,
        package: &crate::packages::Package,
        disconnected: CancelToken,
    ) -> Result<ModuleContext, StorageError> {
        Ok(self.external_host_context(package, disconnected)?.base)
    }

    pub(crate) fn external_host_context(
        &self,
        package: &crate::packages::Package,
        disconnected: CancelToken,
    ) -> Result<HostContext, StorageError> {
        if self.quit.is_cancelled()
            || disconnected.is_cancelled()
            || self.package_for_launch(package.id()).as_ref().ok() != Some(package)
        {
            return Err(StorageError::Denied {
                reason: "This package is no longer approved and active.".into(),
            });
        }
        let gate = Gate::new(
            package.manifest(),
            Some(crate::gate::ExternalAccess {
                settings: self.shared.settings.clone(),
                disconnected,
                quit: self.quit.clone(),
            }),
        );
        Ok(self.shared.context_for(package.manifest(), gate))
    }

    /// Read the active profile's static packages on a worker. Review and
    /// removal must work even when activation is disabled or has failed.
    pub fn discover_packages(&self) -> crate::packages::Discovery {
        crate::packages::discover(&self.shared.modules_dir)
    }

    pub(crate) fn entries(&self) -> Vec<Arc<ModuleEntry>> {
        let mut entries = self.modules.clone();
        entries.extend(self.registry.active());
        entries
    }

    /// Manifests of all installed modules, including inactive packages.
    pub fn modules(&self) -> Vec<ModuleManifest> {
        self.modules
            .iter()
            .map(|entry| entry.manifest.clone())
            .chain(
                self.registry
                    .infos()
                    .into_iter()
                    .map(|(manifest, _)| manifest),
            )
            .collect()
    }

    pub fn module_infos(&self) -> Vec<ModuleInfo> {
        let mut infos: Vec<_> = self.modules.iter().map(|e| self.info_of(e)).collect();
        for (manifest, entry) in self.registry.infos() {
            infos.push(match entry {
                Some(active) => self.info_of(&active),
                None => ModuleInfo {
                    manifest,
                    enabled: false,
                    agents: Vec::new(),
                },
            });
        }
        infos
    }

    pub fn module_info(&self, module: &str) -> Option<ModuleInfo> {
        self.module_infos()
            .into_iter()
            .find(|info| info.manifest.id.as_str() == module)
    }

    pub fn module_for_agent(&self, provider: &str) -> Option<ModuleInfo> {
        self.module_infos()
            .into_iter()
            .filter(|info| {
                info.manifest
                    .contributions
                    .agent_providers
                    .iter()
                    .any(|a| a.as_str() == provider)
            })
            .max_by_key(|info| info.enabled)
    }

    fn info_of(&self, entry: &ModuleEntry) -> ModuleInfo {
        let agents = self.agents_ref();
        ModuleInfo {
            manifest: entry.manifest.clone(),
            enabled: entry.is_on(),
            agents: entry
                .manifest
                .contributions
                .agent_providers
                .iter()
                .filter_map(|id| {
                    agents
                        .get(id)
                        .filter(|a| a.module_id == entry.manifest.id)
                        .map(|agent| agent.descriptor.clone())
                })
                .collect(),
        }
    }

    /// The definitions (`definitions`) of the modules that are on, in load order, each with the
    /// manifest of the module it comes from. A module that is off contributes none; one turned on
    /// or off changes what this returns, so catalogs read from it are read again.
    pub fn definitions(&self) -> Vec<(ModuleManifest, DefinitionBundle)> {
        self.entries()
            .iter()
            .filter_map(|entry| {
                lock(&entry.running)
                    .as_ref()
                    .and_then(|running| running.definitions.clone())
                    .map(|bundle| (entry.manifest.clone(), bundle))
            })
            .collect()
    }

    /// The modules that didn't load, and why.
    pub fn failures(&self) -> &[ModuleFailure] {
        &self.failures
    }

    /// Every agent the modules that are on provide.
    pub fn agents(&self) -> Vec<AgentInfo> {
        self.agents_ref().values().map(info).collect()
    }

    pub fn agent(&self, provider: &str) -> Option<AgentInfo> {
        self.agents_ref().get(provider).map(info)
    }

    /// Whether a module that is on provides `provider` (`"claude"`, `"codex"`,
    /// `"antigravity"`).
    pub fn provides(&self, provider: &str) -> bool {
        self.agents_ref().contains_key(provider)
    }

    pub(crate) fn loaded(&self, provider: &str) -> Result<LoadedAgent, HostError> {
        if self.shut_down.load(Ordering::SeqCst) {
            return Err(HostError::ShutDown);
        }
        let key = provider
            .split_once(':')
            .map_or(provider, |(owner, _)| owner);
        if let Some(agent) = self.agents_ref().get(key) {
            return agent.clone().bind(provider);
        }
        Err(self.missing_agent(key))
    }

    /// [`ModuleHost::loaded`], counting as work its module can't be turned off during until the
    /// [`Busy`] is dropped.
    pub(crate) fn loaded_busy(&self, id: &str) -> Result<(LoadedAgent, Busy), HostError> {
        let key = id.split_once(':').map_or(id, |(owner, _)| owner);
        let (agent, busy) = self.provider_busy(key)?;
        Ok((agent.bind(id)?, busy))
    }

    fn provider_busy(&self, provider: &str) -> Result<(LoadedAgent, Busy), HostError> {
        if self.shut_down.load(Ordering::SeqCst) {
            return Err(HostError::ShutDown);
        }
        // Counted while the agents are read, so turning the module off (which takes them away
        // while it checks for work) sees it.
        let agents = self.agents_ref();
        match agents.get(provider) {
            Some(agent) => Ok((agent.clone(), Busy::new(&agent.activity))),
            None => {
                drop(agents);
                Err(self.missing_agent(provider))
            }
        }
    }

    fn missing_agent(&self, provider: &str) -> HostError {
        if let Some(info) = self.module_for_agent(provider).filter(|info| !info.enabled) {
            return HostError::ModuleOff {
                module: info.manifest.name,
            };
        }
        HostError::UnknownAgent(
            AgentProviderId::new(provider)
                .unwrap_or_else(|_| AgentProviderId::from_static("unknown")),
        )
    }

    pub(crate) fn entry(&self, module: &str) -> Result<Arc<ModuleEntry>, HostError> {
        if self.shut_down.load(Ordering::SeqCst) {
            return Err(HostError::ShutDown);
        }
        self.entries()
            .into_iter()
            .find(|entry| entry.manifest.id.as_str() == module)
            .ok_or_else(|| {
                if self.is_native(module) {
                    HostError::ModuleOff {
                        module: module.to_owned(),
                    }
                } else {
                    HostError::UnknownModule(module.to_owned())
                }
            })
    }

    // -----------------------------------------------------------------------------------------
    // Turning modules on and off
    // -----------------------------------------------------------------------------------------

    /// Turns a module on or off (Settings › Modules), and keeps the choice for the next time
    /// Bruk starts.
    ///
    /// Turning a module on initialises it and adds its agents and settings pane, as loading does;
    /// if that fails, it stays off and the error says why. Turning it off takes them away, clears
    /// its Inbox › Setup items and shuts it down. It is refused ([`HostError::ModuleBusy`]) while
    /// one of its agents has a session open (a workflow step or chat turn) or is opening one,
    /// installing or signing in, or while the module runs a step, a sync or another call to its
    /// issue source, a command, a view or a settings pane action. Its settings are kept either
    /// way. Blocks; call it from a worker thread.
    pub fn set_module_enabled(&self, module: &str, enabled: bool) -> Result<(), HostError> {
        let _toggling = lock(&self.toggling);
        if self.is_native(module) {
            return Err(
                ModuleError::invalid_input("Review this package in Settings › Modules.").into(),
            );
        }
        let entry = self.entry(module)?;
        let id = &entry.manifest.id;
        let already_set = entry.is_on() == enabled;
        self.shared.settings.set_module_enabled(id, enabled).inspect_err(|_| {
            log::warn!(target: "bruk::modules", "module.switch_failed id={id} on={enabled} err=storage");
        })?;
        if already_set {
            return Ok(());
        }
        let switched = if enabled {
            self.turn_on(&entry, || {}).map_err(|err| self.scrub(err))
        } else {
            self.turn_off(&entry, false)
        };
        if let Err(err) = switched {
            let reason = match &err {
                HostError::Module(err) => err.kind(),
                HostError::ModuleBusy { .. } => "busy",
                HostError::Storage(_) => "storage",
                _ => "host",
            };
            log::warn!(target: "bruk::modules", "module.switch_failed id={id} on={enabled} err={reason}");
            if self
                .shared
                .settings
                .set_module_enabled(id, !enabled)
                .is_err()
            {
                log::warn!(target: "bruk::modules", "module_state.undo_failed id={id} err=storage");
            }
            return Err(err);
        }
        if enabled && entry.manifest.contributions.exporter.is_some() {
            self.restore_exporter(module);
        }
        log::info!(target: "bruk::modules", "module.switched id={id} on={enabled}");
        Ok(())
    }

    pub(crate) fn turn_off(
        &self,
        entry: &ModuleEntry,
        disconnected: bool,
    ) -> Result<(), HostError> {
        let id = &entry.manifest.id;
        let retired = {
            // Nothing can start work in the module while its agents are held, so what is counted
            // now is all there is.
            let mut agents = self.agents_mut();
            let mut sources = self.issue_sources_mut();
            let mut steps = self.step_types_mut();
            let mut running = lock(&entry.running);
            let sessions = lock(&self.sessions)
                .iter()
                .filter_map(Weak::upgrade)
                .any(|session| session.keeps_busy(&entry.activity));
            if !disconnected && (sessions || entry.activity.busy.load(Ordering::SeqCst) > 0) {
                return Err(HostError::ModuleBusy {
                    module: entry.manifest.name.clone(),
                });
            }
            agents.retain(|_, agent| {
                if agent.module_id != *id {
                    return true;
                }
                lock(&agent.checks).retired = true;
                false
            });
            sources.retain(|_, source| source.info.module_id != *id);
            steps.retain(|_, step_type| step_type.module_id != *id);
            running.take()
        };
        // Both the trace route and an artifact reader can run cancellation
        // hooks. Release the registration locks first.
        if self.secret_providers.withdraw(id.as_str()) {
            self.shared.notifications.secret_providers_changed();
        }
        self.telemetry.remove(id.as_str());
        drop(retired);
        if let Err(err) =
            guard("shutting down", || entry.module.shutdown()).and_then(|result| result)
        {
            log::warn!(target: "bruk::modules", "module.shutdown_failed id={id} error={err}");
        }
        self.shared.notifications.clear_module(id);
        Ok(())
    }

    /// Asks the agent of every open session to stop its turn, as Stop does (`session/cancel`, or
    /// stopping the processes of an agent that can't cancel), without waiting for any of them,
    /// and returns how many it asked. For when Bruk quits: it stops what is left of the agents
    /// next, and [`ModuleHost::shutdown`] then closes the sessions.
    ///
    /// Newest first, so a subagent's session, which opens after its parent's, ends before it
    /// (BRUK-111).
    pub fn cancel_all_sessions(&self) -> usize {
        let sessions: Vec<_> = lock(&self.sessions)
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .collect();
        sessions
            .iter()
            .filter(|session| session.cancel_unless_closed())
            .count()
    }

    /// Closes every open session, newest first so a subagent's closes before its parent's, removes
    /// the throwaway copies of read-only sessions still there, waiting [`COPY_REMOVAL_WAIT`] at
    /// most (the rest are swept at the next launch), then shuts the modules that are on down in
    /// reverse load order. Called when Bruk quits, and when the host is dropped. Later calls do
    /// nothing.
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop_secret_providers();
        self.stop_artifact_delivery();
        self.telemetry.shutdown();
        self.quit.cancel();
        for agent in self.agents_ref().values() {
            lock(&agent.checks).retired = true;
        }
        self.sign_ins.cancel_all();
        let sessions: Vec<_> = lock(&self.sessions)
            .drain(..)
            .rev()
            .filter_map(|session| session.upgrade())
            .collect();
        for session in sessions {
            session.close_session();
        }
        let (removed, left) = self.copies.remove_all(COPY_REMOVAL_WAIT);
        if removed + left > 0 {
            log::info!(
                target: "bruk::modules",
                "host.copies_removed removed={removed} left={left}"
            );
        }
        self.clear_native_registry();
        self.native.shutdown();
        self.shared.bruk_mcp.shut_down();
        for loaded in self.modules.iter().rev() {
            let id = &loaded.manifest.id;
            if lock(&loaded.running).take().is_some()
                && let Err(err) =
                    guard("shutting down", || loaded.module.shutdown()).and_then(|result| result)
            {
                log::warn!(target: "bruk::modules", "module.shutdown_failed id={id} error={err}");
            }
            self.shared.notifications.clear_module(id);
        }
        // With the database closed, a reset can delete it ([`SettingsBackend::close`]).
        self.shared.settings.close();
        log::info!(target: "bruk::modules", "host.shut_down modules={}", self.modules.len());
    }

    // -----------------------------------------------------------------------------------------
    // Settings panes (`settings.pane`)
    // -----------------------------------------------------------------------------------------

    fn pane(&self, module: &str) -> Result<Pane, HostError> {
        // An old profile can still be draining sessions when a delayed
        // sign-in is ready to dispatch. Its settings are no longer current.
        if self.secret_providers.is_retired() {
            return Err(HostError::ShutDown);
        }
        let entry = self.entry(module)?;
        // A settings action can carry a private credential. Recheck
        // approval before handing the request to this connection.
        entry.ctx.gate.active().map_err(ModuleError::denied)?;
        let running = lock(&entry.running);
        let Some(running) = running.as_ref() else {
            return Err(HostError::ModuleOff {
                module: entry.manifest.name.clone(),
            });
        };
        let handler = running
            .settings
            .clone()
            .ok_or_else(|| HostError::NoSettingsPane(entry.manifest.id.clone()))?;
        Ok(Pane {
            ctx: entry.ctx.base.clone(),
            api_version: entry.manifest.api_version,
            handler,
            // Counted while the module is known to be on, so turning it off sees it.
            _busy: Busy::new(&entry.activity),
        })
    }

    /// The module's settings pane, checked with [`SettingsSchema::validate`].
    pub fn module_settings_schema(&self, module: &str) -> Result<SettingsSchema, HostError> {
        let pane = self.pane(module)?;
        let schema = self.call("describing its settings pane", || {
            pane.handler.settings_schema(&pane.ctx)
        })?;
        if pane.api_version < factory_module_api::ApiVersion::new(0, 11)
            && schema.items().any(|item| {
                matches!(item, factory_module_api::settings::SettingsItem::Action(a)
                    if a.private_input.is_some())
            })
        {
            return Err(ModuleError::invalid_input(
                "A private settings action requires module API 0.11 or later.",
            )
            .into());
        }
        let schema = self
            .shared
            .redactors
            .settings_schema(schema)
            .ok_or_else(|| ModuleError::other("Could not safely display the module's settings."))?;
        schema.validate().map_err(|err| {
            HostError::Module(ModuleError::invalid_input(format!(
                "the settings pane of `{module}` is malformed: {err}"
            )))
        })?;
        Ok(schema)
    }

    /// A picker on an agent's page belongs to that account's settings.
    /// Check its module before accepting a selection in the account namespace.
    fn picker_owner(&self, module: &ModuleId, slot: &str) -> Result<ModuleId, HostError> {
        let Some(id) = slot
            .strip_prefix("provider/")
            .and_then(|s| s.split('/').next())
            .filter(|id| id.contains(':'))
        else {
            return Ok(module.clone());
        };
        let agent = self.loaded(id)?;
        if &agent.module_id != module {
            return Err(ModuleError::denied("The account belongs to another module.").into());
        }
        Ok(agent.settings_id)
    }

    /// Record one explicit choice made in a Bruk credential picker. A saved
    /// form, module service call or checked-in workflow has no such authority.
    /// Call on a worker together with the corresponding field update.
    pub fn set_picked_secret(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        slot: &str,
        reference: Option<&str>,
    ) -> Result<(), HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        if self.module_info(module.as_str()).is_none() {
            return Err(HostError::UnknownModule(module.to_string()));
        }
        Ok(self.shared.settings.set_picked_secret(
            &self.picker_owner(module, slot)?,
            scope,
            slot,
            reference,
        )?)
    }

    /// Forget selections on a disconnected source or deleted workflow,
    /// including fields absent from the current schema.
    pub fn clear_picked_secrets(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        prefix: &str,
    ) -> Result<(), HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        Ok(self.shared.settings.clear_picked_secrets(
            &self.picker_owner(module, prefix)?,
            scope,
            prefix,
        )?)
    }

    /// What is saved for the module: its settings pane's values, among whatever else it keeps
    /// app-wide (defaults not filled in). Readable while the module is off.
    pub fn module_settings(&self, module: &str) -> Result<SettingsMap, HostError> {
        if self.is_shut_down() {
            return Err(HostError::ShutDown);
        }
        let info = self
            .module_info(module)
            .ok_or_else(|| HostError::UnknownModule(module.to_owned()))?;
        Ok(self
            .shared
            .settings
            .load(&info.manifest.id, SettingsScope::Global)?)
    }

    /// Saves what people entered on the module's settings pane. Only the pane's own fields are
    /// kept; every value has to fit its field, and then pass the module's own
    /// [`ModuleSettingsHandler::validate_settings`]. Values the module keeps for itself, or its
    /// agents' settings, stay as they are.
    pub fn save_module_settings(
        &self,
        module: &str,
        values: &SettingsMap,
    ) -> Result<(), HostError> {
        let pane = self.pane(module)?;
        let schema = self.module_settings_schema(module)?;
        let own: SettingsMap = values
            .iter()
            .filter(|(id, _)| schema.field(id).is_some())
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        let mut problems = schema.check_values(&own);
        if problems.is_empty() {
            let resolved = schema.resolve(&own);
            problems = self.call("checking its settings", || {
                pane.handler.validate_settings(&pane.ctx, &resolved)
            })?;
            problems = self.shared.redactors.redact_value(problems);
        }
        if !problems.is_empty() {
            return Err(HostError::InvalidSettings(problems));
        }
        let id = pane.ctx.module_id();
        let stored = self.shared.settings.load(id, SettingsScope::Global)?;
        let restore = self
            .entry(module)?
            .manifest
            .contributions
            .exporter
            .is_some()
            && self.telemetry.retire_exporter(module);
        self.invalidate_artifact_access(module);
        let result = self.save_settings_fields(id, SettingsScope::Global, &schema, stored, own);
        if result.is_ok() {
            self.secret_accounts_changed(module);
        }
        // Editing the archive must not silently turn off ordinary tracing.
        // Restoration requires the same explicitly approved trace recipient.
        if restore {
            self.restore_exporter(module);
        }
        result
    }

    fn save_settings_fields(
        &self,
        id: &ModuleId,
        scope: SettingsScope,
        schema: &SettingsSchema,
        mut stored: SettingsMap,
        own: SettingsMap,
    ) -> Result<(), HostError> {
        let fields: Vec<_> = schema
            .fields()
            .filter(|field| stored.get(&field.id) != own.get(&field.id))
            .map(|field| diagnostic_id(&field.id))
            .collect();
        stored.retain(|id, _| schema.field(id).is_none());
        stored.extend(own);
        self.shared.settings.save(id, scope, &stored)?;
        log::info!(target: "bruk::modules", "settings.saved module={id} scope={scope:?} fields={fields:?}");
        Ok(())
    }

    /// Runs one of the settings pane's action buttons with the values on the pane.
    pub fn invoke_module_setting_action(
        &self,
        module: &str,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, HostError> {
        let pane = self.pane(module)?;
        if self
            .entry(module)?
            .manifest
            .contributions
            .secret_provider
            .is_some()
        {
            let schema = self.module_settings_schema(module)?;
            let selected = || {
                self.module_settings(module)
                    .is_ok_and(|saved| schema.resolve(&saved) == *values)
                    && self
                        .pane(module)
                        .is_ok_and(|p| Arc::ptr_eq(&pane.handler, &p.handler))
            };
            let offered = schema.items().any(|item| {
                matches!(item, factory_module_api::settings::SettingsItem::Action(action)
                    if action.id == action_id && action.private_input.is_none()
                    && SettingsSchema::is_visible(item, values))
            });
            if !offered || !selected() {
                return Err(ModuleError::Cancelled.into());
            }
            let result = self.call("running a settings action", || {
                pane.handler
                    .invoke_setting_action(&pane.ctx, action_id, values)
            });
            self.secret_accounts_changed(module);
            if !selected() {
                return Err(ModuleError::Cancelled.into());
            }
            return result.map_err(|_| {
                ModuleError::other(
                    "Could not complete the secret store action. Check the account and try again.",
                )
                .into()
            });
        }
        self.call("running a settings action", || {
            pane.handler
                .invoke_setting_action(&pane.ctx, action_id, values)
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

    /// People dismissed the Inbox › Setup item `module` posted with `dedupe_key`: it goes as if
    /// the module had cleared it, and comes back, with a macOS notification, only when the module
    /// posts it again.
    pub fn dismiss_setup_item(&self, module: &ModuleId, dedupe_key: &str) {
        self.shared.notifications.clear(module, dedupe_key);
    }

    /// A redactor for Bruk's own secrets (its internal credentials, say), applied to everything
    /// modules log and post, on top of the app secrets Bruk has read and each live session's. It
    /// takes the place of the one [`ModuleHostConfig::with_app_redactor`] gave.
    pub fn set_app_redactor(&self, redactor: Option<Arc<SecretRedactor>>) {
        self.shared.redactors.set_app(redactor);
    }

    /// Protect a run's logs and receipts during recovery, after the original
    /// execution lease has ended. This grants the module no environment access.
    pub fn with_redactor<T>(&self, redactor: Arc<SecretRedactor>, call: impl FnOnce() -> T) -> T {
        let _lease = self.shared.redactors.register(redactor);
        call()
    }

    // -----------------------------------------------------------------------------------------
    // Agents: status, settings, installing and signing in
    // -----------------------------------------------------------------------------------------

    fn scrubbed<T>(&self, result: Result<T, ModuleError>) -> Result<T, HostError> {
        result.map_err(|err| self.scrub(err))
    }

    fn scrub(&self, err: ModuleError) -> HostError {
        HostError::Module(self.shared.redactors.redact_value(err))
    }

    pub(crate) fn call<T>(
        &self,
        what: &str,
        f: impl FnOnce() -> Result<T, ModuleError>,
    ) -> Result<T, HostError> {
        self.scrubbed(guard(what, f).and_then(|result| result))
    }

    pub(crate) fn begin_status(&self, provider: &str) -> Result<(LoadedAgent, u64), HostError> {
        let agent = self.loaded(provider)?;
        let generation = {
            let mut checks = lock(&agent.checks);
            let check = checks.accounts.entry(provider.to_owned()).or_default();
            check.latest = self.next_status.fetch_add(1, Ordering::Relaxed);
            check.latest
        };
        Ok((agent, generation))
    }

    /// Whether the agent is installed and signed in. Blocks; see [`ModuleHost::refresh_status`].
    pub fn status(&self, provider: &str) -> Result<AgentStatus, HostError> {
        let (agent, generation) = self.begin_status(provider)?;
        let mut status = agent.check_status(&self.shared.redactors);
        agent.note_status(generation, &mut status);
        status
    }

    /// Checks the agent's status on a worker thread and calls `on_done` with the answer, unless a
    /// newer request for the same agent was made in the meantime, whose answer wins. Returns the
    /// request's number, which grows with every request for the agent.
    pub fn refresh_status(
        &self,
        provider: &str,
        on_done: impl FnOnce(Result<AgentStatus, HostError>) + Send + 'static,
    ) -> Result<u64, HostError> {
        let (agent, generation) = self.begin_status(provider)?;
        let redactors = Arc::clone(&self.shared.redactors);
        // The check is the work of what asked for it, which a wait outside the app parks.
        let work = factory_types::outside::ThreadWork::current();
        thread::Builder::new()
            .name(format!("bruk-agent-status-{}", agent.descriptor.id))
            .spawn(move || {
                let _here = work.map(factory_types::outside::ThreadWork::enter);
                let mut result = agent.check_status(&redactors);
                if agent.note_status(generation, &mut result) {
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
        let schema = agent_reply(&self.shared.redactors, schema)?;
        schema.validate().map_err(|err| {
            HostError::Module(ModuleError::invalid_input(format!(
                "the settings page of `{provider}` is malformed: {err}"
            )))
        })?;
        Ok(schema)
    }

    /// The models the agent offers, as its last check listed them
    /// ([`AgentStatus::available_models`]): the list Bruk keeps for the agent's pickers and
    /// Validate checks a subagent's model against, so a running step or chat checks it against the
    /// same one (BRUK-138). Before the agent's first check since the host started, the models its
    /// settings page lists, the choices of its field linked to the `model` session option, where
    /// the agent modules list the same ones. Empty when neither lists any, or the agent can't be
    /// found.
    pub fn offered_models(&self, provider: &str) -> Vec<SelectChoice> {
        let Ok(agent) = self.loaded(provider) else {
            return Vec::new();
        };
        if let Some(listed) = lock(&agent.checks)
            .accounts
            .get(provider)
            .and_then(|c| c.listed.clone())
        {
            return listed;
        }
        let Ok(schema) = self.settings_schema(provider) else {
            return Vec::new();
        };
        schema
            .fields()
            .find(|field| field.session_option_key.as_deref() == Some("model"))
            .and_then(|field| match &field.kind {
                FieldKind::Choice { options, .. } => Some(options.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The values saved on the agent's settings page for `scope`.
    pub fn settings(&self, provider: &str, scope: SettingsScope) -> Result<SettingsMap, HostError> {
        let agent = self.loaded(provider)?;
        Ok(self.shared.settings.load(&agent.settings_id, scope)?)
    }

    /// Saves what people entered on the agent's settings page. Only the page's own fields are
    /// kept, and every value people changed has to fit its field. The others are saved as they
    /// are, so a value the field no longer offers, such as an effort level the agent's sessions
    /// stopped listing, doesn't stop the page saving the fields people change (BRUK-158). Values
    /// the module stored for itself, or for its other agents, stay as they are.
    pub fn save_settings(
        &self,
        provider: &str,
        scope: SettingsScope,
        values: &SettingsMap,
    ) -> Result<(), HostError> {
        let (agent, _busy) = self.loaded_busy(provider)?;
        let schema = self.settings_schema(provider)?;
        let own: SettingsMap = values
            .iter()
            .filter(|(id, _)| schema.field(id).is_some())
            .map(|(id, value)| (id.clone(), value.clone()))
            .collect();
        let stored = self.shared.settings.load(&agent.settings_id, scope)?;
        let problems: Vec<_> = schema
            .check_values(&own)
            .into_iter()
            .filter(|problem| own.get(&problem.field) != stored.get(&problem.field))
            .collect();
        if !problems.is_empty() {
            return Err(HostError::InvalidSettings(problems));
        }
        self.save_settings_fields(&agent.settings_id, scope, &schema, stored, own)
            .inspect(|()| agent.settings_changed())
    }

    /// Runs one of the settings page's action buttons with the values on the page.
    pub fn invoke_setting_action(
        &self,
        provider: &str,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, HostError> {
        let (agent, _busy) = self.loaded_busy(provider)?;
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
        let result = self.provider_busy(provider).and_then(|(agent, _busy)| {
            let report = |mut update: ProgressReport| {
                update.phase = self.shared.redactors.redact(&update.phase);
                progress.report(update);
            };
            self.call("installing the agent", || {
                agent
                    .provider
                    .install_or_update(&agent.ctx, request, &report, cancel)
            })
            .and_then(|status| agent_reply(&self.shared.redactors, status))
        });
        log_install_result("agent.install.finished", provider, &result);
        result
    }

    pub fn pin_version(
        &self,
        provider: &str,
        version: Option<String>,
    ) -> Result<InstallStatus, HostError> {
        let event = if version.is_some() {
            "agent.version_pinned"
        } else {
            "agent.version_unpinned"
        };
        let result = self.provider_busy(provider).and_then(|(agent, _busy)| {
            self.call("pinning the agent's version", || {
                agent.provider.pin_version(&agent.ctx, version)
            })
            .and_then(|status| agent_reply(&self.shared.redactors, status))
        });
        log_install_result(event, provider, &result);
        result
    }

    pub fn rollback_version(&self, provider: &str) -> Result<InstallStatus, HostError> {
        let event = "agent.version_rolled_back";
        let result = self.provider_busy(provider).and_then(|(agent, _busy)| {
            self.call("rolling the agent back", || {
                agent.provider.rollback_version(&agent.ctx)
            })
            .and_then(|status| agent_reply(&self.shared.redactors, status))
        });
        log_install_result(event, provider, &result);
        result
    }

    /// Signs in, and blocks until the sign-in ends; call it from a worker thread.
    ///
    /// One sign-in runs per account at a time ([`HostError::SignInInProgress`] otherwise). It gives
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
        let (agent, _busy) = self.loaded_busy(provider)?;
        if agent.removed() {
            return Err(ModuleError::denied("This account was removed.").into());
        }
        if !agent.descriptor.account_methods.is_empty()
            && agent
                .descriptor
                .account_method(&request.method_id)
                .is_none()
        {
            return Err(ModuleError::invalid_input(
                "This account does not support that sign-in method.",
            )
            .into());
        }
        let shared = !agent
            .descriptor
            .account_method(&request.method_id)
            .is_some_and(|m| m.independent);
        let reserved = if shared {
            agent.reserve_shared()?
        } else {
            false
        };
        // The provider may retain this value after the sign-in returns,
        // even if it timed out or never wrote to the host's secret store.
        if let Some(key) = &request.secret_input {
            self.shared.redactors.module_values.add(
                "sign_in",
                &secrecy::SecretString::from(key.expose().to_owned()),
            );
        }
        let result = sign_in::run(
            &self.sign_ins,
            &self.shared.redactors,
            &agent,
            request,
            events,
            cancel,
        );
        if agent.removed() {
            return Err(ModuleError::Cancelled.into());
        }
        if let Ok(auth) = &result {
            agent.invalidate(
                auth.is_signed_out(),
                !shared || reserved && auth.is_signed_out(),
            );
        } else if reserved {
            let mut checks = lock(&agent.checks);
            if checks.shared.as_deref() == Some(agent.account_id()) {
                checks.shared = None;
            }
        }
        result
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
        let result = self
            .loaded_busy(provider)
            .and_then(|(agent, _busy)| {
                self.call("signing out", || agent.provider.sign_out(&agent.ctx))
                    .inspect(|auth| {
                        agent.invalidate(
                            auth.is_signed_out(),
                            agent.descriptor.supports_accounts() && auth.is_signed_out(),
                        )
                    })
            })
            .and_then(|status| agent_reply(&self.shared.redactors, status));
        match &result {
            Ok(status) => {
                log::info!(target: "bruk::modules", "agent.sign_out.finished agent={provider} ok=true signed_out={}", status.is_signed_out())
            }
            Err(_) => {
                log::warn!(target: "bruk::modules", "agent.sign_out.finished agent={provider} ok=false")
            }
        }
        result
    }

    /// Has the agent's module delete the secrets it keeps for it, such as an API key
    /// ([`AgentProvider::forget_secrets`]), so it isn't signed in with them when it's added again:
    /// when people remove it, or reset Settings. Blocks; call it from a worker thread.
    pub fn forget_secrets(&self, provider: &str) -> Result<(), HostError> {
        let (agent, _busy) = self.loaded_busy(provider)?;
        lock(&agent.checks)
            .accounts
            .entry(provider.to_owned())
            .or_default()
            .removed = true;
        self.cancel_sign_in(provider);
        agent.invalidate(true, true);
        self.call("deleting the agent's secrets", || {
            agent.provider.forget_secrets(&agent.ctx)
        })
    }
}

fn log_install_result(event: &str, provider: &str, result: &Result<InstallStatus, HostError>) {
    let version = result
        .as_ref()
        .ok()
        .and_then(InstallStatus::usable_version)
        .map(diagnostic_id)
        .unwrap_or("none");
    let ok = matches!(result, Ok(InstallStatus::Installed { .. }));
    let level = if ok {
        log::Level::Info
    } else {
        log::Level::Warn
    };
    log::log!(target: "bruk::modules", level, "{event} agent={provider} ok={ok} version={version}");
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

#[cfg(test)]
#[test]
fn a_retained_context_cannot_reuse_a_project_selection_after_the_call() {
    use factory_module_api::Capability;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Probe(AtomicUsize);
    impl PickedSecrets for Probe {
        fn resolve(&self, _: &str) -> Result<Option<secrecy::SecretString>, String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Some("example-secret".into()))
        }
    }
    impl Module for Probe {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.probe"), "Probe", "1.0.0")
                .with_capability(Capability::Secrets)
        }
    }

    let probe = Arc::new(Probe::default());
    let temp = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(temp.path()).with_picked_secrets(probe.clone()),
        vec![probe.clone()],
    );
    let entry = host.entry("acme.probe").unwrap();
    let scope = SettingsScope::Project(17);
    let id = &entry.manifest.id;
    host.set_picked_secret(id, scope, "issues/source/token", Some("chosen"))
        .unwrap();
    let retained = {
        let scoped = entry.ctx.for_project(Some(17));
        assert!(scoped.secrets().get_picked("chosen").unwrap().is_some());
        scoped.base.clone()
    };
    assert!(retained.secrets().get_picked("chosen").is_err());
    let fresh = entry.ctx.for_project(Some(17));
    assert!(fresh.secrets().get_picked("chosen").unwrap().is_some());
    assert!(retained.secrets().get_picked("chosen").is_err());
    host.clear_picked_secrets(id, scope, "issues/source/")
        .unwrap();
    assert!(fresh.secrets().get_picked("chosen").is_err());
    assert_eq!(probe.0.load(Ordering::Relaxed), 2);
}

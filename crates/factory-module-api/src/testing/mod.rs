//! A test host, so module crates can be unit-tested without the app, a database, the Keychain or
//! the network.
//!
//! [`TestHost`] wires fakes for every host service into a [`ModuleContext`]:
//!
//! - [`FakeProcessService`]: answers with stubbed output, records every [`ProcessSpec`] so tests
//!   can check arguments and environment, and can really run chosen programs (a fake ACP agent).
//! - [`FakeHttpService`]: answers from URL fixtures, simulates checksum failures, records progress.
//! - [`TempStorageService`]: real folders under a temporary directory, laid out like Bruk's.
//! - [`MemorySettingsStore`], [`FakeEnvironmentService`], [`MemoryLogService`],
//!   [`MemoryNotificationService`] and [`MemorySecretsService`].
//! - [`MemoryWorkspace`]: what Bruk's window shows (a selected project, an open run, its steps,
//!   output and changes), as the test sets it.
//! - [`RecordingUiRefresh`]: records the views the module asks Bruk to draw again.
//!
//! [`TestHost::for_module`] also enforces the module's declared capabilities the way Bruk does, so
//! a test fails when the manifest forgets one. [`RecordingSessionCallbacks`] collects a session's
//! events and answers its permission requests with a policy the test chooses, and
//! [`RecordingStepLog`] keeps what a workflow step type logs. [`TestHost::render_view`] and
//! [`TestHost::view_action`] call a module's views as Bruk does, checking every document it
//! returns.
//!
//! [`ProcessSpec`]: crate::services::ProcessSpec

mod callbacks;
mod environment;
mod gate;
mod http;
mod log;
mod notification;
mod process;
mod secrets;
mod settings;
mod steps;
mod storage;
mod ui_refresh;
mod workspace;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

pub use callbacks::{RecordingAuthEvents, RecordingProgress, RecordingSessionCallbacks};
pub use environment::FakeEnvironmentService;
pub use http::{FakeHttpService, HttpFixture};
pub use log::{LogRecord, MemoryLogService};
pub use notification::MemoryNotificationService;
pub use process::{FakeProcessService, ProcessCall};
pub use secrets::MemorySecretsService;
pub use settings::MemorySettingsStore;
pub use steps::RecordingStepLog;
pub use storage::TempStorageService;
pub use ui_refresh::RecordingUiRefresh;
pub use workspace::MemoryWorkspace;

use self::gate::{Gate, Gated};
use crate::{
    Capability, HostInfo, HostServices, Module, ModuleContext, ModuleError, ModuleId, ViewId,
    agent::AgentProvider,
    commands::{CommandContext, CommandHandler},
    issues::IssueSourceProvider,
    steps::WorkflowStepHandler,
    views::{ViewAction, ViewActionOutcome, ViewDocument, ViewProvider, ViewRequest},
};

/// The view provider `module` returns, checked against its manifest: one exactly when it lists
/// views.
fn check_view_provider(module: &dyn Module) -> Result<Option<Arc<dyn ViewProvider>>, ModuleError> {
    let manifest = module.manifest();
    let provider = module.view_provider();
    match (manifest.contributions.views.is_empty(), provider.is_some()) {
        (false, false) => Err(ModuleError::InvalidManifest {
            message: format!(
                "module `{}` lists views but doesn't return a view provider",
                manifest.id
            ),
        }),
        (true, true) => Err(ModuleError::InvalidManifest {
            message: format!(
                "module `{}` returns a view provider, but its manifest lists no views",
                manifest.id
            ),
        }),
        _ => Ok(provider),
    }
}

/// `document` once Bruk would draw it, or why it wouldn't.
fn checked_document(view: &ViewId, document: ViewDocument) -> Result<ViewDocument, ModuleError> {
    document.validate().map_err(|err| {
        ModuleError::other(format!("the view `{view}` isn't one Bruk can draw: {err}"))
    })?;
    Ok(document)
}

/// The command handler `module` returns, checked against its manifest: one exactly when it lists
/// commands.
fn check_command_handler(
    module: &dyn Module,
) -> Result<Option<Arc<dyn CommandHandler>>, ModuleError> {
    let manifest = module.manifest();
    let handler = module.command_handler();
    match (
        manifest.contributions.commands.is_empty(),
        handler.is_some(),
    ) {
        (false, false) => Err(ModuleError::InvalidManifest {
            message: format!(
                "module `{}` lists commands but doesn't return a command handler",
                manifest.id
            ),
        }),
        (true, true) => Err(ModuleError::InvalidManifest {
            message: format!(
                "module `{}` returns a command handler, but its manifest lists no commands",
                manifest.id
            ),
        }),
        _ => Ok(handler),
    }
}

/// Checks that the issue sources `module` returns are exactly the ones its manifest lists, each
/// once.
fn check_issue_sources(module: &dyn Module) -> Result<(), ModuleError> {
    let manifest = module.manifest();
    let mut declared: BTreeSet<_> = manifest.contributions.issue_sources.iter().collect();
    let mut returned = BTreeSet::new();
    for source in module.issue_sources() {
        let id = source.descriptor().id;
        if !returned.insert(id.clone()) {
            return Err(ModuleError::InvalidManifest {
                message: format!("module `{}` returns issue source `{id}` twice", manifest.id),
            });
        }
        if !declared.remove(&id) {
            return Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{}` returns issue source `{id}`, which its manifest doesn't list",
                    manifest.id
                ),
            });
        }
    }
    if let Some(missing) = declared.into_iter().next() {
        return Err(ModuleError::InvalidManifest {
            message: format!(
                "module `{}` lists issue source `{missing}` but doesn't return it",
                manifest.id
            ),
        });
    }
    Ok(())
}

/// Checks that the step types `module` returns are exactly the ones its manifest lists, each once,
/// with valid descriptors, and that each one's form fits it, as Bruk checks them when the module
/// is turned on.
fn check_step_types(
    module: &dyn Module,
    ctx: &ModuleContext,
) -> Result<Vec<Arc<dyn WorkflowStepHandler>>, ModuleError> {
    let manifest = module.manifest();
    let invalid = |message: String| ModuleError::InvalidManifest { message };
    let mut declared: BTreeSet<_> = manifest.contributions.step_types.iter().collect();
    let mut returned = BTreeSet::new();
    let handlers = module.step_handlers();
    for handler in &handlers {
        let descriptor = handler.descriptor();
        let id = descriptor.id.clone();
        if !returned.insert(id.clone()) {
            return Err(invalid(format!(
                "module `{}` returns step type `{id}` twice",
                manifest.id
            )));
        }
        if !declared.remove(&id) {
            return Err(invalid(format!(
                "module `{}` returns step type `{id}`, which its manifest doesn't list",
                manifest.id
            )));
        }
        descriptor
            .validate()
            .map_err(|err| invalid(err.to_string()))?;
        let schema = handler.settings_schema(ctx)?;
        schema
            .validate()
            .map_err(|err| invalid(format!("the form of step type `{id}` is malformed: {err}")))?;
        descriptor
            .check_schema(&schema)
            .map_err(|err| invalid(err.to_string()))?;
    }
    if let Some(missing) = declared.into_iter().next() {
        return Err(invalid(format!(
            "module `{}` lists step type `{missing}` but doesn't return it",
            manifest.id
        )));
    }
    Ok(handlers)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts what a fake records, so a test can wait for something to be recorded rather than poll
/// for it.
#[derive(Debug, Default)]
struct Changes {
    count: Mutex<u64>,
    changed: Condvar,
}

impl Changes {
    /// Something was recorded: wakes the waits.
    fn note(&self) {
        *lock(&self.count) += 1;
        self.changed.notify_all();
    }

    /// Waits up to `timeout` for `check` to hold, checking again each time something is recorded,
    /// and says whether it did. `check` runs with nothing locked, so it can read the fake.
    fn wait_until(&self, timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let seen = *lock(&self.count);
            if check() {
                return true;
            }
            let mut count = lock(&self.count);
            while *count == seen {
                let left = match deadline {
                    Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                    None => Duration::from_secs(3600),
                };
                if left.is_zero() {
                    return false;
                }
                count = self
                    .changed
                    .wait_timeout(count, left)
                    .map_or_else(|poisoned| poisoned.into_inner().0, |(count, _)| count);
            }
        }
    }
}

/// Host services for tests. See the [module docs](self).
pub struct TestHost {
    module_id: ModuleId,
    host_info: HostInfo,
    grants: Option<Vec<Capability>>,
    secret_provider: bool,
    process: Arc<FakeProcessService>,
    storage: Arc<TempStorageService>,
    http: Arc<FakeHttpService>,
    settings: Arc<MemorySettingsStore>,
    environment: Arc<FakeEnvironmentService>,
    log: Arc<MemoryLogService>,
    notifications: Arc<MemoryNotificationService>,
    secrets: Arc<MemorySecretsService>,
    workspace: Arc<MemoryWorkspace>,
    ui_refresh: Arc<RecordingUiRefresh>,
}

impl TestHost {
    /// A host for `module_id` that stands in for a Bruk home at `temp_root`: the module's
    /// folders are under `temp_root/modules/<module id>/`. Every capability is granted; use
    /// [`TestHost::for_module`] or [`TestHost::with_capabilities`] to enforce some.
    pub fn new(module_id: ModuleId, temp_root: impl AsRef<Path>) -> Self {
        let storage = Arc::new(TempStorageService::new(temp_root, &module_id));
        let environment = Arc::new(FakeEnvironmentService::new());
        let process = Arc::new(FakeProcessService::with_environment(environment.clone()));
        let http = Arc::new(FakeHttpService::new());
        http.restrict_downloads_to([storage.data_root(), storage.cache_root()]);
        Self {
            module_id,
            host_info: HostInfo::new("0.0.0-test"),
            grants: None,
            secret_provider: false,
            process,
            storage,
            http,
            settings: Arc::new(MemorySettingsStore::new()),
            environment,
            log: Arc::new(MemoryLogService::new()),
            notifications: Arc::new(MemoryNotificationService::new()),
            secrets: Arc::new(MemorySecretsService::new()),
            workspace: Arc::new(MemoryWorkspace::new()),
            ui_refresh: Arc::new(RecordingUiRefresh::new()),
        }
    }

    /// A host for `module` that grants exactly the capabilities in its manifest, and refuses to
    /// draw again views it doesn't list.
    pub fn for_module(module: &dyn Module, temp_root: impl AsRef<Path>) -> Self {
        let manifest = module.manifest();
        let mut host = Self::new(manifest.id, temp_root).with_capabilities(manifest.capabilities);
        host.secret_provider = manifest.contributions.secret_provider.is_some();
        host.ui_refresh
            .only(manifest.contributions.views.into_iter().map(|view| view.id));
        host
    }

    /// Grants only `capabilities`; service calls they don't cover are refused, as in Bruk.
    #[must_use]
    pub fn with_capabilities(mut self, capabilities: impl IntoIterator<Item = Capability>) -> Self {
        self.grants = Some(capabilities.into_iter().collect());
        self
    }

    #[must_use]
    pub fn with_host_info(mut self, host_info: HostInfo) -> Self {
        self.host_info = host_info;
        self
    }

    /// A context for calling into the module, with every service checking the granted
    /// capabilities.
    pub fn context(&self) -> ModuleContext {
        self.context_for(self.secret_provider)
    }

    fn context_for(&self, secret_provider: bool) -> ModuleContext {
        let gate = Arc::new(Gate::new(
            self.module_id.clone(),
            self.grants.clone(),
            secret_provider,
        ));
        let services = HostServices::unavailable()
            .with_process(Arc::new(Gated::new(self.process.clone(), gate.clone())))
            .with_storage(Arc::new(Gated::new(self.storage.clone(), gate.clone())))
            .with_http(Arc::new(Gated::new(self.http.clone(), gate.clone())))
            .with_settings(Arc::new(Gated::new(self.settings.clone(), gate.clone())))
            .with_environment(Arc::new(Gated::new(self.environment.clone(), gate.clone())))
            .with_log(Arc::new(Gated::new(self.log.clone(), gate.clone())))
            .with_notifications(Arc::new(Gated::new(
                self.notifications.clone(),
                gate.clone(),
            )))
            .with_secrets(Arc::new(Gated::new(self.secrets.clone(), gate.clone())))
            .with_workspace(Arc::new(Gated::new(self.workspace.clone(), gate)))
            .with_ui_refresh(self.ui_refresh.clone());
        ModuleContext::new(self.module_id.clone(), self.host_info.clone(), services)
    }

    /// Loads `module` the way Bruk does: checks its manifest and API version, calls
    /// [`Module::init`], and checks that the agent providers it returns are exactly the ones its
    /// manifest lists, that it returns a settings handler exactly when its manifest lists a
    /// settings pane, that the definitions it returns are exactly the ones its manifest lists
    /// ([`DefinitionsManifest::check`](crate::definitions::DefinitionsManifest::check)), that the
    /// issue sources it returns are exactly the ones its manifest lists, that the step types it
    /// returns are too, each with a valid descriptor and a form that fits it, that it returns a
    /// command handler exactly when its manifest lists commands, and a view provider exactly when
    /// it lists views. A secret provider must match its declaration.
    pub fn load(&self, module: &dyn Module) -> Result<Vec<Arc<dyn AgentProvider>>, ModuleError> {
        let manifest = module.manifest();
        manifest.validate()?;
        self.host_info
            .api_version
            .check_supports(manifest.api_version)?;
        if manifest.id != self.module_id {
            return Err(ModuleError::InvalidManifest {
                message: format!(
                    "the module's manifest says `{}`, but this test host is for `{}`",
                    manifest.id, self.module_id
                ),
            });
        }

        let provider = manifest.contributions.secret_provider.is_some();
        module.init(&self.context_for(provider))?;
        if provider != module.secret_provider().is_some() {
            return Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{}` must return a secret provider exactly when declared",
                    manifest.id
                ),
            });
        }

        let providers = module.agent_providers();
        let mut declared: BTreeSet<_> = manifest.contributions.agent_providers.iter().collect();
        let mut returned = BTreeSet::new();
        for provider in &providers {
            let id = provider.descriptor().id;
            if !returned.insert(id.clone()) {
                return Err(ModuleError::InvalidManifest {
                    message: format!(
                        "module `{}` returns agent provider `{id}` twice",
                        manifest.id
                    ),
                });
            }
            if !declared.remove(&id) {
                return Err(ModuleError::InvalidManifest {
                    message: format!(
                        "module `{}` returns agent provider `{id}`, which its manifest doesn't list",
                        manifest.id
                    ),
                });
            }
        }
        if let Some(missing) = declared.into_iter().next() {
            return Err(ModuleError::InvalidManifest {
                message: format!(
                    "module `{}` lists agent provider `{missing}` but doesn't return it",
                    manifest.id
                ),
            });
        }
        match (
            manifest.contributions.settings_pane,
            module.settings_handler().is_some(),
        ) {
            (true, false) => {
                return Err(ModuleError::InvalidManifest {
                    message: format!(
                        "module `{}` lists a settings pane but doesn't return a settings handler",
                        manifest.id
                    ),
                });
            }
            (false, true) => {
                return Err(ModuleError::InvalidManifest {
                    message: format!(
                        "module `{}` returns a settings handler, but its manifest doesn't list a settings pane",
                        manifest.id
                    ),
                });
            }
            _ => {}
        }
        manifest
            .contributions
            .definitions
            .check(&manifest.id, module.definitions().as_ref())?;
        check_issue_sources(module)?;
        check_step_types(module, &self.context())?;
        check_command_handler(module)?;
        check_view_provider(module)?;
        Ok(providers)
    }

    pub fn module_id(&self) -> &ModuleId {
        &self.module_id
    }

    /// The issue sources `module` returns, checked against its manifest as
    /// [`TestHost::load`] checks them. Doesn't call [`Module::init`].
    pub fn issue_sources(
        &self,
        module: &dyn Module,
    ) -> Result<Vec<Arc<dyn IssueSourceProvider>>, ModuleError> {
        check_issue_sources(module)?;
        Ok(module.issue_sources())
    }

    /// The step types `module` returns, checked as [`TestHost::load`] checks them (against its
    /// manifest, and each form against its descriptor). Doesn't call [`Module::init`].
    pub fn step_handlers(
        &self,
        module: &dyn Module,
    ) -> Result<Vec<Arc<dyn WorkflowStepHandler>>, ModuleError> {
        check_step_types(module, &self.context())
    }

    /// The command handler `module` returns, checked as [`TestHost::load`] checks it (one exactly
    /// when its manifest lists commands); `None` when it lists none. Doesn't call
    /// [`Module::init`].
    pub fn command_handler(
        &self,
        module: &dyn Module,
    ) -> Result<Option<Arc<dyn CommandHandler>>, ModuleError> {
        check_command_handler(module)
    }

    /// The view provider `module` returns, checked as [`TestHost::load`] checks it (one exactly
    /// when its manifest lists views); `None` when it lists none. Doesn't call [`Module::init`].
    pub fn view_provider(
        &self,
        module: &dyn Module,
    ) -> Result<Option<Arc<dyn ViewProvider>>, ModuleError> {
        check_view_provider(module)
    }

    /// Asks `provider` for the view `view` as Bruk does, with what the window shows in
    /// `context`, and checks the document it returns ([`ViewDocument::validate`]): a document
    /// Bruk wouldn't draw is an error.
    pub fn render_view(
        &self,
        provider: &dyn ViewProvider,
        view: ViewId,
        context: CommandContext,
    ) -> Result<ViewDocument, ModuleError> {
        let request = ViewRequest::new(view.clone(), context);
        let document = provider.render_view(&self.context(), &request)?;
        checked_document(&view, document)
    }

    /// Uses a control of the view `shown` as people would: checks the action against `shown`
    /// ([`ViewDocument::check_action`]), calls [`ViewProvider::on_view_action`], and gives what
    /// Bruk would show next, its document always there (asked for again with
    /// [`ViewProvider::render_view`] when the module didn't return one) and checked.
    pub fn view_action(
        &self,
        provider: &dyn ViewProvider,
        shown: &ViewDocument,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        shown
            .check_action(&action)
            .map_err(|err| ModuleError::invalid_input(err.to_string()))?;
        let view = action.view_id.clone();
        let context = action.context.clone();
        let mut outcome = provider.on_view_action(&self.context(), action)?;
        let document = match outcome.document.take() {
            Some(document) => checked_document(&view, document)?,
            None => self.render_view(provider, view, context)?,
        };
        outcome.document = Some(document);
        Ok(outcome)
    }

    /// The module's folder, `<temp_root>/modules/<module id>/`.
    pub fn module_root(&self) -> PathBuf {
        self.storage.root().to_owned()
    }

    pub fn process(&self) -> &FakeProcessService {
        &self.process
    }

    pub fn storage(&self) -> &TempStorageService {
        &self.storage
    }

    pub fn http(&self) -> &FakeHttpService {
        &self.http
    }

    pub fn settings(&self) -> &MemorySettingsStore {
        &self.settings
    }

    pub fn environment(&self) -> &FakeEnvironmentService {
        &self.environment
    }

    pub fn log(&self) -> &MemoryLogService {
        &self.log
    }

    pub fn notifications(&self) -> &MemoryNotificationService {
        &self.notifications
    }

    pub fn secrets(&self) -> &MemorySecretsService {
        &self.secrets
    }

    pub fn workspace(&self) -> &MemoryWorkspace {
        &self.workspace
    }

    pub fn ui_refresh(&self) -> &RecordingUiRefresh {
        &self.ui_refresh
    }
}

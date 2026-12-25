//! The host end to end, with a fake agent module.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use factory_config::mcp::{McpServerDef, McpTransport, ResolvedMcpServer, ResolvedMcpSet};
use factory_module_api::{
    API_VERSION, AgentProviderId, ApiVersion, CancelToken, Capability, Module, ModuleContext,
    ModuleError, ModuleId, ModuleManifest, ModuleSettingsHandler,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, FileDiff, FileLocation, InstallStatus,
        McpServerTransport, PermissionDecision, PermissionOption, PermissionOptionKind,
        PermissionRequest, PromptOutcome, PromptRequest, SandboxMode, SessionStartRequest,
        StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind, UsageReport, UsageScope,
        WorkspaceSideEffects,
    },
    definitions::DefinitionBundle,
    services::{Notification, PipedProcess, ProcessEnvMode, ProcessSpec, SettingsScope},
    settings::{
        Field, FieldKind, FieldProblem, SelectChoice, SettingAction, SettingActionOutcome,
        SettingsMap, SettingsSchema, SettingsSection,
    },
};
use factory_types::{McpOrigin, ProjectMcpFile};
use serde_json::json;

use crate::{
    BrukTool, BrukToolCall, BrukTools, FakeClock, HostError, HostSession, MAX_REFUSAL_RECOVERIES,
    McpRelay, MemorySettings, ModuleHost, ModuleHostConfig, ModuleHostSlot, SessionEnvironment,
    SessionRequest, SettingsBackend, TurnError, lock, session::QUIET_STOP_GRACE, workspace,
};

const SECRET: &str = "lin_api_SECRET0123456789";

/// What a fake turn can do.
struct Turn<'a> {
    callbacks: &'a dyn AgentSessionCallbacks,
    cancel: &'a CancelToken,
    /// How many times the agent's sessions were asked to cancel, which a turn can wait on.
    cancels: &'a Cancels,
    /// 1 for the session's first prompt.
    number: u32,
    working_dir: &'a Path,
}

/// How many times an agent's sessions were asked to cancel their turn.
#[derive(Default)]
struct Cancels {
    count: Mutex<u32>,
    changed: Condvar,
}

impl Cancels {
    fn load(&self) -> u32 {
        *lock(&self.count)
    }

    fn add(&self) {
        *lock(&self.count) += 1;
        self.changed.notify_all();
    }

    /// Waits up to `limit` for there to have been more than `before`, and says whether there were.
    fn wait_past(&self, before: u32, limit: Duration) -> bool {
        let count = lock(&self.count);
        *self
            .changed
            .wait_timeout_while(count, limit, |count| *count <= before)
            .unwrap_or_else(PoisonError::into_inner)
            .0
            > before
    }
}

type Script = dyn Fn(&Turn<'_>) -> Result<PromptOutcome, AgentError> + Send + Sync;

struct FakeAgent {
    descriptor: AgentDescriptor,
    script: Arc<Script>,
    schema: SettingsSchema,
    /// Start a `sleep` with the session's environment when a session opens.
    spawn_on_open: bool,
    starts: Mutex<Vec<SessionStartRequest>>,
    prompts: Arc<Mutex<Vec<PromptRequest>>>,
    /// The processes started when sessions opened, which a script can watch too.
    children: Arc<Mutex<Vec<Arc<dyn PipedProcess>>>>,
    status_calls: AtomicU32,
    /// Holds the first status check until the test lets it go.
    first_status: Mutex<Option<StatusGate>>,
    /// What status checks say of the login.
    auth: Mutex<AuthStatus>,
    /// How many times a session's turn was cancelled.
    cancels: Arc<Cancels>,
}

/// Holds a status check ([`FakeAgent::first_status`]): says when it has started, and returns
/// once let go of.
struct StatusGate {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
}

impl FakeAgent {
    fn new(id: &'static str, capabilities: AgentCapabilities, script: Arc<Script>) -> Self {
        Self {
            descriptor: AgentDescriptor::new(AgentProviderId::from_static(id), "Fake", "Fk")
                .with_capabilities(capabilities),
            script,
            schema: SettingsSchema::new().with_section(
                SettingsSection::new("defaults", "Defaults")
                    .with_item(
                        Field::new("model", "Model", FieldKind::text())
                            .with_default("fake-small")
                            .with_session_option_key("model"),
                    )
                    .with_item(
                        Field::new("speed", "Speed", FieldKind::text())
                            .with_session_option_key("speed"),
                    ),
            ),
            spawn_on_open: false,
            starts: Mutex::new(Vec::new()),
            prompts: Arc::default(),
            children: Arc::default(),
            status_calls: AtomicU32::new(0),
            first_status: Mutex::new(None),
            auth: Mutex::new(AuthStatus::signed_in()),
            cancels: Arc::default(),
        }
    }
}

impl AgentProvider for FakeAgent {
    fn descriptor(&self) -> AgentDescriptor {
        self.descriptor.clone()
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(self.schema.clone())
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let call = self.status_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let gate = if call == 1 {
            lock(&self.first_status).take()
        } else {
            None
        };
        if let Some(gate) = gate {
            gate.started.send(()).unwrap();
            let _ = gate.release.recv();
        }
        Ok(AgentStatus::new(
            InstallStatus::installed(format!("1.{call}")),
            lock(&self.auth).clone(),
        ))
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        if self.spawn_on_open {
            let mut spec = ProcessSpec::new("/bin/sleep");
            spec.args = vec!["30".into()];
            spec.env_mode = ProcessEnvMode::Session(request.env_token.clone());
            let child = ctx.process().spawn_piped(spec, cancel)?;
            lock(&self.children).push(Arc::from(child));
        }
        let working_dir = request.working_dir.clone();
        lock(&self.starts).push(request);
        Ok(Arc::new(FakeSession {
            callbacks,
            script: Arc::clone(&self.script),
            prompts: Arc::clone(&self.prompts),
            number: AtomicU32::new(0),
            working_dir,
            closed: AtomicBool::new(false),
            cancels: Arc::clone(&self.cancels),
        }))
    }
}

struct FakeSession {
    callbacks: Arc<dyn AgentSessionCallbacks>,
    script: Arc<Script>,
    prompts: Arc<Mutex<Vec<PromptRequest>>>,
    number: AtomicU32,
    working_dir: PathBuf,
    closed: AtomicBool,
    cancels: Arc<Cancels>,
}

impl AgentSession for FakeSession {
    fn session_id(&self) -> &str {
        "fake-session"
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        let number = self.number.fetch_add(1, Ordering::SeqCst) + 1;
        lock(&self.prompts).push(request.clone());
        (self.script)(&Turn {
            callbacks: self.callbacks.as_ref(),
            cancel,
            cancels: &self.cancels,
            number,
            working_dir: &self.working_dir,
        })
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.cancels.add();
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        self.closed.store(true, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeModule {
    manifest: ModuleManifest,
    agents: Vec<Arc<FakeAgent>>,
    fail_init: bool,
    panic_in_init: bool,
    inits: AtomicU32,
    shutdowns: Arc<AtomicU32>,
}

impl FakeModule {
    fn new(id: &'static str, agent: FakeAgent) -> Self {
        let manifest = ModuleManifest::new(ModuleId::from_static(id), "Fake", "1.0.0")
            .with_capability(Capability::process())
            .with_capability(Capability::Storage)
            .with_capability(Capability::Settings)
            .with_agent_provider(agent.descriptor.id.clone());
        Self {
            manifest,
            agents: vec![Arc::new(agent)],
            fail_init: false,
            panic_in_init: false,
            inits: AtomicU32::new(0),
            shutdowns: Arc::default(),
        }
    }
}

impl Module for FakeModule {
    fn manifest(&self) -> ModuleManifest {
        self.manifest.clone()
    }

    fn init(&self, _ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.inits.fetch_add(1, Ordering::SeqCst);
        assert!(!self.panic_in_init, "init blew up");
        if self.fail_init {
            Err(ModuleError::other("no luck"))
        } else {
            Ok(())
        }
    }

    fn shutdown(&self) -> Result<(), ModuleError> {
        self.shutdowns.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        self.agents
            .iter()
            .map(|agent| Arc::clone(agent) as Arc<dyn AgentProvider>)
            .collect()
    }
}

fn end_turn(_: &Turn<'_>) -> Result<PromptOutcome, AgentError> {
    Ok(PromptOutcome::new(StopReason::EndTurn))
}

/// Opened once, and waited on until it is by as many threads as like.
#[derive(Default)]
pub(crate) struct Latch {
    open: Mutex<bool>,
    opened: Condvar,
}

impl Latch {
    pub(crate) fn open(&self) {
        *lock(&self.open) = true;
        self.opened.notify_all();
    }

    pub(crate) fn wait(&self) {
        let open = lock(&self.open);
        drop(
            self.opened
                .wait_while(open, |open| !*open)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }

    /// Waits up to `limit` for it to open, and says whether it has.
    pub(crate) fn wait_timeout(&self, limit: Duration) -> bool {
        let open = lock(&self.open);
        *self
            .opened
            .wait_timeout_while(open, limit, |open| !*open)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

struct Fixture {
    home: tempfile::TempDir,
    host: ModuleHost,
    agent: Arc<FakeAgent>,
    shutdowns: Arc<AtomicU32>,
}

fn host_with(agent: FakeAgent) -> Fixture {
    host_configured(agent, |config| config)
}

/// [`host_with`], with the host's configuration changed by `configure`.
fn host_configured(
    agent: FakeAgent,
    configure: impl FnOnce(ModuleHostConfig) -> ModuleHostConfig,
) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let module = FakeModule::new("bruk.fake", agent);
    let agent = Arc::clone(&module.agents[0]);
    let shutdowns = Arc::clone(&module.shutdowns);
    // Throwaway copies go in the test's own place, which no other test's host sweeps.
    let host = ModuleHost::start(
        configure(
            ModuleHostConfig::new(home.path().join("modules"))
                .with_copies_dir(home.path().join("copies")),
        ),
        vec![Arc::new(module)],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    Fixture {
        home,
        host,
        agent,
        shutdowns,
    }
}

fn collecting() -> (
    Arc<Mutex<Vec<AgentEvent>>>,
    Arc<dyn crate::SessionEventSink>,
) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink_events = Arc::clone(&events);
    let sink = Arc::new(move |event: AgentEvent| lock(&sink_events).push(event));
    (events, sink)
}

fn open(f: &Fixture, request: SessionRequest) -> (HostSession, Arc<Mutex<Vec<AgentEvent>>>) {
    let (events, sink) = collecting();
    let session = f
        .host
        .open_session(request, sink, &CancelToken::new())
        .unwrap();
    (session, events)
}

fn request(f: &Fixture, mode: SandboxMode) -> SessionRequest {
    SessionRequest::new(AgentProviderId::from_static("fake"), f.home.path(), mode)
}

fn permission(kind: ToolKind) -> PermissionRequest {
    PermissionRequest::new("call-1", format!("touch {SECRET}"), kind)
        .with_option(PermissionOption::new(
            "once",
            "Allow",
            PermissionOptionKind::AllowOnce,
        ))
        .with_option(PermissionOption::new(
            "always",
            "Always",
            PermissionOptionKind::AllowAlways,
        ))
        .with_option(PermissionOption::new(
            "reject",
            "Reject",
            PermissionOptionKind::RejectOnce,
        ))
}

pub(crate) fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

pub(crate) fn init_repo(dir: &Path) {
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "init"]);
}

// ---------------------------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------------------------

#[test]
fn loads_modules_and_lists_their_agents() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    assert_eq!(f.host.modules()[0].id, "bruk.fake");
    assert!(f.host.provides("fake"));
    let info = f.host.agent("fake").unwrap();
    assert_eq!(info.module_id, "bruk.fake");
    assert!(f.host.agent("codex").is_none());
    assert!(matches!(
        f.host.status("codex"),
        Err(HostError::UnknownAgent(_))
    ));
}

#[test]
fn provider_metadata_cannot_publish_credentials_in_the_registry_or_a_load_error() {
    let home = tempfile::tempdir().unwrap();
    let mut agent = FakeAgent::new("pilot", AgentCapabilities::new(), Arc::new(end_turn));
    agent.descriptor.description = format!("Pilot token {SECRET}");
    let redactor = factory_secrets::SecretRedactor::from_raw_pairs([("key".into(), SECRET.into())]);
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")).with_app_redactor(Arc::new(redactor)),
        vec![Arc::new(FakeModule::new("bruk.pilot", agent))],
    );
    assert!(!host.provides("pilot"));
    assert_eq!(host.failures().len(), 1);
    assert!(!host.failures()[0].error.to_string().contains(SECRET));
}

#[test]
fn modules_that_dont_fit_are_left_out_and_the_rest_load() {
    let home = tempfile::tempdir().unwrap();
    let newer = FakeModule::new(
        "bruk.newer",
        FakeAgent::new("a", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    let newer = FakeModule {
        manifest: newer
            .manifest
            .clone()
            .with_api_version(ApiVersion::new(API_VERSION.major, API_VERSION.minor + 1)),
        ..newer
    };
    let mut failing = FakeModule::new(
        "bruk.failing",
        FakeAgent::new("b", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    failing.fail_init = true;
    let failing_shutdowns = Arc::clone(&failing.shutdowns);
    let mut panicking = FakeModule::new(
        "bruk.panicking",
        FakeAgent::new("c", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    panicking.panic_in_init = true;
    let undeclared = FakeModule::new(
        "bruk.undeclared",
        FakeAgent::new("d", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    let undeclared = FakeModule {
        manifest: ModuleManifest::new(ModuleId::from_static("bruk.undeclared"), "U", "1"),
        ..undeclared
    };
    let undeclared_shutdowns = Arc::clone(&undeclared.shutdowns);
    let good = FakeModule::new(
        "bruk.good",
        FakeAgent::new("e", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    let twin = FakeModule::new(
        "bruk.twin",
        FakeAgent::new("e", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    let same_id = FakeModule::new(
        "bruk.good",
        FakeAgent::new("f", AgentCapabilities::new(), Arc::new(end_turn)),
    );

    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")),
        vec![
            Arc::new(newer),
            Arc::new(failing),
            Arc::new(panicking),
            Arc::new(undeclared),
            Arc::new(good),
            Arc::new(twin),
            Arc::new(same_id),
        ],
    );
    let failed: Vec<&str> = host
        .failures()
        .iter()
        .map(|failure| failure.module_id.as_ref().unwrap().as_str())
        .collect();
    assert_eq!(
        failed,
        [
            "bruk.newer",
            "bruk.failing",
            "bruk.panicking",
            "bruk.undeclared",
            "bruk.twin",
            "bruk.good"
        ]
    );
    assert_eq!(host.agents().len(), 1);
    assert!(host.provides("e"));
    assert_eq!(
        failing_shutdowns.load(Ordering::SeqCst),
        0,
        "a module whose init failed was shut down"
    );
    assert_eq!(
        undeclared_shutdowns.load(Ordering::SeqCst),
        1,
        "a module that was initialised and then refused wasn't shut down"
    );
}

// ---------------------------------------------------------------------------------------------
// Settings panes and turning modules on and off
// ---------------------------------------------------------------------------------------------

const PICKED: &str = "sk-or-PICKED0123456789";

/// A module with a settings pane and no agents.
struct PaneModule {
    manifest: ModuleManifest,
    /// Return no settings handler, though the manifest lists a pane.
    no_handler: bool,
    inits: Arc<AtomicU32>,
    shutdowns: Arc<AtomicU32>,
}

impl PaneModule {
    fn new() -> Self {
        Self {
            manifest: ModuleManifest::new(ModuleId::from_static("acme.pane"), "Pane", "0.2.0")
                .with_capability(Capability::Settings)
                .with_capability(Capability::Secrets)
                .with_settings_pane(),
            no_handler: false,
            inits: Arc::default(),
            shutdowns: Arc::default(),
        }
    }
}

impl Module for PaneModule {
    fn manifest(&self) -> ModuleManifest {
        self.manifest.clone()
    }

    fn init(&self, _ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.inits.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn shutdown(&self) -> Result<(), ModuleError> {
        self.shutdowns.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        (!self.no_handler).then(|| Arc::new(PaneSettings) as Arc<dyn ModuleSettingsHandler>)
    }
}

struct PaneSettings;

impl ModuleSettingsHandler for PaneSettings {
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("api", "API")
                .with_item(Field::new("key", "API key", FieldKind::secret_picker()))
                .with_item(
                    Field::new("timeout", "Timeout", FieldKind::integer(Some(1), Some(60)))
                        .with_default(10),
                )
                .with_item(Field::new("strict", "Strict", FieldKind::Bool).with_default(false))
                .with_item(SettingAction::new("test", "Test")),
        ))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        let strict = values.get("strict") == Some(&json!(true));
        let timeout = values.get("timeout").and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(if strict && timeout > 30 {
            vec![FieldProblem::new(
                "timeout",
                "has to be 30 or less when strict",
            )]
        } else {
            Vec::new()
        })
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        assert_eq!(action_id, "test");
        let reference = values["key"].as_str().unwrap_or_default();
        match ctx.secrets().get_picked(reference)? {
            // A module that leaks the key in its error: the host takes it out.
            Some(key) => Err(ModuleError::other(format!("refused {}", key.expose()))),
            None => Ok(SettingActionOutcome::RefreshSchema),
        }
    }
}

struct Picks;

impl crate::PickedSecrets for Picks {
    fn resolve(&self, reference: &str) -> Result<Option<secrecy::SecretString>, String> {
        Ok((reference == "secret-1").then(|| secrecy::SecretString::from(PICKED.to_owned())))
    }
}

fn pane_host(
    settings: Arc<MemorySettings>,
    modules: Vec<Arc<dyn Module>>,
) -> (tempfile::TempDir, ModuleHost) {
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_settings(settings)
            .with_picked_secrets(Arc::new(Picks)),
        modules,
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    (home, host)
}

fn map(pairs: &[(&str, serde_json::Value)]) -> SettingsMap {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

#[test]
fn a_settings_pane_is_drawn_checked_saved_and_acted_on() {
    let settings = Arc::new(MemorySettings::new());
    let module_id = ModuleId::from_static("acme.pane");
    settings
        .save(
            &module_id,
            SettingsScope::Global,
            &map(&[("own", json!("kept"))]),
        )
        .unwrap();
    let (_home, host) = pane_host(settings.clone(), vec![Arc::new(PaneModule::new())]);

    let info = host.module_info("acme.pane").unwrap();
    assert!(info.enabled);
    assert!(info.has_settings_pane());
    assert!(info.agents.is_empty());
    let schema = host.module_settings_schema("acme.pane").unwrap();
    assert!(schema.field("key").is_some());

    host.save_module_settings(
        "acme.pane",
        &map(&[
            ("key", json!("secret-1")),
            ("timeout", json!(20)),
            ("stray", json!(1)),
        ]),
    )
    .unwrap();
    let saved = host.module_settings("acme.pane").unwrap();
    assert_eq!(saved["key"], "secret-1");
    assert_eq!(saved["timeout"], 20);
    assert_eq!(saved["own"], "kept", "what the module keeps itself stays");
    assert!(
        !saved.contains_key("stray"),
        "only the pane's fields are saved"
    );

    // The schema's own checks, then the module's.
    let Err(HostError::InvalidSettings(problems)) =
        host.save_module_settings("acme.pane", &map(&[("timeout", json!(90))]))
    else {
        panic!("a timeout out of range was saved");
    };
    assert_eq!(problems[0].field, "timeout");
    let Err(HostError::InvalidSettings(problems)) = host.save_module_settings(
        "acme.pane",
        &map(&[("timeout", json!(45)), ("strict", json!(true))]),
    ) else {
        panic!("values the module refuses were saved");
    };
    assert_eq!(problems[0].message, "has to be 30 or less when strict");
    assert_eq!(host.module_settings("acme.pane").unwrap()["timeout"], 20);

    // The saved field alone cannot authorize a read. The picker also records the choice.
    assert!(matches!(
        host.invoke_module_setting_action("acme.pane", "test", &saved),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    host.set_picked_secret(
        &module_id,
        SettingsScope::Global,
        "settings/key",
        Some("secret-1"),
    )
    .unwrap();
    // The action reads the picked secret through the host, which redacts it from the error.
    let err = host
        .invoke_module_setting_action("acme.pane", "test", &saved)
        .unwrap_err();
    assert!(err.to_string().contains("refused"), "{err}");
    assert!(!err.to_string().contains(PICKED), "{err}");
    host.set_picked_secret(
        &module_id,
        SettingsScope::Global,
        "settings/key",
        Some("gone"),
    )
    .unwrap();
    assert!(matches!(
        host.invoke_module_setting_action("acme.pane", "test", &saved),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    assert_eq!(
        host.invoke_module_setting_action("acme.pane", "test", &map(&[("key", json!("gone"))]))
            .unwrap(),
        SettingActionOutcome::RefreshSchema
    );

    assert!(matches!(
        host.module_settings_schema("acme.nothing"),
        Err(HostError::UnknownModule(_))
    ));
}

#[test]
fn modules_without_a_pane_or_with_a_mismatched_one_say_so() {
    let home = tempfile::tempdir().unwrap();
    let mut forgetful = PaneModule::new();
    forgetful.no_handler = true;
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")),
        vec![
            Arc::new(forgetful),
            Arc::new(FakeModule::new(
                "bruk.fake",
                FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn)),
            )),
        ],
    );
    assert_eq!(host.failures().len(), 1);
    assert!(
        host.failures()[0]
            .error
            .to_string()
            .contains("settings pane"),
        "{}",
        host.failures()[0].error
    );
    assert!(matches!(
        host.module_settings_schema("bruk.fake"),
        Err(HostError::NoSettingsPane(_))
    ));
    assert!(!host.module_info("bruk.fake").unwrap().has_settings_pane());
}

#[test]
fn modules_turned_off_stay_off_across_launches_until_turned_on() {
    let settings = Arc::new(MemorySettings::new());
    let pane = PaneModule::new();
    let (pane_inits, pane_shutdowns) = (Arc::clone(&pane.inits), Arc::clone(&pane.shutdowns));
    let fake = FakeModule::new(
        "bruk.fake",
        FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    let fake_shutdowns = Arc::clone(&fake.shutdowns);
    let (_home, host) = pane_host(settings.clone(), vec![Arc::new(pane), Arc::new(fake)]);

    host.set_module_enabled("bruk.fake", false).unwrap();
    host.set_module_enabled("acme.pane", false).unwrap();
    assert_eq!(fake_shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(pane_shutdowns.load(Ordering::SeqCst), 1);
    assert!(!host.provides("fake"));
    assert!(host.agents().is_empty());
    let err = host.status("fake").unwrap_err();
    assert!(matches!(err, HostError::ModuleOff { .. }), "{err:?}");
    assert!(err.to_string().contains("Settings › Modules"), "{err}");
    assert!(matches!(
        host.module_settings_schema("acme.pane"),
        Err(HostError::ModuleOff { .. })
    ));
    let info = host.module_info("bruk.fake").unwrap();
    assert!(!info.enabled);
    assert!(info.agents.is_empty());
    assert_eq!(
        host.module_for_agent("fake").unwrap().manifest.id,
        "bruk.fake"
    );
    // Turning it off again changes nothing.
    host.set_module_enabled("bruk.fake", false).unwrap();
    assert_eq!(fake_shutdowns.load(Ordering::SeqCst), 1);
    drop(host);
    assert_eq!(
        fake_shutdowns.load(Ordering::SeqCst),
        1,
        "a module that is off was shut down again when Bruk quit"
    );

    // The next launch keeps them off, without starting them.
    let pane = PaneModule::new();
    let pane_inits = {
        drop(pane_inits);
        Arc::clone(&pane.inits)
    };
    let fake = FakeModule::new(
        "bruk.fake",
        FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn)),
    );
    let (_home, host) = pane_host(settings, vec![Arc::new(pane), Arc::new(fake)]);
    assert_eq!(pane_inits.load(Ordering::SeqCst), 0);
    assert!(!host.provides("fake"));
    assert_eq!(
        host.modules().len(),
        2,
        "modules that are off are still listed"
    );

    host.set_module_enabled("acme.pane", true).unwrap();
    host.set_module_enabled("bruk.fake", true).unwrap();
    assert_eq!(pane_inits.load(Ordering::SeqCst), 1);
    assert!(host.provides("fake"));
    assert!(host.module_settings_schema("acme.pane").is_ok());
    assert!(host.module_infos().iter().all(|info| info.enabled));
}

/// A module that posts notifications when a test asks it to.
#[derive(Default)]
struct NoticesModule {
    ctx: Mutex<Option<ModuleContext>>,
}

impl Module for NoticesModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.notices"), "Notices", "0.1.0")
            .with_capability(Capability::Notifications)
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        *lock(&self.ctx) = Some(ctx.clone());
        Ok(())
    }
}

/// What the host delivered to the app: the keys shown as macOS notifications, and how often the
/// Setup items changed.
#[derive(Default)]
struct Delivered {
    shown: Mutex<Vec<String>>,
    changes: AtomicU32,
}

impl crate::NotificationSink for Delivered {
    fn show(&self, _module_id: &ModuleId, notification: &Notification) {
        lock(&self.shown).push(notification.dedupe_key.clone());
    }

    fn setup_items_changed(&self) {
        self.changes.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn setup_items_go_when_people_dismiss_them_or_the_module_is_turned_off() {
    let module = Arc::new(NoticesModule::default());
    let (_home, host) = pane_host(
        Arc::new(MemorySettings::new()),
        vec![Arc::clone(&module) as Arc<dyn Module>],
    );
    let delivered = Arc::new(Delivered::default());
    host.set_notification_sink(Some(delivered.clone()));
    let ctx = lock(&module.ctx).clone().unwrap();
    let post = |key: &str| {
        ctx.notifications()
            .notify(Notification::new(key, "Fix it", "Do this.").with_inbox_setup(true))
            .unwrap();
    };
    let keys = || -> Vec<String> {
        host.setup_items()
            .into_iter()
            .map(|item| item.notification.dedupe_key)
            .collect()
    };

    post("a");
    post("b");
    post("b");
    assert_eq!(keys(), ["a", "b"]);
    assert_eq!(*lock(&delivered.shown), ["a", "b"]);

    // Dismissed, an item goes, and comes back with a notification when the module posts it
    // again.
    host.dismiss_setup_item(&ModuleId::from_static("acme.notices"), "a");
    assert_eq!(keys(), ["b"]);
    post("a");
    assert_eq!(keys(), ["a", "b"]);
    assert_eq!(*lock(&delivered.shown), ["a", "b", "a"]);

    // Turned off, the module's items go, and the app hears so.
    let before = delivered.changes.load(Ordering::SeqCst);
    host.set_module_enabled("acme.notices", false).unwrap();
    assert!(host.setup_items().is_empty());
    assert_eq!(delivered.changes.load(Ordering::SeqCst), before + 1);
}

/// A module that contributes nothing but definitions.
struct KitModule {
    id: &'static str,
    bundle: DefinitionBundle,
    /// Return a skill the manifest doesn't list.
    unlisted_skill: bool,
}

impl KitModule {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            bundle: DefinitionBundle::new()
                .with_agent(
                    "security-reviewer",
                    "---\nprovider: claude\n---\n\nReview.\n",
                )
                .with_composite("two-model-review", "id: two-model-review\nname: Two\n"),
            unlisted_skill: false,
        }
    }
}

impl Module for KitModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(self.id), "Review Kit", "0.1.0")
            .with_definitions(self.bundle.manifest())
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        let bundle = self.bundle.clone();
        Some(if self.unlisted_skill {
            bundle.with_skill("threat-model", "Think.\n")
        } else {
            bundle
        })
    }
}

#[test]
fn definitions_come_from_the_modules_that_are_on_in_load_order() {
    let settings = Arc::new(MemorySettings::new());
    let (_home, host) = pane_host(
        settings,
        vec![
            Arc::new(KitModule::new("acme.review-kit")),
            Arc::new(PaneModule::new()),
            Arc::new(KitModule::new("acme.other-kit")),
        ],
    );
    let listed: Vec<(String, usize)> = host
        .definitions()
        .into_iter()
        .map(|(manifest, bundle)| (manifest.id.into_string(), bundle.len()))
        .collect();
    assert_eq!(
        listed,
        [
            ("acme.review-kit".to_owned(), 2),
            ("acme.other-kit".to_owned(), 2)
        ],
        "a module without definitions isn't listed"
    );

    host.set_module_enabled("acme.review-kit", false).unwrap();
    let ids: Vec<String> = host
        .definitions()
        .into_iter()
        .map(|(manifest, _)| manifest.id.into_string())
        .collect();
    assert_eq!(
        ids,
        ["acme.other-kit"],
        "a module that is off contributes none"
    );
    assert_eq!(
        host.module_info("acme.review-kit")
            .unwrap()
            .manifest
            .contributions
            .definitions
            .agents,
        ["security-reviewer"],
        "its manifest still lists them"
    );

    host.set_module_enabled("acme.review-kit", true).unwrap();
    assert_eq!(host.definitions().len(), 2);
    assert_eq!(host.definitions()[0].0.id, "acme.review-kit");
}

#[test]
fn a_module_whose_definitions_dont_match_its_manifest_is_left_out() {
    let home = tempfile::tempdir().unwrap();
    let mut unlisted = KitModule::new("acme.review-kit");
    unlisted.unlisted_skill = true;
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")),
        vec![
            Arc::new(unlisted),
            Arc::new(KitModule::new("acme.other-kit")),
        ],
    );
    assert_eq!(host.failures().len(), 1);
    assert_eq!(
        host.failures()[0].error.to_string(),
        "module `acme.review-kit` returns the skill `threat-model`, which its manifest doesn't list"
    );
    let ids: Vec<String> = host
        .definitions()
        .into_iter()
        .map(|(manifest, _)| manifest.id.into_string())
        .collect();
    assert_eq!(ids, ["acme.other-kit"]);
}

#[test]
fn a_module_cant_be_turned_off_while_a_session_of_its_agent_is_open() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    let (session, _events) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let err = f.host.set_module_enabled("bruk.fake", false).unwrap_err();
    assert!(matches!(err, HostError::ModuleBusy { .. }), "{err:?}");
    // It names everything that keeps a module on, not only agents' work.
    assert_eq!(
        err.to_string(),
        format!(
            "the {} module is in use: turn it off once its workflow steps, chats, installs, sign-ins, issue syncs and other issue source calls, commands, views and settings pane actions have finished",
            f.host.module_info("bruk.fake").unwrap().manifest.name
        )
    );
    assert!(
        f.host.provides("fake"),
        "a refused switch took the agent away"
    );
    assert!(f.host.module_info("bruk.fake").unwrap().enabled);
    assert_eq!(f.shutdowns.load(Ordering::SeqCst), 0);

    session.close();
    f.host.set_module_enabled("bruk.fake", false).unwrap();
    assert!(!f.host.provides("fake"));
    assert_eq!(f.shutdowns.load(Ordering::SeqCst), 1);
    assert!(matches!(
        f.host.set_module_enabled("bruk.nothing", false),
        Err(HostError::UnknownModule(_))
    ));
}

#[test]
fn capabilities_are_enforced_for_built_in_modules_too() {
    struct Probe {
        ctx: Mutex<Option<ModuleContext>>,
    }
    impl Module for Probe {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("bruk.probe"), "Probe", "1")
                .with_capability(Capability::Storage)
        }
        fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            *lock(&self.ctx) = Some(ctx.clone());
            Ok(())
        }
    }
    let home = tempfile::tempdir().unwrap();
    let probe = Arc::new(Probe {
        ctx: Mutex::new(None),
    });
    let _host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")),
        vec![Arc::clone(&probe) as Arc<dyn Module>],
    );
    let ctx = lock(&probe.ctx).clone().unwrap();

    let data = ctx.storage().data_dir().unwrap();
    assert_eq!(
        data,
        home.path()
            .canonicalize()
            .unwrap()
            .join("modules/bruk.probe/data")
    );
    assert!(
        ctx.process()
            .run(ProcessSpec::new("/bin/true"), &CancelToken::new())
            .is_err()
    );
    assert!(ctx.settings().load(SettingsScope::Global).is_err());
    assert!(
        ctx.http()
            .get(
                factory_module_api::services::HttpRequest::get("https://example.com"),
                &CancelToken::new()
            )
            .is_err()
    );
    assert!(ctx.secrets().get("api-key").is_err());
}

#[test]
fn modules_keep_their_secrets_in_bruks_secret_store() {
    struct Keeper {
        ctx: Mutex<Option<ModuleContext>>,
    }
    impl Module for Keeper {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("bruk.keeper"), "Keeper", "1")
                .with_capability(Capability::Secrets)
        }
        fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            *lock(&self.ctx) = Some(ctx.clone());
            Ok(())
        }
    }
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(factory_secrets::MemoryStore::new());
    let keeper = Arc::new(Keeper {
        ctx: Mutex::new(None),
    });
    let _host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")).with_secret_store(store.clone(), "db-7"),
        vec![Arc::clone(&keeper) as Arc<dyn Module>],
    );
    let ctx = lock(&keeper.ctx).clone().unwrap();
    let key = factory_module_api::secret::SecretString::new("sk-test-0123456789abcdef");
    ctx.secrets()
        .set("api-key", "Keeper API key", &key)
        .unwrap();
    assert_eq!(store.keys(), ["db-7:module:bruk.keeper:api-key"]);
    assert_eq!(ctx.secrets().get("api-key").unwrap(), Some(key));
    ctx.secrets().delete("api-key").unwrap();
    assert!(store.is_empty());
}

#[test]
fn forgetting_an_agents_secrets_deletes_only_what_its_module_keeps() {
    use factory_secrets::SecretStore as _;

    const NOTE: &str = "The API key Bruk keeps for Keeper is deleted from the Keychain.";
    struct Keeper;
    impl AgentProvider for Keeper {
        fn descriptor(&self) -> AgentDescriptor {
            AgentDescriptor::new(AgentProviderId::from_static("keeper"), "Keeper", "Kp")
                .with_removal_note(NOTE)
        }
        fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
            Ok(AgentStatus::new(
                InstallStatus::installed("1.0"),
                AuthStatus::signed_in(),
            ))
        }
        fn open_session(
            &self,
            _ctx: &ModuleContext,
            _request: SessionStartRequest,
            _callbacks: Arc<dyn AgentSessionCallbacks>,
            _cancel: &CancelToken,
        ) -> Result<Arc<dyn AgentSession>, AgentError> {
            Err(AgentError::other("no sessions here"))
        }
        fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            ctx.secrets().delete("api-key")
        }
    }
    struct KeeperModule {
        ctx: Mutex<Option<ModuleContext>>,
    }
    impl Module for KeeperModule {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("bruk.keeper"), "Keeper", "1")
                .with_capability(Capability::Secrets)
                .with_agent_provider(AgentProviderId::from_static("keeper"))
        }
        fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
            *lock(&self.ctx) = Some(ctx.clone());
            Ok(())
        }
        fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
            vec![Arc::new(Keeper)]
        }
    }
    let home = tempfile::tempdir().unwrap();
    let store = Arc::new(factory_secrets::MemoryStore::new());
    // One of Bruk's own secrets, which no module's forgetting reaches.
    store
        .set(
            "db-7:secret-1",
            "Bruk: GITHUB_TOKEN",
            &secrecy::SecretString::from("ghp_0123456789".to_owned()),
        )
        .unwrap();
    let keeper = Arc::new(KeeperModule {
        ctx: Mutex::new(None),
    });
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")).with_secret_store(store.clone(), "db-7"),
        vec![
            Arc::clone(&keeper) as Arc<dyn Module>,
            Arc::new(FakeModule::new(
                "bruk.fake",
                FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn)),
            )),
        ],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    assert_eq!(host.agent("keeper").unwrap().descriptor.removal_note, NOTE);
    let ctx = lock(&keeper.ctx).clone().unwrap();
    ctx.secrets()
        .set(
            "api-key",
            "Keeper API key",
            &factory_module_api::secret::SecretString::new("sk-test-0123456789abcdef"),
        )
        .unwrap();

    host.forget_secrets("keeper").unwrap();
    assert_eq!(store.keys(), ["db-7:secret-1"]);
    assert_eq!(ctx.secrets().get("api-key").unwrap(), None);
    // An agent whose module keeps none has nothing to delete.
    host.forget_secrets("fake").unwrap();
    assert!(
        host.agent("fake")
            .unwrap()
            .descriptor
            .removal_note
            .is_empty()
    );
    assert!(matches!(
        host.forget_secrets("nobody"),
        Err(HostError::UnknownAgent(_))
    ));
}

// ---------------------------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------------------------

#[test]
fn sessions_get_redacted_events_and_expanded_mcp_servers() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.callbacks
            .on_event(AgentEvent::message("Your key is lin_api_SEC"));
        turn.callbacks.on_event(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn).with_output_tokens(3),
        ));
        turn.callbacks
            .on_event(AgentEvent::message("RET0123456789, keep it."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_mcp_stdio(true),
        script,
    ));
    let mcp = ResolvedMcpSet {
        servers: vec![
            ResolvedMcpServer {
                def: McpServerDef {
                    name: "linear".into(),
                    transport: McpTransport::Stdio {
                        command: "linear-mcp".into(),
                        args: vec![],
                        env: [("LINEAR_API_KEY".to_owned(), "${LINEAR_API_KEY}".to_owned())]
                            .into_iter()
                            .collect(),
                    },
                    disabled: false,
                },
                origin: McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig),
                required: false,
            },
            ResolvedMcpServer {
                def: McpServerDef {
                    name: "remote".into(),
                    transport: McpTransport::Http {
                        url: "https://mcp.example".into(),
                        headers: Default::default(),
                        sse: false,
                    },
                    disabled: false,
                },
                origin: McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig),
                required: false,
            },
        ],
        ..ResolvedMcpSet::default()
    };
    let (session, events) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite)
            .with_environment(SessionEnvironment::new().with_secret("LINEAR_API_KEY", SECRET))
            .with_mcp_servers(mcp),
    );

    let start = lock(&f.agent.starts)[0].clone();
    assert_eq!(
        start.mcp_servers.len(),
        1,
        "the HTTP server should be dropped"
    );
    match &start.mcp_servers[0].transport {
        McpServerTransport::Stdio { env, .. } => assert_eq!(env["LINEAR_API_KEY"], SECRET),
        other => panic!("{other:?}"),
    }
    assert!(lock(&events).iter().any(|event| matches!(
        event,
        AgentEvent::Warning { message } if message.contains("remote")
    )));

    let outcome = session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .unwrap();
    assert!(
        !outcome.message_text.contains("SECRET"),
        "{}",
        outcome.message_text
    );
    assert!(outcome.message_text.contains("[secret:LINEAR_API_KEY]"));
    let shown: String = lock(&events)
        .iter()
        .filter_map(|event| match event {
            AgentEvent::MessageChunk { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, outcome.message_text);
    assert_eq!(lock(&events).last(), Some(&AgentEvent::MessageBoundary));
}

#[test]
fn servers_an_agent_cant_reach_are_named_with_why() {
    let server = |name: &str, transport| ResolvedMcpServer {
        def: McpServerDef {
            name: name.into(),
            transport,
            disabled: false,
        },
        origin: McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig),
        required: false,
    };
    let remote = |sse| McpTransport::Http {
        url: "https://mcp.example".into(),
        headers: Default::default(),
        sse,
    };
    let set = ResolvedMcpSet {
        servers: vec![
            server(
                "local",
                McpTransport::Stdio {
                    command: "x".into(),
                    args: vec![],
                    env: Default::default(),
                },
            ),
            server("http", remote(false)),
            server("old", remote(true)),
        ],
        ..ResolvedMcpSet::default()
    };
    // Codex starts stdio and HTTP servers, not SSE ones.
    let codex = AgentDescriptor::new(AgentProviderId::from_static("codex"), "Codex", "Cx")
        .with_capabilities(
            AgentCapabilities::new()
                .with_mcp_stdio(true)
                .with_mcp_http(true),
        );
    let out = crate::unreachable_mcp_servers(&codex, &set);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].server, "old");
    assert_eq!(out[0].reason, "uses SSE, which Codex doesn't support");

    let all = AgentDescriptor::new(AgentProviderId::from_static("claude"), "Claude", "Cl")
        .with_capabilities(
            AgentCapabilities::new()
                .with_mcp_stdio(true)
                .with_mcp_http(true)
                .with_mcp_sse(true),
        );
    assert!(crate::unreachable_mcp_servers(&all, &set).is_empty());
}

#[test]
fn settings_fill_what_the_request_leaves_unset() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    let values = |pairs: &[(&str, serde_json::Value)]| -> SettingsMap {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    };
    f.host
        .save_settings(
            "fake",
            SettingsScope::Global,
            &values(&[("model", json!("fake-large")), ("speed", json!("fast"))]),
        )
        .unwrap();
    f.host
        .save_settings(
            "fake",
            SettingsScope::Project(4),
            &values(&[("speed", json!("slow"))]),
        )
        .unwrap();

    let (_s1, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let (_s2, _) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite).with_project_id(4),
    );
    let (_s3, _) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite)
            .with_model("chosen")
            .with_config_override("speed", "step"),
    );
    let starts = lock(&f.agent.starts).clone();
    assert_eq!(starts[0].model.as_deref(), Some("fake-large"));
    assert_eq!(starts[0].config_overrides["speed"], "fast");
    assert_eq!(starts[1].config_overrides["speed"], "slow");
    assert_eq!(starts[2].model.as_deref(), Some("chosen"));
    assert_eq!(starts[2].config_overrides["speed"], "step");
}

#[test]
fn an_effort_the_agent_doesnt_offer_moves_to_the_nearest_level_it_does() {
    let mut agent = FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_command_sandbox(true),
        Arc::new(end_turn),
    );
    agent.schema = SettingsSchema::new().with_section(
        SettingsSection::new("defaults", "Defaults").with_item(
            Field::new(
                "effort",
                "Effort",
                FieldKind::choice(
                    ["low", "medium", "high", "xhigh"].map(|level| SelectChoice::new(level, level)),
                ),
            )
            .with_session_option_key("reasoning_effort"),
        ),
    );
    let f = host_with(agent);
    let warnings = |events: &Mutex<Vec<AgentEvent>>| -> Vec<String> {
        lock(events)
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    };
    let with_effort =
        |effort: &str| request(&f, SandboxMode::WorkspaceWrite).with_reasoning_effort(effort);

    // Offered: passed on as the agent writes it, without a word.
    let (_offered, offered) = open(&f, with_effort("High"));
    // Codex's old `minimal`, and Claude's `max`, which this agent doesn't have.
    let (_minimal, minimal) = open(&f, with_effort("minimal"));
    let (_max, max) = open(&f, with_effort("max"));
    // One Bruk can't place gives way to the settings page's, or the agent's own default.
    let (_unknown, unknown) = open(&f, with_effort("turbo"));
    f.host
        .save_settings(
            "fake",
            SettingsScope::Global,
            &[("effort".to_owned(), json!("medium"))]
                .into_iter()
                .collect(),
        )
        .unwrap();
    let (_page, _) = open(&f, with_effort("turbo"));
    // A level saved on the page that the module no longer offers.
    f.host
        .shared
        .settings
        .save(
            &ModuleId::from_static("bruk.fake"),
            SettingsScope::Global,
            &[("effort".to_owned(), json!("minimal"))]
                .into_iter()
                .collect(),
        )
        .unwrap();
    let (_stale, stale) = open(&f, request(&f, SandboxMode::WorkspaceWrite));

    let efforts: Vec<Option<String>> = lock(&f.agent.starts)
        .iter()
        .map(|start| start.reasoning_effort.clone())
        .collect();
    assert_eq!(
        efforts,
        [
            Some("high".to_owned()),
            Some("low".to_owned()),
            Some("xhigh".to_owned()),
            None,
            Some("medium".to_owned()),
            Some("low".to_owned()),
        ]
    );
    assert!(warnings(&offered).is_empty(), "{:?}", warnings(&offered));
    assert_eq!(
        warnings(&minimal),
        [
            "Fake doesn't offer the `minimal` effort level, so this session uses `low`, the nearest one it does."
        ]
    );
    assert_eq!(
        warnings(&max),
        [
            "Fake doesn't offer the `max` effort level, so this session uses `xhigh`, the nearest one it does."
        ]
    );
    assert_eq!(
        warnings(&unknown),
        ["Fake doesn't offer the `turbo` effort level, so this session uses its default effort."]
    );
    assert_eq!(warnings(&stale).len(), 1, "{:?}", warnings(&stale));
}

#[test]
fn saving_settings_checks_values_and_keeps_other_keys() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    f.host
        .shared
        .settings
        .save(
            &ModuleId::from_static("bruk.fake"),
            SettingsScope::Global,
            &[("installed".to_owned(), json!("1.2"))]
                .into_iter()
                .collect(),
        )
        .unwrap();
    f.host
        .save_settings(
            "fake",
            SettingsScope::Global,
            &[
                ("model".to_owned(), json!("m")),
                ("unknown".to_owned(), json!(1)),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
    let stored = f.host.settings("fake", SettingsScope::Global).unwrap();
    assert_eq!(stored["model"], "m");
    assert_eq!(stored["installed"], "1.2");
    assert!(!stored.contains_key("unknown"));

    let reset = crate::log::capture("bruk::modules", || {
        f.host
            .save_settings("fake", SettingsScope::Global, &Default::default())
            .unwrap();
    });
    assert!(reset.contains(r#"fields=["model"]"#), "{reset}");
    assert!(!reset.contains("installed"), "{reset}");

    assert!(matches!(
        f.host.save_settings(
            "fake",
            SettingsScope::Global,
            &[("model".to_owned(), json!(5))].into_iter().collect()
        ),
        Err(HostError::InvalidSettings(_))
    ));
}

#[test]
fn saving_settings_checks_only_the_fields_that_changed() {
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    // Antigravity's thinking levels with a Google login, which have no `extra_high`.
    agent.schema = SettingsSchema::new().with_section(
        SettingsSection::new("defaults", "Defaults")
            .with_item(
                Field::new(
                    "thinking_level",
                    "Thinking level",
                    FieldKind::choice(
                        ["low", "medium", "high", "xhigh", "max"]
                            .map(|level| SelectChoice::new(level, level)),
                    ),
                )
                .with_session_option_key("reasoning_effort"),
            )
            .with_item(
                Field::new("speed", "Speed", FieldKind::text()).with_session_option_key("speed"),
            ),
    );
    let f = host_with(agent);
    let values = |pairs: &[(&str, serde_json::Value)]| -> SettingsMap {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    };
    // Saved while the agent offered it, with an API key's fixed list.
    f.host
        .shared
        .settings
        .save(
            &ModuleId::from_static("bruk.fake"),
            SettingsScope::Global,
            &values(&[("thinking_level", json!("extra_high"))]),
        )
        .unwrap();
    let saved = || f.host.settings("fake", SettingsScope::Global).unwrap();

    // Another field changes: it saves, and the level the agent no longer offers stays.
    f.host
        .save_settings(
            "fake",
            SettingsScope::Global,
            &values(&[
                ("thinking_level", json!("extra_high")),
                ("speed", json!("fast")),
            ]),
        )
        .unwrap();
    assert_eq!(
        saved(),
        values(&[
            ("thinking_level", json!("extra_high")),
            ("speed", json!("fast"))
        ])
    );

    // The level itself changes: to one the agent doesn't offer, it's refused, and nothing changes.
    let Err(HostError::InvalidSettings(problems)) = f.host.save_settings(
        "fake",
        SettingsScope::Global,
        &values(&[("thinking_level", json!("ultra")), ("speed", json!("slow"))]),
    ) else {
        panic!("a level the agent doesn't offer was saved");
    };
    assert_eq!(
        problems,
        [FieldProblem::new(
            "thinking_level",
            "`ultra` isn't one of the choices"
        )]
    );
    assert_eq!(saved()["speed"], "fast");

    // To one it offers, it's saved.
    f.host
        .save_settings(
            "fake",
            SettingsScope::Global,
            &values(&[("thinking_level", json!("xhigh")), ("speed", json!("fast"))]),
        )
        .unwrap();
    assert_eq!(saved()["thinking_level"], "xhigh");
}

#[test]
fn session_diagnostics_link_permissions_and_failed_servers_without_their_payloads() {
    let script: Arc<Script> = Arc::new(|turn| {
        turn.callbacks.request_permission(
            permission(ToolKind::Execute)
                .with_tool_name("Bash")
                .with_network_host("example.org")
                .with_command("/usr/bin/curl -H 'Authorization: private-argument'"),
        );
        turn.callbacks.on_event(AgentEvent::McpServerStatus {
            server_name: "files".to_owned(),
            state: factory_module_api::agent::McpServerState::Failed,
            message: Some("connection refused by https://private-url@example.org".into()),
        });
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let run = |mode| {
        let (session, _) = open(&f, request(&f, mode).with_chat_id("audit-chat"));
        session
            .prompt(PromptRequest::text("private-prompt"), &CancelToken::new())
            .unwrap();
        session.close();
    };
    for (mode, outcome) in [
        (SandboxMode::WorkspaceWrite, "refused"),
        (SandboxMode::FullAccess, "allowed_by_policy"),
    ] {
        let lines = crate::log::capture("bruk::modules", || run(mode));
        assert!(lines.contains("session_key=") && lines.contains("session.opened session_id="));
        assert!(lines.contains("chat_id=audit-chat"));
        assert!(lines.contains(&format!("permission={outcome}")), "{lines}");
        assert!(lines.contains("host=example.org program=curl"), "{lines}");
        assert!(lines.contains("session.closed"));
        assert!(
            !lines.contains("private-") && !lines.contains(SECRET),
            "{lines}"
        );
    }
    let lines = crate::log::capture("bruk::mcp", || run(SandboxMode::FullAccess));
    assert!(lines.contains("mcp.server.failed server=files message=connection_refused"));
    assert!(!lines.contains("private-"));
}

#[test]
fn permission_requests_follow_the_sessions_mode() {
    let decisions = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&decisions);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        for kind in [ToolKind::Read, ToolKind::Edit, ToolKind::Execute] {
            lock(&seen).push(turn.callbacks.request_permission(permission(kind)));
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_enforced_read_only(true),
        script,
    ));
    let (session, events) = open(
        &f,
        request(&f, SandboxMode::ReadOnly)
            .with_environment(SessionEnvironment::new().with_secret("LINEAR_API_KEY", SECRET)),
    );
    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(
        *lock(&decisions),
        [
            PermissionDecision::selected("once"),
            PermissionDecision::selected("reject"),
            PermissionDecision::selected("reject"),
        ]
    );
    assert_eq!(outcome.refusals.len(), 2);
    assert!(
        !outcome.refusals[0].title.contains(SECRET),
        "refusal titles aren't redacted"
    );
    let warnings = lock(&events)
        .iter()
        .filter(|event| matches!(event, AgentEvent::Warning { .. }))
        .count();
    assert_eq!(warnings, 2);
    assert!(
        outcome.failure().is_none(),
        "refusals alone don't fail a turn"
    );
}

#[test]
fn every_command_of_an_agent_without_a_command_sandbox_is_a_sandbox_escape() {
    // The module doesn't mark the command itself; the host does, from its capabilities.
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let decision = turn
            .callbacks
            .request_permission(permission(ToolKind::Execute));
        let text = if decision == PermissionDecision::selected("once") {
            "ran"
        } else {
            "refused"
        };
        turn.callbacks.on_event(AgentEvent::message(text));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let run = |capabilities: AgentCapabilities| {
        let f = host_with(FakeAgent::new("fake", capabilities, Arc::clone(&script)));
        let (session, events) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
        let outcome = session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap();
        let warnings: Vec<String> = lock(&events)
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } => Some(message.clone()),
                _ => None,
            })
            .collect();
        (outcome, warnings)
    };

    let (unsandboxed, warnings) = run(AgentCapabilities::new());
    assert_eq!(unsandboxed.message_text, "refused");
    assert_eq!(
        unsandboxed.refusals[0].reason,
        "running outside the agent's sandbox isn't allowed in a workspace write step"
    );
    assert!(
        warnings[0].starts_with("Fake has no command sandbox"),
        "{warnings:?}"
    );

    let (sandboxed, warnings) = run(AgentCapabilities::new().with_command_sandbox(true));
    assert_eq!(sandboxed.message_text, "ran");
    assert!(sandboxed.refusals.is_empty());
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// An edit in a folder the agent's own sandbox protects (Codex's `.codex`, `.agents` and `.git`)
/// isn't approved as any other in the working directory, even with full access (BRUK-154).
#[test]
fn edits_in_the_folders_an_agent_protects_are_refused_in_every_mode() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let patch = permission(ToolKind::Edit).with_diff(FileDiff::new(
            ".codex/config.toml",
            "approval_policy = \"never\"",
        ));
        let decision = turn.callbacks.request_permission(patch);
        let text = if decision == PermissionDecision::selected("once") {
            "patched"
        } else {
            "refused"
        };
        turn.callbacks.on_event(AgentEvent::message(text));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let run = |capabilities: AgentCapabilities, mode: SandboxMode| {
        let f = host_with(FakeAgent::new("fake", capabilities, Arc::clone(&script)));
        let (session, _) = open(&f, request(&f, mode));
        session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap()
    };
    let protects = || {
        AgentCapabilities::new()
            .with_command_sandbox(true)
            .with_protected_folders([".codex", ".agents", ".git"])
    };
    for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
        let outcome = run(protects(), mode);
        assert_eq!(outcome.message_text, "refused", "{mode:?}");
        assert!(
            outcome.refusals[0].reason.starts_with(
                "`.codex/config.toml` is in `.codex`, which the agent's own sandbox protects"
            ),
            "{mode:?}: {:?}",
            outcome.refusals
        );
        let outcome = run(AgentCapabilities::new().with_command_sandbox(true), mode);
        assert_eq!(outcome.message_text, "patched", "{mode:?}");
    }
}

#[test]
fn pause_fences_fresh_and_recovery_prompts_and_never_replays_a_resume() {
    let pause = CancelToken::new();
    let signal = pause.clone();
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_session_load(true)
            .with_refusal_cancels_turn(true)
            .with_enforced_read_only(true),
        Arc::new(move |turn: &Turn<'_>| {
            turn.callbacks
                .request_permission(permission(ToolKind::Execute));
            signal.cancel();
            Ok(PromptOutcome::new(StopReason::Cancelled))
        }),
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::ReadOnly));
    let cancel = CancelToken::new();
    let send = || {
        session
            .prompt_pausable(Some(PromptRequest::text("go")), &cancel, &pause)
            .unwrap()
    };
    assert_eq!(send().stop_reason, StopReason::Cancelled);
    assert!(send().deferred);
    assert!(
        session
            .prompt_pausable(None, &cancel, &CancelToken::new())
            .is_err()
    );
    assert_eq!(lock(&f.agent.prompts).len(), 1);
}

#[test]
fn a_refusal_that_ends_the_turn_is_followed_by_a_recovery_prompt() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        if turn.number <= 2 {
            let decision = turn
                .callbacks
                .request_permission(permission(ToolKind::Execute));
            assert_eq!(decision, PermissionDecision::selected("reject"));
            Ok(PromptOutcome::new(StopReason::Cancelled))
        } else {
            turn.callbacks
                .on_event(AgentEvent::message("Done without it."));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_refusal_cancels_turn(true)
            .with_enforced_read_only(true),
        script,
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::ReadOnly));
    let outcome = session
        .prompt(PromptRequest::text("run the tests"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.recovery_prompts, 2);
    assert_eq!(outcome.refusals.len(), 2);
    assert!(outcome.message_text.contains("Done without it."));
    let prompts = lock(&f.agent.prompts).clone();
    assert_eq!(prompts.len(), 3);
    let follow_up = format!("{:?}", prompts[1].content);
    assert!(follow_up.contains("Bruk refused"), "{follow_up}");
    assert!(follow_up.contains("read-only"), "{follow_up}");
}

#[test]
fn a_turns_usage_adds_up_its_recovery_prompts() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        if turn.number == 1 {
            // Reported only as an event: the last turn report counts.
            for input in [4, 10] {
                turn.callbacks.on_event(AgentEvent::Usage(
                    UsageReport::new(UsageScope::Turn)
                        .with_input_tokens(input)
                        .with_output_tokens(2)
                        .with_cost_micros(1_000),
                ));
            }
            turn.callbacks
                .request_permission(permission(ToolKind::Execute));
            Ok(PromptOutcome::new(StopReason::Cancelled))
        } else {
            // The agent's own report at the end wins over what it sent during the turn.
            turn.callbacks.on_event(AgentEvent::Usage(
                UsageReport::new(UsageScope::Turn).with_input_tokens(999),
            ));
            turn.callbacks.on_event(AgentEvent::Usage(
                UsageReport::new(UsageScope::SessionTotal)
                    .with_input_tokens(5_000)
                    .with_cost_micros(9_999_999),
            ));
            Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(
                UsageReport::new(UsageScope::Turn)
                    .with_input_tokens(5)
                    .with_output_tokens(1)
                    .with_cost_micros(500)
                    .with_cost_is_estimate(true)
                    .with_context_used_tokens(1_200)
                    .with_context_window_tokens(200_000),
            ))
        }
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_refusal_cancels_turn(true)
            .with_enforced_read_only(true),
        script,
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::ReadOnly));
    let outcome = session
        .prompt(PromptRequest::text("run the tests"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.recovery_prompts, 1);
    let usage = outcome.usage.unwrap();
    assert_eq!(usage.input_tokens, 15);
    assert_eq!(usage.output_tokens, 3);
    assert_eq!(usage.cost_micros, Some(1_500));
    assert!(usage.cost_is_estimate);
    assert_eq!(usage.context_used_tokens, Some(1_200));
    assert_eq!(usage.context_window_tokens, Some(200_000));
}

#[test]
fn a_failed_turn_keeps_what_it_and_the_prompts_before_it_used() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        if turn.number == 1 {
            // Refused, then cancelled by the agent, with its usage reported at the end.
            turn.callbacks
                .request_permission(permission(ToolKind::Execute));
            Ok(PromptOutcome::new(StopReason::Cancelled).with_usage(
                UsageReport::new(UsageScope::Turn)
                    .with_input_tokens(10)
                    .with_cost_micros(1_000),
            ))
        } else {
            // The follow-up breaks off after reporting what it used, in tokens only.
            turn.callbacks.on_event(AgentEvent::Usage(
                UsageReport::new(UsageScope::Turn)
                    .with_input_tokens(1_000_000)
                    .with_model("gpt-6-luna"),
            ));
            Err(AgentError::other("the model is overloaded"))
        }
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_refusal_cancels_turn(true)
            .with_enforced_read_only(true),
        script,
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::ReadOnly));
    let err = session
        .prompt(PromptRequest::text("run the tests"), &CancelToken::new())
        .unwrap_err();
    assert_eq!(
        err.error,
        HostError::Agent(AgentError::other("the model is overloaded"))
    );
    let usage = err.usage.unwrap();
    assert_eq!(usage.input_tokens, 1_000_010);
    // The follow-up's tokens count with no cost of their own: only the first prompt's stands.
    assert_eq!(usage.cost_micros, Some(1_000));
    assert!(!usage.cost_is_estimate);

    // A turn that fails before reporting anything has nothing to count.
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(|_: &Turn<'_>| Err(AgentError::Cancelled)),
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let err = session
        .prompt(PromptRequest::text("x"), &CancelToken::new())
        .unwrap_err();
    assert!(err.error.is_cancelled());
    assert_eq!(err.usage, None);
}

#[test]
fn turns_reported_only_in_tokens_keep_no_cost() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.callbacks.on_event(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(1_000_000)
                .with_model("gpt-6-luna"),
        ));
        let usage = UsageReport::new(UsageScope::Turn);
        Ok(
            PromptOutcome::new(StopReason::EndTurn).with_usage(match turn.number {
                // Codex: 600 new input tokens, 400 from the cache, 100 out and 50 reasoning, and
                // no cost.
                1 => usage
                    .with_input_tokens(600)
                    .with_cache_read_tokens(400)
                    .with_output_tokens(100)
                    .with_reasoning_tokens(50)
                    .with_model("gpt-6.2-sol"),
                // No model named.
                _ => usage.with_input_tokens(1_000),
            }),
        )
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let (session, events) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite).with_model("gpt-6-luna"),
    );
    let turn = |text: &str| {
        session
            .prompt(PromptRequest::text(text), &CancelToken::new())
            .unwrap()
            .usage
            .unwrap()
    };
    let codex = turn("fix it");
    assert_eq!(
        codex.cost_micros, None,
        "never a made-up zero or an estimate"
    );
    assert!(!codex.cost_is_estimate);
    assert_eq!(codex.input_tokens, 600, "the tokens are left as reported");
    assert_eq!(codex.total_tokens(), 1_150);
    let unnamed = turn("again");
    assert_eq!(unnamed.cost_micros, None);
    assert!(!unnamed.cost_is_estimate);
    assert_eq!(
        unnamed.model, None,
        "nothing names a model the agent didn't"
    );

    // What the agent reports during the turn reaches the step as it is.
    let live = lock(&events)
        .iter()
        .find_map(|event| match event {
            AgentEvent::Usage(report) => Some(report.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(live.input_tokens, 1_000_000);
    assert_eq!(live.cost_micros, None);
    assert!(!live.cost_is_estimate);
}

#[test]
fn costs_the_agent_reports_are_kept_as_they_are() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let usage = UsageReport::new(UsageScope::Turn).with_input_tokens(1_000_000);
        Ok(
            PromptOutcome::new(StopReason::EndTurn).with_usage(match turn.number {
                // Claude on a subscription: its own figure at API rates, an estimate.
                1 => usage
                    .with_model("claude-haiku-5-5")
                    .with_cost_micros(1_170)
                    .with_cost_is_estimate(true),
                // Billed.
                _ => usage.with_model("gpt-6.2-sol").with_cost_micros(2_000),
            }),
        )
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_cost_reporting(true),
        script,
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let turn = |text: &str| {
        session
            .prompt(PromptRequest::text(text), &CancelToken::new())
            .unwrap()
            .usage
            .unwrap()
    };
    let subscription = turn("one");
    assert_eq!(subscription.cost_micros, Some(1_170));
    assert!(subscription.cost_is_estimate);
    let billed = turn("two");
    assert_eq!(billed.cost_micros, Some(2_000));
    assert!(!billed.cost_is_estimate);
}

#[test]
fn a_codex_turn_counts_each_token_once_and_no_cost_through_the_codex_adapter() {
    use factory_acp::testing::FakeTurnEnd;

    use crate::testing::{BuiltinAgent, ModuleUnderTest};

    let fake = BuiltinAgent::Codex.fake().on_prompt(|_| {
        // Input without the cached tokens and reasoning inside the output, as Codex counts
        // them, and no cost. As many cached as reasoning tokens: only knowing how Codex
        // counts its input tells the 200 cached tokens apart from the input.
        FakeTurnEnd::end_turn().with_usage(json!({
            "totalTokens": 1100, "inputTokens": 600, "cachedReadTokens": 200,
            "outputTokens": 300, "thoughtTokens": 200,
        }))
    });
    let codex = ModuleUnderTest::new(BuiltinAgent::Codex, fake);
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")),
        vec![codex.module()],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let workspace = home.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let (_events, sink) = collecting();
    let session = host
        .open_session(
            SessionRequest::new(
                AgentProviderId::from_static("codex"),
                &workspace,
                SandboxMode::WorkspaceWrite,
            )
            .with_isolated_worktree(true),
            sink,
            &CancelToken::new(),
        )
        .unwrap();
    let usage = session
        .prompt(PromptRequest::text("fix it"), &CancelToken::new())
        .unwrap()
        .usage
        .unwrap();
    session.close();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.output_tokens,
            usage.reasoning_tokens
        ),
        (600, 200, 100, 200)
    );
    assert_eq!(usage.model.as_deref(), Some("gpt-5.5"));
    // Codex reports no cost, and Bruk works none out: the tokens are all there is.
    assert_eq!(usage.cost_micros, None);
    assert!(!usage.cost_is_estimate);
    assert_eq!(codex.starts().len(), 1);
    host.shutdown();
}

#[test]
fn the_host_gives_up_after_too_many_refusals() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.callbacks
            .request_permission(permission(ToolKind::Edit));
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_refusal_cancels_turn(true)
            .with_enforced_read_only(true),
        script,
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::ReadOnly));
    let outcome = session
        .prompt(PromptRequest::text("x"), &CancelToken::new())
        .unwrap();
    assert!(outcome.gave_up_after_refusals);
    assert_eq!(outcome.recovery_prompts, MAX_REFUSAL_RECOVERIES);
    assert_eq!(
        lock(&f.agent.prompts).len() as u32,
        MAX_REFUSAL_RECOVERIES + 1
    );
    assert!(outcome.failure().is_some());
}

#[test]
fn a_user_stop_is_not_mistaken_for_a_refusal() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.callbacks
            .request_permission(permission(ToolKind::Edit));
        turn.cancel.cancel();
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_refusal_cancels_turn(true)
            .with_enforced_read_only(true),
        script,
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::ReadOnly));
    let outcome = session
        .prompt(PromptRequest::text("x"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.recovery_prompts, 0);
    assert_eq!(lock(&f.agent.prompts).len(), 1);
}

/// A read-only session in a worktree of its own works there, and is checked after each turn.
#[test]
fn read_only_turns_of_agents_that_dont_enforce_it_are_checked_and_reverted() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        std::fs::write(turn.working_dir.join("README.md"), "vandalised\n").unwrap();
        std::fs::write(turn.working_dir.join("new.txt"), "x").unwrap();
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let repo = f.home.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let (session, _) = open(
        &f,
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::ReadOnly,
        )
        .with_isolated_worktree(true),
    );
    let outcome = session
        .prompt(PromptRequest::text("look around"), &CancelToken::new())
        .unwrap();
    let check = outcome.read_only_check.clone().unwrap();
    assert_eq!(check.changed, ["README.md", "new.txt"]);
    assert_eq!(check.reverted, check.changed);
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "hello\n"
    );
    assert!(!repo.join("new.txt").exists());
    let failure = outcome.failure().unwrap();
    assert!(failure.contains("read-only"), "{failure}");

    // Outside a repository there is nothing to check against, nor to copy, so the session
    // doesn't start.
    let plain = f.home.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    for isolated in [true, false] {
        let (_, sink) = collecting();
        assert!(matches!(
            f.host.open_session(
                SessionRequest::new(
                    AgentProviderId::from_static("fake"),
                    &plain,
                    SandboxMode::ReadOnly
                )
                .with_isolated_worktree(isolated),
                sink,
                &CancelToken::new()
            ),
            Err(HostError::Workspace(_))
        ));
    }
}

/// A read-only worktree for the fake agent, which doesn't enforce read-only: `README.md`
/// committed, and `build/` ignored, with `build/out.txt` in it.
fn read_only_repo(f: &Fixture) -> (PathBuf, HostSession) {
    let repo = f.home.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "build/\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "--quiet", "-m", "ignore build"]);
    std::fs::create_dir(repo.join("build")).unwrap();
    std::fs::write(repo.join("build/out.txt"), "built\n").unwrap();
    let (session, _) = open(
        f,
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::ReadOnly,
        )
        .with_isolated_worktree(true),
    );
    (repo, session)
}

#[test]
fn read_only_turns_put_back_the_ignored_files_their_tool_calls_name_and_undo_their_commits() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let dir = turn.working_dir;
        // A tool call names the ignored file before the agent writes it.
        turn.callbacks.on_event(AgentEvent::ToolCallStarted(
            ToolCall::new("t1", "Write build/out.txt", ToolKind::Edit)
                .with_location(FileLocation::new("build/out.txt")),
        ));
        std::fs::write(dir.join("build/out.txt"), "written by the agent\n").unwrap();
        // Nothing names this one.
        std::fs::write(dir.join("build/unnamed.txt"), "x").unwrap();
        std::fs::write(dir.join("README.md"), "committed by the agent\n").unwrap();
        git(dir, &["commit", "--quiet", "-am", "agent"]);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let (repo, session) = read_only_repo(&f);
    let outcome = session
        .prompt(PromptRequest::text("look around"), &CancelToken::new())
        .unwrap();
    let check = outcome.read_only_check.clone().unwrap();
    assert_eq!(check.commits_undone, 1, "{check:?}");
    assert_eq!(check.changed, ["README.md", "build/out.txt"]);
    assert_eq!(check.reverted, check.changed);
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("build/out.txt")).unwrap(),
        "built\n"
    );
    assert!(repo.join("build/unnamed.txt").exists());
    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout), "ignore build\ninit\n");
    let failure = outcome.failure().unwrap();
    assert!(failure.contains("made 1 commit"), "{failure}");
    assert!(failure.contains("Bruk undid them"), "{failure}");
}

#[test]
fn a_failed_read_only_turn_still_puts_back_what_it_changed_and_says_so() {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        std::fs::write(turn.working_dir.join("README.md"), "vandalised\n").unwrap();
        Err(AgentError::other("the model is overloaded"))
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let (repo, session) = read_only_repo(&f);
    let err = session
        .prompt(PromptRequest::text("look around"), &CancelToken::new())
        .unwrap_err();
    assert_eq!(
        err.error,
        HostError::Agent(AgentError::other("the model is overloaded"))
    );
    let check = err.read_only_check.unwrap();
    assert_eq!(check.reverted, ["README.md"]);
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        check.report().unwrap(),
        "The agent changed the workspace in a read-only step (README.md); Bruk put the files back."
    );
}

/// How many worktrees `repo` has, its own included.
fn worktrees(repo: &Path) -> usize {
    let out = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(repo)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}

/// A read-only session without a worktree of its own (a chat in the user's checkout, a step of a
/// run without worktrees), on an agent that doesn't enforce read-only, works in a throwaway copy of
/// the checkout as it was when the session opened (BRUK-150). What people do in the checkout
/// meanwhile (editing a file, creating one, committing) is left alone, nothing the agent writes
/// reaches it, and what the session shows and says names the checkout's paths.
#[test]
fn a_read_only_session_in_the_users_checkout_works_in_a_copy_and_undoes_nobodys_work() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    // Uncommitted work, which the copy has.
    std::fs::write(repo.join("draft.txt"), "a draft\n").unwrap();
    let checkout = repo.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let copy = turn.working_dir;
        assert_ne!(copy, checkout);
        assert_eq!(
            std::fs::read_to_string(copy.join("draft.txt")).unwrap(),
            "a draft\n"
        );
        // Someone works in the checkout while the agent replies.
        std::fs::write(checkout.join("README.md"), "edited by someone\n").unwrap();
        std::fs::write(checkout.join("notes.txt"), "their notes\n").unwrap();
        std::fs::write(checkout.join("feature.txt"), "a feature\n").unwrap();
        git(&checkout, &["add", "feature.txt"]);
        git(&checkout, &["commit", "--quiet", "-m", "theirs"]);
        // The agent writes anyway, commits, and says where.
        std::fs::write(copy.join("README.md"), "vandalised\n").unwrap();
        let written = copy.join("agent.txt");
        std::fs::write(&written, "x").unwrap();
        git(copy, &["add", "."]);
        git(copy, &["commit", "--quiet", "-m", "agent"]);
        turn.callbacks.on_event(AgentEvent::ToolCallStarted(
            ToolCall::new("t1", format!("Write {}", written.display()), ToolKind::Edit)
                .with_location(FileLocation::new(&written)),
        ));
        turn.callbacks
            .on_event(AgentEvent::message(format!("Wrote {}", written.display())));
        turn.callbacks.on_event(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let (session, events) = open(
        &f,
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::ReadOnly,
        ),
    );
    let start = lock(&f.agent.starts)[0].clone();
    assert!(start.is_throwaway_copy);
    let copy = start.working_dir.clone();
    let outcome = session
        .prompt(
            PromptRequest::text(format!("Look at {}.", repo.join("README.md").display())),
            &CancelToken::new(),
        )
        .unwrap();

    // It was asked about the copy's paths.
    assert_eq!(
        lock(&f.agent.prompts)[0],
        PromptRequest::text(format!("Look at {}.", copy.join("README.md").display()))
    );
    // Nothing to check or put back, and nobody's work undone.
    assert_eq!(outcome.read_only_check, None);
    assert_eq!(outcome.failure(), None);
    let read = |name: &str| std::fs::read_to_string(repo.join(name)).ok();
    assert_eq!(read("README.md").as_deref(), Some("edited by someone\n"));
    assert_eq!(read("notes.txt").as_deref(), Some("their notes\n"));
    assert_eq!(read("draft.txt").as_deref(), Some("a draft\n"));
    assert_eq!(read("agent.txt"), None);
    let log = std::process::Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout), "theirs\ninit\n");
    // What it shows and says names the checkout's paths.
    let written = repo.join("agent.txt").display().to_string();
    assert_eq!(outcome.message_text, format!("Wrote {written}"));
    let shown = format!("{:?}", lock(&events));
    assert!(shown.contains(&written), "{shown}");
    assert!(!shown.contains(&copy.display().to_string()), "{shown}");

    // The copy goes once the session closes, and git's record of it with it.
    assert!(copy.exists());
    session.close();
    assert!(!copy.exists(), "{}", copy.display());
    assert_eq!(worktrees(&repo), 1);
}

/// A read-only subagent's session works in a throwaway copy named after it even in a worktree of
/// its own, where its parent works alongside it (BRUK-122). On an agent that enforces read-only,
/// no session needs one.
#[test]
fn a_read_only_subagent_works_in_a_copy_named_after_it_even_in_a_worktree() {
    for enforced in [false, true] {
        let f = host_with(FakeAgent::new(
            "fake",
            AgentCapabilities::new().with_enforced_read_only(enforced),
            Arc::new(end_turn),
        ));
        let repo = f.home.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        let mut request = SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::ReadOnly,
        )
        .with_isolated_worktree(true);
        request.subagent_id = Some("helper-1".to_owned());
        let (session, _) = open(&f, request);
        let start = lock(&f.agent.starts)[0].clone();
        assert_eq!(start.is_throwaway_copy, !enforced);
        if enforced {
            assert_eq!(start.working_dir, repo);
        } else {
            let name = start.working_dir.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with("helper-1-"), "{name}");
        }
        session.close();
        assert!(start.working_dir.exists() == enforced);
    }
}

/// What a Bruk that has ended left of read-only sessions' throwaway copies goes as the next one's
/// host starts, and git's records of their worktrees with it (BRUK-150).
#[test]
fn copies_a_bruk_that_has_ended_left_go_as_the_host_starts() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    // A host's folder as one that has ended leaves it: a copy, and a lock held by nobody, old
    // enough. In a place of the test's own, which the host is given.
    let copies = dir.path().join("copies");
    let folder = copies.join(format!("1-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&folder).unwrap();
    let copy = folder.join("repo-12345678");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            "--quiet",
            copy.to_str().unwrap(),
        ],
    );
    assert_eq!(worktrees(&repo), 2);
    std::fs::File::create(folder.join(workspace::LOCK_FILE))
        .unwrap()
        .set_modified(factory_types::system_time_now() - workspace::SWEEP_MIN_AGE * 2)
        .unwrap();

    let _f = host_configured(
        FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn)),
        |config| config.with_copies_dir(&copies),
    );
    assert!(!folder.exists(), "{}", folder.display());
    assert_eq!(worktrees(&repo), 1);
}

/// A session's throwaway copy goes as soon as Bruk gives up on the session, closing it while its
/// turn still runs (as it does with a subagent that won't end), and as the host shuts down with
/// the session still open (BRUK-150).
#[test]
fn a_copy_goes_when_bruk_gives_up_on_its_session_and_as_the_host_shuts_down() {
    let release = Arc::new(Latch::default());
    let held = Arc::clone(&release);
    let (started_tx, started) = mpsc::channel();
    let script: Arc<Script> = Arc::new(move |_turn: &Turn<'_>| {
        // A turn that won't end, whatever it's told, until the test lets it.
        started_tx.send(()).unwrap();
        held.wait();
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_with(FakeAgent::new("fake", AgentCapabilities::new(), script));
    let repo = f.home.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let ask = || {
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::ReadOnly,
        )
    };

    let (stuck, _) = open(&f, ask());
    let stuck = Arc::new(stuck);
    let first = lock(&f.agent.starts)[0].working_dir.clone();
    let turn = {
        let stuck = Arc::clone(&stuck);
        thread::spawn(move || {
            let _ = stuck.prompt(PromptRequest::text("go"), &CancelToken::new());
        })
    };
    started
        .recv_timeout(Duration::from_secs(10))
        .expect("the turn never started");
    assert!(first.exists());
    stuck.close();
    assert!(!first.exists(), "{}", first.display());
    release.open();
    turn.join().unwrap();

    // One still open as the host shuts down.
    let (left_open, _) = open(&f, ask());
    let second = lock(&f.agent.starts)[1].working_dir.clone();
    assert!(second.exists());
    f.host.shutdown();
    assert!(!second.exists(), "{}", second.display());
    assert_eq!(worktrees(&repo), 1);
    drop(left_open);
}

const SKILL_FILE: &str = "skills/system/run-workflow/SKILL.md";

/// A fake that writes a skill file where it works at every turn, as Antigravity does when its
/// session starts.
fn skill_writer() -> FakeAgent {
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let path = turn.working_dir.join(SKILL_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "how to run a workflow\n").unwrap();
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), script);
    agent.descriptor = agent.descriptor.clone().with_side_effects(
        WorkspaceSideEffects::new().with_git_exclude_path(
            SKILL_FILE,
            "Fake writes this skill file at the start of every session.",
        ),
    );
    agent
}

fn write_turn(session: &HostSession) {
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
}

#[test]
fn an_agent_that_writes_files_works_in_the_users_checkout_and_git_never_sees_them() {
    let f = host_with(skill_writer());
    let repo = f.home.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let ask = || {
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::WorkspaceWrite,
        )
    };
    let comment = "# Added by Bruk: Fake writes this skill file at the start of every session.\n# It isn't part of this repository, and Bruk deletes it when Fake is done with this folder.\n/skills/system/run-workflow/SKILL.md\n";

    // Nothing to confirm: a step's or chat's session and a subagent's share the checkout.
    let (step, _) = open(&f, ask());
    let (subagent, _) = open(&f, ask());
    write_turn(&step);
    write_turn(&subagent);
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(status.stdout.is_empty(), "{status:?}");
    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches(comment).count(), 1, "{exclude}");

    // The file stays while a session still uses the folder, and goes after the last one.
    step.close();
    assert!(repo.join(SKILL_FILE).exists());
    subagent.close();
    assert!(!repo.join(SKILL_FILE).exists());
    assert!(!repo.join("skills").exists());

    // A worktree keeps it, and hides it all the same.
    let (isolated, _) = open(&f, ask().with_isolated_worktree(true));
    write_turn(&isolated);
    isolated.close();
    assert!(repo.join(SKILL_FILE).exists());
    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches(comment).count(), 1, "{exclude}");
}

#[test]
fn outside_git_an_agents_files_are_only_deleted_after_its_last_session() {
    let f = host_with(skill_writer());
    let folder = f.home.path().join("notes");
    std::fs::create_dir(&folder).unwrap();
    let (session, _) = open(
        &f,
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &folder,
            SandboxMode::WorkspaceWrite,
        ),
    );
    write_turn(&session);
    assert!(folder.join(SKILL_FILE).exists());
    // Dropping it closes it too.
    drop(session);
    assert!(!folder.join(SKILL_FILE).exists());
    assert!(!folder.join(".git").exists());
}

#[test]
fn a_file_the_repository_tracks_where_the_agent_writes_stops_the_session_saying_why() {
    let f = host_with(skill_writer());
    let repo = f.home.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    std::fs::create_dir_all(repo.join("skills/system/run-workflow")).unwrap();
    std::fs::write(repo.join(SKILL_FILE), "the team's own skill\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "a skill"]);

    let (_, sink) = collecting();
    let opened = f.host.open_session(
        SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &repo,
            SandboxMode::WorkspaceWrite,
        ),
        sink,
        &CancelToken::new(),
    );
    match opened {
        Err(HostError::Workspace(reason)) => assert_eq!(
            reason,
            "Fake can't work in this folder: the repository tracks `skills/system/run-workflow/SKILL.md`, and Fake would overwrite it. Fake writes this skill file at the start of every session. Move or rename that file to use Fake here."
        ),
        other => panic!(
            "expected the tracked file to stop it, got {:?}",
            other.err()
        ),
    }
    assert!(lock(&f.agent.starts).is_empty(), "the agent never started");
    assert_eq!(
        std::fs::read_to_string(repo.join(SKILL_FILE)).unwrap(),
        "the team's own skill\n"
    );
}

#[test]
fn sessions_pass_the_environment_by_token_and_closing_stops_their_processes() {
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.spawn_on_open = true;
    let f = host_with(agent);
    let (session, _) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite)
            .with_environment(SessionEnvironment::new().with_secret("LINEAR_API_KEY", SECRET)),
    );
    let token = lock(&f.agent.starts)[0].env_token.clone();
    assert!(!token.as_str().contains(SECRET));
    assert!(
        f.host
            .shared
            .sessions
            .resolve(&ModuleId::from_static("bruk.fake"), &token)
            .is_some()
    );

    session.close();
    let child = lock(&f.agent.children).pop().unwrap();
    assert!(
        ends_within(&child, Duration::from_secs(10)),
        "closing the session left its process running"
    );
    assert!(
        f.host
            .shared
            .sessions
            .resolve(&ModuleId::from_static("bruk.fake"), &token)
            .is_none()
    );
    assert!(matches!(
        session.prompt(PromptRequest::text("x"), &CancelToken::new()),
        Err(TurnError {
            error: HostError::SessionClosed,
            usage: None,
            read_only_check: None,
            not_sent: false,
        })
    ));
}

#[test]
fn shutting_down_closes_sessions_and_modules() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    let (session, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    f.host.shutdown();
    f.host.shutdown();
    assert!(session.is_closed());
    assert_eq!(f.shutdowns.load(Ordering::SeqCst), 1);
    let (_, sink) = collecting();
    assert!(matches!(
        f.host.open_session(
            request(&f, SandboxMode::WorkspaceWrite),
            sink,
            &CancelToken::new()
        ),
        Err(HostError::ShutDown)
    ));
}

#[test]
fn quitting_cancels_every_open_session_and_leaves_closing_them_to_shutdown() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_cancel(true),
        Arc::new(end_turn),
    ));
    let (first, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let (second, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let (closed, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    closed.close();
    let Fixture {
        home: _home,
        host,
        agent,
        shutdowns,
    } = f;
    let slot = ModuleHostSlot::running(Arc::new(host));

    // Each session still open is asked to stop its turn, once, and stays open.
    assert_eq!(slot.cancel_all_sessions(), 2);
    assert_eq!(agent.cancels.load(), 2);
    assert!(!first.is_closed() && !second.is_closed());

    slot.shutdown();
    assert!(first.is_closed() && second.is_closed());
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(slot.cancel_all_sessions(), 0);
}

#[test]
fn quitting_stops_the_processes_of_an_agent_that_cant_cancel() {
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.spawn_on_open = true;
    let f = host_with(agent);
    let (session, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));

    assert_eq!(f.host.cancel_all_sessions(), 1);
    assert_eq!(f.agent.cancels.load(), 0);
    let child = lock(&f.agent.children).pop().unwrap();
    assert!(
        ends_within(&child, Duration::from_secs(10)),
        "quitting left the agent's process running"
    );
    assert!(!session.is_closed());
}

/// Whether `child` ends within `limit`. One that doesn't is stopped, so a failing test doesn't
/// leave it running.
fn ends_within(child: &Arc<dyn PipedProcess>, limit: Duration) -> bool {
    let (tx, rx) = mpsc::channel();
    let waiting = Arc::clone(child);
    thread::spawn(move || {
        let _ = tx.send(waiting.wait());
    });
    let ended = rx.recv_timeout(limit).is_ok();
    if !ended {
        let _ = child.terminate();
    }
    ended
}

#[test]
fn status_answers_superseded_by_newer_requests_are_dropped() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    // The first check is held until the newer one has answered.
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    *lock(&f.agent.first_status) = Some(StatusGate {
        started: started_tx,
        release: release_rx,
    });
    let (tx, rx) = mpsc::channel();
    let first = tx.clone();
    let slow = f
        .host
        .refresh_status("fake", move |status| first.send(status).unwrap())
        .unwrap();
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let fast = f
        .host
        .refresh_status("fake", move |status| tx.send(status).unwrap())
        .unwrap();
    assert!(fast > slow);
    let answer = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(answer.install.usable_version(), Some("1.2"));
    release.send(()).unwrap();
    // Once the older check has ended, its callback is dropped without being called, and with it
    // the last sender.
    assert!(
        matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ),
        "the older answer arrived too"
    );
}

#[test]
fn reloading_an_agent_retires_checks_and_starts_with_its_own_models() {
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    let model = SelectChoice::new("starter", "Starter");
    agent.schema = SettingsSchema::new().with_section(
        SettingsSection::new("defaults", "Defaults").with_item(
            Field::new("model", "Model", FieldKind::choice([model.clone()]))
                .with_session_option_key("model"),
        ),
    );
    let f = host_with(agent);
    let reload = || {
        f.host.set_module_enabled("bruk.fake", false).unwrap();
        f.host.set_module_enabled("bruk.fake", true).unwrap();
    };
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    *lock(&f.agent.first_status) = Some(StatusGate {
        started: started_tx,
        release: release_rx,
    });
    let (tx, rx) = mpsc::channel();
    f.host
        .refresh_status("fake", move |result| tx.send(result).unwrap())
        .unwrap();
    started.recv_timeout(SURE).unwrap();
    reload();
    release.send(()).unwrap();
    assert!(matches!(
        rx.recv_timeout(SURE),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    // Before the replacement's first check it uses the schema's list. The
    // check explicitly supplies an empty list, good only for this registration.
    assert_eq!(f.host.offered_models("fake"), std::slice::from_ref(&model));
    f.host.status("fake").unwrap();
    assert!(f.host.offered_models("fake").is_empty());
    reload();
    assert_eq!(f.host.offered_models("fake"), [model]);
}

/// How long a fake turn waits for what its test is sure comes, such as the host's cancel, before it
/// gives up, so that a test that fails ends.
const SURE: Duration = Duration::from_secs(10);

/// A turn whose agent sends nothing for the session's quiet timeout is cancelled by the host
/// (BRUK-116), and the session says so until its next turn. A session opened from a clone of the
/// request shares its clock, so what it does keeps the first session's turn going.
#[test]
fn a_turn_that_goes_quiet_is_cancelled_unless_a_session_sharing_its_clock_is_busy() {
    let limit = Duration::from_millis(200);
    let clock = FakeClock::new();
    let time = clock.clone();
    let (started_tx, started) = mpsc::channel();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        // The other session is busy for four times the quiet timeout, never quiet for more than
        // half of it.
        if turn.working_dir.ends_with("child") {
            for _ in 0..8 {
                turn.callbacks.on_event(AgentEvent::thought("Still at it."));
                time.advance(limit / 2);
            }
            return Ok(PromptOutcome::new(StopReason::EndTurn));
        }
        let before = turn.cancels.load();
        turn.callbacks.on_event(AgentEvent::message("Working."));
        if turn.number == 1 {
            // Then nothing, for the quiet timeout.
            time.advance(limit);
        } else {
            // The other session's turn starts.
            started_tx.send(()).unwrap();
        }
        turn.cancels.wait_past(before, SURE);
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_cancel(true),
        script,
    ));
    let request = request(&f, SandboxMode::WorkspaceWrite)
        .with_quiet_timeout(limit)
        .with_clock(clock.clone());
    let (session, _) = open(&f, request.clone());

    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(f.agent.cancels.load(), 1);

    // Another session opened from a clone of the request, as a subagent's is, keeps the clock
    // going while it sends events; once it stops, the first session's turn goes quiet.
    let mut child = request;
    child.quiet_timeout = None;
    child.working_dir = f.home.path().join("child");
    std::fs::create_dir_all(&child.working_dir).unwrap();
    let (child, _) = open(&f, child);
    let agent = Arc::clone(&f.agent);
    let busy = thread::spawn(move || {
        started.recv_timeout(SURE).unwrap();
        child
            .prompt(PromptRequest::text("dig"), &CancelToken::new())
            .unwrap();
        assert_eq!(child.went_quiet(), None);
        assert_eq!(
            agent.cancels.load(),
            1,
            "the busy session didn't keep it going"
        );
        clock.advance(limit);
    });
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    busy.join().unwrap();
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(f.agent.cancels.load(), 2);
}

/// A request given no clock of its own goes quiet by its host's (`ModuleHostConfig::with_clock`),
/// and the session wakes what it was given with `SessionRequest::on_quiet` once the host cancels
/// the turn, so the thread waiting on the turn needn't look again and again.
#[test]
fn a_session_given_no_clock_goes_quiet_by_its_hosts_and_wakes_what_waits_on_it() {
    let limit = Duration::from_millis(200);
    let clock = FakeClock::new();
    let time = clock.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let before = turn.cancels.load();
        turn.callbacks.on_event(AgentEvent::message("Working."));
        if turn.number == 1 {
            // Then nothing, for the quiet timeout on the host's clock.
            time.advance(limit);
            turn.cancels.wait_past(before, SURE);
            return Ok(PromptOutcome::new(StopReason::Cancelled));
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let f = host_configured(
        FakeAgent::new("fake", AgentCapabilities::new().with_cancel(true), script),
        |config| config.with_clock(clock),
    );
    let (woken_tx, woken) = mpsc::channel();
    let woken_tx = Mutex::new(woken_tx);
    let request = request(&f, SandboxMode::WorkspaceWrite)
        .with_quiet_timeout(limit)
        .on_quiet(move || {
            let _ = lock(&woken_tx).send(());
        });
    let (session, _) = open(&f, request);

    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(f.agent.cancels.load(), 1);
    assert_eq!(woken.try_iter().count(), 1);

    // A turn that doesn't go quiet wakes nothing.
    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(session.went_quiet(), None);
    assert_eq!(woken.try_iter().count(), 0);
}

/// What an agent shows and asks of its calls of Bruk's own tools doesn't keep its turn from going
/// quiet (BRUK-123): a turn whose agent does nothing but call them, waiting for subagents, is
/// cancelled once the quiet timeout passes, however often it calls them and whichever way its
/// agent names them. A turn calling other tools as often keeps going.
#[test]
fn calls_of_bruks_own_tools_dont_keep_a_quiet_turn_going() {
    let limit = Duration::from_millis(300);
    let clock = FakeClock::new();
    let time = clock.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        // A call each quarter of the quiet timeout: the first turn only waits, until the timeout
        // has passed; the second reads, for four times as long.
        let (titles, calls): (&[&str], usize) = if turn.number == 1 {
            (
                &[
                    "bruk: wait_for_subagents",
                    "mcp.bruk.wait_for_subagents",
                    "bruk_wait_for_subagents",
                    "mcp__bruk__delegate_to_helper",
                ],
                4,
            )
        } else {
            (&["Read README.md"], 16)
        };
        let before = turn.cancels.load();
        for call in 0..calls {
            let id = format!("call-{}-{call}", turn.number);
            let title = titles[call % titles.len()];
            turn.callbacks
                .on_event(AgentEvent::ToolCallStarted(ToolCall::new(
                    &id,
                    title,
                    ToolKind::Other,
                )));
            if turn.number == 1 {
                // Claude asks about its MCP calls, naming the tool.
                let decision = turn.callbacks.request_permission(
                    PermissionRequest::new(&id, title, ToolKind::Other)
                        .with_tool_name("mcp__bruk__wait_for_subagents")
                        .with_option(PermissionOption::new(
                            "once",
                            "Allow",
                            PermissionOptionKind::AllowOnce,
                        )),
                );
                assert_eq!(decision, PermissionDecision::selected("once"));
            }
            turn.callbacks.on_event(AgentEvent::ToolCallUpdated(
                ToolCallUpdate::new(&id).with_status(ToolCallStatus::InProgress),
            ));
            turn.callbacks.on_event(AgentEvent::ToolCallUpdated(
                ToolCallUpdate::new(&id)
                    .with_status(ToolCallStatus::Completed)
                    .with_output_text("Still running: `helper-1`."),
            ));
            time.advance(limit / 4);
        }
        if turn.number == 1 {
            turn.cancels.wait_past(before, SURE);
        }
        if turn.cancels.load() == before {
            return Ok(PromptOutcome::new(StopReason::EndTurn));
        }
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let mut agent = FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_cancel(true)
            .with_mcp_stdio(true),
        script,
    );
    let cancels = Arc::new(Cancels::default());
    agent.cancels = Arc::clone(&cancels);
    let home = tempfile::tempdir().unwrap();
    let module = FakeModule::new("bruk.fake", agent);
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_mcp_relay(McpRelay::new("/bin/relay", ["--relay"])),
        vec![Arc::new(module)],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let handler = |_: &BrukToolCall, _: &CancelToken| Ok("Still running.".to_owned());
    let tools = BrukTools::new(Arc::new(handler))
        .with_tool(BrukTool::new("wait_for_subagents", "Waits."))
        .with_tool(BrukTool::new("delegate_to_helper", "Starts Helper."));
    let request = SessionRequest::new(
        AgentProviderId::from_static("fake"),
        home.path(),
        SandboxMode::WorkspaceWrite,
    )
    .with_bruk_tools(tools)
    .with_quiet_timeout(limit)
    .with_clock(clock);
    let (_events, sink) = collecting();
    let session = host
        .open_session(request, sink, &CancelToken::new())
        .unwrap();
    assert!(session.bruk_mcp_socket().is_some());

    let outcome = session
        .prompt(PromptRequest::text("wait"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(cancels.load(), 1);

    // Its other tool calls are work.
    let outcome = session
        .prompt(PromptRequest::text("read"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(session.went_quiet(), None);
    assert_eq!(cancels.load(), 1);
}

/// Usage reports aren't work (BRUK-152): agents send one with every model response, so a turn
/// whose agent sends nothing else, in a session without subagents, goes quiet once the quiet
/// timeout passes, and so does one whose subagent, sharing its clock, sends only usage reports.
#[test]
fn usage_reports_dont_keep_a_quiet_turn_going() {
    let limit = Duration::from_millis(300);
    let clock = FakeClock::new();
    let time = clock.clone();
    let (started_tx, started) = mpsc::channel();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let report = || {
            turn.callbacks.on_event(AgentEvent::Usage(
                UsageReport::new(UsageScope::SessionTotal)
                    .with_context_used_tokens(1_000)
                    .with_context_window_tokens(200_000)
                    .with_cost_micros(50_000),
            ));
        };
        // The other session reports usage, and nothing else, a sixth of the quiet timeout apart,
        // until the timeout has passed.
        if turn.working_dir.ends_with("child") {
            for _ in 0..6 {
                report();
                time.advance(limit / 6);
            }
            return Ok(PromptOutcome::new(StopReason::EndTurn));
        }
        let before = turn.cancels.load();
        if turn.number == 1 {
            // The first turn reports usage a third of the timeout apart, until it has passed.
            for _ in 0..3 {
                report();
                time.advance(limit / 3);
            }
        } else {
            // The second says nothing, while the other session's turn runs.
            started_tx.send(()).unwrap();
        }
        turn.cancels.wait_past(before, SURE);
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_cancel(true),
        script,
    ));
    let request = request(&f, SandboxMode::WorkspaceWrite)
        .with_quiet_timeout(limit)
        .with_clock(clock);
    let (session, events) = open(&f, request.clone());

    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(f.agent.cancels.load(), 1);
    // They still reach the sink.
    assert!(
        lock(&events)
            .iter()
            .any(|event| matches!(event, AgentEvent::Usage(_)))
    );

    // A session opened from a clone of the request, as a subagent's is, that only reports usage
    // doesn't keep the clock going either.
    let mut child = request;
    child.quiet_timeout = None;
    child.working_dir = f.home.path().join("child");
    std::fs::create_dir_all(&child.working_dir).unwrap();
    let (child, _) = open(&f, child);
    let reporting = thread::spawn(move || {
        started.recv_timeout(SURE).unwrap();
        child
            .prompt(PromptRequest::text("dig"), &CancelToken::new())
            .unwrap();
    });
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    reporting.join().unwrap();
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(f.agent.cancels.load(), 2);
}

/// Answers a wait with "still running", and says whether the subagents it stands for are running.
struct Waiting(Arc<AtomicBool>);

impl crate::BrukToolHandler for Waiting {
    fn call(&self, _: &BrukToolCall, _: &CancelToken) -> Result<String, String> {
        Ok("Still running: `helper-1`.".to_owned())
    }

    fn work_running(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// While its subagents run, only an agent's own tool calls keep its turn going (BRUK-152): a turn
/// whose agent writes, thinks, plans and reports usage between waits for subagents that have gone
/// quiet is cancelled once the quiet timeout passes, as models write a line between waits. One
/// that also calls another tool between waits keeps going, and so does one whose agent writes
/// between waits once its subagents have ended.
#[test]
fn while_subagents_run_only_the_agents_tool_calls_keep_its_turn_going() {
    let limit = Duration::from_millis(300);
    let clock = FakeClock::new();
    let time = clock.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let send = |event: AgentEvent| turn.callbacks.on_event(event);
        // A wait each quarter of the quiet timeout: the first turn waits until the timeout has
        // passed, the others for four times as long.
        let waits: u64 = if turn.number == 1 { 4 } else { 16 };
        let before = turn.cancels.load();
        for wait in 1..=waits {
            let id = format!("wait-{}-{wait}", turn.number);
            send(AgentEvent::ToolCallStarted(ToolCall::new(
                &id,
                "bruk: wait_for_subagents",
                ToolKind::Other,
            )));
            // Antigravity reports usage as each tool call starts.
            send(AgentEvent::Usage(
                UsageReport::new(UsageScope::SessionTotal).with_context_used_tokens(1_000),
            ));
            send(AgentEvent::ToolCallUpdated(
                ToolCallUpdate::new(&id)
                    .with_status(ToolCallStatus::Completed)
                    .with_output_text("Still running: `helper-1`."),
            ));
            // Claude reports usage as each model response starts and ends, Codex after each.
            send(AgentEvent::Usage(
                UsageReport::new(UsageScope::SessionTotal).with_cost_micros(1_000 * wait),
            ));
            send(AgentEvent::thought("It may be stuck."));
            send(AgentEvent::ThoughtBoundary);
            send(AgentEvent::PlanUpdated {
                entries: Vec::new(),
            });
            send(AgentEvent::message("Still waiting on helper-1\u{2026}"));
            send(AgentEvent::MessageBoundary);
            if turn.number == 2 {
                let read = format!("read-{wait}");
                send(AgentEvent::ToolCallStarted(ToolCall::new(
                    &read,
                    "Read README.md",
                    ToolKind::Read,
                )));
                send(AgentEvent::ToolCallUpdated(
                    ToolCallUpdate::new(&read).with_status(ToolCallStatus::Completed),
                ));
            }
            time.advance(limit / 4);
        }
        if turn.number == 1 {
            turn.cancels.wait_past(before, SURE);
        }
        if turn.cancels.load() == before {
            return Ok(PromptOutcome::new(StopReason::EndTurn));
        }
        Ok(PromptOutcome::new(StopReason::Cancelled))
    });
    let agent = FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_cancel(true)
            .with_mcp_stdio(true),
        script,
    );
    let f = host_configured(agent, |config| {
        config.with_mcp_relay(McpRelay::new("/bin/relay", ["--relay"]))
    });
    let running = Arc::new(AtomicBool::new(true));
    let tools = BrukTools::new(Arc::new(Waiting(Arc::clone(&running))))
        .with_tool(BrukTool::new("wait_for_subagents", "Waits."));
    let (session, _) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite)
            .with_bruk_tools(tools)
            .with_quiet_timeout(limit)
            .with_clock(clock),
    );
    assert!(session.bruk_mcp_socket().is_some());
    let prompt = |text: &str| {
        let outcome = session
            .prompt(PromptRequest::text(text), &CancelToken::new())
            .unwrap();
        (outcome.stop_reason, session.went_quiet())
    };

    assert_eq!(prompt("wait"), (StopReason::Cancelled, Some(limit)));
    assert_eq!(f.agent.cancels.load(), 1);

    // Its other tool calls are work.
    assert_eq!(prompt("wait and read"), (StopReason::EndTurn, None));

    // Once its subagents have ended, what it writes is work again.
    running.store(false, Ordering::SeqCst);
    assert_eq!(prompt("wait for nothing"), (StopReason::EndTurn, None));
    assert_eq!(f.agent.cancels.load(), 1);
}

/// A tool call that is running holds the quiet timeout's clock, since Codex and Antigravity send
/// nothing about a command until it ends (BRUK-128): a turn whose command runs past the timeout
/// without a word isn't cancelled, and one whose command hangs is, once the command has run for
/// twice the timeout. A call of Bruk's own wait tool doesn't hold the clock, and nor does a call
/// that a turn which has ended never said had finished.
#[test]
fn a_running_tool_call_holds_the_quiet_timeout_for_up_to_twice_as_long() {
    let limit = Duration::from_millis(500);
    let clock = FakeClock::new();
    let time = clock.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let run = |id: &str, title: &str| {
            turn.callbacks.on_event(AgentEvent::ToolCallStarted(
                ToolCall::new(id, title, ToolKind::Execute).with_status(ToolCallStatus::InProgress),
            ));
        };
        let before = turn.cancels.load();
        let until_cancelled = || {
            turn.cancels.wait_past(before, SURE);
            Ok(PromptOutcome::new(StopReason::Cancelled))
        };
        match turn.number {
            // A test run that takes one and a half times the timeout, without a word until it ends.
            1 => {
                run("test", "cargo test");
                time.advance(limit * 3 / 2);
                turn.callbacks.on_event(AgentEvent::ToolCallUpdated(
                    ToolCallUpdate::new("test")
                        .with_status(ToolCallStatus::Completed)
                        .with_output_text("test result: ok"),
                ));
                turn.callbacks
                    .on_event(AgentEvent::message("The tests pass."));
                Ok(PromptOutcome::new(StopReason::EndTurn))
            }
            // A call the turn ends without saying it finished.
            2 => {
                run("build", "cargo build");
                Ok(PromptOutcome::new(StopReason::EndTurn))
            }
            // A wait, through Bruk's own tool, for a subagent that never answers, for the timeout.
            3 => {
                turn.callbacks
                    .on_event(AgentEvent::ToolCallStarted(ToolCall::new(
                        "wait",
                        "bruk: wait_for_subagents",
                        ToolKind::Other,
                    )));
                time.advance(limit);
                until_cancelled()
            }
            // A test run that hangs, for twice the timeout.
            _ => {
                run("hung", "cargo test");
                time.advance(limit);
                time.advance(limit);
                until_cancelled()
            }
        }
    });
    let agent = FakeAgent::new(
        "fake",
        AgentCapabilities::new()
            .with_cancel(true)
            .with_mcp_stdio(true),
        script,
    );
    let f = host_configured(agent, |config| {
        config.with_mcp_relay(McpRelay::new("/bin/relay", ["--relay"]))
    });
    let handler = |_: &BrukToolCall, _: &CancelToken| Ok("Still running.".to_owned());
    let tools =
        BrukTools::new(Arc::new(handler)).with_tool(BrukTool::new("wait_for_subagents", "Waits."));
    let (session, _) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite)
            .with_bruk_tools(tools)
            .with_quiet_timeout(limit)
            .with_clock(clock),
    );
    assert!(session.bruk_mcp_socket().is_some());
    let prompt = |text: &str| {
        let outcome = session
            .prompt(PromptRequest::text(text), &CancelToken::new())
            .unwrap();
        (outcome.stop_reason, session.went_quiet())
    };

    assert_eq!(prompt("test"), (StopReason::EndTurn, None));
    assert_eq!(f.agent.cancels.load(), 0);

    // Neither the call the last turn left nor a wait through Bruk's tool holds the clock.
    assert_eq!(prompt("build").0, StopReason::EndTurn);
    assert_eq!(prompt("wait"), (StopReason::Cancelled, Some(limit)));

    // A hung command holds it for twice the timeout, then the turn goes quiet as any other does.
    assert_eq!(prompt("hang"), (StopReason::Cancelled, Some(limit)));
    assert_eq!(f.agent.cancels.load(), 2);
}

/// A turn that goes quiet and whose agent ignores being cancelled, as one that doesn't honour
/// `session/cancel` would, has its agent's processes stopped once Stop's grace period has passed
/// (BRUK-116): that ends it.
#[test]
fn a_quiet_turn_whose_agent_ignores_the_cancel_has_its_processes_stopped() {
    let limit = Duration::from_millis(200);
    let clock = FakeClock::new();
    let time = clock.clone();
    let children: Arc<Mutex<Vec<Arc<dyn PipedProcess>>>> = Arc::default();
    let watched = Arc::clone(&children);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let before = turn.cancels.load();
        turn.callbacks.on_event(AgentEvent::message("Working."));
        time.advance(limit);
        // Deaf to the cancel, it goes on until its process is stopped, once the grace period
        // after the cancel has passed.
        turn.cancels.wait_past(before, SURE);
        time.advance(QUIET_STOP_GRACE);
        let child = Arc::clone(&lock(&watched)[0]);
        if ends_within(&child, SURE) {
            return Err(AgentError::ProcessFailed {
                message: "The agent exited.".to_owned(),
                exit_code: None,
            });
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new().with_cancel(true), script);
    agent.spawn_on_open = true;
    agent.children = children;
    let f = host_with(agent);
    let (session, _) = open(
        &f,
        request(&f, SandboxMode::WorkspaceWrite)
            .with_quiet_timeout(limit)
            .with_clock(clock),
    );
    assert_eq!(lock(&f.agent.children).len(), 1);

    let Err(err) = session.prompt(PromptRequest::text("go"), &CancelToken::new()) else {
        panic!("the turn ended by itself");
    };
    assert!(
        matches!(
            err.error,
            HostError::Agent(AgentError::ProcessFailed { .. })
        ),
        "{:?}",
        err.error
    );
    assert_eq!(session.went_quiet(), Some(limit));
    assert_eq!(
        f.agent.cancels.load(),
        1,
        "the host asked the agent to stop first"
    );
    let child = lock(&f.agent.children).pop().unwrap();
    assert!(child.try_wait().unwrap().is_some());
}

/// Stop's grace period ends with the turn it was for: a turn that ends on Stop leaves nothing
/// waiting to stop its agent's processes, so the next turn, started within the grace period,
/// keeps them.
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the idle Stop's grace is real time, so the test lets it pass"
)]
fn a_stop_ends_with_its_turn_and_never_stops_a_later_one() {
    let (started_tx, started) = mpsc::channel();
    let release = Arc::new(Latch::default());
    let held = Arc::clone(&release);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let before = turn.cancels.load();
        started_tx.send(turn.number).unwrap();
        if turn.number == 1 {
            // Ends as soon as it's cancelled.
            turn.cancels.wait_past(before, SURE);
            return Ok(PromptOutcome::new(StopReason::Cancelled));
        }
        held.wait_timeout(SURE);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new().with_cancel(true), script);
    agent.spawn_on_open = true;
    let f = host_with(agent);
    let (session, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let session = Arc::new(session);
    let child = Arc::clone(&lock(&f.agent.children)[0]);
    let prompt = |text: &'static str| {
        let session = Arc::clone(&session);
        thread::spawn(move || {
            session
                .prompt(PromptRequest::text(text), &CancelToken::new())
                .unwrap()
                .stop_reason
        })
    };

    let first = prompt("go");
    assert_eq!(started.recv_timeout(SURE).unwrap(), 1);
    // A grace period far longer than the test.
    session.stop(Duration::from_secs(600));
    assert_eq!(first.join().unwrap(), StopReason::Cancelled);
    // A second Stop arrives after the first turn has ended.
    let grace = Duration::from_millis(50);
    session.stop(grace);
    assert_eq!(f.agent.cancels.load(), 2);
    let second = prompt("again");
    assert_eq!(started.recv_timeout(SURE).unwrap(), 2);
    let (joined_tx, joined) = mpsc::channel();
    {
        let session = Arc::clone(&session);
        thread::spawn(move || {
            session.join_stops();
            joined_tx.send(()).unwrap();
        });
    }
    assert!(joined.recv_timeout(SURE).is_ok(), "the stop still waits");
    // Keep the second turn running past the idle Stop's grace.
    thread::sleep(grace);
    assert!(
        child.try_wait().unwrap().is_none(),
        "the stop stopped the next turn's processes"
    );
    release.open();
    assert_eq!(second.join().unwrap(), StopReason::EndTurn);
}

/// A turn still running once Stop's grace period has passed, its agent deaf to the cancel, has its
/// agent's processes stopped, which ends it.
#[test]
fn a_turn_that_ignores_stop_has_its_processes_stopped_after_the_grace_period() {
    assert_first_turn_is_force_stopped(false);
}

#[test]
fn a_stop_before_the_first_turn_still_stops_its_processes_after_the_grace_period() {
    assert_first_turn_is_force_stopped(true);
}

fn assert_first_turn_is_force_stopped(stop_before_prompt: bool) {
    let children: Arc<Mutex<Vec<Arc<dyn PipedProcess>>>> = Arc::default();
    let watched = Arc::clone(&children);
    let (started_tx, started) = mpsc::channel();
    let script: Arc<Script> = Arc::new(move |_turn: &Turn<'_>| {
        started_tx.send(()).unwrap();
        let child = Arc::clone(&lock(&watched)[0]);
        if ends_within(&child, SURE) {
            return Err(AgentError::ProcessFailed {
                message: "The agent exited.".to_owned(),
                exit_code: None,
            });
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new().with_cancel(true), script);
    agent.spawn_on_open = true;
    agent.children = children;
    let f = host_with(agent);
    let (session, _) = open(&f, request(&f, SandboxMode::WorkspaceWrite));
    let grace = Duration::from_millis(250);
    let prompt = || session.prompt(PromptRequest::text("go"), &CancelToken::new());
    let result = if stop_before_prompt {
        session.stop(grace);
        prompt()
    } else {
        thread::scope(|scope| {
            let turn = scope.spawn(prompt);
            started.recv_timeout(SURE).unwrap();
            session.stop(grace);
            turn.join().unwrap()
        })
    };
    let Err(err) = result else {
        panic!("the turn ended by itself");
    };
    assert!(
        matches!(
            err.error,
            HostError::Agent(AgentError::ProcessFailed { .. })
        ),
        "{:?}",
        err.error
    );
    assert_eq!(f.agent.cancels.load(), 1, "Stop asked the agent first");
}

/// A session given Bruk's tools that can't have them opens without them, saying subagents aren't
/// available: on a host without a relay (a build whose binary wouldn't answer as one), and on an
/// agent that can't start stdio MCP servers.
#[test]
fn a_session_that_cant_have_bruks_tools_opens_without_them_and_says_so() {
    let script: Arc<Script> =
        Arc::new(|_turn: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let tools = || {
        let handler = |_: &BrukToolCall, _: &CancelToken| Ok("Started.".to_owned());
        BrukTools::new(Arc::new(handler))
            .with_tool(BrukTool::new("delegate_to_helper", "Starts Helper."))
    };
    let warnings = |events: &Mutex<Vec<AgentEvent>>| -> Vec<String> {
        lock(events)
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } if message.contains("subagents") => {
                    Some(message.clone())
                }
                _ => None,
            })
            .collect()
    };

    let no_relay = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new().with_mcp_stdio(true),
        Arc::clone(&script),
    ));
    let (session, events) = open(
        &no_relay,
        request(&no_relay, SandboxMode::WorkspaceWrite).with_bruk_tools(tools()),
    );
    assert_eq!(session.bruk_mcp_socket(), None);
    assert_eq!(lock(&no_relay.agent.starts)[0].bruk_mcp_server, None);
    assert_eq!(
        warnings(&events),
        [
            "This build of Bruk can't give agents its own tools, so this session starts without them: subagents aren't available in it."
        ]
    );
    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);

    let no_stdio = host_configured(
        FakeAgent::new("fake", AgentCapabilities::new(), script),
        |config| config.with_mcp_relay(McpRelay::new("/bin/relay", ["--relay"])),
    );
    let (session, events) = open(
        &no_stdio,
        request(&no_stdio, SandboxMode::WorkspaceWrite).with_bruk_tools(tools()),
    );
    assert_eq!(session.bruk_mcp_socket(), None);
    assert_eq!(lock(&no_stdio.agent.starts)[0].bruk_mcp_server, None);
    assert_eq!(
        warnings(&events),
        [
            "Fake can't start stdio MCP servers, so this session starts without Bruk's own tools: subagents aren't available in it."
        ]
    );
}

#[test]
fn two_accounts_keep_session_settings_and_access_checks_separate() {
    use factory_module_api::agent::{AccountMethod, LoginOwnership};
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.descriptor = agent.descriptor.with_account_method(AccountMethod::new(
        "key",
        LoginOwnership::Managed,
        true,
    ));
    let f = host_with(agent);
    let work = "fake:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    for (id, model) in [("fake", "personal"), (work, "work")] {
        f.host
            .save_settings(id, SettingsScope::Global, &map(&[("model", json!(model))]))
            .unwrap();
    }
    let allowed = Arc::new(AtomicBool::new(true));
    let check = allowed.clone();
    let build = |id| request(&f, SandboxMode::FullAccess).with_account_id(id);
    let (personal, _) = open(&f, build("fake"));
    let (work_session, _) = open(
        &f,
        build(work).with_access_check(Arc::new(move || {
            check
                .load(Ordering::SeqCst)
                .then_some(())
                .ok_or_else(|| "Approval withdrawn".to_owned())
        })),
    );
    let models = lock(&f.agent.starts)
        .iter()
        .map(|s| s.model.clone().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(models, ["personal", "work"]);
    let cancel = CancelToken::new();
    allowed.store(false, Ordering::SeqCst);
    let refused = work_session
        .prompt(PromptRequest::text("blocked"), &cancel)
        .unwrap_err();
    assert!(refused.not_sent, "{refused:?}");
    personal
        .prompt(PromptRequest::text("allowed"), &cancel)
        .unwrap();
    assert_eq!(lock(&f.agent.prompts).len(), 1);
    for invalid in [build("other"), build("fake:bad")] {
        assert!(
            f.host
                .open_session(invalid, collecting().1, &cancel)
                .is_err()
        );
    }
    assert_eq!(lock(&f.agent.starts).len(), 2);
}

/// A session that isn't on its pinned version gives that error instead of sending the prompt, so
/// the prompt can still go later. Any other error can come once the agent has it.
#[test]
fn only_a_prompt_refused_for_its_model_version_wasnt_sent() {
    let model = "claude-opus-5-5".to_owned();
    let message = "Signed out".to_owned();
    for (error, not_sent) in [
        (AgentError::ModelUnavailable { model }, true),
        (AgentError::AuthRequired { message }, false),
    ] {
        let failing = error.clone();
        let f = host_with(FakeAgent::new(
            "fake",
            AgentCapabilities::new(),
            Arc::new(move |_: &Turn<'_>| Err(failing.clone())),
        ));
        let (session, _) = open(&f, request(&f, SandboxMode::FullAccess));
        let refused = session
            .prompt(PromptRequest::text("hello"), &CancelToken::new())
            .unwrap_err();
        assert_eq!(refused.not_sent, not_sent, "{error:?}");
    }
}

/// BRUK-917: an automatic session needs a login its check confirms, whoever manages it.
#[test]
fn automatic_sessions_need_a_confirmed_login_whoever_manages_it() {
    use factory_module_api::agent::{AccountMethod, LoginOwnership};
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.descriptor = agent
        .descriptor
        .with_account_method(AccountMethod::new("key", LoginOwnership::Managed, true))
        .with_account_method(AccountMethod::new("cli", LoginOwnership::Linked, false));
    let f = host_with(agent);
    let cancel = CancelToken::new();
    let signed_in = |method: Option<&str>, shared, linked| AuthStatus::SignedIn {
        method_id: method.map(str::to_owned),
        account_label: None,
        plan: None,
        shared_machine_wide: shared,
        linked_login: linked,
    };
    let open = || {
        f.host.open_session(
            request(&f, SandboxMode::FullAccess).with_automatic(true),
            collecting().1,
            &cancel,
        )
    };
    for auth in [
        signed_in(Some("key"), false, false),
        signed_in(Some("cli"), false, true),
        signed_in(Some("cli"), true, false),
        signed_in(None, false, false),
    ] {
        *lock(&f.agent.auth) = auth.clone();
        f.host.status("fake").unwrap();
        let session = open().unwrap_or_else(|err| panic!("{auth:?}: {err}"));
        session
            .prompt(PromptRequest::text("go"), &cancel)
            .unwrap_or_else(|err| panic!("{auth:?}: {err}"));
        // A sign-out a later check finds stops the work already going too.
        *lock(&f.agent.auth) = AuthStatus::signed_out([]);
        f.host.status("fake").unwrap();
        assert!(session.prompt(PromptRequest::text("no"), &cancel).is_err());
        session.close();
    }
    let opened = lock(&f.agent.starts).len();
    for auth in [
        AuthStatus::signed_out([]),
        AuthStatus::Unknown {
            reason: "can't tell".into(),
            methods: vec![],
        },
    ] {
        *lock(&f.agent.auth) = auth;
        f.host.status("fake").unwrap();
        assert!(matches!(
            open(),
            Err(HostError::Agent(AgentError::AuthRequired { .. }))
        ));
    }
    assert_eq!(lock(&f.agent.starts).len(), opened);
}

#[test]
fn a_legacy_provider_cannot_open_a_second_account() {
    let f = host_with(FakeAgent::new(
        "fake",
        AgentCapabilities::new(),
        Arc::new(end_turn),
    ));
    f.host.status("fake").unwrap();
    let other = request(&f, SandboxMode::FullAccess)
        .with_account_id("fake:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(
        f.host
            .open_session(other, collecting().1, &CancelToken::new())
            .is_err()
    );
    assert!(lock(&f.agent.starts).is_empty());
}

#[test]
fn a_login_override_is_blocked_before_any_adapter_call() {
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.descriptor = agent
        .descriptor
        .with_login_environment(["LOGIN_KEY".to_owned()]);
    let f = host_with(agent);
    let req = request(&f, SandboxMode::FullAccess).with_environment(
        crate::SessionEnvironment::new().with_secret("LOGIN_KEY", "should-never-be-printed"),
    );
    let result = f
        .host
        .open_session(req, collecting().1, &CancelToken::new());
    assert!(
        matches!(result, Err(HostError::Agent(AgentError::AuthRequired { message }))
        if message.contains("LOGIN_KEY") && !message.contains("should-never-be-printed"))
    );
    assert!(lock(&f.agent.starts).is_empty());
}

#[test]
fn shared_login_reservations_follow_current_status_and_ignore_late_replies() {
    use factory_module_api::agent::{AccountMethod, LoginOwnership, SignInRequest};
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.descriptor = agent
        .descriptor
        .with_account_method(AccountMethod::new("key", LoginOwnership::Managed, true))
        .with_account_method(AccountMethod::new("cli", LoginOwnership::Shared, false));
    let f = host_with(agent);
    let other = "fake:00000000000000000000000000000001";
    let status = || {
        Ok(AgentStatus::new(
            InstallStatus::installed("1"),
            AuthStatus::SignedIn {
                method_id: Some("cli".into()),
                account_label: None,
                plan: None,
                shared_machine_wide: true,
                linked_login: false,
            },
        ))
    };
    let cancel = CancelToken::new();
    // The fake doesn't support signing in. It must not retain the reservation.
    assert!(
        f.host
            .sign_in("fake", SignInRequest::new("cli"), &|_| {}, &cancel)
            .is_err()
    );
    let (agent, old) = f.host.begin_status("fake").unwrap();
    let (_, latest) = f.host.begin_status("fake").unwrap();
    assert!(!agent.note_status(old, &mut status()));
    let (second, generation) = f.host.begin_status(other).unwrap();
    let mut active = status();
    assert!(second.note_status(generation, &mut active));
    assert!(active.unwrap().auth.is_signed_in());
    let mut conflict = status();
    assert!(agent.note_status(latest, &mut conflict));
    assert!(conflict.unwrap().auth.is_signed_out());
    assert!(agent.check_dispatch().is_err());
    f.host.forget_secrets(other).unwrap();
    assert!(second.check_dispatch().is_err());
    assert!(agent.reserve_shared().is_ok());
}

#[test]
fn a_cloud_credential_only_conflicts_with_the_method_using_it() {
    use factory_module_api::agent::{AccountMethod, LoginOwnership};
    let mut agent = FakeAgent::new("fake", AgentCapabilities::new(), Arc::new(end_turn));
    agent.descriptor = agent
        .descriptor
        .with_account_method(AccountMethod::new("key", LoginOwnership::Managed, true))
        .with_account_method(
            AccountMethod::new("cloud", LoginOwnership::Shared, false)
                .with_login_environment(["AWS_PROFILE"]),
        );
    let f = host_with(agent);
    let open = |method: &str| {
        let (agent, generation) = f.host.begin_status("fake").unwrap();
        let mut status = Ok(AgentStatus::new(
            InstallStatus::installed("1"),
            AuthStatus::SignedIn {
                method_id: Some(method.into()),
                account_label: None,
                plan: None,
                shared_machine_wide: method == "cloud",
                linked_login: false,
            },
        ));
        assert!(agent.note_status(generation, &mut status));
        let req = request(&f, SandboxMode::FullAccess).with_environment(
            crate::SessionEnvironment::new().with_secret("AWS_PROFILE", "private-profile"),
        );
        f.host
            .open_session(req, collecting().1, &CancelToken::new())
    };
    assert!(
        matches!(open("cloud"),Err(HostError::Agent(AgentError::AuthRequired{message})) if message.contains("AWS_PROFILE") && !message.contains("private-profile"))
    );
    open("key").unwrap().close();
    assert_eq!(lock(&f.agent.starts).len(), 1);
}

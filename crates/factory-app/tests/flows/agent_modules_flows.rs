//! Headless Native Shell UI tests for flows that run an agent: each agent's page in
//! Settings › Providers, drawn from its agent module, and chats.
//!
//! Every agent runs through its agent module, by way of the module host. Each app a test starts
//! has a host of its own, which loads the test's fake Claude module in place of the real one (which
//! would reach the ACP Registry), so the tests here run side by side. Tests in the other modules
//! run with no agent modules at all.

mod accounts_queue;
mod agent_editor;
mod artifacts;
#[cfg(target_os = "macos")]
mod implement_feature;
mod pending_settings;
mod recovery;
pub(super) mod review_notes;
mod version_pins;

use std::{
    io::{BufRead, BufReader, Write},
    ops::{Deref, DerefMut},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use factory_config::AgentModuleCheck;
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, IssueSourceId, Module, ModuleContext, ModuleError,
    ModuleId, ModuleManifest, ModuleSettingsHandler, ProgressReport, ProgressSink, StepTypeId,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEvent, AuthEventSink, AuthMethod, AuthMethodKind,
        AuthStatus, BRUK_MCP_TOKEN_ENV, DownloadPreview, InstallRequest, InstallStatus,
        McpServerState, McpServerTransport, PermissionDecision, PermissionOption,
        PermissionOptionKind, PermissionRequest, PromptCapabilities, PromptContent, PromptOutcome,
        PromptRequest, SessionConfigOption, SessionStartRequest, SignInRequest, StopReason,
        ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind, UsageReport, UsageScope,
    },
    definitions::DefinitionBundle,
    issues::{
        Issue, IssueFilterClause, IssueList, IssueProject, IssueSourceDescriptor,
        IssueSourceProvider, TrackerState, WorkTarget,
    },
    services::{ActionTarget, Notification, NotificationAction, SettingsScope},
    settings::{
        Field, FieldCondition, FieldKind, InfoRow, Notice, NoticeTone, SelectChoice, SettingAction,
        SettingActionOutcome, SettingsMap, SettingsSchema, SettingsSection,
    },
    steps::{
        StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor,
        WorkflowStepHandler,
    },
};
use factory_storage::ProjectDatabase;
use nsh_testing::Headless;
use serde_json::{Value, json};
use tempfile::TempDir;

#[allow(unused_imports)]
use crate::common::*;

const CHECK: &str = "id:prefs-claude-module-check";
const LOGIN_URL: &str = "https://fake.example.com/login";
const DEVICE_URL: &str = "https://fake.example.com/device";
const WAIT: Duration = Duration::from_secs(10);
/// How long a wait for something off screen waits for the app to draw before it looks again.
const LOOK: Duration = Duration::from_millis(10);
/// The secret the fake keeps an API key it signs in with as.
const KEPT_KEY: &str = "api-key";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- A fake Claude module --------------------------------------------------------------------

#[derive(Default)]
struct FakeState {
    ctx: Option<ModuleContext>,
    installed: Option<String>,
    available_update: Option<String>,
    pinned: Option<String>,
    rollback: Option<String>,
    account: Option<String>,
    linked_login: bool,
    linked_account: Option<String>,
    /// The login is kept machine-wide and shared with other apps that run the agent
    /// (Antigravity's).
    shared_machine_wide: bool,
    /// Signed in, but the agent can't say so (Antigravity's `antigravity-acp` 1.5.2).
    unverified: bool,
    /// The module judges that the sign-in can't work, and says why (Claude through Amazon Bedrock
    /// with no region, say).
    sign_in_problem: Option<String>,
    /// The login went somewhere else (signed out in another app, say) without Bruk knowing:
    /// turns fail with the agent's auth error, and the status says signed out once it's asked.
    /// Signing in again brings it back.
    login_gone: bool,
    /// How many more prompts fail with the agent's auth error though the login is still there:
    /// an auth error that passes, which the next check doesn't find.
    passing_auth_errors: u32,
    /// Signed in through a cloud provider the module can't ask whether the login works (Claude
    /// through Amazon Bedrock): the status says so ([`CLOUD_FIX`]).
    cloud_sign_in: bool,
    finish_install: bool,
    /// Any published version can be installed, as npm's can for Codex. `9.9.9` isn't one.
    version_choice: bool,
    /// What an install says it's doing, in place of downloading the agent.
    install_phase: Option<String>,
    finish_sign_in: bool,
    /// The page a browser sign-in opens, in place of [`LOGIN_URL`].
    login_url: Option<String>,
    redetected: u32,
    /// How often the host asked for the status.
    status_calls: u32,
    /// The next status call answers with what it found only once `release_status` is set.
    hold_next_status: bool,
    /// A held status call is waiting.
    holding: bool,
    release_status: bool,
    /// The MCP servers each session was opened with, by name.
    session_servers: Vec<Vec<String>>,
    /// How many more opens time out, whatever the MCP servers are doing.
    open_timeouts: u32,
    /// How many more opens find Claude signed out.
    open_sign_outs: u32,
    /// The session of each paused turn it was asked to carry on with, in order.
    continued: Vec<String>,
    /// Each chat session that opened, in order.
    sessions: Vec<OpenedSession>,
    /// What each prompt sent, in order.
    prompts: Vec<Vec<PromptContent>>,
    /// What each prompt does; without a script, a session answers as `default_turn` does.
    script: Option<Script>,
    /// A turn is waiting in `Turn::hold` until `release_turn` is set.
    turn_held: bool,
    release_turn: bool,
    /// The agent the fake stands in for, by id and name, when it isn't Claude.
    agent: Option<(&'static str, &'static str)>,
    /// The module's start waits until `release_init` is set: the module host is still loading
    /// it, so it hasn't named its agent.
    hold_init: bool,
    release_init: bool,
    /// The models the status lists.
    models: Vec<SelectChoice>,
    /// The models a session's model option offers; without any, it has no options.
    session_models: Vec<SelectChoice>,
    /// How Bruk answered the agent's question about calling one of Bruk's own tools.
    bruk_answer: Option<PermissionDecision>,
    /// What each of the agent's waits for its subagents answered, in order.
    waits: Vec<String>,
    /// Signed in with an API key, which the module keeps with `ctx.secrets()`, as Claude's does.
    key_login: bool,
    /// Keys to seed once per account in the host's in-memory store.
    seed_keys: std::collections::BTreeMap<String, &'static str>,
    /// Why signing out fails, as when the agent doesn't start.
    sign_out_problem: Option<String>,
}

/// A chat session as the fake opened it.
#[derive(Debug, Clone)]
struct OpenedSession {
    id: String,
    account: String,
    ctx: ModuleContext,
    working_dir: PathBuf,
    additional_dirs: Vec<PathBuf>,
    /// The earlier session it reopens.
    resumed: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    /// The instructions Bruk gave it.
    instructions: Option<String>,
    /// How it was told to start the relay to Bruk's own MCP server, when it was given its tools:
    /// the program and its arguments.
    bruk_relay: Option<(String, Vec<String>)>,
}

type Script = Arc<dyn Fn(&Turn<'_>) -> PromptOutcome + Send + Sync>;

#[derive(Clone, Default)]
struct Fake(Arc<Shared>);

/// The fake's state, and what wakes whoever waits for it to change.
#[derive(Default)]
struct Shared {
    state: Mutex<FakeState>,
    changed: Condvar,
}

/// The fake's state, locked: let go, it wakes whoever waits for it to change
/// ([`Fake::wait_until`]), so the test and the fake needn't look again and again.
struct StateGuard<'a> {
    state: MutexGuard<'a, FakeState>,
    changed: &'a Condvar,
}

impl Deref for StateGuard<'_> {
    type Target = FakeState;

    fn deref(&self) -> &FakeState {
        &self.state
    }
}

impl DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut FakeState {
        &mut self.state
    }
}

impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        self.changed.notify_all();
    }
}

impl Fake {
    fn installed(version: &str) -> Self {
        let fake = Self::default();
        fake.state().installed = Some(version.to_owned());
        fake
    }

    /// Installed and signed in, ready to chat.
    fn ready() -> Self {
        let fake = Self::installed("1.2.0");
        fake.state().account = Some("me@example.com".to_owned());
        fake
    }

    /// Installed and signed in, standing in for the agent `id` called `name`.
    fn ready_as(id: &'static str, name: &'static str) -> Self {
        let fake = Self::ready();
        fake.state().agent = Some((id, name));
        fake
    }

    /// [`Fake::ready_as`], with the module host held loading the module until the test lets it
    /// go ([`Fake::finish_starting`]): until then the module hasn't named its agent, which reads
    /// with the name and badge Bruk takes from its id.
    fn starting_as(id: &'static str, name: &'static str) -> Self {
        let fake = Self::ready_as(id, name);
        fake.state().hold_init = true;
        fake
    }

    /// Lets the module host finish loading the module [`Fake::starting_as`] held.
    fn finish_starting(&self) {
        self.state().release_init = true;
    }

    /// The agent the fake stands in for: its id and name.
    fn agent(&self) -> (&'static str, &'static str) {
        self.state().agent.unwrap_or(("claude", "Claude"))
    }

    /// Has every prompt answered by `script`.
    fn script(&self, script: impl Fn(&Turn<'_>) -> PromptOutcome + Send + Sync + 'static) {
        self.state().script = Some(Arc::new(script));
    }

    fn state(&self) -> StateGuard<'_> {
        StateGuard {
            state: lock(&self.0.state),
            changed: &self.0.changed,
        }
    }

    /// Waits until `done` holds for the fake's state, `timeout` at most, or until `cancel` is
    /// cancelled: whether `done` holds.
    fn wait_until(
        &self,
        timeout: Duration,
        cancel: Option<&CancelToken>,
        done: impl Fn(&FakeState) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        // Cancelling wakes the wait too.
        let _woken_by_cancel = cancel.map(|cancel| {
            let shared = Arc::clone(&self.0);
            cancel.on_cancel(move || {
                let _state = lock(&shared.state);
                shared.changed.notify_all();
            })
        });
        let mut state = lock(&self.0.state);
        loop {
            if done(&state) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || cancel.is_some_and(CancelToken::is_cancelled) {
                return false;
            }
            state = self
                .0
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The text of each prompt sent, in order.
    fn prompt_texts(&self) -> Vec<String> {
        self.state()
            .prompts
            .iter()
            .map(|content| text_of(content))
            .collect()
    }

    /// The API key the module keeps, as Claude's keeps one in the Keychain.
    fn kept_key(&self) -> Option<String> {
        let ctx = self.state().ctx.clone().expect("the module has started");
        ctx.secrets()
            .get(KEPT_KEY)
            .unwrap()
            .map(|key| key.expose().to_owned())
    }

    /// What the host saved for the module's page.
    fn saved(&self) -> SettingsMap {
        let ctx = self.state().ctx.clone().expect("the module has started");
        ctx.settings().load(SettingsScope::Global).unwrap()
    }

    /// Saves `values` for the module's page past the host, as a page the module offered other
    /// choices on saved them.
    fn save(&self, values: &[(&str, Value)]) {
        let ctx = self.state().ctx.clone().expect("the module has started");
        let mut saved = ctx.settings().load(SettingsScope::Global).unwrap();
        saved.extend(
            values
                .iter()
                .map(|(field, value)| ((*field).to_owned(), value.clone())),
        );
        ctx.settings().save(SettingsScope::Global, &saved).unwrap();
    }

    fn install_status(&self) -> InstallStatus {
        let state = self.state();
        match &state.installed {
            Some(version) => {
                let mut status = InstallStatus::installed(version.clone());
                if let InstallStatus::Installed {
                    available_update,
                    pinned_version,
                    rollback_version,
                    ..
                } = &mut status
                {
                    *available_update = state.available_update.clone();
                    *pinned_version = state.pinned.clone();
                    *rollback_version = state.rollback.clone();
                }
                status
            }
            None => InstallStatus::NotInstalled {
                download_preview: Some(
                    DownloadPreview::new(
                        "claude-agent-acp",
                        "1.2.0",
                        "https://github.com/example/claude-agent-acp/releases/1.2.0.tar.gz",
                    )
                    .with_estimated_size_bytes(202 * 1024 * 1024)
                    .with_license_name("Apache-2.0")
                    .with_license_url("https://example.com/license"),
                ),
            },
        }
    }
}

fn methods() -> Vec<AuthMethod> {
    vec![
        AuthMethod::new(
            "browser",
            "Claude subscription",
            AuthMethodKind::BrowserOAuth,
        ),
        AuthMethod::new("device", "Another device", AuthMethodKind::DeviceCode),
        AuthMethod::new("key", "API key", AuthMethodKind::ApiKey),
    ]
}

struct FakeModule(Fake);

impl Module for FakeModule {
    fn manifest(&self) -> ModuleManifest {
        let (id, name) = self.0.agent();
        ModuleManifest::new(
            ModuleId::new(format!("test.{id}")).unwrap(),
            format!("Fake {name}"),
            "1.0.0",
        )
        .with_capability(Capability::Storage)
        .with_capability(Capability::Settings)
        .with_capability(Capability::Secrets)
        .with_capability(Capability::Notifications)
        .with_agent_provider(AgentProviderId::from_static(id))
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        let held = {
            let mut state = self.0.state();
            state.ctx = Some(ctx.clone());
            state.hold_init
        };
        if held {
            // Bruk's modules starting is parked meanwhile: the test lets it go.
            factory_store::wait_outside(|| {
                self.0
                    .wait_until(Duration::from_secs(30), None, |state| state.release_init)
            });
        }
        Ok(())
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(FakeAgent(self.0.clone()))]
    }
}

struct FakeAgent(Fake);

impl FakeAgent {
    /// Waits until the test lets the sign-in finish, or Cancel is pressed.
    fn wait_for_sign_in(&self, cancel: &CancelToken) -> Result<(), ModuleError> {
        if factory_store::wait_outside(|| {
            self.0
                .wait_until(Duration::from_secs(30), Some(cancel), |state| {
                    state.finish_sign_in
                })
        }) {
            Ok(())
        } else {
            Err(ModuleError::Cancelled)
        }
    }

    fn signed_in_as(&self, account: &str) -> AuthStatus {
        {
            let mut state = self.0.state();
            state.account = Some(account.to_owned());
            state.login_gone = false;
        }
        self.auth()
    }

    fn auth(&self) -> AuthStatus {
        let state = self.0.state();
        if state.login_gone {
            return AuthStatus::signed_out(methods());
        }
        if let Some(problem) = &state.sign_in_problem {
            if state.linked_login {
                return AuthStatus::needs_sign_in(problem.clone(), []);
            }
            return AuthStatus::needs_sign_in(problem.clone(), methods());
        }
        match &state.account {
            Some(_) if state.unverified => AuthStatus::Unknown {
                reason: "The agent can't say whether it is still signed in.".to_owned(),
                methods: methods(),
            },
            Some(account) => AuthStatus::SignedIn {
                method_id: Some("browser".to_owned()),
                account_label: Some(account.clone()),
                plan: Some("Max".to_owned()),
                shared_machine_wide: state.shared_machine_wide,
                linked_login: state.linked_login,
            },
            None => AuthStatus::signed_out(methods()),
        }
    }
}

impl AgentProvider for FakeAgent {
    fn descriptor(&self) -> AgentDescriptor {
        let (id, name) = self.0.agent();
        let shared_machine_wide = self.0.state().shared_machine_wide;
        let linked = self.0.state().linked_login;
        let version_choice = self.0.state().version_choice;
        AgentDescriptor::new(AgentProviderId::from_static(id), name, &name[..2])
            .with_description(format!("A fake {name} for UI tests."))
            .with_account_method(factory_module_api::agent::AccountMethod::new(
                "browser",
                factory_module_api::agent::LoginOwnership::Managed,
                !shared_machine_wide && !linked,
            ))
            .with_account_method(factory_module_api::agent::AccountMethod::new(
                "key",
                factory_module_api::agent::LoginOwnership::Managed,
                !shared_machine_wide,
            ))
            .with_account_method(factory_module_api::agent::AccountMethod::new(
                "device",
                factory_module_api::agent::LoginOwnership::Managed,
                !shared_machine_wide,
            ))
            .with_capabilities(
                AgentCapabilities::new()
                    .with_sign_out(true)
                    // Antigravity's login is shared machine-wide, whatever its status can tell.
                    .with_machine_wide_login(shared_machine_wide)
                    .with_version_pinning(true)
                    .with_version_choice(version_choice)
                    .with_rollback(true)
                    .with_mcp_stdio(true)
                    // Claude and Codex run commands in a sandbox of their own; Antigravity doesn't.
                    .with_command_sandbox(id != "antigravity")
                    .with_session_load(true)
                    .with_cost_reporting(true)
                    .with_context_window(true)
                    .with_prompt(
                        PromptCapabilities::new()
                            .with_images(true)
                            .with_additional_directories(true),
                    ),
            )
            .with_caveat(Notice::new(
                "private-login",
                NoticeTone::Info,
                "Signs in apart from Claude Code",
                "Your Claude Code login doesn't carry over.",
            ))
            .with_removal_note(format!(
                "The API key Bruk keeps for {name} is deleted from the Keychain."
            ))
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let detected = format!("v22.{}.0", self.0.state().redetected);
        // Antigravity's thinking levels, or Claude's efforts.
        let efforts: &[(&str, &str)] = if self.0.agent().0 == "antigravity" {
            &[
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
                ("extra_high", "Extra high"),
            ]
        } else {
            &[
                ("low", "Low"),
                ("high", "High"),
                ("xhigh", "Extra high"),
                ("max", "Maximum"),
            ]
        };
        let efforts = efforts
            .iter()
            .map(|(value, label)| SelectChoice::new(*value, *label));
        Ok(SettingsSchema::new()
            .with_section(
                SettingsSection::new("defaults", "Defaults")
                    .with_description("Used unless a step or chat chooses otherwise.")
                    .with_item(
                        Field::new(
                            "model",
                            "Model",
                            FieldKind::Choice {
                                options: vec![
                                    SelectChoice::new("opus", "Opus")
                                        .with_description("Most capable for complex work"),
                                    SelectChoice::new("sonnet", "Sonnet"),
                                    SelectChoice::new("haiku", "Haiku").with_group("Older models"),
                                ],
                                allow_custom: true,
                            },
                        )
                        .with_default("opus")
                        .with_session_option_key("model"),
                    )
                    .with_item(
                        Field::new("effort", "Effort", FieldKind::choice(efforts))
                            .with_session_option_key("reasoning_effort"),
                    )
                    .with_item(
                        Field::new("fast", "Fast mode", FieldKind::Bool)
                            .with_default(false)
                            .with_session_option_key("fast"),
                    )
                    .with_item(
                        Field::new("advanced", "Use a gateway", FieldKind::Bool)
                            .with_default(false),
                    )
                    .with_item(
                        Field::new("gateway", "Gateway URL", FieldKind::text())
                            .with_visible_when(FieldCondition::equals("advanced", true)),
                    )
                    .with_item(
                        Field::new(
                            "mcp_timeout_ms",
                            "Start timeout (ms)",
                            FieldKind::integer(Some(1000), Some(300_000)),
                        )
                        .with_default(5000),
                    )
                    .with_item(Field::new(
                        "threshold",
                        "Threshold",
                        FieldKind::Number {
                            min: Some(-1.0),
                            max: Some(1.0),
                        },
                    ))
                    .with_item(Field::new(
                        "env_excludes",
                        "Hidden variables",
                        FieldKind::StringList,
                    )),
            )
            .with_section(
                SettingsSection::new("node", "Node.js")
                    .with_item(InfoRow::new("node", "Detected", detected).with_monospace(true))
                    .with_item(SettingAction::new("redetect", "Re-detect"))
                    .with_item(Notice::new(
                        "tmp",
                        NoticeTone::Warning,
                        "/tmp stays writable",
                        "Commands in the sandbox can write to /tmp.",
                    )),
            ))
    }

    fn invoke_setting_action(
        &self,
        _ctx: &ModuleContext,
        action_id: &str,
        _values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        match action_id {
            "redetect" => {
                self.0.state().redetected += 1;
                Ok(SettingActionOutcome::RefreshSchema)
            }
            other => Err(ModuleError::unsupported(format!("the action {other}"))),
        }
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        if let Some(account) = ctx.account()
            && let Some(key) = self.0.state().seed_keys.remove(account.id())
        {
            ctx.secrets().set(
                KEPT_KEY,
                "Test key",
                &factory_module_api::secret::SecretString::new(key),
            )?;
        }
        let (models, cloud) = {
            let state = self.0.state();
            (state.models.clone(), state.cloud_sign_in)
        };
        let mut auth = self.auth();
        if let AuthStatus::SignedIn { linked_login, .. } = &mut auth
            && let Some(account) = self.0.state().linked_account.as_deref()
            && ctx.account().is_some_and(|a| a.id() == account)
        {
            *linked_login = true;
        }
        let mut status = AgentStatus::new(self.0.install_status(), auth)
            .with_models(models)
            .with_warning(Notice::new(
                "quota",
                NoticeTone::Warning,
                "A warning from the module",
                "Shown at the top of the page.",
            ));
        if cloud {
            status = status.with_sign_in_unverified(CLOUD_FIX);
        }
        let hold = {
            let mut state = self.0.state();
            state.status_calls += 1;
            std::mem::take(&mut state.hold_next_status)
        };
        if hold {
            // The check is parked meanwhile, so the test's steps don't wait for it.
            self.0.state().holding = true;
            factory_store::wait_outside(|| {
                self.0
                    .wait_until(Duration::from_secs(30), None, |state| state.release_status)
            });
            self.0.state().holding = false;
        }
        Ok(status)
    }

    fn install_or_update(
        &self,
        _ctx: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        if matches!(request, InstallRequest::CheckForUpdate) {
            self.0.state().available_update = Some("1.3.0".to_owned());
            return Ok(self.0.install_status());
        }
        let phase = self
            .0
            .state()
            .install_phase
            .clone()
            .unwrap_or_else(|| "Downloading claude-agent-acp".to_owned());
        progress.report(ProgressReport::bytes(
            phase,
            50 * 1024 * 1024,
            Some(100 * 1024 * 1024),
        ));
        // The install is parked meanwhile, so the test's steps don't wait for it.
        if !factory_store::wait_outside(|| {
            self.0
                .wait_until(Duration::from_secs(30), Some(cancel), |state| {
                    state.finish_install
                })
        }) {
            return Err(ModuleError::Cancelled);
        }
        {
            let mut state = self.0.state();
            state.finish_install = false;
            let target = if let InstallRequest::InstallVersion { version } = request {
                if version == "9.9.9" {
                    return Err(ModuleError::other("Claude 9.9.9 isn't published"));
                }
                state.available_update = Some("1.3.0".to_owned());
                state.pinned = Some(version.clone());
                version
            } else {
                state
                    .available_update
                    .take()
                    .unwrap_or_else(|| "1.2.0".to_owned())
            };
            state.rollback = state.installed.replace(target);
        }
        Ok(self.0.install_status())
    }

    fn pin_version(
        &self,
        _ctx: &ModuleContext,
        version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        self.0.state().pinned = version;
        Ok(self.0.install_status())
    }

    fn rollback_version(&self, _ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        {
            let mut state = self.0.state();
            let previous = state.rollback.take();
            state.pinned = previous.clone();
            state.installed = previous;
        }
        Ok(self.0.install_status())
    }

    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        self.0.state().key_login = false;
        match request.method_id.as_str() {
            "browser" => {
                let url = self.0.state().login_url.clone();
                events.emit(AuthEvent::open_url(url.as_deref().unwrap_or(LOGIN_URL)));
                events.emit(AuthEvent::Status {
                    message: "Waiting for the browser\u{2026}".to_owned(),
                });
                self.wait_for_sign_in(cancel)?;
                Ok(self.signed_in_as("me@example.com"))
            }
            "device" => {
                events.emit(AuthEvent::DeviceCode {
                    code: "WXYZ-1234".to_owned(),
                    verification_url: DEVICE_URL.to_owned(),
                });
                self.wait_for_sign_in(cancel)?;
                Ok(self.signed_in_as("device@example.com"))
            }
            "key" => match request.secret_input {
                Some(key) if key.expose() == "sk-test-123" => {
                    ctx.secrets().set(KEPT_KEY, "API key", &key)?;
                    self.0.state().key_login = true;
                    Ok(self.signed_in_as("API key user"))
                }
                _ => Err(ModuleError::invalid_input("that key didn't work")),
            },
            other => Err(ModuleError::unsupported(format!("signing in with {other}"))),
        }
    }

    fn sign_out(&self, _ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        if let Some(problem) = self.0.state().sign_out_problem.clone() {
            return Err(ModuleError::other(problem));
        }
        {
            let mut state = self.0.state();
            state.account = None;
            state.sign_in_problem = None;
        }
        Ok(self.auth())
    }

    /// Deletes the kept key, which signs out a login made with it, as Claude's does.
    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        ctx.secrets().delete(KEPT_KEY)?;
        let mut state = self.0.state();
        if std::mem::take(&mut state.key_login) {
            state.account = None;
        }
        Ok(())
    }

    /// A session that answers each prompt as the test's script says, unless it's given the MCP
    /// server `broken`, which keeps it from starting, as Antigravity does, or the test has opens
    /// time out (`open_timeouts`) or find Claude signed out (`open_sign_outs`).
    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        let servers: Vec<String> = request
            .mcp_servers
            .iter()
            .map(|server| server.name.clone())
            .collect();
        let broken = servers.iter().any(|name| name == "broken");
        let mut state = self.0.state();
        state.session_servers.push(servers);
        if broken {
            return Err(AgentError::McpServerFailed {
                server_name: "broken".to_owned(),
                message: "MCP load failed for broken".to_owned(),
                blocks_session: true,
            });
        }
        if state.open_timeouts > 0 {
            state.open_timeouts -= 1;
            return Err(AgentError::Timeout {
                after_secs: Some(60),
            });
        }
        if state.open_sign_outs > 0 {
            state.open_sign_outs -= 1;
            return Err(AgentError::AuthRequired {
                message: "Authentication required".to_owned(),
            });
        }
        let new_sessions = state
            .sessions
            .iter()
            .filter(|s| s.resumed.is_none())
            .count();
        let id = request
            .resume_session_id
            .clone()
            .unwrap_or_else(|| format!("fake-session-{}", new_sessions + 1));
        state.sessions.push(OpenedSession {
            id: id.clone(),
            account: ctx.account().unwrap().id().to_owned(),
            ctx: ctx.clone(),
            working_dir: request.working_dir.clone(),
            additional_dirs: request.additional_dirs.clone(),
            resumed: request.resume_session_id.clone(),
            model: request.model.clone(),
            reasoning_effort: request.reasoning_effort.clone(),
            instructions: request.system_instructions.clone(),
            bruk_relay: request.bruk_mcp_server.as_ref().and_then(|server| {
                match &server.transport {
                    McpServerTransport::Stdio { command, args, .. } => {
                        Some((command.clone(), args.clone()))
                    }
                    _ => None,
                }
            }),
        });
        Ok(Arc::new(FakeChatSession {
            fake: self.0.clone(),
            callbacks,
            id,
            bruk: BrukServer::of(&request),
            working_dir: request.working_dir,
        }))
    }
}

struct FakeChatSession {
    fake: Fake,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    id: String,
    /// Bruk's own MCP server, when the session was given its tools.
    bruk: Option<BrukServer>,
    working_dir: PathBuf,
}

impl AgentSession for FakeChatSession {
    fn session_id(&self) -> &str {
        &self.id
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        let models = self.fake.state().session_models.clone();
        let Some(current) = models.first() else {
            return Vec::new();
        };
        let option = SessionConfigOption::new("model", "Model", current.value.clone())
            .with_category("model");
        vec![
            models
                .into_iter()
                .fold(option, SessionConfigOption::with_choice),
        ]
    }

    fn prompt(
        &self,
        request: PromptRequest,
        _cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        let script = {
            let mut state = self.fake.state();
            state.prompts.push(request.content.clone());
            if state.login_gone || state.passing_auth_errors > 0 {
                state.passing_auth_errors = state.passing_auth_errors.saturating_sub(1);
                return Err(AgentError::AuthRequired {
                    message: "Authentication required".to_owned(),
                });
            }
            state.script.clone()
        };
        let turn = Turn {
            fake: &self.fake,
            callbacks: self.callbacks.as_ref(),
            text: text_of(&request.content),
            working_dir: &self.working_dir,
            #[cfg(target_os = "macos")]
            session: &self.id,
            bruk: self.bruk.as_ref(),
        };
        Ok(match script {
            Some(script) => script(&turn),
            None => default_turn(&turn),
        })
    }

    fn resume_turn(&self, _: &CancelToken, _: &CancelToken) -> Result<PromptOutcome, AgentError> {
        {
            let mut state = self.fake.state();
            state.continued.push(self.id.clone());
            if state.passing_auth_errors > 0 {
                state.passing_auth_errors -= 1;
                return Err(AgentError::AuthRequired {
                    message: "Authentication required".to_owned(),
                });
            }
        }
        self.callbacks
            .on_event(AgentEvent::message("Continued the saved turn"));
        Ok(done())
    }

    fn cancel(&self) -> Result<(), AgentError> {
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        Ok(())
    }
}

/// The text parts of a prompt, one after another.
fn text_of(content: &[PromptContent]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            PromptContent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One prompt to a fake chat session, for its script to answer.
struct Turn<'a> {
    fake: &'a Fake,
    callbacks: &'a dyn AgentSessionCallbacks,
    /// What the prompt says (attachments are listed in it by path).
    text: String,
    /// Where the session works: the project checkout, or the chat's worktree.
    working_dir: &'a Path,
    /// Identifies the directories given to this exact parallel session.
    #[cfg(target_os = "macos")]
    session: &'a str,
    /// Bruk's own MCP server, when the session was given its tools.
    bruk: Option<&'a BrukServer>,
}

impl Turn<'_> {
    fn emit(&self, event: AgentEvent) {
        self.callbacks.on_event(event);
    }

    /// Sends `text` as one whole message.
    fn reply(&self, text: &str) {
        self.emit(AgentEvent::message(text));
        self.emit(AgentEvent::MessageBoundary);
    }

    /// Reports what the turn has used so far: its tokens, cost and how full the window is.
    fn usage(&self, report: UsageReport) {
        self.emit(AgentEvent::Usage(report));
    }

    /// Waits until the test sets `release_turn`, as a long reply would.
    fn hold(&self) {
        self.fake.state().turn_held = true;
        self.fake
            .wait_until(Duration::from_secs(30), None, |state| state.release_turn);
        let mut state = self.fake.state();
        state.turn_held = false;
        state.release_turn = false;
    }

    /// Runs git where the session works, as an agent's shell would.
    fn git(&self, args: &[&str]) {
        git(self.working_dir, args);
    }

    /// A connection to Bruk's own MCP server, which the session was given.
    fn bruk(&self) -> BrukClient {
        BrukClient::connect(self.bruk.expect("the session was given Bruk's tools"))
    }
}

/// Bruk's own MCP server as a session was given it: the socket its relay connects to, and the
/// session's token. The fake connects to the socket itself, as the relay does.
#[derive(Debug, Clone)]
struct BrukServer {
    socket: PathBuf,
    token: String,
}

impl BrukServer {
    fn of(request: &SessionStartRequest) -> Option<Self> {
        let McpServerTransport::Stdio { args, env, .. } =
            &request.bruk_mcp_server.as_ref()?.transport
        else {
            return None;
        };
        Some(Self {
            socket: PathBuf::from(args.last()?),
            token: env.get(BRUK_MCP_TOKEN_ENV)?.clone(),
        })
    }
}

/// A connection to Bruk's own MCP server, speaking MCP as an agent does.
struct BrukClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

impl BrukClient {
    fn connect(server: &BrukServer) -> Self {
        let stream = UnixStream::connect(&server.socket).expect("Bruk's socket");
        // Longer than a wait, which returns within 110 s.
        stream
            .set_read_timeout(Some(Duration::from_secs(150)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        writer
            .write_all(format!("{}\n", server.token).as_bytes())
            .unwrap();
        let mut client = Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 0,
        };
        client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "fake-agent", "version": "1.0.0" },
            }),
        );
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        client
    }

    fn send(&mut self, message: &Value) {
        self.writer
            .write_all(format!("{message}\n").as_bytes())
            .unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            let read = self.reader.read_line(&mut line).expect("Bruk answers");
            assert!(read > 0, "Bruk closed the connection");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message;
            }
        }
    }

    /// Calls Bruk's tool `tool`, and returns what it answered.
    fn call(&mut self, tool: &str, arguments: Value) -> String {
        let answer = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// Starts Helper on `task`, and returns its id.
    fn delegate(&mut self, task: &str) -> String {
        self.delegate_to("helper", task)
    }

    /// Starts the subagent `id` on `task`, and returns its child's id.
    fn delegate_to(&mut self, id: &str, task: &str) -> String {
        let answer = self.call(&format!("delegate_to_{id}"), json!({ "task": task }));
        answer.split('`').nth(1).unwrap_or_default().to_owned()
    }

    fn wait(&mut self, ids: &[&str]) -> String {
        self.call("wait_for_subagents", json!({ "ids": ids }))
    }
}

/// What a session answers without a script: one reply; told to fetch, its sandbox first asks to
/// reach `api.example.com`, and the reply says how Bruk answered.
fn default_turn(turn: &Turn<'_>) -> PromptOutcome {
    let reply = if turn.text.contains("fetch") {
        let decision = turn.callbacks.request_permission(
            PermissionRequest::new("net", "Network access", ToolKind::Other)
                .with_network_host("api.example.com")
                .with_option(PermissionOption::new(
                    "always",
                    "Always",
                    PermissionOptionKind::AllowAlways,
                ))
                .with_option(PermissionOption::new(
                    "once",
                    "Yes",
                    PermissionOptionKind::AllowOnce,
                ))
                .with_option(PermissionOption::new(
                    "no",
                    "No",
                    PermissionOptionKind::RejectOnce,
                )),
        );
        if decision == PermissionDecision::selected("once") {
            "Fetched it once."
        } else {
            "Couldn't fetch it."
        }
    } else {
        "Hello without broken."
    };
    turn.reply(reply);
    done()
}

/// The turn ended as it should.
fn done() -> PromptOutcome {
    PromptOutcome::new(StopReason::EndTurn)
}

/// A turn's tokens, without a cost, as Codex reports them.
fn used(input: u64, output: u64) -> UsageReport {
    UsageReport::new(UsageScope::Turn)
        .with_input_tokens(input)
        .with_output_tokens(output)
}

// ---- Helpers -------------------------------------------------------------------------------

/// Puts `fake` in place of Bruk's modules in the apps this test starts while it holds what this
/// returns: hold it until the test ends.
fn with_fake(fake: &Fake) -> ModulesInPlace {
    with_fakes(&[fake])
}

/// Puts a module for each of `fakes` in place of Bruk's modules, as `with_fake` does.
fn with_fakes(fakes: &[&Fake]) -> ModulesInPlace {
    use_modules(
        fakes
            .iter()
            .map(|fake| Arc::new(FakeModule((*fake).clone())) as Arc<dyn Module>)
            .collect(),
    )
}

/// Adds `agents` to what the app at `db_path` has saved, as if the user had added them in
/// Settings › Providers: a new Bruk folder lists no agents.
fn add_agents(db_path: &Path, agents: &[AgentProviderId]) {
    let db = ProjectDatabase::open(db_path).unwrap();
    let mut prefs = db
        .load_preferences()
        .unwrap()
        .unwrap_or_else(factory_core::AppPreferences::empty);
    for agent in agents {
        prefs.add_agent_account(agent);
    }
    db.save_preferences(&prefs).unwrap();
}

/// Starts the app at `db_path` with Claude on its agent list.
fn start_with_claude(db_path: PathBuf) -> App {
    add_agents(&db_path, &[AgentProviderId::from_static("claude")]);
    start_with_db(db_path)
}

/// Opens Preferences on Claude's page, the only agent on the list.
fn open_module_page(db_path: PathBuf) -> App {
    let mut app = start_with_claude(db_path);
    open_provider_settings(&mut app);
    app.wait_for_within("id:prefs-claude-module-install", WAIT)
        .unwrap();
    app
}

/// Links the repository at `repo_dir` as the project `name`, and opens its chats.
fn open_chats_for(app: &mut App, name: &str, repo_dir: &Path) {
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", name).unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for(&format!("Registered project '{name}'"))
        .unwrap();
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for(&format!("Chat with an agent in {name}"))
        .unwrap();
}

/// Runs git in `dir` and returns what it printed.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Makes `dir` a repository on `main` with one commit of a README.
pub(super) fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("README.md"), "demo\n").unwrap();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test User"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "tag.gpgsign", "false"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "initial"]);
}

/// Gives the repository at `dir` a bare `origin` at `origin`, with `main` pushed to it.
fn add_origin(dir: &Path, origin: &Path) {
    std::fs::create_dir_all(origin).unwrap();
    git(origin, &["init", "--bare", "-b", "main"]);
    git(
        dir,
        &["remote", "add", "origin", &origin.display().to_string()],
    );
    git(dir, &["push", "-u", "origin", "main"]);
}

/// Presses `selector` once it shows and the app is idle, with what its work found drawn, and
/// waits for `then` to show.
fn press_for(app: &mut App, selector: &str, then: &str) {
    app.wait_for_within(selector, WAIT).unwrap();
    app.press(selector).unwrap();
    app.wait_for_within(then, WAIT).unwrap();
}

/// Waits until `done` holds, applying what the app draws between looks.
fn wait_until(app: &mut App, what: &str, mut done: impl FnMut() -> bool) {
    app.poll_until(what, WAIT, |_| done()).unwrap();
}

/// Waits for a check of Claude to land that found what `found` takes
/// ([`AppEvent::AgentCheckLanded`]), and for what it changed to be drawn.
fn wait_for_claude_check(app: &mut App, found: impl Fn(&AgentModuleCheck) -> bool) {
    wait_for_event(app, |event| {
        matches!(
            event,
            AppEvent::AgentCheckLanded { agent, status }
                if agent.as_str() == "claude" && found(status)
        )
    });
}

/// What Preferences has saved about the last check of Claude's module.
fn saved_check(db_path: &Path) -> Option<AgentModuleCheck> {
    let db = ProjectDatabase::open(db_path).ok()?;
    db.load_preferences()
        .ok()??
        .agent_modules
        .last_check("claude")
        .cloned()
}

/// The models Preferences has saved for Claude, as its last check listed them.
fn saved_models(db_path: &Path) -> Vec<String> {
    ProjectDatabase::open(db_path)
        .ok()
        .and_then(|db| db.load_preferences().ok().flatten())
        .and_then(|prefs| {
            prefs.agent_account("claude").map(|account| {
                account
                    .available_models
                    .iter()
                    .map(|model| model.value.clone())
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn ready_as(account: &str) -> AgentModuleCheck {
    AgentModuleCheck::Ready {
        version: "1.2.0".to_owned(),
        account: Some(account.to_owned()),
        plan: Some("Max".to_owned()),
    }
}

fn wait_for_saved(app: &mut App, fake: &Fake, field: &str, expected: Value) {
    let deadline = Instant::now() + WAIT;
    loop {
        if fake.saved().get(field) == Some(&expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{}",
            app.explained(format!(
                "{field} was never saved as {expected}: {:?}",
                fake.saved()
            ))
        );
        app.next_change(LOOK).unwrap();
    }
}

// ---- Tests ---------------------------------------------------------------------------------

/// Nothing on screen talks about an agent's CLI: every agent runs through its module.
fn assert_no_cli_wording(app: &Headless) {
    let texts = app.screen().texts();
    assert!(
        !texts.iter().any(|t| t.contains("CLI")),
        "CLI wording on screen: {texts:?}"
    );
}

#[test]
fn a_module_backed_agent_gets_its_page_from_its_module() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));

    // What the module reports, drawn by Bruk.
    app.wait_for_within("A fake Claude for UI tests.", WAIT)
        .unwrap();
    app.wait_for_within("Not signed in", WAIT).unwrap();
    for shown in [
        "1.2.0",
        "A warning from the module",
        "Defaults",
        "Used unless a step or chat chooses otherwise.",
        "Fast mode",
        "Node.js",
        "v22.0.0",
        "/tmp stays writable",
        "Good to know",
        "Signs in apart from Claude Code",
    ] {
        assert!(app.shows(shown), "the page doesn't show {shown:?}");
    }
    assert_no_cli_wording(&app);
    assert!(!app.shows("Gateway URL"), "hidden until the gateway is on");

    assert_eq!(
        app.screen()
            .input_text("id:prefs-claude-setting-model")
            .unwrap(),
        Some("Opus")
    );
    // A choice, grouped and with what each option is for.
    press_for(
        &mut app,
        "id:prefs-claude-setting-model",
        "id:prefs-claude-setting-model-option-haiku",
    );
    assert!(app.shows("Older models"));
    assert!(app.shows("Most capable for complex work"));
    app.press("id:prefs-claude-setting-model-option-haiku")
        .unwrap();
    wait_for_saved(&mut app, &fake, "model", json!("haiku"));
    app.wait_for_gone("id:prefs-claude-setting-model-option-opus", WAIT)
        .unwrap();

    // A model the list doesn't have can be typed in.
    app.wait_for("id:prefs-claude-setting-model-custom")
        .unwrap();
    app.type_text("id:prefs-claude-setting-model-custom", "claude-test-9")
        .unwrap();
    app.press("id:prefs-claude-setting-model-custom-use")
        .unwrap();
    wait_for_saved(&mut app, &fake, "model", json!("claude-test-9"));

    // Switches save at once, and fields shown only when another is set appear.
    press_for(
        &mut app,
        "role:switch[Use a gateway]",
        "id:prefs-claude-setting-gateway",
    );
    wait_for_saved(&mut app, &fake, "advanced", json!(true));
    app.press("role:switch[Fast mode]").unwrap();
    wait_for_saved(&mut app, &fake, "fast", json!(true));

    // Typed values are checked against the field before they're saved.
    let timeout = "role:spinbutton[Start timeout (ms)]";
    app.clear(timeout).unwrap();
    app.type_text(timeout, "50").unwrap();
    app.press("id:prefs-claude-setting-mcp_timeout_ms-save")
        .unwrap();
    app.wait_for_within("Start timeout (ms) has to be at least 1000", WAIT)
        .unwrap();
    assert_eq!(fake.saved().get("mcp_timeout_ms"), None);
    assert!(
        app.screen()
            .accessibility_described_by(timeout)
            .unwrap()
            .is_some()
    );
    app.clear(timeout).unwrap();
    app.type_text(timeout, "8000").unwrap();
    app.submit(timeout).unwrap();
    wait_for_saved(&mut app, &fake, "mcp_timeout_ms", json!(8000));

    // An optional decimal can be set and then cleared without inventing a zero.
    let threshold = "role:spinbutton[Threshold]";
    assert_eq!(app.screen().input_text(threshold).unwrap(), Some(""));
    app.type_text(threshold, "-0.25").unwrap();
    app.submit(threshold).unwrap();
    wait_for_saved(&mut app, &fake, "threshold", json!(-0.25));
    app.clear(threshold).unwrap();
    app.submit(threshold).unwrap();
    wait_until(&mut app, "threshold cleared", || {
        !fake.saved().contains_key("threshold")
    });

    // A list, one per line.
    app.type_text(
        "id:prefs-claude-setting-env_excludes",
        "AWS_SECRET\nGITHUB_TOKEN\n",
    )
    .unwrap();
    app.press("id:prefs-claude-setting-env_excludes-save")
        .unwrap();
    wait_for_saved(
        &mut app,
        &fake,
        "env_excludes",
        json!(["AWS_SECRET", "GITHUB_TOKEN"]),
    );

    // An action button runs in the module, which asks for its page again.
    app.press("id:prefs-claude-setting-action-redetect")
        .unwrap();
    app.wait_for_within("v22.1.0", WAIT).unwrap();
}

/// A value saved on the page that the agent stopped offering (BRUK-158) stays saved, its field
/// says what sessions use instead, and the page still saves every field people change.
#[test]
fn a_saved_value_the_agent_no_longer_offers_doesnt_stop_the_page_saving() {
    const HINT: &str = "`extra_high` isn\u{2019}t offered now; sessions use `xhigh`";
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("A fake Claude for UI tests.", WAIT)
        .unwrap();

    // Antigravity's fixed list's `extra_high`, saved before a sign-in brought levels without it.
    fake.save(&[("effort", json!("extra_high"))]);
    // Re-detect has the page read again.
    app.press("id:prefs-claude-setting-action-redetect")
        .unwrap();
    app.wait_for_within(HINT, WAIT).unwrap();

    // Another field saves, and the level stays.
    app.press("role:switch[Fast mode]").unwrap();
    wait_for_saved(&mut app, &fake, "fast", json!(true));
    assert_eq!(fake.saved().get("effort"), Some(&json!("extra_high")));
    assert!(app.shows(HINT));
    let texts = app.screen().texts();
    assert!(
        !texts.iter().any(|t| t.contains("one of the choices")),
        "the page shows a problem: {texts:?}"
    );

    // A level the agent offers replaces it.
    press_for(
        &mut app,
        "id:prefs-claude-setting-effort",
        "id:prefs-claude-setting-effort-option-high",
    );
    app.press("id:prefs-claude-setting-effort-option-high")
        .unwrap();
    wait_for_saved(&mut app, &fake, "effort", json!("high"));
    app.wait_for_gone(HINT, WAIT).unwrap();
    assert_eq!(fake.saved().get("fast"), Some(&json!(true)));
}

#[test]
fn signing_in_through_a_module_shows_the_page_the_code_and_cancel() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("Not signed in", WAIT).unwrap();

    // A browser login the agent didn't open itself: Bruk opens it once and shows it.
    press_for(
        &mut app,
        "id:prefs-claude-module-sign-in-browser",
        "id:prefs-claude-module-sign-in-url",
    );
    assert!(app.shows(LOGIN_URL));
    app.wait_for_within("Waiting for the browser\u{2026}", WAIT)
        .unwrap();
    app.wait_until("the login page opened", WAIT, |screen| {
        screen.opened_urls().iter().any(|url| url == LOGIN_URL)
    })
    .unwrap();
    app.press("id:prefs-claude-module-sign-in-copy").unwrap();
    assert_eq!(app.screen().clipboard(), Some(LOGIN_URL));
    app.press("id:prefs-claude-module-sign-in-cancel").unwrap();
    app.wait_for_within("Sign-in cancelled.", WAIT).unwrap();
    assert!(fake.state().account.is_none());

    // A device code, which the test then lets finish.
    press_for(
        &mut app,
        "id:prefs-claude-module-sign-in-device",
        "id:prefs-claude-module-device-code",
    );
    assert!(app.shows("WXYZ-1234"));
    assert!(app.shows(&format!("Enter this code at {DEVICE_URL}:")));
    app.press("id:prefs-claude-module-device-code-copy")
        .unwrap();
    assert_eq!(app.screen().clipboard(), Some("WXYZ-1234"));
    // The login is the user's own, linked into Bruk's folder (Codex's ~/.codex/auth.json).
    fake.state().linked_login = true;
    fake.state().finish_sign_in = true;
    app.wait_for_within("Signed in to Claude as device@example.com.", WAIT)
        .unwrap();
    app.wait_for_within("Max", WAIT).unwrap();
    app.wait_for_within("Ready", WAIT).unwrap();

    // Signing out says what it does to a linked login, and asks first.
    assert!(app.shows("Linked CLI login"));
    assert!(
        app.shows("Bruk uses your own Claude login, linked into its folder rather than copied.")
    );
    let warning = app
        .open_alert("id:prefs-claude-module-sign-out")
        .message
        .unwrap();
    assert_eq!(
        warning,
        "Signing out only unlinks your Claude login from Bruk. You stay signed in to Claude itself."
    );
    app.choose_alert("Sign Out");
    app.wait_for_within("Signed out of Claude.", WAIT).unwrap();
    fake.state().linked_login = false;

    // An API key goes to the module with the sign-in.
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-wrong")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Couldn't sign in: that key didn't work", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
}

#[test]
fn an_unavailable_link_can_be_disconnected_before_signing_in_again() {
    let fake = Fake::ready();
    fake.state().linked_login = true;
    fake.state().sign_in_problem = Some("The original CLI login is missing.".into());
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for("The original CLI login is missing.").unwrap();
    let alert = app.open_alert("id:prefs-claude-module-sign-out");
    assert!(
        alert
            .message
            .unwrap()
            .contains("Disconnect this Claude login")
    );
    app.choose_alert("Sign Out");
    app.wait_for("id:prefs-claude-module-sign-in-browser")
        .unwrap();
}

#[test]
fn a_shared_login_says_who_shares_it_and_one_the_agent_cant_vouch_for_can_still_be_signed_out() {
    let fake = Fake::ready();
    fake.state().shared_machine_wide = true;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("Ready", WAIT).unwrap();

    // A login kept machine-wide is shared with the other apps that run the agent, not with the
    // user's own copy of it.
    assert!(app.shows("Shared across apps"));
    assert!(app.shows("Other apps on this Mac that run the same Claude server share this login."));
    let warning = app
        .open_alert("id:prefs-claude-module-sign-out")
        .message
        .unwrap();
    assert_eq!(
        warning,
        "Other apps on this Mac that run the same Claude server share this login, so signing out here signs them out too."
    );
    assert!(!warning.contains("your own copy"));
    app.choose_alert("Cancel");

    // The agent can't say whether it is still signed in: the page says so and why, and offers
    // signing in again as well as signing out, which still signs the other apps out too.
    fake.state().unverified = true;
    press_for(
        &mut app,
        CHECK,
        "Found Claude 1.2.0. The agent can't say whether it is still signed in.",
    );
    app.wait_for_within("Sign-in unknown", WAIT).unwrap();
    app.wait_for_within("id:prefs-claude-module-sign-in-browser", WAIT)
        .unwrap();
    let warning = app
        .open_alert("id:prefs-claude-module-sign-out")
        .message
        .unwrap();
    assert_eq!(
        warning,
        "Other apps on this Mac that run the same Claude server share its login, so signing out here signs them out too."
    );
    assert!(
        !warning.contains("Bruk\u{2019}s Claude will need to sign in again before it can run.")
    );
    app.choose_alert("Sign Out");
    app.wait_for_within("Signed out of Claude.", WAIT).unwrap();
    app.wait_for_within("Not signed in", WAIT).unwrap();
    assert!(fake.state().account.is_none());
}

#[test]
fn installing_through_a_module_asks_first_and_shows_progress() {
    let fake = Fake::default();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));

    // Before anything is downloaded: what, from where, how big, and its license.
    app.wait_for_within("id:prefs-claude-module-download-preview", WAIT)
        .unwrap();
    for shown in [
        "Not installed",
        "https://github.com/example/claude-agent-acp/releases/1.2.0.tar.gz",
        "About 202 MB",
        "Apache-2.0",
        "Install Claude to sign in.",
    ] {
        assert!(app.shows(shown), "the page doesn't show {shown:?}");
    }
    // Its module can't install whichever version people name.
    assert!(
        !app.screen()
            .matches("id:prefs-claude-module-version")
            .unwrap()
    );

    // Installing shows its progress, and can be cancelled.
    press_for(
        &mut app,
        "id:prefs-claude-module-install-button",
        "id:prefs-claude-module-install-progress",
    );
    app.wait_for_within("50 MB of 100 MB (50%)", WAIT).unwrap();
    app.wait_for_within(
        "role:progressbar[Downloading claude-agent-acp, 50 MB of 100 MB (50%)]",
        WAIT,
    )
    .unwrap();
    app.press("id:prefs-claude-module-install-cancel").unwrap();
    app.wait_for_within("Stopped installing Claude.", WAIT)
        .unwrap();
    assert!(fake.state().installed.is_none());

    press_for(
        &mut app,
        "id:prefs-claude-module-install-button",
        "id:prefs-claude-module-install-progress",
    );
    fake.state().finish_install = true;
    app.wait_for_within("Claude 1.2.0 is installed.", WAIT)
        .unwrap();

    // Updates: checked, offered, kept back while pinned, and rolled back.
    press_for(
        &mut app,
        "id:prefs-claude-module-check-updates",
        "Claude 1.3.0 is available.",
    );
    app.wait_for_within("id:prefs-claude-module-update", WAIT)
        .unwrap();
    press_for(
        &mut app,
        "id:prefs-claude-module-pin",
        "1.2.0 (kept at this version)",
    );
    assert!(!app.shows("Update to 1.3.0"));
    press_for(
        &mut app,
        "id:prefs-claude-module-unpin",
        "id:prefs-claude-module-update",
    );
    press_for(
        &mut app,
        "id:prefs-claude-module-update",
        "id:prefs-claude-module-install-progress",
    );
    fake.state().finish_install = true;
    app.wait_for_within("Claude 1.3.0 is installed.", WAIT)
        .unwrap();

    let rollback = app.open_alert("id:prefs-claude-module-rollback");
    assert_eq!(rollback.title.as_deref(), Some("Go back to Claude 1.2.0?"));
    assert_eq!(
        rollback.message.as_deref(),
        Some("Bruk keeps Claude there until you let it update.")
    );
    app.choose_alert("Go Back to 1.2.0");
    app.wait_for_within("1.2.0 (kept at this version)", WAIT)
        .unwrap();
}

#[test]
fn a_version_typed_on_the_page_is_installed_and_kept() {
    const VERSION: &str = "id:prefs-claude-module-version";
    const INSTALL: &str = "id:prefs-claude-module-install-version";
    const PROGRESS: &str = "id:prefs-claude-module-install-progress";
    let fake = Fake::default();
    fake.state().version_choice = true;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));

    // Offered beside the latest before the first install. One that isn't published says so, and
    // both are still offered.
    app.wait_for_within("id:prefs-claude-module-install-button", WAIT)
        .unwrap();
    app.type_text(VERSION, "9.9.9").unwrap();
    press_for(&mut app, INSTALL, PROGRESS);
    fake.state().finish_install = true;
    app.wait_for_within("Claude 9.9.9 isn't published", WAIT)
        .unwrap();
    assert!(
        app.screen()
            .matches("id:prefs-claude-module-install-button")
            .unwrap()
    );
    assert!(fake.state().installed.is_none());

    app.type_text(VERSION, "1.1.0").unwrap();
    press_for(&mut app, INSTALL, PROGRESS);
    fake.state().finish_install = true;
    app.wait_for_within(
        "Claude 1.1.0 is installed. Bruk keeps it there until you let it update.",
        WAIT,
    )
    .unwrap();
    app.wait_for_within("1.1.0 (kept at this version)", WAIT)
        .unwrap();
    assert!(!app.shows("Claude 9.9.9 isn't published"));
    assert!(!app.shows("Update to 1.3.0"));

    // Over the one that's installed and kept, too.
    app.type_text(VERSION, "1.0.0").unwrap();
    press_for(&mut app, INSTALL, PROGRESS);
    fake.state().finish_install = true;
    app.wait_for_within("1.0.0 (kept at this version)", WAIT)
        .unwrap();

    press_for(
        &mut app,
        "id:prefs-claude-module-unpin",
        "id:prefs-claude-module-update",
    );
    assert!(app.shows("Update to 1.3.0"));
}

#[test]
fn checking_again_says_what_the_module_found_and_saves_it() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let mut app = open_module_page(db_path.clone());
    app.wait_for_within("Not signed in", WAIT).unwrap();

    press_for(
        &mut app,
        CHECK,
        "Found Claude 1.2.0, but it isn\u{2019}t signed in.",
    );

    // Signed in outside Bruk: checking again finds it, the agent's row says so, and it's saved.
    fake.state().account = Some("me@example.com".to_owned());
    press_for(
        &mut app,
        CHECK,
        "Verified Claude 1.2.0, signed in as me@example.com.",
    );
    app.wait_for_within("Ready", WAIT).unwrap();
    app.wait_for_within("me@example.com · Max", WAIT).unwrap();
    wait_until(&mut app, "saving the check", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });

    // Changing a setting asks the module again.
    let before = fake.state().status_calls;
    app.press("role:switch[Fast mode]").unwrap();
    wait_for_saved(&mut app, &fake, "fast", json!(true));
    wait_until(&mut app, "checking after the setting changed", || {
        fake.state().status_calls > before
    });
}

#[test]
fn a_session_superseding_the_launch_check_still_updates_the_account_page() {
    let fake = Fake::ready();
    fake.state().linked_login = true;
    fake.state().hold_next_status = true;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("launch-check");
    std::fs::create_dir_all(&repo).unwrap();
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "the launch check waiting", || {
        fake.state().holding
    });
    open_chats_for(&mut app, "launch-check", &repo);
    send_and_wait(&mut app, &fake, "Manual message", 1);
    assert!(fake.state().holding);
    assert!(fake.state().status_calls >= 2);
    fake.state().release_status = true;
    wait_until(&mut app, "the newer status saved", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_provider_settings(&mut app);
    app.wait_for("Linked CLI login").unwrap();
    app.wait_for("Ready").unwrap();
}

#[test]
fn an_older_status_answer_doesnt_replace_a_newer_one() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("Not signed in", WAIT).unwrap();
    // The checks opening the page started land first, so the one the fake holds is Check Again's.
    app.wait_until_idle().unwrap();

    // A check that finds the agent signed out answers slowly...
    fake.state().hold_next_status = true;
    app.press(CHECK).unwrap();
    app.wait_for_within("Checking\u{2026}", WAIT).unwrap();
    wait_until(&mut app, "the slow check starting", || fake.state().holding);

    // ...and is overtaken by one that finds it signed in. The fake holds the slow one, parked
    // (`factory_store::wait_outside`), so the press doesn't wait for it.
    fake.state().account = Some("me@example.com".to_owned());
    app.press(CHECK).unwrap();
    app.wait_for_within("Verified Claude 1.2.0, signed in as me@example.com.", WAIT)
        .unwrap();
    app.wait_for_within("Ready", WAIT).unwrap();

    // The slow answer lands last and is dropped. The check is parked until the fake lets it go,
    // so that comes first; then the app is busy with it until its answer has landed.
    fake.state().release_status = true;
    wait_until(&mut app, "the slow check answering", || {
        !fake.state().holding
    });
    app.wait_until_idle().unwrap();
    assert!(app.shows("Ready"));
    assert!(app.shows("Verified Claude 1.2.0, signed in as me@example.com."));
    assert!(!app.shows("Found Claude 1.2.0, but it isn\u{2019}t signed in."));
}

/// Opened while the check at launch is still out, an agent's page takes its status from that
/// check rather than asking the module again; Check Again still asks.
#[test]
fn a_page_opened_during_the_launch_check_doesnt_check_the_agent_again() {
    let fake = Fake::ready();
    fake.state().hold_next_status = true;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    wait_until(&mut app, "checking Claude at launch", || {
        fake.state().holding
    });

    // The fake holds the check, parked, so the key pressed doesn't wait for it.
    open_provider_settings(&mut app);
    app.wait_for_within("A fake Claude for UI tests.", WAIT)
        .unwrap();
    app.wait_for_within("Checking\u{2026}", WAIT).unwrap();
    fake.state().release_status = true;
    app.wait_for_within("Ready", WAIT).unwrap();
    assert_eq!(fake.state().status_calls, 1);

    app.press(CHECK).unwrap();
    app.wait_for_within("Verified Claude 1.2.0, signed in as me@example.com.", WAIT)
        .unwrap();
    assert_eq!(fake.state().status_calls, 2);
}

#[test]
fn an_agent_is_checked_through_its_module_at_launch() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    // Claude is always on the list, so every launch checks it through its module.
    {
        let mut app = start_with_claude(db_path.clone());
        wait_until(&mut app, "checking the module at launch", || {
            saved_check(&db_path) == Some(ready_as("me@example.com"))
        });
    }

    // Signed in as someone else since: the next launch finds out, and the row says so.
    fake.state().account = Some("other@example.com".to_owned());
    let calls = fake.state().status_calls;
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking the module at the next launch", || {
        saved_check(&db_path) == Some(ready_as("other@example.com"))
    });
    assert!(fake.state().status_calls > calls);
    open_provider_settings(&mut app);
    app.wait_for_within("other@example.com · Max", WAIT)
        .unwrap();
    app.wait_for_within("Ready", WAIT).unwrap();
    assert_no_cli_wording(&app);
}

/// Installing, signing in and signing out each have the module check the agent again and save
/// what it found, not just show what the action itself answered.
#[test]
fn installing_and_signing_in_and_out_check_the_agent_again_and_save_it() {
    let fake = Fake::default();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let mut app = open_module_page(db_path.clone());
    wait_until(&mut app, "saving the launch check", || {
        saved_check(&db_path) == Some(AgentModuleCheck::NotInstalled)
    });
    let signed_out = AgentModuleCheck::SignedOut {
        version: "1.2.0".to_owned(),
        reason: None,
    };

    let calls = fake.state().status_calls;
    press_for(
        &mut app,
        "id:prefs-claude-module-install-button",
        "id:prefs-claude-module-install-progress",
    );
    fake.state().finish_install = true;
    app.wait_for_within("Claude 1.2.0 is installed.", WAIT)
        .unwrap();
    wait_until(&mut app, "checking again after installing", || {
        fake.state().status_calls > calls && saved_check(&db_path) == Some(signed_out.clone())
    });

    let calls = fake.state().status_calls;
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    wait_until(&mut app, "checking again after signing in", || {
        fake.state().status_calls > calls && saved_check(&db_path) == Some(ready_as("API key user"))
    });

    assert!(app.shows("This profile"));
    let calls = fake.state().status_calls;
    app.open_alert("id:prefs-claude-module-sign-out");
    app.choose_alert("Sign Out");
    app.wait_for_within("Signed out of Claude.", WAIT).unwrap();
    wait_until(&mut app, "checking again after signing out", || {
        fake.state().status_calls > calls && saved_check(&db_path) == Some(signed_out.clone())
    });
}

/// What the fake Claude's removal note says.
const REMOVAL_NOTE: &str = "The API key Bruk keeps for Claude is deleted from the Keychain.";

/// Signs Claude in on its open page with an API key, which its module keeps.
fn sign_in_with_key(app: &mut App, fake: &Fake) {
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    assert_eq!(fake.kept_key().as_deref(), Some("sk-test-123"));
}

/// Adds Claude again from an empty Settings › Providers and waits for its page to say it isn't
/// signed in.
fn add_claude_again(app: &mut App) {
    app.wait_for_within("No agents yet", WAIT).unwrap();
    app.press("role:button[Add Account]").unwrap();
    app.wait_for_within("role:menuitem[Add Claude]", WAIT)
        .unwrap();
    app.press("role:menuitem[Add Claude]").unwrap();
    app.wait_for_within("Added Claude.", WAIT).unwrap();
    app.wait_for_within("Not signed in", WAIT).unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    assert!(!app.shows("API key user"));
}

#[test]
fn named_accounts_share_one_installation_and_keep_their_own_settings() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let mut app = open_module_page(db_path.clone());
    let accounts = || {
        ProjectDatabase::open(&db_path)
            .unwrap()
            .load_preferences()
            .unwrap()
            .unwrap()
    };
    app.tab_to("id:prefs-account-add");
    app.press_key("space").unwrap();
    app.wait_for("id:prefs-inline-input").unwrap();
    app.press("role:button[Add]").unwrap();
    app.wait_for("Enter a name for this account.").unwrap();
    app.type_text("id:prefs-inline-input", " clAuDe ").unwrap();
    app.press("role:button[Add]").unwrap();
    app.wait_for("Claude already has an account with this name.")
        .unwrap();
    app.press("role:button[Cancel]").unwrap();
    assert_eq!(accounts().agent_accounts().len(), 1);
    app.press("id:prefs-account-add").unwrap();
    app.type_text("id:prefs-inline-input", " Work ").unwrap();
    app.press("role:button[Add]").unwrap();
    app.wait_for("role:tab[Work]").unwrap();
    app.wait_for("· 2 accounts").unwrap();
    app.press("id:prefs-account-default").unwrap();
    let claude = AgentProviderId::from_static("claude");
    let id = accounts().agent_account_for(&claude).unwrap().id.clone();
    assert_ne!(id, "claude");
    app.press("id:prefs-account-rename").unwrap();
    app.type_text("id:prefs-inline-input", "Team").unwrap();
    app.press("role:button[Save]").unwrap();
    app.wait_for("role:tab[WorkTeam]").unwrap();
    assert_eq!(
        accounts().agent_account(&id).unwrap().display_name,
        "WorkTeam"
    );
    app.press("role:tab[Claude]").unwrap();
    app.wait_for("id:prefs-account-default").unwrap();
    let alert = app.open_alert("id:prefs-claude-remove");
    assert_eq!(alert.title.as_deref(), Some("Remove Claude from Bruk?"));
    app.choose_alert("Remove");
    app.wait_for("role:tab[WorkTeam]").unwrap();
    let after = accounts();
    assert!(after.agent_account("claude").is_none());
    assert_eq!(after.agent_account_for(&claude).unwrap().id, id);
}

/// Removing an agent says what its module deletes, then has it delete the key it keeps, so added
/// again the agent isn't signed in with it (BRUK-135).
#[test]
fn removing_an_agent_deletes_the_key_its_module_keeps_so_added_again_it_isnt_signed_in() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    sign_in_with_key(&mut app, &fake);

    let alert = app.open_alert("id:prefs-claude-remove");
    assert_eq!(alert.title.as_deref(), Some("Remove Claude from Bruk?"));
    let message = alert.message.as_deref().unwrap();
    assert!(message.contains(REMOVAL_NOTE) && message.contains("Claude default"));
    assert_eq!(fake.kept_key().as_deref(), Some("sk-test-123"));
    app.choose_alert("Remove");
    app.wait_for_within("No agents yet", WAIT).unwrap();
    wait_until(&mut app, "the module deleting the key", || {
        fake.kept_key().is_none()
    });

    add_claude_again(&mut app);
}

/// Resetting Settings takes every agent off the list, so their modules delete the keys they
/// keep, and the message says so (BRUK-135).
#[test]
fn resetting_preferences_deletes_the_key_an_agents_module_keeps() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    sign_in_with_key(&mut app, &fake);

    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for_within("id:prefs-reset-defaults", WAIT)
        .unwrap();
    app.press("id:prefs-reset-defaults").unwrap();
    app.wait_for_within(&format!("Restored default settings. {REMOVAL_NOTE}"), WAIT)
        .unwrap();
    wait_until(&mut app, "the module deleting the key", || {
        fake.kept_key().is_none()
    });

    app.press("id:prefs-tab-providers").unwrap();
    add_claude_again(&mut app);
}

/// Reset Settings while Claude's module is off leaves the module to delete the key it keeps,
/// kept with Preferences, which it does as soon as it's turned on again (BRUK-157): added again,
/// Claude isn't signed in with it.
#[test]
fn resetting_preferences_while_an_agents_module_is_off_deletes_its_key_once_its_on() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let pending = || {
        ProjectDatabase::open(&db_path)
            .ok()
            .and_then(|db| db.load_preferences().ok().flatten())
            .map(|prefs| prefs.agent_modules.pending_forgets)
            .unwrap_or_default()
    };
    let mut app = open_module_page(db_path.clone());
    sign_in_with_key(&mut app, &fake);
    app.press_window_close("preferences").unwrap();
    switch_agent_module(&mut app, "claude", "Claude", false);

    app.press_key("mod+,").unwrap();
    app.wait_for_within("id:prefs-tab-advanced", WAIT).unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for_within("id:prefs-reset-defaults", WAIT)
        .unwrap();
    app.press("id:prefs-reset-defaults").unwrap();
    app.wait_for_within(
        "Restored default settings. Modules that are turned off, or still loading, delete what they keep for their agents once they load.",
        WAIT,
    )
    .unwrap();
    wait_until(&mut app, "saving the forget for later", || {
        pending().contains("claude")
    });
    assert_eq!(fake.kept_key().as_deref(), Some("sk-test-123"));
    app.press_window_close("preferences").unwrap();

    // Turned on again, the module deletes the key at once.
    switch_agent_module(&mut app, "claude", "Claude", true);
    wait_until(&mut app, "the module deleting the key", || {
        fake.kept_key().is_none() && pending().is_empty()
    });
    open_provider_settings(&mut app);
    add_claude_again(&mut app);
}

/// Leaves what an installed agent of each of `modules` has in the Bruk folder of the database at
/// `db_path`.
fn install_files(db_path: &Path, modules: &[&str]) -> Vec<PathBuf> {
    modules
        .iter()
        .map(|module| {
            let data = db_path.with_file_name("modules").join(module).join("data");
            std::fs::create_dir_all(&data).unwrap();
            std::fs::write(data.join("agent"), "installed").unwrap();
            data.join("agent")
        })
        .collect()
}

/// Asks for a reset of Bruk in Settings › Advanced and confirms it, as far as Bruk taking it on.
fn reset_bruk(app: &mut App) {
    app.press_key("mod+,").unwrap();
    app.wait_for_within("id:prefs-tab-advanced", WAIT).unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for_within("id:prefs-reset-bruk", WAIT).unwrap();
    app.press("id:prefs-reset-bruk").unwrap();
    app.wait_for_within("id:prefs-reset-bruk-confirm", WAIT)
        .unwrap();
    app.press("id:prefs-reset-bruk-confirm").unwrap();
}

/// A reset during a run and a chat's reply stops both, and deletes nothing until they have ended
/// (BRUK-267): an agent that takes a moment to stop still works in its worktree meanwhile, which
/// the reset keeps with what it did there.
#[test]
fn a_reset_during_a_run_and_a_chat_reply_stops_both_before_anything_goes() {
    let fake = Fake::ready();
    fake.script(|turn| {
        turn.reply("Working on it");
        turn.hold();
        std::fs::write(turn.working_dir.join("late.txt"), "late\n").unwrap();
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("reset-repo");
    // The step starts a process in the background that waits at a gate the test never opens, and
    // holds a pipe open as long as it runs, so the test hears it start and end.
    let gate = Gate::new(temp.path().join("background.gate"));
    let (started, gone) = (
        temp.path().join("background.started"),
        temp.path().join("background.gone"),
    );
    let step_started = read_fifo_in_background(&started);
    let process_gone = read_fifo_in_background(&gone);
    std::fs::create_dir_all(repo_dir.join(".agents/bruk/workflows")).unwrap();
    std::fs::write(
        repo_dir.join(".agents/bruk/workflows/long-check.yaml"),
        format!(
            r##"id: long-check
meta:
  bruk:
    name: Long Check
description: Runs a shell step that outlasts the test
initial: Wait
states:
  Wait:
    invoke:
      id: wait
      src: bruk.shell
      input:
        command: '/bin/sh -c ''echo $$ > {}; read _ < {}'' > {} & wait'
      onDone: {{target: done}}
  done: {{type: final}}
"##,
            started.display(),
            gate.path().display(),
            gone.display()
        ),
    )
    .unwrap();
    init_repo(&repo_dir);
    let agent_files = install_files(&db_path, &["test.claude"]);

    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "reset-repo", &repo_dir);
    app.press("id:chat-new-workspace").unwrap();
    app.press("role:option[New worktree]").unwrap();
    app.type_text("id:chat-composer-input", "Add release notes")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Working on it", WAIT).unwrap();
    wait_until(&mut app, "the reply to hold", || fake.state().turn_held);
    factory_store::flush_chat_saves();
    let worktree = ProjectDatabase::open(&db_path)
        .unwrap()
        .list_chat_sessions()
        .unwrap()
        .remove(0)
        .worktree
        .unwrap()
        .path;

    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("Long Check").unwrap();
    app.press("id:wfo-row-long-check").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-start").unwrap();
    app.press("id:wfo-run-start").unwrap();
    step_started
        .recv_timeout(Duration::from_secs(30))
        .expect("the shell step never started");
    app.wait_for("id:rp-step-details >> text:Running").unwrap();

    reset_bruk(&mut app);
    app.wait_for_within("id:resetting", WAIT).unwrap();
    process_gone
        .recv_timeout(WAIT)
        .expect("the reset left the step's background process running");
    // The agent hasn't stopped, so nothing has gone, and nothing of Bruk shows to start more in.
    assert!(!app.shows("Long Check"));
    assert!(agent_files[0].exists());
    assert_eq!(
        ProjectDatabase::open(&db_path)
            .unwrap()
            .list_projects()
            .unwrap()
            .len(),
        1
    );

    fake.state().release_turn = true;
    app.wait_for_within("id:dashboard-empty-register-project", WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert!(!agent_files[0].exists());
    let db = ProjectDatabase::open(&db_path).unwrap();
    assert!(db.list_projects().unwrap().is_empty());
    assert!(db.list_chat_sessions().unwrap().is_empty());
    assert!(db.list_all_workflow_runs().unwrap().is_empty());
    assert_eq!(
        git(&worktree, &["status", "--porcelain"]).trim(),
        "?? late.txt"
    );
    assert_eq!(
        git(&worktree, &["branch", "--show-current"]).trim(),
        "agent/chat-add-release-notes"
    );
}

/// A reset signs out the agents whose login only Bruk has, those of modules that are turned off
/// included, and leaves the logins other apps use (BRUK-267).
#[test]
fn a_reset_signs_out_only_the_agents_no_other_app_is_signed_in_with() {
    let own = Fake::ready();
    let turned_off = Fake::ready_as("gemini", "Gemini");
    let linked = Fake::ready_as("codex", "Codex");
    linked.state().linked_login = true;
    let shared = Fake::ready_as("antigravity", "Antigravity");
    shared.state().shared_machine_wide = true;
    let _modules = with_fakes(&[&own, &turned_off, &linked, &shared]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    install_files(
        &db_path,
        &[
            "test.claude",
            "test.gemini",
            "test.codex",
            "test.antigravity",
        ],
    );
    let mut app = start_with_claude(db_path);
    switch_agent_module(&mut app, "gemini", "Gemini", false);

    reset_bruk(&mut app);
    wait_until(&mut app, "the agents to be signed out", || {
        own.state().account.is_none() && turned_off.state().account.is_none()
    });
    app.wait_for_gone("id:prefs-tab-advanced", WAIT).unwrap();
    app.wait_for_within("id:dashboard-empty-register-project", WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert!(linked.state().account.is_some());
    assert!(shared.state().account.is_some());
}

/// An agent that can't be signed out stops the reset before anything goes, and the reset can go on
/// without signing it out (BRUK-267).
#[test]
fn a_reset_that_cant_sign_an_agent_out_says_so_and_can_go_on_without() {
    let fake = Fake::ready();
    fake.state().sign_out_problem = Some("Claude didn't start".to_owned());
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let agent_files = install_files(&db_path, &["test.claude"]);
    let repo_dir = temp.path().join("reset-repo");
    init_repo(&repo_dir);
    ProjectDatabase::open(&db_path)
        .unwrap()
        .register_project("reset-repo", &repo_dir, "main", "")
        .unwrap();
    let mut app = start_with_claude(db_path.clone());

    reset_bruk(&mut app);
    app.wait_for_within("id:prefs-reset-bruk-skip-sign-out", WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert!(
        app.screen()
            .matches(&text_reading("Claude: Claude didn't start"))
            .unwrap()
    );
    assert!(agent_files[0].exists());
    let projects = || {
        ProjectDatabase::open(&db_path)
            .unwrap()
            .list_projects()
            .unwrap()
            .len()
    };
    assert_eq!(projects(), 1);

    app.press("id:prefs-reset-bruk-skip-sign-out").unwrap();
    app.wait_for_within("id:dashboard-empty-register-project", WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(projects(), 0);
    assert!(!agent_files[0].exists());
    assert!(fake.state().account.is_some());
}

/// The models a module lists in the agent's status, checked at launch, fill the agent's model
/// picker.
#[test]
fn the_models_an_agents_module_lists_are_offered_for_a_new_chat() {
    let fake = Fake::ready();
    fake.state().models = vec![SelectChoice::new("fake-model-9", "Fake Model 9")];
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("models-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking the module at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "models-repo", &repo_dir);
    press_for(&mut app, "id:chat-new-model", "role:option[Fake Model 9]");
    app.press("role:option[Fake Model 9]").unwrap();
    app.wait_for_gone("role:option[Fake Model 9]", WAIT)
        .unwrap();
    assert!(app.shows("Fake Model 9"));
}

#[test]
fn a_chat_whose_session_didnt_open_tries_again() {
    let fake = Fake::ready();
    fake.state().open_timeouts = 1;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("open-timeout-chat");
    std::fs::create_dir_all(repo_dir.join(".agents")).unwrap();
    std::fs::write(
        repo_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"slow":{"command":"sleep"},"stuck":{"command":"cat"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();

    let mut app = start_with_claude(db_path);
    open_chats_for(&mut app, "open-timeout-chat", &repo_dir);
    app.type_text("id:chat-composer-input", "Look something up")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();

    // A plain timeout, whatever the project's servers were doing: no MCP banner, and Try Again.
    app.wait_for_within("id:chat-try-again", WAIT).unwrap();
    assert!(
        app.screen()
            .shows("Claude didn't open the session within 60 s.")
    );
    assert!(!app.screen().shows("MCP server missing — stopped"));
    assert!(!app.screen().matches("id:chat-mcp-start-without").unwrap());
    let shown = app.screen().count("text:Look something up").unwrap();

    press_for(&mut app, "id:chat-try-again", "Hello without broken.");
    assert!(!app.screen().matches("id:chat-try-again").unwrap());
    assert_eq!(
        app.screen().count("text:Look something up").unwrap(),
        shown,
        "the message is sent again, not written again"
    );
    assert_eq!(fake.state().session_servers.len(), 2);
}

/// A step whose agent reports that MCP servers the step needs failed waits: it can start again
/// without each of them, or without all of them.
#[test]
fn a_step_whose_servers_fail_starts_without_the_one_chosen() {
    let fake = Fake::ready();
    // As Claude does on the first turn after the session opened: `slow` and `stuck` failed.
    fake.script(|turn| {
        if turn.fake.state().prompts.len() == 1 {
            for server in ["slow", "stuck"] {
                turn.emit(AgentEvent::McpServerStatus {
                    server_name: server.to_owned(),
                    state: McpServerState::Failed,
                    message: Some("exited with 1".to_owned()),
                });
            }
            return PromptOutcome::new(StopReason::Cancelled);
        }
        default_turn(turn)
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("failed-servers-step");
    write_mcp_workflow(&repo_dir, "look-it-up");
    let mut app = start_with_claude(db_path);
    link_project(&mut app, "failed-servers-step", &repo_dir);

    start_run(&mut app, "look-it-up");
    app.wait_for_within("id:wf-mcp-start-without-one", WAIT)
        .unwrap();
    assert!(
        app.screen().shows(
            "Claude couldn't start MCP servers 'slow' and 'stuck', which this step needs. Start the step again without one of them, or without all of them, or stop the run."
        ),
        "{:?}",
        app.screen().texts()
    );
    assert_eq!(
        app.screen().count("id:wf-mcp-start-without-one").unwrap(),
        2
    );
    assert!(app.screen().shows("Start Without All of Them"));

    // Without `slow`, the step starts again with `stuck`, which works this time.
    press_for(
        &mut app,
        "id:wf-mcp-start-without-one >> nth=0",
        "Completed 'look-it-up' (1 step)",
    );
    assert_eq!(
        fake.state().session_servers,
        [
            vec!["ok".to_owned(), "slow".to_owned(), "stuck".to_owned()],
            vec!["ok".to_owned(), "stuck".to_owned()],
        ]
    );
}

/// A step whose session didn't open in time waits to try again, whatever its MCP servers were
/// doing.
#[test]
fn a_step_whose_session_didnt_open_tries_again() {
    let fake = Fake::ready();
    fake.state().open_timeouts = 1;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("open-timeout-step");
    write_held_workflow(&repo_dir, "review-it", false, None);
    std::fs::write(
        repo_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"slow":{"command":"sleep"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    let mut app = start_with_claude(db_path);
    link_project(&mut app, "open-timeout-step", &repo_dir);

    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-open-try-again", WAIT).unwrap();
    assert!(
        app.screen()
            .shows("Claude didn't open the session within 60 s. Try again, or stop the run.")
    );
    assert!(!app.screen().matches("id:wf-mcp-start-without").unwrap());
    press_for(
        &mut app,
        "id:wf-open-try-again",
        "Completed 'review-it' (3 steps)",
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
}

#[test]
fn parallel_mcp_start_gates_can_be_answered_in_reverse_order() {
    answer_parallel_start_gates("all", true);
}

#[test]
fn parallel_session_timeouts_can_be_retried_in_reverse_order() {
    answer_parallel_start_gates("all", false);
}

#[test]
fn a_lane_stopped_by_its_join_loses_its_start_gate() {
    answer_parallel_start_gates("first", true);
}

fn answer_parallel_start_gates(join: &str, broken_mcp: bool) {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    let dir = repo.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    let mut step = "provider: claude, agent: builtin/reviewer".to_owned();
    let action = if broken_mcp {
        std::fs::write(
            repo.join(".agents/mcp_config.json"),
            r#"{"mcpServers":{"broken":{"command":"nope"}}}"#,
        )
        .unwrap();
        step.push_str(", mcp: [broken]");
        "id:wf-mcp-start-without"
    } else {
        fake.state().open_timeouts = 2;
        "id:wf-open-try-again"
    };
    let early = if join == "first" {
        r#"    always:
      guard: {type: bruk.lane_succeeded}
      target: stopping
      actions: [{type: bruk.join, params: {field: result, policy: first}}]
  stopping:
    invoke: {id: stopped, src: bruk.await_stops, input: {block: reviews}, onDone: {target: Finish}}
"#
    } else {
        ""
    };
    std::fs::write(
        dir.join("reviews.yaml"),
        format!(
            r#"id: reviews
meta: {{bruk: {{name: Reviews, max_parallel_steps: 2}}}}
initial: reviews
states:
  reviews:
    type: parallel
    states:
      first:
        initial: First
        states:
          First:
            invoke: {{id: a, src: bruk.agent, input: {{ {step}, prompt: Review A }}, onDone: {{target: done}}}}
          done:
            type: final
            entry: [{{type: bruk.lane, params: {{status: ok, value: "{{{{ event.output }}}}"}}}}]
      second:
        initial: Second
        states:
          Second:
            invoke: {{id: b, src: bruk.agent, input: {{ {step}, prompt: Review B }}, onDone: {{target: done}}}}
          done:
            type: final
            entry: [{{type: bruk.lane, params: {{status: ok, value: "{{{{ event.output }}}}"}}}}]
    onDone:
      actions: [{{type: bruk.join, params: {{field: result, policy: {join}}}}}]
      target: Finish
{early}  Finish:
    invoke: {{id: finish, src: bruk.gate, input: {{prompt: 'Finish reviews?'}}, onDone: {{target: done}}}}
  done: {{type: final}}
"#
        ),
    )
    .unwrap();
    init_repo(&repo);
    let mut app = start_with_claude(temp.path().join("factory.db"));
    link_project(&mut app, "reviews", &repo);
    start_run(&mut app, "reviews");
    for job in ["First", "Second"] {
        app.wait_for_within(&format!("Your help is needed with setup · {job}"), WAIT)
            .unwrap();
    }
    // Both decisions and the shared MCP setup notice belong to one run.
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("label:Needs attention, 1").unwrap();
    assert!(app.screen().matches("label:Running, 0").unwrap());
    assert_eq!(
        app.screen()
            .count("id:dashboard-live >> role:button")
            .unwrap(),
        if broken_mcp { 3 } else { 2 }
    );
    let reason = if broken_mcp {
        "Couldn’t start MCP servers · broken"
    } else {
        "Timed out opening the agent session"
    };
    app.press(&format!("id:dashboard-live >> text:Step 2 · {reason}"))
        .unwrap();
    app.wait_for(action).unwrap();
    app.press(action).unwrap();
    app.press_key("mod+2").unwrap();
    app.wait_for_within("id:rp-route-stop-1 >> text:Done", WAIT)
        .unwrap();

    let finish = if join == "first" { 4 } else { 3 };
    if join == "first" {
        app.wait_for_within("id:rp-route-stop-0 >> text:Stopped", WAIT)
            .unwrap();
        app.wait_for_within("id:rp-route-stop-2 >> text:Done", WAIT)
            .unwrap();
        app.press("id:rp-route-stop-0").unwrap();
        assert!(!app.screen().matches("id:wf-mcp-gate").unwrap());
        assert_eq!(fake.prompt_texts(), ["Review B"]);
    } else {
        app.press("id:rp-route-stop-0").unwrap();
        app.wait_for(action).unwrap();
        app.press(action).unwrap();
        app.wait_for_within("id:rp-route-stop-0 >> text:Done", WAIT)
            .unwrap();
        assert_eq!(fake.prompt_texts(), ["Review B", "Review A"]);
    }
    app.wait_for_within("Your review is needed · Finish", WAIT)
        .unwrap();
    app.press("Your review is needed · Finish").unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for_within(&format!("Completed 'Reviews' ({finish} steps)"), WAIT)
        .unwrap();
}

#[test]
fn held_parallel_gates_keep_each_steps_answer_until_resume() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("repo");
    let dir = repo.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("reviews.yaml"), r#"id: reviews
meta: {bruk: {name: Reviews}}
initial: reviews
states:
  reviews:
    type: parallel
    states:
      first:
        initial: First
        states:
          First:
            invoke: {id: a, src: bruk.gate, input: {prompt: 'Approve A?'}, onDone: {target: done}}
          done: {type: final}
      second:
        initial: Second
        states:
          Second:
            invoke:
              id: b
              src: bruk.gate
              input: {prompt: 'Choose B', choices: [{id: ship, label: Ship it}]}
              onDone: {target: done}
          done: {type: final}
      hold:
        initial: Begin
        states:
          Begin:
            invoke: {id: go, src: bruk.gate, input: {prompt: 'Begin?'}, onDone: {target: Move}}
          Move:
            invoke:
              id: move
              src: bruk.shell
              input:
                writes: false
                command: 'git show-ref --verify --quiet refs/heads/moved || git checkout -q -b moved'
              onDone: {target: done}
          done: {type: final}
    onDone: {target: done}
  done: {type: final}
"#).unwrap();
    init_repo(&repo);
    let mut app = start_with_db(db_path.clone());
    link_project(&mut app, "reviews", &repo);
    start_run(&mut app, "reviews");
    for job in ["First", "Second", "Begin"] {
        app.wait_for_within(&format!("Your review is needed · {job}"), WAIT)
            .unwrap();
    }
    app.press("Your review is needed · Begin").unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for_within("id:wf-held-banner", WAIT).unwrap();

    app.press("Your review is needed · Second").unwrap();
    app.press("id:wf-gate-choice-ship").unwrap();
    app.wait_for_within("Saved for resume · Run #1 · Second", WAIT)
        .unwrap();
    assert!(!app.screen().matches("id:wf-gate-choice-ship").unwrap());
    let db = ProjectDatabase::open(&db_path).unwrap();
    let held = db.list_held_workflow_runs().unwrap();
    let (run, record) = &held[0];
    let journal = db
        .workflow_journal(run.project_id, &run.id)
        .unwrap()
        .unwrap();
    let session = journal
        .checkpoint()
        .restore(&factory_workflows::registry::Registry::default())
        .unwrap();
    let gate = |id: &str| {
        session
            .execution
            .pending()
            .iter()
            .find(|job| job.invoke_id == id)
            .unwrap()
            .gate_id()
            .unwrap()
    };
    assert_ne!(gate("a"), gate("b"));
    let answers = &record.resume.as_ref().unwrap().gate_answers;
    assert_eq!(answers.len(), 1);
    assert_eq!(answers, &journal.checkpoint().host().gate_answers);
    assert_eq!(
        answers[&gate("b")],
        factory_workflows::GateAnswer::Choice {
            id: "ship".to_owned(),
            note: None
        }
    );
    // The shortcut cannot silently answer a different gate.
    app.press_key("mod+enter").unwrap();
    app.wait_for("This review is closed. Open the current request in Inbox.")
        .unwrap();
    assert_eq!(
        db.list_held_workflow_runs().unwrap()[0]
            .1
            .resume
            .as_ref()
            .unwrap()
            .gate_answers
            .len(),
        1
    );
    app.press("Your review is needed · First").unwrap();
    app.press_key("mod+enter").unwrap();
    app.wait_for_within("Saved for resume · Run #1 · First", WAIT)
        .unwrap();
    let held = db.list_held_workflow_runs().unwrap();
    let answers = &held[0].1.resume.as_ref().unwrap().gate_answers;
    assert_eq!(answers.len(), 2);
    assert_eq!(
        answers[&gate("a")],
        factory_workflows::GateAnswer::Approve { note: None }
    );
    app.press("id:wf-held-retry-step").unwrap();
    app.wait_for_within("Completed 'Reviews' (4 steps)", WAIT)
        .unwrap();
}

#[test]
fn a_chat_starts_without_a_server_that_keeps_its_session_from_starting() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("mcp-module-chat");
    std::fs::create_dir_all(repo_dir.join(".agents")).unwrap();
    std::fs::write(
        repo_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();

    let mut app = start_with_claude(db_path);
    open_chats_for(&mut app, "mcp-module-chat", &repo_dir);
    app.type_text("id:chat-composer-input", "Look something up")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();

    // The session didn't start: a red banner names the server and offers to start without it.
    app.wait_for_within("id:chat-mcp-start-without", WAIT)
        .unwrap();
    assert!(app.screen().shows("MCP server missing — stopped"));
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("MCP server 'broken'") && t.contains("MCP load failed")),
        "{:?}",
        app.screen().texts()
    );
    assert!(!app.screen().shows("Hello without broken."));
    // The message shows in the transcript, and as the chat's title and preview.
    let shown = app.screen().count("text:Look something up").unwrap();

    // Start Without It leaves the server out and sends the message again.
    press_for(
        &mut app,
        "id:chat-mcp-start-without",
        "Hello without broken.",
    );
    assert!(
        app.screen()
            .shows("This chat starts without MCP server 'broken' from now on.")
    );
    assert!(!app.screen().matches("id:chat-mcp-start-without").unwrap());
    assert_eq!(
        app.screen().count("text:Look something up").unwrap(),
        shown,
        "the message is sent again, not written again"
    );
    assert_eq!(
        fake.state().session_servers,
        [
            vec!["broken".to_owned(), "ok".to_owned()],
            vec!["ok".to_owned()]
        ]
    );

    // Over the composer, the chat says which server it starts without, with Add Back
    // (BRUK-160), which starts it again from the next message.
    assert!(
        app.screen()
            .shows("This chat starts without MCP server 'broken'.")
    );
    press_for(
        &mut app,
        "id:chat-add-back-mcp-broken",
        "This chat starts with MCP server 'broken' again from now on.",
    );
    assert!(!app.screen().matches("id:chat-left-out-mcp").unwrap());
    app.type_text("id:chat-composer-input", "Try it again")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("id:chat-mcp-start-without", WAIT)
        .unwrap();
    assert_eq!(
        fake.state().session_servers.last(),
        Some(&vec!["broken".to_owned(), "ok".to_owned()])
    );
}

/// An issue source whose module Bruk doesn't load is read once as Issues & intake shows it: the
/// failed read, which draws the page again, doesn't have it read again and again.
#[test]
fn an_issue_source_that_cant_be_read_isnt_read_again_and_again() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("no-source");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    link_project(&mut app, "no-source", &repo_dir);
    app.press_key("mod+shift+,").unwrap();
    app.wait_for_within("id:ps-source-unavailable-github", WAIT)
        .unwrap();

    // The app comes to be idle: nothing keeps reading the page. A page read again and again
    // starts its next read before the last one ends, so the app is never idle.
    if let Err(still) = app.work_in_flight().wait_until_idle(WAIT) {
        panic!("the source's page is read again and again: {still}");
    }
    app.catch_up();
    assert!(
        app.screen()
            .matches("id:ps-source-unavailable-github")
            .unwrap()
    );
}

#[test]
fn a_chat_asks_before_reaching_a_host_the_project_doesnt_trust() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("network-chat");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let mut app = start_with_claude(db_path);

    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "network-chat").unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'network-chat'").unwrap();

    // The project asks about hosts it doesn't trust, and trusts one.
    app.press_key("mod+shift+,").unwrap();
    press_for(
        &mut app,
        "id:ps-tab-agents-limits",
        "Network & sandbox escapes",
    );
    assert!(app.screen().shows("No trusted hosts yet."));
    app.press("id:ps-network-requests-ask").unwrap();
    app.type_text("id:ps-trusted-host-input", "https://nope.example.com")
        .unwrap();
    app.press("id:ps-trusted-host-add").unwrap();
    app.wait_for("id:ps-trusted-host-input").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("isn't a host name")),
        "{:?}",
        app.screen().texts()
    );
    // The rejected entry stays for fixing; replace it.
    app.clear("id:ps-trusted-host-input").unwrap();
    app.type_text("id:ps-trusted-host-input", "registry.npmjs.org")
        .unwrap();
    press_for(
        &mut app,
        "id:ps-trusted-host-add",
        "Trusted registry.npmjs.org.",
    );

    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("Chat with an agent in network-chat").unwrap();
    app.type_text("id:chat-composer-input", "Please fetch the data")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();

    // The question shows in the turn, with only Allow Once and Deny.
    app.wait_for_within("id:chat-permission-prompt", WAIT)
        .unwrap();
    // This decision belongs to the chat itself. It has no Inbox request.
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("label:Needs attention, 1").unwrap();
    assert!(app.screen().matches("label:Running, 0").unwrap());
    app.press("id:dashboard-live >> text:Allow Claude to reach api.example.com?")
        .unwrap();
    app.wait_for("id:chat-permission-prompt").unwrap();
    assert!(app.screen().shows("Allow Claude to reach api.example.com?"));
    assert!(app.screen().shows("api.example.com"));
    assert!(app.screen().shows("Claude is waiting for your answer…"));
    assert!(!app.screen().matches("id:chat-permission-warning").unwrap());
    assert!(!app.screen().shows("Always"));
    // The chat changing around it leaves the question's buttons in place (BRUK-256).
    app.keeps_pressables("id:chat-permission-prompt", |app| {
        app.press("id:chat-context-btn").unwrap();
        app.wait_for("id:chat-context-close").unwrap();
    })
    .unwrap();
    press_for(
        &mut app,
        "id:chat-permission-allow-once",
        "Fetched it once.",
    );
    assert!(
        app.screen()
            .shows("Allowed once: Claude may reach api.example.com.")
    );
    assert!(!app.screen().matches("id:chat-permission-prompt").unwrap());
}

#[test]
fn a_server_the_agent_fails_to_start_in_a_chat_shows_on_the_mcp_view() {
    let fake = Fake::ready();
    // The agent couldn't start "docs", carries on without it, and starts "ok".
    fake.script(|turn| {
        turn.emit(AgentEvent::McpServerStatus {
            server_name: "docs".to_owned(),
            state: McpServerState::Failed,
            message: None,
        });
        turn.emit(AgentEvent::McpServerStatus {
            server_name: "ok".to_owned(),
            state: McpServerState::Ready,
            message: None,
        });
        turn.reply("Done without docs");
        turn.usage(used(1, 1));
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("mcp-chat");
    std::fs::create_dir_all(repo_dir.join(".agents")).unwrap();
    std::fs::write(
        repo_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"docs":{"command":"docs-server"},"ok":{"command":"ok-server"}}}"#,
    )
    .unwrap();

    let mut app = start_with_claude(db_path);
    open_chats_for(&mut app, "mcp-chat", &repo_dir);
    app.type_text("id:chat-composer-input", "Look something up")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Done without docs", WAIT).unwrap();

    // The MCP view shows the server's last error, and nothing for the one that started.
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("id:ps-tab-mcp-servers").unwrap();
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("id:ps-mcp-server-error").unwrap();
    assert_eq!(app.screen().count("id:ps-mcp-server-error").unwrap(), 1);
    assert!(app.screen().shows("Claude couldn't start it · just now"));
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("Failed to start or connect (Chat '")),
        "{:?}",
        app.screen().texts()
    );
}

#[test]
fn chat_context_shows_mcp_access_before_usage_and_resets_it_between_chats_and_turns() {
    use nsh_core::prelude::{Size, px};

    let fake = Fake::ready();
    fake.script(|turn| {
        if turn.text == "First chat" {
            for (name, state) in [
                ("docs", McpServerState::Ready),
                ("git", McpServerState::Ready),
                ("broken_search", McpServerState::Failed),
            ] {
                turn.emit(AgentEvent::McpServerStatus {
                    server_name: name.into(),
                    state,
                    message: None,
                });
            }
            turn.emit(AgentEvent::ToolCallStarted(
                ToolCall::new("1", "mcp__git__list", ToolKind::Other)
                    .with_raw_input(json!({"query":"private-input"}))
                    .with_status(ToolCallStatus::Completed),
            ));
            turn.hold();
            turn.usage(
                used(42, 1)
                    .with_context_used_tokens(42)
                    .with_context_window_tokens(1000),
            );
        }
        turn.reply("Finished.");
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("access");
    std::fs::create_dir_all(repo.join(".agents")).unwrap();
    let config = repo.join(".agents/mcp_config.json");
    std::fs::write(&config, r#"{"mcpServers":{
        "api":{"command":"api-server"},"broken_search":{"command":"search-server"},
        "docs":{"command":"docs-server"},"git":{"command":"git-server","env":{"TOKEN":"private-token"}}
    }}"#).unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    open_chats_for(&mut app, "access", &repo);
    app.press("id:chat-context-btn").unwrap();
    let new_chat = "Send a message to see which MCP servers the agent gets.";
    app.wait_for(new_chat).unwrap();
    assert!(fake.state().sessions.is_empty());
    assert!(!app.screen().matches("id:chat-mcp-scope").unwrap());
    app.set_viewport(Size::new(px(960.), px(700.))).unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_inside("id:chat-context-panel", "id:chat-drop-zone");
    assert!(
        layout.edges("id:chat-composer-input").bottom <= layout.edges("id:chat-context-panel").top
    );
    app.set_viewport(Size::new(px(1440.), px(920.))).unwrap();

    app.type_text("id:chat-composer-input", "First chat")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("id:chat-mcp-server-git >> text:Tool succeeded", WAIT)
        .unwrap();
    for selector in [
        "MCP servers · 2 confirmed",
        "This turn",
        "id:chat-mcp-server-docs >> text:Reported ready",
        "id:chat-mcp-server-api >> text:Unconfirmed",
        "id:chat-mcp-server-broken_search >> text:Failed to start",
    ] {
        assert!(app.screen().matches(selector).unwrap(), "{selector}");
    }
    assert!(!app.screen().matches("id:chat-tokens-table").unwrap());
    assert!(!app.screen().texts().iter().any(|t| t.contains("private-")));
    let layout = Layout::of(app.screen());
    layout.assert_one_line("id:chat-mcp-count");
    assert!(
        layout.edges("id:chat-context-status").bottom <= layout.edges("id:chat-mcp-servers").top
    );
    assert!(
        layout.edges("id:chat-mcp-server-git").bottom <= layout.edges("id:chat-mcp-server-api").top
    );
    fake.state().release_turn = true;
    app.wait_for_within("Last turn", WAIT).unwrap();
    app.wait_for("id:chat-tokens-table").unwrap();
    let layout = Layout::of(app.screen());
    assert!(
        layout.edges("id:chat-context-table").bottom <= layout.edges("id:chat-tokens-table").top
    );
    assert!(layout.edges("id:chat-tokens-table").bottom <= layout.edges("id:chat-mcp-servers").top);
    assert!(app.screen().shows("MCP servers · 2 confirmed"));

    app.press("id:chat-new-btn").unwrap();
    app.wait_for(new_chat).unwrap();
    assert!(!app.screen().shows("Tool succeeded"));
    app.type_text("id:chat-composer-input", "Silent chat")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Last turn", WAIT).unwrap();
    assert!(app.screen().shows("MCP servers · 0 confirmed"));
    assert!(
        app.screen()
            .matches("id:chat-mcp-server-git >> text:Unconfirmed")
            .unwrap()
    );
    app.press("role:tab[First chat]").unwrap();
    app.wait_for("MCP servers · 2 confirmed").unwrap();
    assert_eq!(fake.state().prompts.len(), 2);

    std::fs::remove_file(config).unwrap();
    app.type_text("id:chat-composer-input", "Next turn")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("No MCP servers were offered to the agent.", WAIT)
        .unwrap();
    assert!(!app.screen().matches("id:chat-mcp-server-git").unwrap());
}

#[test]
fn chat_sessions_stream_replies_resume_the_agent_session_and_persist() {
    let fake = Fake::ready();
    fake.script(|turn| {
        if turn.text.contains("Show me the tests") {
            // A later turn reports how full the window is while the reply runs.
            turn.usage(
                UsageReport::new(UsageScope::Turn)
                    .with_input_tokens(12)
                    .with_cache_read_tokens(6488)
                    .with_context_used_tokens(6500)
                    .with_context_window_tokens(200_000),
            );
            turn.hold();
        }
        turn.emit(AgentEvent::thought(
            "Auth lives in src/auth.rs, check it first.",
        ));
        turn.emit(AgentEvent::ThoughtBoundary);
        turn.emit(AgentEvent::ToolCallStarted(
            ToolCall::new("toolu_1", "src/auth.rs", ToolKind::Read)
                .with_status(ToolCallStatus::InProgress)
                .with_raw_input(json!({"file_path": "src/auth.rs"})),
        ));
        turn.emit(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("toolu_1")
                .with_status(ToolCallStatus::Completed)
                .with_output_text("fn login()\n    check_password()"),
        ));
        turn.reply(&format!("Reply to: {}", turn.text));
        turn.usage(
            used(1200, 34)
                .with_cost_micros(20_000)
                .with_context_used_tokens(4234)
                .with_context_window_tokens(200_000)
                .with_model("claude-test"),
        );
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("chat-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    {
        let mut app = start_with_claude(db_path.clone());

        // Chats sit beside the project's workflows with a fresh composer.
        open_chats_for(&mut app, "chat-repo", &repo_dir);
        assert!(app.screen().shows("chat-repo · Chats"));
        assert!(
            app.screen()
                .shows("No chats yet. Ask an agent about this project, or have it make a change.")
        );
        assert!(!app.screen().enabled("id:chat-send-btn").unwrap());

        // The first message starts the chat, names it, and streams the reply with its tool calls.
        app.type_text("id:chat-composer-input", "Where is auth handled")
            .unwrap();
        app.press("id:chat-send-btn").unwrap();
        app.wait_for_within("Reply to: Where is auth handled", WAIT)
            .unwrap();
        assert!(app.screen().shows("src/auth.rs"));
        // Tool calls and thinking start folded; opening one shows all it took and gave back.
        assert!(app.screen().shows("Thinking"));
        assert!(!app.screen().shows("fn login()"));
        assert!(!app.screen().matches("id:chat-tool-2-details").unwrap());
        let tool = "id:chat-tool-2";
        app.tab_to(tool);
        assert_eq!(
            app.screen().accessibility_state(tool).unwrap().expanded,
            Some(false)
        );
        app.press_key("space").unwrap();
        app.wait_for("id:chat-tool-2-details").unwrap();
        assert_eq!(
            app.screen().accessibility_state(tool).unwrap().expanded,
            Some(true)
        );
        assert!(app.screen().shows("file_path: src/auth.rs"));
        assert!(app.screen().shows("fn login()\n    check_password()"));
        app.press_key("enter").unwrap();
        assert!(!app.screen().matches("id:chat-tool-2-details").unwrap());
        let thinking = "id:chat-reasoning-1";
        app.press(thinking).unwrap();
        assert_eq!(
            app.screen().accessibility_state(thinking).unwrap().expanded,
            Some(true)
        );
        app.wait_for("Auth lives in src/auth.rs, check it first.")
            .unwrap();
        app.wait_for("Claude · 1 message · 1K tokens · $0.02")
            .unwrap();
        assert!(
            app.screen()
                .matches("role:tab[Where is auth handled]")
                .unwrap()
        );
        app.wait_for("id:chat-send-btn").unwrap();
        assert!(
            app.screen().shows(
                "Return to send · Shift+Return for a new line · Drop or paste files to attach · Works in the project checkout"
            )
        );

        // The agent's usage report says how full the window is; the panel shows it.
        app.wait_for("4.2K / 200K").unwrap();
        // The headless screen exposes accessibilityValue.text. Check the
        // numeric range received by the native progress bar in the mount.
        let progress = Arc::new(Mutex::new(None));
        let observed = progress.clone();
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let nsh_core::MountItem::ViewProps { props, .. } = item
                    && props.test_id.as_deref() == Some("chat-context-progress")
                {
                    *observed.lock().unwrap() = props.accessibility.value.clone();
                }
            }
        });
        app.press("id:chat-context-btn").unwrap();
        app.wait_for("4.2K of 200K tokens").unwrap();
        let meter = progress.lock().unwrap().clone().unwrap();
        assert_eq!((meter.min, meter.max), (Some(0.), Some(100.)));
        assert!((meter.now.unwrap() - 2.117).abs() < 0.001);
        assert!(
            app.screen()
                .matches("role:table[Context window breakdown]")
                .unwrap()
        );
        assert!(
            app.screen()
                .matches("id:chat-context-table >> role:columnheader[Portion]")
                .unwrap()
        );
        assert!(
            app.screen()
                .matches("id:chat-context-table >> role:cell[Messages]")
                .unwrap()
        );
        assert!(
            app.screen()
                .matches("role:progressbar[Context window, 4.2K of 200K tokens]")
                .unwrap()
        );
        assert!(
            app.screen()
                .matches("id:chat-context-table-row-messages")
                .unwrap()
        );
        for shown in [
            "Context window",
            "Portion",
            "Tokens",
            "Share",
            "2% full · claude-test",
            "Messages",
            "Free space",
            "Claude reports how full the window is, not what fills it.",
            // What the chat used, by kind.
            "Tokens used in this chat",
            "Input",
            "Output",
            "Cache reads",
            "Cache writes",
            "1,200",
            "1,234",
        ] {
            assert!(
                app.screen()
                    .texts()
                    .iter()
                    .any(|t| *t == shown || t.starts_with(&format!("{shown} "))),
                "missing {shown}: {:?}",
                app.screen().texts()
            );
        }
        assert!(app.screen().matches("id:chat-tokens-table").unwrap());
        assert!(!app.screen().shows("Live"));
        assert!(!app.screen().shows("Measure again"));

        // Return sends the next message, which reopens the same agent session.
        app.type_text("id:chat-composer-input", "Show me the tests")
            .unwrap();
        app.submit("id:chat-composer-input").unwrap();
        // The window's count and the chat's tokens follow the running reply, then settle
        // after it.
        app.wait_for_within("6.5K / 200K", WAIT).unwrap();
        app.wait_for("7,734").unwrap();
        assert!(app.screen().matches("id:chat-tokens-live").unwrap());
        assert!(app.screen().shows("6,488"));
        assert!(fake.state().turn_held);
        fake.state().release_turn = true;
        app.wait_for_within("Reply to: Show me the tests", WAIT)
            .unwrap();
        app.wait_for("4.2K / 200K").unwrap();
        app.wait_for("2,468").unwrap();
        app.press("id:chat-context-close").unwrap();
        assert!(!app.screen().shows("4.2K of 200K tokens"));
        app.wait_for("Claude · 2 messages · 2K tokens · $0.04")
            .unwrap();
        assert!(app.screen().shows("Reply to: Where is auth handled"));

        // The Dashboard counts what the chat used.
        app.press("id:sidebar-dashboard-btn").unwrap();
        app.wait_for("Highest token runs & chats").unwrap();
        app.wait_for("chat-repo · Chat · Claude").unwrap();
        assert!(app.screen().shows("$0.04 · 2 replies"));
        app.press("id:sidebar-chats-1").unwrap();
        app.wait_for("Reply to: Show me the tests").unwrap();

        assert_eq!(
            app.screen()
                .span_style("id:chat-drop-zone >> text:Reply to: Show me the tests")
                .unwrap()
                .font_size
                .0,
            13.0
        );

        // A new chat leaves the first one in the list.
        app.press("id:chat-new-btn").unwrap();
        app.wait_for("Chat with an agent in chat-repo").unwrap();
        assert!(
            app.screen()
                .matches("role:tab[Where is auth handled]")
                .unwrap()
        );
    }

    // The second turn reopened the session the first one started.
    assert_eq!(
        fake.prompt_texts(),
        ["Where is auth handled", "Show me the tests"]
    );
    let sessions = fake.state().sessions.clone();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    assert_eq!(sessions[0].resumed, None);
    assert_eq!(
        sessions[1].resumed.as_deref(),
        Some(sessions[0].id.as_str())
    );

    factory_store::flush_chat_saves();
    let db = ProjectDatabase::open(&db_path).unwrap();
    let chats = db.list_chat_sessions().unwrap();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].title, "Where is auth handled");
    assert_eq!(
        chats[0].provider_session_id.as_deref(),
        Some(sessions[0].id.as_str())
    );
    assert!(chats[0].provider_session_via_module);
    assert_eq!(chats[0].status, factory_core::ChatSessionStatus::Idle);
    assert_eq!(
        chats[0]
            .context
            .as_ref()
            .map(|c| (c.used_tokens, c.window_tokens)),
        Some((4_234, 200_000))
    );
    let usage = db.list_chat_usage().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(
        (usage[0].tokens, usage[0].cost_micros, usage[0].turns),
        (2_468, 40_000, 2)
    );
    drop(db);

    // Chats survive a restart and can be deleted.
    let mut reopened = start_with_claude(db_path.clone());
    reopened.press("id:sidebar-chats-1").unwrap();
    reopened
        .wait_for("role:tab[Where is auth handled]")
        .unwrap();
    reopened.press("role:tab[Where is auth handled]").unwrap();
    reopened.wait_for("Reply to: Show me the tests").unwrap();
    reopened.open_alert("id:chat-delete-btn");
    reopened.choose_alert("Delete");
    reopened
        .wait_for("Deleted chat 'Where is auth handled'")
        .unwrap();
    assert!(reopened.screen().shows("Chat with an agent in chat-repo"));
    factory_store::flush_chat_saves();
    let db = ProjectDatabase::open(&db_path).unwrap();
    assert!(db.list_chat_sessions().unwrap().is_empty());

    // What a deleted chat used still counts.
    reopened.press("id:sidebar-dashboard-btn").unwrap();
    reopened.wait_for("$0.04 · 2 replies · deleted").unwrap();
    assert!(db.list_chat_usage().unwrap()[0].deleted);
}

/// Pressing Send in an open chat leaves the message box focused, ready for the next message, though
/// a press outside a field ends its editing.
#[test]
fn pressing_send_in_an_open_chat_leaves_the_message_box_focused() {
    let fake = Fake::ready();
    fake.script(|turn| {
        turn.reply(&format!("Reply to: {}", turn.text));
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("focus-chat");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    open_chats_for(&mut app, "focus-chat", &repo_dir);
    send_and_wait(&mut app, &fake, "Where is auth handled", 1);
    send_and_wait(&mut app, &fake, "And the tests?", 2);

    app.press_key("a").unwrap();
    assert_eq!(
        app.screen().input_text("id:chat-composer-input").unwrap(),
        Some("a")
    );
}

#[test]
fn a_chat_the_claude_cli_started_starts_a_new_conversation() {
    let fake = Fake::ready();
    fake.script(|turn| {
        turn.reply(&format!("Reply to: {}", turn.text));
        turn.usage(used(10, 2));
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("cli-chat");
    std::fs::create_dir_all(&repo_dir).unwrap();

    {
        let mut app = start_with_claude(db_path.clone());
        open_chats_for(&mut app, "cli-chat", &repo_dir);
        app.type_text("id:chat-composer-input", "Where is auth handled")
            .unwrap();
        app.press("id:chat-send-btn").unwrap();
        app.wait_for_within("Reply to: Where is auth handled", WAIT)
            .unwrap();
        // The turn's end lands after its reply, and the chat is saved as done with it only then;
        // Send is back once it has.
        app.wait_for_within("id:chat-send-btn", WAIT).unwrap();
    }

    // Saved as a chat the Claude CLI ran, before Bruk ran agents through their modules.
    factory_store::flush_chat_saves();
    let db = ProjectDatabase::open(&db_path).unwrap();
    let mut chat = db.list_chat_sessions().unwrap().remove(0);
    chat.provider_session_id = Some("cli-session".to_owned());
    chat.provider_session_via_module = false;
    db.save_chat_session(&chat).unwrap();
    drop(db);

    let mut app = start_with_claude(db_path.clone());
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("role:tab[Where is auth handled]").unwrap();
    app.press("role:tab[Where is auth handled]").unwrap();
    app.wait_for("Reply to: Where is auth handled").unwrap();
    app.type_text("id:chat-composer-input", "And the tests?")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Reply to: And the tests?", WAIT)
        .unwrap();
    assert!(app.screen().shows(
        "This message starts a new Claude conversation: the earlier one ran through the Claude CLI, which Claude's agent module can't reopen."
    ));

    // The module wasn't asked to reopen the CLI's session; the chat keeps the new one.
    let sessions = fake.state().sessions.clone();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    assert_eq!(sessions[1].resumed, None);
    factory_store::flush_chat_saves();
    let chat = ProjectDatabase::open(&db_path)
        .unwrap()
        .list_chat_sessions()
        .unwrap()
        .remove(0);
    assert_eq!(
        chat.provider_session_id.as_deref(),
        Some(sessions[1].id.as_str())
    );
    assert!(chat.provider_session_via_module);
}

#[test]
fn chat_attachments_drop_paste_and_send_images_to_the_agent() {
    let fake = Fake::ready();
    fake.script(|turn| {
        turn.reply("I see a red square.");
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("attach-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let drops = temp.path().join("drops");
    std::fs::create_dir_all(&drops).unwrap();
    let screenshot = drops.join("red square.png");
    std::fs::write(&screenshot, [0x89, b'P', b'N', b'G']).unwrap();
    let notes = drops.join("notes.txt");
    std::fs::write(&notes, "hello").unwrap();

    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "attach-repo", &repo_dir);

    // Files dropped on the chat wait in the composer; Send works with no text.
    app.drop_files(
        "id:chat-drop-zone",
        vec![
            "file://".to_owned() + &screenshot.display().to_string().replace(' ', "%20"),
            format!("file://{}", notes.display()),
            format!("file://{}", drops.display()),
        ],
    )
    .unwrap();
    app.wait_for("id:chat-pending-attachments").unwrap();
    assert_eq!(app.screen().count("id:chat-pending-attachment").unwrap(), 2);
    assert!(app.screen().shows("notes.txt"));
    assert!(app.screen().shows("Text · 5 B"));
    assert!(app.screen().shows("Couldn't attach: drops is a folder."));
    assert!(app.screen().enabled("id:chat-send-btn").unwrap());

    // A pasted screenshot attaches too; a file can be taken off again.
    let mut paste = nsh_core::PasteEvent::new("");
    paste
        .files
        .push(nsh_core::PastedFile::image(vec![0x89, b'P', b'N', b'G']));
    app.paste("id:chat-composer-input", &paste).unwrap();
    app.wait_until("the pasted image", Duration::from_secs(5), |screen| {
        screen.count("id:chat-pending-attachment").unwrap() == 3
    })
    .unwrap();
    app.press("role:button[Remove notes.txt]").unwrap();
    assert_eq!(app.screen().count("id:chat-pending-attachment").unwrap(), 2);

    app.type_text("id:chat-composer-input", "What is in these?")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("I see a red square.", WAIT).unwrap();
    assert!(!app.screen().matches("id:chat-pending-attachments").unwrap());
    assert_eq!(app.screen().count("id:chat-sent-attachment").unwrap(), 2);

    // The agent gets the text, listing each file by path, then both images inline.
    let prompts = fake.state().prompts.clone();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    let content = &prompts[0];
    assert_eq!(content.len(), 3, "the text, then both images: {content:?}");
    let text = text_of(content);
    assert!(text.starts_with("What is in these?"), "{text}");
    assert!(text.contains("red square.png"), "{text}");
    assert!(!text.contains("notes.txt"), "{text}");
    let images: Vec<PathBuf> = content[1..]
        .iter()
        .map(|part| match part {
            PromptContent::Image { path, mime_type } => {
                assert_eq!(mime_type, "image/png");
                path.clone()
            }
            other => panic!("not an image: {other:?}"),
        })
        .collect();
    assert!(
        images[0].ends_with("attachments/red square.png"),
        "{images:?}"
    );
    assert!(images[1].ends_with("attachments/image.png"), "{images:?}");
    // The chat's attachments folder is readable to the agent, outside its working directory.
    let session = fake.state().sessions[0].clone();
    assert!(
        session
            .additional_dirs
            .iter()
            .any(|dir| dir.ends_with("attachments")),
        "{session:?}"
    );

    // The transcript keeps the chat's own copies, which outlive the originals.
    factory_store::flush_chat_saves();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let chats = db.list_chat_sessions().unwrap();
    let Some(factory_core::ChatEntry::User { attachments, .. }) = chats[0].entries.first() else {
        panic!("no user message: {:?}", chats[0].entries);
    };
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0].name, "red square.png");
    assert_eq!(attachments[1].name, "image.png");
    std::fs::remove_file(&screenshot).unwrap();
    assert!(attachments.iter().all(|a| a.path.is_file()));
    assert!(attachments[0].path.ends_with("attachments/red square.png"));
    assert_eq!(images[0], attachments[0].path);
}

#[test]
fn worktree_chats_work_on_their_own_branch_and_leave_the_checkout_alone() {
    let fake = Fake::ready();
    // The agent "edits" a file wherever it works.
    fake.script(|turn| {
        std::fs::write(turn.working_dir.join("agent-notes.txt"), "edited\n").unwrap();
        turn.reply("Wrote agent-notes.txt");
        turn.usage(used(10, 2));
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("wt-repo");
    init_repo(&repo_dir);

    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "wt-repo", &repo_dir);
    app.press("id:chat-new-workspace").unwrap();
    app.press("role:option[New worktree]").unwrap();
    app.wait_for("The agent gets a new branch from HEAD in a folder of its own, so your checkout stays as it is.")
        .unwrap();
    assert!(
        app.screen()
            .shows("Return to send · Shift+Return for a new line · Drop or paste files to attach · Works in a new worktree")
    );

    app.type_text("id:chat-composer-input", "Add release notes")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Wrote agent-notes.txt", WAIT).unwrap();
    app.wait_for(
        "Return to send · Shift+Return for a new line · Drop or paste files to attach · Works in worktree agent/chat-add-release-notes",
    )
    .unwrap();
    assert!(
        app.screen()
            .matches("role:button[Show worktree agent/chat-add-release-notes in Finder]")
            .unwrap()
    );

    // The edit landed in the chat's worktree, not in the checkout.
    factory_store::flush_chat_saves();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let chat = db.list_chat_sessions().unwrap().remove(0);
    drop(db);
    let worktree = chat.worktree.clone().unwrap();
    assert_eq!(worktree.branch, "agent/chat-add-release-notes");
    assert!(
        worktree
            .path
            .ends_with(format!("chats/{}/worktree", chat.id))
    );
    assert_eq!(
        std::fs::read_to_string(worktree.path.join("agent-notes.txt")).unwrap(),
        "edited\n"
    );
    assert!(!repo_dir.join("agent-notes.txt").exists());
    let sessions = fake.state().sessions.clone();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(
        std::fs::canonicalize(&sessions[0].working_dir).unwrap(),
        std::fs::canonicalize(&worktree.path).unwrap()
    );

    // Deleting the chat removes its worktree; the branch stays.
    let alert = app.open_alert("id:chat-delete-btn");
    assert_eq!(
        alert.title.as_deref(),
        Some("Delete the chat and its worktree?")
    );
    assert_eq!(
        alert.message.as_deref(),
        Some("Add release notes\nUncommitted changes in its worktree are lost.")
    );
    app.choose_alert("Delete");
    app.wait_for("Deleted chat 'Add release notes' and its worktree. Branch agent/chat-add-release-notes is kept.")
        .unwrap();
    wait_until(&mut app, "removing the worktree", || {
        !worktree.path.exists()
    });
    assert!(
        git(
            &repo_dir,
            &["branch", "--list", "agent/chat-add-release-notes"]
        )
        .contains("agent/chat-add-release-notes")
    );
}

#[test]
fn deleting_a_chat_mid_reply_keeps_its_worktree_until_the_turn_ends_and_counts_what_it_used() {
    let fake = Fake::ready();
    // Whether the chat's worktree was still there when the agent went on after Stop.
    let worktree_left = Arc::new(Mutex::new(None::<bool>));
    let seen = Arc::clone(&worktree_left);
    fake.script(move |turn| {
        turn.reply("Working on it");
        turn.usage(used(10, 2));
        turn.hold();
        // An agent that takes a moment to stop still works in its worktree meanwhile.
        let wrote = std::fs::write(turn.working_dir.join("late.txt"), "late\n").is_ok();
        *lock(&seen) = Some(wrote);
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("wt-delete");
    init_repo(&repo_dir);

    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "wt-delete", &repo_dir);
    app.press("id:chat-new-workspace").unwrap();
    app.press("role:option[New worktree]").unwrap();
    app.type_text("id:chat-composer-input", "Add release notes")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Working on it", WAIT).unwrap();
    wait_until(&mut app, "the reply to hold", || fake.state().turn_held);
    factory_store::flush_chat_saves();
    let db = ProjectDatabase::open(&db_path).unwrap();
    let chat = db.list_chat_sessions().unwrap().remove(0);
    let worktree = chat.worktree.clone().unwrap().path;
    let chat_dir = worktree.parent().unwrap().to_path_buf();
    assert!(worktree.is_dir());

    app.press_key("mod+shift+d").unwrap();
    app.wait_for("label:Running, 1").unwrap();
    app.press(&format!("id:dashboard-live-chat-{}", chat.id))
        .unwrap();
    app.wait_for("Working on it").unwrap();

    // Deleting the chat stops the reply; its worktree stays until the turn has ended.
    app.open_alert("id:chat-delete-btn");
    app.choose_alert("Delete");
    app.wait_for("Deleted chat 'Add release notes' and its worktree. Branch agent/chat-add-release-notes is kept.")
        .unwrap();
    factory_store::flush_chat_saves();
    assert!(db.list_chat_sessions().unwrap().is_empty());
    // Its removal waits for the turn, which the fake holds, so it is looked at now rather than once
    // the app is idle: that removal keeps it busy. The agent finding it still there once let go
    // says it stayed.
    app.catch_up();
    assert!(worktree.is_dir());
    fake.state().release_turn = true;
    wait_until(&mut app, "removing the chat's folder", || {
        !chat_dir.exists()
    });
    assert_eq!(*lock(&worktree_left), Some(true));
    let listed = git(&repo_dir, &["worktree", "list"]);
    assert_eq!(listed.lines().count(), 1, "{listed}");

    // What the reply used still counts, under the deleted chat. The turn's last events, which say
    // what it used, reach the store a moment after the turn ends, so its folder can go first.
    wait_until(&mut app, "the reply's usage to be recorded", || {
        !db.list_chat_usage().unwrap().is_empty()
    });
    let usage = db.list_chat_usage().unwrap();
    assert_eq!(usage.len(), 1, "{usage:?}");
    assert_eq!((usage[0].tokens, usage[0].turns), (12, 1));
    assert!(usage[0].deleted);
    factory_store::flush_chat_saves();
    assert!(db.list_chat_sessions().unwrap().is_empty());
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("No current work for this selection.").unwrap();
    app.wait_for("id:dashboard-deleted-chat-1 >> text:12")
        .unwrap();
}

#[test]
fn chat_list_prunes_merged_chat_worktrees_and_archives_their_chats() {
    let fake = Fake::ready();
    // The agent commits a file named after its chat wherever it works.
    fake.script(|turn| {
        let chat_dir = turn.working_dir.parent().unwrap();
        let name = format!("{}.txt", chat_dir.file_name().unwrap().to_string_lossy());
        std::fs::write(turn.working_dir.join(&name), "work\n").unwrap();
        turn.git(&["add", &name]);
        turn.git(&["commit", "-q", "-m", &format!("Add {name}")]);
        turn.reply("Committed the work");
        turn.usage(used(10, 2));
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("prune-repo");
    init_repo(&repo_dir);
    let origin = temp.path().join("origin.git");
    add_origin(&repo_dir, &origin);
    let on_origin = |branch: &str| {
        Command::new("git")
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .current_dir(&origin)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };

    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "prune-repo", &repo_dir);
    for message in ["Add release notes", "Draft the roadmap"] {
        app.press("id:chat-new-btn").unwrap();
        app.wait_for("Chat with an agent in prune-repo").unwrap();
        app.press("id:chat-new-workspace").unwrap();
        app.press("role:option[New worktree]").unwrap();
        app.type_text("id:chat-composer-input", message).unwrap();
        app.press("id:chat-send-btn").unwrap();
        // The fake reports tokens and no cost, so the chat counts them and says it has no cost.
        app.wait_for_within("Claude · 1 message · 12 tokens · no cost reported", WAIT)
            .unwrap();
        assert!(app.screen().shows("Committed the work"));
    }

    factory_store::flush_chat_saves();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let chats = db.list_chat_sessions().unwrap();
    drop(db);
    let chat_named = |title: &str| chats.iter().find(|c| c.title == title).unwrap().clone();
    let merged = chat_named("Add release notes");
    let open = chat_named("Draft the roadmap");
    let merged_worktree = merged.worktree.clone().unwrap();
    let open_worktree = open.worktree.clone().unwrap();
    assert!(merged_worktree.path.is_dir() && open_worktree.path.is_dir());

    // Only the release notes branch, pushed for review, merges.
    git(
        &repo_dir,
        &["push", "-u", "origin", &merged_worktree.branch],
    );
    git(
        &repo_dir,
        &[
            "merge",
            "--no-ff",
            "-m",
            "Merge release notes",
            &merged_worktree.branch,
        ],
    );

    app.press("id:chat-prune-worktrees").unwrap();
    app.wait_for_within(
        "Pruned 1 merged worktree and archived its chat: 'Add release notes'. Deleted 1 local branch and 1 remote branch. 1 branch not merged yet.",
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(!merged_worktree.path.exists());
    assert!(open_worktree.path.is_dir());
    // The merged branch is gone here and on origin; the other one stays.
    assert_eq!(
        git(&repo_dir, &["branch", "--list", &merged_worktree.branch]),
        ""
    );
    assert!(!on_origin(&merged_worktree.branch));
    assert!(on_origin("main"));
    assert!(!git(&repo_dir, &["branch", "--list", &open_worktree.branch]).is_empty());

    // The archived chat moves out of the list, keeps its transcript, and takes no messages.
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("Archived · 1").unwrap();
    assert!(app.screen().matches("role:tab[Draft the roadmap]").unwrap());
    assert!(!app.screen().matches("role:tab[Add release notes]").unwrap());
    let archived = "id:chat-archived-toggle";
    app.tab_to(archived);
    assert_eq!(
        app.screen().accessibility_state(archived).unwrap().expanded,
        Some(false)
    );
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen().accessibility_state(archived).unwrap().expanded,
        Some(true)
    );
    app.press("role:tab[Add release notes]").unwrap();
    app.wait_for("id:chat-archived-banner").unwrap();
    assert!(app.screen().shows("Committed the work"));
    assert!(!app.screen().matches("id:chat-composer-input").unwrap());
    // The banner says the branch merged and was cleaned up, as only a pruned record lets it.
    let cleaned_up = format!(
        "branch {} merged, so its worktree and branch were cleaned up.",
        merged_worktree.branch
    );
    assert!(
        app.screen().texts().iter().any(|t| t.contains(&cleaned_up)),
        "{:?}",
        app.screen().texts()
    );

    factory_store::flush_chat_saves();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let saved = db
        .list_chat_sessions()
        .unwrap()
        .into_iter()
        .find(|c| c.id == merged.id)
        .unwrap();
    drop(db);
    assert!(saved.archived_at.is_some());
    // Its worktree record is kept, marked pruned.
    let record = saved.worktree.expect("the pruned worktree record is kept");
    assert_eq!(record.branch, merged_worktree.branch);
    assert!(record.pruned);

    // Unarchiving brings the composer back.
    app.press("id:chat-unarchive-btn").unwrap();
    app.wait_for("Unarchived chat 'Add release notes'").unwrap();
    app.wait_for("id:chat-composer-input").unwrap();
    assert!(!app.screen().shows("Archived · 1"));

    // Archiving by hand keeps the worktree, until its branch merges and is pruned.
    app.press("role:tab[Draft the roadmap]").unwrap();
    app.wait_for("id:chat-archive-btn").unwrap();
    app.press("id:chat-archive-btn").unwrap();
    app.wait_for("Archived chat 'Draft the roadmap'").unwrap();
    app.wait_for("id:chat-archived-banner").unwrap();
    assert!(app.screen().shows("Archived · 1"));
    assert!(!app.screen().matches("id:chat-archive-btn").unwrap());
    assert!(open_worktree.path.is_dir());

    git(
        &repo_dir,
        &[
            "merge",
            "--no-ff",
            "-m",
            "Merge roadmap",
            &open_worktree.branch,
        ],
    );
    app.press("id:chat-prune-worktrees").unwrap();
    app.wait_for(
        "Pruned 1 merged worktree and archived its chat: 'Draft the roadmap'. Deleted 1 local branch.",
    )
    .unwrap();
    assert!(!open_worktree.path.exists());
    assert_eq!(
        git(&repo_dir, &["branch", "--list", &open_worktree.branch]),
        ""
    );
}

/// A merged chat branch whose worktree has since had another branch checked out isn't pruned:
/// the folder and both branches stay, and the status message says what was left alone and why.
#[test]
fn pruning_leaves_a_chat_worktree_on_another_branch_alone_and_says_why() {
    let fake = Fake::ready();
    fake.script(|turn| {
        std::fs::write(turn.working_dir.join("notes.txt"), "work\n").unwrap();
        turn.git(&["add", "notes.txt"]);
        turn.git(&["commit", "-q", "-m", "Add notes"]);
        turn.reply("Committed the work");
        turn.usage(used(10, 2));
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("prune-repo");
    init_repo(&repo_dir);

    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "prune-repo", &repo_dir);
    app.press("id:chat-new-workspace").unwrap();
    app.press("role:option[New worktree]").unwrap();
    app.type_text("id:chat-composer-input", "Add release notes")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Committed the work", WAIT).unwrap();

    factory_store::flush_chat_saves();
    let db = ProjectDatabase::open(&db_path).unwrap();
    let chat = db.list_chat_sessions().unwrap().remove(0);
    drop(db);
    let worktree = chat.worktree.clone().unwrap();

    // The branch merges, but its worktree has moved on to another branch since.
    git(
        &repo_dir,
        &[
            "merge",
            "--no-ff",
            "-m",
            "Merge release notes",
            &worktree.branch,
        ],
    );
    git(&worktree.path, &["switch", "-q", "-c", "agent/elsewhere"]);

    app.press("id:chat-prune-worktrees").unwrap();
    app.wait_for_within(
        &format!(
            "No merged chat worktrees to prune in prune-repo. Left 'Add release notes' and its \
             branch alone: its worktree has agent/elsewhere checked out, not {}.",
            worktree.branch
        ),
        WAIT,
    )
    .unwrap();
    assert!(worktree.path.is_dir());
    assert!(!git(&repo_dir, &["branch", "--list", &worktree.branch]).is_empty());
    assert!(!git(&repo_dir, &["branch", "--list", "agent/elsewhere"]).is_empty());
    factory_store::flush_chat_saves();
    let db = ProjectDatabase::open(&db_path).unwrap();
    let saved = db.list_chat_sessions().unwrap().remove(0);
    assert!(saved.archived_at.is_none());
    assert!(!saved.worktree.unwrap().pruned);
}

/// Waits until the chat's Changes drawer has finished reading git status (its Refresh button is
/// disabled while it reads). Each read redraws the drawer when it starts and when it ends, and
/// a press that lands on a view as it's redrawn is lost.
#[cfg(unix)]
fn wait_for_chat_git_status(app: &mut App) {
    app.wait_until(
        "the chat's git status to load",
        Duration::from_secs(5),
        |screen| screen.enabled("id:chat-changes-refresh").unwrap_or(false),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn chat_changes_drawer_inspects_applies_and_commits_without_pr_controls() {
    let fake = Fake::ready();
    fake.script(|turn| {
        if turn.text.contains("create a git commit") {
            turn.git(&["add", "-A"]);
            turn.git(&["commit", "-q", "-m", "Add hello module"]);
            turn.reply("Committed the changes as Add hello module.");
            turn.usage(used(8, 3));
        } else {
            std::fs::write(
                turn.working_dir.join("README.md"),
                "demo\nupdated by agent\n",
            )
            .unwrap();
            std::fs::write(
                turn.working_dir.join("hello.rs"),
                "pub fn hello() -> &str { \"hi\" }\n",
            )
            .unwrap();
            turn.reply("Updated README.md and created hello.rs");
            turn.usage(used(12, 4));
        }
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("changes-repo");
    init_repo(&repo_dir);
    add_agents(&db_path, &[AgentProviderId::from_static("claude")]);
    let mut app = start_with_db(db_path);
    open_chats_for(&mut app, "changes-repo", &repo_dir);

    // Start a worktree chat and let the agent edit README.md + create hello.rs.
    app.press("id:chat-new-workspace").unwrap();
    app.press("role:option[New worktree]").unwrap();
    app.type_text("id:chat-composer-input", "Add hello module")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("Updated README.md and created hello.rs", WAIT)
        .unwrap();

    // Header Changes button updates automatically with file count & diff stats.
    app.wait_for("2 files").unwrap();
    app.press("id:chat-changes-btn").unwrap();
    app.wait_for("id:chat-changes-panel").unwrap();
    wait_for_chat_git_status(&mut app);
    app.wait_for("Uncommitted changes · 2 files").unwrap();
    assert!(app.screen().shows("README.md"));
    assert!(app.screen().shows("hello.rs"));
    assert!(app.screen().shows("New"));
    assert!(app.screen().shows("updated by agent"));
    let readme = "role:button[Toggle diff for README.md]";
    app.tab_to(readme);
    assert_eq!(
        app.screen().accessibility_state(readme).unwrap().expanded,
        Some(true)
    );
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen().accessibility_state(readme).unwrap().expanded,
        Some(false)
    );
    assert!(!app.screen().shows("updated by agent"));
    let trigger = app.screen().id(readme).unwrap();
    app.press("id:chat-changes-refresh").unwrap();
    wait_for_chat_git_status(&mut app);
    assert_eq!(app.screen().id(readme).unwrap(), trigger);
    assert_eq!(
        app.screen().accessibility_state(readme).unwrap().expanded,
        Some(false)
    );
    app.tab_to(readme);
    app.press_key("enter").unwrap();
    app.wait_for("updated by agent").unwrap();

    // Collapse all and Expand all toggle every file card in the diff view.
    assert!(app.screen().shows("Collapse all"));
    app.tab_to("id:chat-diff-toggle-all");
    app.press_key("space").unwrap();
    app.wait_for("Expand all").unwrap();
    assert!(!app.screen().shows("updated by agent"));
    assert_eq!(
        app.screen().accessibility_state(readme).unwrap().expanded,
        Some(false)
    );
    app.press_key("space").unwrap();
    app.wait_for("Collapse all").unwrap();
    app.wait_for("updated by agent").unwrap();

    // Apply uncommitted worktree changes to the main project checkout.
    app.press("id:chat-changes-apply-btn").unwrap();
    app.wait_for("Applied 2 files to the project checkout.")
        .unwrap();
    wait_for_chat_git_status(&mut app);
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("README.md")).unwrap(),
        "demo\nupdated by agent\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("hello.rs")).unwrap(),
        "pub fn hello() -> &str { \"hi\" }\n"
    );

    // Pressing Commit sends a message to the agent to create the commit, and the drawer refreshes.
    app.press("id:chat-changes-commit-btn").unwrap();
    app.wait_for_within("Committed the changes as Add hello module.", WAIT)
        .unwrap();
    app.wait_for("Branch diff · 2 files").unwrap();
    wait_for_chat_git_status(&mut app);
    assert!(app.screen().shows("1 commit ahead of main"));
    assert!(!app.screen().shows("Open PR"));
    assert!(!app.screen().shows("Pull request ready"));
    for id in [
        "chat-changes-pr-toggle",
        "chat-pr-form",
        "chat-pr-title-input",
        "chat-pr-body-input",
        "chat-pr-draft-toggle",
        "chat-pr-submit",
        "chat-pr-link-card",
        "chat-pr-open-link",
    ] {
        assert!(!app.screen().matches(&format!("id:{id}")).unwrap(), "{id}");
    }
    assert!(!app.screen().shows("Uncommitted changes"));
}

#[test]
fn antigravity_chats_stream_live_context_and_token_use() {
    let claude = Fake::ready();
    let antigravity = Fake::ready_as("antigravity", "Antigravity");
    antigravity.script(|turn| {
        let window = |used: u64| {
            UsageReport::new(UsageScope::Turn)
                .with_context_used_tokens(used)
                .with_context_window_tokens(1_048_576)
        };
        if turn.text.contains("Second turn") {
            // The reply's first request reports its tokens and the window, then the reply
            // goes on.
            turn.usage(
                window(6540)
                    .with_input_tokens(500)
                    .with_output_tokens(40)
                    .with_reasoning_tokens(10)
                    .with_cache_read_tokens(6000),
            );
            turn.hold();
            turn.reply("All set.");
            turn.usage(
                window(4200)
                    .with_input_tokens(600)
                    .with_output_tokens(60)
                    .with_reasoning_tokens(15)
                    .with_cache_read_tokens(12_500),
            );
        } else {
            turn.reply("First reply.");
            turn.usage(window(4200).with_input_tokens(1200).with_output_tokens(34));
        }
        done()
    });
    let _modules = with_fakes(&[&claude, &antigravity]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("agy-chat-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    // Antigravity is on the agent list; Codex isn't.
    let mut prefs = factory_core::AppPreferences::empty();
    prefs.add_agent_account(&AgentProviderId::from_static("antigravity"));
    ProjectDatabase::open(&db_path)
        .unwrap()
        .save_preferences(&prefs)
        .unwrap();

    let mut app = start_with_claude(db_path);
    open_chats_for(&mut app, "agy-chat-repo", &repo_dir);
    // The Effort picker is drawn once Claude's settings page gives its levels, which can land
    // after the form shows.
    app.wait_for_within("id:chat-new-effort", WAIT).unwrap();

    // Only the agents on the list are offered, grouped above Model & Effort; Workspace &
    // Access and Agent sit in their own groups.
    for shown in [
        "id:chat-new-provider-group",
        "id:chat-new-workspace-group",
        "id:chat-new-agent-group",
        "id:chat-new-provider-claude",
        "id:chat-new-provider-antigravity",
        "id:chat-new-model",
        "id:chat-new-effort",
    ] {
        assert!(app.screen().matches(shown).unwrap(), "missing {shown}");
    }
    assert!(!app.screen().matches("id:chat-new-provider-codex").unwrap());

    // The Effort picker offers the levels Claude's settings page has.
    press_for(&mut app, "id:chat-new-effort", "role:option[Maximum]");
    assert!(!app.screen().matches("role:option[Medium]").unwrap());
    app.press("role:option[Maximum]").unwrap();
    app.wait_for_gone("role:option[Maximum]", WAIT).unwrap();
    assert!(app.screen().shows("Maximum"));

    // Antigravity's are its thinking levels; the effort picked for Claude goes with it.
    for _ in 0..5 {
        app.press("id:chat-new-provider-antigravity").unwrap();
        if app.wait_for_gone("Maximum", Duration::from_secs(1)).is_ok() {
            break;
        }
    }
    app.wait_for_gone("Maximum", WAIT).unwrap();
    assert!(app.screen().matches("id:chat-new-model").unwrap());
    press_for(&mut app, "id:chat-new-effort", "role:option[Medium]");
    assert!(!app.screen().matches("role:option[Maximum]").unwrap());
    app.press("role:option[Extra high]").unwrap();
    app.wait_for_gone("role:option[Medium]", WAIT).unwrap();

    // The first turn reports a window of 4.2K of 1M tokens, and 1,234 tokens used.
    app.type_text("id:chat-composer-input", "First turn")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("First reply.", WAIT).unwrap();
    // The turn's end lands after its reply and usage, and the panel says Live until it has;
    // Send is back once it has.
    app.wait_for_within("id:chat-send-btn", WAIT).unwrap();
    app.wait_for("4.2K / 1M").unwrap();
    app.press("id:chat-context-btn").unwrap();
    app.wait_for("4.2K of 1M tokens").unwrap();
    assert!(app.screen().matches("id:chat-tokens-table").unwrap());
    assert!(app.screen().shows("1,234"));
    assert!(!app.screen().shows("Live"));

    // The second turn's first report updates both while the reply runs: 6,540 in the window,
    // and 1,234 + 6,550 tokens used.
    app.type_text("id:chat-composer-input", "Second turn")
        .unwrap();
    app.submit("id:chat-composer-input").unwrap();
    app.wait_for_within("6.5K / 1M", WAIT).unwrap();
    app.wait_for("7,784").unwrap();
    assert!(app.screen().matches("id:chat-tokens-live").unwrap());
    assert!(app.screen().shows("6,000"));

    // Once it ends: 1,234 + 13,175 tokens used, and the window as the reply left it.
    antigravity.state().release_turn = true;
    app.wait_for_within("All set.", WAIT).unwrap();
    app.wait_for("14,409").unwrap();
    app.wait_for("4.2K / 1M").unwrap();

    // Both turns went to Antigravity's module, none to Claude's, at the level picked.
    assert_eq!(antigravity.prompt_texts(), ["First turn", "Second turn"]);
    assert!(claude.state().prompts.is_empty());
    let efforts: Vec<Option<String>> = antigravity
        .state()
        .sessions
        .iter()
        .map(|session| session.reasoning_effort.clone())
        .collect();
    assert!(
        !efforts.is_empty() && efforts.iter().all(|e| e.as_deref() == Some("extra_high")),
        "{efforts:?}"
    );
}

// ---- Settings › Modules -------------------------------------------------------------------

/// A module with a settings pane: which of Bruk's secrets it posts with, a region, a data center
/// from a long list, and a button that shows what the module reads back from its saved settings.
#[derive(Clone, Default)]
struct WebhookModule {
    pause_login: Option<(CancelToken, CancelToken)>,
}

impl Module for WebhookModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.webhook"), "Webhook", "0.3.0")
            .with_description("Posts run results to a webhook.")
            .with_author("Acme")
            .with_license("MIT")
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::network(["hooks.example.com"]))
            .with_settings_pane()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(self.clone()))
    }
}

impl ModuleSettingsHandler for WebhookModule {
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let saved = ctx.settings().load(SettingsScope::Global)?;
        let region = saved
            .get("region")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_owned();
        let token = if saved
            .get("token")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.is_empty())
        {
            "picked"
        } else {
            "none"
        };
        let datacenter = saved
            .get("datacenter")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_owned();
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("hook", "Webhook")
                .with_item(Field::new(
                    "token",
                    "Token",
                    FieldKind::SecretPicker {
                        placeholder: Some("Choose a token".to_owned()),
                    },
                ))
                .with_item(
                    Field::new(
                        "region",
                        "Region",
                        FieldKind::choice([
                            SelectChoice::new("eu", "Europe"),
                            SelectChoice::new("us", "United States"),
                        ]),
                    )
                    .with_default("eu"),
                )
                .with_item(Field::new(
                    "zone",
                    "Availability zone",
                    FieldKind::choice([]),
                ))
                .with_item(Field::new(
                    "datacenter",
                    "Data center",
                    FieldKind::Choice {
                        options: DATA_CENTERS
                            .iter()
                            .map(|(value, label, group)| {
                                let choice = SelectChoice::new(*value, *label).with_group(*group);
                                if *value == "syd" {
                                    choice.with_description("Closest to Oceania")
                                } else {
                                    choice
                                }
                            })
                            .collect(),
                        allow_custom: true,
                    },
                ))
                .with_item(InfoRow::new(
                    "saved",
                    "Saved",
                    format!("region {region}, token {token}"),
                ))
                .with_item(InfoRow::new(
                    "saved-datacenter",
                    "Saved data center",
                    format!("data center {datacenter}"),
                ))
                .with_item(
                    SettingAction::new("login", "Connect webhook")
                        .with_private_input("Private token"),
                )
                .with_item(SettingAction::new("reload", "Show Saved")),
        ))
    }

    fn invoke_private_action(
        &self,
        _ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
        input: factory_module_api::secret::SecretString,
    ) -> Result<SettingActionOutcome, ModuleError> {
        if input.expose() == "synthetic-slow"
            && let Some((started, release)) = &self.pause_login
        {
            started.cancel();
            factory_store::wait_outside(|| assert!(release.wait_timeout(WAIT)));
            return Ok(SettingActionOutcome::RefreshSchema);
        }
        if action_id != "login" || values["region"] != "us" || input.expose() != "synthetic-320" {
            return Err(ModuleError::other(format!("Bad token {}", input.expose())));
        }
        Ok(SettingActionOutcome::RefreshSchema)
    }

    fn invoke_setting_action(
        &self,
        _ctx: &ModuleContext,
        _action_id: &str,
        _values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        Ok(SettingActionOutcome::RefreshSchema)
    }
}

/// The webhook's data centers: more than a pop-up lists without a filter box.
const DATA_CENTERS: &[(&str, &str, &str)] = &[
    ("fra", "Frankfurt", "Europe"),
    ("ams", "Amsterdam", "Europe"),
    ("lhr", "London", "Europe"),
    ("iad", "Virginia", "Americas"),
    ("sfo", "San Francisco", "Americas"),
    ("yyz", "Toronto", "Americas"),
    ("nrt", "Tokyo", "Asia Pacific"),
    ("sin", "Singapore", "Asia Pacific"),
    ("syd", "Sydney", "Asia Pacific"),
];

/// Puts `modules` in place of Bruk's modules, as `with_fakes` does.
fn with_modules(modules: Vec<Arc<dyn Module>>) -> ModulesInPlace {
    use_modules(modules)
}

#[test]
fn the_settings_sidebar_scrolls_independently_to_contributed_pages() {
    use nsh_core::prelude::{Size, px};

    struct Entry(u8);
    impl Module for Entry {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(
                ModuleId::new(format!("acme.hook{}", self.0)).unwrap(),
                format!("Webhook destination number {}", self.0),
                "1",
            )
            .with_capability(Capability::Settings)
            .with_settings_pane()
        }
        fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
            Some(Arc::new(WebhookModule::default()))
        }
    }
    let _modules = with_modules(
        (0..20)
            .map(|n| Arc::new(Entry(n)) as Arc<dyn Module>)
            .collect(),
    );
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("settings.db"));
    let sidebar = "id:prefs-sidebar";
    let last = "id:prefs-tab-module-acme-hook19";
    app.press_key("mod+,").unwrap();
    app.wait_for_within(last, WAIT).unwrap();
    resize_window_holding(&mut app, sidebar, Size::new(px(760.), px(620.)));
    let layout = Layout::of(app.screen());
    let content = layout.edges("id:prefs-content");
    assert!(layout.edges(last).bottom > layout.edges(sidebar).bottom);
    app.scroll(sidebar, px(600.)).unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_inside(last, sidebar);
    assert_eq!(layout.edges("id:prefs-content"), content);
    assert!(app.screen().selected("id:prefs-tab-general").unwrap());
    app.press(last).unwrap();
    app.wait_for_within("id:prefs-module-acme-hook19-setting-section-hook", WAIT)
        .unwrap();
    assert!(app.screen().selected(last).unwrap());
    app.tab_to(last);
    app.assert_focus_after("down", "id:prefs-tab-telemetry");
    app.assert_focus_after("down", "id:prefs-tab-advanced");
    app.assert_focus_after("down", "id:prefs-tab-general");
    Layout::of(app.screen()).assert_inside("id:prefs-tab-general", sidebar);
}

#[test]
fn private_inputs_clear_on_cancel_account_switch_dismissal_and_failure() {
    let started = CancelToken::new();
    let release = CancelToken::new();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(Fake::ready())),
        Arc::new(WebhookModule {
            pause_login: Some((started.clone(), release.clone())),
        }),
    ]);
    let temp = TempDir::new().unwrap();
    let db = temp.path().join("factory.db");
    let mut app = open_module_page(db.clone());
    let login = "id:prefs-module-acme-webhook-setting-action-login";
    let field = "id:prefs-module-acme-webhook-setting-action-login-input";
    let webhook = "id:prefs-module-row-acme-webhook";
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within(webhook, WAIT).unwrap();
    app.press(webhook).unwrap();
    app.wait_for_within(field, WAIT).unwrap();
    app.type_text(field, "synthetic-cancel").unwrap();
    assert!(!app.screen().shows("synthetic-cancel"));
    app.press(&format!("{login}-cancel")).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "synthetic-other").unwrap();
    app.press("id:prefs-module-acme-webhook-setting-region")
        .unwrap();
    app.press("id:prefs-module-acme-webhook-setting-region-option-us")
        .unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "synthetic-dismiss").unwrap();
    app.press("id:prefs-module-row-test-claude").unwrap();
    app.press(webhook).unwrap();
    app.wait_for_within(field, WAIT).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "synthetic-slow").unwrap();
    app.press(login).unwrap();
    wait_until(&mut app, "login started", || started.is_cancelled());
    app.press("id:prefs-module-row-test-claude").unwrap();
    app.press(webhook).unwrap();
    release.cancel();
    app.wait_for_within(field, WAIT).unwrap();
    assert!(!app.screen().shows("Connect webhook: done."));
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "synthetic-rejected").unwrap();
    app.press(login).unwrap();
    app.wait_for_within("id:prefs-module-acme-webhook-error", WAIT)
        .unwrap();
    assert!(!app.screen().shows("synthetic-rejected"));
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.type_text(field, "synthetic-320").unwrap();
    app.press(login).unwrap();
    app.wait_for_within("Connect webhook: done.", WAIT).unwrap();
    app.wait_for_within(field, WAIT).unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    for path in [db.clone(), db.with_extension("db-wal")] {
        if let Ok(bytes) = std::fs::read(path) {
            assert!(!bytes.windows(10).any(|b| b == b"synthetic-"));
        }
    }
}

#[test]
fn preferences_modules_lists_the_modules_turns_them_off_and_draws_their_settings_panes() {
    let fake = Fake::ready();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(WebhookModule::default()),
    ]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    // A secret to pick, as Settings › Secrets keeps it.
    let token = factory_core::SecretRecord::new_keychain(
        "WEBHOOK_TOKEN",
        factory_core::SecretKind::Env {
            scope: factory_core::EnvScope::App {
                shared_with: factory_core::Sharing::AllProjects,
            },
            exposure: factory_core::Exposure::AgentAndSteps,
        },
        0,
    );
    ProjectDatabase::open(&db_path)
        .unwrap()
        .insert_secret_row(&token)
        .unwrap();
    let mut app = open_module_page(db_path.clone());

    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-claude", WAIT)
        .unwrap();
    assert!(
        app.screen()
            .matches("id:prefs-module-row-acme-webhook")
            .unwrap()
    );
    // The first module shows: what its manifest says.
    app.wait_for("id:prefs-module-test-claude-about").unwrap();
    assert!(app.screen().shows("Keep files"));
    assert!(
        app.screen()
            .matches("id:prefs-module-test-claude-contributes")
            .unwrap()
    );

    // One Tab step enters the selected module. Arrow activation survives
    // the asynchronous refresh of the newly selected module's settings.
    let list = "role:tablist[Loaded modules]";
    assert_eq!(
        app.screen().count(&format!("{list} >> role:tab")).unwrap(),
        3
    );
    assert!(
        app.screen()
            .matches("id:prefs-module-row-bruk-keychain")
            .unwrap()
    );
    let first = "id:prefs-module-row-test-claude";
    let webhook = "id:prefs-module-row-acme-webhook";
    assert!(app.screen().selected(first).unwrap());
    let first_id = app.screen().id(first).unwrap();
    app.tab_to("id:prefs-tab-modules");
    app.assert_focus_after("tab", first);
    app.assert_focus_after("down", webhook);
    assert!(app.screen().selected(webhook).unwrap());
    assert!(!app.screen().selected(first).unwrap());

    // The webhook's details, and its settings pane drawn from its schema.
    app.wait_for_within("id:prefs-module-acme-webhook-setting-section-hook", WAIT)
        .unwrap();
    assert!(app.screen().shows("hooks.example.com"));
    assert!(app.screen().shows("Use secrets"));
    assert!(app.screen().shows("Posts run results to a webhook."));
    assert!(app.screen().shows("region none, token none"));
    assert_eq!(app.screen().id(first).unwrap(), first_id);
    app.assert_focus_after("tab", "id:prefs-module-acme-webhook-switch");
    app.assert_focus_after("shift+tab", webhook);
    app.assert_focus_after("shift+tab", "id:prefs-tab-modules");
    app.assert_focus_after("tab", webhook);
    app.assert_focus_after("up", first);
    app.assert_focus_after("down", webhook);
    app.wait_for_within("id:prefs-module-acme-webhook-setting-section-hook", WAIT)
        .unwrap();

    // The token is picked from Bruk's secrets by name, and a region chosen; the module reads
    // both back from what Bruk saved.
    app.press("id:prefs-module-acme-webhook-setting-token")
        .unwrap();
    app.wait_for("WEBHOOK_TOKEN").unwrap();
    app.press(&format!(
        "id:prefs-module-acme-webhook-setting-token-option-{}",
        token.id
    ))
    .unwrap();
    app.wait_for("id:prefs-module-acme-webhook-setting-region")
        .unwrap();
    app.press("id:prefs-module-acme-webhook-setting-region")
        .unwrap();
    app.press("id:prefs-module-acme-webhook-setting-region-option-us")
        .unwrap();
    let mut read_back = false;
    for _ in 0..10 {
        app.press("id:prefs-module-acme-webhook-setting-action-reload")
            .unwrap();
        if app
            .wait_for_within("region us, token picked", Duration::from_secs(1))
            .is_ok()
        {
            read_back = true;
            break;
        }
    }
    assert!(read_back, "the module didn't read back what was saved");

    // Turning the fake Claude module off takes Claude off Settings › Providers and out of Add
    // Account. (Codex and Antigravity have no module here, so they aren't turned off.)
    app.press("id:prefs-module-row-test-claude").unwrap();
    app.wait_for("id:prefs-module-test-claude-switch").unwrap();
    app.press("id:prefs-module-test-claude-switch").unwrap();
    app.wait_for_within("id:prefs-module-test-claude-off", WAIT)
        .unwrap();
    assert_eq!(app.screen().id(first).unwrap(), first_id);
    assert!(app.screen().selected(first).unwrap());
    assert!(
        app.screen()
            .accessibility_description(first)
            .unwrap()
            .unwrap()
            .ends_with(" · Off")
    );
    app.press("id:prefs-tab-providers").unwrap();
    app.wait_for_within("id:prefs-agents-empty", WAIT).unwrap();
    assert!(!app.screen().matches("role:tab[Claude]").unwrap());
    assert!(
        !app.screen()
            .matches("id:prefs-claude-module-install")
            .unwrap()
    );
    assert!(
        app.screen()
            .shows("Add Codex or Antigravity with Add Account.")
    );
    assert!(app.screen().shows(
        "Bruk runs Codex and Antigravity through its agent modules, installing and updating each agent itself."
    ));
    app.press("role:button[Add Account]").unwrap();
    app.wait_for("role:menuitem[Add Codex]").unwrap();
    assert!(app.screen().shows("Add Antigravity"));
    assert!(!app.screen().shows("Add Claude"));
    assert!(!app.screen().shows("Show Claude"));
    app.press("role:button[Add Account]").unwrap();
    // It stays added, for when its module is back on.
    let db = ProjectDatabase::open(&db_path).unwrap();
    let saved = db.load_preferences().unwrap().unwrap();
    assert!(saved.agent_account("claude").is_some());

    // Back on, Claude is listed again with its page.
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-test-claude-switch", WAIT)
        .unwrap();
    app.press("id:prefs-module-test-claude-switch").unwrap();
    app.wait_for_within("Turned Fake Claude on.", WAIT).unwrap();
    app.press("id:prefs-tab-providers").unwrap();
    app.wait_for_within("id:prefs-claude-module-install", WAIT)
        .unwrap();
    assert!(app.screen().matches("role:tab[Claude]").unwrap());
    assert!(!app.screen().shows("No agents yet"));
}

/// Waits until what `app` shows passes `shown`, applying what the app draws between looks.
fn wait_for_screen(app: &mut App, what: &str, shown: impl Fn(&Headless) -> bool) {
    app.poll_until(what, WAIT, shown).unwrap();
}

/// The data centers whose choices the open pop-up lists.
fn data_centers_listed(app: &Headless) -> Vec<&'static str> {
    DATA_CENTERS
        .iter()
        .map(|(value, _, _)| *value)
        .filter(|value| {
            app.screen()
                .matches(&format!(
                    "id:prefs-module-acme-webhook-setting-datacenter-option-{value}"
                ))
                .unwrap()
        })
        .collect()
}

/// A pop-up with many choices starts with a filter box that narrows it as people type, for a
/// module's choice and for Bruk's secrets alike (BRUK-200).
#[test]
fn a_long_pop_up_narrows_its_choices_to_what_is_typed() {
    const REGION: &str = "id:prefs-module-acme-webhook-setting-region";
    const CENTER: &str = "id:prefs-module-acme-webhook-setting-datacenter";
    const TOKEN: &str = "id:prefs-module-acme-webhook-setting-token";
    let fake = Fake::ready();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(WebhookModule::default()),
    ]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    // Enough of Bruk's secrets for their pop-up to filter.
    let db = ProjectDatabase::open(&db_path).unwrap();
    let secrets: Vec<factory_core::SecretRecord> = [
        "WEBHOOK_TOKEN",
        "DEPLOY_KEY",
        "DEPLOY_KEY_STAGING",
        "NPM_TOKEN",
        "PYPI_TOKEN",
        "SENTRY_DSN",
        "SLACK_HOOK",
        "AWS_ACCESS_KEY",
    ]
    .into_iter()
    .map(|name| {
        let secret = factory_core::SecretRecord::new_keychain(
            name,
            factory_core::SecretKind::Env {
                scope: factory_core::EnvScope::App {
                    shared_with: factory_core::Sharing::AllProjects,
                },
                exposure: factory_core::Exposure::AgentAndSteps,
            },
            0,
        );
        db.insert_secret_row(&secret).unwrap();
        secret
    })
    .collect();
    drop(db);
    let option = |field: &str, value: &str| {
        format!("id:prefs-module-acme-webhook-setting-{field}-option-{value}")
    };
    let mut app = open_module_page(db_path);
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-webhook", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-acme-webhook").unwrap();
    app.wait_for_within("id:prefs-module-acme-webhook-setting-section-hook", WAIT)
        .unwrap();

    // A fixed list with no choices cannot take input or open a popup.
    let empty = "role:combobox[Availability zone]";
    assert!(!app.screen().enabled(empty).unwrap());
    assert!(app.press(empty).is_err());

    // A short list uses the same native combobox. Escape preserves the current choice.
    press_for(&mut app, REGION, &option("region", "us"));
    assert!(app.screen().matches(&option("region", "eu")).unwrap());
    assert_eq!(
        app.screen().input_text("role:combobox[Region]").unwrap(),
        Some("Europe")
    );
    app.press_key("down").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(&option("region", "us"), WAIT).unwrap();
    assert_eq!(app.screen().input_text(REGION).unwrap(), Some("Europe"));

    // The data center input opens its list and its selection is initially blank.
    press_for(&mut app, CENTER, &option("datacenter", "fra"));
    assert_eq!(app.screen().input_text(CENTER).unwrap(), Some(""));
    assert_eq!(data_centers_listed(&app).len(), DATA_CENTERS.len());

    // Typing narrows them to the ones with the text in their label, value, description or group,
    // ignoring case, under the headings of the groups still listed.
    for key in ["a", "s", "i", "a"] {
        app.press_key(key).unwrap();
    }
    assert_eq!(app.screen().input_text(CENTER).unwrap(), Some("asia"));
    app.wait_for_gone(&option("datacenter", "fra"), WAIT)
        .unwrap();
    assert_eq!(data_centers_listed(&app), ["nrt", "sin", "syd"]);
    assert!(app.screen().shows("Asia Pacific"));
    assert!(!app.screen().shows("Americas"));
    for (typed, listed) in [
        ("  TORON  ", vec!["yyz"]),
        ("lhr", vec!["lhr"]),
        ("oceania", vec!["syd"]),
        ("americas", vec!["iad", "sfo", "yyz"]),
    ] {
        app.clear(CENTER).unwrap();
        app.type_text(CENTER, typed).unwrap();
        wait_for_screen(&mut app, &format!("{typed:?} to list {listed:?}"), |app| {
            data_centers_listed(app) == listed
        });
    }

    // With nothing matching, the list says so, and the box for another value stays below it.
    app.clear(CENTER).unwrap();
    app.type_text(CENTER, "atlantis").unwrap();
    app.wait_for_within("Nothing matches \u{201c}atlantis\u{201d}.", WAIT)
        .unwrap();
    assert!(data_centers_listed(&app).is_empty());
    assert!(
        app.screen()
            .matches("id:prefs-module-acme-webhook-setting-datacenter-no-match")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:prefs-module-acme-webhook-setting-datacenter-custom")
            .unwrap()
    );

    // A filtered choice is picked as any choice is: saved, and the list closes.
    app.clear(CENTER).unwrap();
    app.type_text(CENTER, "tok").unwrap();
    app.wait_for_gone(
        "id:prefs-module-acme-webhook-setting-datacenter-no-match",
        WAIT,
    )
    .unwrap();
    app.press(&option("datacenter", "nrt")).unwrap();
    app.wait_for_gone(&option("datacenter", "nrt"), WAIT)
        .unwrap();
    wait_for_screen(&mut app, "Tokyo selected", |app| {
        app.screen().input_text(CENTER).unwrap() == Some("Tokyo")
    });
    let mut read_back = false;
    for _ in 0..10 {
        app.press("id:prefs-module-acme-webhook-setting-action-reload")
            .unwrap();
        if app
            .wait_for_within("data center nrt", Duration::from_secs(1))
            .is_ok()
        {
            read_back = true;
            break;
        }
    }
    assert!(
        read_back,
        "the module didn't read back the data center picked"
    );

    // Opened again, the filter is empty and lists every data center.
    press_for(&mut app, CENTER, &option("datacenter", "fra"));
    assert_eq!(app.screen().input_text(CENTER).unwrap(), Some("Tokyo"));
    assert_eq!(data_centers_listed(&app).len(), DATA_CENTERS.len());
    // What's typed in one pop-up's filter isn't in the next one's, nor in its own once reopened.
    app.type_text(CENTER, "syd").unwrap();
    app.wait_for_gone(&option("datacenter", "fra"), WAIT)
        .unwrap();

    // Bruk's secrets narrow the same way, by name.
    app.press_key("escape").unwrap();
    press_for(&mut app, TOKEN, &option("token", &secrets[0].id));
    assert!(!app.screen().matches(&option("datacenter", "syd")).unwrap());
    assert_eq!(app.screen().input_text(TOKEN).unwrap(), Some(""));
    let listed = |app: &Headless| -> Vec<String> {
        secrets
            .iter()
            .filter(|secret| app.screen().matches(&option("token", &secret.id)).unwrap())
            .map(|secret| secret.name.clone())
            .collect()
    };
    assert_eq!(listed(&app).len(), secrets.len());
    app.type_text(TOKEN, "deploy").unwrap();
    wait_for_screen(&mut app, "the deploy keys alone to be listed", |app| {
        listed(app) == ["DEPLOY_KEY", "DEPLOY_KEY_STAGING"]
    });
    let staging = &secrets[2];
    app.press(&option("token", &staging.id)).unwrap();
    app.wait_for_gone(&option("token", &staging.id), WAIT)
        .unwrap();
    wait_for_screen(&mut app, "staging selected", |app| {
        app.screen().input_text(TOKEN).unwrap() == Some("DEPLOY_KEY_STAGING")
    });

    // Clearing an optional secret is a list action reachable by keyboard.
    press_for(&mut app, TOKEN, "role:option[None]");
    app.type_text(TOKEN, "None").unwrap();
    app.press_key("enter").unwrap();
    wait_for_screen(&mut app, "token cleared", |app| {
        app.screen().input_text(TOKEN).unwrap() == Some("")
    });

    // And the data centers, opened again, list them all.
    press_for(&mut app, CENTER, &option("datacenter", "fra"));
    assert_eq!(app.screen().input_text(CENTER).unwrap(), Some("Tokyo"));
    assert_eq!(data_centers_listed(&app).len(), DATA_CENTERS.len());
}

/// How many agents Project Settings › Providers lists under Available accounts.
fn project_settings_accounts(screen: &nsh_testing::Screen) -> usize {
    screen
        .texts()
        .iter()
        .filter(|t| t.ends_with(" \u{b7} Inherited from Settings"))
        .count()
}

#[test]
fn project_settings_leaves_out_an_agent_whose_module_is_turned_off() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("off-agent");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "off-agent").unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'off-agent'").unwrap();

    // Claude is listed while its module is on.
    app.press_key("mod+shift+,").unwrap();
    press_for(&mut app, "id:ps-tab-providers", "Available accounts");
    app.wait_until("Project Settings to list Claude", WAIT, |screen| {
        project_settings_accounts(screen) == 1
    })
    .unwrap();

    // Turned off, it leaves Available accounts. The default provider picker still shows it, as
    // the project's default.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-claude", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-claude").unwrap();
    app.wait_for("id:prefs-module-test-claude-switch").unwrap();
    app.press("id:prefs-module-test-claude-switch").unwrap();
    app.wait_for_within("id:prefs-module-test-claude-off", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_until("Project Settings to leave Claude out", WAIT, |screen| {
        project_settings_accounts(screen) == 0
    })
    .unwrap();
    assert!(
        app.screen()
            .shows("None added yet \u{b7} Add one in Settings")
    );
    assert!(app.screen().matches("role:radio[Claude]").unwrap());

    // Turned back on, it's listed again.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-claude", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-claude").unwrap();
    app.wait_for("id:prefs-module-test-claude-switch").unwrap();
    app.press("id:prefs-module-test-claude-switch").unwrap();
    app.wait_for_within("Turned Fake Claude on.", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_until("Project Settings to list Claude again", WAIT, |screen| {
        project_settings_accounts(screen) == 1
    })
    .unwrap();
}

/// Turns the fake module standing in for the agent `id` called `name` on or off in Settings ›
/// Modules, then closes Preferences.
fn switch_agent_module(app: &mut App, id: &str, name: &str, on: bool) {
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    let row = format!("id:prefs-module-row-test-{id}");
    app.wait_for_within(&row, WAIT).unwrap();
    app.press(&row).unwrap();
    let switch = format!("id:prefs-module-test-{id}-switch");
    app.wait_for(&switch).unwrap();
    app.press(&switch).unwrap();
    if on {
        app.wait_for_within(&format!("Turned Fake {name} on."), WAIT)
            .unwrap();
    } else {
        app.wait_for_within(&format!("id:prefs-module-test-{id}-off"), WAIT)
            .unwrap();
    }
    app.press_window_close("preferences").unwrap();
}

#[test]
fn a_new_chat_offers_only_the_agents_whose_module_is_on() {
    let claude = Fake::ready();
    let codex = Fake::ready_as("codex", "Codex");
    let _modules = with_fakes(&[&claude, &codex]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("off-chat");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(
        &db_path,
        &[
            AgentProviderId::from_static("claude"),
            AgentProviderId::from_static("codex"),
        ],
    );
    let mut app = start_with_db(db_path);
    open_chats_for(&mut app, "off-chat", &repo_dir);
    app.wait_for_within("id:chat-new-provider-codex", WAIT)
        .unwrap();
    assert!(app.screen().matches("id:chat-new-provider-claude").unwrap());

    // Claude's module turned off, the open new chat leaves Claude out.
    switch_agent_module(&mut app, "claude", "Claude", false);
    app.wait_for_gone("id:chat-new-provider-claude", WAIT)
        .unwrap();
    assert!(app.screen().matches("id:chat-new-provider-codex").unwrap());

    // Codex's too: the new chat says to turn one on, offering no agent, and sending starts no
    // chat.
    switch_agent_module(&mut app, "codex", "Codex", false);
    app.wait_for_within(
        "Turn on Claude's or Codex's module in Settings \u{203a} Modules to start a chat.",
        WAIT,
    )
    .unwrap();
    assert!(!app.screen().matches("id:chat-new-provider-codex").unwrap());
    assert!(!app.screen().matches("id:chat-new-add-agent").unwrap());
    app.type_text("id:chat-composer-input", "Hello there")
        .unwrap();
    // The composer says so before Send is pressed, and Return says it again (BRUK-266).
    let modules_off =
        "Turn on Claude's or Codex's module in Settings \u{203a} Modules to start a chat.";
    wait_refused_ahead(&mut app, modules_off);
    app.submit("id:chat-composer-input").unwrap();
    wait_refused_ahead(&mut app, modules_off);
    assert!(!app.screen().matches("role:tab[Hello there]").unwrap());
    // Open Modules goes where they're turned on, under the message as in the form.
    for open_modules in ["id:chat-new-open-modules", "id:chat-send-fix"] {
        app.press(open_modules).unwrap();
        app.wait_for_within("id:prefs-module-row-test-codex", WAIT)
            .unwrap();
        app.press_window_close("preferences").unwrap();
    }

    // Codex's back on: the new chat is Codex's, though Claude was added first and is the
    // project's default, and the message goes to Codex.
    switch_agent_module(&mut app, "codex", "Codex", true);
    app.wait_for_within("id:chat-new-provider-codex", WAIT)
        .unwrap();
    assert!(!app.screen().matches("id:chat-new-provider-claude").unwrap());
    assert!(!app.screen().matches("id:chat-new-no-agents").unwrap());
    wait_not_refused(&mut app);
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "Codex getting the message", || {
        codex
            .prompt_texts()
            .iter()
            .any(|text| text.contains("Hello there"))
    });
    assert!(claude.prompt_texts().is_empty());

    // Claude's back on, a new chat offers it again.
    switch_agent_module(&mut app, "claude", "Claude", true);
    app.wait_for_within("id:chat-new-btn", WAIT).unwrap();
    app.press("id:chat-new-btn").unwrap();
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    assert!(app.screen().matches("id:chat-new-provider-codex").unwrap());
}

/// With no provider available, each reason leads to the right page. Installing a provider
/// with an existing login and signing it out again change the open picker (BRUK-265).
#[test]
fn a_new_chat_shows_each_fix_and_follows_install_and_sign_out() {
    let claude = Fake::ready();
    claude.state().installed = None;
    let antigravity = Fake::ready_as("antigravity", "Antigravity");
    antigravity.state().account = None;
    let _modules = with_fakes(&[&claude, &antigravity]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("no-provider");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(
        &db_path,
        &[
            AgentProviderId::from_static("claude"),
            AgentProviderId::from_static("antigravity"),
        ],
    );
    let mut app = start_with_db(db_path.clone());
    open_chats_for(&mut app, "no-provider", &repo_dir);
    app.wait_for_within(
        "id:chat-new-no-agents >> text:Claude isn't installed.",
        WAIT,
    )
    .unwrap();
    app.wait_for_within(
        "id:chat-new-no-agents >> text:Antigravity isn't signed in.",
        WAIT,
    )
    .unwrap();
    assert!(!app.screen().matches("id:chat-new-model").unwrap());
    assert!(!app.screen().enabled("id:chat-send-btn").unwrap());
    let layout = Layout::of(app.screen());
    layout.assert_inside("id:chat-new-fix-0", "id:chat-new-provider-group");
    layout.assert_inside("id:chat-new-fix-1", "id:chat-new-provider-group");
    app.type_text("id:chat-composer-input", "Keep my draft")
        .unwrap();

    // Each button targets the provider beside it, even when the other page was just open.
    app.press("id:chat-new-fix-1").unwrap();
    app.wait_for_within("id:prefs-antigravity-module-api-key-key", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    app.press("id:chat-new-fix-0").unwrap();
    app.wait_for_within("id:prefs-claude-module-install-button", WAIT)
        .unwrap();
    press_for(
        &mut app,
        "id:prefs-claude-module-install-button",
        "id:prefs-claude-module-install-progress",
    );
    claude.state().finish_install = true;
    app.wait_for_within("Claude 1.2.0 is installed.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:chat-new-provider-antigravity")
            .unwrap()
    );
    assert!(!app.screen().matches("id:chat-new-no-agents").unwrap());
    wait_not_refused(&mut app);

    sign_claude_out(&mut app, &db_path);
    app.wait_for_within(
        "id:chat-new-no-agents >> text:Claude isn't signed in.",
        WAIT,
    )
    .unwrap();
    assert!(!app.screen().matches("id:chat-new-provider-claude").unwrap());
    app.press("id:chat-new-fix-0").unwrap();
    sign_in_with_key(&mut app, &claude);
    app.press_window_close("preferences").unwrap();
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    wait_not_refused(&mut app);
    app.press("id:chat-send-btn").unwrap();
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::ChatTurnEnded { .. })
    });
    assert_eq!(claude.prompt_texts(), ["Keep my draft"]);
}

/// A successful turn isn't a prerequisite for picking Antigravity. When the selected provider
/// signs out, the draft goes to Antigravity with its own default model (BRUK-265, BRUK-103).
#[test]
fn a_new_chat_falls_back_to_antigravity_with_an_unknown_sign_in() {
    let claude = Fake::ready();
    claude.state().models = vec![SelectChoice::new("fake-model-9", "Fake Model 9")];
    let antigravity = Fake::ready_as("antigravity", "Antigravity");
    antigravity.state().unverified = true;
    let _modules = with_fakes(&[&claude, &antigravity]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("unknown-login");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(
        &db_path,
        &[
            AgentProviderId::from_static("claude"),
            AgentProviderId::from_static("antigravity"),
        ],
    );
    let mut app = start_with_db(db_path.clone());
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::AgentCheckLanded { agent, status: AgentModuleCheck::SignInUnknown { .. } }
            if agent.as_str() == "antigravity")
    });
    wait_for_claude_check(&mut app, |check| *check == ready_as("me@example.com"));
    open_chats_for(&mut app, "unknown-login", &repo_dir);
    app.wait_for_within("id:chat-new-provider-antigravity", WAIT)
        .unwrap();
    app.press("id:chat-new-provider-claude").unwrap();
    pick_fake_model_9(&mut app);
    sign_claude_out(&mut app, &db_path);
    app.wait_for_gone("id:chat-new-provider-claude", WAIT)
        .unwrap();
    app.wait_for_within("Default (provider default)", WAIT)
        .unwrap();
    assert!(
        app.screen()
            .matches("id:chat-new-provider-antigravity")
            .unwrap()
    );
    assert!(!app.shows("Fake Model 9"));
    send_and_wait(&mut app, &antigravity, "Hello there", 1);
    assert!(claude.prompt_texts().is_empty());
    assert_eq!(session_models(&antigravity), [Some("opus".to_owned())]);
}

// ---- Why Send is refused (BRUK-266) ----------------------------------------------------------

/// Waits until the composer says `message`, which the last press of Send or Return found.
fn wait_refused(app: &mut App, message: &str) {
    app.wait_for_within(&format!("id:chat-send-refusal >> text:{message}"), WAIT)
        .unwrap();
}

/// Waits until the composer says `message` with Send disabled for it, which Send says too.
fn wait_refused_ahead(app: &mut App, message: &str) {
    wait_refused(app, message);
    assert!(!app.screen().enabled("id:chat-send-btn").unwrap());
    assert!(
        app.screen()
            .matches(&format!("role:button[Send: {message}]"))
            .unwrap()
    );
}

/// Waits until the composer says nothing is in the way, with Send ready for what is typed.
fn wait_not_refused(app: &mut App) {
    app.wait_for_gone("id:chat-send-refusal", WAIT).unwrap();
    assert!(app.screen().enabled("id:chat-send-btn").unwrap());
    assert!(app.screen().matches("role:button[Send]").unwrap());
}

/// How many chats the app at `db_path` has saved.
fn saved_chats(db_path: &Path) -> usize {
    factory_store::flush_chat_saves();
    ProjectDatabase::open(db_path)
        .unwrap()
        .list_chat_sessions()
        .unwrap()
        .len()
}

/// A new chat with Antigravity, which has no way to sign in yet, says so under the composer before
/// Send is pressed, with Send disabled for it. Return starts no chat and keeps the message, and
/// Sign In goes to Antigravity's page, where signing in lets the message go.
#[test]
fn a_new_chat_whose_agent_isnt_signed_in_says_so_under_the_composer_and_offers_to_sign_in() {
    let antigravity = Fake::ready_as("antigravity", "Antigravity");
    antigravity.state().account = None;
    let _modules = with_fake(&antigravity);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("not-signed-in");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(&db_path, &[AgentProviderId::from_static("antigravity")]);
    let mut app = start_with_db(db_path.clone());
    open_chats_for(&mut app, "not-signed-in", &repo_dir);

    let reason = "Antigravity isn't signed in. Sign in on its page in Settings \u{203a} Providers to chat with it.";
    wait_refused_ahead(&mut app, reason);
    assert!(
        !app.screen()
            .matches("id:chat-new-provider-antigravity")
            .unwrap()
    );
    app.type_text("id:chat-composer-input", "Hello there")
        .unwrap();
    app.submit("id:chat-composer-input").unwrap();
    wait_refused_ahead(&mut app, reason);
    assert_eq!(saved_chats(&db_path), 0);
    app.hover("id:chat-send-btn").unwrap();
    app.wait_for_within("id:chat-send-tooltip", WAIT).unwrap();

    assert!(
        app.screen()
            .matches("id:chat-send-fix >> text:Sign In")
            .unwrap()
    );
    app.press("id:chat-send-fix").unwrap();
    app.wait_for_within("id:prefs-antigravity-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-antigravity-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-antigravity-module-sign-in-key")
        .unwrap();
    app.wait_for_within("Signed in to Antigravity as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    wait_not_refused(&mut app);
    app.wait_for_within("id:chat-new-provider-antigravity", WAIT)
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "Antigravity getting the message", || {
        antigravity
            .prompt_texts()
            .iter()
            .any(|text| text.contains("Hello there"))
    });
}

/// A model its agent stops offering, picked for a new chat, is named under the composer, and Pick a
/// Model opens the Model picker, where another one lets the message go.
#[test]
fn a_new_chat_with_a_model_its_agent_doesnt_offer_says_so_and_opens_the_model_picker() {
    let fake = Fake::ready();
    fake.state().models = vec![
        SelectChoice::new("fake-model-9", "Fake Model 9"),
        SelectChoice::new("fake-model-8", "Fake Model 8"),
    ];
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("model-not-offered");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "model-not-offered", &repo_dir);
    pick_fake_model_9(&mut app);
    app.type_text("id:chat-composer-input", "Hello there")
        .unwrap();
    wait_not_refused(&mut app);

    fake.state().models = vec![SelectChoice::new("fake-model-8", "Fake Model 8")];
    check_claude_again(
        &mut app,
        "Verified Claude 1.2.0, signed in as me@example.com.",
    );
    let reason = "Claude doesn't offer the model fake-model-9. Pick another model.";
    wait_refused_ahead(&mut app, reason);
    app.submit("id:chat-composer-input").unwrap();
    wait_refused_ahead(&mut app, reason);
    assert_eq!(saved_chats(&db_path), 0);

    press_for(&mut app, "id:chat-send-fix", "role:option[Fake Model 8]");
    app.press("role:option[Fake Model 8]").unwrap();
    app.wait_for_gone("role:option[Fake Model 8]", WAIT)
        .unwrap();
    wait_not_refused(&mut app);
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "Claude getting the message", || {
        fake.prompt_texts()
            .iter()
            .any(|text| text.contains("Hello there"))
    });
    assert_eq!(session_models(&fake), [Some("fake-model-8".to_owned())]);
}

/// Return while a reply runs never does nothing: text goes to the reply, and with only a file
/// attached, or nothing at all, the composer says why nothing went. The file stays for the next
/// message.
#[test]
fn return_while_a_reply_runs_sends_the_text_or_says_why_nothing_went() {
    let fake = Fake::ready();
    fake.script(|turn| {
        if turn.text.contains("Look it up") {
            turn.hold();
        }
        turn.reply("Done looking.");
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("return-mid-reply");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let notes = temp.path().join("notes.txt");
    std::fs::write(&notes, "hello").unwrap();
    let mut app = start_with_claude(db_path);
    open_chats_for(&mut app, "return-mid-reply", &repo_dir);
    app.type_text("id:chat-composer-input", "Look it up")
        .unwrap();
    app.submit("id:chat-composer-input").unwrap();
    wait_until(&mut app, "the reply running", || fake.state().turn_held);
    app.wait_for_within("id:chat-stop-btn", WAIT).unwrap();
    assert!(!app.screen().matches("id:chat-send-refusal").unwrap());

    app.submit("id:chat-composer-input").unwrap();
    wait_refused(&mut app, "Write a message or attach a file to send.");

    // Attaching a file answers that; alone, it waits for the reply to end.
    app.drop_files(
        "id:chat-drop-zone",
        vec![format!("file://{}", notes.display())],
    )
    .unwrap();
    app.wait_for_gone("id:chat-send-refusal", WAIT).unwrap();
    app.submit("id:chat-composer-input").unwrap();
    wait_refused(
        &mut app,
        "Claude takes attachments with your next message, once this reply ends.",
    );
    assert!(app.screen().matches("id:chat-stop-btn").unwrap());

    // The reply over, Send takes the file.
    fake.state().release_turn = true;
    app.wait_for_within("id:chat-send-btn", WAIT).unwrap();
    wait_not_refused(&mut app);
    assert_eq!(app.screen().count("id:chat-pending-attachment").unwrap(), 1);
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "Claude getting the file", || {
        fake.prompt_texts()
            .last()
            .is_some_and(|text| text.contains("notes.txt"))
    });
}

/// A file that has gone by the time Send is pressed is named under the composer, starting no chat,
/// until it's taken off the message.
#[test]
fn a_file_that_cant_be_read_is_named_under_the_composer_until_its_removed() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("gone-file");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let notes = temp.path().join("notes.txt");
    std::fs::write(&notes, "hello").unwrap();
    let mut app = start_with_claude(db_path.clone());
    open_chats_for(&mut app, "gone-file", &repo_dir);
    app.drop_files(
        "id:chat-drop-zone",
        vec![format!("file://{}", notes.display())],
    )
    .unwrap();
    app.wait_for("id:chat-pending-attachments").unwrap();
    app.type_text("id:chat-composer-input", "Read this")
        .unwrap();
    std::fs::remove_file(&notes).unwrap();
    app.press("id:chat-send-btn").unwrap();
    app.wait_for_within("id:chat-send-refusal", WAIT).unwrap();
    wait_refused(
        &mut app,
        "Couldn't read notes.txt: No such file or directory (os error 2). Remove it to send your message.",
    );
    assert_eq!(saved_chats(&db_path), 0);
    assert!(app.screen().matches("id:chat-pending-attachment").unwrap());

    app.press("role:button[Remove notes.txt]").unwrap();
    wait_not_refused(&mut app);
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "Claude getting the message", || {
        fake.prompt_texts()
            .iter()
            .any(|text| text.contains("Read this"))
    });
}

// ---- Frozen chats and chats that need sign-in (BRUK-104) ------------------------------------

/// The id of the one chat the app at `db_path` has saved.
fn only_chat_id(db_path: &Path) -> String {
    factory_store::flush_chat_saves();
    let chats = ProjectDatabase::open(db_path)
        .unwrap()
        .list_chat_sessions()
        .unwrap();
    assert_eq!(chats.len(), 1, "one chat saved");
    chats[0].id.clone()
}

/// Sends `text` in the open chat, and waits until `fake` has had `prompts` prompts and the
/// reply has ended.
fn send_and_wait(app: &mut App, fake: &Fake, text: &str, prompts: usize) {
    app.wait_for_within("id:chat-composer-input", WAIT).unwrap();
    app.type_text("id:chat-composer-input", text).unwrap();
    app.press("id:chat-send-btn").unwrap();
    wait_until(app, "the agent getting the message", || {
        let sent = fake.prompt_texts();
        sent.len() == prompts && sent.last().is_some_and(|last| last.contains(text))
    });
    app.wait_for_within("id:chat-send-btn", WAIT).unwrap();
}

/// Waits until the open chat `chat_id` shows `label` ("Frozen", "Needs sign-in") in its header
/// and its chat list row, with a banner saying `message` in place of its composer, and its
/// transcript still there.
fn wait_locked(app: &mut App, chat_id: &str, label: &str, message: &str) {
    app.wait_for_within(message, WAIT).unwrap();
    let screen = app.screen();
    assert!(screen.matches("id:chat-locked-banner").unwrap());
    assert!(
        screen
            .matches(&format!("id:chat-locked-pill >> text:{label}"))
            .unwrap()
    );
    assert!(
        screen
            .matches(&format!("id:chat-row-{chat_id}-locked >> text:{label}"))
            .unwrap()
    );
    assert!(!screen.matches("id:chat-composer-input").unwrap());
    assert!(!screen.matches("id:chat-send-btn").unwrap());
    assert!(screen.shows("Hello there"));
    assert!(screen.shows("Hello without broken."));
}

/// Waits until the open chat `chat_id` takes messages again, marked neither in its header nor
/// in the chat list.
fn wait_unlocked(app: &mut App, chat_id: &str) {
    app.wait_for_within("id:chat-composer-input", WAIT).unwrap();
    app.wait_for_gone("id:chat-locked-banner", WAIT).unwrap();
    let screen = app.screen();
    assert!(!screen.matches("id:chat-locked-pill").unwrap());
    assert!(
        !screen
            .matches(&format!("id:chat-row-{chat_id}-locked"))
            .unwrap()
    );
}

/// Checks Claude again from its page in Settings › Providers until the page says `found`, then
/// closes Preferences.
fn check_claude_again(app: &mut App, found: &str) {
    open_provider_settings(app);
    app.wait_for_within(CHECK, WAIT).unwrap();
    press_for(app, CHECK, found);
    app.press_window_close("preferences").unwrap();
}

/// Signs Claude out on its page in Settings › Providers, waits until the check after it is saved,
/// and closes Preferences.
fn sign_claude_out(app: &mut App, db_path: &Path) {
    open_provider_settings(app);
    app.wait_for_within("id:prefs-claude-module-sign-out", WAIT)
        .unwrap();
    app.open_alert("id:prefs-claude-module-sign-out");
    app.choose_alert("Sign Out");
    app.wait_for_within("Signed out of Claude.", WAIT).unwrap();
    wait_until(app, "saving the check after signing out", || {
        matches!(
            saved_check(db_path),
            Some(AgentModuleCheck::SignedOut { .. })
        )
    });
    app.press_window_close("preferences").unwrap();
}

/// A chat whose agent's module is turned off freezes where it is open: its transcript stays, its
/// composer gives way to a banner naming the module with Open Modules and Start Fresh, and the
/// chat list marks it. Turned back on, it goes on without being opened again. Start Fresh opens a
/// new chat with an agent that can run, and leaves the frozen one as it is.
#[test]
fn a_chat_freezes_while_its_agents_module_is_off_and_goes_on_once_its_back_on() {
    let claude = Fake::ready();
    let codex = Fake::ready_as("codex", "Codex");
    let _modules = with_fakes(&[&claude, &codex]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("frozen-module");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(
        &db_path,
        &[
            AgentProviderId::from_static("claude"),
            AgentProviderId::from_static("codex"),
        ],
    );
    let mut app = start_with_db(db_path.clone());
    open_chats_for(&mut app, "frozen-module", &repo_dir);
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    send_and_wait(&mut app, &claude, "Hello there", 1);
    let chat_id = only_chat_id(&db_path);

    let frozen = "Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules, so this chat is frozen. Turn the module on to keep chatting, or start fresh.";
    switch_agent_module(&mut app, "claude", "Claude", false);
    wait_locked(&mut app, &chat_id, "Frozen", frozen);
    assert!(app.screen().matches("id:chat-start-fresh").unwrap());
    // Open Modules goes where it's turned back on.
    app.press("id:chat-locked-open-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-claude", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();

    switch_agent_module(&mut app, "claude", "Claude", true);
    wait_unlocked(&mut app, &chat_id);
    send_and_wait(&mut app, &claude, "Still there?", 2);

    // Off again, Start Fresh opens a new chat in the project with Codex, which can run.
    switch_agent_module(&mut app, "claude", "Claude", false);
    wait_locked(&mut app, &chat_id, "Frozen", frozen);
    app.press("id:chat-start-fresh").unwrap();
    app.wait_for_within("id:chat-new-provider-codex", WAIT)
        .unwrap();
    assert!(
        app.screen()
            .matches(&format!("id:chat-row-{chat_id}-locked"))
            .unwrap()
    );
    send_and_wait(&mut app, &codex, "Fresh start", 1);
    assert_eq!(claude.prompt_texts().len(), 2);
}

#[test]
fn simultaneous_chats_keep_their_homes_and_logins_when_one_account_is_removed() {
    let fake = Fake::ready();
    fake.script(|turn| {
        if turn.text.contains("Hold Personal") {
            turn.hold();
        }
        turn.reply("Answer");
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("concurrent-chats");
    std::fs::create_dir_all(&repo).unwrap();
    let claude = AgentProviderId::from_static("claude");
    let mut prefs = factory_core::AppPreferences::empty();
    let personal = prefs.add_named_agent_account(&claude, "Personal").unwrap();
    let work = prefs.add_named_agent_account(&claude, "Work").unwrap();
    fake.state().seed_keys = [
        (personal.clone(), "fake-personal-key"),
        (work.clone(), "fake-work-key"),
    ]
    .into();
    let db = ProjectDatabase::open(&db_path).unwrap();
    db.save_preferences(&prefs).unwrap();
    let mut app = start_with_db(db_path.clone());
    wait_until(&mut app, "both logins checked", || {
        all_accounts_ready(&db.load_preferences().unwrap().unwrap())
    });
    open_chats_for(&mut app, "concurrent-chats", &repo);
    app.type_text("id:chat-composer-input", "Hold Personal")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "Personal waiting in the adapter", || {
        fake.state().turn_held
    });
    let first = only_chat_id(&db_path);
    app.type_text("id:chat-composer-input", "Queued for Personal")
        .unwrap();
    app.submit("id:chat-composer-input").unwrap();

    app.press("id:chat-new-btn").unwrap();
    press_for(&mut app, "id:chat-new-account", "role:option[Work]");
    app.press("role:option[Work]").unwrap();
    send_and_wait(&mut app, &fake, "Only Work", 2);
    assert!(
        fake.state().turn_held,
        "the Work turn must overlap Personal"
    );
    let sessions = fake.state().sessions.clone();
    assert_eq!(sessions[0].account, personal);
    assert_eq!(sessions[1].account, work);
    assert_ne!(sessions[0].id, sessions[1].id);
    let home = |session: &OpenedSession| session.ctx.account_data_dir().unwrap();
    let key = |session: &OpenedSession| {
        session
            .ctx
            .secrets()
            .get(KEPT_KEY)
            .unwrap()
            .map(|k| k.expose().to_owned())
    };
    assert_ne!(home(&sessions[0]), home(&sessions[1]));
    assert_eq!(key(&sessions[0]).as_deref(), Some("fake-personal-key"));
    assert_eq!(key(&sessions[1]).as_deref(), Some("fake-work-key"));

    open_provider_settings(&mut app);
    app.wait_for("role:tab[Personal]").unwrap();
    app.press("role:tab[Personal]").unwrap();
    app.open_alert("id:prefs-claude-remove");
    app.choose_alert("Remove");
    wait_until(&mut app, "only Personal's key gone", || {
        key(&sessions[0]).is_none()
    });
    app.press_window_close("preferences").unwrap();
    fake.state().release_turn = true;
    wait_until(&mut app, "Personal released", || !fake.state().turn_held);
    app.wait_for(&format!("id:chat-row-{first}-locked"))
        .unwrap();
    send_and_wait(&mut app, &fake, "Work follow-up", 3);
    let resumed = fake.state().sessions.last().unwrap().clone();
    assert_eq!(resumed.account, work);
    assert_eq!(resumed.resumed.as_ref(), Some(&sessions[1].id));
    assert_eq!(home(&resumed), home(&sessions[1]));
    assert_eq!(key(&resumed).as_deref(), Some("fake-work-key"));
    app.press(&format!("id:chat-row-{first}")).unwrap();
    app.wait_for("id:chat-locked-banner").unwrap();
    assert!(!app.screen().matches("id:chat-send-btn").unwrap());
    assert!(
        fake.prompt_texts()
            .iter()
            .all(|p| !p.contains("Queued for Personal"))
    );
}

#[test]
fn named_chats_keep_the_original_login_and_session_after_a_default_change() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("two-chats");
    std::fs::create_dir_all(&repo).unwrap();
    let claude = AgentProviderId::from_static("claude");
    let mut prefs = factory_core::AppPreferences::empty();
    prefs.add_agent_account(&claude);
    prefs.rename_agent_account("claude", "Personal").unwrap();
    let work = prefs.add_named_agent_account(&claude, "Work").unwrap();
    ProjectDatabase::open(&db_path)
        .unwrap()
        .save_preferences(&prefs)
        .unwrap();
    let mut app = start_with_db(db_path.clone());
    wait_until(&mut app, "both accounts ready", || {
        ProjectDatabase::open(&db_path)
            .unwrap()
            .load_preferences()
            .unwrap()
            .is_some_and(|p| all_accounts_ready(&p))
    });
    open_chats_for(&mut app, "two-chats", &repo);
    send_and_wait(&mut app, &fake, "Personal message", 1);
    let first = only_chat_id(&db_path);
    app.press("id:chat-new-btn").unwrap();
    press_for(&mut app, "id:chat-new-account", "role:option[Work]");
    app.press("role:option[Work]").unwrap();
    send_and_wait(&mut app, &fake, "Work message", 2);
    open_provider_settings(&mut app);
    app.wait_for("role:tab[Work]").unwrap();
    app.press("role:tab[Work]").unwrap();
    app.press("id:prefs-account-default").unwrap();
    app.press_window_close("preferences").unwrap();
    app.press(&format!("id:chat-row-{first}")).unwrap();
    send_and_wait(&mut app, &fake, "Personal follow-up", 3);
    factory_store::flush_chat_saves();
    let saved = ProjectDatabase::open(&db_path)
        .unwrap()
        .list_chat_sessions()
        .unwrap();
    assert!(
        saved
            .iter()
            .any(|c| c.account_id.as_deref() == Some(work.as_str()))
    );
    assert!(
        saved
            .iter()
            .any(|c| c.id == first && c.account_id.as_deref() == Some("claude"))
    );
    let state = fake.state();
    assert_eq!(state.sessions.len(), 3);
    assert_eq!(state.sessions[0].account, "claude");
    assert_eq!(state.sessions[1].account, work);
    assert_eq!(state.sessions[2].account, "claude");
    assert_eq!(
        state.sessions[2].resumed.as_ref(),
        Some(&state.sessions[0].id)
    );
    assert_ne!(state.sessions[1].id, state.sessions[0].id);
}

/// Reusing a provider and nickname never revives a removed login's conversation.
#[test]
fn a_chat_stays_frozen_after_an_account_is_removed_and_recreated() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("frozen-removed");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "frozen-removed", &repo_dir);
    send_and_wait(&mut app, &fake, "Hello there", 1);
    let chat_id = only_chat_id(&db_path);

    open_provider_settings(&mut app);
    app.wait_for_within("id:prefs-claude-remove", WAIT).unwrap();
    app.open_alert("id:prefs-claude-remove");
    app.choose_alert("Remove");
    app.wait_for_within("No agents yet", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    let message = "The original Claude account is unavailable. Restore access to the original account or start a fresh chat.";
    wait_locked(&mut app, &chat_id, "Frozen", message);
    assert!(app.screen().matches("id:chat-start-fresh").unwrap());
    app.press_key("mod+,").unwrap();
    app.press("role:button[Add Account]").unwrap();
    app.press("role:menuitem[Add Claude]").unwrap();
    app.wait_for_within("Added Claude.", WAIT).unwrap();
    app.press_window_close("preferences").unwrap();
    wait_locked(&mut app, &chat_id, "Frozen", message);
    assert_eq!(fake.prompt_texts().len(), 1);
}

/// A chat whose model its agent's module stops listing freezes, offering only Start Fresh, which
/// keeps the agent with its default model; listed again, the chat goes on.
#[test]
fn a_chat_freezes_once_its_agent_stops_listing_its_model_and_goes_on_once_its_listed_again() {
    let both = || {
        vec![
            SelectChoice::new("fake-model-9", "Fake Model 9"),
            SelectChoice::new("fake-model-8", "Fake Model 8"),
        ]
    };
    let fake = Fake::ready();
    fake.state().models = both();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("frozen-model");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "frozen-model", &repo_dir);
    press_for(&mut app, "id:chat-new-model", "role:option[Fake Model 9]");
    app.press("role:option[Fake Model 9]").unwrap();
    app.wait_for_gone("role:option[Fake Model 9]", WAIT)
        .unwrap();
    send_and_wait(&mut app, &fake, "Hello there", 1);
    let chat_id = only_chat_id(&db_path);

    let verified = "Verified Claude 1.2.0, signed in as me@example.com.";
    let frozen = "Claude no longer offers the model fake-model-9 this chat uses, so it is frozen. Start fresh to go on with a model it offers.";
    fake.state().models = vec![SelectChoice::new("fake-model-8", "Fake Model 8")];
    check_claude_again(&mut app, verified);
    wait_locked(&mut app, &chat_id, "Frozen", frozen);
    // Nothing but Start Fresh: no module or agent to bring back.
    assert!(app.screen().matches("id:chat-start-fresh").unwrap());
    assert!(!app.screen().matches("id:chat-locked-open-modules").unwrap());
    assert!(!app.screen().matches("id:chat-locked-add-agent").unwrap());

    fake.state().models = both();
    check_claude_again(&mut app, verified);
    wait_unlocked(&mut app, &chat_id);

    // Gone again, Start Fresh keeps Claude, which can still run.
    fake.state().models = vec![SelectChoice::new("fake-model-8", "Fake Model 8")];
    check_claude_again(&mut app, verified);
    wait_locked(&mut app, &chat_id, "Frozen", frozen);
    app.press("id:chat-start-fresh").unwrap();
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    assert!(!app.screen().shows("Fake Model 9"));
    send_and_wait(&mut app, &fake, "Fresh start", 2);
}

/// A chat whose agent is signed out needs sign-in: its composer is locked, and its banner offers
/// only Claude's page, where signing in gives the chat back while it's open. Opening a chat that
/// needs sign-in checks the agent again, since the last check may be out of date. An agent that
/// isn't installed needs sign-in too, offering to install it.
#[test]
fn a_chat_needs_sign_in_while_its_agent_is_signed_out_and_goes_on_once_its_signed_in() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("needs-sign-in");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "needs-sign-in", &repo_dir);
    send_and_wait(&mut app, &fake, "Hello there", 1);
    let chat_id = only_chat_id(&db_path);

    let needs = "Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to keep chatting.";
    sign_claude_out(&mut app, &db_path);
    wait_locked(&mut app, &chat_id, "Needs sign-in", needs);
    assert!(!app.screen().matches("id:chat-start-fresh").unwrap());
    assert!(
        app.screen()
            .matches("id:chat-locked-open-agent >> text:Sign In")
            .unwrap()
    );

    // Sign In opens Claude's page; signing in there gives the chat back while it's open.
    app.press("id:chat-locked-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    wait_unlocked(&mut app, &chat_id);
    send_and_wait(&mut app, &fake, "Signed in again", 2);

    // Signed out again, then back in outside Bruk: opening the chat checks Claude again, and the
    // chat goes on.
    sign_claude_out(&mut app, &db_path);
    wait_locked(&mut app, &chat_id, "Needs sign-in", needs);
    fake.state().account = Some("me@example.com".to_owned());
    let calls = fake.state().status_calls;
    app.press("id:chat-new-btn").unwrap();
    app.wait_for_gone("id:chat-locked-banner", WAIT).unwrap();
    press_for(
        &mut app,
        &format!("id:chat-row-{chat_id}"),
        "Claude · 2 messages",
    );
    wait_until(&mut app, "checking Claude again as the chat opens", || {
        fake.state().status_calls > calls
    });
    wait_unlocked(&mut app, &chat_id);

    // A sign-in that can't work: the banner says why, as Claude's page does.
    let problem = "Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page.";
    fake.state().sign_in_problem = Some(problem.to_owned());
    check_claude_again(
        &mut app,
        &format!("Found Claude 1.2.0, but it needs signing in. {problem}"),
    );
    wait_locked(
        &mut app,
        &chat_id,
        "Needs sign-in",
        &format!(
            "Claude isn't signed in. {problem} Sign in on its page in Settings \u{203a} Providers to keep chatting."
        ),
    );
    fake.state().sign_in_problem = None;
    check_claude_again(
        &mut app,
        "Verified Claude 1.2.0, signed in as me@example.com.",
    );
    wait_unlocked(&mut app, &chat_id);

    // Not installed, it needs sign-in too, offering to install it.
    fake.state().installed = None;
    check_claude_again(&mut app, "Claude isn\u{2019}t installed.");
    wait_locked(
        &mut app,
        &chat_id,
        "Needs sign-in",
        "Claude isn't installed. Install it on its page in Settings \u{203a} Providers to keep chatting.",
    );
    assert!(
        app.screen()
            .matches("id:chat-locked-open-agent >> text:Install")
            .unwrap()
    );
    fake.state().installed = Some("1.2.0".to_owned());
    check_claude_again(
        &mut app,
        "Verified Claude 1.2.0, signed in as me@example.com.",
    );
    wait_unlocked(&mut app, &chat_id);
}

/// A chat turn that finds Claude signed out (BRUK-117), though its last check said it was ready,
/// freezes the chat as needing sign-in at once, before the check it starts has answered, and
/// Claude counts as signed out everywhere: a workflow with a Claude step is held back. Signed in
/// again, the chat goes on.
#[test]
fn a_chat_turn_that_finds_its_agent_signed_out_freezes_it_and_holds_back_its_workflows_at_once() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("found-signed-out");
    write_held_workflow(&repo_dir, "review-it", false, None);
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "found-signed-out", &repo_dir);
    send_and_wait(&mut app, &fake, "Hello there", 1);
    let chat_id = only_chat_id(&db_path);

    // Signed out in another app: nothing has checked Claude since. The check the failed turn
    // starts waits, so what freezes the chat is the turn itself.
    {
        let mut state = fake.state();
        state.login_gone = true;
        state.hold_next_status = true;
    }
    let calls = fake.state().status_calls;
    app.type_text("id:chat-composer-input", "Still there?")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    let needs = "Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to keep chatting.";
    wait_locked(&mut app, &chat_id, "Needs sign-in", needs);
    assert_eq!(fake.prompt_texts().len(), 2);
    wait_until(&mut app, "checking Claude again", || {
        fake.state().status_calls > calls
    });
    assert!(fake.state().holding, "the check hasn't answered yet");
    assert!(matches!(
        saved_check(&db_path),
        Some(AgentModuleCheck::SignedOut { version, .. }) if version == "1.2.0"
    ));
    // A workflow with a Claude step is held back too. The fake holds the check, parked, so the
    // press doesn't wait for it.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-review-it-held", WAIT)
        .unwrap();
    // The check finds it signed out as well.
    fake.state().release_status = true;
    wait_until(&mut app, "the check answering", || !fake.state().holding);
    assert!(matches!(
        saved_check(&db_path),
        Some(AgentModuleCheck::SignedOut { .. })
    ));

    // Signed in again, the chat goes on.
    app.press("id:sidebar-chats-1").unwrap();
    press_for(
        &mut app,
        &format!("id:chat-row-{chat_id}"),
        "id:chat-locked-open-agent",
    );
    app.press("id:chat-locked-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    wait_unlocked(&mut app, &chat_id);
    send_and_wait(&mut app, &fake, "Signed in again", 3);
}

// ---- Workflow runs held before a step (BRUK-105) ---------------------------------------------

/// Writes the workflow `id` to `repo_dir`: a shell step that prints "built", a gate when `gate`,
/// Claude reviewing what the shell step printed (with `model`, when set), and a shell step after
/// it. It takes an issue, which it doesn't need, so intake can run it for one.
fn write_held_workflow(repo_dir: &Path, id: &str, gate: bool, model: Option<&str>) {
    let dir = repo_dir.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    let next = if gate { "Check" } else { "Review" };
    let gate = if gate {
        "  Check:\n    invoke: {id: check, src: bruk.gate, input: {prompt: 'Go on to the review?'}, onDone: {target: Review}}\n"
    } else {
        ""
    };
    let model = model
        .map(|model| format!("        model: {model}\n"))
        .unwrap_or_default();
    std::fs::write(
        dir.join(format!("{id}.yaml")),
        format!(
            r##"id: {id}
meta: {{bruk: {{name: {id}, inputs: {{issue: {{type: issue}}}}}}}}
initial: Build
states:
  Build:
    invoke: {{id: build, src: bruk.shell, input: {{command: echo built}}, onDone: {{target: {next}}}}}
{gate}  Review:
    invoke:
      id: review
      src: bruk.agent
      input:
        provider: claude
{model}        prompt: "Review {{{{ steps.build.output }}}}"
      onDone: {{target: After}}
  After:
    invoke: {{id: after, src: bruk.shell, input: {{command: echo after}}, onDone: {{target: done}}}}
  done: {{type: final}}
"##
        ),
    )
    .unwrap();
}

/// Writes the workflow `id` to `repo_dir`, one Claude step that needs the MCP servers `slow`,
/// `stuck` and `ok`, and the MCP file that defines them.
fn write_mcp_workflow(repo_dir: &Path, id: &str) {
    let dir = repo_dir.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        repo_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"slow":{"command":"sleep"},"stuck":{"command":"cat"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join(format!("{id}.yaml")),
        format!(
            r##"id: {id}
meta: {{bruk: {{name: {id}}}}}
initial: Look
states:
  Look:
    invoke:
      id: look
      src: bruk.agent
      input: {{provider: claude, prompt: Look it up, mcp: [slow, stuck, ok]}}
      onDone: {{target: done}}
  done: {{type: final}}
"##
        ),
    )
    .unwrap();
}

/// Links the repository at `repo_dir` as the project `name`.
fn link_project(app: &mut App, name: &str, repo_dir: &Path) {
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", name).unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for(&format!("Registered project '{name}'"))
        .unwrap();
}

#[test]
fn a_local_feature_starts_from_a_brief_without_a_tracker_or_project_workflow() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("labels");
    init_repo(&repo);
    let mut app = start_with_claude(temp.path().join("factory.db"));
    link_project(&mut app, "labels", &repo);
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-row-local-feature").unwrap();
    app.press("id:wfo-row-local-feature").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-input-feature").unwrap();
    assert_eq!(
        app.screen()
            .input_text("id:wfo-run-input-test_command")
            .unwrap(),
        Some("cargo test --workspace")
    );
    app.type_text("id:wfo-run-input-feature", "Normalize label spacing")
        .unwrap();
    app.press("id:wfo-run-start").unwrap();
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    app.wait_for("text:/Normalize label spacing/").unwrap();
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

/// Starts a run of the workflow `id` with Run… on the Workflows page, which opens the run view.
fn start_run(app: &mut App, id: &str) {
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within(&format!("id:wfo-row-{id}"), WAIT)
        .unwrap();
    app.press(&format!("id:wfo-row-{id}")).unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("id:wfo-run-start").unwrap();
    app.press("id:wfo-run-start").unwrap();
}

/// Waits until the run view shows its run held as `state` ("Frozen", "Needs sign-in"), saying
/// `message`, with its pill saying `pill` and no way to steer it.
fn wait_held(app: &mut App, state: &str, message: &str) {
    app.wait_for_within(message, WAIT).unwrap();
    let screen = app.screen();
    assert!(
        screen
            .matches(&format!("id:wf-held-banner >> text:{state}"))
            .unwrap()
    );
    assert!(
        screen
            .matches(&format!("id:run-footer-summary >> text:{state}"))
            .unwrap()
    );
    assert!(!screen.matches("id:wf-run-steer-input").unwrap());
}

/// Waits until the held run the run view shows can go on, then resumes it and waits until it has
/// finished all `steps` steps.
fn resume_and_finish(app: &mut App, message: &str, workflow: &str, steps: usize) {
    app.wait_for_within(message, WAIT).unwrap();
    assert!(app.screen().matches("id:wf-held-restart-fresh").unwrap());
    // Turning an agent's module back on, or signing the agent in, checks it again, and the check
    // can answer after the banner says the run can go on. Its answer leaves Resume in place when
    // the banner says the same (BRUK-256), so a press as it lands goes to it.
    app.press_now("id:wf-held-resume").unwrap();
    app.wait_for_within(&format!("Completed '{workflow}' ({steps} steps)"), WAIT)
        .unwrap();
    app.wait_for_gone("id:wf-held-banner", WAIT).unwrap();
}

/// The run the app at `db_path` saved as run `number`.
fn saved_run(db_path: &Path, number: u32) -> factory_storage::PersistedWorkflowRun {
    ProjectDatabase::open(db_path)
        .unwrap()
        .list_all_workflow_runs()
        .unwrap()
        .into_iter()
        .find(|run| run.run_number == number)
        .unwrap_or_else(|| panic!("run #{number} is saved"))
}

/// A workflow with a step whose agent's module is turned off starts no run (BRUK-106): the
/// Workflows page marks it Frozen, naming the step and what to fix, with Run… unavailable,
/// and so does the workflow editor, and nothing runs or is saved. Once the module is back on, it
/// runs.
#[test]
fn a_workflow_whose_agents_module_is_off_starts_no_run_until_its_back_on() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-start");
    write_held_workflow(&repo_dir, "review-it", false, None);
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "held-start", &repo_dir);

    switch_agent_module(&mut app, "claude", "Claude", false);
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-review-it-held", WAIT)
        .unwrap();
    app.press("id:wfo-row-review-it").unwrap();
    let frozen = "Step 'Review' can't run: Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules. Turn the module on to run this workflow.";
    app.wait_for_within(frozen, WAIT).unwrap();
    let screen = app.screen();
    assert!(
        screen
            .matches("id:wfo-row-review-it-held >> text:Frozen")
            .unwrap()
    );
    assert!(screen.matches("id:wfo-held-banner >> text:Frozen").unwrap());
    assert!(screen.matches("id:wfo-held-open-modules").unwrap());
    assert!(!screen.enabled("id:wfo-inspector-run").unwrap());

    // The workflow editor says so too, and its Run… waits.
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for_within("id:wfe-held-banner", WAIT).unwrap();
    assert!(app.screen().shows(frozen));
    assert!(!app.screen().enabled("id:wfe-header-run").unwrap());
    app.press("id:wfe-header-back").unwrap();
    assert!(fake.prompt_texts().is_empty());
    assert!(
        ProjectDatabase::open(&db_path)
            .unwrap()
            .list_all_workflow_runs()
            .unwrap()
            .is_empty(),
        "no run was started"
    );

    // Back on, the Workflows page marks it no more, and it runs.
    switch_agent_module(&mut app, "claude", "Claude", true);
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-review-it", WAIT).unwrap();
    app.wait_for_gone("id:wfo-row-review-it-held", WAIT)
        .unwrap();
    start_run(&mut app, "review-it");
    app.wait_for_within("Completed 'review-it' (3 steps)", WAIT)
        .unwrap();
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    assert_eq!(
        saved_run(&db_path, 1).status,
        factory_core::RunExecutionState::Succeeded
    );
}

/// A run whose agent ahead has its module turned off while the run waits at a gate stops before
/// that agent's step, frozen, keeping what its first step did. With the module back on, Resume
/// goes on from the agent's step, with what the first step printed, and the run finishes without
/// running its first step again.
#[test]
fn a_run_stops_before_a_step_whose_module_is_turned_off_and_goes_on_once_its_back_on() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-midway");
    write_held_workflow(&repo_dir, "review-it", true, None);
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "held-midway", &repo_dir);
    // The module host starting, and Claude's check at launch once it has, can land as the
    // Workflows page opens, each drawing it again, so a press as one landed went to a row or a
    // Run… that had just gone. The presses that start the run wait for them to land.
    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    switch_agent_module(&mut app, "claude", "Claude", false);
    // Opening Settings checks Claude again, and the check can answer once the module is off and
    // Settings has closed. Its answer leaves Approve in place (BRUK-256), so a press as it lands
    // goes to it.
    app.press_now("id:wf-approve-gate-btn").unwrap();
    wait_held(
        &mut app,
        "Frozen",
        "Stopped before step 'Review': Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules. Turn the module on to resume, or restart fresh.",
    );
    app.press_key("mod+2").unwrap();
    app.wait_for("id:rp-route-stop-0 >> text:Done").unwrap();
    assert!(fake.prompt_texts().is_empty());
    let held = ProjectDatabase::open(&db_path)
        .unwrap()
        .list_held_workflow_runs()
        .unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].1.before_step.title, "Review");
    // The run's end lands after its banner shows: it says on the status line how the run
    // stopped, and draws the run view again, Restart Fresh with it. A press before then went to a
    // Restart Fresh that had just gone, or had what it said replaced, so wait for the end first.
    app.wait_for_within(
        "id:status-line >> text:Frozen before step 'Review': Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules",
        WAIT,
    )
    .unwrap();
    // Restart Fresh starts no new run while the workflow can't run (BRUK-106): it says why,
    // and the frozen run stays as it is.
    app.press("id:wf-held-restart-fresh").unwrap();
    app.wait_for_within("Review accounts", WAIT).unwrap();
    app.wait_for_within(
        "id:manual-start-dialog >> text:/Fake Claude module, which is turned off/",
        WAIT,
    )
    .unwrap();
    assert!(!app.screen().matches("role:button[Run Once]").unwrap());
    app.press("id:manual-start-dialog >> role:button[Cancel]")
        .unwrap();
    assert!(app.screen().matches("id:wf-held-banner").unwrap());
    assert_eq!(
        ProjectDatabase::open(&db_path)
            .unwrap()
            .list_all_workflow_runs()
            .unwrap()
            .len(),
        1,
        "no run was started"
    );

    switch_agent_module(&mut app, "claude", "Claude", true);
    resume_and_finish(
        &mut app,
        "Everything this run needs is reachable again. Resume to go on from step 'Review', or restart it fresh.",
        "review-it",
        4,
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    let run = saved_run(&db_path, 1);
    assert_eq!(run.status, factory_core::RunExecutionState::Succeeded);
    assert!(
        run.view
            .steps
            .iter()
            .all(|step| step.status == factory_core::RunStepStatus::Done)
    );
}

/// Restart Fresh on a frozen run starts a new run of the workflow with the same task, which runs
/// from its first step, and stops the frozen one, which keeps what it had done.
#[test]
fn restart_fresh_starts_a_new_run_and_stops_the_frozen_one() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-fresh");
    write_held_workflow(&repo_dir, "review-it", true, None);
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "held-fresh", &repo_dir);

    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    switch_agent_module(&mut app, "claude", "Claude", false);
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for_within("id:wf-held-banner", WAIT).unwrap();
    switch_agent_module(&mut app, "claude", "Claude", true);
    app.wait_for_within("id:wf-held-resume", WAIT).unwrap();

    app.press("id:wf-held-restart-fresh").unwrap();
    // The new run starts from its first step and waits at its gate.
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    assert!(crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #2"));
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for_within("Completed 'review-it' (4 steps)", WAIT)
        .unwrap();
    assert_eq!(fake.prompt_texts(), ["Review built"]);

    let frozen = saved_run(&db_path, 1);
    assert_eq!(frozen.status, factory_core::RunExecutionState::Stopped);
    assert_eq!(
        frozen.summary,
        "Stopped 'review-it': restarted fresh as run #2"
    );
    assert_eq!(
        frozen.view.steps[0].status,
        factory_core::RunStepStatus::Done
    );
    assert_eq!(
        saved_run(&db_path, 2).status,
        factory_core::RunExecutionState::Succeeded
    );
}

/// A run whose agent stops listing the model a step ahead uses stops before that step, frozen;
/// once the agent lists it again, Resume goes on.
#[test]
fn a_run_stops_before_a_step_whose_model_its_agent_stops_listing() {
    let both = || {
        vec![
            SelectChoice::new("fake-model-9", "Fake Model 9"),
            SelectChoice::new("fake-model-8", "Fake Model 8"),
        ]
    };
    let fake = Fake::ready();
    fake.state().models = both();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-model");
    write_held_workflow(&repo_dir, "review-it", true, Some("fake-model-9"));
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    link_project(&mut app, "held-model", &repo_dir);

    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    let verified = "Verified Claude 1.2.0, signed in as me@example.com.";
    fake.state().models = vec![SelectChoice::new("fake-model-8", "Fake Model 8")];
    check_claude_again(&mut app, verified);
    app.press("id:wf-approve-gate-btn").unwrap();
    wait_held(
        &mut app,
        "Frozen",
        "Stopped before step 'Review': Claude no longer offers the model fake-model-9. Resume once it offers the model again, or restart fresh with a model it offers.",
    );
    // Nothing gives back a model the agent no longer lists.
    assert!(!app.screen().matches("id:wf-held-open-modules").unwrap());
    assert!(fake.prompt_texts().is_empty());

    fake.state().models = both();
    check_claude_again(&mut app, verified);
    resume_and_finish(
        &mut app,
        "Everything this run needs is reachable again. Resume to go on from step 'Review', or restart it fresh.",
        "review-it",
        4,
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
}

/// A run whose agent ahead is signed out stops before its step and needs sign-in: it offers only
/// the agent's page (and Stop Run), neither Resume nor Restart Fresh. Signed in there, it can be
/// resumed, and it goes on.
#[test]
fn a_run_needs_sign_in_before_a_step_whose_agent_is_signed_out_and_goes_on_once_signed_in() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-sign-in");
    write_held_workflow(&repo_dir, "review-it", true, None);
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    link_project(&mut app, "held-sign-in", &repo_dir);

    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    sign_claude_out(&mut app, &db_path);
    app.press("id:wf-approve-gate-btn").unwrap();
    wait_held(
        &mut app,
        "Needs sign-in",
        "Stopped before step 'Review': Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to resume.",
    );
    let screen = app.screen();
    assert!(!screen.matches("id:wf-held-resume").unwrap());
    assert!(!screen.matches("id:wf-held-restart-fresh").unwrap());
    assert!(screen.matches("id:wf-held-stop").unwrap());
    assert!(
        screen
            .matches("id:wf-held-open-agent >> text:Sign In")
            .unwrap()
    );
    assert!(
        screen
            .matches("id:sidebar-workflows-1 >> text:1 needs sign-in")
            .unwrap()
    );
    assert_eq!(
        saved_run(&db_path, 1).status,
        factory_core::RunExecutionState::NeedsSignIn
    );

    // Sign In opens Claude's page; signed in there, the run can go on.
    app.press("id:wf-held-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    resume_and_finish(
        &mut app,
        "Everything this run needs is reachable again. Resume to go on from step 'Review', or restart it fresh.",
        "review-it",
        4,
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
}

/// A step whose turn finds Claude signed out (BRUK-117) holds its run at that step as needing
/// sign-in, rather than failing it, offering only Claude's page and Stop Run. Signed in there,
/// Retry Step runs the step again, and the run finishes.
#[test]
fn a_run_whose_step_finds_its_agent_signed_out_waits_at_it_and_retries_it_once_signed_in() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-at-sign-in");
    write_held_workflow(&repo_dir, "review-it", false, None);
    let mut app = start_with_claude(db_path.clone());
    wait_for_claude_check(&mut app, |check| *check == ready_as("me@example.com"));
    link_project(&mut app, "held-at-sign-in", &repo_dir);

    // Signed out in another app: the run starts, and finds out at its Claude step.
    fake.state().login_gone = true;
    start_run(&mut app, "review-it");
    wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::NeedsSignIn);
    wait_held(
        &mut app,
        "Needs sign-in",
        "Step 'Review' stopped: Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to retry the step.",
    );
    let screen = app.screen();
    assert!(!screen.matches("id:wf-held-retry-step").unwrap());
    assert!(!screen.matches("id:wf-held-restart-fresh").unwrap());
    assert!(screen.matches("id:wf-held-stop").unwrap());
    assert!(
        screen
            .matches("id:wf-held-open-agent >> text:Sign In")
            .unwrap()
    );
    // Held, its view can be rebuilt from the events saved as it went (BRUK-165).
    assert_view_rebuilds_from_history(&mut app, &db_path, &saved_run(&db_path, 1));
    // The turn counted Claude as signed out at once and had it checked again. That check's
    // answer leaves the banner as it is (BRUK-256), so Sign In, pressed as it lands, still opens
    // Claude's page; signed in there, Retry Step runs the step again.
    app.press_now("id:wf-held-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    app.wait_for_within(
        "Everything this run needs is reachable again. Retry Step runs step 'Review' again, and the steps before it keep their work.",
        WAIT,
    )
    .unwrap();
    assert!(!app.screen().matches("id:wf-held-restart-fresh").unwrap());
    app.press("id:wf-held-retry-step").unwrap();
    wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded);
    assert!(app.screen().shows("Completed 'review-it' (3 steps)"));
    assert!(!app.screen().matches("id:wf-held-banner").unwrap());
    assert_eq!(fake.prompt_texts(), ["Review built", "Review built"]);
    // And so can it once it has gone on and finished: its history has both.
    assert_view_rebuilds_from_history(&mut app, &db_path, &saved_run(&db_path, 1));
}

/// A check of Claude that lands while a run is held at its step, and finds Claude as the run's
/// banner says, leaves the banner's buttons in place (BRUK-256), so Sign In, pressed as it lands,
/// still opens Claude's page.
#[test]
fn a_check_that_finds_the_agent_as_the_held_banner_says_leaves_its_buttons_in_place() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-banner");
    write_held_workflow(&repo_dir, "review-it", false, None);
    let mut app = start_with_claude(db_path.clone());
    wait_for_claude_check(&mut app, |check| *check == ready_as("me@example.com"));
    link_project(&mut app, "held-banner", &repo_dir);

    // Signed out in another app: the run finds out at its Claude step, and the check that starts
    // then waits.
    {
        let mut state = fake.state();
        state.login_gone = true;
        state.hold_next_status = true;
    }
    start_run(&mut app, "review-it");
    wait_held(
        &mut app,
        "Needs sign-in",
        "Step 'Review' stopped: Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to retry the step.",
    );
    wait_until(&mut app, "checking Claude again", || fake.state().holding);

    // The check finds Claude signed out, as the banner says: Sign In and Stop Run stay.
    app.keeps_pressables("id:wf-held-banner", |app| {
        fake.state().release_status = true;
        wait_for_claude_check(app, |check| {
            matches!(check, AgentModuleCheck::SignedOut { .. })
        });
    })
    .unwrap();
    assert!(
        app.screen()
            .matches("id:wf-held-open-agent >> text:Sign In")
            .unwrap()
    );
    app.press_now("id:wf-held-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
}

/// Starts the project `name` at `repo_dir` with Claude checked and ready, and two workflows with a
/// Claude step: `review-it`, which waits at a gate first, and `check-it`, which doesn't. Starts a
/// run of `review-it`, run #1, and leaves it waiting at its gate.
fn start_run_at_gate(fake: &Fake, db_path: &Path, name: &str, repo_dir: &Path) -> App {
    write_held_workflow(repo_dir, "review-it", true, None);
    write_held_workflow(repo_dir, "check-it", false, None);
    let mut app = start_with_claude(db_path.to_path_buf());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(db_path) == Some(ready_as("me@example.com"))
    });
    link_project(&mut app, name, repo_dir);
    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    assert!(fake.prompt_texts().is_empty());
    app
}

/// Starts a run of `check-it`, run #2, whose Claude step finds Claude signed out, and waits until
/// it is held at that step.
fn start_run_that_finds_claude_signed_out(app: &mut App) {
    start_run(app, "check-it");
    wait_held(
        app,
        "Needs sign-in",
        "Step 'Review' stopped: Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to retry the step.",
    );
}

/// Approves run #1's gate, Check, from the Inbox.
fn approve_check_in_inbox(app: &mut App) {
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("label:Select Check", WAIT).unwrap();
    app.press("label:Select Check").unwrap();
    app.wait_for_within("id:inbox-approve-review", WAIT)
        .unwrap();
    app.press("id:inbox-approve-review").unwrap();
}

/// Opens held run #`number` from its Inbox item.
fn open_held_run_from_inbox(app: &mut App, number: u32) {
    app.press("id:sidebar-inbox-btn").unwrap();
    press_for(
        app,
        &format!("label:/^Select Run #{number} /"),
        "id:inbox-held-open-run",
    );
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for_within("id:wf-held-banner", WAIT).unwrap();
}

/// A step that finds Claude signed out holds its own run at once, but no other run until Claude's
/// check confirms it (BRUK-125). Here the auth error passes: while the check hasn't answered, a run
/// waiting at a gate goes on to its Claude step and finishes, and once the check finds Claude signed
/// in, the run whose step found it offers Retry Step, without signing in, and finishes too.
#[test]
fn a_sign_out_the_check_overturns_holds_only_the_run_whose_step_found_it() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("overturned");
    let mut app = start_run_at_gate(&fake, &db_path, "overturned", &repo_dir);

    // Run #2's turn fails with Claude's auth error once, and the check that starts waits.
    {
        let mut state = fake.state();
        state.passing_auth_errors = 1;
        state.hold_next_status = true;
    }
    start_run_that_finds_claude_signed_out(&mut app);
    wait_until(&mut app, "checking Claude again", || fake.state().holding);
    assert!(matches!(
        saved_check(&db_path),
        Some(AgentModuleCheck::SignedOut { .. })
    ));

    // Run #1 isn't held for it: approved, it runs its Claude step and finishes before the check
    // answers. The fake holds the check, parked, so the presses don't wait for it.
    approve_check_in_inbox(&mut app);
    app.wait_for_within("Completed 'review-it' (4 steps)", WAIT)
        .unwrap();
    assert!(fake.state().holding, "the check hasn't answered yet");
    assert_eq!(fake.prompt_texts(), ["Review built", "Review built"]);

    // The check finds Claude signed in: run #2 can retry its step, and finishes.
    fake.state().release_status = true;
    wait_until(&mut app, "the check answering", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_held_run_from_inbox(&mut app, 2);
    app.wait_for_within(
        "Everything this run needs is reachable again. Retry Step runs step 'Review' again, and the steps before it keep their work.",
        WAIT,
    )
    .unwrap();
    app.press("id:wf-held-retry-step").unwrap();
    app.wait_for_within("Completed 'check-it' (3 steps)", WAIT)
        .unwrap();
    app.wait_for_gone("id:wf-held-banner", WAIT).unwrap();
    assert_eq!(fake.prompt_texts().len(), 3);
}

/// A sign-out a step found that Claude's check confirms holds every other run with a Claude step
/// ahead before its next step (BRUK-125), as signing out on Claude's page does, without the run
/// reaching Claude. Signed in again, the run goes on from that step, and the run whose step found
/// it retries its step.
#[test]
fn a_sign_out_the_check_confirms_holds_other_runs_before_their_next_step_until_signed_in() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("confirmed");
    let mut app = start_run_at_gate(&fake, &db_path, "confirmed", &repo_dir);

    // Signed out in another app: run #2's step finds out, and the check after it finds the same,
    // as does checking Claude again from its page.
    let calls = fake.state().status_calls;
    fake.state().login_gone = true;
    start_run_that_finds_claude_signed_out(&mut app);
    wait_until(&mut app, "checking Claude again", || {
        fake.state().status_calls > calls
    });
    check_claude_again(
        &mut app,
        "Found Claude 1.2.0, but it isn\u{2019}t signed in.",
    );

    // Approved, run #1 stops before its Claude step without reaching Claude.
    approve_check_in_inbox(&mut app);
    open_held_run_from_inbox(&mut app, 1);
    wait_held(
        &mut app,
        "Needs sign-in",
        "Stopped before step 'Review': Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to resume.",
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    assert_eq!(
        saved_run(&db_path, 1).status,
        factory_core::RunExecutionState::NeedsSignIn
    );

    // Signed in from run #1's banner, it goes on from its Claude step, and run #2 retries its step.
    app.press("id:wf-held-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    resume_and_finish(
        &mut app,
        "Everything this run needs is reachable again. Resume to go on from step 'Review', or restart it fresh.",
        "review-it",
        4,
    );
    open_held_run_from_inbox(&mut app, 2);
    app.wait_for_within(
        "Everything this run needs is reachable again. Retry Step runs step 'Review' again, and the steps before it keep their work.",
        WAIT,
    )
    .unwrap();
    app.press("id:wf-held-retry-step").unwrap();
    app.wait_for_within("Completed 'check-it' (3 steps)", WAIT)
        .unwrap();
    assert_eq!(fake.prompt_texts().len(), 3);
}

/// What the fake Claude signed in through a cloud provider says it can't check (BRUK-157).
const CLOUD_FIX: &str = "Claude reaches Amazon Bedrock with your AWS credentials, which it can't check before it uses them: when AWS refuses them, refresh them (aws sso login, say), or check that the model is enabled for Bedrock in the region";

/// A sign-out a step found that Claude's check can't verify, signed in through Amazon Bedrock, isn't
/// overturned by that check, nor by checking again from its page (BRUK-157): the run stays held,
/// saying the sign-in was refused and what to do, until Retry Step, which runs the step again.
#[test]
fn a_cloud_sign_out_the_check_cant_verify_holds_the_run_until_retry_step() {
    let fake = Fake::ready();
    fake.state().cloud_sign_in = true;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("cloud-refused");
    write_held_workflow(&repo_dir, "check-it", false, None);
    let mut app = start_with_claude(db_path.clone());
    // With nothing found, the check is a sign-in like any other.
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    link_project(&mut app, "cloud-refused", &repo_dir);

    // AWS refuses the step's turn once; the check after it says Claude is signed in.
    fake.state().passing_auth_errors = 1;
    let refused = format!(
        "Step 'Review' stopped: Claude's sign-in was refused. {CLOUD_FIX}. Retry Step runs it again once that's fixed."
    );
    start_run(&mut app, "check-it");
    wait_held(&mut app, "Needs sign-in", &refused);
    assert!(app.screen().matches("id:wf-held-retry-step").unwrap());
    assert!(!app.screen().matches("id:wf-held-open-agent").unwrap());
    assert!(matches!(
        saved_check(&db_path),
        Some(AgentModuleCheck::SignedOut { reason: Some(reason), .. }) if reason == CLOUD_FIX
    ));

    // Checking again from Claude's page leaves it so, and says why.
    check_claude_again(
        &mut app,
        &format!(
            "Claude says it\u{2019}s signed in, but it can\u{2019}t tell whether its login works until it uses it, and a step or chat found it refused. {CLOUD_FIX}. Once that\u{2019}s fixed, Retry Step, or Try Again in the chat."
        ),
    );
    assert!(matches!(
        saved_check(&db_path),
        Some(AgentModuleCheck::SignedOut { .. })
    ));
    open_held_run_from_inbox(&mut app, 1);
    app.wait_for_within(&refused, WAIT).unwrap();
    // Opening the run checks Claude again, as its sign-out comes from the last check. The check's
    // answer draws the run view again, its banner and Retry Step with it, though the sign-out
    // stands, so a press as it landed went to a Retry Step that had just gone. The press waits for
    // the check to land.

    // Retry Step tries Claude again, and the run finishes. Should it not, what the fake was sent
    // and what was saved tell a Retry Step that held the run again from one that never ran.
    app.press("id:wf-held-retry-step").unwrap();
    app.wait_for_within("Completed 'check-it' (3 steps)", WAIT)
        .unwrap_or_else(|err| {
            let run = saved_run(&db_path, 1);
            panic!(
                "{err}\nthe fake was sent {:?}, run #1 is saved as {:?} ({}), and Claude's last check is {:?}",
                fake.prompt_texts(),
                run.status,
                run.summary,
                saved_check(&db_path),
            )
        });
    app.wait_for_gone("id:wf-held-banner", WAIT).unwrap();
    assert_eq!(fake.prompt_texts().len(), 2);
    assert_eq!(saved_check(&db_path), Some(ready_as("me@example.com")));
}

/// In a chat, a sign-out its turn found that Claude's check can't verify freezes the chat saying
/// the sign-in was refused and what to do (BRUK-157), and Try Again on its banner tries Claude
/// again, sending the last message again.
#[test]
fn a_cloud_sign_out_the_check_cant_verify_freezes_the_chat_until_try_again() {
    let fake = Fake::ready();
    fake.state().cloud_sign_in = true;
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("cloud-chat");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "cloud-chat", &repo_dir);
    send_and_wait(&mut app, &fake, "Hello there", 1);
    let chat_id = only_chat_id(&db_path);

    fake.state().passing_auth_errors = 1;
    app.type_text("id:chat-composer-input", "Look again")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    wait_locked(
        &mut app,
        &chat_id,
        "Needs sign-in",
        &format!("Claude's sign-in was refused. {CLOUD_FIX}. Try Again once that's fixed."),
    );
    assert!(
        app.screen()
            .matches("id:chat-locked-try-again >> text:Try Again")
            .unwrap()
    );
    assert!(!app.screen().matches("id:chat-locked-open-agent").unwrap());

    // The banner shows once the turn finds the sign-in refused, and the turn's end lands after it.
    // Try Again sends the last message again only once the turn has failed: pressed before, it
    // only takes the banner away.
    wait_until(&mut app, "the turn failing", || {
        factory_store::flush_chat_saves();
        ProjectDatabase::open(&db_path)
            .unwrap()
            .list_chat_sessions()
            .unwrap()
            .iter()
            .any(|chat| {
                chat.id == chat_id && chat.status == factory_core::ChatSessionStatus::Failed
            })
    });
    app.press("id:chat-locked-try-again").unwrap();
    wait_until(&mut app, "the last message sent again", || {
        let sent = fake.prompt_texts();
        sent.len() == 3 && sent.last().is_some_and(|last| last.contains("Look again"))
    });
    wait_unlocked(&mut app, &chat_id);
    assert_eq!(saved_check(&db_path), Some(ready_as("me@example.com")));
}

/// Stop Run on a held run ends it as stopped, and it leaves the sidebar and the Inbox.
#[test]
fn stop_run_ends_a_held_run() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-stop");
    write_held_workflow(&repo_dir, "review-it", true, None);
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "held-stop", &repo_dir);

    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    switch_agent_module(&mut app, "claude", "Claude", false);
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for_within("id:wf-held-banner", WAIT).unwrap();
    app.press("id:wf-held-stop").unwrap();
    app.wait_for_within("Stopped 'review-it' while it was frozen", WAIT)
        .unwrap();
    app.wait_for_gone("id:wf-held-banner", WAIT).unwrap();
    assert!(!app.screen().matches("id:sidebar-workflows-1-held").unwrap());
    assert_eq!(
        saved_run(&db_path, 1).status,
        factory_core::RunExecutionState::Stopped
    );
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("id:inbox-empty-state", WAIT).unwrap();
    assert!(!app.screen().shows("Run #1 is frozen"));
}

/// A held run's view can be rebuilt from the events saved as it went while it is held, and once
/// Stop Run has ended it (BRUK-165).
#[test]
fn a_held_runs_view_rebuilds_from_its_history_while_held_and_once_stopped() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("held-history");
    write_held_workflow(&repo_dir, "review-it", true, None);
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "held-history", &repo_dir);

    start_run(&mut app, "review-it");
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    switch_agent_module(&mut app, "claude", "Claude", false);
    approve_check_in_inbox(&mut app);
    open_held_run_from_inbox(&mut app, 1);
    let held = saved_run(&db_path, 1);
    assert_eq!(held.status, factory_core::RunExecutionState::Frozen);
    assert_view_rebuilds_from_history(&mut app, &db_path, &held);

    app.press("id:wf-held-stop").unwrap();
    app.wait_for_within("Stopped 'review-it' while it was frozen", WAIT)
        .unwrap();
    let stopped = saved_run(&db_path, 1);
    assert_eq!(stopped.status, factory_core::RunExecutionState::Stopped);
    assert_view_rebuilds_from_history(&mut app, &db_path, &stopped);
}

// ---- Workflows held back from new runs (BRUK-106) --------------------------------------------

/// The fake issue source's id.
const ISSUES: &str = "test-issues";

type ListHook = Arc<dyn Fn(IssueList) -> Result<IssueList, ModuleError> + Send + Sync>;

/// A module whose issue source lists one open issue, #7, from someone the project trusts, and,
/// with `completed`, #8, which the tracker completed on 5 December.
struct FakeIssuesModule {
    on_list: Option<ListHook>,
    completed: bool,
    /// Also lists #9, which mallory opened, and #10, which the tracker says nobody opened, from
    /// authors the project doesn't trust.
    untrusted: bool,
    /// What the source calls trusted authors, and says under the switch, as this descriptor does.
    words: Option<IssueSourceDescriptor>,
    /// What the source listed last, which its lookups answer from.
    listed: Arc<Mutex<Vec<Issue>>>,
}

impl FakeIssuesModule {
    /// The source with #7 alone, or with #8 completed too.
    fn new(completed: bool) -> Self {
        Self {
            on_list: None,
            completed,
            untrusted: false,
            words: None,
            listed: Arc::default(),
        }
    }
}

impl Module for FakeIssuesModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::new("test.issues").unwrap(),
            "Fake Issues",
            "1.0.0",
        )
        .with_issue_source(IssueSourceId::from_static(ISSUES))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(FakeIssueSource {
            on_list: self.on_list.clone(),
            offline: false,
            completed: self.completed,
            untrusted: self.untrusted,
            words: self.words.clone(),
            listed: self.listed.clone(),
        })]
    }
}

struct FakeIssueSource {
    on_list: Option<ListHook>,
    offline: bool,
    completed: bool,
    untrusted: bool,
    words: Option<IssueSourceDescriptor>,
    listed: Arc<Mutex<Vec<Issue>>>,
}

impl IssueSourceProvider for FakeIssueSource {
    fn descriptor(&self) -> IssueSourceDescriptor {
        if self.offline {
            return IssueSourceDescriptor::new(
                IssueSourceId::from_static("board"),
                "Fake Board",
                "FB",
            );
        }
        let mut descriptor =
            IssueSourceDescriptor::new(IssueSourceId::from_static(ISSUES), "Fake Issues", "FI");
        if let Some(words) = &self.words {
            descriptor.trusted_authors = words.trusted_authors.clone();
            descriptor.trusted_authors_description = words.trusted_authors_description.clone();
        }
        descriptor
    }

    fn settings_schema(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new())
    }

    fn tracker_states(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _kind: factory_types::WorkKind,
        _cancel: &CancelToken,
    ) -> Result<Vec<TrackerState>, ModuleError> {
        Ok(vec![
            TrackerState::new("review", "In Review", false),
            TrackerState::new("done", "Closed", true),
        ])
    }

    fn list_issues(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _filters: &[IssueFilterClause],
        _cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        if self.offline {
            return Err(ModuleError::other("Board unavailable"));
        }
        let mut issues = vec![
            Issue::new(7, "Fix the login page", "https://example.com/acme/held/7")
                .with_author("alice")
                .with_author_trusted(true)
                .with_tracker_state(TrackerState::new("review", "In Review", false)),
        ];
        if self.completed {
            issues.push(
                Issue::new(8, "Update the changelog", "https://example.com/acme/held/8")
                    .with_author("alice")
                    .with_author_trusted(true)
                    .with_tracker_state(TrackerState::new("done", "Closed", true))
                    .with_completed_at("2026-12-05T14:49:59Z"),
            );
        }
        if self.untrusted {
            issues.push(
                Issue::new(9, "Ship my plugin", "https://example.com/acme/held/9")
                    .with_author("mallory"),
            );
            issues.push(Issue::new(
                10,
                "Imported request",
                "https://example.com/acme/held/10",
            ));
        }
        let list = IssueList::new("acme/held", issues);
        let list = match &self.on_list {
            Some(on_list) => on_list(list)?,
            None => list,
        };
        *lock(&self.listed) = list.issues.clone();
        Ok(list)
    }

    fn lookup_work(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        target: WorkTarget,
        _cancel: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        lock(&self.listed)
            .iter()
            .find(|issue| issue.number == target.number)
            .cloned()
            .map(Some)
            .ok_or_else(|| ModuleError::unsupported("looking up work it didn't list"))
    }

    fn comment_on_issue(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _issue: WorkTarget,
        _body: &str,
        _cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        Ok(())
    }

    fn update_labels(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
        _issue: WorkTarget,
        _add: &[String],
        _remove: &[String],
        _cancel: &CancelToken,
    ) -> Result<(), ModuleError> {
        Ok(())
    }
}

/// Puts `fake`'s module and the fake issue source in place of Bruk's modules.
fn all_accounts_ready(prefs: &factory_core::AppPreferences) -> bool {
    prefs.agent_accounts().iter().all(|account| {
        prefs
            .agent_modules
            .last_check(&account.id)
            .is_some_and(|check| check.is_ready())
    })
}

fn with_fake_and_issues(fake: &Fake) -> ModulesInPlace {
    with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule::new(false)),
    ])
}

/// Registers the repository at `repo_dir` as the project `name` in the app at `db_path`, taking
/// its work from the fake issue source, sending every issue to the workflow `workflow`, and
/// starting matching work by itself. Returns the project's id.
fn add_intake_project(db_path: &Path, name: &str, repo_dir: &Path, workflow: &str) -> u64 {
    let db = ProjectDatabase::open(db_path).unwrap();
    let project = db.register_project(name, repo_dir, "main", "").unwrap();
    let mut settings =
        factory_config::ProjectSettings::empty(name, &repo_dir.display().to_string(), "main");
    // This project uses the fake tracker alone. Selecting it retains existing connections.
    settings.sources = factory_config::ProjectSources::default();
    settings.set_issue_source(factory_types::IssueSourceKind::Module(ISSUES.to_owned()));
    settings.auto_start_matching_work = true;
    let mut row = factory_types::ProjectIntake::new(
        "Issues",
        settings.sources.first().unwrap().id.clone(),
        factory_types::WorkKind::Issue,
    );
    row.workflow_name = Some(workflow.to_owned());
    settings.intakes.add(row).unwrap();
    db.save_project_settings(project.id, &settings).unwrap();
    project.id
}

fn completion_project() -> (TempDir, ProjectDatabase, u64) {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("completion");
    write_held_workflow(&repo_dir, "review-it", false, None);
    let project = add_intake_project(&db_path, "completion", &repo_dir, "review-it");
    (temp, ProjectDatabase::open(&db_path).unwrap(), project)
}

#[test]
fn archiving_discards_in_flight_intake_and_only_new_checks_can_start_restored_work() {
    use std::sync::mpsc;
    let fake = Fake::ready();
    let (request, requests) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule {
            on_list: Some(Arc::new(move |list| {
                request.send(()).unwrap();
                factory_store::wait_outside(|| lock(&gate).recv_timeout(WAIT)).unwrap();
                Ok(list)
            })),
            ..FakeIssuesModule::new(false)
        }),
    ]);
    let (temp, db, project) = completion_project();
    let path = temp.path().join("factory.db");
    let mut app = start_with_claude(path.clone());
    app.press("id:sidebar-work-queue-1").unwrap();
    app.press("id:wq-header-sync").unwrap();
    requests.recv_timeout(WAIT).unwrap();
    app.press_key("mod+k").unwrap();
    app.open_alert("id:palette-archive-project");
    app.choose_alert("Archive Project");
    let restore = "id:register-archived-project-1-restore";
    app.open_alert(restore);
    app.choose_alert("Restore and Resume");
    app.wait_for("id:sidebar-work-queue-1").unwrap();
    release.send(()).unwrap();
    app.wait_until_idle().unwrap();
    assert!(fake.prompt_texts().is_empty());
    assert!(db.list_all_workflow_runs().unwrap().is_empty());

    // Only a fresh listing is eligible, and only once.
    release.send(()).unwrap();
    sync_intake(&mut app);
    requests.recv_timeout(WAIT).unwrap();
    wait_started_by_itself(&mut app, &path, &fake);
    app.press("role:button[Register Project]").unwrap();
    app.open_alert("id:register-tracked-project-1-archive");
    app.choose_alert("Archive Project");
    app.wait_for(restore).unwrap();
    let queue = db.load_project_work_queue(project).unwrap().unwrap();
    app.press_window_close("main").unwrap();
    drop(app);

    // This source has synced, so startup would normally check it immediately.
    let mut app = start_with_db(path);
    app.wait_until_idle().unwrap();
    assert!(requests.try_recv().is_err());
    app.press("role:button[Register Project]").unwrap();
    app.open_alert(restore);
    app.choose_alert("Restore");
    app.wait_for("id:sidebar-work-queue-1").unwrap();
    app.wait_until_idle().unwrap();
    assert!(
        !db.load_project_settings(project)
            .unwrap()
            .unwrap()
            .auto_start_matching_work
    );
    assert_eq!(
        queue.items,
        db.load_project_work_queue(project).unwrap().unwrap().items
    );
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    assert_eq!(fake.prompt_texts(), ["Review built"]);
}

#[test]
fn intake_preview_only_reads_on_request_and_discards_late_results() {
    use std::sync::mpsc;
    let (requests, calls) = mpsc::channel();
    let (answered, answers) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let _modules = with_modules(vec![
        Arc::new(FakeModule(Fake::ready())),
        Arc::new(FakeIssuesModule {
            on_list: Some(Arc::new(move |list| {
                requests.send(()).unwrap();
                factory_store::wait_outside(|| lock(&gate).recv_timeout(WAIT)).unwrap();
                answered.send(()).unwrap();
                Ok(list)
            })),
            ..FakeIssuesModule::new(true)
        }),
    ]);
    let (temp, db, project) = completion_project();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    app.press("id:sidebar-work-queue-1").unwrap();
    app.press_key("mod+shift+,").unwrap();
    let settings = db.load_project_settings(project).unwrap().unwrap();
    let queue = db.load_project_work_queue(project).unwrap();
    let id = settings.intakes.iter().next().unwrap().id;
    app.press(&format!("id:ps-intake-edit-{id}")).unwrap();
    app.type_text("id:ps-intake-name", " draft").unwrap();
    app.press("id:ps-intake-accept-done").unwrap();
    app.wait_until_idle().unwrap();
    assert!(calls.try_recv().is_err());

    let preview = "id:ps-intake-preview";
    let status = "id:ps-intake-preview-status";
    app.press(preview).unwrap();
    calls.recv_timeout(WAIT).unwrap();
    app.wait_for("Previewing…").unwrap();
    app.press("id:ps-intake-history").unwrap();
    assert!(!app.screen().matches(status).unwrap());
    release.send(()).unwrap();
    answers.recv_timeout(WAIT).unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.screen().matches(status).unwrap());
    assert!(calls.try_recv().is_err());

    // Only the unsaved draft takes the already-completed issue.
    release.send(()).unwrap();
    app.press(preview).unwrap();
    calls.recv_timeout(WAIT).unwrap();
    app.wait_for("2 matching · 2 eligible").unwrap();
    app.press("id:ps-intake-accept-done").unwrap();
    assert!(!app.screen().matches(status).unwrap());
    app.press("id:ps-rule-cancel").unwrap();
    app.wait_until_idle().unwrap();
    assert!(calls.try_recv().is_err());
    assert_eq!(
        db.load_project_settings(project).unwrap().unwrap(),
        settings
    );
    assert_eq!(db.load_project_work_queue(project).unwrap(), queue);
    assert!(db.list_all_workflow_runs().unwrap().is_empty());
    assert!(db.list_held_workflow_runs().unwrap().is_empty());
}

#[test]
fn intake_preview_shows_only_eligible_examples_and_marks_partial_results() {
    let (send, responses) = std::sync::mpsc::channel();
    let responses = Mutex::new(responses);
    let _modules = with_modules(vec![
        Arc::new(FakeModule(Fake::ready())),
        Arc::new(FakeIssuesModule {
            on_list: Some(Arc::new(move |_| lock(&responses).try_recv().unwrap())),
            ..FakeIssuesModule::new(false)
        }),
    ]);
    let (temp, db, project) = completion_project();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    app.press("id:sidebar-work-queue-1").unwrap();
    app.press_key("mod+shift+,").unwrap();
    let settings = db.load_project_settings(project).unwrap().unwrap();
    let id = settings.intakes.iter().next().unwrap().id;
    app.press(&format!("id:ps-intake-edit-{id}")).unwrap();
    let preview = "id:ps-intake-preview";
    let empty = IssueList::new("acme/held", vec![]);
    send.send(Ok(empty.clone())).unwrap();
    app.press(preview).unwrap();
    app.wait_for("No matching work.").unwrap();

    send.send(Ok(empty.with_complete(false))).unwrap();
    app.press(preview).unwrap();
    app.wait_for("Partial results · 0 matching · 0 eligible among items checked")
        .unwrap();
    assert!(!app.screen().shows("No matching work."));

    let mut issues = vec![Issue::new(1, "Untrusted request", "u").with_author("mallory")];
    let examples = [
        ("Fix login", "#2 Fix login"),
        ("Refresh docs", "DOC-3 Refresh docs"),
        ("Update dependencies", "#4 Update dependencies"),
        ("Fourth example", "#5 Fourth example"),
    ];
    for eligible in 0..=4 {
        if eligible > 0 {
            let mut issue = Issue::new(eligible as u32 + 1, examples[eligible - 1].0, "u")
                .with_author("alice")
                .with_author_trusted(true);
            if eligible == 2 {
                issue = issue.with_key("DOC-3");
            }
            issues.push(issue);
        }
        let list = IssueList::new("acme/held", issues.clone()).with_complete(eligible != 4);
        send.send(Ok(list)).unwrap();
        app.press(preview).unwrap();
        let counts = format!("{} matching · {eligible} eligible", eligible + 1);
        if eligible == 4 {
            app.wait_for(&format!("Partial results · {counts} among items checked"))
                .unwrap();
        } else {
            app.wait_for(&counts).unwrap();
        }
        assert!(!app.screen().shows("#1 Untrusted request"));
        for (index, (_, label)) in examples.iter().enumerate() {
            assert_eq!(
                app.screen().shows(label),
                index < eligible.min(3),
                "{label}"
            );
        }
    }
    send.send(Err(ModuleError::other("Board unavailable")))
        .unwrap();
    app.press(preview).unwrap();
    app.wait_for("Preview failed. Board unavailable").unwrap();
    assert!(
        !app.screen()
            .shows("Partial results · 5 matching · 4 eligible among items checked")
    );
    assert!(!app.screen().shows("#2 Fix login"));
}

const SAVE_COMPLETION: &str = "id:ps-done-test-issues-issue-save";

fn edit_completion(temp: &TempDir) -> App {
    let mut app = start_with_claude(temp.path().join("factory.db"));
    app.press("id:sidebar-work-queue-1").unwrap();
    app.press_key("mod+shift+,").unwrap();
    let edit = "id:ps-done-test-issues-issue-edit";
    app.wait_for_within(edit, WAIT).unwrap();
    app.press(edit).unwrap();
    app.wait_for_within(SAVE_COMPLETION, WAIT).unwrap();
    app
}

#[test]
fn completion_states_require_a_live_choice_and_allow_in_review() {
    use factory_types::WorkKind;
    use std::collections::BTreeMap;

    let _modules = with_fake_and_issues(&Fake::ready());
    let (temp, db, project) = completion_project();
    let mut app = edit_completion(&temp);
    app.press("id:ps-done-test-issues-issue-state-done")
        .unwrap();
    app.press(SAVE_COMPLETION).unwrap();
    assert!(app.screen().shows("Choose at least one completion state."));
    let settings = db.load_project_settings(project).unwrap().unwrap();
    assert_eq!(
        settings
            .sources
            .first()
            .unwrap()
            .settings
            .completion_states(WorkKind::Issue),
        None
    );
    app.press("id:ps-done-test-issues-issue-state-review")
        .unwrap();
    app.press(SAVE_COMPLETION).unwrap();
    app.wait_for_within("id:ps-done-test-issues-issue >> text:In Review", WAIT)
        .unwrap();
    let settings = db.load_project_settings(project).unwrap().unwrap();
    assert_eq!(
        settings
            .sources
            .first()
            .unwrap()
            .settings
            .completion_states(WorkKind::Issue),
        Some(&BTreeMap::from([("review".into(), "In Review".into())]))
    );
}

#[test]
fn changing_completion_states_moves_work_only_on_sync() {
    let _modules = with_modules(vec![
        Arc::new(FakeModule(Fake::ready())),
        Arc::new(FakeIssuesModule::new(true)),
    ]);
    let (temp, db, project) = completion_project();
    let mut settings = db.load_project_settings(project).unwrap().unwrap();
    settings.auto_start_matching_work = false;
    db.save_project_settings(project, &settings).unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    sync_intake(&mut app);
    let ready = "id:wq-card-start-test-issues-issue-7";
    let closed = "id:wq-card-test-issues-issue-8";
    app.wait_for_within(ready, WAIT).unwrap();
    app.wait_for_within(closed, WAIT).unwrap();

    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-done-test-issues-issue-edit").unwrap();
    app.wait_for_within(SAVE_COMPLETION, WAIT).unwrap();
    app.press("id:ps-done-test-issues-issue-state-done")
        .unwrap();
    app.press("id:ps-done-test-issues-issue-state-review")
        .unwrap();
    app.press(SAVE_COMPLETION).unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for_within(ready, WAIT).unwrap();
    assert!(app.screen().matches(closed).unwrap());

    app.press("id:wq-header-sync").unwrap();
    app.wait_for_gone(closed, WAIT).unwrap();
    app.wait_for_within(
        "id:wq-issue-card-test-issues-issue-7 >> text:Completed in Fake Issues",
        WAIT,
    )
    .unwrap();
    assert!(!app.screen().matches(ready).unwrap());
    assert!(!app.screen().matches("id:wq-inspector-requeue").unwrap());
}

#[test]
fn completion_states_flag_missing_choices_and_keep_renamed_ones() {
    use factory_types::WorkKind;
    use std::collections::BTreeMap;

    let _modules = with_fake_and_issues(&Fake::ready());
    let (temp, db, project) = completion_project();
    let mut settings = db.load_project_settings(project).unwrap().unwrap();
    settings
        .sources
        .first_settings_mut()
        .unwrap()
        .set_completion_states(
            WorkKind::Issue,
            BTreeMap::from([
                ("review".into(), "Awaiting review".into()),
                ("retired".into(), "Archived".into()),
            ]),
        )
        .unwrap();
    db.save_project_settings(project, &settings).unwrap();

    let mut app = edit_completion(&temp);
    assert!(
        app.screen()
            .shows("Archived is missing. Saving removes it from this selection.")
    );
    app.press(SAVE_COMPLETION).unwrap();
    let settings = db.load_project_settings(project).unwrap().unwrap();
    assert_eq!(
        settings
            .sources
            .first()
            .unwrap()
            .settings
            .completion_states(WorkKind::Issue),
        Some(&BTreeMap::from([("review".into(), "In Review".into())]))
    );
}

/// Opens the work queue of the first project and syncs its issues, which brings in #7.
fn sync_intake(app: &mut App) {
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for_within("id:wq-header-sync", WAIT).unwrap();
    app.press("id:wq-header-sync").unwrap();
    app.wait_for_within("id:wq-card-test-issues-issue-7", WAIT)
        .unwrap();
}

/// Waits until issue #7 waits in Ready for agents, held back as `state` ("Frozen", "Needs
/// sign-in"), its inspector saying `message` and that it starts by itself, with Start Now
/// unavailable and no run started for it.
fn wait_held_back(app: &mut App, db_path: &Path, fake: &Fake, state: &str, message: &str) {
    app.press("id:wq-card-test-issues-issue-7").unwrap();
    app.wait_for_within(message, WAIT).unwrap();
    let screen = app.screen();
    assert!(
        screen
            .matches(&format!(
                "id:wq-card-test-issues-issue-7-held >> text:{state} \u{b7} held back"
            ))
            .unwrap()
    );
    assert!(
        screen
            .matches(&format!("id:wq-inspector-held-banner >> text:{state}"))
            .unwrap()
    );
    assert!(
        screen.shows("It starts by itself once everything its workflow needs is reachable again.")
    );
    assert!(!screen.enabled("id:wq-inspector-start-now").unwrap());
    assert!(fake.prompt_texts().is_empty());
    assert!(
        ProjectDatabase::open(db_path)
            .unwrap()
            .list_all_workflow_runs()
            .unwrap()
            .is_empty(),
        "no run was started"
    );
}

/// Waits until issue #7 has started by itself and its run has finished, with Claude asked to
/// review what the first step printed.
fn wait_started_by_itself(app: &mut App, db_path: &Path, fake: &Fake) {
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for_within("Run #1 succeeded", WAIT).unwrap();
    assert!(
        !app.screen()
            .matches("id:wq-card-test-issues-issue-7-held")
            .unwrap()
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    let run = saved_run(db_path, 1);
    assert_eq!(run.status, factory_core::RunExecutionState::Succeeded);
    assert_eq!(
        run.work_key,
        Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new(ISSUES),
            factory_types::WorkKind::Issue,
            7
        ))
    );
}

/// A second tracker whose previously queued issue must wait when its check fails.
struct OfflineBoard;

impl Module for OfflineBoard {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::new("test.board").unwrap(), "Fake Board", "1.0.0")
            .with_issue_source(IssueSourceId::from_static("board"))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(FakeIssueSource {
            on_list: None,
            offline: true,
            completed: false,
            untrusted: false,
            words: None,
            listed: Arc::default(),
        })]
    }
}

fn sync_with_unavailable_board(disabled: bool) {
    use factory_types::{ProjectIntake, ProjectSourceId, WorkKey, WorkKind};
    let fake = Fake::ready();
    // The run's completion replaces the sync summary in the status bar.
    // Keep the review open until we've seen the results of both sources.
    fake.script(|turn| {
        turn.hold();
        default_turn(turn)
    });
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule::new(false)),
        Arc::new(OfflineBoard),
    ]);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let repo = temp.path().join("mixed");
    write_held_workflow(&repo, "review-it", false, None);
    let project = add_intake_project(&path, "mixed", &repo, "review-it");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut settings = db.load_project_settings(project).unwrap().unwrap();
    let board = ProjectSourceId::new("local-board");
    settings
        .sources
        .add(factory_config::ProjectSource::new(board.clone(), "board"))
        .unwrap();
    let mut row = ProjectIntake::new("Board", board.clone(), WorkKind::Issue);
    row.workflow_name = Some("review-it".into());
    let board_intake = row.id;
    settings.intakes.add(row).unwrap();
    db.save_project_settings(project, &settings).unwrap();

    let mut queue = factory_github::ProjectWorkQueue::empty("mixed");
    queue.intakes = settings.intakes;
    queue.apply_issue_list(
        &board,
        WorkKind::Issue,
        "Fake Board",
        &IssueList::new(
            "Board",
            vec![Issue::new(7, "Stale work", "").with_author_trusted(true)],
        ),
    );
    let stale = WorkKey::new(board.clone(), WorkKind::Issue, 7);
    assert!(queue.automatic_start_allowed(queue.work_item(&stale).unwrap()));
    db.save_project_work_queue(project, &queue).unwrap();

    let mut app = start_with_claude(path.clone());
    if disabled {
        switch_agent_module(&mut app, "board", "Board", false);
        // A module going away is visible even before another sync records an error.
        app.press("id:sidebar-project-1").unwrap();
        app.wait_for_within("id:workspace-source-error-banner", WAIT)
            .unwrap();
        assert!(app.screen().shows("Fake Board · The Fake Board module, which this source comes from, is turned off. Turn it on in Settings › Modules.\nCheck Project Settings › Issues & intake."));
        assert!(app.screen().shows("Fake Issues\nFake Board"));
    }
    sync_intake(&mut app);
    let (status, reason) = if disabled {
        ("turned off", "turned off")
    } else {
        ("failed", "Board unavailable")
    };
    app.wait_for_within(&format!("Fake Issues synced · Fake Board {status}"), WAIT)
        .unwrap();
    fake.state().release_turn = true;
    wait_started_by_itself(&mut app, &path, &fake);
    let saved = db.load_project_settings(project).unwrap().unwrap();
    assert!(saved.sources.first().unwrap().settings.connected);
    let board = &saved.sources.get(&board).unwrap().settings;
    assert!(!board.connected);
    assert!(board.last_error.as_deref().unwrap().contains(reason));
    let queue = db.load_project_work_queue(project).unwrap().unwrap();
    let waiting = queue.work_item(&stale).unwrap();
    assert_eq!(
        waiting.stage,
        factory_github::WorkQueueStage::ReadyForAgents
    );
    assert!(!queue.automatic_start_allowed(waiting));
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    app.press_key("mod+shift+,").unwrap();
    app.wait_for_within("id:ps-source-status-local-board", WAIT)
        .unwrap();
    assert!(
        app.screen()
            .matches("id:ps-source-status-test-issues")
            .unwrap()
    );
    if disabled {
        app.wait_for_within("id:ps-source-unavailable-local-board", WAIT)
            .unwrap();
        app.wait_for_within(&format!("id:ps-intake-unavailable-{board_intake}"), WAIT)
            .unwrap();
        app.press("id:ps-source-edit-local-board").unwrap();
        let alert = app.open_alert("id:ps-source-remove-local-board");
        let warning = alert.message.unwrap();
        assert!(warning.contains("Bruk will delete the “Board” intake."));
        assert!(warning.contains("Bruk will stop checking this source and clear its waiting and unmatched work. Run history and work on the tracker will stay intact."));
        app.choose_alert("Cancel");
        assert!(app.pending_dialog().is_none());
        assert_eq!(db.load_project_settings(project).unwrap().unwrap(), saved);
        assert!(
            db.load_project_work_queue(project)
                .unwrap()
                .unwrap()
                .work_item(&stale)
                .is_some()
        );

        app.open_alert("id:ps-source-remove-local-board");
        app.choose_alert("Remove source");
        app.wait_for_gone("id:ps-source-status-local-board", WAIT)
            .unwrap();
        assert!(
            app.screen()
                .matches("id:ps-source-status-test-issues")
                .unwrap()
        );
        let saved = db.load_project_settings(project).unwrap().unwrap();
        assert!(saved.sources.get(&stale.source_id).is_none());
        assert_eq!(
            saved
                .intakes
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["Issues"]
        );
        let queue = db.load_project_work_queue(project).unwrap().unwrap();
        assert!(queue.work_item(&stale).is_none());
        assert!(queue.known_issue(&stale).is_none());
        assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    }
}

#[test]
fn source_removal_identifies_active_and_held_runs() {
    let _modules = with_fake_and_issues(&Fake::ready());
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let repo = temp.path().join("blocked");
    write_held_workflow(&repo, "review-it", true, None);
    let project = add_intake_project(&path, "blocked", &repo, "review-it");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut app = start_with_claude(path);
    sync_intake(&mut app);
    // The queue card can appear before the run reaches its approval gate.
    // Disabling Claude earlier would freeze the run before Check.
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("label:Select Check", WAIT).unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    let check_blocked = |app: &mut App, state: &str| {
        app.press_key("mod+shift+,").unwrap();
        app.wait_for_within("id:ps-source-edit-test-issues", WAIT)
            .unwrap();
        app.press("id:ps-source-edit-test-issues").unwrap();
        let alert = app.open_alert("id:ps-source-remove-test-issues");
        assert_eq!(alert.buttons.len(), 1);
        assert_eq!(alert.buttons[0].style, nsh_core::DialogButtonStyle::Cancel);
        assert!(
            alert
                .message
                .unwrap()
                .contains(&format!("#1 review-it ({state})"))
        );
        app.choose_alert("Close");
        assert!(
            db.load_project_settings(project)
                .unwrap()
                .unwrap()
                .sources
                .by_module(ISSUES)
                .is_some()
        );
    };
    check_blocked(&mut app, "active");
    switch_agent_module(&mut app, "claude", "Claude", false);
    approve_check_in_inbox(&mut app);
    wait_until(&mut app, "held run", || {
        db.list_held_workflow_runs().unwrap().len() == 1
    });
    app.press("id:sidebar-work-queue-1").unwrap();
    check_blocked(&mut app, "held");
}

#[test]
fn sync_starts_healthy_work_when_another_source_fails() {
    sync_with_unavailable_board(false);
}

#[test]
fn sync_starts_healthy_work_and_source_removal_clears_only_the_disabled_board() {
    sync_with_unavailable_board(true);
}

/// An issue the source returns completed shows in Done, beside the work Bruk finishes, as
/// completed in the tracker and when. Its inspector names no workflow or rule, and offers
/// neither Re-queue Issue nor what Bruk will do to the issue. It isn't counted as open
/// (BRUK-197).
#[test]
fn an_issue_the_tracker_completed_shows_in_done_with_nothing_left_to_do() {
    let fake = Fake::ready();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule::new(true)),
    ]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-done");
    write_held_workflow(&repo_dir, "review-it", false, None);
    let project_id = add_intake_project(&db_path, "intake-done", &repo_dir, "review-it");
    let mut app = start_with_claude(db_path.clone());

    // #7 waits for Claude's module, so nothing starts.
    switch_agent_module(&mut app, "claude", "Claude", false);
    sync_intake(&mut app);
    app.wait_for_within("id:wq-card-test-issues-issue-8", WAIT)
        .unwrap();
    assert!(app.screen().shows("Done"));
    assert!(app.screen().shows("Completed in Fake Issues \u{b7} Dec 5"));
    wait_until(&mut app, "saving the sync's open issues", || {
        ProjectDatabase::open(&db_path)
            .unwrap()
            .load_project_settings(project_id)
            .unwrap()
            .is_some_and(|settings| {
                settings.sources.first().is_some_and(|source| {
                    source.settings.connected
                        && source
                            .settings
                            .open_counts
                            .get(&factory_types::WorkKind::Issue)
                            == Some(&1)
                })
            })
    });

    app.press("id:wq-card-test-issues-issue-8").unwrap();
    app.wait_for_within("acme/held #8", WAIT).unwrap();
    let screen = app.screen();
    assert!(screen.shows("Outcome"));
    assert!(!screen.shows("Matched rule"));
    assert!(!screen.shows("Workflow"));
    assert!(!screen.matches("id:wq-inspector-requeue").unwrap());
    assert!(!screen.shows("Bruk will update the issue"));

    // #7, waiting in Ready for agents, still says what Bruk will do.
    app.press("id:wq-card-test-issues-issue-7").unwrap();
    app.wait_for_within("Bruk will update the issue", WAIT)
        .unwrap();
    assert!(fake.prompt_texts().is_empty());
}

/// The switch that queues only trusted authors' issues, what it says under it, and why anyone
/// else's issues wait in Unmatched, with an author and without, speak in the project's source's
/// words: It's a Plan's here (GitHub's in the GitHub intake flows) (BRUK-198).
#[test]
fn the_trusted_authors_switch_and_unmatched_speak_in_the_sources_words() {
    let fake = Fake::ready();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule {
            untrusted: true,
            words: Some(factory_module_itsaplan::ItsAPlanIssues::new().descriptor()),
            ..FakeIssuesModule::new(false)
        }),
    ]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-words");
    write_held_workflow(&repo_dir, "review-it", false, None);
    add_intake_project(&db_path, "intake-words", &repo_dir, "review-it");
    let mut app = start_with_claude(db_path.clone());

    // #7 waits for Claude's module, so nothing starts.
    switch_agent_module(&mut app, "claude", "Claude", false);
    sync_intake(&mut app);
    assert!(
        app.screen()
            .shows("2 open issues don't match the intake rules")
    );
    app.press("id:wq-unmatched-toggle").unwrap();
    app.wait_for_within(
        "Opened by @mallory, not one of the project's trusted authors",
        WAIT,
    )
    .unwrap();
    assert!(
        app.screen()
            .shows("Opened by someone not among the project's trusted authors")
    );

    app.press_key("mod+shift+,").unwrap();
    app.wait_for_within("intake-words · Issues & intake", WAIT)
        .unwrap();
    app.press("id:ps-source-edit-test-issues").unwrap();
    let screen = app.screen();
    assert!(screen.shows("Only queue issues from trusted authors"));
    assert!(screen.shows(
        "Who counts is chosen under Trusted authors above. Issues from anyone else wait in Unmatched, where you can still queue them yourself."
    ));
    assert!(!screen.shows("members and collaborators"));
    assert!(!screen.shows("Anyone can open an issue."));
    assert!(fake.prompt_texts().is_empty());
}

/// An issue intake sends to a workflow whose agent's module is turned off doesn't start a run: it
/// waits in Ready for agents, held back as Frozen, saying what's off and offering Open Modules,
/// and neither Start Now nor Start Next Queued Issue starts it. The Workflows page marks the
/// workflow. Turned back on, the issue starts by itself and runs to the end.
#[test]
fn an_issue_for_a_workflow_whose_module_is_off_waits_in_intake_and_starts_once_its_back_on() {
    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-module");
    write_held_workflow(&repo_dir, "review-it", false, None);
    add_intake_project(&db_path, "intake-module", &repo_dir, "review-it");
    let mut app = start_with_claude(db_path.clone());

    switch_agent_module(&mut app, "claude", "Claude", false);
    sync_intake(&mut app);
    let frozen = "Step 'Review' can't run: Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules. Turn the module on to run this workflow.";
    wait_held_back(&mut app, &db_path, &fake, "Frozen", frozen);
    assert!(
        app.screen()
            .matches("id:wq-inspector-held-open-modules")
            .unwrap()
    );
    app.press_key("alt+mod+enter").unwrap();
    app.wait_for_within(
        &format!("No queued issue can start: 'review-it' is frozen. {frozen}"),
        WAIT,
    )
    .unwrap();
    assert!(fake.prompt_texts().is_empty());

    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-review-it-held", WAIT)
        .unwrap();

    switch_agent_module(&mut app, "claude", "Claude", true);
    wait_started_by_itself(&mut app, &db_path, &fake);
}

/// A workflow whose id and name are too long for a board card's line (BRUK-233).
const LONG_WORKFLOW_ID: &str = "review-and-fix-every-issue-the-tracker-sends";

/// A board card cuts a workflow name too long for it with an ellipsis, and the held status of an
/// issue waiting for its workflow too, before Start Now, which stays whole inside the card, in a
/// window as narrow as the one the Work Queue's cards were measured in (BRUK-233).
#[test]
fn a_long_workflow_name_and_a_held_status_stay_inside_their_board_card() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-long");
    write_held_workflow(&repo_dir, LONG_WORKFLOW_ID, false, None);
    add_intake_project(&db_path, "intake-long", &repo_dir, LONG_WORKFLOW_ID);
    let mut app = start_with_claude(db_path);

    switch_agent_module(&mut app, "claude", "Claude", false);
    sync_intake(&mut app);
    let held = "id:wq-card-test-issues-issue-7-held >> text:Frozen \u{b7} held back";
    app.wait_for_within(held, WAIT).unwrap();
    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());

    let (card, start) = (
        "id:wq-issue-card-test-issues-issue-7",
        "id:wq-card-start-test-issues-issue-7",
    );
    let workflow = format!("id:wq-card-test-issues-issue-7 >> text:{LONG_WORKFLOW_ID}");
    for long in [workflow.as_str(), held] {
        layout.assert_inside(long, card);
        layout.assert_truncated(long, EllipsizeMode::Tail);
    }
    layout.assert_inside(start, card);
    layout.assert_one_line(&format!("{start} >> text:Start Now"));
    assert!(
        layout.edges(held).right <= layout.edges(start).left,
        "{:?} {:?}",
        layout.edges(held),
        layout.edges(start)
    );
    assert!(!app.screen().enabled(start).unwrap());
}

/// An issue intake sends to a workflow whose step uses a model the agent has stopped listing
/// waits held back as Frozen, with nothing to press but waiting; once the agent lists the model
/// again, it starts by itself.
#[test]
fn an_issue_for_a_workflow_whose_model_its_agent_stops_listing_waits_until_its_listed_again() {
    let both = || {
        vec![
            SelectChoice::new("fake-model-9", "Fake Model 9"),
            SelectChoice::new("fake-model-8", "Fake Model 8"),
        ]
    };
    let fake = Fake::ready();
    fake.state().models = both();
    let _modules = with_fake_and_issues(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-model");
    write_held_workflow(&repo_dir, "review-it", false, Some("fake-model-9"));
    add_intake_project(&db_path, "intake-model", &repo_dir, "review-it");
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });

    let verified = "Verified Claude 1.2.0, signed in as me@example.com.";
    fake.state().models = vec![SelectChoice::new("fake-model-8", "Fake Model 8")];
    check_claude_again(&mut app, verified);
    sync_intake(&mut app);
    wait_held_back(
        &mut app,
        &db_path,
        &fake,
        "Frozen",
        "Step 'Review' can't run: Claude no longer offers the model fake-model-9. This workflow runs once it offers the model again, or with a model it offers.",
    );
    // Nothing gives back a model the agent no longer lists.
    assert!(
        !app.screen()
            .matches("id:wq-inspector-held-open-modules")
            .unwrap()
    );

    fake.state().models = both();
    check_claude_again(&mut app, verified);
    wait_started_by_itself(&mut app, &db_path, &fake);
}

/// An issue intake sends to a workflow whose agent is signed out waits held back as Needs
/// sign-in, offering the agent's page; signed in there, it starts by itself.
#[test]
fn an_issue_for_a_workflow_whose_agent_is_signed_out_waits_until_its_signed_in() {
    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-sign-in");
    write_held_workflow(&repo_dir, "review-it", false, None);
    add_intake_project(&db_path, "intake-sign-in", &repo_dir, "review-it");
    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });

    sign_claude_out(&mut app, &db_path);
    sync_intake(&mut app);
    wait_held_back(
        &mut app,
        &db_path,
        &fake,
        "Needs sign-in",
        "Step 'Review' can't run: Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to run this workflow.",
    );
    assert!(
        app.screen()
            .matches("id:wq-inspector-held-open-agent >> text:Sign In")
            .unwrap()
    );

    // Sign In opens Claude's page; signed in there, the issue starts.
    app.press("id:wq-inspector-held-open-agent").unwrap();
    app.wait_for_within("id:prefs-claude-module-api-key-key", WAIT)
        .unwrap();
    app.type_text("id:prefs-claude-module-api-key-key", "sk-test-123")
        .unwrap();
    app.press("id:prefs-claude-module-sign-in-key").unwrap();
    app.wait_for_within("Signed in to Claude as API key user.", WAIT)
        .unwrap();
    app.press_window_close("preferences").unwrap();
    wait_started_by_itself(&mut app, &db_path, &fake);
}

/// Picks Fake Model 9, the model Claude's module lists, for the open new chat, which is Claude's.
fn pick_fake_model_9(app: &mut App) {
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    press_for(app, "id:chat-new-model", "role:option[Fake Model 9]");
    app.press("role:option[Fake Model 9]").unwrap();
    app.wait_for_gone("role:option[Fake Model 9]", WAIT)
        .unwrap();
    assert!(app.shows("Fake Model 9"));
}

/// The model each session `fake` opened was given, in order. With none picked, it's the one the
/// module's settings page is set to: Opus, in the fakes.
fn session_models(fake: &Fake) -> Vec<Option<String>> {
    fake.state()
        .sessions
        .iter()
        .map(|session| session.model.clone())
        .collect()
}

/// A model picked for a new chat goes to the agent it was picked for and no other (BRUK-103).
/// Claude's module turned off with a Claude model picked, the new chat is Codex's with Default, and
/// Codex is given no model; Claude's module back on, the new chat is Claude's again, still with
/// Default rather than the model dropped for Codex. Picked while Claude can run, Claude gets it.
#[test]
fn a_model_picked_for_an_agent_whose_module_is_turned_off_goes_back_to_default() {
    let default = "Default (provider default)";
    let opus = || Some("opus".to_owned());
    let claude = Fake::ready();
    claude.state().models = vec![SelectChoice::new("fake-model-9", "Fake Model 9")];
    let codex = Fake::ready_as("codex", "Codex");
    let _modules = with_fakes(&[&claude, &codex]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("model-off");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(
        &db_path,
        &[
            AgentProviderId::from_static("claude"),
            AgentProviderId::from_static("codex"),
        ],
    );
    let mut app = start_with_db(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    open_chats_for(&mut app, "model-off", &repo_dir);
    pick_fake_model_9(&mut app);

    // Claude's module turned off: the new chat is Codex's, its model back to Default.
    switch_agent_module(&mut app, "claude", "Claude", false);
    app.wait_for_gone("id:chat-new-provider-claude", WAIT)
        .unwrap();
    assert!(app.screen().matches("id:chat-new-provider-codex").unwrap());
    app.wait_for_within(default, WAIT).unwrap();
    assert!(!app.shows("Fake Model 9"));

    // Back on, the new chat is Claude's again, with Default still: the model isn't brought back,
    // and Claude's first chat has the one its module is set to.
    switch_agent_module(&mut app, "claude", "Claude", true);
    app.wait_for_within("id:chat-new-provider-claude", WAIT)
        .unwrap();
    assert!(app.shows(default));
    assert!(!app.shows("Fake Model 9"));
    send_and_wait(&mut app, &claude, "First", 1);
    assert_eq!(session_models(&claude), [opus()]);

    // Picked again, and Claude's module turned off: the message goes to Codex, with the model its
    // module is set to.
    app.press("id:chat-new-btn").unwrap();
    pick_fake_model_9(&mut app);
    switch_agent_module(&mut app, "claude", "Claude", false);
    app.wait_for_gone("id:chat-new-provider-claude", WAIT)
        .unwrap();
    app.wait_for_within(default, WAIT).unwrap();
    send_and_wait(&mut app, &codex, "Second", 1);
    assert_eq!(session_models(&codex), [opus()]);
    assert_eq!(claude.prompt_texts(), ["First"]);

    // Picked while Claude can run, Claude gets it.
    switch_agent_module(&mut app, "claude", "Claude", true);
    app.wait_for_within("id:chat-new-btn", WAIT).unwrap();
    app.press("id:chat-new-btn").unwrap();
    pick_fake_model_9(&mut app);
    send_and_wait(&mut app, &claude, "Third", 2);
    assert_eq!(
        session_models(&claude),
        [opus(), Some("fake-model-9".to_owned())]
    );
}

// ---- A module's definitions ------------------------------------------------------------------

/// A module that adds nothing but definitions: an agent, a composite that runs it, and a workflow
/// that uses the composite.
struct ReviewKitModule;

fn review_kit() -> DefinitionBundle {
    DefinitionBundle::new()
        .with_agent(
            "security-reviewer",
            "---\nname: Security reviewer\ndescription: Looks for injection\nprovider: claude\n---\n\nReview the diff.\n",
        )
        .with_composite(
            "two-model-review",
            r##"id: two-model-review
meta: {bruk: {name: Two-model review}}
description: Two agents review the diff
initial: Security
states:
  Security:
    meta: {bruk: {name: Security review}}
    invoke:
      id: security
      src: bruk.agent
      input: {agent: security-reviewer, prompt: Review the diff.}
      onDone: {target: done}
  done: {type: final}
"##,
        )
        .with_workflow(
            "security-sweep",
            r##"id: security-sweep
meta: {bruk: {name: Security sweep}}
initial: Review
states:
  Review:
    invoke: {id: review, src: composite/two-model-review, onDone: {target: done}}
  done: {type: final}
"##,
        )
}

impl Module for ReviewKitModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.review-kit"),
            "Review Kit",
            "0.1.0",
        )
        .with_description("Agents and composites for reviewing changes.")
        .with_definitions(review_kit().manifest())
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        Some(review_kit())
    }
}

#[test]
fn a_modules_definitions_join_the_project_with_its_badge_until_it_is_turned_off() {
    let fake = Fake::ready();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(ReviewKitModule),
    ]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("kit-repo");
    init_repo(&repo_dir);
    let mut app = start_with_claude(db_path);

    // A new chat can pick the module's agent, which says whose it is.
    open_chats_for(&mut app, "kit-repo", &repo_dir);
    press_for(
        &mut app,
        "id:chat-new-agent",
        "role:option[Security reviewer (Module · Review Kit)]",
    );
    app.press("role:option[Security reviewer (Module · Review Kit)]")
        .unwrap();
    app.wait_for_gone("role:option[Security reviewer (Module · Review Kit)]", WAIT)
        .unwrap();
    assert!(app.shows("Security reviewer (Module · Review Kit)"));

    // The module's workflow is on the Workflows page beside Bruk's, with the module's badge.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("kit-repo · 4 workflows · 0 running", WAIT)
        .unwrap();
    assert!(app.screen().shows("Security sweep"));
    assert!(app.screen().shows("Module · Review Kit"));
    assert!(app.screen().shows("Built-in"));

    // The editor resolves the qualified module operation and can inspect its source.
    app.press("id:wfo-row-security-sweep").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("id:wfe-origin-badge").unwrap();
    app.wait_for("id:wfe-add-composite/acme.review-kit/two-model-review")
        .unwrap();
    app.press("id:wfe-state-Review").unwrap();
    app.press("id:wfe-composite/states/Review/invoke").unwrap();
    app.wait_for("id:wfe-composite-preview").unwrap();
    assert!(app.screen().texts().iter().any(
        |s| s.contains("agent: security-reviewer") && s.contains("Two agents review the diff")
    ));
    app.press("id:wfe-header-validate").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|s| s.starts_with("0 errors"))
    );
    app.press("id:wfe-header-back").unwrap();
    app.wait_for("id:wfo-row-security-sweep").unwrap();

    // Settings › Modules says what it adds; turning it off takes it all away.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-review-kit", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-acme-review-kit").unwrap();
    app.wait_for("id:prefs-module-acme-review-kit-contributes")
        .unwrap();
    assert!(app.screen().shows(
        "Agents: security-reviewer · Composites: two-model-review · Workflows: security-sweep"
    ));
    app.press("id:prefs-module-acme-review-kit-switch").unwrap();
    app.wait_for_within("id:prefs-module-acme-review-kit-off", WAIT)
        .unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_within("kit-repo · 3 workflows · 0 running", WAIT)
        .unwrap();
    assert!(!app.screen().shows("Security sweep"));
    assert!(!app.screen().shows("Module · Review Kit"));

    // And back on.
    app.press_key("mod+,").unwrap();
    app.wait_for_within("id:prefs-module-acme-review-kit-switch", WAIT)
        .unwrap();
    app.press("id:prefs-module-acme-review-kit-switch").unwrap();
    app.wait_for_within("Turned Review Kit on.", WAIT).unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_within("kit-repo · 4 workflows · 0 running", WAIT)
        .unwrap();
    assert!(app.screen().shows("Security sweep"));
}

// ---- A module's workflow step types ------------------------------------------------------------

/// A module that contributes one workflow step type (`step.type`), *Post update*.
struct ChatModule;

struct ChatPost;

impl WorkflowStepHandler for ChatPost {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
            .with_subtitle("Posts a message to a channel")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message"))
            .with_output(StepPort::text("message_id", "Message id"))
            .with_output(StepPort::text(
                "message_permalink_for_the_release_thread",
                "Message permalink",
            ))
    }

    fn execute(
        &self,
        _ctx: &ModuleContext,
        _request: StepExecRequest,
        _log: &dyn StepLogSink,
        _cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        Ok(StepExecOutcome::succeeded("Posted").with_output("message_id", "m-1"))
    }
}

impl Module for ChatModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.chat"), "Chat", "0.1.0")
            .with_description("Workflow steps that post to the team's chat.")
            .with_step_type(StepTypeId::from_static("post"))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(ChatPost)]
    }
}

#[test]
fn a_modules_step_types_join_the_palette_and_their_steps_are_set_up_on_their_form() {
    let fake = Fake::ready();
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(ChatModule),
    ]);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("notify-repo");
    init_repo(&repo_dir);
    let workflows = repo_dir.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(
        workflows.join("notify.yaml"),
        r##"id: notify
meta: {bruk: {name: Notify the team}}
initial: Post
states:
  Post:
    meta: {bruk: {name: Tell the channel}}
    invoke:
      id: post
      src: module/acme.chat/post
      input:
        channel: "#builds"
      onDone: {target: done}
  done: {type: final}
"##,
    )
    .unwrap();
    let mut app = start_with_claude(db_path);
    open_chats_for(&mut app, "notify-repo", &repo_dir);

    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("notify-repo · 4 workflows · 0 running", WAIT)
        .unwrap();
    app.press("id:wfo-row-notify").unwrap();
    app.wait_for("Tell the channel").unwrap();
    assert!(app.screen().shows("Module · acme.chat/post"));

    // The palette offers the module's step type, with the module's badge.
    app.press("id:wfo-inspector-edit").unwrap();
    let palette = "id:wfe-add-module/acme.chat/post";
    app.wait_for_within(palette, WAIT).unwrap();
    app.press("id:wfe-state-Post").unwrap();
    app.wait_for("Module · Chat").unwrap();
    assert!(
        app.screen()
            .matches("id:wfe-module-step-post-channel")
            .unwrap()
    );
    assert!(app.screen().shows("steps.post.output · text"));
    assert!(app.screen().shows("steps.post.message_id · text"));
    let outputs = "id:wfe-outputs-post";
    let long =
        format!("{outputs} >> text:steps.post.message_permalink_for_the_release_thread · text");
    let layout = Layout::of(app.screen());
    layout.assert_within_sides(outputs, "id:wfe-inspector");
    layout.assert_inside(&long, outputs);
    layout.assert_truncated(&long, nsh_core::EllipsizeMode::Middle);
    layout.assert_one_line(&format!("{outputs} >> text:steps.post.output · text"));

    app.type_text("id:wfe-new-key", "Release").unwrap();
    app.press("id:wfe-add-state").unwrap();
    app.type_text("id:wfe-new-invoke-id", "announce").unwrap();
    app.press(palette).unwrap();
    app.press("id:wfe-header-validate").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|s| s.contains("channel") && s.contains("required"))
    );
    app.type_text("id:wfe-module-step-announce-channel", "#releases")
        .unwrap();
    app.press("id:wfe-module-step-announce-channel-save")
        .unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    app.type_text("id:wfe-target/states/Release/invoke", "done")
        .unwrap();
    app.press("id:wfe-add/states/Release/invoke/onDone")
        .unwrap();
    app.press("id:wfe-state-Post").unwrap();
    let target = "id:wfe-field/states/Post/invoke/onDone/target";
    app.clear(target).unwrap();
    app.type_text(target, "Release").unwrap();
    app.press("id:wfe-header-validate").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|s| s.starts_with("0 errors"))
    );
    app.press("id:wfe-header-save").unwrap();
    app.wait_for_gone("Unsaved changes", WAIT).unwrap();
    let saved = std::fs::read_to_string(workflows.join("notify.yaml")).unwrap();
    let chart = factory_workflows::chart::Document::parse(&saved).unwrap();
    for (key, channel) in [("Post", "#builds"), ("Release", "#releases")] {
        let invoke = &chart.machine()["states"][key]["invoke"];
        assert_eq!(invoke["src"], "module/acme.chat/post");
        assert_eq!(invoke["input"]["channel"], channel);
    }
    app.press("id:wfe-tab-details").unwrap();

    // Settings › Modules says what it adds. Turned off, its step type leaves the palette, and
    // its steps say why they can't be set up.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-chat", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-acme-chat").unwrap();
    app.wait_for("id:prefs-module-acme-chat-contributes")
        .unwrap();
    assert!(app.screen().shows("Workflow step"));
    assert!(app.screen().shows("Post update"));
    app.press("id:prefs-module-acme-chat-switch").unwrap();
    app.wait_for_within("id:prefs-module-acme-chat-off", WAIT)
        .unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_gone(palette, WAIT).unwrap();
    app.wait_for("id:wfe-missing-post").unwrap();
    assert!(!app.screen().enabled("id:wfe-header-run").unwrap());
}

// ---- Subagents (BRUK-113) --------------------------------------------------------------------

/// Lead, which hands parts of its work to Helper, and Helper: the project's agents.
fn write_lead_agents(repo_dir: &Path) {
    let dir = repo_dir.join(".agents/bruk/agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lead.md"),
        "---\nname: Lead\ndescription: Leads the work.\nsandbox: workspace_write\nsubagents: [helper]\n---\nYou lead the work.\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("helper.md"),
        "---\nname: Helper\ndescription: Does one part of the work.\nsandbox: workspace_write\n---\nYou help.\n",
    )
    .unwrap();
}

/// A workflow of one step whose agent is Lead, running one subagent at a time.
fn write_delegate_workflow(repo_dir: &Path) {
    let dir = repo_dir.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("delegate.yaml"),
        r##"id: delegate
meta: {bruk: {name: Delegate, max_concurrent_subagents: 1}}
initial: Lead
states:
  Lead:
    meta: {bruk: {name: Lead the work}}
    invoke:
      id: lead
      src: bruk.agent
      input: {agent: lead, provider: claude, prompt: Lead the work.}
      onDone: {target: done}
  done: {type: final}
"##,
    )
    .unwrap();
}

/// Has the open project ask about hosts it doesn't trust (Project Settings › Agents & limits).
fn ask_about_untrusted_hosts(app: &mut App) {
    app.press_key("mod+shift+,").unwrap();
    press_for(app, "id:ps-tab-agents-limits", "Network & sandbox escapes");
    app.press("id:ps-network-requests-ask").unwrap();
}

/// Lead and its subagent Helper, as the fake answers them (BRUK-113). Lead says what it's about to
/// do, asks before starting Helper (as Antigravity asks about every call; Bruk answers), starts
/// Helper on two parts (one at a time, so the second waits its turn), waits for both (the first
/// wait returns the first report with the second still running, the next the second report), and
/// sums up. Helper reads a file and holds its first part until the test lets it go, and asks to
/// reach api.example.com for its second. The second part is started only once the first is held,
/// so the second showing as queued means what the first did before it held has been drawn too.
fn lead_and_helper(turn: &Turn<'_>) -> PromptOutcome {
    match turn.text.as_str() {
        "First part." => {
            turn.emit(AgentEvent::ToolCallStarted(
                ToolCall::new("read-1", "src/lib.rs", ToolKind::Read)
                    .with_status(ToolCallStatus::Completed),
            ));
            turn.reply("Looked at src/lib.rs.");
            turn.hold();
            turn.reply("First part done.");
            turn.usage(used(100, 10).with_cost_micros(10_000));
            done()
        }
        "Second part." => {
            let decision = turn.callbacks.request_permission(
                PermissionRequest::new("net", "Network access", ToolKind::Other)
                    .with_network_host("api.example.com")
                    .with_option(PermissionOption::new(
                        "once",
                        "Yes",
                        PermissionOptionKind::AllowOnce,
                    ))
                    .with_option(PermissionOption::new(
                        "no",
                        "No",
                        PermissionOptionKind::RejectOnce,
                    )),
            );
            turn.reply(if decision == PermissionDecision::selected("once") {
                "Second part done with the data."
            } else {
                "Second part done without the data."
            });
            turn.usage(used(100, 10).with_cost_micros(10_000));
            done()
        }
        _ => {
            turn.reply("Handing it out.");
            let asked = turn.callbacks.request_permission(
                PermissionRequest::new("start-1", "bruk_delegate_to_helper", ToolKind::Other)
                    .with_tool_name("mcp__bruk__delegate_to_helper")
                    .with_option(PermissionOption::new(
                        "once",
                        "Allow",
                        PermissionOptionKind::AllowOnce,
                    ))
                    .with_option(PermissionOption::new(
                        "no",
                        "Deny",
                        PermissionOptionKind::RejectOnce,
                    )),
            );
            turn.fake.state().bruk_answer = Some(asked);
            let mut bruk = turn.bruk();
            let first = bruk.delegate("First part.");
            turn.fake
                .wait_until(Duration::from_secs(30), None, |state| state.turn_held);
            let second = bruk.delegate("Second part.");
            // Each wait is kept as it returns, so a test can tell when the first has.
            let first_wait = bruk.wait(&[&first, &second]);
            turn.fake.state().waits.push(first_wait);
            let second_wait = bruk.wait(&[&second]);
            turn.fake.state().waits.push(second_wait);
            turn.reply("Both parts are in.");
            turn.usage(used(1000, 50).with_cost_micros(30_000));
            done()
        }
    }
}

/// Waits until Lead's first wait in [`lead_and_helper`] has returned, before Helper's second part
/// is let go by answering its question. Answered sooner, both parts could be done by the time
/// Lead's wait call gets to Bruk (its thread is slow on a busy machine), and that wait would
/// return both reports, with nothing still running.
fn wait_for_first_wait(app: &mut App, fake: &Fake) {
    wait_until(app, "Lead's first wait to return", || {
        !fake.state().waits.is_empty()
    });
}

/// A step whose agent hands work to its subagent shows what each child did (BRUK-113): each one
/// where Lead started it, folded under its name and task, queued while another runs, and opening to
/// what it did and its report; each wait with what it returned, the queued child reported over two;
/// the step inspector lists each with its status, time, tokens and cost, inside the step's totals.
/// A child's question in the Inbox names it and the agent that started it, Bruk's own tools never
/// ask, and the run opened again from its history after a restart still shows what each child did.
#[test]
fn a_steps_subagents_show_in_its_transcript_inspector_inbox_and_run_history() {
    let fake = Fake::ready();
    fake.script(lead_and_helper);
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("lead-repo");
    init_repo(&repo_dir);
    write_lead_agents(&repo_dir);
    write_delegate_workflow(&repo_dir);

    {
        let mut app = start_with_claude(db_path.clone());
        link_project(&mut app, "lead-repo", &repo_dir);
        ask_about_untrusted_hosts(&mut app);
        start_run(&mut app, "delegate");

        // Helper's first part runs while its second waits its turn, each where Lead started it,
        // after what Lead said first, and each in the step inspector.
        wait_until(&mut app, "Helper's first part to start", || {
            fake.state().turn_held
        });
        app.press("id:rp-technical").unwrap();
        app.wait_for_within("id:wf-inspector-subagent-helper-2 >> text:/queued/", WAIT)
            .unwrap();
        app.wait_for("id:wf-inspector-subagent-helper-1 >> text:/running/")
            .unwrap();
        app.press_key("mod+4").unwrap();
        // Child activity is already in order, with no parent disclosure.
        app.wait_for("id:rp-log-entry >> text:/Handing it out/")
            .unwrap();
        app.wait_for("id:rp-log-entry >> text:/helper-1.*First part/")
            .unwrap();
        app.wait_for("id:rp-log-entry >> text:/helper-2.*Second part/")
            .unwrap();
        app.wait_for("id:rp-log-entry >> text:/queued/").unwrap();
        // Bruk answered Lead's question about its own tool, and nothing went to the Inbox for it.
        assert_eq!(
            fake.state().bruk_answer,
            Some(PermissionDecision::selected("once"))
        );
        // Lead was told to start this binary in helper mode, which looked for the relay's flag as
        // the app's native module does, as the packaged app tells agents to start its own; its
        // children got no relay.
        let relays: Vec<(String, Vec<String>)> = fake
            .state()
            .sessions
            .iter()
            .filter_map(|session| session.bruk_relay.clone())
            .collect();
        assert_eq!(relays.len(), 1, "{relays:?}");
        let (program, args) = &relays[0];
        assert_eq!(Path::new(program), std::env::current_exe().unwrap());
        assert_eq!(args.len(), 2, "{args:?}");
        assert_eq!(args[0], "--bruk-mcp-relay");
        app.wait_for("id:rp-log-entry >> text:/Looked at src/")
            .unwrap();
        app.wait_for("id:rp-log-entry >> text:src/lib.rs").unwrap();
        fake.state().release_turn = true;

        // Helper's second part asks to reach a host: its Inbox item names it, and Lead, which
        // started it, in Lead's step.
        app.press("id:sidebar-inbox-btn").unwrap();
        app.wait_for_within(
            "Allow Claude's subagent Helper (helper-2) to reach api.example.com?",
            WAIT,
        )
        .unwrap();
        let screen = app.screen();
        assert!(screen.shows(
            "Step 'Lead the work' \u{b7} Subagent Helper (helper-2) of Lead \u{b7} api.example.com"
        ));
        assert!(screen.shows(
            "Subagent Helper (helper-2), which Lead started, asked to reach api.example.com in step 'Lead the work'."
        ));
        assert_eq!(
            screen
                .count("text:/^Allow Claude's subagent/")
                .unwrap()
                .min(1),
            1,
            "only Helper's question waits"
        );
        assert!(!screen.shows("bruk_delegate_to_helper"));
        wait_for_first_wait(&mut app, &fake);
        app.press("id:inbox-allow-once").unwrap();
        wait_for_event(&mut app, |event| {
            matches!(event, AppEvent::RunSaved { number: 1, .. })
        });

        // Back in the run: each wait says what it returned, so the second part was still running
        // at the first wait, and reported at the next.
        app.press("id:sidebar-workflows-1").unwrap();
        app.wait_for_within("id:wfo-row-delegate", WAIT).unwrap();
        app.press("id:wfo-row-delegate").unwrap();
        app.wait_for_within("id:wfo-recent-run-1", WAIT).unwrap();
        app.press("id:wfo-recent-run-1").unwrap();
        app.press_key("mod+4").unwrap();
        for (id, report) in [
            (1, "Still running: Helper (helper-2) (running)"),
            (2, "Reported: Helper (helper-2) (finished)"),
        ] {
            let row = format!("id:rp-log-entry >> text:/Got reports from Helper .*helper-{id}/");
            app.wait_for_within(&row, WAIT).unwrap();
            app.press(&row).unwrap();
            assert!(
                app.screen().texts().iter().any(|s| s.contains(report)),
                "{:?}",
                app.screen().texts()
            );
            app.press(&row).unwrap();
        }
        app.wait_for("id:rp-log-entry >> text:/Both parts are in/")
            .unwrap();
        let screen = app.screen();
        let waits = fake.state().waits.clone();
        assert!(waits[0].contains("Still running: `helper-2`"), "{waits:#?}");
        assert!(
            waits[1].contains(
                "## Report from `helper-2` (Helper, finished)\n\nSecond part done with the data."
            ),
            "{waits:#?}"
        );
        // The inspector lists each with its status, time, tokens and cost; the step's totals
        // include them.
        for child in ["helper-1", "helper-2"] {
            let selector = format!(
                "id:wf-inspector-subagent-{child} >> text:/finished · 0:\\d\\d · 110 tok · \\$0\\.01$/"
            );
            assert!(
                screen.matches(&selector).unwrap(),
                "{child}: {:?}",
                screen.texts()
            );
        }
        assert!(screen.shows("1270 tok"), "{:?}", screen.texts());
        assert!(screen.shows("$0.05"), "{:?}", screen.texts());
        app.press("id:wf-inspector-subagent-helper-2").unwrap();
        app.wait_for("id:rp-open-entry >> text:/Second part done with the data/")
            .unwrap();
        app.wait_for("id:rp-log-entry >> text:/Allow Claude's subagent Helper/")
            .unwrap();
    }

    // The run's history keeps what its subagents did with its step: saved, and shown again when
    // the run is opened after a restart.
    let saved = saved_run(&db_path, 1);
    let step = &saved.view.steps[0];
    let runs: Vec<(String, String, usize)> = step
        .subagents()
        .map(|run| (run.child_id.clone(), run.report.clone(), run.entries.len()))
        .collect();
    assert_eq!(runs.len(), 2, "{runs:#?}");
    assert_eq!(runs[0].0, "helper-1");
    // Its report is its turn's reply, as Lead got it.
    assert!(runs[0].1.ends_with("First part done."), "{runs:#?}");
    assert_eq!(runs[1].1, "Second part done with the data.");
    assert!(runs.iter().all(|(_, _, entries)| *entries > 0), "{runs:#?}");
    let mut app = start_with_claude(db_path.clone());
    app.wait_for_within("id:sidebar-workflows-1", WAIT).unwrap();
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-delegate", WAIT).unwrap();
    app.press("id:wfo-row-delegate").unwrap();
    app.wait_for_within("id:wfo-recent-run-1", WAIT).unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.press("id:rp-technical").unwrap();
    app.press("id:wf-inspector-subagent-helper-1").unwrap();
    app.wait_for_within(
        "id:rp-log-entry >> text:/Got reports from Helper .*helper-2/",
        WAIT,
    )
    .unwrap();
    app.wait_for("id:rp-log-entry >> text:/Looked at src/")
        .unwrap();
    app.wait_for("id:rp-open-entry >> text:/First part done/")
        .unwrap();
}

/// A step title long enough that a live permission request's reason wraps in the Inbox's Why
/// callout, and its status pill is cut.
const LONG_FETCH_STEP: &str = "Fetch the pricing data from the partner API and compare it with the numbers from the last two quarters of the year";

/// Folders deep enough that the path of a project in them, where a live permission request's
/// agent works, is too long for the permission card's heading.
const LONG_PROJECT_DIRS: &str =
    "clients/acme-platform-engineering/services/billing-and-invoicing/pricing-data-import";

/// A live permission request's long messages and path stay inside the Inbox's detail pane at 1280
/// points: what happens if nobody answers wraps, with Waiting rules whole beside it; the reason
/// wraps beside "Why:", and the feedback beside its icon; the status pill with the step's long
/// title is cut with an ellipsis; and the project's path is cut in its middle, so its end still
/// shows (BRUK-241).
#[test]
fn a_live_permission_requests_long_messages_and_path_stay_inside_the_inbox_detail_pane() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join(LONG_PROJECT_DIRS);
    let dir = repo_dir.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("fetch.yaml"),
        format!(
            r##"id: fetch
meta: {{bruk: {{name: Fetch}}}}
initial: Fetch
states:
  Fetch:
    meta: {{bruk: {{name: {LONG_FETCH_STEP}}}}}
    invoke:
      id: fetch
      src: bruk.agent
      input: {{provider: claude, prompt: Please fetch the data.}}
      onDone: {{target: done}}
  done: {{type: final}}
"##
        ),
    )
    .unwrap();
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "pricing", &repo_dir);
    ask_about_untrusted_hosts(&mut app);
    start_run(&mut app, "fetch");
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("Allow Claude to reach api.example.com?", WAIT)
        .unwrap();
    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();
    // Asked to allow it for the run, the Inbox says it can only be allowed once.
    app.press_key("alt+mod+enter").unwrap();
    app.wait_for("id:inbox-feedback").unwrap();
    let layout = Layout::of(app.screen());
    let pane = "id:inbox-detail-pane";

    // What happens if nobody answers wraps in its bar, with Waiting rules whole beside it.
    let (bar, timeout, rules) = (
        "id:inbox-timeout-bar",
        "id:inbox-timeout-text",
        "id:inbox-waiting-rules-btn",
    );
    layout.assert_wraps(timeout);
    layout.assert_inside(timeout, bar);
    layout.assert_inside(bar, pane);
    layout.assert_inside(rules, bar);
    layout.assert_one_line(&format!("{rules} >> text:Waiting rules"));
    assert!(layout.edges(timeout).right <= layout.edges(rules).left);

    // The reason wraps beside "Why:", and the feedback beside its icon.
    for (message, around) in [
        ("id:inbox-why-text", "id:inbox-why-callout"),
        ("id:inbox-feedback-text", "id:inbox-feedback"),
    ] {
        layout.assert_wraps(message);
        layout.assert_inside(message, around);
        layout.assert_inside(around, pane);
    }
    layout.assert_one_line("id:inbox-why-callout >> text:Why:");

    // The status pill is cut with an ellipsis; the pill after it and Open run stay inside.
    let (pill, status) = ("id:inbox-status-pill", "id:inbox-status-pill-text");
    layout.assert_truncated(status, EllipsizeMode::Tail);
    layout.assert_inside(status, pill);
    layout.assert_inside(pill, pane);
    layout.assert_one_line("text:Other runs keep going");
    layout.assert_inside("text:Other runs keep going", pane);
    layout.assert_inside("id:inbox-open-run", pane);

    // The project's path is cut in its middle, so its end still shows.
    let location = "id:inbox-permission-location";
    layout.assert_truncated(location, EllipsizeMode::Middle);
    layout.assert_inside(location, pane);
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|text| text.starts_with("on This Mac in ") && text.ends_with(LONG_PROJECT_DIRS)),
        "{:?}",
        app.screen().texts()
    );

    app.press("id:inbox-allow-once").unwrap();
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::RunSaved { number: 1, .. })
    });
}

/// Sets how many subagents run at once in Preferences, for the app at `db_path`.
fn set_subagents_at_once(db_path: &Path, limit: u32) {
    let db = ProjectDatabase::open(db_path).unwrap();
    let mut prefs = db
        .load_preferences()
        .unwrap()
        .unwrap_or_else(factory_core::AppPreferences::empty);
    prefs.general.max_concurrent_subagents = limit;
    db.save_preferences(&prefs).unwrap();
}

/// A chat whose agent hands work to its subagent shows what each child did (BRUK-113): each one
/// where the agent started it, folded under its name and task, queued while another runs (the
/// project sets no limit, so Preferences' one applies), and opening to what it did and its report;
/// each wait with what it returned; a child's question in the chat names it; the chat's totals
/// include what the children used; and the chat, opened again after a restart, still shows them.
#[test]
fn a_chats_subagents_show_in_the_chat_and_stay_with_it() {
    let fake = Fake::ready();
    fake.script(lead_and_helper);
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("lead-chat");
    init_repo(&repo_dir);
    write_lead_agents(&repo_dir);
    add_agents(&db_path, &[AgentProviderId::from_static("claude")]);
    set_subagents_at_once(&db_path, 1);

    {
        let mut app = start_with_db(db_path.clone());
        link_project(&mut app, "lead-chat", &repo_dir);
        ask_about_untrusted_hosts(&mut app);
        app.press("id:sidebar-chats-1").unwrap();
        app.wait_for("Chat with an agent in lead-chat").unwrap();
        press_for(&mut app, "id:chat-new-agent", "role:option[Lead]");
        app.press("role:option[Lead]").unwrap();
        app.wait_for_gone("role:option[Lead]", WAIT).unwrap();
        app.type_text("id:chat-composer-input", "Lead the work.")
            .unwrap();
        app.press("id:chat-send-btn").unwrap();

        // Helper's first part runs while its second waits its turn, each where the agent started
        // it, folded under its name and task.
        wait_until(&mut app, "Helper's first part to start", || {
            fake.state().turn_held
        });
        app.wait_for_within("id:chat-subagent-status-helper-2 >> text:queued", WAIT)
            .unwrap();
        let screen = app.screen();
        assert!(
            screen
                .matches("id:chat-subagent-status-helper-1 >> text:running")
                .unwrap()
        );
        assert!(screen.shows("Handing it out."));
        assert!(screen.shows("Helper (helper-1)"));
        assert!(screen.shows("First part."));
        assert!(!screen.shows("Looked at src/lib.rs."));
        assert_eq!(
            fake.state().bruk_answer,
            Some(PermissionDecision::selected("once"))
        );
        app.press("role:button[Subagent Helper (helper-1)]")
            .unwrap();
        app.wait_for("Looked at src/lib.rs.").unwrap();
        fake.state().release_turn = true;

        // Helper's second part asks to reach a host, in the chat, naming it.
        app.wait_for_within("id:chat-permission-prompt", WAIT)
            .unwrap();
        assert!(
            app.screen()
                .shows("Allow Claude's subagent Helper (helper-2) to reach api.example.com?")
        );
        // Answered once Lead's first wait has returned (see `wait_for_first_wait`). The chat can
        // draw it as Allow Once is pressed, and leaves the question in place (BRUK-256).
        wait_for_first_wait(&mut app, &fake);
        app.press_now("id:chat-permission-allow-once").unwrap();
        app.wait_for_within("Both parts are in.", WAIT).unwrap();

        // Each wait says what it returned: the second part was still running at the first, and
        // reported at the next. Each run says how it ended and what it took, and the chat's totals
        // include what they used.
        let screen = app.screen();
        assert!(screen.shows("Got reports from Helper (helper-1)"));
        assert!(screen.shows("Still running: Helper (helper-2) (running)"));
        assert!(screen.shows("Got reports from Helper (helper-2)"));
        for child in ["helper-1", "helper-2"] {
            assert!(
                screen
                    .matches(&format!(
                        "id:chat-subagent-status-{child} >> text:/^finished \u{b7} 0:\\d\\d \u{b7} 110 tok \u{b7} \\$0\\.01$/"
                    ))
                    .unwrap(),
                "{child}: {:?}",
                screen.texts()
            );
        }
        app.wait_for_within(
            "Lead \u{b7} Claude \u{b7} 1 message \u{b7} 1K tokens \u{b7} $0.05",
            WAIT,
        )
        .unwrap();
        app.press("role:button[Subagent Helper (helper-2)]")
            .unwrap();
        app.wait_for("Second part done with the data.").unwrap();
    }

    // The chat keeps what its subagents did.
    let chat_id = only_chat_id(&db_path);
    let mut app = start_with_db(db_path.clone());
    app.wait_for_within("id:sidebar-chats-1", WAIT).unwrap();
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for_within(&format!("id:chat-row-{chat_id}"), WAIT)
        .unwrap();
    app.press(&format!("id:chat-row-{chat_id}")).unwrap();
    app.wait_for_within("role:button[Subagent Helper (helper-1)]", WAIT)
        .unwrap();
    assert!(app.screen().shows("Got reports from Helper (helper-2)"));
    app.press("role:button[Subagent Helper (helper-1)]")
        .unwrap();
    app.wait_for("Looked at src/lib.rs.").unwrap();
    assert!(app.screen().shows("First part done."));
}

// ---- Checking subagent definitions (BRUK-114) --------------------------------------------------

/// Validate in the workflow editor warns about a step's subagent that will run otherwise than its
/// definition says, and still finds the workflow valid: its own subagents, which it never gets,
/// and a model the step's agent doesn't offer, which leaves it on the step's.
#[test]
fn validating_a_workflow_warns_about_subagents_that_run_otherwise_than_written() {
    let fake = Fake::ready();
    fake.state().models = vec![SelectChoice::new("fake-model-9", "Fake Model 9")];
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("lead-repo");
    init_repo(&repo_dir);
    write_lead_agents(&repo_dir);
    std::fs::write(
        repo_dir.join(".agents/bruk/agents/helper.md"),
        "---\nname: Helper\ndescription: Does one part of the work.\nmodel: fake-model-1\nsubagents: [lead]\n---\nYou help.\n",
    )
    .unwrap();
    write_delegate_workflow(&repo_dir);

    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    link_project(&mut app, "lead-repo", &repo_dir);
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("lead-repo · 4 workflows · 0 running", WAIT)
        .unwrap();
    app.press("id:wfo-row-delegate").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();

    // Claude's models fill in once its check at launch is through.
    press_for(&mut app, "id:wfe-header-validate", "0 errors · 2 warnings");
    let screen = app.screen();
    assert!(screen.shows(
        "• Warning: Step 'Lead the work': subagent 'helper' declares subagents of its own (lead), which are ignored: a subagent can't hand work to subagents."
    ));
    assert!(screen.shows(
        "• Warning: Step 'Lead the work': Claude doesn't offer the model 'fake-model-1' that subagent 'helper' asks for, so it runs on its parent's model."
    ));
}

/// A running step runs a subagent on the model it asks for only when the step's agent's check
/// listed it, the list Validate checks against, whatever the step's session offers (BRUK-138):
/// Validate warns about Helper's model, the session offers it, and Helper still runs on the step's
/// model, saying so, while Checker runs on the listed model it names.
#[test]
fn a_running_step_agrees_with_validate_about_its_subagents_models() {
    let fake = Fake::ready();
    fake.state().models = vec![SelectChoice::new("fake-model-9", "Fake Model 9")];
    fake.state().session_models = vec![
        SelectChoice::new("fake-model-1", "Fake Model 1"),
        SelectChoice::new("fake-model-9", "Fake Model 9"),
    ];
    fake.script(|turn| match turn.text.as_str() {
        "Help." | "Check." => {
            turn.reply("My part is done.");
            done()
        }
        _ => {
            let mut bruk = turn.bruk();
            let helper = bruk.delegate_to("helper", "Help.");
            let checker = bruk.delegate_to("checker", "Check.");
            let waits = vec![bruk.wait(&[&helper]), bruk.wait(&[&checker])];
            turn.fake.state().waits = waits;
            turn.reply("Both are in.");
            done()
        }
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("lead-repo");
    init_repo(&repo_dir);
    let agents = repo_dir.join(".agents/bruk/agents");
    std::fs::create_dir_all(&agents).unwrap();
    for (file, text) in [
        (
            "lead.md",
            "---\nname: Lead\ndescription: Leads the work.\nsandbox: workspace_write\nsubagents: [helper, checker]\n---\nYou lead the work.\n",
        ),
        (
            "helper.md",
            "---\nname: Helper\ndescription: Does one part of the work.\nsandbox: workspace_write\nmodel: fake-model-1\n---\nYou help.\n",
        ),
        (
            "checker.md",
            "---\nname: Checker\ndescription: Checks the work.\nsandbox: workspace_write\nmodel: Fake Model 9\n---\nYou check.\n",
        ),
    ] {
        std::fs::write(agents.join(file), text).unwrap();
    }
    write_delegate_workflow(&repo_dir);

    let mut app = start_with_claude(db_path.clone());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(&db_path) == Some(ready_as("me@example.com"))
    });
    // What the check listed is saved with it, for the pickers at the next launch.
    wait_until(&mut app, "Claude's models to be saved", || {
        saved_models(&db_path) == ["fake-model-9"]
    });
    link_project(&mut app, "lead-repo", &repo_dir);
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-delegate", WAIT).unwrap();
    app.press("id:wfo-row-delegate").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    press_for(&mut app, "id:wfe-header-validate", "0 errors · 1 warning");
    assert!(app.screen().shows(
        "• Warning: Step 'Lead the work': Claude doesn't offer the model 'fake-model-1' that subagent 'helper' asks for, so it runs on its parent's model."
    ));

    // Run from the editor.
    app.press("id:wfe-header-run").unwrap();
    app.wait_for("id:wfe-run-start").unwrap();
    app.press("id:wfe-run-start").unwrap();
    wait_for_event(&mut app, |event| {
        matches!(event, AppEvent::RunSaved { number: 1, .. })
    });
    let sessions = fake.state().sessions.clone();
    let [lead, helper, checker] = sessions.as_slice() else {
        panic!("{sessions:#?}");
    };
    assert_ne!(helper.model.as_deref(), Some("fake-model-1"));
    assert_eq!(helper.model, lead.model);
    assert_eq!(checker.model.as_deref(), Some("fake-model-9"));
    app.wait_for_within("id:run-footer-summary >> text:Succeeded", WAIT)
        .unwrap();
    app.press_key("mod+4").unwrap();
    app.press("id:rp-log-entry >> text:/Claude doesn't offer the model/")
        .unwrap();
    app.wait_for_within(
        "id:rp-open-entry >> text:/Claude doesn't offer the model fake-model-1 that subagent Helper asks for, so it runs on the step's model./",
        WAIT,
    ).unwrap();
}

// ---- What modules post: Inbox › Setup ----------------------------------------------------------

/// The fake module's context, once the module host has started it, to post notifications as the
/// module does.
fn module_context(fake: &Fake) -> ModuleContext {
    assert!(
        fake.wait_until(WAIT, None, |state| state.ctx.is_some()),
        "the fake module never started"
    );
    fake.state().ctx.clone().expect("the module has started")
}

/// What the fake Claude module posts when Claude can't find Node.js.
fn needs_node(body: &str) -> Notification {
    Notification::new("node", "Claude needs Node.js", body)
        .with_tone(NoticeTone::Warning)
        .with_inbox_setup(true)
        .with_action(NotificationAction::new(
            "Open Claude Settings",
            ActionTarget::OpenAgentSettings {
                provider: AgentProviderId::from_static("claude"),
            },
        ))
}

#[test]
fn what_a_module_posts_waits_in_inbox_setup_until_it_is_cleared_dismissed_or_turned_off() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_claude(temp.path().join("factory.db"));
    let module = module_context(&fake);
    module
        .notifications()
        .notify(needs_node("Install Node.js 20 or later."))
        .unwrap();

    // It waits in Inbox › Setup, with the module's badge rather than an agent's, what the module
    // wrote, and its action as a button.
    app.press("id:sidebar-inbox-btn").unwrap();
    press_for(
        &mut app,
        "label:Select Claude needs Node.js",
        "id:inbox-module-notice",
    );
    {
        let screen = app.screen();
        assert!(screen.matches("id:inbox-why-module-badge").unwrap());
        assert!(!screen.matches("id:inbox-why-agent-badge").unwrap());
        assert!(screen.shows("Fake Claude"));
        assert!(screen.shows("Install Node.js 20 or later."));
        assert!(screen.shows("Open Claude Settings"));
        assert!(
            screen
                .shows("Clears once Fake Claude sees it fixed, or when the module is turned off.")
        );
        assert!(screen.shows("All 1"));
    }

    // Posted again with the same key, the item is updated rather than another added.
    module
        .notifications()
        .notify(needs_node("Install Node.js 22 or later."))
        .unwrap();
    app.wait_for_within("Install Node.js 22 or later.", WAIT)
        .unwrap();
    assert!(!app.screen().shows("Install Node.js 20 or later."));
    assert!(app.screen().shows("All 1"));

    // Its action opens the agent's settings page.
    app.press("id:inbox-module-action").unwrap();
    app.wait_for_within(CHECK, WAIT).unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_gone(CHECK, WAIT).unwrap();

    // One that links to a page opens the page.
    let guide = "https://example.com/claude-setup";
    module
        .notifications()
        .notify(
            Notification::new("guide", "Finish setting Claude up", "")
                .with_inbox_setup(true)
                .with_action(NotificationAction::new(
                    "Open the Guide",
                    ActionTarget::OpenUrl {
                        url: guide.to_owned(),
                    },
                )),
        )
        .unwrap();
    press_for(
        &mut app,
        "label:Select Finish setting Claude up",
        "role:button[Open the Guide]",
    );
    assert!(app.screen().shows("From the Fake Claude module"));
    app.press("id:inbox-module-action").unwrap();
    app.wait_until("the guide opened", WAIT, |screen| {
        screen.opened_urls().iter().any(|url| url == guide)
    })
    .unwrap();

    // Cleared by the module, an item goes.
    module.notifications().clear("node").unwrap();
    app.wait_for_gone("label:Select Claude needs Node.js", WAIT)
        .unwrap();

    // Dismissed, it goes, and comes back only when the module posts it again.
    press_for(
        &mut app,
        "label:Select Finish setting Claude up",
        "role:button[Open the Guide]",
    );
    app.press("id:inbox-module-dismiss").unwrap();
    app.wait_for_gone("label:Select Finish setting Claude up", WAIT)
        .unwrap();
    module
        .notifications()
        .notify(Notification::new("guide", "Finish setting Claude up", "").with_inbox_setup(true))
        .unwrap();
    app.wait_for_within("label:Select Finish setting Claude up", WAIT)
        .unwrap();

    // Turned off, the module's items go.
    module
        .notifications()
        .notify(needs_node("Install Node.js 22 or later."))
        .unwrap();
    app.wait_for_within("label:Select Claude needs Node.js", WAIT)
        .unwrap();
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-claude", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-claude").unwrap();
    app.wait_for("id:prefs-module-test-claude-switch").unwrap();
    app.press("id:prefs-module-test-claude-switch").unwrap();
    app.wait_for_within("id:prefs-module-test-claude-off", WAIT)
        .unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_gone("label:Select Claude needs Node.js", WAIT)
        .unwrap();
    app.wait_for_gone("label:Select Finish setting Claude up", WAIT)
        .unwrap();
    assert!(app.screen().shows("All 0"));
}

#[test]
fn openrouters_item_about_a_missing_key_shows_in_the_inbox_until_a_key_is_picked() {
    let fake = Fake::ready();
    let mut modules: Vec<Arc<dyn Module>> = vec![Arc::new(FakeModule(fake.clone()))];
    modules.extend(factory_modules::offline_builtin_modules());
    let _modules = with_modules(modules);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    // A key to pick, as Settings › Secrets keeps it, shared with no project, so that runs
    // don't need its value.
    let key = factory_core::SecretRecord::new_keychain(
        "OPENROUTER_API_KEY",
        factory_core::SecretKind::Env {
            scope: factory_core::EnvScope::App {
                shared_with: factory_core::Sharing::NoProjects,
            },
            exposure: factory_core::Exposure::AgentAndSteps,
        },
        0,
    );
    ProjectDatabase::open(&db_path)
        .unwrap()
        .insert_secret_row(&key)
        .unwrap();
    let repo_dir = temp.path().join("ask-repo");
    init_repo(&repo_dir);
    let workflows = repo_dir.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    std::fs::write(
        workflows.join("ask.yaml"),
        r##"id: ask
meta: {bruk: {name: Ask a model}}
initial: Ask
states:
  Ask:
    invoke: {id: ask, src: module/bruk.openrouter/model_call, input: {prompt: Hi}, onDone: {target: done}}
  done: {type: final}
"##,
    )
    .unwrap();
    let mut app = start_with_claude(db_path);
    link_project(&mut app, "ask-repo", &repo_dir);

    // A Model call step with no key picked fails, and OpenRouter's item says where to pick one.
    start_run(&mut app, "ask");
    app.press("id:sidebar-inbox-btn").unwrap();
    press_for(
        &mut app,
        "label:Select OpenRouter needs an API key",
        "id:inbox-module-notice",
    );
    {
        let screen = app.screen();
        assert!(screen.matches("id:inbox-why-module-badge").unwrap());
        assert!(screen.shows("Create a Key"));
        assert!(screen.shows(
            "Model call steps fail until you pick your OpenRouter key under Settings › Modules › OpenRouter."
        ));
    }

    // Picked under Settings › Modules › OpenRouter, the key takes the item away.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-bruk-openrouter", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-bruk-openrouter").unwrap();
    app.wait_for_within("id:prefs-module-bruk-openrouter-setting-api_key", WAIT)
        .unwrap();
    app.press("id:prefs-module-bruk-openrouter-setting-api_key")
        .unwrap();
    app.wait_for("OPENROUTER_API_KEY").unwrap();
    app.press(&format!(
        "id:prefs-module-bruk-openrouter-setting-api_key-option-{}",
        key.id
    ))
    .unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_gone("label:Select OpenRouter needs an API key", WAIT)
        .unwrap();
    assert!(app.screen().shows("All 0"));
}

// ---- Long values in the step inspector (BRUK-230) --------------------------------------------

/// A folder whose name makes every path in it long: the repository's, and its runs' checkouts.
const LONG_FOLDER: &str =
    "a-folder-whose-long-name-makes-every-path-in-it-too-long-for-the-sidebar";

/// A step's long Config and Working dir wrap onto more lines beside their labels inside the step
/// inspector, instead of running past its edge. The labels keep to one line, level with their
/// values' first lines, and a short value still sits on one line at the right.
#[test]
fn a_steps_long_config_and_working_dir_wrap_inside_the_step_inspector() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let root = temp.path().join(LONG_FOLDER);
    let db_path = root.join("factory.db");
    let repo_dir = root.join("long-values");
    let bruk = repo_dir.join(".agents/bruk");
    std::fs::create_dir_all(bruk.join("skills")).unwrap();
    std::fs::create_dir_all(bruk.join("workflows")).unwrap();
    std::fs::write(
        bruk.join("skills/keep-each-change-small-and-easy-to-review.md"),
        "Keep each change small.\n",
    )
    .unwrap();
    std::fs::write(
        bruk.join("workflows/review.yaml"),
        r##"id: review
meta: {bruk: {name: Review}}
initial: Review
states:
  Review:
    invoke:
      id: review
      src: bruk.agent
      input:
        provider: claude
        prompt: Review it
        skills: [builtin/minimal-diffs, project/keep-each-change-small-and-easy-to-review]
      onDone: {target: done}
  done: {type: final}
"##,
    )
    .unwrap();
    init_repo(&repo_dir);
    let mut app = start_with_claude(db_path.clone());
    link_project(&mut app, "long-values", &repo_dir);

    start_run(&mut app, "review");
    app.wait_for_within("Completed 'Review' (1 step)", WAIT)
        .unwrap();
    let step = saved_run(&db_path, 1).view.steps.remove(0);
    let (config, working_dir) = (step.agent.config, step.git.working_dir);
    assert!(
        config.contains("project/keep-each-change-small-and-easy-to-review"),
        "{config}"
    );
    assert!(working_dir.contains(LONG_FOLDER), "{working_dir}");

    app.press_key("mod+2").unwrap();
    app.press("id:rp-route-stop-0").unwrap();
    app.press("id:rp-technical").unwrap();
    let inside = |selector: &str| format!("id:wf-inspector-panel >> {selector}");
    let (config, working_dir) = (
        inside(&text_reading(&config)),
        inside(&text_reading(&working_dir)),
    );
    app.wait_for(&working_dir).unwrap();
    let layout = Layout::of(app.screen());

    for (label, value) in [("Config", &config), ("Working dir", &working_dir)] {
        let label = inside(&format!("text:{label}"));
        layout.assert_within_sides(value, "id:wf-inspector-panel");
        layout.assert_wraps(value);
        layout.assert_one_line(&label);
        assert!(
            layout.edges(value).left >= layout.edges(&label).right,
            "{:?} {:?}",
            layout.edges(value),
            layout.edges(&label)
        );
        assert_eq!(layout.edges(value).top, layout.edges(&label).top);
    }
    // A short value sits on one line at the right edge the long ones wrap at.
    let (machine_label, machine) = (inside("text:Machine"), inside("text:This Mac"));
    layout.assert_one_line(&machine_label);
    layout.assert_one_line(&machine);
    assert!(layout.edges(&machine).left > layout.edges(&machine_label).right);
    assert_eq!(layout.edges(&machine).right, layout.edges(&config).right);
    assert_eq!(
        layout.edges(&machine).right,
        layout.edges(&working_dir).right
    );
}

// ---- Long text in chats (BRUK-239) -----------------------------------------------------------

/// A chat title too long for the chat header beside its controls.
const LONG_CHAT_TITLE: &str =
    "Find out why the payments integration tests time out on CI and make them pass again";
/// A worktree branch too long for the chat header's worktree button.
const LONG_BRANCH: &str = "agent/chat-find-out-why-the-payments-integration-tests-time-out";
/// The narrowest the chat header's worktree button gets: its icon and an ellipsis.
const WORKTREE_BUTTON_MIN_WIDTH: f32 = 48.0;
/// A lockfile's hash, with no place to break, too long for a line of the Changes panel or of a
/// tool call's details.
const LOCKFILE_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855e3b0c44298fc1c149afbf4c8996fb924";

/// A chat with Claude, saved for the app to open.
struct SavedChat {
    id: &'static str,
    title: &'static str,
    /// The branch of its worktree, when it works in one.
    branch: Option<&'static str>,
    entries: Vec<factory_core::ChatEntry>,
}

/// Registers the repository at `repo_dir` as the project `name` in the database at `db_path`, and
/// saves `chats` in it.
fn save_chats(db_path: &Path, name: &str, repo_dir: &Path, chats: Vec<SavedChat>) {
    let db = ProjectDatabase::open(db_path).unwrap();
    let project = db.register_project(name, repo_dir, "main", "").unwrap();
    for saved in chats {
        let mut chat = factory_core::ChatSession::new(
            saved.id,
            project.id,
            name,
            AgentProviderId::from_static("claude"),
            None,
            None,
            factory_core::ProjectSandboxMode::WorkspaceWrite,
            factory_core::current_unix_seconds(),
        );
        chat.title = saved.title.to_owned();
        chat.entries = saved.entries;
        if let Some(branch) = saved.branch {
            chat.workspace = factory_core::ChatWorkspace::Worktree;
            chat.worktree = Some(factory_core::ChatWorktree {
                path: repo_dir.with_file_name(format!("{}-worktree", saved.id)),
                branch: branch.to_owned(),
                pruned: false,
            });
        }
        db.save_chat_session(&chat).unwrap();
    }
}

/// Opens the chats of the app's only project, and in them the chat `id`, titled `title`.
fn open_saved_chat(app: &mut App, id: &str, title: &str) {
    app.press("id:sidebar-chats-1").unwrap();
    let row = format!("id:chat-row-{id}");
    app.wait_for_within(&row, WAIT).unwrap();
    app.press(&row).unwrap();
    app.wait_for(&format!("id:chat-header >> text:{title}"))
        .unwrap();
}

#[test]
fn chat_history_has_one_keyboard_stop_for_all_visible_conversations() {
    let fake = Fake::ready();
    fake.script(|turn| {
        turn.reply("Updated the notes");
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("history");
    init_repo(&repo);
    let db = ProjectDatabase::open(&db_path).unwrap();
    let project = db.register_project("history", &repo, "main", "").unwrap();
    for (id, title, updated) in [
        ("recent", "Latest", 40),
        ("middle", "Middle", 30),
        ("old", "Earlier", 20),
        ("past", "Archived thread", 10),
    ] {
        let mut chat = factory_core::ChatSession::new(
            id,
            project.id,
            "history",
            AgentProviderId::from_static("claude"),
            None,
            None,
            factory_core::ProjectSandboxMode::WorkspaceWrite,
            updated,
        );
        chat.title = title.to_owned();
        chat.archived_at = (id == "past").then_some(50);
        db.save_chat_session(&chat).unwrap();
    }
    drop(db);
    let mut app = start_with_claude(db_path);
    app.press("id:sidebar-chats-1").unwrap();
    let list = "role:tablist[Chat history]";
    let selected = |app: &App, tab: &str| app.screen().accessibility_state(tab).unwrap().selected;
    let (recent, middle, old, past, archive) = (
        "role:tab[Latest]",
        "role:tab[Middle]",
        "role:tab[Earlier]",
        "role:tab[Archived thread]",
        "id:chat-archived-toggle",
    );
    app.wait_for(list).unwrap();
    assert_eq!(
        app.screen().accessibility_orientation(list).unwrap(),
        Some(nsh_core::geometry::Axis::Vertical)
    );
    assert_eq!(
        app.screen()
            .count("role:tablist[Chat history] >> role:tab")
            .unwrap(),
        3
    );
    assert!(!app.screen().matches(past).unwrap());

    // Enter at the first conversation without opening it. A new composer
    // appears with each selection and must leave focus in the history.
    app.tab_to("id:chat-new-btn");
    app.assert_focus_after("tab", recent);
    assert!(!selected(&app, recent));
    app.assert_focus_after("down", middle);
    app.wait_for("id:chat-header >> text:Middle").unwrap();
    app.wait_for("id:chat-composer-input").unwrap();
    assert!(app.has_focus_ring(middle));
    assert!(selected(&app, middle));
    app.assert_focus_after("tab", archive);
    app.assert_focus_after("shift+tab", middle);
    app.assert_focus_after("end", old);
    app.assert_focus_after("down", recent);
    app.assert_focus_after("up", old);

    // The disclosure is a separate action. Expanded archived rows join
    // the same arrow order and become the entry point when selected.
    app.assert_focus_after("tab", archive);
    app.press_key("space").unwrap();
    app.wait_for(past).unwrap();
    assert!(selected(&app, old));
    app.assert_focus_after("shift+tab", old);
    app.assert_focus_after("down", past);
    app.wait_for("id:chat-archived-banner").unwrap();
    assert!(selected(&app, past));
    assert!(
        app.screen()
            .accessibility_description(past)
            .unwrap()
            .unwrap()
            .contains("Archived")
    );
    app.assert_focus_after("shift+tab", archive);
    app.assert_focus_after("tab", past);
    app.assert_focus_after("shift+tab", archive);
    app.press_key("space").unwrap();
    assert!(!app.screen().matches(past).unwrap());
    assert!(app.screen().matches("id:chat-archived-banner").unwrap());
    app.assert_focus_after("shift+tab", recent);
    app.press_key("enter").unwrap();
    app.wait_for("id:chat-header >> text:Latest").unwrap();
    app.assert_focus_after("down", middle);

    // Activity moves this chat to the top. Its tab stays mounted and
    // arrow navigation follows the new order on reentry.
    let row = "id:chat-row-middle";
    let before = app.screen().id(row).unwrap();
    send_and_wait(&mut app, &fake, "Update the notes", 1);
    assert_eq!(app.screen().id(row).unwrap(), before);
    assert!(selected(&app, row));
    app.shift_tab_to(row);
    app.assert_focus_after("down", recent);
    app.assert_focus_after("home", row);
}

#[test]
fn an_archived_only_history_opens_from_the_keyboard_and_delete_returns_to_the_composer() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("history");
    init_repo(&repo);
    save_chats(
        &db_path,
        "history",
        &repo,
        vec![SavedChat {
            id: "only",
            title: "Only chat",
            branch: None,
            entries: Vec::new(),
        }],
    );
    let mut app = start_with_claude(db_path);
    open_saved_chat(&mut app, "only", "Only chat");
    app.tab_to("id:chat-changes-btn");
    app.assert_focus_after("end", "id:chat-delete-btn");
    app.assert_focus_after("left", "id:chat-archive-btn");
    app.press_key("enter").unwrap();
    app.wait_for("id:chat-archived-banner").unwrap();
    let tab = "role:tab[Only chat]";
    let toggle = "id:chat-archived-toggle";
    assert!(app.screen().accessibility_state(tab).unwrap().selected);
    app.tab_to(toggle);
    app.press_key("space").unwrap();
    assert!(!app.screen().matches(tab).unwrap());
    app.assert_focus_after("shift+tab", "id:chat-new-btn");
    app.assert_focus_after("tab", toggle);
    app.press_key("enter").unwrap();
    app.assert_focus_after("tab", tab);
    app.open_alert("id:chat-delete-btn");
    app.choose_alert("Delete");
    app.wait_for("id:chat-composer-input").unwrap();
    assert!(!app.screen().matches("role:tablist[Chat history]").unwrap());
    app.press_key("k").unwrap();
    assert_eq!(
        app.screen().input_text("id:chat-composer-input").unwrap(),
        Some("k")
    );
}

/// A frozen worktree chat gives up space for the branch before shortening
/// its title. The controls stay inside the narrowest pane, and the delete
/// prompt always names the full chat (BRUK-239).
#[test]
fn a_frozen_worktree_chats_header_keeps_its_controls_in_a_narrow_window() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    // Claude isn't on the agent list, so its chats are frozen.
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("payments");
    init_repo(&repo_dir);
    save_chats(
        &db_path,
        "payments",
        &repo_dir,
        vec![
            SavedChat {
                id: "chat-long",
                title: LONG_CHAT_TITLE,
                branch: Some(LONG_BRANCH),
                entries: Vec::new(),
            },
            SavedChat {
                id: "chat-short",
                title: "Tidy the README",
                branch: Some("agent/chat-tidy"),
                entries: Vec::new(),
            },
        ],
    );
    let mut app = start_with_db(db_path);
    let (header, button) = ("id:chat-header", "id:chat-worktree-btn");

    // Short values show whole, as they did.
    open_saved_chat(&mut app, "chat-short", "Tidy the README");
    let layout = Layout::of(app.screen());
    layout.assert_one_line(&format!("{header} >> text:Tidy the README"));
    layout.assert_one_line(&format!("{button} >> text:agent/chat-tidy"));

    // In the window the app opens in, the branch name has given up its room before the title.
    open_saved_chat(&mut app, "chat-long", LONG_CHAT_TITLE);
    app.wait_for("id:chat-locked-pill >> text:Frozen").unwrap();
    let row = format!("role:tab[{LONG_CHAT_TITLE}]");
    let layout = Layout::of(app.screen());
    layout.assert_inside(&row, "id:chat-history");
    layout.assert_truncated(
        &format!("{row} >> text:{LONG_CHAT_TITLE}"),
        EllipsizeMode::Tail,
    );
    assert!(
        app.screen()
            .accessibility_description(&row)
            .unwrap()
            .unwrap()
            .contains("Frozen")
    );
    let (title, branch) = (
        format!("{header} >> text:{LONG_CHAT_TITLE}"),
        format!("{button} >> text:{LONG_BRANCH}"),
    );
    let layout = Layout::of(app.screen());
    layout.assert_truncated(&branch, EllipsizeMode::Tail);
    layout.assert_inside(&branch, button);
    assert_eq!(layout.edges(button).width(), WORKTREE_BUTTON_MIN_WIDTH);
    layout.assert_truncated(&title, EllipsizeMode::Tail);
    assert!(
        layout.edges(&title).width() > 200.0,
        "{title} {:?}",
        layout.edges(&title)
    );

    // At 1100 points, the title has given up its room too, and every control is whole, in order,
    // inside the header.
    app.set_viewport(Size::new(px(1100.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());
    assert_eq!(layout.edges(header).right, 1100.0);
    layout.assert_truncated(&title, EllipsizeMode::Tail);
    layout.assert_truncated(&branch, EllipsizeMode::Tail);
    let mut before = layout.edges(&title).right;
    for control in [
        "id:chat-locked-pill",
        button,
        "id:chat-changes-btn",
        "id:chat-context-btn",
        "id:chat-access",
        "id:chat-archive-btn",
        "id:chat-delete-btn",
    ] {
        layout.assert_inside(control, header);
        let edges = layout.edges(control);
        assert!(
            edges.left >= before,
            "{control} {edges:?} runs into what's before it, up to {before}"
        );
        before = edges.right;
    }
    layout.assert_one_line("id:chat-locked-pill >> text:Frozen");
    layout.assert_one_line("id:chat-access >> text:Workspace write");

    // At minimum width the system alert still names the full chat.
    app.set_viewport(Size::new(px(960.0), px(920.0))).unwrap();
    let alert = app.open_alert("id:chat-delete-btn");
    assert_eq!(
        alert.title.as_deref(),
        Some("Delete the chat and its worktree?")
    );
    assert!(alert.message.unwrap().contains(LONG_CHAT_TITLE));
    app.choose_alert("Cancel");
    let layout = Layout::of(app.screen());
    assert_eq!(layout.edges(header).right, 960.0);
    layout.assert_truncated(&title, EllipsizeMode::Tail);
    layout.assert_inside("id:chat-delete-btn", header);

    app.tab_to("id:split-Chat history width");
    app.press_key("end").unwrap();
    let layout = Layout::of(app.screen());
    assert_eq!(layout.edges(header).width(), 400.0);
    for control in [
        "id:chat-locked-pill",
        button,
        "id:chat-changes-btn",
        "id:chat-context-btn",
        "id:chat-access",
        "id:chat-archive-btn",
        "id:chat-delete-btn",
    ] {
        layout.assert_inside(control, header);
    }
}

/// With the Changes panel open, a subagent's line with a long name and status cuts both with an
/// ellipsis, inside the transcript, and in a narrower window a failed tool call's error in what it
/// did shrinks below its cap. A line of a tool call's output, and a diff line in the Changes panel,
/// with a run too long to wrap, show whole in blocks that scroll sideways to their ends
/// (BRUK-239).
#[cfg(unix)]
#[test]
fn a_long_subagent_line_stays_inside_the_transcript_beside_the_changes_panel() {
    use factory_core::{ChatEntry, ChatToolStatus};
    use factory_types::{SubagentRun, SubagentStatus};
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    /// The widest a failed tool call's error gets in what a subagent did.
    const ERROR_MAX_WIDTH: f32 = 220.0;
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("payments");
    init_repo(&repo_dir);
    // More lines than Bruk saves in a preview. The full counts and
    // original hunk header still belong to the whole change.
    std::fs::write(
        repo_dir.join("README.md"),
        format!("demo\n{LOCKFILE_HASH}\n{}", "updated\n".repeat(160)),
    )
    .unwrap();
    let error = "Permission denied: the sandbox keeps the agent out of ~/.ssh/known_hosts";
    let subagent = SubagentRun {
        child_id: "security-reviewer-2".to_owned(),
        subagent_id: "security-reviewer".to_owned(),
        name: "Security reviewer".to_owned(),
        task: "Review the change for injection risks and secrets in logs".to_owned(),
        status: SubagentStatus::Stopped,
        entries: vec![ChatEntry::Tool {
            tool_id: None,
            verb: "Read".to_owned(),
            target: "~/.ssh/known_hosts".to_owned(),
            status: ChatToolStatus::Failed,
            detail: error.to_owned(),
            input: String::new(),
            output: String::new(),
        }],
        duration_ms: Some(64_000),
        tokens_unreported: true,
        ..SubagentRun::default()
    };
    save_chats(
        &db_path,
        "payments",
        &repo_dir,
        vec![SavedChat {
            id: "chat-review",
            title: "Review the change",
            branch: None,
            entries: vec![
                ChatEntry::User {
                    text: "Review the change.".to_owned(),
                    sent_at: 0,
                    attachments: Vec::new(),
                },
                ChatEntry::Subagent { run: subagent },
                ChatEntry::Tool {
                    tool_id: None,
                    verb: "Bash".to_owned(),
                    target: "cat Cargo.lock".to_owned(),
                    status: ChatToolStatus::Succeeded,
                    detail: String::new(),
                    input: "cat Cargo.lock".to_owned(),
                    output: format!(
                        "[[package]]\nname = \"serde\"\nchecksum = \"{LOCKFILE_HASH}\"\n"
                    ),
                },
            ],
        }],
    );
    let mut app = start_with_db(db_path);
    app.set_viewport(Size::new(px(1280.0), px(920.0))).unwrap();
    open_saved_chat(&mut app, "chat-review", "Review the change");
    app.press("id:chat-changes-btn").unwrap();
    let panel = "id:chat-changes-panel";
    app.wait_for(panel).unwrap();
    wait_for_chat_git_status(&mut app);
    let diff_line = format!("id:diff-lines >> text:{LOCKFILE_HASH}");
    app.wait_for(&diff_line).unwrap();
    assert!(app.screen().shows("+161"));
    assert!(app.screen().shows("@@ -1 +1,162 @@"));
    assert!(app.screen().shows("Preview · 120 lines"));

    // The subagent's line cuts its name and its status inside it, and ends before the panel.
    let line = "id:chat-subagent-1";
    let (name, status) = (
        format!("{line} >> text:Security reviewer (security-reviewer-2)"),
        format!("{line} >> text:stopped before it reported its tokens \u{b7} 1:04"),
    );
    let layout = Layout::of(app.screen());
    for cut in [&name, &status] {
        layout.assert_truncated(cut, EllipsizeMode::Tail);
        layout.assert_inside(cut, line);
    }
    layout.assert_one_line(&format!("{line} >> text:Subagent"));
    assert!(
        layout.edges(line).right <= layout.edges(panel).left,
        "{line} {:?} runs into {panel} {:?}",
        layout.edges(line),
        layout.edges(panel)
    );

    // The diff line stays whole on one line, and the file's lines scroll sideways to its end.
    let lines = "id:diff-lines";
    layout.assert_one_line(&diff_line);
    layout.assert_inside(lines, panel);
    // DiffView owns the horizontal scroll inside its vertical viewport.
    let nodes = app.screen().layout_nodes();
    let mut id = app.screen().id(&diff_line).unwrap();
    let root = app.screen().id(lines).unwrap();
    loop {
        assert_ne!(id, root, "the line has no horizontal scroll");
        let node = nodes.iter().find(|n| n.id == id).unwrap();
        if let Some(scroll) = &node.scroll
            && scroll.horizontal
        {
            let reach = layout.edges(&diff_line).right - node.bounds.origin.x.0;
            assert!(scroll.content_size.unwrap().width.0 >= reach);
            break;
        }
        id = node.parent;
    }

    // In a narrower window, the failed call's error in what the subagent did gives up room below
    // its cap, inside the list.
    app.set_viewport(Size::new(px(1100.0), px(920.0))).unwrap();
    app.press(line).unwrap();
    let activity = "id:chat-subagent-1-activity";
    let error = format!("{activity} >> text:{error}");
    app.wait_for(&error).unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_truncated(&error, EllipsizeMode::Tail);
    layout.assert_inside(&error, activity);
    assert!(layout.edges(&error).width() < ERROR_MAX_WIDTH);

    // The output's paragraph with the hash is as wide as the hash, and its block scrolls sideways
    // to it.
    app.press("id:chat-tool-2").unwrap();
    let output = "id:chat-tool-2-output-block";
    app.wait_for(output).unwrap();
    let hash = format!("{output} >> text:/{LOCKFILE_HASH}/");
    let layout = Layout::of(app.screen());
    layout.assert_scrolls_sideways_to(output, &hash);
    assert!(layout.edges(&hash).right > layout.edges(output).right);
    layout.assert_inside(output, "id:chat-tool-2-details");

    // With the history at its widest, keep the transcript and the
    // open panel reachable by stacking them inside the conversation.
    app.tab_to("id:split-Chat history width");
    app.press_key("end").unwrap();
    let conversation = "id:chat-drop-zone";
    let layout = Layout::of(app.screen());
    assert_eq!(layout.edges(conversation).width(), 400.0);
    layout.assert_inside(panel, conversation);
    layout.assert_inside("id:chat-changes-close", panel);
    assert_eq!(
        layout.edges(panel).width(),
        layout.edges(conversation).width()
    );
    app.press("id:chat-context-btn").unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_inside("id:chat-context-panel", conversation);
    layout.assert_inside("id:chat-context-close", "id:chat-context-panel");
    assert_eq!(layout.edges("id:chat-context-panel").width(), 400.0);
}

/// Agents with names too long for their tiles in a new chat's setup: each name is cut with an
/// ellipsis inside its tile, as three of them share the row (BRUK-239).
#[test]
fn long_agent_names_are_cut_inside_the_new_chats_provider_tiles() {
    use nsh_core::EllipsizeMode;

    const AGENTS: [(&str, &str); 3] = [
        ("acme-security", "Acme Security Review Agent for Payments"),
        ("acme-docs", "Acme Documentation Writer for Payments"),
        ("acme-tests", "Acme Integration Test Fixer for Payments"),
    ];
    let fakes = AGENTS.map(|(id, name)| Fake::ready_as(id, name));
    let _modules = with_fakes(&fakes.iter().collect::<Vec<_>>());
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("tiles");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(
        &db_path,
        &AGENTS.map(|(id, _)| AgentProviderId::from_static(id)),
    );
    let mut app = start_with_db(db_path);
    open_chats_for(&mut app, "tiles", &repo_dir);
    for (id, _) in AGENTS {
        app.wait_for_within(&format!("id:chat-new-provider-{id}"), WAIT)
            .unwrap();
    }

    let layout = Layout::of(app.screen());
    for (id, name) in AGENTS {
        let (tile, label) = (
            format!("id:chat-new-provider-{id}"),
            format!("id:chat-new-provider-{id}-label"),
        );
        assert!(
            app.screen()
                .matches(&format!("{tile} >> text:{name}"))
                .unwrap(),
            "{tile} doesn't read {name}"
        );
        layout.assert_truncated(&label, EllipsizeMode::Tail);
        layout.assert_inside(&label, &tile);
        layout.assert_inside(&tile, "id:chat-new-provider-group");
    }
}

// ---- Long text in Settings › Providers, Modules and Advanced (BRUK-246) ------------------------

/// What an agent installed with npm says while it installs: too long for the room Cancel leaves.
const LONG_INSTALL_PHASE: &str =
    "Installing @agentclientprotocol/claude-agent-acp 0.113.0 with pnpm 10.x";

/// At the Settings window's minimum width, a long install phase wraps beside Cancel, which stays
/// whole inside the Installation card and still stops the install. Before installing, the short
/// license link keeps to one line, uncut (BRUK-246).
#[test]
fn a_long_install_phase_wraps_beside_cancel_at_the_minimum_width() {
    let fake = Fake::default();
    fake.state().install_phase = Some(LONG_INSTALL_PHASE.to_owned());
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    let card = "id:prefs-claude-module-install";

    app.wait_for_within("id:prefs-claude-module-download-preview", WAIT)
        .unwrap();
    resize_settings(&mut app, 760.0);
    {
        let layout = Layout::of(app.screen());
        assert_eq!(layout.edges("id:prefs-surface").width(), 760.0);
        let license = "id:prefs-claude-module-license";
        layout.assert_inside(license, card);
        layout.assert_one_line(&format!("{license} >> text:Apache-2.0"));
    }

    press_for(
        &mut app,
        "id:prefs-claude-module-install-button",
        LONG_INSTALL_PHASE,
    );
    resize_settings(&mut app, 760.0);
    let layout = Layout::of(app.screen());
    let (progress, phase, cancel) = (
        "id:prefs-claude-module-install-progress",
        "id:prefs-claude-module-install-phase",
        "id:prefs-claude-module-install-cancel",
    );
    layout.assert_within_sides(card, "id:prefs-surface");
    layout.assert_inside(progress, card);
    layout.assert_wraps(phase);
    layout.assert_inside(phase, progress);
    layout.assert_inside(cancel, progress);
    layout.assert_one_line(&format!("{cancel} >> text:Cancel"));
    assert!(layout.edges(phase).right <= layout.edges(cancel).left);

    app.press(cancel).unwrap();
    app.wait_for_within("Stopped installing Claude.", WAIT)
        .unwrap();
    assert!(fake.state().installed.is_none());
}

/// At the Settings window's minimum width, the message after Reset Settings to Defaults, which
/// says what Claude's module deletes, wraps beside the button, which stays whole inside the window
/// (BRUK-246).
#[test]
fn the_reset_message_wraps_beside_reset_at_the_minimum_width() {
    let fake = Fake::installed("1.2.0");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));

    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for_within("id:prefs-reset-defaults", WAIT)
        .unwrap();
    app.press("id:prefs-reset-defaults").unwrap();
    let message = format!("Restored default settings. {REMOVAL_NOTE}");
    app.wait_for_within(&message, WAIT).unwrap();
    app.wait_until_idle().unwrap();
    resize_settings(&mut app, 760.0);
    let layout = Layout::of(app.screen());

    let (row, feedback, reset) = (
        "id:prefs-reset-row",
        "id:prefs-feedback",
        "id:prefs-reset-defaults",
    );
    assert!(app.screen().matches(&text_reading(&message)).unwrap());
    layout.assert_inside(&text_reading(&message), feedback);
    layout.assert_within_sides(row, "id:prefs-surface");
    layout.assert_wraps(feedback);
    layout.assert_inside(feedback, row);
    layout.assert_inside(reset, row);
    layout.assert_one_line(&format!("{reset} >> text:Reset Settings to Defaults"));
    assert!(layout.edges(feedback).right <= layout.edges(reset).left);
}

/// A sign-in page whose query has no place to break, as an OAuth sign-in's has.
const LONG_LOGIN_URL: &str = "https://fake.example.com/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=https%3A%2F%2Ffake.example.com%2Foauth%2Fcode%2Fcallback&scope=org%3Acreate_api_key+user%3Aprofile+user%3Ainference&code_challenge=Y2hhbGxlbmdlLWNoYWxsZW5nZS1jaGFsbGVuZ2U&code_challenge_method=S256&state=c3RhdGUtc3RhdGUtc3RhdGU";

/// A long sign-in link keeps to one line inside the Account card, cut with an ellipsis, and Copy
/// Link copies all of it (BRUK-246).
#[test]
fn a_long_sign_in_link_is_cut_with_an_ellipsis_and_copied_whole() {
    use nsh_core::EllipsizeMode;

    let fake = Fake::installed("1.2.0");
    fake.state().login_url = Some(LONG_LOGIN_URL.to_owned());
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("Not signed in", WAIT).unwrap();

    press_for(
        &mut app,
        "id:prefs-claude-module-sign-in-browser",
        "id:prefs-claude-module-sign-in-url",
    );
    // The sign-in says it waits for the browser just after it gives the link, which draws the card
    // again, Cancel with it.
    app.wait_for_within("Waiting for the browser\u{2026}", WAIT)
        .unwrap();
    let (progress, url) = (
        "id:prefs-claude-module-sign-in-progress",
        "id:prefs-claude-module-sign-in-url",
    );
    assert!(app.screen().matches(&text_reading(LONG_LOGIN_URL)).unwrap());
    let layout = Layout::of(app.screen());
    layout.assert_inside(&text_reading(LONG_LOGIN_URL), url);
    layout.assert_within_sides(progress, "id:prefs-surface");
    layout.assert_truncated(url, EllipsizeMode::Tail);
    layout.assert_inside(url, progress);

    app.press("id:prefs-claude-module-sign-in-copy").unwrap();
    assert_eq!(app.screen().clipboard(), Some(LONG_LOGIN_URL));
    app.press("id:prefs-claude-module-sign-in-cancel").unwrap();
    app.wait_for_within("Sign-in cancelled.", WAIT).unwrap();
}

/// A module's homepage too long for the Website row of its About card.
const LONG_HOMEPAGE: &str = "https://github.com/acme/bruk-modules/tree/main/deploy-status";

/// A module with nothing but a manifest that names its homepage.
struct HomepageModule;

impl Module for HomepageModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.deploys"),
            "Deploy Status",
            "0.1.0",
        )
        .with_homepage_url(LONG_HOMEPAGE)
    }
}

/// At the Settings window's minimum width, a module's long homepage is cut in its middle inside
/// its About card, so its host and its end both show, and pressing it still opens all of it
/// (BRUK-246).
#[test]
fn a_long_module_homepage_is_cut_in_its_middle_inside_the_about_card() {
    use nsh_core::EllipsizeMode;

    let fake = Fake::installed("1.2.0");
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(HomepageModule),
    ]);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-deploys", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-acme-deploys").unwrap();
    let (card, link) = (
        "id:prefs-module-acme-deploys-about",
        "id:prefs-module-acme-deploys-homepage",
    );
    app.wait_for_within(link, WAIT).unwrap();
    assert!(
        app.screen()
            .matches(&format!("{card} >> role:link"))
            .unwrap()
    );
    resize_settings(&mut app, 760.0);
    let layout = Layout::of(app.screen());

    let url = format!("{link} >> {}", text_reading(LONG_HOMEPAGE));
    layout.assert_within_sides(card, "id:prefs-surface");
    layout.assert_inside(link, card);
    layout.assert_truncated(&url, EllipsizeMode::Middle);
    layout.assert_inside(&url, link);

    app.press(link).unwrap();
    app.wait_until("the homepage opened", WAIT, |screen| {
        screen.opened_urls().iter().any(|url| url == LONG_HOMEPAGE)
    })
    .unwrap();
}

/// An agent's long name over its row in Settings › Providers is cut with an ellipsis inside the
/// list, and "· one account" stays whole beside it (BRUK-246).
#[test]
fn a_long_agent_name_is_cut_over_its_row_in_the_providers_list() {
    use nsh_core::EllipsizeMode;

    const NAME: &str = "Acme Security Review Agent for Payments";
    let fake = Fake::ready_as("acme-security", NAME);
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    add_agents(&db_path, &[AgentProviderId::from_static("acme-security")]);
    let mut app = start_with_db(db_path);
    // Settings opens once the module host has started and the fake's module has named the agent
    // (BRUK-255), so the header over its row reads its name from the start.
    wait_for_event(&mut app, |event| *event == AppEvent::AgentsNamed);
    open_provider_settings(&mut app);
    let (header, name) = (
        "id:prefs-provider-group-acme-security",
        "id:prefs-provider-group-acme-security-name",
    );
    app.wait_for_within(name, WAIT).unwrap();
    app.wait_until_idle().unwrap();
    let reading = format!("{header} >> {}", text_reading(NAME));
    let layout = Layout::of(app.screen());
    layout.assert_inside(&reading, name);

    let account = format!("{header} >> text:\u{b7} one account");
    layout.assert_inside(header, "id:prefs-providers-rail");
    layout.assert_truncated(name, EllipsizeMode::Tail);
    layout.assert_inside(name, header);
    layout.assert_one_line(&account);
    layout.assert_inside(&account, header);
    assert!(layout.edges(name).right <= layout.edges(&account).left);
}

/// Waits for each view of `readings` to hold a text that reads its text.
fn wait_for_readings(app: &mut App, readings: &[(&str, &str)]) {
    for (view, reads) in readings {
        app.wait_for_within(&format!("{view} >> {}", text_reading(reads)), WAIT)
            .unwrap_or_else(|err| panic!("{view} never read {reads:?}: {err}"));
    }
}

/// Settings opened before the module host has started shows an agent with the name and badge Bruk
/// takes from its id, over its row, in it and at the top of its page, and asking whether to remove
/// it. Once the module names the agent, Settings and the next removal prompt use that name
/// without reopening Settings (BRUK-251).
#[test]
fn settings_shows_the_name_and_badge_a_module_gives_its_agent_once_it_names_it() {
    let fake = Fake::starting_as("acme-sentinel", "Sentinel");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    add_agents(&db_path, &[AgentProviderId::from_static("acme-sentinel")]);
    let mut app = start_with_db(db_path);
    // The fake holds the module host starting, which the steps would wait for, until it names the
    // agent.
    app.press_key_now("mod+,").unwrap();
    app.wait_for_within("id:prefs-tab-providers", WAIT).unwrap();
    app.press_now("id:prefs-tab-providers").unwrap();
    let (header, row_badge, page_badge, remove) = (
        "id:prefs-provider-group-acme-sentinel",
        "id:prefs-provider-row-acme-sentinel-badge",
        "id:prefs-acme-sentinel-detail-badge",
        "id:prefs-acme-sentinel-remove",
    );
    app.wait_for_within(remove, WAIT).unwrap();
    app.answer_dialogs_myself();
    app.press_now(remove).unwrap();
    wait_for_readings(
        &mut app,
        &[
            (header, "Acme-sentinel"),
            (row_badge, "Ac"),
            (page_badge, "Ac"),
        ],
    );
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Remove Acme-sentinel from Bruk?")
    );
    app.choose_alert("Cancel");

    fake.finish_starting();
    wait_for_readings(
        &mut app,
        &[(header, "Sentinel"), (row_badge, "Se"), (page_badge, "Se")],
    );
    assert_eq!(
        app.open_alert(remove).title.as_deref(),
        Some("Remove Sentinel from Bruk?")
    );
    app.choose_alert("Cancel");
}

/// While a test's fake holds Bruk's modules starting, the module host starting is parked, as the
/// fake waits outside the app, but what waits for it is busy: a wait for the app to be idle that
/// runs out names that work. Once the modules have started, the app comes to be idle (BRUK-254).
#[test]
fn a_wait_for_the_app_to_be_idle_that_runs_out_names_what_is_still_busy() {
    let fake = Fake::starting_as("acme-startup-probe", "Startup Probe");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    add_agents(
        &db_path,
        &[AgentProviderId::from_static("acme-startup-probe")],
    );
    let app = start_with_db(db_path);
    let still = app
        .work_in_flight()
        .wait_until_idle(Duration::from_millis(300))
        .unwrap_err();
    let waiting = "reading modules' agents once they start";
    assert!(still.busy.iter().any(|label| label == waiting), "{still}");
    assert!(
        !still
            .busy
            .iter()
            .any(|label| label == "Bruk's modules starting"),
        "{still}"
    );
    assert!(
        still.to_string().contains(&format!("\n- {waiting}")),
        "{still}"
    );

    fake.finish_starting();
    if let Err(still) = app.work_in_flight().wait_until_idle(WAIT) {
        panic!("{still}");
    }
}

/// A new chat's agent tiles drawn before the module host has started show an agent with the name
/// and badge Bruk takes from its id, and the module's once it names the agent (BRUK-251).
#[test]
fn new_chat_agent_tiles_show_the_name_and_badge_a_module_gives_its_agent_once_it_names_it() {
    let fake = Fake::starting_as("acme-scout", "Scout");
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("scout-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    add_agents(&db_path, &[AgentProviderId::from_static("acme-scout")]);
    let mut app = start_with_db(db_path);
    // The fake holds the module host starting, which the steps would wait for, until it names the
    // agent.
    app.act_now(|app| open_chats_for(app, "scout-repo", &repo_dir));
    let (tile, badge) = (
        "id:chat-new-provider-acme-scout",
        "id:chat-new-provider-acme-scout-badge",
    );
    wait_for_readings(&mut app, &[(tile, "Acme-scout"), (badge, "Ac")]);
    assert!(app.screen().matches("label:Acme-scout").unwrap());

    fake.finish_starting();
    wait_for_readings(&mut app, &[(tile, "Scout"), (badge, "Sc")]);
    // VoiceOver reads the tile by the same name.
    assert!(app.screen().matches("label:Scout").unwrap());
    assert!(!app.screen().matches("label:Acme-scout").unwrap());
}

/// Pauses all work halfway through a chat's reply to "Start here", with "And then this" waiting to
/// go after it, quits Bruk, and resumes it once `break_it` has seen to it that the reply can't carry
/// on. Returns once the chat says so, and that its agent never got the message that waited.
fn resume_a_paused_reply_that_fails(
    fake: &Fake,
    path: &Path,
    repo: &Path,
    break_it: impl FnOnce(&Fake, &Path),
) -> App {
    fake.script(|turn| {
        if turn.text != "Start here" {
            turn.reply("Answered");
            return done();
        }
        turn.reply("Halfway there");
        turn.hold();
        PromptOutcome::new(StopReason::Suspended)
    });
    init_repo(repo);
    {
        let mut app = start_with_claude(path.to_owned());
        open_chats_for(&mut app, "chat", repo);
        app.type_text("id:chat-composer-input", "Start here")
            .unwrap();
        app.press("id:chat-send-btn").unwrap();
        wait_until(&mut app, "the reply", || fake.state().turn_held);
        app.type_text("id:chat-composer-input", "And then this")
            .unwrap();
        app.press_key("enter").unwrap();
        app.press_key("mod+i").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Pausing…").unwrap();
        fake.state().release_turn = true;
        app.wait_for_within("Paused · progress saved. Safe to quit Bruk.", WAIT)
            .unwrap();
    }
    break_it(fake, repo);
    let mut app = start_with_db(path.to_owned());
    app.press_key("mod+i").unwrap();
    app.wait_for("Resume All Work").unwrap();
    app.press("id:inbox-pause-all").unwrap();
    wait_for_failed_chat(&mut app, path);
    open_saved_chat(&mut app, &only_chat_id(path), "Start here");
    app.wait_for_within(
        "Claude didn't get what you sent while it replied: “And then this”",
        WAIT,
    )
    .unwrap();
    app
}

/// Waits until the only chat saved at `path` has failed.
fn wait_for_failed_chat(app: &mut App, path: &Path) {
    wait_until(app, "the chat failing", || {
        factory_store::flush_chat_saves();
        ProjectDatabase::open(path)
            .unwrap()
            .list_chat_sessions()
            .unwrap()
            .iter()
            .any(|chat| chat.status == factory_core::ChatSessionStatus::Failed)
    });
}

/// Resumes a paused reply that `break_it` keeps from carrying on, then presses `again`, after a
/// restart if `restart`. The reply must carry on from where it was: the agent has its message already
/// and may have done half of what it asks, so it's never sent a second time.
fn check_paused_reply_tried_again(
    fake: &Fake,
    break_it: impl FnOnce(&Fake, &Path),
    again: &str,
    restart: bool,
) {
    let _modules = with_fake(fake);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let repo = temp.path().join("chat");
    let mut app = resume_a_paused_reply_that_fails(fake, &path, &repo, break_it);
    if restart {
        drop(app);
        app = start_with_db(path.clone());
        open_saved_chat(&mut app, &only_chat_id(&path), "Start here");
    }
    app.wait_for_within(again, WAIT).unwrap();
    app.press(again).unwrap();
    app.wait_for_within("Continued the saved turn", WAIT)
        .unwrap_or_else(|err| panic!("the agent was sent {:?}\n{err}", fake.prompt_texts()));
    assert_eq!(fake.prompt_texts(), ["Start here"]);
    {
        let state = fake.state();
        let paused = &state.sessions[0].id;
        assert!(state.continued.iter().all(|id| id == paused));
    }

    // That reply is over: the next message is one like any other.
    send_and_wait(&mut app, fake, "What next?", 2);
    assert_eq!(fake.prompt_texts(), ["Start here", "What next?"]);
}

#[test]
fn a_paused_reply_whose_session_didnt_open_carries_on_with_try_again() {
    for restart in [false, true] {
        check_paused_reply_tried_again(
            &Fake::ready(),
            |fake, _| fake.state().open_timeouts = 1,
            "id:chat-try-again",
            restart,
        );
    }
}

#[test]
fn a_paused_reply_a_server_stopped_carries_on_without_it() {
    check_paused_reply_tried_again(
        &Fake::ready(),
        |_, repo| {
            std::fs::create_dir_all(repo.join(".agents")).unwrap();
            std::fs::write(
                repo.join(".agents/mcp_config.json"),
                r#"{"mcpServers":{"broken":{"command":"nope"}}}"#,
            )
            .unwrap();
        },
        "id:chat-mcp-start-without",
        false,
    );
}

#[test]
fn a_paused_reply_whose_sign_in_was_refused_carries_on_with_try_again() {
    let fake = Fake::ready();
    fake.state().cloud_sign_in = true;
    check_paused_reply_tried_again(
        &fake,
        |fake, _| fake.state().passing_auth_errors = 1,
        "id:chat-locked-try-again",
        false,
    );
}

/// Sending something else gives up on a paused reply that couldn't carry on: trying that message
/// again sends it, rather than going back to the reply.
#[test]
fn a_new_message_takes_the_place_of_a_paused_reply_that_failed() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let repo = temp.path().join("chat");
    let mut app = resume_a_paused_reply_that_fails(&fake, &path, &repo, |fake, _| {
        fake.state().open_timeouts = 2;
    });
    app.wait_for_within("id:chat-try-again", WAIT).unwrap();
    app.type_text("id:chat-composer-input", "Do this instead")
        .unwrap();
    app.press("id:chat-send-btn").unwrap();
    wait_until(&mut app, "the second timeout", || {
        fake.state().open_timeouts == 0
    });
    wait_for_failed_chat(&mut app, &path);
    press_for(&mut app, "id:chat-try-again", "Answered");
    assert_eq!(fake.prompt_texts(), ["Start here", "Do this instead"]);
    assert!(fake.state().continued.is_empty());
}

#[test]
fn pausing_all_work_keeps_an_unsent_chat_followup_across_restart() {
    for suspend in [true, false] {
        check_chat_pause(suspend);
    }
}

fn check_chat_pause(suspend: bool) {
    let fake = Fake::ready();
    fake.script(move |turn| {
        if turn.text == "Start here" {
            turn.reply("Finishing this turn");
            turn.hold();
            if suspend {
                return PromptOutcome::new(StopReason::Suspended);
            }
        } else {
            turn.reply("Follow-up complete");
        }
        done()
    });
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let repo = temp.path().join("chat");
    init_repo(&repo);
    {
        let mut app = start_with_claude(path.clone());
        open_chats_for(&mut app, "chat", &repo);
        app.type_text("id:chat-composer-input", "Start here")
            .unwrap();
        app.press("id:chat-send-btn").unwrap();
        wait_until(&mut app, "the first turn", || fake.state().turn_held);
        app.type_text("id:chat-composer-input", "And then this")
            .unwrap();
        app.press_key("enter").unwrap();
        app.press_key("mod+i").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Pausing…").unwrap();
        assert!(!app.screen().shows("Resume All Work"));
        fake.state().release_turn = true;
        app.wait_for_within("Paused · progress saved. Safe to quit Bruk.", WAIT)
            .unwrap();
        assert_eq!(fake.prompt_texts(), ["Start here"]);
    }
    let mut app = start_with_db(path);
    app.press_key("mod+i").unwrap();
    app.wait_for("Resume All Work").unwrap();
    assert_eq!(fake.prompt_texts(), ["Start here"]);
    app.press("id:inbox-pause-all").unwrap();
    wait_until(&mut app, "the queued message", || {
        fake.state().prompts.len() == 2
    });
    if suspend {
        let state = fake.state();
        assert_eq!(state.sessions.len(), 3);
        assert_eq!(
            state.sessions[1].resumed.as_deref(),
            Some(state.sessions[0].id.as_str())
        );
    }
    assert_eq!(fake.prompt_texts(), ["Start here", "And then this"]);
}

#[test]
fn pausing_all_work_preserves_the_queue_owner_and_refills_once_after_restart() {
    use factory_core::RunExecutionState as State;
    let fake = Fake::ready();
    fake.script(|turn| {
        if turn.fake.state().prompts.len() == 1 {
            turn.hold();
        }
        default_turn(turn)
    });
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule {
            on_list: Some(Arc::new(|mut list| {
                list.issues
                    .push(Issue::new(9, "One more", "").with_author_trusted(true));
                Ok(list)
            })),
            ..FakeIssuesModule::new(false)
        }),
    ]);
    let (temp, db, project) = completion_project();
    let path = temp.path().join("factory.db");
    let mut settings = db.load_project_settings(project).unwrap().unwrap();
    settings.max_concurrent_runs = 1;
    db.save_project_settings(project, &settings).unwrap();
    let id;
    {
        let mut app = start_with_claude(path.clone());
        sync_intake(&mut app);
        wait_until(&mut app, "first issue running", || fake.state().turn_held);
        app.press_key("mod+i").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Pausing…").unwrap();
        fake.state().release_turn = true;
        id = wait_for_run_saved(&mut app, 1, State::Paused);
        app.wait_for_within("Paused · progress saved. Safe to quit Bruk.", WAIT)
            .unwrap();
    }
    let mut app = start_with_db(path);
    app.press_key("mod+i").unwrap();
    app.wait_for("Resume All Work").unwrap();
    let run = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let queue = db.load_project_work_queue(project).unwrap().unwrap();
    assert_eq!(
        queue
            .work_item(run.work_key.as_ref().unwrap())
            .unwrap()
            .run_number,
        Some(1)
    );
    assert_eq!(
        queue
            .items
            .iter()
            .filter(|i| i.stage == factory_github::WorkQueueStage::ReadyForAgents)
            .count(),
        1
    );
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    app.press("id:inbox-pause-all").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Succeeded), id);
    wait_for_run_saved(&mut app, 2, State::Succeeded);
    assert_eq!(fake.prompt_texts(), ["Review built", "Review built"]);
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 2);
    assert_eq!(
        db.load_project_settings(project).unwrap().unwrap().intakes,
        settings.intakes
    );
}

#[test]
fn direct_run_page_sends_a_live_question_round_once() {
    with_question(|app| {
        app.tab_to("id:rp-right-now-step");
        app.press_key("space").unwrap();
        app.press_key("x").unwrap();
        assert_eq!(
            app.screen().input_text("id:wf-run-answer-0").unwrap(),
            Some("x")
        );
        app.press("id:wf-run-suggestion-0-0").unwrap();
        app.press_key("mod+2").unwrap();
        app.press_key("mod+3").unwrap();
        assert_eq!(
            app.screen().input_text("id:wf-run-answer-0").unwrap(),
            Some("main")
        );
        app.press("id:wf-run-send-answers").unwrap();
    });
}

pub(super) fn with_question(answer: impl FnOnce(&mut App)) {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    add_agents(
        &temp.path().join("factory.db"),
        &[AgentProviderId::from_static("claude")],
    );
    init_repo(&temp.path().join("project"));
    let responses = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&responses);
    fake.script(move |turn| {
        if turn.text == "Make a plan" {
            let reply = turn.bruk().call(
                "ask_questions",
                json!({"questions":[{"question":"Which branch?", "options":["main","next"]}]}),
            );
            assert!(reply.contains("recorded"), "{reply}");
            turn.reply("Waiting for your answer.");
        } else {
            seen.lock().unwrap().push(turn.text.clone());
            turn.reply("Plan ready.");
        }
        done()
    });
    let mut app = crate::run_page::launch(
        &temp,
        r#"id: release
meta: {bruk: {name: Release}}
initial: plan
states:
  plan:
    invoke:
      id: planner
      src: bruk.agent
      input: {provider: claude, prompt: Make a plan, conversation: true}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    app.wait_for_within("id:wf-run-suggestion-0-0", WAIT)
        .unwrap();
    answer(&mut app);
    wait_for_run_saved(&mut app, 1, factory_workflows::RunExecutionState::Succeeded);
    let seen = responses.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("main"));
}

#[test]
fn direct_run_page_opens_setup_requests_even_with_the_inspector_hidden() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    add_agents(
        &temp.path().join("factory.db"),
        &[AgentProviderId::from_static("claude")],
    );
    let repo = temp.path().join("project");
    std::fs::create_dir_all(repo.join(".agents")).unwrap();
    std::fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"}}}"#,
    )
    .unwrap();
    init_repo(&repo);
    let mut app = crate::run_page::launch(
        &temp,
        r#"id: release
meta: {bruk: {name: Release}}
initial: review
states:
  review:
    invoke:
      id: check
      src: bruk.agent
      input: {provider: claude, agent: builtin/reviewer, prompt: Review changes, mcp: [broken]}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    app.wait_for_within("id:wf-mcp-start-without", WAIT)
        .unwrap();
    app.press_key("alt+mod+i").unwrap();
    app.wait_for("id:rp-heading >> text:Your help is needed with setup")
        .unwrap();
    app.press_key("mod+2").unwrap();
    app.press("id:rp-request >> nth=0").unwrap();
    app.wait_for("id:wf-inspector-panel >> id:wf-mcp-gate")
        .unwrap();
    app.press("id:wf-mcp-start-without").unwrap();
    wait_for_run_saved(&mut app, 1, factory_workflows::RunExecutionState::Succeeded);
    assert!(!app.screen().matches("id:wf-mcp-gate").unwrap());
}

#[test]
fn direct_run_page_reads_a_multi_file_edit_and_late_output_by_id() {
    use factory_module_api::agent::{EditOperation, FileDiff};
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    add_agents(
        &temp.path().join("factory.db"),
        &[AgentProviderId::from_static("claude")],
    );
    init_repo(&temp.path().join("project"));
    let (go, gate) = std::sync::mpsc::channel();
    let gate = Mutex::new(gate);
    fake.script(move |turn| {
        turn.emit(AgentEvent::ToolCallStarted(
            ToolCall::new("read", "plan.txt", ToolKind::Read)
                .with_status(ToolCallStatus::InProgress),
        ));
        turn.emit(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("read").with_output_text("earlier body"),
        ));
        turn.emit(AgentEvent::ToolCallStarted(
            ToolCall::new("edit", "both files", ToolKind::Edit)
                .with_status(ToolCallStatus::InProgress),
        ));
        factory_store::wait_outside(|| lock(&gate).recv_timeout(WAIT)).unwrap();
        let mut late = ToolCallUpdate::new("read")
            .with_output_text("replacement body")
            .with_status(ToolCallStatus::Completed);
        late.unsupported_output = true;
        turn.emit(AgentEvent::ToolCallUpdated(late));
        let mut update = ToolCallUpdate::new("edit").with_status(ToolCallStatus::Completed);
        let mut text = "a".repeat(1_100_000);
        text.push_str("\npatch middle\n");
        text.push_str(&"z".repeat(1_100_000));
        text.push_str("\npatch end\n");
        update.diffs = vec![
            FileDiff::new("first.txt", "title\n").with_old_text("heading\n"),
            FileDiff::new("image.png", "").with_binary(true),
            FileDiff::unavailable("not-supplied"),
            FileDiff::new("large.txt", text).with_operation(EditOperation::Create),
        ];
        turn.emit(AgentEvent::ToolCallUpdated(update));
        turn.reply("Ready.");
        done()
    });
    let mut app = crate::run_page::launch(
        &temp,
        r#"id: release
meta: {bruk: {name: Release}}
initial: edit
states:
  edit:
    invoke:
      id: writer
      src: bruk.agent
      input: {provider: claude, prompt: Update the plan}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    app.wait_for_within("id:rp-current-call", WAIT).unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for_within("id:rp-log-entry >> text:both files", WAIT)
        .unwrap();
    let read = "id:rp-log-entry >> nth=0";
    app.press(read).unwrap();
    let before = app.screen().id(read).unwrap();
    go.send(()).unwrap();
    wait_for_run_saved(&mut app, 1, factory_workflows::RunExecutionState::Succeeded);
    assert_eq!(app.screen().id(read).unwrap(), before);
    app.wait_for("id:rp-output >> text:replacement body")
        .unwrap();
    app.press("id:rp-copy-output").unwrap();
    app.wait_for("Copied partial output.").unwrap();
    assert_eq!(app.screen().clipboard(), Some("replacement body"));
    app.press(read).unwrap();
    app.press("id:rp-log-entry >> nth=1").unwrap();
    app.wait_for("id:rp-output >> text:Reported edits").unwrap();
    app.tab_to("id:rp-output");
    app.press_key("end").unwrap();
    app.wait_until("end of patch", WAIT, |s| {
        s.texts().iter().any(|t| t.contains("+patch end"))
    })
    .unwrap();
    app.press("id:rp-copy-output").unwrap();
    app.wait_for_within("Copied.", WAIT).unwrap();
    let text = app.screen().clipboard().unwrap();
    for marker in [
        "--- a/first.txt",
        "Binary file",
        "not-supplied",
        "+++ b/large.txt",
        "+patch middle",
        "+patch end",
    ] {
        assert!(text.contains(marker), "missing {marker}");
    }
}

pub(super) fn with_child_result(test: impl FnOnce(&mut App, &dyn Fn())) {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("project");
    add_agents(
        &temp.path().join("factory.db"),
        &[AgentProviderId::from_static("claude")],
    );
    init_repo(&repo);
    write_lead_agents(&repo);
    write_delegate_workflow(&repo);
    let workflow = std::fs::read_to_string(repo.join(".agents/bruk/workflows/delegate.yaml"))
        .unwrap()
        .replace("id: delegate", "id: release")
        .replace("name: Delegate", "name: Release");
    fake.script(|turn| {
        if turn.text == "Inspect changes." {
            turn.emit(AgentEvent::ToolCallStarted(
                ToolCall::new("scan", "Child results", ToolKind::Read)
                    .with_status(ToolCallStatus::InProgress),
            ));
            turn.hold();
            let result = format!(
                "first\n{}\nmiddle\n{}\nlast\n",
                "a".repeat(1_100_000),
                "b".repeat(1_100_000)
            );
            turn.emit(AgentEvent::ToolCallUpdated(
                ToolCallUpdate::new("scan")
                    .with_output_text(result)
                    .with_status(ToolCallStatus::Completed),
            ));
            turn.reply("Checked the changes.");
        } else {
            let mut bruk = turn.bruk();
            let id = bruk.delegate("Inspect changes.");
            turn.fake.wait_until(WAIT, None, |s| s.turn_held);
            for i in 0..100 {
                turn.emit(AgentEvent::ToolCallStarted(
                    ToolCall::new(format!("file-{i}"), format!("File {i}"), ToolKind::Read)
                        .with_status(ToolCallStatus::Completed),
                ));
            }
            bruk.wait(&[&id]);
            turn.reply("All checked.");
        }
        done()
    });
    let mut app = crate::run_page::launch(&temp, &workflow);
    test(&mut app, &|| fake.state().release_turn = true);
}

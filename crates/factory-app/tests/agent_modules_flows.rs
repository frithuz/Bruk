//! Headless Native Shell UI tests for everything behind the `agent_modules` build flag.
//!
//! Build flags are process-wide, so every test in this binary turns the flag on first and tests
//! that need it off live in the other test binaries. The module host is process-wide too, so the
//! tests here run one at a time, each with a fake Claude module in place of the real one (which
//! would reach the ACP Registry).

mod common;

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use factory_config::AgentModuleCheck;
use factory_flags::Flag;
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest, ProgressReport, ProgressSink,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthEvent, AuthEventSink, AuthMethod, AuthMethodKind,
        AuthStatus, DownloadPreview, InstallRequest, InstallStatus, PermissionDecision,
        PermissionOption, PermissionOptionKind, PermissionRequest, PromptContent, PromptOutcome,
        PromptRequest, SessionStartRequest, SignInRequest, StopReason, ToolKind,
    },
    services::SettingsScope,
    settings::{
        Field, FieldCondition, FieldKind, InfoRow, Notice, NoticeTone, SelectChoice, SettingAction,
        SettingActionOutcome, SettingsMap, SettingsSchema, SettingsSection,
    },
};
use factory_storage::ProjectDatabase;
use nsh_testing::Headless;
use serde_json::{Value, json};
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

const SWITCH: &str = "role:button[Use the new agent module]";
const CHECK: &str = "id:prefs-claude-module-check";
const LOGIN_URL: &str = "https://fake.example.com/login";
const DEVICE_URL: &str = "https://fake.example.com/device";
const WAIT: Duration = Duration::from_secs(10);

/// One test at a time: the module host and the modules it loads are the process's.
static SERIAL: Mutex<()> = Mutex::new(());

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
    finish_install: bool,
    finish_sign_in: bool,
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
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

impl Fake {
    fn installed(version: &str) -> Self {
        let fake = Self::default();
        fake.state().installed = Some(version.to_owned());
        fake
    }

    fn state(&self) -> MutexGuard<'_, FakeState> {
        lock(&self.0)
    }

    /// What the host saved for the module's page.
    fn saved(&self) -> SettingsMap {
        let ctx = self.state().ctx.clone().expect("the module has started");
        ctx.settings().load(SettingsScope::Global).unwrap()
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
        ModuleManifest::new(ModuleId::from_static("test.claude"), "Fake Claude", "1.0.0")
            .with_capability(Capability::Storage)
            .with_capability(Capability::Settings)
            .with_agent_provider(AgentProviderId::from_static("claude"))
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.0.state().ctx = Some(ctx.clone());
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
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.0.state().finish_sign_in {
            if cancel.is_cancelled() || Instant::now() > deadline {
                return Err(ModuleError::Cancelled);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn signed_in_as(&self, account: &str) -> AuthStatus {
        self.0.state().account = Some(account.to_owned());
        self.auth()
    }

    fn auth(&self) -> AuthStatus {
        let state = self.0.state();
        match &state.account {
            Some(account) => AuthStatus::SignedIn {
                method_id: None,
                account_label: Some(account.clone()),
                plan: Some("Max".to_owned()),
                shared_machine_wide: false,
                linked_login: state.linked_login,
            },
            None => AuthStatus::signed_out(methods()),
        }
    }
}

impl AgentProvider for FakeAgent {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("claude"), "Claude", "Cl")
            .with_description("A fake Claude for UI tests.")
            .with_capabilities(
                AgentCapabilities::new()
                    .with_sign_out(true)
                    .with_version_pinning(true)
                    .with_rollback(true)
                    .with_mcp_stdio(true),
            )
            .with_caveat(Notice::new(
                "private-login",
                NoticeTone::Info,
                "Signs in apart from Claude Code",
                "Your Claude Code login doesn't carry over.",
            ))
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let detected = format!("v22.{}.0", self.0.state().redetected);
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
                                        .with_description("$5 / $25 per Mtok"),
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

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let status =
            AgentStatus::new(self.0.install_status(), self.auth()).with_warning(Notice::new(
                "quota",
                NoticeTone::Warning,
                "A warning from the module",
                "Shown at the top of the page.",
            ));
        let hold = {
            let mut state = self.0.state();
            state.status_calls += 1;
            std::mem::take(&mut state.hold_next_status)
        };
        if hold {
            self.0.state().holding = true;
            let deadline = Instant::now() + Duration::from_secs(30);
            while !self.0.state().release_status && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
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
        progress.report(ProgressReport::bytes(
            "Downloading claude-agent-acp",
            50 * 1024 * 1024,
            Some(100 * 1024 * 1024),
        ));
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.0.state().finish_install {
            if cancel.is_cancelled() || Instant::now() > deadline {
                return Err(ModuleError::Cancelled);
            }
            thread::sleep(Duration::from_millis(20));
        }
        {
            let mut state = self.0.state();
            state.finish_install = false;
            let target = state
                .available_update
                .take()
                .unwrap_or_else(|| "1.2.0".to_owned());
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
        _ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        match request.method_id.as_str() {
            "browser" => {
                events.emit(AuthEvent::open_url(LOGIN_URL));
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
                Some(key) if key.expose() == "sk-test-123" => Ok(self.signed_in_as("API key user")),
                _ => Err(ModuleError::invalid_input("that key didn't work")),
            },
            other => Err(ModuleError::unsupported(format!("signing in with {other}"))),
        }
    }

    fn sign_out(&self, _ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        self.0.state().account = None;
        Ok(self.auth())
    }

    /// A session that answers every prompt with one reply, unless it's given the MCP server
    /// `broken`, which keeps it from starting, as Antigravity does.
    fn open_session(
        &self,
        _ctx: &ModuleContext,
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
        self.0.state().session_servers.push(servers);
        if broken {
            return Err(AgentError::McpServerFailed {
                server_name: "broken".to_owned(),
                message: "MCP load failed for broken".to_owned(),
                blocks_session: true,
            });
        }
        Ok(Arc::new(FakeChatSession { callbacks }))
    }
}

struct FakeChatSession {
    callbacks: Arc<dyn AgentSessionCallbacks>,
}

impl AgentSession for FakeChatSession {
    fn session_id(&self) -> &str {
        "fake-chat"
    }

    /// Replies with one message; told to fetch, its sandbox first asks to reach
    /// `api.example.com`, and the reply says how Bruk answered.
    fn prompt(
        &self,
        request: PromptRequest,
        _cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        let fetch = request
            .content
            .iter()
            .any(|part| matches!(part, PromptContent::Text { text } if text.contains("fetch")));
        let reply = if fetch {
            let decision = self.callbacks.request_permission(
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
        self.callbacks.on_event(AgentEvent::message(reply));
        self.callbacks.on_event(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    }

    fn cancel(&self) -> Result<(), AgentError> {
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        Ok(())
    }
}

// ---- Helpers -------------------------------------------------------------------------------

/// Turns the flag on and puts `fake` in place of Bruk's modules, for one test at a time.
fn with_fake(fake: &Fake) -> MutexGuard<'static, ()> {
    let serial = lock(&SERIAL);
    factory_flags::testing::enable(Flag::AgentModules);
    factory_store::replace_builtin_modules(vec![Arc::new(FakeModule(fake.clone()))]);
    serial
}

/// Presses the switch once launch probes have settled, pressing again only if the press was
/// dropped (see `select_provider`), and waits for `feedback`.
fn flip_switch(app: &mut Headless, feedback: &str) {
    app.wait_for("id:prefs-claude-agent-module").unwrap();
    app.idle(Duration::from_millis(750)).unwrap();
    for _ in 0..5 {
        app.press(SWITCH).unwrap();
        if app
            .wait_for_within(feedback, Duration::from_secs(1))
            .is_ok()
        {
            return;
        }
    }
    app.wait_for(feedback).unwrap();
}

/// Opens Claude's page with its module switch on.
fn open_module_page(db_path: std::path::PathBuf) -> Headless {
    let mut app = start_with_db(db_path);
    app.press_key("mod+,").unwrap();
    flip_switch(&mut app, "Claude will run through its agent module.");
    app.wait_for_within("id:prefs-claude-module-install", WAIT)
        .unwrap();
    app
}

/// Presses `selector` until `then` shows: a redraw landing mid-press drops the press.
fn press_until(app: &mut Headless, selector: &str, then: &str) {
    for _ in 0..5 {
        app.wait_for_within(selector, WAIT).unwrap();
        app.press(selector).unwrap();
        if app.wait_for_within(then, Duration::from_secs(1)).is_ok() {
            return;
        }
    }
    app.wait_for_within(then, WAIT).unwrap();
}

/// Waits until `done` holds, letting the app run meanwhile.
fn wait_until(app: &mut Headless, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what} never happened");
        app.idle(Duration::from_millis(50)).unwrap();
    }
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

fn ready_as(account: &str) -> AgentModuleCheck {
    AgentModuleCheck::Ready {
        version: "1.2.0".to_owned(),
        account: Some(account.to_owned()),
        plan: Some("Max".to_owned()),
    }
}

fn wait_for_saved(app: &mut Headless, fake: &Fake, field: &str, expected: Value) {
    let deadline = Instant::now() + WAIT;
    loop {
        if fake.saved().get(field) == Some(&expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{field} was never saved as {expected}: {:?}",
            fake.saved()
        );
        app.idle(Duration::from_millis(50)).unwrap();
    }
}

// ---- Tests ---------------------------------------------------------------------------------

#[test]
fn each_agent_has_a_use_the_new_agent_module_switch_that_persists() {
    let fake = Fake::installed("1.2.0");
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    {
        let mut app = start_with_db(db_path.clone());
        app.press_key("mod+,").unwrap();
        flip_switch(&mut app, "Claude will run through its agent module.");
    }

    // The switch is saved: after a restart, pressing it turns it off again.
    let mut app = start_with_db(db_path);
    app.press_key("mod+,").unwrap();
    flip_switch(&mut app, "Claude will run through the Claude CLI.");
    // Back on the CLI, the CLI's own page returns.
    app.wait_for_within("CLI Account", WAIT).unwrap();
}

#[test]
fn a_module_backed_agent_gets_its_page_from_its_module() {
    let fake = Fake::installed("1.2.0");
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));

    // What the module reports, drawn by Bruk, in place of the CLI's page.
    app.wait_for_within("A fake Claude for UI tests.", WAIT)
        .unwrap();
    app.wait_for_within("Not signed in", WAIT).unwrap();
    for shown in [
        "1.2.0",
        "A warning from the module",
        "Defaults",
        "Used unless a step or chat chooses otherwise.",
        "Opus",
        "Fast mode",
        "Node.js",
        "v22.0.0",
        "/tmp stays writable",
        "Good to know",
        "Signs in apart from Claude Code",
    ] {
        assert!(app.shows(shown), "the page doesn't show {shown:?}");
    }
    assert!(!app.shows("CLI Account"), "the CLI's page is gone");
    assert!(!app.shows("Gateway URL"), "hidden until the gateway is on");

    // A choice, grouped and with what each option costs.
    press_until(
        &mut app,
        "id:prefs-claude-setting-model",
        "id:prefs-claude-setting-model-option-haiku",
    );
    assert!(app.shows("Older models"));
    assert!(app.shows("$5 / $25 per Mtok"));
    app.press("id:prefs-claude-setting-model-option-haiku")
        .unwrap();
    wait_for_saved(&mut app, &fake, "model", json!("haiku"));
    app.wait_for_gone("id:prefs-claude-setting-model-option-opus", WAIT)
        .unwrap();

    // A model the list doesn't have can be typed in.
    press_until(
        &mut app,
        "id:prefs-claude-setting-model",
        "id:prefs-claude-setting-model-custom",
    );
    app.type_text("id:prefs-claude-setting-model-custom", "claude-test-9")
        .unwrap();
    app.press("id:prefs-claude-setting-model-custom-use")
        .unwrap();
    wait_for_saved(&mut app, &fake, "model", json!("claude-test-9"));

    // Switches save at once, and fields shown only when another is set appear.
    press_until(
        &mut app,
        "role:button[Use a gateway]",
        "id:prefs-claude-setting-gateway",
    );
    wait_for_saved(&mut app, &fake, "advanced", json!(true));
    app.press("role:button[Fast mode]").unwrap();
    wait_for_saved(&mut app, &fake, "fast", json!(true));

    // Typed values are checked against the field before they're saved.
    app.clear("id:prefs-claude-setting-mcp_timeout_ms").unwrap();
    app.type_text("id:prefs-claude-setting-mcp_timeout_ms", "50")
        .unwrap();
    app.press("id:prefs-claude-setting-mcp_timeout_ms-save")
        .unwrap();
    app.wait_for_within("Start timeout (ms) has to be at least 1000", WAIT)
        .unwrap();
    assert_eq!(fake.saved().get("mcp_timeout_ms"), None);
    app.clear("id:prefs-claude-setting-mcp_timeout_ms").unwrap();
    app.type_text("id:prefs-claude-setting-mcp_timeout_ms", "8000")
        .unwrap();
    app.submit("id:prefs-claude-setting-mcp_timeout_ms")
        .unwrap();
    wait_for_saved(&mut app, &fake, "mcp_timeout_ms", json!(8000));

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

#[test]
fn signing_in_through_a_module_shows_the_page_the_code_and_cancel() {
    let fake = Fake::installed("1.2.0");
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("Not signed in", WAIT).unwrap();

    // A browser login the agent didn't open itself: Bruk opens it once and shows it.
    press_until(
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
    press_until(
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
    // Let the status read after signing in land before pressing anything.
    app.idle(Duration::from_millis(500)).unwrap();

    // Signing out says what it does to a linked login, and asks first.
    assert!(
        app.shows("Bruk uses your own Claude login, linked into its folder rather than copied.")
    );
    press_until(
        &mut app,
        "id:prefs-claude-module-sign-out",
        "id:prefs-claude-module-sign-out-confirm",
    );
    assert!(app.shows(
        "Signing out only unlinks your Claude login from Bruk. You stay signed in to Claude itself."
    ));
    app.press("id:prefs-claude-module-sign-out-confirm")
        .unwrap();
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
fn installing_through_a_module_asks_first_and_shows_progress() {
    let fake = Fake::default();
    let _serial = with_fake(&fake);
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

    // Installing shows its progress, and can be cancelled.
    press_until(
        &mut app,
        "id:prefs-claude-module-install-button",
        "id:prefs-claude-module-install-progress",
    );
    app.wait_for_within("50 MB of 100 MB (50%)", WAIT).unwrap();
    app.press("id:prefs-claude-module-install-cancel").unwrap();
    app.wait_for_within("Stopped installing Claude.", WAIT)
        .unwrap();
    assert!(fake.state().installed.is_none());

    press_until(
        &mut app,
        "id:prefs-claude-module-install-button",
        "id:prefs-claude-module-install-progress",
    );
    fake.state().finish_install = true;
    app.wait_for_within("Claude 1.2.0 is installed.", WAIT)
        .unwrap();
    // An install reads the status again afterwards; let it land before pressing anything.
    app.idle(Duration::from_millis(500)).unwrap();

    // Updates: checked, offered, kept back while pinned, and rolled back.
    press_until(
        &mut app,
        "id:prefs-claude-module-check-updates",
        "Claude 1.3.0 is available.",
    );
    app.wait_for_within("id:prefs-claude-module-update", WAIT)
        .unwrap();
    app.idle(Duration::from_millis(500)).unwrap();
    press_until(
        &mut app,
        "id:prefs-claude-module-pin",
        "1.2.0 (kept at this version)",
    );
    assert!(!app.shows("Update to 1.3.0"));
    press_until(
        &mut app,
        "id:prefs-claude-module-unpin",
        "id:prefs-claude-module-update",
    );
    press_until(
        &mut app,
        "id:prefs-claude-module-update",
        "id:prefs-claude-module-install-progress",
    );
    fake.state().finish_install = true;
    app.wait_for_within("Claude 1.3.0 is installed.", WAIT)
        .unwrap();
    app.idle(Duration::from_millis(500)).unwrap();

    press_until(
        &mut app,
        "id:prefs-claude-module-rollback",
        "id:prefs-claude-module-rollback-confirm",
    );
    assert!(app.shows("Go back to Claude 1.2.0? Bruk keeps Claude there until you let it update."));
    app.press("id:prefs-claude-module-rollback-confirm")
        .unwrap();
    app.wait_for_within("1.2.0 (kept at this version)", WAIT)
        .unwrap();
}

#[test]
fn checking_again_says_what_the_module_found_and_saves_it() {
    let fake = Fake::installed("1.2.0");
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let mut app = open_module_page(db_path.clone());
    app.wait_for_within("Not signed in", WAIT).unwrap();
    app.idle(Duration::from_millis(500)).unwrap();

    press_until(
        &mut app,
        CHECK,
        "Found Claude 1.2.0, but it isn\u{2019}t signed in.",
    );

    // Signed in outside Bruk: checking again finds it, the agent's row says so, and it's saved.
    fake.state().account = Some("me@example.com".to_owned());
    press_until(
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
    app.press("role:button[Fast mode]").unwrap();
    wait_for_saved(&mut app, &fake, "fast", json!(true));
    wait_until(&mut app, "checking after the setting changed", || {
        fake.state().status_calls > before
    });
}

#[test]
fn an_older_status_answer_doesnt_replace_a_newer_one() {
    let fake = Fake::installed("1.2.0");
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = open_module_page(temp.path().join("factory.db"));
    app.wait_for_within("Not signed in", WAIT).unwrap();
    app.idle(Duration::from_millis(500)).unwrap();

    // A check that finds the agent signed out answers slowly...
    fake.state().hold_next_status = true;
    press_until(&mut app, CHECK, "Checking\u{2026}");
    wait_until(&mut app, "the slow check starting", || fake.state().holding);

    // ...and is overtaken by one that finds it signed in.
    fake.state().account = Some("me@example.com".to_owned());
    press_until(
        &mut app,
        CHECK,
        "Verified Claude 1.2.0, signed in as me@example.com.",
    );
    app.wait_for_within("Ready", WAIT).unwrap();

    // The slow answer lands last and is dropped.
    fake.state().release_status = true;
    wait_until(&mut app, "the slow check answering", || {
        !fake.state().holding
    });
    app.idle(Duration::from_millis(500)).unwrap();
    assert!(app.shows("Ready"));
    assert!(app.shows("Verified Claude 1.2.0, signed in as me@example.com."));
    assert!(!app.shows("Found Claude 1.2.0, but it isn\u{2019}t signed in."));
}

#[cfg(unix)]
#[test]
fn an_agent_on_its_module_is_checked_through_it_at_launch_instead_of_its_cli() {
    let fake = Fake::installed("1.2.0");
    fake.state().account = Some("me@example.com".to_owned());
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let bin_dir = temp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    // A Claude CLI that notes each time it runs.
    let runs = temp.path().join("claude-runs");
    write_fake_claude(
        &bin_dir,
        "claude",
        &format!(
            r#"#!/bin/sh
echo run >> '{}'
echo '{{"loggedIn":false,"authMethod":"none","configDirectory":"/tmp/.claude"}}'
exit 1
"#,
            runs.display()
        ),
    );
    let path_env = bin_dir.as_os_str().to_os_string();

    // The switch is off at the first launch, so the CLI is probed then.
    {
        let mut app = start_with_db_and_claude_path(db_path.clone(), path_env.clone());
        wait_until(&mut app, "probing the CLI at launch", || runs.exists());
        app.press_key("mod+,").unwrap();
        flip_switch(&mut app, "Claude will run through its agent module.");
        app.wait_for_within("Ready", WAIT).unwrap();
        wait_until(&mut app, "saving the check", || {
            saved_check(&db_path) == Some(ready_as("me@example.com"))
        });
    }
    std::fs::remove_file(&runs).unwrap();

    // Signed in as someone else since: the next launch asks the module, not the CLI.
    fake.state().account = Some("other@example.com".to_owned());
    let mut app = start_with_db_and_claude_path(db_path.clone(), path_env);
    wait_until(&mut app, "checking the module at launch", || {
        saved_check(&db_path) == Some(ready_as("other@example.com"))
    });
    assert!(!runs.exists(), "the CLI was probed at launch");
    app.press_key("mod+,").unwrap();
    app.wait_for_within("other@example.com · Max", WAIT)
        .unwrap();
    assert!(!runs.exists(), "the CLI was probed for its page");

    // Back on the CLI, the CLI is probed again.
    flip_switch(&mut app, "Claude will run through the Claude CLI.");
    wait_until(&mut app, "probing the CLI again", || runs.exists());
}

#[test]
fn a_chat_starts_without_a_server_that_keeps_its_session_from_starting() {
    let fake = Fake::installed("1.2.0");
    fake.state().account = Some("me@example.com".to_owned());
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("mcp-module-chat");
    std::fs::create_dir_all(repo_dir.join(".agents")).unwrap();
    std::fs::write(
        repo_dir.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();

    let mut app = start_with_db(db_path);
    app.press_key("mod+,").unwrap();
    flip_switch(&mut app, "Claude will run through its agent module.");
    app.press_key("mod+w").unwrap();

    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "mcp-module-chat")
        .unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'mcp-module-chat'")
        .unwrap();

    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("Chat with an agent in mcp-module-chat")
        .unwrap();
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
    press_until(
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
}

#[test]
fn a_chat_asks_before_reaching_a_host_the_project_doesnt_trust() {
    let fake = Fake::installed("1.2.0");
    fake.state().account = Some("me@example.com".to_owned());
    let _serial = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("network-chat");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let mut app = start_with_db(db_path);
    app.press_key("mod+,").unwrap();
    flip_switch(&mut app, "Claude will run through its agent module.");
    app.press_key("mod+w").unwrap();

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
    press_until(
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
    press_until(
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
    assert!(app.screen().shows("Allow Claude to reach api.example.com?"));
    assert!(app.screen().shows("api.example.com"));
    assert!(app.screen().shows("Claude is waiting for your answer…"));
    assert!(!app.screen().matches("id:chat-permission-warning").unwrap());
    assert!(!app.screen().shows("Always"));
    press_until(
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

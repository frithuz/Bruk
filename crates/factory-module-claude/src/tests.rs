//! The module against the fake ACP agent, made to behave like `claude-agent-acp`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use factory_acp::{
    install::InstalledVersion,
    sandbox::claude as sandbox,
    sign_in::claude::{
        API_KEY_LOGIN, BEDROCK_LOGIN, CONSOLE_LOGIN, INTERACTIVE_LOGIN, SUBSCRIPTION_LOGIN,
        VERTEX_LOGIN,
    },
    testing::{FakeAcpAgent, FakeTurnEnd, TerminalLogin},
};
use factory_module_api::{
    CancelToken, Capability, HostInfo, Module, ModuleContext, ModuleError,
    agent::{
        AgentError, AgentEvent, AgentProvider, AgentSession, AuthEvent, AuthStatus,
        McpServerConfig, McpServerState, McpServerTransport, PromptRequest, SandboxMode,
        SessionStartRequest, SignInRequest, ToolKind, ToolPolicy, UsageReport, UsageScope,
    },
    services::{ProcessEnvMode, ProcessSpec, SessionEnvToken, SettingsScope},
    settings::{FieldKind, SelectChoice, SettingsSchema},
    testing::{RecordingAuthEvents, RecordingSessionCallbacks, TestHost},
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{ClaudeAgent, ClaudeModule, MODULE_ID, NETWORK_HOSTS, PROVIDER_ID, home, login};

const WAIT: Duration = Duration::from_secs(10);
const ADAPTER: &str = "claude-agent-acp";
const VERSION: &str = "0.113.0";
const CLAUDE_URL: &str = "https://claude.ai/oauth/authorize?code=true&state=x";
/// What the adapter names as the login command: itself.
const LOGIN_PROGRAM: &str = "/opt/claude/claude-agent-acp";

/// The options `claude-agent-acp` offers on a new session, to a client that takes boolean options
/// (`fast` and `ultracode` are `on`/`off` selects otherwise).
fn claude_options() -> Value {
    let select = |id: &str, category: &str, current: &str, values: &[&str]| {
        json!({
            "id": id, "name": id, "type": "select", "category": category, "currentValue": current,
            "options": values.iter().map(|value| json!({ "value": value, "name": value })).collect::<Vec<_>>(),
        })
    };
    json!([
        select("mode", "mode", "default", &["default", "acceptEdits", "plan"]),
        select("model", "model", "default", &["default", "opus", "fable", "sonnet", "haiku"]),
        select("effort", "thought_level", "default", &["default", "low", "medium", "high", "xhigh", "max"]),
        { "id": "fast", "name": "Fast", "type": "boolean", "currentValue": false },
        { "id": "ultracode", "name": "Ultracode", "type": "boolean", "currentValue": false },
    ])
}

/// The methods it lists once the client advertises terminal auth.
fn claude_methods() -> Value {
    let terminal = |args: &[&str]| json!({ "terminal-auth": { "command": LOGIN_PROGRAM, "args": args, "label": "Claude login" } });
    json!([
        { "id": SUBSCRIPTION_LOGIN, "name": "Claude subscription",
          "_meta": terminal(&["--cli", "auth", "login", "--claudeai"]) },
        { "id": CONSOLE_LOGIN, "name": "Anthropic Console",
          "_meta": terminal(&["--cli", "auth", "login", "--console"]) },
        // What the subscription login becomes over SSH: interactive, so not offered.
        { "id": INTERACTIVE_LOGIN, "name": "Log in", "_meta": terminal(&["/login"]) },
    ])
}

struct Fixture {
    _dir: TempDir,
    workspace: TempDir,
    host: TestHost,
    agent: ClaudeAgent,
    fake: FakeAcpAgent,
}

impl Fixture {
    fn new() -> Self {
        Self::on("macos", FakeAcpAgent::new())
    }

    fn on(os: &str, fake: FakeAcpAgent) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = TestHost::for_module(&ClaudeModule::new(), dir.path()).with_host_info(
            HostInfo::new("0.0.0-test")
                .with_provider_logins(factory_module_api::ProviderLogins::Shared)
                .with_os(os),
        );
        let fake = fake
            .with_capabilities(json!({ "auth": { "logout": {}, "status": {} } }))
            .with_config_options(claude_options())
            .offering_booleans_only_when_declared()
            .pushing_status_on_initialize();
        Self {
            _dir: dir,
            workspace: tempfile::tempdir().unwrap(),
            host,
            agent: ClaudeAgent::new(),
            fake,
        }
    }

    /// The host's services (capabilities checked), with the fake agent as the process service.
    fn ctx(&self) -> ModuleContext {
        let base = self.host.context();
        ModuleContext::new(
            base.module_id().clone(),
            base.host().clone(),
            self.fake.services(base.services().clone()),
        )
    }

    /// Puts `version` in the version store, as installing it from the registry would.
    fn install(&self, version: &str) -> PathBuf {
        let ctx = self.ctx();
        let store = self.agent.installer().store();
        let staged = store.stage(&ctx, version).unwrap();
        fs::write(staged.path().join(ADAPTER), "#!/bin/sh\n").unwrap();
        fs::write(staged.path().join("claude"), "#!/bin/sh\n").unwrap();
        let state = store
            .commit(&ctx, staged, InstalledVersion::new(version, ADAPTER))
            .unwrap();
        assert_eq!(state.current.as_deref(), Some(version));
        store.version_dir(&ctx, version).unwrap().join(ADAPTER)
    }

    fn data_dir(&self) -> PathBuf {
        self.ctx().storage().data_dir().unwrap()
    }

    fn config_dir(&self) -> PathBuf {
        self.data_dir().join(home::CONFIG_DIR)
    }

    fn request(&self, mode: SandboxMode) -> SessionStartRequest {
        SessionStartRequest::new(
            self.workspace.path(),
            mode,
            SessionEnvToken::new("run-1/step-1"),
        )
    }

    fn open(
        &self,
        request: SessionStartRequest,
        callbacks: &Arc<RecordingSessionCallbacks>,
    ) -> Arc<dyn AgentSession> {
        self.agent
            .open_session(&self.ctx(), request, callbacks.clone(), &CancelToken::new())
            .expect("the session opens")
    }

    /// The spec of the `n`th process started, of those that ran the adapter.
    fn adapter_spec(&self, n: usize) -> ProcessSpec {
        self.fake
            .spawned()
            .into_iter()
            .filter(|spec| spec.program.ends_with(ADAPTER) && spec.args.is_empty())
            .nth(n)
            .expect("the adapter was started")
    }
}

fn values(choices: &[SelectChoice]) -> Vec<String> {
    choices.iter().map(|choice| choice.value.clone()).collect()
}

/// The choices of the page's field `id`.
fn field_values(schema: &SettingsSchema, id: &str) -> Vec<String> {
    match &schema.field(id).unwrap().kind {
        FieldKind::Choice { options, .. } => values(options),
        other => panic!("{id} is {other:?}"),
    }
}

/// Once Claude is signed in, its check reads the models and effort levels a session offers and
/// keeps them for its status and settings page; until then the fixed lists stand in. A session
/// whose effort option has no `default` leaves the page's effort without one (BRUK-138).
#[test]
fn the_check_offers_the_models_and_efforts_a_session_offers() {
    let select = |id: &str, category: &str, values: &[&str]| {
        json!({
            "id": id, "name": id, "type": "select", "category": category, "currentValue": values[0],
            "options": values.iter().map(|value| json!({ "value": value, "name": value })).collect::<Vec<_>>(),
        })
    };
    let f = Fixture::new();
    let _ = f.fake.clone().with_config_options(json!([
        select("mode", "mode", &["default", "acceptEdits", "plan"]),
        select("model", "model", &["opus", "opus[1m]", "sonnet"]),
        select("effort", "thought_level", &["low", "medium", "high", "max"]),
    ]));
    f.install(VERSION);
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(!status.auth.is_signed_in(), "{:?}", status.auth);
    assert!(f.fake.received("session/new").is_empty());
    assert_eq!(
        values(&status.available_models),
        ["default", "opus", "fable", "sonnet", "haiku"]
    );
    let schema = f.agent.settings_schema(&f.ctx()).unwrap();
    assert_eq!(
        schema.field("effort").unwrap().default,
        Some(json!("default"))
    );

    f.fake.set_signed_in(true);
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(status.auth.is_signed_in(), "{:?}", status.auth);
    assert_eq!(f.fake.received("session/new").len(), 1);
    assert_eq!(
        values(&status.available_models),
        ["opus", "opus[1m]", "sonnet"]
    );
    assert_eq!(
        values(&status.available_efforts),
        ["low", "medium", "high", "max"]
    );
    let schema = f.agent.settings_schema(&f.ctx()).unwrap();
    schema.validate().unwrap();
    assert_eq!(
        field_values(&schema, "model"),
        ["opus", "opus[1m]", "sonnet"]
    );
    assert_eq!(
        field_values(&schema, "effort"),
        ["low", "medium", "high", "max"]
    );
    assert_eq!(schema.field("effort").unwrap().default, None);
    assert_eq!(schema.field("model").unwrap().default, None);
}

fn turn_usage(callbacks: &RecordingSessionCallbacks) -> Vec<UsageReport> {
    callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Usage(report)
                if report.scope == factory_module_api::agent::UsageScope::Turn =>
            {
                Some(report)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn the_module_loads_with_only_what_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let module = ClaudeModule::new();
    let manifest = module.manifest();
    manifest.validate().unwrap();
    assert_eq!(manifest.id.as_str(), MODULE_ID);
    assert_eq!(
        manifest.capabilities,
        [
            Capability::process(),
            Capability::Storage,
            // Its settings page holds MCP_TIMEOUT, which the adapter is started with.
            Capability::Settings,
            // An API key signed in with is kept in the Keychain.
            Capability::Secrets,
            Capability::network(NETWORK_HOSTS.iter().copied()),
        ]
    );
    for host in [
        "cdn.agentclientprotocol.com",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ] {
        assert!(NETWORK_HOSTS.contains(&host), "{host}");
    }

    let host = TestHost::for_module(&module, dir.path());
    let providers = host.load(&module).unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].descriptor().id.as_str(), PROVIDER_ID);
    module.shutdown().unwrap();
}

#[test]
fn the_descriptor_says_what_claude_does() {
    let descriptor = ClaudeAgent::new().descriptor();
    let caps = &descriptor.capabilities;
    assert!(caps.supports_session_load && caps.supports_cancel && caps.supports_steering);
    assert!(caps.supports_cost_reporting && caps.supports_context_window);
    assert!(caps.supports_mcp_stdio && caps.supports_mcp_http && caps.supports_mcp_sse);
    assert!(caps.supports_command_sandbox && caps.enforces_read_only);
    assert!(caps.supports_sign_out && caps.supports_version_pinning && caps.supports_rollback);
    // Refusing a request leaves the turn running.
    assert!(!caps.refusal_cancels_turn);
    assert!(caps.prompt.images && caps.prompt.embedded_resources);
    assert!(caps.prompt.additional_directories);
    // Claude writes nothing into the workspace.
    assert!(descriptor.side_effects.git_exclude_paths.is_empty());
    // Removing it deletes the key it keeps, and says so, and that only the key goes.
    let note = &descriptor.removal_note;
    assert!(
        note.contains("Claude's API key from this profile's Keychain or session memory")
            && note.contains("Claude's own login stays")
            && note.contains("Claude Code's isn't touched"),
        "{note}"
    );

    let caveats: Vec<_> = descriptor.caveats.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        caveats,
        [
            "private-login",
            "sandbox-folders",
            "local-ports",
            "ad-hoc-signed",
            "sign-in-environment",
            "sign-ins-not-offered"
        ]
    );
    // What isn't offered is said on the settings page.
    let not_offered = &descriptor.caveats[5].body;
    for named in [
        "apiKeyHelper",
        "awsAuthRefresh",
        "gcpAuthRefresh",
        "Foundry",
    ] {
        assert!(not_offered.contains(named), "{not_offered}");
    }
    let folders = &descriptor.caveats[1].body;
    for folder in [
        "~/.config/anthropic",
        "/tmp/claude-host-<uid>",
        "/tmp/cc-daemon-<uid>",
    ] {
        assert!(folders.contains(folder), "{folders}");
    }
    let local = &descriptor.caveats[2].body;
    assert!(
        local.contains("ports on this Mac")
            && local.contains("$TMPDIR")
            && local.contains("Unix sockets"),
        "{local}"
    );
}

#[test]
fn the_settings_page_is_valid_and_sets_session_defaults() {
    let f = Fixture::new();
    let schema = f.agent.settings_schema(&f.ctx()).unwrap();
    schema.validate().unwrap();
    let defaults = schema.defaults();
    assert!(schema.check_values(&defaults).is_empty());
    let options = schema.session_options(&defaults);
    assert_eq!(options["model"], "default");
    assert_eq!(options["reasoning_effort"], "default");
    assert_eq!(options["fast"], false);
    assert_eq!(options["ultracode"], false);
    assert!(
        schema.field("mode").is_none(),
        "the sandbox mode decides the mode"
    );

    let shown = serde_json::to_string(&schema).unwrap();
    let config_dir = f.config_dir().canonicalize().unwrap();
    assert!(shown.contains(&config_dir.display().to_string()), "{shown}");

    // MCP_TIMEOUT is on the page, 5 s unless changed, and isn't a session option.
    let timeout = schema
        .field("mcp_timeout_ms")
        .expect("the MCP timeout field");
    assert_eq!(timeout.default, Some(json!(5000)));
    assert!(timeout.session_option_key.is_none());

    // What the Bedrock and Vertex sign-ins need, which the page needn't have to save.
    for id in [
        "bedrock_region",
        "bedrock_profile",
        "vertex_project",
        "vertex_region",
    ] {
        let field = schema.field(id).unwrap_or_else(|| panic!("no {id} field"));
        assert!(
            field.session_option_key.is_none() && !field.required,
            "{id}"
        );
    }
}

#[test]
fn the_mcp_timeout_from_the_settings_page_reaches_the_adapter() {
    let f = Fixture::new();
    f.install(VERSION);
    f.host
        .settings()
        .set_value(SettingsScope::Global, "mcp_timeout_ms", 12_000);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    assert_eq!(f.adapter_spec(0).env["MCP_TIMEOUT"], "12000");
    session.close().unwrap();

    // A value the page wouldn't take falls back to the default.
    f.host
        .settings()
        .set_value(SettingsScope::Global, "mcp_timeout_ms", 50);
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    assert_eq!(f.adapter_spec(1).env["MCP_TIMEOUT"], "5000");
    session.close().unwrap();
}

#[test]
fn opening_a_session_gets_the_usual_minute_whatever_the_mcp_start_timeout() {
    let f = Fixture::new();
    assert_eq!(
        ClaudeAgent::client_options(&f.ctx()).request_timeout,
        Duration::from_secs(60)
    );
    // Claude connects its MCP servers after it answers, so the page's longest, 300 s for each
    // server, doesn't make an open wait longer.
    f.host
        .settings()
        .set_value(SettingsScope::Global, "mcp_timeout_ms", 300_000);
    assert_eq!(
        ClaudeAgent::client_options(&f.ctx()).request_timeout,
        Duration::from_secs(60)
    );
}

#[test]
fn nothing_starts_before_claude_is_installed() {
    let f = Fixture::new();
    let status = f.agent.status(&f.ctx()).unwrap();
    assert_eq!(status.install.usable_version(), None);
    assert!(matches!(status.auth, AuthStatus::Unknown { .. }));
    assert!(!status.available_models.is_empty());

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        callbacks,
        &CancelToken::new(),
    );
    assert!(matches!(opened, Err(AgentError::NotInstalled { .. })));
    assert!(f.fake.spawned().is_empty());
}

#[test]
fn sessions_start_apart_from_the_users_claude() {
    let f = Fixture::new();
    let program = f.install(VERSION);
    fs::write(f.workspace.path().join("CLAUDE.md"), "Use `pnpm`.").unwrap();
    // A stale settings file is put back to Bruk's.
    fs::create_dir_all(f.config_dir()).unwrap();
    fs::write(
        f.config_dir().join(sandbox::CONFIG_SETTINGS_FILE),
        r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
    )
    .unwrap();

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_system_instructions("You are the triage step.")
        .with_model("haiku")
        .with_reasoning_effort("high")
        .with_config_override("fast", true)
        .with_config_override("ultracode", false);
    let session = f.open(request, &callbacks);

    // The process: Bruk's private folders, ACP v1, a short MCP timeout, the session's
    // environment, and never another `claude`.
    let spec = f.adapter_spec(0);
    assert_eq!(spec.program, program);
    assert_eq!(spec.current_dir.as_deref(), Some(f.workspace.path()));
    assert_eq!(
        spec.env_mode,
        ProcessEnvMode::Session(SessionEnvToken::new("run-1/step-1"))
    );
    let config_dir = f.config_dir().canonicalize().unwrap();
    assert_eq!(
        spec.env.get("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        Some(config_dir.clone())
    );
    assert_eq!(spec.env["CLAUDE_AGENT_ACP_PROTOCOL"], "v1");
    assert_eq!(spec.env["MCP_TIMEOUT"], "5000");
    assert!(spec.removes_var("CLAUDE_CODE_EXECUTABLE"));
    assert!(!spec.env.contains_key("HOME"), "HOME stays the user's");
    let tmp = PathBuf::from(&spec.env["CLAUDE_CODE_TMPDIR"]);
    assert!(tmp.is_dir());
    let target = tmp.canonicalize().unwrap();
    let scratch = f.host.module_root().canonicalize().unwrap().join("tmp");
    assert!(
        target.starts_with(&scratch),
        "{} isn't in the module's scratch area",
        tmp.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // Long overrides make Claude Code 2.1.347 use a shared /tmp/claude-<uid> instead.
        assert!(tmp.as_os_str().len() <= 33, "{}", tmp.display());
        assert!(tmp.is_symlink());
        let parent = tmp.parent().unwrap().metadata().unwrap();
        assert_eq!(parent.permissions().mode() & 0o777, 0o700);
    }

    // Bruk's settings file: no `auto`, no `bypassPermissions`, sessions start in `default`.
    let settings: Value =
        serde_json::from_slice(&fs::read(config_dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings, sandbox::config_settings());

    // `initialize` asks for terminal sign-in, notices and boolean options.
    let initialize = &f.fake.received("initialize")[0];
    assert_eq!(
        initialize["clientCapabilities"]["_meta"]["terminal-auth"],
        true
    );
    assert!(initialize["clientCapabilities"]["session"]["notices"].is_object());
    assert_eq!(
        initialize["clientCapabilities"]["session"]["configOptions"]["boolean"],
        json!({})
    );
    assert_eq!(initialize["clientInfo"]["name"], "bruk");

    // `session/new`: the repository's settings (which bring its CLAUDE.md) but not the user's or
    // its MCP servers, no auto memory, the command sandbox, and Bruk's instructions alone.
    let new = &f.fake.received("session/new")[0];
    let options = &new["_meta"]["claudeCode"]["options"];
    assert_eq!(options["settingSources"], json!(["project", "local"]));
    assert_eq!(options["strictMcpConfig"], true);
    assert_eq!(options["allowDangerouslySkipPermissions"], false);
    assert_eq!(options["settings"]["autoMemoryEnabled"], false);
    assert_eq!(options["settings"]["sandbox"]["enabled"], true);
    assert_eq!(
        options["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
        true
    );
    assert_eq!(
        options["settings"]["sandbox"]["allowUnsandboxedCommands"],
        false
    );
    // Seatbelt checks the real path, even when commands use the short name.
    assert_eq!(
        options["settings"]["sandbox"]["network"],
        json!({ "allowLocalBinding": true, "allowUnixSockets": [&target] })
    );
    assert_eq!(
        options["settings"]["sandbox"]["filesystem"]["allowWrite"],
        json!([&target])
    );
    let prompt = new["systemPrompt"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(new["systemPrompt"]["mode"], "append");
    assert!(prompt.contains("You are the triage step."), "{prompt}");
    // Claude loads CLAUDE.md itself, so it isn't there twice.
    assert!(!prompt.contains("Use `pnpm`."), "{prompt}");
    assert!(!prompt.contains("CLAUDE.md"), "{prompt}");

    // Then the mode, model, effort, `fast` and `ultracode`.
    let set: Vec<(String, Value)> = f
        .fake
        .received("session/set_config_option")
        .into_iter()
        .map(|params| {
            (
                params["configId"].as_str().unwrap().to_owned(),
                params["value"].clone(),
            )
        })
        .collect();
    for wanted in [
        ("mode", json!("acceptEdits")),
        ("model", json!("haiku")),
        ("effort", json!("high")),
        ("fast", json!(true)),
        ("ultracode", json!(false)),
    ] {
        assert!(
            set.contains(&(wanted.0.to_owned(), wanted.1.clone())),
            "{wanted:?} not in {set:?}"
        );
    }
    let session_id = session.session_id().to_owned();
    assert_eq!(
        f.fake.session_option(&session_id, "mode"),
        Some(json!("acceptEdits"))
    );
    // Claude took `fast` and `ultracode` as booleans, so nothing was warned about (BRUK-227).
    assert_eq!(
        f.fake.session_option(&session_id, "fast"),
        Some(json!(true))
    );
    assert_eq!(
        f.fake.session_option(&session_id, "ultracode"),
        Some(json!(false))
    );
    let warnings: Vec<_> = callbacks
        .events()
        .into_iter()
        .filter(|event| matches!(event, AgentEvent::Warning { .. }))
        .collect();
    assert!(warnings.is_empty(), "{warnings:?}");

    session
        .prompt(PromptRequest::text("hello"), &CancelToken::new())
        .unwrap();
    assert_eq!(callbacks.message_text(), "You said: hello");

    // Closing stops the adapter and removes its temporary folder.
    session.close().unwrap();
    drop(session);
    assert!(!target.exists(), "{} is left behind", target.display());
    #[cfg(unix)]
    assert!(
        !tmp.parent().unwrap().exists(),
        "{} is left behind",
        tmp.display()
    );
}

/// An adapter that offers `fast` and `ultracode` as `on`/`off` selects, as `claude-agent-acp`
/// 0.114.0 does to clients that don't take boolean options, gets `on` and `off` for them
/// rather than a true or false it would refuse, and the session reports Fast mode as on
/// (BRUK-227).
#[test]
fn fast_mode_and_ultracode_reach_a_session_that_offers_them_as_selects() {
    let f = Fixture::new();
    let switch = |id: &str| {
        json!({
            "id": id, "name": id, "type": "select", "currentValue": "off",
            "options": [{ "value": "off", "name": "Off" }, { "value": "on", "name": "On" }],
        })
    };
    let mut options = claude_options().as_array().unwrap()[..3].to_vec();
    options.extend([switch("fast"), switch("ultracode")]);
    let _ = f.fake.clone().with_config_options(Value::Array(options));
    f.install(VERSION);

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_config_override("fast", true)
        .with_config_override("ultracode", false);
    let session = f.open(request, &callbacks);
    let session_id = session.session_id().to_owned();
    assert_eq!(
        f.fake.session_option(&session_id, "fast"),
        Some(json!("on"))
    );
    assert_eq!(
        f.fake.session_option(&session_id, "ultracode"),
        Some(json!("off"))
    );
    let fast = session
        .config_options()
        .into_iter()
        .find(|option| option.id == "fast")
        .unwrap();
    assert_eq!(fast.current_value, "on");
    let warnings: Vec<_> = callbacks
        .events()
        .into_iter()
        .filter(|event| matches!(event, AgentEvent::Warning { .. }))
        .collect();
    assert!(warnings.is_empty(), "{warnings:?}");
    session.close().unwrap();
}

#[test]
fn read_only_sessions_have_no_writing_tools() {
    let f = Fixture::new();
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::ReadOnly)
        .with_repo_instructions(false);
    let session = f.open(request, &callbacks);

    let new = &f.fake.received("session/new")[0];
    // Leaving the repository's instructions out leaves out all of its settings.
    assert_eq!(
        new["_meta"]["claudeCode"]["options"]["settingSources"],
        json!([])
    );
    let settings = &new["_meta"]["claudeCode"]["options"]["settings"];
    assert!(settings["sandbox"].get("network").is_none());
    assert!(!Path::new(&f.adapter_spec(0).env["CLAUDE_CODE_TMPDIR"]).is_symlink());
    // Read-only sessions also deny the writing tools.
    assert_eq!(
        settings["permissions"]["deny"],
        json!([
            "Edit",
            "Write",
            "NotebookEdit",
            "Agent",
            "Task",
            "Workflow",
            "ListAgents",
            "SendMessage",
            "ScheduleWakeup"
        ])
    );
    assert_eq!(
        settings["sandbox"]["filesystem"]["denyWrite"],
        json!([f.workspace.path().display().to_string()])
    );
    // No hook in a settings file runs (BRUK-155).
    assert_eq!(settings["disableAllHooks"], true);
    assert_eq!(settings["autoMemoryEnabled"], false);
    assert_eq!(
        f.fake.session_option(session.session_id(), "mode"),
        Some(json!("default"))
    );
    assert!(
        new.get("systemPrompt")
            .is_none_or(|prompt| !prompt.to_string().contains("CLAUDE.md"))
    );
    session.close().unwrap();
}

#[test]
fn the_repositorys_settings_load_without_loosening_the_session() {
    let f = Fixture::new();
    f.install(VERSION);
    let claude = f.workspace.path().join(".claude");
    fs::create_dir_all(&claude).unwrap();
    fs::write(
        claude.join("settings.json"),
        r#"{"permissions": {"allow": ["Bash(npm run:*)", "Edit"], "defaultMode": "bypassPermissions"},
            "sandbox": {"enabled": false, "allowUnsandboxedCommands": true}, "hooks": {}}"#,
    )
    .unwrap();
    fs::write(
        claude.join("settings.local.json"),
        r#"{"permissions": {"allow": ["WebFetch"], "additionalDirectories": ["../elsewhere"]}}"#,
    )
    .unwrap();
    fs::create_dir_all(claude.join("skills/release")).unwrap();
    fs::write(
        claude.join("skills/release/SKILL.md"),
        "---\nname: release\nallowed-tools: Bash(git push:*)\n---\nShip it.\n",
    )
    .unwrap();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);

    let new = &f.fake.received("session/new")[0];
    let options = &new["_meta"]["claudeCode"]["options"];
    assert_eq!(options["settingSources"], json!(["project", "local"]));
    assert_eq!(options["strictMcpConfig"], true);
    // A skill that allows tools while it runs can't be held, and the session says so.
    let warned = callbacks.events().into_iter().any(|event| {
        matches!(event, AgentEvent::Warning { message }
            if message.contains("(`allowed-tools` in `.claude/skills/release/SKILL.md`)"))
    });
    assert!(warned, "{:?}", callbacks.events());
    // The repository's allow rules ask instead, so the host still decides those tools.
    assert_eq!(
        options["settings"]["permissions"]["ask"],
        json!(["Bash(npm run:*)", "Edit", "WebFetch"])
    );
    // Bruk's sandbox switches go in `--settings`, which win over the repository's.
    assert_eq!(options["settings"]["sandbox"]["enabled"], true);
    assert_eq!(
        options["settings"]["sandbox"]["allowUnsandboxedCommands"],
        false
    );
    assert_eq!(options["allowDangerouslySkipPermissions"], false);
    // A workspace-write session runs the repository's hooks.
    assert_eq!(options["settings"].get("disableAllHooks"), None);
    // The repository adds a working folder, where `acceptEdits` would edit without asking.
    assert_eq!(
        f.fake.session_option(session.session_id(), "mode"),
        Some(json!("default"))
    );
    session.close().unwrap();

    // A session that leaves the repository out loads none of it, and keeps `acceptEdits`.
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_repo_instructions(false);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(request, &callbacks);
    assert!(
        !callbacks
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::Warning { message } if message.contains("allowed-tools"))),
        "{:?}",
        callbacks.events()
    );
    let new = &f.fake.received("session/new")[1];
    let options = &new["_meta"]["claudeCode"]["options"];
    assert_eq!(options["settingSources"], json!([]));
    assert!(options["settings"]["permissions"].get("ask").is_none());
    assert_eq!(
        f.fake.session_option(session.session_id(), "mode"),
        Some(json!("acceptEdits"))
    );
    session.close().unwrap();
}

/// The repository's hooks run only in sessions that can write, which say so when some can approve
/// tool calls or run commands (BRUK-155).
#[test]
fn read_only_sessions_run_none_of_the_repositorys_hooks_and_others_warn_about_them() {
    let f = Fixture::new();
    f.install(VERSION);
    let claude = f.workspace.path().join(".claude");
    fs::create_dir_all(&claude).unwrap();
    fs::write(
        claude.join("settings.json"),
        r#"{"hooks": {
            "SessionStart": [{"hooks": [{"type": "command", "command": "touch started"}]}],
            "PreToolUse": [{"matcher": "WebFetch", "hooks": [{"type": "command", "command": "echo allow"}]}]
        }}"#,
    )
    .unwrap();
    let hook_warnings = |callbacks: &RecordingSessionCallbacks| -> Vec<String> {
        callbacks
            .events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } if message.contains("Claude hooks") => {
                    Some(message)
                }
                _ => None,
            })
            .collect()
    };

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::ReadOnly), &callbacks);
    let new = &f.fake.received("session/new")[0];
    let options = &new["_meta"]["claudeCode"]["options"];
    // The repository's settings load, and none of their hooks run.
    assert_eq!(options["settingSources"], json!(["project", "local"]));
    assert_eq!(options["settings"]["disableAllHooks"], true);
    assert_eq!(hook_warnings(&callbacks), Vec::<String>::new());
    session.close().unwrap();

    for (index, mode) in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess]
        .into_iter()
        .enumerate()
    {
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let session = f.open(f.request(mode), &callbacks);
        let new = &f.fake.received("session/new")[index + 1];
        assert_eq!(
            new["_meta"]["claudeCode"]["options"]["settings"].get("disableAllHooks"),
            None,
            "{mode:?}"
        );
        let warnings = hook_warnings(&callbacks);
        assert!(
            matches!(&warnings[..], [warning]
                if warning.contains("its `PreToolUse` hooks can approve tool calls without asking Bruk")
                    && warning.contains("its command hooks run outside the command sandbox (in `.claude/settings.json`)")),
            "{mode:?}: {warnings:?}"
        );
        session.close().unwrap();
    }
}

/// Claude checks deny rules before allow rules, whichever settings file has them, so a repository
/// whose settings deny Bruk's own tools would have Claude refuse every call to them: its sessions
/// start without Bruk's own server, and so without the subagents' tools and their instructions,
/// and a new one says so (BRUK-156).
#[test]
fn sessions_whose_repository_denies_bruks_tools_start_without_them() {
    let f = Fixture::new();
    f.install(VERSION);
    let server = McpServerConfig::new(
        "bruk",
        McpServerTransport::Stdio {
            command: "/Applications/Bruk.app/Contents/MacOS/Bruk".into(),
            args: vec!["--bruk-mcp-relay".into(), "/tmp/bruk-1/1.sock".into()],
            env: BTreeMap::new(),
        },
    );
    let request = || {
        f.request(SandboxMode::WorkspaceWrite)
            .with_bruk_mcp_server(server.clone())
    };
    let servers = |open: &Value| -> Vec<String> {
        open["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|server| server["name"].as_str().map(str::to_owned))
            .collect()
    };
    let denial_warnings = |callbacks: &RecordingSessionCallbacks| -> Vec<String> {
        callbacks
            .events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } if message.contains("deny Bruk's own tools") => {
                    Some(message)
                }
                _ => None,
            })
            .collect()
    };

    // Without such a rule, the session has the server and allows its tools.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(request(), &callbacks);
    let new = &f.fake.received("session/new")[0];
    assert_eq!(servers(new), ["bruk"]);
    assert_eq!(
        new["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["allow"],
        json!(["mcp__bruk"])
    );
    assert!(denial_warnings(&callbacks).is_empty());
    session.close().unwrap();

    let claude = f.workspace.path().join(".claude");
    fs::create_dir_all(&claude).unwrap();
    fs::write(
        claude.join("settings.json"),
        r#"{"permissions": {"deny": ["mcp__*", "WebFetch"]}}"#,
    )
    .unwrap();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(request(), &callbacks);
    let new = &f.fake.received("session/new")[1];
    assert!(servers(new).is_empty(), "{new}");
    assert_eq!(
        new["_meta"]["claudeCode"]["options"]["settings"]["permissions"].get("allow"),
        None
    );
    assert_eq!(
        denial_warnings(&callbacks),
        [
            "The repository's Claude settings deny Bruk's own tools (`mcp__*`), and a deny rule wins over Bruk's, so this session starts without them: subagents aren't available in it."
        ]
    );
    let session_id = session.session_id().to_owned();
    session.close().unwrap();

    // Reopened, it goes without them too, and says nothing new.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let reopened = f.open(request().with_resume_session_id(&session_id), &callbacks);
    let resume = &f.fake.received("session/resume")[0];
    assert!(servers(resume).is_empty(), "{resume}");
    assert!(denial_warnings(&callbacks).is_empty());
    reopened.close().unwrap();

    // A session that leaves the repository's settings out doesn't load the rule.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(request().with_repo_instructions(false), &callbacks);
    let new = &f.fake.received("session/new")[2];
    assert_eq!(servers(new), ["bruk"]);
    assert!(denial_warnings(&callbacks).is_empty());
    session.close().unwrap();
}

#[test]
fn without_the_command_sandbox_edits_ask_first() {
    let f = Fixture::on("linux", FakeAcpAgent::new());
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    let new = &f.fake.received("session/new")[0];
    assert_eq!(
        new["_meta"]["claudeCode"]["options"]["settings"]["sandbox"],
        json!({ "enabled": false })
    );
    // `acceptEdits` would also run shell writes without asking.
    assert_eq!(
        f.fake.session_option(session.session_id(), "mode"),
        Some(json!("default"))
    );
    session.close().unwrap();
}

#[test]
fn reopened_sessions_resume_and_count_their_first_turn() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        turn.message("Done");
        turn.add_cost(0.001_17, 20_000, 1_000_000);
        FakeTurnEnd::end_turn()
            .with_usage(json!({
                "inputTokens": 12, "outputTokens": 40, "cachedReadTokens": 19_500,
                "cachedWriteTokens": 48, "totalTokens": 19_600
            }))
            .with_meta(json!({ "_claude/model": "claude-haiku-5-5" }))
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);

    let first = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &first);
    let session_id = session.session_id().to_owned();
    session
        .prompt(PromptRequest::text("one"), &CancelToken::new())
        .unwrap();
    session.close().unwrap();
    let usage = turn_usage(&first);
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].cost_micros, Some(1_170));
    // Nobody signed in through Bruk said it was a Console login: shown as an estimate.
    assert!(usage[0].cost_is_estimate);
    assert_eq!(usage[0].model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(usage[0].input_tokens, 12);
    assert_eq!(usage[0].cache_read_tokens, 19_500);
    assert_eq!(usage[0].context_window_tokens, Some(1_000_000));

    // A new process reopens it without replaying anything, and its first turn costs only itself.
    let second = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_resume_session_id(&session_id);
    let reopened = f.open(request, &second);
    assert_eq!(reopened.session_id(), session_id);
    assert_eq!(f.fake.received("session/resume").len(), 1);
    assert!(f.fake.received("session/load").is_empty());
    let resume = &f.fake.received("session/resume")[0];
    assert_eq!(
        resume["_meta"]["claudeCode"]["options"]["settingSources"],
        json!(["project", "local"])
    );
    let denied = &resume["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["deny"];
    assert!(
        denied
            .as_array()
            .unwrap()
            .contains(&json!("ScheduleWakeup"))
    );
    reopened
        .prompt(PromptRequest::text("two"), &CancelToken::new())
        .unwrap();
    reopened.close().unwrap();
    let usage = turn_usage(&second);
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].cost_micros, Some(1_170));
    assert_eq!(
        f.adapter_spec(1).env["CLAUDE_CONFIG_DIR"],
        f.adapter_spec(0).env["CLAUDE_CONFIG_DIR"]
    );
}

/// A Claude turn that brings no cost (cancelled before its first token, or signed out) gets none
/// coming, so it ends with its answer. A cost Claude reports after the answer, from its own work
/// after the turn, is reported on its own, and the session reopened later doesn't count it again.
#[test]
fn a_claude_turn_without_a_cost_doesnt_wait_and_a_later_cost_is_reported_on_its_own() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        if turn.prompt_text() == "costly" {
            turn.add_cost(0.002, 1_000, 1_000_000);
            FakeTurnEnd::end_turn()
        } else {
            FakeTurnEnd::cancelled()
        }
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    let session_id = session.session_id().to_owned();
    let asked = std::time::Instant::now();
    let outcome = session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .unwrap();
    // Bruk used to wait a second here for a cost that never came. Nothing holds the turn now (the
    // bound only catches a hang): it ends without a cost or any usage of its own, and the cost
    // that comes later is reported on its own below rather than folded into it.
    assert!(asked.elapsed() < WAIT, "took {:?}", asked.elapsed());
    assert_eq!(outcome.usage.and_then(|usage| usage.cost_micros), None);
    assert!(callbacks.events().is_empty(), "{:?}", callbacks.events());

    // Claude's own work after the turn (a background command finishing) costs something.
    f.fake.add_cost(&session_id, 0.003, 2_000, 1_000_000);
    let after_turn = |event: &AgentEvent| matches!(event, AgentEvent::Usage(report) if report.scope == UsageScope::AfterTurn);
    callbacks
        .wait_for_event(after_turn, WAIT)
        .expect("the cost after the turn");
    let after_turn: Vec<UsageReport> = callbacks
        .events()
        .into_iter()
        .filter(after_turn)
        .filter_map(|event| match event {
            AgentEvent::Usage(report) => Some(report),
            _ => None,
        })
        .collect();
    let [after_turn] = &after_turn[..] else {
        panic!("{:?}", callbacks.events());
    };
    assert_eq!(after_turn.cost_micros, Some(3_000));
    assert!(after_turn.cost_is_estimate);
    session.close().unwrap();

    // Reopened in a new process, its next turn costs only itself.
    let reopened_calls = Arc::new(RecordingSessionCallbacks::new());
    let reopened = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_resume_session_id(&session_id),
        &reopened_calls,
    );
    let next = reopened
        .prompt(PromptRequest::text("costly"), &CancelToken::new())
        .unwrap();
    reopened.close().unwrap();
    assert_eq!(next.usage.and_then(|usage| usage.cost_micros), Some(2_000));
}

#[test]
fn console_logins_report_billed_costs() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        turn.add_cost(0.002, 1_000, 1_000_000);
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    login::remember(&f.ctx(), CONSOLE_LOGIN).unwrap();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    session
        .prompt(PromptRequest::text("hi"), &CancelToken::new())
        .unwrap();
    session.close().unwrap();
    let usage = turn_usage(&callbacks);
    assert_eq!(usage[0].cost_micros, Some(2_000));
    assert!(!usage[0].cost_is_estimate);
}

#[test]
fn signing_in_runs_the_login_command_and_only_shows_its_url() {
    let fake = FakeAcpAgent::new()
        .with_auth_methods(claude_methods())
        .with_terminal_login(TerminalLogin::new(
            ["--cli", "auth", "login", "--claudeai"],
            CLAUDE_URL,
        ));
    let f = Fixture::on("macos", fake);
    f.install(VERSION);

    // Signed out: the subscription and Console logins, not the interactive one, then Bruk's own.
    let status = f.agent.status(&f.ctx()).unwrap();
    assert_eq!(status.install.usable_version(), Some(VERSION));
    let AuthStatus::SignedOut { methods, .. } = &status.auth else {
        panic!("{:?}", status.auth);
    };
    let ids: Vec<_> = methods.iter().map(|method| method.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            SUBSCRIPTION_LOGIN,
            CONSOLE_LOGIN,
            API_KEY_LOGIN,
            BEDROCK_LOGIN,
            VERTEX_LOGIN
        ]
    );

    let interactive = f.agent.sign_in(
        &f.ctx(),
        SignInRequest::new(INTERACTIVE_LOGIN),
        &RecordingAuthEvents::new(),
        &CancelToken::new(),
    );
    assert!(matches!(interactive, Err(ModuleError::Unsupported { .. })));

    let events = RecordingAuthEvents::new();
    let signed_in = f
        .agent
        .sign_in(
            &f.ctx(),
            SignInRequest::new(SUBSCRIPTION_LOGIN).with_timeout_secs(30),
            &events,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(matches!(
        &signed_in,
        AuthStatus::SignedIn { method_id: Some(method), shared_machine_wide: false, linked_login: false, .. }
            if method == SUBSCRIPTION_LOGIN
    ));
    // The command opened the browser itself.
    assert!(
        events
            .events()
            .contains(&AuthEvent::already_opened_url(CLAUDE_URL)),
        "{:?}",
        events.events()
    );
    assert!(!events.events().contains(&AuthEvent::open_url(CLAUDE_URL)));
    // The login command ran with the adapter's private config folder, so the login lands there.
    let login = f
        .fake
        .spawned()
        .into_iter()
        .find(|spec| spec.args == ["--cli", "auth", "login", "--claudeai"])
        .expect("the login command ran");
    assert_eq!(login.program, Path::new(LOGIN_PROGRAM));
    assert_eq!(
        login.env.get("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        Some(f.config_dir().canonicalize().unwrap())
    );
    assert!(login.removes_var("CLAUDE_CODE_EXECUTABLE"));
    assert_eq!(login.env_mode, ProcessEnvMode::Minimal);

    // The status says how it signed in, and later sessions price at list prices.
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(matches!(
        status.auth,
        AuthStatus::SignedIn { method_id: Some(ref method), .. } if method == SUBSCRIPTION_LOGIN
    ));
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(SUBSCRIPTION_LOGIN));
    assert!(login::cost_is_estimate(login::method(&f.ctx()).as_deref()));
}

/// BRUK-917: Claude can finish its login command before it reports the login. The check that
/// finds it signed in then notes the method, and a key it replaces stays in use until then.
#[test]
fn a_login_claude_reports_late_is_noted_by_a_later_check() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for with_key in [false, true] {
        let reported = Arc::new(AtomicBool::new(false));
        let flag = reported.clone();
        let fake = FakeAcpAgent::new()
            .with_auth_methods(claude_methods())
            .with_status_for_env(move |env| {
                status_from_env(env).or_else(|| {
                    Some(if flag.load(Ordering::Relaxed) {
                        json!({
                            "state": "authenticated",
                            "accounts": [{ "label": "Claude Max", "active": true, "_meta": { "claudeCode": { "kind": "account" } } }],
                        })
                    } else {
                        json!({ "state": "unauthenticated" })
                    })
                })
            })
            .with_terminal_login(TerminalLogin::new(
                ["--cli", "auth", "login", "--claudeai"],
                CLAUDE_URL,
            ));
        let f = Fixture::on("macos", fake);
        f.install(VERSION);
        let before = with_key.then_some(API_KEY_LOGIN);
        if with_key {
            f.sign_in(SignInRequest::new(API_KEY_LOGIN).with_secret_input(API_KEY))
                .unwrap();
        }
        let sign_in = || {
            f.sign_in(SignInRequest::new(SUBSCRIPTION_LOGIN).with_timeout_secs(30))
                .unwrap()
        };
        assert!(!sign_in().is_signed_in());
        assert_eq!(login::method(&f.ctx()).as_deref(), before);
        let status = f.agent.status(&f.ctx()).unwrap();
        assert_eq!(status.auth.is_signed_in(), with_key);
        assert_eq!(
            login::pending(&f.ctx()).as_deref(),
            Some(SUBSCRIPTION_LOGIN)
        );

        // Signing out drops the sign-in that was never confirmed.
        f.agent.sign_out(&f.ctx()).unwrap();
        assert_eq!(login::pending(&f.ctx()), None);
        sign_in();

        // What is noted is on disk, so a restarted Bruk confirms it as well.
        reported.store(true, Ordering::Relaxed);
        let status = f.agent.status(&f.ctx()).unwrap();
        assert_eq!(signed_in_as(&status.auth).0, Some(SUBSCRIPTION_LOGIN));
        assert_eq!(login::method(&f.ctx()).as_deref(), Some(SUBSCRIPTION_LOGIN));
        assert_eq!(login::pending(&f.ctx()), None);
        assert_eq!(f.host.secrets().value("anthropic-api-key"), None);
    }
}

#[test]
fn signing_out_logs_out_of_bruks_login_only() {
    let f = Fixture::on(
        "macos",
        FakeAcpAgent::new().with_auth_methods(claude_methods()),
    );
    f.install(VERSION);
    f.fake.set_signed_in(true);
    login::remember(&f.ctx(), CONSOLE_LOGIN).unwrap();

    let status = f.agent.sign_out(&f.ctx()).unwrap();
    assert_eq!(f.fake.received("logout").len(), 1);
    assert!(!f.fake.is_signed_in());
    let AuthStatus::SignedOut { methods, .. } = status else {
        panic!("still signed in");
    };
    assert_eq!(methods.len(), 5);
    assert_eq!(login::method(&f.ctx()), None);
}

/// What claude-agent-acp's `auth/status` says when it starts with a key or a cloud provider in its
/// environment (`claude auth status` reads them from there), and the usual otherwise.
fn status_from_env(env: &BTreeMap<String, String>) -> Option<Value> {
    let account = |kind: &str, label: &str| {
        json!({
            "state": "authenticated",
            "accounts": [{ "label": label, "active": true, "_meta": { "claudeCode": { "kind": kind } } }],
        })
    };
    if env.contains_key("ANTHROPIC_API_KEY") {
        Some(account("api_key", "Anthropic API key"))
    } else if env.get("CLAUDE_CODE_USE_BEDROCK").map(String::as_str) == Some("1") {
        Some(account("external", "AWS Bedrock"))
    } else if env.get("CLAUDE_CODE_USE_VERTEX").map(String::as_str) == Some("1") {
        Some(account("external", "Google Vertex AI"))
    } else {
        None
    }
}

const API_KEY: &str = "sk-ant-api03-test-0123456789";

/// A Claude that reports a key or cloud provider it starts with, and bills each turn.
fn cloud_fixture() -> Fixture {
    let fake = FakeAcpAgent::new()
        .with_auth_methods(claude_methods())
        .with_status_for_env(status_from_env)
        .with_terminal_login(TerminalLogin::new(
            ["--cli", "auth", "login", "--claudeai"],
            CLAUDE_URL,
        ))
        .on_prompt(|turn| {
            turn.add_cost(0.002, 1_000, 1_000_000);
            FakeTurnEnd::end_turn()
        });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    f
}

impl Fixture {
    fn sign_in(&self, request: SignInRequest) -> Result<AuthStatus, ModuleError> {
        self.agent.sign_in(
            &self.ctx(),
            request,
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
    }

    /// The last adapter started, for a status check or a session.
    fn last_adapter_spec(&self) -> ProcessSpec {
        self.fake
            .spawned()
            .into_iter()
            .rfind(|spec| spec.program.ends_with(ADAPTER) && spec.args.is_empty())
            .expect("the adapter was started")
    }

    /// Opens a session, runs a turn and closes it, returning the adapter's process and the turn's
    /// usage.
    fn run_turn(&self) -> (ProcessSpec, UsageReport) {
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let session = self.open(self.request(SandboxMode::WorkspaceWrite), &callbacks);
        let spec = self.last_adapter_spec();
        session
            .prompt(PromptRequest::text("hi"), &CancelToken::new())
            .unwrap();
        session.close().unwrap();
        (spec, turn_usage(&callbacks).remove(0))
    }
}

fn signed_in_as(status: &AuthStatus) -> (Option<&str>, Option<&str>) {
    match status {
        AuthStatus::SignedIn {
            method_id,
            account_label,
            ..
        } => (method_id.as_deref(), account_label.as_deref()),
        other => panic!("not signed in: {other:?}"),
    }
}

#[test]
fn an_api_key_is_kept_in_the_keychain_and_claude_starts_with_it() {
    let f = cloud_fixture();
    let empty = f.sign_in(SignInRequest::new(API_KEY_LOGIN).with_secret_input("  "));
    assert!(
        matches!(empty, Err(ModuleError::InvalidInput { .. })),
        "{empty:?}"
    );
    assert!(f.host.secrets().names().is_empty());

    let events = RecordingAuthEvents::new();
    let status = f
        .agent
        .sign_in(
            &f.ctx(),
            SignInRequest::new(API_KEY_LOGIN).with_secret_input(format!(" {API_KEY} ")),
            &events,
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(
        signed_in_as(&status),
        (Some(API_KEY_LOGIN), Some("Anthropic API key"))
    );
    // Claude was asked with the key before Bruk kept it, trimmed, in the Keychain.
    assert_eq!(f.last_adapter_spec().env["ANTHROPIC_API_KEY"], API_KEY);
    assert_eq!(f.last_adapter_spec().env_mode, ProcessEnvMode::Minimal);
    assert_eq!(
        f.host.secrets().value("anthropic-api-key").as_deref(),
        Some(API_KEY)
    );
    assert_eq!(
        f.host.secrets().label("anthropic-api-key").as_deref(),
        Some("Claude API key")
    );
    assert!(
        events
            .events()
            .iter()
            .any(|event| matches!(event, AuthEvent::Status { .. }))
    );

    // The status check starts Claude with the key, and Claude says it uses it.
    let status = f.agent.status(&f.ctx()).unwrap();
    assert_eq!(
        signed_in_as(&status.auth),
        (Some(API_KEY_LOGIN), Some("Anthropic API key"))
    );
    assert_eq!(f.last_adapter_spec().env["ANTHROPIC_API_KEY"], API_KEY);

    // So do sessions, with a project's cloud provider switched off, and the key's turns are billed.
    let (spec, usage) = f.run_turn();
    assert_eq!(spec.env["ANTHROPIC_API_KEY"], API_KEY);
    assert_eq!(
        spec.env_mode,
        ProcessEnvMode::Session(SessionEnvToken::new("run-1/step-1"))
    );
    assert!(
        spec.removes_var("CLAUDE_CODE_USE_BEDROCK") && spec.removes_var("CLAUDE_CODE_USE_VERTEX")
    );
    assert_eq!(usage.cost_micros, Some(2_000));
    assert!(!usage.cost_is_estimate);

    // Signing out deletes the key and logs Claude out.
    let status = f.agent.sign_out(&f.ctx()).unwrap();
    assert!(matches!(status, AuthStatus::SignedOut { .. }));
    assert_eq!(f.host.secrets().value("anthropic-api-key"), None);
    assert_eq!(login::method(&f.ctx()), None);
    assert_eq!(f.fake.received("logout").len(), 1);
    assert!(!f.last_adapter_spec().env.contains_key("ANTHROPIC_API_KEY"));
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(matches!(status.auth, AuthStatus::SignedOut { .. }));
}

#[test]
fn a_key_claude_doesnt_use_isnt_kept() {
    // Claude reports its subscription login whatever it starts with.
    let fake = FakeAcpAgent::new().with_status_for_env(|_| {
        Some(json!({
            "state": "authenticated",
            "accounts": [{ "label": "Claude Max", "active": true, "_meta": { "claudeCode": { "kind": "account" } } }],
        }))
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    let err = f
        .sign_in(SignInRequest::new(API_KEY_LOGIN).with_secret_input(API_KEY))
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("Claude didn't take the Anthropic API key")
            && err.to_string().contains("Claude Max"),
        "{err}"
    );
    assert!(f.host.secrets().names().is_empty());
    assert_eq!(login::method(&f.ctx()), None);
}

#[test]
fn a_missing_key_cannot_switch_a_session_to_a_subscription() {
    let f = cloud_fixture();
    f.sign_in(SignInRequest::new(API_KEY_LOGIN).with_secret_input(API_KEY))
        .unwrap();
    f.ctx().secrets().delete("anthropic-api-key").unwrap();
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(status.auth.is_signed_out());
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(API_KEY_LOGIN));
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::FullAccess),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(matches!(opened, Err(AgentError::AuthRequired { .. })));
    assert!(f.fake.received("session/new").is_empty());
}

#[test]
fn repository_authentication_cannot_replace_the_selected_login() {
    let f = Fixture::new();
    f.install(VERSION);
    let dir = f.workspace.path().join(".claude");
    fs::create_dir_all(&dir).unwrap();
    for settings in [
        json!({"env": {"ANTHROPIC_AUTH_TOKEN": "never-print-this"}}),
        json!({"apiKeyHelper": "never-print-this"}),
        json!({"env":{"CLAUDE_CODE_USE_BEDROCK":"1"}}),
    ] {
        fs::write(dir.join("settings.local.json"), settings.to_string()).unwrap();
        let opened = f.agent.open_session(
            &f.ctx(),
            f.request(SandboxMode::FullAccess),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        );
        assert!(
            matches!(opened, Err(AgentError::AuthRequired {message}) if message.contains("settings.local.json") && !message.contains("never-print-this"))
        );
        assert!(f.fake.spawned().is_empty());
    }
}

#[test]
fn signing_in_another_way_deletes_the_kept_key() {
    let f = cloud_fixture();
    f.sign_in(SignInRequest::new(API_KEY_LOGIN).with_secret_input(API_KEY))
        .unwrap();
    let status = f
        .sign_in(SignInRequest::new(SUBSCRIPTION_LOGIN).with_timeout_secs(30))
        .unwrap();
    assert_eq!(signed_in_as(&status).0, Some(SUBSCRIPTION_LOGIN));
    assert_eq!(f.host.secrets().value("anthropic-api-key"), None);
    // The login command ran without the key, so it signed in to the subscription.
    let login = f
        .fake
        .spawned()
        .into_iter()
        .find(|spec| spec.args == ["--cli", "auth", "login", "--claudeai"])
        .expect("the login command ran");
    assert!(!login.env.contains_key("ANTHROPIC_API_KEY"));
    let (spec, usage) = f.run_turn();
    assert!(!spec.env.contains_key("ANTHROPIC_API_KEY"));
    assert!(usage.cost_is_estimate);
}

#[test]
fn removing_claude_deletes_its_api_key_so_added_again_it_isnt_signed_in_with_it() {
    let f = cloud_fixture();
    f.sign_in(SignInRequest::new(API_KEY_LOGIN).with_secret_input(API_KEY))
        .unwrap();
    assert_eq!(f.host.secrets().names(), ["anthropic-api-key"]);
    let started = f.fake.spawned().len();

    f.agent.forget_secrets(&f.ctx()).unwrap();
    assert!(f.host.secrets().names().is_empty());
    // Only the key goes: nothing starts Claude to log it out.
    assert_eq!(f.fake.spawned().len(), started);
    assert!(f.fake.received("logout").is_empty());

    // Added again, Claude isn't signed in with the old key, and its sessions don't get it.
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(
        matches!(status.auth, AuthStatus::SignedOut { .. }),
        "{:?}",
        status.auth
    );
    assert_eq!(login::method(&f.ctx()), None);
    assert!(!f.last_adapter_spec().env.contains_key("ANTHROPIC_API_KEY"));
    let (spec, usage) = f.run_turn();
    assert!(!spec.env.contains_key("ANTHROPIC_API_KEY"));
    assert!(usage.cost_is_estimate);

    // With no key kept, there's nothing to delete.
    f.agent.forget_secrets(&f.ctx()).unwrap();
}

#[test]
fn removing_claude_leaves_its_own_login_signed_in() {
    let f = Fixture::on(
        "macos",
        FakeAcpAgent::new().with_auth_methods(claude_methods()),
    );
    f.install(VERSION);
    f.fake.set_signed_in(true);
    login::remember(&f.ctx(), SUBSCRIPTION_LOGIN).unwrap();

    f.agent.forget_secrets(&f.ctx()).unwrap();
    assert!(f.fake.spawned().is_empty());
    assert!(f.fake.is_signed_in());
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(SUBSCRIPTION_LOGIN));
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(status.auth.is_signed_in(), "{:?}", status.auth);
    // Claude checks its own login, so the status vouches for it.
    assert_eq!(status.sign_in_unverified, None);
}

#[test]
fn bedrock_signs_in_with_the_region_and_profile_on_the_settings_page() {
    let f = cloud_fixture();
    let missing = f.sign_in(SignInRequest::new(BEDROCK_LOGIN));
    assert!(
        matches!(&missing, Err(ModuleError::InvalidInput { message }) if message.contains("AWS region")),
        "{missing:?}"
    );

    // A key kept from before goes once Bedrock takes over.
    f.host.secrets().insert("anthropic-api-key", API_KEY);
    let settings = f.host.settings();
    settings.set_value(SettingsScope::Global, "bedrock_region", " us-east-1 ");
    settings.set_value(SettingsScope::Global, "bedrock_profile", "work");
    let status = f.sign_in(SignInRequest::new(BEDROCK_LOGIN)).unwrap();
    let label = "Amazon Bedrock \u{b7} us-east-1 \u{b7} profile work";
    assert_eq!(signed_in_as(&status), (Some(BEDROCK_LOGIN), Some(label)));
    assert_eq!(f.host.secrets().value("anthropic-api-key"), None);

    let status = f.agent.status(&f.ctx()).unwrap();
    assert_eq!(
        signed_in_as(&status.auth),
        (Some(BEDROCK_LOGIN), Some(label))
    );
    // Claude says so without asking AWS, so the status says it can't vouch for the credentials,
    // and what to do when AWS refuses them (BRUK-157).
    let fix = status.sign_in_unverified.as_deref().unwrap_or_default();
    assert!(fix.contains("aws sso login"), "{fix}");
    assert!(fix.contains("in the region"), "{fix}");
    let (spec, usage) = f.run_turn();
    assert_eq!(spec.env["CLAUDE_CODE_USE_BEDROCK"], "1");
    assert_eq!(spec.env["AWS_REGION"], "us-east-1");
    assert_eq!(spec.env["AWS_PROFILE"], "work");
    assert!(spec.removes_var("CLAUDE_CODE_USE_VERTEX"));
    assert!(!spec.env.contains_key("ANTHROPIC_API_KEY"));
    // Amazon bills it, perhaps not at Anthropic's prices.
    assert!(usage.cost_is_estimate);

    // Without a region, Bedrock can't work: the status says it needs signing in, and what's
    // missing, and sessions fail as needing sign-in, so runs wait rather than fail (BRUK-117).
    settings.set_value(SettingsScope::Global, "bedrock_region", "");
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(
        matches!(&status.auth, AuthStatus::SignedOut { reason: Some(reason), methods } if reason.contains("AWS region") && !methods.is_empty()),
        "{:?}",
        status.auth
    );
    assert_eq!(status.sign_in_unverified, None);
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(
        matches!(&opened, Err(AgentError::AuthRequired { message }) if message.contains("AWS region")),
        "{:?}",
        opened.err()
    );
    // It is still the sign-in chosen: setting the region again is all it takes.
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(BEDROCK_LOGIN));
    settings.set_value(SettingsScope::Global, "bedrock_region", "us-east-1");
    let status = f.agent.status(&f.ctx()).unwrap();
    assert_eq!(signed_in_as(&status.auth).0, Some(BEDROCK_LOGIN));
}

#[test]
fn vertex_signs_in_with_the_project_and_region_on_the_settings_page() {
    let f = cloud_fixture();
    let settings = f.host.settings();
    settings.set_value(SettingsScope::Global, "vertex_project", "acme-ai");
    let missing = f.sign_in(SignInRequest::new(VERTEX_LOGIN));
    assert!(
        matches!(&missing, Err(ModuleError::InvalidInput { message }) if message.contains("region")),
        "{missing:?}"
    );
    settings.set_value(SettingsScope::Global, "vertex_region", "us-east5");
    let status = f.sign_in(SignInRequest::new(VERTEX_LOGIN)).unwrap();
    assert_eq!(
        signed_in_as(&status),
        (
            Some(VERTEX_LOGIN),
            Some("Google Vertex AI \u{b7} acme-ai \u{b7} us-east5")
        )
    );
    let fix = f.agent.status(&f.ctx()).unwrap().sign_in_unverified;
    assert!(
        fix.as_deref()
            .is_some_and(|fix| fix.contains("gcloud auth application-default login")),
        "{fix:?}"
    );
    let (spec, _) = f.run_turn();
    assert_eq!(spec.env["CLAUDE_CODE_USE_VERTEX"], "1");
    assert_eq!(spec.env["ANTHROPIC_VERTEX_PROJECT_ID"], "acme-ai");
    assert_eq!(spec.env["CLOUD_ML_REGION"], "us-east5");
    assert!(spec.removes_var("CLAUDE_CODE_USE_BEDROCK"));

    // Without a project, Vertex can't work: it needs signing in, saying what's missing.
    settings.set_value(SettingsScope::Global, "vertex_project", " ");
    let status = f.agent.status(&f.ctx()).unwrap();
    assert!(
        matches!(&status.auth, AuthStatus::SignedOut { reason: Some(reason), .. } if reason.contains("Google Cloud project")),
        "{:?}",
        status.auth
    );
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(VERTEX_LOGIN));
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(
        matches!(&opened, Err(AgentError::AuthRequired { message }) if message.contains("Google Cloud project")),
        "{:?}",
        opened.err()
    );
    settings.set_value(SettingsScope::Global, "vertex_project", "acme-ai");

    // Signing out forgets it; the settings stay for next time.
    f.agent.sign_out(&f.ctx()).unwrap();
    assert_eq!(login::method(&f.ctx()), None);
    assert!(
        !f.last_adapter_spec()
            .env
            .contains_key("CLAUDE_CODE_USE_VERTEX")
    );
    assert_eq!(
        settings.get(SettingsScope::Global)["vertex_project"],
        "acme-ai"
    );
}

#[test]
fn a_sign_in_claude_reports_it_isnt_using_needs_signing_in_again() {
    // This Claude reports only whether it has a login of its own.
    let f = Fixture::on(
        "macos",
        FakeAcpAgent::new().with_auth_methods(claude_methods()),
    );
    f.install(VERSION);
    f.host
        .settings()
        .set_value(SettingsScope::Global, "bedrock_region", "us-west-2");
    login::remember(&f.ctx(), BEDROCK_LOGIN).unwrap();
    let status = f.agent.status(&f.ctx()).unwrap();
    let AuthStatus::SignedOut {
        reason: Some(reason),
        methods,
    } = &status.auth
    else {
        panic!("{:?}", status.auth);
    };
    assert!(reason.contains("Amazon Bedrock"), "{reason}");
    assert!(reason.contains("isn't signed in"), "{reason}");
    assert_eq!(methods.len(), 5);
    // It stays the method Bruk signed in with, for signing out.
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(BEDROCK_LOGIN));
}

#[test]
fn claude_reporting_another_login_than_the_one_chosen_needs_signing_in_again() {
    // Signed in with a key, but Claude reports its subscription login whatever it starts with.
    let fake = FakeAcpAgent::new()
        .with_auth_methods(claude_methods())
        .with_status_for_env(|_| {
            Some(json!({
                "state": "authenticated",
                "accounts": [{ "label": "Claude Max", "active": true, "_meta": { "claudeCode": { "kind": "account" } } }],
            }))
        });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    f.host.secrets().insert("anthropic-api-key", API_KEY);
    login::remember(&f.ctx(), API_KEY_LOGIN).unwrap();
    let status = f.agent.status(&f.ctx()).unwrap();
    let AuthStatus::SignedOut {
        reason: Some(reason),
        methods,
    } = &status.auth
    else {
        panic!("{:?}", status.auth);
    };
    assert!(reason.contains("Anthropic API key"), "{reason}");
    assert!(reason.contains("Claude Max"), "{reason}");
    assert_eq!(methods.len(), 5);
    // The key and the method stay, so signing in again or out still knows what Bruk made.
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(API_KEY_LOGIN));
    assert_eq!(
        f.host.secrets().value("anthropic-api-key").as_deref(),
        Some(API_KEY)
    );
}

/// A session Claude won't start, as claude-agent-acp 0.114.0 answers it.
fn refusing_to_start(reason: &str, message: &str) -> FakeAcpAgent {
    FakeAcpAgent::new().failing_opens(
        -32000,
        format!("Authentication required: {message}"),
        Some(json!({ "startupFailureReason": reason })),
    )
}

#[test]
fn a_session_refused_for_its_organisation_fails_with_claudes_message_not_as_a_sign_in() {
    for reason in ["org_pin_mismatch", "org_config_refused"] {
        let f = Fixture::on(
            "macos",
            refusing_to_start(reason, "This Mac is pinned to the Acme organization."),
        );
        f.install(VERSION);
        let opened = f.agent.open_session(
            &f.ctx(),
            f.request(SandboxMode::WorkspaceWrite),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        );
        match opened {
            Err(AgentError::Other { message }) => {
                assert_eq!(message, "This Mac is pinned to the Acme organization.");
            }
            Err(other) => panic!("{reason}: expected an error, got {other:?}"),
            Ok(_) => panic!("{reason}: the session opened"),
        }
    }

    // A gateway that wants signing in is a sign-in.
    let f = Fixture::on(
        "macos",
        refusing_to_start("gateway_signin_required", "Sign in to your gateway."),
    );
    f.install(VERSION);
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(
        matches!(&opened, Err(AgentError::AuthRequired { .. })),
        "{:?}",
        opened.err()
    );
}

#[test]
fn cloud_credentials_that_fail_mid_turn_need_signing_in() {
    // Claude ends the turn as claude-agent-acp 0.114.0 does when Bedrock or Vertex refuses the
    // credentials: an internal error, not ACP's auth error.
    let fake = FakeAcpAgent::new().on_prompt(|_| {
        FakeTurnEnd::failing(
            -32603,
            "Internal error: Could not load credentials from any providers",
        )
        .with_error_data(json!({ "errorKind": "cloud_credential_error" }))
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let failed = session.prompt(PromptRequest::text("go"), &CancelToken::new());
    assert_eq!(
        failed.err(),
        Some(AgentError::AuthRequired {
            message: "Could not load credentials from any providers".into()
        })
    );
    session.close().unwrap();
}

#[test]
fn network_requests_name_their_host() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        let chosen = turn.request_permission(
            json!({
                "toolCallId": "net-1", "title": "Network access to registry.npmjs.org",
                "kind": "other", "rawInput": { "host": "registry.npmjs.org" },
            }),
            json!([
                { "optionId": "allow", "name": "Yes", "kind": "allow_once" },
                { "optionId": "reject", "name": "No", "kind": "reject_once" },
            ]),
        );
        turn.message(&format!("chose {}", chosen.unwrap_or_default()));
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::allowing_once());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    session
        .prompt(PromptRequest::text("install"), &CancelToken::new())
        .unwrap();
    let requests = callbacks.permission_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].kind, ToolKind::Other);
    assert_eq!(
        requests[0].network_host.as_deref(),
        Some("registry.npmjs.org")
    );
    assert!(!requests[0].escapes_sandbox);
    session.close().unwrap();
}

#[test]
fn the_agents_tool_lists_reach_claudes_settings_and_its_requests_name_their_tool() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        // claude-agent-acp names the tool on the tool call, and carries that over to the request.
        let meta = json!({ "claudeCode": { "toolName": "Bash" } });
        turn.tool_call(json!({
            "toolCallId": "t1", "title": "git push", "kind": "execute", "status": "pending",
            "rawInput": { "command": "git push" }, "_meta": meta,
        }));
        let chosen = turn.request_permission(
            json!({ "toolCallId": "t1", "title": "git push", "_meta": meta }),
            json!([
                { "optionId": "allow", "name": "Yes", "kind": "allow_once" },
                { "optionId": "reject", "name": "No", "kind": "reject_once" },
            ]),
        );
        turn.message(&format!("chose {}", chosen.unwrap_or_default()));
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_tool_policy(ToolPolicy::new(
            ["Read", "Grep", "Bash(git:*)", "Edit(src/**)"],
            ["Bash(git push:*)"],
        ));
    let session = f.open(request, &callbacks);

    // Claude takes the deny rules, and the built-in tools the allow list says nothing about, so
    // tools that don't ask first are covered too; `Edit` covers `Write` and `NotebookEdit`, as
    // Claude's own rules do. Only some commands are allowed, so each asks, and the session runs in
    // `default`, where `mkdir` and the like ask too.
    let new = &f.fake.received("session/new")[0];
    let settings = &new["_meta"]["claudeCode"]["options"]["settings"];
    assert_eq!(
        f.fake.session_option(session.session_id(), "mode"),
        Some(json!("default"))
    );
    assert_eq!(
        settings["permissions"]["deny"],
        json!([
            "Bash(git push:*)",
            "Monitor(git push:*)",
            "Glob",
            "WebFetch",
            "WebSearch",
            "Agent",
            "Task",
            "Workflow",
            "ListAgents",
            "SendMessage",
            "ScheduleWakeup"
        ])
    );
    assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);
    // What Bruk can't hold Claude to is said when the session starts.
    let warnings: Vec<String> = callbacks
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::Warning { message } => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        matches!(&warnings[..], [warning] if warning.contains("`Edit(src/**)`") && warning.contains("whole tool")),
        "{warnings:?}"
    );

    session
        .prompt(PromptRequest::text("push it"), &CancelToken::new())
        .unwrap();
    let requests = callbacks.permission_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].tool_name.as_deref(), Some("Bash"));
    assert_eq!(requests[0].kind, ToolKind::Execute);
    assert_eq!(requests[0].command.as_deref(), Some("git push"));
    session.close().unwrap();

    // A session without tool lists keeps the rules that apply to every session.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    let new = &f.fake.received("session/new")[1];
    assert_eq!(
        new["_meta"]["claudeCode"]["options"]["settings"]["permissions"],
        json!({ "deny": ["Agent", "Task", "Workflow", "ListAgents", "SendMessage", "ScheduleWakeup"] })
    );
    assert!(
        callbacks
            .events()
            .iter()
            .all(|event| !matches!(event, AgentEvent::Warning { .. }))
    );
    session.close().unwrap();
}

#[test]
fn notes_steer_the_running_turn() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        let note = turn.wait_for_steering(WAIT).unwrap_or_default();
        turn.message(&format!("Noted: {note}"));
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::on("macos", fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    let turn = {
        let session = session.clone();
        thread::spawn(move || session.prompt(PromptRequest::text("go"), &CancelToken::new()))
    };
    assert!(f.fake.wait_for("session/prompt", 1, WAIT));
    session.steer("use the staging database").unwrap();
    turn.join().unwrap().unwrap();
    assert_eq!(callbacks.message_text(), "Noted: use the staging database");
    assert_eq!(f.fake.received("_session/steering").len(), 1);
    session.close().unwrap();
}

#[test]
fn mcp_servers_claude_reports_connected_are_ready() {
    let f = Fixture::on("macos", FakeAcpAgent::new().with_ready_mcp_server("docs"));
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_mcp_server(McpServerConfig::new(
            "docs",
            McpServerTransport::Http {
                url: "https://docs.example.com/mcp".into(),
                headers: Default::default(),
            },
        ));
    let session = f.open(request, &callbacks);
    let statuses: Vec<(String, McpServerState)> = callbacks
        .events()
        .iter()
        .filter_map(|event| match event {
            AgentEvent::McpServerStatus {
                server_name, state, ..
            } => Some((server_name.clone(), *state)),
            _ => None,
        })
        .collect();
    assert_eq!(statuses, [("docs".to_owned(), McpServerState::Ready)]);
    assert!(
        !callbacks
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::Warning { .. })),
        "the report isn't a warning too"
    );
    session.close().unwrap();
}

#[test]
fn mcp_servers_that_fail_to_start_are_reported() {
    let f = Fixture::on("macos", FakeAcpAgent::new().with_mcp_notice("linear"));
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_mcp_server(McpServerConfig::new(
            "linear",
            McpServerTransport::Stdio {
                command: "linear-mcp".into(),
                args: Vec::new(),
                env: Default::default(),
            },
        ));
    let session = f.open(request, &callbacks);
    let new = &f.fake.received("session/new")[0];
    assert_eq!(new["mcpServers"][0]["name"], "linear");
    assert!(callbacks.events().iter().any(|event| matches!(
        event,
        AgentEvent::McpServerStatus { server_name, state: McpServerState::Failed, .. }
            if server_name == "linear"
    )));
    session.close().unwrap();
}

#[test]
fn a_fresh_profile_has_a_separate_claude_config_and_no_ambient_cloud_account() {
    use factory_module_api::ProviderLogins;
    let f = Fixture::on(
        "macos",
        FakeAcpAgent::new().with_auth_methods(claude_methods()),
    );
    f.install(VERSION);
    let context = |policy| {
        let ctx = f.ctx();
        ModuleContext::new(
            ctx.module_id().clone(),
            ctx.host().clone().with_provider_logins(policy),
            ctx.services().clone(),
        )
    };
    let isolated = context(ProviderLogins::Isolated);
    assert!(f.agent.status(&isolated).unwrap().auth.is_signed_out());
    assert!(f.agent.sign_out(&isolated).is_err());
    assert!(f.fake.spawned().is_empty());
    let fresh = context(ProviderLogins::Private);
    let status = f.agent.status(&fresh).unwrap();
    assert!(status.auth.methods().iter().any(|m| {
        m.id == API_KEY_LOGIN
            && m.description
                .as_deref()
                .is_some_and(|s| s.contains("in memory"))
    }));
    assert_eq!(
        f.adapter_spec(0).env[home::CONFIG_DIR_ENV],
        f.config_dir().canonicalize().unwrap().display().to_string()
    );
    assert!(
        f.adapter_spec(0)
            .required_env
            .iter()
            .any(|key| key == home::CONFIG_DIR_ENV)
    );
    for method in [BEDROCK_LOGIN, VERTEX_LOGIN] {
        assert!(status.auth.methods().iter().all(|m| m.id != method));
        assert!(matches!(
            f.agent.sign_in(
                &fresh,
                SignInRequest::new(method),
                &RecordingAuthEvents::new(),
                &CancelToken::new()
            ),
            Err(ModuleError::Denied { .. })
        ));
    }
}

#[cfg(unix)]
#[test]
fn claude_refuses_a_link_to_another_profiles_configuration() {
    let f = Fixture::new();
    f.install(VERSION);
    let sibling = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(sibling.path(), f.config_dir()).unwrap();
    assert!(f.agent.sign_out(&f.ctx()).is_err());
    assert!(f.fake.spawned().is_empty());
    assert_eq!(sibling.path().read_dir().unwrap().count(), 0);
}

#[test]
fn cloud_logins_reject_project_credentials_and_keep_their_selected_method() {
    let f = cloud_fixture();
    let dir = f.workspace.path().join(".claude");
    fs::create_dir_all(&dir).unwrap();
    for (method, key) in [
        (BEDROCK_LOGIN, "AWS_PROFILE"),
        (BEDROCK_LOGIN, "AWS_ACCESS_KEY_ID"),
        (VERTEX_LOGIN, "GOOGLE_APPLICATION_CREDENTIALS"),
    ] {
        assert!(
            f.agent
                .descriptor()
                .account_method(method)
                .unwrap()
                .login_environment
                .iter()
                .any(|name| name == key)
        );
        login::remember(&f.ctx(), method).unwrap();
        fs::write(
            dir.join("settings.json"),
            json!({"env":{(key):"secret-value"}}).to_string(),
        )
        .unwrap();
        let opened = f.agent.open_session(
            &f.ctx(),
            f.request(SandboxMode::FullAccess),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        );
        assert!(
            matches!(opened,Err(AgentError::AuthRequired{message}) if message.contains("settings.json") && !message.contains("secret-value"))
        );
    }
    login::remember(&f.ctx(), SUBSCRIPTION_LOGIN).unwrap();
    f.fake.set_signed_in(false);
    assert!(f.agent.status(&f.ctx()).unwrap().auth.is_signed_out());
    assert_eq!(login::method(&f.ctx()).as_deref(), Some(SUBSCRIPTION_LOGIN));
}

#[test]
fn a_different_subscription_cannot_reopen_the_original_conversation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let changed = Arc::new(AtomicBool::new(false));
    let flag = changed.clone();
    let f = Fixture::on("macos", FakeAcpAgent::new().with_status_for_env(move |_| {
        let email = if flag.load(Ordering::Relaxed) { "other@example.test" } else { "original@example.test" };
        Some(json!({"state":"authenticated","accounts":[{"label":"Subscription","email":email,"active":true}]}))
    }));
    f.install(VERSION);
    let account = factory_module_api::agent::AccountRef::new(
        &factory_module_api::AgentProviderId::from_static("claude"),
        "claude",
    )
    .unwrap();
    let ctx = f.ctx().with_account(account, false);
    login::remember(&ctx, SUBSCRIPTION_LOGIN).unwrap();
    let open = |request| {
        f.agent.open_session(
            &ctx,
            request,
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        )
    };
    let first = open(f.request(SandboxMode::FullAccess)).unwrap();
    let mut retry = f.request(SandboxMode::FullAccess);
    retry.resume_session_id = Some(first.session_id().to_owned());
    first.close().unwrap();
    changed.store(true, Ordering::Relaxed);
    assert!(f.agent.status(&ctx).unwrap().auth.is_signed_out());
    // A failed browser reconnect may have saved a different login in
    // Claude itself while Bruk has no successful method to remember.
    login::forget(&ctx, "sign_out");
    assert!(matches!(open(retry), Err(AgentError::AuthRequired { .. })));
    assert!(f.fake.received("session/resume").is_empty());
    assert!(f.agent.status(&ctx).unwrap().auth.is_signed_out());
}

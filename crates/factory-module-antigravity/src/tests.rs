//! The module against a fake ACP agent and, optionally, the real Antigravity CLI.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use factory_acp::{
    install::InstalledVersion,
    sign_in::antigravity::{AGENT_PLATFORM, API_KEY, ENTERPRISE_LOGIN, GOOGLE_LOGIN},
    testing::{AuthBehavior, FakeAcpAgent, FakeTurn, FakeTurnEnd},
};
use factory_module_api::{
    CancelToken, Capability, HostInfo, Module, ModuleContext,
    agent::{
        AgentError, AgentEvent, AgentProvider, AgentSession, AuthEvent, AuthStatus,
        McpServerConfig, McpServerState, McpServerTransport, PromptRequest, SandboxMode,
        SessionStartRequest, SignInRequest, StopReason, ToolPolicy,
    },
    services::{ProcessEnvMode, ProcessSpec, SessionEnvToken, SettingsScope},
    settings::{FieldKind, SelectChoice, SettingsSchema},
    testing::{RecordingAuthEvents, RecordingSessionCallbacks, TestHost},
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{AntigravityAgent, AntigravityModule, MODULE_ID, NETWORK_HOSTS, PROVIDER_ID, home};

const WAIT: Duration = Duration::from_secs(10);
const SERVER: &str = "antigravity";
const VERSION: &str = "1.5.27";
const GOOGLE_URL: &str = "https://accounts.google.com/o/oauth2/auth?client_id=agy&state=1";
const MCP_FAILURE: &str = "The MCP server 'broken' failed to initialize: broken_mcp: connection closed: calling \"initialize\": EOF. Fix the MCP server, or remove it from your configuration and start a new session, to continue.";

/// Capabilities advertised by agy acp 1.5.27.
fn antigravity_capabilities() -> Value {
    json!({
        "loadSession": true,
        "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
        "mcpCapabilities": { "http": true },
        "sessionCapabilities": { "close": {}, "resume": {}, "additionalDirectories": {}, "list": {} },
        "auth": { "logout": {} },
        "_meta": { "antigravity": { "tier": true, "systemPrompt": { "append": true } } },
    })
}

fn antigravity_methods() -> Value {
    json!([
        { "id": GOOGLE_LOGIN, "name": "Sign in with Google" },
        { "id": ENTERPRISE_LOGIN, "name": "Gemini Enterprise" },
        { "id": API_KEY, "name": "Gemini API key" },
        { "id": AGENT_PLATFORM, "name": "Agent Platform" },
    ])
}

/// The options a new session offers: the model family, its thinking level, and the mode.
fn antigravity_options() -> Value {
    let select = |id: &str, category: &str, current: &str, values: &[&str]| {
        json!({
            "id": id, "name": id, "type": "select", "category": category, "currentValue": current,
            "options": values.iter().map(|value| json!({ "value": value, "name": value })).collect::<Vec<_>>(),
        })
    };
    json!([
        select(
            "model",
            "model",
            "gemini-3.8-flash",
            &["gemini-3.8-flash", "gemini-4-neon"]
        ),
        select(
            "thought_level",
            "thought_level",
            "high",
            &["low", "medium", "high", "extra_high"]
        ),
        select(
            "mode",
            "mode",
            "default",
            &["default", "accept-edits", "plan"]
        ),
    ])
}

fn stdio(name: &str) -> McpServerConfig {
    McpServerConfig::new(
        name,
        McpServerTransport::Stdio {
            command: "npx".to_owned(),
            args: vec![format!("{name}-mcp")],
            env: Default::default(),
        },
    )
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_slice(
        &fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display())),
    )
    .unwrap()
}

struct Fixture {
    _dir: TempDir,
    workspace: TempDir,
    host: TestHost,
    agent: AntigravityAgent,
    fake: FakeAcpAgent,
}

impl Fixture {
    fn new() -> Self {
        Self::with(FakeAcpAgent::new())
    }

    fn with(fake: FakeAcpAgent) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = TestHost::for_module(&AntigravityModule::new(), dir.path()).with_host_info(
            HostInfo::new("0.0.0-test")
                .with_provider_logins(factory_module_api::ProviderLogins::Shared)
                .with_os("macos"),
        );
        let fake = fake
            .with_capabilities(antigravity_capabilities())
            .with_auth_methods(antigravity_methods())
            .with_config_options(antigravity_options());
        Self {
            _dir: dir,
            workspace: tempfile::tempdir().unwrap(),
            host,
            agent: AntigravityAgent::new(),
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
        fs::write(staged.path().join(SERVER), "#!/bin/sh\n").unwrap();
        let state = store
            .commit(&ctx, staged, InstalledVersion::new(version, SERVER))
            .unwrap();
        assert_eq!(state.current.as_deref(), Some(version));
        store.version_dir(&ctx, version).unwrap().join(SERVER)
    }

    /// The private `GEMINI_HOME`, as the module names it.
    fn home(&self) -> PathBuf {
        self.ctx()
            .storage()
            .data_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join(home::HOME_DIR)
    }

    fn settings_file(&self) -> PathBuf {
        self.home().join(home::ACP_DIR).join(home::SETTINGS_FILE)
    }

    fn trust_file(&self) -> PathBuf {
        self.home().join("antigravity-acp/trusted_workspaces.json")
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

    /// The spec of the `n`th process started, of those that ran the server.
    fn server_spec(&self, n: usize) -> ProcessSpec {
        self.fake
            .spawned()
            .into_iter()
            .filter(|spec| spec.program.ends_with(SERVER) || spec.program.ends_with("sandbox-exec"))
            .nth(n)
            .expect("the server was started")
    }

    /// Signs in with Google, as the settings page does.
    fn sign_in_with_google(&self) -> AuthStatus {
        self.agent
            .sign_in(
                &self.ctx(),
                SignInRequest::new(GOOGLE_LOGIN),
                &RecordingAuthEvents::new(),
                &CancelToken::new(),
            )
            .expect("the sign-in works")
    }

    fn config_set(&self) -> Vec<(String, Value)> {
        self.fake
            .received("session/set_config_option")
            .into_iter()
            .map(|params| {
                (
                    params["configId"].as_str().unwrap().to_owned(),
                    params["value"].clone(),
                )
            })
            .collect()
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

fn method_ids(status: &AuthStatus) -> Vec<String> {
    status
        .methods()
        .iter()
        .map(|method| method.id.clone())
        .collect()
}

#[test]
fn the_module_loads_with_only_what_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let module = AntigravityModule::new();
    let manifest = module.manifest();
    manifest.validate().unwrap();
    assert_eq!(manifest.id.as_str(), MODULE_ID);
    assert_eq!(
        manifest.capabilities,
        [
            Capability::process(),
            Capability::Storage,
            // The settings page holds the Google Cloud project for Enterprise sign-ins.
            Capability::Settings,
            Capability::network(NETWORK_HOSTS.iter().copied()),
        ]
    );
    for host in [crate::release::HOST, "storage.googleapis.com"] {
        assert!(NETWORK_HOSTS.contains(&host), "{host}");
    }
    let host = TestHost::for_module(&module, dir.path());
    let providers = host.load(&module).unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].descriptor().id.as_str(), PROVIDER_ID);
    module.shutdown().unwrap();
}

#[test]
fn the_descriptor_says_what_antigravity_does_and_doesnt() {
    let descriptor = AntigravityAgent::new().descriptor();
    let caps = &descriptor.capabilities;
    assert!(caps.supports_session_load && caps.supports_cancel && caps.supports_context_window);
    assert!(caps.supports_mcp_stdio && caps.supports_mcp_http && !caps.supports_mcp_sse);
    assert!(caps.supports_sign_out && caps.supports_version_pinning && caps.supports_rollback);
    // Signing out signs out every app that runs the server, whatever the status can tell.
    assert!(caps.machine_wide_login);
    // No steering, and no cost: its tokens count, with no cost.
    assert!(!caps.supports_steering && !caps.supports_cost_reporting);
    // No command sandbox and no read-only mode: the host runs read-only sessions in a throwaway
    // copy, or checks them itself.
    assert!(!caps.supports_command_sandbox && !caps.enforces_read_only);
    assert!(!caps.refusal_cancels_turn);
    assert!(caps.prompt.images && caps.prompt.audio && caps.prompt.embedded_resources);
    assert!(caps.prompt.additional_directories);

    assert!(descriptor.side_effects.git_exclude_paths.is_empty());
    assert!(
        descriptor
            .caveats
            .iter()
            .any(|notice| notice.id == "shared-login")
    );
}

#[test]
fn the_settings_page_is_valid_and_leaves_the_defaults_to_antigravity() {
    let f = Fixture::new();
    let schema = f.agent.settings_schema(&f.ctx()).unwrap();
    schema.validate().unwrap();
    let defaults = schema.defaults();
    assert!(schema.check_values(&defaults).is_empty());
    assert!(schema.session_options(&defaults).is_empty());
    assert_eq!(
        schema.field("model").unwrap().session_option_key.as_deref(),
        Some("model")
    );
    assert_eq!(
        schema
            .field("thinking_level")
            .unwrap()
            .session_option_key
            .as_deref(),
        Some("reasoning_effort")
    );
    assert!(
        schema.field("mode").is_none(),
        "the sandbox mode decides the mode"
    );
    let chosen = [
        ("model".to_owned(), json!("gemini-4-neon")),
        ("thought_level".to_owned(), json!("extra_high")),
    ]
    .into_iter()
    .collect();
    assert!(schema.check_values(&chosen).is_empty());

    let shown = serde_json::to_string(&schema).unwrap();
    assert!(shown.contains(&f.home().display().to_string()), "{shown}");
}

/// The models and thinking levels follow what the session's options offer for each sign-in
/// (BRUK-138): with a Google login the levels run to `max` with `xhigh`, with an API key they're
/// the fixed list with `extra_high`. Once a method is set, the check reads them from a session,
/// the status and the settings page offer them, and a step's level goes as the session's option
/// writes it. Before, the fixed lists stand in.
#[test]
fn the_thinking_levels_follow_the_sessions_option_for_each_sign_in() {
    let select = |id: &str, category: &str, values: &[&str]| {
        json!({
            "id": id, "name": id, "type": "select", "category": category, "currentValue": values[0],
            "options": values.iter().map(|value| json!({ "value": value, "name": value })).collect::<Vec<_>>(),
        })
    };
    let google = (
        GOOGLE_LOGIN,
        &["gemini-5-flash", "gemini-3.6-flash"][..],
        &["low", "medium", "high", "xhigh", "max"][..],
        "extra_high",
        "xhigh",
    );
    let api_key = (
        API_KEY,
        &["gemini-3.8-flash", "gemini-3.6-flash"][..],
        &["low", "medium", "high", "extra_high"][..],
        "xhigh",
        "extra_high",
    );
    for (method, models, levels, wanted, sent) in [google, api_key] {
        let f = Fixture::new();
        f.install(VERSION);
        let _ = f.fake.clone().with_config_options(json!([
            select("model", "model", models),
            select("thinking_level", "thought_level", levels),
            select("mode", "mode", &["default", "yolo"]),
        ]));

        // No method, so no session starts: the fixed lists stand in.
        let status = f.agent.status(&f.ctx()).unwrap();
        assert!(f.fake.received("session/new").is_empty());
        assert!(values(&status.available_models).contains(&"gemini-3.6-flash".to_owned()));
        assert_eq!(
            values(&status.available_efforts),
            ["low", "medium", "high", "extra_high"]
        );

        fs::write(
            f.settings_file(),
            json!({ "auth": { "type": method } }).to_string(),
        )
        .unwrap();
        let status = f.agent.status(&f.ctx()).unwrap();
        assert_eq!(f.fake.received("session/new").len(), 1, "{method}");
        assert_eq!(values(&status.available_models), models, "{method}");
        assert_eq!(values(&status.available_efforts), levels, "{method}");
        let schema = f.agent.settings_schema(&f.ctx()).unwrap();
        schema.validate().unwrap();
        assert_eq!(field_values(&schema, "model"), models, "{method}");
        assert_eq!(field_values(&schema, "thinking_level"), levels, "{method}");

        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let session = f.open(
            f.request(SandboxMode::WorkspaceWrite)
                .with_reasoning_effort(wanted),
            &callbacks,
        );
        let set = f.config_set();
        assert!(
            set.contains(&("thinking_level".to_owned(), json!(sent))),
            "{method}: {set:?}"
        );
        session.close().unwrap();
    }
}

#[test]
fn a_pinned_standalone_server_cannot_start_a_cli_session() {
    let f = Fixture::new();
    let ctx = f.ctx();
    let legacy = factory_acp::install::VersionStore::new();
    let stage = legacy.stage(&ctx, "1.5.2").unwrap();
    fs::write(stage.path().join("agy_acp_server.par"), "#!/bin/sh\n").unwrap();
    legacy
        .commit(
            &ctx,
            stage,
            InstalledVersion::new("1.5.2", "agy_acp_server.par"),
        )
        .unwrap();
    legacy.pin(&ctx, Some("1.5.2")).unwrap();
    let status = f.agent.status(&f.ctx()).unwrap();
    assert_eq!(status.install.usable_version(), None);
    assert!(matches!(status.auth, AuthStatus::Unknown { .. }));
    assert!(!status.available_models.is_empty());

    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(matches!(opened, Err(AgentError::NotInstalled { .. })));
    assert!(f.fake.spawned().is_empty());
}

#[test]
fn sessions_run_in_a_private_home_with_bruks_instructions_in_the_meta() {
    let f = Fixture::new();
    let program = f.install(VERSION);
    fs::write(f.workspace.path().join("GEMINI.md"), "Use tabs.").unwrap();

    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_system_instructions("You are the triage step.")
        .with_model("gemini-4-neon")
        .with_reasoning_effort("xhigh")
        .with_mcp_server(stdio("linear"));
    let session = f.open(request, &callbacks);

    // The process: Bruk's GEMINI_HOME (or nothing), the session's environment, and none of the
    // variables that would undo the isolation.
    let spec = f.server_spec(0);
    assert_eq!(spec.program, Path::new("/usr/bin/sandbox-exec"));
    assert_eq!(spec.args[2], program.to_str().unwrap());
    assert_eq!(spec.args[3..5], ["acp", "--gemini-dir"]);
    assert_eq!(Path::new(&spec.args[5]), f.home());
    assert_eq!(spec.args[6..], ["--process-per-session"]);
    assert_eq!(spec.current_dir.as_deref(), Some(f.workspace.path()));
    assert_eq!(
        spec.env_mode,
        ProcessEnvMode::Session(SessionEnvToken::new("run-1/step-1"))
    );
    assert_eq!(spec.env["GEMINI_HOME"], f.home().display().to_string());
    assert!(spec.required_env.iter().any(|name| name == "GEMINI_HOME"));
    assert_eq!(spec.env["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
    for name in home::REMOVED_ENV {
        assert!(spec.removes_var(name), "{name}");
    }
    assert!(!spec.env.contains_key("HOME"), "HOME stays the user's");
    // No browser to open, should a login it can't refresh make it start a Google sign-in.
    assert_eq!(spec.env["BROWSER"], "/usr/bin/true");
    assert!(spec.required_env.iter().any(|name| name == "BROWSER"));

    // `session/new`: Bruk's instructions where the server reads them, not ACP's `systemPrompt`,
    // and not the repository's GEMINI.md, which the server loads itself; and the session's MCP
    // servers, which it would never read from the repository.
    let new = &f.fake.received("session/new")[0];
    assert!(new.get("systemPrompt").is_none());
    let append = new["_meta"]["antigravity"]["systemPrompt"]["append"]
        .as_str()
        .unwrap();
    assert!(append.contains("You are the triage step."), "{append}");
    assert!(!append.contains("Use tabs."), "{append}");
    assert_eq!(new["mcpServers"][0]["name"], "linear");

    // Then the mode, the model and the thinking level, in Antigravity's words.
    let set = f.config_set();
    for wanted in [
        ("mode", json!("default")),
        ("model", json!("gemini-4-neon")),
        ("thought_level", json!("extra_high")),
    ] {
        assert!(
            set.contains(&(wanted.0.to_owned(), wanted.1.clone())),
            "{wanted:?} not in {set:?}"
        );
    }
    // Bruk controls approval policy throughout the session.
    let mode = session
        .config_options()
        .into_iter()
        .find(|option| option.id == "mode")
        .unwrap();
    let modes: Vec<_> = mode
        .choices
        .iter()
        .map(|choice| choice.value.as_str())
        .collect();
    assert_eq!(modes, ["default"]);

    assert!(!f.trust_file().exists());

    session
        .prompt(PromptRequest::text("hello"), &CancelToken::new())
        .unwrap();
    assert_eq!(callbacks.message_text(), "You said: hello");
    session.close().unwrap();
}

#[test]
fn each_sandbox_mode_runs_in_the_mode_that_asks_about_what_bruk_decides() {
    let f = Fixture::new();
    f.install(VERSION);
    for (i, mode) in [
        SandboxMode::ReadOnly,
        SandboxMode::WorkspaceWrite,
        SandboxMode::FullAccess,
    ]
    .into_iter()
    .enumerate()
    {
        let session = f.open(f.request(mode), &Arc::new(RecordingSessionCallbacks::new()));
        assert_eq!(
            f.fake.session_option(session.session_id(), "mode"),
            Some(json!("default")),
            "{mode:?}"
        );
        assert_eq!(
            f.server_spec(i)
                .args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions"),
            mode == SandboxMode::FullAccess
        );
        session.close().unwrap();
    }
}

#[test]
fn every_command_antigravity_asks_to_run_is_a_sandbox_escape() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        let options = json!([
            { "optionId": "allow_always", "name": "Allow always", "kind": "allow_always" },
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "deny", "name": "Deny", "kind": "reject_once" },
        ]);
        turn.request_permission(
            json!({
                "toolCallId": "c1", "title": "npm test", "kind": "execute",
                "rawInput": { "command": "npm test" },
            }),
            options.clone(),
        );
        turn.request_permission(
            json!({ "toolCallId": "e1", "title": "Edit README.md", "kind": "edit" }),
            options,
        );
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    let requests = callbacks.permission_requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    // It has no command sandbox, so the project's sandbox-escape policy decides each command.
    assert!(requests[0].escapes_sandbox);
    assert!(!requests[1].escapes_sandbox);
    session.close().unwrap();
}

#[test]
fn turns_report_their_tokens_with_each_counted_once() {
    // A prompt's answer as `antigravity-acp` 1.5.2 gives it: total, input, output, thought,
    // cached-read and cached-write tokens. Its input leaves out the 200 tokens read from the cache
    // and its output holds the 200 thinking tokens. No cost, and never any cache writes.
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        turn.context(12_000, 1_048_576);
        FakeTurnEnd::end_turn().with_usage(json!({
            "totalTokens": 1100, "inputTokens": 600, "outputTokens": 300,
            "thoughtTokens": 200, "cachedReadTokens": 200, "cachedWriteTokens": 0,
        }))
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    let usage = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap()
        .usage
        .unwrap();
    session.close().unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens,
            usage.output_tokens,
            usage.reasoning_tokens
        ),
        (600, 200, 0, 100, 200)
    );
    assert_eq!(usage.total_tokens(), 1100);
    // No cost: Antigravity doesn't say, and the host keeps no price list.
    assert_eq!(usage.cost_micros, None);
    assert_eq!(usage.model.as_deref(), Some("gemini-3.8-flash"));
    assert_eq!(usage.context_window_tokens, Some(1_048_576));
}

#[test]
fn a_new_session_says_which_of_the_agents_tool_lists_antigravity_cant_be_held_to() {
    let f = Fixture::new();
    f.install(VERSION);
    let warnings = |mode: SandboxMode| {
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let lists = ToolPolicy::new(
            ["Read", "Glob", "Grep", "mcp__broken__read"],
            Vec::<String>::new(),
        );
        let request = f
            .request(mode)
            .with_tool_policy(lists)
            .with_mcp_server(stdio("broken"));
        f.open(request, &callbacks).close().unwrap();
        callbacks
            .events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } if message.starts_with("Bruk can't hold") => {
                    Some(message)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // Edits and commands ask first in `default`, so the host refuses those by kind, and MCP tools
    // ask naming the tool, so the host applies rules about some of a server's tools; web tools are
    // out of its reach.
    let [write] = &warnings(SandboxMode::WorkspaceWrite)[..] else {
        panic!("one warning");
    };
    assert!(write.contains("`WebFetch` and `WebSearch`"), "{write}");
    assert!(!write.contains("`Bash`"), "{write}");
    assert!(!write.contains("`mcp__broken__read`"), "{write}");
    // Full access skips permission requests, including requests for MCP tools.
    let [full] = &warnings(SandboxMode::FullAccess)[..] else {
        panic!("one warning");
    };
    assert!(full.contains("`Bash`, `Edit`"), "{full}");
    assert!(
        full.contains("Antigravity doesn't ask before using MCP tools, so Bruk can't apply `mcp__broken__read`."),
        "{full}"
    );
}

#[test]
fn reopened_sessions_get_their_mcp_servers_and_instructions_again() {
    let f = Fixture::new();
    f.install(VERSION);
    let request = || {
        f.request(SandboxMode::WorkspaceWrite)
            .with_system_instructions("Chat with the user.")
            .with_mcp_server(stdio("linear"))
    };
    let session = f.open(request(), &Arc::new(RecordingSessionCallbacks::new()));
    let session_id = session.session_id().to_owned();
    session.close().unwrap();

    for (replay, method) in [(false, "session/resume"), (true, "session/load")] {
        let reopened = f.open(
            request()
                .with_resume_session_id(session_id.clone())
                .with_replay_history(replay),
            &Arc::new(RecordingSessionCallbacks::new()),
        );
        let params = f.fake.received(method).pop().unwrap();
        assert_eq!(params["mcpServers"][0]["name"], "linear", "{method}");
        assert_eq!(
            params["_meta"]["antigravity"]["systemPrompt"]["append"], "Chat with the user.",
            "{method}"
        );
        reopened.close().unwrap();
    }
}

/// Exercise the profiles passed to the CLI, with two live sessions in the same folder.
#[cfg(target_os = "macos")]
#[test]
fn overlapping_sessions_keep_their_own_hook_policy_without_changing_checkout_trust() {
    use std::process::Command;
    let f = Fixture::new();
    f.install(VERSION);
    let checkout = tempfile::tempdir().unwrap();
    let attachments = tempfile::tempdir().unwrap();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let skill = f.workspace.path().join(".agents/skills/review/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "Review the change.").unwrap();
    let mut hooks = Vec::new();
    for dir in [f.workspace.path(), attachments.path()] {
        let file = dir.join(".agents/hooks.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{}").unwrap();
        hooks.push(file);
    }
    let legacy = json!({"trusted": [checkout.path()], "untrusted": []});
    fs::create_dir_all(f.trust_file().parent().unwrap()).unwrap();
    fs::write(f.trust_file(), legacy.to_string()).unwrap();
    let trusted = json!([checkout.path()]);
    fs::create_dir_all(f.settings_file().parent().unwrap()).unwrap();
    fs::write(
        f.settings_file(),
        json!({"trustedWorkspaces": trusted}).to_string(),
    )
    .unwrap();
    let request = |mode| {
        f.request(mode)
            .with_project_root(checkout.path())
            .with_additional_dir(attachments.path())
    };
    let can_read = |spec: &ProcessSpec, file: &Path| {
        Command::new(&spec.program)
            .args(&spec.args[..2])
            .arg("/bin/cat")
            .arg(file)
            .output()
            .unwrap()
            .status
            .success()
    };

    let writing = f.open(request(SandboxMode::WorkspaceWrite), &callbacks);
    for (idx, req) in [
        request(SandboxMode::WorkspaceWrite).with_repo_instructions(false),
        request(SandboxMode::ReadOnly).with_throwaway_copy(true),
        request(SandboxMode::ReadOnly).with_repo_instructions(false),
    ]
    .into_iter()
    .enumerate()
    {
        let include = req.include_repo_instructions;
        let restricted = f.open(req, &callbacks);
        assert!(can_read(&f.server_spec(0), &skill));
        assert_eq!(can_read(&f.server_spec(idx + 1), &skill), include);
        for file in &hooks {
            assert!(can_read(&f.server_spec(0), file));
            assert!(!can_read(&f.server_spec(idx + 1), file));
        }
        assert_eq!(read_json(f.trust_file()), legacy);
        assert_eq!(read_json(f.settings_file())["trustedWorkspaces"], trusted);
        restricted.close().unwrap();
        assert_eq!(read_json(f.trust_file()), legacy);
        assert_eq!(read_json(f.settings_file())["trustedWorkspaces"], trusted);
    }
    writing.close().unwrap();
    assert_eq!(read_json(f.settings_file())["trustedWorkspaces"], trusted);
    assert!(
        !f.home()
            .join(home::ACP_DIR)
            .join("trusted_workspaces.json")
            .exists()
    );
}

#[test]
fn a_server_that_fails_to_start_fails_the_turn_so_bruk_offers_to_start_without_it() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        // As the server does: the failure as a message of its own, then the turn ends normally.
        turn.message(MCP_FAILURE);
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_server(stdio("ok"))
            .with_mcp_server(stdio("broken")),
        &callbacks,
    );
    let result = session.prompt(PromptRequest::text("go"), &CancelToken::new());
    match result {
        Err(AgentError::McpServerFailed {
            server_name,
            message,
            blocks_session,
        }) => {
            assert_eq!(server_name, "broken");
            assert!(blocks_session);
            assert!(message.contains("failed to initialize"), "{message}");
        }
        other => panic!("expected the server's failure, got {other:?}"),
    }
    // The server's status, not part of the reply.
    assert_eq!(callbacks.message_text(), "");
    assert!(callbacks.events().iter().any(|event| matches!(
        event,
        AgentEvent::McpServerStatus { server_name, state: McpServerState::Failed, .. }
            if server_name == "broken"
    )));
    session.close().unwrap();
}

#[test]
fn an_old_failure_in_a_replayed_conversation_is_only_history() {
    let f = Fixture::new();
    f.install(VERSION);
    f.fake
        .add_session("sess-old", &[("user", "go"), ("agent", MCP_FAILURE)], 0.0);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_server(stdio("broken"))
            .with_resume_session_id("sess-old")
            .with_replay_history(true),
        &callbacks,
    );
    assert_eq!(f.fake.received("session/load").len(), 1);
    assert!(
        !callbacks
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::McpServerStatus { .. })),
        "{:?}",
        callbacks.events()
    );
    // The server started this time, so the turn runs.
    session
        .prompt(PromptRequest::text("again"), &CancelToken::new())
        .unwrap();
    assert!(callbacks.message_text().ends_with("You said: again"));
    session.close().unwrap();
}

#[test]
fn a_message_about_a_server_the_session_doesnt_have_is_just_a_message() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        turn.message(MCP_FAILURE);
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_server(stdio("ok")),
        &callbacks,
    );
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(callbacks.message_text(), MCP_FAILURE);
    session.close().unwrap();
}

#[test]
fn a_server_that_keeps_the_session_from_opening_is_named() {
    let f = Fixture::with(FakeAcpAgent::new().failing_mcp_server("broken"));
    f.install(VERSION);
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_server(stdio("broken")),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(
        matches!(
            &opened,
            Err(AgentError::McpServerFailed { server_name, blocks_session: true, .. })
                if server_name == "broken"
        ),
        "{:?}",
        opened.err()
    );
}

#[test]
fn signing_in_opens_the_google_page_and_sessions_then_start_with_that_method() {
    let fake = FakeAcpAgent::new().with_auth(GOOGLE_LOGIN, AuthBehavior::prints_url(GOOGLE_URL));
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.host
        .settings()
        .set_value(SettingsScope::Global, "gcp_project", " my-project ");

    // Before signing in: the methods the server offers, without the API key.
    let before = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(before, AuthStatus::SignedOut { .. }), "{before:?}");
    assert_eq!(
        method_ids(&before),
        [
            GOOGLE_LOGIN,
            ENTERPRISE_LOGIN,
            AGENT_PLATFORM,
            crate::agent::USE_CLI
        ]
    );
    // The status check ran in Bruk's home, with nothing from any project.
    let probe = f.server_spec(0);
    assert_eq!(probe.env_mode, ProcessEnvMode::Minimal);
    assert_eq!(probe.current_dir.as_deref(), Some(f.home().as_path()));
    assert_eq!(probe.env["GEMINI_HOME"], f.home().display().to_string());
    // It opens a session to read what sessions offer, should it be signed in, so it is kept from a
    // browser as a session is (BRUK-138).
    assert_eq!(probe.env["BROWSER"], "/usr/bin/true");

    let events = RecordingAuthEvents::new();
    let status = thread::scope(|scope| {
        // The server signs in once the page it printed has come through.
        scope.spawn(|| {
            events.wait_for_event(|event| matches!(event, AuthEvent::OpenUrl { .. }), WAIT);
            f.fake.release_auth();
        });
        f.agent.sign_in(
            &f.ctx(),
            SignInRequest::new(GOOGLE_LOGIN),
            &events,
            &CancelToken::new(),
        )
    })
    .unwrap();
    assert!(
        matches!(
            &status,
            AuthStatus::SignedIn { method_id: Some(method), shared_machine_wide: true, linked_login: false, .. }
                if method == GOOGLE_LOGIN
        ),
        "{status:?}"
    );
    // The server only prints the page, so Bruk opens it. Signing in is what a browser is for.
    assert_eq!(events.events(), [AuthEvent::open_url(GOOGLE_URL)]);
    assert!(!f.server_spec(1).env.contains_key("BROWSER"));
    assert_eq!(
        read_json(f.settings_file()),
        json!({ "auth": { "type": GOOGLE_LOGIN }, "gcp": { "project": "my-project" } })
    );
    // The server can't say whether the login still works, so a later check can't either, and
    // offers signing in again.
    let after = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(
        matches!(&after, AuthStatus::Unknown { reason, .. } if reason.contains("sign in again")),
        "{after:?}"
    );
    assert_eq!(
        method_ids(&after),
        [
            GOOGLE_LOGIN,
            ENTERPRISE_LOGIN,
            AGENT_PLATFORM,
            crate::agent::USE_CLI
        ]
    );

    // Signing out logs out (machine-wide) and forgets the method; the project stays.
    let out = f.agent.sign_out(&f.ctx()).unwrap();
    assert!(matches!(out, AuthStatus::SignedOut { .. }));
    assert_eq!(f.fake.received("logout").len(), 1);
    assert_eq!(
        read_json(f.settings_file()),
        json!({ "gcp": { "project": "my-project" } })
    );
    assert!(matches!(
        f.agent.status(&f.ctx()).unwrap().auth,
        AuthStatus::SignedOut { .. }
    ));
}

#[test]
fn a_server_that_answers_auth_status_decides_whether_it_is_signed_in() {
    let f =
        Fixture::with(FakeAcpAgent::new().with_capabilities(json!({ "auth": { "status": {} } })));
    f.install(VERSION);
    f.sign_in_with_google();
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(
        matches!(&status, AuthStatus::SignedIn { method_id: Some(method), shared_machine_wide: true, .. } if method == GOOGLE_LOGIN),
        "{status:?}"
    );
    assert!(!f.fake.received("auth/status").is_empty());

    // Signed out in another app that runs the server: `settings.json` still names the method,
    // but the server says.
    f.fake.set_signed_in(false);
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);
}

#[test]
fn a_session_that_finds_the_login_gone_says_to_sign_in_again_and_the_status_follows() {
    let f = Fixture::with(FakeAcpAgent::new().requiring_auth());
    f.install(VERSION);
    f.host
        .settings()
        .set_value(SettingsScope::Global, "gcp_project", "my-project");
    f.sign_in_with_google();
    let open = || {
        f.agent.open_session(
            &f.ctx(),
            f.request(SandboxMode::WorkspaceWrite),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        )
    };

    // Signed out in another app that runs the server (or revoked, or deleted).
    f.fake.set_signed_in(false);
    match open() {
        Err(AgentError::AuthRequired { message }) => {
            assert!(
                message.starts_with("Antigravity is no longer signed in"),
                "{message}"
            );
            assert!(
                message.contains("Sign in again in Settings › Providers › Antigravity."),
                "{message}"
            );
        }
        Err(other) => panic!("expected a sign-in error, got {other:?}"),
        Ok(_) => panic!("the session opened without a login"),
    }
    // Bruk forgot the method, so the status says signed out and offers the methods again; the
    // project stays.
    assert_eq!(
        read_json(f.settings_file()),
        json!({ "gcp": { "project": "my-project" } })
    );
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");
    assert_eq!(
        method_ids(&status),
        [
            GOOGLE_LOGIN,
            ENTERPRISE_LOGIN,
            AGENT_PLATFORM,
            crate::agent::USE_CLI
        ]
    );

    // Until someone signs in again, sessions say it isn't signed in, and where to sign in.
    match open() {
        Err(AgentError::AuthRequired { message }) => {
            assert!(
                message.starts_with("Antigravity isn't signed in"),
                "{message}"
            );
            assert!(
                message.contains("Settings › Providers › Antigravity"),
                "{message}"
            );
        }
        Err(other) => panic!("expected a sign-in error, got {other:?}"),
        Ok(_) => panic!("the session opened without a login"),
    }
    f.sign_in_with_google();
    open().expect("the session opens").close().unwrap();
}

#[test]
fn a_turn_that_finds_the_login_gone_says_to_sign_in_again_and_the_status_follows() {
    let f = Fixture::with(FakeAcpAgent::new().requiring_auth());
    f.install(VERSION);
    f.sign_in_with_google();
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );

    f.fake.set_signed_in(false);
    match session.prompt(PromptRequest::text("go"), &CancelToken::new()) {
        Err(AgentError::AuthRequired { message }) => {
            assert!(
                message.starts_with("Antigravity is no longer signed in"),
                "{message}"
            );
            assert!(
                message.contains("Sign in again in Settings › Providers › Antigravity."),
                "{message}"
            );
        }
        other => panic!("expected a sign-in error, got {other:?}"),
    }
    assert_eq!(read_json(f.settings_file()).get("auth"), None);
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");
    session.close().unwrap();
}

#[test]
fn a_turn_that_works_proves_the_login_until_a_session_finds_it_gone() {
    let f = Fixture::with(FakeAcpAgent::new().requiring_auth());
    f.install(VERSION);
    f.sign_in_with_google();
    let unknown = |status: &AuthStatus| matches!(status, AuthStatus::Unknown { .. });
    // No turn has used the login yet: unknown, which holds nothing back.
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(unknown(&status), "{status:?}");

    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(
        matches!(&status, AuthStatus::SignedIn { method_id: Some(method), shared_machine_wide: true, .. } if method == GOOGLE_LOGIN),
        "{status:?}"
    );
    // Bruk launched again: unknown until a turn proves it again.
    let relaunched = AntigravityAgent::new();
    let status = relaunched.status(&f.ctx()).unwrap().auth;
    assert!(unknown(&status), "{status:?}");

    // A turn that finds the login gone clears the proof with the method: signed out.
    f.fake.set_signed_in(false);
    let failed = session.prompt(PromptRequest::text("again"), &CancelToken::new());
    assert!(
        matches!(failed, Err(AgentError::AuthRequired { .. })),
        "{failed:?}"
    );
    session.close().unwrap();
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");

    // Signed in again, it is unknown until a turn uses the new login.
    f.sign_in_with_google();
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(unknown(&status), "{status:?}");
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    session.close().unwrap();
    assert!(f.agent.status(&f.ctx()).unwrap().auth.is_signed_in());

    // So is one whose opening finds it gone.
    f.fake.set_signed_in(false);
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(
        matches!(opened, Err(AgentError::AuthRequired { .. })),
        "{:?}",
        opened.err()
    );
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");
}

#[test]
fn a_turn_that_fails_otherwise_neither_proves_nor_forgets_the_login() {
    // An MCP server's error the server passes on, which only reads like a sign-in one, and a
    // cancelled turn.
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        if turn.prompt_text().contains("cancel") {
            FakeTurnEnd::cancelled()
        } else {
            FakeTurnEnd::failing(-32603, "linear: Not logged in. Please sign in to Linear.")
        }
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.sign_in_with_google();
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let failed = session.prompt(PromptRequest::text("go"), &CancelToken::new());
    assert!(
        matches!(failed, Err(AgentError::Other { .. })),
        "{failed:?}"
    );
    session
        .prompt(PromptRequest::text("cancel"), &CancelToken::new())
        .unwrap();
    session.close().unwrap();
    // Bruk still has the method, and nothing has proved the login.
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::Unknown { .. }), "{status:?}");
}

/// What `antigravity-acp` 1.5.2 prints on stderr as it starts a Google sign-in.
const SIGN_IN_PROMPT_LINE: &str = "Open the following link to authenticate the ACP server: https://accounts.google.com/o/oauth2/v2/auth?client_id=agy&state=2";

#[test]
fn a_session_whose_server_starts_a_google_sign_in_is_stopped_and_needs_signing_in() {
    // A login it can't refresh: opening a session starts a Google sign-in, which waits up to
    // 300 s for the browser.
    let fake = FakeAcpAgent::new()
        .with_stderr_on_open(SIGN_IN_PROMPT_LINE)
        .with_hanging_opens();
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.sign_in_with_google();
    let started = Instant::now();
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    match opened {
        Err(AgentError::AuthRequired { message }) => {
            assert!(
                message.starts_with("Antigravity is no longer signed in"),
                "{message}"
            );
            assert!(message.contains("Google sign-in"), "{message}");
            assert!(
                message.contains("Sign in again in Settings › Providers › Antigravity."),
                "{message}"
            );
        }
        Err(other) => panic!("expected a sign-in error, got {other:?}"),
        Ok(_) => panic!("the session opened"),
    }
    // Bruk stopped the server rather than wait for it, which had no browser to open.
    assert!(started.elapsed() < WAIT, "{:?}", started.elapsed());
    assert_eq!(f.server_spec(1).env["BROWSER"], "/usr/bin/true");
    assert_eq!(read_json(f.settings_file()).get("auth"), None);
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");
}

#[test]
fn a_turn_whose_server_starts_a_google_sign_in_is_stopped_and_needs_signing_in() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        turn.stderr(SIGN_IN_PROMPT_LINE);
        turn.wait_for_cancel(WAIT);
        FakeTurnEnd::end_turn()
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.sign_in_with_google();
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let started = Instant::now();
    match session.prompt(PromptRequest::text("go"), &CancelToken::new()) {
        Err(AgentError::AuthRequired { message }) => {
            assert!(message.contains("Google sign-in"), "{message}");
        }
        other => panic!("expected a sign-in error, got {other:?}"),
    }
    assert!(started.elapsed() < WAIT, "{:?}", started.elapsed());
    assert_eq!(read_json(f.settings_file()).get("auth"), None);
    let _ = session.close();
}

/// Fails the turn as `antigravity-acp` 1.5.2 does: logs its error line on stderr (Python's root
/// logger, then the exception), sends `error` as the turn's last message, and ends the turn as if
/// it had worked.
fn fail_like_the_server(turn: &mut FakeTurn, error: &str) -> FakeTurnEnd {
    let line = format!(
        "ERROR:root:Antigravity SDK error processing prompt for session {}",
        turn.session_id()
    );
    let log = turn.log();
    let logged = || {
        log.messages()
            .iter()
            .filter(|message| message.contains(&line))
            .count()
    };
    let before = logged();
    turn.stderr(&line);
    turn.stderr("Traceback (most recent call last):");
    // Bruk reads stderr apart from the messages, and notes the line before it logs it: wait for
    // that, as the server's own work between the two would.
    log.wait_until(|| logged() > before, WAIT);
    turn.message(error);
    FakeTurnEnd::end_turn()
}

const OAUTH_FAILURE: &str =
    "Agent execution error: rpc error: 500 Internal Server Error: Failed to acquire OAuth token";
const GOOGLE_401: &str = "Request had invalid authentication credentials. Expected OAuth 2 access token, login cookie or other valid authentication credential.";

#[test]
fn a_turn_whose_error_says_the_login_is_gone_needs_signing_in_and_proves_nothing() {
    // A login revoked mid-session: the turn ends as if it had worked, with the server's error as
    // its last message, as the proxy words it or as Google's 401.
    for error in [OAUTH_FAILURE, GOOGLE_401] {
        let fake = FakeAcpAgent::new().on_prompt(move |turn| {
            turn.message("Let me look. ");
            fail_like_the_server(turn, error)
        });
        let f = Fixture::with(fake);
        f.install(VERSION);
        f.sign_in_with_google();
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
        match session.prompt(PromptRequest::text("go"), &CancelToken::new()) {
            Err(AgentError::AuthRequired { message }) => {
                assert!(
                    message.starts_with("Antigravity is no longer signed in"),
                    "{message}"
                );
                assert!(message.contains(error), "{message}");
            }
            other => panic!("expected a sign-in error, got {other:?}"),
        }
        // The error isn't part of the reply.
        assert_eq!(callbacks.message_text(), "Let me look. ");
        assert_eq!(read_json(f.settings_file()).get("auth"), None);
        let status = f.agent.status(&f.ctx()).unwrap().auth;
        assert!(matches!(status, AuthStatus::SignedOut { .. }), "{status:?}");
        session.close().unwrap();
    }
}

#[test]
fn a_turn_the_server_fails_otherwise_fails_with_its_error_and_proves_nothing() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        let error = match turn.prompt_text().as_str() {
            "overloaded" => "Agent execution error: model overloaded",
            "quota" => {
                "Usage Limit Reached\n\nYou have reached your current quota for this period. Your limit will reset in 4 days, 23 hours."
            }
            // Google's API error, which has no wording of the server's own.
            _ => "The model is overloaded. Please try again later.",
        };
        turn.message("Working on it. ");
        fail_like_the_server(turn, error)
    });
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.sign_in_with_google();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);

    let failed = session.prompt(PromptRequest::text("overloaded"), &CancelToken::new());
    assert_eq!(
        failed.err(),
        Some(AgentError::other("Agent execution error: model overloaded"))
    );
    // The step's output, or the chat's reply, is what the model said before it.
    assert_eq!(callbacks.message_text(), "Working on it. ");

    // A usage limit fails the turn like any other.
    match session.prompt(PromptRequest::text("quota"), &CancelToken::new()) {
        Err(AgentError::QuotaExceeded { message, resets_at }) => {
            assert!(message.starts_with("Usage Limit Reached"), "{message}");
            assert!(message.ends_with("4 days, 23 hours."), "{message}");
            assert_eq!(resets_at, None);
        }
        other => panic!("expected a usage limit, got {other:?}"),
    }
    assert!(!callbacks.message_text().contains("Usage Limit"));

    let failed = session.prompt(PromptRequest::text("api"), &CancelToken::new());
    assert_eq!(
        failed.err(),
        Some(AgentError::other(
            "The model is overloaded. Please try again later."
        ))
    );
    session.close().unwrap();

    // Bruk still has the method, and nothing has proved the login.
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);
    let status = f.agent.status(&f.ctx()).unwrap().auth;
    assert!(matches!(status, AuthStatus::Unknown { .. }), "{status:?}");
}

#[test]
fn the_servers_words_in_a_reply_are_only_a_reply() {
    let fake = FakeAcpAgent::new().on_prompt(|turn| {
        match turn.prompt_text().as_str() {
            // A model quoting Google's 401 at the start of its reply.
            "quote" => turn.message(GOOGLE_401),
            // The server's words mid-reply.
            "mid" => {
                turn.message("Agent execution error: model overloaded");
                turn.message(" That's what the log says.");
            }
            // Its words as the last message, without the line.
            _ => turn.message("Agent execution error: model overloaded"),
        }
        FakeTurnEnd::end_turn()
    });
    let mut f = Fixture::with(fake);
    // No line comes, so the end of a turn whose last message reads like the server's error
    // needn't wait for one.
    f.agent = f.agent.with_error_line_grace(Duration::ZERO);
    f.install(VERSION);
    f.sign_in_with_google();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let session = f.open(f.request(SandboxMode::WorkspaceWrite), &callbacks);
    for (prompt, reply) in [
        ("quote", GOOGLE_401.to_owned()),
        (
            "mid",
            "Agent execution error: model overloaded That's what the log says.".to_owned(),
        ),
        ("last", "Agent execution error: model overloaded".to_owned()),
    ] {
        let before = callbacks.message_text().len();
        let outcome = session.prompt(PromptRequest::text(prompt), &CancelToken::new());
        assert_eq!(
            outcome.map(|outcome| outcome.stop_reason),
            Ok(StopReason::EndTurn),
            "{prompt}"
        );
        assert_eq!(&callbacks.message_text()[before..], reply, "{prompt}");
    }
    session.close().unwrap();
    // The turns worked, so the login is proved, and Bruk keeps it.
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);
    assert!(f.agent.status(&f.ctx()).unwrap().auth.is_signed_in());
}

#[test]
fn errors_signing_in_wont_fix_neither_hold_for_sign_in_nor_forget_the_login() {
    // A Gemini Enterprise licence that couldn't be had (a network failure, here), as
    // antigravity-acp 1.5.2 answers it.
    let fake = FakeAcpAgent::new().failing_opens(
        -32000,
        "Gemini Enterprise license resolution failed to reach the backend: timed out",
        Some(json!({ "reason": "ge_license_failed" })),
    );
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.sign_in_with_google();
    let opened = f.agent.open_session(
        &f.ctx(),
        f.request(SandboxMode::WorkspaceWrite),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    match opened {
        Err(AgentError::Other { message }) => assert_eq!(
            message,
            "Gemini Enterprise license resolution failed to reach the backend: timed out"
        ),
        Err(other) => panic!("expected an error, got {other:?}"),
        Ok(_) => panic!("the session opened"),
    }
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);

    // A login that's gone is a sign-in, with its reason.
    let fake = FakeAcpAgent::new().failing_opens(
        -32000,
        "Logged out. Sign in again to continue; the previous session's credentials were cleared.",
        Some(json!({ "reason": "logged_out" })),
    );
    let f = Fixture::with(fake);
    f.install(VERSION);
    f.sign_in_with_google();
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
    assert_eq!(read_json(f.settings_file()).get("auth"), None);
}

#[test]
fn a_turn_that_finds_the_login_gone_keeps_a_sign_in_made_since_the_session_opened() {
    let f = Fixture::with(FakeAcpAgent::new().requiring_auth());
    f.install(VERSION);
    f.sign_in_with_google();
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    // Signed in again while the session was open; then the session's old login fails.
    f.sign_in_with_google();
    f.fake.set_signed_in(false);
    let failed = session.prompt(PromptRequest::text("go"), &CancelToken::new());
    assert!(
        matches!(failed, Err(AgentError::AuthRequired { .. })),
        "{failed:?}"
    );
    session.close().unwrap();
    // The new sign-in stays.
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);

    // A session opened since forgets it as usual.
    f.fake.set_signed_in(true);
    let session = f.open(
        f.request(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    f.fake.set_signed_in(false);
    let failed = session.prompt(PromptRequest::text("go"), &CancelToken::new());
    assert!(
        matches!(failed, Err(AgentError::AuthRequired { .. })),
        "{failed:?}"
    );
    session.close().unwrap();
    assert_eq!(read_json(f.settings_file()).get("auth"), None);
}

#[test]
fn the_api_key_isnt_offered() {
    let f = Fixture::new();
    f.install(VERSION);
    let result = f.agent.sign_in(
        &f.ctx(),
        SignInRequest::new(API_KEY),
        &RecordingAuthEvents::new(),
        &CancelToken::new(),
    );
    assert!(result.is_err(), "{result:?}");
    assert!(f.fake.received("authenticate").is_empty());
}

#[test]
fn settings_written_by_the_server_are_kept() {
    let f = Fixture::new();
    f.install(VERSION);
    fs::create_dir_all(f.settings_file().parent().unwrap()).unwrap();
    fs::write(
        f.settings_file(),
        r#"{"auth": {"type": "oauth-business"}, "gcp": {"project": "old", "location": "global"}}"#,
    )
    .unwrap();
    f.host
        .settings()
        .set_value(SettingsScope::Global, "gcp_project", "new");
    let session = f.open(
        f.request(SandboxMode::ReadOnly),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    // The page's project replaces the old one, and a location the page doesn't have goes.
    assert_eq!(
        read_json(f.settings_file()),
        json!({ "auth": { "type": "oauth-business" }, "gcp": { "project": "new" } })
    );
    session.close().unwrap();
}

#[test]
fn pythons_start_up_warnings_stay_out_of_the_log() {
    let fake = FakeAcpAgent::new()
        .with_stderr_on_start(
            "/tmp/agy_acp_server.par/google3/x.py:12: SyntaxWarning: invalid escape sequence '\\d'",
        )
        .with_stderr_on_start("  pattern = re.compile('\\d+')")
        .with_stderr_on_start("listening on stdio");
    let f = Fixture::with(fake);
    f.install(VERSION);
    let session = f.open(
        f.request(SandboxMode::ReadOnly),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    assert!(
        f.fake.wait_for_log("listening on stdio", WAIT),
        "the stderr line to be logged"
    );
    assert!(!f.fake.log().contains("SyntaxWarning"));
    assert!(!f.fake.log().contains("re.compile"));
    session.close().unwrap();
}

/// Runs the real CLI through the provider, using only disposable settings and a dummy key.
/// Set BRUK_TEST_AGY_MANIFEST and BRUK_TEST_AGY_ARCHIVE to the downloaded release files.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires Google's darwin_arm64 release manifest and its CLI archive"]
fn real_cli_opens_opposite_policies_concurrently_and_resumes_a_chat() {
    use factory_module_api::{
        NoProgress,
        agent::{InstallRequest, InstallStatus},
        testing::HttpFixture,
    };
    let manifest = read_json(
        std::env::var_os("BRUK_TEST_AGY_MANIFEST")
            .expect("set BRUK_TEST_AGY_MANIFEST")
            .into(),
    );
    let archive =
        fs::read(std::env::var_os("BRUK_TEST_AGY_ARCHIVE").expect("set BRUK_TEST_AGY_ARCHIVE"))
            .unwrap();
    let f = Fixture::new();
    f.host
        .http()
        .respond(crate::release::URL, HttpFixture::ok(manifest.to_string()));
    f.host
        .http()
        .respond(manifest["url"].as_str().unwrap(), HttpFixture::ok(archive));
    let installed = f
        .agent
        .install_or_update(
            &f.host.context(),
            InstallRequest::InstallOrUpdate,
            &NoProgress,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(
        matches!(&installed, InstallStatus::Installed { version, .. } if version == manifest["version"].as_str().unwrap()),
        "{installed:?}"
    );
    let user_home = tempfile::tempdir().unwrap();
    f.host.process().allow_passthrough("/usr/bin/sandbox-exec");
    let token = f.host.environment().add_session(
        &[
            ("HOME", user_home.path().to_str().unwrap()),
            ("GEMINI_API_KEY", "test-key"),
            ("HTTPS_PROXY", "http://127.0.0.1:1"),
            ("NO_PROXY", "localhost,127.0.0.1"),
        ],
        &[],
    );
    fs::create_dir_all(f.settings_file().parent().unwrap()).unwrap();
    fs::write(
        f.settings_file(),
        r#"{"auth":{"type":"gemini-api-key"},"modelProvider":"gemini"}"#,
    )
    .unwrap();
    let request = || {
        SessionStartRequest::new(
            f.workspace.path(),
            SandboxMode::WorkspaceWrite,
            token.clone(),
        )
    };
    let open = |r| {
        f.agent
            .open_session(
                &f.host.context(),
                r,
                Arc::new(RecordingSessionCallbacks::new()),
                &CancelToken::new(),
            )
            .unwrap()
    };
    let (writable, restricted) = thread::scope(|scope| {
        let first = scope.spawn(|| open(request()));
        let second = open(request().with_repo_instructions(false));
        (first.join().unwrap(), second)
    });
    let id = writable.session_id().to_owned();
    assert!(
        writable
            .config_options()
            .iter()
            .any(|c| c.id == "thought_level")
    );
    restricted.close().unwrap();
    writable.close().unwrap();
    let resumed = open(
        request()
            .with_repo_instructions(false)
            .with_resume_session_id(id.clone()),
    );
    assert_eq!(resumed.session_id(), id);
    resumed.close().unwrap();
    assert!(!f.trust_file().exists());
    assert!(
        !f.workspace
            .path()
            .join("skills/system/run-workflow/SKILL.md")
            .exists()
    );
}

#[test]
fn only_persistent_interactive_profiles_can_use_the_cli_account() {
    use factory_module_api::ProviderLogins;
    let f = Fixture::new();
    f.install(VERSION);
    f.fake.set_signed_in(true);
    for policy in [ProviderLogins::Isolated, ProviderLogins::Private] {
        let base = f.ctx();
        let ctx = ModuleContext::new(
            base.module_id().clone(),
            base.host().clone().with_provider_logins(policy),
            base.services().clone(),
        );
        let status = f.agent.status(&ctx).unwrap();
        assert!(status.auth.is_signed_out());
        assert!(status.auth.methods().is_empty());
        assert!(
            f.agent
                .sign_in(
                    &ctx,
                    SignInRequest::new(GOOGLE_LOGIN),
                    &RecordingAuthEvents::new(),
                    &CancelToken::new()
                )
                .is_err()
        );
        assert!(f.agent.sign_out(&ctx).is_err());
        assert!(
            f.agent
                .open_session(
                    &ctx,
                    f.request(SandboxMode::WorkspaceWrite),
                    Arc::new(RecordingSessionCallbacks::new()),
                    &CancelToken::new()
                )
                .is_err()
        );
        assert!(f.fake.spawned().is_empty());
    }
    let status = f
        .agent
        .sign_in(
            &f.ctx(),
            SignInRequest::new(crate::agent::USE_CLI),
            &RecordingAuthEvents::new(),
            &CancelToken::new(),
        )
        .unwrap();
    assert!(matches!(status, AuthStatus::Unknown { .. }));
    assert!(f.fake.received("authenticate").is_empty());
    assert_eq!(read_json(f.settings_file())["auth"]["type"], GOOGLE_LOGIN);
    let reopened = AntigravityAgent::new();
    assert!(matches!(
        reopened.status(&f.ctx()).unwrap().auth,
        AuthStatus::Unknown { .. }
    ));
    let session = reopened
        .open_session(
            &f.ctx(),
            f.request(SandboxMode::WorkspaceWrite),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        )
        .unwrap();
    session
        .prompt(PromptRequest::text("hello"), &CancelToken::new())
        .unwrap();
    session.close().unwrap();
    assert!(matches!(
        reopened.status(&f.ctx()).unwrap().auth,
        AuthStatus::SignedIn {
            shared_machine_wide: true,
            ..
        }
    ));
    reopened.forget_secrets(&f.ctx()).unwrap();
    assert!(f.fake.received("logout").is_empty());
    assert!(reopened.status(&f.ctx()).unwrap().auth.is_signed_out());
}

//! The module against the fake ACP agent, made to behave like Google's `antigravity-acp` server.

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

use crate::{
    AntigravityAgent, AntigravityModule, MODULE_ID, NETWORK_HOSTS, PROVIDER_ID, agent, home,
};

const WAIT: Duration = Duration::from_secs(10);
const SERVER: &str = "agy_acp_server.par";
const VERSION: &str = "1.5.2";
const GOOGLE_URL: &str = "https://accounts.google.com/o/oauth2/auth?client_id=agy&state=1";
const MCP_FAILURE: &str = "The MCP server 'broken' failed to initialize: broken_mcp: connection closed: calling \"initialize\": EOF. Fix the MCP server, or remove it from your configuration and start a new session, to continue.";

/// What `antigravity-acp` 1.5.2 says it can do: no ACP `systemPrompt` (it reads
/// `_meta.antigravity.systemPrompt.append` instead), no `session/close`, no `auth/status`.
fn antigravity_capabilities() -> Value {
    json!({
        "loadSession": true,
        "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
        "mcpCapabilities": { "http": true, "sse": true },
        "sessionCapabilities": { "systemPrompt": null, "close": null, "list": {} },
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
            "thinking_level",
            "thought_level",
            "high",
            &["low", "medium", "high", "extra_high"]
        ),
        select("mode", "mode", "default", &["default", "auto_edit", "yolo"]),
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
        let host = TestHost::for_module(&AntigravityModule::new(), dir.path())
            .with_host_info(HostInfo::new("0.0.0-test").with_os("macos"));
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
        fs::write(staged.path().join("localharness_external"), "#!/bin/sh\n").unwrap();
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
        self.home().join(home::ACP_DIR).join(home::TRUST_FILE)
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
            .filter(|spec| spec.program.ends_with(SERVER))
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
    for host in ["cdn.agentclientprotocol.com", "dl.google.com"] {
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
    assert!(caps.supports_mcp_stdio && caps.supports_mcp_http && caps.supports_mcp_sse);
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

    // The file every session writes is hidden from git wherever it works, under a comment saying
    // why.
    let excluded = &descriptor.side_effects.git_exclude_paths;
    assert_eq!(excluded.len(), 1);
    assert_eq!(excluded[0].path, agent::WORKSPACE_FILE);
    assert_eq!(agent::WORKSPACE_FILE, "skills/system/run-workflow/SKILL.md");
    assert_eq!(
        excluded[0].reason,
        "Antigravity writes this skill file at the start of every session."
    );

    let caveats: Vec<_> = descriptor.caveats.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        caveats,
        [
            "unsandboxed-commands",
            "read-only",
            "helper-outside-home",
            "shared-login"
        ]
    );
    assert!(
        descriptor.caveats[2]
            .body
            .contains("~/.gemini/antigravity/bin/")
    );
    assert!(descriptor.caveats[3].body.contains("keychain"));
    // Commands are left to the project's policy, which denies them unless it says to ask.
    assert!(
        descriptor.caveats[0]
            .body
            .contains("Commands outside the sandbox")
            && descriptor.caveats[0].body.contains("Ask me"),
        "{}",
        descriptor.caveats[0].body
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
        ("thinking_level".to_owned(), json!("extra_high")),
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
fn nothing_starts_before_antigravity_is_installed() {
    let f = Fixture::new();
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
    assert_eq!(spec.program, program);
    assert_eq!(spec.current_dir.as_deref(), Some(f.workspace.path()));
    assert_eq!(
        spec.env_mode,
        ProcessEnvMode::Session(SessionEnvToken::new("run-1/step-1"))
    );
    assert_eq!(spec.env["GEMINI_HOME"], f.home().display().to_string());
    assert!(spec.required_env.iter().any(|name| name == "GEMINI_HOME"));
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
        ("thinking_level", json!("extra_high")),
    ] {
        assert!(
            set.contains(&(wanted.0.to_owned(), wanted.1.clone())),
            "{wanted:?} not in {set:?}"
        );
    }
    // `auto_edit` approves every edit without asking, so it isn't offered.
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
    assert_eq!(modes, ["default", "yolo"]);

    // The workspace is listed as trusted, so its hooks run and nothing asks.
    let workspace = f.workspace.path().canonicalize().unwrap();
    assert_eq!(
        read_json(f.trust_file()),
        json!({ "trusted": [workspace.display().to_string()], "untrusted": [] })
    );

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
    for (mode, expected) in [
        (SandboxMode::ReadOnly, "default"),
        (SandboxMode::WorkspaceWrite, "default"),
        (SandboxMode::FullAccess, "yolo"),
    ] {
        let session = f.open(f.request(mode), &Arc::new(RecordingSessionCallbacks::new()));
        assert_eq!(
            f.fake.session_option(session.session_id(), "mode"),
            Some(json!(expected)),
            "{mode:?}"
        );
        session.close().unwrap();
    }
    assert!(
        !f.config_set()
            .contains(&("mode".to_owned(), json!("auto_edit")))
    );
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
    // In `yolo` nothing asks, MCP tools included.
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

#[test]
fn every_session_trusts_its_folders_unless_it_leaves_the_repository_out() {
    let f = Fixture::new();
    f.install(VERSION);
    fs::create_dir_all(f.trust_file().parent().unwrap()).unwrap();
    fs::write(
        f.trust_file(),
        r#"{"trusted": ["/Users/someone/trusted"], "untrusted": ["/Users/someone/other"]}"#,
    )
    .unwrap();
    let real = |dir: &Path| dir.canonicalize().unwrap().display().to_string();
    let checkout = tempfile::tempdir().unwrap();
    let attachments = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();

    // A worktree session: its folder, the project's checkout and its extra folders.
    let first = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_project_root(checkout.path())
            .with_additional_dir(attachments.path()),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    // One that leaves the repository's settings out: its hooks don't run.
    let second = f.open(
        SessionStartRequest::new(
            other.path(),
            SandboxMode::ReadOnly,
            SessionEnvToken::new("t"),
        )
        .with_repo_instructions(false),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let mut trusted = vec![
        "/Users/someone/trusted".to_owned(),
        real(f.workspace.path()),
        real(checkout.path()),
        real(attachments.path()),
    ];
    trusted.sort();
    let mut untrusted = vec!["/Users/someone/other".to_owned(), real(other.path())];
    untrusted.sort();
    assert_eq!(
        read_json(f.trust_file()),
        json!({ "trusted": trusted, "untrusted": untrusted })
    );
    first.close().unwrap();
    second.close().unwrap();

    // The next session in a folder decides its entry.
    let third = f.open(
        f.request(SandboxMode::ReadOnly)
            .with_repo_instructions(false),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let listed = read_json(f.trust_file());
    let workspace = json!(real(f.workspace.path()));
    assert!(listed["untrusted"].as_array().unwrap().contains(&workspace));
    assert!(!listed["trusted"].as_array().unwrap().contains(&workspace));
    third.close().unwrap();
}

/// A read-only session runs none of the repository's hooks (BRUK-155): its working directory, where
/// the server reads hooks from, is listed as untrusted, whatever it was, and the project's checkout
/// and extra folders keep their entries, so a session that can write there keeps its hooks. A
/// session that can write in the folder afterwards trusts it again.
#[test]
fn a_read_only_sessions_folder_isnt_trusted() {
    let f = Fixture::new();
    f.install(VERSION);
    let real = |dir: &Path| dir.canonicalize().unwrap().display().to_string();
    let checkout = tempfile::tempdir().unwrap();
    let attachments = tempfile::tempdir().unwrap();
    let in_worktree = |mode| {
        f.request(mode)
            .with_project_root(checkout.path())
            .with_additional_dir(attachments.path())
    };
    let sorted = |mut dirs: Vec<String>| {
        dirs.sort();
        dirs
    };

    // Trusted by a session that could write there first.
    let writing = f.open(
        in_worktree(SandboxMode::WorkspaceWrite),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    writing.close().unwrap();
    let all = sorted(vec![
        real(f.workspace.path()),
        real(checkout.path()),
        real(attachments.path()),
    ]);
    assert_eq!(
        read_json(f.trust_file()),
        json!({ "trusted": all, "untrusted": [] })
    );

    let read_only = f.open(
        in_worktree(SandboxMode::ReadOnly),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    assert_eq!(
        read_json(f.trust_file()),
        json!({
            "trusted": sorted(vec![real(checkout.path()), real(attachments.path())]),
            "untrusted": [real(f.workspace.path())],
        })
    );
    read_only.close().unwrap();

    // A folder no session listed before is listed as untrusted too, so the server doesn't ask.
    let fresh = tempfile::tempdir().unwrap();
    let elsewhere = f.open(
        SessionStartRequest::new(
            fresh.path(),
            SandboxMode::ReadOnly,
            SessionEnvToken::new("t"),
        ),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let listed = read_json(f.trust_file());
    assert!(
        listed["untrusted"]
            .as_array()
            .unwrap()
            .contains(&json!(real(fresh.path()))),
        "{listed}"
    );
    elsewhere.close().unwrap();

    // The next session that can write there trusts it again.
    let again = f.open(
        in_worktree(SandboxMode::FullAccess),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let listed = read_json(f.trust_file());
    assert_eq!(listed["trusted"], json!(all));
    again.close().unwrap();
}

/// A session in a throwaway copy of its working directory (BRUK-150) leaves no trust entry for
/// the copy behind once it closes, or is dropped without closing, and every other folder keeps
/// its entry. Entries for folders that are gone, such as the copies of sessions Bruk didn't get to
/// close, go when the module starts.
#[test]
fn a_throwaway_copys_trust_entry_goes_with_it_and_missing_folders_go_at_launch() {
    let f = Fixture::new();
    f.install(VERSION);
    let real = |dir: &Path| dir.canonicalize().unwrap().display().to_string();
    let entries = || {
        let listed = read_json(f.trust_file());
        let mut all: Vec<String> = ["trusted", "untrusted"]
            .into_iter()
            .flat_map(|key| listed[key].as_array().cloned().unwrap_or_default())
            .map(|dir| dir.as_str().unwrap().to_owned())
            .collect();
        all.sort();
        all
    };
    let checkout = tempfile::tempdir().unwrap();
    let copies = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let in_copy = |copy: &TempDir| {
        SessionStartRequest::new(
            copy.path(),
            SandboxMode::ReadOnly,
            SessionEnvToken::new("t"),
        )
        .with_project_root(checkout.path())
        .with_throwaway_copy(true)
    };

    // A session that can write in a worktree lists the checkout too; one in a copy lists only the
    // copy, as untrusted.
    let worktree = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_project_root(checkout.path()),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let closed = f.open(
        in_copy(&copies[0]),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let dropped = f.open(
        in_copy(&copies[1]),
        &Arc::new(RecordingSessionCallbacks::new()),
    );
    let mut all = vec![
        real(f.workspace.path()),
        real(checkout.path()),
        real(copies[0].path()),
        real(copies[1].path()),
    ];
    all.sort();
    assert_eq!(entries(), all);

    closed.close().unwrap();
    drop(dropped);
    worktree.close().unwrap();
    let mut kept = vec![real(f.workspace.path()), real(checkout.path())];
    kept.sort();
    assert_eq!(entries(), kept);

    // Folders that are gone by the next launch lose their entries; the rest keep theirs.
    let gone = real(checkout.path());
    drop(checkout);
    let module = AntigravityModule::new();
    f.host.load(&module).unwrap();
    module.shutdown().unwrap();
    assert_eq!(entries(), [real(f.workspace.path())]);
    assert!(!entries().contains(&gone));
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
        [GOOGLE_LOGIN, ENTERPRISE_LOGIN, AGENT_PLATFORM]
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
        [GOOGLE_LOGIN, ENTERPRISE_LOGIN, AGENT_PLATFORM]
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
        [GOOGLE_LOGIN, ENTERPRISE_LOGIN, AGENT_PLATFORM]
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

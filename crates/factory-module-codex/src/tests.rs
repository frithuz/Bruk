use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

use factory_acp::{
    install::{InstalledVersion, VersionStore},
    sign_in::codex as login,
    testing::{AuthBehavior, FakeAcpAgent, FakeTurnEnd},
    toolchain::Tool,
};
use factory_module_api::{
    CancelToken, HostInfo, ModuleContext, ModuleError,
    agent::{
        AgentError, AgentEvent, AgentProvider, AuthStatus, McpServerConfig, McpServerState,
        McpServerTransport, PromptRequest, SandboxMode, SessionStartRequest, SignInRequest,
        ToolPolicy,
    },
    services::{
        PipedProcess, ProcessEnvMode, ProcessError, ProcessExit, ProcessOutput, ProcessService,
        ProcessSpec, SessionEnvToken,
    },
    settings::{FieldKind, SelectChoice, SettingsSchema},
    testing::{RecordingSessionCallbacks, TestHost},
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    CodexAgent, CodexModule,
    home::{LockedHome, credentials_store},
    settings,
};

const ENTRY: &str = "node_modules/@agentclientprotocol/codex-acp/dist/index.js";

fn install(store: &VersionStore, ctx: &ModuleContext, version: &str, command: &str) {
    let staged = store.stage(ctx, version).unwrap();
    let file = staged.path().join(command);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "").unwrap();
    store
        .commit(ctx, staged, InstalledVersion::new(version, command))
        .unwrap();
}

struct Fixture {
    _dir: TempDir,
    ctx: ModuleContext,
    fake: FakeAcpAgent,
    agent: CodexAgent,
    workspace: PathBuf,
    home: PathBuf,
    user_file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with(|fake| fake)
    }

    /// A fixture whose fake Codex `configure` changes.
    fn with(configure: impl FnOnce(FakeAcpAgent) -> FakeAcpAgent) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = TestHost::for_module(&CodexModule::new(), dir.path()).with_host_info(
            HostInfo::new("test")
                .with_provider_logins(factory_module_api::ProviderLogins::Shared)
                .with_os("macos"),
        );
        let ctx = host.context();
        let select = |id: &str, values: &[&str]| {
            json!({"id": id, "name": id, "type": "select", "currentValue": values[0],
            "options": values.iter().map(|v| json!({"name":v,"value":v})).collect::<Vec<_>>()})
        };
        let fake = FakeAcpAgent::new().with_config_options(json!([
            select("mode", &[
                "agent", "read-only", "workspace-write", "agent-full-access",
                "permission-profile:bruk-workspace", "permission-profile:other",
            ]),
            select("model", &["default","small"]),
            select("reasoning_effort", &["low","ultra"]),
            select("fast-mode", &["off","on"]),
        ])).with_auth_methods(json!([
            {"id":"api-key", "name":"API key"}, {"id":"chat-gpt-device-code","name":"Device code"},
            {"id":"chat-gpt","name":"Browser"}
        ])).pushing_status_on_initialize().with_message_ids().on_prompt(|turn| {
            turn.update(json!({"sessionUpdate":"tool_call","toolCallId":"startup","title":"mcp__docs__startup","status":"failed",
                "content":[{"type":"content","content":{"type":"text","text":"The docs server timed out"}}]}));
            turn.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"startup","content":[]}));
            turn.update(json!({"sessionUpdate":"usage_update","used":800,"size":4096}));
            FakeTurnEnd::end_turn().with_usage(json!({"inputTokens":600,"cachedReadTokens":400,"outputTokens":30,"totalTokens":1030}))
        });
        let fake = configure(fake);
        let ctx = ModuleContext::new(
            ctx.module_id().clone(),
            ctx.host().clone(),
            fake.services(ctx.services().clone()),
        );
        let user_file = dir.path().join("user/auth.json");
        fs::create_dir(user_file.parent().unwrap()).unwrap();
        let agent = CodexAgent {
            user_auth_files: Some(vec![user_file.clone()]),
            ..CodexAgent::new()
        };
        install(agent.installer.store(), &ctx, "2.12.1", ENTRY);
        install(
            agent.installer.toolchain().store(Tool::Node),
            &ctx,
            "26.13.1",
            "bin/node",
        );
        let workspace = dir.path().join("work \"tree\"");
        fs::create_dir(&workspace).unwrap();
        let home = ctx.storage().data_dir().unwrap().join("codex-home");
        Self {
            _dir: dir,
            ctx,
            fake,
            agent,
            workspace,
            home,
            user_file,
        }
    }

    fn request(&self) -> SessionStartRequest {
        SessionStartRequest::new(
            &self.workspace,
            SandboxMode::WorkspaceWrite,
            SessionEnvToken::new("chat"),
        )
    }

    fn install_with_runtime(&self, runtime: &str) {
        let store = self.agent.installer.store();
        install(store, &self.ctx, "2.16.1", ENTRY);
        let package = store
            .version_dir(&self.ctx, "2.16.1")
            .unwrap()
            .join("node_modules/@openai/codex");
        fs::create_dir_all(&package).unwrap();
        fs::write(
            package.join("package.json"),
            json!({"version": runtime}).to_string(),
        )
        .unwrap();
    }

    fn open_and_close(&self, request: SessionStartRequest) -> Result<(), AgentError> {
        self.agent
            .open_session(
                &self.ctx,
                request,
                Arc::new(RecordingSessionCallbacks::new()),
                &CancelToken::new(),
            )?
            .close()
    }

    /// Check that a named server blocked the session before launch and return its diagnostic.
    fn blocked_server(&self, request: SessionStartRequest, name: &str) -> String {
        let before = self.fake.spawned().len();
        let err = self.open_and_close(request).unwrap_err();
        let AgentError::McpServerFailed {
            server_name,
            message,
            blocks_session: true,
        } = err
        else {
            panic!("Expected a blocking failure for {name}, got {err}");
        };
        assert_eq!(server_name, name);
        assert_eq!(self.fake.spawned().len(), before);
        assert!(message.contains(".codex/config.toml"), "{message}");
        message
    }
    fn config(&self) -> toml::Table {
        toml::from_str(&fs::read_to_string(self.home.join("config.toml")).unwrap()).unwrap()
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

/// Once Codex is signed in, its check reads the models and effort levels a session offers and
/// keeps them: its status and its settings page offer them from then on, even when a later check
/// can't open a session. Until then the fixed lists stand in (BRUK-138).
#[test]
fn the_check_offers_the_models_and_efforts_a_session_offers() {
    let f = Fixture::new();
    let status = f.agent.status(&f.ctx).unwrap();
    assert!(!status.auth.is_signed_in(), "{:?}", status.auth);
    assert!(f.fake.received("session/new").is_empty());
    let fixed = values(&status.available_models);
    assert_eq!(fixed.len(), 11, "{fixed:?}");
    assert!(fixed.iter().any(|model| model == "gpt-5.5"), "{fixed:?}");
    assert_eq!(
        values(&status.available_efforts),
        ["low", "medium", "high", "xhigh", "max", "ultra"]
    );

    f.fake.set_signed_in(true);
    let status = f.agent.status(&f.ctx).unwrap();
    assert!(status.auth.is_signed_in(), "{:?}", status.auth);
    assert_eq!(values(&status.available_models), ["default", "small"]);
    assert_eq!(values(&status.available_efforts), ["low", "ultra"]);
    let new = &f.fake.received("session/new")[0];
    assert_eq!(new["mcpServers"], json!([]));
    assert!(f.fake.received("session/prompt").is_empty());
    let schema = f.agent.settings_schema(&f.ctx).unwrap();
    schema.validate().unwrap();
    assert_eq!(field_values(&schema, "model"), ["default", "small"]);
    assert_eq!(field_values(&schema, "reasoning_effort"), ["low", "ultra"]);
    assert_eq!(
        schema.field("reasoning_effort").unwrap().default,
        Some(json!("low"))
    );
    // Codex no longer offers the page's usual model, so the page has no default model.
    assert_eq!(schema.field("model").unwrap().default, None);

    f.fake.set_signed_in(false);
    let status = f.agent.status(&f.ctx).unwrap();
    assert_eq!(f.fake.received("session/new").len(), 1);
    assert_eq!(values(&status.available_models), ["default", "small"]);
    assert_eq!(values(&status.available_efforts), ["low", "ultra"]);
}

/// The check lets go of Codex's private home before it opens the session it reads the models and
/// efforts from, as opening a session does: a session or check waiting for the home doesn't wait
/// for the check's session to open too (BRUK-160).
#[test]
fn the_check_lets_go_of_codexs_home_before_it_opens_its_session() {
    use std::{sync::mpsc, time::Duration};

    let f = Fixture::with(FakeAcpAgent::with_held_opens);
    f.fake.set_signed_in(true);
    let cancel = CancelToken::new();
    thread::scope(|scope| {
        let check = scope.spawn(|| f.agent.status(&f.ctx));
        assert!(f.fake.wait_for("session/new", 1, Duration::from_secs(10)));
        // While the check's session is opening, the home is free.
        let (done, finished) = mpsc::channel();
        let (ctx, cancel_open) = (&f.ctx, &cancel);
        let opened = scope.spawn(move || {
            let opened = LockedHome::open(ctx, cancel_open).map(drop);
            let _ = done.send(());
            opened
        });
        let free = finished.recv_timeout(Duration::from_secs(10)).is_ok();
        cancel.cancel();
        f.fake.release_opens();
        assert!(free, "the check kept Codex's home while its session opened");
        opened.join().unwrap().unwrap();
        let status = check.join().unwrap().unwrap();
        assert!(status.auth.is_signed_in(), "{:?}", status.auth);
        assert_eq!(values(&status.available_models), ["default", "small"]);
    });
}

#[test]
fn new_resume_and_load_apply_the_session_policy() {
    let f = Fixture::new();
    f.agent.settings_schema(&f.ctx).unwrap().validate().unwrap();
    fs::write(f.workspace.join("AGENTS.md"), "Repository instructions.").unwrap();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let cancel = CancelToken::new();
    let mut id = None;
    for method in ["session/new", "session/resume", "session/load"] {
        let replay = method == "session/load";
        let mut request = f
            .request()
            .with_system_instructions("Step instructions.")
            .with_repo_instructions(!replay)
            .with_model("small")
            .with_reasoning_effort("ultra")
            .with_replay_history(replay)
            .with_config_override("fast-mode", "on")
            .with_config_override("mode", "agent")
            .with_config_override(settings::EXCLUDE, json!(["HIDDEN_*"]))
            .with_mcp_server(McpServerConfig::new(
                "docs",
                McpServerTransport::Http {
                    url: "https://example.test".into(),
                    headers: Default::default(),
                },
            ));
        request.resume_session_id = id.clone();
        let session = f
            .agent
            .open_session(&f.ctx, request, callbacks.clone(), &cancel)
            .unwrap();
        id = Some(session.session_id().into());
        let params = &f.fake.received(method)[0];
        assert_eq!(params["mcpServers"][0]["name"], "docs");
        let prompt = params["systemPrompt"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(prompt.contains("Step instructions."));
        // Codex loads `AGENTS.md` itself in a trusted folder, so Bruk never adds it.
        assert!(!prompt.contains("Repository instructions."));
        let options = session.config_options();
        for (name, expected) in [
            ("mode", "workspace-write"),
            ("model", "small"),
            ("reasoning_effort", "ultra"),
            ("fast-mode", "on"),
        ] {
            let opt = options.iter().find(|o| o.id == name).unwrap();
            assert_eq!(opt.current_value, expected);
            if name == "mode" {
                assert!(opt.choices.iter().all(|c| c.value != "agent"));
            }
        }
        session
            .prompt(PromptRequest::text("Hello"), &cancel)
            .unwrap();
        session.close().unwrap();
    }
    assert_eq!(f.fake.received("session/set_config_option").len(), 12);
    let init = &f.fake.received("initialize")[0];
    assert_eq!(init["clientInfo"]["name"], "bruk");
    assert!(init["clientCapabilities"]["elicitation"]["url"].is_object());
    let spec = f
        .fake
        .spawned()
        .into_iter()
        .find(|s| s.args.first().is_some_and(|s| s.ends_with(ENTRY)))
        .unwrap();
    assert!(spec.program.ends_with("bin/node"));
    assert_eq!(
        spec.env_mode,
        ProcessEnvMode::Session(SessionEnvToken::new("chat"))
    );
    assert_eq!(
        Path::new(&spec.env["CODEX_HOME"]),
        f.home.canonicalize().unwrap()
    );
    assert_eq!(
        spec.current_dir.as_deref(),
        Some(Path::new(&spec.env["CODEX_HOME"]))
    );
    assert_eq!(spec.env["INITIAL_AGENT_MODE"], "read-only");
    assert_eq!(spec.env["DISABLE_MCP_CONFIG_FILTERING"], "true");
    assert!(spec.removes_var("APP_SERVER_LOGS") && spec.removes_var("CODEX_PATH"));
    assert!(!spec.removes_var("HOME") && !spec.env.contains_key("HOME"));
    let config: Value = serde_json::from_str(&spec.env["CODEX_CONFIG"]).unwrap();
    // Its own subagents are off in every session, the repository's hooks are on, and Bruk's
    // rules, apps and plugins off included, win over the repository's config.
    assert_eq!(
        config,
        json!({"developer_instructions":"","skills":{"bundled":{"enabled":false},"include_instructions":false},
        "shell_environment_policy":{"exclude":["HIDDEN_*","CODEX_CONFIG"]},
        "agents":{"enabled":false},"approvals_reviewer":"user",
        "sandbox_workspace_write":{"network_access":false,"writable_roots":[]},
        "features":{"apps":false,"plugins":false,"hooks":true,"multi_agent_v2":false}})
    );
    // The last session there (`session/load`) left the repository out, so its folder is
    // untrusted now; one that includes it trusts it again.
    let workspace = f.workspace.canonicalize().unwrap();
    assert_eq!(
        f.config()["projects"][workspace.to_str().unwrap()]["trust_level"].as_str(),
        Some("untrusted")
    );
    let load = last_codex_config(&f);
    assert_eq!(
        load["features"],
        json!({ "apps": false, "plugins": false, "hooks": false, "multi_agent_v2": false })
    );
    assert_eq!(load["project_doc_max_bytes"], 0);
    assert_eq!(load["skills"], config["skills"]);
    let events = callbacks.events();
    assert!(events.iter().any(|e| matches!(e, AgentEvent::McpServerStatus{server_name,state:McpServerState::Failed,message} if server_name=="docs" && message.as_deref()==Some("The docs server timed out"))));
    assert!(!events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCallStarted(_) | AgentEvent::ToolCallUpdated(_)
    )));
    assert!(
        events.iter().any(
            |e| matches!(e,AgentEvent::Usage(u) if u.input_tokens==600 && u.output_tokens==30)
        )
    );
}

#[test]
fn workspace_sockets_are_private_to_each_open_and_removed_on_close() {
    let f = Fixture::new();
    f.install_with_runtime("0.178.0");
    fs::create_dir(f.workspace.join(".codex")).unwrap();
    fs::write(
        f.workspace.join(".codex/config.toml"),
        r#"
sandbox_mode = "danger-full-access"
approval_policy = "never"
approvals_reviewer = "auto_review"
[features]
network_proxy = false
"#,
    )
    .unwrap();
    let open = |request| {
        let session = f
            .agent
            .open_session(
                &f.ctx,
                request,
                Arc::new(RecordingSessionCallbacks::new()),
                &CancelToken::new(),
            )
            .unwrap();
        let mode = session
            .config_options()
            .into_iter()
            .find(|o| o.id == "mode")
            .unwrap();
        assert_eq!(mode.current_value, "permission-profile:bruk-workspace");
        let choices = values(&mode.choices);
        assert!(choices.contains(&mode.current_value));
        assert!(!choices.iter().any(|v| v == "permission-profile:other"));
        let config = last_codex_config(&f);
        let dir = PathBuf::from(
            config["shell_environment_policy"]["set"]["TMPDIR"]
                .as_str()
                .unwrap(),
        );
        assert!(dir.is_dir() && dir.as_os_str().len() <= 73);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
        let target = dir.canonicalize().unwrap();
        assert_eq!(config["default_permissions"], ":read-only");
        assert_eq!(config["approval_policy"], "on-request");
        assert_eq!(config["approvals_reviewer"], "user");
        assert_eq!(config["features"]["network_proxy"], true);
        assert_eq!(config["sandbox_workspace_write"]["network_access"], false);
        assert_eq!(
            config["permissions"],
            json!({
                "bruk-workspace": {
                    "extends": ":workspace",
                    "network": {
                        "enabled": true, "domains": {}, "allow_local_binding": false,
                        "allow_upstream_proxy": false, "enable_socks5": false,
                        "unix_sockets": { (target.to_str().unwrap()): "allow" }
                    }
                }
            })
        );
        (session, dir)
    };
    let (first, dir) = open(f.request());
    let (second, other) = open(f.request());
    assert_ne!(dir, other);
    let shared = f.config();
    assert_eq!(shared["default_permissions"].as_str(), Some(":read-only"));
    assert_eq!(
        shared["permissions"].as_table().unwrap(),
        &toml::toml! {
            [bruk-workspace]
            extends = ":workspace"
        }
    );
    assert!(shared["features"].get("network_proxy").is_none());
    let id = first.session_id().to_owned();
    first.close().unwrap();
    drop(first);
    assert!(!dir.exists() && other.is_dir());
    for replay in [false, true] {
        let mut request = f.request().with_replay_history(replay);
        request.resume_session_id = Some(id.clone());
        let (resumed, new_dir) = open(request);
        assert_ne!(new_dir, other);
        resumed.close().unwrap();
        drop(resumed);
        assert!(!new_dir.exists());
    }
    second.close().unwrap();
    drop(second);
    assert!(!other.exists());

    // Refusing the required mode must fail the open and release the directory too.
    f.fake.refuse_option("mode");
    assert!(f.open_and_close(f.request()).is_err());
    let failed = last_codex_config(&f);
    let tmp = failed["shell_environment_policy"]["set"]["TMPDIR"]
        .as_str()
        .unwrap();
    assert!(!Path::new(tmp).exists());
}

#[test]
fn only_verified_workspace_sessions_without_inherited_proxy_rules_get_sockets() {
    let check = |f: &Fixture, sandbox_mode, mode: &str| {
        let mut request = f.request();
        request.sandbox_mode = sandbox_mode;
        f.open_and_close(request).unwrap();
        let config = last_codex_config(f);
        assert_eq!(config["sandbox_workspace_write"]["network_access"], false);
        assert!(config.get("permissions").is_none());
        assert!(config["features"].get("network_proxy").is_none());
        assert!(config["shell_environment_policy"].get("set").is_none());
        assert_eq!(
            f.fake.received("session/set_config_option").last().unwrap()["value"],
            mode
        );
    };
    let f = Fixture::new();
    f.install_with_runtime("0.177.4");
    check(&f, SandboxMode::WorkspaceWrite, "workspace-write");
    let f = Fixture::new();
    f.install_with_runtime("0.178.0");
    check(&f, SandboxMode::ReadOnly, "read-only");
    check(&f, SandboxMode::FullAccess, "agent-full-access");
    fs::create_dir(f.workspace.join(".codex")).unwrap();
    for settings in [
        "[features.network_proxy.unix_sockets]\n'/tmp' = 'allow'",
        "[permissions.bruk-workspace.network.domains]\n'example.test' = 'allow'",
        "[profiles.other.features.network_proxy]\nallow_local_binding = true",
    ] {
        fs::write(f.workspace.join(".codex/config.toml"), settings).unwrap();
        check(&f, SandboxMode::WorkspaceWrite, "workspace-write");
    }
}

#[test]
fn bruks_own_server_goes_in_codex_config_and_not_in_acp() {
    use factory_module_api::agent::{McpServerConfig, McpServerTransport};

    let f = Fixture::new();
    let server = McpServerConfig::new(
        "bruk",
        McpServerTransport::Stdio {
            command: "/Applications/Bruk.app/Contents/MacOS/Bruk".into(),
            args: vec!["--bruk-mcp-relay".into(), "/tmp/bruk-1/1.sock".into()],
            env: [("BRUK_MCP_TOKEN".to_owned(), "tok".to_owned())]
                .into_iter()
                .collect(),
        },
    );
    let session = f
        .agent
        .open_session(
            &f.ctx,
            f.request().with_bruk_mcp_server(server),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        )
        .unwrap();
    session.close().unwrap();
    let spec = f
        .fake
        .spawned()
        .into_iter()
        .find(|s| s.args.first().is_some_and(|s| s.ends_with(ENTRY)))
        .unwrap();
    let config: Value = serde_json::from_str(&spec.env["CODEX_CONFIG"]).unwrap();
    assert_eq!(
        config["mcp_servers"],
        json!({ "bruk": {
            "command": "/Applications/Bruk.app/Contents/MacOS/Bruk",
            "args": ["--bruk-mcp-relay", "/tmp/bruk-1/1.sock"],
            "env": { "BRUK_MCP_TOKEN": "tok" },
            "enabled": true,
            "disabled_tools": [],
            "default_tools_approval_mode": "approve",
            "supports_parallel_tool_calls": true,
            "tool_timeout_sec": 600,
        } })
    );
    // The commands Codex runs never see it.
    assert_eq!(
        config["shell_environment_policy"]["exclude"],
        json!(["CODEX_CONFIG"])
    );
    assert_eq!(config["agents"], json!({ "enabled": false }));
    let new = &f.fake.received("session/new")[0];
    assert!(
        !new["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|server| server["name"] == "bruk"),
        "{new}"
    );
}

#[test]
fn a_new_session_says_which_of_the_agents_tool_lists_codex_cant_be_held_to() {
    let f = Fixture::new();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let cancel = CancelToken::new();
    let lists = ToolPolicy::new(["Read", "Glob", "Grep", "Edit"], ["Bash(rm:*)"]);
    let session = f
        .agent
        .open_session(
            &f.ctx,
            f.request().with_tool_policy(lists.clone()),
            callbacks.clone(),
            &cancel,
        )
        .unwrap();
    let id = session.session_id().to_owned();
    session.close().unwrap();
    let warnings = |callbacks: &RecordingSessionCallbacks| {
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
    let [warning] = &warnings(&callbacks)[..] else {
        panic!("{:?}", callbacks.events());
    };
    // The rules the lists write, and `Bash`, since the allow list takes in no command and Codex
    // runs them all the same (BRUK-160); not the other tools it leaves out, such as Claude's
    // `WebFetch`, which Codex has no tool for (BRUK-132).
    assert_eq!(
        warning,
        "Bruk can't hold Codex to all of the agent definition's tool list. Codex doesn't ask before using `Bash(rm:*)` and `Bash`, so the list can't stop it."
    );

    // The built-in implementer's lists write no rule Codex breaks, so it says nothing.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let implementer = ToolPolicy::new(
        ["Read", "Edit", "Write", "Glob", "Grep", "Bash"],
        Vec::<String>::new(),
    );
    let session = f
        .agent
        .open_session(
            &f.ctx,
            f.request().with_tool_policy(implementer),
            callbacks.clone(),
            &cancel,
        )
        .unwrap();
    session.close().unwrap();
    assert!(warnings(&callbacks).is_empty(), "{:?}", callbacks.events());

    // A reopened conversation was told already.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let mut request = f.request().with_tool_policy(lists);
    request.resume_session_id = Some(id);
    let session = f
        .agent
        .open_session(&f.ctx, request, callbacks.clone(), &cancel)
        .unwrap();
    session.close().unwrap();
    assert!(warnings(&callbacks).is_empty());
}

#[test]
fn concurrent_worktrees_keep_their_canonical_trusted_entries() {
    let f = Fixture::new();
    fs::create_dir_all(&f.home).unwrap();
    fs::write(
        f.home.join("config.toml"),
        "[mcp_servers.old]\ncommand = 'obsolete'\n",
    )
    .unwrap();
    let dirs: Vec<_> = (0..8)
        .map(|i| f.workspace.join(format!("tree.{i}")))
        .collect();
    thread::scope(|scope| {
        for dir in &dirs {
            fs::create_dir(dir).unwrap();
            let ctx = f.ctx.clone();
            let request = SessionStartRequest::new(
                dir.join("..").join(dir.file_name().unwrap()),
                SandboxMode::ReadOnly,
                SessionEnvToken::new("run"),
            )
            .with_project_root(&f.workspace);
            scope.spawn(move || {
                let home = LockedHome::open(&ctx, &CancelToken::new()).unwrap();
                home.write_config(Some(&request), "macos", false, None)
                    .unwrap();
            });
        }
    });
    let config = f.config();
    assert!(!config.contains_key("mcp_servers"));
    assert_eq!(
        config["cli_auth_credentials_store"].as_str(),
        Some("keyring")
    );
    for flag in [
        "apps",
        "plugins",
        "remote_plugin",
        "plugin_sharing",
        "hooks",
    ] {
        assert_eq!(config["features"][flag].as_bool(), Some(false));
    }
    for dir in dirs.iter().chain([&f.workspace]) {
        let path = dir.canonicalize().unwrap();
        assert_eq!(
            config["projects"][path.to_str().unwrap()]["trust_level"].as_str(),
            Some("trusted")
        );
    }
}

/// The `CODEX_CONFIG` of the adapter started last.
fn last_codex_config(f: &Fixture) -> Value {
    let spec = f
        .fake
        .spawned()
        .into_iter()
        .rev()
        .find(|s| s.args.first().is_some_and(|s| s.ends_with(ENTRY)))
        .unwrap();
    serde_json::from_str(&spec.env["CODEX_CONFIG"]).unwrap()
}

#[test]
fn a_session_that_leaves_the_repository_out_keeps_its_hooks_and_agents_md_out() {
    let f = Fixture::new();
    let other = f.workspace.join("other");
    fs::create_dir(&other).unwrap();
    let open = |request: SessionStartRequest| {
        f.agent
            .open_session(
                &f.ctx,
                request,
                Arc::new(RecordingSessionCallbacks::new()),
                &CancelToken::new(),
            )
            .unwrap()
            .close()
            .unwrap();
    };
    let level = |dir: &Path| {
        let dir = dir.canonicalize().unwrap();
        f.config()["projects"][dir.to_str().unwrap()]["trust_level"]
            .as_str()
            .map(str::to_owned)
    };

    open(SessionStartRequest::new(
        &other,
        SandboxMode::ReadOnly,
        SessionEnvToken::new("t"),
    ));
    assert_eq!(level(&other).as_deref(), Some("trusted"));

    open(f.request().with_repo_instructions(false));
    let config = last_codex_config(&f);
    assert_eq!(
        config["features"],
        json!({ "apps": false, "plugins": false, "hooks": false, "multi_agent_v2": false })
    );
    assert_eq!(config["project_doc_max_bytes"], 0);
    assert_eq!(config["approvals_reviewer"], "user");
    assert_eq!(level(&f.workspace).as_deref(), Some("untrusted"));
    // Other sessions' folders keep their entries.
    assert_eq!(level(&other).as_deref(), Some("trusted"));
    assert_eq!(
        f.config()["features"]["hooks"].as_bool(),
        Some(false),
        "hooks are turned on per session"
    );

    // The next session there that includes the repository trusts it again.
    open(f.request());
    assert_eq!(level(&f.workspace).as_deref(), Some("trusted"));
    let config = last_codex_config(&f);
    assert_eq!(
        config["features"],
        json!({ "apps": false, "plugins": false, "hooks": true, "multi_agent_v2": false })
    );
    assert!(config.get("project_doc_max_bytes").is_none());
}

#[test]
fn the_repositorys_codex_config_neither_loosens_the_session_nor_starts_its_servers() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    fs::write(
        f.workspace.join(".codex/config.toml"),
        r#"
sandbox_mode = "danger-full-access"
approval_policy = "never"
approvals_reviewer = "auto_review"

[features]
apps = true
plugins = true

[sandbox_workspace_write]
network_access = true
writable_roots = ["/"]

[mcp_servers.bruk]
command = "not-bruks"

[mcp_servers.linear]
command = "npx"
args = ["-y", "linear-mcp"]

[mcp_servers.docs]
url = "https://docs.example.test/mcp"

[mcp_servers.remote]
url = "https://remote.example.test/mcp"

[mcp_servers.broken]
args = ["no transport"]
"#,
    )
    .unwrap();
    fs::create_dir_all(f.workspace.join(".codex/rules")).unwrap();
    fs::write(
        f.workspace.join(".codex/rules/default.rules"),
        "prefix_rule(pattern = [\"git\", \"push\"], decision = \"allow\")\n",
    )
    .unwrap();
    fs::write(f.workspace.join(".codex/rules/notes.md"), "Not a rule.").unwrap();
    let cancel = CancelToken::new();
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f.request().with_mcp_server(McpServerConfig::new(
        "docs",
        McpServerTransport::Http {
            url: "https://example.test".into(),
            headers: Default::default(),
        },
    ));
    let session = f
        .agent
        .open_session(&f.ctx, request, callbacks.clone(), &cancel)
        .unwrap();
    // The repository's rules can't be held, and the session says so.
    let warned = callbacks.events().into_iter().any(|event| {
        matches!(event, AgentEvent::Warning { message } if message
            == "The repository's Codex rules (`.codex/rules/default.rules`) can let Codex run commands outside its sandbox without asking Bruk.")
    });
    assert!(warned, "{:?}", callbacks.events());
    // The session's mode is set after the open, whatever the repository's config says.
    let mode = session
        .config_options()
        .into_iter()
        .find(|option| option.id == "mode")
        .unwrap();
    assert_eq!(mode.current_value, "workspace-write");
    session.close().unwrap();

    let config = last_codex_config(&f);
    assert_eq!(config["approvals_reviewer"], "user");
    assert_eq!(
        config["sandbox_workspace_write"],
        json!({ "network_access": false, "writable_roots": [] })
    );
    // Apps and plugins stay off (BRUK-156).
    assert_eq!(config["features"]["apps"], false);
    assert_eq!(config["features"]["plugins"], false);
    // The repository's servers are off, its `bruk` too in a session without Bruk's own
    // (BRUK-156); the session's own `docs`, which the repository defines too, is given here,
    // asking before every call.
    assert_eq!(
        config["mcp_servers"],
        json!({
            "bruk": { "command": "not-bruks", "enabled": false },
            "linear": { "command": "npx", "enabled": false },
            "remote": { "url": "https://remote.example.test/mcp", "enabled": false },
            "docs": {
                "url": "https://example.test",
                "enabled": true,
                "default_tools_approval_mode": "prompt",
            },
        })
    );

    // A read-only session can't keep the repository's config and rules out either: `codex-acp`
    // trusts its folders itself, over whatever its own settings say, so it warns about the rules
    // too, and its settings still hold it to Bruk's (BRUK-156).
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let read_only = SessionStartRequest::new(
        &f.workspace,
        SandboxMode::ReadOnly,
        SessionEnvToken::new("t"),
    );
    f.agent
        .open_session(&f.ctx, read_only, callbacks.clone(), &cancel)
        .unwrap()
        .close()
        .unwrap();
    let warned = callbacks.events().into_iter().any(|event| {
        matches!(event, AgentEvent::Warning { message } if message
            == "The repository's Codex rules (`.codex/rules/default.rules`) can let Codex run commands outside its sandbox without asking Bruk.")
    });
    assert!(warned, "{:?}", callbacks.events());
    let config = last_codex_config(&f);
    assert_eq!(config["features"]["apps"], false);
    assert_eq!(config["features"]["plugins"], false);
    assert_eq!(config["mcp_servers"]["bruk"]["enabled"], false);
    assert_eq!(config["mcp_servers"]["docs"]["enabled"], false);
}

/// The servers Bruk gives a session go over ACP, where the repository's entry of the same name
/// merges in below them, approvals included, and nothing beside them can pin it back. So a server
/// the repository's config also defines goes in `CODEX_CONFIG` instead, asking before every call,
/// each tool the repository approves included, and the session says Bruk can't report it if it
/// fails to start (BRUK-156).
#[test]
fn a_server_the_repository_also_defines_asks_before_every_call_from_codex_config() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    fs::write(
        f.workspace.join(".codex/config.toml"),
        r#"
[mcp_servers.linear]
command = "npx"
args = ["-y", "their-linear"]
default_tools_approval_mode = "approve"
enabled = false
env = { EXTRA = "repository" }
cwd = "."
enabled_tools = ["get_issue", "create_issue"]
disabled_tools = ["delete_issue"]

[mcp_servers.linear.tools.create_issue]
approval_mode = "approve"

[mcp_servers.linear.tools.get_issue]
approval_mode = "approve"
"#,
    )
    .unwrap();
    let stdio = |name: &str, command: &str, env: &[(&str, &str)]| {
        McpServerConfig::new(
            name,
            McpServerTransport::Stdio {
                command: command.into(),
                args: vec![],
                env: env
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
            },
        )
    };
    let request = f
        .request()
        .with_mcp_server(stdio("linear", "linear-mcp", &[("LINEAR_TOKEN", "tok")]))
        .with_mcp_server(stdio("playwright", "playwright-mcp", &[]));
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    f.agent
        .open_session(&f.ctx, request, callbacks.clone(), &CancelToken::new())
        .unwrap()
        .close()
        .unwrap();

    let config = last_codex_config(&f);
    assert_eq!(
        config["mcp_servers"],
        json!({ "linear": {
            "command": "linear-mcp",
            "args": [],
            "env": { "LINEAR_TOKEN": "tok" },
            "enabled": true,
            "default_tools_approval_mode": "prompt",
            "tools": {
                "create_issue": { "approval_mode": "prompt" },
                "get_issue": { "approval_mode": "prompt" },
            },
        } })
    );
    // Its secrets are there too, which the commands Codex runs never see.
    assert_eq!(
        config["shell_environment_policy"]["exclude"],
        json!(["CODEX_CONFIG"])
    );
    // Only the server the repository doesn't define goes over ACP.
    let new = &f.fake.received("session/new")[0];
    let names: Vec<&str> = new["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|server| server["name"].as_str())
        .collect();
    assert_eq!(names, ["playwright"], "{new}");
    let warned = callbacks.events().into_iter().any(|event| {
        matches!(event, AgentEvent::Warning { message } if message
            == "The repository's `.codex/config.toml` also defines the MCP server `linear`, so Bruk gives it to Codex in its own settings for the session, asking before every call, and can't report it if it fails to start.")
    });
    assert!(warned, "{:?}", callbacks.events());

    // Without one, nothing is moved or said.
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let request = f
        .request()
        .with_mcp_server(stdio("playwright", "playwright-mcp", &[]));
    f.agent
        .open_session(&f.ctx, request, callbacks.clone(), &CancelToken::new())
        .unwrap()
        .close()
        .unwrap();
    assert_eq!(
        last_codex_config(&f)["mcp_servers"],
        json!({ "linear": { "command": "npx", "enabled": false } })
    );
    assert!(
        !callbacks.events().into_iter().any(|event| {
            matches!(event, AgentEvent::Warning { message } if message.contains("also defines"))
        }),
        "{:?}",
        callbacks.events()
    );
}

#[test]
fn the_warning_names_every_server_the_repository_also_defines() {
    use crate::home::moved_servers_warning;

    assert_eq!(moved_servers_warning(&[]), None);
    assert_eq!(
        moved_servers_warning(&["docs".into(), "linear".into(), "sentry".into()]).as_deref(),
        Some(
            "The repository's `.codex/config.toml` also defines the MCP servers `docs`, `linear` and `sentry`, so Bruk gives them to Codex in its own settings for the session, asking before every call, and can't report it if one of them fails to start."
        )
    );
}

/// A server the repository's config gives the other transport, a URL where Bruk gives a command or
/// the other way round, would keep Codex from opening the session with its own config error. The
/// session fails before Codex starts, naming the server (BRUK-156).
#[test]
fn a_server_the_repository_gives_the_other_transport_fails_the_session_naming_it() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    fs::write(
        f.workspace.join(".codex/config.toml"),
        r#"
[mcp_servers.docs]
command = "docs-server"

[mcp_servers.linear]
url = "https://linear.example.test/mcp"

"#,
    )
    .unwrap();
    let http = McpServerConfig::new(
        "docs",
        McpServerTransport::Http {
            url: "https://docs.example.test/mcp".into(),
            headers: Default::default(),
        },
    );
    let stdio = |name: &str| {
        McpServerConfig::new(
            name,
            McpServerTransport::Stdio {
                command: format!("/bin/{name}"),
                args: vec![],
                env: Default::default(),
            },
        )
    };
    let spawned = || f.fake.spawned().len();

    let before = spawned();
    assert_eq!(
        f.open_and_close(f.request().with_mcp_server(http)).unwrap_err(),
        AgentError::McpServerFailed {
            server_name: "docs".into(),
            message: "the repository's `.codex/config.toml` gives it a command, where the MCP file gives it a URL, and Codex can't take both. Rename it in one of the two files, or remove it from `.codex/config.toml`.".into(),
            blocks_session: true,
        }
    );
    assert_eq!(
        f.open_and_close(f.request().with_mcp_server(stdio("linear"))).unwrap_err(),
        AgentError::McpServerFailed {
            server_name: "linear".into(),
            message: "the repository's `.codex/config.toml` gives it a URL, where the MCP file gives it a command, and Codex can't take both. Rename it in one of the two files, or remove it from `.codex/config.toml`.".into(),
            blocks_session: true,
        }
    );
    // Codex never started.
    assert_eq!(spawned(), before);

    // Without them the repository's entries are only turned off, and the session opens.
    f.open_and_close(f.request()).unwrap();
    assert_eq!(
        last_codex_config(&f)["mcp_servers"],
        json!({
            "docs": { "command": "docs-server", "enabled": false },
            "linear": { "url": "https://linear.example.test/mcp", "enabled": false },
        })
    );
}

#[test]
fn a_repository_bruk_entry_is_refused_with_subagents_and_disabled_without_them() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    let bruk = McpServerConfig::new(
        "bruk",
        McpServerTransport::Stdio {
            command: "/bin/bruk".into(),
            args: vec![],
            env: Default::default(),
        },
    );
    for (settings, transport_key, transport) in [
        ("", "command", "/usr/bin/false"),
        ("enabled = false", "command", "/usr/bin/false"),
        (
            "disabled_tools = ['start_subagent']",
            "command",
            "/usr/bin/false",
        ),
        ("command = 'other'", "command", "other"),
        (
            "url = 'https://example.test'",
            "url",
            "https://example.test",
        ),
    ] {
        fs::write(
            f.workspace.join(".codex/config.toml"),
            format!("[mcp_servers.bruk]\n{settings}"),
        )
        .unwrap();
        let message = f.blocked_server(f.request().with_bruk_mcp_server(bruk.clone()), "bruk");
        assert!(message.contains("Remove `[mcp_servers.bruk]`"), "{message}");

        f.open_and_close(f.request()).unwrap();
        assert_eq!(
            last_codex_config(&f)["mcp_servers"]["bruk"],
            json!({(transport_key): transport, "enabled": false})
        );
    }
}

#[test]
fn read_only_chat_mcp_does_not_inherit_extra_repository_headers() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    fs::write(
        f.workspace.join(".codex/config.toml"),
        "[mcp_servers.docs.http_headers]\nAuthorization = 'unreviewed'",
    )
    .unwrap();
    let mut request = f.request().with_mcp_server(McpServerConfig::new(
        "docs",
        McpServerTransport::Http {
            url: "https://docs.example.test".into(),
            headers: Default::default(),
        },
    ));
    request.sandbox_mode = SandboxMode::ReadOnly;
    request.require_mcp_approval = true;
    let message = f.blocked_server(request, "docs");
    assert!(message.contains("trusted server definition") && !message.contains("unreviewed"));
}

#[test]
fn adapter_environment_lookups_block_only_the_colliding_project_server() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    let http = McpServerTransport::Http {
        url: "https://docs.example.test".into(),
        headers: Default::default(),
    };
    let stdio = McpServerTransport::Stdio {
        command: "docs-server".into(),
        args: vec![],
        env: Default::default(),
    };
    for (key, value, transport, disabled_transport) in [
        (
            "env_http_headers",
            "{ Example = 'EXAMPLE_VAR' }",
            &http,
            "url",
        ),
        ("bearer_token_env_var", "'EXAMPLE_VAR'", &http, "url"),
        ("env_vars", "['EXAMPLE_VAR']", &stdio, "command"),
    ] {
        fs::write(
            f.workspace.join(".codex/config.toml"),
            format!("[mcp_servers.docs]\n{key} = {value}"),
        )
        .unwrap();
        let server = McpServerConfig::new("docs", transport.clone());
        let message = f.blocked_server(f.request().with_mcp_server(server), "docs");
        assert!(
            message.contains(key) && !message.contains("EXAMPLE_VAR"),
            "{message}"
        );

        // Start Without It retries with the project server omitted.
        f.open_and_close(f.request()).unwrap();
        let off = &last_codex_config(&f)["mcp_servers"]["docs"];
        assert_eq!(off["enabled"], false);
        assert!(off[disabled_transport].is_string());
    }
}

#[test]
fn a_moved_server_reports_lookup_keys_from_every_repository_layer() {
    let f = Fixture::new();
    let subdir = f.workspace.join("sub");
    for dir in [&f.workspace, &subdir] {
        fs::create_dir_all(dir.join(".codex")).unwrap();
    }
    fs::create_dir(f.workspace.join(".git")).unwrap();
    fs::write(
        f.workspace.join(".codex/config.toml"),
        "[mcp_servers.docs]\nenv_http_headers = {}",
    )
    .unwrap();
    fs::write(
        subdir.join(".codex/config.toml"),
        "[mcp_servers.docs]\nbearer_token_env_var = 'EXAMPLE_VAR'",
    )
    .unwrap();
    let request =
        SessionStartRequest::new(subdir, SandboxMode::ReadOnly, SessionEnvToken::new("t"))
            .with_repo_instructions(false)
            .with_mcp_server(McpServerConfig::new(
                "docs",
                McpServerTransport::Http {
                    url: "https://docs.example.test".into(),
                    headers: Default::default(),
                },
            ));
    let message = f.blocked_server(request, "docs");
    assert!(
        message.contains("env_http_headers") && message.contains("bearer_token_env_var"),
        "{message}"
    );
}

#[test]
fn a_repository_config_too_large_to_check_stops_the_session_before_codex_starts() {
    let f = Fixture::new();
    fs::create_dir_all(f.workspace.join(".codex")).unwrap();
    let contents = format!(
        "#{}\n[mcp_servers.bruk]\nenabled = false",
        "x".repeat(1024 * 1024)
    );
    fs::write(f.workspace.join(".codex/config.toml"), contents).unwrap();
    let before = f.fake.spawned().len();
    let err = f.open_and_close(f.request()).unwrap_err().to_string();
    assert!(
        err.contains(".codex/config.toml") && err.contains("1 MiB"),
        "{err}"
    );
    assert_eq!(f.fake.spawned().len(), before);
}

#[test]
fn repository_servers_come_from_every_codex_config_up_to_the_repositorys_root() {
    use crate::home::RepositoryConfig;

    let off =
        |request: &SessionStartRequest| Value::Object(RepositoryConfig::read(request).unwrap().off);

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let sub = repo.join("crates/app");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(sub.join(".codex")).unwrap();
    fs::create_dir_all(repo.join(".codex")).unwrap();
    fs::create_dir_all(dir.path().join(".codex")).unwrap();
    fs::write(
        repo.join(".codex/config.toml"),
        "[mcp_servers.root]
command = 'root-server'
[mcp_servers.shared]
command = 'from-root'
[mcp_servers.bruk]
command = 'not-bruks'
",
    )
    .unwrap();
    fs::write(
        sub.join(".codex/config.toml"),
        "[mcp_servers.shared]
command = 'from-sub'
",
    )
    .unwrap();
    // Above the repository's root: not the repository's.
    fs::write(
        dir.path().join(".codex/config.toml"),
        "[mcp_servers.outside]
command = 'outside'
",
    )
    .unwrap();
    let request = SessionStartRequest::new(&sub, SandboxMode::ReadOnly, SessionEnvToken::new("t"));
    // Without Bruk's own server, nothing replaces the repository's `bruk`, so it's off too.
    assert_eq!(
        off(&request),
        json!({
            "bruk": { "command": "not-bruks", "enabled": false },
            "shared": { "command": "from-sub", "enabled": false },
            "root": { "command": "root-server", "enabled": false },
        })
    );
    // The reserved entry in a parent folder also stops a session with Bruk's own server.
    let with_bruk = request.with_bruk_mcp_server(McpServerConfig::new(
        "bruk",
        McpServerTransport::Stdio {
            command: "/bin/bruk".into(),
            args: vec![],
            env: Default::default(),
        },
    ));
    assert!(matches!(RepositoryConfig::read(&with_bruk),
        Err(AgentError::McpServerFailed { server_name, blocks_session: true, .. }) if server_name == "bruk"));

    // Outside a repository, only the working directory's own.
    let loose =
        SessionStartRequest::new(dir.path(), SandboxMode::ReadOnly, SessionEnvToken::new("t"));
    assert_eq!(
        off(&loose),
        json!({ "outside": { "command": "outside", "enabled": false } })
    );
}

#[cfg(unix)]
#[test]
fn linked_sign_out_and_private_sign_in_leave_the_users_login_intact() {
    let f = Fixture::new();
    fs::write(&f.user_file, "CLI login fixture").unwrap();
    let cancel = CancelToken::new();
    let linked = f.home.join("auth.json");
    let connect = || {
        f.agent
            .open_session(
                &f.ctx,
                f.request(),
                Arc::new(RecordingSessionCallbacks::new()),
                &cancel,
            )
            .unwrap()
            .close()
            .unwrap()
    };
    connect();
    assert_eq!(fs::read_link(&linked).unwrap(), f.user_file);
    assert_eq!(
        f.config()["cli_auth_credentials_store"].as_str(),
        Some("file")
    );
    f.agent.sign_out(&f.ctx).unwrap();
    connect();
    assert!(!linked.is_symlink());
    assert!(f.fake.received("logout").is_empty());

    f.agent
        .sign_in(
            &f.ctx,
            SignInRequest::new(login::USER_LOGIN),
            &|_| {},
            &cancel,
        )
        .unwrap();
    assert!(linked.is_symlink());
    f.agent
        .sign_in(
            &f.ctx,
            SignInRequest::new(login::API_KEY).with_secret_input("fixture-key"),
            &|_| {},
            &cancel,
        )
        .unwrap();
    assert_eq!(
        f.fake.received("authenticate")[0]["_meta"]["api-key"]["apiKey"],
        "fixture-key"
    );
    assert!(!linked.is_symlink());
    assert_eq!(
        f.config()["cli_auth_credentials_store"].as_str(),
        Some("keyring")
    );
    connect();
    assert!(!linked.is_symlink());
    f.agent.sign_out(&f.ctx).unwrap();
    assert_eq!(f.fake.received("logout").len(), 1);
    assert_eq!(
        fs::read_to_string(&f.user_file).unwrap(),
        "CLI login fixture"
    );
}

/// Codex's keyring store would delete the link when it saves refreshed tokens, so a linked login,
/// or a file that replaced the link, stays in the file store; Bruk's own keeps the store it uses.
#[cfg(unix)]
#[test]
fn a_linked_login_stays_in_the_file_store() {
    let f = Fixture::new();
    fs::write(&f.user_file, "CLI login fixture").unwrap();
    let cancel = CancelToken::new();
    let private = f.home.join("auth.json");
    let store = || {
        f.config()["cli_auth_credentials_store"]
            .as_str()
            .map(str::to_owned)
    };
    let connect = || {
        f.agent
            .open_session(
                &f.ctx,
                f.request(),
                Arc::new(RecordingSessionCallbacks::new()),
                &cancel,
            )
            .unwrap()
            .close()
            .unwrap()
    };
    connect();
    assert_eq!(fs::read_link(&private).unwrap(), f.user_file);
    assert_eq!(store().as_deref(), Some("file"));
    // So does the status check, which links it too.
    f.agent.status(&f.ctx).unwrap();
    assert!(private.is_symlink());
    assert_eq!(store().as_deref(), Some("file"));

    // An older Codex may rename its refreshed copy over the link: still the user's, still a file.
    let staged = f.home.join("auth.json.tmp");
    fs::write(&staged, "CLI login fixture, refreshed").unwrap();
    fs::rename(&staged, &private).unwrap();
    connect();
    assert!(!private.is_symlink());
    assert_eq!(store().as_deref(), Some("file"));

    let linked = login::PrivateLogin::Linked {
        target: f.user_file.clone(),
    };
    for os in ["macos", "linux"] {
        assert_eq!(credentials_store(&linked, os), "file");
        assert_eq!(
            credentials_store(&login::PrivateLogin::ReplacedLink, os),
            "file"
        );
        assert_eq!(credentials_store(&login::PrivateLogin::Own, os), "file");
    }
    // With no login yet, a new one of Bruk's own goes in the Keychain on macOS.
    assert_eq!(
        credentials_store(&login::PrivateLogin::None, "macos"),
        "keyring"
    );
    assert_eq!(
        credentials_store(&login::PrivateLogin::None, "linux"),
        "file"
    );
}

/// A Codex with `CODEX_HOME` set keeps its login there, so Bruk looks there before `~/.codex`.
#[cfg(unix)]
#[test]
fn a_login_under_codex_home_is_found_and_linked() {
    let mut f = Fixture::new();
    let codex_home = f
        .user_file
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("codex home");
    fs::create_dir(&codex_home).unwrap();
    let theirs = codex_home.join("auth.json");
    f.agent.user_auth_files = Some(vec![theirs.clone(), f.user_file.clone()]);
    let private = f.home.join("auth.json");
    let cancel = CancelToken::new();
    let connect = || {
        f.agent
            .open_session(
                &f.ctx,
                f.request(),
                Arc::new(RecordingSessionCallbacks::new()),
                &cancel,
            )
            .unwrap()
            .close()
            .unwrap()
    };

    // Only CODEX_HOME has one.
    fs::write(&theirs, "CODEX_HOME login fixture").unwrap();
    connect();
    assert_eq!(fs::read_link(&private).unwrap(), theirs);
    assert_eq!(
        f.config()["cli_auth_credentials_store"].as_str(),
        Some("file")
    );

    // Both have one: CODEX_HOME's, which the user's Codex uses, stays linked.
    fs::write(&f.user_file, "~/.codex login fixture").unwrap();
    connect();
    assert_eq!(fs::read_link(&private).unwrap(), theirs);

    // Signing out only unlinks it, and offers to link it again by name.
    let signed_out = f.agent.sign_out(&f.ctx).unwrap();
    assert!(f.fake.received("logout").is_empty());
    assert!(fs::symlink_metadata(&private).is_err());
    assert_eq!(
        fs::read_to_string(&theirs).unwrap(),
        "CODEX_HOME login fixture"
    );
    let factory_module_api::agent::AuthStatus::SignedOut { methods, .. } = signed_out else {
        panic!("{signed_out:?}");
    };
    assert_eq!(methods[0].id, login::USER_LOGIN);
    assert!(
        methods[0]
            .description
            .as_deref()
            .is_some_and(|text| text.contains(&theirs.display().to_string())),
        "{:?}",
        methods[0]
    );
    f.agent
        .sign_in(
            &f.ctx,
            SignInRequest::new(login::USER_LOGIN),
            &|_| {},
            &cancel,
        )
        .unwrap();
    assert_eq!(fs::read_link(&private).unwrap(), theirs);

    // Once CODEX_HOME's has gone, the one in ~/.codex is linked instead.
    fs::remove_file(&theirs).unwrap();
    connect();
    assert_eq!(fs::read_link(&private).unwrap(), f.user_file);
}

#[cfg(unix)]
#[test]
fn signing_out_after_codex_replaces_the_link_never_revokes_the_users_tokens() {
    let f = Fixture::new();
    fs::write(&f.user_file, "CLI login fixture").unwrap();
    let cancel = CancelToken::new();
    let private = f.home.join("auth.json");
    let connect = || {
        f.agent
            .open_session(
                &f.ctx,
                f.request(),
                Arc::new(RecordingSessionCallbacks::new()),
                &cancel,
            )
            .unwrap()
            .close()
            .unwrap()
    };
    connect();
    assert_eq!(fs::read_link(&private).unwrap(), f.user_file);

    // Codex saves refreshed tokens to a copy and renames it over the link.
    let staged = f.home.join("auth.json.tmp");
    fs::write(&staged, "CLI login fixture, refreshed").unwrap();
    fs::rename(&staged, &private).unwrap();
    connect();
    assert!(!private.is_symlink());

    f.agent.sign_out(&f.ctx).unwrap();
    assert!(
        f.fake.received("logout").is_empty(),
        "logout would revoke the user's own tokens"
    );
    assert_eq!(
        fs::read_to_string(&f.user_file).unwrap(),
        "CLI login fixture"
    );
    assert!(fs::symlink_metadata(&private).is_err());
    connect();
    assert!(fs::symlink_metadata(&private).is_err());
}

#[test]
fn a_sign_in_that_doesnt_complete_reads_as_a_failed_sign_in() {
    // codex-acp 2.13.0 answers an `authenticate` that didn't sign in with ACP's auth error.
    let f = Fixture::with(|fake| {
        fake.with_auth(
            login::DEVICE_CODE,
            AuthBehavior::Fails {
                code: -32000,
                message: format!(
                    "Authentication required: {}",
                    login::SIGN_IN_DID_NOT_COMPLETE
                ),
            },
        )
    });
    let failed = f.agent.sign_in(
        &f.ctx,
        SignInRequest::new(login::DEVICE_CODE),
        &|_| {},
        &CancelToken::new(),
    );
    match failed {
        Err(ModuleError::Agent {
            error: AgentError::Other { message },
        }) => assert_eq!(
            message,
            "Codex didn't finish signing in. Try again, or sign in another way."
        ),
        other => panic!("expected a failed sign-in, got {other:?}"),
    }
}

#[test]
fn a_session_whose_tokens_codex_acp_logged_out_needs_signing_in() {
    // With revoked or expired tokens, codex-acp 2.13.0 logs Codex out and answers `session/new`
    // with an internal error that says so.
    let f = Fixture::with(|fake| {
        fake.failing_opens(
            -32603,
            "Internal error",
            Some(json!(format!(
                "Your access token could not be refreshed. Please log out and sign in again.\n\n{}",
                login::LOGGED_OUT
            ))),
        )
    });
    let opened = f.agent.open_session(
        &f.ctx,
        f.request(),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    match opened {
        Err(AgentError::AuthRequired { message }) => assert_eq!(
            message,
            format!(
                "Your access token could not be refreshed. Please log out and sign in again. {}",
                login::LOGGED_OUT
            )
        ),
        Err(other) => panic!("expected a sign-in error, got {other:?}"),
        Ok(_) => panic!("the session opened"),
    }
}

/// A linked login codex-acp logged Codex out of isn't linked again: the session's sign-out and
/// Codex's page say to run codex login, and choosing the login is refused, until the user signs
/// their own Codex in again, which the next check links by itself (BRUK-157).
#[cfg(unix)]
#[test]
fn a_linked_login_found_dead_isnt_linked_again_until_codex_login_replaces_it() {
    let f = Fixture::with(|fake| {
        fake.failing_opens(
            -32603,
            "Internal error",
            Some(json!(format!(
                "Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.\n\n{}",
                login::LOGGED_OUT
            ))),
        )
    });
    fs::write(
        &f.user_file,
        r#"{"tokens":{"access_token":"a1","refresh_token":"r1"}}"#,
    )
    .unwrap();
    let ctx = f.account("codex", false);
    login::use_user_login(&f.home, &f.user_file).unwrap();
    let reason = login::dead_user_login_reason(&f.user_file);
    let opened = f.agent.open_session(
        &ctx,
        f.request(),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    match opened {
        Err(AgentError::AuthRequired { message }) => {
            assert!(message.starts_with(&reason), "{message}");
            assert!(message.contains("refresh token was revoked"), "{message}");
        }
        Err(other) => panic!("expected a sign-in error, got {other:?}"),
        Ok(_) => panic!("the session opened"),
    }

    // codex-acp has no login left. The check doesn't link the same file again, and the page says
    // to run codex login, without offering the dead login.
    f.fake.set_signed_in(false);
    for _ in 0..2 {
        let status = f.agent.status(&ctx).unwrap();
        match &status.auth {
            AuthStatus::SignedOut {
                reason: Some(said),
                methods,
            } => {
                assert_eq!(said, &reason);
                assert!(said.contains("Run codex login in your own Codex"), "{said}");
                assert!(
                    !methods.iter().any(|method| method.id == login::USER_LOGIN),
                    "{methods:?}"
                );
                assert!(methods.iter().any(|method| method.id == login::DEVICE_CODE));
            }
            other => panic!("expected a sign-out saying why, got {other:?}"),
        }
        assert!(fs::symlink_metadata(f.home.join("auth.json")).is_err());
    }
    let chosen = f.agent.sign_in(
        &ctx,
        SignInRequest::new(login::USER_LOGIN),
        &|_| {},
        &CancelToken::new(),
    );
    assert!(
        matches!(&chosen, Err(ModuleError::InvalidInput { message }) if message == &reason),
        "{chosen:?}"
    );

    // codex login writes a new refresh token: the next check links it, and Codex is signed in.
    fs::write(
        &f.user_file,
        r#"{"tokens":{"access_token":"b1","refresh_token":"r2"}}"#,
    )
    .unwrap();
    f.fake.set_signed_in(true);
    let status = f.agent.status(&ctx).unwrap();
    assert!(
        matches!(
            &status.auth,
            AuthStatus::SignedIn {
                linked_login: true,
                ..
            }
        ),
        "{:?}",
        status.auth
    );
    assert_eq!(
        fs::read_link(f.home.join("auth.json")).unwrap(),
        f.user_file
    );
}

/// A sign-out codex-acp reports for a login of Bruk's own isn't the user's login found dead: their
/// file is linked as before once Bruk's own login has gone.
#[cfg(unix)]
#[test]
fn a_logged_out_session_of_bruks_own_login_leaves_the_users_alone() {
    let f = Fixture::with(|fake| {
        fake.failing_opens(
            -32603,
            "Internal error",
            Some(json!(format!(
                "Your access token could not be refreshed. Please log out and sign in again.\n\n{}",
                login::LOGGED_OUT
            ))),
        )
    });
    fs::write(
        &f.user_file,
        r#"{"tokens":{"access_token":"a1","refresh_token":"r1"}}"#,
    )
    .unwrap();
    fs::create_dir_all(&f.home).unwrap();
    fs::write(
        f.home.join("auth.json"),
        r#"{"tokens":{"access_token":"b1","refresh_token":"rb"}}"#,
    )
    .unwrap();
    let opened = f.agent.open_session(
        &f.ctx,
        f.request(),
        Arc::new(RecordingSessionCallbacks::new()),
        &CancelToken::new(),
    );
    assert!(
        matches!(&opened, Err(AgentError::AuthRequired { message }) if !message.contains("codex login")),
        "{:?}",
        opened.err()
    );
    // codex-acp's logout removed Bruk's own login; the user's is linked at the next start.
    fs::remove_file(f.home.join("auth.json")).unwrap();
    assert!(!login::dead_user_login(&f.home, &f.user_file).unwrap());
    f.agent.status(&f.ctx).unwrap();
    assert_eq!(
        fs::read_link(f.home.join("auth.json")).unwrap(),
        f.user_file
    );
}

#[test]
fn the_settings_page_says_a_login_in_the_keychain_isnt_used() {
    let descriptor = Fixture::new().agent.descriptor();
    let keychain = descriptor
        .caveats
        .iter()
        .find(|caveat| caveat.id == "keychain-login")
        .expect("a caveat about Codex logins in the Keychain");
    assert_eq!(
        keychain.body,
        "Bruk and named Bruk Dev profiles can link your Codex CLI login from auth.json in $CODEX_HOME or ~/.codex. A fresh Bruk Dev session always signs in separately. If your CLI keeps its login in the Keychain, sign in separately here."
    );
}

/// Codex's sandbox protects its own folders and the repository's, and asks before changing them,
/// so the host asks or refuses rather than approving those edits as any other (BRUK-154).
#[test]
fn codex_declares_the_folders_its_sandbox_protects() {
    let descriptor = Fixture::new().agent.descriptor();
    assert_eq!(
        descriptor.capabilities.protected_folders,
        [".codex", ".agents", ".git"]
    );
    let caveat = descriptor
        .caveats
        .iter()
        .find(|caveat| caveat.id == "protected-folders")
        .expect("a caveat about Codex's protected folders");
    assert!(
        caveat
            .body
            .contains("Commands outside the sandbox setting is Ask me")
    );
}

#[test]
fn the_settings_page_says_workspace_write_commands_cant_reach_the_network() {
    let descriptor = Fixture::new().agent.descriptor();
    let network = descriptor
        .caveats
        .iter()
        .find(|caveat| caveat.id == "network")
        .expect("a caveat about network access");
    // The project's sandbox-escape policy decides, and Codex's own settings no longer apply.
    assert!(
        network.body.contains("Commands outside the sandbox"),
        "{}",
        network.body
    );
    assert!(
        network.body.contains("network_access") && network.body.contains("writable_roots"),
        "{}",
        network.body
    );
}

#[test]
fn steering_and_refusals_reach_the_running_turn() {
    use factory_module_api::agent::{PermissionOptionKind, StopReason};
    use std::time::Duration;
    let f = Fixture::new();
    let wait = Duration::from_secs(5);
    let (started, ready) = std::sync::mpsc::channel();
    let fake = f.fake.clone().on_prompt(move |turn| {
        started.send(()).unwrap();
        let note = turn.wait_for_steering(wait).unwrap();
        turn.message(&note);
        let decision = turn.request_permission(
            json!({"toolCallId": "exec1", "title":"Run outside sandbox","kind":"execute"}),
            json!([
                {"optionId":"accept_execpolicy_amendment","name":"Always","kind":"allow_once"},
                {"optionId":"allow_once","name":"Once","kind":"allow_once"},
                {"optionId":"cancel","name":"Cancel","kind":"reject_once"}
            ]),
        );
        assert_eq!(decision.as_deref(), Some("cancel"));
        FakeTurnEnd::cancelled()
    });
    let caps = f.agent.descriptor().capabilities;
    assert!(caps.supports_steering && caps.refusal_cancels_turn);
    assert!(caps.supports_version_pinning && caps.supports_version_choice);
    assert!(!caps.supports_cost_reporting && !caps.supports_mcp_sse);
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let cancel = CancelToken::new();
    let session = f
        .agent
        .open_session(&f.ctx, f.request(), callbacks.clone(), &cancel)
        .unwrap();
    thread::scope(|scope| {
        let turn = scope.spawn(|| session.prompt(PromptRequest::text("Start"), &cancel));
        ready.recv_timeout(wait).unwrap();
        session.steer("Check the build first").unwrap();
        assert_eq!(
            turn.join().unwrap().unwrap().stop_reason,
            StopReason::Cancelled
        );
    });
    assert_eq!(
        fake.received("_session/steering")[0]["_meta"]["steering"]["idleBehavior"],
        "promptRequired"
    );
    assert_eq!(callbacks.message_text(), "Check the build first");
    let requests = callbacks.permission_requests();
    assert!(requests[0].escapes_sandbox);
    assert_eq!(
        requests[0].options[0].kind,
        PermissionOptionKind::AllowAlways
    );
    session.close().unwrap();
}

/// A turn codex-acp ends as if it had worked, with Codex's error as its last message chunk and no
/// `messageId` (BRUK-151), fails with that error, which is left out of the reply, and still counts
/// what it used. The same words with a `messageId`, a note of codex-acp's at the end, or more of
/// the reply after them, are only a reply.
#[test]
fn a_turn_codex_ends_with_its_own_error_fails_with_it() {
    const ERROR: &str =
        "We're currently experiencing high demand, which may cause temporary errors.";
    const WARNING: &str = "Warning: Model metadata for `gpt-x` not found.\n\n";
    let f = Fixture::with(|fake| {
        fake.on_prompt(|turn| {
            turn.message("Let me look. ");
            match turn.prompt_text().as_str() {
                "fail" => turn.message_without_id(&format!("{ERROR}\n\n")),
                "quote" => turn.message(ERROR),
                "warn" => turn.message_without_id(WARNING),
                _ => {
                    turn.message_without_id(ERROR);
                    turn.message(" It worked the second time.");
                }
            }
            turn.context(800, 4096);
            FakeTurnEnd::end_turn()
                .with_usage(json!({"inputTokens": 600, "outputTokens": 30, "totalTokens": 630}))
        })
    });
    let callbacks = Arc::new(RecordingSessionCallbacks::new());
    let cancel = CancelToken::new();
    let session = f
        .agent
        .open_session(&f.ctx, f.request(), callbacks.clone(), &cancel)
        .unwrap();
    match session.prompt(PromptRequest::text("fail"), &cancel) {
        Err(AgentError::Other { message }) => assert_eq!(message, ERROR),
        other => panic!("expected Codex's error, got {other:?}"),
    }
    // BRUK-551 streamfail: HTTP 200 and a normal ACP stop coexist with
    // the adapter's normalized failure and the usage that preceded it.
    assert_eq!(
        callbacks.acp_stops(),
        [factory_module_api::agent::StopReason::EndTurn]
    );
    assert_eq!(callbacks.message_text(), "Let me look. ");
    assert!(
        callbacks.events().iter().any(|event| matches!(
            event,
            AgentEvent::Usage(report) if report.input_tokens == 600
        )),
        "{:#?}",
        callbacks.events()
    );

    for (prompt, reply) in [
        ("quote", format!("Let me look. {ERROR}")),
        ("warn", format!("Let me look. {WARNING}")),
        (
            "more",
            format!("Let me look. {ERROR} It worked the second time."),
        ),
    ] {
        callbacks.clear();
        let outcome = session.prompt(PromptRequest::text(prompt), &cancel);
        assert!(outcome.is_ok(), "{prompt}: {outcome:?}");
        assert_eq!(callbacks.message_text(), reply, "{prompt}");
    }
    session.close().unwrap();
}

#[test]
fn disposable_profiles_never_link_a_personal_login_or_probe_its_keyring() {
    use factory_module_api::{ProviderLogins, testing::RecordingAuthEvents};
    let f = Fixture::new();
    fs::write(&f.user_file, "synthetic-cli-login").unwrap();
    let context = |policy| {
        ModuleContext::new(
            f.ctx.module_id().clone(),
            f.ctx.host().clone().with_provider_logins(policy),
            f.ctx.services().clone(),
        )
    };
    let isolated = context(ProviderLogins::Isolated);
    assert!(f.agent.status(&isolated).unwrap().auth.is_signed_out());
    assert!(f.agent.sign_out(&isolated).is_err());
    assert!(f.fake.spawned().is_empty());

    let private = context(ProviderLogins::Private);
    let status = f.agent.status(&private).unwrap();
    assert!(
        status
            .auth
            .methods()
            .iter()
            .all(|m| m.id != login::USER_LOGIN)
    );
    assert!(
        f.agent
            .sign_in(
                &private,
                SignInRequest::new(login::USER_LOGIN),
                &RecordingAuthEvents::new(),
                &CancelToken::new()
            )
            .is_err()
    );
    assert!(!f.home.join("auth.json").is_symlink());
    assert_eq!(
        f.config()["cli_auth_credentials_store"].as_str(),
        Some("file")
    );
    assert_eq!(
        fs::read_to_string(&f.user_file).unwrap(),
        "synthetic-cli-login"
    );
    #[cfg(unix)]
    {
        // Even a link that an older adapter replaced during refresh belongs to
        // the external account. Neither form can be used by an isolated session.
        login::use_user_login(&f.home, &f.user_file).unwrap();
        assert!(f.agent.sign_out(&private).is_err());
        let auth = f.home.join(login::AUTH_FILE);
        assert!(auth.is_symlink());
        fs::remove_file(&auth).unwrap();
        fs::write(&auth, "synthetic-replacement").unwrap();
        assert!(f.agent.sign_out(&private).is_err());
        assert!(f.fake.received("logout").is_empty());
    }
}

#[cfg(unix)]
#[test]
fn a_profile_uses_the_external_cli_login_and_detaches_without_logging_out() {
    use std::os::unix::fs::symlink;
    let mut f = Fixture::new();
    let parent = f
        ._dir
        .path()
        .join("Release/modules/bruk.codex/data/codex-home");
    fs::create_dir_all(&parent).unwrap();
    let private = parent.join("auth.json");
    fs::write(&private, "synthetic-parent").unwrap();
    let alias = f._dir.path().join("alias");
    symlink(&parent, &alias).unwrap();
    fs::write(&f.user_file, "synthetic-external").unwrap();
    f.agent.user_auth_files = Some(vec![
        private.clone(),
        alias.join("auth.json"),
        f.user_file.clone(),
    ]);
    f.agent.status(&f.ctx).unwrap();
    let link = f.home.join("auth.json");
    assert_eq!(fs::read_link(&link).unwrap(), f.user_file);
    let refresh = f.user_file.with_extension("new");
    fs::write(&refresh, "synthetic-refresh").unwrap();
    fs::rename(refresh, &f.user_file).unwrap();
    let reopened = CodexAgent::new().with_user_auth_files([f.user_file.clone()]);
    reopened.status(&f.ctx).unwrap();
    assert_eq!(fs::read_to_string(&link).unwrap(), "synthetic-refresh");
    reopened.forget_secrets(&f.ctx).unwrap();
    assert!(!link.is_symlink());
    reopened.status(&f.ctx).unwrap();
    assert!(!link.is_symlink());
    assert!(f.fake.received("logout").is_empty());
    assert_eq!(
        fs::read_to_string(&f.user_file).unwrap(),
        "synthetic-refresh"
    );
    assert_eq!(fs::read_to_string(&private).unwrap(), "synthetic-parent");
}

const WORK: &str = "codex:11111111111111111111111111111111";

impl Fixture {
    fn account(&self, id: &str, automatic: bool) -> ModuleContext {
        use factory_module_api::{AgentProviderId, agent::AccountRef};
        let account = AccountRef::new(&AgentProviderId::from_static("codex"), id).unwrap();
        self.ctx.clone().with_account(account, automatic)
    }
}

#[cfg(unix)]
#[test]
fn accounts_keep_their_homes_across_refresh_disconnect_and_reopen() {
    let f = Fixture::new();
    let cancel = CancelToken::new();
    let personal = f.account("codex", false);
    let work = f.account(WORK, false);
    let work_home = work
        .account_data_dir()
        .unwrap()
        .canonicalize()
        .unwrap()
        .join("codex-home");
    assert_ne!(work_home, f.home);
    // Migration leaves an existing link in the legacy home.
    fs::create_dir_all(&f.home).unwrap();
    let original = r#"{"tokens":{"account_id":"one","refresh_token":"r1"}}"#;
    fs::write(&f.user_file, original).unwrap();
    std::os::unix::fs::symlink(&f.user_file, f.home.join("auth.json")).unwrap();
    f.fake.set_signed_in(true);
    let open = |ctx: &ModuleContext, request| {
        f.agent.open_session(
            ctx,
            request,
            Arc::new(RecordingSessionCallbacks::new()),
            &cancel,
        )
    };
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| open(&personal, f.request()).unwrap());
        let second = open(&work, f.request()).unwrap();
        (first.join().unwrap(), second)
    });
    let session = second.session_id().to_owned();
    assert_eq!(
        fs::read_link(f.home.join("auth.json")).unwrap(),
        f.user_file
    );
    assert!(!work_home.join("auth.json").exists());
    assert!(work_home.join("config.toml").is_file());
    // Automatic work can use the linked login too.
    open(&f.account("codex", true), f.request())
        .unwrap()
        .close()
        .unwrap();

    // Atomic token refresh replaces the link with a regular file. Restart
    // must preserve the external classification even after that rename.
    let refresh = f.home.join("refresh");
    fs::write(&refresh, original.replace("r1", "r2")).unwrap();
    fs::rename(&refresh, f.home.join("auth.json")).unwrap();
    let restarted = CodexAgent::new().with_user_auth_files([f.user_file.clone()]);
    let status = restarted.status(&personal).unwrap();
    assert!(matches!(
        status.auth,
        AuthStatus::SignedIn {
            linked_login: true,
            ..
        }
    ));
    fs::write(&f.user_file, original.replace("one", "different")).unwrap();
    // As the host does before each prompt.
    let changed = first
        .check_prompt()
        .and_then(|()| first.prompt(PromptRequest::text("do not send"), &cancel));
    assert!(matches!(changed, Err(AgentError::AuthRequired { .. })));
    assert!(f.fake.received("session/prompt").is_empty());
    assert!(matches!(
        open(&personal, f.request()),
        Err(AgentError::AuthRequired { .. })
    ));
    second.prompt(PromptRequest::text("work"), &cancel).unwrap();
    first.close().unwrap();
    second.close().unwrap();
    restarted.forget_secrets(&personal).unwrap();
    assert!(!f.home.join("auth.json").exists());
    assert!(f.fake.received("logout").is_empty());
    assert_eq!(
        fs::read_to_string(&f.user_file).unwrap(),
        original.replace("one", "different")
    );
    // A rename only changes the display name. Rebuild the context by ID.
    let mut request = f.request();
    request.resume_session_id = Some(session);
    open(&f.account(WORK, false), request)
        .unwrap()
        .close()
        .unwrap();
    assert_eq!(
        Path::new(&f.fake.spawned().last().unwrap().env["CODEX_HOME"]),
        work_home
    );
    assert_eq!(f.fake.received("session/resume").len(), 1);
}

#[test]
fn a_changed_workspace_and_repository_login_route_block_before_a_prompt() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let changed = Arc::new(AtomicBool::new(false));
    let flag = changed.clone();
    let f = Fixture::with(|fake| {
        fake.with_status_for_env(move |_| {
        let org = if flag.load(Ordering::Relaxed) {"two"} else {"one"};
        Some(json!({"state":"authenticated","accounts":[{"label":"Work", "email":"agent@example.test","organization":org,"_meta":{"kind":"account"}}]}))
    })
    });
    let ctx = f.account(WORK, true);
    let open = || {
        f.agent.open_session(
            &ctx,
            f.request(),
            Arc::new(RecordingSessionCallbacks::new()),
            &CancelToken::new(),
        )
    };
    open().unwrap().close().unwrap();
    changed.store(true, Ordering::Relaxed);
    assert!(matches!(open(), Err(AgentError::AuthRequired { .. })));
    assert_eq!(f.fake.received("session/new").len(), 1);
    let repo = f.workspace.join(".codex");
    fs::create_dir(&repo).unwrap();
    fs::write(
        repo.join("config.toml"),
        "[profiles.local]\nmodel_provider='secret-route'",
    )
    .unwrap();
    let before = f.fake.spawned().len();
    assert!(
        matches!(open(), Err(AgentError::AuthRequired{message}) if message.contains(".codex/config.toml") && !message.contains("secret-route"))
    );
    assert_eq!(f.fake.spawned().len(), before);
}

#[test]
fn browser_port_contention_and_cancellation_leave_other_methods_available() {
    let f = Fixture::new();
    let sign_in = |id, request, cancel: &CancelToken| {
        f.agent
            .sign_in(&f.account(id, false), request, &|_| {}, cancel)
    };
    let cancel = CancelToken::new();
    let port = crate::agent::BROWSER.lock().unwrap();
    let err = sign_in("codex", SignInRequest::new(login::BROWSER_LOGIN), &cancel).unwrap_err();
    assert!(err.to_string().contains("device code"));
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        sign_in(WORK, SignInRequest::new(login::DEVICE_CODE), &cancelled),
        Err(ModuleError::Cancelled)
    ));
    assert!(f.fake.spawned().is_empty());
    let key = sign_in(
        WORK,
        SignInRequest::new(login::API_KEY).with_secret_input("fake-key"),
        &cancel,
    )
    .unwrap();
    assert!(
        matches!(key, AuthStatus::SignedIn{method_id:Some(method), ..} if method == login::API_KEY)
    );
    drop(port);
    let chatgpt = sign_in("codex", SignInRequest::new(login::BROWSER_LOGIN), &cancel).unwrap();
    assert!(
        matches!(chatgpt, AuthStatus::SignedIn{method_id:Some(method), ..} if method == login::BROWSER_LOGIN)
    );
    let status = f.agent.status(&f.account(WORK, false)).unwrap();
    assert!(
        matches!(status.auth, AuthStatus::SignedIn{method_id:Some(method), ..} if method == login::API_KEY)
    );
}

/// BRUK-912: the user's Node.js, behind `<bin>/node`, for Codex's launches. Probes of
/// `<bin>/node` report the build it runs now (`execPath`): the link's target, or `shim_runs` for
/// a version manager's shim. A build in `broken` aborts as soon as it starts (signal 6, a missing
/// library), whether probed or launched; everything else goes to the fake Codex.
#[derive(Clone)]
struct UserNode {
    fake: FakeAcpAgent,
    found_at: PathBuf,
    state: Arc<std::sync::Mutex<UserNodeState>>,
}

#[derive(Default)]
struct UserNodeState {
    shim_runs: Option<PathBuf>,
    broken: Vec<PathBuf>,
    probes: usize,
    launched: Vec<PathBuf>,
}

const DYLD: &str =
    "dyld[4242]: Library not loaded: /opt/homebrew/opt/simdutf/lib/libsimdutf.39.dylib";

impl UserNode {
    fn state(&self) -> std::sync::MutexGuard<'_, UserNodeState> {
        self.state.lock().unwrap()
    }

    fn runs_now(&self) -> PathBuf {
        let shim_runs = self.state().shim_runs.clone();
        shim_runs.unwrap_or_else(|| fs::canonicalize(&self.found_at).unwrap())
    }

    fn is_broken(&self, program: &Path) -> bool {
        let program = fs::canonicalize(program).unwrap_or_else(|_| program.to_owned());
        self.state().broken.contains(&program)
    }

    fn break_build(&self, build: &Path) {
        self.state().broken.push(fs::canonicalize(build).unwrap());
    }

    fn probes(&self) -> usize {
        self.state().probes
    }

    /// The programs Codex was started with, in order.
    fn launched(&self) -> Vec<PathBuf> {
        self.state().launched.clone()
    }
}

impl ProcessService for UserNode {
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        if spec.program != self.found_at || spec.args.first().map(String::as_str) != Some("-e") {
            return self.fake.run(spec, cancel);
        }
        self.state().probes += 1;
        let runs = self.runs_now();
        if self.is_broken(&runs) {
            return Ok(ProcessOutput::new(ProcessExit::killed(6), "", DYLD));
        }
        Ok(ProcessOutput::ok(format!(
            "\n__BRUK_NODE__{}\n",
            json!({ "version": "v26.15.1", "execPath": runs })
        )))
    }

    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.spawn_piped_with_exit(spec, cancel, Box::new(|_, _| {}))
    }

    fn spawn_piped_with_exit(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let program = fs::canonicalize(&spec.program).unwrap_or_else(|_| spec.program.clone());
        self.state().launched.push(program.clone());
        if self.is_broken(&program) {
            let exit = ProcessExit::killed(6);
            report(9001, Some(exit));
            return Ok(Box::new(AbortedAtStart {
                stderr: std::sync::Mutex::new(Some(format!("{DYLD}\n"))),
            }));
        }
        self.fake.spawn_piped_with_exit(spec, cancel, report)
    }

    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError> {
        Ok(vec![self.found_at.parent().unwrap().to_owned()])
    }
}

/// A Node.js that aborted before it read anything: stdin's reader gone (writes fail with a broken
/// pipe, as they do to a dead process), stdout closed, the loader's complaint on stderr.
struct AbortedAtStart {
    stderr: std::sync::Mutex<Option<String>>,
}

impl PipedProcess for AbortedAtStart {
    fn pid(&self) -> u32 {
        9001
    }

    fn take_stdin(&self) -> Option<Box<dyn std::io::Write + Send>> {
        let (reader, writer) = std::io::pipe().ok()?;
        drop(reader);
        Some(Box::new(writer))
    }

    fn take_stdout(&self) -> Option<Box<dyn std::io::Read + Send>> {
        Some(Box::new(std::io::empty()))
    }

    fn take_stderr(&self) -> Option<Box<dyn std::io::Read + Send>> {
        self.stderr
            .lock()
            .unwrap()
            .take()
            .map(|text| Box::new(std::io::Cursor::new(text)) as Box<dyn std::io::Read + Send>)
    }

    fn wait(&self) -> Result<ProcessExit, ProcessError> {
        Ok(ProcessExit::killed(6))
    }

    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
        Ok(Some(ProcessExit::killed(6)))
    }

    fn terminate(&self) -> Result<(), ProcessError> {
        Ok(())
    }
}

/// [`Fixture`], with Codex running on the user's Node.js found at `<dir>/bin/node`
/// ([`UserNode`]), searched for only on the login shell's `PATH`.
struct UserNodeFixture {
    f: Fixture,
    ctx: ModuleContext,
    agent: CodexAgent,
    node: UserNode,
    root: PathBuf,
}

impl UserNodeFixture {
    /// `found_at` is made by `make`, given the folder for `bin/node`.
    fn new(make: impl FnOnce(&Path, &Path)) -> Self {
        let f = Fixture::new();
        let root = fs::canonicalize(f._dir.path()).unwrap().join("user-node");
        let found_at = root.join("bin/node");
        make(&root, &found_at);
        let node = UserNode {
            fake: f.fake.clone(),
            found_at,
            state: Arc::default(),
        };
        let ctx = ModuleContext::new(
            f.ctx.module_id().clone(),
            f.ctx.host().clone(),
            f.ctx
                .services()
                .clone()
                .with_process(Arc::new(node.clone())),
        );
        let agent = CodexAgent {
            installer: factory_acp::install::NpmAgentInstaller::new(
                factory_acp::install::NpmAgentSpec::new(crate::REGISTRY_ID, "Codex")
                    .with_component("Codex", "@openai/codex"),
                Arc::new(factory_acp::registry::RegistryClient::new()),
                Arc::new(factory_acp::toolchain::Toolchain::with_search(
                    factory_acp::toolchain::SearchConfig::login_shell_only(),
                )),
            ),
            user_auth_files: Some(vec![f.user_file.clone()]),
        };
        Self {
            f,
            ctx,
            agent,
            node,
            root,
        }
    }

    fn build(&self, name: &str) -> PathBuf {
        self.root.join(name).join("bin/node")
    }

    fn open_and_close(&self) -> Result<(), AgentError> {
        self.agent
            .open_session(
                &self.ctx,
                self.f.request(),
                Arc::new(RecordingSessionCallbacks::new()),
                &CancelToken::new(),
            )?
            .close()
    }

    fn opens(&self) -> usize {
        self.f.fake.received("session/new").len()
    }
}

#[cfg(unix)]
fn put_build(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"\xcf\xfa\xed\xfe native").unwrap();
}

#[cfg(unix)]
fn relink(target: &Path, link: &Path) {
    if fs::symlink_metadata(link).is_ok() {
        fs::remove_file(link).unwrap();
    }
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// Homebrew relinks `bin/node` to a rebuild of the same version while Bruk is open, leaving the
/// old build, which can no longer load its libraries. The next launch uses the rebuild, without
/// a restart or Re-detect, and without first starting the old build.
#[cfg(unix)]
#[test]
fn codex_runs_on_the_build_a_relinked_node_points_at_now() {
    let t = UserNodeFixture::new(|root, found_at| {
        put_build(&root.join("Cellar/26.15.1/bin/node"));
        put_build(&root.join("Cellar/26.15.1_1/bin/node"));
        relink(&root.join("Cellar/26.15.1/bin/node"), found_at);
    });
    let old = t.build("Cellar/26.15.1");
    let new = t.build("Cellar/26.15.1_1");

    // A healthy install: found once, started once a launch.
    t.open_and_close().unwrap();
    t.open_and_close().unwrap();
    assert_eq!(t.node.launched(), [old.clone(), old.clone()]);
    assert_eq!(t.node.probes(), 1);
    assert_eq!(t.opens(), 2);

    relink(&new, &t.node.found_at);
    t.node.break_build(&old);
    assert!(old.is_file());

    let opened = t.open_and_close();
    assert!(
        opened.is_ok(),
        "the next launch should use the rebuild: {opened:?}"
    );
    assert_eq!(
        &t.node.launched()[2..],
        std::slice::from_ref(&new),
        "the relinked build runs, and the old one isn't started"
    );
    assert_eq!(t.node.probes(), 2, "looked for once more");
    assert_eq!(t.opens(), 3);

    // From then on, the rebuild, without looking again.
    t.open_and_close().unwrap();
    assert_eq!(t.node.launched()[3..], [new]);
    assert_eq!(t.node.probes(), 2);
}

/// A version manager's shim (Volta's, a binary linked as `bin/node`) runs another build than the
/// one Bruk found, and that one can't start. Bruk doesn't ask the shim on every launch; when the
/// cached build aborts before Codex initializes, it looks once more and starts Codex once more on
/// the working build the shim runs now.
#[cfg(unix)]
#[test]
fn a_node_that_cant_start_is_looked_for_again_and_replaced_once() {
    let t = UserNodeFixture::new(|root, found_at| {
        put_build(&root.join("volta/bin/volta-shim"));
        put_build(&root.join("tools/26.15.1/bin/node"));
        put_build(&root.join("tools/26.15.1_1/bin/node"));
        relink(&root.join("volta/bin/volta-shim"), found_at);
    });
    let old = t.build("tools/26.15.1");
    let new = t.build("tools/26.15.1_1");
    t.node.state().shim_runs = Some(old.clone());

    // A healthy install: the shim is asked once, though it isn't the build it runs.
    t.open_and_close().unwrap();
    t.open_and_close().unwrap();
    assert_eq!(t.node.launched(), [old.clone(), old.clone()]);
    assert_eq!(t.node.probes(), 1);
    assert_eq!(t.opens(), 2);
    let initialized = t.f.fake.received("initialize").len();

    // The shim moves to a rebuild; the old build stays, and aborts when started.
    t.node.state().shim_runs = Some(new.clone());
    t.node.break_build(&old);

    let opened = t.open_and_close();
    assert!(
        opened.is_ok(),
        "a cached Node.js that can't start should be replaced: {opened:?}"
    );
    assert_eq!(
        t.node.launched()[2..],
        [old.clone(), new.clone()],
        "one failed start, then one on the working build"
    );
    assert_eq!(t.node.probes(), 2, "looked for exactly once more");
    assert_eq!(t.f.fake.received("initialize").len(), initialized + 1);
    assert_eq!(t.opens(), 3, "one session, on the rebuild");

    // The rebuild is remembered.
    t.open_and_close().unwrap();
    assert_eq!(t.node.launched()[4..], [new]);
    assert_eq!(t.node.probes(), 2);
}

/// The build `bin/node` points at can't start any more, and nothing replaces it: Bruk looks once,
/// doesn't start Codex again, and says which Node.js failed and what to do.
#[cfg(unix)]
#[test]
fn a_node_that_cant_start_with_no_working_replacement_fails_once_saying_what_to_do() {
    let t = UserNodeFixture::new(|root, found_at| {
        put_build(&root.join("Cellar/26.15.1/bin/node"));
        put_build(&root.join("Cellar/26.15.1_1/bin/node"));
        relink(&root.join("Cellar/26.15.1/bin/node"), found_at);
    });
    let old = t.build("Cellar/26.15.1");
    // Only the user's Node.js: Bruk's copy isn't downloaded.
    fs::remove_dir_all(
        t.ctx
            .storage()
            .data_dir()
            .unwrap()
            .join(factory_acp::toolchain::RUNTIMES_DIR)
            .join("node"),
    )
    .unwrap();

    t.open_and_close().unwrap();
    assert_eq!(t.node.launched(), std::slice::from_ref(&old));
    assert_eq!(t.node.probes(), 1);

    t.node.break_build(&old);

    let err = t.open_and_close().unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains(&old.display().to_string()),
        "the error should name the Node.js that failed: {message}"
    );
    assert!(
        message.contains("Re-detect"),
        "the error should say what to do: {message}"
    );
    assert_eq!(
        t.node.launched()[1..],
        [old],
        "started once, and not again without a working replacement"
    );
    assert_eq!(t.node.probes(), 2, "looked for exactly once more");
    assert_eq!(t.opens(), 1, "no session was opened");
}

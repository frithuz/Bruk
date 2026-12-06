//! Bruk's own MCP server end to end (BRUK-110): the fake ACP agent, made to take the server as
//! Claude, Codex and Antigravity do (through the same `factory_acp` parts their modules use),
//! starts the real relay, which reaches the session's socket in the host, and calls the tools the
//! session was given.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock, Weak, mpsc},
    time::Duration,
};

use factory_acp::{
    client::{AcpAdapter, AcpConnection, ClientOptions, SessionOpen, SessionOptions},
    sandbox::{antigravity, claude::ClaudeSandbox, codex},
    testing::{FakeAcpAgent, FakeMcpServer, FakeTurn, FakeTurnEnd},
    tools,
};
use factory_config::{
    SandboxNetworkPolicy, SandboxRequestAnswer,
    mcp::{McpServerDef, McpTransport, ResolvedMcpServer, ResolvedMcpSet},
};
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, BRUK_MCP_TOKEN_ENV, InstallStatus,
        PermissionRequest, PromptRequest, SandboxMode, SessionStartRequest, ToolPolicy,
    },
    services::ProcessSpec,
};
use factory_modules::{
    BrukTool, BrukToolCall, BrukTools, HostSession, McpRelay, ModuleHost, ModuleHostConfig,
    PermissionPrompt, PermissionPrompter, PromptSettled, SessionRequest, TurnOutcome,
};
use factory_types::{McpOrigin, ProjectMcpFile};
use serde_json::{Map, Value, json};

const RELAY: &str = env!("CARGO_BIN_EXE_bruk-mcp-relay");

const MODES: [SandboxMode; 3] = [
    SandboxMode::ReadOnly,
    SandboxMode::WorkspaceWrite,
    SandboxMode::FullAccess,
];

const AGENTS: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];

/// Claude on a machine where its command sandbox works.
const CLAUDE: ClaudeSandbox = ClaudeSandbox::new(true);

const INSTRUCTIONS: &str = "Call echo to hear yourself.";

/// How long a test waits for what it's sure comes before it fails.
const SURE: Duration = Duration::from_secs(10);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Agent {
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    /// The mode a session starts in, and the modes the agent offers.
    fn modes(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Claude => ("default", &["default", "acceptEdits", "plan"]),
            Self::Codex => (
                "read-only",
                &["read-only", "workspace-write", "agent-full-access"],
            ),
            Self::Antigravity => ("default", &["default", "auto_edit", "yolo"]),
        }
    }

    fn mode_for(self, mode: SandboxMode, lists: &ToolPolicy) -> &'static str {
        match self {
            Self::Claude => CLAUDE.session_mode(mode, lists),
            Self::Codex => codex::session_mode(mode),
            Self::Antigravity => antigravity::session_mode(mode),
        }
    }

    fn capabilities(self) -> AgentCapabilities {
        let capabilities = AgentCapabilities::new()
            .with_cancel(true)
            .with_mcp_stdio(true);
        match self {
            Self::Claude => capabilities
                .with_command_sandbox(true)
                .with_enforced_read_only(true),
            Self::Codex => capabilities
                .with_command_sandbox(true)
                .with_enforced_read_only(true)
                .with_refusal_cancels_turn(true),
            Self::Antigravity => capabilities,
        }
    }
}

/// The parts of each agent module's adapter that give the agent Bruk's own server and fit its
/// permission requests to the host's policy.
struct Adapter(Agent);

impl AcpAdapter for Adapter {
    fn label(&self) -> &str {
        self.0.name()
    }

    fn session_meta(&self, open: &SessionOpen<'_>) -> Map<String, Value> {
        match self.0 {
            Agent::Claude => CLAUDE.session_meta(open.request),
            Agent::Codex => Map::new(),
            Agent::Antigravity => antigravity::session_meta(open.request),
        }
    }

    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(
            self.0
                .mode_for(request.sandbox_mode, &request.tool_policy)
                .to_owned(),
        )
    }

    fn refine_permission(&self, raw: &Value, request: PermissionRequest) -> PermissionRequest {
        match self.0 {
            Agent::Claude => tools::claude::name_tool(raw, CLAUDE.refine_permission(request)),
            Agent::Codex => codex::refine_permission(raw, request),
            Agent::Antigravity => antigravity::refine_permission(raw, request),
        }
    }

    fn bruk_mcp_server_over_acp(&self) -> bool {
        self.0 != Agent::Codex
    }
}

struct Provider {
    agent: Agent,
    fake: FakeAcpAgent,
}

impl AgentProvider for Provider {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(
            AgentProviderId::from_static(self.agent.id()),
            self.agent.name(),
            "Fk",
        )
        .with_capabilities(self.agent.capabilities())
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1.0.0"),
            AuthStatus::signed_in(),
        ))
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        let mut spec = ProcessSpec::new("fake-agent");
        // As the Codex module starts its adapter: the session's part of `CODEX_CONFIG`, Bruk's
        // own server included.
        if self.agent == Agent::Codex {
            spec = spec.with_env(
                "CODEX_CONFIG",
                Value::Object(codex::session_config(&request)).to_string(),
            );
        }
        let options = ClientOptions::new("0.0.0-test")
            .with_cancel_grace(Duration::from_secs(2))
            .with_shutdown_grace(Duration::from_millis(200));
        let connection = AcpConnection::spawn(
            &self.fake.context(),
            spec,
            options,
            Arc::new(Adapter(self.agent)),
            cancel,
        )?;
        let session =
            connection.open_session(&request, callbacks, SessionOptions::new(), cancel)?;
        Ok(session)
    }
}

struct AgentModule(Arc<Provider>);

impl Module for AgentModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("bruk.fake-acp"), "Fake ACP", "1.0.0")
            .with_capability(Capability::process())
            .with_agent_provider(AgentProviderId::from_static(self.0.agent.id()))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::clone(&self.0) as Arc<dyn AgentProvider>]
    }
}

/// Records every question put to people, and answers none.
#[derive(Default)]
struct Prompter(Mutex<Vec<String>>);

impl PermissionPrompter for Prompter {
    fn show(&self, prompt: &PermissionPrompt) {
        lock(&self.0).push(prompt.title.clone());
    }

    fn settled(&self, _prompt_id: &str, _how: PromptSettled) {}
}

/// What the tools' handler saw: each call's tool, and `wait cancelled` when a wait was.
type Log = Arc<Mutex<Vec<String>>>;

/// `echo` answers with its `text`; `wait` waits to be cancelled.
fn bruk_tools(log: &Log) -> BrukTools {
    let log = Arc::clone(log);
    let handler = move |call: &BrukToolCall, cancel: &CancelToken| {
        lock(&log).push(call.tool.clone());
        match call.tool.as_str() {
            "echo" => Ok(call.arguments["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned()),
            _ => {
                if cancel.wait_timeout(Duration::from_secs(30)) {
                    lock(&log).push("wait cancelled".to_owned());
                }
                Ok("done waiting".to_owned())
            }
        }
    };
    BrukTools::new(Arc::new(handler))
        .with_tool(
            BrukTool::new("echo", "Says its text back.").with_input_schema(json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
            })),
        )
        .with_tool(BrukTool::new("wait", "Waits until it's cancelled."))
        .with_instructions(INSTRUCTIONS)
}

struct Fixture {
    _home: tempfile::TempDir,
    host: ModuleHost,
    fake: FakeAcpAgent,
    agent: Agent,
    workspace: PathBuf,
    prompter: Arc<Prompter>,
    log: Log,
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn fixture<F>(agent: Agent, turn: F) -> Fixture
where
    F: Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static,
{
    fixture_with(agent, true, |fake| fake.on_prompt(turn))
}

fn fixture_with(
    agent: Agent,
    relay: bool,
    configure: impl FnOnce(FakeAcpAgent) -> FakeAcpAgent,
) -> Fixture {
    let (current, modes) = agent.modes();
    let choices: Vec<Value> = modes
        .iter()
        .map(|mode| json!({ "value": mode, "name": mode }))
        .collect();
    let fake = configure(
        FakeAcpAgent::new()
            .starting_mcp_servers()
            .with_config_options(json!([{
                "id": "mode", "name": "Mode", "category": "mode", "type": "select",
                "currentValue": current, "options": choices,
            }])),
    );
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("repo");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "--quiet", "--initial-branch=main"]);
    git(&workspace, &["config", "user.email", "test@example.com"]);
    git(&workspace, &["config", "user.name", "Test"]);
    git(&workspace, &["config", "commit.gpgsign", "false"]);
    std::fs::write(workspace.join("README.md"), "hello\n").unwrap();
    git(&workspace, &["add", "."]);
    git(&workspace, &["commit", "--quiet", "-m", "init"]);
    let provider = Arc::new(Provider {
        agent,
        fake: fake.clone(),
    });
    let mut config = ModuleHostConfig::new(home.path().join("modules"));
    if relay {
        config = config.with_mcp_relay(McpRelay::new(RELAY, Vec::<String>::new()));
    }
    let host = ModuleHost::start(config, vec![Arc::new(AgentModule(provider))]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    Fixture {
        _home: home,
        host,
        fake,
        agent,
        workspace,
        prompter: Arc::default(),
        log: Arc::default(),
    }
}

impl Fixture {
    /// A session given Bruk's tools, in a project whose policy asks people about network access
    /// and sandbox escapes, so a request the host didn't answer itself would reach them.
    fn request(&self, mode: SandboxMode) -> SessionRequest {
        SessionRequest::new(
            AgentProviderId::from_static(self.agent.id()),
            &self.workspace,
            mode,
        )
        .with_isolated_worktree(true)
        .with_network_policy(SandboxNetworkPolicy {
            network_requests: SandboxRequestAnswer::Ask,
            sandbox_escapes: SandboxRequestAnswer::Ask,
            ..SandboxNetworkPolicy::default()
        })
        .with_permission_prompter(Arc::clone(&self.prompter) as Arc<dyn PermissionPrompter>)
        .with_permission_timeout(Duration::from_millis(300))
        .with_bruk_tools(bruk_tools(&self.log))
    }

    fn open(&self, request: SessionRequest) -> (HostSession, Arc<Mutex<Vec<AgentEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let session = self
            .host
            .open_session(
                request,
                Arc::new(move |event: AgentEvent| lock(&sink).push(event)),
                &CancelToken::new(),
            )
            .unwrap();
        (session, events)
    }

    fn turn(&self, session: &HostSession) -> TurnOutcome {
        session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap()
    }

    /// The Bruk server the fake started for `session`.
    fn bruk_server(&self, session: &HostSession) -> FakeMcpServer {
        self.fake
            .mcp_servers(session.session_id())
            .into_iter()
            .find(|server| server.name() == "bruk")
            .expect("the agent started Bruk's server")
    }
}

/// Asks for permission with `options` (`(id, kind)`), and returns the chosen option's id, or
/// `-` when the host chose none.
fn ask(turn: &FakeTurn, call: Value, options: &[(&str, &str)]) -> String {
    let options: Vec<Value> = options
        .iter()
        .map(|(id, kind)| json!({ "optionId": id, "name": id, "kind": kind }))
        .collect();
    turn.request_permission(call, json!(options))
        .unwrap_or_else(|| "-".to_owned())
}

/// Asks before calling `echo`, the way `agent` does, and returns the options the host chose.
fn ask_as(agent: Agent, turn: &FakeTurn) -> Vec<String> {
    match agent {
        Agent::Claude => vec![ask(
            turn,
            json!({
                "toolCallId": "b1", "title": "bruk: echo", "kind": "other",
                "rawInput": { "text": "hi" },
                "_meta": { "claudeCode": {
                    "toolName": "mcp__bruk__echo", "mcpServer": { "name": "bruk" },
                } },
            }),
            &[
                ("allow", "allow_once"),
                ("allow_always", "allow_always"),
                ("reject", "reject_once"),
            ],
        )],
        Agent::Codex => {
            let options = [
                ("allow_once", "allow_once"),
                ("allow_for_session", "allow_once"),
                ("cancel", "reject_once"),
            ];
            // The call is announced first, and its request carries only the flag.
            turn.tool_call(json!({
                "toolCallId": "c1", "title": "mcp.bruk.echo", "kind": "execute",
                "rawInput": { "server": "bruk", "tool": "echo", "arguments": { "text": "hi" } },
                "_meta": { "is_mcp_tool_call": true },
            }));
            let flagged = ask(
                turn,
                json!({ "toolCallId": "c1", "kind": "execute",
                    "_meta": { "is_mcp_tool_approval": true } }),
                &options,
            );
            // The real model's MCP elicitation.
            let elicited = ask(
                turn,
                json!({
                    "toolCallId": "e1", "title": "MCP tool call approval", "kind": "execute",
                    "rawInput": { "serverName": "bruk", "description": "Run echo?" },
                }),
                &options,
            );
            vec![flagged, elicited]
        }
        Agent::Antigravity => vec![ask(
            turn,
            json!({
                "toolCallId": "a1", "title": "bruk_echo", "kind": "other",
                "rawInput": { "text": "hi", "arguments": { "text": "hi" } },
                "_meta": { "mcp": { "server": "bruk", "tool": "echo" } },
            }),
            &[
                ("allow_always", "allow_always"),
                ("allow", "allow_once"),
                ("deny", "reject_once"),
            ],
        )],
    }
}

/// What a turn reports: Bruk's tools as the agent sees them, the host's answers to its
/// questions about them, and `echo`'s answer.
fn calling_turn(agent: Agent) -> impl Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static {
    move |turn| {
        let Some(server) = turn.mcp_server("bruk") else {
            turn.message("no server");
            return FakeTurnEnd::end_turn();
        };
        if let Some(error) = server.error() {
            turn.message(&format!("broken: {error}"));
            return FakeTurnEnd::end_turn();
        }
        let tools: Vec<String> = server
            .tools()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default().to_owned())
            .collect();
        let answers = ask_as(agent, turn);
        let echo = server.call("echo", json!({ "text": format!("hi-{}", agent.id()) }));
        let text = echo["result"]["content"][0]["text"].as_str().unwrap_or("-");
        turn.message(&format!(
            "tools={} answers={} echo={text}",
            tools.join(","),
            answers.join(",")
        ));
        FakeTurnEnd::end_turn()
    }
}

fn expected_answers(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude | Agent::Antigravity => "allow",
        Agent::Codex => "allow_once,allow_once",
    }
}

#[test]
fn every_agent_calls_bruks_tools_and_no_question_about_them_reaches_a_person() {
    for agent in AGENTS {
        let f = fixture(agent, calling_turn(agent));
        for mode in MODES {
            let (session, _) = f.open(f.request(mode));
            let outcome = f.turn(&session);
            assert_eq!(
                outcome.message_text,
                format!(
                    "tools=echo,wait answers={} echo=hi-{}",
                    expected_answers(agent),
                    agent.id()
                ),
                "{agent:?} {mode:?}"
            );
            assert!(
                outcome.refusals.is_empty(),
                "{agent:?} {mode:?}: {:?}",
                outcome.refusals
            );
            assert_eq!(outcome.failure(), None, "{agent:?} {mode:?}");
            let server = f.bruk_server(&session);
            assert_eq!(server.instructions().as_deref(), Some(INSTRUCTIONS));
            for tool in server.tools() {
                assert_eq!(tool["annotations"]["readOnlyHint"], true);
                assert_eq!(tool["_meta"]["anthropic/alwaysLoad"], true);
            }
            session.close();
        }
        assert!(lock(&f.prompter.0).is_empty(), "{agent:?} asked people");
        assert_eq!(lock(&f.log).len(), MODES.len(), "{agent:?}");
    }
}

/// The server's entry as `agent` was given it in the last open: its command, arguments and
/// variables.
fn entry(f: &Fixture, method: &str) -> (String, Vec<String>, Vec<(String, String)>) {
    let params = f.fake.received(method).last().cloned().unwrap();
    let acp = params["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["name"] == "bruk")
        .cloned();
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned())
            .collect()
    };
    match f.agent {
        Agent::Claude | Agent::Antigravity => {
            let acp = acp.expect("Bruk's server in mcpServers");
            let env = acp["env"]
                .as_array()
                .unwrap()
                .iter()
                .map(|pair| {
                    (
                        pair["name"].as_str().unwrap().to_owned(),
                        pair["value"].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            (
                acp["command"].as_str().unwrap().to_owned(),
                strings(&acp["args"]),
                env,
            )
        }
        Agent::Codex => {
            assert_eq!(acp, None, "Codex gets Bruk's server in CODEX_CONFIG only");
            let spec = f.fake.spawned().last().cloned().unwrap();
            let config: Value = serde_json::from_str(&spec.env["CODEX_CONFIG"]).unwrap();
            let server = &config["mcp_servers"]["bruk"];
            assert_eq!(server["default_tools_approval_mode"], "approve");
            assert_eq!(server["supports_parallel_tool_calls"], true);
            assert_eq!(server["tool_timeout_sec"], 600);
            let env = server["env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
                .collect();
            (
                server["command"].as_str().unwrap().to_owned(),
                strings(&server["args"]),
                env,
            )
        }
    }
}

#[test]
fn each_agent_is_given_the_server_on_every_open_the_way_it_takes_it() {
    for agent in AGENTS {
        let f = fixture(agent, |_turn| FakeTurnEnd::end_turn());
        let (first, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
        let socket = first.bruk_mcp_socket().unwrap().to_path_buf();
        let (command, args, env) = entry(&f, "session/new");
        assert_eq!(command, RELAY, "{agent:?}");
        assert_eq!(args, [socket.display().to_string()], "{agent:?}");
        let [(name, token)] = &env[..] else {
            panic!("{agent:?}: {env:?}");
        };
        assert_eq!(name, BRUK_MCP_TOKEN_ENV);
        assert_eq!(token.len(), 64);
        assert!(!args.iter().any(|arg| arg.contains(token.as_str())));
        assert_eq!(
            std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(socket.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let new = f.fake.received("session/new").last().cloned().unwrap();
        match agent {
            Agent::Claude => assert_eq!(
                new["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["allow"],
                json!(["mcp__bruk"])
            ),
            Agent::Antigravity => assert_eq!(
                new["_meta"]["antigravity"]["eagerMcpServers"],
                json!(["bruk"])
            ),
            Agent::Codex => {}
        }

        // Reopened, it gets a socket and token of its own, the same way.
        let id = first.session_id().to_owned();
        first.close();
        let (reopened, _) = f.open(
            f.request(SandboxMode::WorkspaceWrite)
                .with_resume_session_id(id),
        );
        let (_, args, env) = entry(&f, "session/resume");
        let reopened_socket = reopened.bruk_mcp_socket().unwrap();
        assert_ne!(reopened_socket, socket);
        assert_eq!(args, [reopened_socket.display().to_string()], "{agent:?}");
        assert_ne!(&env[0].1, token, "{agent:?}");
        let resume = f.fake.received("session/resume").last().cloned().unwrap();
        match agent {
            Agent::Claude => assert_eq!(
                resume["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["allow"],
                json!(["mcp__bruk"])
            ),
            Agent::Antigravity => assert_eq!(
                resume["_meta"]["antigravity"]["eagerMcpServers"],
                json!(["bruk"])
            ),
            Agent::Codex => {}
        }
        assert!(f.bruk_server(&reopened).error().is_none(), "{agent:?}");
    }
}

#[test]
fn a_session_without_bruks_tools_gets_no_server() {
    for agent in AGENTS {
        let f = fixture(agent, |_turn| FakeTurnEnd::end_turn());
        let mut request = f.request(SandboxMode::WorkspaceWrite);
        request.bruk_tools = None;
        let (session, _) = f.open(request);
        assert_eq!(session.bruk_mcp_socket(), None);
        let new = f.fake.received("session/new").last().cloned().unwrap();
        assert_eq!(new["mcpServers"], json!([]), "{agent:?}");
        assert_eq!(
            new["_meta"]["claudeCode"]["options"]["settings"]["permissions"].get("allow"),
            None
        );
        assert_eq!(
            new["_meta"]["antigravity"].get("eagerMcpServers"),
            None,
            "{agent:?}"
        );
        let codex_config = f
            .fake
            .spawned()
            .last()
            .unwrap()
            .env
            .get("CODEX_CONFIG")
            .map(|config| serde_json::from_str::<Value>(config).unwrap());
        assert_eq!(
            codex_config.and_then(|config| config.get("mcp_servers").cloned()),
            None,
            "{agent:?}"
        );
    }
}

/// Starts the relay by hand, as an agent would, on `socket`.
fn start_relay(socket: &str, token: Option<&str>) -> std::process::Child {
    let mut command = Command::new(RELAY);
    command
        .arg(socket)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(token) = token {
        command.env(BRUK_MCP_TOKEN_ENV, token);
    }
    command.spawn().unwrap()
}

/// Sends `initialize` through a relay, and returns its answer, or `None` when the relay's output
/// ended without one.
fn initialize_through(relay: &mut std::process::Child) -> Option<Value> {
    let mut stdin = relay.stdin.take().unwrap();
    let _ = stdin.write_all(
        format!(
            "{}\n",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": { "name": "t", "version": "1" } } })
        )
        .as_bytes(),
    );
    let mut line = String::new();
    let read = BufReader::new(relay.stdout.take().unwrap()).read_line(&mut line);
    drop(stdin);
    match read {
        Ok(0) | Err(_) => None,
        Ok(_) => serde_json::from_str(&line).ok(),
    }
}

#[test]
fn the_session_token_is_required_and_a_wrong_one_is_refused() {
    let f = fixture(Agent::Claude, |_turn| FakeTurnEnd::end_turn());
    let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    let (_, args, env) = entry(&f, "session/new");
    let socket = &args[0];
    let token = &env[0].1;

    let mut wrong = start_relay(socket, Some("0123456789abcdef0123456789abcdef"));
    assert_eq!(initialize_through(&mut wrong), None);
    assert!(wrong.wait().unwrap().success());

    // Another session's token doesn't open this one.
    let (other, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    let (_, _, other_env) = entry(&f, "session/new");
    let mut crossed = start_relay(socket, Some(&other_env[0].1));
    assert_eq!(initialize_through(&mut crossed), None);
    crossed.wait().unwrap();
    drop(other);

    let mut missing = start_relay(socket, None);
    assert_eq!(missing.wait().unwrap().code(), Some(2));

    // The right one does, once the agent's own relay has let go of the socket.
    end_relay(&f.bruk_server(&session));
    let answer = initialize_once_free(&session, socket, token);
    assert_eq!(answer["result"]["serverInfo"]["name"], "bruk");
    drop(session);
}

/// Ends a relay the agent started, as a crash would.
fn end_relay(relay: &FakeMcpServer) {
    let pid = relay.pid().expect("the relay started");
    let killed = Command::new("kill").arg(pid.to_string()).status().unwrap();
    assert!(killed.success());
    assert!(relay.wait_for_exit(Duration::from_secs(10)));
}

/// `initialize`'s answer through a relay started with `token`, once `session`'s socket has let
/// go of the connections before it: one that closed a moment ago may not have been yet.
fn initialize_once_free(session: &HostSession, socket: &str, token: &str) -> Value {
    assert!(
        session.wait_until_bruk_mcp_disconnected(SURE),
        "the socket never let go of the last relay"
    );
    let mut relay = start_relay(socket, Some(token));
    let answer = initialize_through(&mut relay);
    assert!(relay.wait().unwrap().success());
    answer.expect("the socket didn't let the relay in")
}

#[test]
fn while_the_agents_relay_is_connected_another_with_the_token_is_refused() {
    for agent in AGENTS {
        let f = fixture(agent, calling_turn(agent));
        let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
        let (_, args, env) = entry(&f, "session/new");
        let (socket, token) = (&args[0], &env[0].1);

        // A process that read the token from the relay's environment gets nowhere while the
        // agent's relay is connected, as it is from the start...
        let mut intruder = start_relay(socket, Some(token));
        assert_eq!(initialize_through(&mut intruder), None, "{agent:?}");
        assert!(intruder.wait().unwrap().success());
        // ...and the agent still calls Bruk's tools through its own.
        assert_eq!(
            f.turn(&session).message_text,
            format!(
                "tools=echo,wait answers={} echo=hi-{}",
                expected_answers(agent),
                agent.id()
            ),
            "{agent:?}"
        );

        // Once the agent's relay has gone, a relay started again gets in.
        end_relay(&f.bruk_server(&session));
        let answer = initialize_once_free(&session, socket, token);
        assert_eq!(answer["result"]["serverInfo"]["name"], "bruk", "{agent:?}");
    }
}

#[test]
fn the_token_never_shows_in_what_the_session_reports() {
    let f = fixture(Agent::Codex, |turn| {
        let server = turn.mcp_server("bruk").unwrap();
        let token = server.launch().env[BRUK_MCP_TOKEN_ENV].clone();
        turn.message(&format!("my token is {token}"));
        turn.tool_call(json!({
            "toolCallId": "t1", "title": format!("env {token}"), "kind": "read",
            "rawInput": { "token": token },
        }));
        FakeTurnEnd::end_turn()
    });
    let (session, events) = f.open(f.request(SandboxMode::WorkspaceWrite));
    let token = entry(&f, "session/new").2[0].1.clone();
    let outcome = f.turn(&session);
    assert_eq!(outcome.message_text, "my token is [secret:BRUK_MCP_TOKEN]");
    let shown = format!("{:?}", lock(&events));
    assert!(!shown.contains(&token), "{shown}");
    assert!(shown.contains("[secret:BRUK_MCP_TOKEN]"), "{shown}");
}

#[test]
fn a_cancelled_call_cancels_its_handler() {
    // What the tools' handler saw, as it saw it.
    let (saw, seen) = mpsc::channel::<String>();
    let seen = Mutex::new(seen);
    // The session, for the turn to wait on.
    let opened: Arc<OnceLock<Weak<HostSession>>> = Arc::default();
    let session_of_turn = Arc::clone(&opened);
    let f = fixture_with(Agent::Claude, true, |fake| {
        fake.on_prompt(move |turn| {
            let heard = |what: &str| lock(&seen).recv_timeout(SURE).is_ok_and(|saw| saw == what);
            let server = turn.mcp_server("bruk").unwrap();
            let call = server.start_call("wait", json!({}));
            let started = heard("wait");
            server.cancel(&call);
            let cancelled = heard("wait cancelled");
            // Once the call has ended, a ping's answer comes after anything it sent.
            let session = session_of_turn.get().and_then(Weak::upgrade).unwrap();
            let ended = session.wait_until_bruk_mcp_calls_done(SURE);
            assert_eq!(server.request("ping", json!({}))["result"], json!({}));
            // Nothing answers a cancelled call.
            let answered = call.wait(Duration::ZERO).is_some();
            turn.message(&format!(
                "started={started} cancelled={cancelled} ended={ended} answered={answered}"
            ));
            FakeTurnEnd::end_turn()
        })
    });
    let mut request = f.request(SandboxMode::WorkspaceWrite);
    let saw = Mutex::new(saw);
    let handler = move |call: &BrukToolCall, cancel: &CancelToken| {
        let _ = lock(&saw).send(call.tool.clone());
        if cancel.wait_timeout(Duration::from_secs(30)) {
            let _ = lock(&saw).send("wait cancelled".to_owned());
        }
        Ok("done waiting".to_owned())
    };
    request.bruk_tools =
        Some(BrukTools::new(Arc::new(handler)).with_tool(BrukTool::new("wait", "Waits.")));
    let (session, _) = f.open(request);
    let session = Arc::new(session);
    opened.set(Arc::downgrade(&session)).unwrap();
    assert_eq!(
        f.turn(&session).message_text,
        "started=true cancelled=true ended=true answered=false"
    );
}

#[test]
fn once_a_session_closes_its_socket_is_gone_and_no_relay_is_left_running() {
    for agent in AGENTS {
        let f = fixture(agent, |_turn| FakeTurnEnd::end_turn());
        let (session, _) = f.open(f.request(SandboxMode::ReadOnly));
        f.turn(&session);
        let socket = session.bruk_mcp_socket().unwrap().to_path_buf();
        let relay = f.bruk_server(&session);
        assert!(relay.pid().is_some());
        assert!(!relay.has_exited(), "{agent:?}");
        session.close();
        assert!(!socket.exists(), "{agent:?}");
        assert!(relay.wait_for_exit(Duration::from_secs(10)), "{agent:?}");
    }
}

#[test]
fn the_relay_ends_when_bruk_closes_the_socket_even_if_the_agent_leaves_it_running() {
    for agent in AGENTS {
        let f = fixture_with(agent, true, |fake| fake.leaving_mcp_servers_running());
        let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
        let relay = f.bruk_server(&session);
        assert!(!relay.has_exited());
        drop(session);
        assert!(relay.wait_for_exit(Duration::from_secs(10)), "{agent:?}");
    }
}

#[test]
fn quitting_removes_every_socket_and_their_folder_and_ends_the_relays() {
    let f = fixture_with(Agent::Antigravity, true, |fake| {
        fake.leaving_mcp_servers_running()
    });
    let (first, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    let (second, _) = f.open(f.request(SandboxMode::FullAccess));
    let sockets = [
        first.bruk_mcp_socket().unwrap().to_path_buf(),
        second.bruk_mcp_socket().unwrap().to_path_buf(),
    ];
    assert_eq!(sockets[0].parent(), sockets[1].parent());
    let relays = [f.bruk_server(&first), f.bruk_server(&second)];
    f.host.shutdown();
    assert!(!sockets[0].parent().unwrap().exists());
    for relay in relays {
        assert!(relay.wait_for_exit(Duration::from_secs(10)));
    }
}

fn their_server(name: &str) -> ResolvedMcpServer {
    ResolvedMcpServer {
        def: McpServerDef {
            name: name.to_owned(),
            transport: McpTransport::Stdio {
                command: format!("their-{name}-mcp"),
                args: vec![],
                env: Default::default(),
            },
            disabled: false,
        },
        origin: McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig),
        required: true,
    }
}

#[test]
fn a_server_of_the_steps_named_bruk_is_left_out() {
    let f = fixture(Agent::Claude, |_turn| FakeTurnEnd::end_turn());
    let theirs = ResolvedMcpSet {
        servers: vec![their_server("bruk")],
        ..ResolvedMcpSet::default()
    };
    let (_session, events) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_servers(theirs),
    );
    let new = f.fake.received("session/new").last().cloned().unwrap();
    let servers = new["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["command"], RELAY);
    let warned = lock(&events).iter().any(|event| {
        matches!(event, AgentEvent::Warning { message } if message.contains("Bruk's own MCP server"))
    });
    assert!(warned, "{:?}", lock(&events));
}

#[test]
fn servers_whose_tools_agents_would_take_for_bruks_are_left_out_too() {
    // Claude would name `bruk__db`'s tools `mcp__bruk__db__<tool>` and `bruk_`'s
    // `mcp__bruk___<tool>`, which the host takes for Bruk's own and allows without asking.
    let f = fixture(Agent::Claude, |_turn| FakeTurnEnd::end_turn());
    let theirs = ResolvedMcpSet {
        servers: ["bruk__db", "bruk_", "bruk-db", "bruk_db"]
            .into_iter()
            .map(their_server)
            .collect(),
        ..ResolvedMcpSet::default()
    };
    let (_session, events) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_servers(theirs),
    );
    let new = f.fake.received("session/new").last().cloned().unwrap();
    let started: Vec<&str> = new["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|server| server["name"].as_str().unwrap())
        .collect();
    assert_eq!(started, ["bruk-db", "bruk_db", "bruk"]);
    let warnings: Vec<String> = lock(&events)
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Warning { message } if message.contains("Bruk's own server") => {
                Some(message.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        [
            "Agents would take the tools of the MCP server `bruk__db` for those of Bruk's own server, `bruk`, so this session starts without it. Rename it to use it.",
            "Agents would take the tools of the MCP server `bruk_` for those of Bruk's own server, `bruk`, so this session starts without it. Rename it to use it.",
        ]
    );
}

/// A build that can't give agents a relay never gives them one that would start the app: its
/// sessions start without Bruk's tools, saying subagents aren't available, as they do on an agent
/// that can't start stdio servers.
#[test]
fn a_host_without_a_relay_opens_sessions_without_bruks_tools_and_says_so() {
    for agent in AGENTS {
        let f = fixture_with(agent, false, |fake| fake);
        let (session, events) = f.open(f.request(SandboxMode::WorkspaceWrite));
        assert_eq!(session.bruk_mcp_socket(), None, "{agent:?}");
        assert!(
            f.fake
                .mcp_servers(session.session_id())
                .iter()
                .all(|server| server.name() != "bruk"),
            "{agent:?}"
        );
        let warnings: Vec<String> = lock(&events)
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Warning { message } => Some(message.clone()),
                _ => None,
            })
            .collect();
        assert!(
            warnings.iter().any(|warning| warning
                == "This build of Bruk can't give agents its own tools, so this session starts without them: subagents aren't available in it."),
            "{agent:?}: {warnings:?}"
        );
    }
}

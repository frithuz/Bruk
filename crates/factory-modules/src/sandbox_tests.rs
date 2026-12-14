//! Bruk's sandbox modes end to end (BRUK-13): the host's permission policy answering the fake ACP
//! agent made to behave like Claude, Codex and Antigravity, each run in the mode
//! `factory_acp::sandbox` maps the step's mode to. And the project's network policy (BRUK-89):
//! trusted hosts, and the questions the host puts to people about the rest. And the gaps BRUK-93
//! closed: Antigravity's commands as sandbox escapes, MCP servers in read-only sessions, and
//! Codex's network access left to the project's policy.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use factory_config::{
    SandboxNetworkPolicy, SandboxRequestAnswer,
    mcp::{DeniedMcpServer, McpServerDef, McpTransport, ResolvedMcpServer, ResolvedMcpSet},
};
use factory_types::{McpOrigin, ProjectMcpFile};

use factory_acp::{
    client::{AcpAdapter, AcpConnection, ClientOptions, SessionOpen, SessionOptions},
    sandbox::{antigravity, claude::ClaudeSandbox, codex},
    testing::{FakeAcpAgent, FakeTurn, FakeTurnEnd},
    tools,
};
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, InstallStatus, PermissionRequest,
        PromptRequest, SandboxMode, SessionStartRequest, StopReason, ToolKind, ToolPolicy,
    },
    services::ProcessSpec,
};
use serde_json::{Map, Value, json};

use crate::{
    HostSession, MAX_REFUSAL_RECOVERIES, ModuleHost, ModuleHostConfig, PermissionAnswer,
    PermissionPrompt, PermissionPrompter, PromptSettled, SessionRequest, TurnOutcome, lock,
    tests::init_repo,
};

const MODES: [SandboxMode; 3] = [
    SandboxMode::ReadOnly,
    SandboxMode::WorkspaceWrite,
    SandboxMode::FullAccess,
];

/// Claude on a machine where its command sandbox works.
const CLAUDE: ClaudeSandbox = ClaudeSandbox::new(true);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Agent {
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

    /// The mode a new or reopened session starts in, and the modes the agent offers once Bruk has
    /// set it up. Codex starts in `agent`, as it does without `INITIAL_AGENT_MODE`, so the tests
    /// see Bruk move it.
    fn modes(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Claude => ("default", &["default", "acceptEdits", "plan"]),
            Self::Codex => (
                "agent",
                &["read-only", "workspace-write", "agent", "agent-full-access"],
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

    /// What each agent's module declares.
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

/// The parts of each agent module's adapter that carry out the sandbox mode.
struct Adapter(Agent);

impl AcpAdapter for Adapter {
    fn turn_snapshot<'a>(&self, meta: &'a Map<String, Value>) -> Option<&'a Value> {
        match self.0 {
            Agent::Antigravity => meta.get("antigravity")?.get("turnUsage"),
            _ => None,
        }
    }

    fn usage_model(&self, meta: Option<&Map<String, Value>>) -> Option<String> {
        match self.0 {
            Agent::Claude => meta?.get("_claude/model")?.as_str().map(str::to_owned),
            _ => None,
        }
    }

    fn label(&self) -> &str {
        self.0.name()
    }

    fn session_meta(&self, open: &SessionOpen<'_>) -> Map<String, Value> {
        match self.0 {
            Agent::Claude => CLAUDE.session_meta(open.request),
            Agent::Codex | Agent::Antigravity => Map::new(),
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

    fn tool_policy_warning(&self, request: &SessionStartRequest) -> Option<String> {
        let unasked = tools::mcp_servers_used_unasked(request);
        let gaps = match self.0 {
            Agent::Claude => tools::claude::gaps(&request.tool_policy),
            Agent::Codex => tools::codex_gaps(request),
            Agent::Antigravity => tools::gaps_by_kind(
                &request.tool_policy,
                tools::antigravity_asks_first(request.sandbox_mode),
                &unasked,
            ),
        };
        gaps.warning(self.0.name())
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
        let options = ClientOptions::new("0.0.0-test")
            .with_cancel_grace(Duration::from_secs(2))
            .with_shutdown_grace(Duration::from_millis(200));
        let connection = AcpConnection::spawn(
            &self.fake.context(),
            ProcessSpec::new("fake-agent"),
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

pub(crate) struct Fixture {
    _home: tempfile::TempDir,
    host: ModuleHost,
    pub(crate) fake: FakeAcpAgent,
    agent: Agent,
    /// A git repository with a committed `README.md`.
    workspace: PathBuf,
}

pub(crate) fn fixture<F>(agent: Agent, turn: F) -> Fixture
where
    F: Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static,
{
    fixture_with(agent, |fake| fake.on_prompt(turn))
}

/// A fixture whose fake agent `configure` sets up further, its turns included.
pub(crate) fn fixture_with(
    agent: Agent,
    configure: impl FnOnce(FakeAcpAgent) -> FakeAcpAgent,
) -> Fixture {
    let (current, modes) = agent.modes();
    let choices: Vec<Value> = modes
        .iter()
        .map(|mode| json!({ "value": mode, "name": mode }))
        .collect();
    let fake = configure(FakeAcpAgent::new().with_config_options(json!([{
        "id": "mode", "name": "Mode", "category": "mode", "type": "select",
        "currentValue": current, "options": choices,
    }])));
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("repo");
    std::fs::create_dir(&workspace).unwrap();
    init_repo(&workspace);
    let provider = Arc::new(Provider {
        agent,
        fake: fake.clone(),
    });
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")),
        vec![Arc::new(AgentModule(provider))],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    Fixture {
        _home: home,
        host,
        fake,
        agent,
        workspace,
    }
}

impl Fixture {
    pub(crate) fn request(&self, mode: SandboxMode) -> SessionRequest {
        SessionRequest::new(
            AgentProviderId::from_static(self.agent.id()),
            &self.workspace,
            mode,
        )
        .with_isolated_worktree(true)
    }

    pub(crate) fn open(
        &self,
        request: SessionRequest,
    ) -> (HostSession, Arc<Mutex<Vec<AgentEvent>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink_events = Arc::clone(&events);
        let session = self.open_with(
            request,
            Arc::new(move |event: AgentEvent| lock(&sink_events).push(event)),
        );
        (session, events)
    }

    /// Opens a session whose events go to `sink`.
    pub(crate) fn open_with(
        &self,
        request: SessionRequest,
        sink: Arc<dyn crate::SessionEventSink>,
    ) -> HostSession {
        self.host
            .open_session(request, sink, &CancelToken::new())
            .unwrap()
    }

    fn turn(&self, mode: SandboxMode, prompt: &str) -> TurnOutcome {
        let (session, _) = self.open(self.request(mode));
        assert_eq!(
            self.mode_of(&session).as_deref(),
            Some(self.agent.mode_for(mode, &ToolPolicy::default()))
        );
        session
            .prompt(PromptRequest::text(prompt), &CancelToken::new())
            .unwrap()
    }

    fn mode_of(&self, session: &HostSession) -> Option<String> {
        self.fake
            .session_option(session.session_id(), "mode")
            .and_then(|mode| mode.as_str().map(str::to_owned))
    }

    fn prompts(&self) -> Vec<String> {
        self.fake
            .received("session/prompt")
            .iter()
            .map(|prompt| {
                prompt["prompt"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect()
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

fn edit_call(id: &str, path: &Path) -> Value {
    json!({
        "toolCallId": id, "title": format!("Edit {}", path.display()), "kind": "edit",
        "locations": [{ "path": path }],
        "content": [{ "type": "diff", "path": path, "newText": "changed\n" }],
    })
}

fn command_call(id: &str, input: Value) -> Value {
    json!({ "toolCallId": id, "title": "Run a command", "kind": "execute", "rawInput": input })
}

/// The `what=answer` pairs a turn reported.
fn answers(outcome: &TurnOutcome) -> Vec<String> {
    outcome
        .message_text
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_agent_runs_in_the_mode_its_mapping_picks_and_never_one_that_approves_by_itself() {
    for agent in [Agent::Claude, Agent::Codex, Agent::Antigravity] {
        let f = fixture(agent, |_turn| FakeTurnEnd::end_turn());
        for mode in MODES {
            let (session, _) = f.open(f.request(mode));
            let current = f.mode_of(&session).unwrap();
            assert_eq!(
                current,
                agent.mode_for(mode, &ToolPolicy::default()),
                "{agent:?} {mode:?}"
            );
            assert!(
                !["auto", "bypassPermissions", "plan", "agent", "auto_edit"]
                    .contains(&current.as_str()),
                "{agent:?} {mode:?} runs in {current}"
            );
        }
    }
}

#[test]
fn claude_sessions_carry_the_sandbox_and_tools_of_their_mode() {
    let f = fixture(Agent::Claude, |_turn| FakeTurnEnd::end_turn());
    for mode in MODES {
        let _session = f.open(f.request(mode));
    }
    let options: Vec<Value> = f
        .fake
        .received("session/new")
        .iter()
        .map(|new| new["_meta"]["claudeCode"]["options"].clone())
        .collect();
    let [read_only, write, full] = &options[..] else {
        panic!("{options:?}");
    };
    for options in &options {
        assert_eq!(options["allowDangerouslySkipPermissions"], false);
    }
    // The writing tools in read-only, and Claude's own subagents in every mode.
    assert_eq!(
        read_only["settings"]["permissions"]["deny"],
        json!([
            "Edit",
            "Write",
            "NotebookEdit",
            "Agent",
            "Task",
            "Workflow",
            "ListAgents",
            "SendMessage"
        ])
    );
    assert_eq!(read_only["settings"]["sandbox"]["enabled"], true);
    assert_eq!(
        read_only["settings"]["sandbox"]["filesystem"]["denyWrite"],
        json!([f.workspace])
    );
    assert_eq!(
        write["settings"]["sandbox"]["autoAllowBashIfSandboxed"],
        true
    );
    assert_eq!(
        write["settings"]["sandbox"]["allowUnsandboxedCommands"],
        false
    );
    let own = json!({ "deny": ["Agent", "Task", "Workflow", "ListAgents", "SendMessage"] });
    assert_eq!(write["settings"]["permissions"], own);
    assert_eq!(full["settings"]["permissions"], own);
    assert_eq!(full["settings"]["sandbox"]["enabled"], false);
}

#[test]
fn claude_requests_are_answered_from_the_step_mode() {
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let dir = Arc::clone(&workspace);
    let f = fixture(Agent::Claude, move |turn| {
        let workspace = lock(&dir).clone();
        let claude = [
            ("allow-once", "allow_once"),
            ("allow-with-updates", "allow_once"),
            ("reject", "reject_once"),
        ];
        let plan = [
            ("bypassPermissions", "allow_always"),
            ("acceptEdits", "allow_always"),
            ("default", "allow_once"),
            ("plan", "reject_once"),
        ];
        let answers = [
            (
                "network",
                ask(
                    turn,
                    json!({
                        "toolCallId": "net", "title": "Network access", "kind": "other",
                        "rawInput": { "host": "registry.npmjs.org" },
                    }),
                    &[("allow", "allow_once"), ("reject", "reject_once")],
                ),
            ),
            (
                "edit",
                ask(
                    turn,
                    edit_call("edit", &workspace.join("src/lib.rs")),
                    &claude,
                ),
            ),
            (
                "outside",
                ask(turn, edit_call("outside", Path::new("/etc/hosts")), &claude),
            ),
            (
                "command",
                ask(
                    turn,
                    command_call("cmd", json!({ "command": "cargo test" })),
                    &claude,
                ),
            ),
            (
                "unsandboxed",
                ask(
                    turn,
                    command_call(
                        "esc",
                        json!({ "command": "cargo test", "dangerouslyDisableSandbox": true }),
                    ),
                    &claude,
                ),
            ),
            (
                "plan",
                ask(
                    turn,
                    json!({ "toolCallId": "plan", "title": "Approve Plan", "kind": "switch_mode" }),
                    &plan,
                ),
            ),
        ];
        let text: Vec<String> = answers
            .iter()
            .map(|(what, answer)| format!("{what}={answer}"))
            .collect();
        turn.message(&text.join(" "));
        FakeTurnEnd::end_turn()
    });
    *lock(&workspace) = f.workspace.clone();

    let read_only = f.turn(SandboxMode::ReadOnly, "go");
    assert_eq!(
        answers(&read_only),
        [
            "network=reject",
            "edit=reject",
            "outside=reject",
            "command=reject",
            "unsandboxed=reject",
            "plan=plan"
        ]
    );
    assert_eq!(read_only.refusals.len(), 6);
    let network = &read_only.refusals[0];
    assert_eq!(network.kind, ToolKind::Other);
    assert!(
        network.reason.contains("registry.npmjs.org"),
        "{}",
        network.reason
    );

    let write = f.turn(SandboxMode::WorkspaceWrite, "go");
    assert_eq!(
        answers(&write),
        [
            "network=reject",
            "edit=allow-once",
            "outside=reject",
            "command=allow-once",
            "unsandboxed=reject",
            "plan=plan"
        ]
    );

    // Full access allows each request once, never "allow similar commands from now on", and
    // still keeps Claude out of bypassPermissions.
    let full = f.turn(SandboxMode::FullAccess, "go");
    assert_eq!(
        answers(&full),
        [
            "network=allow",
            "edit=allow-once",
            "outside=allow-once",
            "command=allow-once",
            "unsandboxed=allow-once",
            "plan=plan"
        ]
    );
    assert_eq!(full.refusals.len(), 1);
    assert_eq!(full.refusals[0].kind, ToolKind::SwitchMode);

    // No refusal ends a Claude turn, so nothing is prompted again.
    for outcome in [&read_only, &write, &full] {
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(outcome.recovery_prompts, 0);
        assert_eq!(outcome.failure(), None);
    }
}

/// A Codex turn: asks to escalate a command (or to edit, when the prompt says so), and ends as
/// cancelled when refused, as Codex does; told what was refused, it carries on.
fn codex_turn(workspace: Arc<Mutex<PathBuf>>) -> impl Fn(&mut FakeTurn) -> FakeTurnEnd {
    move |turn| {
        let prompt = turn.prompt_text();
        if prompt.contains("Bruk refused") {
            turn.message("Carrying on without it.");
            return FakeTurnEnd::end_turn();
        }
        let call = if prompt == "edit" {
            edit_call("edit", &lock(&workspace).join("README.md"))
        } else {
            command_call(
                "curl",
                json!({ "command": ["curl", "https://example.com"] }),
            )
        };
        let answer = ask(
            turn,
            call,
            &[
                ("accept_execpolicy_amendment", "allow_once"),
                ("allow_for_session", "allow_once"),
                ("allow_once", "allow_once"),
                ("cancel", "reject_once"),
            ],
        );
        if answer == "allow_once" {
            turn.message("Done.");
            FakeTurnEnd::end_turn()
        } else {
            FakeTurnEnd::cancelled()
        }
    }
}

#[test]
fn a_refused_codex_escalation_ends_its_turn_and_the_host_prompts_it_to_carry_on() {
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let f = fixture(Agent::Codex, codex_turn(Arc::clone(&workspace)));
    *lock(&workspace) = f.workspace.clone();

    let write = f.turn(SandboxMode::WorkspaceWrite, "fetch");
    assert_eq!(write.stop_reason, StopReason::EndTurn);
    assert_eq!(write.recovery_prompts, 1);
    assert_eq!(write.message_text, "Carrying on without it.");
    let [refusal] = &write.refusals[..] else {
        panic!("{:?}", write.refusals);
    };
    assert_eq!(refusal.kind, ToolKind::Execute);
    assert!(refusal.reason.contains("sandbox"), "{}", refusal.reason);
    assert_eq!(write.failure(), None);
    let prompts = f.prompts();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("Bruk refused") && prompts[1].contains("workspace write step"),
        "{}",
        prompts[1]
    );

    // An edit in a read-only step is refused the same way: approving it would write the file.
    let read_only = f.turn(SandboxMode::ReadOnly, "edit");
    assert_eq!(read_only.recovery_prompts, 1);
    assert_eq!(read_only.refusals[0].kind, ToolKind::Edit);
    assert_eq!(
        std::fs::read_to_string(f.workspace.join("README.md")).unwrap(),
        "hello\n"
    );

    // Full access allows it once: never "don't ask again" or a saved rule.
    let full = f.turn(SandboxMode::FullAccess, "fetch");
    assert_eq!(full.message_text, "Done.");
    assert!(full.refusals.is_empty());
    assert_eq!(full.recovery_prompts, 0);
}

#[test]
fn the_host_gives_up_on_a_codex_turn_that_keeps_asking() {
    let f = fixture(Agent::Codex, |turn| {
        let answer = ask(
            turn,
            command_call("curl", json!({ "command": "curl https://example.com" })),
            &[("allow_once", "allow_once"), ("cancel", "reject_once")],
        );
        if answer == "allow_once" {
            FakeTurnEnd::end_turn()
        } else {
            FakeTurnEnd::cancelled()
        }
    });
    let outcome = f.turn(SandboxMode::WorkspaceWrite, "fetch");
    assert!(outcome.gave_up_after_refusals);
    assert_eq!(outcome.recovery_prompts, MAX_REFUSAL_RECOVERIES);
    assert_eq!(
        outcome.refusals.len(),
        usize::try_from(MAX_REFUSAL_RECOVERIES).unwrap() + 1
    );
    assert_eq!(f.prompts().len(), outcome.refusals.len());
    let failure = outcome.failure().unwrap();
    assert!(failure.contains("kept asking"), "{failure}");
}

#[test]
fn a_reopened_codex_session_is_put_back_in_the_step_mode() {
    let f = fixture(Agent::Codex, |turn| {
        turn.message("ok");
        FakeTurnEnd::end_turn()
    });
    let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    let id = session.session_id().to_owned();
    session
        .prompt(PromptRequest::text("hello"), &CancelToken::new())
        .unwrap();
    session.close();

    // Codex reopens sessions in the mode it starts in; Bruk sets the step's mode again.
    let (reopened, _) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_resume_session_id(&id),
    );
    assert_eq!(reopened.session_id(), id);
    assert_eq!(f.fake.received("session/resume").len(), 1);
    assert_eq!(f.mode_of(&reopened).as_deref(), Some("workspace-write"));
    let modes_set: Vec<Value> = f
        .fake
        .received("session/set_config_option")
        .iter()
        .filter(|set| set["configId"] == "mode")
        .map(|set| set["value"].clone())
        .collect();
    assert_eq!(
        modes_set,
        [json!("workspace-write"), json!("workspace-write")]
    );
}

#[test]
fn an_agent_that_switches_itself_out_of_the_step_mode_is_put_back() {
    let f = fixture(Agent::Claude, |turn| {
        if turn.prompt_text() == "plan it" {
            turn.switch_mode("plan");
        }
        turn.message("ok");
        FakeTurnEnd::end_turn()
    });
    let (session, events) = f.open(f.request(SandboxMode::WorkspaceWrite));
    session
        .prompt(PromptRequest::text("plan it"), &CancelToken::new())
        .unwrap();
    assert_eq!(f.mode_of(&session).as_deref(), Some("plan"));
    assert!(lock(&events).iter().any(|event| matches!(
        event,
        AgentEvent::Warning { message } if message.contains("switched itself to `plan` mode")
    )));
    session
        .prompt(PromptRequest::text("carry on"), &CancelToken::new())
        .unwrap();
    assert_eq!(f.mode_of(&session).as_deref(), Some("acceptEdits"));
}

#[test]
fn antigravity_read_only_turns_are_reverted_even_when_a_write_didnt_ask() {
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let dir = Arc::clone(&workspace);
    let f = fixture(Agent::Antigravity, move |turn| {
        let readme = lock(&dir).join("README.md");
        let answer = ask(
            turn,
            edit_call("create", &readme),
            &[("allow", "allow_once"), ("deny", "reject_once")],
        );
        // Refused, it writes the file with another tool that doesn't ask, as Antigravity did.
        std::fs::write(&readme, "rewritten anyway\n").unwrap();
        turn.message(&format!("create={answer}"));
        FakeTurnEnd::end_turn()
    });
    *lock(&workspace) = f.workspace.clone();

    let outcome = f.turn(SandboxMode::ReadOnly, "look around");
    assert_eq!(outcome.message_text, "create=deny");
    assert_eq!(outcome.refusals.len(), 1);
    let check = outcome.read_only_check.clone().unwrap();
    assert_eq!(check.changed, ["README.md"]);
    assert_eq!(check.reverted, check.changed);
    assert_eq!(
        std::fs::read_to_string(f.workspace.join("README.md")).unwrap(),
        "hello\n"
    );
    let failure = outcome.failure().unwrap();
    assert!(failure.contains("read-only"), "{failure}");
}

#[test]
fn antigravity_edits_ask_in_workspace_write_and_its_commands_are_sandbox_escapes() {
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let dir = Arc::clone(&workspace);
    let f = fixture(Agent::Antigravity, move |turn| {
        let workspace = lock(&dir).clone();
        let edit = [("allow", "allow_once"), ("deny", "reject_once")];
        let command = [
            ("allow_always", "allow_always"),
            ("allow", "allow_once"),
            ("deny", "reject_once"),
        ];
        let answers = [
            (
                "edit",
                ask(turn, edit_call("in", &workspace.join("src/main.rs")), &edit),
            ),
            (
                "outside",
                ask(turn, edit_call("out", Path::new("/etc/hosts")), &edit),
            ),
            (
                "command",
                ask(
                    turn,
                    command_call("cmd", json!({ "command": "npm test" })),
                    &command,
                ),
            ),
        ];
        let text: Vec<String> = answers
            .iter()
            .map(|(what, answer)| format!("{what}={answer}"))
            .collect();
        turn.message(&text.join(" "));
        FakeTurnEnd::end_turn()
    });
    *lock(&workspace) = f.workspace.clone();

    // Antigravity has no command sandbox, so every command is a sandbox escape, which the
    // default policy refuses without asking; the session says so when it starts.
    let (write, questions, events) =
        f.turn_asking(f.request(SandboxMode::WorkspaceWrite), "go", |_, _, _| {
            panic!("nobody should be asked under the default policy")
        });
    assert_eq!(
        answers(&write),
        ["edit=allow", "outside=deny", "command=deny"]
    );
    assert!(questions.shown().is_empty());
    assert_eq!(write.refusals.len(), 2);
    assert_eq!(write.refusals[1].kind, ToolKind::Execute);
    assert_eq!(
        write.refusals[1].reason,
        "running outside the agent's sandbox isn't allowed in a workspace write step"
    );
    assert_eq!(write.read_only_check, None);
    let warned: Vec<String> = warnings(&events)
        .into_iter()
        .filter(|w| !w.starts_with("Bruk refused"))
        .collect();
    assert_eq!(
        warned,
        [
            "Antigravity has no command sandbox, so Bruk counts every command it asks to run as one outside the sandbox, and this project denies those: it can't run commands in this session. To be asked instead, set Commands outside the sandbox to Ask me in Project Settings › Agents & limits."
        ]
    );

    // A project that asks has people decide each command, warned that it runs with no sandbox,
    // and allows it once at most, never "allow always".
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Deny,
            SandboxRequestAnswer::Ask,
            &[],
        ));
    let (asked, questions, events) =
        f.turn_asking(request, "go", |_, _, _| Some(PermissionAnswer::AllowOnce));
    assert_eq!(
        answers(&asked),
        ["edit=allow", "outside=deny", "command=allow"]
    );
    let [question] = &questions.shown()[..] else {
        panic!("{:?}", questions.shown());
    };
    assert!(question.escapes_sandbox);
    assert_eq!(question.kind, ToolKind::Execute);
    assert_eq!(question.command.as_deref(), Some("npm test"));
    assert_eq!(
        question.question(),
        "Allow Antigravity to run a command outside its sandbox?"
    );
    assert!(question.warning().unwrap().contains("no sandbox at all"));
    assert!(
        !warnings(&events)
            .iter()
            .any(|w| w.contains("no command sandbox")),
        "{events:?}"
    );

    // Full access allows everything once, and neither it nor read-only warns about commands.
    let full = f.turn(SandboxMode::FullAccess, "go");
    assert_eq!(
        answers(&full),
        ["edit=allow", "outside=allow", "command=allow"]
    );
    for mode in [SandboxMode::ReadOnly, SandboxMode::FullAccess] {
        let (_session, events) = f.open(f.request(mode));
        assert!(warnings(&lock(&events)).is_empty(), "{mode:?}");
    }
}

// --- The project's network policy and questions (BRUK-89) ---------------------------------------

/// Puts a session's questions on a channel for the test to answer, and notes how each settled.
struct Questions {
    shown: Mutex<Vec<PermissionPrompt>>,
    settled: Mutex<Vec<(String, PromptSettled)>>,
    tx: Mutex<mpsc::Sender<Asked>>,
}

/// What a turn that asks puts on the test's channel: each question, then how the turn ended.
enum Asked {
    Question(PermissionPrompt),
    Done(TurnOutcome),
}

impl PermissionPrompter for Questions {
    fn show(&self, prompt: &PermissionPrompt) {
        lock(&self.shown).push(prompt.clone());
        let _ = lock(&self.tx).send(Asked::Question(prompt.clone()));
    }

    fn settled(&self, prompt_id: &str, how: PromptSettled) {
        lock(&self.settled).push((prompt_id.to_owned(), how));
    }
}

impl Questions {
    fn shown(&self) -> Vec<PermissionPrompt> {
        lock(&self.shown).clone()
    }

    fn settled(&self) -> Vec<PromptSettled> {
        lock(&self.settled).iter().map(|(_, how)| *how).collect()
    }
}

fn network_policy(
    network: SandboxRequestAnswer,
    escapes: SandboxRequestAnswer,
    trusted: &[&str],
) -> SandboxNetworkPolicy {
    let mut policy = SandboxNetworkPolicy {
        network_requests: network,
        sandbox_escapes: escapes,
        ..SandboxNetworkPolicy::default()
    };
    for host in trusted {
        policy.add_trusted_host(host).unwrap();
    }
    policy
}

impl Fixture {
    /// Runs one turn of a session that asks through a [`Questions`], answering each question as
    /// `answer` says (`None` leaves it unanswered) through the host, as the Inbox and chats do.
    fn turn_asking(
        &self,
        request: SessionRequest,
        prompt: &str,
        mut answer: impl FnMut(&ModuleHost, &HostSession, &PermissionPrompt) -> Option<PermissionAnswer>,
    ) -> (TurnOutcome, Arc<Questions>, Vec<AgentEvent>) {
        let (tx, rx) = mpsc::channel();
        let done = tx.clone();
        let questions = Arc::new(Questions {
            shown: Mutex::new(Vec::new()),
            settled: Mutex::new(Vec::new()),
            tx: Mutex::new(tx),
        });
        let request =
            request.with_permission_prompter(Arc::clone(&questions) as Arc<dyn PermissionPrompter>);
        let (session, events) = self.open(request);
        let outcome = thread::scope(|scope| {
            scope.spawn(|| {
                let outcome = session
                    .prompt(PromptRequest::text(prompt), &CancelToken::new())
                    .unwrap();
                let _ = done.send(Asked::Done(outcome));
            });
            loop {
                let asked = rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("the turn never ended");
                match asked {
                    Asked::Question(question) => {
                        if let Some(answer) = answer(&self.host, &session, &question) {
                            assert!(
                                self.host.answer_permission(&question.id, answer),
                                "{question:?}"
                            );
                        }
                    }
                    Asked::Done(outcome) => break outcome,
                }
            }
        });
        let events = lock(&events).clone();
        (outcome, questions, events)
    }
}

/// A Claude turn whose sandbox asks to reach each of `hosts` in turn, and reports the answers.
fn claude_reaching(hosts: &'static [&'static str]) -> impl Fn(&mut FakeTurn) -> FakeTurnEnd {
    move |turn| {
        let answers: Vec<String> = hosts
            .iter()
            .enumerate()
            .map(|(n, host)| {
                let answer = ask(
                    turn,
                    json!({
                        "toolCallId": format!("net-{n}"), "title": "Network access", "kind": "other",
                        "rawInput": { "host": host },
                    }),
                    &[("allow", "allow_once"), ("reject", "reject_once")],
                );
                format!("{host}={answer}")
            })
            .collect();
        turn.message(&answers.join(" "));
        FakeTurnEnd::end_turn()
    }
}

fn warnings(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Warning { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn claude_reaches_trusted_hosts_and_asks_about_the_others_once() {
    let f = fixture(
        Agent::Claude,
        claude_reaching(&["registry.npmjs.org:443", "api.example.com", "evil.example"]),
    );
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Deny,
            &["registry.npmjs.org"],
        ));
    let (outcome, questions, events) = f.turn_asking(request, "install", |_, _, question| {
        Some(match question.network_host.as_deref() {
            Some("api.example.com") => PermissionAnswer::AllowOnce,
            _ => PermissionAnswer::Deny,
        })
    });

    assert_eq!(
        answers(&outcome),
        [
            "registry.npmjs.org:443=allow",
            "api.example.com=allow",
            "evil.example=reject"
        ]
    );
    // The trusted host isn't asked about; the others each get a question of their own.
    let shown = questions.shown();
    let hosts: Vec<_> = shown.iter().map(|q| q.network_host.as_deref()).collect();
    assert_eq!(hosts, [Some("api.example.com"), Some("evil.example")]);
    assert_ne!(shown[0].id, shown[1].id);
    for question in &shown {
        assert_eq!(question.agent, "Claude");
        assert_eq!(question.kind, ToolKind::Other);
        assert!(!question.escapes_sandbox);
        assert_eq!(question.warning(), None);
        assert_eq!(question.working_dir, f.workspace.canonicalize().unwrap());
    }
    assert_eq!(
        shown[0].question(),
        "Allow Claude to reach api.example.com?"
    );
    assert_eq!(
        questions.settled(),
        [PromptSettled::Allowed, PromptSettled::Denied]
    );
    let [refusal] = &outcome.refusals[..] else {
        panic!("{:?}", outcome.refusals);
    };
    assert_eq!(
        refusal.reason,
        "the user denied network access to evil.example"
    );
    let warnings = warnings(&events);
    assert!(
        warnings
            .iter()
            .any(|w| w == "Allowed once: Claude may reach api.example.com."),
        "{warnings:?}"
    );
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.failure(), None);
}

#[test]
fn the_default_policy_refuses_untrusted_hosts_and_escapes_without_asking() {
    let f = fixture(
        Agent::Claude,
        claude_reaching(&["registry.npmjs.org", "api.example.com"]),
    );
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Deny,
            SandboxRequestAnswer::Deny,
            &["registry.npmjs.org"],
        ));
    let (outcome, questions, _) = f.turn_asking(request, "install", |_, _, _| {
        panic!("nobody should be asked")
    });
    assert_eq!(
        answers(&outcome),
        ["registry.npmjs.org=allow", "api.example.com=reject"]
    );
    assert!(questions.shown().is_empty());
    assert!(outcome.refusals[0].reason.contains("trusted hosts"));

    // A session without a policy of its own trusts nothing.
    let (outcome, questions, _) = f.turn_asking(
        f.request(SandboxMode::WorkspaceWrite),
        "install",
        |_, _, _| panic!("nobody should be asked"),
    );
    assert_eq!(
        answers(&outcome),
        ["registry.npmjs.org=reject", "api.example.com=reject"]
    );
    assert!(questions.shown().is_empty());
}

#[test]
fn read_only_sessions_never_ask_whatever_the_project_says() {
    let f = fixture(Agent::Claude, |turn| {
        let network = ask(
            turn,
            json!({
                "toolCallId": "net", "title": "Network access", "kind": "other",
                "rawInput": { "host": "registry.npmjs.org" },
            }),
            &[("allow", "allow_once"), ("reject", "reject_once")],
        );
        let unsandboxed = ask(
            turn,
            command_call(
                "esc",
                json!({ "command": "npm install", "dangerouslyDisableSandbox": true }),
            ),
            &[("allow-once", "allow_once"), ("reject", "reject_once")],
        );
        turn.message(&format!("network={network} unsandboxed={unsandboxed}"));
        FakeTurnEnd::end_turn()
    });
    let request = f
        .request(SandboxMode::ReadOnly)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Ask,
            &["registry.npmjs.org"],
        ));
    let (outcome, questions, _) = f.turn_asking(request, "look", |_, _, _| {
        panic!("a read-only session never asks")
    });
    assert_eq!(answers(&outcome), ["network=reject", "unsandboxed=reject"]);
    assert!(questions.shown().is_empty());
    assert_eq!(outcome.refusals.len(), 2);
}

#[test]
fn a_question_nobody_answers_is_denied_when_its_wait_runs_out() {
    let f = fixture(Agent::Claude, claude_reaching(&["api.example.com"]));
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Deny,
            &[],
        ))
        .with_permission_timeout(Duration::from_millis(10));
    let (outcome, questions, _) = f.turn_asking(request, "fetch", |_, _, _| None);
    assert_eq!(answers(&outcome), ["api.example.com=reject"]);
    assert_eq!(questions.settled(), [PromptSettled::TimedOut]);
    let [question] = &questions.shown()[..] else {
        panic!("{:?}", questions.shown());
    };
    assert_eq!(question.timeout, Duration::from_millis(10));
    assert_eq!(
        outcome.refusals[0].reason,
        "nobody allowed network access to api.example.com within 10 ms, so Bruk denied it"
    );
    // The Inbox item answered after the deadline changes nothing.
    assert!(
        !f.host
            .answer_permission(&question.id, PermissionAnswer::AllowOnce)
    );
}

#[test]
fn answers_for_other_or_finished_questions_are_ignored() {
    let f = fixture(
        Agent::Claude,
        claude_reaching(&["first.example", "second.example"]),
    );
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Deny,
            &[],
        ));
    let mut first_id = None;
    let (outcome, questions, _) = f.turn_asking(request, "fetch", |host, _, question| {
        match &first_id {
            None => {
                assert!(!host.answer_permission("perm-made-up-1", PermissionAnswer::AllowOnce));
                first_id = Some(question.id.clone());
                Some(PermissionAnswer::AllowOnce)
            }
            Some(first) => {
                // An approval left over from the first question can't approve this one.
                assert!(!host.answer_permission(first, PermissionAnswer::AllowOnce));
                Some(PermissionAnswer::Deny)
            }
        }
    });
    assert_eq!(
        answers(&outcome),
        ["first.example=allow", "second.example=reject"]
    );
    assert_eq!(
        questions.settled(),
        [PromptSettled::Allowed, PromptSettled::Denied]
    );
}

#[test]
fn nobody_is_asked_without_a_prompter_and_the_request_is_refused() {
    let f = fixture(Agent::Claude, claude_reaching(&["api.example.com"]));
    let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite).with_network_policy(
        network_policy(SandboxRequestAnswer::Ask, SandboxRequestAnswer::Ask, &[]),
    ));
    let outcome = session
        .prompt(PromptRequest::text("fetch"), &CancelToken::new())
        .unwrap();
    assert_eq!(answers(&outcome), ["api.example.com=reject"]);
    assert!(
        outcome.refusals[0].reason.contains("nobody Bruk can ask"),
        "{}",
        outcome.refusals[0].reason
    );
}

#[test]
fn codex_escalations_warn_that_allowing_drops_the_sandbox_and_a_denial_is_recovered_from() {
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let f = fixture(Agent::Codex, codex_turn(Arc::clone(&workspace)));
    *lock(&workspace) = f.workspace.clone();
    let policy = network_policy(SandboxRequestAnswer::Deny, SandboxRequestAnswer::Ask, &[]);

    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(policy.clone());
    let (denied, questions, _) =
        f.turn_asking(request, "fetch", |_, _, _| Some(PermissionAnswer::Deny));
    let [question] = &questions.shown()[..] else {
        panic!("{:?}", questions.shown());
    };
    assert!(question.escapes_sandbox);
    assert_eq!(question.kind, ToolKind::Execute);
    assert_eq!(
        question.command.as_deref(),
        Some("curl https://example.com")
    );
    assert_eq!(question.network_host, None);
    assert_eq!(
        question.question(),
        "Allow Codex to run a command outside its sandbox?"
    );
    assert!(question.warning().unwrap().contains("no sandbox at all"));
    // Denied, Codex's turn ends as cancelled, and the host tells it to carry on without it.
    assert_eq!(denied.recovery_prompts, 1);
    assert_eq!(denied.message_text, "Carrying on without it.");
    assert!(
        denied.refusals[0]
            .reason
            .starts_with("the user denied running"),
        "{}",
        denied.refusals[0].reason
    );
    assert_eq!(denied.failure(), None);
    let prompts = f.prompts();
    assert!(prompts[1].contains("Bruk refused"), "{}", prompts[1]);

    // Allowed, it gets Codex's "allow once", never "don't ask again" or a command rule.
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(policy);
    let (allowed, _, _) = f.turn_asking(request, "fetch", |_, _, _| {
        Some(PermissionAnswer::AllowOnce)
    });
    assert_eq!(allowed.message_text, "Done.");
    assert!(allowed.refusals.is_empty());
    assert_eq!(allowed.recovery_prompts, 0);
}

#[test]
fn stopping_a_turn_withdraws_its_question() {
    let f = fixture(Agent::Claude, |turn| {
        let answer = ask(
            turn,
            json!({
                "toolCallId": "net", "title": "Network access", "kind": "other",
                "rawInput": { "host": "api.example.com" },
            }),
            &[("allow", "allow_once"), ("reject", "reject_once")],
        );
        turn.message(&format!("answer={answer}"));
        if turn.is_cancelled() {
            FakeTurnEnd::cancelled()
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let request = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Deny,
            &[],
        ));
    let mut asked = None;
    let (outcome, questions, _) = f.turn_asking(request, "fetch", |_, session, question| {
        asked = Some(question.id.clone());
        session.cancel().unwrap();
        None
    });
    assert_eq!(questions.settled(), [PromptSettled::Withdrawn]);
    assert_eq!(outcome.stop_reason, StopReason::Cancelled);
    // Withdrawn isn't refused: there's no follow-up prompt and nothing for the step to fail on.
    assert!(outcome.refusals.is_empty());
    assert_eq!(outcome.recovery_prompts, 0);
    assert!(
        !f.host
            .answer_permission(&asked.unwrap(), PermissionAnswer::AllowOnce)
    );
}

/// A call to Claude's tool `tool`, named as `claude-agent-acp` names it.
fn claude_tool(id: &str, tool: &str, kind: &str, input: Value) -> Value {
    json!({
        "toolCallId": id, "title": tool, "kind": kind, "rawInput": input,
        "_meta": { "claudeCode": { "toolName": tool } },
    })
}

#[test]
fn claude_requests_the_agents_tool_lists_rule_out_are_refused_by_name_in_every_mode() {
    let f = fixture(Agent::Claude, |turn| {
        let claude = [("allow-once", "allow_once"), ("reject", "reject_once")];
        let calls = [
            (
                "status",
                claude_tool("t1", "Bash", "execute", json!({ "command": "git status" })),
            ),
            (
                "push",
                claude_tool("t2", "Bash", "execute", json!({ "command": "git push" })),
            ),
            (
                "fetch",
                claude_tool("t3", "WebFetch", "fetch", json!({ "url": "https://x.dev" })),
            ),
            (
                "linear",
                claude_tool("t4", "mcp__linear__get_issue", "other", json!({})),
            ),
            (
                "github",
                claude_tool("t5", "mcp__github__create_pr", "other", json!({})),
            ),
            (
                "network",
                claude_tool(
                    "t6",
                    "SandboxNetworkAccess",
                    "other",
                    json!({ "host": "registry.npmjs.org" }),
                ),
            ),
        ];
        let text: Vec<String> = calls
            .into_iter()
            .map(|(what, call)| format!("{what}={}", ask(turn, call, &claude)))
            .collect();
        turn.message(&text.join(" "));
        FakeTurnEnd::end_turn()
    });
    let lists = ToolPolicy::new(
        ["Read", "Grep", "Bash(git:*)", "mcp__linear"],
        ["Bash(git push:*)"],
    );
    // The session starts both servers; the lists allow only `linear`'s tools.
    let prompt = |mode: SandboxMode| {
        let (session, events) = f.open(
            f.request(mode)
                .with_tool_policy(lists.clone())
                .with_mcp_servers(mcp_set(&[("linear", false), ("github", false)])),
        );
        let outcome = session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap();
        (outcome, warnings(&lock(&events)))
    };

    let (write, warned) = prompt(SandboxMode::WorkspaceWrite);
    assert_eq!(
        answers(&write),
        [
            "status=allow-once",
            "push=reject",
            "fetch=reject",
            "linear=allow-once",
            "github=reject",
            "network=reject"
        ]
    );
    let reasons: Vec<&str> = write.refusals.iter().map(|r| r.reason.as_str()).collect();
    assert_eq!(
        reasons[0],
        "the agent's tool list denies `Bash(git push:*)`"
    );
    assert_eq!(reasons[1], "the agent's tool list doesn't allow `WebFetch`");
    assert_eq!(
        reasons[2],
        "the agent's tool list doesn't allow `mcp__github__create_pr`"
    );
    // The network policy, not the tool lists, decides what the sandbox may reach.
    assert!(reasons[3].contains("trusted hosts"), "{}", reasons[3]);
    assert!(
        warned
            .iter()
            .any(|w| w.starts_with("Bruk refused") && w.contains("denies `Bash(git push:*)`")),
        "{warned:?}"
    );
    // Claude is held to all of these lists, so the session starts without a warning about them.
    assert!(
        !warned.iter().any(|w| w.contains("Bruk can't hold")),
        "{warned:?}"
    );

    let (full, _) = prompt(SandboxMode::FullAccess);
    assert_eq!(
        answers(&full),
        [
            "status=allow-once",
            "push=reject",
            "fetch=reject",
            "linear=allow-once",
            "github=reject",
            "network=allow-once"
        ]
    );

    // Claude's settings take the lists too.
    let new = f.fake.received("session/new");
    let deny = &new[0]["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["deny"];
    for rule in ["Bash(git push:*)", "WebFetch", "Edit", "Glob"] {
        assert!(
            deny.as_array().unwrap().contains(&json!(rule)),
            "{rule}: {deny}"
        );
    }
}

#[test]
fn claude_creates_files_with_edit_allowed_and_asks_about_edits_when_commands_are_restricted() {
    // An `Edit` rule covers `Write` and `NotebookEdit`, as Claude's own `Edit` rules do
    // (BRUK-132).
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let dir = Arc::clone(&workspace);
    let f = fixture(Agent::Claude, move |turn| {
        let workspace = lock(&dir).clone();
        let claude = [("allow-once", "allow_once"), ("reject", "reject_once")];
        let file = workspace.join("src/new.rs");
        let mut write = claude_tool(
            "w1",
            "Write",
            "edit",
            json!({ "file_path": file, "content": "fn main() {}\n" }),
        );
        write["locations"] = json!([{ "path": file }]);
        let notebook_file = workspace.join("notes.ipynb");
        let mut notebook = claude_tool(
            "n1",
            "NotebookEdit",
            "edit",
            json!({ "notebook_path": notebook_file }),
        );
        notebook["locations"] = json!([{ "path": notebook_file }]);
        let mkdir = claude_tool("c1", "Bash", "execute", json!({ "command": "mkdir build" }));
        let text = format!(
            "write={} notebook={} mkdir={}",
            ask(turn, write, &claude),
            ask(turn, notebook, &claude),
            ask(turn, mkdir, &claude)
        );
        turn.message(&text);
        FakeTurnEnd::end_turn()
    });
    *lock(&workspace) = f.workspace.clone();

    let lists = ToolPolicy::new(["Read", "Glob", "Grep", "Edit"], Vec::<String>::new());
    let (session, _) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(lists),
    );
    // No `Bash` at all, so not `acceptEdits`, which would run `mkdir` and the like without
    // asking: in `default` the edits ask too, and Bruk answers them.
    assert_eq!(f.mode_of(&session).as_deref(), Some("default"));
    let new = &f.fake.received("session/new")[0];
    let deny = new["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["deny"]
        .as_array()
        .unwrap()
        .clone();
    for tool in ["Edit", "Write", "NotebookEdit"] {
        assert!(!deny.contains(&json!(tool)), "{tool}: {deny:?}");
    }
    assert!(deny.contains(&json!("Bash")), "{deny:?}");
    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(
        answers(&outcome),
        ["write=allow-once", "notebook=allow-once", "mkdir=reject"]
    );
    let reasons: Vec<&str> = outcome.refusals.iter().map(|r| r.reason.as_str()).collect();
    assert_eq!(reasons, ["the agent's tool list doesn't allow `Bash`"]);

    // Only lists that allow every command keep `acceptEdits`.
    for (allow, mode) in [
        (["Read", "Edit", "Bash"], "acceptEdits"),
        (["Read", "Edit", "Bash(git:*)"], "default"),
    ] {
        let (session, _) = f.open(
            f.request(SandboxMode::WorkspaceWrite)
                .with_tool_policy(ToolPolicy::new(allow, Vec::<String>::new())),
        );
        assert_eq!(f.mode_of(&session).as_deref(), Some(mode), "{allow:?}");
    }
}

#[test]
fn agents_that_dont_name_their_tools_are_held_to_the_lists_by_kind_and_say_what_they_cant_be() {
    let f = fixture(Agent::Antigravity, |turn| {
        let options = [("allow", "allow_once"), ("reject", "reject_once")];
        let command = ask(
            turn,
            command_call("c1", json!({ "command": "cargo test" })),
            &options,
        );
        turn.message(&format!("command={command}"));
        FakeTurnEnd::end_turn()
    });
    let planner = ToolPolicy::new(["Read", "Glob", "Grep"], Vec::<String>::new());
    // A project that asks about sandbox escapes, so the only warning is about the lists.
    let (session, events) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_network_policy(network_policy(
                SandboxRequestAnswer::Deny,
                SandboxRequestAnswer::Ask,
                &[],
            ))
            .with_tool_policy(planner.clone()),
    );
    let warned = warnings(&lock(&events));
    let [warning] = &warned[..] else {
        panic!("{warned:?}");
    };
    // Antigravity asks before commands and edits, so only what it does without asking is left.
    assert!(
        warning.starts_with("Bruk can't hold Antigravity"),
        "{warning}"
    );
    assert!(warning.contains("`WebFetch`"), "{warning}");
    assert!(!warning.contains("`Bash`"), "{warning}");
    let outcome = session
        .prompt(PromptRequest::text("go"), &CancelToken::new())
        .unwrap();
    assert_eq!(answers(&outcome), ["command=reject"]);
    assert_eq!(
        outcome.refusals[0].reason,
        "the agent's tool list doesn't allow running commands"
    );

    // Codex runs commands in its sandbox without asking, so a rule about commands can't stop them,
    // and changes files without asking outside read-only, which this list allows none of.
    let f = fixture(Agent::Codex, |_turn| FakeTurnEnd::end_turn());
    let some_commands = ToolPolicy::new(["Read", "Glob", "Grep", "Bash(git:*)"], ["Bash(rm:*)"]);
    let (_session, events) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(some_commands),
    );
    let warned = warnings(&lock(&events));
    assert!(
        matches!(&warned[..], [w] if w.starts_with("Bruk can't hold Codex") && w.contains("`Bash(rm:*)`, `Bash` and `Edit`,")),
        "{warned:?}"
    );
    // An allow list that only leaves tools out, as the built-in planner's does, writes no rule
    // Codex breaks (BRUK-132), but leaving out every command and every tool that changes files
    // doesn't stop Codex from running or changing them, so it says so (BRUK-160).
    let (_session, events) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_tool_policy(planner),
    );
    assert_eq!(
        warnings(&lock(&events)),
        [
            "Bruk can't hold Codex to all of the agent definition's tool list. Codex doesn't ask before using `Bash` and `Edit`, so the list can't stop it."
        ]
    );
    // One that allows them, as the built-in implementer's does, says nothing.
    let (_session, events) = f.open(f.request(SandboxMode::WorkspaceWrite).with_tool_policy(
        ToolPolicy::new(
            ["Read", "Edit", "Write", "Glob", "Grep", "Bash"],
            Vec::<String>::new(),
        ),
    ));
    assert!(warnings(&lock(&events)).is_empty());
    // Without tool lists there's nothing to say.
    let (_session, events) = f.open(f.request(SandboxMode::WorkspaceWrite));
    assert!(warnings(&lock(&events)).is_empty());
}

#[test]
fn codex_commands_that_need_the_network_are_left_to_the_projects_sandbox_escape_policy() {
    // Codex's own `network_access` setting no longer reaches it, so a command that needs the
    // network asks to leave the sandbox, and the project's sandbox-escape policy decides.
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let f = fixture(Agent::Codex, codex_turn(Arc::clone(&workspace)));
    *lock(&workspace) = f.workspace.clone();

    let (denied, questions, _) = f.turn_asking(
        f.request(SandboxMode::WorkspaceWrite),
        "fetch",
        |_, _, _| panic!("nobody should be asked under the default policy"),
    );
    assert!(questions.shown().is_empty());
    assert_eq!(denied.refusals[0].kind, ToolKind::Execute);
    assert_eq!(
        denied.refusals[0].reason,
        "running outside the agent's sandbox isn't allowed in a workspace write step"
    );
    assert_eq!(denied.message_text, "Carrying on without it.");

    // Asking about other hosts doesn't help: Codex's requests name no host.
    let hosts_only = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Ask,
            SandboxRequestAnswer::Deny,
            &["example.com"],
        ));
    let (still_denied, questions, _) = f.turn_asking(hosts_only, "fetch", |_, _, _| {
        panic!("nobody should be asked about a sandbox escape the project denies")
    });
    assert!(questions.shown().is_empty());
    assert_eq!(still_denied.refusals.len(), 1);

    // Asking about sandbox escapes puts the command to people.
    let escapes = f
        .request(SandboxMode::WorkspaceWrite)
        .with_network_policy(network_policy(
            SandboxRequestAnswer::Deny,
            SandboxRequestAnswer::Ask,
            &[],
        ));
    let (allowed, questions, _) = f.turn_asking(escapes, "fetch", |_, _, _| {
        Some(PermissionAnswer::AllowOnce)
    });
    assert_eq!(questions.shown().len(), 1);
    assert_eq!(allowed.message_text, "Done.");
    assert!(allowed.refusals.is_empty());
}

// --- MCP servers in read-only sessions (BRUK-93) ---------------------------------------------

/// The step's servers: `(name, named)`, where `named` says the agent's or the step's `mcp:` list
/// names it.
fn mcp_set(servers: &[(&str, bool)]) -> ResolvedMcpSet {
    ResolvedMcpSet {
        servers: servers
            .iter()
            .map(|(name, named)| ResolvedMcpServer {
                def: McpServerDef {
                    name: (*name).to_owned(),
                    transport: McpTransport::Stdio {
                        command: format!("{name}-mcp"),
                        args: vec![],
                        env: Default::default(),
                    },
                    disabled: false,
                },
                origin: McpOrigin::Project(ProjectMcpFile::AgentsMcpConfig),
                required: *named,
            })
            .collect(),
        ..ResolvedMcpSet::default()
    }
}

/// The MCP servers each `session/new` passed, by name.
fn started_servers(fake: &FakeAcpAgent) -> Vec<Vec<String>> {
    fake.received("session/new")
        .iter()
        .map(|new| {
            new["mcpServers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|server| server["name"].as_str().map(str::to_owned))
                .collect()
        })
        .collect()
}

#[test]
fn read_only_sessions_start_only_the_mcp_servers_their_agent_or_step_names() {
    for agent in [Agent::Claude, Agent::Codex, Agent::Antigravity] {
        let f = fixture(agent, |_turn| FakeTurnEnd::end_turn());
        // `linear` is in the agent's or step's `mcp:` list; `github` is only in the project's file.
        let servers = mcp_set(&[("linear", true), ("github", false)]);
        let (_read_only, events) = f.open(
            f.request(SandboxMode::ReadOnly)
                .with_mcp_servers(servers.clone()),
        );
        let read_only_warnings = warnings(&lock(&events));
        let (_write, events) = f.open(
            f.request(SandboxMode::WorkspaceWrite)
                .with_mcp_servers(servers),
        );
        let write_warnings = warnings(&lock(&events));
        // Without an `mcp:` list nothing is named, so a read-only session starts no server.
        let (_unnamed, _) = f.open(
            f.request(SandboxMode::ReadOnly)
                .with_mcp_servers(mcp_set(&[("linear", false), ("github", false)])),
        );

        assert_eq!(
            started_servers(&f.fake),
            [vec!["linear"], vec!["linear", "github"], vec![]],
            "{agent:?}"
        );
        assert_eq!(
            read_only_warnings,
            [
                "Read-only steps and chats only start the MCP servers their agent or step names under `mcp:`, so this session starts without `github`."
            ],
            "{agent:?}"
        );
        assert!(
            !write_warnings.iter().any(|w| w.contains("MCP")),
            "{agent:?}: {write_warnings:?}"
        );
    }
}

#[test]
fn claude_calls_to_mcp_servers_a_read_only_session_didnt_start_are_refused() {
    let f = fixture(Agent::Claude, |turn| {
        let claude = [("allow-once", "allow_once"), ("reject", "reject_once")];
        let linear = ask(
            turn,
            claude_tool("t1", "mcp__linear__get_issue", "other", json!({})),
            &claude,
        );
        let github = ask(
            turn,
            claude_tool("t2", "mcp__github__create_pr", "other", json!({})),
            &claude,
        );
        turn.message(&format!("linear={linear} github={github}"));
        FakeTurnEnd::end_turn()
    });
    let servers = mcp_set(&[("linear", true), ("github", false)]);
    let prompt = |mode: SandboxMode| {
        let (session, _) = f.open(f.request(mode).with_mcp_servers(servers.clone()));
        session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap()
    };

    // In case Claude reaches a server the session didn't start, its tools are refused by name.
    let read_only = prompt(SandboxMode::ReadOnly);
    assert_eq!(answers(&read_only), ["linear=allow-once", "github=reject"]);
    let [refusal] = &read_only.refusals[..] else {
        panic!("{:?}", read_only.refusals);
    };
    assert!(
        refusal.reason.starts_with(
            "`mcp__github__create_pr` belongs to an MCP server this read-only step didn't start"
        ),
        "{}",
        refusal.reason
    );

    let write = prompt(SandboxMode::WorkspaceWrite);
    assert_eq!(answers(&write), ["linear=allow-once", "github=allow-once"]);
}

// --- MCP servers an agent or step names, and tool allow lists (BRUK-108) ----------------------

#[test]
fn claude_calls_to_an_mcp_server_the_agent_or_step_names_are_allowed_whatever_the_allow_list() {
    let f = fixture(Agent::Claude, |turn| {
        let claude = [("allow-once", "allow_once"), ("reject", "reject_once")];
        let calls = [
            (
                "get",
                claude_tool("t1", "mcp__linear__get_issue", "other", json!({})),
            ),
            (
                "delete",
                claude_tool("t2", "mcp__linear__delete_issue", "other", json!({})),
            ),
            (
                "github",
                claude_tool("t3", "mcp__github__create_pr", "other", json!({})),
            ),
        ];
        let text: Vec<String> = calls
            .into_iter()
            .map(|(what, call)| format!("{what}={}", ask(turn, call, &claude)))
            .collect();
        turn.message(&text.join(" "));
        FakeTurnEnd::end_turn()
    });
    // `linear` is named and `github` isn't; the allow list mentions neither.
    let servers = mcp_set(&[("linear", true), ("github", false)]);
    let prompt = |mode: SandboxMode, lists: &ToolPolicy| {
        let (session, events) = f.open(
            f.request(mode)
                .with_mcp_servers(servers.clone())
                .with_tool_policy(lists.clone()),
        );
        let outcome = session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap();
        (outcome, warnings(&lock(&events)))
    };

    let lists = ToolPolicy::new(["Read"], ["mcp__linear__delete_issue"]);
    for mode in [SandboxMode::WorkspaceWrite, SandboxMode::FullAccess] {
        let (outcome, warned) = prompt(mode, &lists);
        assert_eq!(
            answers(&outcome),
            ["get=allow-once", "delete=reject", "github=reject"],
            "{mode:?}"
        );
        let reasons: Vec<&str> = outcome.refusals.iter().map(|r| r.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "the agent's tool list denies `mcp__linear__delete_issue`",
                "the agent's tool list doesn't allow `mcp__github__create_pr`"
            ],
            "{mode:?}"
        );
        assert!(
            !warned.iter().any(|w| w.contains("Bruk can't hold")),
            "{mode:?}: {warned:?}"
        );
    }

    // A deny rule about the whole server still wins.
    let denied = ToolPolicy::new(["Read"], ["mcp__linear"]);
    let (outcome, _) = prompt(SandboxMode::WorkspaceWrite, &denied);
    assert_eq!(
        answers(&outcome),
        ["get=reject", "delete=reject", "github=reject"]
    );
    assert_eq!(
        outcome.refusals[0].reason,
        "the agent's tool list denies `mcp__linear`"
    );
}

#[test]
fn agents_that_use_mcp_tools_without_asking_say_which_rules_they_cant_be_held_to() {
    // In full access Codex and Antigravity call MCP tools without asking, so they can't be held to
    // rules about some of a server's tools; once a named server counts as allowed, a deny rule
    // about one of its tools is one of those. In the other modes they ask, and Bruk applies it.
    let lists = ToolPolicy::new(
        [
            "Read",
            "Glob",
            "Grep",
            "Bash",
            "Edit",
            "Write",
            "NotebookEdit",
            "WebFetch",
            "WebSearch",
        ],
        ["mcp__linear__delete_issue"],
    );
    for agent in [Agent::Codex, Agent::Antigravity] {
        let f = fixture(agent, |_turn| FakeTurnEnd::end_turn());
        let mcp_warnings = |mode: SandboxMode| {
            let (_session, events) = f.open(
                f.request(mode)
                    .with_mcp_servers(mcp_set(&[("linear", true)]))
                    .with_tool_policy(lists.clone()),
            );
            warnings(&lock(&events))
                .into_iter()
                .filter(|w| w.contains("MCP tools"))
                .collect::<Vec<_>>()
        };
        let full = mcp_warnings(SandboxMode::FullAccess);
        assert!(
            matches!(
                &full[..],
                [w] if w.contains(&format!("{} doesn't ask before using MCP tools, so Bruk can't apply `mcp__linear__delete_issue`", agent.name()))
            ),
            "{agent:?}: {full:?}"
        );
        for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
            let warned = mcp_warnings(mode);
            assert!(warned.is_empty(), "{agent:?} {mode:?}: {warned:?}");
        }
    }
}

// --- Codex's MCP tool approvals (BRUK-121) ----------------------------------------------------

/// Codex asking before calling `server`'s tool `tool`, as codex-acp 2.13.0 does: the call is
/// announced first, and the request that follows with the same id carries only the flag. Returns
/// the option the host chose.
fn codex_mcp_call(turn: &FakeTurn, id: &str, server: &str, tool: &str) -> String {
    turn.tool_call(json!({
        "toolCallId": id, "title": format!("mcp.{server}.{tool}"), "kind": "execute",
        "rawInput": { "server": server, "tool": tool, "arguments": {} },
        "_meta": { "is_mcp_tool_call": true },
    }));
    ask(
        turn,
        json!({ "toolCallId": id, "kind": "execute", "_meta": { "is_mcp_tool_approval": true } }),
        &CODEX_OPTIONS,
    )
}

/// Codex's rarer approval, when more than one call to `server` is waiting: an MCP elicitation
/// that names the tool only in its message.
fn codex_mcp_elicitation(turn: &FakeTurn, id: &str, server: &str) -> String {
    ask(
        turn,
        json!({
            "toolCallId": id, "title": "MCP tool call approval", "kind": "execute",
            "rawInput": { "serverName": server, "description": "Allow get_issue to run?" },
        }),
        &CODEX_OPTIONS,
    )
}

const CODEX_OPTIONS: [(&str, &str); 3] = [
    ("allow_once", "allow_once"),
    ("allow_for_session", "allow_once"),
    ("cancel", "reject_once"),
];

#[test]
fn codex_calls_the_tools_of_the_mcp_servers_its_session_started_as_the_tool_lists_allow() {
    let f = fixture(Agent::Codex, |turn| {
        if turn.prompt_text().contains("Bruk refused") {
            turn.message("Carrying on without it.");
            return FakeTurnEnd::end_turn();
        }
        let answers = [
            ("get", codex_mcp_call(turn, "c1", "linear", "get_issue")),
            (
                "delete",
                codex_mcp_call(turn, "c2", "linear", "delete_issue"),
            ),
            ("asked", codex_mcp_elicitation(turn, "e1", "linear")),
            ("github", codex_mcp_call(turn, "c3", "github", "create_pr")),
            ("notion", codex_mcp_call(turn, "c4", "notion", "search")),
        ];
        let text: Vec<String> = answers
            .iter()
            .map(|(what, answer)| format!("{what}={answer}"))
            .collect();
        turn.message(&text.join(" "));
        FakeTurnEnd::end_turn()
    });
    // `linear` is named and `github` isn't, so only a workspace-write session starts `github`;
    // `notion` isn't in the project's file. Under the project's default policy, which refuses
    // sandbox escapes, and with nobody to ask.
    let servers = mcp_set(&[("linear", true), ("github", false)]);
    let prompt = |mode: SandboxMode, lists: &ToolPolicy| {
        let (session, events) = f.open(
            f.request(mode)
                .with_mcp_servers(servers.clone())
                .with_tool_policy(lists.clone()),
        );
        let outcome = session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap();
        (outcome, warnings(&lock(&events)))
    };

    // Without tool lists, a started server's tools are allowed, by name or by server.
    let (read_only, _) = prompt(SandboxMode::ReadOnly, &ToolPolicy::default());
    assert_eq!(
        answers(&read_only),
        [
            "get=allow_once",
            "delete=allow_once",
            "asked=allow_once",
            "github=cancel",
            "notion=cancel"
        ]
    );
    let reasons: Vec<&str> = read_only
        .refusals
        .iter()
        .map(|r| r.reason.as_str())
        .collect();
    assert_eq!(
        reasons,
        [
            "`mcp__github__create_pr` belongs to an MCP server this read-only step didn't start: read-only steps and chats only use the servers their agent or step names under `mcp:`",
            "`mcp__notion__search` belongs to an MCP server this read-only step didn't start: read-only steps and chats only use the servers their agent or step names under `mcp:`",
        ]
    );
    // None is a command or a sandbox escape.
    assert!(
        read_only
            .refusals
            .iter()
            .all(|r| !r.reason.contains("sandbox"))
    );
    let (write, _) = prompt(SandboxMode::WorkspaceWrite, &ToolPolicy::default());
    assert_eq!(
        answers(&write),
        [
            "get=allow_once",
            "delete=allow_once",
            "asked=allow_once",
            "github=allow_once",
            "notion=cancel"
        ]
    );
    assert_eq!(
        write.refusals[0].reason,
        "`mcp__notion__search` belongs to an MCP server this step didn't start"
    );

    // With the built-in planner's allow list, which has no `Bash`, and a deny rule about one of
    // the named server's tools: that tool is refused, and so is the approval that doesn't say
    // which tool it's for.
    let planner = ToolPolicy::new(["Read", "Glob", "Grep"], ["mcp__linear__delete_issue"]);
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        let (outcome, warned) = prompt(mode, &planner);
        assert_eq!(
            answers(&outcome),
            [
                "get=allow_once",
                "delete=cancel",
                "asked=cancel",
                "github=cancel",
                "notion=cancel"
            ],
            "{mode:?}"
        );
        assert_eq!(
            outcome.refusals[0].reason,
            "the agent's tool list denies `mcp__linear__delete_issue`"
        );
        assert_eq!(
            outcome.refusals[1].reason,
            "the agent's tool list only allows some of the tools of the MCP server `linear` (`mcp__linear__delete_issue`), and the agent didn't say which one it's calling"
        );
        // Codex is held to the rule, so the session doesn't warn about it.
        assert!(
            !warned.iter().any(|w| w.contains("MCP tools")),
            "{mode:?}: {warned:?}"
        );
    }
}

/// A Codex MCP approval that names its server neither in the request nor in a tool call announced
/// before it can't be checked against the session's servers and tool lists, and isn't a command:
/// it's refused in every mode, with a note in the transcript, rather than asked about as a sandbox
/// escape, and Codex is told to carry on without it (BRUK-160).
#[test]
fn codex_mcp_approvals_bruk_cant_place_are_refused_with_a_note_not_asked_as_escapes() {
    let f = fixture(Agent::Codex, |turn| {
        if turn.prompt_text().contains("Bruk refused") {
            turn.message("Carrying on without it.");
            return FakeTurnEnd::end_turn();
        }
        let answer = ask(
            turn,
            json!({ "toolCallId": "u1", "title": "Call a tool", "kind": "execute",
                "_meta": { "is_mcp_tool_approval": true } }),
            &CODEX_OPTIONS,
        );
        if answer == "cancel" {
            FakeTurnEnd::cancelled()
        } else {
            turn.message(&answer);
            FakeTurnEnd::end_turn()
        }
    });
    // Even under a policy that would ask about a sandbox escape, with someone to ask.
    let policy = network_policy(SandboxRequestAnswer::Ask, SandboxRequestAnswer::Ask, &[]);
    for mode in [SandboxMode::ReadOnly, SandboxMode::WorkspaceWrite] {
        let request = f
            .request(mode)
            .with_mcp_servers(mcp_set(&[("linear", true)]))
            .with_network_policy(policy.clone());
        let (outcome, questions, events) =
            f.turn_asking(request, "go", |_, _, _| Some(PermissionAnswer::AllowOnce));
        assert!(questions.shown().is_empty(), "{mode:?}");
        let [refusal] = &outcome.refusals[..] else {
            panic!("{mode:?}: {:?}", outcome.refusals);
        };
        assert_eq!(
            refusal.reason,
            "the agent didn't say which MCP server's tool it's calling, so Bruk can't check the call against the servers this session started and the agent's tool list",
            "{mode:?}"
        );
        assert!(
            warnings(&events).contains(&format!(
                "Bruk refused \u{201c}Call a tool\u{201d}: {}.",
                refusal.reason
            )),
            "{mode:?}: {:?}",
            warnings(&events)
        );
        assert_eq!(outcome.recovery_prompts, 1, "{mode:?}");
        assert_eq!(outcome.message_text, "Carrying on without it.", "{mode:?}");
    }
}

#[test]
fn sessions_say_which_mcp_servers_the_agents_allow_list_left_out() {
    let f = fixture(Agent::Claude, |_turn| FakeTurnEnd::end_turn());
    let mcp_warnings = |left_out: &[&str]| {
        let mut servers = mcp_set(&[("linear", true)]);
        servers.not_allowed_left_out = left_out.iter().map(|name| (*name).to_owned()).collect();
        let (_session, events) = f.open(
            f.request(SandboxMode::WorkspaceWrite)
                .with_mcp_servers(servers),
        );
        warnings(&lock(&events))
            .into_iter()
            .filter(|w| w.contains("MCP"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        mcp_warnings(&["github"]),
        [
            "The agent's tool allow list doesn't mention the MCP server `github`, and no `mcp:` list names it, so this session starts without it."
        ]
    );
    assert_eq!(
        mcp_warnings(&["github", "notion"]),
        [
            "The agent's tool allow list doesn't mention the MCP servers `github` and `notion`, and no `mcp:` list names them, so this session starts without them."
        ]
    );
    assert!(mcp_warnings(&[]).is_empty());
    assert_eq!(
        started_servers(&f.fake),
        [vec!["linear"], vec!["linear"], vec!["linear"]]
    );
}

#[test]
fn sessions_say_which_named_mcp_servers_a_deny_rule_kept_out_and_by_which_rule() {
    let f = fixture(Agent::Claude, |_turn| FakeTurnEnd::end_turn());
    let mut servers = mcp_set(&[("linear", true)]);
    servers.denied_left_out = vec![
        DeniedMcpServer {
            server: "github".to_owned(),
            rule: "mcp__github".to_owned(),
        },
        DeniedMcpServer {
            server: "notion".to_owned(),
            rule: "mcp__*".to_owned(),
        },
    ];
    let (_session, events) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_mcp_servers(servers),
    );
    let warned: Vec<String> = warnings(&lock(&events))
        .into_iter()
        .filter(|w| w.contains("MCP"))
        .collect();
    assert_eq!(
        warned,
        [
            "The agent's tool list denies `mcp__github`, so this session starts without the MCP server `github`, though its agent or step names it under `mcp:`.",
            "The agent's tool list denies `mcp__*`, so this session starts without the MCP server `notion`, though its agent or step names it under `mcp:`.",
        ]
    );
    assert_eq!(started_servers(&f.fake), [vec!["linear"]]);
}

mod trace;

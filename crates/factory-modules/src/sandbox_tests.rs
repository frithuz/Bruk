//! Bruk's sandbox modes end to end (BRUK-13): the host's permission policy answering the fake ACP
//! agent made to behave like Claude, Codex and Antigravity, each run in the mode
//! `factory_acp::sandbox` maps the step's mode to.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_acp::{
    client::{AcpAdapter, AcpConnection, ClientOptions, SessionOpen, SessionOptions},
    sandbox::{antigravity, claude::ClaudeSandbox, codex},
    testing::{FakeAcpAgent, FakeTurn, FakeTurnEnd},
};
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, InstallStatus, PermissionRequest,
        PromptRequest, SandboxMode, SessionStartRequest, StopReason, ToolKind,
    },
    services::ProcessSpec,
};
use serde_json::{Map, Value, json};

use crate::{
    HostSession, MAX_REFUSAL_RECOVERIES, ModuleHost, ModuleHostConfig, SessionRequest, TurnOutcome,
    lock, tests::init_repo,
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

    fn mode_for(self, mode: SandboxMode) -> &'static str {
        match self {
            Self::Claude => CLAUDE.session_mode(mode),
            Self::Codex => codex::session_mode(mode),
            Self::Antigravity => antigravity::session_mode(mode),
        }
    }

    /// What each agent's module declares.
    fn capabilities(self) -> AgentCapabilities {
        let capabilities = AgentCapabilities::new().with_cancel(true);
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
        Some(self.0.mode_for(request.sandbox_mode).to_owned())
    }

    fn refine_permission(&self, _raw: &Value, request: PermissionRequest) -> PermissionRequest {
        match self.0 {
            Agent::Claude => CLAUDE.refine_permission(request),
            Agent::Codex => codex::refine_permission(request),
            Agent::Antigravity => request,
        }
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
        let session = self
            .host
            .open_session(
                request,
                Arc::new(move |event: AgentEvent| lock(&sink_events).push(event)),
                &CancelToken::new(),
            )
            .unwrap();
        (session, events)
    }

    fn turn(&self, mode: SandboxMode, prompt: &str) -> TurnOutcome {
        let (session, _) = self.open(self.request(mode));
        assert_eq!(
            self.mode_of(&session).as_deref(),
            Some(self.agent.mode_for(mode))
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
            assert_eq!(current, agent.mode_for(mode), "{agent:?} {mode:?}");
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
    assert_eq!(
        read_only["settings"]["permissions"]["deny"],
        json!(["Edit", "Write", "NotebookEdit"])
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
    assert_eq!(write["settings"].get("permissions"), None);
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
fn antigravity_edits_ask_in_workspace_write_so_only_those_inside_are_allowed() {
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

    // Antigravity has no command sandbox: its approved commands run unsandboxed, as its
    // settings page says.
    let write = f.turn(SandboxMode::WorkspaceWrite, "go");
    assert_eq!(
        answers(&write),
        ["edit=allow", "outside=deny", "command=allow"]
    );
    assert_eq!(write.read_only_check, None);

    let full = f.turn(SandboxMode::FullAccess, "go");
    assert_eq!(
        answers(&full),
        ["edit=allow", "outside=allow", "command=allow"]
    );
}

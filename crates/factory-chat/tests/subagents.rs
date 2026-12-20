//! Subagents in chats end to end (BRUK-112): a chat turn whose agent declares subagents runs
//! through the module host, with the fake ACP agent made to take Bruk's own MCP server and to turn
//! its own subagents off as Claude, Codex and Antigravity do (through the same `factory_acp` parts
//! their modules use). The chat's agent starts children with the start tools and collects their
//! reports with the wait tool, through the real relay.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use factory_acp::{
    client::{AcpAdapter, AcpConnection, ClientOptions, SessionOpen, SessionOptions},
    sandbox::{antigravity, claude::ClaudeSandbox, codex},
    testing::{FakeAcpAgent, FakeMcpServer, FakeTurn, FakeTurnEnd},
    tools,
};
use factory_chat::{
    ChatEntry, ChatEvent, ChatSession, ChatSessionStatus, ChatSubagentRun, ChatTurnControl,
    ChatTurnRequest, ChatWorktreeSetup, UsageCount, spawn_chat_turn,
};
use factory_config::{SandboxNetworkPolicy, SandboxRequestAnswer};
use factory_module_api::{
    AgentProviderId, CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, InstallStatus, PermissionRequest,
        SandboxMode, SessionStartRequest, ToolPolicy,
    },
    services::ProcessSpec,
};
use factory_modules::{
    AgentModules, FakeClock, McpRelay, ModuleHost, ModuleHostConfig, ModuleHostSlot,
    PermissionAnswer, PromptSubagent, SubagentSettings,
};
use factory_types::{ProjectSandboxMode, SubagentStatus, SubagentWait};
use factory_workflows::definitions::{BRUK_CONFIG_DIR, BrukCatalog};
use serde_json::{Map, Value, json};

const RELAY: &str = env!("CARGO_BIN_EXE_chat-mcp-relay");

const AGENTS: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];

/// Claude on a machine where its command sandbox works.
const CLAUDE: ClaudeSandbox = ClaudeSandbox::new(true);

/// The chat's message, which tells its turns from its children's.
const CHAT_PROMPT: &str = "Lead the work.";

/// What the chat's own turn uses, and what each child's does.
const CHAT_TOKENS: u64 = 1050;
const CHILD_TOKENS: u64 = 110;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Something a test or a fake agent's turn says has happened, which another waits for.
#[derive(Default)]
struct Flag {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Flag {
    fn set(&self) {
        *lock(&self.set) = true;
        self.changed.notify_all();
    }

    /// Waits up to 20 seconds for the flag to be set, and says whether it was.
    fn wait(&self) -> bool {
        let (set, _) = self
            .changed
            .wait_timeout_while(lock(&self.set), Duration::from_secs(20), |set| !*set)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *set
    }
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
            .with_mcp_tool_approval(true)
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

/// The parts of each agent module's adapter that give the agent Bruk's own server, turn its own
/// subagents off and fit its permission requests to the host's policy.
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
    /// Every session asked for, the chat's and its children's.
    starts: Mutex<Vec<SessionStartRequest>>,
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
        lock(&self.starts).push(request.clone());
        let mut spec = ProcessSpec::new("fake-agent");
        // As the Codex module starts its adapter: the session's part of `CODEX_CONFIG`.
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

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// The chat's agent, Lead, declares two subagents: Helper, read-only with tool lists of its own
/// and a model, and Scout, which asks for full access. Solo declares none.
const AGENT_FILES: [(&str, &str); 4] = [
    (
        "lead",
        "---\nname: Lead\ndescription: Leads the work.\nsandbox: workspace_write\nsubagents: [helper, scout]\n---\nYou lead the work.\n",
    ),
    (
        "helper",
        "---\nname: Helper\ndescription: Answers one question at a time.\nmodel: fast-model\nsandbox: read_only\ntools:\n  allow: [Read, Grep]\n  deny: [Bash]\n---\nYou help.\n",
    ),
    (
        "scout",
        "---\nname: Scout\ndescription: Looks around.\nsandbox: full_access\n---\nYou scout.\n",
    ),
    (
        "solo",
        "---\nname: Solo\ndescription: Works alone.\n---\nYou work alone.\n",
    ),
];

struct Fixture {
    _home: tempfile::TempDir,
    repo: PathBuf,
    host: Arc<ModuleHost>,
    fake: FakeAcpAgent,
    provider: Arc<Provider>,
    agent: Agent,
}

fn fixture<F>(agent: Agent, turn: F) -> Fixture
where
    F: Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static,
{
    fixture_on(agent, None, turn)
}

/// A [`fixture`] whose host reads its timeouts from `clock`, when it's given one.
fn fixture_on<F>(agent: Agent, clock: Option<FakeClock>, turn: F) -> Fixture
where
    F: Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static,
{
    let (current, modes) = agent.modes();
    let choices: Vec<Value> = modes
        .iter()
        .map(|mode| json!({ "value": mode, "name": mode }))
        .collect();
    let fake = FakeAcpAgent::new()
        .starting_mcp_servers()
        .with_config_options(json!([
            {
                "id": "mode", "name": "Mode", "category": "mode", "type": "select",
                "currentValue": current, "options": choices,
            },
            {
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": "big-model",
                "options": [
                    { "value": "big-model", "name": "Big" },
                    { "value": "fast-model", "name": "Fast" },
                ],
            },
        ]))
        .on_prompt(turn);
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    let agents = repo.join(BRUK_CONFIG_DIR).join("agents");
    fs::create_dir_all(&agents).unwrap();
    for (id, text) in AGENT_FILES {
        fs::write(agents.join(format!("{id}.md")), text).unwrap();
    }
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);
    let provider = Arc::new(Provider {
        agent,
        fake: fake.clone(),
        starts: Mutex::default(),
    });
    let config = ModuleHostConfig::new(home.path().join("modules"))
        .with_mcp_relay(McpRelay::new(RELAY, Vec::<String>::new()));
    let config = match clock {
        Some(clock) => config.with_clock(clock),
        None => config,
    };
    let host = ModuleHost::start(config, vec![Arc::new(AgentModule(Arc::clone(&provider)))]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    Fixture {
        _home: home,
        repo,
        host: Arc::new(host),
        fake,
        provider,
        agent,
    }
}

impl Fixture {
    /// A chat turn with Lead in the project's checkout, with workspace-write access and waits that
    /// last `wait` at most.
    fn request(&self, wait: Duration) -> ChatTurnRequest {
        let provider = AgentProviderId::from_static(self.agent.id());
        ChatTurnRequest {
            account: None,
            session_id: "chat-subagents".to_owned(),
            project_id: 7,
            provider: provider.clone(),
            agent: Some("lead".to_owned()),
            model: None,
            reasoning_effort: None,
            sandbox: ProjectSandboxMode::WorkspaceWrite,
            resume_session_id: None,
            resume_via_module: false,
            prompt: CHAT_PROMPT.to_owned(),
            attachments: Vec::new(),
            working_dir: self.repo.clone(),
            worktree: None,
            runtime_dir: self
                .repo
                .parent()
                .unwrap()
                .join("chats")
                .join("chat-subagents"),
            catalog: BrukCatalog::load_for_project(&self.repo),
            project_model_override: None,
            project_env: BTreeMap::new(),
            command_path: factory_types::CommandPath::Bruk,
            secret_resolver: None,
            secrets_cache: None,
            agent_modules: AgentModules::new(
                ModuleHostSlot::running(Arc::clone(&self.host)),
                [provider],
            ),
            chat_mcp_trust: Default::default(),
            mcp_left_out: Vec::new(),
            sandbox_network: SandboxNetworkPolicy::default(),
            subagents: SubagentSettings {
                wait_limit: wait,
                ..SubagentSettings::default()
            },
            quiet_timeout: None,
        }
    }

    fn starts(&self) -> Vec<SessionStartRequest> {
        lock(&self.provider.starts).clone()
    }

    fn clear_starts(&self) {
        lock(&self.provider.starts).clear();
    }
}

/// Collects a chat turn's events until it finishes, calling `on_event` with each as it arrives.
fn turn_with(
    req: ChatTurnRequest,
    mut on_event: impl FnMut(&ChatTurnControl, &ChatEvent),
) -> Vec<ChatEvent> {
    let (control, rx) = spawn_chat_turn(req);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events = Vec::new();
    loop {
        let event = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.stop();
                panic!("the turn didn't finish within 60s: {events:#?}");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        on_event(&control, &event);
        let done = matches!(event, ChatEvent::TurnFinished { .. });
        events.push(event);
        if done {
            break;
        }
    }
    events
}

fn turn(req: ChatTurnRequest) -> Vec<ChatEvent> {
    turn_with(req, |_, _| {})
}

fn finished(events: &[ChatEvent]) -> (ChatSessionStatus, Option<String>) {
    events
        .iter()
        .find_map(|event| match event {
            ChatEvent::TurnFinished { status, error } => Some((*status, error.clone())),
            _ => None,
        })
        .unwrap()
}

/// The run of child `id` in the chat.
fn chat_run(chat: &ChatSession, id: &str) -> ChatSubagentRun {
    chat.entries
        .iter()
        .find_map(|entry| match entry {
            ChatEntry::Subagent { run } if run.child_id == id => Some(run.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no run of {id}: {:#?}", chat.entries))
}

/// The notices in a subagent's run.
fn run_notices(run: &ChatSubagentRun) -> Vec<String> {
    run.entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The waits in the chat.
fn chat_waits(chat: &ChatSession) -> Vec<SubagentWait> {
    chat.entries
        .iter()
        .filter_map(|entry| match entry {
            ChatEntry::SubagentWait { wait } => Some(wait.clone()),
            _ => None,
        })
        .collect()
}

/// The chat agent's whole reply: its finished blocks.
fn reply(events: &[ChatEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::AssistantMessage { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// The tokens the turn's usage adds up to.
fn turn_tokens(events: &[ChatEvent]) -> u64 {
    events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Usage {
                tokens: UsageCount::Turn(tokens),
                ..
            } => Some(*tokens),
            _ => None,
        })
        .sum()
}

/// A chat with the turn's events applied, as Bruk keeps it.
fn chat_after(events: &[ChatEvent]) -> ChatSession {
    let mut chat = ChatSession::new(
        "chat-subagents",
        7,
        "repo",
        AgentProviderId::from_static("claude"),
        Some("lead".to_owned()),
        Some("Lead".to_owned()),
        ProjectSandboxMode::WorkspaceWrite,
        1,
    );
    for event in events {
        chat.apply_event(event, 2);
    }
    chat
}

fn text_of(answer: &Value) -> String {
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Starts a child with `tool`, and returns its id.
fn delegate(server: &FakeMcpServer, tool: &str, task: &str) -> String {
    let answer = text_of(&server.call(tool, json!({ "task": task })));
    answer.split('`').nth(1).unwrap_or_default().to_owned()
}

/// The ids a wait's answer says are still running.
fn still_running(answer: &str) -> Vec<String> {
    let Some(line) = answer
        .split("\n\n")
        .find_map(|part| part.strip_prefix("Still running: "))
    else {
        return Vec::new();
    };
    let mut ids: Vec<String> = line
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Waits for `ids` until every report is in, as the agents' models did in BRUK-109: every answer
/// together, and how many waits it took.
fn collect(server: &FakeMcpServer, ids: Vec<String>) -> (String, u32) {
    let mut pending = ids;
    let mut answers = String::new();
    let mut waits = 0;
    while !pending.is_empty() && waits < 100 {
        let answer = text_of(&server.call("wait_for_subagents", json!({ "ids": pending })));
        waits += 1;
        answers.push_str(&answer);
        answers.push('\n');
        pending = still_running(&answer);
    }
    (answers, waits)
}

/// How the chat's agent, `agent`, names its call of Bruk's tool `tool`.
fn shown_title(agent: Agent, tool: &str) -> String {
    match agent {
        Agent::Claude => format!("bruk: {tool}"),
        Agent::Codex => format!("mcp.bruk.{tool}"),
        Agent::Antigravity => format!("bruk_{tool}"),
    }
}

/// Calls Bruk's tool `tool` as the chat's agent does, showing the call (`id`) as its agent names
/// it before making it, and its end after, and returns the answer.
fn call_shown(
    turn: &FakeTurn,
    agent: Agent,
    server: &FakeMcpServer,
    id: &str,
    tool: &str,
    arguments: Value,
) -> String {
    turn.tool_call(json!({
        "toolCallId": id, "title": shown_title(agent, tool), "kind": "other", "status": "pending",
    }));
    let answer = text_of(&server.call(tool, arguments));
    turn.tool_call_update(json!({ "toolCallId": id, "status": "completed" }));
    answer
}

/// Waits for `ids` once, showing the call (`wait-<n>`) as [`call_shown`] does, with what
/// `agent` sends besides when its model talks between waits (BRUK-152): a thought and a line
/// saying it's still waiting, and the usage reports that come with them, which Claude sends as
/// each model response starts and ends, Codex after each response, and Antigravity as each tool
/// call starts. Returns the answer.
fn wait_talking(
    turn: &mut FakeTurn,
    agent: Agent,
    server: &FakeMcpServer,
    n: u32,
    ids: &[String],
) -> String {
    let report = |turn: &FakeTurn| match agent {
        Agent::Claude => turn.add_cost(0.001, 1_000, 200_000),
        Agent::Codex | Agent::Antigravity => turn.context(1_000, 200_000),
    };
    if agent == Agent::Claude {
        report(turn);
    }
    turn.thought("Nothing back yet.");
    turn.message("Still waiting on it\u{2026}\n");
    if agent != Agent::Antigravity {
        report(turn);
    }
    let id = format!("wait-{n}");
    turn.tool_call(json!({
        "toolCallId": id, "title": shown_title(agent, "wait_for_subagents"), "kind": "other",
        "status": "pending",
    }));
    if agent == Agent::Antigravity {
        report(turn);
    }
    let answer = text_of(&server.call("wait_for_subagents", json!({ "ids": ids })));
    turn.tool_call_update(json!({ "toolCallId": id, "status": "completed" }));
    answer
}

/// Waits for `ids` until every report is in, as [`collect`] does, talking between waits as
/// [`wait_talking`] does: every answer together.
fn collect_talking(
    turn: &mut FakeTurn,
    agent: Agent,
    server: &FakeMcpServer,
    ids: Vec<String>,
) -> String {
    let mut pending = ids;
    let mut answers = String::new();
    let mut waits = 0;
    while !pending.is_empty() && waits < 100 {
        waits += 1;
        let answer = wait_talking(turn, agent, server, waits, &pending);
        answers.push_str(&answer);
        answers.push('\n');
        pending = still_running(&answer);
    }
    answers
}

fn chat_usage() -> Value {
    json!({ "inputTokens": 1000, "outputTokens": 50, "totalTokens": CHAT_TOKENS })
}

fn child_usage() -> Value {
    json!({ "inputTokens": 100, "outputTokens": 10, "totalTokens": CHILD_TOKENS })
}

/// The chat's session, and the child whose instructions include `instructions`.
fn child<'a>(
    agent: Agent,
    starts: &'a [SessionStartRequest],
    instructions: &str,
) -> &'a SessionStartRequest {
    starts
        .iter()
        .find(|start| {
            start
                .system_instructions
                .as_deref()
                .is_some_and(|text| text.contains(instructions))
        })
        .unwrap_or_else(|| panic!("{agent:?}: no child with {instructions}"))
}

#[test]
fn only_the_leads_answer_previews_the_chat_turn() {
    use factory_modules::telemetry::{Capture, Grant, Operation, Role};

    let f = fixture(Agent::Claude, |turn| {
        if turn.prompt_text() == CHAT_PROMPT {
            let server = turn.mcp_server("bruk").unwrap();
            let id = delegate(&server, "delegate_to_helper", "Inspect files.");
            let (report, _) = collect(&server, vec![id]);
            assert!(report.contains("Helper result"));
            turn.message("Lead answer");
        } else {
            turn.message("Helper result");
        }
        FakeTurnEnd::end_turn()
    });
    let capture = Capture {
        prompts: true,
        replies: true,
        ..Capture::default()
    };
    f.host.telemetry.set_capture(capture);
    let sink = f.host.telemetry.record_with(
        "chat",
        Grant {
            traces: true,
            capture,
            ..Grant::default()
        },
    );
    let events = turn(f.request(Duration::from_secs(10)));
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    let spans = sink.spans();
    let root = spans
        .iter()
        .find(|s| s.operation == Operation::Chat)
        .unwrap();
    assert_eq!(root.fields.content.prompt.as_deref(), Some(CHAT_PROMPT));
    assert_eq!(root.fields.content.reply.as_deref(), Some("Lead answer"));
    assert!(spans.iter().any(|s| s.operation == Operation::Prompt
        && s.fields.role == Some(Role::Child)
        && s.fields.content.reply.as_deref() == Some("Helper result")));
}

#[test]
fn a_chat_hands_work_to_its_subagents_and_their_usage_counts_toward_the_turn_and_the_chat() {
    for agent in AGENTS {
        let announced = Arc::new(Flag::default());
        let heard = Arc::clone(&announced);
        let f = fixture(agent, move |turn| {
            if turn.prompt_text() != CHAT_PROMPT {
                let reply = format!("done: {}", turn.prompt_text());
                turn.message(&reply);
                return FakeTurnEnd::end_turn().with_usage(child_usage());
            }
            let server = turn.mcp_server("bruk").expect("the chat has Bruk's server");
            let tools: Vec<String> = server
                .tools()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap_or_default().to_owned())
                .collect();
            turn.message("Handing it out.");
            // The agent shows its call of the start tool, as each agent names it.
            let title = match agent {
                Agent::Claude => "bruk: delegate_to_helper",
                Agent::Codex => "mcp.bruk.delegate_to_helper",
                Agent::Antigravity => "bruk_delegate_to_helper",
            };
            turn.tool_call(json!({
                "toolCallId": "start-1", "title": title, "kind": "other", "status": "completed",
            }));
            // An agent announces a call before it makes it; the call comes through another
            // process (the relay), so it's made once the chat has heard the announcement, which
            // shows what it said before it.
            assert!(heard.wait(), "the chat never heard the call");
            let ids = vec![
                delegate(&server, "delegate_to_helper", "Count the files."),
                delegate(&server, "delegate_to_scout", "Look around."),
            ];
            let (answers, _) = collect(&server, ids);
            turn.message(&format!("tools={} {answers}", tools.join(",")));
            FakeTurnEnd::end_turn().with_usage(chat_usage())
        });
        let events = turn_with(f.request(Duration::from_secs(10)), |_, event| {
            if matches!(event, ChatEvent::AssistantMessage { text } if text == "Handing it out.") {
                announced.set();
            }
        });
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
        let reply = reply(&events);
        assert!(
            reply.contains("tools=delegate_to_helper,delegate_to_scout,wait_for_subagents"),
            "{agent:?} {reply}"
        );
        assert!(
            reply
                .contains("## Report from `helper-1` (Helper, finished)\n\ndone: Count the files."),
            "{agent:?} {reply}"
        );
        assert!(
            reply.contains("## Report from `scout-1` (Scout, finished)\n\ndone: Look around."),
            "{agent:?} {reply}"
        );
        // Each child's run shows where its start call was, after what the agent said before
        // it, with what it did and its report from Bruk's own record.
        let chat = chat_after(&events);
        let helper = chat_run(&chat, "helper-1");
        assert_eq!(helper.task, "Count the files.", "{agent:?}");
        assert_eq!(helper.status, SubagentStatus::Finished, "{agent:?}");
        assert_eq!(helper.report, "done: Count the files.", "{agent:?}");
        assert_eq!(helper.tokens, CHILD_TOKENS, "{agent:?}");
        assert!(helper.duration_ms.is_some(), "{agent:?}");
        assert!(
            helper.entries.iter().any(|entry| matches!(
                entry,
                ChatEntry::Assistant { text, .. } if text == "done: Count the files."
            )),
            "{agent:?} {:#?}",
            helper.entries
        );
        assert_eq!(chat_run(&chat, "scout-1").report, "done: Look around.");
        let first_run = chat
            .entries
            .iter()
            .position(|entry| matches!(entry, ChatEntry::Subagent { .. }))
            .unwrap();
        assert!(
            matches!(
                &chat.entries[first_run - 1],
                ChatEntry::Assistant { text, .. } if text == "Handing it out."
            ),
            "{agent:?} {:#?}",
            chat.entries
        );
        // The agent's own showing of its call of Bruk's tool is left out.
        assert!(
            !chat.entries.iter().any(|entry| matches!(
                entry,
                ChatEntry::Tool { target, .. } if target.contains("delegate_to")
            )),
            "{agent:?} {:#?}",
            chat.entries
        );
        let reported: usize = chat_waits(&chat)
            .iter()
            .map(|wait| wait.reported.len())
            .sum();
        assert_eq!(reported, 2, "{agent:?}");
        // What the children used counts toward the turn, and so toward the chat's totals.
        let used = CHAT_TOKENS + 2 * CHILD_TOKENS;
        assert_eq!(turn_tokens(&events), used, "{agent:?}");
        assert_eq!(chat.total_tokens, used, "{agent:?}");
        assert_eq!(chat.token_breakdown.total(), used, "{agent:?}");

        // Each child's session is built from its subagent's definition, on the chat's agent in
        // its working directory, never with wider access than the chat's, and without Bruk's
        // tools.
        let starts = f.starts();
        assert_eq!(starts.len(), 3, "{agent:?}");
        if agent == Agent::Claude {
            let sessions = f.fake.received("session/new");
            assert_eq!(sessions.len(), starts.len());
            for session in sessions {
                let denied =
                    &session["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["deny"];
                assert!(
                    denied
                        .as_array()
                        .unwrap()
                        .contains(&json!("ScheduleWakeup"))
                );
            }
        }
        let parent = &starts[0];
        assert!(parent.bruk_mcp_server.is_some(), "{agent:?}");
        assert_eq!(parent.sandbox_mode, SandboxMode::WorkspaceWrite);
        let helper = child(agent, &starts, "You help.");
        assert_eq!(helper.sandbox_mode, SandboxMode::ReadOnly, "{agent:?}");
        assert_eq!(
            helper.tool_policy,
            ToolPolicy::new(["Read", "Grep"], ["Bash"]),
            "{agent:?}"
        );
        assert_eq!(helper.model.as_deref(), Some("fast-model"), "{agent:?}");
        assert_eq!(helper.bruk_mcp_server, None, "{agent:?}");
        // Antigravity doesn't enforce read-only, so its read-only child works in a throwaway copy
        // of the chat's working directory, gone once it ended (BRUK-122).
        if agent == Agent::Antigravity {
            assert_ne!(helper.working_dir, parent.working_dir);
            assert!(
                !helper.working_dir.exists(),
                "{}",
                helper.working_dir.display()
            );
        } else {
            assert_eq!(helper.working_dir, parent.working_dir, "{agent:?}");
        }
        assert_eq!(helper.resume_session_id, None, "{agent:?}");
        let scout = child(agent, &starts, "You scout.");
        assert_eq!(scout.sandbox_mode, SandboxMode::WorkspaceWrite, "{agent:?}");
        assert_eq!(scout.model, None, "{agent:?}");
        assert_eq!(scout.bruk_mcp_server, None, "{agent:?}");
        assert_eq!(scout.working_dir, parent.working_dir, "{agent:?}");

        // In a read-only chat, every child is read-only too, whatever its own says.
        f.clear_starts();
        let mut req = f.request(Duration::from_secs(10));
        req.sandbox = ProjectSandboxMode::ReadOnly;
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
        let starts = f.starts();
        assert_eq!(starts[0].sandbox_mode, SandboxMode::ReadOnly, "{agent:?}");
        let scout = child(agent, &starts, "You scout.");
        assert_eq!(scout.sandbox_mode, SandboxMode::ReadOnly, "{agent:?}");
    }
}

#[test]
fn a_chat_whose_agent_declares_no_subagents_gets_no_bruk_tools() {
    for agent in AGENTS {
        let f = fixture(agent, |turn| {
            let has_bruk = turn.mcp_server("bruk").is_some();
            turn.message(&format!("bruk={has_bruk}"));
            FakeTurnEnd::end_turn()
        });
        let mut req = f.request(Duration::from_secs(10));
        req.agent = Some("solo".to_owned());
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
        assert_eq!(reply(&events), "bruk=false", "{agent:?}");
        let starts = f.starts();
        assert_eq!(starts.len(), 1, "{agent:?}");
        assert_eq!(starts[0].bruk_mcp_server, None, "{agent:?}");
    }
}

#[test]
fn a_child_that_outlasts_the_wait_limit_comes_back_through_repeated_waits() {
    for agent in AGENTS {
        // Helper finishes once two waits have run out without it.
        let waited = Arc::new(Flag::default());
        let in_turn = Arc::clone(&waited);
        let f = fixture(agent, move |turn| {
            if turn.prompt_text() != CHAT_PROMPT {
                assert!(in_turn.wait(), "the chat's agent never waited twice");
                turn.message("took my time");
                return FakeTurnEnd::end_turn().with_usage(child_usage());
            }
            let server = turn.mcp_server("bruk").unwrap();
            let id = delegate(&server, "delegate_to_helper", "Take your time.");
            let mut answers = String::new();
            for _ in 0..2 {
                let answer = text_of(&server.call("wait_for_subagents", json!({ "ids": [id] })));
                assert_eq!(
                    still_running(&answer),
                    std::slice::from_ref(&id),
                    "{answer}"
                );
                answers.push_str(&answer);
                answers.push('\n');
            }
            in_turn.set();
            let (rest, waits) = collect(&server, vec![id]);
            turn.message(&format!("waits={} {answers}{rest}", waits + 2));
            FakeTurnEnd::end_turn()
        });
        let events = turn(f.request(Duration::from_millis(20)));
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
        let reply = reply(&events);
        let waits: u32 = reply
            .strip_prefix("waits=")
            .and_then(|rest| rest.split(' ').next())
            .and_then(|n| n.parse().ok())
            .unwrap();
        assert!(waits >= 3, "{agent:?} {reply}");
        assert!(
            reply.contains("Still running: `helper-1`"),
            "{agent:?} {reply}"
        );
        assert!(
            reply.contains("## Report from `helper-1` (Helper, finished)\n\ntook my time"),
            "{agent:?} {reply}"
        );
    }
}

/// Holds a chat's three running children until as many run at once as its limit lets them, or
/// as are left, so a test sees the most that run together without timing them; the second of
/// them also until the chat's first wait has returned, so that with one at once, that wait sees
/// the third still queued.
#[derive(Default)]
struct Waves {
    state: Mutex<Wave>,
    changed: Condvar,
}

#[derive(Default)]
struct Wave {
    /// How many children may run at once.
    limit: u32,
    running: u32,
    most: u32,
    finished: u32,
    /// The chat's agent has started all three.
    delegated: bool,
    /// The chat's first wait has returned.
    waited: bool,
}

impl Waves {
    /// Starts over, for a turn that lets `limit` children run at once.
    fn reset(&self, limit: u32) {
        *lock(&self.state) = Wave {
            limit,
            ..Wave::default()
        };
    }

    fn update(&self, change: impl FnOnce(&mut Wave)) {
        change(&mut lock(&self.state));
        self.changed.notify_all();
    }

    /// Child `n` runs until its wave is full (for at most 20 seconds), then ends.
    fn run(&self, n: u32) {
        let mut wave = lock(&self.state);
        wave.running += 1;
        wave.most = wave.most.max(wave.running);
        self.changed.notify_all();
        let (mut wave, _) = self
            .changed
            .wait_timeout_while(wave, Duration::from_secs(20), |wave| {
                let full = wave.delegated && wave.running >= wave.limit.min(3 - wave.finished);
                !(full && (n != 2 || wave.waited))
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        wave.running -= 1;
        wave.finished += 1;
        drop(wave);
        self.changed.notify_all();
    }

    fn most(&self) -> u32 {
        lock(&self.state).most
    }
}

#[test]
fn children_beyond_the_limit_queue_under_the_projects_setting_or_else_the_apps() {
    for agent in AGENTS {
        let waves = Arc::new(Waves::default());
        let in_turn = Arc::clone(&waves);
        let f = fixture(agent, move |turn| {
            if let Some(n) = turn
                .prompt_text()
                .strip_prefix("Part ")
                .and_then(|rest| rest.strip_suffix('.'))
            {
                in_turn.run(n.parse().unwrap());
                turn.message("done");
                return FakeTurnEnd::end_turn();
            }
            let server = turn.mcp_server("bruk").unwrap();
            let ids: Vec<String> = (1..=3)
                .map(|n| delegate(&server, "delegate_to_helper", &format!("Part {n}.")))
                .collect();
            in_turn.update(|wave| wave.delegated = true);
            let first = text_of(&server.call("wait_for_subagents", json!({ "ids": ids })));
            in_turn.update(|wave| wave.waited = true);
            let (rest, _) = collect(&server, still_running(&first));
            turn.message(&format!("{first}\n{rest}"));
            FakeTurnEnd::end_turn()
        });
        // (project, app): the project's setting, and the app's when the project sets none.
        for (project, app, expected) in [(Some(1), 3, 1), (None, 2, 2)] {
            waves.reset(expected);
            let mut req = f.request(Duration::from_secs(10));
            req.subagents.project_limit = project;
            req.subagents.app_limit = app;
            let events = turn(req);
            let (status, error) = finished(&events);
            assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
            assert_eq!(waves.most(), expected, "{agent:?} {project:?} {app}");
            let reply = reply(&events);
            for n in 1..=3 {
                assert!(
                    reply.contains(&format!("Report from `helper-{n}` (Helper, finished)")),
                    "{agent:?} {reply}"
                );
            }
            // The runs past the limit start queued, and every one ends finished.
            let queued = events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        ChatEvent::SubagentStarted { run } if run.status == SubagentStatus::Queued
                    )
                })
                .count();
            assert_eq!(queued, 3 - expected as usize, "{agent:?}");
            let chat = chat_after(&events);
            for n in 1..=3 {
                let run = chat_run(&chat, &format!("helper-{n}"));
                assert_eq!(run.status, SubagentStatus::Finished, "{agent:?}");
            }
        }
    }
}

/// Asks for permission the way `agent` asks about `kind` (`edit` or `execute`), and returns the
/// option the host chose (`-` for none).
fn ask(agent: Agent, turn: &FakeTurn, id: &str, kind: &str) -> String {
    let mut call = json!({ "toolCallId": id, "title": format!("{kind} it"), "kind": kind });
    match (agent, kind) {
        (Agent::Claude, "execute") => {
            call["rawInput"] = json!({
                "command": "curl https://example.com", "dangerouslyDisableSandbox": true,
            });
            call["_meta"] = json!({ "claudeCode": { "toolName": "Bash" } });
        }
        (Agent::Claude, _) => {
            call["rawInput"] = json!({ "file_path": "src/main.rs" });
            call["_meta"] = json!({ "claudeCode": { "toolName": "Edit" } });
        }
        (_, "execute") => call["rawInput"] = json!({ "command": "curl https://example.com" }),
        _ => {}
    }
    turn.request_permission(
        call,
        json!([
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "reject", "name": "Reject", "kind": "reject_once" },
        ]),
    )
    .unwrap_or_else(|| "-".to_owned())
}

#[test]
fn a_childs_questions_show_in_the_chat_naming_it_and_its_tool_lists_and_access_apply() {
    for agent in AGENTS {
        let f = fixture(agent, move |turn| {
            match turn.prompt_text().as_str() {
                // Helper is read-only, and its tool lists leave out commands.
                "Change things." => {
                    let edit = ask(agent, turn, "e1", "edit");
                    let command = ask(agent, turn, "c1", "execute");
                    turn.message(&format!("edit={edit} command={command}"));
                    FakeTurnEnd::end_turn()
                }
                // Scout works with the chat's workspace-write access, so the project's policy
                // asks the user about a command outside the sandbox.
                "Fetch something." => {
                    let command = ask(agent, turn, "c2", "execute");
                    turn.message(&format!("command={command}"));
                    FakeTurnEnd::end_turn()
                }
                _ => {
                    let server = turn.mcp_server("bruk").unwrap();
                    let ids = vec![
                        delegate(&server, "delegate_to_helper", "Change things."),
                        delegate(&server, "delegate_to_scout", "Fetch something."),
                    ];
                    let (answers, _) = collect(&server, ids);
                    turn.message(&answers);
                    FakeTurnEnd::end_turn()
                }
            }
        });
        let mut req = f.request(Duration::from_secs(10));
        req.sandbox_network = SandboxNetworkPolicy {
            sandbox_escapes: SandboxRequestAnswer::Ask,
            ..SandboxNetworkPolicy::default()
        };
        let host = Arc::clone(&f.host);
        let mut asked = Vec::new();
        let events = turn_with(req, |_, event| {
            if let ChatEvent::PermissionRequested(prompt) = event {
                asked.push((prompt.agent.clone(), prompt.question()));
                assert_eq!(
                    prompt.subagent,
                    Some(PromptSubagent {
                        label: "Scout (scout-1)".to_owned(),
                        parent: "Lead".to_owned(),
                    }),
                    "{agent:?}"
                );
                assert!(host.answer_permission(&prompt.id, PermissionAnswer::Deny));
            }
        });
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
        let reply = reply(&events);
        assert!(
            reply.contains("(Helper, finished)\n\nedit=reject command=reject"),
            "{agent:?} {reply}"
        );
        assert!(
            reply.contains("(Scout, finished)\n\ncommand=reject"),
            "{agent:?} {reply}"
        );
        let parent = agent.name();
        assert_eq!(
            asked,
            [(
                format!("{parent}'s subagent Scout (scout-1)"),
                format!(
                    "Allow {parent}'s subagent Scout (scout-1) to run a command outside its sandbox?"
                ),
            )],
            "{agent:?}"
        );
        // The question was taken down once answered, and the refusals show in the chat, naming
        // the subagent.
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ChatEvent::PermissionSettled { .. })),
            "{agent:?}"
        );
        let chat = chat_after(&events);
        assert!(chat.permission_prompts.is_empty());
        let helper = run_notices(&chat_run(&chat, "helper-1"));
        assert!(
            helper.iter().any(|n| n.starts_with("Bruk refused")),
            "{agent:?} {helper:#?}"
        );
    }
}

/// Waits until `flag` is set, then calls `then`, on a thread of its own.
fn when_set(flag: &Arc<Flag>, then: impl FnOnce() + Send + 'static) {
    let flag = Arc::clone(flag);
    thread::spawn(move || {
        if flag.wait() {
            then();
        }
    });
}

/// The sessions' ids, whether Helper had Bruk's server, and when its turn started.
#[derive(Default)]
struct Held {
    chat_session: Mutex<String>,
    child_session: Mutex<String>,
    child_had_bruk: AtomicBool,
    child_started: Arc<Flag>,
}

/// A chat whose agent starts Helper, then waits for it when `waits` and otherwise ends its turn
/// at once, and a Helper that works until it's cancelled.
fn held_fixture(agent: Agent, waits: bool) -> (Fixture, Arc<Held>) {
    let held = Arc::new(Held::default());
    let seen = Arc::clone(&held);
    let f = fixture(agent, move |turn| {
        if turn.prompt_text() != CHAT_PROMPT {
            *lock(&seen.child_session) = turn.session_id().to_owned();
            seen.child_had_bruk
                .store(turn.mcp_server("bruk").is_some(), Ordering::SeqCst);
            seen.child_started.set();
            turn.wait_for_cancel(Duration::from_secs(20));
            return FakeTurnEnd::cancelled().with_usage(child_usage());
        }
        *lock(&seen.chat_session) = turn.session_id().to_owned();
        let server = turn.mcp_server("bruk").unwrap();
        let id = delegate(&server, "delegate_to_helper", "Hold on.");
        if !waits {
            // Ends its turn once Helper is at work, without waiting for its report.
            assert!(seen.child_started.wait(), "Helper never started");
            turn.message("Started Helper.");
            return FakeTurnEnd::end_turn().with_usage(chat_usage());
        }
        let answer = text_of(&server.call("wait_for_subagents", json!({ "ids": [id] })));
        turn.message(&answer);
        turn.wait_for_cancel(Duration::from_secs(20));
        FakeTurnEnd::cancelled()
    });
    (f, held)
}

/// Where the first `method` message about `session` comes among every message the agent got.
fn first(f: &Fixture, method: &str, session: &str) -> Option<usize> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    f.fake.received_methods().iter().position(|received| {
        let nth = seen.entry(received.clone()).or_insert(0);
        let params = f.fake.received(received).get(*nth).cloned();
        *nth += 1;
        received == method && params.is_some_and(|params| params["sessionId"] == session)
    })
}

#[test]
fn stop_ends_the_children_before_the_chats_turn_and_children_have_no_bruk_tools() {
    for agent in AGENTS {
        let (f, held) = held_fixture(agent, true);
        let events = turn_with(f.request(Duration::from_secs(10)), |control, event| {
            if matches!(event, ChatEvent::TurnStarted) {
                let control = control.clone();
                when_set(&held.child_started, move || control.stop());
            }
        });
        let (status, _) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Stopped, "{agent:?}");
        // The stopped child's usage still counts.
        assert_eq!(turn_tokens(&events), CHILD_TOKENS, "{agent:?}");
        assert!(
            !held.child_had_bruk.load(Ordering::SeqCst),
            "{agent:?}: one level only"
        );
        // The child has ended, its session closed, before the chat's own turn is stopped.
        let child_session = lock(&held.child_session).clone();
        let chat_session = lock(&held.chat_session).clone();
        assert!(
            first(&f, "session/cancel", &child_session).is_some(),
            "{agent:?}"
        );
        let child_closed =
            first(&f, "session/close", &child_session).expect("the child's session was closed");
        let chat_cancelled =
            first(&f, "session/cancel", &chat_session).expect("the chat's turn was stopped");
        assert!(
            child_closed < chat_cancelled,
            "{agent:?}: child closed at {child_closed}, chat cancelled at {chat_cancelled}"
        );
        let helper = chat_run(&chat_after(&events), "helper-1");
        assert_eq!(helper.status, SubagentStatus::Stopped, "{agent:?}");
        assert_eq!(
            helper.report, "Helper was stopped before it finished.",
            "{agent:?}"
        );
    }
}

#[test]
fn children_the_agent_never_waited_for_end_with_its_turn() {
    for agent in AGENTS {
        let (f, held) = held_fixture(agent, false);
        let started = Instant::now();
        let events = turn(f.request(Duration::from_secs(10)));
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent:?} {error:?}");
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "{agent:?}: the turn waited for its child"
        );
        assert_eq!(reply(&events), "Started Helper.", "{agent:?}");
        // The child was stopped and its session closed before the chat's.
        let child_session = lock(&held.child_session).clone();
        let chat_session = lock(&held.chat_session).clone();
        assert!(
            first(&f, "session/cancel", &child_session).is_some(),
            "{agent:?}"
        );
        let child_closed =
            first(&f, "session/close", &child_session).expect("the child's session was closed");
        let chat_closed =
            first(&f, "session/close", &chat_session).expect("the chat's session was closed");
        assert!(
            child_closed < chat_closed,
            "{agent:?}: child closed at {child_closed}, chat closed at {chat_closed}"
        );
        let chat = chat_after(&events);
        let helper = chat_run(&chat, "helper-1");
        assert_eq!(helper.status, SubagentStatus::Stopped, "{agent:?}");
        assert_eq!(helper.tokens, CHILD_TOKENS, "{agent:?}");
        // Its run comes before the reply the agent ended its turn with.
        let run_at = chat
            .entries
            .iter()
            .position(|entry| matches!(entry, ChatEntry::Subagent { .. }))
            .unwrap();
        assert!(
            chat.entries[run_at..].iter().any(|entry| matches!(
                entry,
                ChatEntry::Assistant { text, .. } if text == "Started Helper."
            )),
            "{agent:?} {:#?}",
            chat.entries
        );
        // What both used counts toward the turn.
        assert_eq!(
            turn_tokens(&events),
            CHAT_TOKENS + CHILD_TOKENS,
            "{agent:?}"
        );
    }
}

// ---- Turns that go quiet (BRUK-116) ----------------------------------------------------------

/// A chat turn whose agent sends nothing for the step timeout is cancelled through the agent's
/// adapter and ends with a notice saying so, the same way for every agent, with what it used
/// counted; usage reports don't count as sending something (BRUK-152). A turn waiting on a
/// subagent that works past the timeout isn't stopped, though its agent's calls of the wait tool
/// don't count (BRUK-123), nor what it writes and reports between them (BRUK-152).
#[test]
fn a_quiet_chat_turn_ends_the_same_way_for_every_agent_unless_its_subagent_works() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        // Each step of the subagent's work, once the chat has shown it.
        let (shown, chat_shown) = mpsc::channel();
        let chat_shown = Mutex::new(chat_shown);
        // The chat's agent has waited twice for it.
        let waited = Arc::new(Flag::default());
        let in_turn = Arc::clone(&waited);
        let f = fixture_on(agent, Some(clock.clone()), move |turn| {
            match turn.prompt_text().as_str() {
                "Go quiet." => {
                    turn.message("Thinking it over.");
                    turn.tool_call(json!({
                        "toolCallId": "read-1", "title": "Read README.md", "kind": "read",
                        "status": "completed",
                    }));
                    // Then only usage reports, which aren't work (BRUK-152).
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while !turn.wait_for_cancel(Duration::from_millis(100))
                        && Instant::now() < deadline
                    {
                        turn.context(1_000, 200_000);
                    }
                    FakeTurnEnd::cancelled().with_usage(chat_usage())
                }
                // The subagent, busy for twice the step timeout on the host's clock, which moves
                // on once the chat has shown each step of its work.
                "Dig." => {
                    for n in 1..=5 {
                        turn.tool_call(json!({
                            "toolCallId": format!("dig-{n}"), "title": "Dig deeper",
                            "kind": "search", "status": "completed",
                        }));
                        let next = lock(&chat_shown).recv_timeout(Duration::from_secs(20));
                        assert!(next.is_ok(), "the chat never showed dig-{n}");
                    }
                    assert!(in_turn.wait(), "the chat's agent never waited twice");
                    turn.message("Found it.");
                    FakeTurnEnd::end_turn().with_usage(child_usage())
                }
                _ => {
                    let server = turn.mcp_server("bruk").unwrap();
                    let started = call_shown(
                        turn,
                        agent,
                        &server,
                        "start-1",
                        "delegate_to_helper",
                        json!({ "task": "Dig." }),
                    );
                    let id = started.split('`').nth(1).unwrap_or_default().to_owned();
                    let answers = collect_talking(turn, agent, &server, vec![id]);
                    turn.message(&answers);
                    FakeTurnEnd::end_turn().with_usage(chat_usage())
                }
            }
        });

        let mut req = f.request(Duration::from_secs(10));
        req.quiet_timeout = Some(Duration::from_millis(500));
        req.prompt = "Go quiet.".to_owned();
        let events = turn_with(req, |_, event| {
            // Its tool call is its last work, and shows only once the host has counted it: the
            // step timeout passes from there, on the host's clock. Not its reply, which shows as
            // the agent's adapter closes it, just before the tool call is counted.
            if matches!(event, ChatEvent::ToolStarted { target, .. } if target == "Read README.md")
            {
                clock.advance(Duration::from_millis(500));
            }
        });
        assert_eq!(
            finished(&events),
            (
                ChatSessionStatus::Failed,
                Some(format!(
                    "{} sent nothing for 500 ms, so Bruk stopped this reply.",
                    agent.name()
                ))
            ),
            "{agent:?}"
        );
        assert_eq!(turn_tokens(&events), CHAT_TOKENS, "{agent:?}");
        assert_eq!(f.fake.received("session/cancel").len(), 1, "{agent:?}");

        // Waits end every 20 ms, so the chat's agent calls the wait tool again and again.
        let mut req = f.request(Duration::from_millis(20));
        req.quiet_timeout = Some(Duration::from_millis(500));
        let mut waits_seen = 0;
        let events = turn_with(req, |_, event| match event {
            ChatEvent::SubagentEntry {
                entry: ChatEntry::Tool { .. },
                ..
            } => {
                clock.advance(Duration::from_millis(200));
                shown.send(()).unwrap();
            }
            ChatEvent::SubagentWaited(_) => {
                waits_seen += 1;
                if waits_seen == 2 {
                    waited.set();
                }
            }
            _ => {}
        });
        assert_eq!(
            finished(&events),
            (ChatSessionStatus::Idle, None),
            "{agent:?}"
        );
        assert_eq!(
            f.fake.received("session/cancel").len(),
            1,
            "{agent:?}: nothing more was cancelled"
        );
        assert!(reply(&events).contains("Found it."), "{agent:?}");
        assert!(chat_waits(&chat_after(&events)).len() > 1, "{agent:?}");
    }
}

/// What a chat turn whose agent waits on a quiet subagent does with its events: once the chat has
/// shown two waits, it moves the host's clock on by `quiet`, the step timeout, as if nothing had
/// come all that time but more waits.
fn quiet_after_two_waits(
    clock: &FakeClock,
    quiet: Duration,
) -> impl FnMut(&ChatTurnControl, &ChatEvent) {
    let clock = clock.clone();
    let mut waits = 0;
    move |_, event| {
        if let ChatEvent::SubagentWaited(_) = event {
            waits += 1;
            if waits == 2 {
                clock.advance(quiet);
            }
        }
    }
}

/// A chat turn whose agent does nothing but wait for a subagent that has gone quiet is cancelled
/// once the step timeout passes, however often it calls the wait tool, the same way for every
/// agent: its calls of Bruk's tools aren't work (BRUK-123). The chat's notice names the subagent
/// that went quiet, and it is stopped with the turn.
#[test]
fn a_chat_turn_waiting_on_a_quiet_subagent_ends_however_often_it_waits() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        let child_started = Flag::default();
        let f = fixture_on(agent, Some(clock.clone()), move |turn| {
            if turn.prompt_text() != CHAT_PROMPT {
                child_started.set();
                // Hung, without a word.
                turn.wait_for_cancel(Duration::from_secs(20));
                return FakeTurnEnd::cancelled().with_usage(child_usage());
            }
            let server = turn.mcp_server("bruk").unwrap();
            let started = call_shown(
                turn,
                agent,
                &server,
                "start-1",
                "delegate_to_helper",
                json!({ "task": "Dig." }),
            );
            let id = started.split('`').nth(1).unwrap_or_default().to_owned();
            // The child's prompt resets the shared clock. Start counting waits after it.
            assert!(child_started.wait(), "Helper never started");
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut waits = 0;
            while !turn.is_cancelled() && Instant::now() < deadline {
                waits += 1;
                call_shown(
                    turn,
                    agent,
                    &server,
                    &format!("wait-{waits}"),
                    "wait_for_subagents",
                    json!({ "ids": [id] }),
                );
            }
            if turn.is_cancelled() {
                return FakeTurnEnd::cancelled().with_usage(chat_usage());
            }
            turn.message("Waited it out.");
            FakeTurnEnd::end_turn().with_usage(chat_usage())
        });
        // Waits end every 20 ms, so the chat's agent calls the wait tool again and again.
        let mut req = f.request(Duration::from_millis(20));
        req.quiet_timeout = Some(Duration::from_millis(600));
        let events = turn_with(
            req,
            quiet_after_two_waits(&clock, Duration::from_millis(600)),
        );
        assert_eq!(
            finished(&events),
            (
                ChatSessionStatus::Failed,
                Some(format!(
                    "{} did nothing but wait for its subagent Helper (helper-1), which sent nothing for 600 ms, so Bruk stopped this reply.",
                    agent.name()
                ))
            ),
            "{agent:?}"
        );
        let chat = chat_after(&events);
        assert!(chat_waits(&chat).len() > 1, "{agent:?}: it kept waiting");
        assert_eq!(
            chat_run(&chat, "helper-1").status,
            SubagentStatus::Stopped,
            "{agent:?}"
        );
    }
}

/// A chat turn whose agent talks between waits for a subagent that has gone quiet, writing a line
/// and reporting usage as each agent does, is cancelled once the step timeout passes all the same,
/// the same way for every agent (BRUK-152): while its subagents run, only its own tool calls are
/// work, and usage reports never are. The chat's notice names the subagent that went quiet, and it
/// is stopped with the turn.
#[test]
fn a_chat_turn_whose_agent_talks_between_waits_on_a_quiet_subagent_still_ends() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        let child_started = Flag::default();
        let f = fixture_on(agent, Some(clock.clone()), move |turn| {
            if turn.prompt_text() != CHAT_PROMPT {
                child_started.set();
                // Hung, without a word.
                turn.wait_for_cancel(Duration::from_secs(20));
                return FakeTurnEnd::cancelled().with_usage(child_usage());
            }
            let server = turn.mcp_server("bruk").unwrap();
            let started = call_shown(
                turn,
                agent,
                &server,
                "start-1",
                "delegate_to_helper",
                json!({ "task": "Dig." }),
            );
            let id = started.split('`').nth(1).unwrap_or_default().to_owned();
            // The child's prompt resets the shared clock. Start counting waits after it.
            assert!(child_started.wait(), "Helper never started");
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut waits = 0;
            while !turn.is_cancelled() && Instant::now() < deadline {
                waits += 1;
                wait_talking(turn, agent, &server, waits, std::slice::from_ref(&id));
            }
            if turn.is_cancelled() {
                return FakeTurnEnd::cancelled().with_usage(chat_usage());
            }
            turn.message("Waited it out.");
            FakeTurnEnd::end_turn().with_usage(chat_usage())
        });
        // Waits end every 20 ms, so the chat's agent talks and waits again and again.
        let mut req = f.request(Duration::from_millis(20));
        req.quiet_timeout = Some(Duration::from_millis(600));
        let events = turn_with(
            req,
            quiet_after_two_waits(&clock, Duration::from_millis(600)),
        );
        assert_eq!(
            finished(&events),
            (
                ChatSessionStatus::Failed,
                Some(format!(
                    "{} did nothing but wait for its subagent Helper (helper-1), which sent nothing for 600 ms, so Bruk stopped this reply.",
                    agent.name()
                ))
            ),
            "{agent:?}"
        );
        assert!(
            reply(&events).contains("Still waiting on it"),
            "{agent:?}: it talked between waits"
        );
        let chat = chat_after(&events);
        assert!(chat_waits(&chat).len() > 1, "{agent:?}: it kept waiting");
        assert_eq!(
            chat_run(&chat, "helper-1").status,
            SubagentStatus::Stopped,
            "{agent:?}"
        );
    }
}

// ---- Subagents that find the agent signed out (BRUK-126) ---------------------------------------

/// Where a subagent finds the chat's agent signed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finding {
    /// Its session won't open.
    Opening,
    /// Its turn fails.
    Turn,
}

/// What the chat's turn saw while a subagent found its agent signed out.
#[derive(Default)]
struct SignOut {
    /// Scout's turn has started: it works until it's stopped.
    scout_started: Flag,
    /// What the chat's agent's wait for its subagents returned.
    answer: Mutex<String>,
    /// The chat's session.
    chat_session: Mutex<String>,
}

/// A chat whose agent starts Scout, which works until it's stopped, then Helper, which finds the
/// agent signed out where `finding` says (`-32000` from `session/new` or `session/prompt`), and
/// waits for them. With `waits_for_cancel`, the chat's turn then waits to be cancelled, and
/// otherwise finishes on what its wait returned, as an agent that took it for a report would.
fn signing_out_fixture(
    agent: Agent,
    finding: Finding,
    waits_for_cancel: bool,
) -> (Fixture, Arc<SignOut>) {
    let seen = Arc::new(SignOut::default());
    let turns = Arc::clone(&seen);
    let fake: Arc<OnceLock<FakeAcpAgent>> = Arc::default();
    let signs_out = Arc::clone(&fake);
    let f = fixture(agent, move |turn| {
        match turn.prompt_text().as_str() {
            "Look around." => {
                turns.scout_started.set();
                turn.wait_for_cancel(Duration::from_secs(20));
                return FakeTurnEnd::cancelled().with_usage(child_usage());
            }
            "Count the files." => return FakeTurnEnd::failing(-32000, "Authentication required"),
            _ => {}
        }
        *lock(&turns.chat_session) = turn.session_id().to_owned();
        let server = turn.mcp_server("bruk").unwrap();
        let scout = delegate(&server, "delegate_to_scout", "Look around.");
        assert!(turns.scout_started.wait(), "Scout never started");
        if finding == Finding::Opening {
            signs_out.get().unwrap().set_signed_in(false);
        }
        let helper = delegate(&server, "delegate_to_helper", "Count the files.");
        let answer = text_of(&server.call("wait_for_subagents", json!({ "ids": [helper, scout] })));
        *lock(&turns.answer) = answer.clone();
        if waits_for_cancel {
            turn.wait_for_cancel(Duration::from_secs(20));
            return FakeTurnEnd::cancelled().with_usage(chat_usage());
        }
        turn.message(&format!("Going on without it. {answer}"));
        FakeTurnEnd::end_turn().with_usage(chat_usage())
    });
    let _ = fake.set(f.fake.clone().requiring_auth());
    f.fake.set_signed_in(true);
    (f, seen)
}

/// A subagent whose session won't open, or whose turn fails, because the chat's agent is signed
/// out ends the reply as the chat's own turn would, the same way for every agent: the chat says
/// its agent is signed out, so whoever runs it freezes it and checks the agent again, and the
/// reply fails naming the subagent. The chat's agent gets no report to work around, but that its
/// turn is ending, and its turn and its other subagents are stopped; one that finishes its turn
/// anyway ends the same way.
#[test]
fn a_subagent_that_finds_its_agent_signed_out_freezes_the_chat_for_every_agent() {
    for agent in AGENTS {
        for finding in [Finding::Opening, Finding::Turn] {
            let waits_for_cancel = finding == Finding::Opening;
            let (f, seen) = signing_out_fixture(agent, finding, waits_for_cancel);
            let started = Instant::now();
            let events = turn(f.request(Duration::from_secs(10)));
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{agent:?} {finding:?}"
            );
            let name = agent.name();
            assert_eq!(
                finished(&events),
                (
                    ChatSessionStatus::Failed,
                    Some(format!(
                        "{name} isn't signed in, as its subagent Helper (helper-1) found, so Bruk stopped this reply: Authentication required."
                    ))
                ),
                "{agent:?} {finding:?}"
            );
            let signed_out: Vec<usize> = events
                .iter()
                .enumerate()
                .filter(|(_, event)| matches!(event, ChatEvent::AgentSignedOut))
                .map(|(at, _)| at)
                .collect();
            assert_eq!(signed_out.len(), 1, "{agent:?} {finding:?}");
            let ended = events
                .iter()
                .position(|event| matches!(event, ChatEvent::TurnFinished { .. }))
                .unwrap();
            assert!(signed_out[0] < ended, "{agent:?} {finding:?}");
            let answer = lock(&seen.answer).clone();
            assert!(
                answer.starts_with(
                    "Bruk is ending this turn: subagent Helper (helper-1) found the agent signed out"
                ),
                "{agent:?} {finding:?} {answer}"
            );
            assert!(!answer.contains("Report from"), "{agent:?} {finding:?}");
            if waits_for_cancel {
                let chat_session = lock(&seen.chat_session).clone();
                assert!(
                    first(&f, "session/cancel", &chat_session).is_some(),
                    "{agent:?} {finding:?}: the chat's turn was cancelled"
                );
            }
            // What the turn and Scout used still counts.
            assert_eq!(
                turn_tokens(&events),
                CHAT_TOKENS + CHILD_TOKENS,
                "{agent:?} {finding:?}"
            );
            let chat = chat_after(&events);
            assert_eq!(
                chat_run(&chat, "helper-1").status,
                SubagentStatus::Failed,
                "{agent:?} {finding:?}"
            );
            assert_eq!(
                chat_run(&chat, "scout-1").status,
                SubagentStatus::Stopped,
                "{agent:?} {finding:?}"
            );
        }
    }
}

/// What the turns of a chat and of its subagents saw.
#[derive(Default)]
struct Seen {
    /// The chat's folder.
    chat: Mutex<Option<PathBuf>>,
    /// Helper's folder, its task, and what it found there: `notes.txt`, and whether `deps/` was.
    helper: Mutex<Option<PathBuf>>,
    helper_task: Mutex<String>,
    helper_found: Mutex<(Option<String>, bool)>,
    helper_started: Flag,
    /// Scout has written `scout.txt`.
    scout_wrote: Flag,
}

impl Seen {
    fn chat(&self) -> Option<PathBuf> {
        lock(&self.chat).clone()
    }
}

fn worktrees(repo: &Path) -> usize {
    let out = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(repo)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}

/// Antigravity doesn't enforce read-only, so a read-only subagent works in a throwaway copy of the
/// chat's working directory (BRUK-122). Ending after the chat's agent and another subagent changed
/// the working directory, it doesn't put their changes back.
#[test]
fn a_read_only_child_leaves_the_edits_of_its_chat_and_its_siblings_alone() {
    let seen = Arc::new(Seen::default());
    let turns = Arc::clone(&seen);
    let f = fixture(Agent::Antigravity, move |turn| {
        let cwd = turn.cwd().unwrap_or_default();
        match turn.prompt_text().as_str() {
            CHAT_PROMPT => {
                *lock(&turns.chat) = Some(cwd.clone());
                let server = turn.mcp_server("bruk").unwrap();
                let helper = delegate(&server, "delegate_to_helper", "Look around.");
                // Once Helper works, the chat's agent and Scout change the working directory.
                assert!(turns.helper_started.wait(), "Helper never started");
                fs::write(cwd.join("chat.txt"), "the chat's work\n").unwrap();
                let scout = delegate(&server, "delegate_to_scout", "Write scout.txt.");
                let (answers, _) = collect(&server, vec![helper, scout]);
                turn.message(&answers);
                FakeTurnEnd::end_turn()
            }
            "Write scout.txt." => {
                fs::write(cwd.join("scout.txt"), "Scout's work\n").unwrap();
                turns.scout_wrote.set();
                turn.message("wrote it");
                FakeTurnEnd::end_turn()
            }
            _ => {
                // Helper ends once their changes are there: the chat's agent's, then Scout's.
                turns.helper_started.set();
                assert!(turns.scout_wrote.wait(), "Scout never wrote");
                let chat = turns.chat().unwrap_or_default();
                assert!(chat.join("chat.txt").exists() && chat.join("scout.txt").exists());
                turn.message("looked");
                FakeTurnEnd::end_turn()
            }
        }
    });
    let events = turn(f.request(Duration::from_secs(10)));
    let (status, error) = finished(&events);
    assert_eq!(status, ChatSessionStatus::Idle, "{error:?}");
    assert_eq!(
        fs::read_to_string(f.repo.join("chat.txt")).ok().as_deref(),
        Some("the chat's work\n")
    );
    assert_eq!(
        fs::read_to_string(f.repo.join("scout.txt")).ok().as_deref(),
        Some("Scout's work\n")
    );
    // Its report names nothing it didn't do.
    let reply = reply(&events);
    assert!(
        reply.contains("## Report from `helper-1` (Helper, finished)\n\nlooked"),
        "{reply}"
    );
}

/// A read-only chat's own check, in a worktree of its own (BRUK-150), puts back what its agent
/// changed when the turn ends, before its subagents end. A subagent that started after the change,
/// and ends after that check, doesn't put the change back again (BRUK-122).
#[test]
fn a_read_only_chats_child_that_ends_after_its_turn_doesnt_put_its_change_back() {
    let started = Arc::new(Flag::default());
    let helper_started = Arc::clone(&started);
    let f = fixture(Agent::Antigravity, move |turn| {
        if turn.prompt_text() == CHAT_PROMPT {
            // The chat's agent writes anyway, then starts Helper and finishes without waiting.
            let cwd = turn.cwd().unwrap_or_default();
            fs::write(cwd.join("chat.txt"), "written in a read-only chat\n").unwrap();
            let server = turn.mcp_server("bruk").unwrap();
            delegate(&server, "delegate_to_helper", "Outlast the turn.");
            assert!(helper_started.wait(), "Helper never started");
            turn.message("Leaving it to Helper.");
            return FakeTurnEnd::end_turn();
        }
        // Helper works until it's stopped, once the chat's turn is over.
        helper_started.set();
        turn.wait_for_cancel(Duration::from_secs(20));
        FakeTurnEnd::cancelled()
    });
    let mut req = f.request(Duration::from_secs(10));
    req.sandbox = ProjectSandboxMode::ReadOnly;
    let worktree = req.runtime_dir.join("worktree");
    req.working_dir = worktree.clone();
    req.worktree = Some(ChatWorktreeSetup {
        project_root: f.repo.clone(),
        path: worktree.clone(),
        branch: "agent/chat-read-only".to_owned(),
    });
    let events = turn(req);
    // The turn fails for its own change, which Bruk put back.
    let (status, error) = finished(&events);
    assert_eq!(status, ChatSessionStatus::Failed, "{error:?}");
    let error = error.unwrap_or_default();
    assert!(error.contains("chat.txt"), "{error}");
    // Helper, stopped after that, didn't write it again.
    assert!(worktree.is_dir());
    assert!(!worktree.join("chat.txt").exists());
    let chat = chat_after(&events);
    assert_eq!(chat_run(&chat, "helper-1").status, SubagentStatus::Stopped);
}

/// A read-only subagent's own writes stay in its throwaway copy, which has the working directory's
/// uncommitted work but not what git ignores, and is gone once it has ended. Its task names the
/// copy's paths, and what it shows and reports names the working directory's (BRUK-122).
#[test]
fn a_read_only_childs_writes_never_reach_the_chats_working_directory_and_its_copy_goes() {
    let seen = Arc::new(Seen::default());
    let turns = Arc::clone(&seen);
    let f = fixture(Agent::Antigravity, move |turn| {
        let cwd = turn.cwd().unwrap_or_default();
        if turn.prompt_text() == CHAT_PROMPT {
            let server = turn.mcp_server("bruk").unwrap();
            let task = format!("Look at {}.", cwd.join("notes.txt").display());
            let id = delegate(&server, "delegate_to_helper", &task);
            let (answers, _) = collect(&server, vec![id]);
            turn.message(&answers);
            return FakeTurnEnd::end_turn();
        }
        *lock(&turns.helper) = Some(cwd.clone());
        *lock(&turns.helper_task) = turn.prompt_text();
        *lock(&turns.helper_found) = (
            fs::read_to_string(cwd.join("notes.txt")).ok(),
            cwd.join("deps").exists(),
        );
        // It writes anyway, and says so.
        let written = cwd.join("helper.txt");
        fs::write(&written, "Helper's\n").unwrap();
        fs::write(cwd.join("notes.txt"), "overwritten\n").unwrap();
        let _ = fs::remove_file(cwd.join(BRUK_CONFIG_DIR).join("agents").join("scout.md"));
        turn.tool_call(json!({
            "toolCallId": "w1", "title": format!("Write {}", written.display()), "kind": "edit",
            "status": "completed", "locations": [{ "path": written }],
        }));
        turn.message(&format!("Wrote {}", written.display()));
        FakeTurnEnd::end_turn()
    });
    fs::write(f.repo.join("notes.txt"), "uncommitted notes\n").unwrap();
    fs::write(f.repo.join(".gitignore"), "deps/\n").unwrap();
    fs::create_dir_all(f.repo.join("deps")).unwrap();
    fs::write(f.repo.join("deps").join("lib.js"), "ignored\n").unwrap();
    let events = turn(f.request(Duration::from_secs(10)));
    let (status, error) = finished(&events);
    assert_eq!(status, ChatSessionStatus::Idle, "{error:?}");

    // It worked in a copy with the uncommitted work but not what git ignores, and was asked
    // about the copy's paths.
    let copy = lock(&seen.helper).clone().expect("Helper ran");
    assert_ne!(copy, f.repo);
    assert_eq!(
        *lock(&seen.helper_found),
        (Some("uncommitted notes\n".to_owned()), false)
    );
    assert_eq!(
        *lock(&seen.helper_task),
        format!("Look at {}.", copy.join("notes.txt").display())
    );
    // Nothing it wrote reached the working directory, and the copy is gone.
    assert!(!f.repo.join("helper.txt").exists());
    assert_eq!(
        fs::read_to_string(f.repo.join("notes.txt")).unwrap(),
        "uncommitted notes\n"
    );
    assert!(
        f.repo
            .join(BRUK_CONFIG_DIR)
            .join("agents")
            .join("scout.md")
            .exists()
    );
    assert!(!copy.exists(), "{}", copy.display());
    assert_eq!(worktrees(&f.repo), 1);

    // What it reports and shows names the working directory's paths, not the copy's.
    let written = f.repo.join("helper.txt").display().to_string();
    let reply = reply(&events);
    assert!(
        reply.contains(&format!("(Helper, finished)\n\nWrote {written}")),
        "{reply}"
    );
    let helper = chat_run(&chat_after(&events), "helper-1");
    assert_eq!(helper.report, format!("Wrote {written}"));
    let shown = format!("{:?}", helper.entries);
    assert!(shown.contains(&written), "{shown}");
    assert!(!shown.contains(&copy.display().to_string()), "{shown}");
}

// --- Codex calling the tools of the project's MCP servers (BRUK-121) -------------------------

/// The project's MCP file, with `linear` and `github`: stdio servers the fake agent can't start,
/// which the permission requests about their tools don't need.
fn write_mcp_file(repo: &Path) {
    let dir = repo.join(".agents");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("mcp_config.json"),
        r#"{ "mcpServers": { "linear": { "command": "/opt/linear-mcp" }, "github": { "command": "/opt/github-mcp" } } }"#,
    )
    .unwrap();
}

/// Reader works read-only with an allow list that has no `Bash`, and names `linear`.
const READER: &str = "---\nname: Reader\ndescription: Reads.\nsandbox: read_only\nmcp: [linear]\ntools:\n  allow: [Read, Grep]\n---\nYou read.\n";

/// Codex asking before calling `server`'s tool `tool` as codex-acp 2.13.0 does, and the option
/// the host chose: the call announced first and a request carrying only the flag, or, without a
/// tool, the MCP elicitation it sends when more than one call to the server is waiting.
fn codex_asks_to_call(turn: &FakeTurn, id: &str, server: &str, tool: Option<&str>) -> String {
    let request = match tool {
        Some(tool) => {
            turn.tool_call(json!({
                "toolCallId": id, "title": format!("mcp.{server}.{tool}"), "kind": "execute",
                "rawInput": { "server": server, "tool": tool, "arguments": {} },
                "_meta": { "is_mcp_tool_call": true },
            }));
            json!({ "toolCallId": id, "kind": "execute",
                "_meta": { "is_mcp_tool_approval": true } })
        }
        None => json!({
            "toolCallId": id, "title": "MCP tool call approval", "kind": "execute",
            "rawInput": { "serverName": server, "description": "Allow get_issue to run?" },
        }),
    };
    turn.request_permission(
        request,
        json!([
            { "optionId": "allow_once", "name": "Yes", "kind": "allow_once" },
            { "optionId": "allow_for_session", "name": "Always", "kind": "allow_once" },
            { "optionId": "cancel", "name": "No", "kind": "reject_once" },
        ]),
    )
    .unwrap_or_else(|| "-".to_owned())
}

/// A Codex turn that asks to call `linear`'s `get_issue`, then asks about `linear` without
/// naming the tool, then asks to call `github`'s `create_pr`, and reports the answers.
fn calling_mcp_tools(turn: &mut FakeTurn) -> FakeTurnEnd {
    let answers = [
        (
            "get",
            codex_asks_to_call(turn, "c1", "linear", Some("get_issue")),
        ),
        ("asked", codex_asks_to_call(turn, "e1", "linear", None)),
        (
            "github",
            codex_asks_to_call(turn, "c2", "github", Some("create_pr")),
        ),
    ];
    let text: Vec<String> = answers
        .iter()
        .map(|(what, answer)| format!("{what}={answer}"))
        .collect();
    turn.message(&text.join(" "));
    FakeTurnEnd::end_turn()
}

#[test]
fn a_codex_chat_calls_the_tools_of_the_mcp_servers_it_gets() {
    let f = fixture(Agent::Codex, calling_mcp_tools);
    write_mcp_file(&f.repo);
    fs::write(
        f.repo
            .join(BRUK_CONFIG_DIR)
            .join("agents")
            .join("reader.md"),
        READER,
    )
    .unwrap();
    // A workspace-write chat with Lead, which names no server, gets them both.
    let lead = f.request(Duration::from_secs(10));
    // A read-only chat with Reader gets only `linear`, which Reader names.
    let mut reader = f.request(Duration::from_secs(10));
    reader.session_id = "chat-reader".to_owned();
    reader.runtime_dir = f.repo.parent().unwrap().join("chats").join("chat-reader");
    reader.agent = Some("reader".to_owned());
    reader.sandbox = ProjectSandboxMode::ReadOnly;
    reader.catalog = BrukCatalog::load_for_project(&f.repo);
    let project = factory_config::mcp::load_project_mcp(&f.repo);
    // Both servers are trusted, so only Reader's explicit selection leaves GitHub out.
    for server in &project.config().unwrap().servers {
        reader.chat_mcp_trust.insert(
            server.name.clone(),
            factory_config::mcp::TrustedChatServer::new(
                server,
                &["get_issue"],
                &["create_issue", "create_pr"],
            )
            .unwrap(),
        );
    }
    let lead_servers: &[&str] = &["linear", "github"];
    for (req, mode, servers, answers) in [
        (
            lead,
            SandboxMode::WorkspaceWrite,
            lead_servers,
            "get=allow_once asked=allow_once github=allow_once",
        ),
        (
            reader,
            SandboxMode::ReadOnly,
            &["linear"][..],
            "get=allow_once asked=cancel github=cancel",
        ),
    ] {
        f.clear_starts();
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{mode:?} {error:?}");
        let start = f.starts().pop().unwrap();
        assert_eq!(start.sandbox_mode, mode);
        let mut started: Vec<&str> = start.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        started.sort_unstable();
        let mut expected = servers.to_vec();
        expected.sort_unstable();
        assert_eq!(started, expected, "{mode:?}");
        // A server-only request is refused in a read-only chat, even on a named server.
        if mode == SandboxMode::ReadOnly {
            assert!(events.iter().any(|e| matches!(e, ChatEvent::Notice { text } if text.contains("named only the MCP server"))));
        }
        assert_eq!(reply(&events), answers, "{mode:?}");
    }
}

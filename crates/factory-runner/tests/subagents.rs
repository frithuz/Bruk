//! Subagents in workflow steps end to end (BRUK-111): the runner runs a step whose agent declares
//! subagents through the module host, with the fake ACP agent made to take Bruk's own MCP server
//! and to turn its own subagents off as Claude, Codex and Antigravity do (through the same
//! `factory_acp` parts their modules use). The step's agent starts children with the start tools and
//! collects their reports with the wait tool, through the real relay.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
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
use factory_modules::PromptSubagent;
use factory_modules::{
    FakeClock, McpRelay, ModuleHost, ModuleHostConfig, ModuleHostSlot, PermissionAnswer,
};
use factory_runner::{
    AgentModules, GateDecision, RunAccess, RunControlHandle, RunnerEvent, SubagentSettings,
    WorkflowRunRequest, apply_runner_event_to_view_data, spawn_workflow_run,
};
use factory_types::{ProjectSandboxMode, SubagentStatus, SubagentWait};
use factory_workflows::{
    definitions::{BRUK_CONFIG_DIR, BrukCatalog, DefinitionOrigin, WorkflowDef},
    workflow_run::{
        RunExecutionState, RunStepDetail, RunStepStatus, StepSubagentRun, StepTranscriptEntry,
        WorkflowRunViewData,
    },
};
use serde_json::{Map, Value, json};

fn lead_workflow(provider: &AgentProviderId, agent: &str, mcp: &[&str]) -> WorkflowDef {
    let machine = serde_json::json!({"id":"lead","meta":{"bruk":{"name":"Lead"}},"initial":"lead","states":{
        "lead":{"meta":{"bruk":{"name":"Lead the work"}},"invoke":{"id":"lead","src":"bruk.agent","input":{"agent":agent,"provider":provider,"mcp":mcp,"prompt":STEP_PROMPT},"onDone":{"target":"done"}}},
        "done":{"type":"final"}
    }});
    WorkflowDef::parse_yaml(
        "lead",
        &machine.to_string(),
        DefinitionOrigin::BuiltIn,
        "lead.yaml",
    )
    .unwrap()
}

const RELAY: &str = env!("CARGO_BIN_EXE_runner-mcp-relay");

const AGENTS: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];

/// Claude on a machine where its command sandbox works.
const CLAUDE: ClaudeSandbox = ClaudeSandbox::new(true);

/// The step's prompt, which tells its turns from its children's.
const STEP_PROMPT: &str = "Lead the work.";

/// What the step's own turn uses, and what each child's does.
const STEP_TOKENS: u64 = 1050;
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
    /// Every session asked for, the step's and its children's.
    starts: Mutex<Vec<SessionStartRequest>>,
    accounts: Mutex<Vec<String>>,
}

impl AgentProvider for Provider {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(
            AgentProviderId::from_static(self.agent.id()),
            self.agent.name(),
            "Fk",
        )
        .with_account_method(factory_module_api::agent::AccountMethod::new(
            "key",
            factory_module_api::agent::LoginOwnership::Managed,
            true,
        ))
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
        if let Some(account) = _ctx.account() {
            lock(&self.accounts).push(account.id().into());
        }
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

/// The step's agent, Lead, declares two subagents: Helper, read-only with tool lists of its own
/// and a model, and Scout, which asks for full access.
const AGENT_FILES: [(&str, &str); 3] = [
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
        accounts: Mutex::default(),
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
    /// A run of one step whose agent is Lead, in the repository itself, with waits that last
    /// `wait` at most.
    fn request(&self, wait: Duration) -> WorkflowRunRequest {
        let provider = AgentProviderId::from_static(self.agent.id());
        WorkflowRunRequest {
            run_id: "run-subagents".to_owned(),
            run_number: 1,
            project_id: 7,
            project_name: "repo".to_owned(),
            project_root: self.repo.clone(),
            default_branch: "main".to_owned(),
            workflow: lead_workflow(&provider, "lead", &[]),
            catalog: BrukCatalog::load_for_project(&self.repo),
            inputs: BTreeMap::new(),
            pull_request: None,
            checkout_retry: Default::default(),
            work_key: None,
            issue_key: None,
            issue_source: None,
            secret_resolver: None,
            default_provider: provider.clone(),
            default_sandbox: ProjectSandboxMode::WorkspaceWrite,
            model_override: None,
            use_isolated_worktrees: false,
            branch_prefix: "agent/".to_owned(),
            project_env: BTreeMap::new(),
            command_path: factory_types::CommandPath::Bruk,
            ssh_auth_sock: None,
            runtime_root: self.repo.parent().unwrap().join("rt"),
            agent_modules: AgentModules::new(
                ModuleHostSlot::running(Arc::clone(&self.host)),
                [provider],
            ),
            sandbox_network: SandboxNetworkPolicy::default(),
            access: RunAccess::new(),
            resume: None,
            subagents: SubagentSettings {
                wait_limit: wait,
                ..SubagentSettings::default()
            },
            step_timeout: None,
            parallel_steps: 4,
            keep_failed_lane_copies: false,
        }
    }

    fn starts(&self) -> Vec<SessionStartRequest> {
        lock(&self.provider.starts).clone()
    }
}

/// Collects a run's events until it finishes, calling `on_event` with each as it arrives.
fn run_with(
    req: WorkflowRunRequest,
    mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> Vec<RunnerEvent> {
    let (control, rx) = spawn_workflow_run(req);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events = Vec::new();
    loop {
        let event = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.stop();
                panic!("the run didn't finish within 60s: {events:#?}");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        on_event(&control, &event);
        let done = matches!(event, RunnerEvent::RunFinished { .. });
        events.push(event);
        if done {
            break;
        }
    }
    events
}

fn run(req: WorkflowRunRequest) -> Vec<RunnerEvent> {
    run_with(req, |_, _| {})
}

fn run_status(events: &[RunnerEvent]) -> (RunExecutionState, Option<String>) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunFinished { status, error, .. } => Some((*status, error.clone())),
            _ => None,
        })
        .unwrap()
}

/// The step's status, reply and tokens.
fn step_finished(events: &[RunnerEvent]) -> (RunStepStatus, String, u64) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::StepFinished {
                status,
                output_preview,
                tokens_used,
                ..
            } => Some((*status, output_preview.clone(), *tokens_used)),
            _ => None,
        })
        .unwrap()
}

/// The step as the run view shows it once every event has been applied, as the app applies them.
fn shown_step(events: &[RunnerEvent]) -> RunStepDetail {
    let mut view = WorkflowRunViewData::empty("repo", "Lead");
    for event in events {
        apply_runner_event_to_view_data(&mut view, event);
    }
    view.steps[0].clone()
}

/// The run of child `id` in the step's transcript.
fn subagent_run(step: &RunStepDetail, id: &str) -> StepSubagentRun {
    step.subagents()
        .find(|run| run.child_id == id)
        .unwrap_or_else(|| panic!("no run of {id}: {:#?}", step.transcript))
        .clone()
}

/// The notices in a subagent's run.
fn run_notices(run: &StepSubagentRun) -> Vec<String> {
    run.entries
        .iter()
        .filter_map(|entry| match entry {
            StepTranscriptEntry::Notice { message, .. } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// The waits in the step's transcript.
fn waits(step: &RunStepDetail) -> Vec<SubagentWait> {
    step.transcript
        .iter()
        .filter_map(|entry| match entry {
            StepTranscriptEntry::SubagentWait { wait, .. } => Some(wait.clone()),
            _ => None,
        })
        .collect()
}

/// The step's whole reply: its last agent turn in the transcript.
fn reply(events: &[RunnerEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::AgentTurn { body, .. },
                ..
            } => Some(body.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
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
    ids.dedup();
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

/// How the step's agent, `agent`, names its call of Bruk's tool `tool`.
fn shown_title(agent: Agent, tool: &str) -> String {
    match agent {
        Agent::Claude => format!("bruk: {tool}"),
        Agent::Codex => format!("mcp.bruk.{tool}"),
        Agent::Antigravity => format!("bruk_{tool}"),
    }
}

/// Calls Bruk's tool `tool` as the step's agent does, showing the call (`id`) as its agent names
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

fn step_usage() -> Value {
    json!({ "inputTokens": 1000, "outputTokens": 50, "totalTokens": STEP_TOKENS })
}

fn child_usage() -> Value {
    json!({ "inputTokens": 100, "outputTokens": 10, "totalTokens": CHILD_TOKENS })
}

#[test]
fn a_step_hands_work_to_its_subagents_and_gets_their_reports() {
    for agent in AGENTS {
        let announced = Arc::new(Flag::default());
        let heard = Arc::clone(&announced);
        let f = fixture(agent, move |turn| {
            if turn.prompt_text() != STEP_PROMPT {
                let reply = format!("done: {}", turn.prompt_text());
                turn.message(&reply);
                return FakeTurnEnd::end_turn().with_usage(child_usage());
            }
            let server = turn.mcp_server("bruk").expect("the step has Bruk's server");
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
            // process (the relay), so it's made once the step has heard the announcement, which
            // shows what it said before it.
            assert!(heard.wait(), "the step never heard the call");
            let ids = vec![
                delegate(&server, "delegate_to_helper", "Count the files."),
                delegate(&server, "delegate_to_scout", "Look around."),
            ];
            let (answers, _) = collect(&server, ids);
            turn.message(&format!("tools={} {answers}", tools.join(",")));
            FakeTurnEnd::end_turn().with_usage(step_usage())
        });
        use factory_workflows::{
            StepAgent,
            run_accounts::{RunAccount, RunAccounts},
        };
        let mut req = f.request(Duration::from_secs(10));
        let provider = req.default_provider.clone();
        let account = format!("{}:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", provider.as_str());
        req.access = RunAccess::bound(RunAccounts {
            automatic: false,
            default_provider: provider.clone(),
            model_override: None,
            agent_defaults: Default::default(),
            agents: vec![StepAgent {
                provider: provider.clone(),
                model: None,
            }],
            original: [(
                provider,
                RunAccount {
                    id: account.clone(),
                    name: "Work".into(),
                },
            )]
            .into(),
            changes: vec![],
            dispatches: vec![],
        });
        let events = run_with(req, |_, event| {
            if matches!(
                event,
                RunnerEvent::TranscriptAppended {
                    entry: StepTranscriptEntry::AgentTurn { body, .. },
                    ..
                } if body == "Handing it out."
            ) {
                announced.set();
            }
        });
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
        assert_eq!(
            *lock(&f.provider.accounts),
            vec![account; 3],
            "lead and both children"
        );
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
        // Each child's run shows where its start call was, after what the step's agent said
        // before it, with what it did and its report from Bruk's own record.
        let step = shown_step(&events);
        let helper = subagent_run(&step, "helper-1");
        assert_eq!(helper.name, "Helper", "{agent:?}");
        assert_eq!(helper.task, "Count the files.", "{agent:?}");
        assert_eq!(helper.status, SubagentStatus::Finished, "{agent:?}");
        assert_eq!(helper.report, "done: Count the files.", "{agent:?}");
        assert_eq!(helper.tokens, CHILD_TOKENS, "{agent:?}");
        assert!(helper.duration_ms.is_some(), "{agent:?}");
        assert!(
            helper.entries.iter().any(|entry| matches!(
                entry,
                StepTranscriptEntry::AgentTurn { body, .. } if body == "done: Count the files."
            )),
            "{agent:?} {:#?}",
            helper.entries
        );
        let scout = subagent_run(&step, "scout-1");
        assert_eq!(scout.report, "done: Look around.", "{agent:?}");
        let first_run = step
            .transcript
            .iter()
            .position(|entry| matches!(entry, StepTranscriptEntry::Subagent { .. }))
            .unwrap();
        assert!(
            matches!(
                &step.transcript[first_run - 1],
                StepTranscriptEntry::AgentTurn { body, .. } if body == "Handing it out."
            ),
            "{agent:?} {:#?}",
            step.transcript
        );
        // The agent's own showing of its call of Bruk's tool is left out.
        assert!(
            !step.transcript.iter().any(|entry| matches!(
                entry,
                StepTranscriptEntry::ToolCall { target, .. } if target.contains("delegate_to")
            )),
            "{agent:?} {:#?}",
            step.transcript
        );
        // Each wait says what it returned and what was still to come.
        let waits = waits(&step);
        let reported: Vec<String> = waits
            .iter()
            .flat_map(|wait| wait.reported.iter().map(|child| child.child_id.clone()))
            .collect();
        assert_eq!(reported.len(), 2, "{agent:?} {waits:#?}");
        assert!(reported.contains(&"helper-1".to_owned()), "{agent:?}");
        assert!(reported.contains(&"scout-1".to_owned()), "{agent:?}");
        // What the children used counts toward the step, and is kept per subagent.
        let (_, _, tokens) = step_finished(&events);
        assert_eq!(tokens, STEP_TOKENS + 2 * CHILD_TOKENS, "{agent:?}");
        let per_child: Vec<(String, u64)> = events
            .iter()
            .filter_map(|event| match event {
                RunnerEvent::SubagentFinished {
                    child_id,
                    tokens_used,
                    ..
                } => Some((child_id.clone(), *tokens_used)),
                _ => None,
            })
            .collect();
        assert_eq!(per_child.len(), 2, "{agent:?}");
        assert!(per_child.iter().all(|(_, tokens)| *tokens == CHILD_TOKENS));
        let total = events.iter().find_map(|event| match event {
            RunnerEvent::RunFinished { total_tokens, .. } => Some(*total_tokens),
            _ => None,
        });
        assert_eq!(total, Some(STEP_TOKENS + 2 * CHILD_TOKENS), "{agent:?}");

        // Each child's session is built from its subagent's definition, on the step's agent in
        // its working directory, never in a wider mode than the step's, and without Bruk's tools.
        let starts = f.starts();
        assert_eq!(starts.len(), 3, "{agent:?}");
        let step = &starts[0];
        assert!(step.bruk_mcp_server.is_some(), "{agent:?}");
        assert_eq!(step.sandbox_mode, SandboxMode::WorkspaceWrite);
        let child = |instructions: &str| {
            starts
                .iter()
                .find(|start| {
                    start
                        .system_instructions
                        .as_deref()
                        .is_some_and(|text| text.contains(instructions))
                })
                .unwrap_or_else(|| panic!("{agent:?}: no child with {instructions}"))
        };
        let helper = child("You help.");
        assert_eq!(helper.sandbox_mode, SandboxMode::ReadOnly, "{agent:?}");
        assert_eq!(
            helper.tool_policy,
            ToolPolicy::new(["Read", "Grep"], ["Bash"]),
            "{agent:?}"
        );
        assert_eq!(helper.model.as_deref(), Some("fast-model"), "{agent:?}");
        assert_eq!(helper.bruk_mcp_server, None, "{agent:?}");
        // Antigravity doesn't enforce read-only, so its read-only child works in a throwaway copy
        // of the step's working directory, gone once it ended (BRUK-122).
        if agent == Agent::Antigravity {
            assert_ne!(helper.working_dir, step.working_dir);
            assert!(
                !helper.working_dir.exists(),
                "{}",
                helper.working_dir.display()
            );
        } else {
            assert_eq!(helper.working_dir, step.working_dir, "{agent:?}");
        }
        let scout = child("You scout.");
        assert_eq!(scout.sandbox_mode, SandboxMode::WorkspaceWrite, "{agent:?}");
        assert_eq!(scout.model, None, "{agent:?}");
        assert_eq!(scout.bruk_mcp_server, None, "{agent:?}");
        assert_eq!(scout.working_dir, step.working_dir, "{agent:?}");
    }
}

#[test]
fn a_child_that_outlasts_the_wait_limit_comes_back_through_repeated_waits() {
    for agent in AGENTS {
        // Helper finishes once two waits have run out without it.
        let waited = Arc::new(Flag::default());
        let in_turn = Arc::clone(&waited);
        let f = fixture(agent, move |turn| {
            if turn.prompt_text() != STEP_PROMPT {
                assert!(in_turn.wait(), "the step never waited twice");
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
        let events = run(f.request(Duration::from_millis(20)));
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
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

/// Holds a step's three running children until as many run at once as its limit lets them, or
/// as are left, so a test sees the most that run together without timing them; the second of
/// them also until the step's first wait has returned, so that with one at once, that wait sees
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
    /// The step has started all three.
    delegated: bool,
    /// The step's first wait has returned.
    waited: bool,
}

impl Waves {
    /// Starts over, for a run that lets `limit` children run at once.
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
fn children_beyond_the_limit_queue_and_the_workflow_project_and_app_settings_apply_in_that_order() {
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
        // (workflow, project, app): the most specific one that is set wins.
        for (workflow, project, app, expected) in [
            (Some(1), Some(2), 3, 1),
            (None, Some(2), 3, 2),
            (None, None, 3, 3),
        ] {
            waves.reset(expected);
            let mut req = f.request(Duration::from_secs(10));
            req.workflow.max_concurrent_subagents = workflow;
            req.subagents.project_limit = project;
            req.subagents.app_limit = app;
            let events = run(req);
            let (status, error) = run_status(&events);
            assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
            assert_eq!(waves.most(), expected, "{agent:?} {workflow:?} {project:?}");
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
                        RunnerEvent::TranscriptAppended {
                            entry: StepTranscriptEntry::Subagent {record:Some(_), run },
                            ..
                        } if run.status == SubagentStatus::Queued
                    )
                })
                .count();
            assert_eq!(queued, 3 - expected as usize, "{agent:?} {expected}");
            let step = shown_step(&events);
            assert!(
                step.subagents()
                    .all(|run| run.status == SubagentStatus::Finished),
                "{agent:?} {:#?}",
                step.transcript
            );
            if expected == 1 {
                // A wait listed a queued one as still to come: with one at once, the third still
                // waits when the first has finished.
                assert!(
                    waits(&step).iter().any(|wait| wait
                        .still_running
                        .iter()
                        .any(|child| child.status == SubagentStatus::Queued)),
                    "{agent:?} {expected}"
                );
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
fn a_childs_tool_lists_and_mode_apply_and_its_questions_reach_the_inbox_naming_it_and_its_parent() {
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
                // Scout works in the step's workspace-write mode, so the project's policy asks
                // people about a command outside the sandbox.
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
        let events = run_with(req, |_, event| {
            if let RunnerEvent::PermissionRequested {
                step_title, prompt, ..
            } = event
            {
                asked.push((step_title.clone(), prompt.agent.clone(), prompt.question()));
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
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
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
                "Lead the work".to_owned(),
                format!("{parent}'s subagent Scout (scout-1)"),
                format!(
                    "Allow {parent}'s subagent Scout (scout-1) to run a command outside its sandbox?"
                ),
            )],
            "{agent:?}"
        );
        // The refusals and the question show in the subagents' runs.
        let step = shown_step(&events);
        let helper = run_notices(&subagent_run(&step, "helper-1"));
        assert!(
            helper.iter().any(|n| n.starts_with("Bruk refused")),
            "{agent:?} {helper:#?}"
        );
        let scout = run_notices(&subagent_run(&step, "scout-1"));
        assert!(
            scout.iter().any(|n| n.starts_with(&format!(
                "Allow {parent}'s subagent Scout (scout-1) to run a command outside its sandbox? It waits in the Inbox"
            ))),
            "{agent:?} {scout:#?}"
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

/// A step whose agent starts Helper and waits for it, and a Helper that works until it's
/// cancelled: the sessions' ids, whether Helper had Bruk's server, and when its turn started.
#[derive(Default)]
struct Held {
    step_session: Mutex<String>,
    child_session: Mutex<String>,
    child_had_bruk: AtomicBool,
    child_started: Arc<Flag>,
}

fn held_fixture(agent: Agent) -> (Fixture, Arc<Held>) {
    let held = Arc::new(Held::default());
    let seen = Arc::clone(&held);
    let f = fixture(agent, move |turn| {
        if turn.prompt_text() != STEP_PROMPT {
            *lock(&seen.child_session) = turn.session_id().to_owned();
            seen.child_had_bruk
                .store(turn.mcp_server("bruk").is_some(), Ordering::SeqCst);
            seen.child_started.set();
            turn.wait_for_cancel(Duration::from_secs(20));
            return FakeTurnEnd::cancelled().with_usage(child_usage());
        }
        *lock(&seen.step_session) = turn.session_id().to_owned();
        let server = turn.mcp_server("bruk").unwrap();
        let id = delegate(&server, "delegate_to_helper", "Hold on.");
        let answer = text_of(&server.call("wait_for_subagents", json!({ "ids": [id] })));
        turn.message(&answer);
        turn.wait_for_cancel(Duration::from_secs(20));
        FakeTurnEnd::cancelled()
    });
    (f, held)
}

/// Where `session` comes among the agent's `method` messages (`session/cancel`, `session/close`).
fn position(f: &Fixture, method: &str, session: &str) -> Option<usize> {
    f.fake
        .received(method)
        .iter()
        .position(|params| params["sessionId"] == session)
}

#[test]
fn stop_ends_the_child_before_its_parent_and_children_have_no_bruk_tools() {
    for agent in AGENTS {
        let (f, held) = held_fixture(agent);
        let events = run_with(f.request(Duration::from_secs(10)), |control, event| {
            if matches!(event, RunnerEvent::RunStarted { .. }) {
                let control = control.clone();
                when_set(&held.child_started, move || control.stop());
            }
        });
        let (status, _) = run_status(&events);
        assert_eq!(status, RunExecutionState::Stopped, "{agent:?}");
        let (step, _, tokens) = step_finished(&events);
        assert_eq!(step, RunStepStatus::Stopped, "{agent:?}");
        // Its stopped turn's usage still counts.
        assert_eq!(tokens, CHILD_TOKENS, "{agent:?}");
        assert!(
            !held.child_had_bruk.load(Ordering::SeqCst),
            "{agent:?}: one level only"
        );
        // The child has ended, its session closed, before the step's own turn is stopped.
        let child_session = lock(&held.child_session).clone();
        let step_session = lock(&held.step_session).clone();
        assert!(
            position(&f, "session/cancel", &child_session).is_some(),
            "{agent:?}"
        );
        let child_closed =
            first(&f, "session/close", &child_session).expect("the child's session was closed");
        let step_cancelled =
            first(&f, "session/cancel", &step_session).expect("the step's turn was stopped");
        assert!(
            child_closed < step_cancelled,
            "{agent:?}: child closed at {child_closed}, step cancelled at {step_cancelled}"
        );
        let helper = subagent_run(&shown_step(&events), "helper-1");
        assert_eq!(helper.status, SubagentStatus::Stopped, "{agent:?}");
        assert_eq!(
            helper.report, "Helper was stopped before it finished.",
            "{agent:?}"
        );
        assert_eq!(helper.tokens, CHILD_TOKENS, "{agent:?}");
    }
}

#[test]
fn quitting_ends_children_before_their_parent() {
    for agent in AGENTS {
        let (f, held) = held_fixture(agent);
        let events = thread::scope(|scope| {
            scope.spawn(|| {
                assert!(held.child_started.wait(), "{agent:?}: child never started");
                // As Bruk quits: every turn asked to stop, then every session closed.
                f.host.cancel_all_sessions();
                f.host.shutdown();
            });
            run(f.request(Duration::from_secs(10)))
        });
        run_status(&events);
        // Each close waits for the agent's answer, so their order is the host's.
        let child = position(&f, "session/close", &lock(&held.child_session))
            .expect("the child's session was closed");
        let parent = position(&f, "session/close", &lock(&held.step_session))
            .expect("the step's session was closed");
        assert!(
            child < parent,
            "{agent:?}: child at {child}, parent at {parent}"
        );
    }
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
fn the_agents_own_subagents_are_off_in_every_session() {
    for agent in AGENTS {
        let f = fixture(agent, |turn| {
            if turn.prompt_text() != STEP_PROMPT {
                turn.message("done");
                return FakeTurnEnd::end_turn();
            }
            let server = turn.mcp_server("bruk").unwrap();
            let id = delegate(&server, "delegate_to_helper", "Help.");
            let (answers, _) = collect(&server, vec![id]);
            turn.message(&answers);
            FakeTurnEnd::end_turn()
        });
        let events = run(f.request(Duration::from_secs(10)));
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
        let opened = f.fake.received("session/new");
        assert_eq!(
            opened.len(),
            2,
            "{agent:?}: the step's session and its child's"
        );
        match agent {
            Agent::Claude => {
                for new in &opened {
                    let denied =
                        new["_meta"]["claudeCode"]["options"]["settings"]["permissions"]["deny"]
                            .as_array()
                            .unwrap();
                    for tool in [
                        "Agent",
                        "Task",
                        "Workflow",
                        "ListAgents",
                        "SendMessage",
                        "ScheduleWakeup",
                    ] {
                        assert!(denied.contains(&json!(tool)), "{tool} {new}");
                    }
                }
            }
            Agent::Codex => {
                let configs: Vec<Value> = f
                    .fake
                    .spawned()
                    .iter()
                    .filter_map(|spec| spec.env.get("CODEX_CONFIG"))
                    .map(|config| serde_json::from_str(config).unwrap())
                    .collect();
                assert_eq!(configs.len(), 2);
                for config in &configs {
                    assert_eq!(config["agents"], json!({ "enabled": false }), "{config}");
                    assert_eq!(config["features"]["multi_agent_v2"], false, "{config}");
                }
            }
            Agent::Antigravity => {
                for new in &opened {
                    assert_eq!(
                        new["_meta"]["antigravity"]["disabledTools"],
                        json!(["invoke_subagent", "run_workflow"]),
                        "{new}"
                    );
                }
            }
        }
    }
}

// ---- Start Without It (BRUK-129) ------------------------------------------------------------

/// Gatherer names `stalled`, a server of the project's, and declares Fetcher, which names it too.
const GATHERERS: [(&str, &str); 2] = [
    (
        "gatherer",
        "---\nname: Gatherer\ndescription: Gathers.\nmcp: [stalled]\nsubagents: [fetcher]\n---\nYou gather.\n",
    ),
    (
        "fetcher",
        "---\nname: Fetcher\ndescription: Fetches.\nmcp: [stalled]\n---\nYou fetch.\n",
    ),
];

#[test]
fn a_steps_subagents_start_without_the_servers_the_step_started_without() {
    for agent in AGENTS {
        let step_turns = Arc::new(AtomicU32::new(0));
        let f = fixture(agent, {
            let step_turns = Arc::clone(&step_turns);
            move |turn| {
                if turn.prompt_text() != STEP_PROMPT {
                    turn.message("fetched");
                    return FakeTurnEnd::end_turn();
                }
                if step_turns.fetch_add(1, Ordering::SeqCst) == 0 {
                    // The server the step names failed to start, as Claude says on the first turn.
                    turn.notice("warning", "MCP server \"stalled\" failed to start");
                    turn.wait_for_cancel(Duration::from_secs(10));
                    return FakeTurnEnd::cancelled();
                }
                let server = turn.mcp_server("bruk").unwrap();
                let id = delegate(&server, "delegate_to_fetcher", "Fetch.");
                let (answers, _) = collect(&server, vec![id]);
                turn.message(&answers);
                FakeTurnEnd::end_turn()
            }
        });
        let dir = f.repo.join(".agents");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("mcp_config.json"),
            r#"{ "mcpServers": { "stalled": { "command": "stalled-mcp" } } }"#,
        )
        .unwrap();
        for (id, text) in GATHERERS {
            fs::write(
                f.repo
                    .join(BRUK_CONFIG_DIR)
                    .join("agents")
                    .join(format!("{id}.md")),
                text,
            )
            .unwrap();
        }
        let mut req = f.request(Duration::from_secs(10));
        req.workflow = lead_workflow(&req.default_provider, "gatherer", &[]);
        let events = run_with(req, |control, event| {
            if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
                assert!(control.resolve_gate(
                    gate_id,
                    GateDecision::StartWithout {
                        servers: vec!["stalled".to_owned()]
                    }
                ));
            }
        });

        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
        let servers = |start: &SessionStartRequest| -> Vec<String> {
            start.mcp_servers.iter().map(|s| s.name.clone()).collect()
        };
        let starts = f.starts();
        let [first, again, child] = starts.as_slice() else {
            panic!("{agent:?}: {} sessions", starts.len());
        };
        assert_eq!(servers(first), ["stalled"], "{agent:?}");
        assert!(servers(again).is_empty(), "{agent:?}");
        // The child names the server too, but would only try it again.
        assert!(
            child.bruk_mcp_server.is_none(),
            "{agent:?}: the child's session"
        );
        assert!(servers(child).is_empty(), "{agent:?}");
        let run = subagent_run(&shown_step(&events), "fetcher-1");
        assert_eq!(run.status, SubagentStatus::Finished, "{agent:?}");
    }
}

// ---- Steps that go quiet (BRUK-116) ----------------------------------------------------------

/// A step whose agent sends nothing for the step timeout has its turn cancelled through the
/// agent's adapter and holds the run as timed out, the same way for every agent, with what the
/// turn used counted. Usage reports don't count as sending something (BRUK-152).
#[test]
fn a_quiet_step_times_out_the_same_way_for_every_agent() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        let f = fixture_on(agent, Some(clock.clone()), |turn| {
            turn.message("Thinking it over.");
            turn.tool_call(json!({
                "toolCallId": "read-1", "title": "Read README.md", "kind": "read",
                "status": "completed",
            }));
            // Then only usage reports, which aren't work (BRUK-152).
            let deadline = Instant::now() + Duration::from_secs(20);
            while !turn.wait_for_cancel(Duration::from_millis(100)) && Instant::now() < deadline {
                turn.context(1_000, 200_000);
            }
            FakeTurnEnd::cancelled().with_usage(step_usage())
        });
        let mut req = f.request(Duration::from_secs(10));
        req.step_timeout = Some(Duration::from_millis(500));
        let events = run_with(req, |_, event| {
            // Its tool call is its last work, and shows only once the host has counted it: the
            // step timeout passes from there, on the host's clock. Not its reply, which shows as
            // the agent's adapter closes it, just before the tool call is counted.
            if matches!(
                event,
                RunnerEvent::TranscriptAppended {
                    entry: StepTranscriptEntry::ToolCall { target, .. },
                    ..
                } if target == "Read README.md"
            ) {
                clock.advance(Duration::from_millis(500));
            }
        });
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::TimedOut, "{agent:?} {error:?}");
        let (step_status, preview, tokens) = step_finished(&events);
        assert_eq!(step_status, RunStepStatus::TimedOut, "{agent:?}");
        assert_eq!(
            preview,
            format!("{} sent nothing for 500 ms", agent.name()),
            "{agent:?}"
        );
        assert_eq!(tokens, STEP_TOKENS, "{agent:?}");
        assert_eq!(f.fake.received("session/cancel").len(), 1, "{agent:?}");
        let step = shown_step(&events);
        assert_eq!(step.status, RunStepStatus::TimedOut, "{agent:?}");
    }
}

/// A step that waits on its subagent doesn't time out while the subagent works, however long that
/// takes, the same way for every agent: what the subagent does counts as the step's, though the
/// step's agent's calls of the wait tool don't (BRUK-123), nor what it writes and reports between
/// them (BRUK-152).
#[test]
fn a_step_waiting_on_a_working_subagent_doesnt_time_out() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        // Each step of the subagent's work, once the step has shown it.
        let (shown, step_shown) = mpsc::channel();
        let step_shown = Mutex::new(step_shown);
        // The step's agent has waited twice for it.
        let waited = Arc::new(Flag::default());
        let in_turn = Arc::clone(&waited);
        let f = fixture_on(agent, Some(clock.clone()), move |turn| {
            if turn.prompt_text() != STEP_PROMPT {
                // Busy for twice the step timeout on the host's clock, which moves on once the
                // step has shown each step of its work.
                for n in 1..=5 {
                    turn.tool_call(json!({
                        "toolCallId": format!("dig-{n}"), "title": "Dig deeper", "kind": "search",
                        "status": "completed",
                    }));
                    let next = lock(&step_shown).recv_timeout(Duration::from_secs(20));
                    assert!(next.is_ok(), "the step never showed dig-{n}");
                }
                assert!(in_turn.wait(), "the step's agent never waited twice");
                turn.message("Found it.");
                return FakeTurnEnd::end_turn().with_usage(child_usage());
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
            let answers = collect_talking(turn, agent, &server, vec![id]);
            turn.message(&answers);
            FakeTurnEnd::end_turn().with_usage(step_usage())
        });
        // Waits end every 20 ms, so the step's agent calls the wait tool again and again.
        let mut req = f.request(Duration::from_millis(20));
        req.step_timeout = Some(Duration::from_millis(500));
        let mut waits_seen = 0;
        let events = run_with(req, |_, event| match event {
            RunnerEvent::SubagentTranscriptAppended {
                entry: StepTranscriptEntry::ToolCall { .. },
                ..
            } => {
                clock.advance(Duration::from_millis(200));
                shown.send(()).unwrap();
            }
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::SubagentWait { .. },
                ..
            } => {
                waits_seen += 1;
                if waits_seen == 2 {
                    waited.set();
                }
            }
            _ => {}
        });
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent:?} {error:?}");
        assert!(f.fake.received("session/cancel").is_empty(), "{agent:?}");
        let reply = reply(&events);
        assert!(
            reply.contains("(Helper, finished)\n\nFound it."),
            "{agent:?} {reply}"
        );
        assert!(waits(&shown_step(&events)).len() > 1, "{agent:?}");
    }
}

/// What a run of a step whose agent waits on a quiet subagent does with its events: once the step
/// has shown two waits, it moves the host's clock on by `quiet`, the step timeout, as if nothing
/// had come all that time but more waits.
fn quiet_after_two_waits(
    clock: &FakeClock,
    quiet: Duration,
) -> impl FnMut(&RunControlHandle, &RunnerEvent) {
    let clock = clock.clone();
    let mut waits = 0;
    move |_, event| {
        if let RunnerEvent::TranscriptAppended {
            entry: StepTranscriptEntry::SubagentWait { .. },
            ..
        } = event
        {
            waits += 1;
            if waits == 2 {
                clock.advance(quiet);
            }
        }
    }
}

/// A step whose agent does nothing but wait for a subagent that has gone quiet times out once the
/// step timeout passes, however often it calls the wait tool, the same way for every agent: its
/// calls of Bruk's tools aren't work (BRUK-123). The step, and the run's hold, name the subagent
/// that went quiet, and it is stopped with the step.
#[test]
fn a_step_waiting_on_a_quiet_subagent_times_out_however_often_it_waits() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        let child_started = Flag::default();
        let f = fixture_on(agent, Some(clock.clone()), move |turn| {
            if turn.prompt_text() != STEP_PROMPT {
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
                return FakeTurnEnd::cancelled().with_usage(step_usage());
            }
            turn.message("Waited it out.");
            FakeTurnEnd::end_turn().with_usage(step_usage())
        });
        // Waits end every 20 ms, so the step's agent calls the wait tool again and again.
        let mut req = f.request(Duration::from_millis(20));
        req.step_timeout = Some(Duration::from_millis(600));
        let events = run_with(
            req,
            quiet_after_two_waits(&clock, Duration::from_millis(600)),
        );
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::TimedOut, "{agent:?} {error:?}");
        let cause = format!(
            "{} did nothing but wait for its subagent Helper (helper-1), which sent nothing for 600 ms",
            agent.name()
        );
        let (step_status, preview, _) = step_finished(&events);
        assert_eq!(step_status, RunStepStatus::TimedOut, "{agent:?}");
        assert_eq!(preview, cause, "{agent:?}");
        let held = events
            .iter()
            .find_map(|event| match event {
                RunnerEvent::RunHeld { report } => Some(report.clone()),
                _ => None,
            })
            .expect("the run is held");
        assert_eq!(held.quiet, Some(Duration::from_millis(600)), "{agent:?}");
        assert_eq!(held.quiet_subagents, ["Helper (helper-1)"], "{agent:?}");
        assert_eq!(held.hold.cause, cause, "{agent:?}");
        let summary = events
            .iter()
            .find_map(|event| match event {
                RunnerEvent::RunFinished { summary, .. } => Some(summary.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            summary,
            format!("Timed out at step 'Lead the work': {cause}"),
            "{agent:?}"
        );
        let step = shown_step(&events);
        assert!(waits(&step).len() > 1, "{agent:?}: it kept waiting");
        assert_eq!(
            subagent_run(&step, "helper-1").status,
            SubagentStatus::Stopped,
            "{agent:?}"
        );
    }
}

/// A step whose agent talks between waits for a subagent that has gone quiet, writing a line and
/// reporting usage as each agent does, times out once the step timeout passes all the same, the
/// same way for every agent (BRUK-152): while its subagents run, only its own tool calls are work,
/// and usage reports never are. It names the subagent that went quiet, which is stopped with it.
#[test]
fn a_step_whose_agent_talks_between_waits_on_a_quiet_subagent_still_times_out() {
    for agent in AGENTS {
        let clock = FakeClock::new();
        let child_started = Flag::default();
        let f = fixture_on(agent, Some(clock.clone()), move |turn| {
            if turn.prompt_text() != STEP_PROMPT {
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
                return FakeTurnEnd::cancelled().with_usage(step_usage());
            }
            turn.message("Waited it out.");
            FakeTurnEnd::end_turn().with_usage(step_usage())
        });
        // Waits end every 20 ms, so the step's agent talks and waits again and again.
        let mut req = f.request(Duration::from_millis(20));
        req.step_timeout = Some(Duration::from_millis(600));
        let events = run_with(
            req,
            quiet_after_two_waits(&clock, Duration::from_millis(600)),
        );
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::TimedOut, "{agent:?} {error:?}");
        let (step_status, preview, _) = step_finished(&events);
        assert_eq!(step_status, RunStepStatus::TimedOut, "{agent:?}");
        assert_eq!(
            preview,
            format!(
                "{} did nothing but wait for its subagent Helper (helper-1), which sent nothing for 600 ms",
                agent.name()
            ),
            "{agent:?}"
        );
        assert!(
            reply(&events).contains("Still waiting on it"),
            "{agent:?}: it talked between waits"
        );
        let step = shown_step(&events);
        assert!(waits(&step).len() > 1, "{agent:?}: it kept waiting");
        assert_eq!(
            subagent_run(&step, "helper-1").status,
            SubagentStatus::Stopped,
            "{agent:?}"
        );
    }
}

/// Where a subagent finds the step's agent signed out (BRUK-126).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finding {
    /// Its session won't open.
    Opening,
    /// Its turn fails.
    Turn,
}

/// What the step's turns saw while a subagent found their agent signed out.
#[derive(Default)]
struct SignOut {
    /// Scout's turn has started: it works until it's stopped.
    scout_started: Flag,
    /// What the step's agent's wait for its subagents returned.
    answer: Mutex<String>,
    /// The step's turns so far.
    step_turns: AtomicU32,
    /// The session of the step's first turn.
    step_session: Mutex<String>,
}

/// A step whose agent starts Scout, which works until it's stopped, then Helper, which finds the
/// agent signed out where `finding` says (`-32000` from `session/new` or `session/prompt`), and
/// waits for them. With `waits_for_cancel`, the step's first turn then waits to be cancelled, and
/// otherwise finishes on what its wait returned, as an agent that took it for a report would. Its
/// next turn (Retry Step) finishes at once.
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
        if turns.step_turns.fetch_add(1, Ordering::SeqCst) > 0 {
            turn.message("Done this time.");
            return FakeTurnEnd::end_turn().with_usage(step_usage());
        }
        *lock(&turns.step_session) = turn.session_id().to_owned();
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
            return FakeTurnEnd::cancelled().with_usage(step_usage());
        }
        turn.message(&format!("Going on without it. {answer}"));
        FakeTurnEnd::end_turn().with_usage(step_usage())
    });
    let _ = fake.set(f.fake.clone().requiring_auth());
    f.fake.set_signed_in(true);
    (f, seen)
}

/// A subagent whose session won't open, or whose turn fails, because the step's agent is signed
/// out holds the step as needing sign-in, the way the step's own turn would, the same way for every
/// agent (BRUK-126). The step's agent gets no report to work around, but that its turn is ending,
/// and its turn and its other subagents are stopped; one that finishes its turn anyway is held all
/// the same. The run is held at the step, saying so, and Retry Step runs the whole step again once
/// the agent is signed in.
#[test]
fn a_subagent_that_finds_its_agent_signed_out_holds_the_step_for_every_agent() {
    for agent in AGENTS {
        for finding in [Finding::Opening, Finding::Turn] {
            let waits_for_cancel = finding == Finding::Opening;
            let (f, seen) = signing_out_fixture(agent, finding, waits_for_cancel);
            let started = Instant::now();
            let events = run(f.request(Duration::from_secs(10)));
            let (status, error) = run_status(&events);
            assert_eq!(
                status,
                RunExecutionState::NeedsSignIn,
                "{agent:?} {finding:?} {error:?}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{agent:?} {finding:?}"
            );
            let name = agent.name();
            let answer = lock(&seen.answer).clone();
            assert!(
                answer.starts_with(
                    "Bruk is ending this turn: subagent Helper (helper-1) found the agent signed out"
                ),
                "{agent:?} {finding:?} {answer}"
            );
            assert!(!answer.contains("Report from"), "{agent:?} {finding:?}");
            if waits_for_cancel {
                let step_session = lock(&seen.step_session).clone();
                assert!(
                    position(&f, "session/cancel", &step_session).is_some(),
                    "{agent:?} {finding:?}: the step's turn was cancelled"
                );
            }
            // The step needs sign-in, with what it and Scout used, and says which subagent found
            // it and what the agent said.
            let (step_status, preview, tokens) = step_finished(&events);
            assert_eq!(
                step_status,
                RunStepStatus::NeedsSignIn,
                "{agent:?} {finding:?}"
            );
            assert_eq!(preview, format!("{name} isn't signed in"), "{agent:?}");
            assert_eq!(tokens, STEP_TOKENS + CHILD_TOKENS, "{agent:?} {finding:?}");
            let step = shown_step(&events);
            let notice = format!(
                "{name} isn't signed in, as its subagent Helper (helper-1) found, so this step stopped: Authentication required. Retry Step runs it again once it's signed in, and the steps before it keep their work."
            );
            assert!(
                step.transcript.iter().any(|entry| matches!(
                    entry,
                    StepTranscriptEntry::Notice { message, .. } if *message == notice
                )),
                "{agent:?} {finding:?} {:#?}",
                step.transcript
            );
            assert_eq!(
                subagent_run(&step, "helper-1").status,
                SubagentStatus::Failed,
                "{agent:?} {finding:?}"
            );
            assert_eq!(
                subagent_run(&step, "scout-1").status,
                SubagentStatus::Stopped,
                "{agent:?} {finding:?}"
            );
            // The run is held at the step as needing sign-in, so the agent is checked again.
            let held = events
                .iter()
                .find_map(|event| match event {
                    RunnerEvent::RunHeld { report } => Some(report.clone()),
                    _ => None,
                })
                .expect("the run is held");
            assert!(held.signed_out, "{agent:?} {finding:?}");
            assert!(held.hold.needs_sign_in, "{agent:?} {finding:?}");
            assert_eq!(held.hold.cause, format!("{name} isn't signed in"));
            assert_eq!(held.before.index, 0);
            let resume = held.resume.clone().expect("it can go on");
            assert_eq!(resume.next_step_index, 0);

            // Signed in again, Retry Step runs the step again.
            f.fake.set_signed_in(true);
            let mut req = f.request(Duration::from_secs(10));
            req.resume = Some(resume);
            let events = run(req);
            let (status, error) = run_status(&events);
            assert_eq!(
                status,
                RunExecutionState::Succeeded,
                "{agent:?} {finding:?} {error:?}"
            );
            assert!(
                reply(&events).contains("Done this time."),
                "{agent:?} {finding:?}"
            );
        }
    }
}

/// Lead, read-only.
const READ_ONLY_LEAD: &str = "---\nname: Lead\ndescription: Leads the work.\nsandbox: read_only\nsubagents: [helper, scout]\n---\nYou lead the work.\n";

/// What the turns of a step and of its subagents saw.
#[derive(Default)]
struct Seen {
    /// The step's folder.
    step: Mutex<Option<PathBuf>>,
    /// Helper's folder, its task, and what it found there: `notes.txt`, and whether `deps/` was.
    helper: Mutex<Option<PathBuf>>,
    helper_task: Mutex<String>,
    helper_found: Mutex<(Option<String>, bool)>,
    helper_started: Flag,
    /// Scout has written `scout.txt`.
    scout_wrote: Flag,
}

impl Seen {
    fn step(&self) -> Option<PathBuf> {
        lock(&self.step).clone()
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
/// step's working directory (BRUK-122). Ending after the step and another subagent changed the
/// working directory, it doesn't put their changes back.
#[test]
fn a_read_only_child_leaves_the_edits_of_its_step_and_its_siblings_alone() {
    let seen = Arc::new(Seen::default());
    let turns = Arc::clone(&seen);
    let f = fixture(Agent::Antigravity, move |turn| {
        let cwd = turn.cwd().unwrap_or_default();
        match turn.prompt_text().as_str() {
            STEP_PROMPT => {
                *lock(&turns.step) = Some(cwd.clone());
                let server = turn.mcp_server("bruk").unwrap();
                let helper = delegate(&server, "delegate_to_helper", "Look around.");
                // Once Helper works, the step and Scout change the working directory.
                assert!(turns.helper_started.wait(), "Helper never started");
                fs::write(cwd.join("step.txt"), "the step's work\n").unwrap();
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
                // Helper ends once their changes are there: the step's, then Scout's.
                turns.helper_started.set();
                assert!(turns.scout_wrote.wait(), "Scout never wrote");
                let step = turns.step().unwrap_or_default();
                assert!(step.join("step.txt").exists() && step.join("scout.txt").exists());
                turn.message("looked");
                FakeTurnEnd::end_turn()
            }
        }
    });
    let events = run(f.request(Duration::from_secs(10)));
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(
        fs::read_to_string(f.repo.join("step.txt")).ok().as_deref(),
        Some("the step's work\n")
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

/// A read-only step's own check, in the run's worktree (BRUK-150), puts back what the step changed
/// when its turn ends, before its subagents end. A read-only subagent that started after the
/// change, and ends after that check, doesn't put the change back again (BRUK-122).
#[test]
fn a_read_only_steps_child_that_ends_after_it_doesnt_put_its_change_back() {
    let started = Arc::new(Flag::default());
    let helper_started = Arc::clone(&started);
    let f = fixture(Agent::Antigravity, move |turn| {
        if turn.prompt_text() == STEP_PROMPT {
            // The step writes anyway, then starts Helper and finishes without waiting for it.
            let cwd = turn.cwd().unwrap_or_default();
            fs::write(cwd.join("step.txt"), "written in a read-only step\n").unwrap();
            let server = turn.mcp_server("bruk").unwrap();
            delegate(&server, "delegate_to_helper", "Outlast the step.");
            assert!(helper_started.wait(), "Helper never started");
            turn.message("Leaving it to Helper.");
            return FakeTurnEnd::end_turn();
        }
        // Helper works until it's stopped, once the step's turn is over.
        helper_started.set();
        turn.wait_for_cancel(Duration::from_secs(20));
        FakeTurnEnd::cancelled()
    });
    fs::write(
        f.repo.join(BRUK_CONFIG_DIR).join("agents").join("lead.md"),
        READ_ONLY_LEAD,
    )
    .unwrap();
    let mut req = f.request(Duration::from_secs(10));
    req.use_isolated_worktrees = true;
    let events = run(req);
    // The step fails for its own change, which Bruk put back.
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Failed, "{error:?}");
    let error = error.unwrap_or_default();
    assert!(error.contains("step.txt"), "{error}");
    // Helper, stopped after that, didn't write it again.
    let worktree = f.repo.parent().unwrap().join("rt").join("worktree");
    assert!(worktree.is_dir());
    assert!(!worktree.join("step.txt").exists());
    let step = shown_step(&events);
    assert_eq!(
        subagent_run(&step, "helper-1").status,
        SubagentStatus::Stopped
    );
}

/// A read-only subagent's own writes stay in its throwaway copy, which has the working directory's
/// uncommitted work but not what git ignores, and is gone once it has ended. Its task names the
/// copy's paths, and what it shows and reports names the working directory's (BRUK-122).
#[test]
fn a_read_only_childs_writes_never_reach_the_working_directory_and_its_copy_goes() {
    let seen = Arc::new(Seen::default());
    let turns = Arc::clone(&seen);
    let f = fixture(Agent::Antigravity, move |turn| {
        let cwd = turn.cwd().unwrap_or_default();
        if turn.prompt_text() == STEP_PROMPT {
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
    let events = run(f.request(Duration::from_secs(10)));
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");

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
    let helper = subagent_run(&shown_step(&events), "helper-1");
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
        r#"{ "mcpServers": { "linear": { "command": "linear-mcp" }, "github": { "command": "github-mcp" } } }"#,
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
fn a_codex_step_calls_the_tools_of_the_mcp_server_it_or_its_agent_names() {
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
    // Lead works in workspace-write, in a step that names `linear`.
    let mut lead = f.request(Duration::from_secs(10));
    lead.run_id = "run-lead".to_owned();
    lead.workflow = lead_workflow(&lead.default_provider, "lead", &["linear"]);
    // Reader names `linear` itself, and its step is read-only.
    let mut reader = f.request(Duration::from_secs(10));
    reader.run_id = "run-reader".to_owned();
    reader.workflow = lead_workflow(&reader.default_provider, "reader", &[]);
    for (req, mode, github) in [
        (
            lead,
            SandboxMode::WorkspaceWrite,
            "`mcp__github__create_pr` belongs to an MCP server this step didn't start",
        ),
        (
            reader,
            SandboxMode::ReadOnly,
            "the agent's tool list doesn't allow `mcp__github__create_pr`",
        ),
    ] {
        let events = run(req);
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{mode:?} {error:?}");
        let start = f.starts().pop().unwrap();
        assert_eq!(start.sandbox_mode, mode);
        let servers: Vec<&str> = start.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(servers, ["linear"], "{mode:?}");
        // The named server's tool is allowed, by name or by server, and neither is a command or a
        // sandbox escape; the other server's is refused.
        assert_eq!(
            reply(&events),
            "get=allow_once asked=allow_once github=cancel",
            "{mode:?}"
        );
        let notices: Vec<String> = shown_step(&events)
            .transcript
            .iter()
            .filter_map(|entry| match entry {
                StepTranscriptEntry::Notice { message, .. } => Some(message.clone()),
                _ => None,
            })
            .filter(|message| message.starts_with("Bruk refused"))
            .collect();
        assert_eq!(
            notices,
            [format!(
                "Bruk refused \u{201c}mcp.github.create_pr\u{201d}: {github}."
            )],
            "{mode:?}"
        );
    }
}

#[path = "subagents/telemetry.rs"]
mod telemetry;

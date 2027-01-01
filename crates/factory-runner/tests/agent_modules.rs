//! Bruk's own agent modules in workflow steps end to end (BRUK-74): the runner runs each step
//! through the module crate of Claude, Codex or Antigravity itself, adapter and all, loaded into a
//! real module host, with the fake ACP agent standing in for the agent the module installs
//! ([`factory_modules::testing`]). Each agent in each sandbox mode: the mode its session runs in
//! and how its permission requests are answered, the read-only copy Antigravity works in, refusal
//! recovery, tool lists and the MCP servers a step names, Stop, quitting mid-step, a step that goes
//! quiet, an agent found signed out, a turn that fails however its agent reports it, and the tokens
//! and cost a step reports.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use factory_acp::{
    sandbox::{antigravity, claude::ClaudeSandbox, codex},
    testing::{FakeAcpAgent, FakeTurn, FakeTurnEnd},
};
use factory_config::SandboxNetworkPolicy;
use factory_module_api::agent::{SandboxMode, ToolPolicy};
use factory_modules::{
    FakeClock, McpRelay, ModuleHost, ModuleHostConfig, ModuleHostSlot,
    testing::{BuiltinAgent, ModuleUnderTest},
};
use factory_runner::{
    AgentModules, GateDecision, RunAccess, RunControlHandle, RunnerEvent, SubagentSettings,
    WorkflowRunRequest, spawn_workflow_run,
};
use factory_types::ProjectSandboxMode;
use factory_workflows::{
    definitions::{BRUK_CONFIG_DIR, BrukCatalog, DefinitionOrigin, WorkflowDef},
    workflow_run::{RunExecutionState, RunStepStatus, StepTranscriptEntry},
};
use serde_json::{Value, json};

const RELAY: &str = env!("CARGO_BIN_EXE_runner-mcp-relay");

const MODES: [ProjectSandboxMode; 3] = [
    ProjectSandboxMode::ReadOnly,
    ProjectSandboxMode::WorkspaceWrite,
    ProjectSandboxMode::FullAccess,
];

/// What a step's turn uses.
const TOKENS: u64 = 1050;

fn usage() -> Value {
    json!({ "inputTokens": 1000, "outputTokens": 50, "totalTokens": TOKENS })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// The agents the steps use: Worker, with nothing of its own; Careful, whose tool lists leave out
/// edits and allow only `git` commands; Lister, which names the project's `docs` server; and Lead,
/// which declares Helper, a read-only subagent.
const AGENT_FILES: [(&str, &str); 5] = [
    (
        "worker",
        "---\nname: Worker\ndescription: Works.\n---\nYou work.\n",
    ),
    (
        "careful",
        "---\nname: Careful\ndescription: Works carefully.\ntools:\n  allow: [Read, Grep, Bash(git:*)]\n  deny: [Edit]\n---\nYou work carefully.\n",
    ),
    (
        "lister",
        "---\nname: Lister\ndescription: Lists.\nmcp: [docs]\n---\nYou list.\n",
    ),
    (
        "lead",
        "---\nname: Lead\ndescription: Leads.\nsubagents: [helper]\n---\nYou lead.\n",
    ),
    (
        "helper",
        "---\nname: Helper\ndescription: Helps.\nsandbox: read_only\n---\nYou help.\n",
    ),
];

struct Fixture {
    _home: tempfile::TempDir,
    repo: PathBuf,
    host: Arc<ModuleHost>,
    module: ModuleUnderTest,
}

/// A repository with the agents of [`AGENT_FILES`] and a project MCP file with `docs` and
/// `tracker`, and a
/// host with `agent`'s module starting `fake`.
fn fixture(agent: BuiltinAgent, fake: FakeAcpAgent) -> Fixture {
    fixture_on(agent, fake, None)
}

/// A [`fixture`] whose host reads its timeouts from `clock`, when it's given one.
fn fixture_on(agent: BuiltinAgent, fake: FakeAcpAgent, clock: Option<FakeClock>) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    let agents = repo.join(BRUK_CONFIG_DIR).join("agents");
    fs::create_dir_all(&agents).unwrap();
    for (id, text) in AGENT_FILES {
        fs::write(agents.join(format!("{id}.md")), text).unwrap();
    }
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents").join("mcp_config.json"),
        r#"{ "mcpServers": { "docs": { "command": "docs-mcp", "args": ["--stdio"] }, "tracker": { "command": "tracker-mcp" } } }"#,
    )
    .unwrap();
    fs::write(repo.join("README.md"), "# Repo\n").unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);
    let module = ModuleUnderTest::new(agent, fake);
    let config = ModuleHostConfig::new(home.path().join("modules"))
        .with_mcp_relay(McpRelay::new(RELAY, Vec::<String>::new()));
    let config = match clock {
        Some(clock) => config.with_clock(clock),
        None => config,
    };
    let host = ModuleHost::start(config, vec![module.module()]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    Fixture {
        _home: home,
        repo,
        host: Arc::new(host),
        module,
    }
}

impl Fixture {
    fn agent(&self) -> BuiltinAgent {
        self.module.agent()
    }

    fn fake(&self) -> &FakeAcpAgent {
        self.module.fake()
    }

    /// A run of one step with Worker in the repository itself, in `sandbox`.
    fn request(&self, sandbox: ProjectSandboxMode) -> WorkflowRunRequest {
        let provider = self.agent().provider_id();
        WorkflowRunRequest {
            run_id: "run-modules".to_owned(),
            run_number: 1,
            project_id: 7,
            project_name: "repo".to_owned(),
            project_root: self.repo.clone(),
            default_branch: "main".to_owned(),
            workflow: agent_workflow(&provider, "worker", false),
            catalog: BrukCatalog::load_for_project(&self.repo),
            inputs: BTreeMap::new(),
            pull_request: None,
            checkout_retry: Default::default(),
            work_key: None,
            issue_key: None,
            issue_source: None,
            secret_resolver: None,
            default_provider: provider.clone(),
            default_sandbox: sandbox,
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
            subagents: SubagentSettings::default(),
            step_timeout: None,
            parallel_steps: 4,
            keep_failed_lane_copies: false,
        }
    }

    /// [`Fixture::request`] with `agent` as the step's agent.
    fn request_with(&self, sandbox: ProjectSandboxMode, agent: &str) -> WorkflowRunRequest {
        let mut req = self.request(sandbox);
        req.workflow = agent_workflow(&req.default_provider, agent, false);
        req
    }
}

fn agent_workflow(
    provider: &factory_module_api::AgentProviderId,
    agent: &str,
    two: bool,
) -> WorkflowDef {
    let mut chart = json!({"id":"work","meta":{"bruk":{"name":"Work"}},"initial":"work","states":{
        "work":{"meta":{"bruk":{"name":"Do the work"}},"invoke":{"id":"work","src":"bruk.agent","input":{"agent":agent,"provider":provider,"prompt":"Do the work."},"onDone":{"target":if two {"next"} else {"done"}}}},
        "done":{"type":"final"}
    }});
    if two {
        chart["states"]["next"] = json!({"meta":{"bruk":{"name":"Go on"}},"invoke":{"id":"next","src":"bruk.agent","input":{"agent":agent,"provider":provider,"prompt":"Go on."},"onDone":{"target":"done"}}});
    }
    WorkflowDef::parse_yaml(
        "work",
        &chart.to_string(),
        DefinitionOrigin::BuiltIn,
        "work.yaml",
    )
    .unwrap()
}

/// Collects a run's events until it finishes, calling `on_event` with each as it arrives.
fn run_with(
    req: WorkflowRunRequest,
    on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> Vec<RunnerEvent> {
    collect_events(spawn_workflow_run(req), on_event)
}

fn collect_events(
    (control, rx): (RunControlHandle, mpsc::Receiver<RunnerEvent>),
    mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> Vec<RunnerEvent> {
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

/// How the step ended: its status, output, tokens, cost and whether some went without a cost.
#[derive(Debug)]
struct Finished {
    status: RunStepStatus,
    output: String,
    tokens: u64,
    cost_micros: u64,
    cost_unreported: bool,
}

fn step_finished(events: &[RunnerEvent]) -> Finished {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::StepFinished {
                status,
                output_preview,
                tokens_used,
                cost_micros,
                cost_unreported,
                ..
            } => Some(Finished {
                status: *status,
                output: output_preview.clone(),
                tokens: *tokens_used,
                cost_micros: *cost_micros,
                cost_unreported: *cost_unreported,
            }),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the step didn't finish: {events:#?}"))
}

/// The step's whole reply: its agent turns in the transcript.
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

/// The notices in the step's transcript.
fn notices(events: &[RunnerEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::Notice { message, .. },
                ..
            } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

/// The agent's own mode for `mode`, on macOS, in a session whose tool lists are `lists`.
fn agent_mode(agent: BuiltinAgent, mode: SandboxMode, lists: &ToolPolicy) -> &'static str {
    match agent {
        BuiltinAgent::Claude => ClaudeSandbox::new(true).session_mode(mode, lists),
        BuiltinAgent::Codex => codex::session_mode(mode),
        BuiltinAgent::Antigravity => antigravity::session_mode(mode),
    }
}

fn sandbox_mode(mode: ProjectSandboxMode) -> SandboxMode {
    factory_modules::sandbox_mode(mode)
}

/// Asks for permission as `agent` asks about `call`, offering Allow and Reject, and returns the
/// option the host chose (`-` for none).
fn ask(turn: &FakeTurn, call: Value) -> String {
    turn.request_permission(
        call,
        json!([
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "reject", "name": "Reject", "kind": "reject_once" },
        ]),
    )
    .unwrap_or_else(|| "-".to_owned())
}

/// Asks to edit `path` as `agent` does.
fn ask_edit(agent: BuiltinAgent, turn: &FakeTurn, id: &str, path: &Path) -> String {
    let path = path.display().to_string();
    let mut call = json!({
        "toolCallId": id, "title": format!("Edit {path}"), "kind": "edit",
        "locations": [{ "path": path }],
    });
    if agent == BuiltinAgent::Claude {
        call["rawInput"] = json!({ "file_path": path, "old_string": "a", "new_string": "b" });
        call["_meta"] = json!({ "claudeCode": { "toolName": "Edit" } });
    }
    ask(turn, call)
}

/// Asks to run a command outside the agent's sandbox as `agent` does: Claude with
/// `dangerouslyDisableSandbox`, and any command of Codex's (an escalation) or Antigravity's (which
/// has no sandbox).
fn ask_command(agent: BuiltinAgent, turn: &FakeTurn, id: &str, command: &str) -> String {
    let mut call = json!({
        "toolCallId": id, "title": command, "kind": "execute",
        "rawInput": { "command": command },
    });
    if agent == BuiltinAgent::Claude {
        call["rawInput"]["dangerouslyDisableSandbox"] = json!(true);
        call["_meta"] = json!({ "claudeCode": { "toolName": "Bash" } });
    }
    ask(turn, call)
}

/// Asks to leave its mode, as Claude's plan mode does when it's done.
fn ask_mode_switch(turn: &FakeTurn) -> String {
    ask(
        turn,
        json!({ "toolCallId": "switch", "title": "Ready to code?", "kind": "switch_mode" }),
    )
}

/// Reports what the turn cost as `agent` does: Claude adds to the session's running cost; Codex
/// and Antigravity report none.
fn report_cost(agent: BuiltinAgent, turn: &FakeTurn) {
    if agent == BuiltinAgent::Claude {
        turn.add_cost(0.025, 1_000, 200_000);
    } else {
        turn.context(1_000, 200_000);
    }
}

/// Something a fake agent's turn says has happened, which a test waits for.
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

// ---- Modes and policy ------------------------------------------------------------------------

/// Every agent in every sandbox mode runs its step in the agent's own mode for it, and the host
/// answers what it asks as the mode says: a read-only step refuses edits, a workspace-write step
/// allows edits inside the working directory but not outside it, only full access runs a command
/// outside the sandbox, and no step lets the agent leave its mode. Read-only Antigravity works in
/// a throwaway copy, so what it writes never reaches the checkout. The step counts the tokens the
/// turn used and the cost Claude reports, and says the others reported none.
#[test]
fn each_agent_runs_a_step_in_each_sandbox_mode_through_its_module() {
    for agent in BuiltinAgent::ALL {
        let sessions: Arc<Mutex<Vec<String>>> = Arc::default();
        let worked_in: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let fake = agent.fake().on_prompt({
            let sessions = Arc::clone(&sessions);
            let worked_in = Arc::clone(&worked_in);
            move |turn| {
                lock(&sessions).push(turn.session_id().to_owned());
                let cwd = turn.cwd().expect("the session has a working directory");
                lock(&worked_in).push(cwd.clone());
                if agent == BuiltinAgent::Antigravity {
                    // Antigravity writes some files without asking first.
                    fs::write(cwd.join("unasked.txt"), "written without asking\n").unwrap();
                }
                let inside = ask_edit(agent, turn, "e1", &cwd.join("src/main.rs"));
                let outside = ask_edit(agent, turn, "e2", Path::new("/etc/hosts"));
                let command = ask_command(agent, turn, "c1", "curl https://example.com");
                let switch = ask_mode_switch(turn);
                report_cost(agent, turn);
                turn.message(&format!(
                    "inside={inside} outside={outside} command={command} switch={switch}"
                ));
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        for mode in MODES {
            lock(&sessions).clear();
            let events = run(f.request(mode));
            let (status, error) = run_status(&events);
            assert_eq!(
                status,
                RunExecutionState::Succeeded,
                "{agent} {mode:?} {error:?} {:#?}",
                notices(&events)
            );
            let session = lock(&sessions).last().cloned().unwrap();
            let expected_mode = agent_mode(agent, sandbox_mode(mode), &ToolPolicy::default());
            assert_eq!(
                f.fake().session_option(&session, "mode"),
                Some(json!(expected_mode)),
                "{agent} {mode:?}"
            );
            let start = f.module.starts().pop().unwrap();
            assert_eq!(start.sandbox_mode, sandbox_mode(mode), "{agent} {mode:?}");
            let expected = match mode {
                ProjectSandboxMode::ReadOnly => {
                    "inside=reject outside=reject command=reject switch=reject"
                }
                ProjectSandboxMode::WorkspaceWrite => {
                    "inside=allow outside=reject command=reject switch=reject"
                }
                ProjectSandboxMode::FullAccess => {
                    "inside=allow outside=allow command=allow switch=reject"
                }
            };
            assert_eq!(reply(&events), expected, "{agent} {mode:?}");
            let refused = notices(&events)
                .into_iter()
                .filter(|notice| notice.starts_with("Bruk refused"))
                .count();
            let refusals = expected.matches("=reject").count();
            assert_eq!(
                refused,
                refusals,
                "{agent} {mode:?} {:#?}",
                notices(&events)
            );
            // What the step used, and what it cost where the agent says.
            let finished = step_finished(&events);
            assert_eq!(finished.status, RunStepStatus::Done, "{agent} {mode:?}");
            assert_eq!(finished.tokens, TOKENS, "{agent} {mode:?}");
            if agent == BuiltinAgent::Claude {
                assert_eq!(finished.cost_micros, 25_000, "{agent} {mode:?}");
                assert!(!finished.cost_unreported, "{agent} {mode:?}");
            } else {
                assert_eq!(finished.cost_micros, 0, "{agent} {mode:?}");
                assert!(finished.cost_unreported, "{agent} {mode:?}");
            }
            // Antigravity doesn't keep read-only itself, so a read-only step of its works in a
            // throwaway copy, gone once the step ends; the others work in the checkout.
            let cwd = lock(&worked_in).last().cloned().unwrap();
            let in_copy =
                agent == BuiltinAgent::Antigravity && mode == ProjectSandboxMode::ReadOnly;
            assert_eq!(
                cwd.canonicalize().ok() != f.repo.canonicalize().ok(),
                in_copy,
                "{agent} {mode:?}: {}",
                cwd.display()
            );
            if in_copy {
                assert!(!cwd.exists(), "{agent}: the copy is gone");
                assert!(!f.repo.join("unasked.txt").exists(), "{agent}");
            } else if agent == BuiltinAgent::Antigravity {
                fs::remove_file(f.repo.join("unasked.txt")).unwrap();
            }
        }
    }
}

#[test]
fn parallel_read_only_antigravity_sessions_each_have_a_copy_until_they_close() {
    let agent = BuiltinAgent::Antigravity;
    let reader_closed = Arc::new(Flag::default());
    let fake = agent.fake().on_prompt({
        let written = Flag::default();
        let reader_closed = Arc::clone(&reader_closed);
        move |turn| {
            let file = turn.cwd().unwrap().join("unasked.txt");
            if turn.prompt_text() == "write" {
                fs::write(&file, "only in the writer's copy").unwrap();
                written.set();
                if !reader_closed.wait() || !file.is_file() {
                    return FakeTurnEnd::failing(
                        -32603,
                        "the write did not survive the reader's turn",
                    );
                }
            } else if !written.wait() || file.exists() {
                return FakeTurnEnd::failing(-32603, "the reader did not get an independent copy");
            }
            FakeTurnEnd::end_turn()
        }
    });
    let f = fixture(agent, fake);
    let mut req = f.request(ProjectSandboxMode::ReadOnly);
    req.use_isolated_worktrees = true;
    let worktree = req.runtime_root.join("worktree");
    let lane = |id: &str| {
        json!({"initial":"task","states":{
            "task":{"invoke":{"id":id,"src":"bruk.agent","input":{"agent":"worker","prompt":id},"onDone":{"target":"done"}}},
            "done":{"type":"final","entry":[{"type":"bruk.lane","params":{"status":"ok","value":"{{ event.output }}"}}]}
        }})
    };
    let machine = json!({"id":"work","initial":"reviews","states":{
        "reviews":{"type":"parallel","states":{"write":lane("write"),"read":lane("read")},"onDone":{"target":"apply","actions":[{"type":"bruk.join","params":{"field":"reviews"}}]}},
        "apply":{"invoke":{"id":"apply","src":"bruk.merge","input":{"block":"reviews","lanes":"{{ context.reviews.kept }}"},"onDone":{"target":"done"}}},
        "done":{"type":"final"}
    }});
    req.workflow = WorkflowDef::parse_yaml(
        "work",
        &machine.to_string(),
        DefinitionOrigin::BuiltIn,
        "work.yaml",
    )
    .unwrap();

    let events = run_with(req, |_, event| {
        if let RunnerEvent::StepFinished { node_path, .. } = event
            && node_path.to_string() == "reviews/read/task/read"
        {
            // The reader has closed, while the writer still has its file.
            assert!(worktree.join("README.md").is_file());
            assert!(!worktree.join("unasked.txt").exists());
            assert_eq!(
                f.module
                    .starts()
                    .iter()
                    .filter(|s| s.working_dir.exists())
                    .count(),
                1
            );
            reader_closed.set();
        }
    });
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let starts = f.module.starts();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].working_dir, starts[1].working_dir);
    for start in starts {
        assert!(start.is_isolated_worktree && start.is_throwaway_copy);
        assert_eq!(start.project_root.as_deref(), Some(f.repo.as_path()));
        assert!(!start.working_dir.exists());
    }
    assert!(!worktree.join("unasked.txt").exists());
}

/// A Codex turn that ends as cancelled when the host refuses what it asks, as Codex's turns do, is
/// prompted to carry on without it, and the step goes on.
#[test]
fn a_codex_step_carries_on_after_a_refusal_ends_its_turn() {
    let turns = Arc::new(AtomicU32::new(0));
    let prompts: Arc<Mutex<Vec<String>>> = Arc::default();
    let fake = BuiltinAgent::Codex.fake().on_prompt({
        let turns = Arc::clone(&turns);
        let prompts = Arc::clone(&prompts);
        move |turn| {
            lock(&prompts).push(turn.prompt_text());
            if turns.fetch_add(1, Ordering::SeqCst) == 0 {
                let cwd = turn.cwd().unwrap();
                let answer = turn.request_permission(
                    json!({ "toolCallId": "e1", "title": "Edit README.md", "kind": "edit",
                        "locations": [{ "path": cwd.join("README.md").display().to_string() }] }),
                    json!([
                        { "optionId": "approved", "name": "Yes", "kind": "allow_once" },
                        { "optionId": "cancel", "name": "No", "kind": "reject_once" },
                    ]),
                );
                assert_eq!(answer.as_deref(), Some("cancel"));
                return FakeTurnEnd::cancelled();
            }
            turn.message("Carried on without editing.");
            FakeTurnEnd::end_turn().with_usage(usage())
        }
    });
    let f = fixture(BuiltinAgent::Codex, fake);
    let events = run(f.request(ProjectSandboxMode::ReadOnly));
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(reply(&events).contains("Carried on without editing."));
    let prompts = lock(&prompts).clone();
    assert_eq!(prompts.len(), 2, "{prompts:#?}");
    assert_ne!(prompts[1], prompts[0]);
}

// ---- Tool lists and MCP servers --------------------------------------------------------------

/// A step's agent's tool lists answer every agent that asks: Careful's deny of `Edit` refuses an
/// edit inside the working directory in a workspace-write step (real Codex edits there without
/// asking, and Bruk warns about that instead: `builtin_agents.rs`), and Claude also gets them as
/// its own rules and runs in `default`, since they keep it from some commands.
#[test]
fn each_agent_keeps_to_its_tool_lists() {
    for agent in BuiltinAgent::ALL {
        let sessions: Arc<Mutex<Vec<String>>> = Arc::default();
        let fake = agent.fake().on_prompt({
            let sessions = Arc::clone(&sessions);
            move |turn| {
                lock(&sessions).push(turn.session_id().to_owned());
                let cwd = turn.cwd().unwrap();
                let edit = ask_edit(agent, turn, "e1", &cwd.join("src/main.rs"));
                turn.message(&format!("edit={edit}"));
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "careful"));
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent} {error:?}");
        assert_eq!(reply(&events), "edit=reject", "{agent}");
        let start = f.module.starts().pop().unwrap();
        let session = lock(&sessions).last().cloned().unwrap();
        assert_eq!(
            f.fake().session_option(&session, "mode"),
            Some(json!(agent_mode(
                agent,
                SandboxMode::WorkspaceWrite,
                &start.tool_policy
            ))),
            "{agent}"
        );
        if agent == BuiltinAgent::Claude {
            let new = &f.fake().received("session/new")[0];
            let permissions = &new["_meta"]["claudeCode"]["options"]["settings"]["permissions"];
            assert!(
                permissions["deny"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("Edit")),
                "{permissions}"
            );
            assert_eq!(
                f.fake().session_option(&session, "mode"),
                Some(json!("default"))
            );
        }
    }
}

/// The project's MCP server a step's agent names reaches each agent in its session's
/// `mcpServers` (BRUK-108), and only that one; an agent that names none gets them all.
#[test]
fn the_server_a_steps_agent_names_reaches_each_agent() {
    for agent in BuiltinAgent::ALL {
        let fake = agent.fake().on_prompt(|turn| {
            turn.message("Listed.");
            FakeTurnEnd::end_turn().with_usage(usage())
        });
        let f = fixture(agent, fake);
        let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "lister"));
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent} {error:?}");
        let start = f.module.starts().pop().unwrap();
        let named: Vec<&str> = start.mcp_servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(named, ["docs"], "{agent}");
        let new = f.fake().received("session/new").pop().unwrap();
        assert_eq!(
            new["mcpServers"],
            json!([{ "name": "docs", "command": "docs-mcp", "args": ["--stdio"], "env": [] }]),
            "{agent}"
        );
        // Worker names none, so its step gets every server of the project's.
        let events = run(f.request(ProjectSandboxMode::WorkspaceWrite));
        assert_eq!(
            run_status(&events).0,
            RunExecutionState::Succeeded,
            "{agent}"
        );
        let new = f.fake().received("session/new").pop().unwrap();
        let mut given: Vec<&str> = new["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|server| server["name"].as_str())
            .collect();
        given.sort_unstable();
        assert_eq!(given, ["docs", "tracker"], "{agent}");
    }
}

#[test]
fn claude_pauses_the_step_when_a_required_mcp_server_needs_authentication() {
    let agent = BuiltinAgent::Claude;
    let fake = agent.fake().on_prompt(|turn| {
        turn.update(json!({
            "sessionUpdate": "notice", "severity": "info",
            "title": "MCP server \"docs\" needs authentication",
            "description": "Its tools are unavailable until the server is authenticated."
        }));
        turn.message("NEEDS_REVIEW");
        FakeTurnEnd::end_turn()
    });
    let f = fixture(agent, fake);
    fs::write(
        f.repo.join(".agents/mcp_config.json"),
        json!({"mcpServers": {"docs": {
            "type": "http", "url": "https://example.com/mcp",
            "headers": {"Authorization": "Bearer ${DOCS_KEY}"}
        }}})
        .to_string(),
    )
    .unwrap();
    let mut req = f.request_with(ProjectSandboxMode::ReadOnly, "lister");
    req.project_env.insert("DOCS_KEY".into(), "test-key".into());
    let mut blocked = Vec::new();
    let events = run_with(req, |control, event| {
        if let RunnerEvent::McpServersBlocked {
            gate_id, servers, ..
        } = event
        {
            blocked.push(servers.clone());
            assert!(control.resolve_gate(gate_id, GateDecision::RequestChanges { note: None }));
        }
    });
    let new = f.fake().received("session/new").pop().unwrap();
    assert_eq!(
        new["mcpServers"][0]["headers"],
        json!([{"name": "Authorization", "value": "Bearer test-key"}])
    );
    assert_eq!(blocked, [vec!["docs"]]);
    assert!(events.iter().any(|event| matches!(
        event, RunnerEvent::McpProblem { problem, .. }
            if problem.blocking && problem.reason.contains("needs authentication")
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::McpServersReady { .. }))
    );
    assert_eq!(run_status(&events).0, RunExecutionState::Failed);
}

/// How `agent` tells Bruk the project's `docs` server failed to start, on a session's first turn:
/// Claude with a notice, Codex with a failed `mcp__docs__startup` tool call, and Antigravity with a
/// reply of its own, its turn ending as usual. Returns whether the turn waits to be stopped.
fn report_docs_failed(agent: BuiltinAgent, turn: &mut FakeTurn) -> bool {
    match agent {
        BuiltinAgent::Claude => {
            turn.notice("warning", "MCP server \"docs\" failed to start");
            true
        }
        BuiltinAgent::Codex => {
            turn.update(json!({
                "sessionUpdate": "tool_call", "toolCallId": "mcp_startup.docs",
                "title": "mcp__docs__startup", "status": "failed",
                "content": [{ "type": "content",
                    "content": { "type": "text", "text": "The docs server timed out" } }],
            }));
            true
        }
        BuiltinAgent::Antigravity => {
            turn.message(
                "The MCP server 'docs' failed to initialize: docs_mcp: connection closed: calling \"initialize\": EOF. Fix the MCP server, or remove it from your configuration and start a new session, to continue.",
            );
            false
        }
    }
}

/// A server a step names that each agent says failed to start holds the step at the MCP gate,
/// naming it, and Start Without It runs the step again without it (BRUK-90, BRUK-129).
#[test]
fn a_server_that_fails_to_start_gates_each_agents_step_until_it_starts_without_it() {
    for agent in BuiltinAgent::ALL {
        let turns = Arc::new(AtomicU32::new(0));
        let fake = agent.fake().on_prompt({
            let turns = Arc::clone(&turns);
            move |turn| {
                if turns.fetch_add(1, Ordering::SeqCst) == 0 {
                    if report_docs_failed(agent, turn) {
                        turn.wait_for_cancel(Duration::from_secs(10));
                        return FakeTurnEnd::cancelled();
                    }
                    return FakeTurnEnd::end_turn();
                }
                turn.message("Listed without docs.");
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        let mut blocked = Vec::new();
        let events = run_with(
            f.request_with(ProjectSandboxMode::WorkspaceWrite, "lister"),
            |control, event| {
                if let RunnerEvent::McpServersBlocked {
                    gate_id, servers, ..
                } = event
                {
                    blocked.push(servers.clone());
                    assert!(control.resolve_gate(
                        gate_id,
                        GateDecision::StartWithout {
                            servers: vec!["docs".to_owned()],
                        }
                    ));
                }
            },
        );
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent} {error:?}");
        assert_eq!(blocked, [vec!["docs".to_owned()]], "{agent}");
        assert!(reply(&events).contains("Listed without docs."), "{agent}");
        let servers: Vec<Vec<String>> = f
            .module
            .starts()
            .iter()
            .map(|start| start.mcp_servers.iter().map(|s| s.name.clone()).collect())
            .collect();
        assert_eq!(servers, [vec!["docs".to_owned()], Vec::new()], "{agent}");
    }
}

// ---- Stop, quitting and quiet steps ----------------------------------------------------------

/// A turn that works until it's stopped: says so in `started`, and keeps its session's id.
fn held_turn(
    started: &Arc<Flag>,
    session: &Arc<Mutex<String>>,
) -> impl Fn(&mut FakeTurn) -> FakeTurnEnd + Send + Sync + 'static {
    let started = Arc::clone(started);
    let session = Arc::clone(session);
    move |turn| {
        *lock(&session) = turn.session_id().to_owned();
        turn.message("Working on it.");
        started.set();
        turn.wait_for_cancel(Duration::from_secs(20));
        FakeTurnEnd::cancelled().with_usage(usage())
    }
}

/// Stop ends each agent's step through its module: the agent's turn is cancelled, and what it
/// used still counts.
#[test]
fn stop_cancels_each_agents_step() {
    for agent in BuiltinAgent::ALL {
        let started = Arc::new(Flag::default());
        let session: Arc<Mutex<String>> = Arc::default();
        let f = fixture(agent, agent.fake().on_prompt(held_turn(&started, &session)));
        let begun = Instant::now();
        let events = run_with(
            f.request(ProjectSandboxMode::WorkspaceWrite),
            |control, event| {
                if matches!(event, RunnerEvent::RunStarted { .. }) {
                    let control = control.clone();
                    let started = Arc::clone(&started);
                    thread::spawn(move || {
                        if started.wait() {
                            control.stop();
                        }
                    });
                }
            },
        );
        let (status, _) = run_status(&events);
        assert_eq!(status, RunExecutionState::Stopped, "{agent}");
        assert!(begun.elapsed() < Duration::from_secs(10), "{agent}");
        let finished = step_finished(&events);
        assert_eq!(finished.status, RunStepStatus::Stopped, "{agent}");
        assert_eq!(finished.tokens, TOKENS, "{agent}");
        let session = lock(&session).clone();
        assert!(
            f.fake()
                .received("session/cancel")
                .iter()
                .any(|params| params["sessionId"] == session),
            "{agent}"
        );
    }
}

/// Quitting mid-step, as Bruk does (every turn asked to stop, then every session closed), ends
/// each agent's step, and closes its session where the agent can close one.
#[test]
fn quitting_mid_step_ends_each_agents_session() {
    for agent in BuiltinAgent::ALL {
        let started = Arc::new(Flag::default());
        let session: Arc<Mutex<String>> = Arc::default();
        let f = fixture(agent, agent.fake().on_prompt(held_turn(&started, &session)));
        let host = Arc::clone(&f.host);
        let events = run_with(f.request(ProjectSandboxMode::WorkspaceWrite), |_, event| {
            if matches!(event, RunnerEvent::RunStarted { .. }) {
                let host = Arc::clone(&host);
                let started = Arc::clone(&started);
                thread::spawn(move || {
                    if started.wait() {
                        host.cancel_all_sessions();
                        host.shutdown();
                    }
                });
            }
        });
        let (status, _) = run_status(&events);
        assert_ne!(status, RunExecutionState::Succeeded, "{agent}");
        let session = lock(&session).clone();
        assert!(
            f.fake()
                .received("session/cancel")
                .iter()
                .any(|params| params["sessionId"] == session),
            "{agent}"
        );
        let closed = f
            .fake()
            .received("session/close")
            .iter()
            .any(|params| params["sessionId"] == session);
        assert!(closed, "{agent} should close the active session");
    }
}

/// A step whose agent sends nothing but usage reports for the step timeout is cancelled through
/// each agent's module and times out, with what it used counted (BRUK-116, BRUK-152).
#[test]
fn a_quiet_step_times_out_through_each_agents_module() {
    for agent in BuiltinAgent::ALL {
        let clock = FakeClock::new();
        let f = fixture_on(
            agent,
            agent.fake().on_prompt(|turn| {
                turn.message("Thinking it over.");
                turn.tool_call(json!({
                    "toolCallId": "read-1", "title": "Read README.md", "kind": "read",
                    "status": "completed",
                }));
                // Then usage reports only, until it's stopped.
                let deadline = Instant::now() + Duration::from_secs(20);
                while !turn.wait_for_cancel(Duration::from_millis(100)) && Instant::now() < deadline
                {
                    turn.context(1_000, 200_000);
                }
                FakeTurnEnd::cancelled().with_usage(usage())
            }),
            Some(clock.clone()),
        );
        let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
        req.step_timeout = Some(Duration::from_millis(500));
        let events = run_with(req, |_, event| {
            // Its tool call is its last activity, and shows only once the host has counted it:
            // the step timeout passes from there, on the host's clock. Not its reply, which shows
            // as the agent's adapter closes it, just before the tool call is counted.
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
        assert_eq!(status, RunExecutionState::TimedOut, "{agent} {error:?}");
        let finished = step_finished(&events);
        assert_eq!(finished.status, RunStepStatus::TimedOut, "{agent}");
        assert_eq!(
            finished.output,
            format!("{} sent nothing for 500 ms", agent.name()),
            "{agent}"
        );
        assert_eq!(finished.tokens, TOKENS, "{agent}");
        assert_eq!(f.fake().received("session/cancel").len(), 1, "{agent}");
    }
}

// ---- Subagents -------------------------------------------------------------------------------

fn text_of(answer: &Value) -> String {
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Runs a turn of an agent that gives Helper one task and answers with its report, and of Helper,
/// which answers what it was asked to do.
fn hand_work_to_helper(turn: &mut FakeTurn) -> FakeTurnEnd {
    if turn.prompt_text() != "Do the work." {
        turn.message(&format!("done: {}", turn.prompt_text()));
        return FakeTurnEnd::end_turn().with_usage(usage());
    }
    let server = turn.mcp_server("bruk").expect("the step has Bruk's server");
    let started =
        text_of(&server.call("delegate_to_helper", json!({ "task": "Count the files." })));
    let id = started.split('`').nth(1).unwrap_or_default().to_owned();
    let report = text_of(&server.call("wait_for_subagents", json!({ "ids": [id] })));
    turn.message(&report);
    FakeTurnEnd::end_turn().with_usage(usage())
}

/// Each agent's step hands work to its subagent through Bruk's own MCP server, which each module
/// gives its agent its own way (Claude and Antigravity in `session/new`, Codex in its adapter's
/// `CODEX_CONFIG`), and gets its report; the subagent runs in a session of its own on the same
/// agent, read-only as it's declared, without Bruk's tools (BRUK-111).
#[test]
fn each_agents_step_hands_work_to_its_subagent() {
    for agent in BuiltinAgent::ALL {
        let fake = agent
            .fake()
            .starting_mcp_servers()
            .on_prompt(hand_work_to_helper);
        let f = fixture(agent, fake);
        let skill = f.repo.join(".agents/skills/review/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(
            &skill,
            "---\nname: review\ndescription: Review the change.\n---\nCheck the diff.",
        )
        .unwrap();
        git(&f.repo, &["add", ".agents/skills"]);
        git(&f.repo, &["commit", "--quiet", "-m", "Add review skill"]);
        let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "lead"));
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{agent} {error:?}");
        let reply = reply(&events);
        assert!(
            reply
                .contains("## Report from `helper-1` (Helper, finished)\n\ndone: Count the files."),
            "{agent} {reply}"
        );
        let starts = f.module.starts();
        let [step, child] = starts.as_slice() else {
            panic!("{agent}: {} sessions", starts.len());
        };
        assert_eq!(step.sandbox_mode, SandboxMode::WorkspaceWrite, "{agent}");
        assert!(step.bruk_mcp_server.is_some(), "{agent}");
        for session in [step, child] {
            let prompt = session.system_instructions.as_deref().unwrap();
            assert_eq!(
                prompt.matches(".agents/skills/review/SKILL.md").count(),
                1,
                "{agent} {prompt}"
            );
            assert!(prompt.contains("Review the change.") && !prompt.contains("Check the diff."));
        }
        assert_eq!(child.sandbox_mode, SandboxMode::ReadOnly, "{agent}");
        assert!(child.bruk_mcp_server.is_none(), "{agent}");
        assert_eq!(step_finished(&events).tokens, 2 * TOKENS, "{agent}");
    }
}

// ---- Settings changes ------------------------------------------------------------------------

/// The settings file each agent reads from the repository.
fn own_settings_file(agent: BuiltinAgent) -> &'static str {
    match agent {
        BuiltinAgent::Claude => ".claude/settings.json",
        BuiltinAgent::Codex => ".codex/config.toml",
        BuiltinAgent::Antigravity => ".agents/hooks.json",
    }
}

/// A workspace-write or full-access step whose agent writes its own settings in the repository
/// holds the run before its next agent step, which never reaches the agent (BRUK-154).
#[test]
fn a_step_that_changes_its_agents_settings_holds_the_run_for_each_agent() {
    for agent in BuiltinAgent::ALL {
        for mode in [
            ProjectSandboxMode::WorkspaceWrite,
            ProjectSandboxMode::FullAccess,
        ] {
            let prompts: Arc<Mutex<Vec<String>>> = Arc::default();
            let fake = agent.fake().on_prompt({
                let prompts = Arc::clone(&prompts);
                move |turn| {
                    lock(&prompts).push(turn.prompt_text());
                    let path = turn.cwd().unwrap().join(own_settings_file(agent));
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, "{}\n").unwrap();
                    turn.message("Changed my settings.");
                    FakeTurnEnd::end_turn().with_usage(usage())
                }
            });
            let f = fixture(agent, fake);
            let mut req = f.request(mode);
            req.workflow = agent_workflow(&req.default_provider, "worker", true);
            let events = run(req);
            let (status, error) = run_status(&events);
            assert_eq!(
                status,
                RunExecutionState::SettingsChanged,
                "{agent} {mode:?} {error:?}"
            );
            assert_eq!(lock(&prompts).clone(), ["Do the work."], "{agent} {mode:?}");
            let file = own_settings_file(agent);
            let name = agent.name();
            assert!(
                notices(&events).contains(&format!(
                    "{name} changed the agents' settings, hooks or rules: `{file}`. No later agent step of this run starts until you keep the change or undo it."
                )),
                "{agent} {mode:?} {:#?}",
                notices(&events)
            );
            let held = events
                .iter()
                .find_map(|event| match event {
                    RunnerEvent::RunHeld { report } => Some(report.clone()),
                    _ => None,
                })
                .expect("the run is held");
            assert!(held.settings_changed, "{agent} {mode:?}");
            assert_eq!(held.before.index, 1, "{agent} {mode:?}");
        }
    }
}

/// A step that starts again without a server would load what its first session changed in the
/// agents' settings, so the run is held for that first. Once it's kept, the step runs again, and
/// offers to start without the server as usual.
#[test]
fn a_step_that_changed_settings_is_reviewed_before_it_starts_without_a_server() {
    for agent in BuiltinAgent::ALL {
        let turns = Arc::new(AtomicU32::new(0));
        let fake = agent.fake().on_prompt({
            let turns = Arc::clone(&turns);
            move |turn| {
                if turns.fetch_add(1, Ordering::SeqCst) < 2 {
                    let path = turn.cwd().unwrap().join(own_settings_file(agent));
                    let settings = match agent {
                        BuiltinAgent::Codex => "# Changed\n",
                        _ => "{}\n",
                    };
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, settings).unwrap();
                    if report_docs_failed(agent, turn) {
                        turn.wait_for_cancel(Duration::from_secs(10));
                        return FakeTurnEnd::cancelled();
                    }
                    return FakeTurnEnd::end_turn();
                }
                turn.message("Listed without docs.");
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        let mut req = f.request_with(ProjectSandboxMode::WorkspaceWrite, "lister");
        let blocked = |event: &RunnerEvent| matches!(event, RunnerEvent::McpServersBlocked { .. });

        let events = run_with(req.clone(), |control, event| {
            if blocked(event) {
                control.stop();
            }
        });
        assert_eq!(
            run_status(&events).0,
            RunExecutionState::SettingsChanged,
            "{agent} {events:#?}"
        );
        assert!(!events.iter().any(blocked), "{agent}");
        assert_eq!(f.module.starts().len(), 1, "{agent}");
        assert!(
            notices(&events).iter().any(|notice| notice.starts_with(
                "MCP server 'docs' didn't start, so the run stopped before this step."
            )),
            "{agent} {:#?}",
            notices(&events)
        );
        let held = events
            .iter()
            .find_map(|event| match event {
                RunnerEvent::RunHeld { report } => Some(report.clone()),
                _ => None,
            })
            .expect("the run is held");
        assert!(held.settings_changed, "{agent}");
        assert_eq!(held.before.index, 0, "{agent}");
        let mut resume = held.resume.expect("the run can go on");
        let pending = resume.pending_settings.take().expect("the change waits");
        assert_eq!(
            pending.change.paths().collect::<Vec<_>>(),
            [own_settings_file(agent)],
            "{agent}"
        );

        req.resume = Some(resume);
        let events = run_with(req, |control, event| {
            if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
                let servers = vec!["docs".to_owned()];
                assert!(control.resolve_gate(gate_id, GateDecision::StartWithout { servers }));
            }
        });
        assert_eq!(
            run_status(&events),
            (RunExecutionState::Succeeded, None),
            "{agent} {events:#?}"
        );
        assert!(events.iter().any(blocked), "{agent}");
        assert_eq!(f.module.starts().len(), 3, "{agent}");
    }
}

// ---- Signed out ------------------------------------------------------------------------------

/// An agent found signed out, by its session's opening or by its turn, holds the run at the step
/// as needing sign-in, as each module reads ACP's auth error (BRUK-117), and Retry Step runs the
/// step again once it's signed in.
#[test]
fn a_step_that_finds_its_agent_signed_out_holds_the_run_for_each_agent() {
    for agent in BuiltinAgent::ALL {
        for at_open in [true, false] {
            let turns = Arc::new(AtomicU32::new(0));
            let fake = agent.fake().requiring_auth().on_prompt({
                let turns = Arc::clone(&turns);
                move |turn| {
                    if !at_open && turns.fetch_add(1, Ordering::SeqCst) == 0 {
                        return FakeTurnEnd::failing(-32000, "Authentication required");
                    }
                    turn.message("Done this time.");
                    FakeTurnEnd::end_turn().with_usage(usage())
                }
            });
            fake.set_signed_in(!at_open);
            let f = fixture(agent, fake);
            let events = run(f.request(ProjectSandboxMode::WorkspaceWrite));
            let (status, error) = run_status(&events);
            assert_eq!(
                status,
                RunExecutionState::NeedsSignIn,
                "{agent} at_open={at_open} {error:?}"
            );
            let finished = step_finished(&events);
            assert_eq!(finished.status, RunStepStatus::NeedsSignIn, "{agent}");
            assert_eq!(
                finished.output,
                format!("{} isn't signed in", agent.name()),
                "{agent} at_open={at_open}"
            );
            let held = events
                .iter()
                .find_map(|event| match event {
                    RunnerEvent::RunHeld { report } => Some(report.clone()),
                    _ => None,
                })
                .expect("the run is held");
            assert!(held.signed_out, "{agent} at_open={at_open}");
            assert!(held.hold.needs_sign_in, "{agent} at_open={at_open}");

            f.fake().set_signed_in(true);
            let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
            req.resume = Some(held.resume.clone().expect("it can go on"));
            let events = run(req);
            let (status, error) = run_status(&events);
            assert_eq!(
                status,
                RunExecutionState::Succeeded,
                "{agent} at_open={at_open} {error:?}"
            );
            assert!(reply(&events).contains("Done this time."), "{agent}");
        }
    }
}

// ---- Failed turns ----------------------------------------------------------------------------

/// What the agent's error says when a turn fails.
const FAILURE: &str = "The model is overloaded. Try again later.";

/// The words a failed turn's error ends `agent`'s turn with: Antigravity's server puts its own
/// words before the model's error.
fn failure_words(agent: BuiltinAgent) -> String {
    match agent {
        BuiltinAgent::Antigravity => format!("Agent execution error: {FAILURE}"),
        _ => FAILURE.to_owned(),
    }
}

/// A turn that starts a reply and then fails as `agent` reports a failure (BRUK-151): Claude with
/// an error; Codex as if it had worked, with its error as the last message chunk and no
/// `messageId`; Antigravity the same way, in its own words, once its server has logged that the
/// turn failed. Unless `failed`, the model only writes the same words at the end of its reply.
fn failing_turn(agent: BuiltinAgent, turn: &mut FakeTurn, failed: bool) -> FakeTurnEnd {
    turn.message("Working on it. ");
    if !failed {
        turn.message(&failure_words(agent));
        return FakeTurnEnd::end_turn().with_usage(usage());
    }
    match agent {
        BuiltinAgent::Claude => return FakeTurnEnd::failing(-32603, FAILURE),
        BuiltinAgent::Codex => turn.message_without_id(&format!("{FAILURE}\n\n")),
        BuiltinAgent::Antigravity => {
            turn.stderr(&format!(
                "ERROR:root:Antigravity SDK error processing prompt for session {}",
                turn.session_id()
            ));
            turn.message(&failure_words(agent));
        }
    }
    FakeTurnEnd::end_turn().with_usage(usage())
}

/// A turn that fails fails its step, whichever way its agent reports the failure: as an error, or
/// as Codex and Antigravity do, as if the turn had worked with the error as the reply's last
/// message (BRUK-151). The step shows the error, not the reply so far, still counts what the turn
/// used, and the next step never runs on it. The same words in the model's own reply are only a
/// reply, and the run goes on.
#[test]
fn a_failed_turn_fails_its_step_however_each_agent_reports_it() {
    for agent in BuiltinAgent::ALL {
        for failed in [true, false] {
            let fake = agent
                .fake()
                .on_prompt(move |turn| failing_turn(agent, turn, failed));
            let f = fixture(agent, fake);
            let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
            req.workflow = agent_workflow(&req.default_provider, "worker", true);
            let events = run(req);
            let (status, error) = run_status(&events);
            let finished = step_finished(&events);
            let prompts = f.fake().received("session/prompt").len();
            if !failed {
                assert_eq!(status, RunExecutionState::Succeeded, "{agent} {error:?}");
                assert!(
                    reply(&events).contains(&failure_words(agent)),
                    "{agent} {}",
                    reply(&events)
                );
                assert_eq!(prompts, 2, "{agent}");
                continue;
            }
            assert_eq!(status, RunExecutionState::Failed, "{agent} {error:?}");
            assert!(
                error
                    .as_deref()
                    .is_some_and(|error| error.contains(FAILURE)),
                "{agent} {error:?}"
            );
            assert_eq!(finished.status, RunStepStatus::Failed, "{agent}");
            assert!(
                finished.output.contains(FAILURE) && !finished.output.contains("Working on it."),
                "{agent} {}",
                finished.output
            );
            assert!(
                !reply(&events).contains(FAILURE),
                "{agent} {}",
                reply(&events)
            );
            if agent != BuiltinAgent::Claude {
                assert_eq!(finished.tokens, TOKENS, "{agent}");
            }
            assert_eq!(prompts, 1, "{agent}: the next step ran");
        }
    }
}

#[path = "agent_modules/conversations.rs"]
mod conversations;
#[path = "agent_modules/results.rs"]
mod results;
#[path = "agent_modules/version_pins.rs"]
mod version_pins;

fn project_secret_resolver(name: &str, value: &str) -> Arc<factory_secrets::SecretResolver> {
    use factory_secrets::*;
    use secrecy::SecretString;
    let store = Arc::new(MemoryStore::new());
    store
        .set("db1:api-key", name, &SecretString::from(value.to_owned()))
        .unwrap();
    let snapshot = SecretsMetadataSnapshot {
        db_instance_id: "db1".to_owned(),
        records: vec![SecretRecord {
            id: "api-key".to_owned(),
            name: name.to_owned(),
            kind: SecretKind::Env {
                scope: EnvScope::Project(1),
                exposure: Exposure::AgentAndSteps,
            },
            binding: SecretBinding::keychain("api-key"),
            revision: 0,
            pending: None,
            state: SecretState::Ready,
            description: String::new(),
            created_at: 0,
            updated_at: 0,
            last_used_at: None,
            expires_on: None,
        }],
        ..Default::default()
    };
    let resolver = SecretResolver::new(Arc::clone(&store) as Arc<dyn SecretStore>, snapshot);
    Arc::new(resolver)
}

/// Replay ACP through the provider's own adapter, host, coordinator and history reader.
/// The first two shapes are also used in the Claude permission and Codex evidence
/// fixtures. Antigravity's command sequence comes from the checked-in trace.
fn announce_command(agent: BuiltinAgent, turn: &FakeTurn) -> &'static str {
    match agent {
        BuiltinAgent::Claude => {
            turn.tool_call(json!({"toolCallId":"t1","title":"git push","kind":"execute","status":"pending","rawInput":{"command":"git push"}}));
            "t1"
        }
        BuiltinAgent::Codex => {
            turn.tool_call(json!({"toolCallId":"ok","title":"git status","kind":"execute","status":"in_progress","_meta":{"is_mcp_tool_call":false}}));
            "ok"
        }
        BuiltinAgent::Antigravity => {
            for line in
                include_str!("../../factory-modules/src/sandbox_tests/antigravity-1.5.30.jsonl")
                    .lines()
            {
                let row: Value = serde_json::from_str(line).unwrap();
                if row["case"] == "tool"
                    && row["update"]["toolCallId"] == "cmd552"
                    && row["update"]["status"] != "completed"
                {
                    let mut update = row["update"].clone();
                    if update["sessionUpdate"] == "tool_call" {
                        update["title"] = json!("run_command");
                    }
                    turn.update(update);
                }
            }
            "cmd552"
        }
    }
}

#[test]
fn observed_calls_are_live_ordered_and_replay_late_results_through_each_adapter() {
    for agent in BuiltinAgent::ALL {
        let (send, receive) = mpsc::channel();
        let receive = Mutex::new(receive);
        let f=fixture(agent, agent.fake().on_prompt(move |turn| {
            let before=Instant::now();
            let id = announce_command(agent,turn);
            lock(&receive).recv_timeout(Duration::from_secs(5)).expect("running before completion");
            assert!(before.elapsed() < Duration::from_secs(1));
            turn.message("Between two calls.");
            for _ in 0..2 {
                turn.tool_call(json!({"toolCallId":"early","title":"Read","kind":"read","status":"completed"}));
            }
            turn.tool_call_update(json!({"toolCallId":"early","content":[{"type":"content","content":{"type":"text","text":"late output"}}]}));
            for title in ["original","earlier","late PRIVATE_CANARY"] {
                turn.tool_call_update(json!({"toolCallId":id,"title":title}));
            }
            lock(&receive).recv_timeout(Duration::from_secs(5)).expect("a quiet provider still publishes changes");
            turn.tool_call_update(json!({"toolCallId":id,"status":"failed","content":[{"type":"content","content":{"type":"text","text":"failure"}}]}));
            turn.tool_call_update(json!({"toolCallId":"orphan","title":"Late","status":"completed","kind":"read"}));
            turn.tool_call(json!({"toolCallId":"unfinished","title":"Not finished","kind":"read","status":"in_progress"}));
            turn.message("My final message.");
            FakeTurnEnd::end_turn().with_usage(usage())
        }));
        let mut request = f.request(ProjectSandboxMode::WorkspaceWrite);
        request.project_id = 1;
        request.secret_resolver = Some(project_secret_resolver("KEY", "PRIVATE_CANARY"));
        let mut running = None;
        let mut paints = 0;
        let (events, saved) = results::profile(request, |_, event| match event {
            RunnerEvent::TranscriptAppended { entry, .. }
                if entry.running() && running.is_none() =>
            {
                running = entry.id();
                send.send(()).unwrap();
            }
            RunnerEvent::TranscriptReplaced { entry, .. }
                if entry.running() && entry.id() == running =>
            {
                paints += 1;
                if matches!(entry, StepTranscriptEntry::ToolCall {target,..} if target.starts_with("late "))
                {
                    send.send(()).unwrap();
                }
            }
            _ => {}
        });
        assert_eq!(
            run_status(&events).0,
            RunExecutionState::Succeeded,
            "{agent}"
        );
        assert!(!format!("{events:?}").contains("PRIVATE_CANARY"), "{agent}");
        assert!(paints <= 2);
        let view = factory_runner_api::run_view_from_history("Test", "Work", 1, &events);
        let entries = &view.steps[0].transcript;
        let calls: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e, StepTranscriptEntry::ToolCall { .. }))
            .collect();
        assert_eq!(calls.len(), 4, "{agent} {entries:?}");
        use factory_workflows::output::State;
        saved.check(calls[0], State::Complete, "failure");
        saved.check(calls[1], State::Complete, "late output");
        saved.check(calls[2], State::Empty, "");
        saved.check(calls[3], State::Incomplete, "");
        assert_eq!(calls[0].id(), running);
        assert!(
            matches!(calls[0],StepTranscriptEntry::ToolCall{target,status_text,output_lines,..} if target=="late [secret:KEY]" && status_text=="failed" && output_lines[0].text=="failure"),
            "{agent} {entries:?}"
        );
        assert!(
            entries.windows(3).any(|window| window[0].id()==calls[0].id() && matches!(&window[1], StepTranscriptEntry::AgentTurn{body,..} if body=="Between two calls.") && window[2].id()==calls[1].id()),
            "{agent} {entries:?}"
        );
        assert!(
            matches!(calls[1],StepTranscriptEntry::ToolCall{status_text,output_lines,..} if status_text=="done" && output_lines[0].text=="late output")
        );
        assert!(calls[2].record().unwrap().started_ms.is_none());
        assert!(
            matches!(calls[3],StepTranscriptEntry::ToolCall{status_text,..} if status_text=="didn't finish")
        );
        for call in calls {
            assert!(!call.running());
            let meta = call.record().unwrap();
            assert!(meta.ended_ms.is_some());
            assert_eq!(meta.attempt, view.facts.tries[0].id);
        }
        assert_eq!(
            view.facts.tries[0].final_message.as_deref(),
            Some("My final message.")
        );
    }
}

#[test]
fn parent_and_child_can_run_the_same_call_id_at_once() {
    for agent in BuiltinAgent::ALL {
        let f=fixture(agent,agent.fake().starting_mcp_servers().on_prompt(|turn|{
            let parent = turn.prompt_text()=="Do the work.";
            turn.tool_call(json!({"toolCallId":"one","title": if parent {"parent"} else {"child"},"kind":"read","status":"in_progress"}));
            let end=hand_work_to_helper(turn);
            turn.tool_call_update(json!({"toolCallId":"one","status":if parent {"completed"} else {"failed"},
                "content":[{"type":"content","content":{"type":"text","text":if parent {"step result"} else {"child result"}}}]}));
            end
        }));
        let (events, saved) = results::profile(
            f.request_with(ProjectSandboxMode::WorkspaceWrite, "lead"),
            |_, _| {},
        );
        let view = factory_runner_api::run_view_from_history("Test", "Work", 1, &events);
        let step = &view.steps[0];
        let parent=step.transcript.iter().find(|entry| matches!(entry,StepTranscriptEntry::ToolCall{target,status_text,..} if target=="parent" && status_text=="done")).unwrap();
        let child=step.subagents().next().unwrap().entries.iter().find(|entry| matches!(entry,StepTranscriptEntry::ToolCall{target,status_text,..} if target=="child" && status_text=="failed")).unwrap();
        assert_ne!(parent.id(), child.id());
        saved.check(
            parent,
            factory_workflows::output::State::Complete,
            "step result",
        );
        saved.check(
            child,
            factory_workflows::output::State::Complete,
            "child result",
        );
        assert!(child.record().unwrap().parent.is_some());
    }
}

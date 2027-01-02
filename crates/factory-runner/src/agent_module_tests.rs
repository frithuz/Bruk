//! Agent steps through an agent module, end to end with a fake module in a real module host.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use crate::machine_tests::fixtures::*;
use factory_config::{SandboxNetworkPolicy, SandboxRequestAnswer};
use factory_module_api::{
    AgentProviderId, CancelToken, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, FileDiff, InstallStatus, McpServerState,
        McpServerTransport, PermissionDecision, PermissionOption, PermissionOptionKind,
        PermissionRequest, PromptContent, PromptOutcome, PromptRequest, SandboxMode,
        SessionStartRequest, StopReason, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCheck,
        ToolKind, ToolPolicy, UsageReport, UsageScope, WorkspaceSideEffects,
    },
};
use factory_modules::{
    FakeClock, ModuleHost, ModuleHostConfig, ModuleHostSlot, PermissionAnswer, PromptSettled,
    STARTING_AGENTS,
};
use factory_secrets::SecretStore;
use factory_types::ProjectSandboxMode;
use factory_workflows::{
    definitions::{AgentTaskStepDef, BRUK_CONFIG_DIR, BrukCatalog},
    workflow_run::{
        RunExecutionState, RunStepStatus, StepTranscriptEntry, ToolStatusTone, WorkflowRunViewData,
    },
};
use serde_json::json;

use secrecy::SecretString;

use factory_workflows::{
    node_path::NodePath,
    run_hold::{HeldStep, StepAgent},
};

use crate::{
    AgentHold, AgentModules, GateDecision, RunAccess, RunControlHandle, RunHoldReport, RunnerError,
    RunnerEvent, WorkflowRunRequest, apply_runner_event_to_view_data,
    steps::tests::{alone_at, finished, run_alone},
    tests::{run_with, run_with_control},
};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Everything the fake agent was asked to do.
#[derive(Default)]
struct Recorded {
    accounts: Mutex<Vec<(String, PathBuf, bool)>>,
    starts: Mutex<Vec<SessionStartRequest>>,
    prompts: Mutex<Vec<PromptRequest>>,
    steered: Mutex<Vec<String>>,
    steered_cv: Condvar,
    /// Whether a running turn refuses the notes it's given.
    refuses_steering: AtomicBool,
    decisions: Mutex<Vec<PermissionDecision>>,
    cancels: AtomicU32,
    closes: AtomicU32,
    /// Lets a waiting turn finish.
    release: Mutex<bool>,
    released: Condvar,
    /// The host's clock, which its step timeouts read: it moves only when a test moves it on.
    clock: FakeClock,
}

impl Recorded {
    /// Lets the turn waiting for it finish ([`Turn::wait_for_release`]).
    fn release(&self) {
        *lock(&self.release) = true;
        self.released.notify_all();
    }

    fn is_released(&self) -> bool {
        *lock(&self.release)
    }

    fn prompt_texts(&self) -> Vec<String> {
        lock(&self.prompts)
            .iter()
            .map(|prompt| {
                prompt
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        PromptContent::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect()
    }
}

/// What a fake turn can do.
struct Turn<'a> {
    callbacks: &'a dyn AgentSessionCallbacks,
    /// The prompt's token (Bruk's Stop).
    cancel: &'a CancelToken,
    /// Cancelled by `AgentSession::cancel`.
    session_cancel: &'a CancelToken,
    rec: &'a Recorded,
}

impl Turn<'_> {
    fn send(&self, event: AgentEvent) {
        self.callbacks.on_event(event);
    }

    /// Waits until the turn is stopped either way, and says whether it was.
    fn wait_for_stop(&self, limit: Duration) -> bool {
        let stopped = Arc::new((Mutex::new(false), Condvar::new()));
        let wake = || {
            let stopped = Arc::clone(&stopped);
            move || {
                *lock(&stopped.0) = true;
                stopped.1.notify_all();
            }
        };
        // Either token wakes the wait, for as long as it lasts.
        let _cancelled = self.cancel.on_cancel(wake());
        let _session_cancelled = self.session_cancel.on_cancel(wake());
        let (stopped, _) = stopped
            .1
            .wait_timeout_while(lock(&stopped.0), limit, |stopped| !*stopped)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *stopped
    }

    fn wait_for_release(&self, limit: Duration) {
        drop(
            self.rec
                .released
                .wait_timeout_while(lock(&self.rec.release), limit, |released| !*released)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    fn wait_for_steering(&self, limit: Duration) -> Vec<String> {
        let steered = lock(&self.rec.steered);
        let (steered, _) = self
            .rec
            .steered_cv
            .wait_timeout_while(steered, limit, |steered| steered.is_empty())
            .unwrap();
        steered.clone()
    }
}

type Script = dyn Fn(&Turn<'_>) -> Result<PromptOutcome, AgentError> + Send + Sync;

/// Whether a session opens: `Some` is why it doesn't.
type OpenCheck = dyn Fn(&SessionStartRequest) -> Option<AgentError> + Send + Sync;

struct ScriptedAgent {
    provider: &'static str,
    capabilities: AgentCapabilities,
    side_effects: WorkspaceSideEffects,
    script: Arc<Script>,
    rec: Arc<Recorded>,
    open_check: Option<Arc<OpenCheck>>,
}

impl AgentProvider for ScriptedAgent {
    fn descriptor(&self) -> AgentDescriptor {
        let (name, badge) = match self.provider {
            "claude" => ("Claude", "Cl"),
            "codex" => ("Codex", "Cx"),
            _ => unreachable!(),
        };
        AgentDescriptor::new(AgentProviderId::from_static(self.provider), name, badge)
            .with_account_method(factory_module_api::agent::AccountMethod::new(
                "key",
                factory_module_api::agent::LoginOwnership::Managed,
                true,
            ))
            .with_capabilities(self.capabilities.clone())
            .with_side_effects(self.side_effects.clone())
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(InstallStatus::installed("1.0.0"), {
            let mut status = AuthStatus::signed_in();
            if let AuthStatus::SignedIn { method_id, .. } = &mut status {
                *method_id = Some("key".into());
            }
            status
        }))
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        if let Some(account) = _ctx.account() {
            lock(&self.rec.accounts).push((
                account.id().into(),
                _ctx.account_data_dir().unwrap(),
                _ctx.automatic(),
            ));
        }
        let refused = self.open_check.as_ref().and_then(|check| check(&request));
        lock(&self.rec.starts).push(request);
        if let Some(err) = refused {
            return Err(err);
        }
        Ok(Arc::new(FakeSession {
            callbacks,
            script: Arc::clone(&self.script),
            rec: Arc::clone(&self.rec),
            cancelled: CancelToken::new(),
        }))
    }
}

struct FakeSession {
    callbacks: Arc<dyn AgentSessionCallbacks>,
    script: Arc<Script>,
    rec: Arc<Recorded>,
    cancelled: CancelToken,
}

impl AgentSession for FakeSession {
    fn session_id(&self) -> &str {
        "fake-session"
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        lock(&self.rec.prompts).push(request);
        (self.script)(&Turn {
            callbacks: self.callbacks.as_ref(),
            cancel,
            session_cancel: &self.cancelled,
            rec: &self.rec,
        })
    }

    fn resume_turn(&self, _: &CancelToken, _: &CancelToken) -> Result<PromptOutcome, AgentError> {
        self.callbacks.on_event(AgentEvent::message("continued"));
        Ok(PromptOutcome::new(StopReason::EndTurn)
            .with_usage(UsageReport::new(UsageScope::Turn).with_input_tokens(9)))
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        lock(&self.rec.steered).push(note.to_owned());
        self.rec.steered_cv.notify_all();
        if self.rec.refuses_steering.load(Ordering::SeqCst) {
            return Err(AgentError::other("not while this turn runs"));
        }
        Ok(())
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.rec.cancels.fetch_add(1, Ordering::SeqCst);
        self.cancelled.cancel();
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        self.rec.closes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeModule {
    agent: Arc<ScriptedAgent>,
}

impl Module for FakeModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::new(format!("bruk.fake-{}", self.agent.provider)).unwrap(),
            format!("Fake {}", self.agent.descriptor().name),
            "1.0.0",
        )
        .with_capability(factory_module_api::Capability::Storage)
        .with_agent_provider(AgentProviderId::from_static(self.agent.provider))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::clone(&self.agent) as Arc<dyn AgentProvider>]
    }
}

fn caps() -> AgentCapabilities {
    AgentCapabilities::new()
        .with_cancel(true)
        // Claude runs its commands in a sandbox of its own.
        .with_command_sandbox(true)
        .with_enforced_read_only(true)
        .with_mcp_stdio(true)
}

/// A module host with the fake Claude module, and what the fake was asked.
fn fake_host(
    dir: &Path,
    capabilities: AgentCapabilities,
    script: Arc<Script>,
) -> (Arc<ModuleHost>, Arc<Recorded>) {
    fake_host_opening(dir, capabilities, script, None)
}

/// [`fake_host`], with sessions that don't open when `open_check` says why.
fn fake_host_opening(
    dir: &Path,
    capabilities: AgentCapabilities,
    script: Arc<Script>,
    open_check: Option<Arc<OpenCheck>>,
) -> (Arc<ModuleHost>, Arc<Recorded>) {
    fake_host_leaving(
        dir,
        capabilities,
        WorkspaceSideEffects::default(),
        script,
        open_check,
    )
}

/// [`fake_host_opening`], with an agent that leaves `side_effects` where it works.
fn fake_host_leaving(
    dir: &Path,
    capabilities: AgentCapabilities,
    side_effects: WorkspaceSideEffects,
    script: Arc<Script>,
    open_check: Option<Arc<OpenCheck>>,
) -> (Arc<ModuleHost>, Arc<Recorded>) {
    let rec = Arc::new(Recorded::default());
    let module = FakeModule {
        agent: Arc::new(ScriptedAgent {
            provider: "claude",
            capabilities,
            side_effects,
            script,
            rec: Arc::clone(&rec),
            open_check,
        }),
    };
    let host = ModuleHost::start(
        ModuleHostConfig::new(dir.join("modules")).with_clock(rec.clock.clone()),
        vec![Arc::new(module)],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    (Arc::new(host), rec)
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--quiet", "--initial-branch=main"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "init"]);
}

fn single_agent(prompt: &str) -> AgentTaskStepDef {
    let id = "work";
    AgentTaskStepDef {
        id: id.to_owned(),
        name: format!("Step {id}"),
        agent: None,
        provider: Some(AgentProviderId::from_static("claude")),
        model: None,
        skills: Vec::new(),
        prompt: prompt.to_owned(),
        inputs: BTreeMap::new(),
        outputs: Vec::new(),
        mcp: Vec::new(),
    }
}

/// A run in `repo` itself (no worktree), its agent steps run by `agent_modules`.
fn module_request(
    repo: &Path,
    nodes: Vec<State>,
    runtime_root: PathBuf,
    agent_modules: AgentModules,
) -> WorkflowRunRequest {
    WorkflowRunRequest {
        run_id: "run-module".to_owned(),
        run_number: 1,
        project_id: 7,
        project_name: "repo".to_owned(),
        project_root: repo.to_path_buf(),
        default_branch: "main".to_owned(),
        workflow: definition(machine("work", nodes)),
        catalog: BrukCatalog::builtin_only(),
        inputs: BTreeMap::new(),
        pull_request: None,
        checkout_retry: Default::default(),
        work_key: None,
        issue_key: None,
        issue_source: None,
        secret_resolver: None,
        default_provider: AgentProviderId::from_static("claude"),
        default_sandbox: ProjectSandboxMode::WorkspaceWrite,
        model_override: None,
        use_isolated_worktrees: false,
        branch_prefix: "agent/".to_owned(),
        project_env: BTreeMap::new(),
        command_path: factory_types::CommandPath::Bruk,
        ssh_auth_sock: None,
        runtime_root,
        agent_modules,
        sandbox_network: SandboxNetworkPolicy::default(),
        access: RunAccess::new(),
        resume: None,
        subagents: crate::SubagentSettings::default(),
        step_timeout: None,
        parallel_steps: 4,
        keep_failed_lane_copies: false,
    }
}

fn run_finished(events: &[RunnerEvent]) -> (RunExecutionState, Option<String>, u64, bool) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunFinished {
                status,
                error,
                total_cost_micros,
                cost_is_estimate,
                ..
            } => Some((
                *status,
                error.clone(),
                *total_cost_micros,
                *cost_is_estimate,
            )),
            _ => None,
        })
        .unwrap()
}

fn path(text: &str) -> NodePath {
    text.parse().expect("a node path")
}

fn transcript(events: &[RunnerEvent], step: usize) -> Vec<StepTranscriptEntry> {
    let mut detail = factory_workflows::RunStepDetail::default();
    for event in events {
        match event {
            RunnerEvent::TranscriptAppended {
                step_index, entry, ..
            } if *step_index == step => detail.transcript.push(entry.clone()),
            RunnerEvent::TranscriptReplaced {
                step_index, entry, ..
            } if *step_index == step => {
                detail.replace_entry(entry);
            }
            _ => {}
        }
    }
    detail.transcript
}

fn notices(events: &[RunnerEvent], step: usize) -> Vec<String> {
    transcript(events, step)
        .into_iter()
        .filter_map(|entry| match entry {
            StepTranscriptEntry::Notice { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

fn step_finished(events: &[RunnerEvent], step: usize) -> (RunStepStatus, u64, u64, bool) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::StepFinished {
                step_index,
                status,
                tokens_used,
                cost_micros,
                cost_is_estimate,
                ..
            } if *step_index == step => {
                Some((*status, *tokens_used, *cost_micros, *cost_is_estimate))
            }
            _ => None,
        })
        .unwrap()
}

fn modules(host: &Arc<ModuleHost>) -> AgentModules {
    AgentModules::new(
        ModuleHostSlot::running(Arc::clone(host)),
        [AgentProviderId::from_static("claude")],
    )
}

/// Whether the run's cost covers only some of its steps, as its end says.
fn run_cost_unreported(events: &[RunnerEvent]) -> bool {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunFinished {
                cost_unreported, ..
            } => Some(*cost_unreported),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_cancelled_turn_cannot_acknowledge_a_pause() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let control = RunControlHandle::new();
    let pause = control.clone();
    let (host, recorded) = fake_host(
        temp.path(),
        caps(),
        Arc::new(move |_| {
            pause.pause();
            Ok(PromptOutcome::new(StopReason::Cancelled))
        }),
    );
    let req = module_request(
        &repo,
        vec![agent_step("one", "done", None, "First", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with_control(req.clone(), control, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Interrupted);
    assert_eq!(recorded.prompt_texts().len(), 1);
    assert_eq!(
        crate::chart::standalone_journal(&req)
            .unwrap()
            .issued()
            .len(),
        1
    );
}

#[test]
fn a_saved_turn_resumes_without_a_second_prompt_and_a_completed_turn_stays_completed() {
    for suspend in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let control = RunControlHandle::new();
        let pause = control.clone();
        let script: Arc<Script> = Arc::new(move |turn| {
            turn.send(AgentEvent::message("first"));
            pause.pause();
            let stop = if suspend {
                StopReason::Suspended
            } else {
                StopReason::EndTurn
            };
            Ok(PromptOutcome::new(stop)
                .with_usage(UsageReport::new(UsageScope::Turn).with_input_tokens(7)))
        });
        let (host, recorded) = fake_host(temp.path(), caps().with_session_load(true), script);
        let request = || {
            module_request(
                &repo,
                vec![agent_step("one", "done", None, "First", &[])],
                temp.path().join("rt"),
                modules(&host),
            )
        };
        let events = run_with_control(request(), control, |_, _| {});
        assert_eq!(
            run_finished(&events).0,
            RunExecutionState::Paused,
            "{events:?}"
        );
        let mut req = request();
        let journal = crate::chart::standalone_journal(&req).unwrap();
        let saved = journal.checkpoint().host();
        assert_eq!(saved.usage.tokens, 7);
        assert_eq!(saved.suspended.len(), usize::from(suspend));
        assert_eq!(saved.buffered.len(), usize::from(!suspend));
        req.resume = Some(crate::chart::resume_info(saved));
        let events = run_with(req, |_, _| {});
        assert_eq!(
            run_finished(&events).0,
            RunExecutionState::Succeeded,
            "{events:?}"
        );
        assert_eq!(recorded.prompt_texts().len(), 1);
        let starts = lock(&recorded.starts);
        assert_eq!(starts.len(), 1 + usize::from(suspend));
        if suspend {
            assert_eq!(starts[1].resume_session_id.as_deref(), Some("fake-session"));
            assert_eq!(step_finished(&events, 0).1, 16);
            assert!(matches!(
                events.last(),
                Some(RunnerEvent::RunFinished {
                    total_tokens: 16,
                    ..
                })
            ));
        }
    }
}

/// A saved turn whose session can't be reopened for now isn't an uncertain one, as nothing was sent.
/// The run waits, and Resume goes on with the turn.
#[test]
fn a_saved_turn_waits_while_its_session_cant_be_reopened() {
    for error in [
        AgentError::Timeout {
            after_secs: Some(60),
        },
        AgentError::QuotaExceeded {
            message: "You've reached your usage limit.".to_owned(),
            resets_at: None,
        },
        AgentError::ProcessFailed {
            message: "The agent exited early.".to_owned(),
            exit_code: Some(1),
        },
        AgentError::AuthRequired {
            message: "Authentication required".to_owned(),
        },
    ] {
        let held = if matches!(error, AgentError::AuthRequired { .. }) {
            RunExecutionState::NeedsSignIn
        } else {
            RunExecutionState::Frozen
        };
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let control = RunControlHandle::new();
        let pause = control.clone();
        let script: Arc<Script> = Arc::new(move |_| {
            pause.pause();
            Ok(PromptOutcome::new(StopReason::Suspended))
        });
        let opens = AtomicU32::new(0);
        let kind = error.kind();
        let check: Arc<OpenCheck> = Arc::new(move |_: &SessionStartRequest| {
            (opens.fetch_add(1, Ordering::SeqCst) == 1).then(|| error.clone())
        });
        let caps = caps().with_session_load(true);
        let (host, recorded) = fake_host_opening(temp.path(), caps, script, Some(check));
        let mut req = module_request(
            &repo,
            vec![agent_step("one", "done", None, "First", &[])],
            temp.path().join("rt"),
            modules(&host),
        );
        let mut states = vec![];
        let mut events = run_with_control(req.clone(), control, |_, _| {});
        states.push(run_finished(&events).0);
        for _ in 0..2 {
            let journal = crate::chart::standalone_journal(&req).unwrap();
            req.resume = Some(crate::chart::resume_info(journal.checkpoint().host()));
            events = run_with(req.clone(), |_, _| {});
            states.push(run_finished(&events).0);
        }
        assert_eq!(
            states,
            [
                RunExecutionState::Paused,
                held,
                RunExecutionState::Succeeded
            ],
            "{kind}"
        );
        assert_eq!(recorded.prompt_texts().len(), 1, "{kind}");
        let starts = lock(&recorded.starts);
        assert_eq!(starts.len(), 3, "{kind}");
        for start in &starts[1..] {
            assert_eq!(start.resume_session_id.as_deref(), Some("fake-session"));
        }
    }
}

#[test]
fn a_step_reported_only_in_tokens_counts_them_and_no_cost() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let prompts = lock(&turn.rec.prompts).len();
        let usage = UsageReport::new(UsageScope::Turn).with_input_tokens(1_000_000);
        let usage = if prompts == 1 {
            // Tokens only, as Codex reports them: Bruk has no price list to cost them from.
            usage.with_model("gpt-6-luna")
        } else {
            // What it cost too, as Claude reports it.
            usage
                .with_model("claude-sonnet-5")
                .with_cost_micros(410_000)
        };
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
    });
    let (host, _) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![
            agent_step("one", "two", None, "First", &[]),
            agent_step("two", "done", None, "Second", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
    });

    let (status, error, total_micros, estimate) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(
        step_finished(&events, 0),
        (RunStepStatus::Done, 1_000_000, 0, false)
    );
    assert_eq!(
        step_finished(&events, 1),
        (RunStepStatus::Done, 1_000_000, 410_000, false)
    );
    // Nothing in either step's transcript about a price.
    assert!(notices(&events, 0).is_empty(), "{:?}", notices(&events, 0));
    assert!(notices(&events, 1).is_empty(), "{:?}", notices(&events, 1));
    // The run's cost is what the second step reported, and says it leaves the first out.
    assert_eq!((total_micros, estimate), (410_000, false));
    assert!(run_cost_unreported(&events));
    assert_eq!(view.usage.tokens, 2_000_000);
    assert_eq!(view.usage.spent_micros, 410_000);
    assert!(view.usage.cost_unreported);
    assert_eq!(view.usage.cost_label(), "Reported cost $0.41");
    assert!(view.usage.coverage_note().is_some());
}

/// When the login shell's `PATH` can't be read, an agent step says why before its session opens,
/// and its agent gets Bruk's own (BRUK-225). The run reads it once, not at every step.
#[test]
fn an_agent_step_says_when_the_login_shells_path_couldnt_be_read() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> =
        Arc::new(|_turn: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, _) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![
            agent_step("one", "two", None, "First", &[]),
            agent_step("two", "done", None, "Second", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    req.command_path =
        factory_types::CommandPath::Given(Err(factory_types::child_process::LoginShellPathError {
            shell: PathBuf::from("/bin/zsh"),
            reason: "it exited with exit status: 1: zsh: no such file".to_owned(),
        }));
    let events = run_with(req, |_, _| {});

    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let said = format!(
        "Commands run with Bruk's own PATH ({}) because Bruk couldn't read PATH from the login shell `/bin/zsh`: it exited with exit status: 1: zsh: no such file",
        factory_types::child_process::bruk_path()
    );
    assert_eq!(notices(&events, 0), std::slice::from_ref(&said));
    assert_eq!(notices(&events, 1), [said]);
}

#[test]
fn an_agent_that_writes_files_where_it_works_runs_a_step_in_the_projects_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let skill = repo.join("skills/system/run-workflow/SKILL.md");
    let seen = Arc::new(Mutex::new(None));
    let script: Arc<Script> = {
        let (repo, skill, seen) = (repo.clone(), skill.clone(), Arc::clone(&seen));
        Arc::new(move |_turn: &Turn<'_>| {
            fs::create_dir_all(skill.parent().unwrap()).unwrap();
            fs::write(&skill, "how to run a workflow\n").unwrap();
            let status = Command::new("git")
                .args(["status", "--porcelain", "--untracked-files=all"])
                .current_dir(&repo)
                .output()
                .unwrap();
            *lock(&seen) = Some(String::from_utf8_lossy(&status.stdout).into_owned());
            Ok(PromptOutcome::new(StopReason::EndTurn))
        })
    };
    let (host, rec) = fake_host_leaving(
        temp.path(),
        caps(),
        WorkspaceSideEffects::new().with_git_exclude_path(
            "skills/system/run-workflow/SKILL.md",
            "Claude writes this skill file at the start of every session.",
        ),
        script,
        None,
    );
    let req = module_request(
        &repo,
        vec![
            agent_step("first", "second", None, "Write it", &[]),
            agent_step("second", "done", None, "Write it again", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});

    // Nothing to confirm: both steps run in the project's own checkout.
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert!(starts.iter().all(|start| !start.is_isolated_worktree));
    assert_eq!(lock(&seen).as_deref(), Some(""), "git saw the agent's file");
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert_eq!(
        exclude
            .matches("/skills/system/run-workflow/SKILL.md")
            .count(),
        1,
        "{exclude}"
    );
    assert!(
        exclude.contains(
            "# Added by Bruk: Claude writes this skill file at the start of every session.\n"
        ),
        "{exclude}"
    );
    // Each step's session closed with the step, and the file with the last.
    assert!(!skill.exists());
    assert!(!repo.join("skills").exists());
}

#[test]
fn an_agent_step_runs_through_its_module_with_the_steps_context_and_policy() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Looks "));
        turn.send(AgentEvent::message("good."));
        turn.send(AgentEvent::MessageBoundary);
        turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
            "t1",
            "src/lib.rs",
            ToolKind::Read,
        )));
        turn.send(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("t1")
                .with_status(ToolCallStatus::Completed)
                .with_output_text("fn main() {}"),
        ));
        let decision = turn.callbacks.request_permission(
            PermissionRequest::new("t2", "Edit README.md", ToolKind::Edit)
                .with_option(PermissionOption::new(
                    "once",
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                ))
                .with_option(PermissionOption::new(
                    "reject",
                    "Reject",
                    PermissionOptionKind::RejectOnce,
                )),
        );
        lock(&turn.rec.decisions).push(decision);
        turn.send(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(100)
                .with_output_tokens(20)
                .with_cost_micros(12_345)
                .with_cost_is_estimate(true),
        ));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step(
            "review",
            "done",
            Some("reviewer"),
            "Review it",
            &[],
        )],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});

    let (status, error, total_micros, estimate) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(total_micros, 12_345);
    assert!(estimate);

    // One session, in the run's working directory, with the step's agent, mode and instructions.
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 1);
    let start = &starts[0];
    assert_eq!(
        start.working_dir.canonicalize().unwrap(),
        repo.canonicalize().unwrap()
    );
    assert_eq!(
        start.sandbox_mode,
        SandboxMode::ReadOnly,
        "the reviewer is read-only"
    );
    assert!(!start.is_isolated_worktree);
    assert!(start.include_repo_instructions);
    let instructions = start.system_instructions.as_deref().unwrap();
    assert!(instructions.contains("code review"), "{instructions}");
    assert!(instructions.contains("## Skill:"), "{instructions}");
    assert!(start.mcp_servers.is_empty());
    assert_eq!(rec.prompt_texts(), ["Review it"]);
    assert_eq!(
        rec.closes.load(Ordering::SeqCst),
        1,
        "the session wasn't closed"
    );

    // The host answered the edit from the step's read-only mode.
    assert_eq!(
        *lock(&rec.decisions),
        [PermissionDecision::selected("reject")]
    );
    let notes = notices(&events, 0);
    assert!(
        notes
            .iter()
            .any(|note| note.contains("Bruk refused") && note.contains("Edit README.md")),
        "{notes:?}"
    );

    let started = events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::StepStarted { agent_info, .. } => Some(agent_info.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        started.config.contains("Agent module bruk.fake-claude"),
        "{}",
        started.config
    );
    let entries = transcript(&events, 0);
    assert!(entries.iter().any(|entry| matches!(
        entry,
        StepTranscriptEntry::AgentTurn { body, badge, .. } if body == "Looks good." && badge == "Claude"
    )));
    let tool = entries
        .iter()
        .find_map(|entry| match entry {
            StepTranscriptEntry::ToolCall {
                verb,
                target,
                status_text,
                status_tone,
                output_lines,
                ..
            } => Some((
                verb.clone(),
                target.clone(),
                status_text.clone(),
                *status_tone,
                output_lines
                    .iter()
                    .map(|l| l.text.clone())
                    .collect::<Vec<_>>(),
            )),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        tool,
        (
            "Read".to_owned(),
            "src/lib.rs".to_owned(),
            "done".to_owned(),
            ToolStatusTone::Success,
            vec!["fn main() {}".to_owned()]
        )
    );
    assert_eq!(
        step_finished(&events, 0),
        (RunStepStatus::Done, 120, 12_345, true)
    );
}

#[test]
fn a_step_whose_agent_denies_a_tool_cant_use_it_even_with_full_access() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let agents = repo.join(BRUK_CONFIG_DIR).join("agents");
    fs::create_dir_all(&agents).unwrap();
    fs::write(
        agents.join("no-shell.md"),
        "---
id: no-shell
sandbox: full_access
tools:
  deny:
    - Bash
---
Don't run commands.
",
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let ask = |request: PermissionRequest| {
            turn.callbacks.request_permission(
                request
                    .with_option(PermissionOption::new(
                        "once",
                        "Allow",
                        PermissionOptionKind::AllowOnce,
                    ))
                    .with_option(PermissionOption::new(
                        "reject",
                        "Reject",
                        PermissionOptionKind::RejectOnce,
                    )),
            )
        };
        let decisions = [
            // An agent that names its tools...
            ask(
                PermissionRequest::new("t1", "cargo test", ToolKind::Execute)
                    .with_command("cargo test")
                    .with_tool_name("Bash"),
            ),
            // ...and one known only by the kind of call.
            ask(PermissionRequest::new("t2", "make", ToolKind::Execute).with_command("make")),
            ask(
                PermissionRequest::new("t3", "Edit README.md", ToolKind::Edit)
                    .with_tool_name("Edit"),
            ),
        ];
        lock(&turn.rec.decisions).extend(decisions);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![agent_step("work", "done", Some("no-shell"), "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    req.catalog = BrukCatalog::load_for_project(&repo);
    let events = run_with(req, |_, _| {});

    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    // The step's tool lists reach the agent's module with the session.
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts[0].sandbox_mode, SandboxMode::FullAccess);
    assert_eq!(
        starts[0].tool_policy,
        ToolPolicy::new(Vec::<String>::new(), ["Bash"])
    );
    // Full access allows everything else, but never the denied tool.
    assert_eq!(
        *lock(&rec.decisions),
        [
            PermissionDecision::selected("reject"),
            PermissionDecision::selected("reject"),
            PermissionDecision::selected("once"),
        ]
    );
    let notes = notices(&events, 0);
    assert!(
        notes.iter().any(|note| note.contains("Bruk refused")
            && note.contains("cargo test")
            && note.contains("the agent's tool list denies `Bash`")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.contains("make") && note.contains("denies `Bash`")),
        "{notes:?}"
    );
}

#[test]
fn guards_and_later_steps_can_use_the_final_message_without_progress_updates() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn| {
        turn.send(AgentEvent::message("Now the diffs."));
        turn.send(AgentEvent::MessageBoundary);
        turn.send(AgentEvent::message("OPEN_"));
        turn.send(AgentEvent::message("PR\nlib.rs"));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, recorded) = fake_host(temp.path(), caps(), script);
    let nodes = vec![
        guarded(
            agent_step("review", "publish", None, "Review", &[]),
            json!([
                {"guard":{"type":"bruk.when","params":{"expr":"starts_with(event.output.final_message, 'OPEN_PR')"}},"target":"publish"},
                {"target":"failed"}
            ]),
        ),
        failure("failed", "Invalid request"),
        agent_step(
            "publish",
            "done",
            None,
            "{{ steps.review.final_message }} | {{ steps.review.output }}",
            &[],
        ),
    ];
    let req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
    let events = run_with(req, |_, _| {});
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Succeeded,
        "{events:?}"
    );
    assert_eq!(
        recorded.prompt_texts(),
        ["Review", "OPEN_PR\nlib.rs | Now the diffs.OPEN_PR\nlib.rs"]
    );
    let messages: Vec<_> = transcript(&events, 0)
        .into_iter()
        .filter_map(|entry| match entry {
            StepTranscriptEntry::AgentTurn { body, .. } => Some(body),
            _ => None,
        })
        .collect();
    assert_eq!(messages, ["Now the diffs.", "OPEN_PR\nlib.rs"]);
    let view = factory_runner_api::run_view_from_history("Test", "Work", 1, &events);
    assert_eq!(
        view.facts.tries[0].final_message.as_deref(),
        Some("OPEN_PR\nlib.rs")
    );
}

#[test]
fn edits_show_their_diffs_and_the_step_output_is_the_reply() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let readme = repo.join("README.md");
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        fs::write(&readme, "hello\nworld\n").unwrap();
        turn.send(AgentEvent::ToolCallStarted(
            ToolCall::new("e1", "README.md", ToolKind::Edit)
                .with_diff(FileDiff::new("README.md", "hello\nworld\n").with_old_text("hello\n")),
        ));
        turn.send(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("e1").with_status(ToolCallStatus::Completed),
        ));
        turn.send(AgentEvent::message("Added a line."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let mut nodes = vec![agent_step("edit", "next", None, "Edit the readme", &[])];
    nodes.push(agent_step(
        "next",
        "done",
        None,
        "Was: {{ steps.edit.output }}",
        &[],
    ));
    let req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);

    let edit = transcript(&events, 0)
        .into_iter()
        .find_map(|entry| match entry {
            StepTranscriptEntry::ToolCall {
                verb, output_lines, ..
            } if verb == "Edit" => Some(output_lines),
            _ => None,
        })
        .unwrap();
    assert_eq!(edit[0].badge.as_deref(), Some("Edit"));
    assert_eq!(edit[0].text, "README.md");
    assert_eq!(edit[0].muted_suffix.as_deref(), Some("+1 \u{2212}0"));
    assert!(events.iter().any(|event| matches!(
        event,
        RunnerEvent::DiffUpdated { diffs } if diffs.iter().any(|d| d.path.contains("README.md"))
    )));
    // A reply with no boundary is still shown, and becomes the step's output.
    assert!(transcript(&events, 0).iter().any(|entry| matches!(
        entry,
        StepTranscriptEntry::AgentTurn { body, .. } if body == "Added a line."
    )));
    assert!(transcript(&events, 1).iter().any(|entry| matches!(
        entry,
        StepTranscriptEntry::AgentTurn { body, .. } if body == "Added a line."
    )));
}

#[test]
fn the_steps_mcp_servers_reach_the_module_and_a_failing_required_one_stops_the_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"proj":{"command":"sh","args":["-c","true"],"env":{"TOKEN":"${PROJ_TOKEN}"}},"other":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::McpServerStatus {
            server_name: "proj".into(),
            state: McpServerState::Failed,
            message: Some("exited with 1".into()),
        });
        if turn.wait_for_stop(Duration::from_secs(10)) {
            Ok(PromptOutcome::new(StopReason::Cancelled))
        } else {
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &["proj"])],
        temp.path().join("rt"),
        modules(&host),
    );
    req.project_env
        .insert("PROJ_TOKEN".to_owned(), "tok-123".to_owned());
    // The step waits for the user, who doesn't start it without the server.
    let events = run_with(req, |control, event| {
        if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
            assert!(control.resolve_gate(gate_id, GateDecision::RequestChanges { note: None }));
        }
    });

    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 1, "it didn't start again");
    let servers: Vec<&str> = starts[0]
        .mcp_servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(servers, ["proj"], "only the servers the step names");
    match &starts[0].mcp_servers[0].transport {
        McpServerTransport::Stdio { env, .. } => {
            assert_eq!(env.get("TOKEN").map(String::as_str), Some("tok-123"));
        }
        other => panic!("{other:?}"),
    }

    assert!(
        rec.cancels.load(Ordering::SeqCst) >= 1,
        "the turn wasn't stopped without the server it needs"
    );
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(error.unwrap().contains("proj"));
    let failed: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::McpServerFailed {
                provider,
                server,
                reason,
                ..
            } => Some((provider.clone(), server.clone(), reason.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        failed,
        [(
            AgentProviderId::from_static("claude"),
            "proj".to_owned(),
            "failed to start: exited with 1".to_owned()
        )]
    );
    assert!(events.iter().any(|event| matches!(
        event,
        RunnerEvent::McpProblem { problem, .. } if problem.blocking
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::McpServersReady { .. }))
    );
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);
}

/// The servers a session started with, by name.
fn server_names(start: &SessionStartRequest) -> Vec<String> {
    start
        .mcp_servers
        .iter()
        .map(|server| server.name.clone())
        .collect()
}

#[test]
fn a_step_gets_the_servers_it_names_whatever_its_agents_allow_list_and_says_which_it_left_out() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"docs":{"command":"sh"},"other":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> =
        Arc::new(|_turn: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    // The built-in implementer's allow list mentions no MCP server.
    let req = module_request(
        &repo,
        vec![
            agent_step("named", "unnamed", Some("implementer"), "Go", &["docs"]),
            agent_step("unnamed", "done", Some("implementer"), "Go", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    let mcp_notices = |step: usize| -> Vec<String> {
        notices(&events, step)
            .into_iter()
            .filter(|notice| notice.contains("MCP"))
            .collect()
    };

    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    // The step that names `docs` gets it, and its tools are allowed.
    assert_eq!(server_names(&starts[0]), ["docs"]);
    assert_eq!(
        starts[0].tool_policy.check("mcp__docs__search", None),
        ToolCheck::Allowed
    );
    assert_eq!(
        starts[0].tool_policy.check("Read", None),
        ToolCheck::Allowed
    );
    assert_eq!(
        starts[0].tool_policy.check("WebFetch", None),
        ToolCheck::NotAllowed,
        "the rest of the allow list stands"
    );
    assert!(mcp_notices(0).is_empty(), "{:?}", mcp_notices(0));
    // The one that names none gets none, and says so.
    assert!(server_names(&starts[1]).is_empty());
    assert_eq!(
        starts[1].tool_policy.check("mcp__docs__search", None),
        ToolCheck::NotAllowed
    );
    assert_eq!(
        mcp_notices(1),
        [
            "The agent's tool allow list doesn't mention the MCP servers `docs` and `other`, and no `mcp:` list names them, so this session starts without them."
        ]
    );
}

fn mcp_problems(events: &[RunnerEvent]) -> Vec<factory_types::McpProblem> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::McpProblem { problem, .. } => Some(problem.clone()),
            _ => None,
        })
        .collect()
}

fn blocked(events: &[RunnerEvent]) -> Vec<(usize, Vec<String>)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::McpServersBlocked {
                step_index,
                servers,
                ..
            } => Some((*step_index, servers.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_step_waits_when_a_server_it_needs_fails_and_starts_again_without_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"proj":{"command":"sh"},"other":{"command":"sh"}}}"#,
    )
    .unwrap();
    // As Claude does: the session goes on, and the server's failure is a notice.
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        if lock(&turn.rec.prompts).len() == 1 {
            turn.send(AgentEvent::McpServerStatus {
                server_name: "proj".into(),
                state: McpServerState::Failed,
                message: Some("exited with 1".into()),
            });
            turn.wait_for_stop(Duration::from_secs(10));
            return Ok(PromptOutcome::new(StopReason::Cancelled));
        }
        turn.send(AgentEvent::message("Done without proj."));
        Ok(PromptOutcome::new(StopReason::EndTurn)
            .with_usage(UsageReport::new(UsageScope::Turn).with_input_tokens(10)))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &["proj", "other"])],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut view = factory_workflows::workflow_run::WorkflowRunViewData::empty("repo", "Work");
    let mut paused = None;
    let events = run_with(req, |control, event| {
        apply_runner_event_to_view_data(&mut view, event);
        if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
            paused = Some((view.execution_state, view.steps[0].status));
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });

    assert_eq!(blocked(&events), [(0, vec!["proj".to_owned()])]);
    assert_eq!(
        paused,
        Some((RunExecutionState::WaitingForSetup, RunStepStatus::Paused)),
        "the run shows it's waiting"
    );
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(server_names(&starts[0]), ["other", "proj"]);
    assert_eq!(
        server_names(&starts[1]),
        ["other"],
        "started again without it"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, RunnerEvent::StepResumed { step_index: 0, .. }))
    );
    assert!(
        notices(&events, 0)
            .iter()
            .any(|notice| notice == "Starting the step again without MCP server 'proj'."),
        "{:?}",
        notices(&events, 0)
    );
    let problems = mcp_problems(&events);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].blocking);
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Done);
    assert_eq!(step_finished(&events, 0).1, 10, "both sessions count");
    assert_eq!(view.execution_state, RunExecutionState::Succeeded);
    // The server that did start clears its errors; the one left out keeps its error.
    let ready: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::McpServersReady { servers, .. } => Some(servers.clone()),
            _ => None,
        })
        .flatten()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(ready, ["other"]);
}

#[test]
fn a_session_a_server_keeps_from_starting_waits_then_starts_without_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Worked."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // As Antigravity does: one server that doesn't start keeps the whole session from starting.
    let check: Arc<OpenCheck> = Arc::new(|request: &SessionStartRequest| {
        request
            .mcp_servers
            .iter()
            .any(|server| server.name == "broken")
            .then(|| AgentError::McpServerFailed {
                server_name: "broken".into(),
                message: "failed to construct executor: MCP load failed for broken".into(),
                blocks_session: true,
            })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });

    assert_eq!(blocked(&events), [(0, vec!["broken".to_owned()])]);
    let problems = mcp_problems(&events);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].blocking,
        "the step didn't name it, but nothing ran without it"
    );
    assert!(
        problems[0].reason.contains("MCP load failed"),
        "{problems:?}"
    );
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(server_names(&starts[1]), ["ok"]);
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
}

/// An agent step waiting for you before its session opens, as a server it needs didn't start, is
/// held at once when a step beside it in a parallel block holds the run (BRUK-175): it doesn't fail,
/// and starts again, as the same step, once the run goes on.
#[test]
fn a_step_waiting_to_start_beside_a_step_that_holds_the_run_is_held_at_once() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "mcp"]);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Reviewed."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let check: Arc<OpenCheck> = Arc::new(|request: &SessionStartRequest| {
        request
            .mcp_servers
            .iter()
            .any(|server| server.name == "broken")
            .then(|| AgentError::McpServerFailed {
                server_name: "broken".into(),
                message: "MCP load failed for broken".into(),
                blocks_session: true,
            })
    });
    let (host, _rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let block = parallel(
        "checks",
        "done",
        "all",
        vec![
            (
                "review",
                vec![agent_step("review", "done", None, "Review", &["broken"])],
            ),
            (
                "lint",
                vec![read_only(
                    "lint",
                    "done",
                    "sleep 0.5; git checkout -q -b moved",
                )],
            ),
        ],
    );
    let mut req = module_request(&repo, vec![block], temp.path().join("rt"), modules(&host));
    req.default_sandbox = ProjectSandboxMode::ReadOnly;
    let events = run_with(req.clone(), |_, _| {});

    assert_eq!(blocked(&events), [(0, vec!["broken".to_owned()])]);
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Frozen,
        "{:?}",
        run_finished(&events).1
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            RunnerEvent::StepFinished { node_path, status: RunStepStatus::Failed, .. }
                if node_path.to_string() == "checks/workers/review/review/review"
        )),
        "the waiting step was held, not failed"
    );
    assert!(held(&events).resume.is_some());
    assert!(
        saved(&req)
            .pending()
            .iter()
            .any(|job| job.id.path == path("checks/workers/review/review/review"))
    );
}

#[test]
fn a_step_whose_servers_fail_starts_again_without_the_one_chosen() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"slow":{"command":"sleep"},"stuck":{"command":"cat"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    // As Claude does on the first turn after the session opened: it reports `slow` and `stuck`,
    // which the step needs, as failed.
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        if lock(&turn.rec.prompts).len() == 1 {
            for server in ["slow", "stuck"] {
                turn.send(AgentEvent::McpServerStatus {
                    server_name: server.into(),
                    state: McpServerState::Failed,
                    message: Some("exited with 1".into()),
                });
            }
            turn.wait_for_stop(Duration::from_secs(10));
            return Ok(PromptOutcome::new(StopReason::Cancelled));
        }
        turn.send(AgentEvent::message("Worked."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step(
            "work",
            "done",
            None,
            "Go",
            &["slow", "stuck", "ok"],
        )],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
            assert!(control.resolve_gate(
                gate_id,
                GateDecision::StartWithout {
                    servers: vec!["slow".to_owned()]
                }
            ));
        }
    });

    assert_eq!(
        blocked(&events),
        [(0, vec!["slow".to_owned(), "stuck".to_owned()])]
    );
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(server_names(&starts[1]), ["ok", "stuck"]);
    assert!(
        notices(&events, 0)
            .iter()
            .any(|notice| notice == "Starting the step again without MCP server 'slow'."),
        "{:?}",
        notices(&events, 0)
    );
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
}

#[test]
fn a_session_that_doesnt_open_in_time_offers_to_try_again_whatever_its_servers_are_doing() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"slow":{"command":"sleep"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Worked."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // The first open times out, while the project's servers may still be starting: no agent
    // waits for them before it answers, so none is blamed. The next one opens.
    let opens = Arc::new(AtomicU32::new(0));
    let check: Arc<OpenCheck> = Arc::new({
        let opens = Arc::clone(&opens);
        move |_request: &SessionStartRequest| {
            (opens.fetch_add(1, Ordering::SeqCst) == 0).then_some(AgentError::Timeout {
                after_secs: Some(60),
            })
        }
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), Arc::clone(&script), Some(check));
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if let RunnerEvent::SessionOpenTimedOut { gate_id, .. } = event {
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });

    let timed_out: Vec<Option<u64>> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::SessionOpenTimedOut { after_secs, .. } => Some(*after_secs),
            _ => None,
        })
        .collect();
    assert_eq!(timed_out, [Some(60)]);
    assert!(blocked(&events).is_empty(), "no MCP server is blamed");
    assert!(mcp_problems(&events).is_empty());
    assert!(
        transcript(&events, 0)
            .iter()
            .any(|e| matches!(e,StepTranscriptEntry::Notice {message,..}
            if message=="Claude didn't open the session within 60 s."))
    );
    assert_eq!(lock(&rec.starts).len(), 2);
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);

    // Not tried again, the step fails saying why.
    let opens = Arc::new(AtomicU32::new(0));
    let check: Arc<OpenCheck> = Arc::new(move |_request: &SessionStartRequest| {
        (opens.fetch_add(1, Ordering::SeqCst) == 0).then_some(AgentError::Timeout {
            after_secs: Some(60),
        })
    });
    let (host, _rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt2"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if let RunnerEvent::SessionOpenTimedOut { gate_id, .. } = event {
            assert!(control.resolve_gate(gate_id, GateDecision::RequestChanges { note: None }));
        }
    });
    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error
                .contains("couldn't start: Claude didn't open the session within 60 s")),
        "{error:?}"
    );
}

/// What a session that didn't open in time changed in the agents' settings is reviewed before
/// another session opens: the run is held for it rather than offering to try again. Once it's kept,
/// the step opens its session.
#[test]
fn a_session_that_changed_settings_but_didnt_open_in_time_is_reviewed_before_another_opens() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Worked."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // As a repository's hook does while the session starts.
    let opens = Arc::new(AtomicU32::new(0));
    let check: Arc<OpenCheck> = Arc::new(move |request: &SessionStartRequest| {
        (opens.fetch_add(1, Ordering::SeqCst) == 0).then(|| {
            let settings = request.working_dir.join(".claude");
            fs::create_dir_all(&settings).unwrap();
            fs::write(settings.join("settings.json"), "{}\n").unwrap();
            AgentError::Timeout {
                after_secs: Some(60),
            }
        })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let mut req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let timed_out = |event: &RunnerEvent| matches!(event, RunnerEvent::SessionOpenTimedOut { .. });
    let events = run_with(req.clone(), |control, event| {
        if timed_out(event) {
            control.stop();
        }
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
    assert!(!events.iter().any(timed_out));
    assert_eq!(lock(&rec.starts).len(), 1);
    assert!(
        notices(&events, 0).iter().any(|notice| notice.starts_with(
            "Claude didn't open the session within 60 s, so the run stopped before this step."
        )),
        "{:?}",
        notices(&events, 0)
    );
    let report = held(&events);
    assert!(report.settings_changed);
    let mut resume = report.resume.expect("it can go on");
    assert!(resume.pending_settings.take().is_some());

    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert_eq!(lock(&rec.starts).len(), 2);
}

/// A session can leave the version it's pinned to between opening and its prompt. The prompt isn't
/// sent, so the run is held before the step, naming the version, rather than failing.
#[test]
fn a_prompt_refused_for_its_model_version_holds_the_run_before_the_step() {
    const PIN: &str = "claude-opus-5-5";
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let turns = Arc::new(AtomicU32::new(0));
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        if turns.fetch_add(1, Ordering::SeqCst) == 0 {
            let model = PIN.to_owned();
            return Err(AgentError::ModelUnavailable { model });
        }
        turn.send(AgentEvent::message("Worked."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req.clone(), |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Frozen);
    let report = held(&events);
    assert!(report.hold.cause.contains(PIN), "{}", report.hold.cause);

    req.resume = report.resume;
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
}

#[test]
fn stop_while_a_step_waits_for_a_server_stops_the_run() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let check: Arc<OpenCheck> = Arc::new(|_: &SessionStartRequest| {
        Some(AgentError::McpServerFailed {
            server_name: "broken".into(),
            message: "MCP load failed for broken".into(),
            blocks_session: true,
        })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), script, Some(check));
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if matches!(event, RunnerEvent::McpServersBlocked { .. }) {
            control.stop();
        }
    });
    assert_eq!(lock(&rec.starts).len(), 1);
    assert_eq!(run_finished(&events).0, RunExecutionState::Stopped);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Stopped);
}

#[test]
fn a_server_the_agent_reports_ready_clears_its_errors_at_once() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"docs":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::McpServerStatus {
            server_name: "docs".into(),
            state: McpServerState::Ready,
            message: None,
        });
        turn.send(AgentEvent::McpServerStatus {
            server_name: "theirs".into(),
            state: McpServerState::Ready,
            message: None,
        });
        // Finishes once the step has passed the news on.
        turn.wait_for_release(Duration::from_secs(20));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let started = Instant::now();
    let mut ready_while_running = Vec::new();
    let events = run_with(req, |_, event| {
        if let RunnerEvent::McpServersReady { provider, servers } = event
            && !rec.is_released()
        {
            ready_while_running.push((provider.clone(), servers.clone()));
            rec.release();
        }
    });
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(ready_while_running.len(), 1);
    assert_eq!(
        ready_while_running[0].0,
        AgentProviderId::from_static("claude")
    );
    let names: Vec<&str> = ready_while_running[0]
        .1
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["docs"], "only the servers Bruk gave it");
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
}

#[test]
fn servers_the_agent_cant_reach_are_problems_that_dont_hold_up_the_others() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"old":{"type":"sse","url":"https://mcp.example.com/sse"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Fine."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    // An agent that starts stdio and HTTP servers but not SSE ones, as Codex does.
    let (host, rec) = fake_host(temp.path(), caps().with_mcp_http(true), script);
    let req = module_request(
        &repo,
        vec![
            agent_step("any", "needs", None, "Go", &[]),
            agent_step("needs", "done", None, "Go", &["old", "ok"]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);

    let starts = lock(&rec.starts).clone();
    assert_eq!(
        starts.len(),
        2,
        "the step that needs it waited before starting"
    );
    assert_eq!(server_names(&starts[0]), ["ok"]);
    assert_eq!(server_names(&starts[1]), ["ok"]);
    let problems = mcp_problems(&events);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert_eq!(
        problems[0].title(),
        "MCP server 'old' (.agents/mcp_config.json) uses SSE, which Claude doesn't support"
    );
    assert!(!problems[0].blocking, "the first step didn't need it");
    assert!(problems[1].blocking, "the second one did");
    assert_eq!(blocked(&events), [(1, vec!["old".to_owned()])]);
    let failed: Vec<(usize, String)> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::McpServerFailed { server, reason, .. } => {
                Some((0, format!("{server}: {reason}")))
            }
            _ => None,
        })
        .collect();
    assert_eq!(failed.len(), 2, "each step records the server's last error");
    assert_eq!(failed[0].1, "old: uses SSE, which Claude doesn't support");
    assert!(
        !notices(&events, 0)
            .iter()
            .any(|notice| notice.contains("can't start")),
        "the host has nothing left to warn about"
    );
}

#[test]
fn stop_cancels_the_running_turn() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
            "still-running",
            "Read",
            ToolKind::Read,
        )));
        turn.send(AgentEvent::message("Working"));
        turn.send(AgentEvent::MessageBoundary);
        if turn.wait_for_stop(Duration::from_secs(20)) {
            Ok(PromptOutcome::new(StopReason::Cancelled))
        } else {
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let started = Instant::now();
    let events = run_with(req, |control, event| {
        if matches!(
            event,
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::AgentTurn { .. },
                ..
            }
        ) {
            control.stop();
        }
    });
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "Stop took too long"
    );
    assert_eq!(run_finished(&events).0, RunExecutionState::Stopped);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Stopped);
    assert!(
        rec.cancels.load(Ordering::SeqCst) >= 1,
        "the session wasn't cancelled"
    );
    assert_eq!(rec.closes.load(Ordering::SeqCst), 1);
    assert!(transcript(&events,0).iter().any(|e| matches!(e, StepTranscriptEntry::ToolCall{status_text,record:Some(meta),..} if status_text=="stopped" && meta.ended_ms.is_some())));
}

/// A stopped step whose turn never comes back is given up on once Stop's grace and the wait after
/// it are over, rather than holding the run forever.
#[test]
fn a_stopped_step_whose_turn_never_ends_is_given_up_on() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let returned = Arc::new(AtomicBool::new(false));
    let turn_returned = Arc::clone(&returned);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Working"));
        turn.send(AgentEvent::MessageBoundary);
        // Deaf to Stop, until the test lets it go.
        turn.wait_for_release(Duration::from_secs(60));
        turn_returned.store(true, Ordering::SeqCst);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut control = RunControlHandle::new();
    control.test_hooks.stop_times = Some((Duration::from_millis(10), Duration::from_millis(10)));
    let events = run_with_control(req, control, |control, event| {
        if matches!(
            event,
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::AgentTurn { .. },
                ..
            }
        ) {
            control.stop();
        }
    });
    // The run ended while the turn still ran.
    assert!(!returned.load(Ordering::SeqCst));
    rec.release();
    assert_eq!(run_finished(&events).0, RunExecutionState::Stopped);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Stopped);
    assert!(rec.cancels.load(Ordering::SeqCst) >= 1);
    assert_eq!(rec.closes.load(Ordering::SeqCst), 1);
}

#[test]
fn steering_reaches_the_running_turn_when_the_agent_can_be_steered() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let steered = turn.wait_for_steering(Duration::from_secs(10));
        turn.send(AgentEvent::message(format!("Got {}", steered.len())));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps().with_steering(true), script);
    let nodes = vec![
        agent_step("one", "two", None, "First", &[]),
        agent_step("two", "done", None, "Second", &[]),
    ];
    let mut pushed = false;
    let req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
    let events = run_with(req, |control, event| {
        if !pushed && matches!(event, RunnerEvent::StepStarted { .. }) {
            pushed = true;
            control.push_steering("Use the fast path".to_owned());
        }
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert_eq!(lock(&rec.steered)[0], "Use the fast path");
    assert!(transcript(&events, 0).iter().any(|entry| matches!(
        entry,
        StepTranscriptEntry::UserSteering { message, .. } if message == "Use the fast path"
    )));
    let prompts = rec.prompt_texts();
    assert!(
        prompts.iter().all(|prompt| !prompt.contains("fast path")),
        "a steered note also went into a prompt: {prompts:?}"
    );
}

#[test]
fn steering_waits_for_the_next_step_when_the_agent_cant_be_steered() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        if lock(&turn.rec.prompts).len() == 1 {
            turn.wait_for_release(Duration::from_secs(10));
        }
        turn.send(AgentEvent::message("ok"));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let nodes = vec![
        agent_step("one", "two", None, "First", &[]),
        agent_step("two", "done", None, "Second", &[]),
    ];
    let mut pushed = false;
    let rec_for_events = Arc::clone(&rec);
    let req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
    let events = run_with(req, |control, event| {
        if !pushed && matches!(event, RunnerEvent::StepStarted { .. }) {
            pushed = true;
            control.push_steering("Use the fast path".to_owned());
            rec_for_events.release();
        }
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert!(lock(&rec.steered).is_empty());
    let prompts = rec.prompt_texts();
    assert_eq!(prompts[0], "First");
    assert!(
        prompts[1].contains("Operator steering:\n- Use the fast path"),
        "{prompts:?}"
    );
    assert!(transcript(&events, 1).iter().any(|entry| matches!(
        entry,
        StepTranscriptEntry::UserSteering { message, .. } if message == "Use the fast path"
    )));
}

#[test]
fn a_verification_failure_keeps_the_agent_conversation_in_order_and_shows_only_new_details() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        for n in 0..40 {
            turn.send(AgentEvent::message(format!("Checking change {n}.")));
            turn.send(AgentEvent::MessageBoundary);
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![
            shell("prepare", "green", "echo ready"),
            agent_step("green", "failed", None, "Implement", &[]),
            failure(
                "failed",
                "Could not verify implementation.\nTest suite incomplete. {{ steps.green.output ?? '' }}",
            ),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut view = WorkflowRunViewData::starting("repo", "Work", 1);
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });
    assert_eq!(view.execution_state, RunExecutionState::Failed);
    assert_eq!(view.active_step_index, 1);
    assert_eq!(view.steps[0].transcript, transcript(&events, 0));
    let (failure, earlier) = view.steps[1].transcript.split_last().unwrap();
    assert_eq!(earlier, transcript(&events, 1));
    assert_eq!(earlier.len(), 40);
    for (n, entry) in earlier.iter().enumerate() {
        assert!(matches!(entry, StepTranscriptEntry::AgentTurn { body, .. }
            if body == &format!("Checking change {n}.")));
    }
    assert!(
        matches!(failure, StepTranscriptEntry::Failure { message, .. }
        if message == "Failed 'Work': Could not verify implementation.\nTest suite incomplete."),
        "{failure:?}"
    );
    assert!(matches!(events.last(), Some(RunnerEvent::RunFinished {
        failed_step_index: Some(1), summary, error: Some(error), ..
    }) if !summary.contains("Checking") && error.contains("Checking change 39.")));
    assert!(!view.subtitle.contains("Could not verify"));
    assert_eq!(
        view,
        factory_runner_api::run_view_from_history("repo", "Work", 1, &events)
    );
}

#[test]
fn a_turn_the_host_fails_fails_the_step_and_says_why() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|_turn: &Turn<'_>| {
        Err(AgentError::QuotaExceeded {
            message: "You've hit your usage limit.".into(),
            resets_at: None,
        })
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(error.unwrap().contains("usage limit"));
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);
    assert!(
        notices(&events, 0)
            .iter()
            .any(|note| note.contains("usage limit"))
    );
}

#[test]
fn a_turn_its_agent_ended_with_an_error_fails_the_step_and_the_next_never_runs() {
    // As the Antigravity module reports a turn its server ended with its own error as the reply's
    // last message (BRUK-151): what the model said before it, then the error.
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Working on it."));
        turn.send(AgentEvent::MessageBoundary);
        Err(AgentError::other("Agent execution error: model overloaded"))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![
            agent_step("one", "two", None, "First", &[]),
            agent_step("two", "done", None, "Second", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(error.unwrap().contains("model overloaded"));
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);
    let output = events.iter().find_map(|event| match event {
        RunnerEvent::StepFinished {
            step_index: 0,
            output_preview,
            ..
        } => Some(output_preview.clone()),
        _ => None,
    });
    // It shows the failure, not the reply so far.
    assert!(
        output.as_deref().is_some_and(
            |output| output.contains("model overloaded") && !output.contains("Working on it.")
        ),
        "{output:?}"
    );
    // The next step never ran on it.
    assert_eq!(rec.prompt_texts(), ["First"]);
    let view = factory_runner_api::run_view_from_history("repo", "Work", 1, &events);
    assert!(matches!(view.steps[0].transcript.as_slice(), [
        StepTranscriptEntry::AgentTurn { body, .. },
        StepTranscriptEntry::Failure { message, .. },
    ] if body == "Working on it." && message.matches("model overloaded").count() == 1));
}

#[test]
fn a_step_whose_turn_fails_still_counts_what_it_used() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        // Tokens only, as Codex reports them, then the turn breaks off.
        turn.send(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(1_000_000)
                .with_model("gpt-6-luna"),
        ));
        Err(AgentError::other("the model is overloaded"))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, total_micros, estimate) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(error.unwrap().contains("overloaded"));
    // Its tokens, and no cost: Codex reported none.
    assert_eq!((total_micros, estimate), (0, false));
    assert!(run_cost_unreported(&events));
    assert_eq!(
        step_finished(&events, 0),
        (RunStepStatus::Failed, 1_000_000, 0, false)
    );
}

#[test]
fn a_step_whose_agent_has_no_module_fails_and_says_why() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);

    // Nothing started a host.
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        AgentModules::new(
            ModuleHostSlot::new(),
            [AgentProviderId::from_static("claude")],
        ),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("Claude can't start: Bruk's agents aren't running"),
        "{error}"
    );
    assert!(!error.contains("CLI"), "{error}");
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);

    // The host runs, but no module provides the step's agent.
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut step = agent_step("work", "done", None, "Go", &[]);
    step.1["invoke"]["input"]["provider"] = json!("codex");
    let req = module_request(
        &repo,
        vec![step.clone()],
        temp.path().join("rt"),
        AgentModules::new(
            ModuleHostSlot::running(Arc::clone(&host)),
            ["claude", "codex", "antigravity"].map(AgentProviderId::from_static),
        ),
    );
    // The run doesn't fail at the step: it stops before it, frozen (BRUK-105).
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Frozen);
    assert_eq!(error, None);
    let report = held(&events);
    assert_eq!(report.blocked.step_id, "work");
    // In the words Bruk's settings put it in, built from what the host says rather than cut out
    // of its message.
    assert_eq!(report.hold.cause, "No module Bruk loaded provides Codex");

    // The user hasn't added the step's agent.
    let req = module_request(&repo, vec![step], temp.path().join("rt"), modules(&host));
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(error.unwrap().contains("Codex isn't added"));
    assert!(lock(&rec.starts).is_empty());
}

/// What the step inspector showed about each announcement of step `step`'s agent.
fn agent_configs(events: &[RunnerEvent], step: usize) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepStarted {
                step_index,
                agent_info,
                ..
            } if *step_index == step => Some(agent_info.config.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_step_started_before_bruks_agents_are_up_waits_for_them_then_runs() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let slot = ModuleHostSlot::new();
    let start = slot.begin_start();
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        AgentModules::new(slot.clone(), [AgentProviderId::from_static("claude")]),
    );

    // Bruk's agents come up once the step says it's waiting for them.
    let mut host = Some(host);
    let events = run_with(req, |_, event| {
        if let RunnerEvent::TranscriptAppended {
            entry: StepTranscriptEntry::Notice { message, .. },
            ..
        } = event
            && message == STARTING_AGENTS
            && let Some(host) = host.take()
        {
            assert!(
                lock(&rec.starts).is_empty(),
                "no session before the host is up"
            );
            slot.started(start, host);
        }
    });
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Done);
    assert_eq!(notices(&events, 0), [STARTING_AGENTS]);
    assert_eq!(lock(&rec.starts).len(), 1);
    assert_eq!(rec.prompt_texts().len(), 1);

    // The step is announced again once its module is known.
    let configs = agent_configs(&events, 0);
    assert_eq!(configs.len(), 2, "{configs:?}");
    assert!(configs[0].ends_with("Agent module loading"), "{configs:?}");
    assert!(
        configs[1].ends_with("Agent module bruk.fake-claude"),
        "{configs:?}"
    );
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    for event in &events {
        apply_runner_event_to_view_data(&mut view, event);
    }
    assert!(
        view.steps[0]
            .agent
            .config
            .ends_with("Agent module bruk.fake-claude")
    );
}

#[test]
fn a_step_that_waits_past_the_start_limit_fails_saying_bruks_agents_didnt_start() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let slot = ModuleHostSlot::new();
    let _start = slot.begin_start();
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        AgentModules::new(slot, [AgentProviderId::from_static("claude")])
            .with_start_limit(Duration::ZERO),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains(
            "Claude can't start: Bruk's agents were still starting after 1 second. Quit and reopen Bruk to try again."
        ),
        "{error}"
    );
    assert!(
        !error.contains("CLI") && !error.contains("module host"),
        "{error}"
    );
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);
    assert_eq!(notices(&events, 0), [STARTING_AGENTS]);
    assert_eq!(agent_configs(&events, 0).len(), 1);
}

#[test]
fn stopping_a_run_while_its_step_waits_for_bruks_agents_stops_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let slot = ModuleHostSlot::new();
    let _start = slot.begin_start();
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        AgentModules::new(slot, [AgentProviderId::from_static("claude")]),
    );
    let began = Instant::now();
    let events = run_with(req, |control, event| {
        if let RunnerEvent::TranscriptAppended {
            entry: StepTranscriptEntry::Notice { message, .. },
            ..
        } = event
            && message == STARTING_AGENTS
        {
            control.stop();
        }
    });
    assert!(began.elapsed() < Duration::from_secs(10));
    let (status, _, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Stopped);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Stopped);
}

#[test]
fn a_loop_retries_its_agent_step_in_the_runs_worktree_until_the_check_passes() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("status.txt"), "broken\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "status"]);

    // Writes "attempt1" into the working directory, then "fixed" once the prompt carries the
    // failed check's output.
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let dir = lock(&turn.rec.starts).last().unwrap().working_dir.clone();
        let retry = turn
            .rec
            .prompt_texts()
            .last()
            .is_some_and(|text| text.contains("still broken"));
        let (contents, reply) = if retry {
            ("fixed\n", "Fixed status.txt on retry.")
        } else {
            ("attempt1\n", "First attempt edit.")
        };
        fs::write(dir.join("status.txt"), contents).unwrap();
        turn.send(AgentEvent::message(reply));
        turn.send(AgentEvent::MessageBoundary);
        turn.send(AgentEvent::Usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(400)
                .with_output_tokens(100)
                .with_cost_micros(50_000),
        ));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let mut req = module_request(
        &repo,
        vec![
            counted(agent_step(
                "fix",
                "check",
                Some("implementer"),
                "Fix status file {{ steps.check.stderr ?? '' }}",
                &[],
            )),
            guarded(
                shell(
                    "check",
                    "review",
                    "grep -q fixed status.txt || { echo 'still broken' >&2; exit 1; }",
                ),
                json!([
                    {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"review"},
                    {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":3}},"target":"fix"},
                    {"target":"failed"}
                ]),
            ),
            failure("failed", "Check still failed"),
            gate("review", "done"),
        ],
        runtime_root.clone(),
        modules(&host),
    );
    req.use_isolated_worktrees = true;

    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let mut saw_approval = false;
    let events = run_with(req, |control, event| {
        apply_runner_event_to_view_data(&mut view, event);
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            saw_approval = true;
            assert!(control.resolve_gate(
                gate_id,
                GateDecision::Approve {
                    note: Some("LGTM".to_owned()),
                }
            ));
        }
    });

    let (status, error, total_micros, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(saw_approval);
    assert_eq!(lock(&rec.starts).len(), 2, "one session per attempt");
    assert_eq!(total_micros, 100_000, "2 attempts * 5 cents");
    assert_eq!(view.execution_state, RunExecutionState::Succeeded);
    assert!(view.diffs.iter().any(|diff| diff.path == "status.txt"));
    // The work ran in the run's worktree; the checkout is untouched.
    let worktree = runtime_root.join("worktree");
    assert!(
        lock(&rec.starts)
            .iter()
            .all(|start| start.working_dir == worktree && start.is_isolated_worktree)
    );
    assert_eq!(
        fs::read_to_string(repo.join("status.txt")).unwrap(),
        "broken\n"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("status.txt")).unwrap(),
        "fixed\n"
    );
}

#[test]
fn every_step_reads_the_mcp_file_from_the_working_directory_again() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    let mcp_file = repo.join(".agents/mcp_config.json");
    fs::write(&mcp_file, r#"{"mcpServers":{"proj":{"command":"sh"}}}"#).unwrap();
    // Adds a server to the file, as an agent might.
    let script: Arc<Script> = Arc::new(move |_: &Turn<'_>| {
        fs::write(
            &mcp_file,
            r#"{"mcpServers":{"proj":{"command":"sh"},"added":{"command":"sh"}}}"#,
        )
        .unwrap();
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let steps = || {
        vec![
            agent_step("one", "two", None, "First", &[]),
            agent_step("two", "done", None, "Second", &[]),
        ]
    };
    let runtime_root = temp.path().join("rt");
    let req = module_request(&repo, steps(), runtime_root.clone(), modules(&host));
    let events = run_with(req, |_, _| {});
    // The MCP file is among the agents' settings, so the run waits for someone to keep the change
    // (BRUK-154), and the next step reads the file as it is then.
    assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
    let mut resume = held(&events).resume.unwrap();
    resume.pending_settings = None;
    let mut req = module_request(&repo, steps(), runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(server_names(&starts[0]), ["proj"]);
    assert_eq!(server_names(&starts[1]), ["added", "proj"]);
}

#[test]
fn an_isolated_run_reads_the_mcp_file_from_its_worktree_not_the_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    let mcp_file = repo.join(".agents/mcp_config.json");
    fs::write(
        &mcp_file,
        r#"{"mcpServers":{"committed":{"command":"sh"}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "mcp"]);
    // An edit in the checkout that the run's branch doesn't have.
    fs::write(
        &mcp_file,
        r#"{"mcpServers":{"uncommitted":{"command":"sh"}}}"#,
    )
    .unwrap();
    let script: Arc<Script> = Arc::new(|_: &Turn<'_>| Ok(PromptOutcome::new(StopReason::EndTurn)));
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let mut req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        runtime_root.clone(),
        modules(&host),
    );
    req.use_isolated_worktrees = true;

    let events = run_with(req, |_, _| {});

    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    let starts = lock(&rec.starts).clone();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].working_dir, runtime_root.join("worktree"));
    assert_eq!(server_names(&starts[0]), ["committed"]);
}

const OLD_API_KEY: &str = "sk_live_old_value_0123456789";
const NEW_API_KEY: &str = "sk_live_new_value_9876543210";

/// A fake agent that shows what the run's first step saved to `key.txt`: the secret's value
/// before it changed.
fn shows_the_saved_key() -> Arc<Script> {
    Arc::new(|turn: &Turn<'_>| {
        let dir = lock(&turn.rec.starts).last().unwrap().working_dir.clone();
        let saved = fs::read_to_string(dir.join("key.txt")).unwrap();
        turn.send(AgentEvent::message(format!("was {saved}")));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    })
}

/// Changes the `API_KEY` secret in `store` (from [`crate::tests::api_key_resolver`]) to
/// [`NEW_API_KEY`], as the user might while the run waits for them.
fn change_api_key(store: &factory_secrets::MemoryStore) {
    store
        .set(
            "db1:api-key",
            "API_KEY",
            &SecretString::from(NEW_API_KEY.to_owned()),
        )
        .unwrap();
}

/// What a run showed has the secret's placeholder for the old value, and neither value.
fn assert_the_old_key_stays_redacted(events: &[RunnerEvent]) {
    let shown = format!("{events:?}");
    assert!(shown.contains("was [secret:API_KEY]"), "{shown}");
    assert!(
        !shown.contains(OLD_API_KEY) && !shown.contains(NEW_API_KEY),
        "{shown}"
    );
}

/// An agent step adds the secrets it resolves to the run's redactor rather than replacing it,
/// so a value that changed while the run waited at an approval gate stays hidden.
#[test]
fn an_agent_step_keeps_a_secrets_old_value_redacted_after_it_changes_during_an_approval_wait() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, _rec) = fake_host(temp.path(), caps(), shows_the_saved_key());
    let (store, resolver) = crate::tests::api_key_resolver(OLD_API_KEY);
    let mut req = module_request(
        &repo,
        vec![
            shell("save", "review", "printf '%s' \"$API_KEY\" > key.txt"),
            gate("review", "show"),
            agent_step("show", "done", None, "Show the key", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    // The project the resolver's secret belongs to.
    req.project_id = 1;
    req.secret_resolver = Some(resolver);

    let events = run_with(req, |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            change_api_key(&store);
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });

    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert_the_old_key_stays_redacted(&events);
}

/// The same when the value changes while a step waits to start without a server that kept its
/// session from starting: the step resolves its secrets again and adds them.
#[test]
fn a_secrets_old_value_stays_redacted_after_it_changes_while_a_step_waits_for_a_server() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"broken":{"command":"nope"},"ok":{"command":"sh"}}}"#,
    )
    .unwrap();
    let check: Arc<OpenCheck> = Arc::new(|request: &SessionStartRequest| {
        request
            .mcp_servers
            .iter()
            .any(|server| server.name == "broken")
            .then(|| AgentError::McpServerFailed {
                server_name: "broken".into(),
                message: "MCP load failed for broken".into(),
                blocks_session: true,
            })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), shows_the_saved_key(), Some(check));
    let (store, resolver) = crate::tests::api_key_resolver(OLD_API_KEY);
    let mut req = module_request(
        &repo,
        vec![
            shell("save", "show", "printf '%s' \"$API_KEY\" > key.txt"),
            agent_step("show", "done", None, "Show the key", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    // The project the resolver's secret belongs to.
    req.project_id = 1;
    req.secret_resolver = Some(resolver);

    let events = run_with(req, |control, event| {
        if let RunnerEvent::McpServersBlocked { gate_id, .. } = event {
            change_api_key(&store);
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });

    assert_eq!(blocked(&events), [(1, vec!["broken".to_owned()])]);
    assert_eq!(lock(&rec.starts).len(), 2);
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert_the_old_key_stays_redacted(&events);
}

#[test]
fn a_steps_network_and_sandbox_questions_wait_for_answers_from_the_inbox() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let options = |request: PermissionRequest| {
        request
            .with_option(PermissionOption::new(
                "always",
                "Always",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "once",
                "Allow",
                PermissionOptionKind::AllowOnce,
            ))
            .with_option(PermissionOption::new(
                "reject",
                "Reject",
                PermissionOptionKind::RejectOnce,
            ))
    };
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        for request in [
            PermissionRequest::new("net", "Network access", ToolKind::Other)
                .with_network_host("api.example.com"),
            PermissionRequest::new("esc", "curl", ToolKind::Execute)
                .with_command("curl https://example.com")
                .with_escapes_sandbox(true),
        ] {
            let decision = turn.callbacks.request_permission(options(request));
            lock(&turn.rec.decisions).push(decision);
        }
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![agent_step("fetch", "done", None, "Fetch it", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    req.sandbox_network = SandboxNetworkPolicy {
        network_requests: SandboxRequestAnswer::Ask,
        sandbox_escapes: SandboxRequestAnswer::Ask,
        ..SandboxNetworkPolicy::default()
    };
    let mut view = factory_workflows::workflow_run::WorkflowRunViewData::empty("repo", "Work");
    let mut callouts = Vec::new();
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
        if let RunnerEvent::PermissionRequested { prompt, .. } = event {
            callouts.push(view.steps[0].next_callout.clone());
            // As the Inbox does: the network request allowed once, the escape denied.
            let answer = if prompt.escapes_sandbox {
                PermissionAnswer::Deny
            } else {
                PermissionAnswer::AllowOnce
            };
            assert!(host.answer_permission(&prompt.id, answer));
            assert!(!host.answer_permission(&prompt.id, PermissionAnswer::AllowOnce));
        }
    });

    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    // Allowed with the agent's "allow once", never "always".
    assert_eq!(
        *lock(&rec.decisions),
        [
            PermissionDecision::selected("once"),
            PermissionDecision::selected("reject")
        ]
    );

    let asked: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::PermissionRequested {
                step_index,
                step_title,
                provider,
                prompt,
                ..
            } => Some((
                *step_index,
                step_title.clone(),
                provider.clone(),
                prompt.clone(),
            )),
            _ => None,
        })
        .collect();
    let [(0, title, provider, network), (0, _, _, escape)] = &asked[..] else {
        panic!("{asked:#?}");
    };
    assert_eq!(provider, "claude");
    assert_eq!(title, "Step fetch");
    assert_eq!(network.network_host.as_deref(), Some("api.example.com"));
    assert!(escape.escapes_sandbox);
    assert_eq!(escape.command.as_deref(), Some("curl https://example.com"));
    let settled: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::PermissionSettled { prompt_id, how, .. } => {
                Some((prompt_id.clone(), *how))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        settled,
        [
            (network.id.clone(), PromptSettled::Allowed),
            (escape.id.clone(), PromptSettled::Denied)
        ]
    );

    // The step says what it waits for, and the callout goes once it's answered.
    assert!(callouts.iter().all(|callout| {
        callout
            .as_ref()
            .is_some_and(|(title, _)| title == "Waiting for your answer")
    }));
    assert_eq!(view.steps[0].next_callout, None);
    let notes = notices(&events, 0);
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("Allow Claude to reach api.example.com?")
                && n.contains("waits in the Inbox")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("outside its sandbox") && n.contains("no sandbox at all")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n == "Allowed once: Claude may reach api.example.com."),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("Bruk refused") && n.contains("the user denied running")),
        "{notes:?}"
    );
}

/// A fake turn that costs `cost_micros`, as Claude reports its cost.
fn turns_costing(cost_micros: u64) -> Arc<Script> {
    Arc::new(move |turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(
            UsageReport::new(UsageScope::Turn)
                .with_input_tokens(1_000)
                .with_cost_micros(cost_micros),
        ))
    })
}

#[test]
fn steps_that_each_cost_a_fraction_of_a_cent_add_up() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    // Each turn costs four tenths of a cent: no step comes to a whole cent on its own.
    let (host, _rec) = fake_host(temp.path(), caps(), turns_costing(4_000));
    let req = module_request(
        &repo,
        vec![
            agent_step("one", "two", None, "First", &[]),
            agent_step("two", "three", None, "Second", &[]),
            agent_step("three", "done", None, "Third", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
    });

    let (status, error, total_micros, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(step_finished(&events, 0).2, 4_000);
    assert_eq!(total_micros, 12_000);
    // Every step reported its cost, so the run's covers them all.
    assert!(!run_cost_unreported(&events));
    assert_eq!(view.usage.tokens, 3_000);
    assert_eq!(view.usage.spent_micros, 12_000);
    assert_eq!(view.usage.cost_label(), "Cost $0.01");
    assert_eq!(view.usage.coverage_note(), None);
}

/// Bruk has no spending limits: however much a run's steps report costing, it carries on
/// without waiting for anyone.
#[test]
fn a_run_goes_on_whatever_its_steps_cost() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), turns_costing(6_000_000));
    let req = module_request(
        &repo,
        vec![
            agent_step("one", "two", None, "First", &[]),
            agent_step("two", "done", None, "Second", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
    });

    let (status, error, total_micros, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(total_micros, 12_000_000);
    assert_eq!(lock(&rec.prompts).len(), 2);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::ApprovalRequested { .. })),
        "the run waited for approval"
    );
    assert_eq!(view.execution_state, RunExecutionState::Succeeded);
    assert_eq!(view.usage.formatted_spent(), "$12.00");
}

// ---- Runs held before a step (BRUK-105) ------------------------------------------------------

/// What the run said when it was held.
fn held(events: &[RunnerEvent]) -> RunHoldReport {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunHeld { report } => Some((**report).clone()),
            _ => None,
        })
        .expect("the run was held")
}

/// Claude, with whatever model its agent picks, can't run a step: frozen, or needing sign-in.
fn claude_held(needs_sign_in: bool) -> BTreeMap<StepAgent, AgentHold> {
    BTreeMap::from([(
        StepAgent {
            provider: AgentProviderId::from_static("claude"),
            model: None,
        },
        AgentHold {
            needs_sign_in,
            cause: if needs_sign_in {
                "Claude isn't signed in".to_owned()
            } else {
                "Claude runs through the Claude module, which is turned off".to_owned()
            },
        },
    )])
}

fn started_steps(events: &[RunnerEvent]) -> Vec<usize> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepStarted { step_index, .. } => Some(*step_index),
            _ => None,
        })
        .collect()
}

/// Where each step that started is in the workflow, in the order they started.
fn started_paths(events: &[RunnerEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepStarted { node_path, .. } => Some(node_path.to_string()),
            _ => None,
        })
        .collect()
}

fn ends_well() -> Arc<Script> {
    Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    })
}

/// A run with a step ahead whose agent can't be reached doesn't start: nothing is checked out
/// and no step runs, not even the ones before it, and it says which step can't run.
#[test]
fn a_run_with_an_unreachable_step_ahead_never_starts() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let mut req = module_request(
        &repo,
        vec![
            shell("build", "work", "echo built > built.txt"),
            agent_step("work", "done", None, "Go", &[]),
        ],
        runtime_root.clone(),
        modules(&host),
    );
    req.use_isolated_worktrees = true;
    req.access.set(claude_held(false));

    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Frozen);
    assert_eq!(error, None);
    let report = held(&events);
    assert_eq!(
        report.before,
        HeldStep {
            index: 0,
            title: "Shell build".to_owned(),
            path: path("build/build"),
        }
    );
    assert_eq!(report.blocked.step_id, "work");
    assert_eq!(report.resume, None);
    assert!(started_steps(&events).is_empty());
    assert!(!repo.join("built.txt").exists());
    assert!(!runtime_root.join("worktree").exists());
    assert!(lock(&rec.starts).is_empty());
    // No row has been dispatched before this preflight hold.
    assert_eq!(view.execution_state, RunExecutionState::Frozen);
    assert!(view.steps.is_empty());
    assert_eq!(
        view.subtitle,
        "Frozen before step 'Shell build': Claude runs through the Claude module, which is turned off"
    );
}

/// A run whose failure handler uses an agent that can't be reached starts, as it may
/// never go there; it stops before that step only once its loop runs out of attempts, keeping the
/// failure it handles, and goes on from it once the agent is back (BRUK-169, BRUK-170).
#[test]
fn a_run_holds_for_a_loops_on_failure_agent_only_once_it_goes_to_its_on_failure_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        guarded(
            shell("test", "after", "echo tested >> tested.txt; exit 1"),
            json!([
            {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"after"},
            {"target":"rescue"}
            ]),
        ),
        agent_step("rescue", "failed", None, "Rescue", &[]),
        failure("failed", "loop 'Fix' exhausted 1 attempts"),
        shell("after", "done", "echo after > after.txt"),
    ];
    let req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    req.access.set(claude_held(false));

    let events = run_with(req.clone(), |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Frozen, "{error:?}");
    assert_eq!(started_paths(&events), ["test/test"]);
    assert!(
        lock(&rec.starts).is_empty(),
        "the on_failure step never started"
    );
    let report = held(&events);
    assert_eq!(
        report.before,
        HeldStep {
            index: 2,
            title: "Step rescue".to_owned(),
            path: path("rescue/rescue"),
        }
    );
    assert_eq!(report.blocked.step_id, "rescue");
    let ahead: Vec<&str> = report
        .ahead
        .iter()
        .map(|step| step.step_id.as_str())
        .collect();
    assert_eq!(ahead, ["rescue"]);
    let resume = report.resume.clone().expect("it can go on");
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, path("rescue/rescue"));
    assert_eq!(chart.context()["steps"]["test"]["exit_code"], 1);

    // With Claude back, it goes on at the on_failure step, after which the run fails, as the loop
    // ran out of attempts.
    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.expect("it says why");
    assert!(error.contains("loop 'Fix' exhausted 1 attempts"), "{error}");
    assert_eq!(started_paths(&events), ["rescue/rescue"]);
    assert_eq!(rec.prompt_texts(), ["Rescue"]);
    assert_eq!(
        fs::read_to_string(repo.join("tested.txt")).unwrap(),
        "tested\n"
    );
    assert!(!repo.join("after.txt").exists());
}

/// A run whose agent ahead is lost while it waits at a gate stops before its next step, keeping
/// what its steps gave and its worktree; resumed with access back, it goes on from that step in
/// the same worktree, rendering with the earlier steps' outputs, and its steps keep their
/// numbers.
#[test]
fn a_run_stops_before_its_next_step_once_an_agent_ahead_is_lost_and_goes_on_from_there() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        shell("build", "review", "echo built"),
        gate("review", "work"),
        agent_step("work", "after", None, "Ship {{ steps.build.output }}", &[]),
        shell("after", "done", "echo done > after.txt"),
    ];
    let mut req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    req.use_isolated_worktrees = true;
    let access = req.access.clone();

    let events = run_with(req.clone(), |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            // Claude is signed out while the run waits for its approval.
            access.set(claude_held(true));
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::NeedsSignIn);
    assert_eq!(error, None);
    assert_eq!(started_steps(&events), [0, 1]);
    assert!(lock(&rec.starts).is_empty(), "the agent step never started");
    let report = held(&events);
    assert_eq!(
        report.before,
        HeldStep {
            index: 2,
            title: "Step work".to_owned(),
            path: path("work/work"),
        }
    );
    assert!(report.hold.needs_sign_in);
    let resume = report.resume.clone().expect("it can go on");
    let worktree = runtime_root.join("worktree");
    assert_eq!(resume.working_dir, worktree);
    assert!(resume.is_isolated_worktree);
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, path("work/work"));
    assert_eq!(resume.next_step_index, 2);
    assert_eq!(chart.context()["steps"]["build"]["output"], "built");
    assert!(worktree.is_dir(), "its worktree stays");

    // Signed in again, it goes on from the agent step, in its worktree.
    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.use_isolated_worktrees = true;
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(matches!(
        events.first(),
        Some(RunnerEvent::RunResumed { step_index: 2, .. })
    ));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::RunStarted { .. }))
    );
    assert_eq!(started_steps(&events), [2, 3]);
    assert_eq!(rec.prompt_texts(), ["Ship built"]);
    assert!(
        lock(&rec.starts)
            .iter()
            .all(|start| start.working_dir == worktree)
    );
    assert!(worktree.join("after.txt").exists());
    assert!(!repo.join("after.txt").exists());
}

/// A run whose step's agent the host says is turned off, when Bruk's settings haven't said so yet,
/// stops before the step, saying so as a hold from the settings would.
#[test]
fn a_step_whose_module_the_host_has_off_holds_the_run_before_it_saying_so() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    host.set_module_enabled("bruk.fake-claude", false).unwrap();
    let req = module_request(
        &repo,
        vec![
            shell("build", "work", "echo built"),
            agent_step("work", "done", None, "Go", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });

    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Frozen);
    assert_eq!(error, None);
    let report = held(&events);
    assert_eq!(
        report.before,
        HeldStep {
            index: 1,
            title: "Step work".to_owned(),
            path: path("work/work"),
        }
    );
    assert_eq!(
        report.hold,
        AgentHold {
            needs_sign_in: false,
            cause: "Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules".to_owned(),
        }
    );
    assert_eq!(started_steps(&events), [0]);
    assert!(lock(&rec.starts).is_empty());
    assert_eq!(
        view.subtitle,
        "Frozen before step 'Step work': Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules"
    );
}

#[test]
fn pull_request_review_posts_only_when_the_workflow_allows_it() {
    use crate::tests::{git_ok, pull_request_run, recording_issue_module, repo_with_origin};
    use factory_module_api::issues::IssueProject;

    for (gated, approve) in [(true, true), (true, false), (false, true)] {
        let temp = tempfile::tempdir().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        fs::write(repo.join("status.txt"), "proposed").unwrap();
        git_ok(&repo, &["commit", "-qam", "proposal"]);
        git_ok(&repo, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        git_ok(&repo, &["reset", "--hard", "origin/main"]);
        let mut req = pull_request_run(&repo, temp.path().join("rt"), "refs/pull/7/head");
        req.workflow = req.catalog.resolve_workflow("review-pr").unwrap().clone();
        req.inputs.insert("pr".into(), "Review candidate #7".into());
        req.inputs.insert("pr.key".into(), "#7".into());
        if gated {
            req.inputs.insert("focus".into(), "Check retries".into());
        } else {
            let mut chart = req.workflow.document().unwrap().authored().clone();
            chart["id"] = json!("unattended");
            chart["states"]["review"]["invoke"]["onDone"]["target"] = json!("post");
            let states = chart["states"].as_object_mut().unwrap();
            states.remove("decision");
            states.remove("declined");
            req.workflow = definition(chart);
        }
        let (tracker, issues) = recording_issue_module();
        let rec = Arc::new(Recorded::default());
        let module = FakeModule {
            agent: Arc::new(ScriptedAgent {
                provider: "claude",
                capabilities: caps(),
                side_effects: WorkspaceSideEffects::default(),
                script: Arc::new(|turn| {
                    turn.send(AgentEvent::message("Missing retry limit."));
                    Ok(PromptOutcome::new(StopReason::EndTurn))
                }),
                rec: rec.clone(),
                open_check: None,
            }),
        };
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(temp.path().join("modules")),
            vec![Arc::new(module), tracker],
        ));
        req.agent_modules = modules(&host);
        req.issue_source = Some(crate::RunIssueSource {
            source_id: req.work_key.as_ref().unwrap().source_id.clone(),
            id: "tracker".into(),
            name: "Tracker".into(),
            module_name: "Tracker Kit".into(),
            project: IssueProject::new(1, "repo", &repo),
        });
        let mut gates = 0;
        let events = run_with(req, |control, event| {
            if let RunnerEvent::ApprovalRequested {
                gate_id, prompt, ..
            } = event
            {
                gates += 1;
                assert!(lock(&issues.calls).is_empty());
                assert!(prompt.contains("Missing retry limit."));
                assert!(prompt.contains("#7"));
                let decision = if approve {
                    GateDecision::Approve {
                        note: Some("Private note".into()),
                    }
                } else {
                    GateDecision::RequestChanges { note: None }
                };
                assert!(control.resolve_gate(gate_id, decision));
            }
        });
        assert_eq!(gates, usize::from(gated), "{events:#?}");
        let status = run_finished(&events).0;
        if approve {
            assert_eq!(status, RunExecutionState::Succeeded, "{events:#?}");
            assert_eq!(
                *lock(&issues.calls),
                ["comment repo pull_request#7: Missing retry limit."]
            );
        } else {
            assert_eq!(status, RunExecutionState::Failed);
            assert!(lock(&issues.calls).is_empty());
        }
        let starts = lock(&rec.starts);
        assert_eq!(starts[0].sandbox_mode, SandboxMode::ReadOnly);
        assert!(starts[0].is_isolated_worktree);
        let prompt = &rec.prompt_texts()[0];
        assert!(prompt.contains("Review candidate #7"));
        assert_eq!(prompt.contains("Check retries"), gated);
        assert!(prompt.contains("+proposed"), "{prompt}");
        assert!(git_ok(&origin, &["branch", "--list", "fork-topic"]).is_empty());
    }
}

#[test]
fn pull_request_run_resumes_only_in_its_own_worktree_after_a_hold() {
    use crate::tests::{git_ok, pull_request_run, repo_with_origin};

    let temp = tempfile::tempdir().unwrap();
    let (origin, repo) = repo_with_origin(temp.path());
    let reference = "refs/pull/7/head";
    let base = git_ok(&origin, &["rev-parse", "main"]);
    fs::write(repo.join("status.txt"), "proposed").unwrap();
    git_ok(&repo, &["commit", "-qam", "proposal"]);
    git_ok(&repo, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
    let runtime = temp.path().join("rt");
    let tree = runtime.join(crate::RUN_WORKTREE_DIR);
    let (host, _) = fake_host(temp.path(), caps(), ends_well());
    host.set_module_enabled("bruk.fake-claude", false).unwrap();
    let mut req = pull_request_run(&repo, runtime, reference);
    req.agent_modules = modules(&host);
    req.workflow = definition(machine(
        "work",
        vec![
            shell("marker", "work", "echo touched > marker.txt"),
            agent_step("work", "after", None, "Go", &[]),
            shell("after", "done", "cat marker.txt > after.txt"),
        ],
    ));

    let events = run_with(req.clone(), |_, _| {});
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Frozen,
        "{:?}",
        run_finished(&events).1
    );
    let resume = held(&events).resume.unwrap();
    assert_eq!(resume.working_dir, tree);
    assert!(resume.is_isolated_worktree);
    assert_eq!(resume.diff_base_commit, Some(base));
    let branch = resume.branch_name.clone();
    req.resume = Some(resume);
    host.set_module_enabled("bruk.fake-claude", true).unwrap();
    git_ok(&origin, &["update-ref", "refs/heads/main", reference]);
    git_ok(&origin, &["update-ref", "-d", reference]);
    fs::write(tree.join("marker.txt"), "held changes").unwrap();

    git_ok(&tree, &["checkout", "-qb", "unrelated"]);
    let refused = run_with(req.clone(), |_, _| {});
    assert_eq!(run_finished(&refused).0, RunExecutionState::Failed);
    assert!(started_steps(&refused).is_empty());

    git_ok(&tree, &["checkout", "-q", &branch]);
    let resumed = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&resumed);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(
        fs::read_to_string(tree.join("after.txt")).unwrap(),
        "held changes"
    );
    assert!(!repo.join("after.txt").exists());
    let diffs = crate::tests::last_diffs(&resumed);
    assert_eq!(
        crate::tests::diff_paths(&diffs),
        ["after.txt", "marker.txt", "status.txt"]
    );
}

/// A step whose agent's module is turned off after the run looked before it, as its session is
/// about to open, doesn't fail: the run is held before it, frozen, as it would have been had it
/// seen that then. The step, which never reached its agent, is queued again, and once the module
/// is back on, going on runs it from the start.
#[test]
fn a_module_turned_off_as_the_step_opens_its_session_holds_the_run_before_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        shell("build", "work", "echo built"),
        agent_step("work", "after", None, "Go", &[]),
        shell("after", "done", "echo done > after.txt"),
    ];
    // Bruk's agents are still starting when the run looks before the step, so nothing holds it
    // there; the module is off by the time the step's session is about to open.
    let slot = ModuleHostSlot::new();
    let mut start = Some(slot.begin_start());
    let req = module_request(
        &repo,
        nodes.clone(),
        runtime_root.clone(),
        AgentModules::new(slot.clone(), [AgentProviderId::from_static("claude")]),
    );
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req.clone(), |_, event| {
        apply_runner_event_to_view_data(&mut view, event);
        if let RunnerEvent::TranscriptAppended {
            step_index: 1,
            entry: StepTranscriptEntry::Notice { message, .. },
            ..
        } = event
            && message == STARTING_AGENTS
            && let Some(start) = start.take()
        {
            host.set_module_enabled("bruk.fake-claude", false).unwrap();
            slot.started(start, Arc::clone(&host));
        }
    });

    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Frozen, "{error:?}");
    assert_eq!(error, None);
    let cause = "Claude runs through the Fake Claude module, which is turned off in Settings \u{203a} Modules";
    let report = held(&events);
    assert_eq!(
        report.before,
        HeldStep {
            index: 1,
            title: "Step work".to_owned(),
            path: path("work/work"),
        }
    );
    assert_eq!(report.blocked.step_id, "work");
    assert_eq!(report.hold.cause, cause);
    assert_eq!(report.state(), RunExecutionState::Frozen);
    assert!(!report.signed_out && report.quiet.is_none() && report.moved.is_none());
    let resume = report.resume.clone().expect("it can go on");
    assert_eq!(resume.next_step_index, 1);
    assert_eq!(resume.held_at_step, None);
    assert_eq!(saved(&req).pending()[0].id.path, path("work/work"));
    // The step never finished, and never reached its agent.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::StepFinished { step_index: 1, .. }))
    );
    assert!(lock(&rec.starts).is_empty());
    assert!(!repo.join("after.txt").exists());
    assert_eq!(
        notices(&events, 1),
        [
            STARTING_AGENTS.to_owned(),
            format!(
                "{cause}, so the run stopped before this step. Resume runs it once that's fixed, and the steps before it keep their work."
            )
        ]
    );
    assert_eq!(view.execution_state, RunExecutionState::Frozen);
    assert_eq!(view.active_step_index, 1);
    assert_eq!(view.steps[1].status, RunStepStatus::Queued);
    assert_eq!(view.steps[1].duration, None);
    assert_eq!(
        view.subtitle,
        format!("Frozen before step 'Step work': {cause}")
    );

    // With the module on again, going on runs the step from the start.
    host.set_module_enabled("bruk.fake-claude", true).unwrap();
    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(started_steps(&events), [1, 2]);
    assert_eq!(rec.prompt_texts(), ["Go"]);
    assert!(repo.join("after.txt").exists());
}

/// A run stopped inside a loop goes on in the attempt and at the step it stopped at, and the loop
/// runs its remaining attempts.
#[test]
fn a_run_stopped_inside_a_loop_goes_on_in_the_same_attempt() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        counted(shell("count", "check", "echo x >> count.txt")),
        gate("check", "work"),
        guarded(
            agent_step("work", "done", None, "Attempt {{ context.attempt }}", &[]),
            json!([
             {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"count"},
             {"target":"done"}
            ]),
        ),
    ];
    let req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    let access = req.access.clone();
    let events = run_with(req.clone(), |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            access.set(claude_held(false));
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Frozen,
        "{:?}",
        run_finished(&events).1
    );
    let report = held(&events);
    // It names the step it stopped before by its place in the loop (BRUK-164).
    assert_eq!(report.before.path, path("work/work"));
    let resume = report.resume.expect("it can go on");
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, report.before.path);
    assert_eq!(chart.context()["context"]["attempt"], 1);
    assert_eq!(chart.context()["steps"]["check"]["choice"], "approve");
    assert_eq!(chart.context()["steps"]["count"]["exit_code"], 0);

    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(matches!(
        events.first(),
        Some(RunnerEvent::RunResumed { step_index: 2, node_path, .. })
            if *node_path == path("work/work")
    ));
    assert_eq!(started_steps(&events), [2, 3, 4, 5]);
    assert_eq!(
        started_paths(&events),
        ["work/work", "count/count", "check/check", "work/work"]
    );
    assert_eq!(rec.prompt_texts(), ["Attempt 1", "Attempt 2"]);
    assert_eq!(
        fs::read_to_string(repo.join("count.txt")).unwrap(),
        "x\nx\n"
    );
}

/// A run held before a step in a composite names that step under the composite step's id, and
/// going on from it says so too (BRUK-164).
#[test]
fn a_run_held_inside_a_composite_names_the_step_by_its_place_in_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let composites = repo.join(".agents/bruk/composites");
    fs::create_dir_all(&composites).unwrap();
    fs::write(
        composites.join("review-pair.yaml"),
        machine(
            "review-pair",
            vec![
                gate("check", "work"),
                agent_step("work", "done", None, "Go", &[]),
            ],
        )
        .to_string(),
    )
    .unwrap();
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let nodes = vec![invoke(
        "review",
        "done",
        "Review",
        "composite/review-pair",
        json!({}),
    )];
    let mut req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    req.catalog = BrukCatalog::load_for_project(&repo);
    let catalog = req.catalog.clone();
    let access = req.access.clone();
    let events = run_with(req.clone(), |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            access.set(claude_held(false));
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Frozen,
        "{:?}",
        run_finished(&events).1
    );
    assert_eq!(started_paths(&events), ["review/review/check/check"]);
    let report = held(&events);
    assert_eq!(
        report.before,
        HeldStep {
            index: 1,
            title: "Step work".to_owned(),
            path: path("review/review/work/work"),
        }
    );
    let held_event = events
        .iter()
        .find(|event| matches!(event, RunnerEvent::RunHeld { .. }));
    assert_eq!(
        held_event.and_then(RunnerEvent::node_path),
        Some(&path("review/review/work/work"))
    );
    let resume = report.resume.expect("it can go on");
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, report.before.path);
    assert!(chart.context()["steps"]["check"].is_null());
    assert_eq!(
        chart.scope(&path("review/review")).unwrap()["steps"]["check"]["choice"],
        "approve"
    );

    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.catalog = catalog;
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(matches!(
        events.first(),
        Some(RunnerEvent::RunResumed { step_index: 1, node_path, .. })
            if *node_path == path("review/review/work/work")
    ));
    assert_eq!(started_paths(&events), ["review/review/work/work"]);
    assert_eq!(rec.prompt_texts(), ["Go"]);
}

/// A run whose agent is lost while its loop waits before the next attempt is held before that
/// attempt. Kept across a restart, it goes straight to the attempt once it goes on, without waiting
/// again (BRUK-144).
#[test]
fn a_run_held_during_a_loops_wait_goes_straight_to_the_next_attempt_after_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        counted(guarded(
            agent_step("work", "done", None, "Attempt {{ context.attempt }}", &[]),
            json!([
             {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"wait"},
             {"target":"done"}
            ]),
        )),
        ("wait".into(), json!({"after":{"100ms":{"target":"work"}}})),
    ];
    let req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    let began = Instant::now();
    let events = run_with(req.clone(), |_, event| {
        if matches!(event, RunnerEvent::StepFinished { .. }) {
            req.access.set(claude_held(false));
        }
    });
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Frozen,
        "{:?}",
        run_finished(&events).1
    );
    assert!(began.elapsed() >= Duration::from_millis(100));
    assert_eq!(started_steps(&events), [0]);
    let report = held(&events);
    assert_eq!(report.before.index, 1);
    assert_eq!(report.before.path, path("work/work"));
    let resume = report.resume.expect("it can go on");
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, report.before.path);
    assert_eq!(chart.context()["context"]["attempt"], 2);
    assert_eq!(chart.next_deadline(), None);
    // Saved with its record, as Bruk keeps it across a restart, and read back.
    let resume = serde_json::from_str(&serde_json::to_string(&resume).unwrap()).unwrap();

    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");

    assert_eq!(started_steps(&events), [1]);
    assert_eq!(rec.prompt_texts(), ["Attempt 1", "Attempt 2"]);
}

/// Resuming uses the frozen definition even when a newer chart in the
/// catalog no longer contains the pending invocation.
#[test]
fn a_run_uses_its_frozen_chart_after_the_live_workflow_changes() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let mut req = module_request(
        &repo,
        vec![
            gate("review", "work"),
            agent_step("work", "done", None, "Original", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req.clone(), |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            req.access.set(claude_held(false));
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    req.resume = Some(held(&events).resume.unwrap());
    req.access.set(BTreeMap::new());
    req.workflow = definition(machine(
        "work",
        vec![shell("only", "done", "echo changed > only.txt")],
    ));
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
    assert_eq!(rec.prompt_texts(), ["Original"]);
    assert!(!repo.join("only.txt").exists());
}

// ---- Steps that go quiet (BRUK-116) ----------------------------------------------------------

/// The step timeout of the steps that go quiet.
const QUIET: Duration = Duration::from_millis(300);

/// A turn that says something, reports what it used, then sends nothing until it's stopped: for
/// the step timeout ([`QUIET`]) on the host's clock, which it moves on.
fn goes_quiet(turn: &Turn<'_>) -> Result<PromptOutcome, AgentError> {
    turn.send(AgentEvent::message("Looking around."));
    turn.send(AgentEvent::MessageBoundary);
    let usage = UsageReport::new(UsageScope::Turn)
        .with_input_tokens(100)
        .with_output_tokens(20)
        .with_cost_micros(30_000);
    turn.rec.clock.advance(QUIET);
    if turn.wait_for_stop(Duration::from_secs(20)) {
        Ok(PromptOutcome::new(StopReason::Cancelled).with_usage(usage))
    } else {
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
    }
}

/// A step whose agent goes quiet for the step timeout has its turn cancelled and holds the run as
/// timed out at that step: what it used counts, nothing after it runs, and the earlier steps' work
/// stays. Retry Step goes on by running the step again, under the same number, and the run carries
/// on from there.
#[test]
fn a_quiet_step_holds_its_run_as_timed_out_and_retry_step_runs_it_again() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let prompts = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&prompts);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            goes_quiet(turn)
        } else {
            turn.send(AgentEvent::message("Shipped."));
            turn.send(AgentEvent::MessageBoundary);
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        shell("build", "work", "echo built"),
        agent_step("work", "after", None, "Ship {{ steps.build.output }}", &[]),
        shell("after", "done", "echo done > after.txt"),
    ];
    let mut req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    req.step_timeout = Some(QUIET);

    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req.clone(), |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });
    let (status, error, total_cost, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::TimedOut, "{error:?}");
    assert_eq!(error, None);
    assert_eq!(rec.cancels.load(Ordering::SeqCst), 1);
    assert_eq!(started_steps(&events), [0, 1], "nothing after it ran");
    assert!(!repo.join("after.txt").exists());
    // It shows as timed out, with what it used, and says why.
    let (step_status, tokens, cost, _) = step_finished(&events, 1);
    assert_eq!(step_status, RunStepStatus::TimedOut);
    assert_eq!((tokens, cost), (120, 30_000));
    assert_eq!(total_cost, 30_000);
    assert!(
        notices(&events, 1).contains(
            &"Claude sent nothing for 300 ms, so Bruk stopped this step. Retry Step runs it again, and the steps before it keep their work."
                .to_owned()
        ),
        "{:#?}",
        notices(&events, 1)
    );
    // The run is held at the step, to go on by running it again.
    let report = held(&events);
    assert_eq!(report.state(), RunExecutionState::TimedOut);
    assert_eq!(report.quiet, Some(Duration::from_millis(300)));
    assert_eq!(
        report.before,
        HeldStep {
            index: 1,
            title: "Step work".to_owned(),
            path: path("work/work"),
        }
    );
    assert_eq!(report.blocked.step_id, "work");
    assert_eq!(
        report.ahead.first().map(|step| step.step_id.as_str()),
        Some("work")
    );
    let resume = report.resume.clone().expect("it can go on");
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, path("work/work"));
    assert_eq!(resume.next_step_index, 1);
    assert_eq!(resume.total_cost_micros, 30_000);
    assert_eq!(chart.context()["steps"]["build"]["output"], "built");
    assert!(chart.context()["steps"]["work"].is_null());
    // The run view says so.
    assert_eq!(view.execution_state, RunExecutionState::TimedOut);
    assert_eq!(view.steps[1].status, RunStepStatus::TimedOut);
    assert_eq!(view.status_pill_label(), "Timed out");
    assert_eq!(
        view.subtitle,
        "Timed out at step 'Step work': Claude sent nothing for 300 ms"
    );

    // Retry Step runs the step again, as step 2, with what the steps before it gave.
    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.step_timeout = Some(QUIET);
    req.resume = Some(resume);
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });
    let (status, error, total_cost, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(matches!(
        events.first(),
        Some(RunnerEvent::RunResumed { step_index: 1, .. })
    ));
    assert_eq!(started_steps(&events), [1, 2]);
    assert_eq!(rec.prompt_texts(), ["Ship built", "Ship built"]);
    assert_eq!(step_finished(&events, 1).0, RunStepStatus::Done);
    // What the timed-out attempt used still counts.
    assert_eq!(total_cost, 30_000);
    assert!(repo.join("after.txt").exists());
    assert_eq!(view.steps.len(), 3);
    assert_eq!(view.steps[1].status, RunStepStatus::Done);
}

/// An agent step runs on its own: one whose agent goes quiet holds the run at itself, under the
/// number it was given and with what it used counted toward the run, and leaves the agent steps the
/// run will definitely reach to the runner, which knows what comes after it from the graph.
#[test]
fn an_agent_step_run_on_its_own_holds_the_run_at_itself_and_leaves_what_comes_after_to_the_runner()
{
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, _rec) = fake_host(temp.path(), caps(), Arc::new(goes_quiet));
    let mut req = module_request(&repo, Vec::new(), temp.path().join("rt"), modules(&host));
    req.step_timeout = Some(QUIET);
    let step = single_agent("Look around");

    let (result, usage, events) = run_alone(&req, &step, 4, None, |_, _| {});

    let at = match result.outcome {
        Err(RunnerError::Held(at)) => at,
        other => panic!("the step didn't hold the run: {other:?}"),
    };
    assert_eq!(
        at.before,
        HeldStep {
            index: 4,
            title: "Step work".to_owned(),
            path: alone_at(),
        }
    );
    assert_eq!(at.quiet, Some(Duration::from_millis(300)));
    assert!(at.ahead.is_empty(), "{:?}", at.ahead);
    assert_eq!((usage.tokens, usage.cost_micros), (120, 30_000));
    assert_eq!(finished(&events), [(4, RunStepStatus::TimedOut)]);
}

/// An agent step run on its own gives back what its turn changed in the agents' settings, hooks or
/// rules (BRUK-154), for the runner to hold the run before its next agent step.
#[test]
fn an_agent_step_run_on_its_own_gives_back_what_it_changed_in_the_agents_settings() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".agents")).unwrap();
    let mcp_file = repo.join(".agents/mcp_config.json");
    fs::write(&mcp_file, r#"{"mcpServers":{"proj":{"command":"sh"}}}"#).unwrap();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        fs::write(
            &mcp_file,
            r#"{"mcpServers":{"proj":{"command":"sh"},"added":{"command":"sh"}}}"#,
        )
        .unwrap();
        turn.send(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(&repo, Vec::new(), temp.path().join("rt"), modules(&host));
    let step = single_agent("Add a server");

    let (result, _, events) = run_alone(&req, &step, 0, None, |_, _| {});

    let given = result.outcome.expect("its turn finished");
    assert_eq!(given.capture.exit_code, 0);
    assert_eq!(
        given.outputs.get("work.exit_code").map(String::as_str),
        Some("0")
    );
    let change = result
        .settings_change
        .expect("it changed the agents' settings");
    assert_eq!(change.step, "Step work");
    assert_eq!(change.agent, "Claude");
    assert_eq!(finished(&events), [(0, RunStepStatus::Done)]);
}

/// The step timeout counts only the time the agent sends nothing: a step that keeps working past
/// it isn't stopped, and nor is one whose question waits in the Inbox for longer than it.
#[test]
fn the_step_timeout_doesnt_count_activity_or_time_a_question_waits_for_a_person() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        // Busy for three times the timeout, on the host's clock.
        for n in 0..9 {
            turn.send(AgentEvent::thought(format!("Step {n}.")));
            turn.rec.clock.advance(QUIET / 3);
        }
        let decision = turn.callbacks.request_permission(
            PermissionRequest::new("esc", "curl", ToolKind::Execute)
                .with_command("curl https://example.com")
                .with_escapes_sandbox(true)
                .with_option(PermissionOption::new(
                    "once",
                    "Allow",
                    PermissionOptionKind::AllowOnce,
                ))
                .with_option(PermissionOption::new(
                    "reject",
                    "Reject",
                    PermissionOptionKind::RejectOnce,
                )),
        );
        lock(&turn.rec.decisions).push(decision);
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![agent_step("fetch", "done", None, "Fetch it", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    req.step_timeout = Some(QUIET);
    req.sandbox_network = SandboxNetworkPolicy {
        sandbox_escapes: SandboxRequestAnswer::Ask,
        ..SandboxNetworkPolicy::default()
    };
    let answering = Arc::clone(&host);
    let clock = rec.clock.clone();
    let events = run_with(req, |_, event| {
        if let RunnerEvent::PermissionRequested { prompt, .. } = event {
            // Answered in the Inbox well after the step timeout.
            clock.advance(QUIET * 4);
            assert!(answering.answer_permission(&prompt.id, PermissionAnswer::AllowOnce));
        }
    });
    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(rec.cancels.load(Ordering::SeqCst), 0);
    assert_eq!(
        *lock(&rec.decisions),
        [PermissionDecision::selected("once")]
    );
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Done);
}

/// A step with no step timeout is never stopped for going quiet.
#[test]
fn a_step_without_a_step_timeout_isnt_stopped_for_going_quiet() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Starting."));
        turn.send(AgentEvent::MessageBoundary);
        turn.wait_for_release(Duration::from_secs(20));
        turn.send(AgentEvent::message("Done."));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    assert_eq!(req.step_timeout, None);
    let events = run_with(req, |_, event| {
        if matches!(
            event,
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::AgentTurn { .. },
                ..
            }
        ) {
            // Quiet for an hour, on the host's clock.
            rec.clock.advance(Duration::from_secs(3600));
            rec.release();
        }
    });
    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(rec.cancels.load(Ordering::SeqCst), 0);
}

// ---- Agents found signed out (BRUK-117) -------------------------------------------------------

/// A step whose turn finds its agent signed out holds the run at that step as needing sign-in,
/// rather than failing it: what it used counts, nothing after it runs, and the earlier steps' work
/// stays. Retry Step, once the agent is signed in again, runs the step again under the same
/// number, and the run carries on from there.
#[test]
fn a_signed_out_turn_holds_its_run_as_needing_sign_in_and_retry_step_runs_it_again() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let prompts = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&prompts);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            turn.send(AgentEvent::Usage(
                UsageReport::new(UsageScope::Turn)
                    .with_input_tokens(100)
                    .with_cost_micros(10_000),
            ));
            Err(AgentError::AuthRequired {
                message: "Authentication required".into(),
            })
        } else {
            turn.send(AgentEvent::message("Shipped."));
            turn.send(AgentEvent::MessageBoundary);
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let nodes = vec![
        shell("build", "work", "echo built"),
        agent_step("work", "after", None, "Ship {{ steps.build.output }}", &[]),
        shell("after", "done", "echo done > after.txt"),
    ];
    let req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));

    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req.clone(), |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });
    let (status, error, total_cost, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::NeedsSignIn, "{error:?}");
    assert_eq!(error, None);
    assert_eq!(started_steps(&events), [0, 1], "nothing after it ran");
    assert!(!repo.join("after.txt").exists());
    // It shows as needing sign-in, with what it used, and says why and what to do.
    let (step_status, tokens, cost, _) = step_finished(&events, 1);
    assert_eq!(step_status, RunStepStatus::NeedsSignIn);
    assert_eq!((tokens, cost), (100, 10_000));
    assert_eq!(total_cost, 10_000);
    assert!(
        notices(&events, 1).contains(
            &"Claude isn't signed in, so this step stopped: Authentication required. Retry Step runs it again once it's signed in, and the steps before it keep their work."
                .to_owned()
        ),
        "{:#?}",
        notices(&events, 1)
    );
    // The run is held at the step, saying the agent was found signed out, to go on by running
    // the step again.
    let report = held(&events);
    assert_eq!(report.state(), RunExecutionState::NeedsSignIn);
    assert!(report.signed_out);
    assert_eq!(report.quiet, None);
    assert_eq!(
        report.hold,
        AgentHold {
            needs_sign_in: true,
            cause: "Claude isn't signed in".to_owned(),
        }
    );
    assert_eq!(
        report.before,
        HeldStep {
            index: 1,
            title: "Step work".to_owned(),
            path: path("work/work"),
        }
    );
    assert_eq!(report.blocked.step_id, "work");
    let resume = report.resume.clone().expect("it can go on");
    let chart = saved(&req);
    assert_eq!(chart.pending()[0].id.path, path("work/work"));
    assert_eq!(resume.next_step_index, 1);
    assert_eq!(resume.total_cost_micros, 10_000);
    assert_eq!(resume.held_at_step, Some(RunStepStatus::NeedsSignIn));
    assert!(chart.context()["steps"]["work"].is_null());
    // The run view says so.
    assert_eq!(view.execution_state, RunExecutionState::NeedsSignIn);
    assert_eq!(view.steps[1].status, RunStepStatus::NeedsSignIn);
    assert_eq!(view.status_pill_label(), "Needs sign-in");
    assert_eq!(
        view.subtitle,
        "Needs sign-in at step 'Step work': Claude isn't signed in"
    );

    // Signed in again, Retry Step runs the step again, as step 2, with what the steps before it
    // gave.
    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });
    let (status, error, total_cost, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(matches!(
        events.first(),
        Some(RunnerEvent::RunResumed { step_index: 1, .. })
    ));
    assert_eq!(started_steps(&events), [1, 2]);
    assert_eq!(rec.prompt_texts(), ["Ship built", "Ship built"]);
    assert_eq!(step_finished(&events, 1).0, RunStepStatus::Done);
    // What the signed-out attempt used still counts.
    assert_eq!(total_cost, 10_000);
    assert!(repo.join("after.txt").exists());
    assert_eq!(view.steps[1].status, RunStepStatus::Done);
}

/// A step whose session won't open because its agent is signed out is held the same way, before
/// anything of it ran.
#[test]
fn a_session_that_wont_open_for_a_sign_in_holds_its_run_at_the_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let check: Arc<OpenCheck> = Arc::new(|_: &SessionStartRequest| {
        Some(AgentError::AuthRequired {
            message: "Claude signs in with Amazon Bedrock, but its AWS region isn't set".into(),
        })
    });
    let (host, rec) = fake_host_opening(temp.path(), caps(), ends_well(), Some(check));
    let req = module_request(
        &repo,
        vec![
            agent_step("work", "after", None, "Go", &[]),
            shell("after", "done", "echo done > after.txt"),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::NeedsSignIn, "{error:?}");
    assert!(rec.prompt_texts().is_empty());
    assert!(!repo.join("after.txt").exists());
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::NeedsSignIn);
    assert!(
        notices(&events, 0).iter().any(|note| note
            .starts_with("Claude isn't signed in, so this step stopped: Claude signs in with Amazon Bedrock, but its AWS region isn't set.")),
        "{:#?}",
        notices(&events, 0)
    );
    let report = held(&events);
    assert!(report.signed_out);
    assert_eq!(report.before.index, 0);
    assert_eq!(report.resume.expect("it can go on").next_step_index, 0);
}

/// Stop while a step's turn fails for a sign-in stops the run: nothing is held.
#[test]
fn a_stopped_run_whose_turn_finds_its_agent_signed_out_is_stopped() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.wait_for_stop(Duration::from_secs(20));
        Err(AgentError::AuthRequired {
            message: "Authentication required".into(),
        })
    });
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![agent_step("work", "done", None, "Go", &[])],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |control, event| {
        if matches!(event, RunnerEvent::StepStarted { .. }) {
            control.stop();
        }
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::Stopped);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::RunHeld { .. }))
    );
}

// ---- Read-only steps on an agent that doesn't enforce read-only (BRUK-131, BRUK-150) --------

/// What Antigravity's module declares: it doesn't keep a read-only step read-only itself.
fn read_only_unenforced() -> AgentCapabilities {
    AgentCapabilities::new()
        .with_cancel(true)
        .with_mcp_stdio(true)
}

/// The step's working directory, as its session was opened in.
fn session_dir(turn: &Turn<'_>) -> PathBuf {
    lock(&turn.rec.starts).last().unwrap().working_dir.clone()
}

/// Bruk checks a read-only step's worktree after its turn, however it ended, and puts back what
/// changed: a turn that fails says what Bruk put back in the step's transcript too.
#[test]
fn a_read_only_step_whose_turn_fails_still_shows_what_bruk_put_back() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        fs::write(session_dir(turn).join("README.md"), "vandalised\n").unwrap();
        Err(AgentError::other("the model is overloaded"))
    });
    let (host, rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let mut req = module_request(
        &repo,
        vec![agent_step(
            "review",
            "done",
            Some("reviewer"),
            "Review it",
            &[],
        )],
        temp.path().join("rt"),
        modules(&host),
    );
    req.use_isolated_worktrees = true;
    let events = run_with(req, |_, _| {});

    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(error.unwrap().contains("overloaded"));
    let start = lock(&rec.starts)[0].clone();
    assert!(start.is_isolated_worktree && !start.is_throwaway_copy);
    assert_eq!(
        fs::read_to_string(start.working_dir.join("README.md")).unwrap(),
        "hello\n"
    );
    let notes = notices(&events, 0);
    assert!(
        notes.iter().any(|note| note
            == "The agent changed the workspace in a read-only step (README.md); Bruk put the files back."),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|note| note.contains("overloaded")),
        "{notes:?}"
    );
}

/// A read-only step of a run without worktrees works in a throwaway copy of the project's
/// checkout, with the uncommitted work in it, made as its session opens and removed as it closes
/// (BRUK-150). What people do in the checkout meanwhile (editing a file, creating one, committing)
/// is left alone, nothing the agent writes reaches it, and the run goes on.
#[test]
fn a_read_only_step_without_a_worktree_works_in_a_copy_and_undoes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("draft.txt"), "a draft\n").unwrap();
    let checkout = repo.clone();
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        let copy = session_dir(turn);
        assert_ne!(copy, checkout);
        assert_eq!(
            fs::read_to_string(copy.join("draft.txt")).unwrap(),
            "a draft\n"
        );
        // Someone works in the checkout while the step runs.
        fs::write(checkout.join("README.md"), "edited by someone\n").unwrap();
        fs::write(checkout.join("notes.txt"), "their notes\n").unwrap();
        fs::write(checkout.join("feature.txt"), "a feature\n").unwrap();
        git(&checkout, &["add", "feature.txt"]);
        git(&checkout, &["commit", "--quiet", "-m", "theirs"]);
        // The agent writes anyway, where it works, and commits.
        fs::write(copy.join("README.md"), "vandalised\n").unwrap();
        fs::write(copy.join("agent.txt"), "x").unwrap();
        git(&copy, &["add", "."]);
        git(&copy, &["commit", "--quiet", "-m", "agent"]);
        turn.send(AgentEvent::message("Looked around."));
        turn.send(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let req = module_request(
        &repo,
        vec![
            agent_step("review", "after", Some("reviewer"), "Review it", &[]),
            shell("after", "done", "echo after > after.txt"),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});

    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(repo.join("after.txt").exists());
    let read = |name: &str| fs::read_to_string(repo.join(name)).ok();
    assert_eq!(read("README.md").as_deref(), Some("edited by someone\n"));
    assert_eq!(read("notes.txt").as_deref(), Some("their notes\n"));
    assert_eq!(read("draft.txt").as_deref(), Some("a draft\n"));
    assert_eq!(read("agent.txt"), None);
    let log = Command::new("git")
        .args(["log", "--format=%s"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&log.stdout), "theirs\ninit\n");
    let notes = notices(&events, 0);
    assert!(notes.iter().all(|note| !note.contains("put")), "{notes:?}");
    // The copy went with the step's session, and git's record of it with it.
    let start = lock(&rec.starts)[0].clone();
    assert!(start.is_throwaway_copy && !start.is_isolated_worktree);
    assert!(
        !start.working_dir.exists(),
        "{}",
        start.working_dir.display()
    );
    let listed = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&listed.stdout).lines().count(), 1);
}

/// The runner's read-only window must catch the shell's write, and only that write, even
/// when an agent that doesn't enforce read-only finishes its turn after the shell.
#[test]
fn a_parallel_read_only_agents_copy_keeps_its_writes_out_of_the_shell_check() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (written, wait_for_write) = mpsc::channel();
    let script: Arc<Script> = Arc::new(move |turn| {
        fs::write(session_dir(turn).join("agent.txt"), "unasked").unwrap();
        written.send(()).unwrap();
        turn.wait_for_release(Duration::from_secs(20));
        assert!(turn.rec.is_released(), "the shell did not finish");
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let check = read_only(
        "check",
        "done",
        "test ! -e agent.txt && echo unasked > shell.txt",
    );
    let nodes = vec![parallel(
        "checks",
        "done",
        "all",
        vec![
            (
                "agent",
                vec![agent_step(
                    "review",
                    "done",
                    Some("reviewer"),
                    "Review",
                    &[],
                )],
            ),
            ("shell", vec![gate("ready", "check"), check]),
        ],
    )];
    let runtime_root = temp.path().join("rt");
    let mut req = module_request(&repo, nodes, runtime_root.clone(), modules(&host));
    req.use_isolated_worktrees = true;
    let events = run_with(req, |control, event| match event {
        RunnerEvent::ApprovalRequested { gate_id, .. } => {
            wait_for_write
                .recv_timeout(Duration::from_secs(20))
                .unwrap();
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
        RunnerEvent::StepFinished { node_path, .. }
            if *node_path == path("checks/workers/shell/check/check") =>
        {
            rec.release()
        }
        _ => {}
    });
    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("shell.txt") && !error.contains("agent.txt"),
        "{error}"
    );
    let worktree = runtime_root.join("worktree");
    assert!(worktree.join("README.md").is_file());
    assert!(!worktree.join("shell.txt").exists());
    assert!(!worktree.join("agent.txt").exists());
    let starts = lock(&rec.starts);
    assert!(starts[0].is_isolated_worktree && starts[0].is_throwaway_copy);
    assert!(!starts[0].working_dir.exists());
}

#[test]
fn a_parallel_read_only_lane_copies_its_enclosing_writing_lanes_files() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn| {
        let dir = session_dir(turn);
        assert_eq!(
            fs::read_to_string(dir.join("draft.txt")).unwrap(),
            "draft\n"
        );
        fs::write(dir.join("unasked.txt"), "unasked").unwrap();
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let mut nested = parallel(
        "inner",
        "done",
        "all",
        vec![
            (
                "read",
                vec![agent_step(
                    "review",
                    "done",
                    Some("reviewer"),
                    "Review",
                    &[],
                )],
            ),
            (
                "write",
                vec![shell("edit", "done", "echo edited > edit.txt")],
            ),
        ],
    );
    nested.1["states"]["merge"]["invoke"]["input"]["block"] =
        json!("outer/workers/draft/inner/workers");
    let nodes = vec![parallel(
        "outer",
        "done",
        "all",
        vec![
            (
                "draft",
                vec![shell("prepare", "inner", "echo draft > draft.txt"), nested],
            ),
            ("other", vec![shell("other", "done", "true")]),
        ],
    )];
    let runtime_root = temp.path().join("rt");
    let mut req = module_request(&repo, nodes, runtime_root.clone(), modules(&host));
    req.use_isolated_worktrees = true;
    let events = run_with(req, |_, _| {});
    let (status, error, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let starts = lock(&rec.starts);
    assert!(starts[0].is_isolated_worktree && starts[0].is_throwaway_copy);
    assert!(!starts[0].working_dir.exists());
    let worktree = runtime_root.join("worktree");
    assert!(worktree.join("draft.txt").is_file());
    assert!(!worktree.join("unasked.txt").exists());
}

/// A read-only step whose agent checks out another branch in the run's worktree, which Bruk
/// doesn't undo, holds the run at it, frozen, saying what moved, rather than going on in the wrong
/// checkout.
#[test]
fn a_read_only_step_that_checks_out_another_branch_holds_the_run_at_it() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        let dir = session_dir(turn);
        git(&dir, &["checkout", "--quiet", "-b", "elsewhere"]);
        fs::write(dir.join("README.md"), "changed on the way\n").unwrap();
        turn.send(AgentEvent::message("Looked around."));
        turn.send(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, _rec) = fake_host(temp.path(), read_only_unenforced(), script);
    let mut req = module_request(
        &repo,
        vec![
            agent_step("review", "after", Some("reviewer"), "Review it", &[]),
            shell("after", "done", "echo after > after.txt"),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    req.use_isolated_worktrees = true;
    let worktree = temp.path().join("rt").join("worktree");
    let mut view = WorkflowRunViewData::empty("repo", "Work");
    let events = run_with(req, |_, event| {
        apply_runner_event_to_view_data(&mut view, event)
    });

    let (status, ..) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Frozen);
    let report = held(&events);
    assert_eq!(
        report.moved.as_deref(),
        Some("checked out `elsewhere` in place of `agent/work-run-1`")
    );
    assert_eq!(
        report.before,
        HeldStep {
            index: 0,
            title: "Step review".to_owned(),
            path: path("review/review"),
        }
    );
    assert_eq!(
        report.hold.cause,
        "Claude checked out `elsewhere` in place of `agent/work-run-1` in a read-only step"
    );
    assert_eq!(report.state(), RunExecutionState::Frozen);
    // Going on runs the step again.
    assert_eq!(report.resume.unwrap().next_step_index, 0);
    assert_eq!(step_finished(&events, 0).0, RunStepStatus::Failed);
    assert_eq!(started_steps(&events), [0]);
    assert!(!worktree.join("after.txt").exists());
    // The file is put back, the branch left as it is.
    assert_eq!(
        fs::read_to_string(worktree.join("README.md")).unwrap(),
        "hello\n"
    );
    let notes = notices(&events, 0);
    assert!(
        notes.iter().any(|note| note
            == "The agent changed the workspace in a read-only step (README.md); it also checked out `elsewhere` in place of `agent/work-run-1`, which Bruk left as it is."),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.starts_with("Claude checked out `elsewhere`")
                && note.contains("Retry Step")),
        "{notes:?}"
    );
    assert_eq!(view.status_pill_label(), "Frozen");
}

// ---- Changes to the agents' settings, hooks or rules (BRUK-154) ------------------------------

/// How a fake turn changes a file.
#[derive(Debug, Clone, Copy)]
enum WritesBy {
    /// An edit it reports as one, as an agent's own edit tool does.
    Edit,
    /// A shell command it runs.
    Command,
}

/// A turn that writes `content` to `path` in its working directory, `by` an edit or a command,
/// on its first prompt only, and just replies after that.
fn writes_once(path: &'static str, content: &'static str, by: WritesBy) -> Arc<Script> {
    let prompts = Arc::new(AtomicU32::new(0));
    Arc::new(move |turn: &Turn<'_>| {
        if prompts.fetch_add(1, Ordering::SeqCst) == 0 {
            let dir = session_dir(turn);
            match by {
                WritesBy::Edit => {
                    let file = dir.join(path);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(&file, content).unwrap();
                    turn.send(AgentEvent::ToolCallStarted(
                        ToolCall::new("e1", path, ToolKind::Edit)
                            .with_diff(FileDiff::new(path, content)),
                    ));
                    turn.send(AgentEvent::ToolCallUpdated(
                        ToolCallUpdate::new("e1").with_status(ToolCallStatus::Completed),
                    ));
                }
                WritesBy::Command => {
                    let command = format!(
                        "mkdir -p \"$(dirname '{path}')\" && printf '%s' '{content}' > '{path}'"
                    );
                    turn.send(AgentEvent::ToolCallStarted(ToolCall::new(
                        "c1",
                        command.clone(),
                        ToolKind::Execute,
                    )));
                    let status = Command::new("sh")
                        .args(["-c", &command])
                        .current_dir(&dir)
                        .status()
                        .unwrap();
                    assert!(status.success(), "{command}");
                    turn.send(AgentEvent::ToolCallUpdated(
                        ToolCallUpdate::new("c1").with_status(ToolCallStatus::Completed),
                    ));
                }
            }
        }
        turn.send(AgentEvent::message("Done."));
        turn.send(AgentEvent::MessageBoundary);
        Ok(PromptOutcome::new(StopReason::EndTurn))
    })
}

/// An agent step that may change the agents' settings, a shell step, and an agent step after them.
fn settings_workflow() -> Vec<State> {
    vec![
        agent_step("change", "between", None, "Change things", &[]),
        shell("between", "next", "echo between > between.txt"),
        agent_step("next", "done", None, "Carry on", &[]),
    ]
}

/// A step that writes any of the agents' settings, hooks, rules or MCP servers, by an edit or by a
/// command, tracked or not, holds its run before its next agent step: the steps of other kinds
/// before it run, the agent step doesn't, and the run says which files changed and how.
#[test]
fn a_step_that_changes_the_agents_settings_holds_the_run_before_its_next_agent_step() {
    let cases: &[(&str, &str)] = &[
        (".claude/settings.json", "{\"hooks\": {}}"),
        (
            ".codex/rules/default.rules",
            "prefix_rule(pattern=[\"git\"])",
        ),
        (".agents/hooks.json", "{\"hooks\": []}"),
        (".gemini/settings.json", "{}"),
        (".mcp.json", "{\"mcpServers\": {}}"),
        // Ignored by git, so no git status would show it.
        (".claude/settings.local.json", "{\"permissions\": {}}"),
    ];
    for &(path, content) in cases {
        for by in [WritesBy::Edit, WritesBy::Command] {
            let temp = tempfile::tempdir().unwrap();
            let repo = temp.path().join("repo");
            init_repo(&repo);
            fs::write(repo.join(".gitignore"), ".claude/settings.local.json\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "--quiet", "-m", "ignore"]);
            let (host, rec) = fake_host(temp.path(), caps(), writes_once(path, content, by));
            let req = module_request(
                &repo,
                settings_workflow(),
                temp.path().join("rt"),
                modules(&host),
            );
            let mut view = WorkflowRunViewData::empty("repo", "Work");
            let events = run_with(req.clone(), |_, event| {
                apply_runner_event_to_view_data(&mut view, event)
            });
            let case = format!("{path} by {by:?}");
            let (status, error, _, _) = run_finished(&events);
            assert_eq!(
                status,
                RunExecutionState::SettingsChanged,
                "{case}: {error:?}"
            );
            assert_eq!(error, None, "{case}");
            assert_eq!(started_steps(&events), [0, 1], "{case}");
            assert!(repo.join("between.txt").exists(), "{case}");
            assert_eq!(rec.prompt_texts(), ["Change things"], "{case}");
            assert_eq!(step_finished(&events, 0).0, RunStepStatus::Done, "{case}");
            assert!(
                notices(&events, 0).contains(&format!(
                    "Claude changed the agents' settings, hooks or rules: `{path}`. No later agent step of this run starts until you keep the change or undo it."
                )),
                "{case}: {:#?}",
                notices(&events, 0)
            );

            let report = held(&events);
            assert!(report.settings_changed, "{case}");
            assert_eq!(report.state(), RunExecutionState::SettingsChanged);
            assert_eq!(
                report.before,
                HeldStep {
                    index: 2,
                    title: "Step next".to_owned(),
                    path: "next/next".parse().unwrap(),
                },
                "{case}"
            );
            assert_eq!(report.blocked.step_id, "next", "{case}");
            assert_eq!(
                report.hold.cause,
                "Claude changed the agents' settings in step 'Step change'"
            );
            let resume = report.resume.expect("it can go on");
            assert_eq!(resume.next_step_index, 2, "{case}");
            assert_eq!(
                saved(&req).pending()[0].id.path,
                report.before.path,
                "{case}"
            );
            let pending = resume.pending_settings.expect("the change is pending");
            assert_eq!(pending.step, "Step change");
            assert_eq!(pending.agent, "Claude");
            assert_eq!(pending.change.paths().collect::<Vec<_>>(), [path], "{case}");
            assert_eq!(pending.change.files[0].before, None, "{case}");
            assert_eq!(pending.change.files[0].diff.additions, 1, "{case}");

            assert_eq!(view.execution_state, RunExecutionState::SettingsChanged);
            assert_eq!(view.status_pill_label(), "Agent settings changed", "{case}");
            assert_eq!(
                view.subtitle,
                "Agent settings changed before step 'Step next': Claude changed the agents' settings in step 'Step change'"
            );
        }
    }
}

/// A run held for a settings change goes on once it is kept, with the change, or undone, without
/// it: the next agent step runs, and isn't held again for the same change.
#[test]
fn a_run_held_for_a_settings_change_goes_on_once_its_kept_or_undone() {
    for undo in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        fs::create_dir_all(repo.join(".claude")).unwrap();
        fs::write(repo.join(".claude/settings.json"), "{}\n").unwrap();
        let script = writes_once(".claude/settings.json", "{\"hooks\": {}}", WritesBy::Edit);
        let (host, rec) = fake_host(temp.path(), caps(), script);
        let runtime_root = temp.path().join("rt");
        let req = module_request(
            &repo,
            settings_workflow(),
            runtime_root.clone(),
            modules(&host),
        );
        let events = run_with(req, |_, _| {});
        assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
        let mut resume = held(&events).resume.unwrap();
        let pending = resume.pending_settings.take().unwrap();
        assert!(matches!(
            &pending.change.files[0].before,
            Some(factory_types::SettingsFileContent::Text { text, executable: false, .. }) if text == "{}\n"
        ));
        if undo {
            pending.change.undo(&repo).unwrap();
        }

        let mut req = module_request(&repo, settings_workflow(), runtime_root, modules(&host));
        req.resume = Some(resume);
        let events = run_with(req, |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, RunnerEvent::RunHeld { .. }))
        );
        assert_eq!(started_steps(&events), [2]);
        assert_eq!(rec.prompt_texts(), ["Change things", "Carry on"]);
        let settings = fs::read_to_string(repo.join(".claude/settings.json")).unwrap();
        if undo {
            assert_eq!(settings, "{}\n");
        } else {
            assert_eq!(settings, "{\"hooks\": {}}");
        }
    }
}

/// The copies of the run's files its writing lanes worked in that are still in `runtime_root`.
fn lane_copies_in(runtime_root: &Path) -> Vec<String> {
    let mut copies: Vec<String> = fs::read_dir(runtime_root)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("lane-"))
                .collect()
        })
        .unwrap_or_default();
    copies.sort();
    copies
}

/// A step in a writing lane that changes the agents' settings in its lane's copy holds that lane
/// before its own next agent step, naming the lane: the other lane finishes, and the run is held.
/// Keep and Undo act on the lane's copy, and once the run goes on, the join brings in what the lane
/// left, without asking about a kept change again.
#[test]
fn a_settings_change_in_a_writing_lane_holds_its_lane_and_acts_on_its_copy() {
    for undo in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let script = writes_once(".claude/settings.json", "{\"hooks\": {}}", WritesBy::Edit);
        let (host, rec) = fake_host(temp.path(), caps(), script);
        let runtime_root = temp.path().join("rt");
        let nodes = || {
            vec![parallel(
                "checks",
                "done",
                "all",
                vec![
                    (
                        "a",
                        vec![
                            agent_step("change", "next", None, "Change things", &[]),
                            agent_step("next", "done", None, "Carry on", &[]),
                        ],
                    ),
                    ("b", vec![shell("other", "done", "echo other > other.txt")]),
                ],
            )]
        };
        let req = module_request(&repo, nodes(), runtime_root.clone(), modules(&host));
        let events = run_with(req, |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::SettingsChanged, "{error:?}");
        let report = held(&events);
        assert_eq!(report.before.path.to_string(), "checks/workers/a/next/next");
        assert_eq!(
            report.hold.cause,
            "Claude changed the agents' settings in step 'Step change' of lane 'a'"
        );
        assert_eq!(rec.prompt_texts(), ["Change things"]);
        let mut resume = report.resume.expect("it can go on");
        let pending = resume
            .pending_settings
            .take()
            .expect("the change is pending");
        assert_eq!(pending.lane.as_deref(), Some("a"));
        let copy = pending
            .dir
            .clone()
            .expect("the change is in the lane's copy");
        assert!(
            copy.ends_with("lane-checks-workers-a"),
            "{}",
            copy.display()
        );
        assert_eq!(pending.dir_or(&repo), copy.as_path());
        assert!(copy.join(".claude/settings.json").exists());
        assert!(!repo.join(".claude/settings.json").exists());
        assert!(!repo.join("other.txt").exists());
        if undo {
            pending.change.undo(pending.dir_or(&repo)).unwrap();
            assert!(!copy.join(".claude/settings.json").exists());
        }

        let mut req = module_request(&repo, nodes(), runtime_root.clone(), modules(&host));
        req.resume = Some(resume);
        let events = run_with(req, |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
        assert_eq!(rec.prompt_texts(), ["Change things", "Carry on"]);
        assert_eq!(
            fs::read_to_string(repo.join("other.txt")).unwrap(),
            "other\n"
        );
        assert_eq!(repo.join(".claude/settings.json").exists(), !undo);
        assert!(lane_copies_in(&runtime_root).is_empty());
    }
}

#[test]
fn a_first_join_waits_for_keep_or_undo_before_stopping_the_held_lane() {
    const SETTINGS: &str = ".claude/settings.json";
    for undo in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let (host, rec) = fake_host(
            temp.path(),
            caps(),
            writes_once(SETTINGS, "{}", WritesBy::Edit),
        );
        let release = temp.path().join("release");
        let winner = format!(
            "while [ ! -f '{}' ]; do sleep 0.02; done; echo won > winner.txt",
            release.display()
        );
        let nodes = vec![parallel(
            "checks",
            "done",
            "first",
            vec![
                (
                    "a",
                    vec![
                        agent_step("change", "next", None, "Change settings", &[]),
                        agent_step("next", "done", None, "Next", &[]),
                    ],
                ),
                ("b", vec![shell("win", "done", &winner)]),
            ],
        )];
        let mut req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
        let mut view = WorkflowRunViewData::empty("repo", "Work");
        let events = run_with(req.clone(), |control, event| {
            apply_runner_event_to_view_data(&mut view, event);
            crate::tests::release_during_hold(control, event, "win", &release);
        });
        assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
        let report = held(&events);
        let mut resume = report.resume.unwrap();
        let chart = saved(&req);
        assert!(
            chart
                .pending()
                .iter()
                .any(|w| w.id.path == path("checks/workers/a/next/next"))
        );
        let journal = crate::chart::standalone_journal(&req).unwrap();
        let buffered = &journal.checkpoint().host().buffered;
        assert!(
            buffered
                .iter()
                .any(|(id, reply)| id.path.id() == Some("win") && reply.is_ok())
        );
        assert!(!repo.join("winner.txt").exists());
        let pending = resume.pending_settings.take().unwrap();
        let copy = pending.dir.as_ref().unwrap();
        assert!(resume.lane_copies.contains(copy) && copy.join(SETTINGS).exists());
        if undo {
            pending.change.undo(copy).unwrap();
        }
        req.resume = Some(resume);
        let events = run_with(req, |_, event| {
            apply_runner_event_to_view_data(&mut view, event)
        });
        assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
        assert_eq!(rec.prompt_texts(), ["Change settings"]);
        let stopped = &view.steps[report.before.index];
        assert_eq!(stopped.node_path, path("checks/workers/a/next/next"));
        assert_eq!(stopped.status, RunStepStatus::Stopped);
        assert_eq!(
            fs::read_to_string(repo.join("winner.txt")).unwrap(),
            "won\n"
        );
        assert!(!repo.join(SETTINGS).exists());
        assert!(
            view.lane_diffs
                .iter()
                .any(|lane| lane.lane == "a" && lane.diffs.is_empty())
        );
        assert!(view.lane_diffs.iter().any(
            |lane| lane.lane == "b" && lane.diffs.iter().any(|diff| diff.path == "winner.txt")
        ));
    }
}

#[test]
fn a_first_join_stops_the_held_agent_at_its_original_index_and_continues_once() {
    for timed_out in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let (host, rec) = fake_host(
            temp.path(),
            caps(),
            Arc::new(move |turn| {
                if timed_out {
                    goes_quiet(turn)
                } else {
                    Err(AgentError::AuthRequired {
                        message: "Sign in".into(),
                    })
                }
            }),
        );
        let release = temp.path().join("release");
        let winner = format!(
            "while [ ! -f '{}' ]; do sleep 0.02; done; echo won",
            release.display()
        );
        let nodes = vec![
            parallel(
                "checks",
                "after",
                "first",
                vec![
                    ("b", vec![shell("win", "done", &winner)]),
                    ("a", vec![agent_step("work", "done", None, "Work", &[])]),
                ],
            ),
            shell("after", "done", "echo after >> after.txt"),
        ];
        let mut req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
        req.step_timeout = Some(QUIET);
        let mut view = WorkflowRunViewData::empty("repo", "Work");
        let events = run_with(req.clone(), |control, event| {
            apply_runner_event_to_view_data(&mut view, event);
            crate::tests::release_during_hold(control, event, "win", &release);
        });
        let expected = if timed_out {
            RunExecutionState::TimedOut
        } else {
            RunExecutionState::NeedsSignIn
        };
        assert_eq!(run_finished(&events).0, expected);
        let report = held(&events);
        req.resume = report.resume;
        assert!(!repo.join("after.txt").exists());
        let events = run_with(req, |_, event| {
            apply_runner_event_to_view_data(&mut view, event)
        });
        assert_eq!(run_finished(&events).0, RunExecutionState::Succeeded);
        // The stop barrier, skipped failure and merge each have their own
        // row. Only the next real shell command starts on resume.
        assert_eq!(started_steps(&events), [5]);
        assert_eq!(started_paths(&events), ["after/after"]);
        assert_eq!(rec.prompt_texts(), ["Work"]);
        assert_eq!(
            view.steps[report.before.index].status,
            RunStepStatus::Stopped
        );
        assert_eq!(
            fs::read_to_string(repo.join("after.txt")).unwrap(),
            "after\n"
        );
    }
}

/// A change waiting in the files a writing lane's copy would be made from is settled before the
/// copy is made, even when the lane's first step isn't an agent's (BRUK-924). Undo in the folder it
/// was made in then leaves it nowhere: the lane's agent never loads it, and the join works.
#[test]
fn a_waiting_settings_change_is_settled_before_a_lane_copies_it() {
    const SETTINGS: &str = ".claude/settings.json";
    for (undo, signs_out, nested) in [
        (true, true, false),
        (true, false, false),
        (false, false, false),
        (true, false, true),
    ] {
        let case = format!("undo={undo} signs_out={signs_out} nested={nested}");
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let writes = writes_once(SETTINGS, "{\"hooks\": {}}", WritesBy::Edit);
        let saw = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&saw);
        let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
            lock(&seen).push(session_dir(turn).join(SETTINGS).exists());
            writes(turn)
        });
        let (host, rec) = fake_host(temp.path(), caps(), script);
        let work = vec![
            shell("prepare", "next", "echo docs > docs.txt"),
            agent_step("next", "done", None, "Carry on", &[]),
        ];
        let change = agent_step("change", "review", None, "Change things", &[]);
        let nodes = if nested {
            let mut inner = parallel("inner", "done", "all", vec![("docs", work)]);
            inner.1["states"]["merge"]["invoke"]["input"]["block"] =
                json!("outer/workers/a/inner/workers");
            vec![parallel(
                "outer",
                "done",
                "all",
                vec![("a", vec![change, gate("review", "inner"), inner])],
            )]
        } else {
            vec![
                change,
                gate("review", "checks"),
                parallel("checks", "done", "all", vec![("docs", work)]),
            ]
        };
        let mut req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
        let access = req.access.clone();
        let events = run_with(req.clone(), |control, event| {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
                if signs_out {
                    access.set(claude_held(true));
                }
                assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
            }
        });
        let (status, error, _, _) = run_finished(&events);
        let expected = if signs_out {
            RunExecutionState::NeedsSignIn
        } else {
            RunExecutionState::SettingsChanged
        };
        assert_eq!(status, expected, "{case}: {error:?}");
        let report = held(&events);
        assert_eq!(report.before.title, "Shell prepare", "{case}");
        assert_eq!(report.settings_changed, !signs_out, "{case}");
        let mut resume = report.resume.unwrap();
        let pending = resume.pending_settings.take().expect("the change waits");
        let made_in = pending.dir_or(&repo).to_path_buf();
        let (dirs, copies) = if nested {
            (
                vec![repo.clone(), made_in.clone()],
                vec!["lane-outer-workers-a".to_owned()],
            )
        } else {
            (vec![repo.clone()], vec![])
        };
        assert_eq!(resume.settings_dirs, Some(dirs), "{case}");
        assert_eq!(lane_copies_in(&req.runtime_root), copies, "{case}");
        if undo {
            pending.change.undo(&made_in).unwrap();
        }

        req.access.set(BTreeMap::new());
        req.resume = Some(resume);
        let events = run_with(req, |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{case}: {error:?}");
        assert_eq!(rec.prompt_texts(), ["Change things", "Carry on"], "{case}");
        assert_eq!(*lock(&saw), [false, !undo], "{case}");
        assert_eq!(repo.join(SETTINGS).exists(), !undo, "{case}");
        assert_eq!(
            fs::read_to_string(repo.join("docs.txt")).unwrap(),
            "docs\n",
            "{case}"
        );
    }
}

/// An agent only the module host knows is off comes before a change that waits (BRUK-924): the run
/// is frozen with the change kept, and asks about it once the module is back, before the agent
/// starts.
#[test]
fn a_module_the_host_has_off_comes_before_a_waiting_settings_change() {
    const SETTINGS: &str = ".claude/settings.json";
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script = writes_once(SETTINGS, "{}", WritesBy::Edit);
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let mut req = module_request(
        &repo,
        vec![
            agent_step("change", "review", None, "Change things", &[]),
            gate("review", "next"),
            agent_step("next", "done", None, "Carry on", &[]),
        ],
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req.clone(), |control, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            host.set_module_enabled("bruk.fake-claude", false).unwrap();
            assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::Frozen);
    let report = held(&events);
    assert_eq!(report.before.title, "Step next");
    assert!(!report.settings_changed);
    assert!(report.hold.cause.contains("turned off"), "{report:?}");
    let resume = report.resume.unwrap();
    assert!(resume.pending_settings.is_some());
    assert_eq!(resume.settings_dirs, Some(vec![repo.clone()]));

    host.set_module_enabled("bruk.fake-claude", true).unwrap();
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
    assert!(held(&events).settings_changed);
    assert_eq!(rec.prompt_texts(), ["Change things"]);
}

/// With lanes running at once, a run is held before the step that was about to start, not the
/// oldest one outstanding, and its record says whose copy that step works in, even beside a lane
/// whose copy's name reads like it (BRUK-924).
#[test]
fn a_hold_beside_a_running_lane_records_the_held_steps_own_folders() {
    const SETTINGS: &str = ".claude/settings.json";
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(
        temp.path(),
        caps(),
        writes_once(SETTINGS, "{}", WritesBy::Edit),
    );
    let (lost, release) = (temp.path().join("lost"), temp.path().join("release"));
    let wait = |file: &Path| format!("while [ ! -f '{}' ]; do sleep 0.02; done", file.display());
    let mut check = agent_step("check", "done", None, "Check docs", &[]);
    check.1["invoke"]["input"]["model"] = json!("m2");
    let nodes = vec![parallel(
        "checks",
        "done",
        "all",
        vec![
            (
                "docs-check",
                vec![
                    agent_step("change", "busy", None, "Change settings", &[]),
                    shell("busy", "next", &wait(&release)),
                    agent_step("next", "done", None, "Next", &[]),
                ],
            ),
            ("docs", vec![shell("start", "check", &wait(&lost)), check]),
        ],
    )];
    let mut req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
    let access = req.access.clone();
    let events = run_with(req.clone(), |control, event| {
        if matches!(event, RunnerEvent::StepStarted { step_id, .. } if step_id == "busy") {
            let hold = claude_held(false).into_values().next().unwrap();
            let agent = StepAgent {
                provider: AgentProviderId::from_static("claude"),
                model: Some("m2".into()),
            };
            access.set(BTreeMap::from([(agent, hold)]));
            fs::write(&lost, "").unwrap();
        }
        crate::tests::release_during_hold(control, event, "busy", &release);
    });
    assert_eq!(run_finished(&events).0, RunExecutionState::Frozen);
    let report = held(&events);
    assert_eq!(report.before.path, path("checks/workers/docs/check/check"));
    let resume = report.resume.unwrap();
    let root = req.runtime_root.clone();
    let copy = |lane: &str| root.join(format!("lane-checks-workers-{lane}"));
    assert_eq!(resume.settings_dirs, Some(vec![repo.clone(), copy("docs")]));
    let pending = resume.pending_settings.as_ref().unwrap();
    assert_eq!(pending.dir, Some(copy("docs-check")));

    // Resume goes on in `docs`, and the other lane asks before its own next agent step. `busy`
    // ended meanwhile, so it isn't the step the run says it goes on from.
    req.access.set(BTreeMap::new());
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let resumed = events.iter().find_map(|event| match event {
        RunnerEvent::RunResumed {
            step_index,
            node_path,
            ..
        } => Some((*step_index, node_path)),
        _ => None,
    });
    assert_eq!(resumed, Some((report.before.index, &report.before.path)));
    assert_eq!(started_paths(&events)[0], report.before.path.to_string());
    assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
    let report = held(&events);
    assert_eq!(
        report.before.path,
        path("checks/workers/docs-check/next/next")
    );
    assert_eq!(
        report.resume.unwrap().settings_dirs,
        Some(vec![repo, copy("docs-check")])
    );
    assert_eq!(rec.prompt_texts(), ["Change settings", "Check docs"]);
}

/// A change to the agents' settings a lane made that nobody kept or undid comes in at the join,
/// and holds the run before its next agent step after the block, naming the lane.
#[test]
fn a_settings_change_the_join_brings_in_holds_the_run_before_the_next_agent_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script = writes_once(".claude/settings.json", "{\"hooks\": {}}", WritesBy::Edit);
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let nodes = || {
        vec![
            parallel(
                "checks",
                "after",
                "all",
                vec![
                    (
                        "a",
                        vec![agent_step("change", "done", None, "Change things", &[])],
                    ),
                    ("b", vec![shell("other", "done", "echo other > other.txt")]),
                ],
            ),
            agent_step("after", "done", None, "After", &[]),
        ]
    };
    let req = module_request(&repo, nodes(), runtime_root.clone(), modules(&host));
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::SettingsChanged, "{error:?}");
    let report = held(&events);
    assert_eq!(report.before.path.to_string(), "after/after");
    assert_eq!(
        report.hold.cause,
        "Claude changed the agents' settings in step 'Step change' of lane 'a'"
    );
    assert!(repo.join(".claude/settings.json").exists());
    assert!(repo.join("other.txt").exists());
    let mut resume = report.resume.expect("it can go on");
    assert_eq!(
        lane_copies_in(&runtime_root).len(),
        resume.lane_copies.len()
    );
    let pending = resume
        .pending_settings
        .take()
        .expect("the change is pending");
    assert_eq!(pending.lane.as_deref(), Some("a"));
    assert_eq!(pending.dir, None, "it's in the run's directory now");
    pending.change.undo(&repo).unwrap();

    let mut req = module_request(&repo, nodes(), runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(rec.prompt_texts(), ["Change things", "After"]);
    assert!(!repo.join(".claude/settings.json").exists());
}

/// Two lanes that changed the same settings file are asked about once, as it merged: the next agent
/// starts with all of it or none of it (BRUK-924).
#[test]
fn lanes_that_changed_one_settings_file_are_asked_about_together() {
    const SETTINGS: &str = ".claude/settings.json";
    const START: &str = "a\nb\nc\nd\ne\n";
    for undo in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(repo.join(".claude")).unwrap();
        fs::write(repo.join(SETTINGS), START).unwrap();
        init_repo(&repo);
        let saw = Arc::new(Mutex::new(String::new()));
        let seen = Arc::clone(&saw);
        let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
            let dir = session_dir(turn);
            let file = dir.join(SETTINGS);
            if dir.ends_with("lane-checks-workers-a") {
                fs::write(file, START.replace('a', "left")).unwrap();
            } else if dir.ends_with("lane-checks-workers-b") {
                fs::write(file, START.replace('e', "right")).unwrap();
            } else {
                *lock(&seen) = fs::read_to_string(file).unwrap();
            }
            turn.send(AgentEvent::message("Done."));
            turn.send(AgentEvent::MessageBoundary);
            Ok(PromptOutcome::new(StopReason::EndTurn))
        });
        let (host, rec) = fake_host(temp.path(), caps(), script);
        let lane = |id: &str| vec![agent_step(id, "done", None, "Change it", &[])];
        let nodes = vec![
            parallel(
                "checks",
                "after",
                "all",
                vec![("a", lane("left")), ("b", lane("right"))],
            ),
            agent_step("after", "done", None, "After", &[]),
        ];
        let mut req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
        let events = run_with(req.clone(), |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::SettingsChanged, "{error:?}");
        let report = held(&events);
        for part in ["'Step left' of lane 'a'", "'Step right' of lane 'b'"] {
            assert!(report.hold.cause.contains(part), "{}", report.hold.cause);
        }
        let mut resume = report.resume.unwrap();
        assert!(resume.other_settings.is_empty());
        let pending = resume.pending_settings.take().unwrap();
        let merged = "left\nb\nc\nd\nright\n";
        assert_eq!(fs::read_to_string(repo.join(SETTINGS)).unwrap(), merged);
        if undo {
            pending.change.undo(&repo).unwrap();
        }
        req.resume = Some(resume);
        let events = run_with(req, |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
        assert_eq!(*lock(&saw), if undo { START } else { merged });
        assert_eq!(rec.prompt_texts().len(), 3);
    }
}

#[test]
fn a_winning_lanes_settings_change_holds_the_parent_until_kept_or_undone() {
    const SETTINGS: &str = ".claude/settings.json";
    for undo in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let ready = temp.path().join("slow-ready");
        let wait = format!("touch '{}'; exec sleep 60", ready.display());
        let until_ready = format!("while [ ! -f '{}' ]; do sleep 0.02; done", ready.display());
        let nodes = vec![
            parallel(
                "checks",
                "after",
                "first",
                vec![
                    (
                        "slow",
                        vec![
                            agent_step("lose", "wait", None, "Losing change", &[]),
                            shell("wait", "done", &wait),
                        ],
                    ),
                    (
                        "winner",
                        vec![
                            shell("ready", "change", &until_ready),
                            agent_step("change", "done", None, "Change settings", &[]),
                        ],
                    ),
                ],
            ),
            agent_step("after", "done", None, "After", &[]),
        ];
        let lose = writes_once(SETTINGS, "{\"hooks\":{}}", WritesBy::Edit);
        let win = writes_once(SETTINGS, "{}", WritesBy::Edit);
        let (host, rec) = fake_host(
            temp.path(),
            caps(),
            Arc::new(move |turn| {
                if session_dir(turn).ends_with("lane-checks-workers-slow") {
                    lose(turn)
                } else {
                    win(turn)
                }
            }),
        );
        let mut req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
        let events = run_with(req.clone(), |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::SettingsChanged, "{error:?}");
        assert_eq!(rec.prompt_texts(), ["Losing change", "Change settings"]);
        assert!(events.iter().any(|event| {
            matches!(event, RunnerEvent::StepStatusChanged {
                node_path, status: RunStepStatus::Stopped, ..
            } if *node_path == path("checks/workers/slow/wait/wait"))
        }));

        let report = held(&events);
        assert_eq!(report.before.path, path("after/after"));
        let mut resume = report.resume.unwrap();
        assert!(
            resume.other_settings.is_empty(),
            "the stopped lane left a pending change"
        );
        let pending = resume.pending_settings.take().unwrap();
        assert_eq!(pending.lane.as_deref(), Some("winner"));
        assert_eq!(pending.change.paths().collect::<Vec<_>>(), [SETTINGS]);
        assert_eq!(pending.dir_or(&repo), repo);
        assert_eq!(fs::read_to_string(repo.join(SETTINGS)).unwrap(), "{}");
        if undo {
            pending.change.undo(pending.dir_or(&repo)).unwrap();
        }
        req.resume = Some(resume);
        let events = run_with(req, |_, _| {});
        let (status, error, _, _) = run_finished(&events);
        assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
        assert_eq!(
            rec.prompt_texts(),
            ["Losing change", "Change settings", "After"]
        );
        assert_eq!(repo.join(SETTINGS).exists(), !undo);
    }
}

/// An agent step in a parallel state's conflict handler (BRUK-177) resolves the conflict its
/// lanes' changes left in the run's directory, reading it in `conflicts` and `conflicts.files`;
/// once no conflict is left, the run goes on after the block.
#[test]
fn an_agent_in_on_merge_conflict_resolves_the_conflict_and_the_run_goes_on() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script = writes_once("README.md", "hello\nfrom both\n", WritesBy::Edit);
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let mut block = parallel(
        "checks",
        "after",
        "all",
        vec![
            (
                "one",
                vec![shell("one", "done", "printf 'hello\\none\\n' > README.md")],
            ),
            (
                "two",
                vec![shell("two", "done", "printf 'hello\\ntwo\\n' > README.md")],
            ),
        ],
    );
    with_resolution(
        &mut block,
        agent_step(
            "resolve",
            "verify",
            None,
            "Resolve {{ steps.merge_checks.conflicts }} in {{ steps.merge_checks.files }}",
            &[],
        ),
        None,
    );
    let nodes = vec![block, shell("after", "done", "cp README.md after.txt")];
    let req = module_request(&repo, nodes, runtime_root.clone(), modules(&host));
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let prompts = rec.prompt_texts();
    assert!(
        prompts.iter().any(|prompt| prompt.contains("Resolve")
            && prompt.contains("README.md")
            && prompt.contains("one")
            && prompt.contains("two")),
        "{prompts:?}"
    );
    assert_eq!(
        fs::read_to_string(repo.join("after.txt")).unwrap(),
        "hello\nfrom both\n"
    );
    assert!(lane_copies_in(&runtime_root).is_empty());
}

/// A judging agent in a `join: pick` block's `pick:` steps (BRUK-178) reads what each lane changed
/// and names the lane to keep in its reply, which is trimmed: only that lane's changes come into the
/// run's directory, and the steps after the block read it as `picked`.
#[test]
fn an_agent_picks_a_lane_and_only_its_changes_come_in() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("two\n"));
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let mut block = parallel(
        "attempts",
        "after",
        "pick",
        vec![
            (
                "one",
                vec![shell("one", "done", "printf 'hello\\none\\n' > README.md")],
            ),
            (
                "two",
                vec![shell(
                    "two",
                    "done",
                    "printf 'hello\\ntwo\\n' > README.md; echo two > two.txt",
                )],
            ),
        ],
    );
    let mut judge = agent_step("judge", "merge", None, "Keep one of these", &[]);
    judge.1["invoke"]["input"]["lanes"] = json!("{{ context.attempts.lanes }}");
    with_pick(&mut block, judge);
    let nodes = vec![
        block,
        agent_step(
            "after",
            "done",
            None,
            "Picked {{ context.attempts.picked }}",
            &[],
        ),
    ];
    let req = module_request(&repo, nodes, runtime_root.clone(), modules(&host));
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let prompts = rec.prompt_texts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    let (_, data) = prompts[0]
        .split_once("Successful lanes (JSON data)\n")
        .unwrap();
    let lanes: serde_json::Value = serde_json::from_str(data).unwrap();
    assert_eq!(lanes[0]["id"], "one");
    assert_eq!(lanes[1]["id"], "two");
    assert!(
        lanes[0]["changes"]["summary"]
            .as_str()
            .unwrap()
            .contains("README.md")
    );
    assert!(
        lanes[1]["changes"]["summary"]
            .as_str()
            .unwrap()
            .contains("2 files changed")
    );
    assert_eq!(prompts[1], "Picked two");
    assert_eq!(
        fs::read_to_string(repo.join("README.md")).unwrap(),
        "hello\ntwo\n"
    );
    assert_eq!(fs::read_to_string(repo.join("two.txt")).unwrap(), "two\n");
    assert!(lane_copies_in(&runtime_root).is_empty());
}

/// A step that changes nothing in the agents' settings, whatever else it changes, holds nothing,
/// and neither does a run whose last agent step changed them: no later agent step loads them.
#[test]
fn no_hold_when_a_step_leaves_the_agents_settings_as_they_were() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    fs::create_dir_all(repo.join(".claude")).unwrap();
    fs::write(repo.join(".claude/settings.json"), "{}\n").unwrap();
    let script = writes_once("README.md", "hello\nworld\n", WritesBy::Edit);
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        settings_workflow(),
        temp.path().join("rt"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(started_steps(&events), [0, 1, 2]);
    assert_eq!(rec.prompt_texts(), ["Change things", "Carry on"]);

    let script = writes_once(
        ".claude/settings.json",
        "{\"hooks\": {}}",
        WritesBy::Command,
    );
    let (host, _rec) = fake_host(temp.path(), caps(), script);
    let req = module_request(
        &repo,
        vec![
            agent_step("change", "after", None, "Change things", &[]),
            shell("after", "done", "echo after > after.txt"),
        ],
        temp.path().join("rt2"),
        modules(&host),
    );
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert!(repo.join("after.txt").exists());
}

/// A step that changed the agents' settings before it went quiet holds its run as timed out, and
/// Retry Step holds it again for the change before running the step again: its new session would
/// load what the last one changed.
#[test]
fn retry_step_after_a_step_that_changed_the_agents_settings_holds_for_the_change_first() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let prompts = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&prompts);
    let script: Arc<Script> = Arc::new(move |turn: &Turn<'_>| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            let dir = session_dir(turn);
            fs::create_dir_all(dir.join(".codex/rules")).unwrap();
            fs::write(dir.join(".codex/rules/default.rules"), "allow\n").unwrap();
            goes_quiet(turn)
        } else {
            turn.send(AgentEvent::message("Shipped."));
            turn.send(AgentEvent::MessageBoundary);
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }
    });
    let (host, rec) = fake_host(temp.path(), caps(), script);
    let runtime_root = temp.path().join("rt");
    let nodes = vec![agent_step("work", "done", None, "Ship", &[])];
    let mut req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    req.step_timeout = Some(QUIET);
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::TimedOut);
    let resume = held(&events).resume.unwrap();
    assert!(resume.pending_settings.is_some());

    // Retry Step: held before the step for the change, without running it.
    let mut req = module_request(&repo, nodes.clone(), runtime_root.clone(), modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    assert_eq!(run_finished(&events).0, RunExecutionState::SettingsChanged);
    assert!(started_steps(&events).is_empty());
    assert_eq!(rec.prompt_texts().len(), 1);
    let report = held(&events);
    assert_eq!(report.before.index, 0);
    let mut resume = report.resume.unwrap();
    assert_eq!(
        resume
            .pending_settings
            .as_ref()
            .unwrap()
            .change
            .paths()
            .collect::<Vec<_>>(),
        [".codex/rules/default.rules"]
    );

    // Kept: the step runs again.
    resume.pending_settings = None;
    let mut req = module_request(&repo, nodes, runtime_root, modules(&host));
    req.resume = Some(resume);
    let events = run_with(req, |_, _| {});
    let (status, error, _, _) = run_finished(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(rec.prompt_texts(), ["Ship", "Ship"]);
}

#[test]
fn fix_issue_opens_one_pr_only_after_approval_in_an_isolated_worktree() {
    exercise_builtin_pr("fix-issue", true);
    exercise_builtin_pr("fix-issue", false);
}

#[test]
fn review_and_open_pr_returns_one_url_only_after_approval_in_an_isolated_worktree() {
    exercise_builtin_pr("review-and-open-pr", true);
    exercise_builtin_pr("review-and-open-pr", false);
}

struct AuditRun {
    lose_result: &'static str,
    database: Arc<Mutex<factory_storage::ProjectDatabase>>,
    store: factory_storage::JournalStore,
    facts: Mutex<Vec<factory_workflow_runtime::audit::Observation>>,
}

impl AuditRun {
    fn new(repo: &Path, lose_result: &'static str) -> Self {
        let db = factory_storage::ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("fixture", repo, "main", "").unwrap();
        let database = Arc::new(Mutex::new(db));
        Self {
            lose_result,
            store: factory_storage::JournalStore::new(database.clone(), project.id),
            database,
            facts: Mutex::default(),
        }
    }

    fn export(&self, run_id: &str, outcome: &str) -> Vec<serde_json::Value> {
        use serde_json::Value;
        let bytes = lock(&self.database).audit_export(run_id).unwrap();
        let raw = std::str::from_utf8(&bytes).unwrap();
        for excluded in ["synthetic-secret", "test@example.com", "echo unexpected"] {
            assert!(!raw.contains(excluded));
        }
        let package: Value = serde_json::from_str(raw).unwrap();
        let manifest: Value =
            serde_json::from_str(package["manifest"]["body"].as_str().unwrap()).unwrap();
        assert_eq!(manifest["state"], "sealed");
        assert_eq!(manifest["outcome"], outcome);
        package["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|raw| {
                let record: Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
                let event: Value = serde_json::from_str(record["event"].as_str().unwrap()).unwrap();
                assert_eq!(event["run_id"], run_id);
                event
            })
            .collect()
    }
}

impl factory_workflow_runtime::journal::Store for AuditRun {
    fn commit(
        &self,
        journal: &factory_workflow_runtime::journal::Journal,
        events: &[String],
    ) -> Result<(), String> {
        journal.verify()?;
        self.store.commit(journal, events)
    }

    fn captures_audit(&self) -> bool {
        true
    }

    fn observe(
        &self,
        id: &str,
        fact: &factory_workflow_runtime::audit::Observation,
    ) -> Result<(), String> {
        if fact.action == self.lose_result {
            return Err("simulated lost result".into());
        }
        self.store.observe(id, fact)?;
        lock(&self.facts).push(fact.clone());
        Ok(())
    }
}

fn exercise_builtin_pr(builtin: &str, isolated: bool) {
    use crate::tests::{git_ok, login_shell_path_with, repo_with_origin, write_fake_cli};

    const TITLE: &str = "Fix 'status' $(echo unexpected)";
    const URL: &str = "https://example.test/owner/repo/pull/9";
    let temp = tempfile::tempdir().unwrap();
    let (origin, repo) = repo_with_origin(temp.path());
    let base = git_ok(&repo, &["rev-parse", "HEAD"]);
    // Include attempts that leave no trace in the refs, such as pushing an unchanged branch.
    let hooks = repo.join(".git/hooks");
    git_ok(
        &repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    for hook in ["pre-commit", "pre-push"] {
        write_fake_cli(
            &hooks,
            hook,
            &format!("#!/bin/sh\necho {hook} >> \"$FIXTURE/calls\"\n"),
        );
    }
    let bin = temp.path().join("bin");
    write_fake_cli(
        &bin,
        "gh",
        r#"#!/bin/sh
set -eu
echo "diagnostic from gh" >&2
case "$1/$2" in
  repo/view) echo '{"id":"R_ship","url":"https://example.test/owner/repo"}'; exit ;;
  api/--hostname) [ "$3" = example.test ] && echo 937; exit ;;
  pr/view)
    printf '{"url":"%s","headRefOid":"%s","headRepository":{"id":"R_ship"}}\n' "$EXPECTED_URL" "$(git rev-parse HEAD)"
    exit ;;
esac
[ "$1" = pr ] && [ "$3" = --head ] && [ "$4" = "$BRUK_RUN_BRANCH" ] || exit 1
git show "origin/$4:status.txt" | grep -qx fixed
echo "$2" >> "$FIXTURE/calls"
case "$2" in
  list) if [ -f "$FIXTURE/url" ]; then cat "$FIXTURE/url"; fi ;;
  create)
    [ "$5" = --title ] && [ "$6" = "$EXPECTED_TITLE" ] || exit 1
    echo "Creating pull request..."
    echo "$EXPECTED_URL" | tee "$FIXTURE/url" ;;
  *) exit 1 ;;
esac
"#,
    );
    let (host, _) = fake_host(
        temp.path(),
        caps(),
        Arc::new(|turn| {
            turn.send(AgentEvent::message(
                "Update the status file and verify the result.",
            ));
            Ok(PromptOutcome::new(StopReason::EndTurn))
        }),
    );
    let mut req = module_request(&repo, vec![], temp.path().join("rt"), modules(&host));
    req.use_isolated_worktrees = isolated;
    req.command_path = login_shell_path_with(bin);
    req.project_env = BTreeMap::from([
        ("FIXTURE".into(), temp.path().display().to_string()),
        ("EXPECTED_TITLE".into(), TITLE.into()),
        ("EXPECTED_URL".into(), URL.into()),
        // A project variable must never authorize a push from the project checkout.
        ("BRUK_RUN_BRANCH".into(), "main".into()),
    ]);
    let edit = if builtin == "fix-issue" && isolated {
        r#"if [ ! -f "$FIXTURE/tested" ]; then touch "$FIXTURE/tested"; echo "synthetic-secret" >&2; exit 7; fi; echo fixed > status.txt"#
    } else {
        "echo fixed > status.txt"
    };
    let review = |id: &str, next: &str| {
        invoke(
            id,
            next,
            "Review",
            "composite/review-and-open-pr",
            json!({"summary":TITLE}),
        )
    };
    let (mut chart, first_url) = if builtin == "fix-issue" {
        let mut chart = req
            .catalog
            .resolve_workflow(builtin)
            .unwrap()
            .document()
            .unwrap()
            .authored()
            .clone();
        req.inputs = BTreeMap::from([
            ("issue".into(), "#7".into()),
            ("run.title".into(), TITLE.into()),
            ("test_command".into(), edit.into()),
        ]);
        chart["states"]["publish"]["invoke"]["onDone"][0]["target"] = json!("again");
        (chart, "{{ steps.open_pr.stdout }}")
    } else {
        (
            machine(
                "work",
                vec![shell("edit", "first", edit), review("first", "again")],
            ),
            "{{ steps.first.pr_url }}",
        )
    };
    chart["states"]["again"] = review("again", "urls").1;
    chart["states"]["urls"] = shell("urls", "done", r#"printf '%s\n' "$FIRST" "$AGAIN""#).1;
    chart["states"]["urls"]["invoke"]["input"]["env"] =
        json!({"FIRST":first_url,"AGAIN":"{{ steps.again.pr_url }}"});
    req.workflow = definition(chart);
    let branch = if builtin == "fix-issue" {
        "agent/issue-7-run-1".to_owned()
    } else {
        format!("agent/{}-run-1", req.workflow.id)
    };
    let calls = temp.path().join("calls");
    let mut gates = 0;
    let store = Arc::new(AuditRun::new(&repo, ""));
    let run_id = req.run_id.clone();
    if builtin == "fix-issue" {
        req.work_key = Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new("tracker"),
            factory_types::WorkKind::Issue,
            7,
        ));
    }
    let frozen = req.catalog.charts.freeze_document(&req.workflow).unwrap();
    let launch = crate::chart::Launch {
        frozen,
        registry: req.catalog.charts.registry.clone(),
        task: TITLE.into(),
        journal: None,
        store: store.clone(),
        input_keys: vec![],
    };
    let worktree = req.runtime_root.join(crate::RUN_WORKTREE_DIR);
    let (control, rx) = crate::chart::spawn(req, launch);
    let mut events = vec![];
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(30)) {
        let event = &event;
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            if gates == 0 {
                assert!(!calls.exists());
                assert_eq!(
                    git_ok(&origin, &["branch", "--format=%(refname:short)"]),
                    "main"
                );
                assert_eq!(git_ok(&repo, &["rev-list", "--count", "--all"]), "1");
            }
            gates += 1;
            let answer = if builtin == "fix-issue" && isolated && gates == 1 {
                GateDecision::RequestChanges {
                    note: Some("synthetic-secret".into()),
                }
            } else {
                if builtin == "fix-issue" && isolated && gates == 2 {
                    let later = worktree.join("another.txt");
                    fs::write(&later, "extra").unwrap();
                    assert!(!control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
                    assert!(!calls.exists());
                    fs::remove_file(later).unwrap();
                }
                GateDecision::Approve { note: None }
            };
            assert!(control.resolve_gate(gate_id, answer));
            if builtin == "fix-issue" && isolated && gates == 2 {
                // The review check is not a lock. Publication records
                // the later checkout separately from what was approved.
                fs::write(worktree.join("another.txt"), "extra").unwrap();
            }
        }
        events.push(event.clone());
        if matches!(event, RunnerEvent::RunFinished { .. }) {
            break;
        }
    }
    let signed = store.export(&run_id, if isolated { "succeeded" } else { "failed" });
    let facts = lock(&store.facts);
    assert!(!format!("{facts:?}").contains("synthetic-secret"));
    assert!(!format!("{facts:?}").contains(TITLE));
    assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), base);
    assert_eq!(git_ok(&origin, &["rev-parse", "main"]), base);
    let (status, error, ..) = run_finished(&events);
    if isolated {
        assert_eq!(
            status,
            RunExecutionState::Succeeded,
            "{error:?} {events:#?}"
        );
        assert_eq!(gates, if builtin == "fix-issue" { 3 } else { 2 });
        let mut history = factory_workflows::WorkflowRunViewData::default();
        for event in &events {
            apply_runner_event_to_view_data(&mut history, event);
        }
        assert_eq!(history.facts.pull_requests, [URL]);
        assert!(history.facts.ended_ms.is_some());
        let by_action = |name| {
            facts
                .iter()
                .find(|f| f.action == name)
                .unwrap_or_else(|| panic!("Missing {name}: {facts:?}"))
        };
        let push = by_action("git.push.result");
        let create = by_action("pr.create.result");
        let reuse = by_action("pr.reuse");
        assert_eq!(push.fields["remote_ref"], format!("refs/heads/{branch}"));
        assert_eq!(push.fields["pushed_commit"], create.fields["pr_head"]);
        assert!(signed.iter().any(|e| e["action"] == "pr.create.result"
            && e["actor"]["id"] == "937"
            && e["fields"]["pr_head"] == push.fields["pushed_commit"]
            && e["fields"]["operation_id"] == push.fields["operation_id"]));
        let decisions: Vec<_> = signed
            .iter()
            .filter(|e| e["action"] == "gate.answer")
            .collect();
        assert_eq!(decisions.len(), gates);
        if builtin == "fix-issue" {
            assert!(
                signed
                    .iter()
                    .any(|e| e["action"] == "run.start" && e["fields"]["work_number"] == "7")
            );
            assert_eq!(decisions[0]["fields"]["choice"], "request_changes");
            assert_eq!(decisions[1]["fields"]["choice"], "approve");
            assert!(
                signed
                    .iter()
                    .any(|e| e["action"] == "shell.result" && e["fields"]["exit_code"] == "7")
            );
        }
        assert_eq!(push.fields["operation_id"], create.fields["operation_id"]);
        assert_ne!(
            push.fields["suboperation_id"],
            create.fields["suboperation_id"]
        );
        assert_eq!(push.actor.kind, "unknown");
        assert_eq!(create.actor.kind, "publisher");
        assert_eq!(create.actor.id, "937");
        assert_eq!(create.fields["repository_id"], "R_ship");
        assert_eq!(create.fields["pr_repository_id"], "R_ship");
        assert_eq!(create.fields["pull_request"], "9");
        assert_eq!(reuse.actor.kind, "unknown");
        assert_eq!(reuse.fields["pull_request"], "9");
        assert_eq!(
            by_action("review.snapshot").fields["candidate_revision"],
            "unknown"
        );
        assert_eq!(
            by_action("git.commit").fields["author_email"],
            "test@example.com"
        );
        if builtin == "fix-issue" {
            let checks: Vec<_> = facts
                .iter()
                .filter(|f| f.action == "shell.result" && f.fields["invocation"] == "run_tests")
                .collect();
            assert_eq!(checks.len(), 2);
            assert_eq!(checks[0].fields["exit_code"], "7");
            assert_eq!(checks[1].fields["exit_code"], "0");
            assert_ne!(checks[0].fields["attempt"], checks[1].fields["attempt"]);
            assert_eq!(checks[0].outcome, "failed");
            let gates: Vec<_> = facts
                .iter()
                .filter(|f| f.action == "review.snapshot")
                .collect();
            assert_ne!(gates[0].fields["gate_id"], gates[1].fields["gate_id"]);
            let publishing = facts
                .iter()
                .find(|f| f.action == "shell.dispatch" && f.fields["invocation"] == "open_pr")
                .unwrap();
            assert_ne!(
                gates[1].fields["snapshot_sha256"],
                publishing.fields["snapshot_sha256"]
            );
            assert!(
                by_action("agent.session")
                    .fields
                    .contains_key("agent_revision")
            );
        } else {
            // The PR's head is available to join with CI despite no local test step.
            assert!(!facts.iter().any(|f| f.fields["invocation"] == "run_tests"));
        }
        assert_eq!(
            fs::read_to_string(calls).unwrap(),
            "pre-commit\npre-push\nlist\ncreate\npre-push\nlist\n"
        );
        assert_eq!(
            git_ok(&origin, &["show", &format!("{branch}:status.txt")]),
            "fixed"
        );
        assert_eq!(
            git_ok(&origin, &["log", "-1", "--format=%s", &branch]),
            TITLE
        );
        assert_eq!(git_ok(&origin, &["rev-list", "--count", &branch]), "2");
        let urls = events.iter().find_map(|event| match event {
            RunnerEvent::StepFinished {
                node_path,
                output_preview,
                ..
            } if node_path == &path("urls/urls") => Some(output_preview),
            _ => None,
        });
        assert_eq!(urls.unwrap(), &format!("{URL}\n{URL}"));
    } else {
        assert_eq!(status, RunExecutionState::Failed, "{error:?}");
        assert!(!facts.iter().any(|f| f.action.starts_with("pr.")));
        assert_eq!(gates, 1);
        assert!(format!("{events:?}").contains("requires this run's isolated worktree"));
        assert!(!calls.exists());
        assert!(git_ok(&repo, &["diff", "--cached", "--name-only"]).is_empty());
        assert_eq!(git_ok(&repo, &["diff", "--name-only"]), "status.txt");
        assert_eq!(
            git_ok(&origin, &["branch", "--format=%(refname:short)"]),
            "main"
        );
    }
}

#[test]
fn chart_dispatches_a_real_agent_session_once() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let (host, rec) = fake_host(
        temp.path(),
        caps(),
        Arc::new(|_| Ok(PromptOutcome::new(StopReason::EndTurn))),
    );
    let req = module_request(&repo, vec![], temp.path().join("rt"), modules(&host));
    let run = crate::chart::tests::run(
        req,
        Default::default(),
        r#"
id: test
initial: task
states:
  task:
    invoke: {id: inspect, src: bruk.agent, input: {prompt: inspect}, onDone: {target: done}}
  done: {type: final}
"#,
    );
    assert_eq!(
        run.execution.status(),
        factory_workflows::machine::Status::Done,
        "{:?}",
        run.execution.error()
    );
    assert_eq!(rec.prompt_texts().len(), 1);
}

#[test]
fn publication_recovery_preserves_uncertainty_and_reuses_remote_effects() {
    use crate::{
        chart::{self, Launch},
        recovery::Providers,
        tests::*,
    };
    use factory_workflow_runtime::journal::Verification;

    for lost in ["git.push.result", "pr.create.result"] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let hooks = repo.join(".git/hooks");
        git_ok(
            &repo,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        write_fake_cli(
            &hooks,
            "pre-push",
            "#!/bin/sh\necho push >> \"$FIXTURE/mutations\"\n",
        );
        let bin = temp.path().join("bin");
        write_fake_cli(
            &bin,
            "gh",
            r#"#!/bin/sh
set -eu
case "$1/$2" in
  repo/view) echo '{"id":"R_sample","url":"https://example.test/org/repo"}' ;;
  api/--hostname) echo 'revoked synthetic-secret' >&2; exit 1 ;;
  pr/view)
    printf '{"url":"%s","headRefOid":"%s"}\n' "$(cat "$FIXTURE/url")" "$(git rev-parse HEAD^)" ;;
  pr/list) if [ -f "$FIXTURE/url" ]; then cat "$FIXTURE/url"; fi ;;
  pr/create)
    echo create >> "$FIXTURE/mutations"
    echo https://example.test/org/repo/pull/7 | tee "$FIXTURE/url" ;;
  *) exit 1 ;;
esac
"#,
        );
        let mut request = tool_only_request(&repo, NO_WORK, temp.path().join("rt"));
        request.command_path = login_shell_path_with(bin);
        request
            .project_env
            .insert("FIXTURE".into(), temp.path().display().to_string());
        // PR before CI. There is no review or test invocation in this chart.
        let doc = request
            .catalog
            .resolve_workflow("fix-issue")
            .unwrap()
            .document()
            .unwrap();
        let body = doc.machine()["states"]["publish"]["invoke"]["input"]["command"]
            .as_str()
            .unwrap();
        request.workflow = definition(machine(
            "ship",
            vec![
                shell("edit", "publish", "echo fixed > status.txt"),
                shell("publish", "done", body),
            ],
        ));
        let store = Arc::new(AuditRun::new(&repo, lost));
        let registry = &request.catalog.charts.registry;
        let launch = |journal| Launch {
            frozen: request
                .catalog
                .charts
                .freeze_document(&request.workflow)
                .unwrap(),
            registry: registry.clone(),
            journal,
            store: store.clone(),
            task: "Ship".into(),
            input_keys: vec![],
        };
        let run = |journal| {
            let (_, events) = chart::spawn(request.clone(), launch(journal));
            let events = events.into_iter().collect::<Vec<_>>();
            run_finished(&events).0
        };
        assert_eq!(run(None), RunExecutionState::Interrupted);
        let mut saved = {
            let db = lock(&store.database);
            let project = db.list_projects().unwrap()[0].id;
            db.workflow_journal(project, &request.run_id)
                .unwrap()
                .unwrap()
        };
        let operation = saved.issued()[0].operation_id();
        let cancel = CancelToken::new();
        let access = Providers {
            request: &request,
            cancel: &cancel,
        };
        saved.recover(registry, &access, &*store).unwrap();
        assert_eq!(
            saved.issued()[0].evidence().unwrap().outcome,
            Verification::Unknown
        );
        assert!(saved.continue_run(registry, &access, &*store).is_err());
        saved
            .confirm_retry(operation, registry, &access, &*store)
            .unwrap();
        saved.continue_run(registry, &access, &*store).unwrap();
        assert_eq!(run(Some(saved)), RunExecutionState::Succeeded);
        assert_eq!(
            fs::read_to_string(temp.path().join("mutations")).unwrap(),
            "push\ncreate\n"
        );
        let facts = lock(&store.facts);
        let find = |name| {
            facts
                .iter()
                .find(|f| f.action == name)
                .unwrap_or_else(|| panic!("missing {name}"))
        };
        let signed = store.export(&request.run_id, "succeeded");
        assert!(signed.iter().any(|e| e["action"] == "git.push.reconcile"
            && e["outcome"] == "unknown"
            && e["fields"]["operation_id"] == operation.to_string()));
        assert!(
            !signed
                .iter()
                .any(|e| e["action"] == "gate.answer" || e["action"] == lost)
        );
        let push = find("git.push.dispatch");
        let observed = find("git.push.reconcile");
        // A local origin cannot inherit the GitHub CLI's default PR repository.
        for fact in facts
            .iter()
            .filter(|fact| fact.action.starts_with("git.push."))
        {
            assert_eq!(fact.fields["repository_id"], "unknown");
            assert_eq!(fact.fields["repository_host"], "unknown");
        }
        assert_eq!(
            observed.fields["remote_head"],
            push.fields["candidate_revision"]
        );
        assert_eq!(
            observed.fields["suboperation_id"],
            push.fields["suboperation_id"]
        );
        assert_eq!(observed.outcome, "unknown");
        assert!(facts.iter().all(|fact| fact.action != lost));
        assert_eq!(find("pr.create.dispatch").actor.kind, "unknown");
        assert!(!format!("{facts:?}").contains("synthetic-secret"));
        let pr = find(if lost == "pr.create.result" {
            "pr.reconcile"
        } else {
            "pr.create.result"
        });
        assert_eq!(pr.fields["pull_request"], "7");
        assert_ne!(pr.fields["pr_head"], observed.fields["remote_head"]);
        assert!(!facts.iter().any(|f| f.action == "review.snapshot"));
    }
}

#[cfg(unix)]
mod artifacts;
mod steering;

#[test]
fn concurrent_runs_keep_separate_logins_and_homes_on_each_dispatch() {
    use factory_workflows::run_accounts::{RunAccount, RunAccounts};
    let temp = tempfile::tempdir().unwrap();
    let (host, rec) = fake_host(temp.path(), caps(), ends_well());
    let provider = AgentProviderId::from_static("claude");
    let work = "claude:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let make = |account: &str, name: &str, automatic: bool| {
        let repo = temp.path().join(name);
        init_repo(&repo);
        let mut req = module_request(
            &repo,
            vec![
                agent_step("work", "review", None, "Go", &[]),
                agent_step("review", "done", None, "Review", &[]),
            ],
            temp.path().join(format!("rt-{name}")),
            modules(&host),
        );
        req.run_id = name.into();
        req.access = RunAccess::bound(RunAccounts {
            default_provider: provider.clone(),
            model_override: None,
            agent_defaults: BTreeMap::new(),
            automatic,
            agents: vec![StepAgent {
                provider: provider.clone(),
                model: None,
            }],
            original: [(
                provider.clone(),
                RunAccount {
                    id: account.into(),
                    name: name.into(),
                },
            )]
            .into(),
            changes: Vec::new(),
            dispatches: Vec::new(),
        });
        req
    };
    let personal = make("claude", "Personal", false);
    let office = make(work, "Work", true);
    let run = |req: WorkflowRunRequest| {
        let access = req.access.clone();
        let events = run_with(req, |_, _| {});
        assert_eq!(
            run_finished(&events).0,
            RunExecutionState::Succeeded,
            "{events:?}"
        );
        let saved = access.snapshot().unwrap();
        assert_eq!(saved.dispatches.len(), 2);
        for attempt in &saved.dispatches {
            assert_eq!(saved.selected(&provider), Some(&attempt.account));
        }
    };
    std::thread::scope(|s| {
        s.spawn(|| run(personal));
        s.spawn(|| run(office));
    });
    let accounts = lock(&rec.accounts);
    assert_eq!(accounts.len(), 4);
    let home = &accounts.iter().find(|(id, _, _)| id == "claude").unwrap().1;
    assert_eq!(accounts.iter().filter(|(id, _, _)| id == work).count(), 2);
    for (id, dir, automatic) in accounts.iter() {
        assert_eq!(*automatic, id == work);
        if id == work {
            assert_eq!(*dir, home.join("accounts").join(work.replace(':', "-")));
        } else {
            assert_eq!(dir, home);
        }
    }
}

#[test]
fn both_accounts_survive_parallel_work_inside_a_composite() {
    use factory_workflows::run_accounts::{RunAccount, RunAccounts};
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let rec = Arc::new(Recorded::default());
    let modules = ["claude", "codex"]
        .into_iter()
        .map(|provider| {
            Arc::new(FakeModule {
                agent: Arc::new(ScriptedAgent {
                    provider,
                    capabilities: caps(),
                    side_effects: Default::default(),
                    script: ends_well(),
                    rec: rec.clone(),
                    open_check: None,
                }),
            }) as Arc<dyn Module>
        })
        .collect();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(temp.path().join("modules")),
        modules,
    ));
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let claude = AgentProviderId::from_static("claude");
    let codex = AgentProviderId::from_static("codex");
    let providers = [claude.clone(), codex.clone()];
    let agents = AgentModules::new(ModuleHostSlot::running(host), providers.clone());
    let pair = parallel(
        "both",
        "done",
        "all",
        vec![
            (
                "a",
                vec![agent_step("plan", "done", Some("reviewer"), "Plan", &[])],
            ),
            (
                "b",
                vec![invoke(
                    "review",
                    "done",
                    "Review",
                    "bruk.agent",
                    json!({"agent":"reviewer","prompt":"Review","provider":"codex"}),
                )],
            ),
        ],
    );
    let composites = repo.join(".agents/bruk/composites");
    fs::create_dir_all(&composites).unwrap();
    fs::write(
        composites.join("pair.yaml"),
        machine("pair", vec![pair]).to_string(),
    )
    .unwrap();
    let mut req = module_request(
        &repo,
        vec![
            agent_step("setup", "check", None, "Prepare", &[]),
            invoke("check", "done", "Check", "composite/pair", json!({})),
        ],
        temp.path().join("runtime"),
        agents,
    );
    req.catalog = BrukCatalog::load_for_project(&repo);
    req.use_isolated_worktrees = true;
    let steps = factory_workflows::agent_steps(
        &req.workflow,
        factory_workflows::StepAgentDefaults {
            catalog: &req.catalog,
            default_provider: &claude,
            model_override: None,
        },
    );
    let work = "claude:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let personal = "codex:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    req.access = RunAccess::bound(RunAccounts {
        automatic: true,
        default_provider: claude.clone(),
        model_override: None,
        agent_defaults: Default::default(),
        agents: steps.into_iter().map(|s| s.agent).collect(),
        original: [
            (
                claude,
                RunAccount {
                    id: work.into(),
                    name: "Work".into(),
                },
            ),
            (
                codex,
                RunAccount {
                    id: personal.into(),
                    name: "Personal".into(),
                },
            ),
        ]
        .into(),
        changes: vec![],
        dispatches: vec![],
    });
    let access = req.access.clone();
    let events = run_with(req, |_, _| {});
    assert_eq!(
        run_finished(&events).0,
        RunExecutionState::Succeeded,
        "{:?}",
        run_finished(&events).1
    );
    let mut actual = lock(&rec.accounts)
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    actual.sort();
    assert_eq!(actual, [work, work, personal]);
    let accounts = access.snapshot().unwrap();
    assert_eq!(accounts.dispatches.len(), 3);
    assert!(
        accounts
            .dispatches
            .iter()
            .all(|d| Some(&d.account) == accounts.selected(&d.provider))
    );
}

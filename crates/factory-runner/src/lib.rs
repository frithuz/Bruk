//! Real local workflow execution engine, git worktree isolation, live transcript streaming,
//! approval gate signaling, and live `git diff` capture.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_config::{
    SandboxNetworkPolicy,
    inbox::ReviewFileStat,
    mcp::{McpOrigin, McpProblem, load_project_mcp},
};
use factory_github::github::{GH_DEBUG_ENV_VARS, GitHubAuth, resolve_gh_binary};
use factory_module_api::{
    CancelToken,
    agent::UsageReport,
    issues::IssueProject,
    settings::SettingsMap,
    steps::{StepLogEntry, StepLogLevel},
};
use factory_modules::{ChildOutcome, SessionEnvironment, StepRunRequest};
use factory_secrets::{
    CancellationToken, ResolvedSecrets, RunSecretsCache, SecretId, SecretProblem, SecretRedactor,
    SecretResolver, SecretsCache,
};
use factory_types::{
    AgentProviderId, ChildCommand, ChildError, ChildOutput, DiffFileChange, ExitField,
    ExitOperator, IssueSourceAuthMode, LoopExhaustedAction, LoopRepeatMode, ProjectId,
    ProjectSandboxMode, ProviderLabel, SubagentEnd, SubagentStatus,
};
use factory_workflows::{
    definitions::{
        AgentTaskStepDef, BrukCatalog, CatalogError, CommentOnIssueStepDef, CompositeStepDef,
        LoopNodeDef, ModuleStepDef, OpenPullRequestStepDef, SetIssueStatusStepDef,
        ShellCommandStepDef, WorkflowDef, WorkflowNodeDef, check_step_ids,
    },
    run_hold::{
        AgentStepRef, HeldStep, LoopStepCapture, ResumeFrame, RunResume, StepAgent,
        StepAgentDefaults, StepSettingsChange, agent_steps, loop_fallback,
    },
    shell_safety::workflow_shell_step_problems,
    step_context::{
        StepContextBundle, StepMcpScope, TemplateContext, compile_step_context,
        default_step_runtime_dir,
    },
    workflow_run::{
        RunExecutionState, RunStepDetail, RunStepStatus, RunUsage, StepAgentInfo, StepGitInfo,
        StepOutputChip, StepProgressInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
        ToolStatusTone, WorkflowRunViewData,
    },
    workflows_overview::module_step_actor,
};

mod agent_module;
#[cfg(test)]
mod agent_module_tests;
#[cfg(test)]
mod module_step_tests;

pub use factory_modules::{AgentModules, PermissionAnswer, PermissionPrompt, PromptSettled};

/// The file in a run's runtime directory that holds the scratch git index its diffs are taken
/// with, so taking them never writes the repository's own index.
const RUN_DIFF_INDEX_FILE: &str = "diff-index";

/// The folder of a run's runtime directory (`runs/<run_id>`) its isolated worktree is checked
/// out in.
pub const RUN_WORKTREE_DIR: &str = "worktree";

/// How long the `git push` that opens a pull request may take. It waits on the remote, and one
/// that stops answering would otherwise hold the run until someone stops it.
const GIT_PUSH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How long `gh pr create` may take, for the same reason as [`GIT_PUSH_TIMEOUT`].
const GH_PR_CREATE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// Errors produced by workflow runner setup or execution.
#[derive(Debug, Error)]
pub enum RunnerError {
    #[error("workflow '{0}' has no executable steps")]
    EmptyWorkflow(String),
    #[error("step context error: {0}")]
    StepContext(#[from] factory_workflows::step_context::StepContextError),
    #[error("process execution failed: {0}")]
    Process(String),
    #[error("composite '{0}' was not found in catalog")]
    CompositeNotFound(String),
    #[error("run stopped by operator")]
    Stopped,
    #[error("{0}")]
    Mcp(String),
    #[error("{0}")]
    Secret(String),
    #[error("{0}")]
    Worktree(String),
    #[error("this workflow can't run: its composites use themselves ({0})")]
    CompositeCycle(String),
    #[error("this workflow can't run: {0}")]
    UnsafeShellStep(factory_workflows::ShellStepProblem),
    /// A step's id isn't an identifier, so it can't be trusted in anything named after it.
    #[error("this workflow can't run: {0}")]
    InvalidStepId(CatalogError),
    /// An agent step that ran through the agent's module failed.
    #[error("{0}")]
    AgentModule(String),
    /// A step of a type a module contributes (`step.type`) failed, or couldn't run.
    #[error("{0}")]
    ModuleStep(String),
    /// The run stopped before a step: a step it could still reach uses an agent or model that
    /// can't be reached (BRUK-105). Or it stopped at an agent step whose agent went quiet for the
    /// project's step timeout (BRUK-116), turned out to be signed out (BRUK-117), or moved its
    /// checkout in a read-only step in a way Bruk doesn't undo (BRUK-131). Or it stopped before an
    /// agent step because an earlier step changed the agents' settings, hooks or rules
    /// (BRUK-154).
    #[error("held at step '{}': {}", .0.before.title, .0.hold.cause)]
    Held(Box<RunHeldAt>),
    /// A held run couldn't go on from where it stopped: its workflow no longer has the steps it
    /// stopped among.
    #[error("this run can't go on from where it stopped: {0}")]
    Resume(String),
}

/// Why an agent or model can't run a step now, as Bruk's settings say. A run stops before its
/// next step when a step it could still reach uses one, rather than failing at that step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHold {
    /// The agent needs signing in (or installing) again, rather than the run being frozen.
    pub needs_sign_in: bool,
    /// What can't be reached, naming the agent or the model.
    pub cause: String,
}

impl AgentHold {
    /// The state a run held for this takes.
    pub fn state(&self) -> RunExecutionState {
        if self.needs_sign_in {
            RunExecutionState::NeedsSignIn
        } else {
            RunExecutionState::Frozen
        }
    }
}

/// Which agents and models can't run a step now, kept up to date by whoever started the run
/// while it goes (Bruk follows agents being added and removed, modules turned on and off, agents
/// signing in and out, and the models they list). The run looks before each step.
#[derive(Clone, Default)]
pub struct RunAccess(Arc<Mutex<BTreeMap<StepAgent, AgentHold>>>);

impl RunAccess {
    pub fn new() -> Self {
        Self::default()
    }

    /// Says which agents and models can't run a step now: any not in `holds` can.
    pub fn set(&self, holds: BTreeMap<StepAgent, AgentHold>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = holds;
    }

    /// Why `agent` can't run a step now, if it can't.
    pub fn hold_for(&self, agent: &StepAgent) -> Option<AgentHold> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(agent)
            .cloned()
    }
}

impl std::fmt::Debug for RunAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let holds = self.0.lock().map(|holds| holds.len()).unwrap_or_default();
        f.debug_struct("RunAccess").field("holds", &holds).finish()
    }
}

/// Where a run stopped before a step it can't go on to, as [`RunnerError::Held`] carries it up
/// from that step.
#[derive(Debug)]
pub struct RunHeldAt {
    /// The step it stopped before, or the agent step that timed out or found its agent signed
    /// out.
    pub before: HeldStep,
    /// The first step ahead that can't run, and why; the step itself when it timed out or found
    /// its agent signed out.
    pub blocked: AgentStepRef,
    pub hold: AgentHold,
    /// Every agent step the run could still reach, the one it is held at included.
    pub ahead: Vec<AgentStepRef>,
    /// Set when the step `before` timed out (BRUK-116): its agent sent nothing for this long.
    pub quiet: Option<Duration>,
    /// For a step `before` that timed out while its agent waited for subagents: the ones still
    /// running, which had gone quiet too (BRUK-123), as people read them (`Reviewer
    /// (reviewer-1)`).
    pub quiet_subagents: Vec<String>,
    /// Set when the step `before` found its agent signed out (BRUK-117): its session or turn
    /// failed with the agent's auth error. Going on runs it again, once the agent is signed in.
    pub signed_out: bool,
    /// Set when the step `before`, read-only, moved its checkout in a way Bruk doesn't undo
    /// (BRUK-131): what its agent did, for people to read after its name ("checked out `fix` in
    /// place of `main`"). Going on runs it again.
    pub moved: Option<String>,
    /// Set when the run stopped before the agent step `before` because an earlier step changed the
    /// agents' settings, hooks or rules (BRUK-154), which the run's resume keeps
    /// ([`RunResume::pending_settings`]) until someone keeps the change or puts those files back.
    pub settings_changed: bool,
    /// Where the run is in its workflow, innermost first, filled in on the way up.
    frames: Vec<ResumeFrame>,
}

impl RunHeldAt {
    /// The state a run held here takes.
    pub fn state(&self) -> RunExecutionState {
        held_state(&self.hold, self.quiet, self.settings_changed)
    }

    /// How the step `before` ended, when the run is held at it (it timed out, found its agent
    /// signed out, or moved its checkout) rather than before it.
    fn step_status(&self) -> Option<RunStepStatus> {
        if self.quiet.is_some() {
            Some(RunStepStatus::TimedOut)
        } else if self.signed_out {
            Some(RunStepStatus::NeedsSignIn)
        } else if self.moved.is_some() {
            Some(RunStepStatus::Failed)
        } else {
            None
        }
    }
}

/// What a run that stopped before a step, or was held at one, reports
/// ([`RunnerEvent::RunHeld`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunHoldReport {
    /// The step it stopped before, or the agent step that timed out or found its agent signed
    /// out, which going on runs again.
    pub before: HeldStep,
    /// The first step ahead that can't run, and why; the step itself when it timed out or found
    /// its agent signed out.
    pub blocked: AgentStepRef,
    pub hold: AgentHold,
    /// Every agent step the run could still reach, the one it is held at included.
    pub ahead: Vec<AgentStepRef>,
    /// Set when the step `before` timed out (BRUK-116): its agent sent nothing for this long.
    pub quiet: Option<Duration>,
    /// For a step `before` that timed out while its agent waited for subagents: the ones still
    /// running, which had gone quiet too (BRUK-123), as people read them (`Reviewer
    /// (reviewer-1)`).
    pub quiet_subagents: Vec<String>,
    /// Set when the step `before` found its agent signed out (BRUK-117), itself or through one of
    /// its subagents (BRUK-126), so whoever started the run checks the agent again at once.
    pub signed_out: bool,
    /// Set when the step `before`, read-only, moved its checkout in a way Bruk doesn't undo
    /// (BRUK-131): what its agent did, for people to read after its name.
    pub moved: Option<String>,
    /// Set when the run stopped before the agent step `before` because an earlier step changed the
    /// agents' settings, hooks or rules (BRUK-154): `resume` has the change.
    pub settings_changed: bool,
    /// Where it goes on from; `None` when it stopped before it started.
    pub resume: Option<RunResume>,
}

impl RunHoldReport {
    /// The state the run is held in.
    pub fn state(&self) -> RunExecutionState {
        held_state(&self.hold, self.quiet, self.settings_changed)
    }
}

/// Timed out when the step went quiet, waiting for its settings change to be kept or undone when
/// an earlier step changed the agents' settings, and otherwise as the agent hold says.
fn held_state(
    hold: &AgentHold,
    quiet: Option<Duration>,
    settings_changed: bool,
) -> RunExecutionState {
    if quiet.is_some() {
        RunExecutionState::TimedOut
    } else if settings_changed {
        RunExecutionState::SettingsChanged
    } else {
        hold.state()
    }
}

/// Complete configuration passed to [`spawn_workflow_run`] or [`execute_workflow_blocking`].
#[derive(Debug, Clone)]
pub struct WorkflowRunRequest {
    pub run_id: String,
    pub run_number: u32,
    pub project_id: ProjectId,
    pub project_name: String,
    pub project_root: PathBuf,
    pub default_branch: String,
    pub workflow: WorkflowDef,
    pub catalog: BrukCatalog,
    pub inputs: BTreeMap<String, String>,
    pub issue_number: Option<u32>,
    /// The project's issue source (`issues.backend`), which the issue steps comment on, label
    /// and move the run's issue through. `None` when the project's source isn't one steps can
    /// reach (itsaplan, for now).
    pub issue_source: Option<RunIssueSource>,
    /// The repository pull requests are opened on.
    pub github_repo: Option<String>,
    pub github_auth: Option<GitHubAuth>,
    /// GitHub sign-in mode (used with `github_pat_secret_id` for off-UI-thread PAT resolution).
    pub github_auth_mode: IssueSourceAuthMode,
    /// Optional `Internal { purpose: GitHubPat }` secret id resolved on the runner thread.
    pub github_pat_secret_id: Option<SecretId>,
    /// Optional off-UI-thread secret resolver for Env & Internal secrets.
    pub secret_resolver: Option<Arc<SecretResolver>>,
    pub default_provider: AgentProviderId,
    pub default_sandbox: ProjectSandboxMode,
    pub model_override: Option<String>,
    pub use_isolated_worktrees: bool,
    pub branch_prefix: String,
    pub open_prs_as_draft: bool,
    pub link_pr_closes_issue: bool,
    pub project_env: BTreeMap<String, String>,
    /// `PATH` searched for helper CLIs such as `gh`.
    pub path_env: Option<OsString>,
    /// `SSH_AUTH_SOCK` for pushing the run's branch (Settings › Advanced), when configured.
    pub ssh_auth_sock: Option<String>,
    pub runtime_root: Option<PathBuf>,
    /// The module host that runs every agent step.
    pub agent_modules: AgentModules,
    /// How workspace-write steps answer network requests and sandbox escapes: the project's
    /// policy.
    pub sandbox_network: SandboxNetworkPolicy,
    /// Which agents and models can't run a step now. The run stops before its next step when a
    /// step it could still reach uses one (BRUK-105).
    pub access: RunAccess,
    /// Where a run that stopped before a step goes on from: its checkout, its place in
    /// `workflow` and what its steps gave. `None` starts the run.
    pub resume: Option<RunResume>,
    /// How many subagents an agent step runs at once, and how long one wait for them lasts.
    pub subagents: SubagentSettings,
    /// How long an agent step's agent may send nothing before Bruk stops the step and holds the
    /// run as timed out (BRUK-116): the project's step timeout. Time a question waits for a
    /// person doesn't count, nor usage reports (BRUK-152), and what the step's subagents do counts
    /// as the step's, though while they run, only the agent's own tool calls and questions do of
    /// what it sends. `None` never times a step out.
    pub step_timeout: Option<Duration>,
}

/// How a run's agent steps run their subagents (BRUK-111): how many at once (the workflow's own
/// setting, else the project's, else Preferences') and how long one wait for them lasts.
pub use factory_modules::SubagentSettings;

/// The issue source a run's issue comes from, for the issue steps.
#[derive(Debug, Clone)]
pub struct RunIssueSource {
    /// The source's id (`github`).
    pub id: String,
    /// Its name, for the steps' details (`GitHub Issues`).
    pub name: String,
    /// The name of the module it comes from (`GitHub`).
    pub module_name: String,
    /// The project, as the source is told about it.
    pub project: IssueProject,
}

/// Decision supplied by the operator to unblock a suspended approval gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Approve {
        note: Option<String>,
    },
    RequestChanges {
        note: Option<String>,
    },
    Stop,
    /// At a step waiting for MCP servers its agent couldn't start
    /// ([`RunnerEvent::McpServersBlocked`]): start it again without these, rather than without
    /// all of them as `Approve` does. Anywhere else it stops the run, as `Stop` does.
    StartWithout {
        servers: Vec<String>,
    },
}

#[derive(Default)]
struct GateSlot {
    pending_gate_id: Option<String>,
    decision: Option<GateDecision>,
}

struct ControlShared {
    stopped: AtomicBool,
    cancel: CancellationToken,
    /// Cancelled on Stop: stops an agent module session that is still starting.
    agent_cancel: CancelToken,
    gate: Mutex<GateSlot>,
    gate_cv: Condvar,
    steering_queue: Mutex<Vec<String>>,
}

/// Thread-safe handle used by the UI or tests to stop, steer, or unblock approval gates.
#[derive(Clone)]
pub struct RunControlHandle {
    shared: Arc<ControlShared>,
}

impl Default for RunControlHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl RunControlHandle {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(ControlShared {
                stopped: AtomicBool::new(false),
                cancel: CancellationToken::new(),
                agent_cancel: CancelToken::new(),
                gate: Mutex::new(GateSlot::default()),
                gate_cv: Condvar::new(),
                steering_queue: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Cooperative cancellation token wired to this run's stop handle.
    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.shared.cancel
    }

    /// The token that stops an agent module session while it starts. A running turn is stopped
    /// by its step, which sees [`Self::is_stopped`].
    fn agent_cancel(&self) -> &CancelToken {
        &self.shared.agent_cancel
    }

    /// Requests cancellation and unblocks gates. The running step's process (a shell step, or the
    /// `git` and `gh` calls that open a pull request) and any in-flight secret manager
    /// subprocesses are stopped with everything they started, and an agent module session that
    /// is starting is stopped (the running step cancels its turn).
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel.cancel();
        self.shared.agent_cancel.cancel();
        let mut guard = self.shared.gate.lock().expect("gate mutex poisoned");
        guard.decision = Some(GateDecision::Stop);
        self.shared.gate_cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::SeqCst)
    }

    /// Unblocks the gate `gate_id` with the operator's decision, and returns whether it did.
    /// The decision is ignored unless the run is waiting at that gate and nothing has decided it
    /// yet, so an Inbox item left from a gate the run has already passed can't decide the gate
    /// it waits at now.
    pub fn resolve_gate(&self, gate_id: &str, decision: GateDecision) -> bool {
        let mut guard = self.shared.gate.lock().expect("gate mutex poisoned");
        if guard.pending_gate_id.as_deref() != Some(gate_id) || guard.decision.is_some() {
            return false;
        }
        guard.decision = Some(decision);
        self.shared.gate_cv.notify_all();
        true
    }

    /// Queues a steering note for the agent. An agent module that can be steered mid-turn gets
    /// it in its running turn; otherwise it goes into the next agent step's prompt (or loop
    /// retry's).
    pub fn push_steering(&self, note: String) {
        let trimmed = note.trim();
        if !trimmed.is_empty() {
            let mut q = self
                .shared
                .steering_queue
                .lock()
                .expect("steering mutex poisoned");
            q.push(trimmed.to_owned());
        }
    }

    fn drain_steering(&self) -> Vec<String> {
        let mut q = self
            .shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned");
        std::mem::take(&mut *q)
    }

    /// Puts notes the running turn couldn't take back at the front of the queue, for the next
    /// agent step.
    fn requeue_steering(&self, notes: Vec<String>) {
        let mut q = self
            .shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned");
        let later = std::mem::replace(&mut *q, notes);
        q.extend(later);
    }

    /// Marks `gate_id` as pending and discards any stale decision. Must be called before the
    /// gate is announced (`ApprovalRequested`) so a decision that arrives before
    /// [`Self::wait_for_gate`] starts waiting is kept rather than overwritten.
    fn open_gate(&self, gate_id: &str) {
        let mut guard = self.shared.gate.lock().expect("gate mutex poisoned");
        guard.pending_gate_id = Some(gate_id.to_owned());
        guard.decision = None;
    }

    /// Waits `wait`, unless the run is stopped first, and returns whether it was: Stop ends the
    /// wait at once.
    fn wait_unless_stopped(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        // Stop sets `stopped` and then notifies the condvar under the gate's lock, so a Stop that
        // comes after the check below is never missed.
        let mut guard = self.shared.gate.lock().expect("gate mutex poisoned");
        while !self.is_stopped() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            guard = self
                .shared
                .gate_cv
                .wait_timeout(guard, left)
                .expect("gate mutex poisoned")
                .0;
        }
        true
    }

    /// Blocks until the gate opened by [`Self::open_gate`] is resolved or the run is stopped.
    fn wait_for_gate(&self) -> GateDecision {
        let mut guard = self.shared.gate.lock().expect("gate mutex poisoned");
        while guard.decision.is_none() && !self.is_stopped() {
            guard = self
                .shared
                .gate_cv
                .wait(guard)
                .expect("gate mutex poisoned");
        }
        guard.pending_gate_id = None;
        if self.is_stopped() {
            GateDecision::Stop
        } else {
            guard.decision.take().unwrap_or(GateDecision::Stop)
        }
    }
}

/// Summary of one planned step emitted when a run starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedStepSummary {
    pub step_id: String,
    pub title: String,
    pub actor_badge: String,
    /// What kind of step it is, as [`StepKind`](factory_module_api::steps::StepKind) writes it;
    /// empty for a module step whose `uses:` names no step type.
    #[serde(default)]
    pub step_kind: String,
}

/// Live events emitted by the local workflow runner for UI streaming and persistence.
#[derive(Debug, Clone)]
pub enum RunnerEvent {
    RunStarted {
        run_id: String,
        run_number: u32,
        branch_name: String,
        worktree_path: PathBuf,
        /// The run works in a worktree of its own at `worktree_path`, rather than in the
        /// project's checkout.
        is_isolated_worktree: bool,
        steps: Vec<PlannedStepSummary>,
    },
    /// A step is running. An agent step that waited for Bruk's agents to start is announced
    /// again once they have, with the module that runs it in its `agent_info`.
    StepStarted {
        step_index: usize,
        step_id: String,
        title: String,
        actor_badge: String,
        attempt: Option<u32>,
        max_attempts: Option<u32>,
        agent_info: Box<StepAgentInfo>,
        git_info: Box<StepGitInfo>,
    },
    TranscriptAppended {
        step_index: usize,
        entry: StepTranscriptEntry,
    },
    /// An MCP server didn't reach a step (also appended to its transcript), for notifications.
    McpProblem {
        step_index: usize,
        step_title: String,
        problem: McpProblem,
    },
    /// A secret or secret manager failed during preflight or step execution.
    SecretProblem {
        step_index: Option<usize>,
        step_title: String,
        problem: SecretProblem,
    },
    /// An agent failed to start an MCP server it was given (also sent as an `McpProblem`),
    /// for the server's last error in the project's MCP view.
    McpServerFailed {
        step_title: String,
        provider: AgentProviderId,
        server: String,
        reason: String,
    },
    /// MCP servers that started for a step, so earlier notifications about them can clear.
    McpServersReady {
        provider: AgentProviderId,
        servers: Vec<(String, McpOrigin)>,
    },
    /// The agent of a step running through its module couldn't start MCP servers the step
    /// needs, and the step waits for the user: [`RunControlHandle::resolve_gate`] with `gate_id`
    /// and `GateDecision::Approve` ("Start without all of them") starts the step again without
    /// them, `GateDecision::StartWithout` without the ones it names, anything else ends it, and
    /// Stop ends the run.
    McpServersBlocked {
        gate_id: String,
        step_index: usize,
        step_title: String,
        provider: AgentProviderId,
        /// The servers, by name.
        servers: Vec<String>,
    },
    /// The session of a step running through its module didn't open within `after_secs`,
    /// whatever its MCP servers were doing, and the step waits for the user:
    /// [`RunControlHandle::resolve_gate`] with `gate_id` and `GateDecision::Approve` ("Try Again")
    /// opens it again, anything else fails the step, and Stop ends the run.
    SessionOpenTimedOut {
        gate_id: String,
        step_index: usize,
        step_title: String,
        provider: AgentProviderId,
        after_secs: Option<u64>,
    },
    /// A step that waited for the user carries on.
    StepResumed {
        step_index: usize,
    },
    /// A loop waits its `wait_between` before its attempt `attempt` (from 2) of `max_attempts`
    /// (BRUK-144): the run view says so, in the inspector of the step it is at, until
    /// [`RunnerEvent::LoopWaitOver`]. Stop ends the wait at once.
    LoopWaiting {
        attempt: u32,
        max_attempts: u32,
        wait_secs: u64,
    },
    /// The wait a [`RunnerEvent::LoopWaiting`] said is over, and the loop's next attempt starts.
    LoopWaitOver,
    /// The agent of a step running through its module asks for something the project's network
    /// policy leaves to people (a host to reach, a command to run outside its sandbox), and the
    /// step's turn waits until they answer through
    /// [`ModuleHost::answer_permission`](factory_modules::ModuleHost::answer_permission) with
    /// `prompt.id`, or until the prompt's wait runs out. People can only allow it once.
    PermissionRequested {
        step_index: usize,
        step_title: String,
        provider: AgentProviderId,
        prompt: PermissionPrompt,
    },
    /// A [`RunnerEvent::PermissionRequested`] question no longer waits: answered, denied when
    /// nobody answered in time, or withdrawn because the turn stopped.
    PermissionSettled {
        step_index: usize,
        prompt_id: String,
        how: PromptSettled,
    },
    /// A queued subagent of the step's agent started running (BRUK-113). Its run was put in the
    /// step's transcript, where its start call was, with a [`StepTranscriptEntry::Subagent`].
    SubagentRunning {
        step_index: usize,
        child_id: String,
    },
    /// A subagent of the step's agent did something: one of its replies, tool calls or notices,
    /// for its run in the step's transcript (BRUK-113).
    SubagentTranscriptAppended {
        step_index: usize,
        /// The child's own id (`reviewer-1`).
        child_id: String,
        entry: StepTranscriptEntry,
    },
    /// A subagent the step's agent started has ended, with its report from Bruk's record of it.
    /// What it used is in the step's `StepFinished` too; this keeps it per subagent, and counts
    /// toward the step's totals while it runs.
    SubagentFinished {
        step_index: usize,
        /// Its Bruk agent's id (`reviewer`).
        subagent_id: String,
        /// Its name (`Reviewer`).
        subagent_name: String,
        /// The child's own id (`reviewer-1`).
        child_id: String,
        outcome: ChildOutcome,
        /// What it reported, redacted: its final reply, or why it has none.
        report: String,
        /// How long it ran; `None` for one that never started.
        duration_ms: Option<u64>,
        tokens_used: u64,
        /// In millionths of a dollar.
        cost_micros: u64,
        cost_is_estimate: bool,
        /// Bruk gave up on it before its agent reported its tokens, so `tokens_used` counts none
        /// of what it used (BRUK-160).
        tokens_unreported: bool,
    },
    StepFinished {
        step_index: usize,
        status: RunStepStatus,
        duration_ms: u64,
        output_preview: String,
        tokens_used: u64,
        /// What the step's agent or service reported it cost, in millionths of a dollar.
        cost_micros: u64,
        /// `cost_micros` is an agent's own figure at list prices rather than billed.
        cost_is_estimate: bool,
        /// The step, or one of its subagents, used tokens without reporting a cost, so
        /// `cost_micros` covers only the rest.
        cost_unreported: bool,
    },
    DiffUpdated {
        diffs: Vec<DiffFileChange>,
    },
    ApprovalRequested {
        gate_id: String,
        step_index: usize,
        step_title: String,
        prompt: String,
        branch_name: String,
        base_branch: String,
        diff_summary: Vec<ReviewFileStat>,
    },
    /// The run stopped before a step, as a step it could still reach uses an agent or model that
    /// can't be reached, or at an agent step that went quiet for the project's step timeout or
    /// found its agent signed out. Its [`RunnerEvent::RunFinished`] follows, frozen, needing
    /// sign-in or timed out.
    RunHeld {
        report: Box<RunHoldReport>,
    },
    /// A run that stopped before a step goes on from it, in its own checkout.
    RunResumed {
        step_index: usize,
        branch_name: String,
    },
    RunFinished {
        status: RunExecutionState,
        total_duration_ms: u64,
        total_tokens: u64,
        /// What the run's steps reported it cost, in millionths of a dollar.
        total_cost_micros: u64,
        /// Some of `total_cost_micros` is an agent's own figure at list prices rather than
        /// billed.
        cost_is_estimate: bool,
        /// How much of `total_cost_micros` is such an estimate.
        estimated_cost_micros: u64,
        /// Some of the run's steps used tokens without reporting a cost, so
        /// `total_cost_micros` covers only the others.
        cost_unreported: bool,
        summary: String,
        error: Option<String>,
    },
}

/// Final outcome returned when [`execute_workflow_blocking`] completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcomeSummary {
    pub run_id: String,
    pub status: RunExecutionState,
    pub branch_name: String,
    pub worktree_path: PathBuf,
    pub total_duration_ms: u64,
    pub total_tokens: u64,
    /// What the run cost, in millionths of a dollar.
    pub total_cost_micros: u64,
    pub summary: String,
    pub error: Option<String>,
}

/// Spawns workflow execution on a dedicated background thread and returns the control handle
/// plus an [`mpsc::Receiver<RunnerEvent>`] for live UI updates.
pub fn spawn_workflow_run(
    request: WorkflowRunRequest,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    let control = RunControlHandle::new();
    let control_for_thread = control.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = execute_workflow_blocking(request, control_for_thread, tx);
    });
    (control, rx)
}

/// Executes a workflow synchronously on the calling thread, streaming [`RunnerEvent`]s to `tx`.
pub fn execute_workflow_blocking(
    request: WorkflowRunRequest,
    control: RunControlHandle,
    tx: mpsc::Sender<RunnerEvent>,
) -> RunOutcomeSummary {
    let started_at = Instant::now();
    let runtime_root = request.runtime_root.clone().unwrap_or_else(|| {
        default_step_runtime_dir(&request.run_id, 0)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir)
    });
    let _ = fs::create_dir_all(&runtime_root);
    let planned = collect_planned_steps(&request.workflow.nodes, &request.catalog);
    let resume = request.resume.clone();

    // A run that would stop before its first step doesn't start: nothing is checked out and no
    // step runs, and it is held as it is (BRUK-105).
    if resume.is_none()
        && let Some(held) = hold_before_start(&request, &planned)
    {
        return finish_held_before_start(&request, &tx, planned, *held);
    }

    // A workflow whose composites use themselves, whose step ids aren't identifiers, or whose
    // shell steps would run untrusted text, fails before anything is set up, and a run that should
    // be isolated but can't get its worktree fails before any step runs, rather than going ahead
    // in the user's own checkout. (The catalog's composites had their step ids checked when they
    // loaded.) A run that goes on from where it stopped works in the checkout it had.
    let checkout = if let Some(chain) =
        find_composite_cycle(&request.workflow.nodes, &request.catalog, &mut Vec::new())
    {
        Err(RunnerError::CompositeCycle(chain))
    } else if let Err(err) = check_step_ids(&request.workflow.nodes) {
        Err(RunnerError::InvalidStepId(err))
    } else if let Some(problem) =
        workflow_shell_step_problems(&request.workflow, Some(&request.catalog))
            .into_iter()
            .next()
    {
        Err(RunnerError::UnsafeShellStep(problem))
    } else if let Some(resume) = resume.as_ref() {
        resumed_checkout(resume).map_err(RunnerError::Worktree)
    } else {
        prepare_checkout(&request, &runtime_root).map_err(RunnerError::Worktree)
    };
    let (working_dir, branch_name, is_isolated_worktree) = match &checkout {
        Ok(prepared) => prepared.clone(),
        Err(_) => (request.project_root.clone(), String::new(), false),
    };
    // What the run's diff is taken against, before any step can change the working directory:
    // for a run that goes on, what it was when the run started.
    let diff_base = match (&checkout, resume.as_ref()) {
        (Ok(_), Some(resume)) => RunDiffBase {
            commit: resume.diff_base_commit.clone(),
            snapshot: resume.diff_base_snapshot.clone(),
            scratch_index: runtime_root.join(RUN_DIFF_INDEX_FILE),
        },
        (Ok(_), None) => {
            let base = RunDiffBase::capture(&working_dir, runtime_root.join(RUN_DIFF_INDEX_FILE));
            log::info!(
                "workflow.run.diff_base run_id={} commit={} snapshot={}",
                request.run_id,
                base.commit.as_deref().unwrap_or("none"),
                base.snapshot.as_deref().unwrap_or("none"),
            );
            base
        }
        (Err(_), _) => RunDiffBase::default(),
    };

    match resume.as_ref() {
        Some(resume) => {
            log::info!(
                "workflow.run.resume run_id={} run_number={} project={:?} workflow={:?} step_index={} branch={} isolated_worktree={}",
                request.run_id,
                request.run_number,
                request.project_name,
                request.workflow.name,
                resume.next_step_index,
                branch_name,
                is_isolated_worktree,
            );
            let _ = tx.send(RunnerEvent::RunResumed {
                step_index: resume.next_step_index,
                branch_name: branch_name.clone(),
            });
        }
        None => {
            log::info!(
                "workflow.run.start run_id={} run_number={} project={:?} workflow={:?} steps={} branch={} isolated_worktree={} issue={:?}",
                request.run_id,
                request.run_number,
                request.project_name,
                request.workflow.name,
                planned.len(),
                branch_name,
                is_isolated_worktree,
                request.issue_number,
            );
            let _ = tx.send(RunnerEvent::RunStarted {
                run_id: request.run_id.clone(),
                run_number: request.run_number,
                branch_name: branch_name.clone(),
                worktree_path: working_dir.clone(),
                is_isolated_worktree,
                steps: planned,
            });
        }
    }

    // A run that goes on renders with what its steps gave before it stopped.
    let mut template_ctx = match resume.as_ref() {
        Some(resume) => resume.template.clone(),
        None => {
            let mut ctx = TemplateContext {
                inputs: request.inputs.clone(),
                step_outputs: BTreeMap::new(),
                loop_attempt: None,
                loop_previous: BTreeMap::new(),
            };
            for (k, param) in &request.workflow.inputs {
                if !ctx.inputs.contains_key(k)
                    && let Some(default_val) = param.default.as_ref()
                {
                    ctx.inputs.insert(k.clone(), default_val.clone());
                }
            }
            ctx
        }
    };

    let mut state = ExecutionCursor {
        request: &request,
        control: &control,
        tx: &tx,
        working_dir: &working_dir,
        branch_name: &branch_name,
        is_isolated_worktree,
        diff_base,
        next_step_index: resume.as_ref().map_or(0, |r| r.next_step_index),
        total_tokens: resume.as_ref().map_or(0, |r| r.total_tokens),
        total_cost_micros: resume.as_ref().map_or(0, |r| r.total_cost_micros),
        cost_is_estimate: resume.as_ref().is_some_and(|r| r.cost_is_estimate),
        estimated_cost_micros: resume.as_ref().map_or(0, |r| r.estimated_cost_micros),
        cost_unreported: resume.as_ref().is_some_and(|r| r.cost_unreported),
        pending_settings: resume.as_ref().and_then(|r| r.pending_settings.clone()),
        secrets_cache: RunSecretsCache::new(),
        redactor: SecretRedactor::empty(),
        run_secrets: Vec::new(),
        composite_stack: Vec::new(),
        ahead: Vec::new(),
        // Taken outermost first, as the run finds its way back to where it stopped.
        resume_frames: resume
            .as_ref()
            .map(|r| r.frames.iter().rev().cloned().collect())
            .unwrap_or_default(),
    };

    // Start-of-run AST secret preflight (`9): resolve all required workflow secrets in one batch
    // before step 1 begins.
    let preflight_result = match checkout {
        Ok(_) => preflight_workflow_secrets(&mut state),
        Err(err) => Err(err),
    };
    let result = match preflight_result {
        Ok(()) => execute_node_list(&mut state, &request.workflow.nodes, &mut template_ctx),
        Err(err) => Err(err),
    };
    let steps_executed = state.next_step_index;
    let total_tokens = state.total_tokens;
    let total_cost_micros = state.total_cost_micros;
    let cost_is_estimate = state.cost_is_estimate;
    let estimated_cost_micros = state.estimated_cost_micros;
    let cost_unreported = state.cost_unreported;

    let earlier_ms = resume.as_ref().map_or(0, |r| r.elapsed_ms);
    let total_duration_ms = earlier_ms + started_at.elapsed().as_millis() as u64;
    let mut held = None;
    let (status, summary, error) = match result {
        Ok(()) => (
            RunExecutionState::Succeeded,
            format!(
                "Completed '{}' ({} step{})",
                request.workflow.name,
                steps_executed,
                if steps_executed == 1 { "" } else { "s" }
            ),
            None,
        ),
        Err(RunnerError::Stopped) => (
            RunExecutionState::Stopped,
            format!("Stopped '{}' by operator", request.workflow.name),
            None,
        ),
        Err(RunnerError::Held(at)) => {
            let status = at.state();
            let summary = held_summary(&at);
            held = Some(at);
            (status, summary, None)
        }
        Err(err) => {
            let msg = state.redactor.redact(&err.to_string());
            (
                RunExecutionState::Failed,
                format!("Failed '{}': {msg}", request.workflow.name),
                Some(msg),
            )
        }
    };

    match (&status, &error) {
        (RunExecutionState::Failed, Some(err)) => log::error!(
            "workflow.run.finished run_id={} workflow={:?} status=Failed steps={} duration_ms={} tokens={} cost_micros={} err={err}",
            request.run_id,
            request.workflow.name,
            steps_executed,
            total_duration_ms,
            total_tokens,
            total_cost_micros,
        ),
        _ => log::info!(
            "workflow.run.finished run_id={} workflow={:?} status={status:?} steps={} duration_ms={} tokens={} cost_micros={}",
            request.run_id,
            request.workflow.name,
            steps_executed,
            total_duration_ms,
            total_tokens,
            total_cost_micros,
        ),
    }

    if let Some(at) = held {
        let held_at_step = at.step_status();
        let RunHeldAt {
            before,
            blocked,
            hold,
            ahead,
            quiet,
            quiet_subagents,
            signed_out,
            moved,
            settings_changed,
            mut frames,
        } = *at;
        frames.reverse();
        log::info!(
            "workflow.run.held run_id={} state={status:?} before_step={} blocked_step={:?} provider={} model={:?}",
            request.run_id,
            before.index,
            blocked.step_id,
            blocked.agent.provider.as_str(),
            blocked.agent.model,
        );
        let resume = RunResume {
            working_dir: working_dir.clone(),
            branch_name: branch_name.clone(),
            is_isolated_worktree,
            diff_base_commit: state.diff_base.commit.clone(),
            diff_base_snapshot: state.diff_base.snapshot.clone(),
            frames,
            template: template_ctx,
            next_step_index: state.next_step_index,
            total_tokens,
            total_cost_micros,
            cost_is_estimate,
            estimated_cost_micros,
            cost_unreported,
            elapsed_ms: total_duration_ms,
            held_at_step,
            pending_settings: state.pending_settings.clone(),
        };
        let _ = tx.send(RunnerEvent::RunHeld {
            report: Box::new(RunHoldReport {
                before,
                blocked,
                hold,
                ahead,
                quiet,
                quiet_subagents,
                signed_out,
                moved,
                settings_changed,
                resume: Some(resume),
            }),
        });
    }

    let _ = tx.send(RunnerEvent::RunFinished {
        status,
        total_duration_ms,
        total_tokens,
        total_cost_micros,
        cost_is_estimate,
        estimated_cost_micros,
        cost_unreported,
        summary: summary.clone(),
        error: error.clone(),
    });

    RunOutcomeSummary {
        run_id: request.run_id,
        status,
        branch_name,
        worktree_path: working_dir,
        total_duration_ms,
        total_tokens,
        total_cost_micros,
        summary,
        error,
    }
}

/// Why the run of `request` would stop before its first step, if it would: a step it could reach
/// uses an agent or model that can't be reached. Its first step is the one it stops before.
fn hold_before_start(
    request: &WorkflowRunRequest,
    planned: &[PlannedStepSummary],
) -> Option<Box<RunHeldAt>> {
    let ahead = agent_steps(&request.workflow.nodes, agent_defaults(request));
    let (blocked, hold) = ahead.iter().find_map(|step| {
        request
            .access
            .hold_for(&step.agent)
            .map(|hold| (step.clone(), hold))
    })?;
    let title = planned
        .first()
        .map_or_else(|| blocked.title.clone(), |step| step.title.clone());
    Some(Box::new(RunHeldAt {
        before: HeldStep { index: 0, title },
        blocked,
        hold,
        ahead,
        quiet: None,
        quiet_subagents: Vec::new(),
        signed_out: false,
        moved: None,
        settings_changed: false,
        frames: Vec::new(),
    }))
}

/// Ends the run of `request` before it starts, held as `held` says: its steps show as they
/// would have run, and nothing is checked out.
fn finish_held_before_start(
    request: &WorkflowRunRequest,
    tx: &mpsc::Sender<RunnerEvent>,
    planned: Vec<PlannedStepSummary>,
    held: RunHeldAt,
) -> RunOutcomeSummary {
    let status = held.state();
    let summary = held_summary(&held);
    log::info!(
        "workflow.run.held_before_start run_id={} run_number={} workflow={:?} state={status:?} blocked_step={:?} provider={} model={:?}",
        request.run_id,
        request.run_number,
        request.workflow.name,
        held.blocked.step_id,
        held.blocked.agent.provider.as_str(),
        held.blocked.agent.model,
    );
    let _ = tx.send(RunnerEvent::RunStarted {
        run_id: request.run_id.clone(),
        run_number: request.run_number,
        branch_name: String::new(),
        worktree_path: request.project_root.clone(),
        is_isolated_worktree: false,
        steps: planned,
    });
    let _ = tx.send(RunnerEvent::RunHeld {
        report: Box::new(RunHoldReport {
            before: held.before,
            blocked: held.blocked,
            hold: held.hold,
            ahead: held.ahead,
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            resume: None,
        }),
    });
    let _ = tx.send(RunnerEvent::RunFinished {
        status,
        total_duration_ms: 0,
        total_tokens: 0,
        total_cost_micros: 0,
        cost_is_estimate: false,
        estimated_cost_micros: 0,
        cost_unreported: false,
        summary: summary.clone(),
        error: None,
    });
    RunOutcomeSummary {
        run_id: request.run_id.clone(),
        status,
        branch_name: String::new(),
        worktree_path: request.project_root.clone(),
        total_duration_ms: 0,
        total_tokens: 0,
        total_cost_micros: 0,
        summary,
        error: None,
    }
}

/// The checkout a run that goes on from where it stopped works in: the one it had, which has to
/// still be there.
fn resumed_checkout(resume: &RunResume) -> Result<(PathBuf, String, bool), String> {
    if !resume.working_dir.is_dir() {
        return Err(format!(
            "its working directory {} is gone",
            resume.working_dir.display()
        ));
    }
    Ok((
        resume.working_dir.clone(),
        resume.branch_name.clone(),
        resume.is_isolated_worktree,
    ))
}

/// What a held run says it is: `"Frozen before step 'Review': Claude runs through the Claude
/// module, which is turned off in Settings › Modules"`, `"Timed out at step 'Implement':
/// Claude sent nothing for 30 minutes"` (naming the subagents it waited for, when they had gone
/// quiet too), `"Needs sign-in at step 'Implement': Claude isn't signed in"`, or `"Frozen at
/// step 'Review': Antigravity checked out commit 1a2b3c4 in place of main in a read-only step"`
/// (where the branch's name is in backticks).
fn held_summary(held: &RunHeldAt) -> String {
    let place = if held.step_status().is_some() {
        "at"
    } else {
        "before"
    };
    format!(
        "{} {place} step '{}': {}",
        held.state().label(),
        held.before.title,
        held.hold.cause
    )
}

/// What holds a run whose step's agent the host that is up doesn't run, in the words a hold from
/// Bruk's settings ([`RunAccess`]) puts it in, so the run says the same whichever saw it first:
/// `"Claude runs through the Claude module, which is turned off in Settings › Modules"`, or
/// `"No module Bruk loaded provides Codex"`.
pub(crate) fn not_provided_hold(why: &factory_modules::NotProvided) -> AgentHold {
    let cause = match why {
        factory_modules::NotProvided::TurnedOff { provider, module } => format!(
            "{} runs through the {module} module, which is turned off in Settings \u{203a} Modules",
            provider.label()
        ),
        factory_modules::NotProvided::NotLoaded { provider, .. } => {
            format!("No module Bruk loaded provides {}", provider.label())
        }
    };
    AgentHold {
        needs_sign_in: false,
        cause,
    }
}

/// What resolves the agent and model of `request`'s agent steps besides the steps.
fn agent_defaults(request: &WorkflowRunRequest) -> StepAgentDefaults<'_> {
    StepAgentDefaults {
        catalog: &request.catalog,
        default_provider: &request.default_provider,
        model_override: request.model_override.as_deref(),
    }
}

struct ExecutionCursor<'a> {
    request: &'a WorkflowRunRequest,
    control: &'a RunControlHandle,
    tx: &'a mpsc::Sender<RunnerEvent>,
    working_dir: &'a Path,
    branch_name: &'a str,
    is_isolated_worktree: bool,
    /// What the run's diff is taken against: where its working directory stood when it started.
    diff_base: RunDiffBase,
    next_step_index: usize,
    total_tokens: u64,
    /// What the run's steps have reported costing so far, in millionths of a dollar, so that
    /// steps costing a fraction of a cent each still add up.
    total_cost_micros: u64,
    /// Some of `total_cost_micros` is an agent's own figure at list prices rather than billed.
    cost_is_estimate: bool,
    /// How much of `total_cost_micros` is such an estimate.
    estimated_cost_micros: u64,
    /// Some of the run's steps used tokens without reporting a cost: Bruk keeps no price list,
    /// so `total_cost_micros` covers only the steps that reported one.
    cost_unreported: bool,
    /// What an agent step changed in the agents' settings that nobody has kept or put back yet
    /// (BRUK-154): the run stops before its next agent step while there is one.
    pending_settings: Option<StepSettingsChange>,
    /// Per-run secret cache; cleared and zeroized on ApprovalGate suspension.
    secrets_cache: RunSecretsCache,
    /// Structured redactor built from all resolved secrets used in this run (`run_secrets`). It
    /// only ever gains values, so whatever any step could show stays covered to the end of the
    /// run, its final error included.
    redactor: SecretRedactor,
    /// Every secret value resolved during this run, under the label its placeholder shows: the
    /// steps' secrets and Bruk's internal credentials (the GitHub token). None is dropped, not
    /// when a later step resolves without it and not when its secret changes while the run
    /// waits at an approval gate. Like the redactor's patterns, they outlast that wait; only
    /// `secrets_cache` is zeroized there.
    run_secrets: Vec<(String, SecretString)>,
    /// Canonical ids of the composites being executed, outermost first.
    composite_stack: Vec<String>,
    /// The agent steps the run could still reach after the step it is at, one list for each
    /// level it is in (the workflow's steps, a composite's, a loop's), outermost first.
    ahead: Vec<Vec<AgentStepRef>>,
    /// Where a run that goes on from where it stopped finds its way back to, outermost frame
    /// last; empty once it has.
    resume_frames: Vec<ResumeFrame>,
}

impl ExecutionCursor<'_> {
    /// The next frame of where a run that goes on stopped, as the level it is in finds its way
    /// back there.
    fn take_resume_frame(&mut self) -> Option<ResumeFrame> {
        self.resume_frames.pop()
    }

    /// The agent steps the run could still reach from `node` on: its own, then every one after
    /// it, level by level outwards.
    fn agent_steps_from(&self, node: &WorkflowNodeDef) -> Vec<AgentStepRef> {
        let mut ahead = agent_steps(std::slice::from_ref(node), agent_defaults(self.request));
        for level in self.ahead.iter().rev() {
            ahead.extend(level.iter().cloned());
        }
        ahead
    }

    /// Stops the run before `node` when a step it could still reach (`node`'s own, and every one
    /// after it) uses an agent or model that can't be reached: a step already running finishes,
    /// and none starts that can't finish (BRUK-105). Bruk's settings say which can't
    /// ([`RunAccess`]); the host that is up says too, for the agent of the step about to run, in
    /// case its module was turned off a moment ago.
    fn hold_before_step(&self, node: &WorkflowNodeDef) -> Result<(), RunnerError> {
        let own = agent_steps(std::slice::from_ref(node), agent_defaults(self.request)).len();
        let ahead = self.agent_steps_from(node);
        let blocked = ahead.iter().enumerate().find_map(|(i, step)| {
            let hold = self.request.access.hold_for(&step.agent).or_else(|| {
                (i < own)
                    .then(|| {
                        self.request
                            .agent_modules
                            .not_provided(&step.agent.provider)
                    })
                    .flatten()
                    .map(|why| not_provided_hold(&why))
            })?;
            Some((step.clone(), hold))
        });
        let Some((blocked, hold)) = blocked else {
            return Ok(());
        };
        Err(RunnerError::Held(Box::new(RunHeldAt {
            before: HeldStep {
                index: self.next_step_index,
                title: node.name().to_owned(),
            },
            blocked,
            hold,
            ahead,
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            frames: Vec::new(),
        })))
    }

    /// Stops the run before agent step `node` while what an earlier step changed in the agents'
    /// settings, hooks or rules waits for someone to keep it or put those files back (BRUK-154),
    /// so no later session loads it before a person has agreed to it. Steps of other kinds run.
    fn hold_for_settings(&self, node: &WorkflowNodeDef) -> Result<(), RunnerError> {
        let (WorkflowNodeDef::AgentTask(step), Some(pending)) = (node, &self.pending_settings)
        else {
            return Ok(());
        };
        // A step whose agent definition isn't in the catalog fails saying so once it runs.
        let blocked = agent_defaults(self.request)
            .agent_step(step)
            .unwrap_or_else(|| AgentStepRef {
                step_id: step.id.clone(),
                title: step.name.clone(),
                agent: StepAgent {
                    provider: self.request.default_provider.clone(),
                    model: None,
                },
            });
        Err(RunnerError::Held(Box::new(RunHeldAt {
            before: HeldStep {
                index: self.next_step_index,
                title: step.name.clone(),
            },
            blocked,
            hold: AgentHold {
                needs_sign_in: false,
                cause: pending.cause(),
            },
            ahead: self.agent_steps_from(node),
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: true,
            frames: Vec::new(),
        })))
    }

    /// Adds the secrets a step resolved to the run's redactor.
    fn redact_resolved(&mut self, resolved: &ResolvedSecrets) {
        self.redact_secrets(resolved.secret_values());
    }

    /// Adds one of Bruk's internal credentials to the run's redactor.
    fn redact_internal(&mut self, secret: &SecretString) {
        self.redact_secrets([("internal", secret)]);
    }

    /// Adds the values the run hasn't seen yet and rebuilds the redactor when there are any. A
    /// value seen before keeps the label it came with first.
    fn redact_secrets<'s>(
        &mut self,
        secrets: impl IntoIterator<Item = (&'s str, &'s SecretString)>,
    ) {
        let known = self.run_secrets.len();
        for (label, value) in secrets {
            let raw = value.expose_secret();
            if !self
                .run_secrets
                .iter()
                .any(|(_, seen)| seen.expose_secret() == raw)
            {
                self.run_secrets.push((label.to_owned(), value.clone()));
            }
        }
        if self.run_secrets.len() > known {
            self.redactor = SecretRedactor::from_secrets(
                self.run_secrets
                    .iter()
                    .map(|(label, value)| (label.as_str(), value)),
            );
        }
    }

    fn resolve_github_auth_for_step(&mut self) -> Result<Option<GitHubAuth>, RunnerError> {
        if let Some(auth) = self.request.github_auth.as_ref() {
            if let GitHubAuth::PersonalToken(tok) = auth
                && !tok.trim().is_empty()
            {
                self.redact_internal(&SecretString::from(tok.clone()));
            }
            return Ok(Some(auth.clone()));
        }
        match self.request.github_auth_mode {
            IssueSourceAuthMode::GitHubCli => Ok(Some(GitHubAuth::GitHubCli)),
            IssueSourceAuthMode::PersonalToken => {
                let Some(resolver) = self.request.secret_resolver.as_ref() else {
                    return Ok(None);
                };
                let Some(pat_id) = self.request.github_pat_secret_id.as_ref() else {
                    return Err(RunnerError::Secret(
                        "GitHub Personal Access Token is not selected in Project Settings › General › Pull requests".to_owned(),
                    ));
                };
                match resolver.resolve_internal(pat_id, self.control.cancellation_token()) {
                    Ok(secret) => {
                        let tok = secret.expose_secret().to_owned();
                        self.redact_internal(&secret);
                        Ok(Some(GitHubAuth::PersonalToken(tok)))
                    }
                    Err(failure) => {
                        let problem = failure.to_problem(Some(self.request.project_id));
                        let msg = problem.title();
                        let _ = self.tx.send(RunnerEvent::SecretProblem {
                            step_index: None,
                            step_title: self.request.workflow.name.clone(),
                            problem,
                        });
                        Err(RunnerError::Secret(msg))
                    }
                }
            }
        }
    }
}

/// Start-of-run batched AST preflight (§9).
fn preflight_workflow_secrets(cursor: &mut ExecutionCursor<'_>) -> Result<(), RunnerError> {
    let Some(resolver) = cursor.request.secret_resolver.as_ref() else {
        return Ok(());
    };
    let req = collect_workflow_secret_requirements(
        &cursor.request.workflow,
        &cursor.request.catalog,
        cursor.request.github_auth_mode,
    );
    let resolved = if req.needs_agent_and_steps {
        resolver.resolve_for_execution(
            cursor.request.project_id,
            &mut cursor.secrets_cache,
            cursor.control.cancellation_token(),
        )
    } else {
        ResolvedSecrets::default()
    };

    if !resolved.failures.is_empty() {
        let mut msgs = Vec::new();
        for failure in resolved.failures.values() {
            let problem = failure.to_problem(Some(cursor.request.project_id));
            msgs.push(problem.title());
            let _ = cursor.tx.send(RunnerEvent::SecretProblem {
                step_index: None,
                step_title: cursor.request.workflow.name.clone(),
                problem,
            });
        }
        return Err(RunnerError::Secret(format!(
            "workflow '{}' cannot start: {}",
            cursor.request.workflow.name,
            msgs.join("; ")
        )));
    }
    cursor.redact_resolved(&resolved);

    // Preflight GitHub PAT if any GitHub step exists under PersonalToken auth mode.
    if req.needs_github_pat
        && cursor.request.github_auth.is_none()
        && let Some(pat_id) = cursor.request.github_pat_secret_id.as_ref()
    {
        match resolver.resolve_internal(pat_id, cursor.control.cancellation_token()) {
            Ok(secret) => cursor.redact_internal(&secret),
            Err(failure) => {
                let problem = failure.to_problem(Some(cursor.request.project_id));
                let msg = problem.title();
                let _ = cursor.tx.send(RunnerEvent::SecretProblem {
                    step_index: None,
                    step_title: cursor.request.workflow.name.clone(),
                    problem,
                });
                return Err(RunnerError::Secret(format!(
                    "workflow '{}' cannot start: {msg}",
                    cursor.request.workflow.name
                )));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct StepOutputCapture {
    exit_code: i32,
    stdout: String,
    stderr: String,
    output: String,
}

fn execute_node_list(
    cursor: &mut ExecutionCursor<'_>,
    nodes: &[WorkflowNodeDef],
    ctx: &mut TemplateContext,
) -> Result<(), RunnerError> {
    // A run that goes on from where it stopped starts at the step it stopped before (or in).
    let start = match cursor.take_resume_frame() {
        None => 0,
        Some(ResumeFrame::Steps { next }) if next < nodes.len() => next,
        Some(frame) => return Err(resume_mismatch(&frame, "a list of steps")),
    };
    for (index, node) in nodes.iter().enumerate().skip(start) {
        if cursor.control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        cursor.ahead.push(agent_steps(
            &nodes[index + 1..],
            agent_defaults(cursor.request),
        ));
        let result = execute_node(cursor, node, ctx, None, None);
        cursor.ahead.pop();
        match result {
            Err(RunnerError::Held(mut at)) => {
                at.frames.push(ResumeFrame::Steps { next: index });
                return Err(RunnerError::Held(at));
            }
            other => {
                other?;
            }
        }
    }
    Ok(())
}

/// Why a run that goes on from where it stopped can't find its way back: its workflow's steps
/// changed shape since.
fn resume_mismatch(frame: &ResumeFrame, found: &str) -> RunnerError {
    let wanted = match frame {
        ResumeFrame::Steps { .. } => "a step that is no longer there",
        ResumeFrame::Composite { .. } => "a composite step",
        ResumeFrame::Loop { .. } | ResumeFrame::LoopFallback => "a loop",
    };
    RunnerError::Resume(format!(
        "it stopped in {wanted}, where its workflow now has {found}"
    ))
}

fn execute_node(
    cursor: &mut ExecutionCursor<'_>,
    node: &WorkflowNodeDef,
    ctx: &mut TemplateContext,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<StepOutputCapture, RunnerError> {
    if cursor.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    // A step on its own (not a loop or a composite, which look before each of theirs) starts only
    // when every step the run could still reach can run. A run going on from where it stopped
    // has found its way back once it reaches one.
    if !matches!(
        node,
        WorkflowNodeDef::Loop(_) | WorkflowNodeDef::Composite(_)
    ) {
        if let Some(frame) = cursor.take_resume_frame() {
            return Err(resume_mismatch(
                &frame,
                &format!("the step '{}'", node.name()),
            ));
        }
        cursor.hold_before_step(node)?;
        cursor.hold_for_settings(node)?;
    }

    match node {
        WorkflowNodeDef::AgentTask(step) => {
            execute_agent_step(cursor, step, ctx, attempt, max_attempts)
        }
        WorkflowNodeDef::ShellCommand(step) => {
            execute_shell_step(cursor, step, ctx, attempt, max_attempts)
        }
        WorkflowNodeDef::ApprovalGate(step) => {
            execute_approval_gate(cursor, &step.id, &step.name, &step.prompt, ctx)
        }
        WorkflowNodeDef::Composite(step) => execute_composite(cursor, step, ctx),
        WorkflowNodeDef::Loop(lp) => execute_loop(cursor, lp, ctx),
        WorkflowNodeDef::CommentOnIssue(step) => execute_comment_on_issue(cursor, step, ctx),
        WorkflowNodeDef::SetIssueStatus(step) => execute_set_issue_status(cursor, step),
        WorkflowNodeDef::OpenPullRequest(step) => execute_open_pr(cursor, step, ctx),
        WorkflowNodeDef::ModuleStep(step) => {
            execute_module_step(cursor, step, ctx, attempt, max_attempts)
        }
        WorkflowNodeDef::Condition(step) => {
            let rendered = ctx.render(&step.expression);
            record_step_outputs(ctx, &step.id, 0, &rendered, "", &rendered);
            Ok(StepOutputCapture {
                output: rendered,
                ..Default::default()
            })
        }
    }
}

fn execute_agent_step(
    cursor: &mut ExecutionCursor<'_>,
    step: &AgentTaskStepDef,
    ctx: &mut TemplateContext,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();

    let mut effective_step = step.clone();
    let steering = cursor.control.drain_steering();
    if !steering.is_empty() {
        effective_step.prompt.push_str("\n\nOperator steering:\n");
        for note in &steering {
            effective_step.prompt.push_str("- ");
            effective_step.prompt.push_str(note);
            effective_step.prompt.push('\n');
        }
    }
    if let Some(att) = attempt
        && att > 1
        && !ctx.loop_previous.is_empty()
    {
        effective_step
            .prompt
            .push_str("\n\nPrevious loop attempt outputs:\n");
        for (k, v) in &ctx.loop_previous {
            let snippet = truncate_for_prompt(v, 2000);
            effective_step
                .prompt
                .push_str(&format!("- {k}: {snippet}\n"));
        }
    }

    // The project's MCP file, read from the run's working directory for every step, so the
    // branch's servers apply (including edits an earlier step made to the file).
    let project_mcp = load_project_mcp(cursor.working_dir);

    // The agent's environment: plain project variables and "Agent and steps" secrets. The
    // step's MCP servers get their `${VAR}`s from it too.
    let resolved_secrets_opt = if let Some(resolver) = cursor.request.secret_resolver.as_ref() {
        let res = resolver.resolve_for_execution(
            cursor.request.project_id,
            &mut cursor.secrets_cache,
            cursor.control.cancellation_token(),
        );
        cursor.redact_resolved(&res);
        Some(res)
    } else {
        None
    };

    let bundle = compile_step_context(
        &cursor.request.catalog,
        &effective_step,
        ctx,
        cursor.request.default_provider.clone(),
        cursor.request.default_sandbox,
        cursor.request.model_override.as_deref(),
        StepMcpScope {
            project: &project_mcp,
            env: &cursor.request.project_env,
            resolved_secrets: resolved_secrets_opt.as_ref(),
            project_id: Some(cursor.request.project_id),
            left_out: &[],
            sandbox: None,
        },
    )?;
    agent_module::execute_module_step(
        cursor,
        step,
        ctx,
        bundle,
        resolved_secrets_opt,
        &steering,
        step_index,
        started,
        attempt,
        max_attempts,
    )
}

/// What the run has changed so far, redacted: the files' diffs, and their summary for a gate's
/// Inbox item.
fn gate_diffs(cursor: &ExecutionCursor<'_>) -> (Vec<DiffFileChange>, Vec<ReviewFileStat>) {
    let mut diffs = cursor.diff_base.collect(cursor.working_dir);
    cursor.redactor.redact_diffs(&mut diffs);
    let summary = diffs
        .iter()
        .map(|d| ReviewFileStat {
            path: d.path.clone(),
            additions: d.additions as u32,
            deletions: d.deletions as u32,
        })
        .collect();
    (diffs, summary)
}

/// What the step inspector shows about an agent step's agent.
fn step_agent_info(bundle: &StepContextBundle) -> StepAgentInfo {
    let provider = &bundle.provider;
    StepAgentInfo {
        agent_name: bundle
            .agent
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| provider.label()),
        agent_scope: bundle.agent.as_ref().map(|a| a.origin.badge_label()),
        provider: provider.label(),
        model: bundle.model.clone().unwrap_or_else(|| "default".to_owned()),
        sandbox: bundle.sandbox.label().to_owned(),
        config: {
            let base = if bundle.included_skill_ids.is_empty() {
                "Isolated (repo rules allowed)".to_owned()
            } else {
                format!("Skills: {}", bundle.included_skill_ids.join(", "))
            };
            format!("{base} · {}", bundle.mcp.summary())
        },
        approvals: "Isolated".to_owned(),
    }
}

/// Says an agent step is running, with what the step inspector shows about its agent. Said again
/// when that changes before the agent's turn: once Bruk's agents have started, when the step
/// waited for them.
fn announce_agent_step(
    cursor: &ExecutionCursor<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    agent_info: StepAgentInfo,
    step_index: usize,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) {
    let provider = &bundle.provider;
    let actor_badge = match bundle.agent.as_ref() {
        Some(agent) => format!("{} · {}", provider.label(), agent.id),
        None => provider.label(),
    };
    let git_info = current_git_info(cursor);

    let _ = cursor.tx.send(RunnerEvent::StepStarted {
        step_index,
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge,
        attempt,
        max_attempts,
        agent_info: Box::new(agent_info),
        git_info: Box::new(git_info),
    });
}

/// Announces an agent step (and the steering notes its prompt got), and reports the secret and
/// MCP problems found before its agent starts. Fails the step when one of them blocks it.
#[allow(clippy::too_many_arguments)]
fn begin_agent_step(
    cursor: &ExecutionCursor<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    agent_info: StepAgentInfo,
    resolved: Option<&ResolvedSecrets>,
    steering: &[String],
    step_index: usize,
    started: Instant,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<(), RunnerError> {
    announce_agent_step(
        cursor,
        step,
        bundle,
        agent_info,
        step_index,
        attempt,
        max_attempts,
    );

    for note in steering {
        let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            entry: StepTranscriptEntry::UserSteering {
                message: note.clone(),
            },
        });
    }

    // Report any dedicated blocking secret problems (e.g. broken AgentAndSteps or MCP secret).
    let mut secret_blocking: Vec<String> = Vec::new();
    for problem in &bundle.secret_problems {
        if problem.blocking {
            secret_blocking.push(problem.title());
        }
        report_secret_problem(cursor, step_index, &step.name, problem.clone());
    }
    if let Some(resolved) = resolved {
        for failure in resolved.failures.values() {
            let problem = failure.to_problem(Some(cursor.request.project_id));
            if !bundle
                .secret_problems
                .iter()
                .any(|p| p.dedupe_key() == problem.dedupe_key())
            {
                secret_blocking.push(problem.title());
                report_secret_problem(cursor, step_index, &step.name, problem);
            }
        }
    }
    if !secret_blocking.is_empty() {
        let summary = secret_blocking.join("; ");
        let _ = cursor.tx.send(RunnerEvent::StepFinished {
            step_index,
            status: RunStepStatus::Failed,
            duration_ms: started.elapsed().as_millis() as u64,
            output_preview: truncate_for_prompt(&summary, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        return Err(RunnerError::Secret(format!(
            "step '{}' cannot run due to secret failure: {summary}",
            step.name
        )));
    }

    for problem in &bundle.mcp.problems {
        report_mcp_problem(cursor, step_index, &step.name, problem.clone());
    }
    if let Some(summary) = bundle.mcp.blocking_summary() {
        let _ = cursor.tx.send(RunnerEvent::StepFinished {
            step_index,
            status: RunStepStatus::Failed,
            duration_ms: started.elapsed().as_millis() as u64,
            output_preview: truncate_for_prompt(&summary, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        return Err(RunnerError::Mcp(format!(
            "step '{}' can't run without its MCP servers: {summary}",
            step.name
        )));
    }
    Ok(())
}

/// Shows a secret problem in the step's transcript and passes it on for notifications.
fn report_secret_problem(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    step_title: &str,
    problem: SecretProblem,
) {
    let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        entry: StepTranscriptEntry::SecretProblem {
            problem: problem.clone(),
        },
    });
    let _ = cursor.tx.send(RunnerEvent::SecretProblem {
        step_index: Some(step_index),
        step_title: step_title.to_owned(),
        problem,
    });
}

/// Shows an MCP problem in the step's transcript and passes it on for notifications.
fn report_mcp_problem(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    step_title: &str,
    problem: McpProblem,
) {
    let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        entry: StepTranscriptEntry::McpProblem {
            problem: problem.clone(),
        },
    });
    let _ = cursor.tx.send(RunnerEvent::McpProblem {
        step_index,
        step_title: step_title.to_owned(),
        problem,
    });
}

/// Reports a server the agent failed to start: as a problem, and as the server's last error.
fn report_mcp_failure(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    step_title: &str,
    provider: AgentProviderId,
    problem: McpProblem,
) {
    if let Some(server) = problem.server.clone() {
        let _ = cursor.tx.send(RunnerEvent::McpServerFailed {
            step_title: step_title.to_owned(),
            provider,
            server,
            reason: cursor.redactor.redact(&problem.reason),
        });
    }
    report_mcp_problem(cursor, step_index, step_title, problem);
}

fn execute_shell_step(
    cursor: &mut ExecutionCursor<'_>,
    step: &ShellCommandStepDef,
    ctx: &mut TemplateContext,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();
    let rendered_cmd = ctx.render(&step.command);
    // Untrusted text reaches the command only as data, through variables it reads.
    let step_env: BTreeMap<&str, String> = step
        .env
        .iter()
        .map(|(name, value)| (name.as_str(), ctx.render(value)))
        .collect();

    let _ = cursor.tx.send(RunnerEvent::StepStarted {
        step_index,
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: format!("Shell · {}", truncate_for_prompt(&rendered_cmd, 42)),
        attempt,
        max_attempts,
        agent_info: Box::new(StepAgentInfo {
            agent_name: "Shell".to_owned(),
            agent_scope: None,
            provider: "Local shell".to_owned(),
            model: "sh".to_owned(),
            sandbox: cursor.request.default_sandbox.label().to_owned(),
            config: "Isolated env".to_owned(),
            approvals: "Auto".to_owned(),
        }),
        git_info: Box::new(current_git_info(cursor)),
    });

    // Shell steps receive plain project vars + `AgentAndSteps` secrets ONLY, and explicitly strip
    // excluded, unshared, undelivered, `Internal`, `GH_TOKEN`, and `OP_*` vars (§7).
    let (shell_env, shell_env_remove) =
        if let Some(resolver) = cursor.request.secret_resolver.as_ref() {
            let resolved = resolver.resolve_for_execution(
                cursor.request.project_id,
                &mut cursor.secrets_cache,
                cursor.control.cancellation_token(),
            );
            if !resolved.failures.is_empty() {
                let mut msgs = Vec::new();
                for failure in resolved.failures.values() {
                    let problem = failure.to_problem(Some(cursor.request.project_id));
                    msgs.push(problem.title());
                    report_secret_problem(cursor, step_index, &step.name, problem);
                }
                let summary = msgs.join("; ");
                let _ = cursor.tx.send(RunnerEvent::StepFinished {
                    step_index,
                    status: RunStepStatus::Failed,
                    duration_ms: started.elapsed().as_millis() as u64,
                    output_preview: truncate_for_prompt(&summary, 240),
                    tokens_used: 0,
                    cost_micros: 0,
                    cost_is_estimate: false,
                    cost_unreported: false,
                });
                return Err(RunnerError::Secret(format!(
                    "shell step '{}' cannot run due to secret failure: {summary}",
                    step.name
                )));
            }
            cursor.redact_resolved(&resolved);
            (
                resolved.agent_and_steps_env(),
                resolved.strip_from_child_env.clone(),
            )
        } else {
            (cursor.request.project_env.clone(), BTreeSet::new())
        };

    // Its own session and process group, so Stop and quitting end what the command started too,
    // and a command that would prompt on the terminal Bruk was started from fails instead.
    let mut command = ChildCommand::new("/bin/sh")
        .arg("-c")
        .arg(&rendered_cmd)
        .current_dir(cursor.working_dir)
        .new_session();
    for key in &shell_env_remove {
        command = command.env_remove(key);
    }
    let command = command.envs(&shell_env).envs(&step_env);
    let output = match command.run_cancellable(&|| cursor.control.is_stopped()) {
        Ok(output) => output,
        Err(ChildError::Cancelled) => return Err(RunnerError::Stopped),
        Err(err) => {
            return Err(RunnerError::Process(format!(
                "failed to run shell command: {err}"
            )));
        }
    };
    if output.output_incomplete {
        log::warn!(
            "workflow.step.shell_output_incomplete run_id={} step_index={} step={:?} reason=pipes_held_open_after_exit",
            cursor.request.run_id,
            step_index,
            step.name,
        );
    }
    let duration_ms = started.elapsed().as_millis() as u64;
    let stdout_lines = output_lines(&output.stdout);
    let stderr_lines = output_lines(&output.stderr);

    let exit_code = output.status.code().unwrap_or(-1);
    let redacted_stdout_lines: Vec<String> = stdout_lines
        .iter()
        .map(|l| cursor.redactor.redact(l))
        .collect();
    let redacted_stderr_lines: Vec<String> = stderr_lines
        .iter()
        .map(|l| cursor.redactor.redact(l))
        .collect();
    let stdout_str = redacted_stdout_lines.join("\n");
    let stderr_str = redacted_stderr_lines.join("\n");

    let mut terminal_lines: Vec<TerminalLine> = redacted_stdout_lines
        .iter()
        .take(80)
        .map(|line| TerminalLine {
            badge: None,
            badge_tone: TerminalBadgeTone::Info,
            text: line.clone(),
            muted_suffix: None,
        })
        .collect();
    for err_line in redacted_stderr_lines.iter().take(40) {
        terminal_lines.push(TerminalLine {
            badge: Some("ERR".to_owned()),
            badge_tone: TerminalBadgeTone::Fail,
            text: err_line.clone(),
            muted_suffix: None,
        });
    }

    let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        entry: StepTranscriptEntry::ToolCall {
            verb: "Run".to_owned(),
            target: cursor.redactor.redact(&rendered_cmd),
            status_text: if exit_code == 0 {
                "exit 0".to_owned()
            } else {
                format!("exit {exit_code}")
            },
            status_tone: if exit_code == 0 {
                ToolStatusTone::Success
            } else {
                ToolStatusTone::Error
            },
            output_lines: terminal_lines,
            expanded: exit_code != 0,
        },
    });

    let combined = if stderr_str.is_empty() {
        stdout_str.clone()
    } else if stdout_str.is_empty() {
        stderr_str.clone()
    } else {
        format!("{stdout_str}\n{stderr_str}")
    };
    record_step_outputs(
        ctx,
        &step.id,
        exit_code,
        &stdout_str,
        &stderr_str,
        &combined,
    );
    emit_live_diffs(cursor);

    let step_status = if cursor.control.is_stopped() {
        RunStepStatus::Stopped
    } else if exit_code == 0 {
        RunStepStatus::Done
    } else {
        RunStepStatus::Failed
    };

    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status: step_status,
        duration_ms,
        output_preview: truncate_for_prompt(&combined, 240),
        tokens_used: 0,
        cost_micros: 0,
        cost_is_estimate: false,
        cost_unreported: false,
    });
    log::info!(
        "workflow.step.shell_finished run_id={} step_index={} step={:?} status={step_status:?} exit_code={exit_code} duration_ms={duration_ms}",
        cursor.request.run_id,
        step_index,
        step.name,
    );

    if cursor.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    // Inside a loop (`attempt.is_some()`), non-zero exit codes are evaluated by loop exit conditions!
    if exit_code != 0 && attempt.is_none() {
        return Err(RunnerError::Process(format!(
            "shell step '{}' exited with status {exit_code}",
            step.name
        )));
    }

    Ok(StepOutputCapture {
        exit_code,
        stdout: stdout_str,
        stderr: stderr_str,
        output: combined,
    })
}

fn execute_approval_gate(
    cursor: &mut ExecutionCursor<'_>,
    step_id: &str,
    step_name: &str,
    prompt_template: &str,
    ctx: &mut TemplateContext,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();
    let rendered_prompt = ctx.render(prompt_template);

    let _ = cursor.tx.send(RunnerEvent::StepStarted {
        step_index,
        step_id: step_id.to_owned(),
        title: step_name.to_owned(),
        actor_badge: "You".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(StepAgentInfo {
            agent_name: "Human approval".to_owned(),
            agent_scope: None,
            provider: "Operator".to_owned(),
            model: "Manual gate".to_owned(),
            sandbox: "—".to_owned(),
            config: "Inbox".to_owned(),
            approvals: "Required".to_owned(),
        }),
        git_info: Box::new(current_git_info(cursor)),
    });

    let (diffs, diff_summary) = gate_diffs(cursor);
    let _ = cursor.tx.send(RunnerEvent::DiffUpdated { diffs });

    let gate_id = format!("gate-{}-{step_index}", cursor.request.run_id);
    // Open the gate before announcing it: listeners may resolve it as soon as they receive
    // ApprovalRequested, possibly before this thread reaches wait_for_gate.
    cursor.control.open_gate(&gate_id);
    let _ = cursor.tx.send(RunnerEvent::ApprovalRequested {
        gate_id: gate_id.clone(),
        step_index,
        step_title: step_name.to_owned(),
        prompt: cursor.redactor.redact(&rendered_prompt),
        branch_name: cursor.branch_name.to_owned(),
        base_branch: cursor.request.default_branch.clone(),
        diff_summary,
    });

    // Clear and zeroize RunSecrets immediately before suspending at an ApprovalGate (§4)
    // so decrypted credentials never sit in RAM while waiting for human review.
    cursor.secrets_cache.clear_and_zeroize();
    log::info!(
        "workflow.gate.requested run_id={} gate_id={gate_id} step={:?}",
        cursor.request.run_id,
        step_name,
    );

    let decision = cursor.control.wait_for_gate();
    let duration_ms = started.elapsed().as_millis() as u64;
    let decision_label = match &decision {
        GateDecision::Approve { .. } => "approve",
        GateDecision::RequestChanges { .. } => "request_changes",
        GateDecision::Stop | GateDecision::StartWithout { .. } => "stop",
    };
    log::info!(
        "workflow.gate.decided run_id={} gate_id={gate_id} decision={decision_label} wait_ms={duration_ms}",
        cursor.request.run_id,
    );

    match decision {
        GateDecision::Approve { note } => {
            let msg = match note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(n) => format!("Approved: {n}"),
                None => "Approved by operator.".to_owned(),
            };
            let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                entry: StepTranscriptEntry::UserSteering {
                    message: msg.clone(),
                },
            });
            record_step_outputs(ctx, step_id, 0, &msg, "", &msg);
            let _ = cursor.tx.send(RunnerEvent::StepFinished {
                step_index,
                status: RunStepStatus::Done,
                duration_ms,
                output_preview: msg.clone(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Ok(StepOutputCapture {
                exit_code: 0,
                output: msg,
                ..Default::default()
            })
        }
        GateDecision::RequestChanges { note } => {
            let reason = note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Changes requested at review gate");
            let _ = cursor.tx.send(RunnerEvent::StepFinished {
                step_index,
                status: RunStepStatus::Failed,
                duration_ms,
                output_preview: reason.to_owned(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Err(RunnerError::Process(reason.to_owned()))
        }
        // Starting without MCP servers answers a step waiting for them, not an approval.
        GateDecision::Stop | GateDecision::StartWithout { .. } => {
            let _ = cursor.tx.send(RunnerEvent::StepFinished {
                step_index,
                status: RunStepStatus::Stopped,
                duration_ms,
                output_preview: "Stopped at approval gate".to_owned(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Err(RunnerError::Stopped)
        }
    }
}

fn execute_composite(
    cursor: &mut ExecutionCursor<'_>,
    step: &CompositeStepDef,
    parent_ctx: &mut TemplateContext,
) -> Result<StepOutputCapture, RunnerError> {
    let comp = cursor
        .request
        .catalog
        .resolve_composite(&step.uses)
        .cloned()
        .ok_or_else(|| RunnerError::CompositeNotFound(step.uses.clone()))?;
    let canonical = comp.canonical_id();
    if cursor.composite_stack.contains(&canonical) {
        let mut chain = cursor.composite_stack.clone();
        chain.push(canonical);
        return Err(RunnerError::CompositeCycle(chain.join(" → ")));
    }

    // A composite a run stopped in goes on with what its steps had rendered with.
    let mut child_ctx = match cursor.take_resume_frame() {
        Some(ResumeFrame::Composite { template }) => template,
        Some(frame) => {
            return Err(resume_mismatch(
                &frame,
                &format!("the composite step '{}'", step.name),
            ));
        }
        None => {
            let mut child_ctx = TemplateContext {
                inputs: BTreeMap::new(),
                step_outputs: parent_ctx.step_outputs.clone(),
                loop_attempt: None,
                loop_previous: BTreeMap::new(),
            };
            for (k, param) in &comp.inputs {
                if let Some(default_val) = param.default.as_ref() {
                    child_ctx.inputs.insert(k.clone(), default_val.clone());
                }
            }
            for (k, expr) in &step.with {
                let rendered = parent_ctx.render(expr);
                child_ctx.inputs.insert(k.clone(), rendered);
            }
            child_ctx
        }
    };

    cursor.composite_stack.push(canonical);
    let result = execute_node_list(cursor, &comp.nodes, &mut child_ctx);
    cursor.composite_stack.pop();
    if let Err(RunnerError::Held(mut at)) = result {
        at.frames.push(ResumeFrame::Composite {
            template: child_ctx,
        });
        return Err(RunnerError::Held(at));
    }
    result?;

    let mut primary_output = String::new();
    for (out_name, expr) in &comp.outputs {
        let rendered = child_ctx.render(expr);
        parent_ctx
            .step_outputs
            .insert(format!("{}.{out_name}", step.id), rendered.clone());
        if primary_output.is_empty() {
            primary_output = rendered;
        }
    }
    parent_ctx
        .step_outputs
        .insert(format!("{}.output", step.id), primary_output.clone());

    Ok(StepOutputCapture {
        output: primary_output,
        ..Default::default()
    })
}

fn execute_loop(
    cursor: &mut ExecutionCursor<'_>,
    lp: &LoopNodeDef,
    ctx: &mut TemplateContext,
) -> Result<StepOutputCapture, RunnerError> {
    let max_attempts = lp.max_attempts.max(1);
    let mut last_capture = StepOutputCapture::default();
    let fallback = loop_fallback(lp);

    // A loop a run stopped in goes on in the attempt, and at the step, it stopped at, with what
    // the attempt's earlier steps gave; or at its fallback step, once it ran out of attempts.
    let (first_attempt, mut resumed) = match cursor.take_resume_frame() {
        None => (1, None),
        Some(ResumeFrame::Loop {
            attempt,
            next,
            outputs,
            last,
        }) if (1..=max_attempts).contains(&attempt) && next < lp.steps.len() => {
            (attempt, Some((next, outputs, last)))
        }
        Some(ResumeFrame::LoopFallback) if fallback.is_some() => (max_attempts + 1, None),
        Some(frame) => {
            return Err(resume_mismatch(&frame, &format!("the loop '{}'", lp.name)));
        }
    };

    for attempt in first_attempt..=max_attempts {
        if cursor.control.is_stopped() {
            return Err(RunnerError::Stopped);
        }

        let (start, mut iter_outputs) = match resumed.take() {
            Some((next, outputs, last)) => {
                last_capture = StepOutputCapture {
                    exit_code: last.exit_code,
                    stdout: last.stdout,
                    stderr: last.stderr,
                    output: last.output,
                };
                (next, outputs)
            }
            None => {
                // A run going on at the start of an attempt, held before its first step (and kept
                // across a restart), comes through the arm above: it waited, if at all, before it
                // was held, so it goes straight on.
                if attempt > 1 {
                    wait_before_attempt(cursor, lp, attempt, max_attempts)?;
                    if lp.discard_file_changes {
                        discard_attempt_changes(cursor, lp, attempt);
                    }
                }
                (0, BTreeMap::new())
            }
        };
        ctx.loop_attempt = Some(attempt);
        for (index, child) in lp.steps.iter().enumerate().skip(start) {
            // Ahead of this step: the rest of the attempt, every step again while another
            // attempt may come, and the fallback step.
            let defaults = agent_defaults(cursor.request);
            let mut ahead = agent_steps(&lp.steps[index + 1..], defaults);
            if attempt < max_attempts {
                ahead.extend(agent_steps(&lp.steps, defaults));
            }
            if let Some(fallback) = fallback {
                ahead.extend(agent_steps(std::slice::from_ref(fallback), defaults));
            }
            cursor.ahead.push(ahead);
            let result = execute_node(cursor, child, ctx, Some(attempt), Some(max_attempts));
            cursor.ahead.pop();
            let cap = match result {
                Err(RunnerError::Held(mut at)) => {
                    at.frames.push(ResumeFrame::Loop {
                        attempt,
                        next: index,
                        outputs: iter_outputs,
                        last: LoopStepCapture {
                            exit_code: last_capture.exit_code,
                            stdout: last_capture.stdout,
                            stderr: last_capture.stderr,
                            output: last_capture.output,
                        },
                    });
                    return Err(RunnerError::Held(at));
                }
                other => other?,
            };
            iter_outputs.insert(
                format!("{}.exit_code", child.id()),
                cap.exit_code.to_string(),
            );
            iter_outputs.insert(format!("{}.stdout", child.id()), cap.stdout.clone());
            iter_outputs.insert(format!("{}.stderr", child.id()), cap.stderr.clone());
            iter_outputs.insert(format!("{}.output", child.id()), cap.output.clone());
            iter_outputs.insert(
                format!("{}.status", child.id()),
                if cap.exit_code == 0 {
                    "ok".to_owned()
                } else {
                    "failed".to_owned()
                },
            );
            last_capture = cap;
        }

        let satisfied = match lp.repeat {
            LoopRepeatMode::FixedCount => attempt == max_attempts,
            LoopRepeatMode::UntilCheckPasses | LoopRepeatMode::ForEachItem => {
                if lp.exit_conditions.is_empty() {
                    last_capture.exit_code == 0
                } else {
                    lp.exit_conditions
                        .iter()
                        .all(|cond| evaluate_exit_condition(cond, &iter_outputs))
                }
            }
        };

        if satisfied {
            ctx.loop_attempt = None;
            ctx.loop_previous.clear();
            return Ok(last_capture);
        }

        if lp.pass_previous_outputs {
            ctx.loop_previous = iter_outputs;
        }
    }

    ctx.loop_attempt = None;
    match lp.on_exhausted {
        LoopExhaustedAction::GoToFallbackStep => match fallback {
            Some(fallback) => run_loop_fallback(cursor, lp, fallback, ctx, max_attempts),
            None => Err(loop_exhausted(lp, max_attempts)),
        },
        LoopExhaustedAction::FailRun => Err(loop_exhausted(lp, max_attempts)),
        LoopExhaustedAction::AskApproval => execute_approval_gate(
            cursor,
            &format!("{}_exhausted", lp.id),
            &format!("{} exhausted", lp.name),
            &format!(
                "Loop '{}' reached {max_attempts} attempts without passing. Approve to continue anyway or stop.",
                lp.name
            ),
            ctx,
        ),
        LoopExhaustedAction::ContinueNext => Ok(last_capture),
    }
}

/// Why a run fails when its loop `lp` ran out of its `max_attempts` without passing.
fn loop_exhausted(lp: &LoopNodeDef, max_attempts: u32) -> RunnerError {
    RunnerError::Process(format!(
        "loop '{}' exhausted {max_attempts} attempts",
        lp.name
    ))
}

/// Runs `fallback`, the step of the loop `lp` for when it runs out of its `max_attempts` (to
/// report on the issue, say), and then fails the run with the loop's reason: the run never goes
/// on from it. The last step the run started, the fallback step itself unless it started none,
/// says so in its transcript. A fallback step that fails says so there too, and in the run's
/// error beside the loop's reason. A fallback step held or stopped holds or stops the run, as
/// any step does.
fn run_loop_fallback(
    cursor: &mut ExecutionCursor<'_>,
    lp: &LoopNodeDef,
    fallback: &WorkflowNodeDef,
    ctx: &mut TemplateContext,
    max_attempts: u32,
) -> Result<StepOutputCapture, RunnerError> {
    let failure = match execute_node(cursor, fallback, ctx, None, None) {
        Err(RunnerError::Held(mut at)) => {
            at.frames.push(ResumeFrame::LoopFallback);
            return Err(RunnerError::Held(at));
        }
        Err(RunnerError::Stopped) => return Err(RunnerError::Stopped),
        Ok(_) => None,
        Err(err) => Some(cursor.redactor.redact(&process_failure(&err))),
    };
    let ran_out = format!(
        "'{}' ran out of its {max_attempts} attempt{}, so its fallback step '{}' ran",
        lp.name,
        if max_attempts == 1 { "" } else { "s" },
        fallback.name()
    );
    let (message, error) = match &failure {
        None => (
            format!("{ran_out}. The run stops here, failed."),
            loop_exhausted(lp, max_attempts),
        ),
        Some(reason) => {
            log::warn!(
                "workflow.loop.fallback_failed run_id={} loop={} step={:?} err={reason}",
                cursor.request.run_id,
                lp.id,
                fallback.id(),
            );
            (
                format!("{ran_out}, and it failed: {reason}. The run stops here, failed."),
                RunnerError::Process(format!(
                    "loop '{}' exhausted {max_attempts} attempts; its fallback step '{}' failed: \
                     {reason}",
                    lp.name,
                    fallback.name()
                )),
            )
        }
    };
    if let Some(step_index) = cursor.next_step_index.checked_sub(1) {
        let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            entry: StepTranscriptEntry::Notice { message },
        });
    }
    Err(error)
}

/// What `err` says went wrong, without the "process execution failed" every process error's
/// message starts with.
fn process_failure(err: &RunnerError) -> String {
    match err {
        RunnerError::Process(reason) => reason.clone(),
        other => other.to_string(),
    }
}

/// The host that provides the run's issue source, telling the step's transcript while it waits
/// for the host to start.
fn issue_source_host(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    source: &RunIssueSource,
) -> Result<Arc<factory_modules::ModuleHost>, RunnerError> {
    cursor
        .request
        .agent_modules
        .wait_for_issue_source(
            &source.id,
            || {
                let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
                    step_index,
                    entry: StepTranscriptEntry::Notice {
                        message: factory_modules::STARTING_AGENTS.to_owned(),
                    },
                });
            },
            &|| cursor.control.is_stopped(),
        )
        .map_err(|err| match err {
            factory_modules::NoHost::Stopped => RunnerError::Stopped,
            factory_modules::NoHost::Unavailable(reason) => RunnerError::Process(reason),
            factory_modules::NoHost::NotProvided(why) => RunnerError::Process(why.to_string()),
        })
}

/// What an issue step shows about where it acts.
fn issue_step_info(source: Option<&RunIssueSource>, config: &str) -> StepAgentInfo {
    StepAgentInfo {
        agent_name: source.map_or_else(|| "Issue source".to_owned(), |s| s.name.clone()),
        agent_scope: None,
        provider: source.map_or_else(|| "—".to_owned(), |s| format!("{} module", s.module_name)),
        model: "—".to_owned(),
        sandbox: "—".to_owned(),
        config: config.to_owned(),
        approvals: "Auto".to_owned(),
    }
}

fn finish_issue_step(
    cursor: &mut ExecutionCursor<'_>,
    step_index: usize,
    started: Instant,
    outcome: Result<String, RunnerError>,
) -> Result<String, RunnerError> {
    let duration_ms = started.elapsed().as_millis() as u64;
    let (status, preview) = match &outcome {
        Ok(msg) => (RunStepStatus::Done, truncate_for_prompt(msg, 240)),
        Err(err) => (RunStepStatus::Failed, err.to_string()),
    };
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status,
        duration_ms,
        output_preview: preview,
        tokens_used: 0,
        cost_micros: 0,
        cost_is_estimate: false,
        cost_unreported: false,
    });
    outcome
}

/// A module step's `with:` with every text in it rendered, however deep. The module gets it as
/// data, never as code, so it may take untrusted text such as the issue's title.
fn render_module_step_inputs(
    with: &BTreeMap<String, serde_json::Value>,
    ctx: &TemplateContext,
) -> SettingsMap {
    fn render(value: &serde_json::Value, ctx: &TemplateContext) -> serde_json::Value {
        match value {
            serde_json::Value::String(text) => serde_json::Value::String(ctx.render(text)),
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.iter().map(|item| render(item, ctx)).collect())
            }
            serde_json::Value::Object(map) => serde_json::Value::Object(
                map.iter()
                    .map(|(key, item)| (key.clone(), render(item, ctx)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    with.iter()
        .map(|(key, value)| (key.clone(), render(value, ctx)))
        .collect()
}

/// What the step inspector shows about a module step: its type and the module it comes from,
/// once the host has said.
fn module_step_info(
    uses: &str,
    step_type: Option<&factory_modules::StepTypeInfo>,
) -> StepAgentInfo {
    StepAgentInfo {
        agent_name: step_type.map_or_else(|| uses.to_owned(), |info| info.descriptor.title.clone()),
        agent_scope: step_type.map(|info| format!("Module · {}", info.module_name)),
        provider: step_type.map_or_else(
            || "Module".to_owned(),
            |info| format!("{} module", info.module_name),
        ),
        model: "—".to_owned(),
        sandbox: "—".to_owned(),
        config: uses.to_owned(),
        approvals: "Auto".to_owned(),
    }
}

/// The step's log as lines of its transcript entry.
fn module_step_log_line(entry: StepLogEntry, redactor: &SecretRedactor) -> TerminalLine {
    let (badge, badge_tone) = match entry.level {
        StepLogLevel::Error => (Some("ERR".to_owned()), TerminalBadgeTone::Fail),
        StepLogLevel::Warning => (Some("WARN".to_owned()), TerminalBadgeTone::Runs),
        _ => (None, TerminalBadgeTone::Info),
    };
    TerminalLine {
        badge,
        badge_tone,
        text: redactor.redact(&entry.message),
        muted_suffix: None,
    }
}

/// What a module step used, as its outcome reported it.
#[derive(Debug, Default, Clone, Copy)]
struct ModuleStepUsage {
    tokens: u64,
    /// In millionths of a dollar.
    cost_micros: u64,
    cost_is_estimate: bool,
    /// It reported tokens but no cost.
    cost_unreported: bool,
}

/// Counts the usage a module step reported toward the run's tokens and cost. Tokens it reported
/// no cost for count with none: Bruk keeps no price list, so the run's cost then covers only the
/// steps that reported one.
fn count_module_step_usage(
    cursor: &mut ExecutionCursor<'_>,
    usage: Option<&UsageReport>,
) -> ModuleStepUsage {
    let Some(usage) = usage else {
        return ModuleStepUsage::default();
    };
    let tokens = usage.total_tokens();
    let cost_micros = usage.cost_micros.unwrap_or(0);
    let cost_is_estimate = usage.cost_micros.is_some() && usage.cost_is_estimate;
    cursor.total_tokens = cursor.total_tokens.saturating_add(tokens);
    cursor.total_cost_micros = cursor.total_cost_micros.saturating_add(cost_micros);
    cursor.cost_is_estimate |= cost_is_estimate;
    if cost_is_estimate {
        cursor.estimated_cost_micros = cursor.estimated_cost_micros.saturating_add(cost_micros);
    }
    let cost_unreported = tokens > 0 && usage.cost_micros.is_none();
    cursor.cost_unreported |= cost_unreported;
    ModuleStepUsage {
        tokens,
        cost_micros,
        cost_is_estimate,
        cost_unreported,
    }
}

/// Runs a step of a type a module contributes (`step.type`) through the module host, which
/// prepares and checks its inputs and removes the run's secrets from what it reports; its
/// summary and outputs become `steps.<id>.*` for the steps after it, and the usage it reports
/// counts toward the run's tokens and cost.
fn execute_module_step(
    cursor: &mut ExecutionCursor<'_>,
    step: &ModuleStepDef,
    ctx: &mut TemplateContext,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();
    let uses = step.uses.trim().to_owned();
    let with = render_module_step_inputs(&step.with, ctx);
    let announce = |cursor: &ExecutionCursor<'_>, info: StepAgentInfo| {
        let _ = cursor.tx.send(RunnerEvent::StepStarted {
            step_index,
            step_id: step.id.clone(),
            title: step.name.clone(),
            actor_badge: module_step_actor(&uses),
            attempt,
            max_attempts,
            agent_info: Box::new(info),
            git_info: Box::new(current_git_info(cursor)),
        });
    };
    announce(cursor, module_step_info(&uses, None));
    let fail = |cursor: &ExecutionCursor<'_>, message: String| {
        let message = cursor.redactor.redact(&message);
        let _ = cursor.tx.send(RunnerEvent::StepFinished {
            step_index,
            status: RunStepStatus::Failed,
            duration_ms: started.elapsed().as_millis() as u64,
            output_preview: truncate_for_prompt(&message, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        RunnerError::ModuleStep(format!("step '{}' failed: {message}", step.name))
    };

    // The step's environment is what a shell step gets: plain project variables and "Agent and
    // steps" secrets, never Bruk's own credentials. The module reaches it through a token.
    let mut environment = match cursor.request.secret_resolver.as_ref() {
        Some(resolver) => {
            let resolved = resolver.resolve_for_execution(
                cursor.request.project_id,
                &mut cursor.secrets_cache,
                cursor.control.cancellation_token(),
            );
            if !resolved.failures.is_empty() {
                let mut msgs = Vec::new();
                for failure in resolved.failures.values() {
                    let problem = failure.to_problem(Some(cursor.request.project_id));
                    msgs.push(problem.title());
                    report_secret_problem(cursor, step_index, &step.name, problem);
                }
                return Err(fail(
                    cursor,
                    format!("its secrets couldn't be read: {}", msgs.join("; ")),
                ));
            }
            cursor.redact_resolved(&resolved);
            SessionEnvironment::from_resolved(&resolved)
        }
        None => cursor
            .request
            .project_env
            .iter()
            .fold(SessionEnvironment::new(), |env, (name, value)| {
                env.with_plain_var(name, value)
            }),
    };
    if let Some(sock) = cursor.request.ssh_auth_sock.as_deref() {
        environment = environment.with_ssh_auth_sock(sock);
    }

    let host = match cursor.request.agent_modules.wait_for_step_type(
        &uses,
        || {
            let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                entry: StepTranscriptEntry::Notice {
                    message: factory_modules::STARTING_AGENTS.to_owned(),
                },
            });
        },
        &|| cursor.control.is_stopped(),
    ) {
        Ok(host) => host,
        Err(factory_modules::NoHost::Stopped) => return Err(RunnerError::Stopped),
        Err(factory_modules::NoHost::Unavailable(reason)) => return Err(fail(cursor, reason)),
        Err(factory_modules::NoHost::NotProvided(why)) => {
            return Err(fail(cursor, why.to_string()));
        }
    };
    let step_type = host.step_type(&uses);
    announce(cursor, module_step_info(&uses, step_type.as_ref()));

    let lines: Arc<Mutex<Vec<TerminalLine>>> = Arc::default();
    let log = {
        let lines = Arc::clone(&lines);
        let redactor = cursor.redactor.clone();
        move |entry: StepLogEntry| {
            let line = module_step_log_line(entry, &redactor);
            lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line);
        }
    };
    let request = StepRunRequest::new(step.id.clone(), cursor.working_dir)
        .with_run_id(cursor.request.run_id.clone())
        .with_step_name(step.name.clone())
        .with_inputs(with)
        .with_project(
            Some(cursor.request.project_id),
            cursor.request.project_name.clone(),
        )
        .with_issue_number(cursor.request.issue_number)
        .with_attempt(attempt)
        .with_environment(environment)
        .with_redactor(Arc::new(cursor.redactor.clone()));
    let outcome = host.run_step(&uses, request, &log, cursor.control.agent_cancel());
    let lines = std::mem::take(
        &mut *lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    let transcript = |cursor: &ExecutionCursor<'_>,
                      status_text: &str,
                      ok: bool,
                      mut lines: Vec<TerminalLine>| {
        lines.truncate(120);
        let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            entry: StepTranscriptEntry::ToolCall {
                verb: "Run".to_owned(),
                target: uses.clone(),
                status_text: status_text.to_owned(),
                status_tone: if ok {
                    ToolStatusTone::Success
                } else {
                    ToolStatusTone::Error
                },
                output_lines: lines,
                expanded: !ok,
            },
        });
    };

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(err) if err.is_cancelled() || cursor.control.is_stopped() => {
            transcript(cursor, "stopped", false, lines);
            let _ = cursor.tx.send(RunnerEvent::StepFinished {
                step_index,
                status: RunStepStatus::Stopped,
                duration_ms,
                output_preview: String::new(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            return Err(RunnerError::Stopped);
        }
        Err(err) => {
            let message = cursor.redactor.redact(&err.to_string());
            let mut lines = lines;
            lines.push(TerminalLine {
                badge: Some("ERR".to_owned()),
                badge_tone: TerminalBadgeTone::Fail,
                text: message.clone(),
                muted_suffix: None,
            });
            transcript(cursor, "error", false, lines);
            log::warn!(
                "workflow.step.module_failed run_id={} step_index={step_index} step={:?} uses={uses} err={message}",
                cursor.request.run_id,
                step.name,
            );
            return Err(fail(cursor, message));
        }
    };

    let succeeded = outcome.is_success();
    let exit_code = i32::from(!succeeded);
    let summary = cursor.redactor.redact(&outcome.summary);
    transcript(
        cursor,
        if succeeded { "done" } else { "failed" },
        succeeded,
        lines,
    );
    let used = count_module_step_usage(cursor, outcome.usage.as_ref());
    record_step_outputs(ctx, &step.id, exit_code, &summary, "", &summary);
    for (name, value) in &outcome.outputs {
        ctx.step_outputs
            .insert(format!("{}.{name}", step.id), cursor.redactor.redact(value));
    }
    emit_live_diffs(cursor);

    let status = if cursor.control.is_stopped() {
        RunStepStatus::Stopped
    } else if succeeded {
        RunStepStatus::Done
    } else {
        RunStepStatus::Failed
    };
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status,
        duration_ms,
        output_preview: truncate_for_prompt(&summary, 240),
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
    });
    log::info!(
        "workflow.step.module_finished run_id={} step_index={step_index} step={:?} uses={uses} status={status:?} outputs={} duration_ms={duration_ms} tokens={} cost_micros={} estimate={} cost_unreported={}",
        cursor.request.run_id,
        step.name,
        outcome.outputs.len(),
        used.tokens,
        used.cost_micros,
        used.cost_is_estimate,
        used.cost_unreported,
    );
    if cursor.control.is_stopped() {
        return Err(RunnerError::Stopped);
    }
    // Inside a loop, a failed step is for the loop's exit conditions to judge.
    if !succeeded && attempt.is_none() {
        return Err(RunnerError::ModuleStep(format!(
            "step '{}' failed: {summary}",
            step.name
        )));
    }
    Ok(StepOutputCapture {
        exit_code,
        stdout: summary.clone(),
        stderr: String::new(),
        output: summary,
    })
}

fn execute_comment_on_issue(
    cursor: &mut ExecutionCursor<'_>,
    step: &CommentOnIssueStepDef,
    ctx: &mut TemplateContext,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();
    let body = cursor.redactor.redact(&ctx.render(&step.body));
    let source = cursor.request.issue_source.clone();

    let _ = cursor.tx.send(RunnerEvent::StepStarted {
        step_index,
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: "Issue source".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(issue_step_info(source.as_ref(), "Issue comment")),
        git_info: Box::new(current_git_info(cursor)),
    });

    let outcome = match (source, cursor.request.issue_number) {
        (Some(source), Some(issue_no)) => {
            issue_source_host(cursor, step_index, &source).and_then(|host| {
                host.comment_on_issue(
                    &source.id,
                    &source.project,
                    issue_no,
                    &body,
                    cursor.control.agent_cancel(),
                )
                .map(|()| format!("Posted comment on #{issue_no} in {}", source.name))
                .map_err(|err| RunnerError::Process(cursor.redactor.redact(&err.to_string())))
            })
        }
        _ => Ok(format!("Comment prepared (no linked issue): {body}")),
    };

    let msg = finish_issue_step(cursor, step_index, started, outcome)?;
    record_step_outputs(ctx, &step.id, 0, &msg, "", &msg);
    Ok(StepOutputCapture {
        output: msg,
        ..Default::default()
    })
}

fn execute_set_issue_status(
    cursor: &mut ExecutionCursor<'_>,
    step: &SetIssueStatusStepDef,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();
    let source = cursor.request.issue_source.clone();
    let status = step
        .status
        .as_deref()
        .map(str::trim)
        .filter(|status| !status.is_empty())
        .map(str::to_owned);

    let _ = cursor.tx.send(RunnerEvent::StepStarted {
        step_index,
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: "Issue source".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(issue_step_info(
            source.as_ref(),
            if status.is_some() {
                "Labels and status"
            } else {
                "Labels"
            },
        )),
        git_info: Box::new(current_git_info(cursor)),
    });

    let outcome = match (source, cursor.request.issue_number) {
        (Some(source), Some(issue_no)) => {
            issue_source_host(cursor, step_index, &source).and_then(|host| {
                let cancel = cursor.control.agent_cancel();
                let mut failures = Vec::new();
                if (!step.add_labels.is_empty() || !step.remove_labels.is_empty())
                    && let Err(err) = host.update_issue_labels(
                        &source.id,
                        &source.project,
                        issue_no,
                        &step.add_labels,
                        &step.remove_labels,
                        cancel,
                    )
                {
                    failures.push(err.to_string());
                }
                if let Some(status) = &status
                    && let Err(err) =
                        host.set_issue_status(&source.id, &source.project, issue_no, status, cancel)
                {
                    failures.push(format!("couldn't move it to '{status}': {err}"));
                }
                if failures.is_empty() {
                    Ok(match &status {
                        Some(status) => format!(
                            "Updated #{issue_no} in {} and moved it to '{status}'",
                            source.name
                        ),
                        None => format!("Updated labels on #{issue_no} in {}", source.name),
                    })
                } else {
                    Err(RunnerError::Process(
                        cursor.redactor.redact(&failures.join("; ")),
                    ))
                }
            })
        }
        _ => Ok("No linked issue; labels unchanged".to_owned()),
    };

    finish_issue_step(cursor, step_index, started, outcome)?;
    Ok(StepOutputCapture::default())
}

fn execute_open_pr(
    cursor: &mut ExecutionCursor<'_>,
    step: &OpenPullRequestStepDef,
    ctx: &mut TemplateContext,
) -> Result<StepOutputCapture, RunnerError> {
    let step_index = cursor.next_step_index;
    cursor.next_step_index += 1;
    let started = Instant::now();

    let rendered_title = cursor.redactor.redact(&ctx.render(&step.title));
    let title = if rendered_title.trim().is_empty() {
        format!(
            "{} (run #{})",
            cursor.request.workflow.name, cursor.request.run_number
        )
    } else {
        rendered_title.trim().to_owned()
    };
    let mut body = cursor.redactor.redact(&ctx.render(&step.body));
    if cursor.request.link_pr_closes_issue
        && let Some(issue_no) = cursor.request.issue_number
        && !body.contains(&format!("#{issue_no}"))
    {
        body.push_str(&format!("\n\nCloses #{issue_no}"));
    }

    let _ = cursor.tx.send(RunnerEvent::StepStarted {
        step_index,
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge: "GitHub PR".to_owned(),
        attempt: None,
        max_attempts: None,
        agent_info: Box::new(StepAgentInfo {
            agent_name: "Pull Request".to_owned(),
            agent_scope: None,
            provider: "gh CLI".to_owned(),
            model: "—".to_owned(),
            sandbox: "—".to_owned(),
            config: "gh pr create".to_owned(),
            approvals: "Auto".to_owned(),
        }),
        git_info: Box::new(current_git_info(cursor)),
    });

    let resolved_auth = cursor.resolve_github_auth_for_step()?;
    let pr_result = create_pull_request(cursor, step, &title, &body, resolved_auth.as_ref())
        .map(|url| cursor.redactor.redact(&url))
        .map_err(|err| cursor.redactor.redact(&err));

    let duration_ms = started.elapsed().as_millis() as u64;
    if pr_result.is_err() && cursor.control.is_stopped() {
        let _ = cursor.tx.send(RunnerEvent::StepFinished {
            step_index,
            status: RunStepStatus::Stopped,
            duration_ms,
            output_preview: String::new(),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        return Err(RunnerError::Stopped);
    }
    let pr_result = pr_result.map_err(RunnerError::Process);
    match pr_result {
        Ok(url) => {
            record_step_outputs(ctx, &step.id, 0, &url, "", &url);
            let _ = cursor.tx.send(RunnerEvent::StepFinished {
                step_index,
                status: RunStepStatus::Done,
                duration_ms,
                output_preview: url.clone(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Ok(StepOutputCapture {
                stdout: url.clone(),
                output: url,
                ..Default::default()
            })
        }
        Err(err) => {
            let _ = cursor.tx.send(RunnerEvent::StepFinished {
                step_index,
                status: RunStepStatus::Failed,
                duration_ms,
                output_preview: err.to_string(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            });
            Err(err)
        }
    }
}

/// Pushes the run's branch and opens the pull request with `gh pr create`, returning what `gh`
/// printed (the pull request's URL), or why it couldn't, unredacted. Stopping the run ends
/// whichever call is running, and the two that wait on GitHub have deadlines.
fn create_pull_request(
    cursor: &ExecutionCursor<'_>,
    step: &OpenPullRequestStepDef,
    title: &str,
    body: &str,
    auth: Option<&GitHubAuth>,
) -> Result<String, String> {
    let gh_bin =
        resolve_gh_binary(cursor.request.path_env.as_deref()).map_err(|err| err.to_string())?;
    let branch = push_run_branch_for_pr(cursor, title)?;
    let mut command = ChildCommand::new(gh_bin)
        .current_dir(cursor.working_dir)
        .env("GH_PROMPT_DISABLED", "1")
        .args([
            "pr", "create", "--head", &branch, "--title", title, "--body", body,
        ])
        .timeout(GH_PR_CREATE_TIMEOUT)
        .new_session();
    for var in GH_DEBUG_ENV_VARS {
        command = command.env_remove(var);
    }
    let base = cursor.request.default_branch.trim();
    if !base.is_empty() {
        command = command.args(["--base", base]);
    }
    if step.draft.unwrap_or(cursor.request.open_prs_as_draft) {
        command = command.arg("--draft");
    }
    if let Some(GitHubAuth::PersonalToken(tok)) = auth {
        command = command.env("GH_TOKEN", tok);
    }
    let output = command
        .run_cancellable(&|| cursor.control.is_stopped())
        .map_err(|err| format!("failed to run gh pr create: {err}"))?;
    if output.success() {
        Ok(output.stdout_text().trim().to_owned())
    } else {
        Err(output.stderr_text().trim().to_owned())
    }
}

/// Gets the run's branch onto `origin` so `gh pr create` has a head to open the pull request
/// from, and returns the branch name. In the run's own worktree, outstanding changes (the diff
/// the review gate approved) are committed first; the user's own checkout is never committed to.
/// Stopping the run ends whichever `git` call is running.
fn push_run_branch_for_pr(cursor: &ExecutionCursor<'_>, title: &str) -> Result<String, String> {
    let dir = cursor.working_dir;
    let stopped = || cursor.control.is_stopped();
    let git = |args: &[&str]| git_output(git_command(dir, args).run_cancellable(&stopped), args);
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    let base = cursor.request.default_branch.trim();
    if branch == "HEAD" || branch == base {
        return Err(format!(
            "Can't open a pull request from '{branch}'. Turn on isolated worktrees in Project \
             Settings, or check out a feature branch first."
        ));
    }
    if cursor.is_isolated_worktree && !git(&["status", "--porcelain"])?.is_empty() {
        git(&["add", "-A"])?;
        git(&["commit", "--quiet", "-m", title])?;
    }
    let push_args = ["push", "--quiet", "-u", "origin", &branch];
    let mut push = git_command(dir, &push_args).timeout(GIT_PUSH_TIMEOUT);
    if let Some(sock) = cursor
        .request
        .ssh_auth_sock
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push = push.env("SSH_AUTH_SOCK", sock);
    }
    git_output(push.run_cancellable(&stopped), &push_args)?;
    Ok(branch)
}

/// `git` with `args` in `dir`, in a session of its own so it can't prompt on a terminal.
fn git_command(dir: &Path, args: &[&str]) -> ChildCommand {
    ChildCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .new_session()
}

/// Runs `git` in `dir` without a terminal, returning trimmed stdout, or the end of stderr.
fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_output(git_command(dir, args).run(), args)
}

/// What a `git` call with `args` ended with: its trimmed stdout, or the end of its stderr.
fn git_output(result: Result<ChildOutput, ChildError>, args: &[&str]) -> Result<String, String> {
    let out = result.map_err(|err| format!("couldn't run git {}: {err}", args[0]))?;
    if out.success() {
        return Ok(out.stdout_text().trim().to_owned());
    }
    let stderr = out.stderr_text();
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" ");
    Err(if tail.is_empty() {
        format!("git {} failed", args.join(" "))
    } else {
        format!("git {}: {tail}", args[0])
    })
}

/// Waits the loop's `wait_between` before its attempt `attempt` (from 2), saying so in the run
/// view while it does (BRUK-144). Stop ends the wait at once, and the run with it.
fn wait_before_attempt(
    cursor: &ExecutionCursor<'_>,
    lp: &LoopNodeDef,
    attempt: u32,
    max_attempts: u32,
) -> Result<(), RunnerError> {
    let wait_secs = lp.wait_between.seconds();
    if wait_secs == 0 {
        return Ok(());
    }
    log::info!(
        "workflow.loop.wait run_id={} loop={} attempt={attempt} wait_secs={wait_secs}",
        cursor.request.run_id,
        lp.id,
    );
    let _ = cursor.tx.send(RunnerEvent::LoopWaiting {
        attempt,
        max_attempts,
        wait_secs,
    });
    if cursor
        .control
        .wait_unless_stopped(Duration::from_secs(wait_secs))
    {
        log::info!(
            "workflow.loop.wait_stopped run_id={} loop={} attempt={attempt}",
            cursor.request.run_id,
            lp.id,
        );
        return Err(RunnerError::Stopped);
    }
    let _ = cursor.tx.send(RunnerEvent::LoopWaitOver);
    Ok(())
}

/// Puts the run's worktree back to its last commit before a loop's next attempt, for a loop that
/// discards file changes between attempts. A run without a worktree of its own works in the
/// project's checkout, where the changes may be the user's own, so nothing is discarded there:
/// the previous attempt's last step says so instead.
fn discard_attempt_changes(cursor: &ExecutionCursor<'_>, lp: &LoopNodeDef, attempt: u32) {
    if !cursor.is_isolated_worktree {
        log::warn!(
            "workflow.loop.discard_refused run_id={} loop={} attempt={attempt} reason=not_isolated",
            cursor.request.run_id,
            lp.id,
        );
        if let Some(step_index) = cursor.next_step_index.checked_sub(1) {
            let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                entry: StepTranscriptEntry::Notice {
                    message: format!(
                        "File changes weren't discarded before attempt {attempt} of '{}': this \
                         run works in the project's checkout, whose changes Bruk never discards. \
                         Turn on isolated worktrees in Project Settings for attempts that start \
                         from a clean checkout.",
                        lp.name
                    ),
                },
            });
        }
        return;
    }
    if !cursor.working_dir.join(".git").exists() {
        return;
    }
    if let Err(err) = run_git(cursor.working_dir, &["checkout", "--", "."]) {
        log::warn!(
            "workflow.loop.discard_failed run_id={} loop={} attempt={attempt} err={err}",
            cursor.request.run_id,
            lp.id,
        );
    }
}

fn evaluate_exit_condition(
    cond: &factory_workflows::definitions::LoopExitConditionDef,
    iter_outputs: &BTreeMap<String, String>,
) -> bool {
    let field_key = match cond.field {
        ExitField::ExitCode => "exit_code",
        ExitField::Stdout => "stdout",
        ExitField::Stderr => "stderr",
        ExitField::Status => "status",
    };
    let actual = iter_outputs
        .get(&format!("{}.{field_key}", cond.step))
        .map(String::as_str)
        .unwrap_or("");
    let expected = cond.expected.trim();
    match cond.operator {
        ExitOperator::Equals => actual.trim() == expected,
        ExitOperator::NotEquals => actual.trim() != expected,
        ExitOperator::Contains => actual.contains(expected),
        ExitOperator::LessThan => actual
            .trim()
            .parse::<f64>()
            .ok()
            .zip(expected.parse::<f64>().ok())
            .is_some_and(|(a, b)| a < b),
    }
}

fn prepare_checkout(
    request: &WorkflowRunRequest,
    runtime_root: &Path,
) -> Result<(PathBuf, String, bool), String> {
    let prefix = if request.branch_prefix.trim().is_empty() {
        "agent/"
    } else {
        request.branch_prefix.trim()
    };
    let wanted_branch = match request.issue_number {
        Some(issue_no) => format!("{prefix}issue-{issue_no}-run-{}", request.run_number),
        None => format!("{prefix}{}-run-{}", request.workflow.id, request.run_number),
    };

    if !request.use_isolated_worktrees || !is_git_repo_with_head(&request.project_root) {
        return Ok((
            request.project_root.clone(),
            request.default_branch.clone(),
            false,
        ));
    }

    let branch_name = unused_branch_name(&request.project_root, &wanted_branch);
    let worktree_dir = runtime_root.join(RUN_WORKTREE_DIR);
    let worktree_arg = worktree_dir.to_string_lossy();
    match run_git(
        &request.project_root,
        &["worktree", "add", "-b", &branch_name, &worktree_arg, "HEAD"],
    ) {
        Ok(_) => {
            log::info!(
                "workflow.worktree.created run_id={} branch={branch_name} path={}",
                request.run_id,
                worktree_dir.display()
            );
            Ok((worktree_dir, branch_name, true))
        }
        Err(err) => {
            log::warn!(
                "workflow.worktree.failed run_id={} branch={branch_name} err={err}",
                request.run_id
            );
            Err(format!(
                "Couldn't create an isolated worktree for this run, so it didn't start: {err}"
            ))
        }
    }
}

/// `wanted`, or `wanted-2`, `wanted-3`, … when a branch by that name already exists (left over
/// from an earlier run, or from a project that was removed and added again).
fn unused_branch_name(repo: &Path, wanted: &str) -> String {
    let taken = |name: &str| {
        Command::new("git")
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ])
            .current_dir(repo)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    if !taken(wanted) {
        return wanted.to_owned();
    }
    (2..1000)
        .map(|n| format!("{wanted}-{n}"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| format!("{wanted}-{}", millis_suffix()))
}

fn millis_suffix() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_default()
}

fn is_git_repo_with_head(dir: &Path) -> bool {
    dir.is_dir()
        && Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(dir)
            .output()
            .is_ok_and(|out| out.status.success())
}

fn current_git_info(cursor: &ExecutionCursor<'_>) -> StepGitInfo {
    StepGitInfo {
        mode_badge: if cursor.is_isolated_worktree {
            "Worktree".to_owned()
        } else {
            "Checkout".to_owned()
        },
        machine: "This Mac".to_owned(),
        branch: cursor.branch_name.to_owned(),
        checkout: cursor
            .working_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_owned(),
        working_dir: cursor.working_dir.display().to_string(),
    }
}

fn emit_live_diffs(cursor: &ExecutionCursor<'_>) {
    let mut diffs = cursor.diff_base.collect(cursor.working_dir);
    cursor.redactor.redact_diffs(&mut diffs);
    if !diffs.is_empty() {
        let _ = cursor.tx.send(RunnerEvent::DiffUpdated { diffs });
    }
}

/// What a run's diff is taken against, captured before its first step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RunDiffBase {
    /// The commit `HEAD` named when the run started: `None` outside a git repository, or
    /// before its first commit.
    commit: Option<String>,
    /// A git tree of the working directory as it was when the run started, untracked files
    /// included, for a run that started with changes there (a run in the project's checkout,
    /// with the user's uncommitted work), so that its diff leaves them out.
    snapshot: Option<String>,
    /// Where the run builds the scratch git index its diffs are taken with.
    scratch_index: PathBuf,
}

impl RunDiffBase {
    /// Where `working_dir` stands now: its `HEAD`, and a snapshot of its changes when it has
    /// any (or has no commit yet).
    fn capture(working_dir: &Path, scratch_index: PathBuf) -> Self {
        let commit = run_diff_git(working_dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .ok()
            .filter(|sha| !sha.is_empty());
        let snapshot = match run_diff_git(
            working_dir,
            &["status", "--porcelain", "--untracked-files=normal"],
        ) {
            // Not a git repository: there is nothing to diff.
            Err(_) => None,
            Ok(changes) if changes.is_empty() && commit.is_some() => None,
            Ok(_) => snapshot_working_tree(working_dir, &scratch_index)
                .inspect_err(|err| {
                    log::warn!(
                        "workflow.diff.snapshot_failed dir={} err={err}",
                        working_dir.display()
                    );
                })
                .ok(),
        };
        Self {
            commit,
            snapshot,
            scratch_index,
        }
    }

    /// What the run has changed in `working_dir` since it started: nothing outside a git
    /// repository.
    fn collect(&self, working_dir: &Path) -> Vec<DiffFileChange> {
        match self.snapshot.as_deref().or(self.commit.as_deref()) {
            Some(base) => collect_git_diffs(working_dir, base, &self.scratch_index),
            None => Vec::new(),
        }
    }
}

/// Everything changed in `working_dir` since `base`, the commit or tree a run started from, as
/// [`DiffFileChange`] cards for the Diff tab: commits made since, staged and unstaged changes,
/// deleted files, and new files git doesn't ignore.
///
/// New files are shown by marking them to be added (`git add --intent-to-add`) in a scratch
/// copy of the repository's index at `scratch_index`, so nothing is written to the repository's
/// own index or object store. Without that copy, the diff leaves new files out.
pub fn collect_git_diffs(
    working_dir: &Path,
    base: &str,
    scratch_index: &Path,
) -> Vec<DiffFileChange> {
    let index = match mark_untracked_files(working_dir, scratch_index) {
        Ok(()) => Some(scratch_index),
        Err(err) => {
            log::warn!(
                "workflow.diff.untracked_failed dir={} err={err}",
                working_dir.display()
            );
            None
        }
    };
    let args = [
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "diff",
        "--no-ext-diff",
        "--no-color",
        "--unified=3",
        base,
        "--",
    ];
    let output = diff_git_command(working_dir, &args, index).run();
    let _ = fs::remove_file(scratch_index);
    match output {
        Ok(out) if out.success() => parse_unified_diff(&out.stdout_text()),
        _ => Vec::new(),
    }
}

/// Builds the scratch index at `scratch_index`: the repository's own, with every file git
/// neither tracks nor ignores marked to be added, so `git diff` shows it as a new file without
/// it being written to the object store.
fn mark_untracked_files(working_dir: &Path, scratch_index: &Path) -> Result<(), String> {
    seed_scratch_index(working_dir, scratch_index)?;
    let list_args = [
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--full-name",
        ":/",
    ];
    let listed = diff_git_command(working_dir, &list_args, None)
        .run()
        .map_err(|err| format!("couldn't run git ls-files: {err}"))?;
    if !listed.success() {
        return git_output(Ok(listed), &list_args).map(drop);
    }
    // Each path from the top of the repository, taken literally rather than as a pattern.
    let mut pathspecs = Vec::new();
    for path in listed.stdout.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        pathspecs.extend_from_slice(b":(top,literal)");
        pathspecs.extend_from_slice(path);
        pathspecs.push(0);
    }
    if pathspecs.is_empty() {
        return Ok(());
    }
    let add_args = [
        "-c",
        "advice.addEmbeddedRepo=false",
        "add",
        "--intent-to-add",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    let added = diff_git_command(working_dir, &add_args, Some(scratch_index))
        .stdin_bytes(pathspecs)
        .run();
    git_output(added, &add_args[2..]).map(drop)
}

/// A git tree of `working_dir` as it is now: what `git stash create` would record, with the
/// files git neither tracks nor ignores added. It is built in the scratch index at
/// `scratch_index`, so the changed files are written to the object store, as a stash writes
/// them, but the repository's own index is left alone.
fn snapshot_working_tree(working_dir: &Path, scratch_index: &Path) -> Result<String, String> {
    let tree = seed_scratch_index(working_dir, scratch_index).and_then(|()| {
        let add_args = ["-c", "advice.addEmbeddedRepo=false", "add", "--all"];
        git_output(
            diff_git_command(working_dir, &add_args, Some(scratch_index)).run(),
            &add_args[2..],
        )?;
        git_output(
            diff_git_command(working_dir, &["write-tree"], Some(scratch_index)).run(),
            &["write-tree"],
        )
    });
    let _ = fs::remove_file(scratch_index);
    tree
}

/// Copies the repository's index to `scratch_index`, so that git given the copy doesn't read
/// unchanged files again. A repository with no index yet leaves the copy empty.
fn seed_scratch_index(working_dir: &Path, scratch_index: &Path) -> Result<(), String> {
    let _ = fs::remove_file(scratch_index);
    let index = working_dir.join(run_diff_git(
        working_dir,
        &["rev-parse", "--git-path", "index"],
    )?);
    if index.is_file() {
        fs::copy(&index, scratch_index)
            .map_err(|err| format!("couldn't copy the git index: {err}"))?;
    }
    Ok(())
}

/// `git` with `args` in `dir`, for taking a run's diff: without a terminal, without the locks
/// git can do without (so an agent's own git commands never find the index locked), and given
/// the scratch index at `index` in place of the repository's own when there is one.
fn diff_git_command(dir: &Path, args: &[&str], index: Option<&Path>) -> ChildCommand {
    let command = git_command(dir, args).env("GIT_OPTIONAL_LOCKS", "0");
    match index {
        Some(index) => command.env(
            "GIT_INDEX_FILE",
            std::path::absolute(index).unwrap_or_else(|_| index.to_path_buf()),
        ),
        None => command,
    }
}

/// Runs [`diff_git_command`] with the repository's own index, returning trimmed stdout, or the
/// end of stderr.
fn run_diff_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_output(diff_git_command(dir, args, None).run(), args)
}

/// Everything a workflow run needs from the secret resolver before step 1 begins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowSecretRequirements {
    /// True if the workflow contains any agent or shell step (so active `AgentAndSteps` secrets apply).
    pub needs_agent_and_steps: bool,
    /// True if any step opens a pull request with the project's GitHub token (`OpenPullRequest`).
    pub needs_github_pat: bool,
}

/// Walks the full workflow AST (recursing into composites, loops, agent `extends` chains, and
/// fallbacks) to collect all secret requirements for a single batched start-of-run preflight.
pub fn collect_workflow_secret_requirements(
    workflow: &WorkflowDef,
    catalog: &BrukCatalog,
    github_auth_mode: IssueSourceAuthMode,
) -> WorkflowSecretRequirements {
    let mut req = WorkflowSecretRequirements::default();
    let mut visited_composites = std::collections::BTreeSet::new();
    walk_workflow_secret_nodes(
        &workflow.nodes,
        catalog,
        github_auth_mode,
        &mut visited_composites,
        &mut req,
    );
    req
}

fn walk_workflow_secret_nodes(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    github_auth_mode: IssueSourceAuthMode,
    visited_composites: &mut std::collections::BTreeSet<String>,
    req: &mut WorkflowSecretRequirements,
) {
    for node in nodes {
        match node {
            // A module step gets the same environment as a shell step.
            WorkflowNodeDef::AgentTask(_)
            | WorkflowNodeDef::ShellCommand(_)
            | WorkflowNodeDef::ModuleStep(_) => {
                req.needs_agent_and_steps = true;
            }
            // Issue steps go through the project's issue source, whose module reads any token
            // it needs itself; only pull requests use the project's GitHub sign-in.
            WorkflowNodeDef::CommentOnIssue(_) | WorkflowNodeDef::SetIssueStatus(_) => {}
            WorkflowNodeDef::OpenPullRequest(_) => {
                if github_auth_mode == IssueSourceAuthMode::PersonalToken {
                    req.needs_github_pat = true;
                }
            }
            WorkflowNodeDef::Composite(step) => {
                if let Some(comp) = catalog.resolve_composite(&step.uses) {
                    let key = comp.canonical_id();
                    if visited_composites.insert(key.clone()) {
                        walk_workflow_secret_nodes(
                            &comp.nodes,
                            catalog,
                            github_auth_mode,
                            visited_composites,
                            req,
                        );
                        visited_composites.remove(&key);
                    }
                }
            }
            WorkflowNodeDef::Loop(lp) => {
                walk_workflow_secret_nodes(
                    &lp.steps,
                    catalog,
                    github_auth_mode,
                    visited_composites,
                    req,
                );
                if let Some(fallback) = lp.fallback.as_deref() {
                    walk_workflow_secret_nodes(
                        std::slice::from_ref(fallback),
                        catalog,
                        github_auth_mode,
                        visited_composites,
                        req,
                    );
                }
            }
            WorkflowNodeDef::ApprovalGate(_) | WorkflowNodeDef::Condition(_) => {}
        }
    }
}

pub use factory_types::parse_unified_diff;

fn collect_planned_steps(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
) -> Vec<PlannedStepSummary> {
    let mut out = Vec::new();
    collect_planned_steps_into(nodes, catalog, &mut Vec::new(), &mut out);
    out
}

/// Appends the steps `nodes` will run to `out`, expanding composites; `composite_stack` holds the
/// composites being expanded, so one that uses itself is listed as a step instead of recursing.
fn collect_planned_steps_into(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
    out: &mut Vec<PlannedStepSummary>,
) {
    for node in nodes {
        let (step_id, title, actor_badge) = match node {
            WorkflowNodeDef::Composite(comp_step) => {
                if let Some(comp) = catalog.resolve_composite(&comp_step.uses)
                    && !composite_stack.contains(&comp.canonical_id())
                {
                    composite_stack.push(comp.canonical_id());
                    collect_planned_steps_into(&comp.nodes, catalog, composite_stack, out);
                    composite_stack.pop();
                    continue;
                }
                (
                    &comp_step.id,
                    &comp_step.name,
                    format!("Composite · {}", comp_step.uses),
                )
            }
            WorkflowNodeDef::Loop(lp) => {
                collect_planned_steps_into(&lp.steps, catalog, composite_stack, out);
                continue;
            }
            WorkflowNodeDef::AgentTask(s) => (
                &s.id,
                &s.name,
                s.agent.clone().unwrap_or_else(|| "Agent".to_owned()),
            ),
            WorkflowNodeDef::ShellCommand(s) => (&s.id, &s.name, "Shell".to_owned()),
            WorkflowNodeDef::ApprovalGate(s) => (&s.id, &s.name, "You".to_owned()),
            WorkflowNodeDef::CommentOnIssue(s) => (&s.id, &s.name, "Issue source".to_owned()),
            WorkflowNodeDef::SetIssueStatus(s) => (&s.id, &s.name, "Issue source".to_owned()),
            WorkflowNodeDef::OpenPullRequest(s) => (&s.id, &s.name, "GitHub PR".to_owned()),
            WorkflowNodeDef::Condition(s) => (&s.id, &s.name, "Condition".to_owned()),
            WorkflowNodeDef::ModuleStep(s) => (&s.id, &s.name, module_step_actor(&s.uses)),
        };
        out.push(PlannedStepSummary {
            step_id: step_id.clone(),
            title: title.clone(),
            actor_badge,
            step_kind: node
                .step_kind()
                .map(|kind| kind.to_string())
                .unwrap_or_default(),
        });
    }
}

/// The chain of composites that leads back to one already being expanded, if `nodes` (or the
/// composites they use) contain one. Such a workflow would expand forever, so it isn't run.
fn find_composite_cycle(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
) -> Option<String> {
    nodes.iter().find_map(|node| match node {
        WorkflowNodeDef::Composite(step) => {
            let comp = catalog.resolve_composite(&step.uses)?;
            let id = comp.canonical_id();
            if composite_stack.contains(&id) {
                let mut chain = composite_stack.clone();
                chain.push(id);
                return Some(chain.join(" → "));
            }
            composite_stack.push(id);
            let cycle = find_composite_cycle(&comp.nodes, catalog, composite_stack);
            composite_stack.pop();
            cycle
        }
        WorkflowNodeDef::Loop(lp) => find_composite_cycle(&lp.steps, catalog, composite_stack)
            .or_else(|| {
                lp.fallback.as_deref().and_then(|fallback| {
                    find_composite_cycle(std::slice::from_ref(fallback), catalog, composite_stack)
                })
            }),
        _ => None,
    })
}

/// The step callout shown while the step's agent waits for a permission answer.
const PERMISSION_CALLOUT: &str = "Waiting for your answer";

/// The callout of the step a run is at while its loop waits before the next attempt (BRUK-144).
const LOOP_WAIT_CALLOUT: &str = "Waiting between attempts";

/// What a run says while its loop waits `wait_secs` before its attempt `attempt`: `Waiting 30 s
/// before attempt 2`.
fn loop_wait_label(wait_secs: u64, attempt: u32) -> String {
    let wait = if wait_secs >= 60 && wait_secs.is_multiple_of(60) {
        format!("{} min", wait_secs / 60)
    } else {
        format!("{wait_secs} s")
    };
    format!("Waiting {wait} before attempt {attempt}")
}

/// Ends what the run view says about a loop's wait, once it's over or the run has ended.
fn end_loop_wait(view: &mut WorkflowRunViewData) {
    view.loop_wait = None;
    for step in &mut view.steps {
        if step
            .next_callout
            .as_ref()
            .is_some_and(|(title, _)| title == LOOP_WAIT_CALLOUT)
        {
            step.next_callout = None;
        }
    }
}

/// Applies a [`RunnerEvent`] directly onto a [`WorkflowRunViewData`] model for live UI rendering.
pub fn apply_runner_event_to_view_data(view: &mut WorkflowRunViewData, event: &RunnerEvent) {
    match event {
        RunnerEvent::RunStarted {
            run_number,
            branch_name,
            worktree_path,
            is_isolated_worktree,
            steps,
            ..
        } => {
            view.run_number = *run_number;
            view.execution_state = RunExecutionState::Running;
            view.branch_name = branch_name.clone();
            view.worktree_name = worktree_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("worktree")
                .to_owned();
            view.subtitle = format!("Running on {branch_name}");
            view.usage = RunUsage::default();
            view.steps = steps
                .iter()
                .enumerate()
                .map(|(idx, s)| RunStepDetail {
                    number: idx + 1,
                    step_id: s.step_id.clone(),
                    step_kind: s.step_kind.clone(),
                    title: s.title.clone(),
                    status: RunStepStatus::Queued,
                    duration: None,
                    loop_badge: None,
                    actor_badge: s.actor_badge.clone(),
                    agent: StepAgentInfo {
                        agent_name: s.actor_badge.clone(),
                        agent_scope: None,
                        provider: "—".to_owned(),
                        model: "—".to_owned(),
                        sandbox: "—".to_owned(),
                        config: "—".to_owned(),
                        approvals: "—".to_owned(),
                    },
                    git: StepGitInfo {
                        mode_badge: if *is_isolated_worktree {
                            "Worktree".to_owned()
                        } else {
                            "Checkout".to_owned()
                        },
                        machine: "This Mac".to_owned(),
                        branch: branch_name.clone(),
                        checkout: view.worktree_name.clone(),
                        working_dir: worktree_path.display().to_string(),
                    },
                    progress: StepProgressInfo {
                        loop_label: None,
                        exit_when: None,
                        elapsed: "0:00".to_owned(),
                        tokens: "0 tok".to_owned(),
                        ..StepProgressInfo::default()
                    },
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    transcript: Vec::new(),
                    next_callout: None,
                })
                .collect();
        }
        RunnerEvent::StepStarted {
            step_index,
            step_id,
            title,
            actor_badge,
            attempt,
            max_attempts,
            agent_info,
            git_info,
        } => {
            while view.steps.len() <= *step_index {
                let num = view.steps.len() + 1;
                view.steps.push(RunStepDetail {
                    number: num,
                    step_id: String::new(),
                    step_kind: String::new(),
                    title: title.clone(),
                    status: RunStepStatus::Queued,
                    duration: None,
                    loop_badge: None,
                    actor_badge: actor_badge.clone(),
                    agent: (**agent_info).clone(),
                    git: (**git_info).clone(),
                    progress: StepProgressInfo {
                        loop_label: None,
                        exit_when: None,
                        elapsed: "0:00".to_owned(),
                        tokens: "0 tok".to_owned(),
                        ..StepProgressInfo::default()
                    },
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    transcript: Vec::new(),
                    next_callout: None,
                });
            }
            let step = &mut view.steps[*step_index];
            if step.step_id.is_empty() {
                step.step_id = step_id.clone();
            }
            step.title = title.clone();
            step.actor_badge = actor_badge.clone();
            step.status = RunStepStatus::Running;
            step.agent = (**agent_info).clone();
            step.git = (**git_info).clone();
            if let (Some(a), Some(max)) = (attempt, max_attempts) {
                step.loop_badge = Some(format!("attempt {a}/{max}"));
                step.progress.loop_label = Some(format!("Attempt {a} of {max}"));
                view.attempt_summary = Some(format!("Attempt {a} of {max}"));
            }
            view.active_step_index = *step_index;
            view.active_provider_name = agent_info.provider.clone();
            view.execution_state = RunExecutionState::Running;
        }
        RunnerEvent::TranscriptAppended { step_index, entry } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.transcript.push(entry.clone());
            }
        }
        RunnerEvent::SubagentRunning {
            step_index,
            child_id,
        } => {
            if let Some(run) = view
                .steps
                .get_mut(*step_index)
                .and_then(|step| step.subagent_mut(child_id))
                && run.status == SubagentStatus::Queued
            {
                run.status = SubagentStatus::Running;
            }
        }
        RunnerEvent::SubagentTranscriptAppended {
            step_index,
            child_id,
            entry,
        } => {
            if let Some(run) = view
                .steps
                .get_mut(*step_index)
                .and_then(|step| step.subagent_mut(child_id))
            {
                run.entries.push(entry.clone());
            }
        }
        RunnerEvent::SubagentFinished {
            step_index,
            child_id,
            outcome,
            report,
            duration_ms,
            tokens_used,
            cost_micros,
            cost_is_estimate,
            tokens_unreported,
            ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                if let Some(run) = step.subagent_mut(child_id) {
                    run.finish(&SubagentEnd {
                        status: outcome.status(),
                        report: report.clone(),
                        duration_ms: *duration_ms,
                        tokens: *tokens_used,
                        cost_micros: *cost_micros,
                        cost_is_estimate: *cost_is_estimate,
                        tokens_unreported: *tokens_unreported,
                    });
                }
                // The step's totals count its subagents as they end; its own turn adds to them
                // once it's over.
                let progress = &mut step.progress;
                progress.tokens_used = progress.tokens_used.saturating_add(*tokens_used);
                progress.cost_micros = progress.cost_micros.saturating_add(*cost_micros);
                progress.cost_is_estimate |= *cost_is_estimate && *cost_micros > 0;
                if progress.tokens_used > 0 {
                    progress.tokens = format!("{} tok", progress.tokens_used);
                }
            }
        }
        RunnerEvent::StepFinished {
            step_index,
            status,
            duration_ms,
            output_preview,
            tokens_used,
            cost_micros,
            cost_is_estimate,
            cost_unreported,
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = *status;
                step.duration = Some(format_duration_ms(*duration_ms));
                step.progress.elapsed = format_duration_ms(*duration_ms);
                if *tokens_used > 0 {
                    step.progress.tokens = format!("{tokens_used} tok");
                }
                // Everything the step used, its subagents' included.
                step.progress.tokens_used = *tokens_used;
                step.progress.cost_micros = *cost_micros;
                step.progress.cost_is_estimate = *cost_is_estimate && *cost_micros > 0;
                // A subagent still marked as running or queued didn't get to say how it ended.
                step.settle_subagents();
                if !output_preview.is_empty() && step.outputs.is_empty() {
                    step.outputs.push(StepOutputChip {
                        name: "output".to_owned(),
                        pending: false,
                    });
                }
            }
            let usage = &mut view.usage;
            usage.tokens = usage.tokens.saturating_add(*tokens_used);
            usage.spent_micros = usage.spent_micros.saturating_add(*cost_micros);
            usage.cost_is_estimate |= *cost_is_estimate;
            if *cost_is_estimate {
                usage.estimated_micros = usage.estimated_micros.saturating_add(*cost_micros);
            }
            usage.cost_unreported |= *cost_unreported;
        }
        // The transcript entry sent alongside it carries the problem into the view.
        RunnerEvent::McpProblem { .. }
        | RunnerEvent::SecretProblem { .. }
        | RunnerEvent::McpServerFailed { .. }
        | RunnerEvent::McpServersReady { .. } => {}
        RunnerEvent::McpServersBlocked { step_index, .. }
        | RunnerEvent::SessionOpenTimedOut { step_index, .. } => {
            view.execution_state = RunExecutionState::Paused;
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::Paused;
            }
        }
        RunnerEvent::StepResumed { step_index } => {
            view.execution_state = RunExecutionState::Running;
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::Running;
            }
        }
        RunnerEvent::LoopWaiting {
            attempt,
            max_attempts,
            wait_secs,
        } => {
            let waiting = loop_wait_label(*wait_secs, *attempt);
            // The step the run is at: the previous attempt's last, which the inspector shows.
            if let Some(step) = view.steps.get_mut(view.active_step_index) {
                step.next_callout = Some((
                    LOOP_WAIT_CALLOUT.to_owned(),
                    format!(
                        "{waiting} of {max_attempts}. Stop Run ends the wait and stops the run."
                    ),
                ));
            }
            view.loop_wait = Some(waiting);
        }
        RunnerEvent::LoopWaitOver => end_loop_wait(view),
        RunnerEvent::PermissionRequested {
            step_index, prompt, ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.next_callout = Some((
                    PERMISSION_CALLOUT.to_owned(),
                    format!("{} Answer it in the Inbox.", prompt.question()),
                ));
            }
        }
        RunnerEvent::PermissionSettled { step_index, .. } => {
            if let Some(step) = view.steps.get_mut(*step_index)
                && step
                    .next_callout
                    .as_ref()
                    .is_some_and(|(title, _)| title == PERMISSION_CALLOUT)
            {
                step.next_callout = None;
            }
        }
        RunnerEvent::DiffUpdated { diffs } => {
            view.diffs = diffs.clone();
        }
        RunnerEvent::ApprovalRequested {
            step_index, prompt, ..
        } => {
            view.execution_state = RunExecutionState::NeedsApproval;
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::NeedsApproval;
                step.next_callout = Some(("Review required".to_owned(), prompt.clone()));
            }
        }
        RunnerEvent::RunHeld { report } => {
            if let Some(step) = view.steps.get_mut(report.before.index) {
                view.active_step_index = report.before.index;
                // A step the run is held before that had started never reached its agent (its
                // module was turned off as its session was about to open): it is queued again,
                // and going on starts it.
                if step.status == RunStepStatus::Running {
                    step.status = RunStepStatus::Queued;
                    step.duration = None;
                }
            }
            view.attempt_summary = None;
        }
        RunnerEvent::RunResumed {
            step_index,
            branch_name,
        } => {
            view.execution_state = RunExecutionState::Running;
            if *step_index < view.steps.len() {
                view.active_step_index = *step_index;
            }
            view.subtitle = if branch_name.is_empty() {
                "Resumed".to_owned()
            } else {
                format!("Resumed on {branch_name}")
            };
        }
        RunnerEvent::RunFinished {
            status,
            total_duration_ms,
            total_tokens,
            total_cost_micros,
            cost_is_estimate,
            estimated_cost_micros,
            cost_unreported,
            summary,
            ..
        } => {
            end_loop_wait(view);
            view.execution_state = *status;
            view.total_elapsed = format_duration_ms(*total_duration_ms);
            view.usage = RunUsage {
                tokens: *total_tokens,
                spent_micros: *total_cost_micros,
                cost_is_estimate: *cost_is_estimate,
                estimated_micros: *estimated_cost_micros,
                cost_unreported: *cost_unreported,
            };
            view.subtitle = summary.clone();
        }
    }
}

fn record_step_outputs(
    ctx: &mut TemplateContext,
    step_id: &str,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    output: &str,
) {
    ctx.step_outputs
        .insert(format!("{step_id}.exit_code"), exit_code.to_string());
    ctx.step_outputs
        .insert(format!("{step_id}.stdout"), stdout.to_owned());
    ctx.step_outputs
        .insert(format!("{step_id}.stderr"), stderr.to_owned());
    ctx.step_outputs
        .insert(format!("{step_id}.output"), output.to_owned());
}

/// A finished child's output as lines, with bytes that aren't UTF-8 replaced rather than ending
/// the output there.
fn output_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}

fn truncate_for_prompt(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn format_duration_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let mins = secs / 60;
    let rem = secs % 60;
    format!("{mins}:{rem:02}")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    use super::*;
    use factory_module_api::steps::StepKind;
    use factory_secrets::{
        EnvScope, Exposure, MemoryStore, SecretKind, SecretRecord, SecretSource, SecretState,
        SecretStore, SecretsMetadataSnapshot,
    };
    use factory_types::LoopWaitBetween;
    use factory_workflows::definitions::ApprovalGateStepDef;

    /// A subagent's run goes where its start call was, takes its entries as they come, says when a
    /// queued one starts and how each ended, and counts toward the step's totals as it ends, until
    /// the step's own total (its subagents' included) replaces them (BRUK-113).
    #[test]
    fn subagent_events_build_their_runs_and_count_toward_the_step_as_they_end() {
        use factory_types::SubagentRun;
        let mut view = WorkflowRunViewData::empty("api", "Delegate");
        let apply = |view: &mut WorkflowRunViewData, event: RunnerEvent| {
            apply_runner_event_to_view_data(view, &event);
        };
        apply(
            &mut view,
            RunnerEvent::StepStarted {
                step_index: 0,
                step_id: "lead".to_owned(),
                title: "Lead the work".to_owned(),
                actor_badge: "Claude".to_owned(),
                attempt: None,
                max_attempts: None,
                agent_info: Box::default(),
                git_info: Box::default(),
            },
        );
        for (id, queued) in [("helper-1", false), ("helper-2", true)] {
            apply(
                &mut view,
                RunnerEvent::TranscriptAppended {
                    step_index: 0,
                    entry: StepTranscriptEntry::Subagent {
                        run: SubagentRun::started(id, "helper", "Helper", "A part.", queued),
                    },
                },
            );
        }
        apply(
            &mut view,
            RunnerEvent::SubagentTranscriptAppended {
                step_index: 0,
                child_id: "helper-1".to_owned(),
                entry: StepTranscriptEntry::Notice {
                    message: "Bruk refused something.".to_owned(),
                },
            },
        );
        let finished = |id: &str, tokens: u64| RunnerEvent::SubagentFinished {
            step_index: 0,
            subagent_id: "helper".to_owned(),
            subagent_name: "Helper".to_owned(),
            child_id: id.to_owned(),
            outcome: ChildOutcome::Finished,
            report: format!("{id} done."),
            duration_ms: Some(1_500),
            tokens_used: tokens,
            cost_micros: 10_000,
            cost_is_estimate: true,
            tokens_unreported: false,
        };
        apply(&mut view, finished("helper-1", 110));
        apply(
            &mut view,
            RunnerEvent::SubagentRunning {
                step_index: 0,
                child_id: "helper-2".to_owned(),
            },
        );
        let step = &view.steps[0];
        let helper = step.subagents().next().unwrap();
        assert_eq!(helper.status, SubagentStatus::Finished);
        assert_eq!(helper.report, "helper-1 done.");
        assert_eq!(helper.entries.len(), 1);
        assert_eq!(
            helper.status_line(),
            "finished \u{b7} 0:01 \u{b7} 110 tok \u{b7} ~$0.01"
        );
        assert_eq!(
            step.subagents().nth(1).unwrap().status,
            SubagentStatus::Running
        );
        // The step counts what its subagents used as they end.
        assert_eq!(step.progress.tokens_used, 110);
        assert_eq!(step.progress.tokens, "110 tok");
        assert_eq!(step.progress.cost_micros, 10_000);
        assert!(step.progress.cost_is_estimate);

        // Once the step is over, its total stands, and a subagent that never said how it ended is
        // stopped.
        apply(
            &mut view,
            RunnerEvent::StepFinished {
                step_index: 0,
                status: RunStepStatus::Stopped,
                duration_ms: 3_000,
                output_preview: String::new(),
                tokens_used: 1_160,
                cost_micros: 40_000,
                cost_is_estimate: false,
                cost_unreported: false,
            },
        );
        let step = &view.steps[0];
        assert_eq!(step.progress.tokens_used, 1_160);
        assert_eq!(step.progress.tokens, "1160 tok");
        assert_eq!(step.progress.cost_micros, 40_000);
        assert_eq!(
            step.subagents().nth(1).unwrap().status,
            SubagentStatus::Stopped
        );
    }

    /// A subagent Bruk gave up on before its agent reported its tokens counts none, and its line
    /// says so rather than nothing (BRUK-160).
    #[test]
    fn a_subagent_given_up_on_before_it_reported_its_tokens_says_so() {
        use factory_types::SubagentRun;
        let mut view = WorkflowRunViewData::empty("api", "Delegate");
        for event in [
            RunnerEvent::StepStarted {
                step_index: 0,
                step_id: "lead".to_owned(),
                title: "Lead the work".to_owned(),
                actor_badge: "Codex".to_owned(),
                attempt: None,
                max_attempts: None,
                agent_info: Box::default(),
                git_info: Box::default(),
            },
            RunnerEvent::TranscriptAppended {
                step_index: 0,
                entry: StepTranscriptEntry::Subagent {
                    run: SubagentRun::started("helper-1", "helper", "Helper", "A part.", false),
                },
            },
            RunnerEvent::SubagentFinished {
                step_index: 0,
                subagent_id: "helper".to_owned(),
                subagent_name: "Helper".to_owned(),
                child_id: "helper-1".to_owned(),
                outcome: ChildOutcome::Stopped,
                report: "Helper was stopped before it finished.".to_owned(),
                duration_ms: Some(61_000),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                tokens_unreported: true,
            },
        ] {
            apply_runner_event_to_view_data(&mut view, &event);
        }
        let step = &view.steps[0];
        let helper = step.subagents().next().unwrap();
        assert_eq!(helper.status, SubagentStatus::Stopped);
        assert_eq!(
            helper.status_line(),
            "stopped before it reported its tokens \u{b7} 1:01"
        );
        assert_eq!(
            helper.usage_label(),
            "1:01 \u{b7} stopped before it reported its tokens"
        );
        assert_eq!(step.progress.tokens_used, 0);
    }

    #[test]
    fn gate_decision_made_before_wait_starts_is_not_lost() {
        let control = RunControlHandle::new();
        control.open_gate("gate-1");
        assert!(control.resolve_gate(
            "gate-1",
            GateDecision::Approve {
                note: Some("early".to_owned()),
            }
        ));
        assert!(matches!(
            control.wait_for_gate(),
            GateDecision::Approve { note: Some(ref n) } if n == "early"
        ));
    }

    #[test]
    fn a_decision_before_its_gate_opens_is_ignored() {
        let control = RunControlHandle::new();
        assert!(!control.resolve_gate("gate-1", GateDecision::Approve { note: None }));
        control.open_gate("gate-1");
        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_for_gate())
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!waiter.is_finished());
        assert!(control.resolve_gate("gate-1", GateDecision::RequestChanges { note: None }));
        assert!(matches!(
            waiter.join().unwrap(),
            GateDecision::RequestChanges { .. }
        ));
    }

    #[test]
    fn a_decision_for_a_gate_the_run_has_passed_is_ignored() {
        // An Inbox item left from the first gate mustn't decide the gate the run waits at now.
        let control = RunControlHandle::new();
        control.open_gate("gate-run-0");
        assert!(control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));
        assert!(matches!(
            control.wait_for_gate(),
            GateDecision::Approve { .. }
        ));
        assert!(!control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));

        control.open_gate("gate-run-2");
        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_for_gate())
        };
        assert!(!control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!waiter.is_finished());
        assert!(control.resolve_gate("gate-run-2", GateDecision::RequestChanges { note: None }));
        assert!(matches!(
            waiter.join().unwrap(),
            GateDecision::RequestChanges { .. }
        ));
    }

    #[test]
    fn a_run_starting_counts_its_usage_from_nothing() {
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        view.usage.spent_micros = 400_000;
        view.usage.cost_unreported = true;
        let started = RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 1,
            branch_name: "agent/fix".to_owned(),
            worktree_path: PathBuf::from("/tmp/run-1/worktree"),
            is_isolated_worktree: true,
            steps: Vec::new(),
        };
        apply_runner_event_to_view_data(&mut view, &started);
        assert_eq!(view.usage, RunUsage::default());
    }

    #[test]
    fn a_run_starting_gives_each_step_its_id_and_kind() {
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        let planned = |step_id: &str, step_kind: &str| PlannedStepSummary {
            step_id: step_id.to_owned(),
            title: step_id.to_owned(),
            actor_badge: String::new(),
            step_kind: step_kind.to_owned(),
        };
        let started = RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 1,
            branch_name: "agent/fix".to_owned(),
            worktree_path: PathBuf::from("/tmp/run-1/worktree"),
            is_isolated_worktree: true,
            steps: vec![
                planned("plan", "agent_task"),
                planned("test", "shell_command"),
            ],
        };
        apply_runner_event_to_view_data(&mut view, &started);
        let kinds: Vec<(&str, Option<StepKind>)> = view
            .steps
            .iter()
            .map(|step| (step.step_id.as_str(), step.kind()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("plan", Some(StepKind::AgentTask)),
                ("test", Some(StepKind::ShellCommand)),
            ]
        );

        // A planned summary saved before steps had kinds still reads.
        let old: PlannedStepSummary = serde_json::from_value(serde_json::json!({
            "step_id": "plan", "title": "Plan", "actor_badge": "Agent"
        }))
        .unwrap();
        assert_eq!(old.step_kind, "");
    }

    #[test]
    fn collecting_planned_steps_opens_loops_and_names_each_steps_kind() {
        let workflow: WorkflowNodeDef = serde_json::from_value(serde_json::json!({
            "kind": "loop",
            "id": "fix",
            "name": "Fix",
            "steps": [
                { "kind": "agent_task", "id": "implement", "name": "Implement" },
                { "kind": "shell_command", "id": "test", "name": "Test", "command": "cargo test" }
            ]
        }))
        .unwrap();
        let module: WorkflowNodeDef = serde_json::from_value(serde_json::json!({
            "kind": "module_step", "id": "notify", "name": "Notify", "uses": "acme.chat/post"
        }))
        .unwrap();
        let planned = collect_planned_steps(&[workflow, module], &BrukCatalog::builtin_only());
        let kinds: Vec<(&str, &str)> = planned
            .iter()
            .map(|step| (step.step_id.as_str(), step.step_kind.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("implement", "agent_task"),
                ("test", "shell_command"),
                ("notify", "acme.chat/post"),
            ]
        );
    }

    #[test]
    fn a_gate_takes_only_its_first_decision() {
        let control = RunControlHandle::new();
        control.open_gate("gate-1");
        assert!(control.resolve_gate("gate-1", GateDecision::RequestChanges { note: None }));
        assert!(!control.resolve_gate("gate-1", GateDecision::Approve { note: None }));
        assert!(matches!(
            control.wait_for_gate(),
            GateDecision::RequestChanges { .. }
        ));
    }

    fn run_status(events: &[RunnerEvent]) -> Option<RunExecutionState> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { status, .. } => Some(*status),
            _ => None,
        })
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn write_fake_cli(dir: &Path, name: &str, script: &str) {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A run request with no module host, for workflows made of shell and GitHub steps.
    fn tool_only_request(
        project_root: &Path,
        nodes: Vec<WorkflowNodeDef>,
        runtime_root: PathBuf,
    ) -> WorkflowRunRequest {
        WorkflowRunRequest {
            run_id: "run-tools".to_owned(),
            run_number: 1,
            project_id: 1,
            project_name: "repo".to_owned(),
            project_root: project_root.to_path_buf(),
            default_branch: "main".to_owned(),
            workflow: WorkflowDef {
                id: "fix".to_owned(),
                name: "Fix".to_owned(),
                description: String::new(),
                draft: false,
                inputs: BTreeMap::new(),
                nodes,
                max_concurrent_subagents: None,
                origin: factory_workflows::definitions::DefinitionOrigin::BuiltIn,
                has_triggers: false,
            },
            catalog: BrukCatalog::builtin_only(),
            inputs: BTreeMap::new(),
            issue_number: None,
            issue_source: None,
            github_repo: None,
            github_auth: None,
            github_auth_mode: IssueSourceAuthMode::GitHubCli,
            github_pat_secret_id: None,
            secret_resolver: None,
            default_provider: AgentProviderId::from_static("claude"),
            default_sandbox: ProjectSandboxMode::WorkspaceWrite,
            model_override: None,
            use_isolated_worktrees: true,
            branch_prefix: "agent/".to_owned(),
            open_prs_as_draft: false,
            link_pr_closes_issue: false,
            project_env: BTreeMap::new(),
            path_env: None,
            ssh_auth_sock: None,
            runtime_root: Some(runtime_root),
            agent_modules: AgentModules::none(),
            sandbox_network: SandboxNetworkPolicy::default(),
            access: RunAccess::new(),
            resume: None,
            subagents: SubagentSettings::default(),
            step_timeout: None,
        }
    }

    fn run_to_end(req: WorkflowRunRequest) -> Vec<RunnerEvent> {
        run_with(req, |_, _| {})
    }

    /// Runs `req` to the end, showing each event to `on_event` as it arrives.
    fn run_with(
        req: WorkflowRunRequest,
        mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
    ) -> Vec<RunnerEvent> {
        let (control, rx) = spawn_workflow_run(req);
        let mut events = Vec::new();
        loop {
            let event = match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    control.stop();
                    panic!("workflow run did not finish within 60s");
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

    fn run_error(events: &[RunnerEvent]) -> Option<String> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { error, .. } => error.clone(),
            _ => None,
        })
    }

    /// A resolver with one "Agent and steps" secret for project 1, `API_KEY`, and the store
    /// that holds its value.
    pub(crate) fn api_key_resolver(value: &str) -> (Arc<MemoryStore>, Arc<SecretResolver>) {
        let store = Arc::new(MemoryStore::new());
        store
            .set(
                "db1:api-key",
                "API_KEY",
                &SecretString::from(value.to_owned()),
            )
            .unwrap();
        let snapshot = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![SecretRecord {
                id: "api-key".to_owned(),
                name: "API_KEY".to_owned(),
                kind: SecretKind::Env {
                    scope: EnvScope::Project(1),
                    exposure: Exposure::AgentAndSteps,
                },
                source: SecretSource::Keychain,
                state: SecretState::Ready,
                description: String::new(),
                preview: None,
                created_at: 0,
                updated_at: 0,
                last_used_at: None,
            }],
            ..Default::default()
        };
        let resolver = SecretResolver::new(Arc::clone(&store) as Arc<dyn SecretStore>, snapshot);
        (store, Arc::new(resolver))
    }

    pub(crate) fn shell_step(id: &str, command: &str) -> WorkflowNodeDef {
        WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: id.to_owned(),
            name: id.to_owned(),
            command: command.to_owned(),
            env: BTreeMap::new(),
        })
    }

    /// An issue source for the issue steps: it records what it's asked, fails a comment with
    /// `comment_error` and an added label with `label_error`.
    struct FakeIssues {
        calls: Mutex<Vec<String>>,
        comment_error: Option<String>,
        label_error: Option<String>,
    }

    impl factory_module_api::issues::IssueSourceProvider for FakeIssues {
        fn descriptor(&self) -> factory_module_api::issues::IssueSourceDescriptor {
            factory_module_api::issues::IssueSourceDescriptor::new(
                factory_module_api::IssueSourceId::from_static("tracker"),
                "Tracker",
                "Tk",
            )
        }

        fn settings_schema(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
        ) -> Result<factory_module_api::settings::SettingsSchema, factory_module_api::ModuleError>
        {
            Ok(factory_module_api::settings::SettingsSchema::new())
        }

        fn list_issues(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            _filters: &[factory_module_api::issues::IssueFilterClause],
            _cancel: &CancelToken,
        ) -> Result<factory_module_api::issues::IssueList, factory_module_api::ModuleError>
        {
            Ok(factory_module_api::issues::IssueList::new(
                "board",
                Vec::new(),
            ))
        }

        fn comment_on_issue(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            project: &IssueProject,
            issue: u32,
            body: &str,
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("comment {}#{issue}: {body}", project.name));
            match &self.comment_error {
                Some(error) => Err(factory_module_api::ModuleError::other(error.clone())),
                None => Ok(()),
            }
        }

        fn update_labels(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            issue: u32,
            add: &[String],
            remove: &[String],
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("labels #{issue}: +{add:?} -{remove:?}"));
            match &self.label_error {
                Some(error) if !add.is_empty() => {
                    Err(factory_module_api::ModuleError::other(error.clone()))
                }
                _ => Ok(()),
            }
        }

        fn set_status(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            issue: u32,
            status: &str,
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("status #{issue}: {status}"));
            Ok(())
        }
    }

    struct FakeIssuesModule(Arc<FakeIssues>);

    impl factory_module_api::Module for FakeIssuesModule {
        fn manifest(&self) -> factory_module_api::ModuleManifest {
            factory_module_api::ModuleManifest::new(
                factory_module_api::ModuleId::from_static("acme.tracker"),
                "Tracker Kit",
                "1",
            )
            .with_issue_source(factory_module_api::IssueSourceId::from_static("tracker"))
        }

        fn issue_sources(&self) -> Vec<Arc<dyn factory_module_api::issues::IssueSourceProvider>> {
            vec![Arc::clone(&self.0) as Arc<dyn factory_module_api::issues::IssueSourceProvider>]
        }
    }

    /// A running module host with `issues` as the issue source `tracker`, and the run's issue
    /// #7 coming from it.
    fn with_issue_source(
        req: &mut WorkflowRunRequest,
        temp: &Path,
        issues: Arc<FakeIssues>,
    ) -> Arc<factory_modules::ModuleHost> {
        let host = Arc::new(factory_modules::ModuleHost::start(
            factory_modules::ModuleHostConfig::new(temp.join("modules")),
            vec![Arc::new(FakeIssuesModule(issues))],
        ));
        assert!(host.failures().is_empty(), "{:?}", host.failures());
        req.agent_modules = AgentModules::new(
            factory_modules::ModuleHostSlot::running(Arc::clone(&host)),
            Vec::<AgentProviderId>::new(),
        );
        req.issue_number = Some(7);
        req.issue_source = Some(RunIssueSource {
            id: "tracker".to_owned(),
            name: "Tracker".to_owned(),
            module_name: "Tracker Kit".to_owned(),
            project: IssueProject::new(1, "repo", temp),
        });
        host
    }

    fn fake_issues(comment_error: Option<&str>, label_error: Option<&str>) -> Arc<FakeIssues> {
        Arc::new(FakeIssues {
            calls: Mutex::new(Vec::new()),
            comment_error: comment_error.map(str::to_owned),
            label_error: label_error.map(str::to_owned),
        })
    }

    #[test]
    fn an_issue_step_keeps_the_secrets_earlier_steps_resolved_redacted() {
        const API_KEY: &str = "sk_live_api_key_0123456789";
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let (_store, resolver) = api_key_resolver(API_KEY);

        let mut req = tool_only_request(
            &repo,
            vec![
                shell_step("check", "test -n \"$API_KEY\""),
                WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                    id: "comment".to_owned(),
                    name: "Comment".to_owned(),
                    body: "Working on it".to_owned(),
                }),
            ],
            temp.path().join("rt"),
        );
        // A source that fails with a secret it was never given.
        let issues = fake_issues(Some(&format!("rejected {API_KEY}")), None);
        let _host = with_issue_source(&mut req, temp.path(), issues);
        req.secret_resolver = Some(resolver);
        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events);
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("rejected [secret:API_KEY]")),
            "{error:?}"
        );
        let shown = format!("{events:?}");
        assert!(!shown.contains(API_KEY), "{shown}");
    }

    #[test]
    fn a_secrets_old_value_stays_redacted_after_it_changes_during_an_approval_wait() {
        const OLD: &str = "sk_live_old_value_0123456789";
        const NEW: &str = "sk_live_new_value_9876543210";
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let (store, resolver) = api_key_resolver(OLD);

        let mut req = tool_only_request(
            &repo,
            vec![
                shell_step("save", "printf '%s' \"$API_KEY\" > key.txt"),
                WorkflowNodeDef::ApprovalGate(ApprovalGateStepDef {
                    id: "review".to_owned(),
                    name: "Review".to_owned(),
                    prompt: "Go on?".to_owned(),
                }),
                shell_step(
                    "show",
                    "echo \"now $API_KEY\"; echo \"was $(cat key.txt)\" >&2; exit 1",
                ),
            ],
            temp.path().join("rt"),
        );
        req.secret_resolver = Some(resolver);
        let events = run_with(req, |control, event| {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
                // The user changes the secret while the run waits for them.
                store
                    .set(
                        "db1:api-key",
                        "API_KEY",
                        &SecretString::from(NEW.to_owned()),
                    )
                    .unwrap();
                assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
            }
        });

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let shown = format!("{events:?}");
        assert!(
            shown.contains("now [secret:API_KEY]") && shown.contains("was [secret:API_KEY]"),
            "{shown}"
        );
        assert!(!shown.contains(OLD) && !shown.contains(NEW), "{shown}");
    }

    /// A repository with one commit on `main` (see [`init_repo_with_commit`]), pushed to a bare
    /// `origin` beside it. Returns the origin's path and the repository's.
    fn repo_with_origin(root: &Path) -> (PathBuf, PathBuf) {
        let origin = root.join("origin.git");
        let repo = root.join("repo");
        git_ok(
            root,
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                &origin.to_string_lossy(),
            ],
        );
        init_repo_with_commit(&repo);
        git_ok(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git_ok(&repo, &["push", "--quiet", "-u", "origin", "main"]);
        (origin, repo)
    }

    #[test]
    fn open_pull_request_commits_the_worktree_pushes_the_branch_and_uses_gh_from_the_app_path() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());

        let bin = temp.path().join("bin");
        let gh_log = temp.path().join("gh.log");
        write_fake_cli(
            &bin,
            "gh",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\necho https://github.com/acme/repo/pull/9\n",
                gh_log.display()
            ),
        );

        let mut req = tool_only_request(
            &repo,
            vec![
                WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                    id: "fix".to_owned(),
                    name: "Fix".to_owned(),
                    command: "echo fixed > status.txt".to_owned(),
                    env: BTreeMap::new(),
                }),
                WorkflowNodeDef::OpenPullRequest(OpenPullRequestStepDef {
                    id: "pr".to_owned(),
                    name: "Open PR".to_owned(),
                    title: "Fix status".to_owned(),
                    body: "Body".to_owned(),
                    draft: None,
                }),
            ],
            temp.path().join("rt"),
        );
        req.path_env = Some(bin.into_os_string());
        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{events:#?}"
        );
        let gh_args = fs::read_to_string(&gh_log).unwrap();
        let args: Vec<&str> = gh_args.lines().collect();
        assert_eq!(&args[..2], ["pr", "create"]);
        assert!(args.windows(2).any(|w| w == ["--head", "agent/fix-run-1"]));
        assert!(args.windows(2).any(|w| w == ["--base", "main"]));
        assert_eq!(
            git_ok(&origin, &["show", "agent/fix-run-1:status.txt"]),
            "fixed"
        );
        assert_eq!(
            git_ok(&origin, &["log", "-1", "--format=%s", "agent/fix-run-1"]),
            "Fix status"
        );
        assert_eq!(
            fs::read_to_string(repo.join("status.txt")).unwrap(),
            "broken\n",
            "the user's checkout must not be committed to"
        );
    }

    #[test]
    fn a_pull_request_step_with_no_token_picked_says_where_to_pick_one() {
        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        let mut req = tool_only_request(&repo, vec![pr_step()], temp.path().join("rt"));
        let (_store, resolver) = api_key_resolver("value");
        req.github_auth_mode = IssueSourceAuthMode::PersonalToken;
        req.secret_resolver = Some(resolver);
        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Failed),
            "{events:#?}"
        );
        let error = run_error(&events).unwrap_or_default();
        assert!(
            error.contains(
                "GitHub Personal Access Token is not selected in Project Settings › General › Pull requests"
            ),
            "{error}"
        );
    }

    #[test]
    fn issue_steps_go_through_the_projects_issue_source_and_failed_label_updates_fail_the_step() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            vec![
                WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                    id: "comment".to_owned(),
                    name: "Comment".to_owned(),
                    body: "Working on it".to_owned(),
                }),
                WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                    id: "done".to_owned(),
                    name: "Done".to_owned(),
                    add_labels: Vec::new(),
                    remove_labels: vec!["agent-ready".to_owned()],
                    status: Some("closed".to_owned()),
                }),
                WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                    id: "label".to_owned(),
                    name: "Label".to_owned(),
                    add_labels: vec!["triage".to_owned()],
                    remove_labels: Vec::new(),
                    status: None,
                }),
            ],
            temp.path().join("rt"),
        );
        let issues = fake_issues(None, Some("'triage' not found"));
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));
        let events = run_to_end(req);

        assert_eq!(
            *issues.calls.lock().unwrap(),
            [
                "comment repo#7: Working on it",
                "labels #7: +[] -[\"agent-ready\"]",
                "status #7: closed",
                "labels #7: +[\"triage\"] -[]",
            ]
        );
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let previews: Vec<(RunStepStatus, String)> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepFinished {
                    status,
                    output_preview,
                    ..
                } => Some((*status, output_preview.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(previews[0].1, "Posted comment on #7 in Tracker");
        assert_eq!(
            previews[1].1,
            "Updated #7 in Tracker and moved it to 'closed'"
        );
        assert_eq!(previews[2].0, RunStepStatus::Failed);
        assert!(previews[2].1.contains("not found"), "{previews:?}");
    }

    #[test]
    fn an_issue_step_fails_when_its_source_isnt_there() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            vec![WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                id: "comment".to_owned(),
                name: "Comment".to_owned(),
                body: "Working on it".to_owned(),
            })],
            temp.path().join("rt"),
        );
        let host = with_issue_source(&mut req, temp.path(), fake_issues(None, None));
        host.set_module_enabled("acme.tracker", false).unwrap();
        let events = run_to_end(req);
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events).unwrap_or_default();
        assert!(
            error.contains("the Tracker Kit module, which is turned off"),
            "{error}"
        );

        // Without a linked issue there is nothing to comment on, and the step says so.
        let mut req = tool_only_request(
            &repo,
            vec![WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                id: "comment".to_owned(),
                name: "Comment".to_owned(),
                body: "Working on it".to_owned(),
            })],
            temp.path().join("rt2"),
        );
        req.issue_number = None;
        assert_eq!(
            run_status(&run_to_end(req)),
            Some(RunExecutionState::Succeeded)
        );
    }

    fn init_repo_with_commit(repo: &Path) {
        fs::create_dir_all(repo).unwrap();
        git_ok(repo, &["init", "--quiet", "-b", "main"]);
        git_ok(repo, &["config", "user.email", "test@example.com"]);
        git_ok(repo, &["config", "user.name", "Test"]);
        git_ok(repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("status.txt"), "broken\n").unwrap();
        git_ok(repo, &["add", "."]);
        git_ok(repo, &["commit", "--quiet", "-m", "init"]);
    }

    fn touch_marker_step() -> Vec<WorkflowNodeDef> {
        vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "touch".to_owned(),
            name: "Touch".to_owned(),
            command: "echo touched > marker.txt".to_owned(),
            env: BTreeMap::new(),
        })]
    }

    #[test]
    fn isolated_run_fails_instead_of_using_the_checkout_when_its_worktree_cant_be_made() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        // Something already occupies the worktree path, so `git worktree add` fails.
        fs::create_dir_all(runtime_root.join("worktree")).unwrap();
        fs::write(runtime_root.join("worktree/occupied"), "x").unwrap();

        let events = run_to_end(tool_only_request(&repo, touch_marker_step(), runtime_root));

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { error, .. } => error.clone(),
            _ => None,
        });
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("isolated worktree")),
            "{error:?}"
        );
        assert!(
            !repo.join("marker.txt").exists(),
            "no step may run in the user's checkout"
        );
    }

    #[test]
    fn isolated_run_takes_a_free_branch_when_its_run_branch_already_exists() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        git_ok(&repo, &["branch", "agent/fix-run-1"]);
        let runtime_root = temp.path().join("rt");

        let events = run_to_end(tool_only_request(
            &repo,
            touch_marker_step(),
            runtime_root.clone(),
        ));

        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        let branch = events.iter().find_map(|e| match e {
            RunnerEvent::RunStarted { branch_name, .. } => Some(branch_name.clone()),
            _ => None,
        });
        assert_eq!(branch.as_deref(), Some("agent/fix-run-1-2"));
        assert!(runtime_root.join("worktree/marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
    }

    /// A loop of two attempts that discards file changes between them, whose step notes what
    /// `status.txt` holds and then changes it.
    fn discarding_loop() -> Vec<WorkflowNodeDef> {
        vec![WorkflowNodeDef::Loop(LoopNodeDef {
            id: "again".to_owned(),
            name: "Again".to_owned(),
            repeat: LoopRepeatMode::FixedCount,
            max_attempts: 2,
            wait_between: LoopWaitBetween::None,
            pass_previous_outputs: false,
            discard_file_changes: true,
            exit_conditions: Vec::new(),
            on_exhausted: LoopExhaustedAction::FailRun,
            fallback: None,
            steps: vec![shell_step(
                "edit",
                "cat status.txt >> seen.txt; echo changed > status.txt",
            )],
        })]
    }

    fn notices(events: &[RunnerEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::TranscriptAppended {
                    entry: StepTranscriptEntry::Notice { message },
                    ..
                } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_loop_discards_changes_between_attempts_only_in_the_runs_own_worktree() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");

        let events = run_to_end(tool_only_request(
            &repo,
            discarding_loop(),
            runtime_root.clone(),
        ));

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let worktree = runtime_root.join("worktree");
        assert_eq!(
            fs::read_to_string(worktree.join("seen.txt")).unwrap(),
            "broken\nbroken\n",
            "the second attempt starts from the last commit"
        );
        assert!(notices(&events).is_empty(), "{:?}", notices(&events));
    }

    #[test]
    fn a_loop_never_discards_changes_in_the_projects_checkout() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        // The user's own uncommitted change.
        fs::write(repo.join("status.txt"), "mine\n").unwrap();
        let mut req = tool_only_request(&repo, discarding_loop(), temp.path().join("rt"));
        req.use_isolated_worktrees = false;

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            fs::read_to_string(repo.join("seen.txt")).unwrap(),
            "mine\nchanged\n",
            "nothing was discarded between attempts"
        );
        let notices = notices(&events);
        assert!(
            notices.len() == 1
                && notices[0].contains("weren't discarded before attempt 2 of 'Again'"),
            "{notices:?}"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            RunnerEvent::RunStarted {
                is_isolated_worktree: false,
                ..
            }
        )));
    }

    /// A loop polling for something to come up, as a loop checking CI or a deploy does: its check
    /// notes each attempt in `tries.txt` and passes on attempt `passes_on`, of 3 at most.
    fn polling_loop(wait_between: LoopWaitBetween, passes_on: u32) -> Vec<WorkflowNodeDef> {
        vec![WorkflowNodeDef::Loop(LoopNodeDef {
            id: "poll".to_owned(),
            name: "Poll".to_owned(),
            repeat: LoopRepeatMode::UntilCheckPasses,
            max_attempts: 3,
            wait_between,
            pass_previous_outputs: false,
            discard_file_changes: false,
            exit_conditions: Vec::new(),
            on_exhausted: LoopExhaustedAction::FailRun,
            fallback: None,
            steps: vec![shell_step(
                "check",
                &format!("echo x >> tries.txt; [ $(grep -c x tries.txt) -ge {passes_on} ]"),
            )],
        })]
    }

    /// Where the first event `wanted` picks is among `events`.
    fn position_of(events: &[RunnerEvent], wanted: impl Fn(&RunnerEvent) -> bool) -> usize {
        events
            .iter()
            .position(wanted)
            .unwrap_or_else(|| panic!("no such event: {events:#?}"))
    }

    fn loop_waits(events: &[RunnerEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, RunnerEvent::LoopWaiting { .. }))
            .count()
    }

    fn steps_started(events: &[RunnerEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, RunnerEvent::StepStarted { .. }))
            .count()
    }

    /// A loop waits its `wait_between` before each attempt after the first, saying so, and starts
    /// its first attempt at once (BRUK-144).
    #[test]
    fn a_loop_waits_between_attempts_but_not_before_the_first() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let req = tool_only_request(
            &repo,
            polling_loop(LoopWaitBetween::FiveSeconds, 2),
            runtime_root.clone(),
        );

        let mut arrived = Vec::new();
        let events = run_with(req, |_, _| arrived.push(Instant::now()));

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            fs::read_to_string(runtime_root.join("worktree/tries.txt")).unwrap(),
            "x\nx\n"
        );
        assert_eq!(loop_waits(&events), 1, "{events:#?}");
        let run_started = position_of(&events, |e| matches!(e, RunnerEvent::RunStarted { .. }));
        let first = position_of(&events, |e| {
            matches!(e, RunnerEvent::StepStarted { step_index: 0, .. })
        });
        let first_done = position_of(&events, |e| {
            matches!(e, RunnerEvent::StepFinished { step_index: 0, .. })
        });
        let waiting = position_of(&events, |e| matches!(e, RunnerEvent::LoopWaiting { .. }));
        let over = position_of(&events, |e| matches!(e, RunnerEvent::LoopWaitOver));
        let second = position_of(&events, |e| {
            matches!(e, RunnerEvent::StepStarted { step_index: 1, .. })
        });
        assert!(
            first < first_done && first_done < waiting && waiting < over && over < second,
            "{events:#?}"
        );
        assert!(matches!(
            events[waiting],
            RunnerEvent::LoopWaiting {
                attempt: 2,
                max_attempts: 3,
                wait_secs: 5,
            }
        ));
        let wait = Duration::from_secs(5);
        assert!(
            arrived[first].duration_since(arrived[run_started]) < wait,
            "the first attempt waited"
        );
        assert!(
            arrived[second].duration_since(arrived[first_done]) >= wait,
            "the second attempt started {:?} after the first ended",
            arrived[second].duration_since(arrived[first_done])
        );
    }

    #[test]
    fn a_loop_that_waits_none_starts_each_attempt_at_once() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            polling_loop(LoopWaitBetween::None, 3),
            temp.path().join("rt"),
        );

        let started = Instant::now();
        let events = run_to_end(req);

        assert!(started.elapsed() < PROMPTLY, "took {:?}", started.elapsed());
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(steps_started(&events), 3);
        assert!(
            !events.iter().any(|e| matches!(
                e,
                RunnerEvent::LoopWaiting { .. } | RunnerEvent::LoopWaitOver
            )),
            "{events:#?}"
        );
    }

    /// Stop during a loop's wait ends the wait at once and stops the run, with no attempt after it
    /// (BRUK-144).
    #[test]
    fn stop_ends_a_loops_wait_at_once() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let req = tool_only_request(
            &repo,
            polling_loop(LoopWaitBetween::OneMinute, 3),
            runtime_root.clone(),
        );

        let started = Instant::now();
        let events = run_with(req, |control, event| {
            if matches!(event, RunnerEvent::LoopWaiting { .. }) {
                control.stop();
            }
        });

        assert!(started.elapsed() < PROMPTLY, "took {:?}", started.elapsed());
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert_eq!(steps_started(&events), 1, "an attempt started after Stop");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, RunnerEvent::LoopWaitOver))
        );
        assert_eq!(
            fs::read_to_string(runtime_root.join("worktree/tries.txt")).unwrap(),
            "x\n"
        );
        // Its view no longer says it waits.
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        for event in &events {
            apply_runner_event_to_view_data(&mut view, event);
        }
        assert_eq!(view.loop_wait, None);
        assert!(view.steps.iter().all(|step| step.next_callout.is_none()));
    }

    /// A loop of two attempts that never passes, with `fallback` for when it runs out, as the
    /// built-in "Fix until tests pass" has, and a step after it.
    fn loop_with_fallback(fallback: WorkflowNodeDef) -> Vec<WorkflowNodeDef> {
        vec![
            WorkflowNodeDef::Loop(LoopNodeDef {
                id: "fix".to_owned(),
                name: "Fix".to_owned(),
                repeat: LoopRepeatMode::UntilCheckPasses,
                max_attempts: 2,
                wait_between: LoopWaitBetween::None,
                pass_previous_outputs: false,
                discard_file_changes: false,
                exit_conditions: Vec::new(),
                on_exhausted: LoopExhaustedAction::GoToFallbackStep,
                fallback: Some(Box::new(fallback)),
                steps: vec![shell_step("check", "exit 1")],
            }),
            shell_step("after", "echo after > after.txt"),
        ]
    }

    /// The fallback step "Report failure", commenting on the issue.
    fn report_failure_step() -> WorkflowNodeDef {
        WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
            id: "report".to_owned(),
            name: "Report failure".to_owned(),
            body: "Out of attempts".to_owned(),
        })
    }

    /// How the step at `step_index` finished.
    fn step_status(events: &[RunnerEvent], step_index: usize) -> Option<RunStepStatus> {
        events.iter().find_map(|e| match e {
            RunnerEvent::StepFinished {
                step_index: index,
                status,
                ..
            } if *index == step_index => Some(*status),
            _ => None,
        })
    }

    /// The notices in the transcript of the step at `step_index`.
    fn step_notices(events: &[RunnerEvent], step_index: usize) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::TranscriptAppended {
                    step_index: index,
                    entry: StepTranscriptEntry::Notice { message },
                } if *index == step_index => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// A loop out of attempts runs its fallback step and then fails the run with the loop's
    /// reason, never going on to the step after it; the fallback step's transcript says so
    /// (BRUK-146).
    #[test]
    fn a_loops_fallback_step_runs_and_then_the_run_fails_with_the_loops_reason() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            loop_with_fallback(report_failure_step()),
            temp.path().join("rt"),
        );
        let issues = fake_issues(None, None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert_eq!(
            run_error(&events).as_deref(),
            Some("process execution failed: loop 'Fix' exhausted 2 attempts")
        );
        assert_eq!(
            *issues.calls.lock().unwrap(),
            ["comment repo#7: Out of attempts"]
        );
        // Two attempts, then the fallback step, and nothing after it.
        assert_eq!(steps_started(&events), 3, "{events:#?}");
        assert_eq!(step_status(&events, 2), Some(RunStepStatus::Done));
        assert_eq!(
            step_notices(&events, 2),
            [
                "'Fix' ran out of its 2 attempts, so its fallback step 'Report failure' ran. The \
              run stops here, failed."
            ]
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, RunnerEvent::StepStarted { step_id, .. } if step_id == "after")
            ),
            "the step after the loop ran"
        );

        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        for event in &events {
            apply_runner_event_to_view_data(&mut view, event);
        }
        assert_eq!(view.execution_state, RunExecutionState::Failed);
        assert_eq!(view.steps[2].title, "Report failure");
        assert!(matches!(
            view.steps[2].transcript.last(),
            Some(StepTranscriptEntry::Notice { message })
                if message.contains("fallback step 'Report failure' ran")
        ));
    }

    /// A fallback step that fails says so in its transcript and in the run's error, beside the
    /// loop's reason, rather than the run reporting only the loop (BRUK-146).
    #[test]
    fn a_loops_fallback_step_that_fails_is_reported_beside_the_loops_reason() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            loop_with_fallback(report_failure_step()),
            temp.path().join("rt"),
        );
        let issues = fake_issues(Some("the tracker is down"), None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events).unwrap_or_default();
        assert!(
            error.starts_with(
                "process execution failed: loop 'Fix' exhausted 2 attempts; its fallback step \
                 'Report failure' failed: "
            ) && error.contains("the tracker is down"),
            "{error}"
        );
        assert_eq!(steps_started(&events), 3, "{events:#?}");
        assert_eq!(step_status(&events, 2), Some(RunStepStatus::Failed));
        let notices = step_notices(&events, 2);
        assert!(
            notices.len() == 1
                && notices[0].starts_with(
                    "'Fix' ran out of its 2 attempts, so its fallback step 'Report failure' \
                     ran, and it failed: "
                )
                && notices[0].contains("the tracker is down")
                && notices[0].ends_with(". The run stops here, failed."),
            "{notices:?}"
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, RunnerEvent::StepStarted { step_id, .. } if step_id == "after")
            ),
            "the step after the loop ran"
        );
    }

    /// A shell fallback step that fails is reported the same way, with its exit status.
    #[test]
    fn a_loops_failing_shell_fallback_step_is_reported_with_its_exit_status() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let events = run_to_end(tool_only_request(
            &repo,
            loop_with_fallback(shell_step("report", "exit 3")),
            temp.path().join("rt"),
        ));

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert_eq!(
            run_error(&events).as_deref(),
            Some(
                "process execution failed: loop 'Fix' exhausted 2 attempts; its fallback step \
                 'report' failed: shell step 'report' exited with status 3"
            )
        );
        assert_eq!(step_status(&events, 2), Some(RunStepStatus::Failed));
        assert_eq!(
            step_notices(&events, 2),
            [
                "'Fix' ran out of its 2 attempts, so its fallback step 'report' ran, and it failed: \
              shell step 'report' exited with status 3. The run stops here, failed."
            ]
        );
    }

    /// Stop while a loop's fallback step runs stops the run, as it does at any other step.
    #[test]
    fn stop_during_a_loops_fallback_step_stops_the_run() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            loop_with_fallback(shell_step("report", "sleep 30")),
            temp.path().join("rt"),
        );

        let started = Instant::now();
        let events = run_with(req, |control, event| {
            if matches!(event, RunnerEvent::StepStarted { step_id, .. } if step_id == "report") {
                control.stop();
            }
        });

        assert!(started.elapsed() < PROMPTLY, "took {:?}", started.elapsed());
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert_eq!(run_error(&events), None);
        assert!(step_notices(&events, 2).is_empty(), "{events:#?}");
    }

    /// While a loop waits before its next attempt, the run's state and the inspector of the step it
    /// is at say so, until the wait is over or the run is stopped (BRUK-144).
    #[test]
    fn the_run_view_says_a_loop_waits_until_the_wait_is_over_or_the_run_stops() {
        let mut view = WorkflowRunViewData::empty("repo", "Deploy");
        let apply = |view: &mut WorkflowRunViewData, event: RunnerEvent| {
            apply_runner_event_to_view_data(view, &event);
        };
        apply(
            &mut view,
            RunnerEvent::StepStarted {
                step_index: 0,
                step_id: "check".to_owned(),
                title: "Check".to_owned(),
                actor_badge: "Shell".to_owned(),
                attempt: Some(1),
                max_attempts: Some(3),
                agent_info: Box::default(),
                git_info: Box::default(),
            },
        );
        apply(
            &mut view,
            RunnerEvent::StepFinished {
                step_index: 0,
                status: RunStepStatus::Failed,
                duration_ms: 1_000,
                output_preview: String::new(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            },
        );

        apply(
            &mut view,
            RunnerEvent::LoopWaiting {
                attempt: 2,
                max_attempts: 3,
                wait_secs: 30,
            },
        );
        assert_eq!(view.status_pill_label(), "Waiting 30 s before attempt 2");
        assert!(
            view.footer_summary()
                .ends_with(" \u{b7} Waiting 30 s before attempt 2"),
            "{}",
            view.footer_summary()
        );
        assert_eq!(
            view.steps[0].next_callout,
            Some((
                "Waiting between attempts".to_owned(),
                "Waiting 30 s before attempt 2 of 3. Stop Run ends the wait and stops the run."
                    .to_owned()
            ))
        );

        apply(&mut view, RunnerEvent::LoopWaitOver);
        assert_eq!(view.status_pill_label(), "Running \u{b7} step 1 of 1");
        assert!(
            view.footer_summary().ends_with(" \u{b7} Attempt 1 of 3"),
            "{}",
            view.footer_summary()
        );
        assert_eq!(view.steps[0].next_callout, None);

        apply(
            &mut view,
            RunnerEvent::LoopWaiting {
                attempt: 3,
                max_attempts: 3,
                wait_secs: 60,
            },
        );
        assert_eq!(view.status_pill_label(), "Waiting 1 min before attempt 3");
        assert!(view.stop());
        assert_eq!(view.status_pill_label(), "Stopped \u{b7} step 1 of 1");
        apply(
            &mut view,
            RunnerEvent::RunFinished {
                status: RunExecutionState::Stopped,
                total_duration_ms: 2_000,
                total_tokens: 0,
                total_cost_micros: 0,
                cost_is_estimate: false,
                estimated_cost_micros: 0,
                cost_unreported: false,
                summary: "Stopped 'Deploy' by operator".to_owned(),
                error: None,
            },
        );
        assert_eq!(view.loop_wait, None);
        assert_eq!(view.steps[0].next_callout, None);
    }

    /// The paths in `diffs`, sorted.
    fn diff_paths(diffs: &[DiffFileChange]) -> Vec<&str> {
        let mut paths: Vec<&str> = diffs.iter().map(|d| d.path.as_str()).collect();
        paths.sort_unstable();
        paths
    }

    fn diff_of<'d>(diffs: &'d [DiffFileChange], path: &str) -> &'d DiffFileChange {
        diffs
            .iter()
            .find(|d| d.path == path)
            .unwrap_or_else(|| panic!("no diff of {path}: {diffs:#?}"))
    }

    /// The diff the run last showed.
    fn last_diffs(events: &[RunnerEvent]) -> Vec<DiffFileChange> {
        events
            .iter()
            .rev()
            .find_map(|e| match e {
                RunnerEvent::DiffUpdated { diffs } => Some(diffs.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_runs_diff_has_its_commits_staged_changes_and_new_files_since_it_started() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        fs::write(repo.join("old.txt"), "old\n").unwrap();
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "--quiet", "-m", "old"]);
        let scratch = temp.path().join(RUN_DIFF_INDEX_FILE);

        let base = RunDiffBase::capture(&repo, scratch.clone());
        let head = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert_eq!(base.commit.as_deref(), Some(head.as_str()));
        assert_eq!(base.snapshot, None, "a clean checkout needs no snapshot");

        // What the run does: a commit, a staged file, a deleted file and new files, none of
        // which plain `git diff` shows.
        fs::write(repo.join("status.txt"), "fixed\n").unwrap();
        git_ok(&repo, &["commit", "--quiet", "-am", "fix"]);
        fs::write(repo.join("staged.txt"), "staged\n").unwrap();
        git_ok(&repo, &["add", "staged.txt"]);
        fs::remove_file(repo.join("old.txt")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/new.rs"), "fn new() {}\n").unwrap();
        fs::create_dir_all(repo.join("target")).unwrap();
        fs::write(repo.join("target/out.txt"), "built\n").unwrap();

        let diffs = base.collect(&repo);
        assert_eq!(
            diff_paths(&diffs),
            ["old.txt", "src/new.rs", "staged.txt", "status.txt"]
        );
        let status = diff_of(&diffs, "status.txt");
        assert_eq!((status.additions, status.deletions), (1, 1));
        assert_eq!(diff_of(&diffs, "old.txt").deletions, 1);
        let new = diff_of(&diffs, "src/new.rs");
        assert_eq!((new.additions, new.deletions), (1, 0));
        assert_eq!(new.lines[0].text, "fn new() {}");
        // The project's own index is left as it was, and the scratch one is gone.
        assert_eq!(git_ok(&repo, &["ls-files", "src"]), "");
        assert_eq!(
            git_ok(&repo, &["diff", "--cached", "--name-only"]),
            "staged.txt"
        );
        assert!(!scratch.exists());
    }

    #[test]
    fn a_runs_diff_leaves_out_changes_the_checkout_already_had_when_it_started() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        fs::write(repo.join("notes.txt"), "one\n").unwrap();
        git_ok(&repo, &["add", "notes.txt"]);
        git_ok(&repo, &["commit", "--quiet", "-m", "notes"]);
        // The user's own uncommitted work: an edit, a staged file and new files.
        fs::write(repo.join("status.txt"), "mine\n").unwrap();
        fs::write(repo.join("draft.txt"), "draft\n").unwrap();
        git_ok(&repo, &["add", "draft.txt"]);
        fs::write(repo.join("todo.txt"), "first\n").unwrap();
        fs::write(repo.join("scratch.txt"), "scratch\n").unwrap();
        let status_before = git_ok(&repo, &["status", "--porcelain"]);
        let scratch = temp.path().join(RUN_DIFF_INDEX_FILE);

        let base = RunDiffBase::capture(&repo, scratch.clone());
        assert!(base.snapshot.is_some());
        assert_eq!(git_ok(&repo, &["status", "--porcelain"]), status_before);
        assert_eq!(
            base.collect(&repo),
            Vec::new(),
            "the run hasn't changed anything"
        );

        // The run edits a tracked file and one of the user's new files, deletes another and
        // adds one of its own.
        fs::write(repo.join("notes.txt"), "one\ntwo\n").unwrap();
        fs::write(repo.join("todo.txt"), "first\nsecond\n").unwrap();
        fs::remove_file(repo.join("scratch.txt")).unwrap();
        fs::write(repo.join("added.txt"), "added\n").unwrap();

        let diffs = base.collect(&repo);
        assert_eq!(
            diff_paths(&diffs),
            ["added.txt", "notes.txt", "scratch.txt", "todo.txt"]
        );
        let todo = diff_of(&diffs, "todo.txt");
        assert_eq!((todo.additions, todo.deletions), (1, 0));
        assert_eq!(todo.lines.last().map(|l| l.text.as_str()), Some("second"));
        assert_eq!(diff_of(&diffs, "scratch.txt").deletions, 1);
        assert!(!scratch.exists());
    }

    #[test]
    fn a_runs_diff_shows_what_it_committed_and_the_files_it_added() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");

        let events = run_to_end(tool_only_request(
            &repo,
            vec![shell_step(
                "fix",
                "echo fixed > status.txt && git commit --quiet -am fix && echo new > new.txt",
            )],
            runtime_root.clone(),
        ));

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(diff_paths(&last_diffs(&events)), ["new.txt", "status.txt"]);
        assert!(!runtime_root.join(RUN_DIFF_INDEX_FILE).exists());
    }

    #[test]
    fn a_run_in_the_projects_checkout_doesnt_show_the_users_changes_as_its_own() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        fs::write(repo.join("status.txt"), "mine\n").unwrap();
        fs::write(repo.join("notes.txt"), "mine\n").unwrap();
        let mut req = tool_only_request(&repo, touch_marker_step(), temp.path().join("rt"));
        req.use_isolated_worktrees = false;

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(diff_paths(&last_diffs(&events)), ["marker.txt"]);
    }

    fn write_self_using_composite(repo: &Path) {
        fs::create_dir_all(repo.join(".agents/bruk/composites")).unwrap();
        fs::write(
            repo.join(".agents/bruk/composites/again.yaml"),
            "id: again\nname: Again\nnodes:\n  - kind: shell_command\n    id: touch\n    name: Touch\n    command: echo touched > marker.txt\n  - kind: composite\n    id: recurse\n    name: Recurse\n    uses: again\n",
        )
        .unwrap();
    }

    #[test]
    fn workflow_whose_composite_uses_itself_fails_before_running_any_step() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        write_self_using_composite(&repo);
        let mut req = tool_only_request(
            &repo,
            vec![WorkflowNodeDef::Composite(CompositeStepDef {
                id: "outer".to_owned(),
                name: "Outer".to_owned(),
                uses: "again".to_owned(),
                with: BTreeMap::new(),
            })],
            temp.path().join("rt"),
        );
        req.catalog = BrukCatalog::load_for_project(&repo);

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { error, .. } => error.clone(),
            _ => None,
        });
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("use themselves")),
            "{error:?}"
        );
        assert!(!repo.join("marker.txt").exists());
    }

    #[test]
    fn a_shell_step_gets_untrusted_text_through_env_as_data() {
        const PROMPT: &str =
            "x'; touch pwned; echo \"$(touch pwned2)\" `touch pwned3` {{ inputs.prompt }}";
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let mut req = tool_only_request(
            &repo,
            vec![WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "save".to_owned(),
                name: "Save".to_owned(),
                command: "printf '%s|%s' \"$PROMPT\" \"$ATTEMPT\" > prompt.txt".to_owned(),
                env: BTreeMap::from([
                    ("PROMPT".to_owned(), "{{ inputs.prompt }}".to_owned()),
                    (
                        "ATTEMPT".to_owned(),
                        "attempt {{ loop.attempt }}".to_owned(),
                    ),
                ]),
            })],
            runtime_root.clone(),
        );
        req.inputs.insert("prompt".to_owned(), PROMPT.to_owned());

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let worktree = runtime_root.join("worktree");
        assert_eq!(
            fs::read_to_string(worktree.join("prompt.txt")).unwrap(),
            format!("{PROMPT}|attempt ")
        );
        for planted in ["pwned", "pwned2", "pwned3"] {
            assert!(!worktree.join(planted).exists(), "{planted} was created");
        }
    }

    #[test]
    fn a_run_whose_commands_would_take_untrusted_text_fails_before_any_step() {
        let direct = vec![
            touch_marker_step().remove(0),
            shell_step("leak", "git commit -m '{{ inputs.prompt }}'"),
        ];
        let through_composite = vec![
            touch_marker_step().remove(0),
            WorkflowNodeDef::Composite(CompositeStepDef {
                id: "fix".to_owned(),
                name: "Fix".to_owned(),
                uses: "fix-until-tests-pass".to_owned(),
                with: BTreeMap::from([
                    ("plan".to_owned(), "Fix it".to_owned()),
                    ("test_command".to_owned(), "{{ inputs.prompt }}".to_owned()),
                ]),
            }),
        ];
        for (nodes, step) in [(direct, "'leak'"), (through_composite, "'fix → run_tests'")] {
            let temp = TempDir::new().unwrap();
            let repo = temp.path().join("repo");
            init_repo_with_commit(&repo);
            let runtime_root = temp.path().join("rt");
            let mut req = tool_only_request(&repo, nodes, runtime_root.clone());
            req.inputs
                .insert("prompt".to_owned(), "x; touch pwned".to_owned());

            let events = run_to_end(req);

            assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
            let error = run_error(&events);
            assert!(
                error.as_deref().is_some_and(|e| e.contains("can't run")
                    && e.contains(step)
                    && e.contains("untrusted text")),
                "{error:?}"
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, RunnerEvent::StepStarted { .. })),
                "no step may start"
            );
            assert!(!repo.join("marker.txt").exists());
            assert!(!runtime_root.join("worktree").exists());
        }
    }

    #[test]
    fn a_run_whose_step_ids_are_not_identifiers_fails_before_any_step() {
        let in_loop = WorkflowNodeDef::Loop(LoopNodeDef {
            id: "again".to_owned(),
            name: "Again".to_owned(),
            repeat: LoopRepeatMode::FixedCount,
            max_attempts: 1,
            wait_between: LoopWaitBetween::None,
            pass_previous_outputs: true,
            discard_file_changes: false,
            exit_conditions: Vec::new(),
            on_exhausted: LoopExhaustedAction::FailRun,
            fallback: None,
            steps: vec![shell_step("/../worktree", "true")],
        });
        for (bad, id) in [
            (shell_step("a/../../escape", "true"), "'a/../../escape'"),
            (in_loop, "'/../worktree'"),
        ] {
            let temp = TempDir::new().unwrap();
            let repo = temp.path().join("repo");
            init_repo_with_commit(&repo);
            let runtime_root = temp.path().join("rt");
            let req = tool_only_request(
                &repo,
                vec![touch_marker_step().remove(0), bad],
                runtime_root.clone(),
            );

            let events = run_to_end(req);

            assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
            let error = run_error(&events);
            assert!(
                error.as_deref().is_some_and(|e| e.contains("can't run")
                    && e.contains("invalid step id")
                    && e.contains(id)),
                "{error:?}"
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, RunnerEvent::StepStarted { .. })),
                "no step may start"
            );
            assert!(!repo.join("marker.txt").exists());
            assert!(!runtime_root.join("worktree").exists());
        }
    }

    /// The most anything that should be prompt may take, generous for a loaded CI machine.
    const PROMPTLY: Duration = Duration::from_secs(10);

    fn alive(pid: u32) -> bool {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Whether `pid` is gone within `PROMPTLY`.
    fn gone(pid: u32) -> bool {
        let deadline = Instant::now() + PROMPTLY;
        while alive(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// Waits for a script to write a pid to `path`.
    fn read_pid(path: &Path) -> u32 {
        let deadline = Instant::now() + PROMPTLY;
        loop {
            if let Ok(text) = fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse()
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "no pid in {}", path.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill_stray(pid: u32) {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }

    /// How step `step_index` finished, and its output preview.
    fn step_finished(events: &[RunnerEvent], step_index: usize) -> Option<(RunStepStatus, String)> {
        events.iter().find_map(|e| match e {
            RunnerEvent::StepFinished {
                step_index: index,
                status,
                output_preview,
                ..
            } if *index == step_index => Some((*status, output_preview.clone())),
            _ => None,
        })
    }

    #[test]
    fn a_shell_step_ends_when_its_command_does_even_if_something_it_started_holds_its_output() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let req = tool_only_request(
            &repo,
            vec![shell_step(
                "serve",
                "sleep 60 & echo $! > sleeper.pid; echo started",
            )],
            runtime_root.clone(),
        );

        let started = Instant::now();
        let events = run_to_end(req);
        let elapsed = started.elapsed();
        kill_stray(read_pid(&runtime_root.join("worktree/sleeper.pid")));

        assert!(elapsed < PROMPTLY, "took {elapsed:?}");
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            step_finished(&events, 0),
            Some((RunStepStatus::Done, "started".to_owned()))
        );
    }

    #[test]
    fn a_shell_steps_output_that_isnt_utf8_is_kept_with_the_bad_bytes_replaced() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            vec![shell_step(
                "print",
                r"printf 'a\377b\nnext\n'; printf 'e\377\n' >&2",
            )],
            temp.path().join("rt"),
        );

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            step_finished(&events, 0),
            Some((
                RunStepStatus::Done,
                "a\u{fffd}b\nnext\ne\u{fffd}".to_owned()
            ))
        );
    }

    #[test]
    fn stopping_a_run_stops_everything_its_shell_step_started() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let pid_file = runtime_root.join("worktree/sleeper.pid");
        let req = tool_only_request(
            &repo,
            vec![
                shell_step("wait", "sleep 60 & echo $! > sleeper.pid; wait"),
                touch_marker_step().remove(0),
            ],
            runtime_root.clone(),
        );

        let started = Instant::now();
        let events = run_with(req, |control, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                read_pid(&pid_file);
                control.stop();
            }
        });
        let sleeper = read_pid(&pid_file);

        assert!(started.elapsed() < PROMPTLY);
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert!(
            gone(sleeper),
            "the shell step's background process outlived Stop"
        );
        assert!(!runtime_root.join("worktree/marker.txt").exists());
    }

    #[test]
    fn stopping_a_run_stops_a_pull_request_call_that_hangs() {
        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        let bin = temp.path().join("bin");
        let pid_file = temp.path().join("gh-sleeper.pid");
        write_fake_cli(
            &bin,
            "gh",
            &format!(
                "#!/bin/sh\nsleep 60 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        );
        let mut req = tool_only_request(
            &repo,
            vec![WorkflowNodeDef::OpenPullRequest(OpenPullRequestStepDef {
                id: "pr".to_owned(),
                name: "Open PR".to_owned(),
                title: "Fix status".to_owned(),
                body: "Body".to_owned(),
                draft: None,
            })],
            temp.path().join("rt"),
        );
        req.path_env = Some(bin.into_os_string());

        let started = Instant::now();
        let events = run_with(req, |control, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                read_pid(&pid_file);
                control.stop();
            }
        });
        let sleeper = read_pid(&pid_file);

        assert!(started.elapsed() < PROMPTLY);
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert_eq!(
            step_finished(&events, 0).map(|(status, _)| status),
            Some(RunStepStatus::Stopped)
        );
        assert!(gone(sleeper), "gh's background process outlived Stop");
    }

    fn pr_step() -> WorkflowNodeDef {
        WorkflowNodeDef::OpenPullRequest(OpenPullRequestStepDef {
            id: "pr".to_owned(),
            name: "Open PR".to_owned(),
            title: "Fix status".to_owned(),
            body: "Body".to_owned(),
            draft: None,
        })
    }

    /// Runs `nodes` and then a pull request step in `repo`, with git's `hook` in `hooks` hanging
    /// once it starts, and stops the run as soon as the hook runs. Checks that Stop ended the run
    /// and the hook promptly, and that `gh` was never called.
    fn assert_stop_ends_a_hanging_git_hook(
        root: &Path,
        repo: &Path,
        hooks: &Path,
        hook: &str,
        mut nodes: Vec<WorkflowNodeDef>,
    ) {
        let pid_file = root.join(format!("{hook}.pid"));
        // `exec`, so the pid written is the process that hangs.
        write_fake_cli(
            hooks,
            hook,
            &format!(
                "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
                pid_file.display()
            ),
        );
        let bin = root.join("bin");
        let gh_log = root.join("gh.log");
        write_fake_cli(
            &bin,
            "gh",
            &format!("#!/bin/sh\necho called >> '{}'\n", gh_log.display()),
        );
        nodes.push(pr_step());
        let pr_index = nodes.len() - 1;
        let mut req = tool_only_request(repo, nodes, root.join("rt"));
        req.path_env = Some(bin.into_os_string());

        let started = Instant::now();
        let events = run_with(req, |control, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index, .. } if *step_index == pr_index)
            {
                read_pid(&pid_file);
                control.stop();
            }
        });
        let hanging = read_pid(&pid_file);

        assert!(started.elapsed() < PROMPTLY, "took {:?}", started.elapsed());
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert_eq!(
            step_finished(&events, pr_index).map(|(status, _)| status),
            Some(RunStepStatus::Stopped)
        );
        assert!(gone(hanging), "git's {hook} hook outlived Stop");
        assert!(!gh_log.exists(), "gh was called after Stop");
    }

    #[test]
    fn stopping_a_run_stops_a_pull_request_push_the_remote_never_answers() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        assert_stop_ends_a_hanging_git_hook(
            temp.path(),
            &repo,
            &origin.join("hooks"),
            "pre-receive",
            Vec::new(),
        );
    }

    #[test]
    fn stopping_a_run_stops_a_pull_request_commit_that_hangs() {
        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        // The run's worktree uses the repository's hooks.
        assert_stop_ends_a_hanging_git_hook(
            temp.path(),
            &repo,
            &repo.join(".git/hooks"),
            "pre-commit",
            vec![shell_step("fix", "echo fixed > status.txt")],
        );
    }

    unsafe extern "C" {
        fn getsid(pid: i32) -> i32;
    }

    /// The session `pid` is in.
    fn session_of(pid: u32) -> i32 {
        let pid = i32::try_from(pid).unwrap();
        // SAFETY: `getsid` takes a plain pid and only reads.
        let session = unsafe { getsid(pid) };
        assert!(session > 0, "no session for pid {pid}");
        session
    }

    /// Shell lines that write the shell's pid to `<dir>/<name>.pid` and wait (for at most a
    /// minute) until `<dir>/<name>.go` exists, so a test can look at the process while it runs.
    fn hold_for_inspection(dir: &Path, name: &str) -> String {
        format!(
            "echo $$ > '{}'\ni=0\nwhile [ ! -e '{}' ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done\n",
            dir.join(format!("{name}.pid")).display(),
            dir.join(format!("{name}.go")).display(),
        )
    }

    /// The pid and session of the process [`hold_for_inspection`] holds as `name`, which then
    /// goes on.
    fn inspect_held(dir: &Path, name: &str) -> (u32, i32) {
        let pid = read_pid(&dir.join(format!("{name}.pid")));
        let session = session_of(pid);
        fs::write(dir.join(format!("{name}.go")), "").unwrap();
        (pid, session)
    }

    /// In a session of its own the command has no controlling terminal, so nothing it starts can
    /// wait on a prompt on the terminal Bruk was started from.
    #[test]
    fn a_shell_steps_command_runs_in_a_session_of_its_own() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            vec![shell_step("held", &hold_for_inspection(temp.path(), "sh"))],
            temp.path().join("rt"),
        );

        let mut held = None;
        let events = run_with(req, |_, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                held = Some(inspect_held(temp.path(), "sh"));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{events:#?}"
        );
        let (pid, session) = held.unwrap();
        assert_ne!(
            session,
            session_of(std::process::id()),
            "the shell step ran in Bruk's session"
        );
        assert_eq!(session, i32::try_from(pid).unwrap());
    }

    #[test]
    fn the_pull_request_steps_git_and_gh_run_in_sessions_of_their_own() {
        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        // A hook `git push` runs is in git's session.
        write_fake_cli(
            &repo.join(".git/hooks"),
            "pre-push",
            &format!(
                "#!/bin/sh\n{}",
                hold_for_inspection(temp.path(), "pre-push")
            ),
        );
        let bin = temp.path().join("bin");
        write_fake_cli(
            &bin,
            "gh",
            &format!(
                "#!/bin/sh\n{}echo https://github.com/acme/repo/pull/9\n",
                hold_for_inspection(temp.path(), "gh")
            ),
        );
        let mut req = tool_only_request(&repo, vec![pr_step()], temp.path().join("rt"));
        req.path_env = Some(bin.into_os_string());

        let mut held = Vec::new();
        let events = run_with(req, |_, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                held.push(inspect_held(temp.path(), "pre-push"));
                held.push(inspect_held(temp.path(), "gh"));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{events:#?}"
        );
        let bruk = session_of(std::process::id());
        let [(_, push_session), (gh, gh_session)] = held[..] else {
            panic!("{held:?}");
        };
        assert_ne!(push_session, bruk, "git push ran in Bruk's session");
        assert_ne!(gh_session, bruk, "gh ran in Bruk's session");
        assert_eq!(gh_session, i32::try_from(gh).unwrap());
    }
}

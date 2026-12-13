//! Real local workflow execution engine, git worktree isolation, live transcript streaming,
//! approval gate signaling, and live `git diff` capture.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_config::{
    SandboxNetworkPolicy,
    inbox::ReviewFileStat,
    mcp::{McpOrigin, McpProblem},
};
use factory_github::github::GitHubAuth;
use factory_module_api::{CancelToken, issues::IssueProject};
use factory_modules::{ChildOutcome, worktrees};
use factory_secrets::{
    CancellationToken, ResolvedSecrets, RunSecretsCache, SecretId, SecretProblem, SecretRedactor,
    SecretResolver, SecretsCache,
};
use factory_types::{
    AgentProviderId, CommandPath, DiffFileChange, GateChoice, IssueSourceAuthMode, ProjectId,
    ProjectSandboxMode, ProviderLabel, ResolvedCommandPath, SubagentEnd, SubagentStatus,
};
use factory_workflows::{
    definitions::{
        ApprovalGateStepDef, BrukCatalog, GateChoices, JoinMode, LoopNodeDef, WorkflowDef,
        WorkflowNodeDef,
    },
    graph::{
        GraphProblem, LANES_OUTPUT, NodeId, NodeKind, RegionId, RegionKind, WorkflowDiagram,
        WorkflowGraph, lane_writer, step_actor_badge,
    },
    node_path::NodePath,
    run_hold::{
        AgentStepRef, GateAnswer, HeldStep, LaneCopy, LaneStatus, MergeConflict, RetryableStep,
        RunPosition, RunResume, StepAgent, StepAgentDefaults, StepSettingsChange,
        definite_agent_steps, definite_agent_steps_from_start,
    },
    run_status::{RunHold, RunStatusEvent},
    shell_safety::workflow_shell_step_problems,
    step_context::{TemplateContext, default_step_runtime_dir},
    workflow_run::{
        RunExecutionState, RunStepDetail, RunStepStatus, RunUsage, StepAgentInfo, StepGitInfo,
        StepOutputChip, StepProgressInfo, StepTranscriptEntry, WorkflowRunViewData,
    },
};

#[cfg(test)]
mod agent_module_tests;
mod git;
mod lanes;
#[cfg(test)]
mod module_step_tests;
#[cfg(test)]
mod parallel_tests;
mod scheduler;
mod steps;

pub use git::collect_git_diffs;
use git::{RunDiffBase, run_git};
pub use lanes::{conflicts_left, keep_lane_version, remove_lane_copies};
use scheduler::{AttemptStart, Ending, LaneMerge, Picked, Schedule, Skip, Start, StepEnd};
use steps::{LaneScope, RunUsageTotals, Step, StepEnv, StepInput, StepOutput, StepResult};

pub use factory_modules::{AgentModules, PermissionAnswer, PermissionPrompt, PromptSettled};

/// The file in a run's runtime directory that holds the scratch git index its diffs are taken
/// with, so taking them never writes the repository's own index.
const RUN_DIFF_INDEX_FILE: &str = "diff-index";

/// The folder of a run's runtime directory (`runs/<run_id>`) its isolated worktree is checked
/// out in.
pub const RUN_WORKTREE_DIR: &str = "worktree";

/// What the names of the folders of a run's runtime directory its parallel blocks' writing lanes
/// work in start with (`lane-<block>-<lane>`, BRUK-176).
pub const LANE_COPY_PREFIX: &str = "lane-";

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
    /// A fresh pull request run exhausted its checkout attempts before any step ran.
    #[error("Pull request checkout failed on attempt {attempts}. {reason}")]
    PullRequestCheckout { attempts: u16, reason: String },
    /// Its workflow's graph found something that keeps it from running (BRUK-167): its composites
    /// use themselves, or a step's id isn't an identifier, which can't be trusted in anything
    /// named after it, or is another step's.
    #[error("this workflow can't run: {0}")]
    InvalidWorkflow(GraphProblem),
    #[error("this workflow can't run: {0}")]
    UnsafeShellStep(factory_workflows::ShellStepProblem),
    /// An agent step that ran through the agent's module failed.
    #[error("{0}")]
    AgentModule(String),
    /// A step of a type a module contributes (`step.type`) failed, or couldn't run.
    #[error("{0}")]
    ModuleStep(String),
    /// The run stopped before a step: a step it will definitely reach uses an agent or model that
    /// can't be reached (BRUK-105, BRUK-169). Or it stopped at an agent step whose agent went quiet for the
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
    /// A failure an `on_failure:` handler had before the run failed with it (BRUK-170): what
    /// failed, and what of the handler's steps failed after it.
    #[error("{0}")]
    Handled(String),
    /// A `fail` step failed on purpose, with its message (BRUK-170).
    #[error("{0}")]
    Fail(String),
    /// An approval gate stopped waiting for a person as another step held the run (BRUK-175): it
    /// waits again, as the same step, once the run goes on.
    #[error("the run was held while this gate waited")]
    HeldAtGate,
}

/// Why an agent or model can't run a step now, as Bruk's settings say. A run stops before its
/// next step when a step it will definitely reach uses one, rather than failing at that step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHold {
    /// The agent needs signing in (or installing) again, rather than the run being frozen.
    pub needs_sign_in: bool,
    /// What can't be reached, naming the agent or the model.
    pub cause: String,
}

impl AgentHold {
    /// How a run held for this is held.
    pub fn held_as(&self) -> RunHold {
        if self.needs_sign_in {
            RunHold::NeedsSignIn
        } else {
            RunHold::Frozen
        }
    }

    /// The state a run held for this takes.
    pub fn state(&self) -> RunExecutionState {
        self.held_as().state()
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
    /// Every agent step the run will definitely reach, the one it is held at included. A step
    /// that holds the run at itself leaves it empty, for the runner to fill in from the graph, as
    /// the step knows nothing of what comes after it.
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
    /// Set when the run is held at the join of the parallel block `before` names, as its lanes'
    /// changes conflict (BRUK-176): the files and the lanes.
    pub merge_conflict: Option<MergeConflict>,
}

impl RunHeldAt {
    /// How a run held here is held.
    pub fn held_as(&self) -> RunHold {
        held_as(
            &self.hold,
            self.quiet,
            self.settings_changed,
            self.merge_conflict.is_some(),
        )
    }

    /// The state a run held here takes.
    pub fn state(&self) -> RunExecutionState {
        self.held_as().state()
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunHoldReport {
    /// Exhausted pull request checkout, before the workflow could start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_attempts: Option<u16>,
    /// The step it stopped before, or the agent step that timed out or found its agent signed
    /// out, which going on runs again.
    pub before: HeldStep,
    /// The first step ahead that can't run, and why; the step itself when it timed out or found
    /// its agent signed out.
    pub blocked: AgentStepRef,
    pub hold: AgentHold,
    /// Every agent step the run will definitely reach, the one it is held at included.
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
    /// Set when the run is held at the join of the parallel block `before` names, as its lanes'
    /// changes conflict (BRUK-176): the files and the lanes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_conflict: Option<MergeConflict>,
    /// Where it goes on from; `None` when it stopped before it started.
    pub resume: Option<RunResume>,
}

impl RunHoldReport {
    /// How the run is held.
    pub fn held_as(&self) -> RunHold {
        held_as(
            &self.hold,
            self.quiet,
            self.settings_changed,
            self.merge_conflict.is_some(),
        )
    }

    /// The state the run is held in.
    pub fn state(&self) -> RunExecutionState {
        self.held_as().state()
    }
}

/// What a run that failed at a step that can run again reports ([`RunnerEvent::RunFailedAtStep`],
/// BRUK-250): the step, and where Retry Step runs it again from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRetryReport {
    /// The step it failed at: its run-view row, its name and its place in the workflow.
    pub step: HeldStep,
    /// Where the run was as the step started ([`RunResume::failed_step`] says what step it is).
    pub resume: RunResume,
}

/// Timed out when the step went quiet, a merge conflict when a parallel block's lanes' changes
/// conflict, waiting for its settings change to be kept or undone when an earlier step changed the
/// agents' settings, and otherwise as the agent hold says.
fn held_as(
    hold: &AgentHold,
    quiet: Option<Duration>,
    settings_changed: bool,
    merge_conflict: bool,
) -> RunHold {
    if quiet.is_some() {
        RunHold::TimedOut
    } else if merge_conflict {
        RunHold::MergeConflict
    } else if settings_changed {
        RunHold::SettingsChanged
    } else {
        hold.held_as()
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
    /// Tracker item selected for this run, absent for ad hoc runs.
    pub work_key: Option<factory_types::WorkKey>,
    /// Private checkout metadata for a pull request, separate from template inputs.
    pub pull_request: Option<factory_module_api::issues::PullRequest>,
    pub checkout_retry: factory_types::CheckoutRetrySettings,
    /// The key the run's issue's source names it by
    /// ([`Issue::key`](factory_module_api::issues::Issue::key), `MKT-12`), which the issue steps
    /// name it by. `None` names it `#<number>`.
    pub issue_key: Option<String>,
    /// The configured source matching the saved work key. Missing for ad hoc runs
    /// and when the original connection is no longer configured.
    pub issue_source: Option<RunIssueSource>,
    /// The repository pull requests are opened on.
    pub github_repo: Option<String>,
    pub github_auth: Option<GitHubAuth>,
    /// GitHub sign-in mode (used with `github_pat_secret_id` for off-UI-thread PAT resolution).
    pub github_auth_mode: IssueSourceAuthMode,
    /// Optional GitHub token credential's secret id, resolved on the runner thread.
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
    /// Where the `PATH` of the run's shell steps, agents and module steps comes from (BRUK-225),
    /// and the one its pull request steps look for `gh` on (BRUK-229): the login shell's when the
    /// project inherits the host's (`inherit_host_path`), else Bruk's own. It is read once, when
    /// the run starts. A `PATH` among `project_env`, or in a shell step's `env:`, wins over it.
    pub command_path: CommandPath,
    /// `SSH_AUTH_SOCK` from Settings › Advanced for shell steps, agents and Git commands.
    pub ssh_auth_sock: Option<String>,
    pub runtime_root: Option<PathBuf>,
    /// The module host that runs every agent step.
    pub agent_modules: AgentModules,
    /// How workspace-write steps answer network requests and sandbox escapes: the project's
    /// policy.
    pub sandbox_network: SandboxNetworkPolicy,
    /// Which agents and models can't run a step now. The run stops before its next step when a
    /// step it will definitely reach uses one (BRUK-105, BRUK-169).
    pub access: RunAccess,
    /// Where a run that stopped before a step goes on from: its checkout, its positions in
    /// `workflow`'s graph and what its steps gave. `None` starts the run.
    pub resume: Option<RunResume>,
    /// How many subagents an agent step runs at once, and how long one wait for them lasts.
    pub subagents: SubagentSettings,
    /// How long an agent step's agent may send nothing before Bruk stops the step and holds the
    /// run as timed out (BRUK-116): the project's step timeout. Time a question waits for a
    /// person doesn't count, nor usage reports (BRUK-152), and what the step's subagents do counts
    /// as the step's, though while they run, only the agent's own tool calls and questions do of
    /// what it sends. `None` never times a step out.
    pub step_timeout: Option<Duration>,
    /// How many steps run at once at most (BRUK-175), besides the approval gates waiting for a
    /// person: the workflow's `max_parallel_steps`, else the project's, else Preferences'.
    pub parallel_steps: usize,
    /// Whether the copies of the run's files that parallel blocks' writing lanes worked in, and
    /// whose changes weren't kept, stay once the run fails or is stopped (BRUK-176): Settings ›
    /// Advanced › Keep failed git worktrees. Once it succeeds, they go.
    pub keep_failed_lane_copies: bool,
    /// What this crate's tests change about how the run waits ([`TestHooks`]).
    #[cfg(test)]
    pub(crate) test_hooks: TestHooks,
}

/// What this crate's tests change about how a run waits, so that they needn't wait it out.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct TestHooks {
    /// Advances the test clock between pull request checkout attempts.
    pub(crate) checkout_wait: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    /// Called with a loop's wait between its attempts in place of waiting it (BRUK-144): the test
    /// sees the wait, and does there what it would do while the run waits.
    pub(crate) loop_wait: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    /// How long an agent step's Stop waits for its turn to end before the host stops the agent's
    /// processes, and how much longer the step waits for the turn after that, rather than five
    /// seconds each.
    pub(crate) stop_times: Option<(Duration, Duration)>,
    /// How long a shell step reads what its command printed once the command has exited, rather
    /// than [`factory_types::DEFAULT_DRAIN_TIMEOUT`].
    pub(crate) shell_drain_timeout: Option<Duration>,
}

#[cfg(test)]
impl std::fmt::Debug for TestHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestHooks")
            .field("checkout_wait", &self.checkout_wait.is_some())
            .field("loop_wait", &self.loop_wait.is_some())
            .field("stop_times", &self.stop_times)
            .field("shell_drain_timeout", &self.shell_drain_timeout)
            .finish()
    }
}

/// How a run's agent steps run their subagents (BRUK-111): how many at once (the workflow's own
/// setting, else the project's, else Preferences') and how long one wait for them lasts.
pub use factory_modules::SubagentSettings;

/// The issue source a run's issue comes from, for the issue steps.
#[derive(Debug, Clone)]
pub struct RunIssueSource {
    /// The connection within this project, as recorded on the work key.
    pub source_id: factory_types::ProjectSourceId,
    /// The module's issue source id (`github`).
    pub id: String,
    /// Its name, for the steps' details (`GitHub Issues`).
    pub name: String,
    /// The name of the module it comes from (`GitHub`).
    pub module_name: String,
    /// The project, as the source is told about it.
    pub project: IssueProject,
}

impl RunIssueSource {
    /// Resolve the original project connection, independent of source order or module ID.
    pub fn for_work(
        key: &factory_types::WorkKey,
        sources: impl IntoIterator<Item = Self>,
    ) -> Option<Self> {
        sources
            .into_iter()
            .find(|source| source.source_id == key.source_id)
    }
}

impl GateDecision {
    /// The decision as a held run keeps it (BRUK-175): `None` for one only a live run takes.
    pub fn answer(&self) -> Option<GateAnswer> {
        match self {
            Self::Approve { note } => Some(GateAnswer::Approve { note: note.clone() }),
            Self::RequestChanges { note } => {
                Some(GateAnswer::RequestChanges { note: note.clone() })
            }
            Self::Choice { id, note } => Some(GateAnswer::Choice {
                id: id.clone(),
                note: note.clone(),
            }),
            Self::Stop | Self::StartWithout { .. } => None,
        }
    }
}

impl From<&GateAnswer> for GateDecision {
    fn from(answer: &GateAnswer) -> Self {
        match answer {
            GateAnswer::Approve { note } => Self::Approve { note: note.clone() },
            GateAnswer::RequestChanges { note } => Self::RequestChanges { note: note.clone() },
            GateAnswer::Choice { id, note } => Self::Choice {
                id: id.clone(),
                note: note.clone(),
            },
        }
    }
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
    /// One of the approval gate's own choices (BRUK-171), by its id, which a gate with choices
    /// takes in place of `Approve` and `RequestChanges`.
    Choice {
        id: String,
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

/// A gate waiting for a decision: an approval gate, or an agent step asking what to do.
#[derive(Default)]
struct GateSlot {
    decision: Option<GateDecision>,
    /// The ids of the choices the gate offers in place of Approve and Request Changes
    /// (BRUK-171); empty for a gate that offers those two.
    choices: Vec<String>,
}

impl GateSlot {
    /// Whether the gate takes `decision`: a gate with choices takes one of them, any other gate
    /// Approve and Request Changes, and every gate Stop (and `StartWithout`, which stops the run
    /// anywhere but at a step waiting for MCP servers).
    fn offers(&self, decision: &GateDecision) -> bool {
        match decision {
            GateDecision::Approve { .. } | GateDecision::RequestChanges { .. } => {
                self.choices.is_empty()
            }
            GateDecision::Choice { id, .. } => self.choices.contains(id),
            GateDecision::Stop | GateDecision::StartWithout { .. } => true,
        }
    }
}

/// The gates a run waits at (BRUK-175): several lanes can wait for a person at once, each gate
/// with its own Inbox item.
#[derive(Default)]
struct Gates {
    /// The gates open now, by id.
    open: BTreeMap<String, GateSlot>,
    /// Decisions given while the run was held, by gate id ([`Self::keep_gate_decision`] on
    /// [`RunControlHandle`]): a gate takes its own once the run goes on and it opens again.
    kept: BTreeMap<String, GateDecision>,
}

struct ControlShared {
    stopped: AtomicBool,
    cancel: CancellationToken,
    /// Cancelled on Stop: stops an agent module session that is still starting, and a step's
    /// process (a shell step's command, or the `git` and `gh` calls that open a pull request)
    /// the moment Stop is pressed.
    agent_cancel: CancelToken,
    gates: Mutex<Gates>,
    gate_cv: Condvar,
    steering_queue: Mutex<Vec<SteeringNote>>,
    /// What [`RunControlHandle::on_steering`] registered, woken each time a note is queued.
    steering_wakes: Mutex<SteeringWakes>,
    /// The steps that run, by number, each with what stops it alone (BRUK-175).
    steps: Mutex<BTreeMap<usize, Arc<StepStop>>>,
}

/// A steering note, with the step it is for (BRUK-175): `None` for the first agent step to take
/// one.
struct SteeringNote {
    step: Option<usize>,
    text: String,
}

/// A wake [`RunControlHandle::on_steering`] registered: its id, the step it is for, and what it
/// calls.
type RegisteredWake = (u64, Option<usize>, Arc<dyn Fn() + Send + Sync>);

/// The wakes [`RunControlHandle::on_steering`] registered, by their ids, each with the step it
/// is for.
#[derive(Default)]
struct SteeringWakes {
    next_id: u64,
    wakes: Vec<RegisteredWake>,
}

/// What stops one running step without stopping the run (BRUK-175): Bruk stops the steps of a
/// lane another lane's end stops, and holds the run at an approval gate waiting for a person once
/// another step holds the run. The run's Stop stops it too.
struct StepStop {
    stopped: AtomicBool,
    /// The run is held while the step, an approval gate, waits for a person: it ends without a
    /// decision, and waits again once the run goes on.
    held: AtomicBool,
    /// The step waits for a person at a gate it opened, from the gate's opening to its decision.
    waiting: AtomicBool,
    cancel: CancellationToken,
    agent_cancel: CancelToken,
    /// Keep the run's Stop cancelling the step's own tokens.
    _links: [factory_module_api::CancelRegistration; 2],
}

/// Keeps a [`RunControlHandle::on_steering`] wake registered. Dropping it unregisters the wake.
#[must_use = "dropping a SteeringWake unregisters it straight away"]
pub(crate) struct SteeringWake {
    shared: Weak<ControlShared>,
    id: u64,
}

impl Drop for SteeringWake {
    fn drop(&mut self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let removed = {
            let mut wakes = shared
                .steering_wakes
                .lock()
                .expect("steering mutex poisoned");
            wakes
                .wakes
                .iter()
                .position(|(id, _, _)| *id == self.id)
                .map(|index| wakes.wakes.swap_remove(index))
        };
        // The wake (and what it captured) is dropped here, outside the lock.
        drop(removed);
    }
}

/// Thread-safe handle used by the UI or tests to stop, steer, or unblock approval gates.
///
/// A running step has a handle of its own (BRUK-175): Bruk can stop that step alone, the gate it
/// waits at is its own, and steering notes for it go to it alone.
#[derive(Clone)]
pub struct RunControlHandle {
    shared: Arc<ControlShared>,
    /// The step this handle is for, for a step's own handle.
    step: Option<(usize, Arc<StepStop>)>,
    /// The gate this handle opened last, for [`Self::wait_for_gate`] to wait at.
    opened: Arc<Mutex<Option<String>>>,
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
                gates: Mutex::default(),
                gate_cv: Condvar::new(),
                steering_queue: Mutex::new(Vec::new()),
                steering_wakes: Mutex::default(),
                steps: Mutex::default(),
            }),
            step: None,
            opened: Arc::default(),
        }
    }

    /// Cooperative cancellation token wired to this run's stop handle (and, for a step's own
    /// handle, to Bruk stopping that step).
    pub fn cancellation_token(&self) -> &CancellationToken {
        match &self.step {
            Some((_, step)) => &step.cancel,
            None => &self.shared.cancel,
        }
    }

    /// The token Stop cancels. It stops an agent module session while it starts, and the process
    /// a step runs, with everything that process started. A running turn is stopped by its step,
    /// which sees [`Self::is_stopped`].
    pub(crate) fn agent_cancel(&self) -> &CancelToken {
        match &self.step {
            Some((_, step)) => &step.agent_cancel,
            None => &self.shared.agent_cancel,
        }
    }

    /// Requests cancellation and unblocks gates. Every running step's process (a shell step, or
    /// the `git` and `gh` calls that open a pull request) and any in-flight secret manager
    /// subprocesses are stopped with everything they started, and an agent module session that
    /// is starting is stopped (the running step cancels its turn). Every lane stops.
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel.cancel();
        self.shared.agent_cancel.cancel();
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }

    /// Whether the run was stopped, or for a step's own handle, that step.
    pub fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::SeqCst)
            || self
                .step
                .as_ref()
                .is_some_and(|(_, step)| step.stopped.load(Ordering::SeqCst))
    }

    /// Whether the run is held while this handle's step, an approval gate, waits for a person
    /// (BRUK-175).
    pub(crate) fn is_held(&self) -> bool {
        self.step
            .as_ref()
            .is_some_and(|(_, step)| step.held.load(Ordering::SeqCst))
    }

    /// Unblocks the gate `gate_id` with the operator's decision, and returns whether it did.
    /// The decision is ignored unless the run is waiting at that gate and nothing has decided it
    /// yet, so an Inbox item left from a gate the run has already passed can't decide the gate
    /// it waits at now. It is ignored, too, when the gate doesn't offer it (BRUK-171): a choice
    /// the gate doesn't have, or Approve or Request Changes at a gate with choices of its own.
    pub fn resolve_gate(&self, gate_id: &str, decision: GateDecision) -> bool {
        let mut gates = self.shared.gates.lock().expect("gate mutex poisoned");
        let Some(gate) = gates.open.get_mut(gate_id) else {
            return false;
        };
        if gate.decision.is_some() || !gate.offers(&decision) {
            return false;
        }
        gate.decision = Some(decision);
        self.shared.gate_cv.notify_all();
        true
    }

    /// Keeps `decision` for the gate `gate_id`, given while the run was held there (BRUK-175), for
    /// a run that goes on: the gate takes it as it opens again, if it offers it.
    pub fn keep_gate_decision(&self, gate_id: &str, decision: GateDecision) {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .insert(gate_id.to_owned(), decision);
    }

    fn forget_gate_decision(&self, gate_id: &str) {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .remove(gate_id);
    }

    /// The answers kept for gates that haven't opened again yet (BRUK-175), by gate id.
    pub fn kept_gate_answers(&self) -> BTreeMap<String, GateAnswer> {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .iter()
            .filter_map(|(id, decision)| Some((id.clone(), decision.answer()?)))
            .collect()
    }

    /// The gates the run waits at now, by id.
    pub fn open_gates(&self) -> Vec<String> {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .open
            .keys()
            .cloned()
            .collect()
    }

    /// Queues a steering note for the agent. An agent module that can be steered mid-turn gets
    /// it in its running turn; otherwise it goes into the next agent step's prompt (or loop
    /// retry's). With several agent steps running (BRUK-175), the first to take one takes it: to
    /// steer one of them, [`Self::push_steering_to`].
    pub fn push_steering(&self, note: String) {
        self.queue_steering(None, note);
    }

    /// Queues a steering note for the step numbered `step_index` alone (BRUK-175), one of several
    /// agent steps running at once.
    pub fn push_steering_to(&self, step_index: usize, note: String) {
        self.queue_steering(Some(step_index), note);
    }

    fn queue_steering(&self, step: Option<usize>, note: String) {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            return;
        }
        self.shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned")
            .push(SteeringNote {
                step,
                text: trimmed.to_owned(),
            });
        // The running agent step hears of it at once, to give it to its agent's turn.
        let wakes: Vec<Arc<dyn Fn() + Send + Sync>> = self
            .shared
            .steering_wakes
            .lock()
            .expect("steering mutex poisoned")
            .wakes
            .iter()
            .filter(|(_, of, _)| step.is_none() || of.is_none() || *of == step)
            .map(|(_, _, wake)| Arc::clone(wake))
            .collect();
        for wake in wakes {
            wake();
        }
    }

    /// Calls `wake` each time a steering note is queued ([`Self::push_steering`] and
    /// [`Self::push_steering_to`]) for this handle's step until the returned [`SteeringWake`] is
    /// dropped, so the running agent step gives it to its agent as it comes rather than looking
    /// for notes every so often. It runs on the thread that queues the note: keep it short.
    pub(crate) fn on_steering(&self, wake: impl Fn() + Send + Sync + 'static) -> SteeringWake {
        let mut wakes = self
            .shared
            .steering_wakes
            .lock()
            .expect("steering mutex poisoned");
        let id = wakes.next_id;
        wakes.next_id += 1;
        let step = self.step.as_ref().map(|(index, _)| *index);
        wakes.wakes.push((id, step, Arc::new(wake)));
        SteeringWake {
            shared: Arc::downgrade(&self.shared),
            id,
        }
    }

    /// Takes the steering notes queued for this handle's step: those for it, and those for any
    /// step.
    fn drain_steering(&self) -> Vec<String> {
        let mut q = self
            .shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned");
        let step = self.step.as_ref().map(|(index, _)| *index);
        let (mine, rest): (Vec<SteeringNote>, Vec<SteeringNote>) = std::mem::take(&mut *q)
            .into_iter()
            .partition(|note| step.is_none() || note.step.is_none() || note.step == step);
        *q = rest;
        mine.into_iter().map(|note| note.text).collect()
    }

    /// Puts notes the running turn couldn't take back at the front of the queue, for the next
    /// agent step.
    fn requeue_steering(&self, notes: Vec<String>) {
        let mut q = self
            .shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned");
        let later = std::mem::take(&mut *q);
        q.extend(
            notes
                .into_iter()
                .map(|text| SteeringNote { step: None, text }),
        );
        q.extend(later);
    }

    /// Marks `gate_id` as pending and discards any stale decision. Must be called before the
    /// gate is announced (`ApprovalRequested`) so a decision that arrives before
    /// [`Self::wait_for_gate`] starts waiting is kept rather than overwritten.
    fn open_gate(&self, gate_id: &str) {
        self.open_gate_offering(gate_id, Vec::new());
    }

    /// [`Self::open_gate`] for an approval gate that offers `choices`, by id, in place of
    /// Approve and Request Changes (BRUK-171); none offers those two. A decision given while the
    /// run was held at the gate ([`Self::keep_gate_decision`]) decides it at once.
    fn open_gate_offering(&self, gate_id: &str, choices: Vec<String>) -> bool {
        let mut gates = self.shared.gates.lock().expect("gate mutex poisoned");
        let mut gate = GateSlot {
            decision: None,
            choices,
        };
        if let Some(kept) = gates.kept.remove(gate_id)
            && gate.offers(&kept)
        {
            gate.decision = Some(kept);
        }
        let decided = gate.decision.is_some();
        if !decided && let Some((_, step)) = &self.step {
            step.waiting.store(true, Ordering::SeqCst);
        }
        gates.open.insert(gate_id.to_owned(), gate);
        *self.opened.lock().expect("gate mutex poisoned") = Some(gate_id.to_owned());
        decided
    }

    /// Waits `wait`, unless the run is stopped first, and returns whether it was: Stop ends the
    /// wait at once.
    fn wait_unless_stopped(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        // Stop sets `stopped` and then notifies the condvar under the gates' lock, so a Stop that
        // comes after the check below is never missed.
        let mut guard = self.shared.gates.lock().expect("gate mutex poisoned");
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

    /// Whether an open gate has a decision waiting for [`Self::wait_for_gate`], for tests that
    /// check that a decision it doesn't take never reached it.
    #[cfg(test)]
    fn has_pending_gate_decision(&self) -> bool {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .open
            .values()
            .any(|gate| gate.decision.is_some())
    }

    /// Blocks until the gate this handle opened last ([`Self::open_gate`]) is resolved, or the
    /// run (or this handle's step) is stopped, which is a Stop; or the run is held while the
    /// gate waits ([`Self::is_held`]), which is a Stop too, for the step to tell apart.
    fn wait_for_gate(&self) -> GateDecision {
        let gate_id = self.opened.lock().expect("gate mutex poisoned").take();
        let mut gates = self.shared.gates.lock().expect("gate mutex poisoned");
        let decided = |gates: &Gates| {
            gate_id
                .as_ref()
                .and_then(|id| gates.open.get(id))
                .is_some_and(|gate| gate.decision.is_some())
        };
        while gate_id.is_some() && !decided(&gates) && !self.is_stopped() && !self.is_held() {
            gates = self
                .shared
                .gate_cv
                .wait(gates)
                .expect("gate mutex poisoned");
        }
        let gate = gate_id.and_then(|id| gates.open.remove(&id));
        if let Some((_, step)) = &self.step {
            step.waiting.store(false, Ordering::SeqCst);
        }
        if self.is_stopped() {
            return GateDecision::Stop;
        }
        gate.and_then(|gate| gate.decision)
            .unwrap_or(GateDecision::Stop)
    }

    /// A handle of the step numbered `index`'s own (BRUK-175), which [`Self::stop_step`] and
    /// [`Self::hold_step`] reach, as Stop does. [`Self::end_step`] lets go of it once the step
    /// ends.
    pub(crate) fn for_step(&self, index: usize) -> RunControlHandle {
        let cancel = CancellationToken::new();
        let agent_cancel = CancelToken::new();
        let links = [
            {
                let cancel = cancel.clone();
                self.shared.cancel.on_cancel(move || cancel.cancel())
            },
            {
                let agent_cancel = agent_cancel.clone();
                self.shared
                    .agent_cancel
                    .on_cancel(move || agent_cancel.cancel())
            },
        ];
        let step = Arc::new(StepStop {
            stopped: AtomicBool::new(false),
            held: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            cancel,
            agent_cancel,
            _links: links,
        });
        self.shared
            .steps
            .lock()
            .expect("steps mutex poisoned")
            .insert(index, Arc::clone(&step));
        RunControlHandle {
            shared: Arc::clone(&self.shared),
            step: Some((index, step)),
            opened: Arc::default(),
        }
    }

    /// Whether the running step numbered `index` waits for a person at a gate it opened
    /// (BRUK-175), doing nothing meanwhile.
    pub(crate) fn waits_for_person(&self, index: usize) -> bool {
        self.step_stop(index)
            .is_some_and(|step| step.waiting.load(Ordering::SeqCst))
    }

    /// The running step numbered `index`'s own stop, if it runs.
    fn step_stop(&self, index: usize) -> Option<Arc<StepStop>> {
        self.shared
            .steps
            .lock()
            .expect("steps mutex poisoned")
            .get(&index)
            .cloned()
    }

    /// Stops the step numbered `index` alone (BRUK-175), as Stop stops every step: its lane was
    /// stopped, or the run failed in another lane.
    pub(crate) fn stop_step(&self, index: usize) {
        let Some(step) = self.step_stop(index) else {
            return;
        };
        step.stopped.store(true, Ordering::SeqCst);
        step.cancel.cancel();
        step.agent_cancel.cancel();
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }

    /// Holds the run at the step numbered `index` where it waits for a person (BRUK-175): an
    /// approval gate, or a step waiting before its agent's session opens, stops waiting without a
    /// decision and waits again once the run goes on. A step that isn't waiting goes on, and a
    /// wait it comes to ends at once.
    pub(crate) fn hold_step(&self, index: usize) {
        let Some(step) = self.step_stop(index) else {
            return;
        };
        step.held.store(true, Ordering::SeqCst);
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }

    /// Lets go of the step numbered `index`'s own handle once the step has ended.
    pub(crate) fn end_step(&self, index: usize) {
        self.shared
            .steps
            .lock()
            .expect("steps mutex poisoned")
            .remove(&index);
    }
}

/// The Inbox item for an approval gate, stable across holds and resumes.
pub fn approval_gate_id(run_id: &str, step_index: usize) -> String {
    format!("gate-{run_id}-{step_index}")
}

/// Summary of one planned step emitted when a run starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedStepSummary {
    pub step_id: String,
    /// Where the step is in the workflow (BRUK-164); empty in a summary an older Bruk saved.
    #[serde(default, skip_serializing_if = "NodePath::is_empty")]
    pub node_path: NodePath,
    pub title: String,
    pub actor_badge: String,
    /// What kind of step it is, as [`StepKind`](factory_module_api::steps::StepKind) writes it;
    /// empty for a module step whose `uses:` names no step type.
    #[serde(default)]
    pub step_kind: String,
}

/// Live events emitted by the local workflow runner for UI streaming and persistence.
///
/// Every event about a step names it twice (BRUK-164): by `step_index`, the order steps started
/// in, which the run view numbers its steps by, and by `node_path`, its place in the workflow,
/// which stays the same in every attempt of a loop.
///
/// A run's history saves each one as JSON, tagged with its `kind` (BRUK-165): see
/// [`RunnerEvent::for_history`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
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
        /// The workflow's diagram, from the graph the run compiled (BRUK-168), which its view
        /// draws its path over; empty in a run an older Bruk saved.
        #[serde(default, skip_serializing_if = "WorkflowDiagram::is_empty")]
        diagram: WorkflowDiagram,
    },
    /// A step is running. An agent step that waited for Bruk's agents to start is announced
    /// again once they have, with the module that runs it in its `agent_info`.
    StepStarted {
        step_index: usize,
        node_path: NodePath,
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
        node_path: NodePath,
        entry: StepTranscriptEntry,
    },
    /// An MCP server didn't reach a step (also appended to its transcript), for notifications.
    McpProblem {
        step_index: usize,
        node_path: NodePath,
        step_title: String,
        problem: McpProblem,
    },
    /// A secret or secret manager failed during preflight or step execution. `step_index` and
    /// `node_path` are `None` for a problem found before any step, with the workflow's name for
    /// `step_title`.
    SecretProblem {
        step_index: Option<usize>,
        node_path: Option<NodePath>,
        step_title: String,
        problem: SecretProblem,
    },
    /// An agent failed to start an MCP server it was given (also sent as an `McpProblem`),
    /// for the server's last error in the project's MCP view.
    McpServerFailed {
        node_path: NodePath,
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
        node_path: NodePath,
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
        node_path: NodePath,
        step_title: String,
        provider: AgentProviderId,
        after_secs: Option<u64>,
    },
    /// A step the run skips (BRUK-173): it is in a case of a branch that took another case, or
    /// none. It takes the run view's next number, as a step that runs does.
    StepSkipped {
        step_index: usize,
        node_path: NodePath,
        step_id: String,
        title: String,
        actor_badge: String,
        #[serde(default)]
        step_kind: String,
        /// Where the branch is that took another case.
        branch: NodePath,
    },
    /// A step that waited for the user carries on.
    StepResumed {
        step_index: usize,
        node_path: NodePath,
    },
    /// A loop waits its `wait_between` before its attempt `attempt` (from 2) of `max_attempts`
    /// (BRUK-144): the run view says so, in the inspector of the step it is at, until
    /// [`RunnerEvent::LoopWaitOver`]. Stop ends the wait at once. `node_path` is the loop's.
    LoopWaiting {
        node_path: NodePath,
        attempt: u32,
        max_attempts: u32,
        wait_secs: u64,
    },
    /// The wait a [`RunnerEvent::LoopWaiting`] said is over, and the loop's next attempt starts.
    /// `node_path` is the loop's.
    LoopWaitOver {
        node_path: NodePath,
    },
    /// The agent of a step running through its module asks for something the project's network
    /// policy leaves to people (a host to reach, a command to run outside its sandbox), and the
    /// step's turn waits until they answer through
    /// [`ModuleHost::answer_permission`](factory_modules::ModuleHost::answer_permission) with
    /// `prompt.id`, or until the prompt's wait runs out. People can only allow it once.
    PermissionRequested {
        step_index: usize,
        node_path: NodePath,
        step_title: String,
        provider: AgentProviderId,
        prompt: PermissionPrompt,
    },
    /// A [`RunnerEvent::PermissionRequested`] question no longer waits: answered, denied when
    /// nobody answered in time, or withdrawn because the turn stopped.
    PermissionSettled {
        step_index: usize,
        node_path: NodePath,
        prompt_id: String,
        how: PromptSettled,
    },
    /// A queued subagent of the step's agent started running (BRUK-113). Its run was put in the
    /// step's transcript, where its start call was, with a [`StepTranscriptEntry::Subagent`].
    SubagentRunning {
        step_index: usize,
        node_path: NodePath,
        child_id: String,
    },
    /// A subagent of the step's agent did something: one of its replies, tool calls or notices,
    /// for its run in the step's transcript (BRUK-113).
    SubagentTranscriptAppended {
        step_index: usize,
        node_path: NodePath,
        /// The child's own id (`reviewer-1`).
        child_id: String,
        entry: StepTranscriptEntry,
    },
    /// A subagent the step's agent started has ended, with its report from Bruk's record of it.
    /// What it used is in the step's `StepFinished` too; this keeps it per subagent, and counts
    /// toward the step's totals while it runs.
    SubagentFinished {
        step_index: usize,
        node_path: NodePath,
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
    /// A step's status changed outside its execution, such as when its lane stopped on resume.
    StepStatusChanged {
        /// The step occupying a newly reserved row, when the run held before it started.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        planned: Option<PlannedStepSummary>,
        step_index: usize,
        node_path: NodePath,
        status: RunStepStatus,
        output_preview: String,
    },
    StepFinished {
        step_index: usize,
        node_path: NodePath,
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
    /// What a writing lane of a parallel block has changed in its copy of the run's files so far,
    /// from where its block started (BRUK-176), in place of what it had changed before; once the
    /// block joins, what it changed in the end.
    LaneDiffUpdated {
        /// The block's place in the workflow.
        block: NodePath,
        /// Its name.
        block_name: String,
        /// The lane's id.
        lane: String,
        diffs: Vec<DiffFileChange>,
    },
    ApprovalRequested {
        gate_id: String,
        step_index: usize,
        node_path: NodePath,
        step_title: String,
        prompt: String,
        branch_name: String,
        base_branch: String,
        diff_summary: Vec<ReviewFileStat>,
        /// The gate's own choices, which it offers in place of Approve and Request Changes
        /// (BRUK-171): [`RunControlHandle::resolve_gate`] takes only `GateDecision::Choice`
        /// with one of their ids, or Stop. Empty for a gate that offers those two.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<GateChoice>,
    },
    /// The run stopped before a step, as a step it will definitely reach uses an agent or model that
    /// can't be reached, or at an agent step that went quiet for the project's step timeout or
    /// found its agent signed out. Its [`RunnerEvent::RunFinished`] follows, frozen, needing
    /// sign-in or timed out. The report's `before` names the step, its place in the workflow
    /// included.
    RunHeld {
        report: Box<RunHoldReport>,
    },
    /// The run failed at a step that can run again (BRUK-250): a shell command, Open pull request
    /// or Comment on issue step whose failure no `on_failure:` took, or whose handler went on with
    /// `then: fail`. Its [`RunnerEvent::RunFinished`] follows, failed. Retry Step runs the step
    /// again from the report's `resume`.
    RunFailedAtStep {
        report: Box<RunRetryReport>,
    },
    /// A run that stopped before a step goes on from it, in its own checkout.
    RunResumed {
        step_index: usize,
        /// Where the step it goes on from is in the workflow; empty for a run an older Bruk held.
        node_path: NodePath,
        branch_name: String,
        /// It failed at that step, and Retry Step runs it again (BRUK-250).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        retried: bool,
    },
    RunFinished {
        /// The workflow reached execution after checkout and preflight.
        #[serde(default)]
        workflow_started: bool,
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

impl RunnerEvent {
    /// Where the step (or the loop) the event is about is in the workflow; `None` for an event
    /// about the whole run, or a secret problem found before any step.
    pub fn node_path(&self) -> Option<&NodePath> {
        match self {
            Self::StepStarted { node_path, .. }
            | Self::StepSkipped { node_path, .. }
            | Self::TranscriptAppended { node_path, .. }
            | Self::McpProblem { node_path, .. }
            | Self::McpServerFailed { node_path, .. }
            | Self::McpServersBlocked { node_path, .. }
            | Self::SessionOpenTimedOut { node_path, .. }
            | Self::StepResumed { node_path, .. }
            | Self::LoopWaiting { node_path, .. }
            | Self::LoopWaitOver { node_path }
            | Self::PermissionRequested { node_path, .. }
            | Self::PermissionSettled { node_path, .. }
            | Self::SubagentRunning { node_path, .. }
            | Self::SubagentTranscriptAppended { node_path, .. }
            | Self::SubagentFinished { node_path, .. }
            | Self::StepFinished { node_path, .. }
            | Self::StepStatusChanged { node_path, .. }
            | Self::ApprovalRequested { node_path, .. }
            | Self::RunResumed { node_path, .. } => Some(node_path),
            Self::SecretProblem { node_path, .. } => node_path.as_ref(),
            Self::RunHeld { report } => Some(&report.before.path),
            Self::RunFailedAtStep { report } => Some(&report.step.path),
            Self::RunStarted { .. }
            | Self::McpServersReady { .. }
            | Self::DiffUpdated { .. }
            | Self::LaneDiffUpdated { .. }
            | Self::RunFinished { .. } => None,
        }
    }

    /// The event as a run's history keeps it (BRUK-165): whole, transcripts and subagents'
    /// transcripts included, but for a [`RunnerEvent::DiffUpdated`] or
    /// [`RunnerEvent::LaneDiffUpdated`], whose files keep their paths and how many lines each
    /// gained and lost, without what changed in them. The run's saved view keeps its latest diff,
    /// which its worktree and diff base can always give again, and each lane's.
    pub fn for_history(&self) -> Cow<'_, Self> {
        match self {
            Self::DiffUpdated { diffs } => Cow::Owned(Self::DiffUpdated {
                diffs: diffs.iter().map(DiffFileChange::without_contents).collect(),
            }),
            Self::LaneDiffUpdated {
                block,
                block_name,
                lane,
                diffs,
            } => Cow::Owned(Self::LaneDiffUpdated {
                block: block.clone(),
                block_name: block_name.clone(),
                lane: lane.clone(),
                diffs: diffs.iter().map(DiffFileChange::without_contents).collect(),
            }),
            _ => Cow::Borrowed(self),
        }
    }

    /// The event as a run's history saves it ([`RunnerEvent::for_history`]), as JSON.
    pub fn to_history_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self.for_history().as_ref())
    }

    /// An event a run's history saved ([`RunnerEvent::to_history_json`]).
    pub fn from_history_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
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

impl WorkflowRunRequest {
    fn runtime_root(&self) -> PathBuf {
        self.runtime_root.clone().unwrap_or_else(|| {
            default_step_runtime_dir(&self.run_id, 0)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(std::env::temp_dir)
        })
    }
}

/// Executes a workflow synchronously on the calling thread, streaming [`RunnerEvent`]s to `tx`.
pub fn execute_workflow_blocking(
    request: WorkflowRunRequest,
    control: RunControlHandle,
    tx: mpsc::Sender<RunnerEvent>,
) -> RunOutcomeSummary {
    let started_at = Instant::now();
    let runtime_root = request.runtime_root();
    let _ = fs::create_dir_all(&runtime_root);
    // The workflow's graph, compiled once: what the run plans to run, and whether it can.
    let graph = WorkflowGraph::compile(&request.workflow, &request.catalog);
    let planned = planned_steps(&graph);
    let diagram = graph.diagram();
    let resume = request.resume.clone();

    // A run that would stop before its first step doesn't start: nothing is checked out and no
    // step runs, and it is held as it is (BRUK-105).
    if resume.is_none()
        && let Some(held) = hold_before_start(&request, &graph, &planned)
    {
        return finish_held_before_start(&request, &tx, planned, diagram, *held, None);
    }

    // A workflow its graph refuses (its composites use themselves, or a step's id isn't an
    // identifier or is another's), or whose shell steps would run untrusted text, fails before
    // anything is set up, and a run that should be isolated but can't get its worktree fails
    // before any step runs, rather than going ahead in the user's own checkout. A run that goes on
    // from where it stopped works in the checkout it had.
    let checkout = if let Some(problem) = graph.refusal() {
        Err(RunnerError::InvalidWorkflow(problem.clone()))
    } else if let Some(problem) =
        workflow_shell_step_problems(&request.workflow, Some(&request.catalog))
            .into_iter()
            .next()
    {
        Err(RunnerError::UnsafeShellStep(problem))
    } else {
        match prepare_checkout(&request, &runtime_root, &control) {
            Err(err @ RunnerError::PullRequestCheckout { attempts, .. }) => {
                // No step has run. Retrying must fetch again, even if a hook left a worktree.
                let held = preflight_hold(
                    &planned,
                    AgentStepRef {
                        step_id: String::new(),
                        title: "Pull request checkout".into(),
                        agent: StepAgent {
                            provider: request.default_provider.clone(),
                            model: None,
                        },
                    },
                    AgentHold {
                        needs_sign_in: false,
                        cause: err.to_string(),
                    },
                    Vec::new(),
                );
                return finish_held_before_start(
                    &request,
                    &tx,
                    planned,
                    diagram,
                    held,
                    Some(attempts),
                );
            }
            result => result,
        }
    };
    let PreparedCheckout {
        working_dir,
        branch_name,
        is_isolated_worktree,
        diff_base,
    } = match &checkout {
        Ok(prepared) => prepared.clone(),
        Err(_) => PreparedCheckout {
            working_dir: request.project_root.clone(),
            ..Default::default()
        },
    };
    if checkout.is_ok() && resume.is_none() {
        log::info!(
            "workflow.run.diff_base run_id={} commit={} snapshot={}",
            request.run_id,
            diff_base.commit.as_deref().unwrap_or("none"),
            diff_base.snapshot.as_deref().unwrap_or("none"),
        );
    }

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
            let step_index = resume
                .positions
                .first()
                .and_then(|p| p.step_index)
                .unwrap_or(resume.next_step_index);
            let node_path = resume
                .positions
                .first()
                .map(|position| position.node.clone())
                .unwrap_or_default();
            let retried = resume.retries_failed_step();
            let _ = tx.send(RunnerEvent::RunResumed {
                step_index,
                node_path: node_path.clone(),
                branch_name: branch_name.clone(),
                retried,
            });
            // The step it failed at runs again in its own row, after what it said the last time
            // (BRUK-250).
            if retried {
                let _ = tx.send(RunnerEvent::TranscriptAppended {
                    step_index,
                    node_path,
                    entry: StepTranscriptEntry::Notice {
                        message: RETRY_STEP_NOTICE.to_owned(),
                    },
                });
            }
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
                request.work_key.as_ref().map(|key| key.number),
            );
            let _ = tx.send(RunnerEvent::RunStarted {
                run_id: request.run_id.clone(),
                run_number: request.run_number,
                branch_name: branch_name.clone(),
                worktree_path: working_dir.clone(),
                is_isolated_worktree,
                steps: planned,
                diagram,
            });
        }
    }

    // The answers given at the gates the run waited at while it was held (BRUK-175).
    if let Some(resume) = &request.resume {
        for (gate_id, answer) in &resume.gate_answers {
            control.keep_gate_decision(gate_id, GateDecision::from(answer));
        }
    }
    // The PATH the run's shell steps and agents get, read once now rather than at every step:
    // asking the login shell takes a moment, and up to 10 seconds the first time (BRUK-225). A run
    // that can't start its steps doesn't ask.
    let command_path = if checkout.is_ok() {
        run_command_path(&request)
    } else {
        ResolvedCommandPath::default()
    };
    // The changes to the agents' settings nobody has kept or undone yet, each where its files are
    // (BRUK-154, BRUK-176).
    let pending_settings: BTreeMap<PathBuf, StepSettingsChange> = resume
        .iter()
        .flat_map(|resume| resume.pending_settings.iter().chain(&resume.other_settings))
        .map(|change| (change.dir_or(&working_dir).to_path_buf(), change.clone()))
        .collect();
    let mut run = GraphRun {
        env: StepEnv {
            request: &request,
            command_path: &command_path,
            control: control.clone(),
            tx: &tx,
            working_dir: working_dir.clone(),
            lane: None,
            branch_name: &branch_name,
            is_isolated_worktree,
            shared_working_dir: false,
            diff_base,
            secrets_cache: RunSecretsCache::new(),
            redactor: SecretRedactor::empty(),
            run_secrets: Vec::new(),
            usage: resume
                .as_ref()
                .map_or_else(RunUsageTotals::default, |r| RunUsageTotals {
                    tokens: r.total_tokens,
                    cost_micros: r.total_cost_micros,
                    cost_is_estimate: r.cost_is_estimate,
                    estimated_cost_micros: r.estimated_cost_micros,
                    cost_unreported: r.cost_unreported,
                }),
        },
        graph: &graph,
        runtime_root: runtime_root.clone(),
        writing: writing_lanes(&request, &graph),
        positions: Vec::new(),
        next_step_index: resume.as_ref().map_or(0, |r| r.next_step_index),
        pending_settings,
        settings_hold: None,
        last_step: None,
        waiting: Vec::new(),
        ended: Vec::new(),
        running: Vec::new(),
        held: Vec::new(),
        ending: None,
        windows: BTreeMap::new(),
        left_copies: resume
            .as_ref()
            .map(|r| r.lane_copies.clone())
            .unwrap_or_default(),
        retry: None,
    };

    // Start-of-run AST secret preflight (`9): resolve all required workflow secrets in one batch
    // before step 1 begins. Then the scheduler runs the graph, from its first step, or for a run
    // that goes on, from the positions it was held at, rendering with what its steps gave before.
    // A run held at a parallel block's join for a merge conflict (BRUK-176) goes on from there once
    // no conflict is left.
    let mut workflow_started = false;
    let result = checkout
        .and_then(|_| preflight_workflow_secrets(&mut run.env))
        .inspect(|()| {
            if request.pull_request.is_some() {
                steps::emit_live_diffs(&run.env);
            }
        })
        .and_then(|()| match resume.as_ref() {
            Some(resume) => {
                let (conflicts, positions): (Vec<RunPosition>, Vec<RunPosition>) = resume
                    .positions
                    .iter()
                    .cloned()
                    .partition(|position| position.conflict.is_some());
                let schedule = if positions.is_empty() && !conflicts.is_empty() {
                    Ok(Schedule::default())
                } else {
                    scheduler::resume(&graph, positions).map_err(RunnerError::Resume)
                };
                schedule.map(|schedule| (schedule, conflicts))
            }
            None => Ok((
                scheduler::start(&graph, starting_template(&request)),
                Vec::new(),
            )),
        })
        .and_then(|(schedule, conflicts)| {
            workflow_started = true;
            run.run(schedule, conflicts)
        });
    let steps_executed = run.next_step_index;
    let RunUsageTotals {
        tokens: total_tokens,
        cost_micros: total_cost_micros,
        cost_is_estimate,
        estimated_cost_micros,
        cost_unreported,
    } = run.env.usage;

    let earlier_ms = resume.as_ref().map_or(0, |r| r.elapsed_ms);
    let total_duration_ms = earlier_ms + started_at.elapsed().as_millis() as u64;
    let mut held = None;
    let (end, summary, error) = match result {
        Ok(()) => (
            RunStatusEvent::Succeeded,
            format!(
                "Completed '{}' ({} step{})",
                request.workflow.name,
                steps_executed,
                if steps_executed == 1 { "" } else { "s" }
            ),
            None,
        ),
        Err(RunnerError::Stopped) => (
            RunStatusEvent::Stopped,
            format!("Stopped '{}' by operator", request.workflow.name),
            None,
        ),
        Err(RunnerError::Held(at)) => {
            let end = RunStatusEvent::Held(at.held_as());
            let summary = held_summary(&at);
            held = Some(at);
            (end, summary, None)
        }
        Err(err) => {
            let msg = run.env.redactor.redact(&err.to_string());
            (
                RunStatusEvent::Failed,
                format!("Failed '{}': {msg}", request.workflow.name),
                Some(msg),
            )
        }
    };
    let status = end_status(&request, end);
    // The copies of the lanes whose changes weren't kept stay until the run ends (BRUK-176): then
    // they go once it succeeded, and once it failed or was stopped unless Settings › Advanced ›
    // Keep failed git worktrees keeps them. A held run keeps them to go on with.
    let copies = run.copies_left();
    let copies_go = match status {
        RunExecutionState::Succeeded => true,
        RunExecutionState::Failed | RunExecutionState::Stopped => !request.keep_failed_lane_copies,
        _ => false,
    };
    if copies_go && !copies.is_empty() {
        log::info!(
            "workflow.lane.copies_removed run_id={} count={}",
            request.run_id,
            copies.len()
        );
        lanes::remove_lane_copies(&copies);
    }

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
            merge_conflict,
        } = *at;
        log::info!(
            "workflow.run.held run_id={} state={status:?} before_step={} blocked_step={:?} provider={} model={:?}",
            request.run_id,
            before.index,
            blocked.step_id,
            blocked.agent.provider.as_str(),
            blocked.agent.model,
        );
        let (pending_settings, other_settings) = run.settings_to_keep();
        let resume = RunResume {
            working_dir: working_dir.clone(),
            branch_name: branch_name.clone(),
            is_isolated_worktree,
            diff_base_commit: run.env.diff_base.commit.clone(),
            diff_base_snapshot: run.env.diff_base.snapshot.clone(),
            positions: std::mem::take(&mut run.positions),
            next_step_index: run.next_step_index,
            total_tokens,
            total_cost_micros,
            cost_is_estimate,
            estimated_cost_micros,
            cost_unreported,
            elapsed_ms: total_duration_ms,
            held_at_step,
            pending_settings,
            // Those a gate didn't take yet, as it never opened again before this hold.
            gate_answers: control.kept_gate_answers(),
            other_settings,
            lane_copies: std::mem::take(&mut run.left_copies),
            failed_step: None,
        };
        let _ = tx.send(RunnerEvent::RunHeld {
            report: Box::new(RunHoldReport {
                checkout_attempts: None,
                before,
                blocked,
                hold,
                ahead,
                quiet,
                quiet_subagents,
                signed_out,
                moved,
                settings_changed,
                merge_conflict,
                resume: Some(resume),
            }),
        });
    }

    // A run that failed at a step that can run again keeps where that step started (BRUK-250),
    // for Retry Step to run it again in the same checkout, with what the steps before it gave.
    if status == RunExecutionState::Failed
        && let Some(position) = run.retry.take()
        && let Some(step) = graph
            .node_at(&position.node)
            .and_then(|node| graph.node(node).step())
        && let Some(failed_step) = RetryableStep::of(step)
    {
        log::info!(
            "workflow.run.retryable run_id={} step={:?} step_index={:?}",
            request.run_id,
            step.id(),
            position.step_index,
        );
        let (pending_settings, other_settings) = run.settings_to_keep();
        let report = RunRetryReport {
            step: HeldStep {
                index: position.step_index.unwrap_or_default(),
                title: step.name().to_owned(),
                path: position.node.clone(),
            },
            resume: RunResume {
                working_dir: working_dir.clone(),
                branch_name: branch_name.clone(),
                is_isolated_worktree,
                diff_base_commit: run.env.diff_base.commit.clone(),
                diff_base_snapshot: run.env.diff_base.snapshot.clone(),
                positions: vec![position],
                next_step_index: run.next_step_index,
                total_tokens,
                total_cost_micros,
                cost_is_estimate,
                estimated_cost_micros,
                cost_unreported,
                elapsed_ms: total_duration_ms,
                held_at_step: Some(RunStepStatus::Failed),
                pending_settings,
                gate_answers: BTreeMap::new(),
                other_settings,
                // The copies its lanes left go with the run's end, unless they stay as its
                // worktree does.
                lane_copies: if copies_go { Vec::new() } else { copies },
                failed_step: Some(failed_step),
            },
        };
        let _ = tx.send(RunnerEvent::RunFailedAtStep {
            report: Box::new(report),
        });
    }

    let _ = tx.send(RunnerEvent::RunFinished {
        workflow_started,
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

/// Why the run of `request` would stop before its first step, if it would: a step it will
/// definitely reach in `graph` uses an agent or model that can't be reached. Its first step is the
/// one it stops before.
fn hold_before_start(
    request: &WorkflowRunRequest,
    graph: &WorkflowGraph,
    planned: &[PlannedStepSummary],
) -> Option<Box<RunHeldAt>> {
    let ahead = definite_agent_steps_from_start(graph, agent_defaults(request));
    let (blocked, hold) = ahead.iter().find_map(|step| {
        request
            .access
            .hold_for(&step.agent)
            .map(|hold| (step.clone(), hold))
    })?;
    Some(Box::new(preflight_hold(planned, blocked, hold, ahead)))
}

fn preflight_hold(
    planned: &[PlannedStepSummary],
    blocked: AgentStepRef,
    hold: AgentHold,
    ahead: Vec<AgentStepRef>,
) -> RunHeldAt {
    let (title, path) = planned.first().map_or_else(
        || (blocked.title.clone(), NodePath::new()),
        |step| (step.title.clone(), step.node_path.clone()),
    );
    RunHeldAt {
        before: HeldStep {
            index: 0,
            title,
            path,
        },
        blocked,
        hold,
        ahead,
        quiet: None,
        quiet_subagents: Vec::new(),
        signed_out: false,
        moved: None,
        settings_changed: false,
        merge_conflict: None,
    }
}

/// The `PATH` `request`'s shell steps and agents get, as its project says, logged.
fn run_command_path(request: &WorkflowRunRequest) -> ResolvedCommandPath {
    let resolved = request.command_path.resolve();
    match &resolved.problem {
        Some(problem) => log::warn!(
            "workflow.run.login_shell_path_unread run_id={} error={:?}",
            request.run_id,
            problem.to_string(),
        ),
        None => log::info!(
            "workflow.run.command_path run_id={} from={}",
            request.run_id,
            if resolved.login_shell.is_some() {
                "login_shell"
            } else {
                "bruk"
            },
        ),
    }
    resolved
}

/// Ends the run of `request` before it starts, held as `held` says: its steps show as they
/// would have run, and nothing is checked out.
fn finish_held_before_start(
    request: &WorkflowRunRequest,
    tx: &mpsc::Sender<RunnerEvent>,
    planned: Vec<PlannedStepSummary>,
    diagram: WorkflowDiagram,
    held: RunHeldAt,
    checkout_attempts: Option<u16>,
) -> RunOutcomeSummary {
    let status = end_status(request, RunStatusEvent::Held(held.held_as()));
    let summary = if checkout_attempts.is_some() {
        held.hold.cause.clone()
    } else {
        held_summary(&held)
    };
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
        diagram,
    });
    let _ = tx.send(RunnerEvent::RunHeld {
        report: Box::new(RunHoldReport {
            checkout_attempts,
            before: held.before,
            blocked: held.blocked,
            hold: held.hold,
            ahead: held.ahead,
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: None,
            resume: None,
        }),
    });
    let _ = tx.send(RunnerEvent::RunFinished {
        workflow_started: false,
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
fn resumed_checkout(
    resume: &RunResume,
    scratch_index: PathBuf,
) -> Result<PreparedCheckout, String> {
    if !resume.working_dir.is_dir() {
        return Err(format!(
            "its working directory {} is gone",
            resume.working_dir.display()
        ));
    }
    Ok(PreparedCheckout {
        working_dir: resume.working_dir.clone(),
        branch_name: resume.branch_name.clone(),
        is_isolated_worktree: resume.is_isolated_worktree,
        diff_base: RunDiffBase {
            commit: resume.diff_base_commit.clone(),
            snapshot: resume.diff_base_snapshot.clone(),
            scratch_index,
        },
    })
}

/// The status of the run of `request` once it ended as `end` says: running until then, since it
/// started or went on from where it was held, it takes its end through the one function that
/// changes a run's status (BRUK-166), which logs it.
fn end_status(request: &WorkflowRunRequest, end: RunStatusEvent) -> RunExecutionState {
    let mut status = RunExecutionState::Running;
    // A running run takes every end, so nothing is refused here.
    let _ = status.change(end, format_args!("run_id={}", request.run_id));
    status
}

/// What a held run says it is: `"Frozen before step 'Review': Claude runs through the Claude
/// module, which is turned off in Settings › Modules"`, `"Timed out at step 'Implement':
/// Claude sent nothing for 30 minutes"` (naming the subagents it waited for, when they had gone
/// quiet too), `"Needs sign-in at step 'Implement': Claude isn't signed in"`, or `"Frozen at
/// step 'Review': Antigravity checked out commit 1a2b3c4 in place of main in a read-only step"`
/// (where the branch's name is in backticks).
fn held_summary(held: &RunHeldAt) -> String {
    // "Merge conflict: the lanes of parallel block 'Checks' changed src/app.ts (lint, test) in
    // ways that conflict" (BRUK-176).
    if held.merge_conflict.is_some() {
        return format!("{}: {}", held.state().label(), held.hold.cause);
    }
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

/// What a new run's steps render with to start with: its inputs, and the default of each input of
/// its workflow it wasn't given.
fn starting_template(request: &WorkflowRunRequest) -> TemplateContext {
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

/// A run going through its workflow's graph (BRUK-169): what every step runs with, where the run
/// is, kept on the run's own thread, and what it carries from one step to the next. The scheduler
/// says where it goes from each step ([`scheduler::advance`]) and settles the lanes of its parallel
/// blocks ([`scheduler::settle`]).
///
/// Each step runs on a thread of its own, several at once in a parallel block's lanes (BRUK-175):
/// at most [`WorkflowRunRequest::parallel_steps`] of them, besides the approval gates waiting for a
/// person, which take no slot. Steps waiting for a slot start in lane order: the order the workflow
/// lists them. Once the run is ending (it failed, was stopped, or is held), no step starts; a hold
/// waits for the steps that run to finish the step they're on, and holds the gates waiting for a
/// person at once.
struct GraphRun<'a> {
    /// What every step of the run runs with: each step a copy of it ([`StepEnv::fork`]).
    env: StepEnv<'a>,
    /// The graph the run's workflow compiled into.
    graph: &'a WorkflowGraph,
    /// The run's folder, where its writing lanes' copies of its files go (BRUK-176).
    runtime_root: PathBuf,
    /// The lanes of the graph's parallel blocks that change the run's files (BRUK-176), each by
    /// its block and its place: each works in a copy of the files its block works in.
    writing: BTreeSet<(RegionId, usize)>,
    /// Where a held run is held, to go on from: the steps that held it and the gates that waited
    /// as it was held, each to run again as the same step, then the steps it starts next, then the
    /// lanes that ended.
    positions: Vec<RunPosition>,
    /// The number the next step the run starts takes.
    next_step_index: usize,
    /// What agent steps changed in the agents' settings that nobody has kept or put back yet
    /// (BRUK-154), by the directory the changed files are in: the run's, or a writing lane's copy
    /// (BRUK-176). The run stops before the next agent step that works there, or in a copy of
    /// it, while there is one.
    pending_settings: BTreeMap<PathBuf, StepSettingsChange>,
    /// The directory whose change to the agents' settings holds the run, once one does.
    settings_hold: Option<PathBuf>,
    /// The number and place in the workflow of the step that ended last, or else started last,
    /// for what the run says as it goes on from it, in that step's transcript: with several steps
    /// running at once (BRUK-175), the one whose end the run goes on from.
    last_step: Option<(usize, NodePath)>,
    /// The steps the run starts next, as slots free up.
    waiting: Vec<Start>,
    /// The lanes of parallel blocks that ended, each waiting at its block's join.
    ended: Vec<RunPosition>,
    /// The steps that run.
    running: Vec<Running>,
    /// The positions of the steps that held the run, and of the gates that waited as it was held.
    held: Vec<RunPosition>,
    /// How the run ends once no step runs, once it is ending.
    ending: Option<RunEnding>,
    /// What the steps that say they don't change the run's files are checked against, by the
    /// directory they work in: the run's, or a writing lane's copy (BRUK-176).
    windows: BTreeMap<PathBuf, ReadOnlyWindow>,
    /// The copies of the run's files its writing lanes worked in that are still there (BRUK-176):
    /// a kept lane's goes once its changes are merged, and the others stay until the run ends,
    /// stopped lanes' among them.
    left_copies: Vec<PathBuf>,
    /// Where the step whose failure the run fails with was as it started, with its run-view row,
    /// once it fails with the failure of a step that can run again (BRUK-250): Retry Step runs it
    /// again from there.
    retry: Option<RunPosition>,
}

/// A step that runs, on a thread of its own (BRUK-175).
struct Running {
    index: usize,
    node: NodeId,
    position: RunPosition,
    /// An approval gate: waiting for a person, it takes no slot, and a hold coming doesn't wait
    /// for it.
    gate: bool,
    /// The directory it works in: the run's, or the copy of the writing lane it is in (BRUK-176).
    dir: PathBuf,
}

/// What a step's thread gives back once its step has ended.
struct Finished<'a> {
    index: usize,
    result: std::thread::Result<StepResult>,
    env: StepEnv<'a>,
}

/// How a run ends once none of its steps runs (BRUK-175). A stop outranks a failure, which
/// outranks a hold, which outranks the run's end.
enum RunEnding {
    Succeeded,
    Held(Box<RunHeldAt>),
    Failed(RunnerError),
    Stopped,
}

impl RunEnding {
    fn rank(&self) -> u8 {
        match self {
            Self::Succeeded => 0,
            Self::Held(_) => 1,
            Self::Failed(_) => 2,
            Self::Stopped => 3,
        }
    }
}

/// The run's check of the steps that say they don't change its files (BRUK-175): shell steps with
/// `writes: false`, and module steps whose type says it doesn't write. It opens as one of them
/// starts, with the working directory as it was then, and takes in every step that runs while it
/// is open, as any of them could have changed what changed. Once none of them runs, it checks:
/// what changed is put back, and the step whose end closed it fails, naming it, or for a checkout
/// moved in a way Bruk doesn't undo, holds the run, frozen.
struct ReadOnlyWindow {
    /// The working directory as it was when it opened; `None` outside a git repository, where
    /// nothing is checked.
    snapshot: Option<factory_modules::WorkspaceSnapshot>,
    /// The steps that ran while it was open, by number and name, in the order they started, each
    /// with whether it is a shell step.
    steps: Vec<(usize, String, bool)>,
    /// The numbers of those that still run.
    running: Vec<usize>,
}

impl<'a> GraphRun<'a> {
    /// Runs the run's steps from `schedule` on, as the scheduler gives them, each on a thread of
    /// its own, until the run ends, stops or is held. A held run keeps the positions it is held at.
    /// `conflicts` are the joins of parallel blocks a held run was held at for a merge conflict
    /// (BRUK-176): each goes on after its block once no conflict is left, or holds the run again.
    fn run(&mut self, schedule: Schedule, conflicts: Vec<RunPosition>) -> Result<(), RunnerError> {
        std::thread::scope(|scope| {
            let (done_tx, done_rx) = mpsc::channel::<Finished<'a>>();
            self.take(schedule);
            for position in conflicts {
                self.go_past_conflict(position);
            }
            loop {
                self.discard_unused_settings();
                if self.env.control.is_stopped() {
                    self.end_as(RunEnding::Stopped);
                }
                if self.ending.is_none() {
                    self.start_waiting(scope, &done_tx);
                }
                match &self.ending {
                    // A gate waiting for a person doesn't keep the run from being held: it stays
                    // open, a position the run goes on from, with its Inbox item. So does a step
                    // waiting for a person before its agent's session opens, which starts again.
                    // A step at work finishes the step it's on: only a wait for a person holds.
                    Some(RunEnding::Held(_)) => {
                        for step in &self.running {
                            self.env.control.hold_step(step.index);
                        }
                    }
                    Some(RunEnding::Failed(_)) => {
                        for step in &self.running {
                            self.env.control.stop_step(step.index);
                        }
                    }
                    _ => {}
                }
                if self.running.is_empty() {
                    return self.finish();
                }
                let finished = done_rx
                    .recv()
                    .expect("a running step's thread says when its step ends");
                self.step_ended(finished);
            }
        })
    }

    /// How the run ends, once none of its steps runs.
    fn finish(&mut self) -> Result<(), RunnerError> {
        match self.ending.take() {
            None if !self.ended.is_empty() => Err(RunnerError::Process(
                "a parallel block's lanes ended without joining".to_owned(),
            )),
            None | Some(RunEnding::Succeeded) => Ok(()),
            Some(RunEnding::Failed(error)) => Err(error),
            Some(RunEnding::Stopped) => Err(RunnerError::Stopped),
            Some(RunEnding::Held(at)) => {
                let mut positions = std::mem::take(&mut self.held);
                positions.extend(self.waiting.drain(..).map(|start| start.position));
                positions.append(&mut self.ended);
                self.positions = positions;
                Err(RunnerError::Held(at))
            }
        }
    }

    /// Ends the run as `ending` says once none of its steps runs, unless it is ending in a way that
    /// outranks it.
    fn end_as(&mut self, ending: RunEnding) {
        if self
            .ending
            .as_ref()
            .is_none_or(|now| ending.rank() > now.rank())
        {
            self.ending = Some(ending);
        }
    }

    /// Ends the run with `error`: stopped, held or failed, as it says.
    fn end_with(&mut self, error: RunnerError) {
        match error {
            RunnerError::Stopped => self.end_as(RunEnding::Stopped),
            RunnerError::Held(at) => self.end_as(RunEnding::Held(at)),
            error => self.end_as(RunEnding::Failed(error)),
        }
    }

    /// Takes where the run goes on, as the scheduler gives it: what it does on the way, the steps
    /// it starts next (each in a writing lane with its lane's copy of the run's files, BRUK-176)
    /// and the lanes that ended, then settles the run's parallel blocks. The joins it came back to
    /// from `on_merge_conflict:` steps (BRUK-177) go on after their blocks once no conflict is
    /// left, or hold the run; those it came back to from `pick:` steps (BRUK-178) bring the lane
    /// they named in, and go on after their blocks.
    fn take(&mut self, schedule: Schedule) {
        let Schedule {
            attempts,
            mut start,
            end,
            notices,
            skipped,
            ended,
            checked,
            picked,
        } = schedule;
        self.on_the_way(attempts, notices, skipped, end, &start);
        self.give_copies(&mut start);
        self.waiting.extend(start);
        self.ended.extend(ended);
        self.settle();
        for position in checked {
            self.go_past_conflict(position);
        }
        for pick in picked {
            self.keep_picked(pick);
        }
    }

    /// Does what the run does on its way somewhere: says `notices`, begins loop attempts (in the
    /// directory the steps of `start` in them work in), says which steps it skipped, and ends as
    /// `end` says, if it does.
    fn on_the_way(
        &mut self,
        attempts: Vec<AttemptStart>,
        notices: Vec<String>,
        skipped: Vec<Skip>,
        end: Option<Ending>,
        start: &[Start],
    ) {
        for notice in notices {
            self.notice_in_last_step(self.env.redactor.redact(&notice));
        }
        for attempt in attempts {
            let dir = start
                .iter()
                .find(|start| {
                    self.graph
                        .regions_around(start.node)
                        .contains(&attempt.region)
                })
                .map_or_else(
                    || self.env.working_dir.clone(),
                    |start| self.dir_of(&start.position),
                );
            if let Err(error) = self.begin_attempt(attempt, &dir) {
                self.end_with(error);
            }
        }
        for skip in skipped {
            self.skip_step(skip);
        }
        match end {
            Some(Ending::Succeeded) => self.end_as(RunEnding::Succeeded),
            Some(Ending::Failed(error)) => self.end_with(error),
            // Only the failure the run ends with leaves somewhere to run again from.
            Some(Ending::FailedAt(error, at)) => {
                if !matches!(self.ending, Some(RunEnding::Failed(_) | RunEnding::Stopped)) {
                    self.retry = Some(*at);
                }
                self.end_with(error);
            }
            None => {}
        }
    }

    /// Settles the run's parallel blocks ([`scheduler::settle`]): stops the steps of the lanes
    /// another lane's end stops, and goes on from each block whose lanes have all ended.
    fn settle(&mut self) {
        // A sibling may have won or failed while the run was held. Save its progress and
        // settle on resume, before any held or waiting step starts again.
        if matches!(self.ending, Some(RunEnding::Held(_))) {
            return;
        }
        let running: Vec<NodeId> = self.running.iter().map(|step| step.node).collect();
        let graph = self.graph;
        let mut ended = std::mem::take(&mut self.ended);
        let mut waiting = std::mem::take(&mut self.waiting);
        let settled = scheduler::settle(
            graph,
            &mut ended,
            &mut waiting,
            &running,
            &mut |block, lanes, kept| self.merge_lanes(block, lanes, kept),
        );
        self.ended = ended;
        self.waiting = waiting;
        for (index, node) in settled.stopped_waiting {
            if is_gate(graph, node) {
                let gate_id = approval_gate_id(&self.env.request.run_id, index);
                self.env.control.forget_gate_decision(&gate_id);
            }
            self.step_stopped(index, node);
        }
        for node in settled.stop {
            for step in self.running.iter().filter(|step| step.node == node) {
                log::info!(
                    "workflow.lane.stop run_id={} step_index={} node={}",
                    self.env.request.run_id,
                    step.index,
                    step.position.node,
                );
                self.env.control.stop_step(step.index);
            }
        }
        let mut checked = Vec::new();
        let mut picked = Vec::new();
        for joined in settled.joined {
            let Schedule {
                attempts,
                notices,
                skipped,
                end,
                checked: done,
                picked: chosen,
                ..
            } = joined;
            self.on_the_way(attempts, notices, skipped, end, &[]);
            checked.extend(done);
            picked.extend(chosen);
        }
        for position in settled.held {
            if let Some(conflict) = position.conflict.clone() {
                self.hold_at_conflict(position, conflict);
            }
        }
        for position in checked {
            self.go_past_conflict(position);
        }
        for pick in picked {
            self.keep_picked(pick);
        }
    }

    /// Starts the steps waiting to start, in lane order, while slots are free: approval gates
    /// take none.
    fn start_waiting<'scope>(
        &mut self,
        scope: &'scope std::thread::Scope<'scope, '_>,
        done_tx: &mpsc::Sender<Finished<'a>>,
    ) where
        'a: 'scope,
    {
        let slots = self.env.request.parallel_steps.max(1);
        while self.ending.is_none() {
            self.waiting.sort_by_key(|start| start.node);
            let graph = self.graph;
            let busy = self.running.iter().filter(|step| !step.gate).count();
            let Some(at) = self
                .waiting
                .iter()
                .position(|start| is_gate(graph, start.node) || busy < slots)
            else {
                break;
            };
            let start = self.waiting.remove(at);
            self.start(scope, done_tx, start);
        }
    }

    /// Starts the step at `start` on a thread of its own, or stops or holds the run. It starts only
    /// when every step the run will definitely reach from it can run, and an agent step only once
    /// nothing waits for a change to the agents' settings to be kept or undone. A step that ran
    /// when the run was held (an approval gate waiting for a person, or a step that held it) runs
    /// again as the same step; any other takes the run's next number. Its events name it by its
    /// number and by its place in the workflow.
    fn start<'scope>(
        &mut self,
        scope: &'scope std::thread::Scope<'scope, '_>,
        done_tx: &mpsc::Sender<Finished<'a>>,
        start: Start,
    ) where
        'a: 'scope,
    {
        let Start { node, mut position } = start;
        let graph = self.graph;
        let step = graph
            .node(node)
            .step()
            .expect("the scheduler starts only steps");
        match step {
            // A composite the catalog doesn't have stays a step of its own, which fails the run.
            WorkflowNodeDef::Composite(composite) => {
                let end = StepEnd::Failed(RunnerError::CompositeNotFound(composite.uses.clone()));
                self.take(scheduler::advance(graph, position, end));
                return;
            }
            WorkflowNodeDef::Loop(_)
            | WorkflowNodeDef::Branch(_)
            | WorkflowNodeDef::Parallel(_) => {
                unreachable!(
                    "a loop, branch or parallel block is a region of its graph, never a step"
                )
            }
            _ => {}
        }
        let index = position.step_index.unwrap_or(self.next_step_index);
        if let Some(hold) = self
            .hold_before_step(node, step, index)
            .or_else(|| self.hold_for_settings(node, step, &position, index))
        {
            // In a parallel block a sibling can use the next row while held, or cancel this
            // step on resume. Reserve the held step's row before either happens.
            if position.step_index.is_none() && !graph.lanes_around(node).is_empty() {
                position.step_index = Some(index);
                self.next_step_index += 1;
                let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
                    step_index: index,
                    node_path: position.node.clone(),
                    planned: Some(planned_step(&position.node, step)),
                    status: RunStepStatus::Queued,
                    output_preview: String::new(),
                });
            }
            self.waiting.push(Start { node, position });
            self.end_as(RunEnding::Held(hold));
            return;
        }
        position.step_index = None;
        self.next_step_index = self.next_step_index.max(index + 1);
        let path = graph.node(node).path.clone();
        self.last_step = Some((index, path.clone()));
        let (attempt, max_attempts) = match graph.attempt_loop(node) {
            Some(region) => (
                position.loops.last().map(|attempt| attempt.attempt),
                Some(loop_max_attempts(graph, region)),
            ),
            None => (None, None),
        };
        let gate = matches!(step, WorkflowNodeDef::ApprovalGate(_));
        let dir = self.dir_of(&position);
        if !gate {
            self.open_window(step, index, &dir);
        }
        let mut env = self.env.fork(self.env.control.for_step(index));
        // A read-only lane shares its parent's directory, even inside a writing lane's copy.
        env.shared_working_dir = graph
            .lanes_around(node)
            .last()
            .is_some_and(|lane| !self.writing.contains(lane));
        // A step in a writing lane works in its lane's copy, and its live diff is the lane's
        // (BRUK-176).
        if let Some(copy) = position.copies.last() {
            env.working_dir = copy.dir.clone();
            env.diff_base.scratch_index = self.scratch(&copy.dir, "diff-index");
            env.lane = Some(LaneScope {
                block: copy.block.clone(),
                block_name: self.block_name(&copy.block),
                lane: copy.lane.clone(),
                start: copy.start.clone(),
            });
        }
        // A gate in a `join: pick` block's `pick:` steps written `choices: lanes` offers the
        // block's lanes that succeeded (BRUK-178).
        let lane_gate = match step {
            WorkflowNodeDef::ApprovalGate(gate) if gate.choices.is_lanes() => {
                Some(WorkflowNodeDef::ApprovalGate(ApprovalGateStepDef {
                    choices: GateChoices::Listed(self.lane_choices(&position)),
                    ..gate.clone()
                }))
            }
            _ => None,
        };
        let template = position.scope().clone();
        let done_tx = done_tx.clone();
        scope.spawn(move || {
            let step = lane_gate.as_ref().unwrap_or(step);
            let input = StepInput {
                index,
                path,
                attempt,
                max_attempts,
                template: &template,
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_step(step, &mut env, &input)
            }));
            let _ = done_tx.send(Finished { index, result, env });
        });
        self.running.push(Running {
            index,
            node,
            position,
            gate,
            dir,
        });
        self.clear_secrets_at_gates();
    }

    /// Takes how the step a thread ran ended: what it found back into the run's environment, then
    /// where the run goes from it. A step of a lane another lane's end stopped is done with, as is
    /// any step once the run fails or is stopped. A step that holds the run keeps its position, to
    /// run again as the same step.
    fn step_ended(&mut self, finished: Finished<'a>) {
        let Finished { index, result, env } = finished;
        self.env.control.end_step(index);
        let at = self
            .running
            .iter()
            .position(|step| step.index == index)
            .expect("a step that ended was running");
        let Running {
            node,
            mut position,
            dir,
            ..
        } = self.running.remove(at);
        let stopped = env.control.is_stopped();
        self.env.absorb(env);
        let StepResult {
            outcome,
            settings_change,
        } = match result {
            Ok(result) => result,
            // A step that panicked stops the run's other steps, and the run goes on panicking.
            Err(panic) => {
                self.env.control.stop();
                std::panic::resume_unwind(panic);
            }
        };
        if let Some(mut change) = settings_change {
            // One made in a writing lane's copy names the lane, and its Keep and Undo act there
            // (BRUK-176).
            if let Some(copy) = position.copies.last() {
                change.lane = Some(copy.lane.clone());
                change.dir = Some(copy.dir.clone());
            }
            self.keep_settings_change(change, dir.clone());
        }
        let outcome = self.close_window(index, node, &dir, outcome);
        // What the run says as it goes on from here goes in this step's transcript.
        self.last_step = Some((index, self.graph.node(node).path.clone()));
        let done_with = matches!(self.ending, Some(RunEnding::Failed(_) | RunEnding::Stopped))
            || (stopped && scheduler::in_stopped_lane(self.graph, &self.ended, node));
        if done_with {
            // A step its lane's stop ended (BRUK-175) says so itself, as the run goes on.
            if matches!(outcome, Err(RunnerError::Stopped)) {
                self.step_stopped(index, node);
            }
            self.settle();
            self.clear_secrets_at_gates();
            return;
        }
        match outcome {
            Ok(StepOutput { capture, outputs }) => {
                let end = StepEnd::Done { capture, outputs };
                self.take(scheduler::advance(self.graph, position, end));
            }
            // Going on runs the step again (or starts it, when it held the run before its agent
            // started), as the same step of the run view. A step that holds the run at itself (an
            // agent step that timed out, found its agent signed out, moved its checkout or found
            // its module turned off) doesn't know what comes after it: the agent steps the run will
            // definitely reach are its own, then those after it.
            Err(RunnerError::Held(mut at)) => {
                at.ahead = self.agent_steps_ahead(node);
                if self.graph.lanes_around(node).is_empty() && index + 1 == self.next_step_index {
                    self.next_step_index = index;
                } else {
                    position.step_index = Some(index);
                }
                self.held.push(position);
                self.end_as(RunEnding::Held(at));
            }
            // A gate waiting for a person as the run was held waits again once it goes on.
            Err(RunnerError::HeldAtGate) => {
                position.step_index = Some(index);
                self.held.push(position);
            }
            Err(RunnerError::Stopped) => self.end_as(RunEnding::Stopped),
            // A shell command, Open pull request or Comment on issue step can run again, in the
            // same row, should the run fail with its failure (BRUK-250).
            Err(error) => {
                let retryable = self
                    .graph
                    .node(node)
                    .step()
                    .and_then(RetryableStep::of)
                    .is_some();
                let end = if retryable {
                    StepEnd::Retryable { error, row: index }
                } else {
                    StepEnd::Failed(error)
                };
                self.take(scheduler::advance(self.graph, position, end));
            }
        }
        self.clear_secrets_at_gates();
    }

    fn step_stopped(&self, index: usize, node: NodeId) {
        let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
            planned: None,
            step_index: index,
            node_path: self.graph.node(node).path.clone(),
            status: RunStepStatus::Stopped,
            output_preview: String::new(),
        });
    }

    /// Clears the run's secrets once every step that runs is an approval gate waiting for a
    /// person, and only then (BRUK-175): steps running beside a gate still need theirs.
    fn clear_secrets_at_gates(&mut self) {
        if !self.running.is_empty() && self.running.iter().all(|step| step.gate) {
            self.env.secrets_cache.clear_and_zeroize();
        }
    }

    /// Opens the read-only check of `dir`, the directory `step`, numbered `index`, works in, as
    /// the step starts, if it says it doesn't change the run's files and none is open there; takes
    /// the step into the one that is open. Each writing lane's copy has its own (BRUK-176).
    fn open_window(&mut self, step: &WorkflowNodeDef, index: usize, dir: &Path) {
        let shell = matches!(step, WorkflowNodeDef::ShellCommand(_));
        if let Some(window) = self.windows.get_mut(dir) {
            window.steps.push((index, step.name().to_owned(), shell));
            window.running.push(index);
            return;
        }
        if !self.says_it_doesnt_write(step) {
            return;
        }
        let snapshot = factory_modules::workspace_snapshot(dir).ok();
        let mut steps = Vec::new();
        let mut running = Vec::new();
        for other in self
            .running
            .iter()
            .filter(|other| !other.gate && other.dir == dir)
        {
            if let Some(other_step) = self.graph.node(other.node).step() {
                steps.push((
                    other.index,
                    other_step.name().to_owned(),
                    matches!(other_step, WorkflowNodeDef::ShellCommand(_)),
                ));
                running.push(other.index);
            }
        }
        steps.push((index, step.name().to_owned(), shell));
        running.push(index);
        self.windows.insert(
            dir.to_path_buf(),
            ReadOnlyWindow {
                snapshot,
                steps,
                running,
            },
        );
    }

    /// Whether `step` says it doesn't change the run's files: a shell step with `writes: false`,
    /// or a module step whose type says so.
    fn says_it_doesnt_write(&self, step: &WorkflowNodeDef) -> bool {
        match step {
            WorkflowNodeDef::ShellCommand(step) => !step.writes(),
            WorkflowNodeDef::ModuleStep(step) => {
                self.env.request.agent_modules.step_type_writes(&step.uses) == Some(false)
            }
            _ => false,
        }
    }

    /// Takes the step numbered `index`, at `node`, which ended as `outcome` says, out of the run's
    /// read-only check, and checks once none of its steps runs: what changed is put back, and the
    /// step fails, saying so, or holds the run, frozen, when the checkout moved in a way Bruk
    /// doesn't undo.
    fn close_window(
        &mut self,
        index: usize,
        node: NodeId,
        dir: &Path,
        outcome: Result<StepOutput, RunnerError>,
    ) -> Result<StepOutput, RunnerError> {
        let Some(window) = self.windows.get_mut(dir) else {
            return outcome;
        };
        window.running.retain(|&running| running != index);
        // A step waiting for a person before its agent's session opens does nothing meanwhile,
        // and doesn't keep the check waiting (BRUK-175): it isn't one of the steps that ran.
        let control = &self.env.control;
        let waiting: Vec<usize> = window
            .running
            .iter()
            .copied()
            .filter(|&running| control.waits_for_person(running))
            .collect();
        if waiting.len() == window.running.len() {
            window.running.clear();
            window.steps.retain(|(step, _, _)| !waiting.contains(step));
        }
        if !window.running.is_empty() {
            return outcome;
        }
        let Some(window) = self.windows.remove(dir) else {
            return outcome;
        };
        let Some(snapshot) = window.snapshot else {
            return outcome;
        };
        let check = factory_modules::check_read_only(&snapshot).unwrap_or_else(|error| {
            factory_modules::ReadOnlyCheck {
                error: Some(error),
                ..factory_modules::ReadOnlyCheck::default()
            }
        });
        if check.is_clean() {
            return outcome;
        }
        let graph_node = self.graph.node(node);
        let path = graph_node.path.clone();
        let (step_id, title) = graph_node
            .step()
            .map_or((String::new(), String::new()), |step| {
                (step.id().to_owned(), step.name().to_owned())
            });
        let steps: Vec<(String, bool)> = window
            .steps
            .iter()
            .map(|(_, name, shell)| (name.clone(), *shell))
            .collect();
        let reason = self.env.redactor.redact(&read_only_failure(&steps, &check));
        log::warn!(
            "workflow.step.wrote_read_only run_id={} step_index={index} steps={:?} changed={:?} head_moved={:?}",
            self.env.request.run_id,
            window.steps,
            check.changed,
            check.head_moved,
        );
        let _ = self.env.tx.send(RunnerEvent::TranscriptAppended {
            step_index: index,
            node_path: path.clone(),
            entry: StepTranscriptEntry::Notice {
                message: reason.clone(),
            },
        });
        if let Some(moved) = check.head_moved.clone() {
            let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
                planned: None,
                step_index: index,
                node_path: path.clone(),
                status: RunStepStatus::Failed,
                output_preview: reason.clone(),
            });
            return Err(RunnerError::Held(Box::new(RunHeldAt {
                before: HeldStep {
                    index,
                    title: title.clone(),
                    path,
                },
                blocked: AgentStepRef {
                    step_id,
                    title,
                    agent: StepAgent {
                        provider: self.env.request.default_provider.clone(),
                        model: None,
                    },
                },
                hold: AgentHold {
                    needs_sign_in: false,
                    cause: reason,
                },
                ahead: Vec::new(),
                quiet: None,
                quiet_subagents: Vec::new(),
                signed_out: false,
                moved: Some(moved),
                settings_changed: false,
                merge_conflict: None,
            })));
        }
        match outcome {
            Ok(_) => {
                let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
                    planned: None,
                    step_index: index,
                    node_path: path,
                    status: RunStepStatus::Failed,
                    output_preview: reason.clone(),
                });
                Err(RunnerError::Process(reason))
            }
            Err(error) => Err(error),
        }
    }

    /// The choices a gate written `choices: lanes` offers at `position`, in the `pick:` steps of
    /// the innermost `join: pick` parallel block it is in (BRUK-178): one for each of the block's
    /// lanes that succeeded, in lane order, by the lane's id, labelled `Keep <lane>`, with the files
    /// it changed, as its `diff` has them, each with how many lines it gained and lost.
    fn lane_choices(&self, position: &RunPosition) -> Vec<GateChoice> {
        let Some(pick) = position.picking.last() else {
            return Vec::new();
        };
        let block = pick.block.id().unwrap_or_default();
        let outputs = &position.scope().step_outputs;
        pick.lanes
            .iter()
            .map(|lane| {
                let diff = outputs
                    .get(&format!("{block}.{LANES_OUTPUT}.{lane}.diff"))
                    .map_or("", String::as_str);
                let mut files: Vec<DiffFileChange> = parse_unified_diff(diff)
                    .iter()
                    .map(DiffFileChange::without_contents)
                    .collect();
                self.env.redactor.redact_diffs(&mut files);
                GateChoice {
                    id: lane.clone(),
                    label: format!("Keep {lane}"),
                    files,
                }
            })
            .collect()
    }

    /// The directory the step at `position` works in: the copy of the innermost writing lane it is
    /// in (BRUK-176), else the run's.
    fn dir_of(&self, position: &RunPosition) -> PathBuf {
        position
            .copies
            .last()
            .map_or_else(|| self.env.working_dir.clone(), |copy| copy.dir.clone())
    }

    /// Where the run keeps the scratch file `what` (`diff-index`) for the directory `dir`, in its
    /// folder.
    fn scratch(&self, dir: &Path, what: &str) -> PathBuf {
        let name = dir
            .file_name()
            .map_or_else(|| "run".into(), |name| name.to_string_lossy());
        self.runtime_root.join(format!("{name}.{what}"))
    }

    /// The name of the parallel block at `block`, as the workflow has it.
    fn block_name(&self, block: &NodePath) -> String {
        self.graph
            .node_at(block)
            .and_then(|node| match self.graph.node(node).kind {
                NodeKind::Fork(region) | NodeKind::Join(region) => self.graph.parallel_def(region),
                _ => None,
            })
            .map_or_else(|| block.to_string(), |def| def.name.clone())
    }

    /// Where the copy for lane `lane` of the parallel block `block` (by id) goes, in the run's
    /// folder beside its worktree: `lane-<block>-<lane>`, or `-2`, `-3`, … after it once that's
    /// taken by a copy the run keeps.
    fn copy_dir(&self, block: &str, lane: &str) -> PathBuf {
        let wanted = format!("{LANE_COPY_PREFIX}{block}-{lane}");
        std::iter::once(wanted.clone())
            .chain((2..).map(|n| format!("{wanted}-{n}")))
            .map(|name| self.runtime_root.join(name))
            .find(|dir| !dir.exists())
            .expect("some name is free")
    }

    /// Gives each step of `start` in a writing lane of a parallel block the lane's copy of the
    /// run's files, when its position has none yet (BRUK-176): made of the directory the block
    /// works in, as it starts. The lanes of a block start together, from one tree of it, and the
    /// steps of the lanes of a block inside a writing lane share that lane's copy. A block whose
    /// lanes can't get theirs (outside git, say) fails the run before any of its steps start,
    /// saying why.
    fn give_copies(&mut self, start: &mut Vec<Start>) {
        let graph = self.graph;
        let mut made: Vec<(PathBuf, LaneCopy)> = Vec::new();
        let mut trees: BTreeMap<(NodePath, PathBuf), String> = BTreeMap::new();
        let mut failed = None;
        'starts: for item in start.iter_mut() {
            for (block, lane) in graph.lanes_around(item.node) {
                if !self.writing.contains(&(block, lane)) {
                    continue;
                }
                let Some(def) = graph.parallel_def(block) else {
                    continue;
                };
                let Some(lane_id) = def.lanes.get(lane).map(|lane| lane.id.clone()) else {
                    continue;
                };
                let block_path = graph.region(block).path.clone();
                let has = |copy: &LaneCopy| copy.block == block_path && copy.lane == lane_id;
                if item.position.copies.iter().any(has) {
                    continue;
                }
                let parent = self.dir_of(&item.position);
                if let Some((_, copy)) = made.iter().find(|(of, copy)| *of == parent && has(copy)) {
                    item.position.copies.push(copy.clone());
                    continue;
                }
                let key = (block_path.clone(), parent.clone());
                let tree = match trees.get(&key) {
                    Some(tree) => tree.clone(),
                    None => {
                        let taken = match lanes::needs_git(&parent) {
                            Some(why) => Err(format!(
                                "parallel block '{}' has lanes that change files, which each work in a copy of the run's files, and that takes git: {why}",
                                def.name
                            )),
                            None => lanes::tree_of(&parent, &self.scratch(&parent, "start-index"), &[])
                                .map_err(|err| format!(
                                    "parallel block '{}' couldn't take the run's files as they are for its lanes: {err}",
                                    def.name
                                )),
                        };
                        match taken {
                            Ok(tree) => {
                                trees.insert(key, tree.clone());
                                tree
                            }
                            Err(reason) => {
                                failed = Some((block, reason));
                                break 'starts;
                            }
                        }
                    }
                };
                let at = self.copy_dir(&def.id, &lane_id);
                let scratch = self.scratch(&at, "index");
                match lanes::make_copy(&parent, &at, &tree, &block_path, &lane_id, &scratch) {
                    Ok(copy) => {
                        log::info!(
                            "workflow.lane.copy_made run_id={} block={block_path} lane={lane_id} dir={} checked_out={} links={}",
                            self.env.request.run_id,
                            copy.dir.display(),
                            copy.checked_out,
                            copy.links.len(),
                        );
                        if !self.left_copies.contains(&copy.dir) {
                            self.left_copies.push(copy.dir.clone());
                        }
                        made.push((parent, copy.clone()));
                        item.position.copies.push(copy);
                    }
                    Err(err) => {
                        failed = Some((
                            block,
                            format!(
                                "couldn't make a copy of the run's files for lane '{lane_id}' of parallel block '{}': {err}",
                                def.name
                            ),
                        ));
                        break 'starts;
                    }
                }
            }
        }
        if let Some((block, reason)) = failed {
            log::warn!(
                "workflow.lane.copy_failed run_id={} block={} reason={reason}",
                self.env.request.run_id,
                graph.region(block).path,
            );
            start.retain(|item| graph.lane_of(item.node, block).is_none());
            self.end_with(RunnerError::Process(reason));
        }
    }

    /// Brings in the changes of the lanes of the parallel block of `block` that its join keeps
    /// (`kept`, by place), its lanes having ended (`lanes`, in lane order), as [`scheduler::settle`]
    /// asks (BRUK-176): takes what each writing lane changed in its copy, which the Diff tab keeps
    /// showing, merges the kept lanes' changes into the directory the block works in, in lane
    /// order, and lets their copies go. A kept lane's change to the agents' settings that nobody
    /// has kept or undone comes along, to hold the run before its next agent step after the
    /// block; a lane that isn't kept brings nothing in, and its copy stays until the run ends.
    /// Under `join: pick` (BRUK-178) no lane is kept yet: the lanes that succeeded keep their copies
    /// and their changes to the agents' settings until the block's `pick:` steps name one
    /// ([`Self::keep_picked`]).
    fn merge_lanes(&mut self, block: RegionId, lanes: &[RunPosition], kept: &[usize]) -> LaneMerge {
        let graph = self.graph;
        let mut merge = LaneMerge::default();
        let Some(def) = graph.parallel_def(block) else {
            return merge;
        };
        let block_path = graph.region(block).path.clone();
        let parent = lanes
            .first()
            .and_then(|position| {
                position
                    .copies
                    .iter()
                    .rfind(|copy| copy.block != block_path)
                    .map(|copy| copy.dir.clone())
            })
            .unwrap_or_else(|| self.env.working_dir.clone());
        let mut taken = Vec::new();
        for (at, (lane, position)) in def.lanes.iter().zip(lanes).enumerate() {
            let publish_diff = |diffs| {
                let _ = self.env.tx.send(RunnerEvent::LaneDiffUpdated {
                    block: block_path.clone(),
                    block_name: def.name.clone(),
                    lane: lane.id.clone(),
                    diffs,
                });
            };
            let copy = position
                .copies
                .last()
                .filter(|copy| copy.block == block_path && copy.lane == lane.id)
                .cloned();
            let Some(copy) = copy else {
                if position
                    .lane_end
                    .as_ref()
                    .is_some_and(|end| end.status == LaneStatus::Stopped)
                {
                    // Discard any live diff published while the stopped lane was running.
                    publish_diff(Vec::new());
                }
                merge.changes.push(lanes::NO_CHANGES.to_owned());
                merge.diffs.push(String::new());
                taken.push(None);
                continue;
            };
            let changes = lanes::tree_of(&copy.dir, &self.scratch(&copy.dir, "index"), &copy.links)
                .and_then(|tree| {
                    lanes::changes_between(&copy.dir, &copy.start, &tree)
                        .map(|changes| (tree, changes))
                });
            match changes {
                Ok((tree, changes)) => {
                    let mut files = changes.files.clone();
                    self.env.redactor.redact_diffs(&mut files);
                    publish_diff(files);
                    merge.changes.push(changes.summary.clone());
                    merge.diffs.push(changes.diff.clone());
                    taken.push(Some((copy, tree, changes)));
                }
                Err(err) => {
                    log::warn!(
                        "workflow.lane.changes_failed run_id={} block={block_path} lane={} err={err}",
                        self.env.request.run_id,
                        lane.id,
                    );
                    if kept.contains(&at) {
                        merge.error.get_or_insert(format!(
                            "couldn't take what lane '{}' changed: {err}",
                            lane.id
                        ));
                    }
                    merge.changes.push(lanes::NO_CHANGES.to_owned());
                    merge.diffs.push(String::new());
                    self.pending_settings.remove(&copy.dir);
                    taken.push(None);
                }
            }
        }
        let keeps: Vec<lanes::KeptLane<'_>> = kept
            .iter()
            .filter_map(|&at| {
                let (copy, tree, changes) = taken.get(at)?.as_ref()?;
                Some(lanes::KeptLane {
                    lane: &copy.lane,
                    tree,
                    paths: &changes.paths,
                })
            })
            .collect();
        let start = kept.iter().find_map(|&at| {
            taken
                .get(at)?
                .as_ref()
                .map(|(copy, _, _)| copy.start.clone())
        });
        if merge.error.is_none()
            && let Some(start) = start
        {
            let merged = lanes::merge_into(
                &parent,
                &start,
                &keeps,
                &def.name,
                &self.scratch(&parent, "merge-index"),
                &self.runtime_root.join("merge-files"),
            );
            match merged {
                Ok(conflict) => merge.conflict = conflict,
                Err(err) => merge.error = Some(err),
            }
        }
        log::info!(
            "workflow.lane.joined run_id={} block={block_path} kept={:?} conflict={} error={:?}",
            self.env.request.run_id,
            keeps.iter().map(|lane| lane.lane).collect::<Vec<_>>(),
            merge.conflict.is_some(),
            merge.error,
        );
        drop(keeps);
        let merged_in = merge.error.is_none();
        let picks = def.join == JoinMode::Pick;
        for (at, entry) in taken.into_iter().enumerate() {
            let Some((copy, _, _)) = entry else {
                continue;
            };
            let succeeded = lanes[at]
                .lane_end
                .as_ref()
                .is_some_and(|end| end.status == LaneStatus::Ok);
            if picks && succeeded {
                continue;
            }
            let change = self.pending_settings.remove(&copy.dir);
            if merged_in && kept.contains(&at) {
                if let Some(mut change) = change {
                    change.dir = (parent != self.env.working_dir).then(|| parent.clone());
                    self.keep_settings_change(change, parent.clone());
                }
                lanes::remove_copy(&copy.dir);
                self.left_copies.retain(|dir| *dir != copy.dir);
            }
        }
        merge
    }

    /// Brings in the changes of the lane a `join: pick` parallel block's `pick:` steps named
    /// (BRUK-178), at the block's join (`position`): merges what it changed in its copy into the
    /// directory the block works in and lets its copy go, its change to the agents' settings that
    /// nobody has kept or undone coming along, as a kept lane's does. A lane that changed nothing
    /// brings nothing. The other lanes bring nothing in: their changes to the agents' settings go,
    /// and their copies stay until the run ends. Then the run goes on after the block
    /// ([`scheduler::past_pick`]), fails it when the changes couldn't be brought in, or is held
    /// there when they conflict with what the `pick:` steps changed.
    fn keep_picked(&mut self, picked: Picked) {
        let Picked {
            mut position,
            pick,
            lane,
        } = picked;
        let parent = self.dir_of(&position);
        let block_name = self.block_name(&pick.block);
        let mut conflict = None;
        let mut error = None;
        for copy in &pick.copies {
            if copy.lane != lane {
                self.pending_settings.remove(&copy.dir);
                continue;
            }
            let merged = lanes::tree_of(&copy.dir, &self.scratch(&copy.dir, "index"), &copy.links)
                .and_then(|tree| {
                    let changes = lanes::changes_between(&copy.dir, &copy.start, &tree)?;
                    let kept = lanes::KeptLane {
                        lane: &copy.lane,
                        tree: &tree,
                        paths: &changes.paths,
                    };
                    lanes::merge_into(
                        &parent,
                        &copy.start,
                        &[kept],
                        &block_name,
                        &self.scratch(&parent, "merge-index"),
                        &self.runtime_root.join("merge-files"),
                    )
                });
            let change = self.pending_settings.remove(&copy.dir);
            match merged {
                Ok(found) => {
                    conflict = found;
                    if let Some(mut change) = change {
                        change.dir = (parent != self.env.working_dir).then(|| parent.clone());
                        self.keep_settings_change(change, parent.clone());
                    }
                    lanes::remove_copy(&copy.dir);
                    self.left_copies.retain(|dir| *dir != copy.dir);
                }
                Err(err) => error = Some(err),
            }
        }
        log::info!(
            "workflow.lane.picked run_id={} block={} lane={lane} conflict={} error={:?}",
            self.env.request.run_id,
            pick.block,
            conflict.is_some(),
            error,
        );
        if let Some(conflict) = conflict {
            position.conflict = Some(conflict.clone());
            self.hold_at_conflict(position, conflict);
            return;
        }
        self.take(scheduler::past_pick(self.graph, position, error));
    }

    /// Goes on from the join of a parallel block a held run was held at for a merge conflict
    /// (BRUK-176), or whose `on_merge_conflict:` steps are done (BRUK-177): after the block, once
    /// no file holds conflict markers any more; else the run is held there, for the files that
    /// still do.
    fn go_past_conflict(&mut self, mut position: RunPosition) {
        let Some(conflict) = position.conflict.as_mut() else {
            return;
        };
        let left = lanes::conflicts_left(conflict);
        log::info!(
            "workflow.lane.conflict_checked run_id={} block={:?} left={}",
            self.env.request.run_id,
            conflict.block,
            left.len(),
        );
        if left.is_empty() {
            self.take(scheduler::past_conflict(self.graph, position));
            return;
        }
        conflict.files = left;
        let conflict = conflict.clone();
        self.hold_at_conflict(position, conflict);
    }

    /// Holds the run at the join of a parallel block (`position`), as its lanes' changes conflict
    /// (BRUK-176), as a merge conflict: the steps that run finish the step they're on.
    fn hold_at_conflict(&mut self, position: RunPosition, conflict: MergeConflict) {
        let graph = self.graph;
        let block = graph
            .node_at(&position.node)
            .and_then(|node| match graph.node(node).kind {
                NodeKind::Fork(block) | NodeKind::Join(block) => Some(block),
                _ => None,
            });
        let (step_id, ahead) = match block
            .and_then(|block| Some((graph.parallel_def(block)?, graph.fork_and_join(block)?)))
        {
            Some((def, (_, join))) => (
                def.id.clone(),
                definite_agent_steps(graph, join, agent_defaults(self.env.request)),
            ),
            None => (String::new(), Vec::new()),
        };
        let cause = conflict.cause();
        log::info!(
            "workflow.run.merge_conflict run_id={} block={:?} files={:?}",
            self.env.request.run_id,
            conflict.block,
            conflict.paths(),
        );
        self.notice_in_last_step(format!(
            "{}{}: the run waits for you.",
            cause[..1].to_uppercase(),
            &cause[1..]
        ));
        let held = RunHeldAt {
            before: HeldStep {
                index: self.next_step_index,
                title: conflict.block.clone(),
                path: position.node.clone(),
            },
            blocked: AgentStepRef {
                step_id,
                title: conflict.block.clone(),
                agent: StepAgent {
                    provider: self.env.request.default_provider.clone(),
                    model: None,
                },
            },
            hold: AgentHold {
                needs_sign_in: false,
                cause,
            },
            ahead,
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: Some(conflict),
        };
        self.held.push(position);
        self.end_as(RunEnding::Held(Box::new(held)));
    }

    /// The copies of the run's files its writing lanes worked in that are still there (BRUK-176),
    /// with those of the positions it holds, which a held run going on brings back.
    fn copies_left(&self) -> Vec<PathBuf> {
        let mut copies = self.left_copies.clone();
        let positions = self
            .waiting
            .iter()
            .map(|start| &start.position)
            .chain(self.running.iter().map(|step| &step.position))
            .chain(&self.ended)
            .chain(&self.held)
            .chain(&self.positions);
        for position in positions {
            for copy in &position.copies {
                if !copies.contains(&copy.dir) {
                    copies.push(copy.dir.clone());
                }
            }
        }
        copies
    }

    /// The agent steps the run will definitely reach from `node` on, `node`'s own included.
    fn agent_steps_ahead(&self, node: NodeId) -> Vec<AgentStepRef> {
        definite_agent_steps(self.graph, node, agent_defaults(self.env.request))
    }

    /// Stops the run before `step`, at `node`, when a step it will definitely reach (`step` itself,
    /// and every one on its way after it) uses an agent or model that can't be reached: a step
    /// already running finishes, and none starts that can't finish (BRUK-105, BRUK-169). Bruk's
    /// settings say which can't ([`RunAccess`]); the host that is up says too, for the agent of
    /// the step about to run, in case its module was turned off a moment ago.
    fn hold_before_step(
        &self,
        node: NodeId,
        step: &WorkflowNodeDef,
        index: usize,
    ) -> Option<Box<RunHeldAt>> {
        let own = match step {
            WorkflowNodeDef::AgentTask(step) => {
                usize::from(agent_defaults(self.env.request).agent_step(step).is_some())
            }
            _ => 0,
        };
        let ahead = self.agent_steps_ahead(node);
        let (blocked, hold) = ahead.iter().enumerate().find_map(|(i, step)| {
            let hold = self.env.request.access.hold_for(&step.agent).or_else(|| {
                (i < own)
                    .then(|| {
                        self.env
                            .request
                            .agent_modules
                            .not_provided(&step.agent.provider)
                    })
                    .flatten()
                    .map(|why| not_provided_hold(&why))
            })?;
            Some((step.clone(), hold))
        })?;
        Some(Box::new(RunHeldAt {
            before: HeldStep {
                index,
                title: step.name().to_owned(),
                path: self.graph.node(node).path.clone(),
            },
            blocked,
            hold,
            ahead,
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: None,
        }))
    }

    /// Stops the run before agent step `step`, at `node` and `position`, while what an earlier
    /// step changed in the agents' settings, hooks or rules where it works waits for someone to
    /// keep it or put those files back (BRUK-154), so no later session loads it before a person has
    /// agreed to it: a change in the run's directory, or in the copy of a writing lane it is in,
    /// which its own copy has too (BRUK-176). Steps of other kinds run, as do agent steps of other
    /// lanes. The run keeps the directory whose change holds it.
    fn hold_for_settings(
        &mut self,
        node: NodeId,
        step: &WorkflowNodeDef,
        position: &RunPosition,
        index: usize,
    ) -> Option<Box<RunHeldAt>> {
        let WorkflowNodeDef::AgentTask(step) = step else {
            return None;
        };
        let dirs = std::iter::once(&self.env.working_dir)
            .chain(position.copies.iter().map(|copy| &copy.dir));
        let (dir, cause) = dirs
            .filter_map(|dir| Some((dir.clone(), self.pending_settings.get(dir)?.cause())))
            .next_back()?;
        // A step whose agent definition isn't in the catalog fails saying so once it runs.
        let blocked = agent_defaults(self.env.request)
            .agent_step(step)
            .unwrap_or_else(|| AgentStepRef {
                step_id: step.id.clone(),
                title: step.name.clone(),
                agent: StepAgent {
                    provider: self.env.request.default_provider.clone(),
                    model: None,
                },
            });
        self.settings_hold = Some(dir);
        Some(Box::new(RunHeldAt {
            before: HeldStep {
                index,
                title: step.name.clone(),
                path: self.graph.node(node).path.clone(),
            },
            blocked,
            hold: AgentHold {
                needs_sign_in: false,
                cause,
            },
            ahead: self.agent_steps_ahead(node),
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: true,
            merge_conflict: None,
        }))
    }

    /// Keeps what a step changed in the agents' settings, hooks or rules in `dir` with what
    /// earlier steps changed there that nobody has kept or put back yet (BRUK-154).
    fn keep_settings_change(&mut self, change: StepSettingsChange, dir: PathBuf) {
        match self.pending_settings.get_mut(&dir) {
            Some(pending) => {
                pending.change.merge(change.change, &dir);
                if !pending.change.requires_review() {
                    self.pending_settings.remove(&dir);
                }
            }
            None => {
                self.pending_settings.insert(dir, change);
            }
        }
    }

    /// After a scheduling turn, only copies still reachable by a lane or a pending pick can
    /// bring a settings change into the run. Stopped lanes can leave worktrees on disk.
    fn discard_unused_settings(&mut self) {
        if self.pending_settings.is_empty() {
            return;
        }
        let positions = self
            .waiting
            .iter()
            .map(|s| &s.position)
            .chain(self.running.iter().map(|s| &s.position))
            .chain(&self.ended)
            .chain(&self.held);
        let dirs: BTreeSet<_> = positions
            .flat_map(|p| {
                p.copies
                    .iter()
                    .chain(p.picking.iter().flat_map(|pick| &pick.copies))
            })
            .map(|copy| &copy.dir)
            .collect();
        self.pending_settings
            .retain(|dir, _| dir == &self.env.working_dir || dirs.contains(dir));
    }

    /// The changes to the agents' settings nobody has kept or undone, as a held run keeps them:
    /// the one that holds it (else the run's directory's, else any), and the others (BRUK-176).
    fn settings_to_keep(&mut self) -> (Option<StepSettingsChange>, Vec<StepSettingsChange>) {
        let mut pending = std::mem::take(&mut self.pending_settings);
        let first = self
            .settings_hold
            .as_ref()
            .and_then(|dir| pending.remove(dir))
            .or_else(|| pending.remove(&self.env.working_dir))
            .or_else(|| pending.pop_first().map(|(_, change)| change));
        (first, pending.into_values().collect())
    }

    /// Says the step `skip` names is skipped, as the branch it is in took another case
    /// (BRUK-173): it takes the run view's next number, as a step that runs does.
    fn skip_step(&mut self, skip: Skip) {
        let node = self.graph.node(skip.node);
        let Some(step) = node.step() else {
            return;
        };
        let step_index = self.next_step_index;
        self.next_step_index += 1;
        let _ = self.env.tx.send(RunnerEvent::StepSkipped {
            step_index,
            node_path: node.path.clone(),
            step_id: step.id().to_owned(),
            title: step.name().to_owned(),
            actor_badge: step_actor_badge(step),
            step_kind: step
                .step_kind()
                .map(|kind| kind.to_string())
                .unwrap_or_default(),
            branch: self.graph.region(skip.branch).path.clone(),
        });
    }

    /// Says `message` in the transcript of the step that ended last, or else started last, if
    /// the run started one.
    fn notice_in_last_step(&self, message: String) {
        if let Some((step_index, node_path)) = &self.last_step {
            let _ = self.env.tx.send(RunnerEvent::TranscriptAppended {
                step_index: *step_index,
                node_path: node_path.clone(),
                entry: StepTranscriptEntry::Notice { message },
            });
        }
    }

    /// Begins a loop's attempt from its second, as `start` says: waits the loop's `wait_between`
    /// first, and puts `dir`, where its steps work, back for a loop that discards its attempts'
    /// changes.
    fn begin_attempt(&self, start: AttemptStart, dir: &Path) -> Result<(), RunnerError> {
        if self.env.control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        let region = self.graph.region(start.region);
        let RegionKind::Loop { def, .. } = &region.kind else {
            return Ok(());
        };
        if !matches!(self.ending, Some(RunEnding::Held(_))) {
            self.wait_before_attempt(def, &region.path, start.attempt)?;
        }
        if def.discard_file_changes {
            self.discard_attempt_changes(def, start.attempt, dir);
        }
        Ok(())
    }

    /// Waits the loop `lp`'s `wait_between` before its attempt `attempt` (from 2), saying so in
    /// the run view while it does (BRUK-144); `path` is the loop's. Stop ends the wait at once,
    /// and the run with it.
    fn wait_before_attempt(
        &self,
        lp: &LoopNodeDef,
        path: &NodePath,
        attempt: u32,
    ) -> Result<(), RunnerError> {
        let wait_secs = lp.wait_between.seconds();
        if wait_secs == 0 {
            return Ok(());
        }
        log::info!(
            "workflow.loop.wait run_id={} loop={} attempt={attempt} wait_secs={wait_secs}",
            self.env.request.run_id,
            lp.id,
        );
        let _ = self.env.tx.send(RunnerEvent::LoopWaiting {
            node_path: path.clone(),
            attempt,
            max_attempts: lp.max_attempts.max(1),
            wait_secs,
        });
        if self.wait_between_attempts(Duration::from_secs(wait_secs)) {
            log::info!(
                "workflow.loop.wait_stopped run_id={} loop={} attempt={attempt}",
                self.env.request.run_id,
                lp.id,
            );
            return Err(RunnerError::Stopped);
        }
        let _ = self.env.tx.send(RunnerEvent::LoopWaitOver {
            node_path: path.clone(),
        });
        Ok(())
    }

    /// Waits a loop's `wait` between attempts unless the run is stopped first, and returns whether
    /// it was ([`RunControlHandle::wait_unless_stopped`]). In tests, a loop wait hook
    /// ([`TestHooks::loop_wait`]) is called in place of the wait.
    fn wait_between_attempts(&self, wait: Duration) -> bool {
        #[cfg(test)]
        if let Some(hook) = &self.env.request.test_hooks.loop_wait {
            hook(wait);
            return self.env.control.is_stopped();
        }
        self.env.control.wait_unless_stopped(wait)
    }

    /// Puts `dir`, the run's worktree or a writing lane's copy of it (BRUK-176), back to its last
    /// commit before a loop's next attempt, for a loop that discards file changes between
    /// attempts. A run without a worktree of its own works in the project's checkout, where the
    /// changes may be the user's own, so nothing is discarded there: the previous attempt's last
    /// step says so instead. A lane's copy is Bruk's own, so it is put back either way.
    fn discard_attempt_changes(&self, lp: &LoopNodeDef, attempt: u32, dir: &Path) {
        if !self.env.is_isolated_worktree && dir == self.env.working_dir {
            log::warn!(
                "workflow.loop.discard_refused run_id={} loop={} attempt={attempt} reason=not_isolated",
                self.env.request.run_id,
                lp.id,
            );
            self.notice_in_last_step(format!(
                "File changes weren't discarded before attempt {attempt} of '{}': this run works in \
                 the project's checkout, whose changes Bruk never discards. Turn on isolated worktrees \
                 in Project Settings for attempts that start from a clean checkout.",
                lp.name
            ));
            return;
        }
        if !dir.join(".git").exists() {
            return;
        }
        if let Err(err) = run_git(dir, &["checkout", "--", "."]) {
            log::warn!(
                "workflow.loop.discard_failed run_id={} loop={} attempt={attempt} err={err}",
                self.env.request.run_id,
                lp.id,
            );
        }
    }
}

/// The lanes of `graph`'s parallel blocks that may change the run's files, each of which works in
/// a copy of them (BRUK-176): those with an agent step whose sandbox isn't read-only (the
/// project's, for an agent that doesn't set one), a shell step without `writes: false`, or a
/// module step whose type writes, and each lane around one.
fn writing_lanes(
    request: &WorkflowRunRequest,
    graph: &WorkflowGraph,
) -> BTreeSet<(RegionId, usize)> {
    let module_writes = |step: &factory_workflows::definitions::ModuleStepDef| {
        request.agent_modules.step_type_writes(&step.uses)
    };
    graph.writing_lanes(|step| {
        lane_writer(
            step,
            &request.catalog,
            Some(request.default_sandbox),
            &module_writes,
        )
    })
}

/// Whether the step at `node` is an approval gate, which waits for a person and takes no slot.
fn is_gate(graph: &WorkflowGraph, node: NodeId) -> bool {
    matches!(
        graph.node(node).step(),
        Some(WorkflowNodeDef::ApprovalGate(_))
    )
}

/// Runs `step` in `env` as `input` says, as its kind runs.
fn run_step(step: &WorkflowNodeDef, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
    match step {
        WorkflowNodeDef::Fail(step) => step.run(env, input),
        WorkflowNodeDef::AgentTask(step) => step.run(env, input),
        WorkflowNodeDef::ShellCommand(step) => step.run(env, input),
        WorkflowNodeDef::ApprovalGate(step) => step.run(env, input),
        WorkflowNodeDef::CommentOnIssue(step) => step.run(env, input),
        WorkflowNodeDef::SetIssueStatus(step) => step.run(env, input),
        WorkflowNodeDef::OpenPullRequest(step) => step.run(env, input),
        WorkflowNodeDef::ModuleStep(step) => step.run(env, input),
        WorkflowNodeDef::Composite(_)
        | WorkflowNodeDef::Loop(_)
        | WorkflowNodeDef::Branch(_)
        | WorkflowNodeDef::Parallel(_) => {
            unreachable!("composites, loops, branches and parallel blocks are regions of the graph")
        }
    }
}

/// Why the steps that ran while the run's read-only check was open (`steps`, each with whether
/// it is a shell step) fail, as `check` found (BRUK-175): "`lint` changed `src/app.ts` though it
/// says `writes: false`", or with several, "`src/app.ts` changed while `lint` and `review` ran,
/// though they say they don't write", with what Bruk put back and couldn't.
fn read_only_failure(steps: &[(String, bool)], check: &factory_modules::ReadOnlyCheck) -> String {
    let quoted = |items: &mut dyn Iterator<Item = &str>| {
        and_list(&items.map(|item| format!("`{item}`")).collect::<Vec<_>>())
    };
    let names = quoted(&mut steps.iter().map(|(name, _)| name.as_str()));
    if let Some(error) = &check.error {
        return format!(
            "Bruk couldn't check that {names} left the run's files as they were: {error}"
        );
    }
    let mut what = Vec::new();
    if !check.changed.is_empty() {
        what.push(quoted(&mut check.changed.iter().map(String::as_str)));
    }
    let mut reason = match steps {
        [(name, shell)] => {
            let says = if *shell {
                "though it says `writes: false`"
            } else {
                "though its type says it doesn't write"
            };
            let mut did = Vec::new();
            if !what.is_empty() {
                did.push(format!("changed {}", what.join(", ")));
            }
            if check.commits_undone > 0 {
                did.push(format!("made {}", commit_count(check.commits_undone)));
            }
            if let Some(moved) = &check.head_moved {
                did.push(moved.clone());
            }
            format!("`{name}` {} {says}", and_list(&did))
        }
        _ => {
            let mut changed = what;
            if check.commits_undone > 0 {
                changed.push(commit_count(check.commits_undone));
            }
            let mut reason = if changed.is_empty() {
                String::new()
            } else {
                format!("{} changed while {names} ran", and_list(&changed))
            };
            if let Some(moved) = &check.head_moved {
                if reason.is_empty() {
                    reason = format!("the checkout {moved} while {names} ran");
                } else {
                    reason.push_str(&format!(", and the checkout {moved}"));
                }
            }
            format!("{reason}, though they say they don't write")
        }
    };
    if !check.not_reverted.is_empty() {
        let left: Vec<String> = check
            .not_reverted
            .iter()
            .map(|(path, _)| format!("`{path}`"))
            .collect();
        reason.push_str(&format!("; Bruk couldn't put back {}", and_list(&left)));
    } else if !check.changed.is_empty() {
        reason.push_str("; Bruk put the files back");
    }
    reason
}

/// "1 commit" or "3 commits".
fn commit_count(count: usize) -> String {
    match count {
        1 => "1 commit".to_owned(),
        count => format!("{count} commits"),
    }
}

/// `items` as a list in a sentence: "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// How many attempts the loop of `region` makes, at least one.
fn loop_max_attempts(graph: &WorkflowGraph, region: RegionId) -> u32 {
    match &graph.region(region).kind {
        RegionKind::Loop { def, .. } => def.max_attempts.max(1),
        RegionKind::Composite { .. }
        | RegionKind::Handler { .. }
        | RegionKind::Branch { .. }
        | RegionKind::Case { .. }
        | RegionKind::Parallel { .. }
        | RegionKind::Lane { .. }
        | RegionKind::ConflictHandler
        | RegionKind::PickHandler => 1,
    }
}

/// Start-of-run batched AST preflight (§9).
fn preflight_workflow_secrets(env: &mut StepEnv<'_>) -> Result<(), RunnerError> {
    let Some(resolver) = env.request.secret_resolver.as_ref() else {
        return Ok(());
    };
    let req = collect_workflow_secret_requirements(
        &env.request.workflow,
        &env.request.catalog,
        env.request.github_auth_mode,
    );
    let resolved = if req.needs_agent_and_steps {
        resolver.resolve_for_execution(
            env.request.project_id,
            &mut env.secrets_cache,
            env.control.cancellation_token(),
        )
    } else {
        ResolvedSecrets::default()
    };

    if !resolved.failures.is_empty() {
        let mut msgs = Vec::new();
        for failure in resolved.failures.values() {
            let problem = failure.to_problem(Some(env.request.project_id));
            msgs.push(problem.title());
            let _ = env.tx.send(RunnerEvent::SecretProblem {
                step_index: None,
                node_path: None,
                step_title: env.request.workflow.name.clone(),
                problem,
            });
        }
        return Err(RunnerError::Secret(format!(
            "workflow '{}' cannot start: {}",
            env.request.workflow.name,
            msgs.join("; ")
        )));
    }
    env.redact_resolved(&resolved);

    // Preflight GitHub PAT if any GitHub step exists under PersonalToken auth mode.
    if req.needs_github_pat
        && env.request.github_auth.is_none()
        && let Some(pat_id) = env.request.github_pat_secret_id.as_ref()
    {
        match resolver.resolve_internal(pat_id, env.control.cancellation_token()) {
            Ok(secret) => env.redact_internal(&secret),
            Err(failure) => {
                let problem = failure.to_problem(Some(env.request.project_id));
                let msg = problem.title();
                let _ = env.tx.send(RunnerEvent::SecretProblem {
                    step_index: None,
                    node_path: None,
                    step_title: env.request.workflow.name.clone(),
                    problem,
                });
                return Err(RunnerError::Secret(format!(
                    "workflow '{}' cannot start: {msg}",
                    env.request.workflow.name
                )));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Default)]
struct PreparedCheckout {
    working_dir: PathBuf,
    branch_name: String,
    is_isolated_worktree: bool,
    diff_base: RunDiffBase,
}

fn prepare_checkout(
    request: &WorkflowRunRequest,
    runtime_root: &Path,
    control: &RunControlHandle,
) -> Result<PreparedCheckout, RunnerError> {
    let is_pr = request
        .work_key
        .as_ref()
        .is_some_and(|key| key.kind == factory_types::WorkKind::PullRequest);
    if is_pr != request.pull_request.is_some() {
        return Err(RunnerError::Worktree(
            "Missing or inconsistent pull request checkout details.".into(),
        ));
    }
    let checkout = || prepare_checkout_once(request, runtime_root, control);
    // A resume must keep its original worktree. Only a fresh PR can fetch a new tip.
    if !is_pr || request.resume.is_some() {
        return checkout().map_err(RunnerError::Worktree);
    }

    let policy = request.checkout_retry;
    let delay = Duration::from_secs(policy.delay_seconds.into());
    let mut attempts = 0u16;
    loop {
        if control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        attempts += 1;
        let result = checkout();
        if control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        let reason = match result {
            Ok(prepared) => return Ok(prepared),
            Err(reason) => reason,
        };
        if attempts > u16::from(policy.retries) {
            return Err(RunnerError::PullRequestCheckout { attempts, reason });
        }
        #[cfg(test)]
        if let Some(wait) = &request.test_hooks.checkout_wait {
            wait(delay);
            continue;
        }
        control.wait_unless_stopped(delay);
    }
}

fn prepare_checkout_once(
    request: &WorkflowRunRequest,
    runtime_root: &Path,
    control: &RunControlHandle,
) -> Result<PreparedCheckout, String> {
    let scratch_index = runtime_root.join(RUN_DIFF_INDEX_FILE);
    let is_pr = request.pull_request.is_some();
    let worktree_dir = runtime_root.join(RUN_WORKTREE_DIR);
    if let Some(resume) = &request.resume {
        // Keep the run's own changes across a hold, even if the author pushed
        // again. A replacement folder or a different branch isn't safe to use.
        if is_pr
            && (!resume.is_isolated_worktree
                || resume.working_dir != worktree_dir
                || worktree_dir.is_symlink()
                || !worktree_dir.join(".git").is_file()
                || worktrees::git_common_dir(&worktree_dir)?
                    != worktrees::git_common_dir(&request.project_root)?
                || run_git(&worktree_dir, &["symbolic-ref", "HEAD"])?
                    != format!("refs/heads/{}", resume.branch_name))
        {
            return Err("The pull request run's isolated worktree or branch has changed.".into());
        }
        return resumed_checkout(resume, scratch_index);
    }
    if !is_pr && (!request.use_isolated_worktrees || !is_git_repo_with_head(&request.project_root))
    {
        return Ok(PreparedCheckout {
            working_dir: request.project_root.clone(),
            branch_name: request.default_branch.clone(),
            is_isolated_worktree: false,
            diff_base: RunDiffBase::capture(&request.project_root, scratch_index),
        });
    }

    let prefix = if request.branch_prefix.trim().is_empty() {
        "agent/"
    } else {
        request.branch_prefix.trim()
    };
    let wanted_branch = match request.work_key.as_ref().map(|key| key.number) {
        Some(number) if is_pr => format!("{prefix}pr-{number}-run-{}", request.run_number),
        Some(number) => format!("{prefix}issue-{number}-run-{}", request.run_number),
        None => format!("{prefix}{}-run-{}", request.workflow.id, request.run_number),
    };
    let pull = request
        .pull_request
        .as_ref()
        .map(|pr| {
            git::fetch_pull_request(
                &request.project_root,
                pr,
                request.ssh_auth_sock.as_deref(),
                control.agent_cancel(),
            )
        })
        .transpose()?;
    let start = pull.as_ref().map_or("HEAD", |pr| pr.head.as_str());
    // The branch's name is picked and the worktree registered holding the repository's worktree
    // lock; it's checked out and the repository's `post-checkout` hook run without it (BRUK-190).
    match worktrees::add_branch_worktree(
        &request.project_root,
        &worktree_dir,
        start,
        &wanted_branch,
    ) {
        Ok(branch_name) => {
            log::info!(
                "workflow.worktree.created run_id={} branch={branch_name} path={}",
                request.run_id,
                worktree_dir.display()
            );
            let diff_base = match pull {
                Some(pr) => RunDiffBase {
                    commit: Some(pr.merge_base),
                    snapshot: None,
                    scratch_index,
                },
                None => RunDiffBase::capture(&worktree_dir, scratch_index),
            };
            Ok(PreparedCheckout {
                working_dir: worktree_dir,
                branch_name,
                is_isolated_worktree: true,
                diff_base,
            })
        }
        Err(err) => {
            log::warn!(
                "workflow.worktree.failed run_id={} branch={wanted_branch} err={err}",
                request.run_id
            );
            Err(format!(
                "Couldn't create an isolated worktree for this run, so it didn't start: {err}"
            ))
        }
    }
}

fn is_git_repo_with_head(dir: &Path) -> bool {
    dir.is_dir()
        && Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(dir)
            .output()
            .is_ok_and(|out| out.status.success())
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
/// `on_failure:` and `on_merge_conflict:` handlers) to collect all secret requirements for a
/// single batched start-of-run preflight.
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
            WorkflowNodeDef::Loop(_)
            | WorkflowNodeDef::Branch(_)
            | WorkflowNodeDef::Parallel(_) => {
                for list in node.inner_step_lists() {
                    walk_workflow_secret_nodes(
                        list,
                        catalog,
                        github_auth_mode,
                        visited_composites,
                        req,
                    );
                }
            }
            WorkflowNodeDef::ApprovalGate(_) | WorkflowNodeDef::Fail(_) => {}
        }
        for list in node.handler_step_lists() {
            walk_workflow_secret_nodes(list, catalog, github_auth_mode, visited_composites, req);
        }
    }
}

pub use factory_types::parse_unified_diff;

/// The steps a run of `graph`'s workflow plans to run, as its run view lists them before it
/// starts: those a run that goes straight through takes, each loop's once ([`WorkflowGraph::walk`]).
fn planned_steps(graph: &WorkflowGraph) -> Vec<PlannedStepSummary> {
    graph
        .planned_steps()
        .into_iter()
        .filter_map(|node| Some(planned_step(&node.path, node.step()?)))
        .collect()
}

/// How the run view lists `step`, at `path`, before the run starts.
fn planned_step(path: &NodePath, step: &WorkflowNodeDef) -> PlannedStepSummary {
    PlannedStepSummary {
        step_id: step.id().to_owned(),
        node_path: path.clone(),
        title: step.name().to_owned(),
        actor_badge: step_actor_badge(step),
        step_kind: step
            .step_kind()
            .map(|kind| kind.to_string())
            .unwrap_or_default(),
    }
}

/// What the transcript of a step a run failed at says as Retry Step runs it again (BRUK-250), after
/// what it said the last time.
const RETRY_STEP_NOTICE: &str = "Retry Step runs this step again.";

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

/// Rebuilds the view of run `run_number` of `workflow_name` in `project_name` from its history
/// (BRUK-165): its events, oldest first, applied as Bruk applies them while the run goes, from the
/// view it starts with, and from a new one when it starts again (a run held before it started).
/// It reads as the run's saved view, but for its diff, whose files its history keeps without what
/// changed in them ([`RunnerEvent::for_history`]).
pub fn run_view_from_history<'e>(
    project_name: &str,
    workflow_name: &str,
    run_number: u32,
    events: impl IntoIterator<Item = &'e RunnerEvent>,
) -> WorkflowRunViewData {
    let starting = || WorkflowRunViewData::starting(project_name, workflow_name, run_number);
    let mut view = starting();
    for event in events {
        if matches!(event, RunnerEvent::RunStarted { .. }) {
            view = starting();
        }
        apply_runner_event_to_view_data(&mut view, event);
    }
    view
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
            diagram,
            ..
        } => {
            view.run_number = *run_number;
            view.diagram = diagram.clone();
            let _ = view.change_status(RunStatusEvent::Started);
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
                    node_path: s.node_path.clone(),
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
                    gate_choices: Vec::new(),
                    skipped_by: None,
                })
                .collect();
        }
        RunnerEvent::StepStarted {
            step_index,
            node_path,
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
                    node_path: NodePath::new(),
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
                    gate_choices: Vec::new(),
                    skipped_by: None,
                });
            }
            let step = &mut view.steps[*step_index];
            if step.step_id.is_empty() {
                step.step_id = step_id.clone();
            }
            // The step that started is where its event says, whichever step the run planned at
            // its number: a loop's later attempts start steps past the ones it planned.
            step.node_path = node_path.clone();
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
            let _ = view.change_status(RunStatusEvent::StepStarted);
        }
        RunnerEvent::StepSkipped {
            step_index,
            node_path,
            step_id,
            title,
            actor_badge,
            step_kind,
            branch,
        } => {
            while view.steps.len() <= *step_index {
                let number = view.steps.len() + 1;
                view.steps.push(RunStepDetail {
                    number,
                    ..RunStepDetail::default()
                });
            }
            // A step the run planned at its number is where a later step will start.
            let step = &mut view.steps[*step_index];
            *step = RunStepDetail {
                number: step.number,
                step_id: step_id.clone(),
                node_path: node_path.clone(),
                step_kind: step_kind.clone(),
                title: title.clone(),
                status: RunStepStatus::Skipped,
                actor_badge: actor_badge.clone(),
                agent: StepAgentInfo {
                    agent_name: actor_badge.clone(),
                    ..step.agent.clone()
                },
                git: step.git.clone(),
                skipped_by: Some(branch.clone()),
                ..RunStepDetail::default()
            };
        }
        RunnerEvent::TranscriptAppended {
            step_index, entry, ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.transcript.push(entry.clone());
            }
        }
        RunnerEvent::SubagentRunning {
            step_index,
            child_id,
            ..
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
            ..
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
            ..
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
            // Once no step runs, a gate waiting for a person shows (BRUK-175).
            view.settle_status();
        }
        RunnerEvent::StepStatusChanged {
            step_index,
            planned,
            status,
            ..
        } => {
            if let Some(plan) = planned {
                view.steps.resize_with(
                    view.steps.len().max(*step_index + 1),
                    RunStepDetail::default,
                );
                let step = &mut view.steps[*step_index];
                step.number = *step_index + 1;
                step.node_path.clone_from(&plan.node_path);
                step.step_id.clone_from(&plan.step_id);
                step.step_kind.clone_from(&plan.step_kind);
                step.title.clone_from(&plan.title);
                step.actor_badge.clone_from(&plan.actor_badge);
                step.agent.agent_name.clone_from(&plan.actor_badge);
            }
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = *status;
                if *status == RunStepStatus::Stopped {
                    step.next_callout = None;
                    step.gate_choices.clear();
                }
            }
            view.settle_status();
        }
        // The transcript entry sent alongside it carries the problem into the view.
        RunnerEvent::McpProblem { .. }
        | RunnerEvent::SecretProblem { .. }
        | RunnerEvent::McpServerFailed { .. }
        | RunnerEvent::McpServersReady { .. } => {}
        // The run shows paused once no other step runs (BRUK-175).
        RunnerEvent::McpServersBlocked { step_index, .. }
        | RunnerEvent::SessionOpenTimedOut { step_index, .. } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::Paused;
            }
            view.settle_status();
        }
        RunnerEvent::StepResumed { step_index, .. } => {
            let _ = view.change_status(RunStatusEvent::Unpaused);
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::Running;
            }
        }
        RunnerEvent::LoopWaiting {
            attempt,
            max_attempts,
            wait_secs,
            ..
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
        RunnerEvent::LoopWaitOver { .. } => end_loop_wait(view),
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
        RunnerEvent::LaneDiffUpdated {
            block,
            block_name,
            lane,
            diffs,
        } => view.set_lane_diff(block, block_name, lane, diffs.clone()),
        RunnerEvent::ApprovalRequested {
            step_index,
            prompt,
            choices,
            ..
        } => {
            if let Some(step) = view.steps.get_mut(*step_index) {
                step.status = RunStepStatus::NeedsApproval;
                step.next_callout = Some(("Review required".to_owned(), prompt.clone()));
                step.gate_choices.clone_from(choices);
            }
            // The run needs approval once no other step runs (BRUK-175).
            view.settle_status();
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
        // The step a run failed at that can run again is the one Retry Step runs (BRUK-250).
        RunnerEvent::RunFailedAtStep { report } => {
            if report.step.index < view.steps.len() {
                view.active_step_index = report.step.index;
            }
        }
        RunnerEvent::RunResumed {
            step_index,
            branch_name,
            retried,
            ..
        } => {
            let (event, went_on) = if *retried {
                (RunStatusEvent::Retried, "Retrying a step")
            } else {
                (RunStatusEvent::Resumed, "Resumed")
            };
            let _ = view.change_status(event);
            if *step_index < view.steps.len() {
                view.active_step_index = *step_index;
            }
            view.subtitle = if branch_name.is_empty() {
                went_on.to_owned()
            } else {
                format!("{went_on} on {branch_name}")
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
            match RunStatusEvent::ended_as(*status) {
                // A run that ends stopped stops in its view as Stop Run stops it there, its step
                // at the time included, whatever stopped it: Bruk quitting, Stop Run on a held
                // run, or the run itself, the run view's own Stop Run too, though the step it
                // stopped may have finished, or another started, since. Its view then reads the
                // same rebuilt from its history (BRUK-165).
                Some(RunStatusEvent::Stopped) => {
                    if view.change_status(RunStatusEvent::Stopped).is_ok() {
                        view.stop_current_step();
                    }
                }
                Some(end) => {
                    let _ = view.change_status(end);
                }
                None => log::warn!(
                    target: "bruk::workflow",
                    "workflow.run.status_refused project={:?} workflow={:?} run_number={} state={:?} ended_as={status:?}",
                    view.project_name,
                    view.workflow_name,
                    view.run_number,
                    view.execution_state
                ),
            }
            end_loop_wait(view);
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
    use factory_module_api::issues::{WorkKind, WorkTarget};
    use factory_module_api::steps::StepKind;
    use factory_secrets::{
        EnvScope, Exposure, MemoryStore, SecretKind, SecretRecord, SecretSource, SecretState,
        SecretStore, SecretsMetadataSnapshot,
    };
    use factory_types::{ExitField, ExitOperator, LoopRepeatMode, LoopWaitBetween};
    use factory_workflows::definitions::{
        ApprovalGateStepDef, CaseWhen, CommentOnIssueStepDef, CompositeStepDef, ConditionDef,
        FailStepDef, FailureHandlerDef, OpenPullRequestStepDef, SetIssueStatusStepDef,
        ShellCommandStepDef,
    };
    use factory_workflows::graph::{
        BlockKind, DiagramBlock, DiagramHandler, DiagramItem, DiagramStep, HandlerThen,
    };
    use secrecy::SecretString;

    fn path(text: &str) -> NodePath {
        text.parse().expect("a node path")
    }

    /// Lets a shell step waiting for `release` finish only after a sibling has held the run.
    #[allow(
        clippy::disallowed_methods,
        reason = "nothing signals the step's held flag, so the test polls it"
    )]
    pub(super) fn release_during_hold(
        control: &RunControlHandle,
        event: &RunnerEvent,
        id: &str,
        release: &Path,
    ) {
        if let RunnerEvent::StepStarted {
            step_index,
            step_id,
            ..
        } = event
            && step_id == id
        {
            let step = control
                .step_stop(*step_index)
                .expect("the shell is waiting");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !step.held.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    control.stop();
                    panic!("the run never held while {id} was running");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            fs::write(release, "").unwrap();
        }
    }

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
                node_path: path("lead"),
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
                    node_path: path("lead"),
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
                node_path: path("lead"),
                child_id: "helper-1".to_owned(),
                entry: StepTranscriptEntry::Notice {
                    message: "Bruk refused something.".to_owned(),
                },
            },
        );
        let finished = |id: &str, tokens: u64| RunnerEvent::SubagentFinished {
            step_index: 0,
            node_path: path("lead"),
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
                node_path: path("lead"),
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
                node_path: path("lead"),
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
                node_path: path("lead"),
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
                node_path: path("lead"),
                entry: StepTranscriptEntry::Subagent {
                    run: SubagentRun::started("helper-1", "helper", "Helper", "A part.", false),
                },
            },
            RunnerEvent::SubagentFinished {
                step_index: 0,
                node_path: path("lead"),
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

    /// A run's history saves each event as JSON tagged with its kind, and reads it back as it came
    /// (BRUK-165): transcripts, questions, subagents and holds included, but for a diff, whose
    /// files keep their paths and how many lines each gained and lost, without what changed in
    /// them.
    #[test]
    fn every_event_reads_back_from_a_runs_history_as_it_came_but_a_diffs_contents() {
        use factory_types::{DiffLine, DiffLineKind};

        let claude = AgentProviderId::from_static("claude");
        let events = vec![
            RunnerEvent::RunStarted {
                run_id: "run-1".to_owned(),
                run_number: 3,
                branch_name: "agent/fix".to_owned(),
                worktree_path: PathBuf::from("/tmp/run-1/worktree"),
                is_isolated_worktree: true,
                steps: vec![PlannedStepSummary {
                    step_id: "review".to_owned(),
                    node_path: path("review"),
                    title: "Review".to_owned(),
                    actor_badge: "Claude".to_owned(),
                    step_kind: "agent_task".to_owned(),
                }],
                diagram: WorkflowDiagram {
                    items: vec![DiagramItem::Block(DiagramBlock {
                        path: path("again"),
                        title: "Again".to_owned(),
                        kind: BlockKind::Loop {
                            repeat: LoopRepeatMode::UntilCheckPasses,
                            max_attempts: 3,
                            passes_when: Some("its last step succeeds".to_owned()),
                            stops_when: None,
                        },
                        rows: vec![vec![DiagramItem::Step(DiagramStep {
                            path: path("again/review"),
                            title: "Review".to_owned(),
                            step_kind: "agent_task".to_owned(),
                            actor_badge: "Claude".to_owned(),
                            on_failure: None,
                        })]],
                        pick: Vec::new(),
                        on_merge_conflict: Vec::new(),
                        on_failure: Some(DiagramHandler {
                            steps: Vec::new(),
                            then: HandlerThen::Continue,
                        }),
                    })],
                },
            },
            RunnerEvent::TranscriptAppended {
                step_index: 0,
                node_path: path("review"),
                entry: StepTranscriptEntry::UserSteering {
                    message: "Look at the tests first".to_owned(),
                },
            },
            RunnerEvent::PermissionRequested {
                step_index: 0,
                node_path: path("review"),
                step_title: "Review".to_owned(),
                provider: claude.clone(),
                prompt: PermissionPrompt {
                    id: "perm-1".to_owned(),
                    agent: "Claude's subagent Scout (scout-1)".to_owned(),
                    tool_call_id: "t1".to_owned(),
                    title: "Fetch the docs".to_owned(),
                    kind: factory_module_api::agent::ToolKind::Fetch,
                    network_host: Some("docs.rs".to_owned()),
                    command: None,
                    escapes_sandbox: false,
                    working_dir: PathBuf::from("/tmp/run-1/worktree"),
                    timeout: Duration::from_secs(600),
                    subagent: Some(factory_modules::PromptSubagent {
                        label: "Scout (scout-1)".to_owned(),
                        parent: "Review".to_owned(),
                    }),
                },
            },
            RunnerEvent::PermissionSettled {
                step_index: 0,
                node_path: path("review"),
                prompt_id: "perm-1".to_owned(),
                how: PromptSettled::TimedOut,
            },
            RunnerEvent::SubagentFinished {
                step_index: 0,
                node_path: path("review"),
                subagent_id: "scout".to_owned(),
                subagent_name: "Scout".to_owned(),
                child_id: "scout-1".to_owned(),
                outcome: ChildOutcome::Refused,
                report: "Scout couldn't start.".to_owned(),
                duration_ms: None,
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                tokens_unreported: false,
            },
            RunnerEvent::RunHeld {
                report: Box::new(RunHoldReport {
                    checkout_attempts: None,
                    before: HeldStep {
                        index: 0,
                        title: "Review".to_owned(),
                        path: path("review"),
                    },
                    blocked: AgentStepRef {
                        step_id: "review".to_owned(),
                        title: "Review".to_owned(),
                        agent: StepAgent {
                            provider: claude.clone(),
                            model: Some("opus".to_owned()),
                        },
                    },
                    hold: AgentHold {
                        needs_sign_in: false,
                        cause: "Claude's module is turned off".to_owned(),
                    },
                    ahead: Vec::new(),
                    quiet: Some(Duration::from_secs(900)),
                    quiet_subagents: vec!["Scout (scout-1)".to_owned()],
                    signed_out: false,
                    moved: None,
                    settings_changed: false,
                    merge_conflict: None,
                    resume: None,
                }),
            },
            RunnerEvent::RunFinished {
                workflow_started: true,
                status: RunExecutionState::TimedOut,
                total_duration_ms: 901_000,
                total_tokens: 12,
                total_cost_micros: 30,
                cost_is_estimate: true,
                estimated_cost_micros: 30,
                cost_unreported: false,
                summary: "Timed out at step 'Review'".to_owned(),
                error: None,
            },
        ];
        for event in &events {
            let json = event.to_history_json().unwrap();
            assert_eq!(
                RunnerEvent::from_history_json(&json).unwrap(),
                *event,
                "{json}"
            );
        }
        assert!(
            events[6]
                .to_history_json()
                .unwrap()
                .starts_with(r#"{"kind":"run_finished","#)
        );

        let diff = RunnerEvent::DiffUpdated {
            diffs: vec![DiffFileChange {
                path: "notes.txt".to_owned(),
                additions: 2,
                deletions: 1,
                hunk_header: "@@ -1 +1,2 @@".to_owned(),
                lines: vec![DiffLine {
                    kind: DiffLineKind::Added,
                    text: "the plan".to_owned(),
                }],
            }],
        };
        let json = diff.to_history_json().unwrap();
        assert!(!json.contains("the plan"), "{json}");
        assert_eq!(
            RunnerEvent::from_history_json(&json).unwrap(),
            RunnerEvent::DiffUpdated {
                diffs: vec![DiffFileChange {
                    path: "notes.txt".to_owned(),
                    additions: 2,
                    deletions: 1,
                    ..DiffFileChange::default()
                }],
            }
        );
    }

    /// The view a run's events give as they come, from the view it starts with, and what its saved
    /// history rebuilds.
    fn live_and_rebuilt(events: &[RunnerEvent]) -> (WorkflowRunViewData, WorkflowRunViewData) {
        let mut live = WorkflowRunViewData::starting("repo", "Fix", 1);
        for event in events {
            apply_runner_event_to_view_data(&mut live, event);
        }
        let history: Vec<RunnerEvent> = events
            .iter()
            .map(|event| RunnerEvent::from_history_json(&event.to_history_json().unwrap()).unwrap())
            .collect();
        (live, run_view_from_history("repo", "Fix", 1, &history))
    }

    /// A run's history rebuilds the view its events gave as they came (BRUK-165), but for what
    /// changed in each file of its diff, for a run that succeeds, one that fails and one that is
    /// stopped.
    #[test]
    fn a_runs_view_rebuilds_from_its_history_whether_it_succeeds_fails_or_is_stopped() {
        let temp = TempDir::new().unwrap();
        let write = || shell_step("write", "printf 'one\\ntwo\\n' > notes.txt");
        let wait = Arc::new(AtomicBool::new(false));
        for (name, steps, status) in [
            (
                "succeeds",
                vec![write(), shell_step("check", "true")],
                RunExecutionState::Succeeded,
            ),
            (
                "fails",
                vec![write(), shell_step("check", "exit 3")],
                RunExecutionState::Failed,
            ),
            (
                "stops",
                vec![write(), shell_step("wait", "sleep 30")],
                RunExecutionState::Stopped,
            ),
        ] {
            let repo = temp.path().join(name);
            init_repo_with_commit(&repo);
            let req = tool_only_request(&repo, steps, temp.path().join(format!("rt-{name}")));
            let wait = Arc::clone(&wait);
            let events = run_with(req, move |control, event| {
                if matches!(event, RunnerEvent::StepStarted { step_id, .. } if step_id == "wait") {
                    wait.store(true, Ordering::SeqCst);
                    control.stop();
                }
            });
            assert_eq!(run_status(&events), Some(status), "{name}: {events:#?}");

            let (mut live, rebuilt) = live_and_rebuilt(&events);
            assert!(
                live.diffs
                    .iter()
                    .any(|file| file.path == "notes.txt" && !file.lines.is_empty()),
                "{name}: {:?}",
                live.diffs
            );
            assert!(rebuilt.diffs.iter().all(|file| file.lines.is_empty()));
            live.diffs = live
                .diffs
                .iter()
                .map(DiffFileChange::without_contents)
                .collect();
            assert_eq!(rebuilt, live, "{name}");
            assert_eq!(rebuilt.execution_state, status);
        }
        assert!(
            wait.load(Ordering::SeqCst),
            "the run to stop never got to its wait"
        );
    }

    /// A run held before it started starts again from a view of its own, as Bruk gives it one, so
    /// its history rebuilds the view it ends with (BRUK-165). So does the history of a run that
    /// Bruk quitting or Stop Run on a held run ended, which ends with the end the runner never
    /// sent: stopped, the step it was at stopped too.
    #[test]
    fn a_held_or_ended_runs_view_rebuilds_from_its_history() {
        let planned = |step_id: &str| PlannedStepSummary {
            step_id: step_id.to_owned(),
            node_path: path(step_id),
            title: step_id.to_owned(),
            actor_badge: "Claude".to_owned(),
            step_kind: "agent_task".to_owned(),
        };
        let started = RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 1,
            branch_name: String::new(),
            worktree_path: PathBuf::from("/repo"),
            is_isolated_worktree: false,
            steps: vec![planned("plan"), planned("review")],
            diagram: WorkflowDiagram::default(),
        };
        let finished = |status, total_duration_ms, summary: &str| RunnerEvent::RunFinished {
            workflow_started: true,
            status,
            total_duration_ms,
            total_tokens: 0,
            total_cost_micros: 0,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: summary.to_owned(),
            error: None,
        };
        let step_started = RunnerEvent::StepStarted {
            step_index: 0,
            node_path: path("plan"),
            step_id: "plan".to_owned(),
            title: "plan".to_owned(),
            actor_badge: "Claude".to_owned(),
            attempt: None,
            max_attempts: None,
            agent_info: Box::default(),
            git_info: Box::default(),
        };
        let mut held_report = RunHoldReport {
            checkout_attempts: None,
            before: HeldStep {
                index: 0,
                title: "plan".to_owned(),
                path: path("plan"),
            },
            blocked: AgentStepRef {
                step_id: "plan".to_owned(),
                title: "plan".to_owned(),
                agent: StepAgent {
                    provider: AgentProviderId::from_static("claude"),
                    model: None,
                },
            },
            hold: AgentHold {
                needs_sign_in: false,
                cause: "Claude's module is turned off".to_owned(),
            },
            ahead: Vec::new(),
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: None,
            resume: None,
        };

        // Held before it started, then started again once it could.
        let held = vec![
            started.clone(),
            RunnerEvent::RunHeld {
                report: Box::new(held_report.clone()),
            },
            finished(RunExecutionState::Frozen, 0, "Stopped before step 'plan'"),
        ];
        let (live, rebuilt) = live_and_rebuilt(&held);
        assert_eq!(rebuilt, live);
        assert_eq!(rebuilt.execution_state, RunExecutionState::Frozen);
        let again = vec![
            started.clone(),
            step_started.clone(),
            RunnerEvent::StepFinished {
                step_index: 0,
                node_path: path("plan"),
                status: RunStepStatus::Done,
                duration_ms: 65_000,
                output_preview: "planned".to_owned(),
                tokens_used: 10,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: true,
            },
            finished(
                RunExecutionState::Succeeded,
                65_000,
                "Completed 'Fix' (2 steps)",
            ),
        ];
        let (live, _) = live_and_rebuilt(&again);
        let history: Vec<RunnerEvent> = held.iter().chain(&again).cloned().collect();
        assert_eq!(run_view_from_history("repo", "Fix", 1, &history), live);

        // Bruk quit during its first step, or Stop Run ended it held at its second.
        held_report.before.index = 1;
        for (events, at) in [
            (vec![started.clone(), step_started.clone()], 0),
            (
                vec![
                    started.clone(),
                    RunnerEvent::RunHeld {
                        report: Box::new(held_report.clone()),
                    },
                    finished(RunExecutionState::NeedsSignIn, 1_000, "Needs sign-in"),
                ],
                1,
            ),
        ] {
            let mut live = live_and_rebuilt(&events).0;
            live.stop();
            let ended = finished(RunExecutionState::Stopped, 1_000, "Stopped 'Fix'");
            apply_runner_event_to_view_data(&mut live, &ended);
            let history: Vec<RunnerEvent> = events.into_iter().chain([ended]).collect();
            let rebuilt = run_view_from_history("repo", "Fix", 1, &history);
            assert_eq!(rebuilt, live);
            assert_eq!(rebuilt.execution_state, RunExecutionState::Stopped);
            assert_eq!(rebuilt.steps[at].status, RunStepStatus::Stopped);
            assert_eq!(rebuilt.subtitle, "Stopped 'Fix'");
        }
    }

    /// A run's view changes its status only as the one function for it allows (BRUK-166). A run
    /// the run view stopped doesn't run again when a step its runner started before it saw the
    /// stop starts, and its end stops that step, so its view reads as its history rebuilds it.
    /// The end its runner reports has the last word over the run view's Stop Run. Nothing moves a
    /// run that is over, and no run ends running.
    #[test]
    fn a_runs_view_changes_its_status_only_as_the_status_function_allows() {
        let planned = |step_id: &str| PlannedStepSummary {
            step_id: step_id.to_owned(),
            node_path: path(step_id),
            title: step_id.to_owned(),
            actor_badge: "Shell".to_owned(),
            step_kind: "shell_command".to_owned(),
        };
        let started = RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 1,
            branch_name: "bruk/fix".to_owned(),
            worktree_path: PathBuf::from("/repo"),
            is_isolated_worktree: false,
            steps: vec![planned("plan"), planned("review")],
            diagram: WorkflowDiagram::default(),
        };
        let step_started = |step_index: usize, step_id: &str| RunnerEvent::StepStarted {
            step_index,
            node_path: path(step_id),
            step_id: step_id.to_owned(),
            title: step_id.to_owned(),
            actor_badge: "Shell".to_owned(),
            attempt: None,
            max_attempts: None,
            agent_info: Box::default(),
            git_info: Box::default(),
        };
        let step_done = |step_index: usize, step_id: &str| RunnerEvent::StepFinished {
            step_index,
            node_path: path(step_id),
            status: RunStepStatus::Done,
            duration_ms: 1_000,
            output_preview: String::new(),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        };
        let finished = |status| RunnerEvent::RunFinished {
            workflow_started: true,
            status,
            total_duration_ms: 2_000,
            total_tokens: 0,
            total_cost_micros: 0,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: format!("{status:?}"),
            error: None,
        };
        let live_after = |events: &[RunnerEvent]| {
            let mut live = WorkflowRunViewData::starting("repo", "Fix", 1);
            for event in events {
                apply_runner_event_to_view_data(&mut live, event);
            }
            live
        };

        // Stop Run as the first step finishes: the second starts before the runner sees the stop.
        let before = [started.clone(), step_started(0, "plan")];
        let mut live = live_after(&before);
        assert!(live.stop());
        let after = [
            step_done(0, "plan"),
            step_started(1, "review"),
            finished(RunExecutionState::Stopped),
        ];
        for event in &after {
            apply_runner_event_to_view_data(&mut live, event);
            assert_eq!(
                live.execution_state,
                RunExecutionState::Stopped,
                "{event:?}"
            );
        }
        assert_eq!(live.steps[0].status, RunStepStatus::Done);
        assert_eq!(live.steps[1].status, RunStepStatus::Stopped);
        let history: Vec<RunnerEvent> = before.iter().chain(&after).cloned().collect();
        assert_eq!(run_view_from_history("repo", "Fix", 1, &history), live);

        // Stop Run as the last step finishes: the run had succeeded before its runner saw it.
        let mut live = live_after(&[started.clone(), step_started(0, "plan")]);
        assert!(live.stop());
        apply_runner_event_to_view_data(&mut live, &step_done(0, "plan"));
        apply_runner_event_to_view_data(&mut live, &finished(RunExecutionState::Succeeded));
        assert_eq!(live.execution_state, RunExecutionState::Succeeded);

        // Nothing moves a run that is over: it doesn't start a step, wait for approval, go on or
        // end again.
        for event in [
            step_started(1, "review"),
            RunnerEvent::ApprovalRequested {
                gate_id: "gate-run-1-1".to_owned(),
                step_index: 1,
                node_path: path("review"),
                step_title: "review".to_owned(),
                prompt: "Ship it?".to_owned(),
                branch_name: "bruk/fix".to_owned(),
                base_branch: "main".to_owned(),
                diff_summary: Vec::new(),
                choices: Default::default(),
            },
            RunnerEvent::RunResumed {
                step_index: 1,
                node_path: path("review"),
                branch_name: "bruk/fix".to_owned(),
                retried: false,
            },
            finished(RunExecutionState::Failed),
        ] {
            apply_runner_event_to_view_data(&mut live, &event);
            assert_eq!(
                live.execution_state,
                RunExecutionState::Succeeded,
                "{event:?}"
            );
        }
        assert!(!live.stop());
        assert!(!live.toggle_pause());
        assert!(!live.approve_review_gate());

        // No run ends running.
        let mut live = live_after(&[started, step_started(0, "plan")]);
        apply_runner_event_to_view_data(&mut live, &finished(RunExecutionState::Running));
        apply_runner_event_to_view_data(&mut live, &finished(RunExecutionState::NeedsApproval));
        assert_eq!(live.execution_state, RunExecutionState::Running);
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
        // Nothing reached the gate, so its wait has nothing to take.
        assert!(!control.has_pending_gate_decision());
        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_for_gate())
        };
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
        // The stale decision didn't reach the gate, so its wait has nothing to take.
        assert!(!control.has_pending_gate_decision());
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
            diagram: WorkflowDiagram::default(),
        };
        apply_runner_event_to_view_data(&mut view, &started);
        assert_eq!(view.usage, RunUsage::default());
    }

    #[test]
    fn a_run_starting_gives_each_step_its_id_and_kind() {
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        let planned = |step_id: &str, step_kind: &str| PlannedStepSummary {
            step_id: step_id.to_owned(),
            node_path: path(step_id),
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
            diagram: WorkflowDiagram::default(),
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
    fn planned_steps_come_from_the_graph_with_loops_open_and_each_steps_kind() {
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
        let mut request =
            tool_only_request(Path::new("/tmp"), vec![workflow, module], PathBuf::new());
        request.catalog = BrukCatalog::builtin_only();
        let planned = planned_steps(&WorkflowGraph::compile(&request.workflow, &request.catalog));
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
        // A loop's steps are under its id (BRUK-164).
        let paths: Vec<String> = planned
            .iter()
            .map(|step| step.node_path.to_string())
            .collect();
        assert_eq!(paths, ["fix/implement", "fix/test", "notify"]);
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

    /// A gate with choices of its own (BRUK-171) takes one of them, or Stop, and nothing else; the
    /// next gate opened without choices takes Approve and Request Changes again, and no choice.
    #[test]
    fn a_gate_with_choices_takes_only_one_of_them_or_stop() {
        let control = RunControlHandle::new();
        let pick = |id: &str| GateDecision::Choice {
            id: id.to_owned(),
            note: None,
        };
        control.open_gate_offering("gate-run-0", vec!["agent".to_owned(), "myself".to_owned()]);
        assert!(!control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));
        assert!(!control.resolve_gate("gate-run-0", GateDecision::RequestChanges { note: None }));
        assert!(!control.resolve_gate("gate-run-0", pick("nobody")));
        assert!(!control.resolve_gate("gate-run-1", pick("agent")));
        assert!(control.resolve_gate("gate-run-0", pick("agent")));
        assert!(!control.resolve_gate("gate-run-0", pick("myself")));
        assert_eq!(control.wait_for_gate(), pick("agent"));

        control.open_gate_offering("gate-run-1", vec!["agent".to_owned()]);
        assert!(control.resolve_gate("gate-run-1", GateDecision::Stop));
        assert_eq!(control.wait_for_gate(), GateDecision::Stop);

        control.open_gate("gate-run-2");
        assert!(!control.resolve_gate("gate-run-2", pick("agent")));
        assert!(control.resolve_gate("gate-run-2", GateDecision::Approve { note: None }));
    }

    /// A loop whose exit condition tests what was picked at its gate (BRUK-171) goes round until
    /// the person picks the choice it waits for; the gate's Inbox item and the run's view offer
    /// the gate's choices, and the steps after the loop read the choice and the note sent with it.
    #[test]
    fn a_loop_goes_round_until_its_gate_is_answered_with_the_choice_it_waits_for() {
        use factory_types::{ExitField, ExitOperator, GateChoice};
        use factory_workflows::definitions::ConditionDef;

        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let choices = vec![
            GateChoice {
                id: "again".to_owned(),
                label: "Another round".to_owned(),
                files: Vec::new(),
            },
            GateChoice {
                id: "done".to_owned(),
                label: "Done".to_owned(),
                files: Vec::new(),
            },
        ];
        let req = tool_only_request(
            &repo,
            vec![
                WorkflowNodeDef::Loop(LoopNodeDef {
                    id: "rounds".to_owned(),
                    name: "Rounds".to_owned(),
                    repeat: LoopRepeatMode::UntilCheckPasses,
                    max_attempts: 3,
                    wait_between: LoopWaitBetween::None,
                    pass_previous_outputs: true,
                    discard_file_changes: false,
                    stop_conditions: CaseWhen::default(),
                    exit_conditions: vec![ConditionDef {
                        step: "decide".to_owned(),
                        field: ExitField::Choice,
                        operator: ExitOperator::Equals,
                        expected: "done".to_owned(),
                    }],
                    steps: vec![
                        shell_step("work", "echo round >> rounds.txt"),
                        WorkflowNodeDef::ApprovalGate(ApprovalGateStepDef {
                            id: "decide".to_owned(),
                            name: "Decide".to_owned(),
                            prompt: "Another round?".to_owned(),
                            choices: choices.clone().into(),
                            on_failure: None,
                        }),
                    ],
                    on_failure: None,
                }),
                WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                    id: "after".to_owned(),
                    name: "after".to_owned(),
                    command: "printf '%s/%s' \"$CHOICE\" \"$NOTE\"".to_owned(),
                    env: BTreeMap::from([
                        ("CHOICE".to_owned(), "{{ steps.decide.choice }}".to_owned()),
                        ("NOTE".to_owned(), "{{ steps.decide.output }}".to_owned()),
                    ]),
                    on_failure: None,
                    writes: None,
                }),
            ],
            temp.path().join("rt"),
        );

        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        let mut asked = 0;
        let mut offered_in_view = Vec::new();
        let events = run_with(req, |control, event| {
            apply_runner_event_to_view_data(&mut view, event);
            if let RunnerEvent::ApprovalRequested {
                gate_id,
                step_index,
                choices: offered,
                ..
            } = event
            {
                assert_eq!(*offered, choices);
                offered_in_view.clone_from(&view.steps[*step_index].gate_choices);
                asked += 1;
                let (id, note) = if asked == 1 {
                    ("again", None)
                } else {
                    ("done", Some("Ship it".to_owned()))
                };
                assert!(control.resolve_gate(
                    gate_id,
                    GateDecision::Choice {
                        id: id.to_owned(),
                        note,
                    }
                ));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(asked, 2, "one round more, then done");
        assert_eq!(offered_in_view, choices);
        assert_eq!(
            fs::read_to_string(temp.path().join("rt/worktree/rounds.txt")).unwrap(),
            "round\nround\n"
        );
        let after = events.iter().rev().find_map(|event| match event {
            RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
            _ => None,
        });
        assert_eq!(after.as_deref(), Some("done/Ship it"));
    }

    /// Request Changes at a review gate directly in a loop (BRUK-172) is a failed step of the
    /// attempt, like any other there: with the gate last, the attempt doesn't pass, and the next
    /// one's steps read the note as `{{ loop.previous.<gate>.output }}`. Approve passes the
    /// attempt, and the run goes on after the loop without its `on_failure:`. The gate's card says
    /// which attempt it waits in.
    #[test]
    fn request_changes_in_a_review_loop_sends_the_work_back_with_its_note_until_approved() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            vec![
                WorkflowNodeDef::Loop(LoopNodeDef {
                    id: "review_loop".to_owned(),
                    name: "Review until approved".to_owned(),
                    repeat: LoopRepeatMode::UntilCheckPasses,
                    max_attempts: 3,
                    wait_between: LoopWaitBetween::None,
                    pass_previous_outputs: true,
                    discard_file_changes: false,
                    stop_conditions: CaseWhen::default(),
                    exit_conditions: Vec::new(),
                    steps: vec![
                        WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                            id: "implement".to_owned(),
                            name: "Implement".to_owned(),
                            command: "printf 'round:%s\\n' \"$NOTES\" >> rounds.txt".to_owned(),
                            env: BTreeMap::from([(
                                "NOTES".to_owned(),
                                "{{ loop.previous.review.output }}".to_owned(),
                            )]),
                            on_failure: None,
                            writes: None,
                        }),
                        WorkflowNodeDef::ApprovalGate(ApprovalGateStepDef {
                            id: "review".to_owned(),
                            name: "Review".to_owned(),
                            prompt: "Review the diff.".to_owned(),
                            choices: Default::default(),
                            on_failure: None,
                        }),
                    ],
                    on_failure: Some(FailureHandlerDef {
                        steps: vec![shell_step("report", "touch reported.txt")],
                        then: Some(HandlerThen::Fail),
                    }),
                }),
                WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                    id: "after".to_owned(),
                    name: "after".to_owned(),
                    command: "printf '%s/%s' \"$CHOICE\" \"$NOTE\"".to_owned(),
                    env: BTreeMap::from([
                        ("CHOICE".to_owned(), "{{ steps.review.choice }}".to_owned()),
                        ("NOTE".to_owned(), "{{ steps.review.output }}".to_owned()),
                    ]),
                    on_failure: None,
                    writes: None,
                }),
            ],
            temp.path().join("rt"),
        );

        let mut asked = 0;
        let events = run_with(req, |control, event| {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
                asked += 1;
                let decision = if asked == 1 {
                    GateDecision::RequestChanges {
                        note: Some("Rename the helper".to_owned()),
                    }
                } else {
                    GateDecision::Approve {
                        note: Some("Looks good".to_owned()),
                    }
                };
                assert!(control.resolve_gate(gate_id, decision));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(asked, 2, "sent back once, then approved");
        let worktree = temp.path().join("rt/worktree");
        assert_eq!(
            fs::read_to_string(worktree.join("rounds.txt")).unwrap(),
            "round:\nround:Rename the helper\n"
        );
        assert!(!worktree.join("reported.txt").exists());
        let gate_rounds: Vec<(Option<u32>, Option<u32>)> = events
            .iter()
            .filter_map(|event| match event {
                RunnerEvent::StepStarted {
                    step_id,
                    attempt,
                    max_attempts,
                    ..
                } if step_id == "review" => Some((*attempt, *max_attempts)),
                _ => None,
            })
            .collect();
        assert_eq!(gate_rounds, [(Some(1), Some(3)), (Some(2), Some(3))]);
        let after = events.iter().rev().find_map(|event| match event {
            RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
            _ => None,
        });
        assert_eq!(after.as_deref(), Some("approve/Looks good"));
    }

    /// A branch runs the first of its cases that holds (BRUK-173): the steps of the others are
    /// skipped, each a step of the run view of its own, numbered where the run decided, and the
    /// step after the branch reads which case it took.
    #[test]
    fn a_branch_runs_one_case_and_the_run_view_shows_the_others_skipped() {
        use factory_types::{ExitField, ExitOperator};
        use factory_workflows::definitions::{
            BranchCaseDef, BranchNodeDef, CaseWhen, ConditionDef,
        };

        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let size_is = |expected: &str| {
            CaseWhen::All(vec![ConditionDef {
                step: "size".to_owned(),
                field: ExitField::Stdout,
                operator: ExitOperator::Contains,
                expected: expected.to_owned(),
            }])
        };
        let nodes = vec![
            shell_step("size", "echo big"),
            WorkflowNodeDef::Branch(BranchNodeDef {
                id: "route".to_owned(),
                name: "Route".to_owned(),
                cases: vec![
                    BranchCaseDef {
                        id: Some("small".to_owned()),
                        when: size_is("small"),
                        steps: vec![shell_step("shrink", "echo shrink")],
                    },
                    BranchCaseDef {
                        id: Some("big".to_owned()),
                        when: size_is("big"),
                        steps: vec![shell_step("split", "echo split")],
                    },
                ],
                else_steps: Some(vec![shell_step("note", "echo note")]),
                on_failure: None,
            }),
            WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "after".to_owned(),
                name: "after".to_owned(),
                command: "echo took \"$CASE\"".to_owned(),
                env: BTreeMap::from([("CASE".to_owned(), "{{ steps.route.case }}".to_owned())]),
                on_failure: None,
                writes: None,
            }),
        ];
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        let events = run_with(
            tool_only_request(&repo, nodes, temp.path().join("rt")),
            |_, event| apply_runner_event_to_view_data(&mut view, event),
        );

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let skipped: Vec<(usize, String, String)> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepSkipped {
                    step_index,
                    step_id,
                    branch,
                    ..
                } => Some((*step_index, step_id.clone(), branch.to_string())),
                _ => None,
            })
            .collect();
        assert_eq!(
            skipped,
            [
                (1, "shrink".to_owned(), "route".to_owned()),
                (2, "note".to_owned(), "route".to_owned()),
            ]
        );
        let shown: Vec<(&str, RunStepStatus)> = view
            .steps
            .iter()
            .map(|step| (step.step_id.as_str(), step.status))
            .collect();
        assert_eq!(
            shown,
            [
                ("size", RunStepStatus::Done),
                ("shrink", RunStepStatus::Skipped),
                ("note", RunStepStatus::Skipped),
                ("split", RunStepStatus::Done),
                ("after", RunStepStatus::Done),
            ]
        );
        assert_eq!(
            view.steps[1].skipped_by.as_ref().map(ToString::to_string),
            Some("route".to_owned())
        );
        // The run's saved history shows the same once Bruk restarts.
        let saved: Vec<RunnerEvent> = events
            .iter()
            .map(|e| RunnerEvent::from_history_json(&e.to_history_json().unwrap()).unwrap())
            .collect();
        let rebuilt = run_view_from_history("repo", "Fix", 1, &saved);
        assert_eq!(
            rebuilt
                .steps
                .iter()
                .map(|step| (step.step_id.as_str(), step.status))
                .collect::<Vec<_>>(),
            shown
        );
        assert_eq!(rebuilt.steps[2].skipped_by, view.steps[2].skipped_by);
        assert_eq!(view.steps[1].node_path.to_string(), "route/shrink");
        let after = events.iter().rev().find_map(|e| match e {
            RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
            _ => None,
        });
        assert_eq!(after.as_deref().map(str::trim), Some("took big"));
    }

    fn run_status(events: &[RunnerEvent]) -> Option<RunExecutionState> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { status, .. } => Some(*status),
            _ => None,
        })
    }

    pub(crate) fn git_ok(dir: &Path, args: &[&str]) -> String {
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

    pub(crate) fn write_fake_cli(dir: &Path, name: &str, script: &str) {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A login shell's `PATH` as the run read it when it started: `bin`, then the system's
    /// folders. A fake CLI in `bin` is the one the run's steps find, whatever Bruk's own `PATH`
    /// (the tests') holds.
    pub(crate) fn login_shell_path_with(bin: PathBuf) -> factory_types::CommandPath {
        factory_types::CommandPath::Given(Ok(vec![
            bin,
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ]))
    }

    /// A run request with no module host, for workflows made of shell and GitHub steps.
    pub(crate) fn tool_only_request(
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
                max_parallel_steps: None,
            },
            catalog: BrukCatalog::builtin_only(),
            inputs: BTreeMap::new(),
            pull_request: None,
            checkout_retry: Default::default(),
            work_key: None,
            issue_key: None,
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
            command_path: factory_types::CommandPath::Bruk,
            ssh_auth_sock: None,
            runtime_root: Some(runtime_root),
            agent_modules: AgentModules::none(),
            sandbox_network: SandboxNetworkPolicy::default(),
            access: RunAccess::new(),
            resume: None,
            subagents: SubagentSettings::default(),
            step_timeout: None,
            test_hooks: TestHooks::default(),
            parallel_steps: 4,
            keep_failed_lane_copies: false,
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
        project_secret_resolver("API_KEY", value)
    }

    pub(crate) fn project_secret_resolver(
        name: &str,
        value: &str,
    ) -> (Arc<MemoryStore>, Arc<SecretResolver>) {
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
                source: SecretSource::Keychain,
                state: SecretState::Ready,
                description: String::new(),
                preview: None,
                created_at: 0,
                updated_at: 0,
                last_used_at: None,
                expires_on: None,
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
            on_failure: None,
            writes: None,
        })
    }

    /// An issue source for the issue steps: it records what it's asked, fails a comment with
    /// `comment_error` and an added label with `label_error`.
    pub(super) struct FakeIssues {
        id: &'static str,
        pub(super) calls: Mutex<Vec<String>>,
        comment_error: Option<String>,
        label_error: Option<String>,
    }

    impl factory_module_api::issues::IssueSourceProvider for FakeIssues {
        fn descriptor(&self) -> factory_module_api::issues::IssueSourceDescriptor {
            factory_module_api::issues::IssueSourceDescriptor::new(
                factory_module_api::IssueSourceId::from_static(self.id),
                "Tracker",
                "Tk",
            )
            .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])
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
            target: WorkTarget,
            body: &str,
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls.lock().unwrap().push(format!(
                "comment {} {}#{}: {body}",
                project.name,
                target.kind.as_str(),
                target.number
            ));
            match &self.comment_error {
                Some(error) => Err(factory_module_api::ModuleError::other(error.clone())),
                None => Ok(()),
            }
        }

        fn update_labels(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            target: WorkTarget,
            add: &[String],
            remove: &[String],
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls.lock().unwrap().push(format!(
                "labels {}#{}: +{add:?} -{remove:?}",
                target.kind.as_str(),
                target.number
            ));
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
            target: WorkTarget,
            status: &str,
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls.lock().unwrap().push(format!(
                "status {}#{}: {status}",
                target.kind.as_str(),
                target.number
            ));
            Ok(())
        }
    }

    struct FakeIssuesModule(Arc<FakeIssues>, Arc<FakeIssues>);

    impl factory_module_api::Module for FakeIssuesModule {
        fn manifest(&self) -> factory_module_api::ModuleManifest {
            factory_module_api::ModuleManifest::new(
                factory_module_api::ModuleId::from_static("acme.tracker"),
                "Tracker Kit",
                "1",
            )
            .with_issue_source(factory_module_api::IssueSourceId::from_static(self.0.id))
            .with_issue_source(factory_module_api::IssueSourceId::from_static(self.1.id))
        }

        fn issue_sources(&self) -> Vec<Arc<dyn factory_module_api::issues::IssueSourceProvider>> {
            vec![self.0.clone(), self.1.clone()]
        }
    }

    /// A running module host with `issues` as the issue source `tracker`, and the run's issue
    /// #7 coming from it.
    fn with_issue_source(
        req: &mut WorkflowRunRequest,
        temp: &Path,
        issues: Arc<FakeIssues>,
    ) -> Arc<factory_modules::ModuleHost> {
        with_issue_sources(req, temp, issues, other_issues())
    }

    fn other_issues() -> Arc<FakeIssues> {
        Arc::new(FakeIssues {
            id: "other",
            calls: Mutex::new(Vec::new()),
            comment_error: None,
            label_error: None,
        })
    }

    fn with_issue_sources(
        req: &mut WorkflowRunRequest,
        temp: &Path,
        issues: Arc<FakeIssues>,
        other: Arc<FakeIssues>,
    ) -> Arc<factory_modules::ModuleHost> {
        let host = Arc::new(factory_modules::ModuleHost::start(
            factory_modules::ModuleHostConfig::new(temp.join("modules")),
            vec![Arc::new(FakeIssuesModule(other, issues))],
        ));
        assert!(host.failures().is_empty(), "{:?}", host.failures());
        req.agent_modules = AgentModules::new(
            factory_modules::ModuleHostSlot::running(Arc::clone(&host)),
            Vec::<AgentProviderId>::new(),
        );
        req.work_key = Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new("marketing"),
            factory_types::WorkKind::Issue,
            7,
        ));
        let original = RunIssueSource {
            source_id: factory_types::ProjectSourceId::new("marketing"),
            id: "tracker".to_owned(),
            name: "Tracker".to_owned(),
            module_name: "Tracker Kit".to_owned(),
            project: IssueProject::new(1, "repo", temp),
        };
        let other = RunIssueSource {
            source_id: factory_types::ProjectSourceId::new("engineering"),
            id: "other".to_owned(),
            ..original.clone()
        };
        req.issue_source =
            RunIssueSource::for_work(req.work_key.as_ref().unwrap(), [other, original]);
        host
    }

    pub(super) fn recording_issue_module() -> (Arc<dyn factory_module_api::Module>, Arc<FakeIssues>)
    {
        let issues = fake_issues(None, None);
        (
            Arc::new(FakeIssuesModule(other_issues(), issues.clone())),
            issues,
        )
    }

    fn fake_issues(comment_error: Option<&str>, label_error: Option<&str>) -> Arc<FakeIssues> {
        Arc::new(FakeIssues {
            id: "tracker",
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
                    on_failure: None,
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
                    choices: Default::default(),
                    on_failure: None,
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
    pub(crate) fn repo_with_origin(root: &Path) -> (PathBuf, PathBuf) {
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
    fn open_pull_request_commits_the_worktree_pushes_the_branch_and_uses_gh_from_the_runs_path() {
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
                    on_failure: None,
                    writes: None,
                }),
                WorkflowNodeDef::OpenPullRequest(OpenPullRequestStepDef {
                    id: "pr".to_owned(),
                    name: "Open PR".to_owned(),
                    title: "Fix status".to_owned(),
                    body: "Body".to_owned(),
                    draft: None,
                    on_failure: None,
                }),
            ],
            temp.path().join("rt"),
        );
        req.command_path = login_shell_path_with(bin);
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

    /// What a run that failed at a step that can run again reports (BRUK-250), if it does.
    fn retry_report(events: &[RunnerEvent]) -> Option<RunRetryReport> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFailedAtStep { report } => Some((**report).clone()),
            _ => None,
        })
    }

    /// Where `report` says Retry Step runs its step again from, as a Bruk that opened again since
    /// the run failed reads it back.
    fn saved_and_read(report: &RunRetryReport) -> RunResume {
        serde_json::from_str(&serde_json::to_string(&report.resume).unwrap()).unwrap()
    }

    /// An Open pull request step whose commit a `pre-commit` hook refused fails the run with
    /// somewhere to run it again from (BRUK-250). Once the hook is fixed, Retry Step commits,
    /// pushes and opens the pull request in the run's worktree, as the same step of the run view,
    /// and the run succeeds without running the steps before it again.
    #[test]
    fn retry_step_runs_a_pull_request_step_that_failed_at_its_commit_again_and_the_run_succeeds() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let hooks = repo.join(".git/hooks");
        write_fake_cli(
            &hooks,
            "pre-commit",
            "#!/bin/sh\necho 'lint: status.txt is broken' >&2\nexit 1\n",
        );
        let bin = temp.path().join("bin");
        let gh_log = temp.path().join("gh.log");
        write_fake_cli(
            &bin,
            "gh",
            &format!(
                "#!/bin/sh\necho called >> '{}'\necho https://github.com/acme/repo/pull/9\n",
                gh_log.display()
            ),
        );
        let fixes = temp.path().join("fixes.log");
        let fix = format!("echo fixed > status.txt; echo ran >> '{}'", fixes.display());
        let mut req = tool_only_request(
            &repo,
            vec![shell_step("fix", &fix), pr_step()],
            temp.path().join("rt"),
        );
        req.command_path = login_shell_path_with(bin);

        let failed = run_to_end(req.clone());
        assert_eq!(
            run_status(&failed),
            Some(RunExecutionState::Failed),
            "{failed:#?}"
        );
        let error = run_error(&failed).unwrap_or_default();
        assert!(error.contains("git commit"), "{error}");
        assert!(!gh_log.exists(), "gh was called after the commit failed");
        let report = retry_report(&failed).expect("Retry Step is offered");
        assert_eq!(report.step.index, 1);
        assert_eq!(report.step.title, "Open PR");
        assert_eq!(report.step.path.to_string(), "pr");
        assert_eq!(
            report.resume.failed_step,
            Some(RetryableStep::OpenPullRequest)
        );
        assert_eq!(report.resume.held_at_step, Some(RunStepStatus::Failed));
        assert_eq!(report.resume.positions.len(), 1);
        assert_eq!(report.resume.positions[0].step_index, Some(1));
        assert!(report.resume.working_dir.is_dir());

        // Fixed, the hook lets the commit through.
        write_fake_cli(&hooks, "pre-commit", "#!/bin/sh\nexit 0\n");
        req.resume = Some(saved_and_read(&report));
        let retried = run_to_end(req);
        assert_eq!(
            run_status(&retried),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&retried)
        );
        assert!(retried.iter().any(|e| matches!(
            e,
            RunnerEvent::RunResumed {
                step_index: 1,
                retried: true,
                ..
            }
        )));
        let started: Vec<usize> = retried
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepStarted { step_index, .. } => Some(*step_index),
                _ => None,
            })
            .collect();
        assert_eq!(started, [1]);
        assert_eq!(fs::read_to_string(&fixes).unwrap(), "ran\n");
        assert_eq!(
            step_finished(&retried, 1),
            Some((
                RunStepStatus::Done,
                "https://github.com/acme/repo/pull/9".to_owned()
            ))
        );
        assert_eq!(
            git_ok(&origin, &["log", "-1", "--format=%s", "agent/fix-run-1"]),
            "Fix status"
        );
        assert!(retry_report(&retried).is_none());

        // Its view goes from failed back to running, and ends succeeded, with one Open PR step
        // whose transcript says where the second attempt began.
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        for event in &failed {
            apply_runner_event_to_view_data(&mut view, event);
        }
        assert_eq!(view.execution_state, RunExecutionState::Failed);
        assert_eq!(view.active_step_index, 1);
        for event in &retried {
            apply_runner_event_to_view_data(&mut view, event);
        }
        assert_eq!(view.execution_state, RunExecutionState::Succeeded);
        assert_eq!(view.steps.len(), 2);
        assert_eq!(view.steps[1].status, RunStepStatus::Done);
        assert!(view.steps[1].transcript.iter().any(|entry| matches!(
            entry,
            StepTranscriptEntry::Notice { message } if message == RETRY_STEP_NOTICE
        )));
    }

    /// A shell step the run failed at runs again with Retry Step once what it checks is fixed, in
    /// its own row, from where a Bruk that opened again since reads it (BRUK-250). Its
    /// `on_failure:` step, which ran when it failed, doesn't run again, and the run goes on after
    /// it.
    #[test]
    fn retry_step_runs_a_failed_shell_step_again_and_the_run_goes_on_past_its_handler() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let marker = temp.path().join("fixed");
        let notes = temp.path().join("notes.log");
        let check = WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
            id: "check".to_owned(),
            name: "Check".to_owned(),
            command: format!("test -f '{}'", marker.display()),
            env: BTreeMap::new(),
            on_failure: Some(FailureHandlerDef {
                steps: vec![shell_step(
                    "note",
                    &format!("echo noted >> '{}'", notes.display()),
                )],
                then: None,
            }),
            writes: None,
        });
        let mut req = tool_only_request(
            &repo,
            vec![
                shell_step("prepare", "echo ready"),
                check,
                shell_step("after", "echo after > after.txt"),
            ],
            temp.path().join("rt"),
        );

        let failed = run_to_end(req.clone());
        assert_eq!(run_status(&failed), Some(RunExecutionState::Failed));
        assert_eq!(step_status(&failed, 2), Some(RunStepStatus::Done));
        let report = retry_report(&failed).expect("Retry Step is offered");
        assert_eq!(report.step.index, 1);
        assert_eq!(report.step.title, "Check");
        assert_eq!(report.resume.failed_step, Some(RetryableStep::ShellCommand));
        assert_eq!(report.resume.next_step_index, 3);

        fs::write(&marker, "").unwrap();
        req.resume = Some(saved_and_read(&report));
        let retried = run_to_end(req);
        assert_eq!(
            run_status(&retried),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&retried)
        );
        let started: Vec<(usize, String)> = retried
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepStarted {
                    step_index,
                    step_id,
                    ..
                } => Some((*step_index, step_id.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(started, [(1, "check".to_owned()), (3, "after".to_owned())]);
        assert_eq!(fs::read_to_string(&notes).unwrap(), "noted\n");
        assert_eq!(step_notices(&retried, 1), [RETRY_STEP_NOTICE]);
        assert!(report.resume.working_dir.join("after.txt").exists());
    }

    /// A run that fails at a `fail` step, or as a loop runs out of attempts, has no step for Retry
    /// Step to run again (BRUK-250), even when the step that failed in the loop was a shell
    /// command.
    #[test]
    fn retry_step_isnt_offered_for_a_fail_step_or_a_loop_out_of_attempts() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let fail = WorkflowNodeDef::Fail(FailStepDef {
            id: "stop".to_owned(),
            name: "Stop".to_owned(),
            message: "Not today".to_owned(),
            on_failure: None,
        });
        let events = run_to_end(tool_only_request(
            &repo,
            vec![shell_step("build", "echo built"), fail],
            temp.path().join("rt"),
        ));
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert!(retry_report(&events).is_none());

        let events = run_to_end(tool_only_request(
            &repo,
            loop_with_handler(report_failure_step()),
            temp.path().join("rt-loop"),
        ));
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert!(retry_report(&events).is_none());
    }

    /// A pull request step that runs again after it opened its pull request (Retry Step,
    /// BRUK-250) takes the one `gh` finds open for the branch already, and says so.
    #[test]
    fn a_pull_request_step_takes_the_pull_request_open_for_its_branch_already() {
        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        let bin = temp.path().join("bin");
        write_fake_cli(
            &bin,
            "gh",
            "#!/bin/sh\necho 'a pull request for branch \"agent/fix-run-1\" into branch \"main\" already exists:' >&2\necho https://github.com/acme/repo/pull/9 >&2\nexit 1\n",
        );
        let mut req = tool_only_request(
            &repo,
            vec![shell_step("fix", "echo fixed > status.txt"), pr_step()],
            temp.path().join("rt"),
        );
        req.command_path = login_shell_path_with(bin);

        let events = run_to_end(req);
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            step_finished(&events, 1),
            Some((
                RunStepStatus::Done,
                "https://github.com/acme/repo/pull/9".to_owned()
            ))
        );
        assert_eq!(
            step_notices(&events, 1),
            ["A pull request for this branch is open already: https://github.com/acme/repo/pull/9"]
        );
    }

    /// A command in a step's transcript, as its `Run` entry shows it.
    #[derive(Debug)]
    struct RanCommand {
        target: String,
        status: String,
        tone: factory_workflows::workflow_run::ToolStatusTone,
        /// Its output lines, each with its badge.
        lines: Vec<(Option<String>, String)>,
        expanded: bool,
    }

    /// The commands in the transcript of the step at `step_index`.
    fn step_commands(events: &[RunnerEvent], step_index: usize) -> Vec<RanCommand> {
        events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::TranscriptAppended {
                    step_index: index,
                    entry:
                        StepTranscriptEntry::ToolCall {
                            verb,
                            target,
                            status_text,
                            status_tone,
                            output_lines,
                            expanded,
                        },
                    ..
                } if *index == step_index => {
                    assert_eq!(verb, "Run");
                    Some(RanCommand {
                        target: target.clone(),
                        status: status_text.clone(),
                        tone: *status_tone,
                        lines: output_lines
                            .iter()
                            .map(|line| (line.badge.clone(), line.text.clone()))
                            .collect(),
                        expanded: *expanded,
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// A Personal Access Token a pull request step runs `gh` with, which its transcript must
    /// never show.
    const PR_TOKEN: &str = "ghp_transcriptToken0123456789abcdef";

    /// An Open pull request step whose commit a `pre-commit` hook refuses shows in its
    /// transcript each `git` command it ran, and the `git commit` expanded, with its exit code
    /// and all git said, not just its last lines, redacted (BRUK-249). The run view shows it on
    /// the step.
    #[test]
    fn a_pull_request_step_that_fails_at_its_commit_shows_the_commit_and_all_git_said() {
        use factory_workflows::workflow_run::ToolStatusTone;

        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        write_fake_cli(
            &repo.join(".git/hooks"),
            "pre-commit",
            &format!(
                "#!/bin/sh\necho 'lint: status.txt is broken' >&2\necho 'lint: line 1: want fixed' >&2\necho 'lint: line 2: trailing space' >&2\necho 'lint: found {PR_TOKEN} in status.txt' >&2\nexit 1\n"
            ),
        );
        let bin = temp.path().join("bin");
        let gh_log = temp.path().join("gh.log");
        write_fake_cli(
            &bin,
            "gh",
            &format!("#!/bin/sh\necho called >> '{}'\n", gh_log.display()),
        );
        let mut req = tool_only_request(
            &repo,
            vec![shell_step("fix", "echo fixed > status.txt"), pr_step()],
            temp.path().join("rt"),
        );
        req.command_path = login_shell_path_with(bin);
        req.github_auth = Some(GitHubAuth::PersonalToken(PR_TOKEN.to_owned()));

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Failed),
            "{events:#?}"
        );
        assert!(!gh_log.exists(), "gh was called after the commit failed");
        let commands = step_commands(&events, 1);
        let ran: Vec<(&str, &str)> = commands
            .iter()
            .map(|c| (c.target.as_str(), c.status.as_str()))
            .collect();
        assert_eq!(
            ran,
            [
                ("git rev-parse --abbrev-ref HEAD", "exit 0"),
                ("git status --porcelain", "exit 0"),
                ("git add -A", "exit 0"),
                ("git commit --quiet -m 'Fix status'", "exit 1"),
            ]
        );
        let commit = &commands[3];
        assert_eq!(commit.tone, ToolStatusTone::Error);
        assert!(commit.expanded, "the failed commit is folded");
        let err = |text: &str| (Some("ERR".to_owned()), text.to_owned());
        assert_eq!(
            commit.lines,
            [
                err("lint: status.txt is broken"),
                err("lint: line 1: want fixed"),
                err("lint: line 2: trailing space"),
                err("lint: found [secret:internal] in status.txt"),
            ]
        );
        assert!(
            commands[..3]
                .iter()
                .all(|c| c.tone == ToolStatusTone::Success && !c.expanded),
            "{commands:?}"
        );
        assert!(step_notices(&events, 1).is_empty());
        let shown = format!("{events:?}");
        assert!(!shown.contains(PR_TOKEN), "{shown}");

        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        for event in &events {
            apply_runner_event_to_view_data(&mut view, event);
        }
        let step = &view.steps[1];
        assert_eq!(step.status, RunStepStatus::Failed);
        assert!(
            step.transcript.iter().any(|entry| matches!(
                entry,
                StepTranscriptEntry::ToolCall { target, status_text, expanded: true, .. }
                    if target == "git commit --quiet -m 'Fix status'" && status_text == "exit 1"
            )),
            "{:?}",
            step.transcript
        );
    }

    /// An Open pull request step that opens its pull request lists in its transcript what it
    /// ran: the commit, the push, and `gh pr create` with the URL `gh` printed, folded, and
    /// the token `gh` ran with in none of them (BRUK-249).
    #[test]
    fn a_pull_request_step_lists_its_commit_push_and_gh_pr_create_in_its_transcript() {
        use factory_workflows::workflow_run::ToolStatusTone;

        let temp = TempDir::new().unwrap();
        let (_origin, repo) = repo_with_origin(temp.path());
        let bin = temp.path().join("bin");
        write_fake_cli(
            &bin,
            "gh",
            "#!/bin/sh\necho \"signed in with $GH_TOKEN\" >&2\necho https://github.com/acme/repo/pull/9\n",
        );
        let mut req = tool_only_request(
            &repo,
            vec![shell_step("fix", "echo fixed > status.txt"), pr_step()],
            temp.path().join("rt"),
        );
        req.command_path = login_shell_path_with(bin);
        req.github_auth = Some(GitHubAuth::PersonalToken(PR_TOKEN.to_owned()));

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let commands = step_commands(&events, 1);
        let ran: Vec<&str> = commands.iter().map(|c| c.target.as_str()).collect();
        assert_eq!(
            ran,
            [
                "git rev-parse --abbrev-ref HEAD",
                "git status --porcelain",
                "git add -A",
                "git commit --quiet -m 'Fix status'",
                "git push --quiet -u origin agent/fix-run-1",
                "gh pr create --head agent/fix-run-1 --title 'Fix status' --base main --body …",
            ]
        );
        assert!(
            commands
                .iter()
                .all(|c| c.status == "exit 0" && c.tone == ToolStatusTone::Success && !c.expanded),
            "{commands:?}"
        );
        assert_eq!(commands[1].lines, [(None, " M status.txt".to_owned())]);
        assert_eq!(
            commands[5].lines,
            [
                (None, "https://github.com/acme/repo/pull/9".to_owned()),
                (
                    Some("ERR".to_owned()),
                    "signed in with [secret:internal]".to_owned()
                ),
            ]
        );
        let shown = format!("{events:?}");
        assert!(!shown.contains(PR_TOKEN), "{shown}");
    }

    #[test]
    fn issue_steps_write_only_to_the_original_source_and_failed_label_updates_fail_the_step() {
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
                    on_failure: None,
                }),
                WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                    id: "done".to_owned(),
                    name: "Done".to_owned(),
                    add_labels: Vec::new(),
                    remove_labels: vec!["agent-ready".to_owned()],
                    status: Some("closed".to_owned()),
                    on_failure: None,
                }),
                WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                    id: "label".to_owned(),
                    name: "Label".to_owned(),
                    add_labels: vec!["triage".to_owned()],
                    remove_labels: Vec::new(),
                    status: None,
                    on_failure: None,
                }),
            ],
            temp.path().join("rt"),
        );
        let issues = fake_issues(None, Some("'triage' not found"));
        let other = other_issues();
        let _host = with_issue_sources(
            &mut req,
            temp.path(),
            Arc::clone(&issues),
            Arc::clone(&other),
        );
        let events = run_to_end(req);
        assert!(other.calls.lock().unwrap().is_empty());
        assert_eq!(
            *issues.calls.lock().unwrap(),
            [
                "comment repo issue#7: Working on it",
                "labels issue#7: +[] -[\"agent-ready\"]",
                "status issue#7: closed",
                "labels issue#7: +[\"triage\"] -[]",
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

    /// An issue its source names by a key is named by it in what the issue steps say they did.
    #[test]
    fn issue_steps_name_the_issue_by_its_source_key() {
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
                    on_failure: None,
                }),
                WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                    id: "done".to_owned(),
                    name: "Done".to_owned(),
                    add_labels: Vec::new(),
                    remove_labels: vec!["agent-ready".to_owned()],
                    status: Some("closed".to_owned()),
                    on_failure: None,
                }),
                WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                    id: "label".to_owned(),
                    name: "Label".to_owned(),
                    add_labels: vec!["triage".to_owned()],
                    remove_labels: Vec::new(),
                    status: None,
                    on_failure: None,
                }),
            ],
            temp.path().join("rt"),
        );
        let issues = fake_issues(None, None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));
        req.issue_key = Some("MKT-7".to_owned());
        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        let previews: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            previews,
            [
                "Posted comment on MKT-7 in Tracker",
                "Updated MKT-7 in Tracker and moved it to 'closed'",
                "Updated labels on MKT-7 in Tracker",
            ]
        );
    }

    #[test]
    fn issue_steps_keep_same_numbered_issues_and_pull_requests_separate() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        git_ok(&origin, &["update-ref", "refs/pull/7/head", "main"]);
        let issues = fake_issues(None, None);
        let request = |name: &str, status: &str| {
            tool_only_request(
                &repo,
                vec![
                    WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                        id: "comment".to_owned(),
                        name: "Comment".to_owned(),
                        body: name.to_owned(),
                        on_failure: None,
                    }),
                    WorkflowNodeDef::SetIssueStatus(SetIssueStatusStepDef {
                        id: "update".to_owned(),
                        name: "Update".to_owned(),
                        add_labels: vec![name.to_owned()],
                        remove_labels: vec!["agent-working".to_owned()],
                        status: Some(status.to_owned()),
                        on_failure: None,
                    }),
                ],
                temp.path().join(name),
            )
        };
        let mut issue = request("triage", "open");
        let _host = with_issue_source(&mut issue, temp.path(), issues.clone());
        let mut pr = request("review", "merged");
        pr.agent_modules = issue.agent_modules.clone();
        pr.issue_source = issue.issue_source.clone();
        pr.work_key = issue.work_key.clone();
        pr.work_key.as_mut().unwrap().kind = WorkKind::PullRequest;
        pr.pull_request = Some(factory_module_api::issues::PullRequest::new(
            "topic",
            "main",
            run_git(&repo, &["rev-parse", "HEAD"]).unwrap(),
            false,
            "refs/pull/7/head",
        ));
        for req in [issue, pr] {
            assert_eq!(
                run_status(&run_to_end(req)),
                Some(RunExecutionState::Succeeded)
            );
        }
        assert_eq!(
            *issues.calls.lock().unwrap(),
            [
                "comment repo issue#7: triage",
                "labels issue#7: +[\"triage\"] -[\"agent-working\"]",
                "status issue#7: open",
                "comment repo pull_request#7: review",
                "labels pull_request#7: +[\"review\"] -[\"agent-working\"]",
                "status pull_request#7: merged",
            ]
        );
    }

    #[test]
    fn issue_steps_never_redirect_missing_sources() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            vec![WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
                id: "comment".to_owned(),
                name: "Comment".to_owned(),
                body: "Working on it".to_owned(),
                on_failure: None,
            })],
            temp.path().join("rt"),
        );
        let issues = fake_issues(None, None);
        let other = other_issues();
        let _host = with_issue_sources(&mut req, temp.path(), issues.clone(), other.clone());

        // Even an ID matching a registered module isn't a configured connection.
        req.work_key.as_mut().unwrap().source_id = factory_types::ProjectSourceId::new("other");
        req.issue_source =
            RunIssueSource::for_work(req.work_key.as_ref().unwrap(), req.issue_source);
        assert!(req.issue_source.is_none());
        assert!(
            run_error(&run_to_end(req))
                .unwrap()
                .contains("no longer configured")
        );
        assert!(issues.calls.lock().unwrap().is_empty());
        assert!(other.calls.lock().unwrap().is_empty());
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
                on_failure: None,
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
                on_failure: None,
            })],
            temp.path().join("rt2"),
        );
        req.work_key = None;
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
            on_failure: None,
            writes: None,
        })]
    }

    pub(crate) fn pull_request_run(
        repo: &Path,
        runtime: PathBuf,
        fetch_ref: &str,
    ) -> WorkflowRunRequest {
        let mut req = tool_only_request(repo, touch_marker_step(), runtime);
        req.use_isolated_worktrees = false;
        req.test_hooks.checkout_wait = Some(Arc::new(|_| {}));
        req.work_key = Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new("github"),
            WorkKind::PullRequest,
            7,
        ));
        req.pull_request = Some(factory_module_api::issues::PullRequest::new(
            "fork-topic",
            "main",
            run_git(repo, &["rev-parse", "HEAD"]).unwrap(),
            false,
            fetch_ref,
        ));
        req
    }

    #[test]
    fn pull_request_checkout_waits_only_between_attempts() {
        let temp = TempDir::new().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        for retries in [0, 3] {
            let mut req = pull_request_run(&repo, runtime.clone(), "refs/pull/7/head");
            req.checkout_retry = factory_types::CheckoutRetrySettings {
                retries,
                delay_seconds: 37,
            };
            let waits = Arc::new(Mutex::new(Vec::new()));
            let clock = Arc::clone(&waits);
            req.test_hooks.checkout_wait =
                Some(Arc::new(move |delay| clock.lock().unwrap().push(delay)));
            let result = prepare_checkout(&req, &runtime, &RunControlHandle::new());
            assert!(
                matches!(result, Err(RunnerError::PullRequestCheckout { attempts, reason })
                if attempts == 1 + u16::from(retries) && reason.contains("Couldn't fetch"))
            );
            assert_eq!(
                *waits.lock().unwrap(),
                vec![Duration::from_secs(37); usize::from(retries)]
            );
        }
    }

    #[test]
    fn pull_request_checkout_recovers_from_missing_ref_then_occupied_worktree() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let tree = runtime.join(RUN_WORKTREE_DIR);
        fs::create_dir_all(&tree).unwrap();
        let occupied = tree.join("occupied");
        fs::write(&occupied, "x").unwrap();
        let reference = "refs/pull/7/head";
        let mut req = pull_request_run(&repo, runtime, reference);
        let waits = Arc::new(Mutex::new(0));
        let clock = Arc::clone(&waits);
        req.test_hooks.checkout_wait = Some(Arc::new(move |delay| {
            assert_eq!(delay, Duration::from_secs(10));
            let mut count = clock.lock().unwrap();
            *count += 1;
            match *count {
                1 => {
                    git_ok(&origin, &["update-ref", reference, "main"]);
                }
                2 => fs::remove_file(&occupied).unwrap(),
                _ => panic!("unexpected extra wait"),
            }
        }));
        let events = run_to_end(req);
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{events:?}"
        );
        assert_eq!(*waits.lock().unwrap(), 2);
        assert!(tree.join("marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
    }

    #[test]
    fn stopping_during_checkout_delay_prevents_the_next_attempt() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let reference = "refs/pull/7/head";
        let mut req = pull_request_run(&repo, runtime.clone(), reference);
        let control = RunControlHandle::new();
        let stop = control.clone();
        req.test_hooks.checkout_wait = Some(Arc::new(move |_| {
            git_ok(&origin, &["update-ref", reference, "main"]);
            stop.stop();
        }));
        assert!(matches!(
            prepare_checkout(&req, &runtime, &control),
            Err(RunnerError::Stopped)
        ));
        assert!(!runtime.join(RUN_WORKTREE_DIR).exists());
    }

    #[test]
    fn pull_request_run_fetches_the_updated_fork_tip_from_origin() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        let req = pull_request_run(&repo, runtime.clone(), reference);

        // The author pushes a new commit after selection. Only the provider's
        // pull ref is published in the project remote.
        let fork = temp.path().join("fork");
        git_ok(
            temp.path(),
            &["clone", "-q", origin.to_str().unwrap(), "fork"],
        );
        git_ok(&fork, &["checkout", "-qb", "fork-topic"]);
        fs::write(fork.join("status.txt"), "fixed").unwrap();
        git_ok(
            &fork,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--no-gpg-sign",
                "-qam",
                "fix",
            ],
        );
        git_ok(&fork, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        // The project already has a local branch of that name, with unsaved work.
        git_ok(&repo, &["checkout", "-qb", "fork-topic"]);
        fs::write(repo.join("status.txt"), "local edits").unwrap();
        let fetched = repo.join(".git/FETCH_HEAD");
        fs::write(&fetched, "unrelated fetch").unwrap();

        let events = run_to_end(req);
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let tree = runtime.join(RUN_WORKTREE_DIR);
        assert_eq!(
            run_git(&tree, &["rev-parse", "HEAD"]),
            run_git(&fork, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            git_ok(&tree, &["branch", "--show-current"]),
            "agent/pr-7-run-1"
        );
        assert_eq!(git_ok(&repo, &["branch", "--show-current"]), "fork-topic");
        assert_eq!(
            fs::read_to_string(repo.join("status.txt")).unwrap(),
            "local edits"
        );
        assert!(tree.join("marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
        assert_eq!(fs::read_to_string(fetched).unwrap(), "unrelated fetch");
        assert!(
            run_git(&repo, &["for-each-ref", "refs/bruk/fetch"])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pull_request_run_shows_the_proposal_and_run_edits_since_the_target_merge_base() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let reference = "refs/pull/7/head";
        let mut req = pull_request_run(&repo, temp.path().join("rt"), reference);
        req.pull_request.as_mut().unwrap().base = "release/v1".into();

        // The release has changes absent from main, then advances independently.
        fs::write(repo.join("release.txt"), "v1").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-qm", "release"]);
        fs::write(repo.join("status.txt"), "proposed").unwrap();
        git_ok(&repo, &["commit", "-qam", "proposal"]);
        git_ok(&repo, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        git_ok(&repo, &["checkout", "-q", "HEAD~"]);
        fs::write(repo.join("release.txt"), "v1.1").unwrap();
        git_ok(&repo, &["commit", "-qam", "advance release"]);
        git_ok(
            &repo,
            &["push", "-q", "origin", "HEAD:refs/heads/release/v1"],
        );
        git_ok(&repo, &["branch", "-dr", "origin/release/v1"]);

        let events = run_to_end(req);
        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        let updates: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                RunnerEvent::DiffUpdated { diffs } => Some(diff_paths(diffs)),
                _ => None,
            })
            .collect();
        assert_eq!(
            updates,
            [vec!["status.txt"], vec!["marker.txt", "status.txt"]]
        );
        assert!(git_ok(&repo, &["branch", "-r", "--list", "origin/release/v1"]).is_empty());
        assert!(git_ok(&origin, &["branch", "--list", "fork-topic"]).is_empty());
    }

    #[test]
    fn pull_request_run_leaves_an_explicit_push_to_the_shell_and_remote() {
        for rejected in [false, true] {
            let temp = TempDir::new().unwrap();
            let (origin, repo) = repo_with_origin(temp.path());
            let reference = "refs/pull/7/head";
            git_ok(&origin, &["update-ref", reference, "main"]);
            git_ok(&origin, &["update-ref", "refs/heads/fork-topic", "main"]);
            if rejected {
                git_ok(
                    &origin,
                    &["config", "receive.hideRefs", "refs/heads/fork-topic"],
                );
            }
            let mut req = pull_request_run(&repo, temp.path().join("rt"), reference);
            req.inputs.insert(
                "change.branch".into(),
                req.pull_request.as_ref().unwrap().branch.clone(),
            );
            req.workflow.nodes.push(WorkflowNodeDef::ShellCommand(ShellCommandStepDef {
                id: "push".into(),
                name: "Push".into(),
                command: r#"git add marker.txt && git commit -qm review && git push -q origin "HEAD:refs/heads/$PR_BRANCH""#.into(),
                env: BTreeMap::from([("PR_BRANCH".into(), "{{ inputs.change.branch }}".into())]),
                on_failure: None,
                writes: None,
            }));
            let events = run_to_end(req);
            if rejected {
                assert!(
                    !events
                        .iter()
                        .any(|event| matches!(event, RunnerEvent::RunHeld { .. }))
                );
                assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
                assert_eq!(
                    events
                        .iter()
                        .filter(|event| matches!(
                            event,
                            RunnerEvent::StepFinished { step_index: 1, .. }
                        ))
                        .count(),
                    1,
                    "a failed push must not retry"
                );
                let rejection = events.iter().find_map(|event| match event {
                    RunnerEvent::StepFinished {
                        step_index: 1,
                        status: RunStepStatus::Failed,
                        output_preview,
                        ..
                    } => Some(output_preview),
                    _ => None,
                });
                assert!(
                    rejection.is_some_and(|message| message.contains("remote rejected")),
                    "{events:?}"
                );
                assert_eq!(
                    git_ok(&origin, &["rev-parse", "fork-topic"]),
                    git_ok(&origin, &["rev-parse", "main"])
                );
            } else {
                assert_eq!(
                    run_status(&events),
                    Some(RunExecutionState::Succeeded),
                    "{events:?}"
                );
                assert_eq!(
                    git_ok(&origin, &["show", "fork-topic:marker.txt"]),
                    "touched"
                );
            }
        }
    }

    fn assert_checkout_held(events: &[RunnerEvent], reason: &str) {
        assert!(
            matches!(events, [
                RunnerEvent::RunStarted { branch_name, is_isolated_worktree: false, .. },
                RunnerEvent::RunHeld { report },
                RunnerEvent::RunFinished {
                    status: RunExecutionState::Frozen,
                    workflow_started: false,
                    error: None,
                    summary, ..
                }
            ] if branch_name.is_empty()
                && report.resume.is_none()
                && report.checkout_attempts == Some(4)
                && summary.contains(reason)
                && summary.contains("attempt 4")
            ),
            "{events:?}"
        );
    }

    #[test]
    fn pull_request_run_stops_before_steps_for_invalid_missing_or_non_commit_refs() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        git_ok(
            &origin,
            &["update-ref", "refs/pull/7/blob", "main:status.txt"],
        );
        for (i, (reference, reason)) in [
            ("main", "Invalid"),
            ("refs/pull/7/head:refs/heads/main", "Invalid"),
            ("refs/pull/7/head", "Couldn't fetch"),
            ("refs/pull/7/blob", "resolve to a commit"),
        ]
        .into_iter()
        .enumerate()
        {
            let runtime = temp.path().join(format!("rt-{i}"));
            let events = run_to_end(pull_request_run(&repo, runtime.clone(), reference));
            assert_checkout_held(&events, reason);
            assert!(!runtime.join(RUN_WORKTREE_DIR).exists());
            assert!(!repo.join("marker.txt").exists());
        }
    }

    #[test]
    fn pull_request_run_requires_a_valid_remote_target() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        for (base, reason) in [("main:other", "Invalid"), ("missing", "Couldn't fetch")] {
            let runtime = temp.path().join("rt");
            let mut req = pull_request_run(&repo, runtime.clone(), reference);
            req.pull_request.as_mut().unwrap().base = base.to_owned();
            let events = run_to_end(req);
            assert_checkout_held(&events, reason);
            assert!(!runtime.join(RUN_WORKTREE_DIR).exists());
        }
    }

    #[test]
    fn pull_request_run_holds_before_steps_when_its_worktree_is_occupied() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        let tree = runtime.join(RUN_WORKTREE_DIR);
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("occupied"), "x").unwrap();

        let events = run_to_end(pull_request_run(&repo, runtime, reference));
        assert_checkout_held(&events, "isolated worktree");
        assert_eq!(fs::read_to_string(tree.join("occupied")).unwrap(), "x");
        assert!(!repo.join("marker.txt").exists());
        assert!(!tree.join("marker.txt").exists());
    }

    #[test]
    fn pull_request_checkout_keeps_work_left_by_a_failed_hook() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        let hooks = repo.join(".git/hooks");
        write_fake_cli(
            &hooks,
            "post-checkout",
            "#!/bin/sh\necho keep > local.txt\nexit 1\n",
        );
        let runtime = temp.path().join("rt");
        let req = pull_request_run(&repo, runtime.clone(), reference);
        assert_checkout_held(&run_to_end(req.clone()), "isolated worktree");
        fs::remove_file(hooks.join("post-checkout")).unwrap();
        // Even after fixing the hook, retry must not overwrite or adopt that worktree.
        assert_checkout_held(&run_to_end(req), "isolated worktree");
        let tree = runtime.join(RUN_WORKTREE_DIR);
        assert_eq!(
            fs::read_to_string(tree.join("local.txt")).unwrap(),
            "keep\n"
        );
        assert!(!tree.join("marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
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
        assert!(matches!(
            events.last(),
            Some(RunnerEvent::RunFinished {
                workflow_started: false,
                ..
            })
        ));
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

    #[test]
    fn an_isolated_runs_worktree_waits_for_the_repositorys_worktree_lock_and_runs_its_hook() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        // The repository's post-checkout hook runs in the run's worktree, as `git worktree add`
        // runs it.
        let said = temp.path().join("hook.out");
        write_fake_cli(
            &repo.join(".git/hooks"),
            "post-checkout",
            &format!("#!/bin/sh\necho \"$3 $(pwd -P)\" > '{}'\n", said.display()),
        );
        let runtime_root = temp.path().join("rt");
        let common = worktrees::git_common_dir(&repo).unwrap();
        let waits = worktrees::watch_worktree_lock_waits();
        let held = worktrees::hold_worktree_lock(&common);
        let (done, finished) = mpsc::channel();
        let req = tool_only_request(&repo, touch_marker_step(), runtime_root.clone());
        std::thread::spawn(move || {
            let _ = done.send(run_to_end(req));
        });
        assert!(
            waits.wait_for(&common, Duration::from_secs(30)),
            "the run's worktree never waited"
        );
        assert!(finished.try_recv().is_err());
        assert!(!runtime_root.join("worktree/.git").exists());
        held.release();

        let events = finished.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        assert!(runtime_root.join("worktree/marker.txt").exists());
        let worktree = fs::canonicalize(runtime_root.join("worktree")).unwrap();
        assert_eq!(
            fs::read_to_string(&said).unwrap().trim(),
            format!("1 {}", worktree.display())
        );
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
            stop_conditions: CaseWhen::default(),
            exit_conditions: Vec::new(),
            steps: vec![shell_step(
                "edit",
                "cat status.txt >> seen.txt; echo changed > status.txt",
            )],
            on_failure: None,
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
            stop_conditions: CaseWhen::default(),
            exit_conditions: Vec::new(),
            steps: vec![shell_step(
                "check",
                &format!("echo x >> tries.txt; [ $(grep -c x tries.txt) -ge {passes_on} ]"),
            )],
            on_failure: None,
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
        let mut req = tool_only_request(
            &repo,
            polling_loop(LoopWaitBetween::FiveSeconds, 2),
            runtime_root.clone(),
        );
        // The waits the run would wait, in place of waiting them.
        let waited = Arc::new(Mutex::new(Vec::new()));
        let waits = Arc::clone(&waited);
        req.test_hooks.loop_wait = Some(Arc::new(move |wait| waits.lock().unwrap().push(wait)));

        let events = run_to_end(req);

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
        let over = position_of(&events, |e| matches!(e, RunnerEvent::LoopWaitOver { .. }));
        let second = position_of(&events, |e| {
            matches!(e, RunnerEvent::StepStarted { step_index: 1, .. })
        });
        assert!(
            first < first_done && first_done < waiting && waiting < over && over < second,
            "{events:#?}"
        );
        // It names the loop that waits.
        assert!(matches!(
            &events[waiting],
            RunnerEvent::LoopWaiting {
                node_path,
                attempt: 2,
                max_attempts: 3,
                wait_secs: 5,
            } if *node_path == path("poll")
        ));
        // It waited five seconds once, before the second attempt, and not before the first.
        assert!(run_started < first);
        assert_eq!(*waited.lock().unwrap(), [Duration::from_secs(5)]);
    }

    /// A loop's wait between attempts lasts its time, unless Stop ends it first.
    #[test]
    fn a_wait_unless_stopped_lasts_its_time_or_ends_at_stop() {
        let control = RunControlHandle::new();
        let wait = Duration::from_millis(20);
        let started = Instant::now();
        assert!(!control.wait_unless_stopped(wait));
        assert!(started.elapsed() >= wait);
        assert!(!control.wait_unless_stopped(Duration::ZERO));

        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_unless_stopped(Duration::from_secs(60)))
        };
        control.stop();
        assert!(waiter.join().unwrap(), "Stop ended the wait");
        assert!(control.wait_unless_stopped(Duration::from_secs(60)));
    }

    /// The running agent step hears of each steering note as it's queued, for as long as it
    /// listens: an empty note isn't queued and wakes nothing.
    #[test]
    fn steering_notes_wake_whoever_listens_until_they_stop() {
        let control = RunControlHandle::new();
        let (woken_tx, woken) = mpsc::channel();
        let listening = control.on_steering(move || {
            let _ = woken_tx.send(());
        });
        control.push_steering("  check the tests ".to_owned());
        control.push_steering("   ".to_owned());
        assert_eq!(woken.try_iter().count(), 1);
        assert_eq!(control.drain_steering(), ["check the tests"]);
        drop(listening);
        control.push_steering("later".to_owned());
        assert_eq!(woken.try_iter().count(), 0);
        assert_eq!(control.drain_steering(), ["later"]);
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
                RunnerEvent::LoopWaiting { .. } | RunnerEvent::LoopWaitOver { .. }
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
                .any(|e| matches!(e, RunnerEvent::LoopWaitOver { .. }))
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

    /// A loop of two attempts that never passes, with `handler` as its `on_failure:` step for when
    /// it runs out, as the built-in "Fix until tests pass" has, and a step after it.
    fn loop_with_handler(handler: WorkflowNodeDef) -> Vec<WorkflowNodeDef> {
        vec![
            WorkflowNodeDef::Loop(LoopNodeDef {
                id: "fix".to_owned(),
                name: "Fix".to_owned(),
                repeat: LoopRepeatMode::UntilCheckPasses,
                max_attempts: 2,
                wait_between: LoopWaitBetween::None,
                pass_previous_outputs: false,
                discard_file_changes: false,
                stop_conditions: CaseWhen::default(),
                exit_conditions: Vec::new(),
                steps: vec![shell_step("check", "exit 1")],
                on_failure: Some(FailureHandlerDef {
                    steps: vec![handler],
                    then: None,
                }),
            }),
            shell_step("after", "echo after > after.txt"),
        ]
    }

    /// The `on_failure:` step "Report failure", commenting on the issue.
    fn report_failure_step() -> WorkflowNodeDef {
        WorkflowNodeDef::CommentOnIssue(CommentOnIssueStepDef {
            id: "report".to_owned(),
            name: "Report failure".to_owned(),
            body: "Out of attempts".to_owned(),
            on_failure: None,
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
                    ..
                } if *index == step_index => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// A loop out of attempts runs its `on_failure:` steps and then fails the run with the loop's
    /// reason, never going on to the step after it; the transcript of the attempt's last step says
    /// why they run (BRUK-146, BRUK-170).
    #[test]
    fn a_loops_on_failure_steps_run_and_then_the_run_fails_with_the_loops_reason() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            loop_with_handler(report_failure_step()),
            temp.path().join("rt"),
        );
        let issues = fake_issues(None, None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert_eq!(
            run_error(&events).as_deref(),
            Some("loop 'Fix' exhausted 2 attempts")
        );
        assert_eq!(
            *issues.calls.lock().unwrap(),
            ["comment repo issue#7: Out of attempts"]
        );
        // Two attempts, then the on_failure step, and nothing after it.
        assert_eq!(steps_started(&events), 3, "{events:#?}");
        assert_eq!(step_status(&events, 2), Some(RunStepStatus::Done));
        assert_eq!(
            step_notices(&events, 1).last().map(String::as_str),
            Some("'Fix' failed, so its on_failure steps run. Loop 'Fix' exhausted 2 attempts.")
        );
        assert!(step_notices(&events, 2).is_empty(), "{events:#?}");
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
        assert_eq!(view.steps[2].node_path, path("report"));
    }

    /// With `then: continue`, a loop out of attempts runs its `on_failure:` steps and the run goes
    /// on after the loop (BRUK-170).
    #[test]
    fn a_loops_on_failure_with_then_continue_goes_on_after_the_loop() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let mut nodes = loop_with_handler(shell_step("report", "echo reported > report.txt"));
        let WorkflowNodeDef::Loop(lp) = &mut nodes[0] else {
            unreachable!("a loop");
        };
        lp.on_failure.as_mut().unwrap().then = Some(HandlerThen::Continue);
        let runtime_root = temp.path().join("rt");
        let events = run_to_end(tool_only_request(&repo, nodes, runtime_root.clone()));

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let started: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepStarted { node_path, .. } => Some(node_path.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(started, ["fix/check", "fix/check", "report", "after"]);
        assert_eq!(step_status(&events, 1), Some(RunStepStatus::Failed));
        assert_eq!(step_status(&events, 3), Some(RunStepStatus::Done));
    }

    /// A step's own `on_failure:` runs once it fails, and with `then: continue` the run goes on
    /// after it; a `fail` step fails the run with its message, rendered (BRUK-170).
    #[test]
    fn a_steps_on_failure_goes_on_and_a_fail_step_fails_the_run_with_its_message() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let mut build = shell_step("build", "echo half-built; exit 2");
        *build.on_failure_mut() = Some(FailureHandlerDef {
            steps: vec![shell_step("tidy", "echo tidied")],
            then: Some(HandlerThen::Continue),
        });
        let nodes = vec![
            build,
            shell_step("after", "echo after"),
            WorkflowNodeDef::Fail(FailStepDef {
                id: "stop".to_owned(),
                name: "Stop".to_owned(),
                message: "Stopped after {{ steps.after.output }}".to_owned(),
                on_failure: None,
            }),
            shell_step("never", "echo never"),
        ];
        let events = run_to_end(tool_only_request(&repo, nodes, temp.path().join("rt")));

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert_eq!(run_error(&events).as_deref(), Some("Stopped after after"));
        let started: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepStarted { node_path, .. } => Some(node_path.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(started, ["build", "tidy", "after", "stop"]);
        assert_eq!(step_status(&events, 0), Some(RunStepStatus::Failed));
        assert!(
            step_notices(&events, 0).last().is_some_and(
                |notice| notice.starts_with("'build' failed, so its on_failure steps run.")
            ),
            "{:?}",
            step_notices(&events, 0)
        );
        assert_eq!(step_status(&events, 1), Some(RunStepStatus::Done));
        assert_eq!(step_status(&events, 3), Some(RunStepStatus::Failed));
        assert_eq!(step_notices(&events, 3), ["Stopped after after"]);
    }

    /// Every event about a step names its place in the workflow (BRUK-164): a top-level step by
    /// its id, a composite's steps under the composite step's id (nested composites too), a loop's
    /// steps under the loop's id in every attempt, which the events carry beside it, and the loop's
    /// `on_failure:` step beside the loop (BRUK-170). The run's plan and its view name them the
    /// same way.
    #[test]
    fn every_step_event_names_its_place_in_loops_composites_and_a_loops_on_failure() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let composites = repo.join(".agents/bruk/composites");
        fs::create_dir_all(&composites).unwrap();
        fs::write(
            composites.join("pair.yaml"),
            "id: pair\nname: Pair\nsteps:\n  - kind: shell_command\n    id: look\n    name: Look\n    command: echo looked\n  - kind: composite\n    id: again\n    name: Again\n    uses: inner\n",
        )
        .unwrap();
        fs::write(
            composites.join("inner.yaml"),
            "id: inner\nname: Inner\nsteps:\n  - kind: shell_command\n    id: deep\n    name: Deep\n    command: echo deep\n",
        )
        .unwrap();
        let mut nodes = vec![
            shell_step("build", "echo built"),
            WorkflowNodeDef::Composite(CompositeStepDef {
                id: "review".to_owned(),
                name: "Review".to_owned(),
                uses: "pair".to_owned(),
                with: BTreeMap::new(),
                on_failure: None,
            }),
        ];
        // The loop fails both attempts, runs its on_failure step and fails the run, so the step
        // after it is planned but never runs.
        nodes.extend(loop_with_handler(shell_step("rescue", "echo rescued")));
        let mut req = tool_only_request(&repo, nodes, temp.path().join("rt"));
        req.catalog = BrukCatalog::load_for_project(&repo);

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let planned: Vec<String> = events
            .iter()
            .find_map(|e| match e {
                RunnerEvent::RunStarted { steps, .. } => Some(
                    steps
                        .iter()
                        .map(|step| step.node_path.to_string())
                        .collect(),
                ),
                _ => None,
            })
            .expect("the run started");
        assert_eq!(
            planned,
            [
                "build",
                "review/look",
                "review/again/deep",
                "fix/check",
                "after"
            ]
        );
        let started: Vec<(usize, String, Option<u32>)> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepStarted {
                    step_index,
                    node_path,
                    attempt,
                    ..
                } => Some((*step_index, node_path.to_string(), *attempt)),
                _ => None,
            })
            .collect();
        let at = |index: usize, path: &str, attempt: Option<u32>| (index, path.to_owned(), attempt);
        assert_eq!(
            started,
            [
                at(0, "build", None),
                at(1, "review/look", None),
                at(2, "review/again/deep", None),
                at(3, "fix/check", Some(1)),
                at(4, "fix/check", Some(2)),
                at(5, "rescue", None),
            ]
        );
        // Each step's other events name the place its start did: how it finished, and what its
        // transcript got, the notice the loop leaves in its last attempt's step included.
        let mut finished = Vec::new();
        for event in &events {
            let (step_index, node_path) = match event {
                RunnerEvent::StepFinished {
                    step_index,
                    node_path,
                    ..
                } => {
                    finished.push(*step_index);
                    (step_index, node_path)
                }
                RunnerEvent::TranscriptAppended {
                    step_index,
                    node_path,
                    ..
                } => (step_index, node_path),
                _ => continue,
            };
            assert_eq!(node_path.to_string(), started[*step_index].1, "{event:?}");
        }
        assert_eq!(finished, [0, 1, 2, 3, 4, 5]);
        assert_eq!(
            step_notices(&events, 4).last().map(String::as_str),
            Some("'Fix' failed, so its on_failure steps run. Loop 'Fix' exhausted 2 attempts."),
            "{events:#?}"
        );

        // The run view's steps say where each is; the second attempt's step takes the place the
        // plan gave the step after the loop at its number.
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        for event in &events {
            apply_runner_event_to_view_data(&mut view, event);
        }
        let shown: Vec<String> = view
            .steps
            .iter()
            .map(|step| step.node_path.to_string())
            .collect();
        assert_eq!(
            shown,
            [
                "build",
                "review/look",
                "review/again/deep",
                "fix/check",
                "fix/check",
                "rescue"
            ]
        );
    }

    /// A run starts with its workflow's diagram, from the graph it compiled, and its view draws its
    /// path over it (BRUK-168): each step at its last run, the loop at its latest attempt or the
    /// selected step's, its `on_failure:` step, and nothing for the step after the loop, which never
    /// ran. The view rebuilt from the run's history draws the same, as after Bruk restarts.
    #[test]
    fn a_runs_view_draws_its_path_over_the_diagram_it_started_with() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let composites = repo.join(".agents/bruk/composites");
        fs::create_dir_all(&composites).unwrap();
        fs::write(
            composites.join("pair.yaml"),
            "id: pair\nname: Pair\nsteps:\n  - kind: shell_command\n    id: look\n    name: Look\n    command: echo looked\n",
        )
        .unwrap();
        let mut nodes = vec![
            shell_step("build", "echo built"),
            WorkflowNodeDef::Composite(CompositeStepDef {
                id: "review".to_owned(),
                name: "Review".to_owned(),
                uses: "pair".to_owned(),
                with: BTreeMap::new(),
                on_failure: None,
            }),
        ];
        nodes.extend(loop_with_handler(shell_step("rescue", "echo rescued")));
        let mut req = tool_only_request(&repo, nodes, temp.path().join("rt"));
        req.catalog = BrukCatalog::load_for_project(&repo);
        let diagram = WorkflowGraph::compile(&req.workflow, &req.catalog).diagram();

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let started_with = events
            .iter()
            .find_map(|e| match e {
                RunnerEvent::RunStarted { diagram, .. } => Some(diagram.clone()),
                _ => None,
            })
            .expect("the run started");
        assert_eq!(started_with, diagram);
        let tops: Vec<String> = diagram
            .items
            .iter()
            .map(|item| item.path().to_string())
            .collect();
        assert_eq!(tops, ["build", "review", "fix", "after"]);

        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        for event in &events {
            apply_runner_event_to_view_data(&mut view, event);
        }
        assert_eq!(view.diagram, diagram);
        let shown = |view: &WorkflowRunViewData, selected: usize| {
            let run_path = view.path_over_diagram(selected);
            let steps: Vec<(&str, Option<usize>)> =
                ["build", "review/look", "fix/check", "rescue", "after"]
                    .into_iter()
                    .map(|step| (step, run_path.step(&path(step))))
                    .collect();
            let attempts = run_path
                .attempts(&path("fix"))
                .map(|attempts| (attempts.picks.clone(), attempts.shown));
            (steps, attempts)
        };
        // Selecting the loop's on_failure step shows the loop's latest attempt.
        assert_eq!(
            shown(&view, 4),
            (
                vec![
                    ("build", Some(0)),
                    ("review/look", Some(1)),
                    ("fix/check", Some(3)),
                    ("rescue", Some(4)),
                    ("after", None),
                ],
                Some((vec![2, 3], 1)),
            )
        );
        // Selecting the first attempt's step shows that attempt.
        assert_eq!(shown(&view, 2).0[2], ("fix/check", Some(2)));
        assert_eq!(shown(&view, 2).1, Some((vec![2, 3], 0)));

        let rebuilt = run_view_from_history("repo", "Fix", 1, &events);
        assert_eq!(rebuilt.diagram, diagram);
        assert_eq!(shown(&rebuilt, 4), shown(&view, 4));
    }

    /// A loop shaped like the built-in "Fix until tests pass" whose test command isn't there
    /// stops after its first attempt rather than spending all of them: its `on_failure:` step
    /// comments on the issue, and the run fails saying which stop condition held (BRUK-226).
    #[test]
    fn a_loop_whose_test_command_is_not_found_stops_after_its_first_attempt() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let exit_code_is = |code: &str| ConditionDef {
            step: "run_tests".to_owned(),
            field: ExitField::ExitCode,
            operator: ExitOperator::Equals,
            expected: code.to_owned(),
        };
        let nodes = vec![
            WorkflowNodeDef::Loop(LoopNodeDef {
                id: "fix".to_owned(),
                name: "Fix".to_owned(),
                repeat: LoopRepeatMode::UntilCheckPasses,
                max_attempts: 5,
                wait_between: LoopWaitBetween::None,
                pass_previous_outputs: true,
                discard_file_changes: false,
                exit_conditions: vec![exit_code_is("0")],
                stop_conditions: CaseWhen::Any(vec![exit_code_is("127"), exit_code_is("126")]),
                steps: vec![
                    shell_step("implement", "echo implementing"),
                    shell_step("run_tests", "definitely-not-a-command-bruk226"),
                ],
                on_failure: Some(FailureHandlerDef {
                    steps: vec![report_failure_step()],
                    then: None,
                }),
            }),
            shell_step("after", "echo after > after.txt"),
        ];
        let mut req = tool_only_request(&repo, nodes, temp.path().join("rt"));
        let issues = fake_issues(None, None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events).unwrap_or_default();
        assert!(
            error
                .starts_with("loop 'Fix' stopped after attempt 1: steps.run_tests.exit_code = 127"),
            "{error}"
        );
        // One attempt's two steps, then the on_failure step, and nothing after it.
        assert_eq!(steps_started(&events), 3, "{events:#?}");
        assert_eq!(
            *issues.calls.lock().unwrap(),
            ["comment repo issue#7: Out of attempts"]
        );
        assert!(
            !events.iter().any(
                |e| matches!(e, RunnerEvent::StepStarted { step_id, .. } if step_id == "after")
            ),
            "the step after the loop ran"
        );
    }

    /// The built-in "Fix until tests pass" stops at once when its test command isn't found (127)
    /// or can't run (126) (BRUK-226).
    #[test]
    fn the_builtin_fix_until_tests_pass_stops_when_its_test_command_cannot_run() {
        let temp = TempDir::new().unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        let composite = catalog
            .resolve_composite("fix-until-tests-pass")
            .expect("the built-in composite loads");
        let Some(WorkflowNodeDef::Loop(lp)) = composite.nodes.first() else {
            panic!("its first step is a loop: {:?}", composite.nodes);
        };
        assert!(lp.stop_conditions.is_any());
        let stops: Vec<String> = lp
            .stop_conditions
            .conditions()
            .iter()
            .map(ConditionDef::text)
            .collect();
        assert_eq!(
            stops,
            [
                "steps.run_tests.exit_code = 127",
                "steps.run_tests.exit_code = 126"
            ]
        );
    }

    /// An `on_failure:` step that fails goes on outwards: the run fails, and its error names both
    /// the loop's reason and the step's failure (BRUK-146, BRUK-170).
    #[test]
    fn a_loops_on_failure_step_that_fails_is_reported_beside_the_loops_reason() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(
            &repo,
            loop_with_handler(report_failure_step()),
            temp.path().join("rt"),
        );
        let issues = fake_issues(Some("the tracker is down"), None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events).unwrap_or_default();
        assert!(
            error.starts_with(
                "loop 'Fix' exhausted 2 attempts; then its on_failure step 'Report failure' \
                 failed too: "
            ) && error.contains("the tracker is down"),
            "{error}"
        );
        assert_eq!(steps_started(&events), 3, "{events:#?}");
        assert_eq!(step_status(&events, 2), Some(RunStepStatus::Failed));
        assert!(
            !events.iter().any(
                |e| matches!(e, RunnerEvent::StepStarted { step_id, .. } if step_id == "after")
            ),
            "the step after the loop ran"
        );
    }

    /// A shell `on_failure:` step that fails is reported the same way, with its exit status.
    #[test]
    fn a_loops_failing_shell_on_failure_step_is_reported_with_its_exit_status() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let events = run_to_end(tool_only_request(
            &repo,
            loop_with_handler(shell_step("report", "exit 3")),
            temp.path().join("rt"),
        ));

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert_eq!(
            run_error(&events).as_deref(),
            Some(
                "loop 'Fix' exhausted 2 attempts; then its on_failure step 'report' failed too: \
                 shell step 'report' exited with status 3"
            )
        );
        assert_eq!(step_status(&events, 2), Some(RunStepStatus::Failed));
    }

    /// Stop while a loop's `on_failure:` step runs stops the run, as it does at any other step,
    /// and runs no handler (BRUK-170).
    #[test]
    fn stop_during_a_loops_on_failure_step_stops_the_run() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            loop_with_handler(shell_step("report", "sleep 30")),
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
        assert_eq!(steps_started(&events), 3, "{events:#?}");
    }

    /// While a loop waits before its next attempt, the run's state and the inspector of the step it
    /// is at say so, until the wait is over or the run is stopped (BRUK-144).
    #[test]
    fn the_run_view_says_a_loop_waits_until_the_wait_is_over_or_the_run_stops() {
        let mut view = WorkflowRunViewData::starting("repo", "Deploy", 1);
        let apply = |view: &mut WorkflowRunViewData, event: RunnerEvent| {
            apply_runner_event_to_view_data(view, &event);
        };
        apply(
            &mut view,
            RunnerEvent::StepStarted {
                step_index: 0,
                node_path: path("poll/check"),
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
                node_path: path("poll/check"),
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
                node_path: path("poll"),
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

        apply(
            &mut view,
            RunnerEvent::LoopWaitOver {
                node_path: path("poll"),
            },
        );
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
                node_path: path("poll"),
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
                workflow_started: true,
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
    pub(crate) fn diff_paths(diffs: &[DiffFileChange]) -> Vec<&str> {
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
    pub(crate) fn last_diffs(events: &[RunnerEvent]) -> Vec<DiffFileChange> {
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
            "id: again\nname: Again\nsteps:\n  - kind: shell_command\n    id: touch\n    name: Touch\n    command: echo touched > marker.txt\n  - kind: composite\n    id: recurse\n    name: Recurse\n    uses: again\n",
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
                on_failure: None,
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
                on_failure: None,
                writes: None,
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
                on_failure: None,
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
            stop_conditions: CaseWhen::default(),
            exit_conditions: Vec::new(),
            steps: vec![shell_step("/../worktree", "true")],
            on_failure: None,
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

    /// Whether process `pid` still exists: it does when `kill(pid, 0)` succeeds, or fails only
    /// for want of permission to signal it.
    fn alive(pid: u32) -> bool {
        let pid = i32::try_from(pid).unwrap();
        // SAFETY: signal 0 sends nothing; `kill` only checks that the process exists.
        if unsafe { kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }

    /// Whether `pid` is gone within `PROMPTLY`.
    #[allow(
        clippy::disallowed_methods,
        reason = "nothing tells a test when a process it didn't start ends, so it polls"
    )]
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

    /// Waits for a script to write a pid to `path`, with `echo`: once the line has ended, it's
    /// all there.
    #[allow(
        clippy::disallowed_methods,
        reason = "a script writes the pid, and nothing says when, so the test polls the file"
    )]
    fn read_pid(path: &Path) -> u32 {
        let deadline = Instant::now() + PROMPTLY;
        loop {
            if let Ok(text) = fs::read_to_string(path)
                && let Some(line) = text.strip_suffix('\n')
                && let Ok(pid) = line.trim().parse()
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
        let mut req = tool_only_request(
            &repo,
            vec![shell_step(
                "serve",
                "sleep 60 & echo $! > sleeper.pid; echo started",
            )],
            runtime_root.clone(),
        );
        // What the command's background process holds is read for a moment only.
        req.test_hooks.shell_drain_timeout = Some(Duration::from_millis(20));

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
                on_failure: None,
            })],
            temp.path().join("rt"),
        );
        req.command_path = login_shell_path_with(bin);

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
            on_failure: None,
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
        req.command_path = login_shell_path_with(bin);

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
        fn kill(pid: i32, sig: i32) -> i32;
    }

    /// `kill`'s error for a process that exists but can't be signalled by this one.
    const EPERM: i32 = 1;

    /// The session `pid` is in.
    fn session_of(pid: u32) -> i32 {
        let pid = i32::try_from(pid).unwrap();
        // SAFETY: `getsid` takes a plain pid and only reads.
        let session = unsafe { getsid(pid) };
        assert!(session > 0, "no session for pid {pid}");
        session
    }

    /// A named pipe a script waits at, with `read _ < <path>`, until the test lets it go, rather
    /// than looking for a file again and again. Dropped before it was opened, it lets go of a
    /// script still waiting there, so a test that fails leaves none behind.
    struct Gate {
        path: PathBuf,
        opened: std::cell::Cell<bool>,
    }

    impl Gate {
        fn new(path: PathBuf) -> Self {
            let made = Command::new("mkfifo").arg(&path).status().unwrap();
            assert!(made.success(), "mkfifo {}", path.display());
            Self {
                path,
                opened: std::cell::Cell::new(false),
            }
        }

        /// Lets the script waiting at the gate go, waiting for it to come to the gate first.
        fn open(&self) {
            self.opened.set(true);
            fs::write(&self.path, "\n").unwrap();
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            if self.opened.get() {
                return;
            }
            // Writing waits for a script to read, which one that never started or was stopped
            // never does: a thread of its own waits, for as long as the test process lasts.
            let path = self.path.clone();
            std::thread::spawn(move || {
                let _ = fs::write(path, "\n");
            });
        }
    }

    /// Shell lines that write the shell's pid to `<dir>/<name>.pid` and wait at the returned
    /// gate, so a test can look at the process while it runs.
    fn hold_for_inspection(dir: &Path, name: &str) -> (String, Gate) {
        let gate = Gate::new(dir.join(format!("{name}.go")));
        let lines = format!(
            "echo $$ > '{}'\nread _ < '{}'\n",
            dir.join(format!("{name}.pid")).display(),
            gate.path.display(),
        );
        (lines, gate)
    }

    /// The pid and session of the process [`hold_for_inspection`] holds as `name` at `gate`,
    /// which then lets it go on.
    fn inspect_held(dir: &Path, name: &str, gate: &Gate) -> (u32, i32) {
        let pid = read_pid(&dir.join(format!("{name}.pid")));
        let session = session_of(pid);
        gate.open();
        (pid, session)
    }

    /// In a session of its own the command has no controlling terminal, so nothing it starts can
    /// wait on a prompt on the terminal Bruk was started from.
    #[test]
    fn a_shell_steps_command_runs_in_a_session_of_its_own() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let (lines, gate) = hold_for_inspection(temp.path(), "sh");
        let req = tool_only_request(
            &repo,
            vec![shell_step("held", &lines)],
            temp.path().join("rt"),
        );

        let mut held = None;
        let events = run_with(req, |_, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                held = Some(inspect_held(temp.path(), "sh", &gate));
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
        let (push_lines, push_gate) = hold_for_inspection(temp.path(), "pre-push");
        write_fake_cli(
            &repo.join(".git/hooks"),
            "pre-push",
            &format!("#!/bin/sh\n{push_lines}"),
        );
        let bin = temp.path().join("bin");
        let (gh_lines, gh_gate) = hold_for_inspection(temp.path(), "gh");
        write_fake_cli(
            &bin,
            "gh",
            &format!("#!/bin/sh\n{gh_lines}echo https://github.com/acme/repo/pull/9\n"),
        );
        let mut req = tool_only_request(&repo, vec![pr_step()], temp.path().join("rt"));
        req.command_path = login_shell_path_with(bin);

        let mut held = Vec::new();
        let events = run_with(req, |_, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                held.push(inspect_held(temp.path(), "pre-push", &push_gate));
                held.push(inspect_held(temp.path(), "gh", &gh_gate));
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

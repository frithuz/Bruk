use std::{borrow::Cow, path::PathBuf, time::Duration};

use factory_config::{
    inbox::ReviewFileStat,
    mcp::{McpOrigin, McpProblem},
};
use factory_modules::{ChildOutcome, PermissionPrompt, PromptSettled};
use factory_secrets::SecretProblem;
use factory_types::{AgentProviderId, DiffFileChange, GateChoice};
use factory_workflows::{
    node_path::NodePath,
    run_hold::{AgentStepRef, HeldStep, MergeConflict, RunResume},
    run_status::RunHold,
    workflow_run::{
        RunExecutionState, RunStepStatus, StepAgentInfo, StepGitInfo, StepTranscriptEntry,
    },
};
use serde::{Deserialize, Serialize};

use crate::AgentHold;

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
    /// Set when the run stopped before the agent step `before` because an earlier step, or a
    /// session of its own that it can't go on in, changed the agents' settings, hooks or rules
    /// (BRUK-154): `resume` has the change.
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

    /// Whether a step may have found its agent signed out: the one it is held at
    /// ([`Self::signed_out`]), or one going back to its session, which the run is held before. A run
    /// Bruk's settings hold needs sign-in too, so look at those ([`RunAccess::hold_for`]) first.
    ///
    /// [`RunAccess::hold_for`]: crate::RunAccess::hold_for
    pub fn needs_sign_in(&self) -> bool {
        self.signed_out || self.hold.needs_sign_in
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
pub fn held_as(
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
    /// empty for a module step whose source names no step type.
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
    /// A versioned display observation, separate from execution inputs.
    Recorded {
        fact: Box<factory_workflows::run_facts::RunFact>,
    },
    ChartStarted {
        diagram: factory_workflows::chart::diagram::Diagram,
    },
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
    /// Update one previously appended entry at its original position.
    /// The entry carries the runner ID, owning attempt and parent ID.
    TranscriptReplaced {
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
    /// Secret resolution failed during preflight or step execution. `step_index` and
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
    /// needs, and the step waits for the user: [`crate::RunControl::resolve_gate`] with `gate_id`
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
    /// [`crate::RunControl::resolve_gate`] with `gate_id` and `GateDecision::Approve` ("Try Again")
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
    /// No host work is active. The machine awaits its next timer or an
    /// external event. Concurrent invocations continue to show as running.
    MachineWaiting {
        wait_ms: Option<u64>,
    },
    MachineWaitOver,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_ms: Option<i64>,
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
    /// Delivered only after the harness has closed and the round is durable.
    QuestionsRequested {
        id: String,
        step_index: usize,
        node_path: NodePath,
        step_title: String,
        provider: AgentProviderId,
        questions: Vec<factory_types::AgentQuestion>,
        usage: factory_workflows::RunUsage,
        elapsed_ms: u64,
    },
    /// The runner committed the reply and can dispatch it. Never include the answers here.
    AnswersSaved {
        id: String,
        step_index: usize,
        node_path: NodePath,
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
        /// (BRUK-171): [`crate::RunControl::resolve_gate`] takes only `GateDecision::Choice`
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
    /// A shell command or issue comment has a saved pre-dispatch checkpoint
    /// for an explicitly requested retry in the same row.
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
        /// The visit whose result ended the workflow, including a transition to
        /// `bruk.fail` (which has no row of its own). Absent for setup failures.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed_step_index: Option<usize>,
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
            | Self::TranscriptReplaced { node_path, .. }
            | Self::McpProblem { node_path, .. }
            | Self::McpServerFailed { node_path, .. }
            | Self::McpServersBlocked { node_path, .. }
            | Self::SessionOpenTimedOut { node_path, .. }
            | Self::StepResumed { node_path, .. }
            | Self::PermissionRequested { node_path, .. }
            | Self::PermissionSettled { node_path, .. }
            | Self::SubagentRunning { node_path, .. }
            | Self::SubagentTranscriptAppended { node_path, .. }
            | Self::SubagentFinished { node_path, .. }
            | Self::StepFinished { node_path, .. }
            | Self::StepStatusChanged { node_path, .. }
            | Self::QuestionsRequested { node_path, .. }
            | Self::AnswersSaved { node_path, .. }
            | Self::ApprovalRequested { node_path, .. }
            | Self::RunResumed { node_path, .. } => Some(node_path),
            Self::SecretProblem { node_path, .. } => node_path.as_ref(),
            Self::RunHeld { report } => Some(&report.before.path),
            Self::RunFailedAtStep { report } => Some(&report.step.path),
            Self::Recorded { .. }
            | Self::MachineWaiting { .. }
            | Self::MachineWaitOver
            | Self::ChartStarted { .. }
            | Self::RunStarted { .. }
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

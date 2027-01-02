//! Live workflow run domain model, step transcripts, diffs, and mocked fixtures.

use factory_types::{
    AgentQuestion, GateChoice, SubagentRun, SubagentStatus, SubagentWait, cents_to_micros,
    format_cost_micros,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::node_path::NodePath;
use crate::run_status::{RunStatusEvent, RunStatusRefused};

/// Explicit destinations from older clients. Never restore these as the
/// operator's main view on launch.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunDetailTab {
    #[default]
    Output,
    Diff,
    /// A module's tab, by the reference of the view it shows (`<module id>/<view id>`).
    Module(String),
}

/// Overall execution state of a detailed workflow run. It changes only through
/// [`RunExecutionState::after`], which refuses changes that make no sense (BRUK-166).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunExecutionState {
    /// No worker remains. Only explicit recovery or Stop may move this run.
    Interrupted,
    Pausing,
    Resuming,
    WaitingForSetup,
    Running,
    Paused,
    NeedsApproval,
    Succeeded,
    Failed,
    Stopped,
    /// Stopped before its next step because an agent or model a step it will definitely reach uses
    /// can't be reached (BRUK-105, BRUK-169). Its finished steps, their outputs and its worktree stay, and
    /// Resume goes on from that step once everything is reachable again. Or held, the same way, at
    /// a read-only step that moved its checkout in a way Bruk doesn't undo (BRUK-131), which Retry
    /// Step runs again.
    Frozen,
    /// Stopped before its next step, as [`Self::Frozen`], because the agent of a step it could
    /// still reach needs signing in (or installing) again.
    NeedsSignIn,
    /// Stopped at an agent step whose agent sent nothing for the project's step timeout
    /// (BRUK-116), held as [`Self::Frozen`] is: its earlier steps' work stays, and Retry Step
    /// runs that step again.
    TimedOut,
    /// Stopped before its next agent step, as [`Self::Frozen`] is, because an earlier step changed
    /// the agents' settings, hooks or rules (BRUK-154): it goes on once someone keeps the change or
    /// puts those files back (Keep or Undo).
    SettingsChanged,
    /// Held at a parallel block's join, as [`Self::Frozen`] is, because its lanes' changes conflict
    /// (BRUK-176): the files hold conflict markers, and it goes on after the block once none is
    /// left (Keep <lane>'s version, or resolving them and Resume).
    MergeConflict,
}

impl RunExecutionState {
    pub fn can_pause(self) -> bool {
        matches!(
            self,
            Self::Running | Self::NeedsApproval | Self::WaitingForSetup
        )
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Stopped)
    }

    /// Whether the run stopped before a step it can go on from once access is back: frozen, or
    /// waiting for its agent to be signed in. Nothing runs, but the run isn't over.
    pub fn is_held(self) -> bool {
        matches!(
            self,
            Self::Paused
                | Self::Frozen
                | Self::NeedsSignIn
                | Self::TimedOut
                | Self::SettingsChanged
                | Self::MergeConflict
        )
    }

    /// The state's name, as the run view, its history and the sidebar say it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Interrupted => "Interrupted",
            Self::Pausing => "Pausing",
            Self::Resuming => "Resuming",
            Self::WaitingForSetup => "Waiting for setup",
            Self::Running => "Running",
            Self::Paused => "Paused",
            Self::NeedsApproval => "Needs approval",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::Frozen => "Frozen",
            Self::NeedsSignIn => "Needs sign-in",
            Self::TimedOut => "Timed out",
            Self::SettingsChanged => "Agent settings changed",
            Self::MergeConflict => "Merge conflict",
        }
    }
}

/// Lifecycle state of one step in the run projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStepStatus {
    Done,
    Running,
    Paused,
    WaitingForAnswers,
    NeedsApproval,
    #[default]
    Queued,
    Failed,
    Stopped,
    /// Bruk stopped it because its agent sent nothing for the project's step timeout (BRUK-116).
    TimedOut,
    /// Its session or turn found its agent signed out, so its run waits at it for a sign-in
    /// (BRUK-117).
    NeedsSignIn,
    /// It never runs: it is in a case of a branch its run took another case of, or none
    /// (BRUK-173).
    Skipped,
}

impl RunStepStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Done => "Done",
            Self::Running => "Running",
            Self::Paused => "Waiting for setup",
            Self::WaitingForAnswers => "Waiting for answers",
            Self::NeedsApproval => "Needs approval",
            Self::Queued => "Queued",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::TimedOut => "Timed out",
            Self::NeedsSignIn => "Needs sign-in",
            Self::Skipped => "Skipped",
        }
    }
}

/// Visual tone for a tool call's right-aligned status indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatusTone {
    Neutral,
    Success,
    Running,
    Error,
}

/// Semantic tone for leading test/log badges inside expanded tool output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalBadgeTone {
    Pass,
    Runs,
    Fail,
    Info,
}

/// One structured line inside an expanded command or test output block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalLine {
    pub badge: Option<String>,
    pub badge_tone: TerminalBadgeTone,
    pub text: String,
    pub muted_suffix: Option<String>,
}

/// Summary banner shown above an agent turn when a loop step retries after a prior attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptBanner {
    pub summary: String,
    pub details: String,
}

/// One chronological entry rendered inside a step's Output transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepTranscriptEntry {
    AgentTurn {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        badge: String,
        attempt_banner: Option<AttemptBanner>,
        body: String,
    },
    ToolCall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        verb: String,
        target: String,
        status_text: String,
        status_tone: ToolStatusTone,
        output_lines: Vec<TerminalLine>,
        expanded: bool,
    },
    UserSteering {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        message: String,
    },
    /// An MCP server that didn't reach the agent, shown as a banner in the step.
    McpProblem {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        problem: factory_types::McpProblem,
    },
    SecretProblem {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        problem: factory_types::SecretProblem,
    },
    /// Something people should know that didn't stop the step, such as a request Bruk refused
    /// for the step's sandbox mode, or an MCP server the agent can't start.
    Notice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        message: String,
    },
    /// The workflow ended at this visit. A retry can add more entries after it.
    Failure {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        message: String,
    },
    /// A subagent the step's agent started (BRUK-113), where its start call was: what it did,
    /// nested, and how it ended, from Bruk's own record of it.
    Subagent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        run: StepSubagentRun,
    },
    /// A wait of the step's agent for its subagents (BRUK-113): the reports it got, and the
    /// subagents still to report.
    SubagentWait {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<crate::transcript::EntryRecord>>,
        wait: SubagentWait,
    },
}

/// A subagent run in a step's transcript, with its own replies, tool calls and notices.
pub type StepSubagentRun = SubagentRun<StepTranscriptEntry>;

/// Agent and execution sandbox metadata shown in the right-hand step inspector.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StepAgentInfo {
    pub agent_name: String,
    pub agent_scope: Option<String>,
    pub provider: String,
    pub model: String,
    pub sandbox: String,
    pub config: String,
    pub approvals: String,
}

/// Git checkout / worktree metadata shown in the right-hand step inspector.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StepGitInfo {
    pub mode_badge: String,
    pub machine: String,
    pub branch: String,
    pub checkout: String,
    pub working_dir: String,
}

/// Timing, loop attempt, and token usage metrics for a single step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StepProgressInfo {
    /// Completed conversation turns already counted in the run totals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_usage: Option<RunUsage>,
    pub loop_label: Option<String>,
    pub exit_when: Option<String>,
    pub elapsed: String,
    pub tokens: String,
    /// The tokens the step has used, its subagents' included: what its subagents used so far
    /// while it runs, and everything once it ends.
    pub tokens_used: u64,
    /// What the step's agent or service reported it cost, in millionths of a dollar, counted as
    /// `tokens_used` is. `0` for a step whose agent reports only tokens.
    pub cost_micros: u64,
    /// Some of `cost_micros` is the agent's own figure at list prices rather than billed.
    pub cost_is_estimate: bool,
}

/// Named input binding passed into a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepIoBinding {
    pub name: String,
    pub source: String,
}

/// Artifact output produced (or pending) by a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepOutputChip {
    pub name: String,
    pub pending: bool,
}

/// Complete detail model for one step in a workflow run. A field missing from a saved run
/// takes its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunStepDetail {
    pub number: usize,
    /// The step's id in its workflow (`plan`); empty in a run an older Bruk saved.
    pub step_id: String,
    /// Where the step is in its workflow (`fix_loop/run_tests`, BRUK-164): the path the events
    /// about it carry. Empty in a run an older Bruk saved.
    pub node_path: NodePath,
    /// What kind of step it is, as [`StepKind`](factory_module_api::steps::StepKind) writes it
    /// (`agent_task`, `acme.chat/post`); empty when Bruk doesn't know, as in a run an older Bruk
    /// saved. Kept as text, so a run saved with a kind this Bruk doesn't know still loads.
    pub step_kind: String,
    pub title: String,
    pub status: RunStepStatus,
    pub duration: Option<String>,
    pub loop_badge: Option<String>,
    pub actor_badge: String,
    pub agent: StepAgentInfo,
    pub git: StepGitInfo,
    pub progress: StepProgressInfo,
    pub inputs: Vec<StepIoBinding>,
    pub outputs: Vec<StepOutputChip>,
    pub transcript: Vec<StepTranscriptEntry>,
    pub next_callout: Option<(String, String)>,
    /// The original occurrence, even while held or after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    /// The choices an approval gate offers while it waits, in place of Approve and Request
    /// Changes (BRUK-171); empty for any other step, and for a gate that offers those two.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gate_choices: Vec<GateChoice>,
    /// For a step the run skipped (BRUK-173): where the branch is that took another case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_by: Option<NodePath>,
    /// The question round the step's agent waits on (BRUK-911), so the run's chat area can
    /// answer it as the Inbox does. Saved with the run, so it comes back after a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_round: Option<QuestionRound>,
}

/// A round of questions a conversational agent asked, by the id its answers are sent to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionRound {
    pub id: String,
    pub questions: Vec<AgentQuestion>,
}

impl RunStepDetail {
    /// The terminal error follows this visit's output, before any later retry.
    pub fn record_failure(&mut self, workflow: &str, error: &str) {
        if matches!(
            self.transcript.last(),
            Some(StepTranscriptEntry::Failure { .. })
        ) {
            return;
        }
        let detail = self.failure_detail(error.trim());
        let message = if detail.is_empty() {
            format!("Failed '{workflow}'")
        } else {
            format!("Failed '{workflow}': {detail}")
        };
        self.transcript.push(StepTranscriptEntry::Failure {
            record: None,
            message,
        });
    }

    fn failure_detail(&mut self, error: &str) -> String {
        // A provider may already have reported the diagnostic as a notice.
        // Keep its full text even if the runner abbreviated it in the error.
        if let Some(StepTranscriptEntry::Notice { message, .. }) = self.transcript.last_mut() {
            let reason = error
                .strip_prefix(&format!("step '{}' failed: ", self.title))
                .unwrap_or(error);
            if reason == message.as_str()
                || reason
                    .strip_suffix('…')
                    .is_some_and(|prefix| message.starts_with(prefix))
            {
                let detail = std::mem::take(message);
                self.transcript.pop();
                return detail;
            }
        }
        // An agent's output is its message chunks concatenated across tool calls.
        // Remove only a complete interpolation, never words inside a diagnostic.
        let output: String = self
            .transcript
            .iter()
            .filter_map(|entry| match entry {
                StepTranscriptEntry::AgentTurn { body, .. } => Some(body.as_str()),
                _ => None,
            })
            .collect();
        let output = output.trim();
        if !output.is_empty()
            && let Some((before, after)) = error.rsplit_once(output)
            && (before.is_empty() || before.ends_with(char::is_whitespace))
            && (after.is_empty() || after.starts_with(char::is_whitespace))
        {
            return format!("{before}{after}").trim().to_owned();
        }
        error.to_owned()
    }

    /// What kind of step it is, when Bruk knows.
    pub fn kind(&self) -> Option<factory_module_api::steps::StepKind> {
        factory_module_api::steps::StepKind::parse(&self.step_kind).ok()
    }

    /// The subagents the step's agent started, in the order it started them.
    pub fn subagents(&self) -> impl Iterator<Item = &StepSubagentRun> {
        self.transcript.iter().filter_map(|entry| match entry {
            StepTranscriptEntry::Subagent { run, .. } => Some(run),
            _ => None,
        })
    }

    /// Marks the subagents still queued or running as stopped, once the step is over and nothing
    /// more will say how they ended.
    pub fn settle_subagents(&mut self) {
        for entry in &mut self.transcript {
            if let StepTranscriptEntry::Subagent { run, .. } = entry
                && !run.status.is_over()
            {
                run.status = SubagentStatus::Stopped;
            }
        }
    }

    /// The subagent run of the child `child_id` (`reviewer-1`).
    pub fn subagent_mut(&mut self, child_id: &str) -> Option<&mut StepSubagentRun> {
        self.transcript
            .iter_mut()
            .rev()
            .find_map(|entry| match entry {
                StepTranscriptEntry::Subagent { run, .. } if run.child_id == child_id => Some(run),
                _ => None,
            })
    }
}

pub use factory_types::{DiffFileChange, DiffLine, DiffLineKind};

/// Changes in a writing lane's copy of the files since the parallel block began (BRUK-176).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaneDiff {
    /// The parallel block's place in the workflow.
    pub block: NodePath,
    /// The block's name.
    pub block_name: String,
    /// The lane's id.
    pub lane: String,
    pub diffs: Vec<DiffFileChange>,
}

impl WorkflowRunViewData {
    /// Puts `diffs`, what lane `lane` of the parallel block at `block` (named `block_name`) has
    /// changed so far, in place of what it had changed before (BRUK-176).
    pub fn set_lane_diff(
        &mut self,
        block: &NodePath,
        block_name: &str,
        lane: &str,
        diffs: Vec<DiffFileChange>,
    ) {
        match self
            .lane_diffs
            .iter_mut()
            .find(|shown| &shown.block == block && shown.lane == lane)
        {
            Some(shown) => {
                shown.diffs = diffs;
                shown.block_name = block_name.to_owned();
            }
            None if !diffs.is_empty() => self.lane_diffs.push(LaneDiff {
                block: block.clone(),
                block_name: block_name.to_owned(),
                lane: lane.to_owned(),
                diffs,
            }),
            None => {}
        }
    }
}

/// What a run has used: its tokens, and what its steps' agents and services reported it cost, for
/// the run's Run usage card and footer. Bruk keeps no price list, so a step whose agent reports only
/// tokens (Codex, Antigravity) adds its tokens and nothing to the cost, and the cost then covers
/// only the steps that reported one ([`Self::cost_unreported`]).
///
/// A field missing from a saved run takes its default. Runs saved while Bruk had spending limits
/// keep this as their `budget_guard`, whose budget (`limit_cents`, `pause_when_reached`) is
/// read and ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedRunUsage")]
pub struct RunUsage {
    /// The tokens the run's steps have used, their subagents' included. Runs saved before it was
    /// kept have `0`.
    pub tokens: u64,
    /// What the run's steps reported spending, in millionths of a dollar, so that steps costing a
    /// fraction of a cent each still add up.
    pub spent_micros: u64,
    /// Some of `spent_micros` is an agent's own figure at list prices rather than what was
    /// billed: an agent module marked its usage `cost_is_estimate`, as Claude's is on a
    /// subscription, Amazon Bedrock or Google Vertex AI.
    pub cost_is_estimate: bool,
    /// How much of `spent_micros` is such an estimate.
    pub estimated_micros: u64,
    /// A step, or one of its subagents, used tokens without reporting what they cost, so
    /// `spent_micros` covers only the steps that reported a cost.
    pub cost_unreported: bool,
}

/// [`RunUsage`] as a saved run has it. Runs saved before costs were kept in millionths of a
/// dollar have whole cents instead, in `spent_cents` and `estimated_cents`.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SavedRunUsage {
    tokens: u64,
    spent_micros: Option<u64>,
    spent_cents: Option<u64>,
    cost_is_estimate: bool,
    estimated_micros: Option<u64>,
    estimated_cents: Option<u64>,
    cost_unreported: bool,
}

impl From<SavedRunUsage> for RunUsage {
    fn from(saved: SavedRunUsage) -> Self {
        let micros = |micros: Option<u64>, cents: Option<u64>| {
            micros.or(cents.map(cents_to_micros)).unwrap_or(0)
        };
        Self {
            tokens: saved.tokens,
            spent_micros: micros(saved.spent_micros, saved.spent_cents),
            cost_is_estimate: saved.cost_is_estimate,
            estimated_micros: micros(saved.estimated_micros, saved.estimated_cents),
            cost_unreported: saved.cost_unreported,
        }
    }
}

impl RunUsage {
    /// `$0.84`, or `~$0.84` when some of it is an estimate.
    pub fn formatted_spent(&self) -> String {
        format_cost_micros(self.spent_micros, self.cost_is_estimate)
    }

    /// No step has reported a cost, though some used tokens: there's no cost to show.
    pub fn cost_not_reported(&self) -> bool {
        self.cost_unreported && self.spent_micros == 0
    }

    /// What the run's footer says of its cost: `Cost $0.84`, `Reported cost $0.84` when it covers
    /// only some steps, or `No cost reported` when none reported one.
    pub fn cost_label(&self) -> String {
        if self.cost_not_reported() {
            "No cost reported".to_owned()
        } else if self.cost_unreported {
            format!("Reported cost {}", self.formatted_spent())
        } else {
            format!("Cost {}", self.formatted_spent())
        }
    }

    /// What the Usage card says about the cost when some of it is an estimate.
    pub fn estimate_note(&self) -> Option<&'static str> {
        self.cost_is_estimate.then_some(
            "~ Includes an agent's own figures at API rates rather than what was billed.",
        )
    }

    /// What the Usage card says about the cost when it covers only some of the run's steps.
    pub fn coverage_note(&self) -> Option<&'static str> {
        if self.cost_not_reported() {
            Some("No step's agent or service reported a cost, so only tokens are counted.")
        } else if self.cost_unreported {
            Some("Covers only the steps whose agent or service reported a cost.")
        } else {
            None
        }
    }
}

/// Errors returned by interactive workflow run mutations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WorkflowRunError {
    #[error("steering instruction cannot be empty")]
    EmptySteeringInstruction,
    #[error("cannot steer a run that has already finished")]
    RunAlreadyTerminal,
    #[error("cannot steer a run that is stopped before its next step; resume it first")]
    RunHeld,
}

/// Complete state of the detailed Workflow Run page (`02 Main.png`).
///
/// A field missing from a saved run takes its value from [`WorkflowRunViewData::default`], so
/// a run saved by an older or newer Bruk still loads with everything it has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowRunViewData {
    /// Present on runs launched with explicit account binding. Historical labels are local only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<crate::run_accounts::RunAccounts>,
    pub project_name: String,
    pub workflow_name: String,
    pub run_number: u32,
    pub execution_state: RunExecutionState,
    pub active_step_index: usize,
    /// Supplied by the run record, including for views saved before work was shown.
    #[serde(skip)]
    pub work_key: Option<factory_types::WorkKey>,
    pub subtitle: String,
    pub worktree_name: String,
    pub branch_name: String,
    pub active_provider_name: String,
    pub attempt_summary: Option<String>,
    /// The timer or external event the chart is waiting for.
    pub machine_wait: Option<String>,
    pub total_elapsed: String,
    /// Saved as `active_extensions_count` before Extensions were renamed to Modules.
    #[serde(alias = "active_extensions_count")]
    pub active_modules_count: usize,
    pub steps: Vec<RunStepDetail>,
    /// Authored states and edges frozen at launch. Reloading a catalog
    /// never changes the diagram saved with this run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::chart::diagram::Diagram>,
    #[serde(skip_serializing_if = "crate::run_facts::RunFacts::is_empty")]
    pub facts: crate::run_facts::RunFacts,
    pub diffs: Vec<DiffFileChange>,
    /// What each writing lane of the run's parallel blocks changed in its copy of the run's files
    /// (BRUK-176), from where its block started, in the order they first changed something. Kept
    /// once a lane's copy has gone.
    pub lane_diffs: Vec<LaneDiff>,
    /// Saved as `budget_guard` while Bruk had spending limits.
    #[serde(alias = "budget_guard")]
    pub usage: RunUsage,
}

impl Default for WorkflowRunViewData {
    /// The empty view of no project or workflow ([`WorkflowRunViewData::empty`]).
    fn default() -> Self {
        Self::empty("", "")
    }
}

/// The run summary while a run goes on `branch` with nothing else to say.
pub fn running_summary(branch: &str) -> String {
    format!("Running on {branch}")
}

/// A failed step's diagnostic belongs to its transcript, outside the run summary.
pub fn step_failure_summary(workflow: &str, index: usize) -> String {
    format!("Failed '{workflow}' at step {}", index + 1)
}

impl WorkflowRunViewData {
    /// Before the runner recorded the originating visit, the saved subtitle
    /// included the whole error. Keep failures before the first step there.
    pub fn restore_legacy_step_failure(&mut self) {
        if self.execution_state == RunExecutionState::Failed
            && let Some(step) = self.steps.get_mut(self.active_step_index)
            && let Some(error) = self
                .subtitle
                .strip_prefix(&format!("Failed '{}': ", self.workflow_name))
        {
            step.record_failure(&self.workflow_name, error);
            self.subtitle = step_failure_summary(&self.workflow_name, self.active_step_index);
        }
    }

    /// Clean empty workflow run view state when no run exists yet.
    pub fn empty(project_name: &str, workflow_name: &str) -> Self {
        Self {
            project_name: project_name.to_owned(),
            workflow_name: workflow_name.to_owned(),
            run_number: 0,
            execution_state: RunExecutionState::Stopped,
            active_step_index: 0,
            work_key: None,
            subtitle: "No runs recorded for this workflow yet".to_owned(),
            worktree_name: String::new(),
            branch_name: String::new(),
            accounts: None,
            active_provider_name: String::new(),
            attempt_summary: None,
            machine_wait: None,
            total_elapsed: "0:00".to_owned(),
            active_modules_count: 0,
            steps: Vec::new(),
            chart: None,
            facts: Default::default(),
            diffs: Vec::new(),
            lane_diffs: Vec::new(),
            usage: RunUsage::default(),
        }
    }

    /// The view of run `run_number` of `workflow_name` in `project_name` as it starts, before its
    /// first event.
    pub fn starting(project_name: &str, workflow_name: &str, run_number: u32) -> Self {
        Self {
            run_number,
            execution_state: RunExecutionState::Running,
            subtitle: format!("Starting run #{run_number}…"),
            ..Self::empty(project_name, workflow_name)
        }
    }

    /// True when no real or demo run has been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.run_number == 0 && self.steps.is_empty()
    }

    /// Scripted agent transcripts, step settings and file contents
    /// shared by the original fixture and the in-memory demo runner.
    pub fn release_examples() -> (Vec<RunStepDetail>, Vec<DiffFileChange>) {
        let git = StepGitInfo {
            mode_badge: "Worktree".to_owned(),
            machine: "This Mac".to_owned(),
            branch: "release/2.8".to_owned(),
            checkout: "Worktree of ~/Code/api-gat...".to_owned(),
            working_dir: "~/.bruk/worktrees/run-...".to_owned(),
        };

        let steps = vec![
            RunStepDetail {
                number: 1,
                step_id: "gather-changes".to_owned(),
                node_path: NodePath::new().child("gather-changes"),
                step_kind: "agent_task".to_owned(),
                title: "Gather changes".to_owned(),
                status: RunStepStatus::Done,
                duration: Some("0:41".to_owned()),
                loop_badge: None,
                actor_badge: "Antigravity".to_owned(),
                agent: StepAgentInfo {
                    agent_name: "release-collector".to_owned(),
                    agent_scope: Some("repository".to_owned()),
                    provider: "Antigravity".to_owned(),
                    model: "gemini-4-neon-medium".to_owned(),
                    sandbox: "Read only".to_owned(),
                    config: "Isolated · Bruk-managed".to_owned(),
                    approvals: "Auto-approve".to_owned(),
                },
                git: git.clone(),
                progress: StepProgressInfo {
                    loop_label: None,
                    exit_when: None,
                    elapsed: "0:41".to_owned(),
                    tokens: "14.8k in · 2.1k out".to_owned(),
                    ..StepProgressInfo::default()
                },
                inputs: vec![
                    StepIoBinding {
                        name: "version".to_owned(),
                        source: "Run input".to_owned(),
                    },
                    StepIoBinding {
                        name: "branch".to_owned(),
                        source: "Run input".to_owned(),
                    },
                ],
                outputs: vec![StepOutputChip {
                    name: "commit-summary".to_owned(),
                    pending: false,
                }],
                transcript: vec![
                    StepTranscriptEntry::AgentTurn {record:None,
                        badge: "Ag".to_owned(),
                        attempt_banner: None,
                        body: "Collected 19 commits merged since tag v2.7.3 across routing, auth session handling, and Redis rate limiting.".to_owned(),
                    },
                    StepTranscriptEntry::ToolCall {record:None,
                        verb: "Ran".to_owned(),
                        target: "git log v2.7.3..HEAD --oneline".to_owned(),
                        status_text: "Exit 0".to_owned(),
                        status_tone: ToolStatusTone::Success,
                        output_lines: vec![
                            TerminalLine {
                                badge: Some("INFO".to_owned()),
                                badge_tone: TerminalBadgeTone::Info,
                                text: "19 commits grouped into 4 features, 6 fixes, 2 docs updates".to_owned(),
                                muted_suffix: None,
                            },
                        ],
                        expanded: false,
                    },
                ],
                next_callout: Some((
                    "Next: draft changelog".to_owned(),
                    "Claude will turn the commit summary into user-facing release notes for v2.8.0.".to_owned(),
                )),
                gate_id: None,
                gate_choices: Vec::new(),
                skipped_by: None,
                question_round: None,
            },
            RunStepDetail {
                number: 2,
                step_id: "draft-changelog".to_owned(),
                node_path: NodePath::new().child("draft-changelog"),
                step_kind: "agent_task".to_owned(),
                title: "Draft changelog".to_owned(),
                status: RunStepStatus::Done,
                duration: Some("1:12".to_owned()),
                loop_badge: None,
                actor_badge: "Claude".to_owned(),
                agent: StepAgentInfo {
                    agent_name: "release-writer".to_owned(),
                    agent_scope: Some("repository".to_owned()),
                    provider: "Claude".to_owned(),
                    model: "claude-sonnet-4-6".to_owned(),
                    sandbox: "Workspace write".to_owned(),
                    config: "Isolated · Bruk-managed".to_owned(),
                    approvals: "On request".to_owned(),
                },
                git: git.clone(),
                progress: StepProgressInfo {
                    loop_label: None,
                    exit_when: None,
                    elapsed: "1:12".to_owned(),
                    tokens: "26.4k in · 4.9k out".to_owned(),
                    ..StepProgressInfo::default()
                },
                inputs: vec![
                    StepIoBinding {
                        name: "commit-summary".to_owned(),
                        source: "Step 1 output".to_owned(),
                    },
                    StepIoBinding {
                        name: "version".to_owned(),
                        source: "Run input".to_owned(),
                    },
                ],
                outputs: vec![StepOutputChip {
                    name: "changelog".to_owned(),
                    pending: false,
                }],
                transcript: vec![
                    StepTranscriptEntry::AgentTurn {record:None,
                        badge: "Cl".to_owned(),
                        attempt_banner: None,
                        body: "Drafted the v2.8.0 section in CHANGELOG.md highlighting rate-limit headers, HTTP 429 burst handling, and session refresh stability.".to_owned(),
                    },
                    StepTranscriptEntry::ToolCall {record:None,
                        verb: "Edited".to_owned(),
                        target: "CHANGELOG.md".to_owned(),
                        status_text: "+18 −0".to_owned(),
                        status_tone: ToolStatusTone::Neutral,
                        output_lines: Vec::new(),
                        expanded: false,
                    },
                ],
                next_callout: Some((
                    "Next: fix until tests pass".to_owned(),
                    "Codex will bump the package version and loop until the test suite passes cleanly.".to_owned(),
                )),
                gate_id: None,
                gate_choices: Vec::new(),
                skipped_by: None,
                question_round: None,
            },
            RunStepDetail {
                number: 3,
                step_id: "implement".to_owned(),
                node_path: NodePath::new().child("fix-loop").child("implement"),
                step_kind: "agent_task".to_owned(),
                title: "Fix until tests pass".to_owned(),
                status: RunStepStatus::Running,
                duration: Some("2:05".to_owned()),
                loop_badge: Some("Loop · attempt 2 of 5".to_owned()),
                actor_badge: "Codex".to_owned(),
                agent: StepAgentInfo {
                    agent_name: "implementer".to_owned(),
                    agent_scope: Some("repository".to_owned()),
                    provider: "Codex".to_owned(),
                    model: "Pinned in agent".to_owned(),
                    sandbox: "Workspace write".to_owned(),
                    config: "Isolated · Bruk-managed".to_owned(),
                    approvals: "On request".to_owned(),
                },
                git: git.clone(),
                progress: StepProgressInfo {
                    loop_label: Some("Attempt 2 of 5".to_owned()),
                    exit_when: Some("0 failing tests".to_owned()),
                    elapsed: "2:05".to_owned(),
                    tokens: "48.2k in · 6.1k out".to_owned(),
                    ..StepProgressInfo::default()
                },
                inputs: vec![
                    StepIoBinding {
                        name: "changelog".to_owned(),
                        source: "Step 2 output".to_owned(),
                    },
                    StepIoBinding {
                        name: "version".to_owned(),
                        source: "Run input".to_owned(),
                    },
                ],
                outputs: vec![
                    StepOutputChip {
                        name: "diff".to_owned(),
                        pending: false,
                    },
                    StepOutputChip {
                        name: "test-report".to_owned(),
                        pending: true,
                    },
                ],
                transcript: vec![
                    StepTranscriptEntry::AgentTurn {record:None,
                        badge: "Cx".to_owned(),
                        attempt_banner: Some(AttemptBanner {
                            summary: "Attempt 1 · 2 tests failed · output passed to attempt 2".to_owned(),
                            details: "FAIL src/version.test.ts — expected APP_VERSION to equal \"2.7.3\", received \"2.8.0\" (2 assertions).".to_owned(),
                        }),
                        body: "Attempt 1 left two failing assertions in src/version.test.ts. I'll update the expected version string there and re-run the full suite.".to_owned(),
                    },
                    StepTranscriptEntry::ToolCall {record:None,
                        verb: "Edited".to_owned(),
                        target: "package.json".to_owned(),
                        status_text: "+1 −1".to_owned(),
                        status_tone: ToolStatusTone::Neutral,
                        output_lines: vec![
                            TerminalLine {
                                badge: Some("−".to_owned()),
                                badge_tone: TerminalBadgeTone::Fail,
                                text: "  \"version\": \"2.7.3\",".to_owned(),
                                muted_suffix: None,
                            },
                            TerminalLine {
                                badge: Some("+".to_owned()),
                                badge_tone: TerminalBadgeTone::Pass,
                                text: "  \"version\": \"2.8.0\",".to_owned(),
                                muted_suffix: None,
                            },
                        ],
                        expanded: false,
                    },
                    StepTranscriptEntry::ToolCall {record:None,
                        verb: "Ran".to_owned(),
                        target: "npm version 2.8.0 --no-git-tag-version".to_owned(),
                        status_text: "Exit 0".to_owned(),
                        status_tone: ToolStatusTone::Success,
                        output_lines: vec![TerminalLine {
                            badge: Some("INFO".to_owned()),
                            badge_tone: TerminalBadgeTone::Info,
                            text: "v2.8.0".to_owned(),
                            muted_suffix: None,
                        }],
                        expanded: false,
                    },
                    StepTranscriptEntry::ToolCall {record:None,
                        verb: "Running".to_owned(),
                        target: "npm test".to_owned(),
                        status_text: "0:38".to_owned(),
                        status_tone: ToolStatusTone::Running,
                        output_lines: vec![
                            TerminalLine {
                                badge: Some("PASS".to_owned()),
                                badge_tone: TerminalBadgeTone::Pass,
                                text: "src/router.test.ts".to_owned(),
                                muted_suffix: Some("(42 tests)".to_owned()),
                            },
                            TerminalLine {
                                badge: Some("PASS".to_owned()),
                                badge_tone: TerminalBadgeTone::Pass,
                                text: "src/auth/session.test.ts".to_owned(),
                                muted_suffix: Some("(18 tests)".to_owned()),
                            },
                            TerminalLine {
                                badge: Some("PASS".to_owned()),
                                badge_tone: TerminalBadgeTone::Pass,
                                text: "src/version.test.ts".to_owned(),
                                muted_suffix: Some("(3 tests)".to_owned()),
                            },
                            TerminalLine {
                                badge: Some("RUNS".to_owned()),
                                badge_tone: TerminalBadgeTone::Runs,
                                text: "src/ratelimit.test.ts".to_owned(),
                                muted_suffix: None,
                            },
                        ],
                        expanded: true,
                    },
                ],
                next_callout: Some((
                    "Next: approval gate".to_owned(),
                    "You'll get a notification to review the diff and test report before the pull request opens.".to_owned(),
                )),
                gate_id: None,
                gate_choices: Vec::new(),
                skipped_by: None,
                question_round: None,
            },
            RunStepDetail {
                number: 4,
                step_id: "review-gate".to_owned(),
                node_path: NodePath::new().child("review-gate"),
                step_kind: "approval_gate".to_owned(),
                title: "Review gate".to_owned(),
                status: RunStepStatus::Queued,
                duration: None,
                loop_badge: None,
                actor_badge: "You".to_owned(),
                agent: StepAgentInfo {
                    agent_name: "human-review".to_owned(),
                    agent_scope: Some("gate".to_owned()),
                    provider: "You".to_owned(),
                    model: "Manual decision".to_owned(),
                    sandbox: "No execution".to_owned(),
                    config: "Required before PR".to_owned(),
                    approvals: "Operator sign-off".to_owned(),
                },
                git: git.clone(),
                progress: StepProgressInfo {
                    loop_label: None,
                    exit_when: Some("Approved by operator".to_owned()),
                    elapsed: "—".to_owned(),
                    tokens: "0 in · 0 out".to_owned(),
                    ..StepProgressInfo::default()
                },
                inputs: vec![
                    StepIoBinding {
                        name: "diff".to_owned(),
                        source: "Step 3 output".to_owned(),
                    },
                    StepIoBinding {
                        name: "test-report".to_owned(),
                        source: "Step 3 output".to_owned(),
                    },
                ],
                outputs: vec![StepOutputChip {
                    name: "approval".to_owned(),
                    pending: true,
                }],
                transcript: vec![StepTranscriptEntry::AgentTurn {record:None,
                    badge: "You".to_owned(),
                    attempt_banner: None,
                    body: "Waiting for Step 3 to finish the test suite before asking for your approval. Once ready, verify the v2.8.0 changelog, version bump, and test report to unlock PR creation.".to_owned(),
                }],
                next_callout: Some((
                    "Next: open pull request".to_owned(),
                    "After you approve, Claude will push release/2.8 and open the release pull request.".to_owned(),
                )),
                gate_id: None,
                gate_choices: Vec::new(),
                skipped_by: None,
                question_round: None,
            },
            RunStepDetail {
                number: 5,
                step_id: "open-pr".to_owned(),
                node_path: NodePath::new().child("open-pr"),
                step_kind: "agent_task".to_owned(),
                title: "Open pull request".to_owned(),
                status: RunStepStatus::Queued,
                duration: None,
                loop_badge: None,
                actor_badge: "Claude".to_owned(),
                agent: StepAgentInfo {
                    agent_name: "pr-publisher".to_owned(),
                    agent_scope: Some("repository".to_owned()),
                    provider: "Claude".to_owned(),
                    model: "claude-sonnet-4-6".to_owned(),
                    sandbox: "Workspace write".to_owned(),
                    config: "Isolated · Bruk-managed".to_owned(),
                    approvals: "On request".to_owned(),
                },
                git,
                progress: StepProgressInfo {
                    loop_label: None,
                    exit_when: None,
                    elapsed: "—".to_owned(),
                    tokens: "0 in · 0 out".to_owned(),
                    ..StepProgressInfo::default()
                },
                inputs: vec![
                    StepIoBinding {
                        name: "changelog".to_owned(),
                        source: "Step 2 output".to_owned(),
                    },
                    StepIoBinding {
                        name: "approval".to_owned(),
                        source: "Step 4 output".to_owned(),
                    },
                ],
                outputs: vec![StepOutputChip {
                    name: "pull-request".to_owned(),
                    pending: true,
                }],
                transcript: vec![StepTranscriptEntry::AgentTurn {record:None,
                    badge: "Cl".to_owned(),
                    attempt_banner: None,
                    body: "Queued behind Review gate. Will push branch release/2.8 and open a GitHub pull request with the v2.8.0 changelog summary.".to_owned(),
                }],
                next_callout: None,
                gate_id: None,
                gate_choices: Vec::new(),
                skipped_by: None,
                question_round: None,
            },
        ];

        let diffs = vec![
            DiffFileChange {
                path: "package.json".to_owned(),
                additions: 1,
                deletions: 1,
                hunk_header: "@@ -1,6 +1,6 @@".to_owned(),
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: " {".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: "   \"name\": \"@acme/api-gateway\",".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        text: "-  \"version\": \"2.7.3\",".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+  \"version\": \"2.8.0\",".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: "   \"private\": true,".to_owned(),
                    },
                ],
            },
            DiffFileChange {
                path: "src/version.test.ts".to_owned(),
                additions: 2,
                deletions: 2,
                hunk_header: "@@ -8,10 +8,10 @@ describe('version endpoint', () => {".to_owned(),
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: "   it('returns package release version', () => {".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        text: "-    expect(APP_VERSION).toBe('2.7.3');".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+    expect(APP_VERSION).toBe('2.8.0');".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: "   });".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: "   it('formats X-Gateway-Version header', () => {".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        text: "-    expect(versionHeader()).toBe('api-gateway/2.7.3');".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+    expect(versionHeader()).toBe('api-gateway/2.8.0');".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: "   });".to_owned(),
                    },
                ],
            },
            DiffFileChange {
                path: "CHANGELOG.md".to_owned(),
                additions: 7,
                deletions: 0,
                hunk_header: "@@ -1,3 +1,10 @@".to_owned(),
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Context,
                        text: " # Changelog".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+## [2.8.0] - 2026-11-21".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+### Added".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+- Expose X-RateLimit-* headers on public gateway routes (#322)"
                            .to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+### Fixed".to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+- Return HTTP 429 with Retry-After on Redis burst limits (#310)"
                            .to_owned(),
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        text: "+- Retry transient auth service errors (#318)".to_owned(),
                    },
                ],
            },
        ];

        (steps, diffs)
    }

    /// Original release fixture used by tests of the run model.
    pub fn sample_release_prep() -> Self {
        let (steps, diffs) = Self::release_examples();
        Self {
            project_name: "api-gateway".to_owned(),
            workflow_name: "Release prep".to_owned(),
            run_number: 42,
            execution_state: RunExecutionState::Running,
            active_step_index: 2,
            work_key: None,
            subtitle: "Started 4 min ago by you on This Mac · No issue attached · Inputs: version 2.8.0, branch release/2.8".to_owned(),
            worktree_name: "run-42".to_owned(),
            branch_name: "release/2.8".to_owned(),
            accounts: None,
            active_provider_name: "Codex".to_owned(),
            attempt_summary: Some("attempt 2 of 5".to_owned()),
            machine_wait: None,
            total_elapsed: "4:02".to_owned(),
            active_modules_count: 4,
            steps,
            // Drawn as its steps in a row, as a run an older Bruk saved is.
            chart: None,
            facts: Default::default(),
            diffs,
            lane_diffs: Vec::new(),
            usage: RunUsage {
                tokens: 101_400,
                spent_micros: 840_000,
                ..RunUsage::default()
            },
        }
    }

    /// State shown in the footer: the run's status, or what its chart waits for while it has
    /// no runnable work. It never says how far the run got: a run at its last step can still have
    /// work to do (BRUK-918).
    pub fn status_text(&self) -> String {
        match (self.execution_state, &self.machine_wait) {
            (RunExecutionState::Running, Some(waiting)) => waiting.clone(),
            (RunExecutionState::Interrupted, _) => "Interrupted · awaiting recovery".to_owned(),
            _ => self.status_label(),
        }
    }

    /// Footer status summary shown on the bottom-left bar.
    pub fn footer_summary(&self) -> String {
        let mut location = String::new();
        if !self.worktree_name.is_empty() {
            location.push_str(" in worktree ");
            location.push_str(&self.worktree_name);
        }
        if !self.branch_name.is_empty() {
            location.push_str(" on ");
            location.push_str(&self.branch_name);
        }
        match self.execution_state {
            RunExecutionState::Interrupted => {
                "Review the last saved work before continuing".to_owned()
            }
            RunExecutionState::Running => {
                // The last step to start may now be waiting for a
                // decision while another lane continues working.
                let mut running = self
                    .steps
                    .iter()
                    .enumerate()
                    .filter(|(_, step)| step.status == RunStepStatus::Running);
                let (provider, current) = match (running.next(), running.next()) {
                    (Some((i, step)), None) => (
                        step.agent.provider.trim(),
                        (i == self.active_step_index).then_some(step),
                    ),
                    // Between attempts the last try is still relevant,
                    // though no provider is currently working.
                    (None, _) => ("", self.steps.get(self.active_step_index)),
                    _ => ("", None),
                };
                let attempt = current
                    .filter(|step| step.loop_badge.is_some())
                    .and(self.attempt_summary.as_deref());
                let suffix = self
                    .machine_wait
                    .as_deref()
                    .or(attempt)
                    .map(|label| format!(" · {label}"))
                    .unwrap_or_default();
                if matches!(provider, "" | "—") {
                    format!("Run #{} running{location}{suffix}", self.run_number)
                } else {
                    format!("{provider} running{location}{suffix}")
                }
            }
            RunExecutionState::Pausing => {
                let active = self
                    .steps
                    .iter()
                    .filter(|s| s.status == RunStepStatus::Running)
                    .map(|s| s.title.as_str())
                    .collect::<Vec<_>>();
                if active.is_empty() {
                    "Waiting for workers and saving progress…".into()
                } else {
                    format!("Finishing {} before saving progress", active.join(", "))
                }
            }
            RunExecutionState::Resuming => "Checking the workspace and agent access…".into(),
            RunExecutionState::WaitingForSetup if self.waiting_for_answers() => {
                "Reply to the agent in the Inbox.".into()
            }
            RunExecutionState::WaitingForSetup => "Waiting for a session setup decision".into(),
            RunExecutionState::Paused if self.facts.storage.is_some() => {
                crate::output::StoragePause::QUIT_WARNING.into()
            }
            RunExecutionState::Paused => {
                "Progress saved. You can quit Bruk and resume this run later.".into()
            }
            RunExecutionState::NeedsApproval => format!("Waiting for your approval{location}"),
            RunExecutionState::Succeeded => format!("Run #{} completed{location}", self.run_number),
            RunExecutionState::Failed => format!("Run #{} failed{location}", self.run_number),
            RunExecutionState::Stopped => format!("Run #{} stopped{location}", self.run_number),
            RunExecutionState::Frozen
            | RunExecutionState::NeedsSignIn
            | RunExecutionState::TimedOut
            | RunExecutionState::SettingsChanged
            | RunExecutionState::MergeConflict => {
                let state = match self.execution_state {
                    RunExecutionState::Frozen => "frozen",
                    RunExecutionState::TimedOut => "timed out",
                    RunExecutionState::SettingsChanged => {
                        "waits for you to keep or undo a settings change"
                    }
                    RunExecutionState::MergeConflict => "waits for you to resolve a merge conflict",
                    _ => "needs sign-in",
                };
                // A run held before it started has no worktree or branch yet.
                if self.branch_name.is_empty() {
                    format!("Run #{} {state} before it started", self.run_number)
                } else {
                    format!("Run #{} {state}{location}", self.run_number)
                }
            }
        }
    }

    /// Changes the run's status as `event` says, through [`RunExecutionState::change`], which
    /// logs the change by run number or refuses it. Display names can contain private text.
    /// `Ok(false)` when the event leaves it as it was.
    pub fn change_status(&mut self, event: RunStatusEvent) -> Result<bool, RunStatusRefused> {
        self.execution_state
            .change(event, format_args!("run_number={}", self.run_number))
    }

    /// How many of the run's steps run now: several at once in a parallel block's lanes
    /// (BRUK-175).
    pub fn running_steps(&self) -> usize {
        self.steps
            .iter()
            .filter(|step| step.status == RunStepStatus::Running)
            .count()
    }

    pub fn waiting_for_answers(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.status == RunStepStatus::WaitingForAnswers)
    }

    /// What the run's status says (BRUK-175): its state's label, and while several of its steps
    /// run at once, how many (`Running · 3 steps`).
    pub fn status_label(&self) -> String {
        if self.execution_state == RunExecutionState::WaitingForSetup && self.waiting_for_answers()
        {
            return RunStepStatus::WaitingForAnswers.label().into();
        }
        let label = self.execution_state.label();
        match self.running_steps() {
            running if running > 1 && self.execution_state == RunExecutionState::Running => {
                format!("{label} \u{b7} {running} steps")
            }
            _ => label.to_owned(),
        }
    }

    /// Settles the run's status on what its steps do (BRUK-175): running while any of them runs;
    /// once none does, waiting for approval while one waits for a person, or paused while one
    /// waits for someone before its session opens. A run that isn't live keeps its status.
    pub fn settle_status(&mut self) {
        if !matches!(
            self.execution_state,
            RunExecutionState::Running
                | RunExecutionState::WaitingForSetup
                | RunExecutionState::NeedsApproval
        ) {
            return;
        }
        let waiting = |status: RunStepStatus| self.steps.iter().any(|step| step.status == status);
        let event = if self.running_steps() > 0 {
            RunStatusEvent::StepStarted
        } else if waiting(RunStepStatus::NeedsApproval) {
            RunStatusEvent::ApprovalRequested
        } else if waiting(RunStepStatus::Paused) || self.waiting_for_answers() {
            RunStatusEvent::SetupRequested
        } else {
            return;
        };
        let _ = self.change_status(event);
    }

    /// A request leaves every worker row alone until the runner reports back.
    pub fn toggle_pause(&mut self) -> bool {
        if self.execution_state == RunExecutionState::Resuming {
            return false;
        }
        let event = if self.execution_state == RunExecutionState::Paused {
            RunStatusEvent::ResumeRequested
        } else {
            RunStatusEvent::PauseRequested
        };
        self.change_status(event) == Ok(true)
    }

    /// Stops a run that hasn't ended, and the step it is at. False for one that has.
    pub fn stop(&mut self) -> bool {
        if self.change_status(RunStatusEvent::Stopped) != Ok(true) {
            return false;
        }
        self.stop_current_step();
        true
    }

    /// Stops the step the run is at, its subagents that didn't say how they ended, and a loop's
    /// wait before its next attempt (BRUK-144): what stopping the run stops with it.
    pub fn stop_current_step(&mut self) {
        self.machine_wait = None;
        for step in &mut self.steps {
            if step.status == RunStepStatus::WaitingForAnswers {
                step.status = RunStepStatus::Stopped;
                step.next_callout = None;
            }
        }
        if let Some(step) = self.steps.get_mut(self.active_step_index) {
            step.status = RunStepStatus::Stopped;
            step.settle_subagents();
        }
    }

    /// Appends a user steering instruction and simulated agent reply to the selected step.
    pub fn steer_step(
        &mut self,
        step_index: usize,
        instruction: &str,
    ) -> Result<(), WorkflowRunError> {
        let trimmed = instruction.trim();
        if trimmed.is_empty() {
            return Err(WorkflowRunError::EmptySteeringInstruction);
        }
        if self.execution_state.is_terminal() {
            return Err(WorkflowRunError::RunAlreadyTerminal);
        }
        if self.execution_state.is_held() {
            return Err(WorkflowRunError::RunHeld);
        }
        let idx = step_index.min(self.steps.len().saturating_sub(1));
        if let Some(step) = self.steps.get_mut(idx) {
            let badge = match step.actor_badge.as_str() {
                "Codex" => "Cx",
                "Antigravity" => "Ag",
                "You" => "You",
                _ => "Cl",
            }
            .to_owned();
            step.transcript.push(StepTranscriptEntry::UserSteering {
                record: None,
                message: trimmed.to_owned(),
            });
            step.transcript.push(StepTranscriptEntry::AgentTurn {
                record: None,
                badge,
                attempt_banner: None,
                body: format!(
                    "Got it — applying your steering instruction (\"{trimmed}\") to step {} ({}).",
                    step.number, step.title
                ),
            });
        }
        Ok(())
    }

    /// Approves the review gate step of a run no runner runs (Demo Mode's) and marks the run
    /// succeeded, every step done. False for a run that has ended or is held.
    pub fn approve_review_gate(&mut self) -> bool {
        if self.change_status(RunStatusEvent::Approved).is_err() {
            return false;
        }
        for step in &mut self.steps {
            step.status = RunStepStatus::Done;
            if step.duration.is_none() {
                step.duration = Some("0:14".to_owned());
            }
            for output in &mut step.outputs {
                output.pending = false;
            }
        }
        self.active_step_index = self.steps.len().saturating_sub(1);
        self.attempt_summary = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::steps::StepKind;

    use super::*;

    /// With several steps running at once (BRUK-175), the run shows Running and how many; it
    /// shows Needs approval only once no step runs beside the gate.
    #[test]
    fn a_run_shows_running_while_any_step_runs_and_how_many() {
        let step = |status| RunStepDetail {
            status,
            ..RunStepDetail::default()
        };
        let mut run = WorkflowRunViewData::empty("api", "Checks");
        run.execution_state = RunExecutionState::Running;
        run.steps = vec![
            step(RunStepStatus::Running),
            step(RunStepStatus::Running),
            step(RunStepStatus::NeedsApproval),
        ];
        run.settle_status();
        assert_eq!(run.execution_state, RunExecutionState::Running);
        assert_eq!(run.status_label(), "Running · 2 steps");
        assert_eq!(run.status_text(), "Running · 2 steps");

        run.steps[0].status = RunStepStatus::Done;
        run.settle_status();
        assert_eq!(run.status_label(), "Running");
        assert_eq!(run.status_text(), "Running");
        run.steps[1].status = RunStepStatus::Done;
        run.settle_status();
        assert_eq!(run.execution_state, RunExecutionState::NeedsApproval);

        run.steps.push(step(RunStepStatus::WaitingForAnswers));
        run.settle_status();
        assert_eq!(run.execution_state, RunExecutionState::NeedsApproval);
        run.steps[2].status = RunStepStatus::Done;
        run.settle_status();
        assert_eq!(run.status_text(), "Waiting for answers");
    }

    /// A run at its last step can have work left, so its pill says only that it runs, or what it
    /// waits for (BRUK-918).
    #[test]
    fn a_runs_pill_never_counts_its_steps() {
        let mut run = WorkflowRunViewData::empty("api", "Release");
        run.execution_state = RunExecutionState::Running;
        run.steps = vec![RunStepDetail::default(); 38];
        run.active_step_index = 37;
        run.steps[37].status = RunStepStatus::Running;
        assert_eq!(run.status_text(), "Running");

        run.machine_wait = Some("Waiting 30 s".to_owned());
        assert_eq!(run.status_text(), "Waiting 30 s");
        run.execution_state = RunExecutionState::Failed;
        assert_eq!(run.status_text(), "Failed");
        run.execution_state = RunExecutionState::Interrupted;
        assert_eq!(run.status_text(), "Interrupted · awaiting recovery");
    }

    /// A step's subagent runs, with their own entries, are saved with its transcript and read back
    /// as they were; stopping the run settles those that didn't say how they ended (BRUK-113).
    #[test]
    fn a_steps_subagent_runs_are_kept_with_its_transcript_and_settled_when_it_stops() {
        let mut finished: StepSubagentRun =
            SubagentRun::started("helper-1", "helper", "Helper", "Count the files.", false);
        finished.entries.push(StepTranscriptEntry::AgentTurn {
            record: None,
            badge: "Claude".to_owned(),
            attempt_banner: None,
            body: "There are 3.".to_owned(),
        });
        finished.finish(&factory_types::SubagentEnd {
            status: SubagentStatus::Finished,
            report: "There are 3.".to_owned(),
            duration_ms: Some(2_000),
            tokens: 110,
            cost_micros: 10_000,
            cost_is_estimate: false,
            tokens_unreported: false,
        });
        let queued: StepSubagentRun =
            SubagentRun::started("helper-2", "helper", "Helper", "Count again.", true);
        let mut run = WorkflowRunViewData::empty("api", "Delegate");
        run.execution_state = RunExecutionState::Running;
        run.steps = vec![RunStepDetail {
            transcript: vec![
                StepTranscriptEntry::Subagent {
                    record: None,
                    run: finished,
                },
                StepTranscriptEntry::Subagent {
                    record: None,
                    run: queued,
                },
                StepTranscriptEntry::SubagentWait {
                    record: None,
                    wait: SubagentWait::default(),
                },
            ],
            ..RunStepDetail::default()
        }];

        let saved = serde_json::to_string(&run).unwrap();
        let loaded: WorkflowRunViewData = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, run);
        let runs: Vec<&str> = loaded.steps[0]
            .subagents()
            .map(|run| run.child_id.as_str())
            .collect();
        assert_eq!(runs, ["helper-1", "helper-2"]);

        assert!(run.stop());
        let statuses: Vec<SubagentStatus> =
            run.steps[0].subagents().map(|run| run.status).collect();
        assert_eq!(
            statuses,
            [SubagentStatus::Finished, SubagentStatus::Stopped]
        );
        assert!(run.steps[0].subagent_mut("helper-3").is_none());
    }

    /// A run held before a step says so beside its number and in the footer, before it started
    /// or in its worktree, and can be stopped but not steered or approved (BRUK-105).
    #[test]
    fn a_held_run_says_where_it_stopped_and_can_only_be_stopped() {
        let mut run = WorkflowRunViewData::sample_release_prep();
        run.execution_state = RunExecutionState::Frozen;
        run.active_step_index = 2;
        assert_eq!(run.status_text(), "Frozen");
        assert!(run.execution_state.is_held());
        assert!(!run.execution_state.is_terminal());
        assert_eq!(
            run.footer_summary(),
            format!(
                "Run #42 frozen in worktree {} on {}",
                run.worktree_name, run.branch_name
            )
        );
        assert_eq!(
            run.steer_step(2, "skip the e2e suite"),
            Err(WorkflowRunError::RunHeld)
        );
        assert!(!run.approve_review_gate());

        run.execution_state = RunExecutionState::NeedsSignIn;
        run.branch_name.clear();
        assert_eq!(run.status_text(), "Needs sign-in");
        assert_eq!(
            run.footer_summary(),
            "Run #42 needs sign-in before it started"
        );
        assert_eq!(RunExecutionState::NeedsSignIn.label(), "Needs sign-in");

        // Timed out at a step whose agent went quiet (BRUK-116): held at that step, not before it.
        run.execution_state = RunExecutionState::TimedOut;
        run.branch_name = "agent/fix".to_owned();
        assert!(run.execution_state.is_held());
        assert_eq!(run.status_text(), "Timed out");
        assert_eq!(
            run.footer_summary(),
            format!(
                "Run #42 timed out in worktree {} on agent/fix",
                run.worktree_name
            )
        );
        assert_eq!(
            run.steer_step(2, "skip the e2e suite"),
            Err(WorkflowRunError::RunHeld)
        );
        assert_eq!(RunStepStatus::TimedOut.label(), "Timed out");
        assert_eq!(RunStepStatus::NeedsSignIn.label(), "Needs sign-in");

        // Frozen at a read-only step that moved its checkout (BRUK-131).
        run.execution_state = RunExecutionState::Frozen;
        run.steps[run.active_step_index].status = RunStepStatus::Failed;
        assert_eq!(run.status_text(), "Frozen");

        // Held before its next agent step for a change to the agents' settings (BRUK-154).
        run.execution_state = RunExecutionState::SettingsChanged;
        run.steps[run.active_step_index].status = RunStepStatus::Queued;
        assert!(run.execution_state.is_held());
        assert_eq!(run.status_text(), "Agent settings changed");
        assert_eq!(
            run.footer_summary(),
            format!(
                "Run #42 waits for you to keep or undo a settings change in worktree {} on agent/fix",
                run.worktree_name
            )
        );
        assert_eq!(
            RunExecutionState::SettingsChanged.label(),
            "Agent settings changed"
        );

        // Held at a parallel block's join for a merge conflict (BRUK-176).
        run.execution_state = RunExecutionState::MergeConflict;
        assert!(run.execution_state.is_held());
        assert_eq!(run.status_text(), "Merge conflict");
        assert_eq!(
            run.footer_summary(),
            format!(
                "Run #42 waits for you to resolve a merge conflict in worktree {} on agent/fix",
                run.worktree_name
            )
        );
        assert_eq!(RunExecutionState::MergeConflict.label(), "Merge conflict");
        assert!(run.stop());
        assert_eq!(run.execution_state, RunExecutionState::Stopped);
    }

    /// Each lane's diff takes the place of what it showed before, in the order lanes first changed
    /// something, and a lane that changed nothing shows nothing (BRUK-176).
    #[test]
    fn each_lanes_diff_takes_the_place_of_its_last() {
        let mut run = WorkflowRunViewData::starting("repo", "Fix", 1);
        let block: NodePath = "checks".parse().unwrap();
        let file = |path: &str| DiffFileChange {
            path: path.to_owned(),
            ..DiffFileChange::default()
        };
        run.set_lane_diff(&block, "Checks", "lint", Vec::new());
        assert!(run.lane_diffs.is_empty());
        run.set_lane_diff(&block, "Checks", "test", vec![file("a.ts")]);
        run.set_lane_diff(&block, "Checks", "lint", vec![file("b.ts")]);
        run.set_lane_diff(&block, "Checks", "test", vec![file("a.ts"), file("c.ts")]);
        let shown: Vec<(&str, usize)> = run
            .lane_diffs
            .iter()
            .map(|lane| (lane.lane.as_str(), lane.diffs.len()))
            .collect();
        assert_eq!(shown, [("test", 2), ("lint", 1)]);
        assert_eq!(run.lane_diffs[0].block_name, "Checks");
    }

    #[test]
    fn sample_release_prep_matches_reference_mockup() {
        let run = WorkflowRunViewData::sample_release_prep();

        assert_eq!(run.project_name, "api-gateway");
        assert_eq!(run.workflow_name, "Release prep");
        assert_eq!(run.run_number, 42);
        assert_eq!(run.status_text(), "Running");
        assert_eq!(run.steps.len(), 5);
        assert_eq!(run.diffs.len(), 3);
        assert_eq!(run.steps[0].title, "Gather changes");
        assert_eq!(run.steps[1].title, "Draft changelog");
        assert_eq!(run.steps[2].title, "Fix until tests pass");
        assert_eq!(run.steps[3].title, "Review gate");
        assert_eq!(run.steps[4].title, "Open pull request");
        let kinds: Vec<Option<StepKind>> = run.steps.iter().map(RunStepDetail::kind).collect();
        assert_eq!(
            kinds,
            [
                Some(StepKind::AgentTask),
                Some(StepKind::AgentTask),
                Some(StepKind::AgentTask),
                Some(StepKind::ApprovalGate),
                Some(StepKind::AgentTask),
            ]
        );
        assert_eq!(run.steps[3].step_id, "review-gate");
        assert_eq!(run.usage.formatted_spent(), "$0.84");
        assert_eq!(run.usage.cost_label(), "Cost $0.84");
        assert_eq!(run.usage.estimate_note(), None);
        assert_eq!(run.usage.coverage_note(), None);
        assert_eq!(
            run.footer_summary(),
            "Codex running in worktree run-42 on release/2.8 · attempt 2 of 5"
        );
    }

    #[test]
    fn footer_names_only_the_worker_still_running_in_a_parallel_block() {
        let mut run = WorkflowRunViewData::sample_release_prep();
        // The last start was a review. A different job is still working.
        run.active_step_index = 3;
        run.active_provider_name = "Operator".into();
        run.steps[3].status = RunStepStatus::NeedsApproval;
        assert_eq!(
            run.footer_summary(),
            "Codex running in worktree run-42 on release/2.8"
        );

        // No single provider or loop counter describes both workers.
        run.steps[1].status = RunStepStatus::Running;
        assert_eq!(
            run.footer_summary(),
            "Run #42 running in worktree run-42 on release/2.8"
        );

        // Do not carry the previous job's attempt forward.
        run.steps[2].status = RunStepStatus::Done;
        run.active_step_index = 1;
        run.steps[1].agent.provider = "Shell".into();
        assert_eq!(
            run.footer_summary(),
            "Shell running in worktree run-42 on release/2.8"
        );
    }

    #[test]
    fn footer_leaves_missing_provider_checkout_and_branch_out() {
        let mut run = WorkflowRunViewData::starting("Books", "Review", 7);
        assert_eq!(run.footer_summary(), "Run #7 running");
        run.active_provider_name = "—".into();
        run.branch_name = "main".into();
        assert_eq!(run.footer_summary(), "Run #7 running on main");
        run.branch_name.clear();
        run.worktree_name = "fix".into();
        run.execution_state = RunExecutionState::Succeeded;
        assert_eq!(run.footer_summary(), "Run #7 completed in worktree fix");
    }

    #[test]
    fn an_agents_estimates_are_marked_and_kept_apart_from_billed_costs() {
        let usage = RunUsage {
            spent_micros: 1_200_000,
            cost_is_estimate: true,
            estimated_micros: 700_000,
            ..RunUsage::default()
        };
        assert_eq!(usage.formatted_spent(), "~$1.20");
        assert_eq!(usage.cost_label(), "Cost ~$1.20");
        assert!(usage.estimate_note().unwrap().contains("API rates"));
        assert_eq!(usage.coverage_note(), None);

        // Runs saved before estimates were kept read as billed.
        let saved: RunUsage = serde_json::from_value(serde_json::json!({
            "spent_cents": 84, "limit_cents": 500, "pause_when_reached": true
        }))
        .unwrap();
        assert_eq!(
            (saved.estimated_micros, saved.formatted_spent()),
            (0, "$0.84".to_owned())
        );
        assert_eq!(saved.estimate_note(), None);
    }

    #[test]
    fn a_cost_that_covers_only_some_steps_says_so() {
        // A Claude step reported its cost, and a Codex step only its tokens.
        let partial = RunUsage {
            tokens: 30_000,
            spent_micros: 410_000,
            cost_unreported: true,
            ..RunUsage::default()
        };
        assert_eq!(partial.cost_label(), "Reported cost $0.41");
        assert!(
            partial
                .coverage_note()
                .unwrap()
                .contains("only the steps whose agent or service reported a cost")
        );

        // Only Codex steps: tokens, and no cost at all.
        let tokens_only = RunUsage {
            tokens: 20_000,
            cost_unreported: true,
            ..RunUsage::default()
        };
        assert!(tokens_only.cost_not_reported());
        assert_eq!(tokens_only.cost_label(), "No cost reported");
        assert!(tokens_only.coverage_note().unwrap().contains("only tokens"));

        // Nothing used yet.
        assert_eq!(RunUsage::default().cost_label(), "Cost $0.00");
        assert_eq!(RunUsage::default().coverage_note(), None);
    }

    #[test]
    fn the_run_usage_keeps_fractions_of_a_cent_and_reads_runs_saved_in_cents() {
        // A tenth of a cent: shown rounded, but kept whole so that many such steps add up.
        let usage = RunUsage {
            tokens: 1_200,
            spent_micros: 1_000,
            cost_is_estimate: true,
            estimated_micros: 1_000,
            cost_unreported: true,
        };
        assert_eq!(usage.formatted_spent(), "~$0.00");
        let saved: RunUsage =
            serde_json::from_value(serde_json::to_value(&usage).unwrap()).unwrap();
        assert_eq!(saved, usage);

        // Runs saved when costs were kept in whole cents, with the budget they had then, which
        // is ignored.
        let saved: RunUsage = serde_json::from_value(serde_json::json!({
            "spent_cents": 120, "limit_cents": 700, "pause_when_reached": false,
            "cost_is_estimate": true, "estimated_cents": 70
        }))
        .unwrap();
        assert_eq!(
            saved,
            RunUsage {
                spent_micros: 1_200_000,
                cost_is_estimate: true,
                estimated_micros: 700_000,
                ..RunUsage::default()
            }
        );
        assert!(
            !serde_json::to_string(&saved)
                .unwrap()
                .contains("limit_cents")
        );
    }

    #[test]
    fn a_saved_run_missing_fields_loads_with_defaults_for_them() {
        // A run saved without the fields added since, or with ones a later Bruk dropped.
        let saved: WorkflowRunViewData = serde_json::from_value(serde_json::json!({
            "project_name": "api",
            "workflow_name": "Fix issue",
            "run_number": 7,
            "execution_state": "succeeded",
            "steps": [{
                "number": 1,
                "title": "Fix",
                "status": "done",
                "agent": { "agent_name": "fixer" },
                "transcript": [{ "kind": "notice", "message": "Kept going" }]
            }],
            "diffs": [{ "path": "src/lib.rs", "additions": 3 }],
            "coverage": [{ "path": "src/lib.rs", "statements_tenths_pct": 942 }],
            "budget_guard": { "spent_cents": 84, "limit_cents": 500, "pause_when_reached": true }
        }))
        .unwrap();

        assert_eq!(
            (saved.project_name.as_str(), saved.workflow_name.as_str()),
            ("api", "Fix issue")
        );
        assert_eq!(saved.run_number, 7);
        assert_eq!(saved.execution_state, RunExecutionState::Succeeded);
        assert_eq!(saved.total_elapsed, "0:00");
        assert_eq!(saved.active_modules_count, 0);

        let step = &saved.steps[0];
        assert_eq!((step.number, step.status), (1, RunStepStatus::Done));
        assert_eq!(step.agent.agent_name, "fixer");
        assert_eq!(step.agent.provider, "");
        assert_eq!(step.git, StepGitInfo::default());
        assert!(step.outputs.is_empty() && step.next_callout.is_none());
        assert_eq!(step.transcript.len(), 1);

        assert_eq!(saved.diffs[0].path, "src/lib.rs");
        assert_eq!((saved.diffs[0].additions, saved.diffs[0].deletions), (3, 0));
        assert!(saved.diffs[0].lines.is_empty());
        // Saved before steps knew their id and kind, and with the Coverage table runs used to
        // keep, which is left behind.
        assert_eq!((step.step_id.as_str(), step.kind()), ("", None));
        // Saved while Bruk had spending limits: what the run spent is kept, its budget isn't.
        assert_eq!(
            saved.usage,
            RunUsage {
                spent_micros: 840_000,
                ..RunUsage::default()
            }
        );

        // A step saved without its status reads as not run.
        let step: RunStepDetail =
            serde_json::from_value(serde_json::json!({ "title": "Later" })).unwrap();
        assert_eq!(step.status, RunStepStatus::Queued);
        // A kind this Bruk doesn't know still loads, as a step of no known kind.
        let step: RunStepDetail = serde_json::from_value(
            serde_json::json!({ "title": "Later", "step_kind": "teleport" }),
        )
        .unwrap();
        assert_eq!((step.step_kind.as_str(), step.kind()), ("teleport", None));

        // An empty object is the empty view.
        let empty: WorkflowRunViewData = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, WorkflowRunViewData::empty("", ""));
    }

    #[test]
    fn pause_resume_steer_and_stop_update_run_state() {
        let mut run = WorkflowRunViewData::sample_release_prep();

        assert!(run.toggle_pause());
        assert_eq!(run.execution_state, RunExecutionState::Pausing);
        assert_eq!(run.status_text(), "Pausing");
        assert!(!run.toggle_pause());
        run.settle_status();
        assert_eq!(run.execution_state, RunExecutionState::Pausing);
        run.change_status(RunStatusEvent::Held(crate::RunHold::Operator))
            .unwrap();
        assert!(run.toggle_pause());
        assert_eq!(run.execution_state, RunExecutionState::Resuming);
        assert!(!run.toggle_pause());
        run.change_status(RunStatusEvent::Resumed).unwrap();
        assert_eq!(run.steps[2].status, RunStepStatus::Running);

        let before = run.steps[2].transcript.len();
        run.steer_step(2, "skip the e2e suite").unwrap();
        assert_eq!(run.steps[2].transcript.len(), before + 2);

        assert!(run.stop());
        assert_eq!(run.execution_state, RunExecutionState::Stopped);
        assert_eq!(run.status_text(), "Stopped");
        assert_eq!(
            run.steer_step(2, "more work"),
            Err(WorkflowRunError::RunAlreadyTerminal)
        );
    }

    /// The run view's own controls change the run's status only as the one function for it
    /// allows (BRUK-166): Pause only a run that is running, Stop only one that hasn't ended, and
    /// once, and Approve only one still going. What they refuse leaves the run and its steps as
    /// they were.
    #[test]
    fn the_run_views_controls_refuse_what_makes_no_sense() {
        let mut run = WorkflowRunViewData::sample_release_prep();
        run.steps[2].status = RunStepStatus::Done;
        run.steps[3].status = RunStepStatus::NeedsApproval;
        run.active_step_index = 3;
        run.settle_status();
        assert_eq!(run.execution_state, RunExecutionState::NeedsApproval);
        assert!(run.toggle_pause());
        assert_eq!(run.execution_state, RunExecutionState::Pausing);
        assert!(run.stop());
        assert_eq!(run.execution_state, RunExecutionState::Stopped);
        assert_eq!(run.steps[3].status, RunStepStatus::Stopped);
        run.steps[3].status = RunStepStatus::Done;
        assert!(!run.stop(), "it was stopped already");
        assert!(!run.toggle_pause());
        assert!(!run.approve_review_gate());
        assert_eq!(run.execution_state, RunExecutionState::Stopped);
        assert_eq!(run.steps[3].status, RunStepStatus::Done);

        let mut failed = WorkflowRunViewData::sample_release_prep();
        failed.steps[2].status = RunStepStatus::Failed;
        failed.change_status(RunStatusEvent::Failed).unwrap();
        assert_eq!(failed.execution_state, RunExecutionState::Failed);
        assert!(!failed.stop());
        assert!(!failed.toggle_pause());
        assert!(!failed.approve_review_gate());
        assert_eq!(failed.execution_state, RunExecutionState::Failed);
        assert_eq!(failed.steps[2].status, RunStepStatus::Failed);
        assert_eq!(
            failed.change_status(RunStatusEvent::StepStarted),
            Err(RunStatusRefused {
                from: RunExecutionState::Failed,
                event: RunStatusEvent::StepStarted,
            })
        );
    }

    #[test]
    fn approve_review_gate_completes_all_steps() {
        let mut run = WorkflowRunViewData::sample_release_prep();
        assert!(run.approve_review_gate());
        assert_eq!(run.execution_state, RunExecutionState::Succeeded);
        assert_eq!(run.status_text(), "Succeeded");
        assert!(
            run.steps
                .iter()
                .all(|step| step.status == RunStepStatus::Done)
        );
    }
}

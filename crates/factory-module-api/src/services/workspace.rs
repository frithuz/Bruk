//! Reading what Bruk's window shows: the selected project, the run open in the run view, its
//! selected step, a step's output and the run's changes. Since API 0.3.
//!
//! Everything here is a snapshot: a copy of what Bruk showed when the module asked, which doesn't
//! change afterwards. A module that draws views from it asks again each time it draws one; Bruk
//! draws its views again when people select another project, run or step.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{ModuleError, commands::RunState, steps::StepKind};

/// The most bytes of a run's changes [`WorkspaceReadService::run_diff`] gives, counting every
/// file's patch; [`DiffSnapshot::truncated`] says when it left some out.
pub const MAX_DIFF_BYTES: usize = 1024 * 1024;

/// The most bytes of a step's output [`WorkspaceReadService::step_output`] gives;
/// [`StepOutput::truncated`] says when it left some out.
pub const MAX_STEP_OUTPUT_BYTES: usize = 512 * 1024;

/// The project selected in Bruk's sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProjectSnapshot {
    /// Bruk's id for the project, as
    /// [`SettingsScope::Project`](crate::services::SettingsScope::Project) takes it.
    pub id: u64,
    pub name: String,
    /// The project's checkout on this Mac.
    pub root: PathBuf,
    /// The branch work starts from (`"main"`).
    #[serde(default)]
    pub default_branch: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl ProjectSnapshot {
    pub fn new(id: u64, name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            id,
            name: name.into(),
            root: root.into(),
            default_branch: String::new(),
            description: String::new(),
        }
    }
}

setters!(ProjectSnapshot {
    with_default_branch(default_branch): into String;
    with_description(description): into String;
});

/// Where a step of a run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepState {
    /// Hasn't started.
    Queued,
    Running,
    Paused,
    /// Waiting for someone to approve it.
    NeedsApproval,
    Done,
    Failed,
    Stopped,
    /// Bruk stopped it because its agent sent nothing for the project's step timeout. Since API
    /// 0.3.
    TimedOut,
    /// Its agent turned out to be signed out, so its run waits for a sign-in to run it again.
    /// Since API 0.3.
    NeedsSignIn,
    /// It never runs: it is in a case of a branch that its run didn't take. Since API 0.3.
    Skipped,
}

/// One of a step's inputs, and where its value comes from (`"issue.body"`,
/// `"steps.plan.outputs.summary"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepBinding {
    pub name: String,
    pub source: String,
}

impl StepBinding {
    pub fn new(name: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
        }
    }
}

/// One of a step's outputs, by name, and whether the step has produced it yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepOutputName {
    pub name: String,
    #[serde(default)]
    pub pending: bool,
}

impl StepOutputName {
    pub fn new(name: impl Into<String>, pending: bool) -> Self {
        Self {
            name: name.into(),
            pending,
        }
    }
}

/// A step of a run, as the run view lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepSnapshot {
    /// Its place in the run, from 1, as the run view numbers it.
    pub number: usize,
    pub title: String,
    pub state: StepState,
    /// Its id in its workflow (`"plan"`), as `{{ steps.<id>.output }}` names it, when Bruk knows
    /// it (a run an older Bruk saved doesn't say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// What kind of step it is, when Bruk knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<StepKind>,
    /// The agent that runs it (`"security-reviewer"`), when an agent does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent's provider (`"Claude"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How long it took, or has taken so far (`"1:24"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<StepBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<StepOutputName>,
    /// The lane of a parallel block it runs in, when it runs in one: its steps run at once with
    /// the other lanes'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<StepLane>,
}

/// The lane of a parallel block a step runs in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepLane {
    /// The block's place in its workflow (`"checks"`, `"fix_loop/checks"`).
    pub block: String,
    /// The lane's id in its block (`"lint"`).
    pub lane: String,
}

impl StepLane {
    pub fn new(block: impl Into<String>, lane: impl Into<String>) -> Self {
        Self {
            block: block.into(),
            lane: lane.into(),
        }
    }
}

impl StepSnapshot {
    pub fn new(number: usize, title: impl Into<String>, state: StepState) -> Self {
        Self {
            number,
            title: title.into(),
            state,
            id: None,
            kind: None,
            agent: None,
            provider: None,
            model: None,
            duration: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
            lane: None,
        }
    }
}

setters!(StepSnapshot {
    with_id(id): some String;
    with_kind(kind): some_exact StepKind;
    with_agent(agent): some String;
    with_provider(provider): some String;
    with_model(model): some String;
    with_duration(duration): some String;
    with_input(inputs): push StepBinding;
    with_output(outputs): push StepOutputName;
    with_lane(lane): some_exact StepLane;
});

/// The run open in Bruk's run view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunSnapshot {
    pub project_name: String,
    pub workflow_name: String,
    /// The run's number in its workflow (`42` in "Run #42").
    pub run_number: u32,
    pub state: RunState,
    /// The branch it works on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The worktree it works in, when it has one of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// How long it has run (`"4:02"`).
    #[serde(default)]
    pub elapsed: String,
    /// What its steps' agents and services reported spending, in millionths of a dollar. Steps
    /// whose agent reports only tokens (Codex, Antigravity) add nothing: Bruk keeps no prices.
    #[serde(default)]
    pub cost_micros: u64,
    /// Some of `cost_micros` is an agent's own figure at list prices rather than billed, such as
    /// Claude's on a subscription.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cost_is_estimate: bool,
    /// Some of its steps used tokens without reporting what they cost, so `cost_micros` covers
    /// only the others.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cost_unreported: bool,
    /// The number of the step it is on, or stopped at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_step: Option<usize>,
    /// The numbers of the steps that run now: in parallel blocks' lanes, several at once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_steps: Vec<usize>,
    #[serde(default)]
    pub steps: Vec<StepSnapshot>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl RunSnapshot {
    pub fn new(
        project_name: impl Into<String>,
        workflow_name: impl Into<String>,
        run_number: u32,
        state: RunState,
    ) -> Self {
        Self {
            project_name: project_name.into(),
            workflow_name: workflow_name.into(),
            run_number,
            state,
            branch: None,
            worktree: None,
            elapsed: String::new(),
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
            current_step: None,
            running_steps: Vec::new(),
            steps: Vec::new(),
        }
    }

    /// Its step `number`, counting from 1.
    pub fn step(&self, number: usize) -> Option<&StepSnapshot> {
        self.steps.iter().find(|step| step.number == number)
    }
}

setters!(RunSnapshot {
    with_branch(branch): some String;
    with_worktree(worktree): some String;
    with_elapsed(elapsed): into String;
    with_cost_micros(cost_micros): exact u64;
    with_cost_is_estimate(cost_is_estimate): exact bool;
    with_cost_unreported(cost_unreported): exact bool;
    with_current_step(current_step): some_exact usize;
    with_running_step(running_steps): push usize;
    with_step(steps): push StepSnapshot;
});

/// One entry of a step's transcript, in recorded order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StepOutputEntry {
    /// What the agent said in a turn, in Markdown.
    AgentMessage { text: String },
    /// A tool the agent used (`verb` `"Ran"`, `target` `"cargo test"`), what Bruk said about
    /// it (`"Passed"`), and its output preview, line by line.
    ToolCall {
        verb: String,
        target: String,
        #[serde(default)]
        status: String,
        #[serde(default)]
        output: Vec<String>,
    },
    /// What someone told the agent while the step ran.
    Steering { message: String },
    /// Something Bruk said about the step: a request it refused, a server that didn't start.
    Notice { message: String },
}

/// The most recent transcript entries that fit the module's byte budget.
/// Activity reads retained results separately when the operator opens a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepOutput {
    /// The step's number, from 1.
    pub step: usize,
    #[serde(default)]
    pub entries: Vec<StepOutputEntry>,
    /// The oldest entries fell outside [`MAX_STEP_OUTPUT_BYTES`]. An
    /// individual tool's preview may be shortened even when this is false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

impl StepOutput {
    pub fn new(step: usize) -> Self {
        Self {
            step,
            entries: Vec::new(),
            truncated: false,
        }
    }
}

setters!(StepOutput {
    with_entry(entries): push StepOutputEntry;
    with_truncated(truncated): exact bool;
});

/// A file the run changed, with its patch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DiffFile {
    /// Its path in the repository, after the change.
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    /// Its hunks, as `git diff` writes them (`@@ -1,4 +1,6 @@` and lines starting with `+`,
    /// `-` or a space).
    #[serde(default)]
    pub patch: String,
}

impl DiffFile {
    pub fn new(path: impl Into<String>, additions: usize, deletions: usize) -> Self {
        Self {
            path: path.into(),
            additions,
            deletions,
            patch: String::new(),
        }
    }
}

setters!(DiffFile {
    with_patch(patch): into String;
});

/// The open run's file counts and available patch previews. A module reads
/// this snapshot independently of the operator's selected review in Changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DiffSnapshot {
    #[serde(default)]
    pub files: Vec<DiffFile>,
    /// Bruk left files, or the end of a patch, out, past [`MAX_DIFF_BYTES`]. The paths and counts
    /// of every file are there regardless.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
}

impl DiffSnapshot {
    pub fn new() -> Self {
        Self::default()
    }
}

setters!(DiffSnapshot {
    with_file(files): push DiffFile;
    with_truncated(truncated): exact bool;
});

/// Reads what Bruk's window shows, as snapshots. Requires
/// [`Capability::WorkspaceRead`](crate::Capability::WorkspaceRead). Since API 0.3.
///
/// Every method answers from what Bruk shows at the moment it is called, from any thread. A
/// module that draws [views](crate::views) from it reads it in
/// [`ViewProvider::render_view`](crate::views::ViewProvider::render_view), which Bruk calls again
/// when the selection changes.
pub trait WorkspaceReadService: Send + Sync {
    /// The project selected in the sidebar, if one is.
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError>;

    /// The run open in the run view (Workflow Run), whatever page the window shows now, if it has
    /// one: its steps, where it is, what it spent.
    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError>;

    /// The step selected in the run view, if it has a run.
    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError>;

    /// The open run's transcript preview for step `step` (from 1).
    /// Returns `None` if there is no open run or no such step.
    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError>;

    /// The open run's change summary. Returns `None` if there is no open run.
    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError>;
}

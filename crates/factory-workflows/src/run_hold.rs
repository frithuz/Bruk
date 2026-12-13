//! What a workflow run needs from its agents to go on, and where it stopped when one of them can't
//! be reached (BRUK-105).
//!
//! A run stops before its next step, rather than failing at the step, as soon as a step it will
//! definitely reach uses an agent or model that can't be reached (BRUK-169): every step on its
//! way from where it is, taking each step to succeed, each gate to be approved and each loop to
//! pass at once. A loop's steps count once the run reaches the loop, as its first attempt always
//! runs, a branch's case's steps once the run takes the case (BRUK-173), and an `on_failure:`
//! handler's steps only once it starts. [`definite_agent_steps`] lists them, with the agent and
//! model each runs with, [`agent_steps`] every agent step a run could reach, and
//! [`case_agent_steps`] those only a branch's case runs, which a run is held at only once it takes
//! the case. A run held that way keeps a [`HeldRunRecord`]: the workflow it ran, the steps still
//! ahead, and, once it had started, the [`RunResume`] it goes on from, with its positions in its
//! workflow's graph ([`RunPosition`]).
//!
//! A run whose agent step went quiet for the project's step timeout (BRUK-116) is held the same
//! way, at that step rather than before it: its record says how long the step was quiet, and
//! going on runs the step again (Retry Step). So is one whose agent step found its agent signed
//! out (BRUK-117), which its record says, and which goes on once the agent is signed in again.
//!
//! An agent step that can write and changes the agents' settings, hooks or rules (BRUK-154) leaves
//! the run a [`StepSettingsChange`] to settle: the run holds before its next agent step until
//! someone keeps the change or puts those files back. It's carried in [`RunResume`] while
//! nobody has, so a run held for another reason meanwhile holds for it too once it goes on.

use std::collections::BTreeMap;
use std::path::PathBuf;

use factory_types::{AgentProviderId, AgentSettingsChange, WorkKey};
use serde::{Deserialize, Serialize};

use crate::definitions::{AgentTaskStepDef, BrukCatalog, WorkflowDef, WorkflowNodeDef};
use crate::graph::{NodeId, RegionKind, WorkflowGraph};
use crate::node_path::NodePath;
use crate::step_context::{TemplateContext, step_provider_and_model};
use crate::workflow_run::RunStepStatus;

/// The agent and model an agent step runs with, as the step, its agent definition and the
/// project's settings resolve them. `None` for the model leaves it to the agent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct StepAgent {
    pub provider: AgentProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// An agent step a run may reach, with the agent and model it runs with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStepRef {
    pub step_id: String,
    pub title: String,
    pub agent: StepAgent,
}

/// What resolves an agent step's agent and model besides the step: the catalog its agent
/// definition comes from, and the project's default agent and model override.
#[derive(Debug, Clone, Copy)]
pub struct StepAgentDefaults<'a> {
    pub catalog: &'a BrukCatalog,
    pub default_provider: &'a AgentProviderId,
    pub model_override: Option<&'a str>,
}

impl StepAgentDefaults<'_> {
    /// The agent and model `step` runs with. `None` when its agent definition isn't in the
    /// catalog: the step fails saying so, whatever its agent.
    pub fn agent_of(&self, step: &AgentTaskStepDef) -> Option<StepAgent> {
        let agent = match step
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(reference) => Some(self.catalog.resolve_agent(reference).ok()?),
            None => None,
        };
        let (provider, model) = step_provider_and_model(
            step,
            agent.as_ref(),
            self.default_provider.clone(),
            self.model_override,
        );
        Some(StepAgent { provider, model })
    }

    /// The agent step `step` is, when it is one.
    pub fn agent_step(&self, step: &AgentTaskStepDef) -> Option<AgentStepRef> {
        Some(AgentStepRef {
            step_id: step.id.clone(),
            title: step.name.clone(),
            agent: self.agent_of(step)?,
        })
    }
}

/// The agent steps a run of `graph`'s workflow at `from` will definitely reach, `from` itself
/// included, in the order the workflow lists them: those on its straight-through walk from there
/// ([`WorkflowGraph::walk_from`]). An `on_failure:` handler's steps aren't among them until the
/// run is in it. A run is held before its next step when one of them can't run.
pub fn definite_agent_steps(
    graph: &WorkflowGraph,
    from: NodeId,
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    graph
        .walk_from(from)
        .into_iter()
        .filter_map(|node| match graph.node(node).step()? {
            WorkflowNodeDef::AgentTask(step) => defaults.agent_step(step),
            _ => None,
        })
        .collect()
}

/// The agent steps a run of `graph`'s workflow will definitely reach from its start
/// ([`definite_agent_steps`]): none for a workflow with no steps.
pub fn definite_agent_steps_from_start(
    graph: &WorkflowGraph,
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    graph
        .entry()
        .map(|entry| definite_agent_steps(graph, entry, defaults))
        .unwrap_or_default()
}

/// The agent steps of `graph`'s workflow that only a branch's case runs (BRUK-173), in the order
/// the workflow lists them, but for those of `on_failure:` and `on_merge_conflict:` handlers
/// (BRUK-177), which count only once they start: a run is held for one only
/// once it takes its case, so they don't hold the workflow back, but runs that take the case are
/// held there while one can't run.
pub fn case_agent_steps(
    graph: &WorkflowGraph,
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    graph
        .nodes()
        .iter()
        .filter(|node| {
            let (mut in_case, mut at) = (false, node.region);
            while let Some(region) = at {
                match graph.region(region).kind {
                    RegionKind::Case { .. } => in_case = true,
                    RegionKind::Handler { .. } | RegionKind::ConflictHandler => return false,
                    _ => {}
                }
                at = graph.region(region).parent;
            }
            in_case
        })
        .filter_map(|node| match node.step()? {
            WorkflowNodeDef::AgentTask(step) => defaults.agent_step(step),
            _ => None,
        })
        .collect()
}

/// The agent steps `nodes` could run, in the order they come ([`visit_agent_steps`]).
pub fn agent_steps(
    nodes: &[WorkflowNodeDef],
    defaults: StepAgentDefaults<'_>,
) -> Vec<AgentStepRef> {
    let mut out = Vec::new();
    visit_agent_steps(nodes, defaults.catalog, &mut |step| {
        out.extend(defaults.agent_step(step));
    });
    out
}

/// Calls `visit` with each agent step `nodes` could run, in the order they come: the steps of the
/// composites they use, as `catalog` has them, of their loops, of each case of their branches,
/// of each lane of their parallel blocks, their `pick:` steps (BRUK-178) and their
/// `on_merge_conflict:` handlers (BRUK-177), and
/// of each `on_failure:` handler, after what it handles. A composite that uses itself isn't looked into again.
pub fn visit_agent_steps(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    visit: &mut dyn FnMut(&AgentTaskStepDef),
) {
    visit_nodes(nodes, catalog, &mut Vec::new(), visit);
}

fn visit_nodes(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
    visit: &mut dyn FnMut(&AgentTaskStepDef),
) {
    for node in nodes {
        visit_node(node, catalog, composite_stack, visit);
    }
}

fn visit_node(
    node: &WorkflowNodeDef,
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
    visit: &mut dyn FnMut(&AgentTaskStepDef),
) {
    match node {
        WorkflowNodeDef::AgentTask(step) => visit(step),
        WorkflowNodeDef::Loop(_) | WorkflowNodeDef::Branch(_) | WorkflowNodeDef::Parallel(_) => {
            for list in node.inner_step_lists() {
                visit_nodes(list, catalog, composite_stack, visit);
            }
        }
        WorkflowNodeDef::Composite(step) => {
            if let Some(comp) = catalog.resolve_composite(&step.uses) {
                let id = comp.canonical_id();
                if !composite_stack.contains(&id) {
                    composite_stack.push(id);
                    visit_nodes(&comp.nodes, catalog, composite_stack, visit);
                    composite_stack.pop();
                }
            }
        }
        WorkflowNodeDef::ShellCommand(_)
        | WorkflowNodeDef::ApprovalGate(_)
        | WorkflowNodeDef::CommentOnIssue(_)
        | WorkflowNodeDef::SetIssueStatus(_)
        | WorkflowNodeDef::OpenPullRequest(_)
        | WorkflowNodeDef::Fail(_)
        | WorkflowNodeDef::ModuleStep(_) => {}
    }
    for list in node.handler_step_lists() {
        visit_nodes(list, catalog, composite_stack, visit);
    }
}

/// The step a held run stopped before, as its run view numbers it from 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldStep {
    pub index: usize,
    pub title: String,
    /// Where it is in the workflow (BRUK-164); empty in a record an older Bruk saved.
    #[serde(default, skip_serializing_if = "NodePath::is_empty")]
    pub path: NodePath,
}

/// What a run held before a step keeps, to go on from there or start again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRunRecord {
    /// The run's title: its issue's title, or else its workflow's name.
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_key: Option<WorkKey>,
    /// Every work input, so Restart Fresh can check authors beyond the primary work item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_keys: Vec<WorkKey>,
    /// Private checkout metadata retained for a fresh start, even after the queue changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<factory_module_api::issues::PullRequest>,
    #[serde(default)]
    pub checkout_retry: factory_types::CheckoutRetrySettings,
    /// A pull request checkout exhausted its attempts. Retry starts before step one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_attempts: Option<u16>,
    /// The inputs the run was started with, as its steps read them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// The workflow as the run started it, which it goes on with.
    pub workflow: WorkflowDef,
    /// The step the run stopped before.
    pub before_step: HeldStep,
    /// The agent steps the run would definitely reach when it stopped (BRUK-169), which have to be
    /// reachable for it to go on.
    pub ahead: Vec<AgentStepRef>,
    /// Where the run goes on from; `None` for a run held before it started, which Resume starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<RunResume>,
    /// For a run that timed out at `before_step` (BRUK-116): how long, in seconds, the step's
    /// agent had sent nothing when Bruk stopped it. Going on runs that step again (Retry Step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_secs: Option<u64>,
    /// For a run that timed out at `before_step` while its agent waited for subagents: the ones
    /// still running, which had gone quiet too (BRUK-123), as people read them (`Reviewer
    /// (reviewer-1)`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quiet_subagents: Vec<String>,
    /// For a run whose step `before_step` found its agent signed out (BRUK-117): going on runs
    /// that step again (Retry Step), once the agent is signed in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_out: bool,
    /// For a run whose read-only step `before_step` moved its checkout in a way Bruk doesn't undo
    /// (BRUK-131): what its agent did, for people to read after its name ("checked out `fix` in
    /// place of `main`"). Going on runs that step again (Retry Step).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved: Option<String>,
    /// For a run held before the agent step `before_step` because an earlier step changed the
    /// agents' settings, hooks or rules (BRUK-154): the change is its resume's
    /// [`RunResume::pending_settings`], and going on keeps it or puts those files back first (Keep
    /// or Undo).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settings_changed: bool,
    /// For a run held at a parallel block's join because its lanes' changes conflict (BRUK-176):
    /// the files and the lanes. Going on (Resume) checks the files again; Keep <lane>'s version
    /// puts that lane's version of each file it changed in place first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_conflict: Option<MergeConflict>,
}

impl HeldRunRecord {
    /// The change to the agents' settings nobody has kept or put back yet, when there is one.
    pub fn pending_settings(&self) -> Option<&StepSettingsChange> {
        self.resume.as_ref()?.pending_settings.as_ref()
    }
}

/// What an agent step changed in the agents' settings, hooks or rules (BRUK-154), which no later
/// agent step of its run loads before someone keeps it or puts those files back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSettingsChange {
    /// The step that changed them, as its run view titles it.
    pub step: String,
    /// Its agent, as people read it (`Claude`).
    pub agent: String,
    pub change: AgentSettingsChange,
    /// The lane of a parallel block the step ran in, when it ran in a writing lane's copy of the
    /// run's files (BRUK-176), by its id: the change holds that lane before its own next agent step,
    /// and once the block's join brings the lane's changes in, the run before its next one after
    /// the block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// Where the changed files are, when that isn't the run's working directory: the copy of the
    /// writing lane the step ran in (BRUK-176), which Keep and Undo act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
}

impl StepSettingsChange {
    /// What holds the run for it: `"Claude changed the agents' settings in step 'Implement'"`,
    /// or in a lane, `"… in step 'Implement' of lane 'claude'"`.
    pub fn cause(&self) -> String {
        let mut cause = if self.change.files.is_empty() && !self.change.truncated.is_empty() {
            format!(
                "Bruk couldn't check all the agents' settings in step '{}'",
                self.step
            )
        } else {
            format!(
                "{} changed the agents' settings in step '{}'",
                self.agent, self.step
            )
        };
        if let Some(lane) = &self.lane {
            cause.push_str(&format!(" of lane '{lane}'"));
        }
        cause
    }

    /// Where the changed files are: [`Self::dir`], or else `working_dir`, the run's.
    pub fn dir_or<'p>(&'p self, working_dir: &'p std::path::Path) -> &'p std::path::Path {
        self.dir.as_deref().unwrap_or(working_dir)
    }
}

/// Where a run that stopped before a step goes on from: its checkout, its place in its workflow,
/// what its steps gave, and what it has used so far.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResume {
    /// The run's working directory: its worktree, or the project's checkout.
    pub working_dir: PathBuf,
    pub branch_name: String,
    pub is_isolated_worktree: bool,
    /// The PR merge base or the checkout's initial commit and working tree snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_base_snapshot: Option<String>,
    /// Where it is in its workflow's graph (BRUK-169): at the step it goes on with, with what that
    /// step renders with and the attempts of the loops it is in. One position for now. Empty in a
    /// record saved by a Bruk that walked a workflow's steps rather than running its graph, which
    /// can't go on.
    #[serde(default)]
    pub positions: Vec<RunPosition>,
    /// The number, from 0, its run view gives the next step that runs.
    pub next_step_index: usize,
    pub total_tokens: u64,
    /// What the run has cost, in millionths of a dollar.
    pub total_cost_micros: u64,
    pub cost_is_estimate: bool,
    pub estimated_cost_micros: u64,
    /// Some of the run's steps used tokens without reporting a cost, so `total_cost_micros`
    /// covers only the others. Records saved while Bruk had spending limits can also hold
    /// `went_past_budget`, which is ignored.
    #[serde(default)]
    pub cost_unreported: bool,
    /// How long the run had run, in milliseconds.
    pub elapsed_ms: u64,
    /// For a run held at its step rather than before it (timed out, found signed out, or with its
    /// checkout moved): how that step ended, so going on runs the step again (Retry Step). What
    /// it used already counts toward the run's tokens and cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_at_step: Option<RunStepStatus>,
    /// What an agent step changed in the agents' settings that nobody has kept or put back yet
    /// (BRUK-154): the run holds before its next agent step until someone does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_settings: Option<StepSettingsChange>,
    /// The answers given, while the run was held, at the approval gates it was held waiting at
    /// (BRUK-175), by gate id: each gate takes its own as it opens again once the run goes on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gate_answers: BTreeMap<String, GateAnswer>,
    /// The changes to the agents' settings that writing lanes' steps made in their copies of the
    /// run's files (BRUK-176) besides [`Self::pending_settings`], each with its lane and copy:
    /// each holds its lane before the lane's own next agent step once the run goes on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_settings: Vec<StepSettingsChange>,
    /// The copies of the run's files its writing lanes worked in that are still there (BRUK-176):
    /// those of lanes whose changes weren't kept (failed, stopped, or in a block that failed), and
    /// those of the lanes it goes on in. They stay until the run ends, and then go as the run's
    /// worktree would.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_copies: Vec<PathBuf>,
    /// For a run that failed at a step that can run again (BRUK-250): what that step is. Its one
    /// position is where the run was as the step started, and going on runs the step again
    /// (Retry Step); [`Self::held_at_step`] is `Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<RetryableStep>,
}

impl RunResume {
    /// Whether going on runs again the step the run failed at (Retry Step, BRUK-250), rather than
    /// going on from where it was held.
    pub fn retries_failed_step(&self) -> bool {
        self.failed_step.is_some()
    }
}

/// An answer given at an approval gate while its run was held there (BRUK-175), kept for the
/// gate to take as it opens again once the run goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum GateAnswer {
    Approve {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    RequestChanges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// One of the gate's own choices (BRUK-171), by its id.
    Choice {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

/// Where a run is in its workflow's graph (BRUK-169): the step it runs next, what that step
/// renders with, the attempts of the loops it is in, and the failures the `on_failure:` handlers
/// it is in are handling. The scheduler that runs the graph moves a run's positions from step to
/// step, and a held run saves them to go on from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunPosition {
    /// The step it runs next, by its place in the workflow.
    pub node: NodePath,
    /// The template scopes it renders in, outermost first: the workflow's own (its inputs and its
    /// steps' outputs), then that of each composite step it is in. The last is the step's own.
    pub scopes: Vec<TemplateContext>,
    /// The loops it is in, outermost first, each at its attempt.
    pub loops: Vec<LoopAttempt>,
    /// The `on_failure:` handlers it is in, outermost first, each with the failure it handles
    /// (BRUK-170): the run's error once a handler that goes on with `then: fail` is done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<HandledFailure>,
    /// The run-view row reserved for a held step, including a gate waiting for a person or a
    /// parallel lane held before its step started. Resuming or stopping it updates the same row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    /// What the last step to end on the way to it gave as its output, for its lane's line in its
    /// parallel block's `lanes` (BRUK-175).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_output: String,
    /// For a lane of a parallel block that has ended, at the block's path: how it ended (BRUK-175).
    /// It waits there for the block's join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_end: Option<LaneEnd>,
    /// The copies of the run's files of the writing lanes it is in (BRUK-176), outermost first: its
    /// steps work in the last, or in the run's working directory when there's none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<LaneCopy>,
    /// At a parallel block's join (the block's path), once its lanes' changes conflicted
    /// (BRUK-176): the run is held there, and goes on after the block once no conflict is left.
    /// Once the block's `on_merge_conflict:` steps are done (BRUK-177), the conflict they
    /// resolved, for the run to check whether any is left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<MergeConflict>,
    /// The conflicts the `on_merge_conflict:` handlers it is in are resolving (BRUK-177),
    /// outermost first: once a handler's steps are done, the run checks the files of its conflict
    /// again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolving: Vec<MergeConflict>,
    /// The `join: pick` parallel blocks whose `pick:` steps it is in (BRUK-178), outermost first,
    /// each with the lanes they may name: once its steps are done, the run keeps the lane they
    /// named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picking: Vec<LanePick>,
}

/// What a `join: pick` parallel block's `pick:` steps choose between (BRUK-178), once its lanes
/// are done: the lanes that succeeded, each with the copy of the run's files it worked in, if it
/// changed them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanePick {
    /// The parallel block's path.
    pub block: NodePath,
    /// The lanes that succeeded, by id, in lane order: those the pick may name.
    pub lanes: Vec<String>,
    /// The copies of those of them that changed the run's files (BRUK-176), in lane order: the
    /// changes of the lane the pick names are merged into the directory the block works in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<LaneCopy>,
}

/// The copy of the run's files a writing lane of a parallel block works in (BRUK-176): a worktree
/// of the run's repository of its own, detached at the run's `HEAD` with an index of its own, in
/// the run's folder, holding what the directory the block works in held when the block started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCopy {
    /// The parallel block's path.
    pub block: NodePath,
    /// The lane's id.
    pub lane: String,
    /// Where the copy is.
    pub dir: PathBuf,
    /// A git tree of the directory the block works in, as it was when the block started: what the
    /// lane's changes are taken against, and merged onto.
    pub start: String,
    /// Checked out rather than cloned, on a disk that can't clone: it has the block's files and the
    /// ignored files, but not the ignored folders (build caches).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked_out: bool,
    /// The symbolic links pointed again in the copy, for a run in the project's checkout: relative
    /// links that leave the checkout, each with its path in the copy and the target it had, which
    /// the lane's changes keep.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<(String, String)>,
}

/// What a parallel block's join left to resolve (BRUK-176): its kept lanes' changes conflict in
/// some files, which hold conflict markers naming the lanes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeConflict {
    /// The block's name, as the workflow has it.
    pub block: String,
    /// The directory the lanes' changes went into: the run's working directory, or the copy of
    /// the lane the block is in.
    pub dir: PathBuf,
    /// The files that conflict, in the order git listed them, each with the lanes that changed it.
    pub files: Vec<ConflictFile>,
    /// The kept lanes, in lane order, each with a git tree of its files as it ended.
    pub lanes: Vec<ConflictLane>,
}

/// A file a parallel block's lanes changed in ways that conflict (BRUK-176).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictFile {
    /// From the top of the directory the block works in.
    pub path: String,
    /// The lanes that changed it, by id, in lane order.
    pub lanes: Vec<String>,
}

/// A kept lane of a block whose join conflicted (BRUK-176).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictLane {
    /// Its id.
    pub lane: String,
    /// A git tree of its files as it ended.
    pub tree: String,
}

impl MergeConflict {
    /// A line for each file, naming the lanes that changed it, as `src/app.ts (lint-lane,
    /// tests-lane)`.
    pub fn lines(&self) -> String {
        self.files
            .iter()
            .map(|file| format!("{} ({})", file.path, file.lanes.join(", ")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What `steps.<block>.conflicts.files` gives: the files' paths, one to a line.
    pub fn paths(&self) -> String {
        self.files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The lanes that changed a file that conflicts, in lane order: those Keep <lane>'s version
    /// is offered for.
    pub fn lanes_in_conflict(&self) -> Vec<&str> {
        self.lanes
            .iter()
            .map(|lane| lane.lane.as_str())
            .filter(|lane| {
                self.files
                    .iter()
                    .any(|file| file.lanes.iter().any(|of| of == lane))
            })
            .collect()
    }

    /// What holds the run for it: `"the lanes of parallel block 'Checks' changed src/app.ts (lint,
    /// test) in ways that conflict"`.
    pub fn cause(&self) -> String {
        let files: Vec<String> = self
            .files
            .iter()
            .map(|file| format!("{} ({})", file.path, file.lanes.join(", ")))
            .collect();
        let files = match files.as_slice() {
            [] => "files".to_owned(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        };
        format!(
            "the lanes of parallel block '{}' changed {files} in ways that conflict",
            self.block
        )
    }
}

/// How a lane of a parallel block ended (BRUK-175), as it waits at its block's join.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneEnd {
    /// The lane's id.
    pub lane: String,
    pub status: LaneStatus,
    /// Why it failed, for a lane that failed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// How a lane of a parallel block ended (BRUK-175), as `steps.<block>.lanes.<lane>.status` gives
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneStatus {
    /// Its steps are done.
    Ok,
    /// One of its steps failed, and no `on_failure:` in the lane took it.
    Failed,
    /// Bruk stopped it: another lane failed under `on_lane_failure: cancel`, or another lane
    /// succeeded under `join: first`.
    Stopped,
}

impl LaneStatus {
    /// How `steps.<block>.lanes.<lane>.status` gives it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// The failure an `on_failure:` handler a run is in handles (BRUK-170).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandledFailure {
    /// The name of the step or block that failed, whose handler it is.
    pub step: String,
    /// What went wrong, as the run's error says it.
    pub error: String,
    /// For the failure of a step that can run again ([`RetryableStep`], BRUK-250): where the run
    /// was as that step started, with its run-view row. Should the run fail with this failure once
    /// the handler is done, Retry Step runs the step again from there, and the handler's steps run
    /// again only if it fails again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<Box<RunPosition>>,
}

/// A step that Retry Step can run again once its run failed at it (BRUK-250): a shell command, an
/// Open pull request or a Comment on issue step. It runs again in the run's checkout, as the same
/// step of the run view and with what the steps before it gave, and the run goes on from there.
/// Agent steps, gates, `fail` steps, module steps and the steps that change an issue's labels or
/// status aren't.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryableStep {
    ShellCommand,
    OpenPullRequest,
    /// Running it again posts its comment again, if the issue source took it before the step
    /// failed.
    CommentOnIssue,
}

impl RetryableStep {
    /// What `step` is as a step Retry Step can run again, or `None` for one it can't.
    pub fn of(step: &WorkflowNodeDef) -> Option<Self> {
        match step {
            WorkflowNodeDef::ShellCommand(_) => Some(Self::ShellCommand),
            WorkflowNodeDef::OpenPullRequest(_) => Some(Self::OpenPullRequest),
            WorkflowNodeDef::CommentOnIssue(_) => Some(Self::CommentOnIssue),
            WorkflowNodeDef::AgentTask(_)
            | WorkflowNodeDef::ApprovalGate(_)
            | WorkflowNodeDef::Composite(_)
            | WorkflowNodeDef::Loop(_)
            | WorkflowNodeDef::SetIssueStatus(_)
            | WorkflowNodeDef::Fail(_)
            | WorkflowNodeDef::ModuleStep(_)
            | WorkflowNodeDef::Branch(_)
            | WorkflowNodeDef::Parallel(_) => None,
        }
    }
}

impl RunPosition {
    /// The template scope the step at it renders in: the innermost of [`Self::scopes`].
    pub fn scope(&self) -> &TemplateContext {
        self.scopes
            .last()
            .expect("a position always has the workflow's own scope")
    }

    /// The template scope the step at it renders in, to change.
    pub fn scope_mut(&mut self) -> &mut TemplateContext {
        self.scopes
            .last_mut()
            .expect("a position always has the workflow's own scope")
    }
}

/// A loop's attempt, as a run inside the loop is at it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopAttempt {
    /// From 1.
    pub attempt: u32,
    /// What the attempt's steps gave so far, as `<step>.<field>`, which the loop's exit
    /// conditions read.
    pub outputs: BTreeMap<String, String>,
    /// What the last of its steps that ran gave, which passes an attempt when the loop has no exit
    /// conditions.
    pub last: LoopStepCapture,
}

/// What the last step a loop ran gave, which decides whether the loop is done.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopStepCapture {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub output: String,
    /// What a person picked, when the step was an approval gate (BRUK-171).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_with(
        yaml_workflow: &str,
        composites: &[(&str, &str)],
    ) -> (BrukCatalog, WorkflowDef) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        let bruk = root.join(crate::definitions::BRUK_CONFIG_DIR);
        let wf_dir = bruk.join(crate::definitions::BRUK_WORKFLOWS_SUBDIR);
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::write(wf_dir.join("wf.yaml"), yaml_workflow).unwrap();
        let comp_dir = bruk.join(crate::definitions::BRUK_COMPOSITES_SUBDIR);
        std::fs::create_dir_all(&comp_dir).unwrap();
        for (name, yaml) in composites {
            std::fs::write(comp_dir.join(format!("{name}.yaml")), yaml).unwrap();
        }
        let catalog = BrukCatalog::load_for_project(root);
        let workflow = catalog
            .resolve_workflow("wf")
            .cloned()
            .unwrap_or_else(|| panic!("workflow loads: {:?}", catalog.load_diagnostics));
        (catalog, workflow)
    }

    #[test]
    fn every_agent_step_a_run_could_reach_counts_loops_handlers_and_composites_included() {
        let (catalog, workflow) = catalog_with(
            "id: wf
name: Wf
steps:
  - kind: shell_command
    id: build
    name: Build
    command: make
  - kind: agent_task
    id: plan
    name: Plan
    provider: codex
    model: gpt-5
  - kind: loop
    id: fix
    name: Fix
    steps:
      - kind: agent_task
        id: patch
        name: Patch
    on_failure:
      steps:
        - kind: agent_task
          id: rescue
          name: Rescue
      then: fail
  - kind: composite
    id: review
    name: Review
    uses: review-pair
",
            &[(
                "review-pair",
                "id: review-pair
name: Review pair
steps:
  - kind: agent_task
    id: look
    name: Look
    model: claude-opus
  - kind: composite
    id: again
    name: Again
    uses: review-pair
",
            )],
        );
        let claude = AgentProviderId::from_static("claude");
        let defaults = StepAgentDefaults {
            catalog: &catalog,
            default_provider: &claude,
            model_override: Some("claude-default"),
        };
        let steps = agent_steps(&workflow.nodes, defaults);
        let seen: Vec<(&str, &str, Option<&str>)> = steps
            .iter()
            .map(|step| {
                (
                    step.step_id.as_str(),
                    step.agent.provider.as_str(),
                    step.agent.model.as_deref(),
                )
            })
            .collect();
        // The composite that uses itself is looked into once.
        assert_eq!(
            seen,
            [
                ("plan", "codex", Some("gpt-5")),
                ("patch", "claude", Some("claude-default")),
                ("rescue", "claude", Some("claude-default")),
                ("look", "claude", Some("claude-opus")),
            ]
        );
    }

    /// A run will definitely reach the agent steps on its way from where it is, a loop's included
    /// once it reaches the loop, but not an `on_failure:` handler's until it's in it, nor the
    /// steps it has passed.
    #[test]
    fn the_agent_steps_a_run_will_definitely_reach_leave_out_a_handler_until_it_starts() {
        let (catalog, workflow) = catalog_with(
            "id: wf
name: Wf
steps:
  - { kind: agent_task, id: plan, name: Plan, provider: codex }
  - kind: loop
    id: fix
    name: Fix
    steps:
      - { kind: agent_task, id: patch, name: Patch }
      - { kind: shell_command, id: test, name: Test, command: make test }
    on_failure:
      steps:
        - { kind: agent_task, id: rescue, name: Rescue, model: claude-rescue }
      then: continue
  - { kind: composite, id: review, name: Review, uses: look-once }
",
            &[(
                "look-once",
                "id: look-once\nname: Look once\nsteps:\n  - { kind: agent_task, id: look, name: Look }\n",
            )],
        );
        let claude = AgentProviderId::from_static("claude");
        let defaults = StepAgentDefaults {
            catalog: &catalog,
            default_provider: &claude,
            model_override: None,
        };
        let graph = WorkflowGraph::compile(&workflow, &catalog);
        let ids = |steps: Vec<AgentStepRef>| -> Vec<String> {
            steps.into_iter().map(|step| step.step_id).collect()
        };
        let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();

        // From the start: every agent step but the handler's, which a run could still reach.
        assert_eq!(
            ids(definite_agent_steps_from_start(&graph, defaults)),
            ["plan", "patch", "look"]
        );
        assert_eq!(
            ids(agent_steps(&workflow.nodes, defaults)),
            ["plan", "patch", "rescue", "look"]
        );
        // Inside the loop, the rest of the attempt and what comes after it.
        assert_eq!(
            ids(definite_agent_steps(&graph, at("fix/test"), defaults)),
            ["look"]
        );
        // In the handler, it and what comes after the loop: it goes on with `then: continue`.
        let rescue = definite_agent_steps(&graph, at("rescue"), defaults);
        assert_eq!(ids(rescue.clone()), ["rescue", "look"]);
        assert_eq!(rescue[0].agent.model.as_deref(), Some("claude-rescue"));
        assert_eq!(
            ids(definite_agent_steps(&graph, at("review/look"), defaults)),
            ["look"]
        );
    }

    /// A case's agent steps hold a run only once it takes the case (BRUK-173): from the start
    /// they aren't steps it will definitely reach, but the steps after the branch are, and inside
    /// the case its own are. They are the steps runs that take a case may be held at.
    #[test]
    fn a_cases_agent_steps_count_only_once_a_run_takes_it() {
        let (catalog, workflow) = catalog_with(
            "id: wf
name: Wf
steps:
  - { kind: shell_command, id: size, name: Size, command: wc }
  - kind: branch
    id: route
    name: Route
    cases:
      - id: big
        when:
          - { step: size, field: stdout, operator: contains, expected: big }
        steps:
          - kind: agent_task
            id: docs
            name: Write docs
            provider: antigravity
            on_failure:
              steps:
                - { kind: agent_task, id: rescue, name: Rescue }
              then: continue
          - { kind: shell_command, id: merge, name: Merge, command: merge }
    else:
      - { kind: agent_task, id: note, name: Note }
  - { kind: agent_task, id: review, name: Review }
",
            &[],
        );
        let claude = AgentProviderId::from_static("claude");
        let defaults = StepAgentDefaults {
            catalog: &catalog,
            default_provider: &claude,
            model_override: None,
        };
        let graph = WorkflowGraph::compile(&workflow, &catalog);
        assert_eq!(graph.problems(), []);
        let ids = |steps: Vec<AgentStepRef>| -> Vec<String> {
            steps.into_iter().map(|step| step.step_id).collect()
        };
        let at = |path: &str| graph.node_at(&path.parse().unwrap()).unwrap();

        assert_eq!(
            ids(definite_agent_steps_from_start(&graph, defaults)),
            ["review"]
        );
        let cases = case_agent_steps(&graph, defaults);
        assert_eq!(ids(cases.clone()), ["docs", "note"]);
        assert_eq!(cases[0].title, "Write docs");
        assert_eq!(cases[0].agent.provider.as_str(), "antigravity");
        // Once a run is in the case, its steps are ahead of it.
        assert_eq!(
            ids(definite_agent_steps(&graph, at("route/docs"), defaults)),
            ["docs", "review"]
        );
        assert_eq!(
            ids(definite_agent_steps(&graph, at("route/note"), defaults)),
            ["note", "review"]
        );
    }

    #[test]
    fn a_held_run_record_reads_back_as_it_was_saved() {
        let (_, workflow) = catalog_with(
            "id: wf\nname: Wf\nsteps:\n  - kind: agent_task\n    id: plan\n    name: Plan\n",
            &[],
        );
        let mut template = TemplateContext::default();
        template
            .inputs
            .insert("prompt".to_owned(), "Fix it".to_owned());
        template
            .step_outputs
            .insert("build.output".to_owned(), "ok".to_owned());
        template.loop_attempt = Some(2);
        let record = HeldRunRecord {
            task: "Fix it".to_owned(),
            input_keys: Vec::new(),
            pull_request: None,
            checkout_retry: Default::default(),
            checkout_attempts: None,
            work_key: Some(WorkKey::new(
                factory_types::ProjectSourceId::new("plan"),
                factory_types::WorkKind::Issue,
                7,
            )),
            inputs: BTreeMap::from([("issue.number".to_owned(), "7".to_owned())]),
            workflow,
            before_step: HeldStep {
                index: 1,
                title: "Plan".to_owned(),
                path: "fix/plan".parse().unwrap(),
            },
            ahead: vec![AgentStepRef {
                step_id: "plan".to_owned(),
                title: "Plan".to_owned(),
                agent: StepAgent {
                    provider: AgentProviderId::from_static("claude"),
                    model: None,
                },
            }],
            resume: Some(RunResume {
                working_dir: PathBuf::from("/tmp/run/worktree"),
                branch_name: "bruk/run-1".to_owned(),
                is_isolated_worktree: true,
                diff_base_commit: Some("abc".to_owned()),
                diff_base_snapshot: None,
                positions: vec![RunPosition {
                    node: "fix/plan".parse().unwrap(),
                    scopes: vec![template],
                    loops: vec![LoopAttempt {
                        attempt: 2,
                        outputs: BTreeMap::from([("patch.status".to_owned(), "ok".to_owned())]),
                        last: LoopStepCapture {
                            exit_code: 1,
                            output: "not yet".to_owned(),
                            ..LoopStepCapture::default()
                        },
                    }],
                    failures: vec![HandledFailure {
                        step: "Run tests".to_owned(),
                        error: "exit code 1".to_owned(),
                        retry: Some(Box::new(RunPosition {
                            node: "fix/test".parse().unwrap(),
                            scopes: vec![TemplateContext::default()],
                            loops: Vec::new(),
                            failures: Vec::new(),
                            step_index: Some(2),
                            last_output: String::new(),
                            lane_end: None,
                            copies: Vec::new(),
                            conflict: None,
                            resolving: Vec::new(),
                            picking: Vec::new(),
                        })),
                    }],
                    step_index: None,
                    last_output: String::new(),
                    lane_end: None,
                    copies: vec![LaneCopy {
                        block: "fix/checks".parse().unwrap(),
                        lane: "claude".to_owned(),
                        dir: PathBuf::from("/tmp/run/lane-checks-claude"),
                        start: "4b825dc".to_owned(),
                        checked_out: false,
                        links: Vec::new(),
                    }],
                    conflict: None,
                    resolving: Vec::new(),
                    picking: Vec::new(),
                }],
                next_step_index: 3,
                total_tokens: 120,
                total_cost_micros: 5_000,
                cost_is_estimate: true,
                estimated_cost_micros: 5_000,
                cost_unreported: true,
                elapsed_ms: 900,
                held_at_step: Some(RunStepStatus::TimedOut),
                pending_settings: Some(StepSettingsChange {
                    step: "Implement".to_owned(),
                    agent: "Claude".to_owned(),
                    change: AgentSettingsChange {
                        truncated: BTreeMap::new(),
                        files: vec![factory_types::ChangedSettingsFile {
                            path: ".claude/settings.json".to_owned(),
                            before: Some(factory_types::SettingsFileContent::Text {
                                text: "{}\n".to_owned(),
                                executable: false,
                                mode: None,
                            }),
                            diff: factory_types::DiffFileChange::default(),
                        }],
                    },
                    lane: None,
                    dir: None,
                }),
                gate_answers: BTreeMap::new(),
                other_settings: Vec::new(),
                lane_copies: vec![PathBuf::from("/tmp/run/lane-checks-codex")],
                failed_step: Some(RetryableStep::OpenPullRequest),
            }),
            quiet_secs: Some(1_800),
            quiet_subagents: vec!["Reviewer (reviewer-1)".to_owned()],
            signed_out: true,
            moved: Some("checked out `fix` in place of `main`".to_owned()),
            settings_changed: true,
            merge_conflict: Some(MergeConflict {
                block: "Checks".to_owned(),
                dir: PathBuf::from("/tmp/run/worktree"),
                files: vec![ConflictFile {
                    path: "src/app.ts".to_owned(),
                    lanes: vec!["claude".to_owned(), "codex".to_owned()],
                }],
                lanes: vec![
                    ConflictLane {
                        lane: "claude".to_owned(),
                        tree: "aaa".to_owned(),
                    },
                    ConflictLane {
                        lane: "codex".to_owned(),
                        tree: "bbb".to_owned(),
                    },
                ],
            }),
        };
        let saved = serde_json::to_string(&record).unwrap();
        let read: HeldRunRecord = serde_json::from_str(&saved).unwrap();
        // A record saved before BRUK-117 reads as one whose agent wasn't found signed out.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("signed_out");
        assert!(
            !serde_json::from_value::<HeldRunRecord>(older)
                .unwrap()
                .signed_out
        );
        // And one saved before BRUK-131 as one whose step didn't move its checkout.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("moved");
        assert_eq!(
            serde_json::from_value::<HeldRunRecord>(older)
                .unwrap()
                .moved,
            None
        );
        // And one saved before BRUK-154 as one held for something else, with no change pending.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("settings_changed");
        older["resume"]
            .as_object_mut()
            .unwrap()
            .remove("pending_settings");
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        assert!(!older.settings_changed);
        assert_eq!(older.pending_settings(), None);
        // And one saved before BRUK-164 as one whose held step's place in the workflow isn't
        // known.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(older["before_step"]["path"], "fix/plan");
        older["before_step"].as_object_mut().unwrap().remove("path");
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        assert!(older.before_step.path.is_empty());
        // And one saved before BRUK-169, by a Bruk that walked the workflow's steps, as one with
        // no positions, whatever it kept of where it stopped then.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(older["resume"]["positions"][0]["node"], "fix/plan");
        let resume = older["resume"].as_object_mut().unwrap();
        resume.remove("positions");
        resume.insert(
            "frames".to_owned(),
            serde_json::json!([{ "kind": "steps", "next": 2 }]),
        );
        resume.insert("template".to_owned(), serde_json::json!({}));
        resume.insert("next_step_path".to_owned(), serde_json::json!("fix/plan"));
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        assert_eq!(older.resume.unwrap().positions, []);
        // And one saved before BRUK-128 reads without it, so Retry Step runs its step as it did.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older["resume"]
            .as_object_mut()
            .unwrap()
            .remove("held_at_step");
        assert_eq!(
            serde_json::from_value::<HeldRunRecord>(older)
                .unwrap()
                .resume
                .unwrap()
                .held_at_step,
            None
        );
        // And one saved while Bruk had spending limits, with whether the run went past its
        // budget, which is ignored, and from before costs that went unreported were kept.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let resume = older["resume"].as_object_mut().unwrap();
        resume.remove("cost_unreported");
        resume.insert("went_past_budget".to_owned(), serde_json::json!(true));
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        let resume = older.resume.unwrap();
        assert!(!resume.cost_unreported);
        assert_eq!(resume.total_cost_micros, 5_000);
        // And one saved before BRUK-176 as one with no merge conflict, no lanes' copies and no
        // lanes' settings changes.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        older.as_object_mut().unwrap().remove("merge_conflict");
        let resume = older["resume"].as_object_mut().unwrap();
        resume.remove("lane_copies");
        resume.remove("other_settings");
        resume["positions"][0]
            .as_object_mut()
            .unwrap()
            .remove("copies");
        let older = serde_json::from_value::<HeldRunRecord>(older).unwrap();
        assert_eq!(older.merge_conflict, None);
        let resume = older.resume.unwrap();
        assert!(resume.lane_copies.is_empty() && resume.other_settings.is_empty());
        assert!(resume.positions[0].copies.is_empty());
        // And one saved before BRUK-250 as one that didn't fail at a step Retry Step runs again,
        // whose handled failures have nowhere to run again from.
        let mut older: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(older["resume"]["failed_step"], "open_pull_request");
        let resume = older["resume"].as_object_mut().unwrap();
        resume.remove("failed_step");
        resume["positions"][0]["failures"][0]
            .as_object_mut()
            .unwrap()
            .remove("retry");
        let resume = serde_json::from_value::<HeldRunRecord>(older)
            .unwrap()
            .resume
            .unwrap();
        assert!(!resume.retries_failed_step());
        assert_eq!(resume.positions[0].failures[0].retry, None);
        // Where the workflow's file is isn't saved with it.
        let mut expected = record;
        expected.workflow.origin = read.workflow.origin.clone();
        assert_eq!(read, expected);
    }

    /// Retry Step runs again a shell command, Open pull request or Comment on issue step a run
    /// failed at, and no other step (BRUK-250).
    #[test]
    fn only_shell_pull_request_and_comment_steps_can_run_again() {
        let step = |value: serde_json::Value| {
            RetryableStep::of(&serde_json::from_value::<WorkflowNodeDef>(value).unwrap())
        };
        assert_eq!(
            step(
                serde_json::json!({ "kind": "shell_command", "id": "t", "name": "T", "command": "make" })
            ),
            Some(RetryableStep::ShellCommand)
        );
        assert_eq!(
            step(
                serde_json::json!({ "kind": "open_pull_request", "id": "pr", "name": "PR", "title": "Fix" })
            ),
            Some(RetryableStep::OpenPullRequest)
        );
        assert_eq!(
            step(
                serde_json::json!({ "kind": "comment_on_issue", "id": "c", "name": "C", "body": "Hi" })
            ),
            Some(RetryableStep::CommentOnIssue)
        );
        for other in [
            serde_json::json!({ "kind": "agent_task", "id": "a", "name": "A" }),
            serde_json::json!({ "kind": "fail", "id": "f", "name": "F", "message": "No" }),
            serde_json::json!({ "kind": "approval_gate", "id": "g", "name": "G" }),
            serde_json::json!({ "kind": "set_issue_status", "id": "s", "name": "S" }),
            serde_json::json!({ "kind": "module_step", "id": "m", "name": "M", "uses": "acme.chat/post" }),
        ] {
            assert_eq!(step(other.clone()), None, "{other}");
        }
    }

    /// A merge conflict says each file with the lanes that changed it, the files alone, and which
    /// lanes Keep <lane>'s version is offered for (BRUK-176).
    #[test]
    fn a_merge_conflict_names_its_files_and_lanes() {
        let conflict = MergeConflict {
            block: "Checks".to_owned(),
            dir: PathBuf::from("/tmp/run/worktree"),
            files: vec![
                ConflictFile {
                    path: "src/app.ts".to_owned(),
                    lanes: vec!["lint".to_owned(), "test".to_owned()],
                },
                ConflictFile {
                    path: "logo.png".to_owned(),
                    lanes: vec!["lint".to_owned(), "test".to_owned()],
                },
            ],
            lanes: ["docs", "lint", "test"]
                .map(|lane| ConflictLane {
                    lane: lane.to_owned(),
                    tree: format!("tree-of-{lane}"),
                })
                .to_vec(),
        };
        assert_eq!(
            conflict.lines(),
            "src/app.ts (lint, test)\nlogo.png (lint, test)"
        );
        assert_eq!(conflict.paths(), "src/app.ts\nlogo.png");
        assert_eq!(conflict.lanes_in_conflict(), ["lint", "test"]);
        assert_eq!(
            conflict.cause(),
            "the lanes of parallel block 'Checks' changed src/app.ts (lint, test) and logo.png (lint, test) in ways that conflict"
        );
    }
}

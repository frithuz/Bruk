//! What's wrong with a workflow's shape, as its graph finds it.

use std::collections::{BTreeMap, BTreeSet};

use factory_types::ProjectSandboxMode;
use thiserror::Error;

use super::outputs::StepOutputProblem;
use super::{EdgeKind, EdgeTarget, GraphEdge, NodeId, NodeKind, RegionKind, RunEnd, WorkflowGraph};
use crate::definitions::{
    BrukCatalog, CatalogError, DiagnosticSeverity, JoinMode, ModuleStepDef, WorkflowNodeDef,
};

/// Something wrong with a workflow's (or a composite's) shape. Those of
/// [`DiagnosticSeverity::Error`] keep a run of it from starting ([`WorkflowGraph::refusal`]); the
/// rest are Validate's warnings.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GraphProblem {
    /// A composite step whose composite uses itself, through the composites `chain` names
    /// (`project/a → project/b → project/a`), so opening it would never end.
    #[error("its composites use themselves ({chain})")]
    CompositeCycle {
        /// The step of the workflow's own that leads to it.
        step: String,
        chain: String,
    },
    /// A step or block whose id isn't an identifier, which can't be trusted in what's named after
    /// it: its outputs, its place in the workflow, and the files a run keeps for it.
    #[error("{}", CatalogError::InvalidStepId(.id.clone()))]
    InvalidStepId {
        /// The step of the workflow's own it is, or is in.
        step: String,
        id: String,
    },
    /// A step or block with the id of another of its template scope's (the workflow's own steps,
    /// those inside its loops included, or a composite's), so its place in the workflow and its
    /// outputs would be the other's too.
    #[error("more than one step has the id '{id}': each step needs one of its own")]
    DuplicateStepId {
        /// The step of the workflow's own it is, or is in.
        step: String,
        id: String,
    },
    /// A step nothing in the workflow leads to.
    #[error("step '{name}' never runs: {why}")]
    Unreachable {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// Its name.
        name: String,
        why: String,
    },
    /// A step or block directly in a loop whose `on_failure:` says `then:` (BRUK-170): there the
    /// handler runs and the attempt goes on whatever it says, for the loop to judge.
    #[error(
        "step '{name}': `then:` has no effect directly inside a loop; the loop judges the attempt"
    )]
    ThenInLoop {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// Its name.
        name: String,
    },
    /// A step output read where it gives nothing, or may give nothing.
    #[error(transparent)]
    Output(StepOutputProblem),
    /// An `open_pull_request` step in a parallel block's lane (BRUK-175), where the lanes' work
    /// isn't together yet.
    #[error(
        "step '{name}' opens a pull request inside parallel block '{block}': open it after the block, once its lanes are done"
    )]
    PullRequestInLane {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// Its name.
        name: String,
        /// The name of the parallel block.
        block: String,
    },
    /// A parallel block under `join: all` with more than one lane that changes the run's files
    /// (BRUK-176), whose changes can conflict as its join applies them, and nothing to resolve a
    /// conflict but a person: the run is held for them.
    #[error(
        "parallel block '{name}' has more than one lane that changes files. Conflicts here will wait for you."
    )]
    MayConflict {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// The block's name.
        name: String,
    },
    /// A parallel block with `on_merge_conflict:` steps under a `join` other than `all`
    /// (BRUK-177): only one lane's changes come in, so nothing conflicts and they never run.
    #[error(
        "parallel block '{name}' has `on_merge_conflict:` steps, which never run: with `join: {join}` only one lane's changes come in, so nothing conflicts"
    )]
    UnusedConflictHandler {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// The block's name.
        name: String,
        /// Its `join`, as the workflow writes it.
        join: String,
    },
    /// A parallel block under `join: pick` with no `pick:` steps (BRUK-178): nothing chooses the
    /// lane it keeps.
    #[error(
        "parallel block '{name}' has `join: pick` but no `pick:` steps to choose the lane it keeps"
    )]
    PickWithoutSteps {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// The block's name.
        name: String,
    },
    /// A parallel block under `join: pick` whose `pick:` steps end with one that can't name a lane
    /// (BRUK-178): only an approval gate written `choices: lanes`, or an agent or shell step whose
    /// output is a lane's id, can.
    #[error(
        "parallel block '{name}' ends its `pick:` steps with '{last}', which can't name a lane: end them with an approval gate with `choices: lanes`, or an agent or shell step whose output is a lane's id"
    )]
    PickNamesNoLane {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// The block's name.
        name: String,
        /// The name of its last `pick:` step.
        last: String,
    },
    /// An approval gate written `choices: lanes` outside a parallel block's `pick:` steps
    /// (BRUK-178), where there are no lanes to offer.
    #[error(
        "approval gate '{name}' offers `choices: lanes`, which only a parallel block's `pick:` steps have to offer: give it choices of its own"
    )]
    LaneChoicesOutsidePick {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// The gate's name.
        name: String,
    },
    /// A parallel block with `pick:` steps under a `join` other than `pick` (BRUK-178): they never
    /// run.
    #[error(
        "parallel block '{name}' has `pick:` steps, which never run: only `join: pick` runs them, not `join: {join}`"
    )]
    UnusedPick {
        /// The step of the workflow's own it is, or is in.
        step: String,
        /// The block's name.
        name: String,
        /// Its `join`, as the workflow writes it.
        join: String,
    },
}

/// How a step changes the run's files (BRUK-175), which makes the lane it is in one that works in
/// a copy of them (BRUK-176).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneWriter {
    /// A shell command that doesn't say `writes: false`.
    Command,
    /// An agent step whose agent works in this sandbox, which isn't read-only.
    Agent(ProjectSandboxMode),
    /// A module step whose step type says it writes.
    StepType,
}

/// How `step` changes the run's files, if it does (BRUK-175): a shell command unless it says
/// `writes: false`; an agent step whose agent's sandbox isn't read-only, `default_sandbox` for one
/// whose definition doesn't say (`None` when that isn't known, when such a step isn't taken to);
/// a module step whose type `module_writes` says writes, given its `uses` (`None` for a type it
/// doesn't know, which isn't taken to). Other steps don't change them.
pub fn lane_writer(
    step: &WorkflowNodeDef,
    catalog: &BrukCatalog,
    default_sandbox: Option<ProjectSandboxMode>,
    module_writes: &dyn Fn(&ModuleStepDef) -> Option<bool>,
) -> Option<LaneWriter> {
    match step {
        WorkflowNodeDef::ShellCommand(shell) => shell.writes().then_some(LaneWriter::Command),
        WorkflowNodeDef::AgentTask(agent) => {
            let own = agent
                .agent
                .as_deref()
                .and_then(|reference| catalog.resolve_agent(reference).ok())
                .and_then(|resolved| resolved.sandbox);
            let sandbox = own.or(default_sandbox)?;
            (sandbox != ProjectSandboxMode::ReadOnly).then_some(LaneWriter::Agent(sandbox))
        }
        WorkflowNodeDef::ModuleStep(module) => {
            module_writes(module)?.then_some(LaneWriter::StepType)
        }
        _ => None,
    }
}

impl GraphProblem {
    pub fn severity(&self) -> DiagnosticSeverity {
        match self {
            Self::CompositeCycle { .. }
            | Self::InvalidStepId { .. }
            | Self::DuplicateStepId { .. }
            | Self::PullRequestInLane { .. }
            | Self::PickWithoutSteps { .. }
            | Self::PickNamesNoLane { .. }
            | Self::LaneChoicesOutsidePick { .. } => DiagnosticSeverity::Error,
            Self::Output(problem) => problem.severity(),
            Self::Unreachable { .. }
            | Self::ThenInLoop { .. }
            | Self::MayConflict { .. }
            | Self::UnusedConflictHandler { .. }
            | Self::UnusedPick { .. } => DiagnosticSeverity::Warning,
        }
    }

    /// Whether it keeps a run from starting.
    pub fn refuses_run(&self) -> bool {
        self.severity() == DiagnosticSeverity::Error
    }

    /// The id of the step of the workflow's own (not a composite's) it is about: the step itself,
    /// or the composite step it's in. `None` for a step output, which names what reads it.
    pub fn step(&self) -> Option<&str> {
        match self {
            Self::CompositeCycle { step, .. }
            | Self::InvalidStepId { step, .. }
            | Self::DuplicateStepId { step, .. }
            | Self::Unreachable { step, .. }
            | Self::ThenInLoop { step, .. }
            | Self::PullRequestInLane { step, .. }
            | Self::MayConflict { step, .. }
            | Self::UnusedConflictHandler { step, .. }
            | Self::PickWithoutSteps { step, .. }
            | Self::PickNamesNoLane { step, .. }
            | Self::LaneChoicesOutsidePick { step, .. }
            | Self::UnusedPick { step, .. } => Some(step),
            Self::Output(_) => None,
        }
    }
}

impl WorkflowGraph {
    /// The steps of its own template scope nothing leads to from where a run starts, with why each
    /// never runs: what `why` says for it, or that nothing leads to it. A composite's own graph
    /// says which of its steps never run. The `on_merge_conflict:` steps of a block that can't
    /// conflict aren't among them: [`GraphProblem::UnusedConflictHandler`] says so once; nor are
    /// the `pick:` steps of a block under another `join` than `pick` ([`GraphProblem::UnusedPick`]).
    pub(super) fn never_run(&self, why: &BTreeMap<NodeId, String>) -> Vec<GraphProblem> {
        let (reached, _) = self.reach(|_, _| false);
        self.nodes
            .iter()
            .enumerate()
            .filter(|(index, node)| node.scope.is_none() && !reached.contains(&NodeId(*index)))
            .filter(|(index, _)| !self.in_unused_handler(NodeId(*index)))
            .filter_map(|(index, node)| {
                let step = node.step()?;
                Some(GraphProblem::Unreachable {
                    step: self
                        .own_step_around(node.region)
                        .unwrap_or(step.id())
                        .to_owned(),
                    name: step.name().to_owned(),
                    why: why
                        .get(&NodeId(index))
                        .cloned()
                        .unwrap_or_else(|| "nothing in the workflow leads to it".to_owned()),
                })
            })
            .collect()
    }

    /// Whether `node` is in the `on_merge_conflict:` handler of a parallel block under a `join`
    /// other than `all` (BRUK-177), whose lanes' changes never conflict, or in the `pick:` steps
    /// of one under a `join` other than `pick` (BRUK-178).
    fn in_unused_handler(&self, node: NodeId) -> bool {
        self.regions_around(node).into_iter().any(|region| {
            let used = match self.region(region).kind {
                RegionKind::ConflictHandler => JoinMode::All,
                RegionKind::PickHandler => JoinMode::Pick,
                _ => return false,
            };
            self.region(region)
                .parent
                .and_then(|block| self.parallel_def(block))
                .is_some_and(|def| def.join != used)
        })
    }

    /// The nodes a run can reach from where it starts, along every edge but those `skip` says
    /// (given the node it leaves), and whether it can succeed that way.
    pub(super) fn reach(
        &self,
        skip: impl Fn(NodeId, &GraphEdge) -> bool,
    ) -> (BTreeSet<NodeId>, bool) {
        self.reach_from(self.entry.into_iter().collect(), skip)
    }

    /// [`Self::reach`] from `starts` rather than where a run starts, `starts` included.
    ///
    /// A parallel block's join goes on once the block is done as its `join` says (BRUK-175):
    /// under `all`, once every lane can end done, and fails once one can fail; under `first` and
    /// `pick`, once one can end done, and fails once every one can fail. From inside a block's lane,
    /// without going through its fork, its other lanes are taken to end either way. A `join: pick`
    /// block's join goes on from its lanes only to its `pick:` steps (BRUK-178), and after the
    /// block only once they're done and lead back to it.
    pub(super) fn reach_from(
        &self,
        starts: Vec<NodeId>,
        skip: impl Fn(NodeId, &GraphEdge) -> bool,
    ) -> (BTreeSet<NodeId>, bool) {
        /// Which of a block's lanes can end done, and which can fail, as far as a run reaches.
        #[derive(Default)]
        struct LaneEnds {
            done: BTreeSet<usize>,
            failed: BTreeSet<usize>,
        }

        let mut reached = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut succeeds = false;
        let mut lane_ends: BTreeMap<NodeId, LaneEnds> = BTreeMap::new();
        // Each node with the ways out of it a run takes: all of them, or a join's ways on
        // (`Some(false)`) or its failure edges (`Some(true)`).
        let mut ahead: Vec<(NodeId, Option<bool>)> =
            starts.into_iter().map(|node| (node, None)).collect();
        while let Some((node, only)) = ahead.pop() {
            if !seen.insert((node, only)) {
                continue;
            }
            reached.insert(node);
            for edge in self.edges_from(node) {
                if skip(node, edge) {
                    continue;
                }
                if let Some(failing) = only
                    && (edge.kind == EdgeKind::Failure) != failing
                {
                    continue;
                }
                if only == Some(false)
                    && edge.kind == EdgeKind::Next
                    && self
                        .edges_from(node)
                        .any(|edge| edge.kind == EdgeKind::Pick)
                {
                    continue;
                }
                match edge.to {
                    EdgeTarget::Node(next) => ahead.push((next, None)),
                    EdgeTarget::End(RunEnd::Succeeded) => succeeds = true,
                    EdgeTarget::End(RunEnd::Failed) => {}
                    EdgeTarget::LaneEnd { join, failed } => {
                        let NodeKind::Join(block) = self.node(join).kind else {
                            continue;
                        };
                        let RegionKind::Parallel { def, fork, .. } = &self.region(block).kind
                        else {
                            continue;
                        };
                        let lane = match edge.kind {
                            EdgeKind::Fork(lane) => Some(lane),
                            _ => self.lane_of(node, block),
                        };
                        let ends = lane_ends.entry(join).or_default();
                        if let Some(lane) = lane {
                            if failed {
                                ends.failed.insert(lane);
                            } else {
                                ends.done.insert(lane);
                            }
                        }
                        let lanes = def.lanes.len();
                        let (goes_on, fails) = if !reached.contains(fork) {
                            (!ends.done.is_empty(), !ends.failed.is_empty())
                        } else if def.join == JoinMode::All {
                            (ends.done.len() == lanes, !ends.failed.is_empty())
                        } else {
                            (!ends.done.is_empty(), ends.failed.len() == lanes)
                        };
                        if goes_on {
                            ahead.push((join, Some(false)));
                        }
                        if fails {
                            ahead.push((join, Some(true)));
                        }
                    }
                }
            }
        }
        (reached, succeeds)
    }

    /// The lanes of parallel blocks that change the run's files (BRUK-176), each by its block and
    /// its place (from 0): those with a step that `writer` tells changes them (see
    /// [`lane_writer`]), at any depth, and so each lane around a lane that does. Each works in a
    /// copy of the files its block works in, merged back at the block's join.
    pub fn writing_lanes(
        &self,
        writer: impl Fn(&WorkflowNodeDef) -> Option<LaneWriter>,
    ) -> BTreeSet<(super::RegionId, usize)> {
        self.lane_steps()
            .filter(|(_, step)| writer(step).is_some())
            .flat_map(|(id, _)| self.lanes_around(id))
            .collect()
    }
}

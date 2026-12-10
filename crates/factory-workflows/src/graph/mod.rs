//! A workflow compiled into a graph (BRUK-167): its steps as nodes, keyed by where each is in the
//! workflow ([`NodePath`]), the ways a run goes on from each as edges, and its loops and
//! composites as regions, a composite's with a template scope of its own.
//!
//! [`WorkflowGraph::compile`] compiles a workflow with the catalog its composites come from, once,
//! and what needs the workflow's shape reads it from the graph: the steps a run plans to run
//! ([`WorkflowGraph::planned_steps`]), its diagram, which the run view and the editor draw
//! ([`WorkflowGraph::diagram`], BRUK-168), and the checks of the shape itself
//! ([`WorkflowGraph::problems`]): composites that use themselves, step ids, steps that never run,
//! and step outputs read where they may be missing. Validate reports them, and the runner refuses
//! a workflow with one that stops it from running ([`WorkflowGraph::refusal`]). A composite is
//! checked on its own the same way ([`WorkflowGraph::compile_composite`]).
//!
//! The runner runs the graph (BRUK-169): its scheduler follows the edges from step to step, and
//! holds a run for an agent only when a step on the run's straight-through walk from where it is
//! uses it ([`WorkflowGraph::walk_from`]). A step's or block's `on_failure:` handler (BRUK-170) is
//! a region of its own, beside what it handles, and a failure edge leads from each step to where
//! its failure goes: the first step of the nearest handler outwards, on in the attempt of the loop
//! it is directly in, or the run's failed end. A branch (BRUK-173) is a region with a region for
//! each of its cases: its check comes first, with a case edge to each case's first step and an else
//! edge to its `else:`, or to what comes after it. A parallel block (BRUK-175) is a region with a
//! region for each of its lanes: its fork comes first, with a fork edge to each lane's first step,
//! and its join last, which each lane leads to once it's done or has failed, and which goes on after
//! the block or along its failure edge, as its `join` says. A block's `on_merge_conflict:`
//! handler (BRUK-177) is a region in the block, after its join: a merge conflict edge leads from the
//! join to its first step, for when the lanes' changes conflict, and its last steps lead back to the
//! join, where the run checks whether any conflict is left. A `join: pick` block's `pick:` steps
//! (BRUK-178) are a region in the block too, after its join and before its `on_merge_conflict:`: a
//! pick edge leads from the join to their first step once its lanes are done, and their last steps
//! lead back to the join, which keeps the lane they named and goes on after the block.

mod checks;
mod compile;
mod diagram;
mod outputs;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::definitions::{
    BranchNodeDef, CompositeDef, CompositeStepDef, LoopNodeDef, ParallelNodeDef, WorkflowNodeDef,
};
use crate::node_path::NodePath;

pub use crate::definitions::HandlerThen;
pub use checks::{GraphProblem, LaneWriter, lane_writer};
pub use diagram::{
    BlockKind, DiagramBlock, DiagramCase, DiagramHandler, DiagramItem, DiagramLane, DiagramStep,
    WorkflowDiagram, case_when_text, step_actor_badge,
};
pub use outputs::{
    BRANCH_CASE_OUTPUT, CONFLICTS_OUTPUT, GATE_CHOICE_OUTPUT, LANE_FIELDS, LANES_OUTPUT,
    PICKED_OUTPUT, STATUS_OUTPUT, STEP_OUTPUTS, StepOutputProblem,
};

/// A node's place in its graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(usize);

impl NodeId {
    /// Its place among [`WorkflowGraph::nodes`], which are in the order the workflow lists them.
    pub fn index(self) -> usize {
        self.0
    }
}

/// A region's place in its graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegionId(usize);

impl RegionId {
    /// Its place among [`WorkflowGraph::regions`].
    pub fn index(self) -> usize {
        self.0
    }
}

/// One node of a workflow's graph: a step, the point where a loop judges an attempt, the point
/// where a branch picks its case, or where a parallel block starts its lanes or is done with them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// Where it is in the workflow. A loop's check is at the loop's own path, a branch's at the
    /// branch's, and a parallel block's fork and join at the block's (where [`WorkflowGraph::node_at`]
    /// finds its fork).
    pub path: NodePath,
    pub kind: NodeKind,
    /// The innermost loop, composite, `on_failure:` handler, branch, case, parallel block or lane
    /// it is in; `None` at the workflow's top level.
    pub region: Option<RegionId>,
    /// The composite whose template scope it renders in, what its `inputs.` and `steps.` read;
    /// `None` for the workflow's own.
    pub scope: Option<RegionId>,
}

impl GraphNode {
    /// The step it runs, when it is one.
    pub fn step(&self) -> Option<&WorkflowNodeDef> {
        match &self.kind {
            NodeKind::Step(step) => Some(step),
            NodeKind::LoopCheck(_)
            | NodeKind::BranchCheck(_)
            | NodeKind::Fork(_)
            | NodeKind::Join(_) => None,
        }
    }
}

/// What a node is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    /// A step the run runs. Never a loop, and a composite step only when its composite can't be
    /// opened: the catalog doesn't have it, or it uses itself.
    Step(Box<WorkflowNodeDef>),
    /// Where the loop of this region judges an attempt, once its last step is done: by its exit
    /// conditions, or its last step's exit code. Its edges say where the run goes from there.
    LoopCheck(RegionId),
    /// Where the branch of this region picks the case it takes (BRUK-173), before any of its
    /// steps: the first whose conditions hold, or else its `else:`. Its `Case` and `Else` edges
    /// say where each leads.
    BranchCheck(RegionId),
    /// Where the parallel block of this region starts its lanes (BRUK-175), before any of their
    /// steps: its `Fork` edges lead to each lane's first step, all of which start.
    Fork(RegionId),
    /// Where the parallel block of this region is done with its lanes (BRUK-175): each lane leads
    /// here once its steps are done, or once one of them has failed, along its failure edge. It goes
    /// on after the block, or along its own failure edge, as the block's `join` says, or along its
    /// merge conflict edge to the block's `on_merge_conflict:` handler (BRUK-177), whose last steps
    /// lead back here once they're done. Under `join: pick` (BRUK-178), its lanes done, it goes on
    /// along its pick edge to the block's `pick:` steps, whose last steps lead back here, and from
    /// here then after the block, or along its failure edge when they named no lane that succeeded.
    Join(RegionId),
}

/// A way a run goes on from a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphEdge {
    pub from: NodeId,
    pub to: EdgeTarget,
    pub kind: EdgeKind,
}

/// Where an edge leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeTarget {
    Node(NodeId),
    /// The run ends there, as it says.
    End(RunEnd),
    /// The lane it is in ends there (BRUK-175), at the join of its parallel block: it is done, or
    /// it has `failed`. The join goes on once its block's `join` says the block is done.
    LaneEnd {
        join: NodeId,
        failed: bool,
    },
}

impl EdgeTarget {
    /// The node it leads to: a lane's end leads to its block's join.
    pub fn node(self) -> Option<NodeId> {
        match self {
            Self::Node(node) | Self::LaneEnd { join: node, .. } => Some(node),
            Self::End(_) => None,
        }
    }

    /// The node a run going on along it comes to: as [`Self::node`], but not a lane's end once the
    /// lane has failed.
    pub fn way_on(self) -> Option<NodeId> {
        match self {
            Self::Node(node)
            | Self::LaneEnd {
                join: node,
                failed: false,
            } => Some(node),
            Self::End(_) | Self::LaneEnd { failed: true, .. } => None,
        }
    }
}

/// How a run ends at an edge's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    Succeeded,
    Failed,
}

/// What takes a run along an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    /// The step after, once the step is done; or the run's end, once its last step is. From the
    /// last step of an `on_failure:` handler, where the run goes once the handler is done: after
    /// what it handles (`then: continue`), or on with the failure (`then: fail`).
    Next,
    /// Where a step's failure goes, or a loop's once it runs out of attempts or stops (BRUK-170,
    /// BRUK-226): the first step of the nearest `on_failure:` handler outwards; directly in a
    /// loop, what comes after the step or block in the attempt, which goes on; with neither, the
    /// run's failed end. A `fail` step has only this way on, and a loop that never runs out
    /// (`fixed_count`) and has no `stop_conditions:` none.
    Failure,
    /// From a loop's check back to its first step, for its next attempt. A loop of one attempt
    /// has none.
    LoopBack,
    /// From a loop's check to what comes after the loop, once an attempt passes.
    LoopExit,
    /// From an approval gate to what comes after it, once someone approves it or picks one of its
    /// own choices (BRUK-171). Request Changes fails the gate, as a failure does.
    Approve,
    /// From a branch's check to the first step of its case of this place (from 0), once the
    /// branch takes it (BRUK-173); to what comes after the branch, for a case with no steps.
    Case(usize),
    /// From a branch's check to the first step of its `else:`, once none of its cases holds; to
    /// what comes after the branch, with no `else:` or none with steps.
    Else,
    /// From a parallel block's fork to the first step of its lane of this place (from 0), which
    /// starts beside the others (BRUK-175); to its join, for a lane with no steps.
    Fork(usize),
    /// From a parallel block's join to the first step of its `on_merge_conflict:` handler, once
    /// its lanes' changes conflict as the join brings them in (BRUK-177). Only a block under
    /// `join: all` with a handler has one.
    MergeConflict,
    /// From a parallel block's join to the first step of its `pick:` steps, once its lanes are
    /// done and one of them succeeded (BRUK-178). Only a block under `join: pick` with `pick:`
    /// steps has one; its join goes on after the block only once they're done.
    Pick,
}

impl EdgeKind {
    /// Whether a run that goes straight through takes it: every step succeeding, every gate
    /// approved and every loop passing at once.
    pub fn is_straight_through(self) -> bool {
        match self {
            // Every lane of a parallel block starts, and a `join: pick` block's `pick:` steps run
            // once they're done.
            Self::Next | Self::LoopExit | Self::Approve | Self::Fork(_) | Self::Pick => true,
            // Which case a branch takes isn't known before it does, and lanes' changes conflict
            // only now and then.
            Self::Failure | Self::LoopBack | Self::Case(_) | Self::Else | Self::MergeConflict => {
                false
            }
        }
    }
}

/// A block of the workflow, whose nodes are inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    /// The block's own path, which its nodes' paths are under.
    pub path: NodePath,
    /// The region it is in; `None` at the workflow's top level.
    pub parent: Option<RegionId>,
    pub kind: RegionKind,
}

/// What a region is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegionKind {
    /// A loop: how it repeats, as its step says, with its steps and its `on_failure:` taken out
    /// (they are the nodes of the region and of its handler's), and the node where it judges each
    /// attempt.
    Loop { def: LoopNodeDef, check: NodeId },
    /// A composite step's composite, as the catalog has it, with its steps taken out (they are
    /// the region's nodes). Its steps render in a template scope of their own: its inputs, from
    /// the step's `with`, and what the steps before it gave; once they are done, the step gives
    /// the composite's `outputs`.
    Composite {
        step: CompositeStepDef,
        composite: CompositeDef,
    },
    /// The `on_failure:` handler of the step or block at the region's path (BRUK-170): the steps
    /// that run once it fails. It is in the block what it handles is in, and its steps render in
    /// the same template scope. How the run goes on once they're done is `then`: directly in a
    /// loop, where `then:` has no effect, the attempt goes on (`Continue`).
    Handler { then: HandlerThen, handles: Handles },
    /// A branch (BRUK-173): its cases' conditions, as its step says, with the steps of its cases
    /// and its `else:` and its `on_failure:` taken out (they are the nodes of its case regions
    /// and of its handler's; its `else:` stays `Some` when it has one), and the node where it
    /// picks its case. Its case regions are in it; its check is directly in it.
    Branch { def: BranchNodeDef, check: NodeId },
    /// One of the cases of the branch it is in, its parent, at the branch's path: the case of this
    /// place (from 0), or its `else:` for `None`. Its steps are skipped when the branch takes
    /// another.
    Case { case: Option<usize> },
    /// A parallel block (BRUK-175): how it finishes, as its step says, with its lanes' steps and its
    /// `on_failure:` taken out (they are the nodes of its lane regions and of its handler's), and
    /// the nodes where it starts its lanes and is done with them. Its lane regions are in it, and its
    /// fork and join directly in it.
    Parallel {
        def: ParallelNodeDef,
        fork: NodeId,
        join: NodeId,
    },
    /// One of the lanes of the parallel block it is in, its parent: the lane of this place (from
    /// 0), at the path `<block>/<lane id>`, which its steps' paths are under.
    Lane { lane: usize },
    /// The `on_merge_conflict:` handler of the parallel block it is in, its parent (BRUK-177): the
    /// steps that run once the block's lanes' changes conflict, at the block's path, which their
    /// paths are under (`checks/resolve`). They render in the scope around the block, and work in
    /// the directory the lanes' changes went into. Once they're done, the run comes back to the
    /// block's join; one of them that fails fails the block.
    ConflictHandler,
    /// The `pick:` steps of the parallel block it is in, its parent (BRUK-178): the steps that run
    /// once the block's lanes are done, under `join: pick`, at the block's path, which their paths
    /// are under (`attempts/choose`). They render in the scope around the block, with what it
    /// gives, and work in the directory it works in. Once they're done, the run comes back to the
    /// block's join, which keeps the lane the last of them named; one of them that fails fails the
    /// block.
    PickHandler,
}

/// What an `on_failure:` handler is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handles {
    /// A step.
    Node(NodeId),
    /// A loop, composite, branch or parallel block.
    Region(RegionId),
}

/// A workflow, or a composite, compiled into a graph ([`WorkflowGraph::compile`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowGraph {
    /// In the order the workflow lists them, a composite's in its place: a loop's steps, then its
    /// check; a step's or block's `on_failure:` steps right after it.
    nodes: Vec<GraphNode>,
    paths: BTreeMap<NodePath, NodeId>,
    edges: Vec<GraphEdge>,
    regions: Vec<Region>,
    /// Its first node; `None` when it has none, and a run of it succeeds at once.
    entry: Option<NodeId>,
    problems: Vec<GraphProblem>,
    /// What's wrong with the steps of the composites it uses, which their own graphs report
    /// ([`Self::compile_composite`]): here it only keeps a run from starting.
    used_problems: Vec<GraphProblem>,
    /// What reads step outputs in its own template scope, for [`Self::module_step_output_problems`].
    readers: Vec<outputs::Reader>,
    /// The steps and blocks of its own template scope, by id.
    givers: BTreeMap<String, outputs::Giver>,
    /// Whether a step id its own scope doesn't have may still read something: a composite's steps
    /// can read those of the workflow that runs it.
    open: bool,
}

impl WorkflowGraph {
    /// Its nodes, in the order the workflow lists them.
    pub fn nodes(&self) -> &[GraphNode] {
        &self.nodes
    }

    pub fn node(&self, id: NodeId) -> &GraphNode {
        &self.nodes[id.0]
    }

    /// The node at `path`.
    pub fn node_at(&self, path: &NodePath) -> Option<NodeId> {
        self.paths.get(path).copied()
    }

    pub fn edges(&self) -> &[GraphEdge] {
        &self.edges
    }

    /// The ways a run goes on from `node`.
    pub fn edges_from(&self, node: NodeId) -> impl Iterator<Item = &GraphEdge> {
        self.edges.iter().filter(move |edge| edge.from == node)
    }

    pub fn regions(&self) -> &[Region] {
        &self.regions
    }

    pub fn region(&self, id: RegionId) -> &Region {
        &self.regions[id.0]
    }

    /// Where a run starts; `None` when there's nothing to run.
    pub fn entry(&self) -> Option<NodeId> {
        self.entry
    }

    /// Whether `node` is inside `region`, at any depth.
    pub fn is_in(&self, node: NodeId, region: RegionId) -> bool {
        let mut at = self.node(node).region;
        while let Some(id) = at {
            if id == region {
                return true;
            }
            at = self.region(id).parent;
        }
        false
    }

    /// The nodes a run that goes straight through visits ([`EdgeKind::is_straight_through`]),
    /// in the order the workflow lists them: each step on the way, each loop's steps once, each
    /// lane of a parallel block, and no `on_failure:` handler. A branch's check is on the way, but not its cases' steps, as which
    /// case it takes isn't known before it does: what comes after the branch is.
    pub fn walk(&self) -> Vec<NodeId> {
        self.entry
            .map(|entry| self.walk_from(entry))
            .unwrap_or_default()
    }

    /// The nodes a run at `from` visits from there on when it goes straight through, `from`
    /// included, in the order the workflow lists them: the steps it will definitely reach, taking
    /// each step to succeed, each gate to be approved and each loop to pass at once. From inside a
    /// loop, that is the rest of the attempt and what comes after the loop; from inside an
    /// `on_failure:` handler, the rest of it and where the run goes once it's done. A branch's
    /// cases' steps count only from inside the case (BRUK-173): from before the branch, what comes
    /// after it does, whichever case it takes.
    pub fn walk_from(&self, from: NodeId) -> Vec<NodeId> {
        let mut seen = BTreeSet::new();
        let mut ahead = vec![from];
        while let Some(node) = ahead.pop() {
            if !seen.insert(node) {
                continue;
            }
            if let NodeKind::BranchCheck(branch) = self.node(node).kind {
                ahead.extend(self.ways_out_of_branch(branch));
                continue;
            }
            for edge in self.edges_from(node) {
                if let (true, Some(next)) = (edge.kind.is_straight_through(), edge.to.way_on()) {
                    ahead.push(next);
                }
            }
        }
        seen.into_iter().collect()
    }

    /// The nodes after the branch of `branch` a run going straight through comes to once the
    /// branch is done, whichever case it takes, or none.
    fn ways_out_of_branch(&self, branch: RegionId) -> Vec<NodeId> {
        let RegionKind::Branch { check, .. } = self.region(branch).kind else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let mut ahead = vec![check];
        while let Some(node) = ahead.pop() {
            if !seen.insert(node) {
                continue;
            }
            for edge in self.edges_from(node) {
                let follows = edge.kind.is_straight_through()
                    || matches!(edge.kind, EdgeKind::Case(_) | EdgeKind::Else);
                if let (true, Some(next)) = (follows, edge.to.way_on()) {
                    if self.is_in(next, branch) {
                        ahead.push(next);
                    } else {
                        out.push(next);
                    }
                }
            }
        }
        out
    }

    /// The steps a run skips once the branch of `branch` takes its case of place `taken` (from
    /// 0), or its `else:` (or nothing, without one) for `None` (BRUK-173): those of its other
    /// cases, in the order the workflow lists them, but for the steps of their `on_failure:` and
    /// `on_merge_conflict:` handlers, which would run only once something failed or conflicted.
    pub fn skipped_steps(&self, branch: RegionId, taken: Option<usize>) -> Vec<NodeId> {
        (0..self.nodes.len())
            .map(NodeId)
            .filter(|&node| self.node(node).step().is_some())
            .filter(|&node| {
                let around = self.regions_around(node);
                let Some(at) = around.iter().position(|&region| region == branch) else {
                    return false;
                };
                let inside = &around[at + 1..];
                let not_taken = inside.first().is_some_and(|&case| {
                    matches!(self.region(case).kind, RegionKind::Case { case } if case != taken)
                });
                not_taken
                    && !inside.iter().any(|&region| {
                        matches!(
                            self.region(region).kind,
                            RegionKind::Handler { .. } | RegionKind::ConflictHandler
                        )
                    })
            })
            .collect()
    }

    /// The region of the case of place `case` (from 0) of the branch of `branch`, or of its
    /// `else:` for `None`; `None` when it has no such case.
    pub fn case_region(&self, branch: RegionId, case: Option<usize>) -> Option<RegionId> {
        self.regions
            .iter()
            .position(|region| {
                region.parent == Some(branch)
                    && matches!(region.kind, RegionKind::Case { case: of } if of == case)
            })
            .map(RegionId)
    }

    /// The regions `node` is in, outermost first.
    pub fn regions_around(&self, node: NodeId) -> Vec<RegionId> {
        let mut around = Vec::new();
        let mut at = self.node(node).region;
        while let Some(id) = at {
            around.push(id);
            at = self.region(id).parent;
        }
        around.reverse();
        around
    }

    /// The loop whose attempts `node` is one of the steps of, directly, or through the branches
    /// it is in (BRUK-173): `None` outside a loop, for a step of a composite, loop or
    /// `on_failure:` handler inside one, and for a loop's check, which comes once an attempt is
    /// over.
    pub fn attempt_loop(&self, node: NodeId) -> Option<RegionId> {
        let region = self.node(node).region?;
        match &self.region(region).kind {
            RegionKind::Loop { check, .. } if node == *check => None,
            _ => self.attempt_loop_around(Some(region)),
        }
    }

    /// The loop whose attempts the steps and blocks directly in `region` are steps of: `region`
    /// itself when it's a loop, or the loop the branches and cases it is are directly in
    /// (BRUK-173); `None` otherwise.
    pub fn attempt_loop_around(&self, region: Option<RegionId>) -> Option<RegionId> {
        let mut at = region;
        while let Some(id) = at {
            let region = self.region(id);
            match region.kind {
                RegionKind::Loop { .. } => return Some(id),
                RegionKind::Branch { .. } | RegionKind::Case { .. } => at = region.parent,
                // A lane's steps are the lane's: a failure among them fails the lane, and the
                // block is a step of the attempt as a whole (BRUK-175).
                RegionKind::Composite { .. }
                | RegionKind::Handler { .. }
                | RegionKind::Parallel { .. }
                | RegionKind::Lane { .. }
                | RegionKind::ConflictHandler
                | RegionKind::PickHandler => return None,
            }
        }
        None
    }

    /// The `on_failure:` handler of the step or block `handles` is, if it has one.
    pub fn handler_of(&self, handles: Handles) -> Option<RegionId> {
        self.regions.iter().position(|region| {
            matches!(region.kind, RegionKind::Handler { handles: of, .. } if of == handles)
        })
        .map(RegionId)
    }

    /// The name of the step or block `handles` is, as the workflow has it.
    pub fn handled_name(&self, handles: Handles) -> &str {
        match handles {
            Handles::Node(node) => self.node(node).step().map_or("", WorkflowNodeDef::name),
            Handles::Region(region) => match &self.region(region).kind {
                RegionKind::Loop { def, .. } => &def.name,
                RegionKind::Composite { step, .. } => &step.name,
                RegionKind::Branch { def, .. } => &def.name,
                RegionKind::Parallel { def, .. } => &def.name,
                RegionKind::Handler { .. }
                | RegionKind::Case { .. }
                | RegionKind::Lane { .. }
                | RegionKind::ConflictHandler
                | RegionKind::PickHandler => "",
            },
        }
    }

    /// The region of the `on_merge_conflict:` handler of the parallel block of `block`
    /// (BRUK-177); `None` when it has none.
    pub fn conflict_handler_of(&self, block: RegionId) -> Option<RegionId> {
        self.regions
            .iter()
            .position(|region| {
                region.parent == Some(block) && matches!(region.kind, RegionKind::ConflictHandler)
            })
            .map(RegionId)
    }

    /// The region of the `pick:` steps of the parallel block of `block` (BRUK-178); `None` when it
    /// has none.
    pub fn pick_handler_of(&self, block: RegionId) -> Option<RegionId> {
        self.regions
            .iter()
            .position(|region| {
                region.parent == Some(block) && matches!(region.kind, RegionKind::PickHandler)
            })
            .map(RegionId)
    }

    /// The region of the lane of place `lane` (from 0) of the parallel block of `block`
    /// (BRUK-175); `None` when it has no such lane.
    pub fn lane_region(&self, block: RegionId, lane: usize) -> Option<RegionId> {
        self.regions
            .iter()
            .position(|region| {
                region.parent == Some(block)
                    && matches!(region.kind, RegionKind::Lane { lane: of } if of == lane)
            })
            .map(RegionId)
    }

    /// The parallel blocks `node` is in a lane of, outermost first, each with the place (from 0)
    /// of the lane it is in (BRUK-175). A block's fork and join are in the block, not in a lane.
    pub fn lanes_around(&self, node: NodeId) -> Vec<(RegionId, usize)> {
        self.lanes_of_region(self.node(node).region)
    }

    /// The lane of the parallel block of `block` that `node` is in, if it is in one of them.
    pub fn lane_of(&self, node: NodeId, block: RegionId) -> Option<usize> {
        self.lanes_around(node)
            .into_iter()
            .find(|(of, _)| *of == block)
            .map(|(_, lane)| lane)
    }

    /// The parallel block of `region`, as its step has it, less its lanes' steps and its
    /// `on_failure:`; `None` for any other region.
    pub fn parallel_def(&self, region: RegionId) -> Option<&ParallelNodeDef> {
        match &self.region(region).kind {
            RegionKind::Parallel { def, .. } => Some(def),
            _ => None,
        }
    }

    /// The fork and the join of the parallel block of `region`; `None` for any other region.
    pub fn fork_and_join(&self, region: RegionId) -> Option<(NodeId, NodeId)> {
        match self.region(region).kind {
            RegionKind::Parallel { fork, join, .. } => Some((fork, join)),
            _ => None,
        }
    }

    /// The parallel blocks the region `region` is in a lane of, outermost first, each with the
    /// place (from 0) of the lane it is in, `region` itself included when it is a lane.
    pub fn lanes_of_region(&self, region: Option<RegionId>) -> Vec<(RegionId, usize)> {
        let mut lanes = Vec::new();
        let mut at = region;
        while let Some(id) = at {
            let region = self.region(id);
            if let (RegionKind::Lane { lane }, Some(block)) = (&region.kind, region.parent) {
                lanes.push((block, *lane));
            }
            at = region.parent;
        }
        lanes.reverse();
        lanes
    }

    /// The steps in parallel blocks' lanes (at any depth), in the order the workflow lists them.
    pub fn lane_steps(&self) -> impl Iterator<Item = (NodeId, &WorkflowNodeDef)> {
        self.nodes.iter().enumerate().filter_map(|(index, node)| {
            let step = node.step()?;
            (!self.lanes_of_region(node.region).is_empty()).then_some((NodeId(index), step))
        })
    }

    /// The steps a run plans to run, as its run view lists them before it starts: those of
    /// [`Self::walk`].
    pub fn planned_steps(&self) -> Vec<&GraphNode> {
        self.walk()
            .into_iter()
            .map(|id| self.node(id))
            .filter(|node| node.step().is_some())
            .collect()
    }

    /// What's wrong with its shape, in the order found: composites that use themselves, step ids,
    /// steps that never run, and step outputs read where they may be missing. Those of the
    /// composites it uses are about its own steps only when they keep it from running: the
    /// composites' own graphs say the rest.
    pub fn problems(&self) -> &[GraphProblem] {
        &self.problems
    }

    /// The first problem that keeps a run of it from starting, if any: one of [`Self::problems`],
    /// or a step id of a composite it uses that isn't an identifier or is another's.
    pub fn refusal(&self) -> Option<&GraphProblem> {
        self.problems
            .iter()
            .chain(&self.used_problems)
            .find(|problem| problem.refuses_run())
    }

    /// The id of the step of its own (not a composite's) that `region`'s nodes are under: the
    /// outermost composite step on the way, if they're in one.
    fn own_step_around(&self, region: Option<RegionId>) -> Option<&str> {
        let mut own = None;
        let mut at = region;
        while let Some(id) = at {
            let region = self.region(id);
            if let RegionKind::Composite { step, .. } = &region.kind {
                own = Some(step.id.as_str());
            }
            at = region.parent;
        }
        own
    }
}

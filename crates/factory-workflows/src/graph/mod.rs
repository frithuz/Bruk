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
//! uses it ([`WorkflowGraph::walk_from`]). Branches, parallel lanes and `on_failure:` handlers
//! bring the edges and regions they need (case, else, fork, join, merge conflict and choice edges,
//! branch and parallel regions).

mod checks;
mod compile;
mod diagram;
mod outputs;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use factory_types::LoopExhaustedAction;

use crate::definitions::{
    ApprovalGateStepDef, CompositeDef, CompositeStepDef, LoopNodeDef, WorkflowNodeDef,
};
use crate::node_path::NodePath;

pub use checks::GraphProblem;
pub use diagram::{
    BlockKind, DiagramBlock, DiagramHandler, DiagramItem, DiagramStep, HandlerThen,
    WorkflowDiagram, step_actor_badge,
};
pub use outputs::{STEP_OUTPUTS, StepOutputProblem};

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

/// One node of a workflow's graph: a step, or the point where a loop judges an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// Where it is in the workflow. A loop's check is at the loop's own path.
    pub path: NodePath,
    pub kind: NodeKind,
    /// The innermost loop or composite it is in; `None` at the workflow's top level.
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
            NodeKind::LoopCheck(_) => None,
        }
    }
}

/// What a node is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    /// A step the run runs. Never a loop, and a composite step only when its composite can't be
    /// opened: the catalog doesn't have it, or it uses itself. A loop's gate for when it runs out
    /// of attempts (`ask_approval`) is one too, under the loop's path
    /// ([`loop_exhausted_gate`]).
    Step(Box<WorkflowNodeDef>),
    /// Where the loop of this region judges an attempt, once its last step is done: by its exit
    /// conditions, or its last step's exit code. Its edges say where the run goes from there.
    LoopCheck(RegionId),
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
}

/// How a run ends at an edge's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    Succeeded,
    Failed,
}

/// What takes a run along an edge.
///
/// A step's own failure has no edge yet: it fails the run, but for an agent, shell or module step
/// directly in a loop, whose attempt goes on to its next step as if it had succeeded, for the
/// loop's check to judge. `on_failure:` handlers (BRUK-170) bring failure edges of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    /// The step after, once the step is done; or the run's end, once its last step is.
    Next,
    /// Where a loop goes when it runs out of attempts: its fallback step, its gate asking whether
    /// the run goes on, or (`continue_next`) what comes after the loop. A loop that fails the
    /// run when it runs out, or never runs out (`fixed_count`), has none.
    Failure,
    /// From a loop's check back to its first step, for its next attempt. A loop of one attempt
    /// has none.
    LoopBack,
    /// From a loop's check to what comes after the loop, once an attempt passes.
    LoopExit,
    /// From an approval gate to what comes after it, once someone approves it. Request Changes
    /// fails the run.
    Approve,
}

impl EdgeKind {
    /// Whether a run that goes straight through takes it: every step succeeding, every gate
    /// approved and every loop passing at once.
    pub fn is_straight_through(self) -> bool {
        match self {
            Self::Next | Self::LoopExit | Self::Approve => true,
            Self::Failure | Self::LoopBack => false,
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
    /// A loop: how it repeats, as its step says, with its steps and its fallback step taken out
    /// (they are the region's nodes), and the node where it judges each attempt.
    Loop { def: LoopNodeDef, check: NodeId },
    /// A composite step's composite, as the catalog has it, with its steps taken out (they are
    /// the region's nodes). Its steps render in a template scope of their own: its inputs, from
    /// the step's `with`, and what the steps before it gave; once they are done, the step gives
    /// the composite's `outputs`.
    Composite {
        step: CompositeStepDef,
        composite: CompositeDef,
    },
}

/// A workflow, or a composite, compiled into a graph ([`WorkflowGraph::compile`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowGraph {
    /// In the order the workflow lists them, a composite's in its place: a loop's steps, then its
    /// check, then its fallback step or its gate.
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
    /// in the order the workflow lists them: each step on the way, each loop's steps once, and no
    /// failure handler.
    pub fn walk(&self) -> Vec<NodeId> {
        self.entry
            .map(|entry| self.walk_from(entry))
            .unwrap_or_default()
    }

    /// The nodes a run at `from` visits from there on when it goes straight through, `from`
    /// included, in the order the workflow lists them: the steps it will definitely reach, taking
    /// each step to succeed, each gate to be approved and each loop to pass at once. From inside a
    /// loop, that is the rest of the attempt and what comes after the loop; from inside a loop's
    /// fallback step, the rest of it.
    pub fn walk_from(&self, from: NodeId) -> Vec<NodeId> {
        let mut seen = BTreeSet::new();
        let mut ahead = vec![from];
        while let Some(node) = ahead.pop() {
            if !seen.insert(node) {
                continue;
            }
            for edge in self.edges_from(node) {
                if let (true, EdgeTarget::Node(next)) = (edge.kind.is_straight_through(), edge.to) {
                    ahead.push(next);
                }
            }
        }
        seen.into_iter().collect()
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

    /// The loop whose attempts `node` is one of the steps of, directly: `None` outside a loop,
    /// for a step of a composite or loop inside one, and for a loop's check, its fallback step and
    /// its gate, which come once an attempt is over.
    pub fn attempt_loop(&self, node: NodeId) -> Option<RegionId> {
        let region = self.node(node).region?;
        match &self.region(region).kind {
            // A loop's steps come before its check, and what it does once out of attempts after.
            RegionKind::Loop { check, .. } if node < *check => Some(region),
            RegionKind::Loop { .. } | RegionKind::Composite { .. } => None,
        }
    }

    /// The loops whose fallback step `node` is, or is in, innermost first: a run that fails there
    /// fails with what each of them says once its fallback step has run. A loop's gate for when it
    /// runs out of attempts isn't a fallback step.
    pub fn fallback_loops(&self, node: NodeId) -> Vec<RegionId> {
        let mut loops = self.regions_around(node);
        loops.retain(|&region| match &self.region(region).kind {
            RegionKind::Loop { def, check } => {
                node > *check && def.on_exhausted == LoopExhaustedAction::GoToFallbackStep
            }
            RegionKind::Composite { .. } => false,
        });
        loops.reverse();
        loops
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

/// The gate a loop asks once it runs out of attempts, when it's set to (`ask_approval`): approving
/// it goes on after the loop. It is the loop's own, so it is in the loop, as a fallback step is.
pub fn loop_exhausted_gate(lp: &LoopNodeDef) -> ApprovalGateStepDef {
    ApprovalGateStepDef {
        id: format!("{}_exhausted", lp.id),
        name: format!("{} exhausted", lp.name),
        prompt: format!(
            "Loop '{}' reached {} attempts without passing. Approve to continue anyway or stop.",
            lp.name,
            lp.max_attempts.max(1)
        ),
    }
}

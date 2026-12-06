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
//! it is directly in, or the run's failed end. Branches and parallel lanes bring the edges and
//! regions they need (case, else, fork, join, merge conflict and choice edges, branch and parallel
//! regions).

mod checks;
mod compile;
mod diagram;
mod outputs;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::definitions::{CompositeDef, CompositeStepDef, LoopNodeDef, WorkflowNodeDef};
use crate::node_path::NodePath;

pub use crate::definitions::HandlerThen;
pub use checks::GraphProblem;
pub use diagram::{
    BlockKind, DiagramBlock, DiagramHandler, DiagramItem, DiagramStep, WorkflowDiagram,
    step_actor_badge,
};
pub use outputs::{GATE_CHOICE_OUTPUT, STEP_OUTPUTS, StepOutputProblem};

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
    /// The innermost loop, composite or `on_failure:` handler it is in; `None` at the workflow's
    /// top level.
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
    /// opened: the catalog doesn't have it, or it uses itself.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    /// The step after, once the step is done; or the run's end, once its last step is. From the
    /// last step of an `on_failure:` handler, where the run goes once the handler is done: after
    /// what it handles (`then: continue`), or on with the failure (`then: fail`).
    Next,
    /// Where a step's failure goes, or a loop's once it runs out of attempts (BRUK-170): the first
    /// step of the nearest `on_failure:` handler outwards; directly in a loop, what comes after
    /// the step or block in the attempt, which goes on; with neither, the run's failed end. A
    /// `fail` step has only this way on, and a loop that never runs out (`fixed_count`) none.
    Failure,
    /// From a loop's check back to its first step, for its next attempt. A loop of one attempt
    /// has none.
    LoopBack,
    /// From a loop's check to what comes after the loop, once an attempt passes.
    LoopExit,
    /// From an approval gate to what comes after it, once someone approves it or picks one of its
    /// own choices (BRUK-171). Request Changes fails the gate, as a failure does.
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
}

/// What an `on_failure:` handler is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handles {
    /// A step.
    Node(NodeId),
    /// A loop or composite.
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
    /// in the order the workflow lists them: each step on the way, each loop's steps once, and no
    /// `on_failure:` handler.
    pub fn walk(&self) -> Vec<NodeId> {
        self.entry
            .map(|entry| self.walk_from(entry))
            .unwrap_or_default()
    }

    /// The nodes a run at `from` visits from there on when it goes straight through, `from`
    /// included, in the order the workflow lists them: the steps it will definitely reach, taking
    /// each step to succeed, each gate to be approved and each loop to pass at once. From inside a
    /// loop, that is the rest of the attempt and what comes after the loop; from inside an
    /// `on_failure:` handler, the rest of it and where the run goes once it's done.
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
    /// for a step of a composite, loop or `on_failure:` handler inside one, and for a loop's
    /// check, which comes once an attempt is over.
    pub fn attempt_loop(&self, node: NodeId) -> Option<RegionId> {
        let region = self.node(node).region?;
        match &self.region(region).kind {
            RegionKind::Loop { check, .. } if node != *check => Some(region),
            RegionKind::Loop { .. } | RegionKind::Composite { .. } | RegionKind::Handler { .. } => {
                None
            }
        }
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
                RegionKind::Handler { .. } => "",
            },
        }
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

//! Compiling a workflow, or a composite, into its graph.

use std::collections::{BTreeMap, BTreeSet};

use factory_types::{LoopExhaustedAction, LoopRepeatMode};

use super::outputs::{Giver, OutputCheck, Reader};
use super::{
    EdgeKind, EdgeTarget, GraphEdge, GraphNode, GraphProblem, NodeId, NodeKind, Region, RegionId,
    RegionKind, RunEnd, WorkflowGraph, loop_exhausted_gate,
};
use crate::definitions::{
    BrukCatalog, CompositeDef, CompositeStepDef, LoopNodeDef, WorkflowDef, WorkflowNodeDef,
    validate_identifier,
};
use crate::node_path::NodePath;

impl WorkflowGraph {
    /// Compiles `workflow`, opening the composites its steps use as `catalog` has them.
    ///
    /// It always gives a graph, with what's wrong with it in [`Self::problems`]: a composite that
    /// uses itself, or one the catalog doesn't have, stays a step of its own, as the run view
    /// lists it.
    pub fn compile(workflow: &WorkflowDef, catalog: &BrukCatalog) -> Self {
        Compiler::new(catalog, Vec::new()).finish(&workflow.nodes, None, false)
    }

    /// Compiles `composite` on its own, as its checks read it: its steps as a workflow's, and its
    /// `outputs` read once they're done. Its steps can also read those of the workflow that runs
    /// it, which aren't known here, so a step output naming a step it doesn't have is taken to.
    pub fn compile_composite(composite: &CompositeDef, catalog: &BrukCatalog) -> Self {
        Compiler::new(catalog, vec![composite.canonical_id()]).finish(
            &composite.nodes,
            Some(&composite.outputs),
            true,
        )
    }
}

/// What compiling some steps gave: the node a run starts them at, and the ways out of them, to
/// whatever comes after them.
struct Fragment {
    first: Option<NodeId>,
    exits: Vec<(NodeId, EdgeKind)>,
}

impl Fragment {
    fn empty() -> Self {
        Self {
            first: None,
            exits: Vec::new(),
        }
    }
}

struct Compiler<'c> {
    catalog: &'c BrukCatalog,
    graph: WorkflowGraph,
    /// The block the steps being compiled are in.
    path: NodePath,
    /// The innermost loop or composite they are in.
    region: Option<RegionId>,
    /// The innermost composite they are in, whose template scope they render in.
    scope: Option<RegionId>,
    /// The composites being opened, by canonical id, outermost first.
    composites: Vec<String>,
    /// The ids of the steps and blocks of each template scope being compiled, innermost last.
    ids: Vec<BTreeSet<String>>,
    /// Why the nodes nothing leads to never run, where the compiler knows better than "nothing
    /// leads to it".
    never_runs: BTreeMap<NodeId, String>,
}

impl<'c> Compiler<'c> {
    fn new(catalog: &'c BrukCatalog, composites: Vec<String>) -> Self {
        Self {
            catalog,
            graph: WorkflowGraph {
                nodes: Vec::new(),
                paths: BTreeMap::new(),
                edges: Vec::new(),
                regions: Vec::new(),
                entry: None,
                problems: Vec::new(),
                used_problems: Vec::new(),
                readers: Vec::new(),
                givers: BTreeMap::new(),
                open: false,
            },
            path: NodePath::new(),
            region: None,
            scope: None,
            composites,
            ids: vec![BTreeSet::new()],
            never_runs: BTreeMap::new(),
        }
    }

    /// Compiles `nodes`, the steps of the workflow (or composite) itself, then checks what it
    /// gave. `outputs` are a composite's, read once its steps are done; `open` says its steps may
    /// read steps it doesn't have.
    fn finish(
        mut self,
        nodes: &[WorkflowNodeDef],
        outputs: Option<&BTreeMap<String, String>>,
        open: bool,
    ) -> WorkflowGraph {
        let fragment = self.list(nodes);
        self.graph.entry = fragment.first;
        self.connect(fragment.exits, EdgeTarget::End(RunEnd::Succeeded));
        // Each node's edges together, in the order they were made.
        self.graph.edges.sort_by_key(|edge| edge.from);
        if let Some(outputs) = outputs {
            self.graph.readers.push(Reader::Outputs(outputs.clone()));
        }
        self.graph.open = open;
        let catalog = self.catalog;
        let never_runs = self.graph.never_run(&self.never_runs);
        let outputs = self.graph.output_problems(
            &|giver| giver.gives(Some(catalog)),
            OutputCheck {
                open,
                references_only: false,
            },
        );
        self.graph.problems.extend(never_runs);
        self.graph
            .problems
            .extend(outputs.into_iter().map(GraphProblem::Output));
        self.graph
    }

    /// Compiles `nodes`, one after another.
    fn list(&mut self, nodes: &[WorkflowNodeDef]) -> Fragment {
        let mut list = Fragment::empty();
        for node in nodes {
            let fragment = self.node(node);
            if let Some(first) = fragment.first {
                let exits = std::mem::take(&mut list.exits);
                self.connect(exits, EdgeTarget::Node(first));
                list.first.get_or_insert(first);
            }
            list.exits.extend(fragment.exits);
        }
        list
    }

    fn node(&mut self, node: &WorkflowNodeDef) -> Fragment {
        match node {
            WorkflowNodeDef::Loop(lp) => self.loop_block(lp),
            WorkflowNodeDef::Composite(step) => self.composite(step, node),
            _ => self.step(node),
        }
    }

    /// A step that runs on its own: its way on is its `Next` edge, or for a gate its `Approve`
    /// one.
    fn step(&mut self, step: &WorkflowNodeDef) -> Fragment {
        self.check_id(step.id());
        let id = self.add_node(
            self.path.child(step.id()),
            NodeKind::Step(Box::new(step.clone())),
        );
        self.add_giver(step.id(), Giver::Node(id));
        if self.scope.is_none() {
            self.graph.readers.push(Reader::Step(id));
        }
        let way_on = match step {
            WorkflowNodeDef::ApprovalGate(_) => EdgeKind::Approve,
            _ => EdgeKind::Next,
        };
        Fragment {
            first: Some(id),
            exits: vec![(id, way_on)],
        }
    }

    /// A composite step: its composite's steps, in a region with a template scope of their own. One
    /// the catalog doesn't have, or that uses itself, stays a step: the run fails at it.
    fn composite(&mut self, step: &CompositeStepDef, node: &WorkflowNodeDef) -> Fragment {
        let Some(composite) = self.catalog.resolve_composite(&step.uses) else {
            return self.step(node);
        };
        let canonical = composite.canonical_id();
        if self.composites.contains(&canonical) {
            let chain: Vec<&str> = self
                .composites
                .iter()
                .map(String::as_str)
                .chain([canonical.as_str()])
                .collect();
            let problem = GraphProblem::CompositeCycle {
                step: self.own_step(&step.id),
                chain: chain.join(" → "),
            };
            let fragment = self.step(node);
            self.problem(problem);
            return fragment;
        }

        self.check_id(&step.id);
        let mut shape = composite.clone();
        shape.nodes.clear();
        let region = self.add_region(
            self.path.child(&step.id),
            RegionKind::Composite {
                step: step.clone(),
                composite: shape,
            },
        );
        self.add_giver(&step.id, Giver::Region(region));
        let reader = self.scope.is_none().then(|| {
            self.graph
                .readers
                .push(Reader::CompositeWith { region, at: None });
            self.graph.readers.len() - 1
        });

        let outer = (self.region, self.scope);
        self.region = Some(region);
        self.scope = Some(region);
        self.path.push(&step.id);
        self.composites.push(canonical);
        self.ids.push(BTreeSet::new());
        let fragment = self.list(&composite.nodes);
        self.ids.pop();
        self.composites.pop();
        self.path.pop();
        (self.region, self.scope) = outer;

        if let Some(Reader::CompositeWith { at, .. }) =
            reader.and_then(|index| self.graph.readers.get_mut(index))
        {
            *at = fragment.first;
        }
        fragment
    }

    /// A loop: its steps, then its check, which goes back for another attempt, on after the loop,
    /// or to what it does once it runs out of attempts.
    fn loop_block(&mut self, lp: &LoopNodeDef) -> Fragment {
        self.check_id(&lp.id);
        let mut shape = lp.clone();
        shape.steps.clear();
        shape.fallback = None;
        let region = self.add_region(
            self.path.child(&lp.id),
            RegionKind::Loop {
                def: shape,
                // Set once the check is there, after the loop's steps.
                check: NodeId(usize::MAX),
            },
        );
        if self.scope.is_none() {
            self.graph.readers.push(Reader::ExitConditions {
                region,
                own: lp.steps.iter().map(|step| step.id().to_owned()).collect(),
            });
        }

        let outer = self.region;
        self.region = Some(region);
        self.path.push(&lp.id);
        let body = self.list(&lp.steps);
        let check = self.add_node(self.path.clone(), NodeKind::LoopCheck(region));
        if let RegionKind::Loop { check: at, .. } = &mut self.graph.regions[region.0].kind {
            *at = check;
        }
        self.add_giver(&lp.id, Giver::Node(check));
        self.connect(body.exits, EdgeTarget::Node(check));
        if lp.max_attempts > 1
            && let Some(first) = body.first
        {
            self.edge(check, EdgeTarget::Node(first), EdgeKind::LoopBack);
        }

        let mut exits = vec![(check, EdgeKind::LoopExit)];
        // A loop of a fixed count passes at its last attempt: it never runs out.
        let runs_out = lp.repeat != LoopRepeatMode::FixedCount;
        match lp.on_exhausted {
            LoopExhaustedAction::GoToFallbackStep => {
                if let Some(fallback) = lp.fallback.as_deref() {
                    let start = self.graph.nodes.len();
                    let handler = self.node(fallback);
                    match handler.first {
                        Some(first) if runs_out => {
                            self.edge(check, EdgeTarget::Node(first), EdgeKind::Failure);
                        }
                        _ => {
                            let why = format!(
                                "loop '{}' repeats a fixed number of times, so it never runs out \
                                 of attempts",
                                lp.name
                            );
                            for id in start..self.graph.nodes.len() {
                                self.never_runs.insert(NodeId(id), why.clone());
                            }
                        }
                    }
                    // The run fails once its fallback step is done, however that went.
                    self.connect(handler.exits, EdgeTarget::End(RunEnd::Failed));
                }
            }
            LoopExhaustedAction::AskApproval if runs_out => {
                let gate = self.step(&WorkflowNodeDef::ApprovalGate(loop_exhausted_gate(lp)));
                if let Some(first) = gate.first {
                    self.edge(check, EdgeTarget::Node(first), EdgeKind::Failure);
                }
                exits.extend(gate.exits);
            }
            LoopExhaustedAction::ContinueNext if runs_out => {
                exits.push((check, EdgeKind::Failure));
            }
            LoopExhaustedAction::FailRun
            | LoopExhaustedAction::AskApproval
            | LoopExhaustedAction::ContinueNext => {}
        }
        self.path.pop();
        self.region = outer;

        Fragment {
            first: body.first.or(Some(check)),
            exits,
        }
    }

    /// Checks the id of a step or block: an identifier, and the only one of its template scope
    /// with it.
    fn check_id(&mut self, id: &str) {
        if validate_identifier(id).is_err() {
            let problem = GraphProblem::InvalidStepId {
                step: self.own_step(id),
                id: id.to_owned(),
            };
            self.problem(problem);
        }
        let scope = self
            .ids
            .last_mut()
            .expect("the workflow's own scope is always there");
        if !scope.insert(id.to_owned()) {
            let problem = GraphProblem::DuplicateStepId {
                step: self.own_step(id),
                id: id.to_owned(),
            };
            self.problem(problem);
        }
    }

    /// The id of the step of the workflow's own that the step `id` being compiled is, or is in.
    fn own_step(&self, id: &str) -> String {
        self.graph
            .own_step_around(self.region)
            .unwrap_or(id)
            .to_owned()
    }

    /// Keeps `problem`, found where the compiler is: among the graph's own problems, or, inside a
    /// composite, among its composites' (but for one that uses itself, which is the step's).
    fn problem(&mut self, problem: GraphProblem) {
        let problems =
            if self.scope.is_some() && !matches!(problem, GraphProblem::CompositeCycle { .. }) {
                &mut self.graph.used_problems
            } else {
                &mut self.graph.problems
            };
        if !problems.contains(&problem) {
            problems.push(problem);
        }
    }

    fn add_node(&mut self, path: NodePath, kind: NodeKind) -> NodeId {
        let id = NodeId(self.graph.nodes.len());
        self.graph.paths.entry(path.clone()).or_insert(id);
        self.graph.nodes.push(GraphNode {
            path,
            kind,
            region: self.region,
            scope: self.scope,
        });
        id
    }

    fn add_region(&mut self, path: NodePath, kind: RegionKind) -> RegionId {
        let id = RegionId(self.graph.regions.len());
        self.graph.regions.push(Region {
            path,
            parent: self.region,
            kind,
        });
        id
    }

    /// Keeps what a step or block of the workflow's own template scope gives, by its id: the
    /// first with it, as the runner's outputs would be read before a later one ran.
    fn add_giver(&mut self, id: &str, giver: Giver) {
        if self.scope.is_none() {
            self.graph.givers.entry(id.to_owned()).or_insert(giver);
        }
    }

    fn edge(&mut self, from: NodeId, to: EdgeTarget, kind: EdgeKind) {
        self.graph.edges.push(GraphEdge { from, to, kind });
    }

    fn connect(&mut self, exits: Vec<(NodeId, EdgeKind)>, to: EdgeTarget) {
        for (from, kind) in exits {
            self.edge(from, to, kind);
        }
    }
}

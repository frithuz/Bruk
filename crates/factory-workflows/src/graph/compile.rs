//! Compiling a workflow, or a composite, into its graph.

use std::collections::{BTreeMap, BTreeSet};

use factory_types::LoopRepeatMode;

use super::checks::lane_writer;
use super::outputs::{Giver, OutputCheck, Reader};
use super::{
    EdgeKind, EdgeTarget, GraphEdge, GraphNode, GraphProblem, HandlerThen, Handles, NodeId,
    NodeKind, Region, RegionId, RegionKind, RunEnd, WorkflowGraph,
};
use crate::definitions::{
    BranchNodeDef, BrukCatalog, CompositeDef, CompositeStepDef, FailureHandlerDef, JoinMode,
    LoopNodeDef, ParallelNodeDef, WorkflowDef, WorkflowNodeDef, validate_identifier,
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

/// What compiling some steps gave: the node a run starts them at, the ways out of them to whatever
/// comes after them, and the ways a failure leaves them, to wherever a failure of them as a whole
/// goes (BRUK-170): the `on_failure:` of the step or block they are, or are in, or on outwards.
struct Fragment {
    first: Option<NodeId>,
    exits: Vec<(NodeId, EdgeKind)>,
    failures: Vec<(NodeId, EdgeKind)>,
}

impl Fragment {
    fn empty() -> Self {
        Self {
            first: None,
            exits: Vec::new(),
            failures: Vec::new(),
        }
    }
}

struct Compiler<'c> {
    catalog: &'c BrukCatalog,
    graph: WorkflowGraph,
    /// The block the steps being compiled are in.
    path: NodePath,
    /// The innermost loop, composite, `on_failure:` handler, branch, case, parallel block or lane
    /// they are in.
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
        let fragment = self.list(nodes, false);
        self.graph.entry = fragment.first;
        self.connect(fragment.exits, EdgeTarget::End(RunEnd::Succeeded));
        // A failure no handler takes fails the run.
        self.connect(fragment.failures, EdgeTarget::End(RunEnd::Failed));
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

    /// Compiles `nodes`, one after another. `in_attempt` says they are a loop's own steps, where
    /// a failure doesn't stop the attempt: once a step or block fails (and its `on_failure:` has
    /// run), the attempt goes on after it, for the loop to judge.
    fn list(&mut self, nodes: &[WorkflowNodeDef], in_attempt: bool) -> Fragment {
        let mut list = Fragment::empty();
        for node in nodes {
            let mut fragment = self.node(node, in_attempt);
            if in_attempt {
                let failures = std::mem::take(&mut fragment.failures);
                fragment.exits.extend(failures);
            }
            if let Some(first) = fragment.first {
                let exits = std::mem::take(&mut list.exits);
                self.connect(exits, EdgeTarget::Node(first));
                list.first.get_or_insert(first);
            }
            list.exits.extend(fragment.exits);
            list.failures.extend(fragment.failures);
        }
        list
    }

    /// Compiles `node`, with its `on_failure:` beside it; `in_attempt` says it is directly in a
    /// loop.
    fn node(&mut self, node: &WorkflowNodeDef, in_attempt: bool) -> Fragment {
        let (fragment, handles) = match node {
            WorkflowNodeDef::Loop(lp) => self.loop_block(lp),
            WorkflowNodeDef::Branch(branch) => self.branch_block(branch),
            WorkflowNodeDef::Parallel(block) => self.parallel_block(block),
            WorkflowNodeDef::Composite(step) => self.composite(step, node),
            _ => self.step(node),
        };
        match node.on_failure() {
            Some(handler) => self.handler(node, handler, handles, fragment, in_attempt),
            None => fragment,
        }
    }

    /// A step that runs on its own: its way on is its `Next` edge, or for a gate its `Approve`
    /// one, and its failure its `Failure` edge. A `fail` step has only that.
    fn step(&mut self, step: &WorkflowNodeDef) -> (Fragment, Handles) {
        self.check_id(step.id());
        // Its `on_failure:` is a region of its own, beside it.
        let mut shape = step.clone();
        *shape.on_failure_mut() = None;
        let id = self.add_node(self.path.child(step.id()), NodeKind::Step(Box::new(shape)));
        self.add_giver(step.id(), Giver::Node(id));
        if let Some(block) = self.lane_block() {
            self.check_lane_step(step, block);
        }
        self.check_lane_choices(step);
        if self.scope.is_none() {
            self.graph.readers.push(Reader::Step(id));
        }
        let way_on = match step {
            WorkflowNodeDef::ApprovalGate(_) => Some(EdgeKind::Approve),
            WorkflowNodeDef::Fail(_) => None,
            _ => Some(EdgeKind::Next),
        };
        let fragment = Fragment {
            first: Some(id),
            exits: way_on.map(|kind| (id, kind)).into_iter().collect(),
            failures: vec![(id, EdgeKind::Failure)],
        };
        (fragment, Handles::Node(id))
    }

    /// A composite step: its composite's steps, in a region with a template scope of their own. One
    /// the catalog doesn't have, or that uses itself, stays a step: the run fails at it. A failure
    /// in it that none of its steps' handlers takes is the composite step's.
    fn composite(
        &mut self,
        step: &CompositeStepDef,
        node: &WorkflowNodeDef,
    ) -> (Fragment, Handles) {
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
        let mut step_shape = step.clone();
        step_shape.on_failure = None;
        let step = &step_shape;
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
        let fragment = self.list(&composite.nodes, false);
        self.ids.pop();
        self.composites.pop();
        self.path.pop();
        (self.region, self.scope) = outer;

        if let Some(Reader::CompositeWith { at, .. }) =
            reader.and_then(|index| self.graph.readers.get_mut(index))
        {
            *at = fragment.first;
        }
        (fragment, Handles::Region(region))
    }

    /// A loop: its steps, then its check, which goes back for another attempt, or on after the
    /// loop, or fails it once it runs out of attempts. A failure among its steps doesn't leave the
    /// loop: the attempt goes on after the step or block that failed.
    fn loop_block(&mut self, lp: &LoopNodeDef) -> (Fragment, Handles) {
        self.check_id(&lp.id);
        let mut shape = lp.clone();
        shape.steps.clear();
        shape.on_failure = None;
        let region = self.add_region(
            self.path.child(&lp.id),
            RegionKind::Loop {
                def: shape,
                // Set once the check is there, after the loop's steps.
                check: NodeId(usize::MAX),
            },
        );
        if self.scope.is_none() {
            let mut own = Vec::new();
            attempt_step_ids(&lp.steps, &mut own);
            self.graph
                .readers
                .push(Reader::ExitConditions { region, own });
        }

        let outer = self.region;
        self.region = Some(region);
        self.path.push(&lp.id);
        let body = self.list(&lp.steps, true);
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
        self.path.pop();
        self.region = outer;

        // A loop of a fixed count passes at its last attempt: it never runs out, but its stop
        // conditions can still fail it (BRUK-226).
        let runs_out = lp.repeat != LoopRepeatMode::FixedCount || !lp.stop_conditions.is_empty();
        let fragment = Fragment {
            first: body.first.or(Some(check)),
            exits: vec![(check, EdgeKind::LoopExit)],
            failures: if runs_out {
                vec![(check, EdgeKind::Failure)]
            } else {
                Vec::new()
            },
        };
        (fragment, Handles::Region(region))
    }

    /// A branch (BRUK-173): its check, which picks a case, then each case's steps, in a region of
    /// their own, which its case edge leads to, and its `else:`'s, which its else edge does. A
    /// case with no steps, or no `else:`, leads on after the branch at once. A failure in a case
    /// fails the branch, as one in a composite fails it: directly in a loop, the attempt goes on
    /// after the branch.
    fn branch_block(&mut self, branch: &BranchNodeDef) -> (Fragment, Handles) {
        self.check_id(&branch.id);
        let mut shape = branch.clone();
        for case in &mut shape.cases {
            case.steps.clear();
        }
        if let Some(steps) = shape.else_steps.as_mut() {
            steps.clear();
        }
        shape.on_failure = None;
        let region = self.add_region(
            self.path.child(&branch.id),
            RegionKind::Branch {
                def: shape,
                // Set once the check is there, before the cases' steps.
                check: NodeId(usize::MAX),
            },
        );

        let outer = self.region;
        self.region = Some(region);
        self.path.push(&branch.id);
        let check = self.add_node(self.path.clone(), NodeKind::BranchCheck(region));
        if let RegionKind::Branch { check: at, .. } = &mut self.graph.regions[region.0].kind {
            *at = check;
        }
        self.add_giver(&branch.id, Giver::Node(check));
        if self.scope.is_none() {
            self.graph.readers.push(Reader::Conditions { region });
        }

        let mut exits = Vec::new();
        let mut failures = Vec::new();
        let cases = branch
            .cases
            .iter()
            .enumerate()
            .map(|(index, case)| (Some(index), Some(case.steps.as_slice())))
            .chain([(None, branch.else_steps.as_deref())]);
        for (case, steps) in cases {
            let kind = case.map_or(EdgeKind::Else, EdgeKind::Case);
            let Some(steps) = steps else {
                exits.push((check, kind));
                continue;
            };
            let case_region = self.add_region(self.path.clone(), RegionKind::Case { case });
            self.region = Some(case_region);
            let body = self.list(steps, false);
            self.region = Some(region);
            match body.first {
                Some(first) => self.edge(check, EdgeTarget::Node(first), kind),
                None => exits.push((check, kind)),
            }
            exits.extend(body.exits);
            failures.extend(body.failures);
        }
        self.path.pop();
        self.region = outer;

        let fragment = Fragment {
            first: Some(check),
            exits,
            failures,
        };
        (fragment, Handles::Region(region))
    }

    /// A parallel block (BRUK-175): its fork, then each lane's steps, in a region of their own at
    /// `<block>/<lane id>`, which its fork edge leads to, then its join, which each lane leads to
    /// once its steps are done (along their ways on) or once one of them fails (along its failure
    /// edge): a failure in a lane is the lane's, for the join to judge. A lane with no steps leads to
    /// the join at once. The block goes on from its join, or fails from there, as its `join` says;
    /// directly in a loop, the attempt goes on after it either way. Its `pick:` steps (BRUK-178)
    /// come after its join, in a region of their own at the block's path, which the join's pick
    /// edge leads to under `join: pick`; once they're done they lead back to the join, and a
    /// failure among them is the block's. Its `on_merge_conflict:` steps (BRUK-177) come last, in a
    /// region of their own at the block's path too, which the join's merge conflict edge leads to
    /// under `join: all`; once they're done they lead back to the join, and a failure among them is
    /// the block's.
    fn parallel_block(&mut self, block: &ParallelNodeDef) -> (Fragment, Handles) {
        self.check_id(&block.id);
        let mut shape = block.clone();
        for lane in &mut shape.lanes {
            lane.steps.clear();
        }
        shape.pick.clear();
        shape.on_merge_conflict.clear();
        shape.on_failure = None;
        let region = self.add_region(
            self.path.child(&block.id),
            RegionKind::Parallel {
                def: shape,
                // Set once they're there: the fork before the lanes' steps, the join after them.
                fork: NodeId(usize::MAX),
                join: NodeId(usize::MAX),
            },
        );

        let outer = self.region;
        self.region = Some(region);
        self.path.push(&block.id);
        let fork = self.add_node(self.path.clone(), NodeKind::Fork(region));
        let mut empty = Vec::new();
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for (index, lane) in block.lanes.iter().enumerate() {
            let lane_region =
                self.add_region(self.path.child(&lane.id), RegionKind::Lane { lane: index });
            self.region = Some(lane_region);
            self.path.push(&lane.id);
            let body = self.list(&lane.steps, false);
            self.path.pop();
            self.region = Some(region);
            match body.first {
                Some(first) => self.edge(fork, EdgeTarget::Node(first), EdgeKind::Fork(index)),
                None => empty.push(index),
            }
            done.extend(body.exits);
            failed.extend(body.failures);
        }
        let join = self.add_node(self.path.clone(), NodeKind::Join(region));
        if let RegionKind::Parallel {
            fork: at_fork,
            join: at_join,
            ..
        } = &mut self.graph.regions[region.0].kind
        {
            *at_fork = fork;
            *at_join = join;
        }
        let lane_end = |failed| EdgeTarget::LaneEnd { join, failed };
        for index in empty {
            self.edge(fork, lane_end(false), EdgeKind::Fork(index));
        }
        self.connect(done, lane_end(false));
        self.connect(failed, lane_end(true));
        // What the block gives, it gives once its lanes are done.
        self.add_giver(&block.id, Giver::Node(join));
        let mut failures = vec![(join, EdgeKind::Failure)];
        failures.extend(self.pick_handler(block, region, join));
        if !block.on_merge_conflict.is_empty() {
            failures.extend(self.conflict_handler(block, region, join));
        }
        self.path.pop();
        self.region = outer;
        self.check_conflicts(block, region);

        let fragment = Fragment {
            first: Some(fork),
            exits: vec![(join, EdgeKind::Next)],
            failures,
        };
        (fragment, Handles::Region(region))
    }

    /// The `pick:` steps of the parallel block `block`, of `region` and with its join at `join`
    /// (BRUK-178), in a region of their own in the block, at its path: under `join: pick` the join's
    /// pick edge leads to the first of them, and once they're done they lead back to the join. A
    /// `join: pick` block without them, or whose last can't name a lane ([`ParallelNodeDef::pick_output`]),
    /// is refused; under any other `join` nothing leads to them, and that's a warning. It gives the
    /// ways their failures leave them, which are the block's.
    fn pick_handler(
        &mut self,
        block: &ParallelNodeDef,
        region: RegionId,
        join: NodeId,
    ) -> Vec<(NodeId, EdgeKind)> {
        let step = self.own_step(&block.id);
        if block.pick.is_empty() {
            if block.join == JoinMode::Pick {
                let problem = GraphProblem::PickWithoutSteps {
                    step,
                    name: block.name.clone(),
                };
                self.problem(problem);
            }
            return Vec::new();
        }
        let handler = self.add_region(self.path.clone(), RegionKind::PickHandler);
        self.region = Some(handler);
        let steps = self.list(&block.pick, false);
        self.region = Some(region);
        match (block.join, steps.first) {
            (JoinMode::Pick, Some(first)) => {
                self.edge(join, EdgeTarget::Node(first), EdgeKind::Pick);
                if block.pick_output().is_none()
                    && let Some(last) = block.pick.last()
                {
                    let problem = GraphProblem::PickNamesNoLane {
                        step: step.clone(),
                        name: block.name.clone(),
                        last: last.name().to_owned(),
                    };
                    self.problem(problem);
                }
            }
            (JoinMode::Pick, None) => {}
            (join_mode, _) => {
                let problem = GraphProblem::UnusedPick {
                    step,
                    name: block.name.clone(),
                    join: join_mode.as_str().to_owned(),
                };
                self.problem(problem);
            }
        }
        self.connect(steps.exits, EdgeTarget::Node(join));
        steps.failures
    }

    /// The `on_merge_conflict:` steps of the parallel block `block`, of `region` and with its join
    /// at `join` (BRUK-177), in a region of their own in the block, at its path: under `join: all`
    /// the join's merge conflict edge leads to the first of them, and once they're done they lead
    /// back to the join. Under `join: first` nothing leads to them, as only one lane's changes come
    /// in, and that's a warning. It gives the ways their failures leave them, which are the block's.
    fn conflict_handler(
        &mut self,
        block: &ParallelNodeDef,
        region: RegionId,
        join: NodeId,
    ) -> Vec<(NodeId, EdgeKind)> {
        let handler = self.add_region(self.path.clone(), RegionKind::ConflictHandler);
        self.region = Some(handler);
        let steps = self.list(&block.on_merge_conflict, false);
        self.region = Some(region);
        match (block.join, steps.first) {
            (JoinMode::All, Some(first)) => {
                self.edge(join, EdgeTarget::Node(first), EdgeKind::MergeConflict);
            }
            (JoinMode::All, None) => {}
            (join_mode, _) => {
                let problem = GraphProblem::UnusedConflictHandler {
                    step: self.own_step(&block.id),
                    name: block.name.clone(),
                    join: join_mode.as_str().to_owned(),
                };
                self.problem(problem);
            }
        }
        self.connect(steps.exits, EdgeTarget::Node(join));
        steps.failures
    }

    /// `handler`, the `on_failure:` of `node` (compiled as `fragment`, the step or block
    /// `handles`): its steps, in a region beside it, which its failures lead to. Once they're
    /// done, the run goes on after it (`then: continue`), or the failure goes on outwards
    /// (`then: fail`); a failure of one of them goes on outwards too. Directly in a loop
    /// (`in_attempt`), the attempt goes on either way, and a `then:` written there is a warning.
    fn handler(
        &mut self,
        node: &WorkflowNodeDef,
        handler: &FailureHandlerDef,
        handles: Handles,
        fragment: Fragment,
        in_attempt: bool,
    ) -> Fragment {
        if in_attempt && handler.then.is_some() {
            let problem = GraphProblem::ThenInLoop {
                step: self.own_step(node.id()),
                name: node.name().to_owned(),
            };
            self.problem(problem);
        }
        let then = if in_attempt {
            HandlerThen::Continue
        } else {
            handler.then()
        };
        let region = self.add_region(
            self.path.child(node.id()),
            RegionKind::Handler { then, handles },
        );
        let outer = self.region;
        self.region = Some(region);
        let start = self.graph.nodes.len();
        let steps = self.list(&handler.steps, false);
        self.region = outer;

        let Fragment {
            first,
            mut exits,
            failures: handled,
        } = fragment;
        if handled.is_empty()
            && let WorkflowNodeDef::Loop(lp) = node
        {
            let why = format!(
                "loop '{}' repeats a fixed number of times, so it never runs out of attempts",
                lp.name
            );
            for id in start..self.graph.nodes.len() {
                self.never_runs.insert(NodeId(id), why.clone());
            }
        }
        let mut failures = Vec::new();
        let (done, way_on) = match steps.first {
            Some(first) => {
                self.connect(handled, EdgeTarget::Node(first));
                (steps.exits, steps.failures)
            }
            // With no steps, the run goes on (or the failure goes on) at once.
            None => (handled, Vec::new()),
        };
        match then {
            HandlerThen::Continue => exits.extend(done),
            HandlerThen::Fail => failures.extend(done),
        }
        failures.extend(way_on);
        Fragment {
            first,
            exits,
            failures,
        }
    }

    /// The innermost parallel block the steps being compiled are in a lane of (BRUK-175).
    fn lane_block(&self) -> Option<RegionId> {
        self.graph
            .lanes_of_region(self.region)
            .last()
            .map(|(block, _)| *block)
    }

    /// Checks `step`, in a lane of the parallel block of `block` (BRUK-175): it can't open a pull
    /// request there, where the lanes' work isn't together yet.
    fn check_lane_step(&mut self, step: &WorkflowNodeDef, block: RegionId) {
        if let WorkflowNodeDef::OpenPullRequest(_) = step {
            let block = self.graph.handled_name(Handles::Region(block)).to_owned();
            let problem = GraphProblem::PullRequestInLane {
                step: self.own_step(step.id()),
                name: step.name().to_owned(),
                block,
            };
            self.problem(problem);
        }
    }

    /// Checks `step`: an approval gate written `choices: lanes` (BRUK-178) offers the lanes of the
    /// parallel block whose `pick:` steps it is in, so it can't be anywhere else.
    fn check_lane_choices(&mut self, step: &WorkflowNodeDef) {
        let WorkflowNodeDef::ApprovalGate(gate) = step else {
            return;
        };
        if !gate.choices.is_lanes() {
            return;
        }
        let mut at = self.region;
        while let Some(region) = at {
            if matches!(self.graph.region(region).kind, RegionKind::PickHandler) {
                return;
            }
            at = self.graph.region(region).parent;
        }
        let problem = GraphProblem::LaneChoicesOutsidePick {
            step: self.own_step(&gate.id),
            name: gate.name.clone(),
        };
        self.problem(problem);
    }

    /// Notes the parallel block `block`, of `region`, whose lanes' changes can conflict at its
    /// join (BRUK-176): under `join: all`, more than one of its lanes changes the run's files, as
    /// far as the workflow tells, and with no `on_merge_conflict:` (BRUK-177) a conflict waits for
    /// a person.
    fn check_conflicts(&mut self, block: &ParallelNodeDef, region: RegionId) {
        if block.join != JoinMode::All || !block.on_merge_conflict.is_empty() {
            return;
        }
        let writing = self
            .graph
            .writing_lanes(|step| lane_writer(step, self.catalog, None, &|_| None));
        let lanes = writing.iter().filter(|(of, _)| *of == region).count();
        if lanes > 1 {
            let problem = GraphProblem::MayConflict {
                step: self.own_step(&block.id),
                name: block.name.clone(),
            };
            self.problem(problem);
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

/// Adds to `ids` the ids of the steps and blocks of a loop's attempt among `nodes`, its own:
/// each of `nodes`, and the steps of the branches among them, which are steps of the attempt too
/// (BRUK-173), and of the lanes of the parallel blocks among them, whose outputs the attempt gets
/// once the block is done (BRUK-175).
fn attempt_step_ids(nodes: &[WorkflowNodeDef], ids: &mut Vec<String>) {
    for node in nodes {
        ids.push(node.id().to_owned());
        if let WorkflowNodeDef::Branch(_) | WorkflowNodeDef::Parallel(_) = node {
            for list in node.inner_step_lists() {
                attempt_step_ids(list, ids);
            }
        }
    }
}

//! The scheduler that runs a workflow's graph (BRUK-169).
//!
//! A run is at positions in its workflow's graph ([`RunPosition`]), one at a time for now: the
//! step it runs next, with the template scopes that step renders in and the attempts of the loops
//! it is in. [`advance`] takes a position and how its step ended and gives where the run goes on
//! ([`Schedule`]): the steps to start, each at its new position, the loop attempts that begin on
//! the way, or how the run ends. It follows the graph's edges: a step's way on, a loop's check
//! passing, starting another attempt or running out, a branch's check taking the first of its
//! cases whose conditions hold, or its `else:` (BRUK-173), and the run's end. Coming out of a
//! composite gives its outputs to the scope around it, and a step or block directly in a loop, or
//! in a branch directly in one, gives the attempt what its exit conditions read. The steps of the
//! cases a branch doesn't take are skipped: the schedule says which, for the run view.
//!
//! A step that fails, or a loop that runs out of attempts, follows its failure edge (BRUK-170): to
//! the nearest `on_failure:` handler outwards, which keeps the failure in the run's position while
//! its steps run; on in the attempt of the loop it is directly in; or to the run's failed end.
//! Once a handler is done, the run goes on after what it handles (`then: continue`), or the
//! failure goes on outwards (`then: fail`); a handler step that fails goes on outwards too, and
//! the run's error names both failures.
//!
//! It runs no step and sends nothing, so it is tested on its own (`scheduler/tests.rs`). The
//! runner (`lib.rs`) keeps a run's positions on the run's thread, starts each step through the step
//! code, waits before a loop's next attempt, and holds the run before a step that can't run.

use std::collections::BTreeMap;

use factory_types::{ExitOperator, LoopRepeatMode};
use factory_workflows::{
    definitions::{ConditionDef, ELSE_CASE, LoopNodeDef},
    graph::{
        BRANCH_CASE_OUTPUT, EdgeKind, EdgeTarget, GATE_CHOICE_OUTPUT, HandlerThen, Handles, NodeId,
        NodeKind, RegionId, RegionKind, RunEnd, STATUS_OUTPUT, WorkflowGraph,
    },
    node_path::NodePath,
    run_hold::{HandledFailure, LoopAttempt, LoopStepCapture, RunPosition},
    step_context::TemplateContext,
};

use crate::RunnerError;
use crate::steps::{StepOutputCapture, step_outputs};

#[cfg(test)]
mod tests;

/// How the step at a position ended, as the scheduler takes it. A step that stopped or held the
/// run doesn't come here: the run stops, or keeps its positions to go on from.
#[derive(Debug)]
pub(crate) enum StepEnd {
    /// It ran to its end (a step directly in a loop that failed included, with its non-zero exit
    /// code: its failure goes to its handler, or on in the attempt): how it went, and what the
    /// steps after it read, as `<step>.<field>`.
    Done {
        capture: StepOutputCapture,
        outputs: BTreeMap<String, String>,
    },
    /// It failed, or couldn't run.
    Failed(RunnerError),
}

/// Where a run goes on from, as the scheduler gives it.
#[derive(Debug)]
pub(crate) struct Schedule {
    /// The loop attempts that begin on the way, in order, each a loop's second or later: before
    /// each, the runner waits as its loop says and discards what the attempt before changed.
    pub(crate) attempts: Vec<AttemptStart>,
    /// The steps to start, each at the run's position there: the run's positions now. Empty once
    /// the run ends.
    pub(crate) start: Vec<Start>,
    /// How the run ends, once it does.
    pub(crate) end: Option<Ending>,
    /// What the run says on the way, in the transcript of the last step it started: a failure an
    /// `on_failure:` handler takes, or that a loop's attempt goes on past.
    pub(crate) notices: Vec<String>,
    /// The steps the run skips on the way, in order (BRUK-173): those of the cases of the branches
    /// it comes to that they don't take. Each is a step of the run view of its own.
    pub(crate) skipped: Vec<Skip>,
}

/// A step a run skips: it is in a case of a branch that took another case, or none (BRUK-173).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Skip {
    pub(crate) node: NodeId,
    /// The branch's region.
    pub(crate) branch: RegionId,
}

/// A step to start, at the run's position there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Start {
    pub(crate) node: NodeId,
    pub(crate) position: RunPosition,
}

/// A loop's attempt beginning, from its second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttemptStart {
    /// The loop's region.
    pub(crate) region: RegionId,
    /// From 2.
    pub(crate) attempt: u32,
}

/// How a run ends.
#[derive(Debug)]
pub(crate) enum Ending {
    Succeeded,
    Failed(RunnerError),
}

/// A failure on its way through the graph, until an `on_failure:` handler takes it, a loop's
/// attempt goes on past it, or the run fails with it.
#[derive(Debug)]
struct Failure {
    /// The name of the step or block whose failure it is: the step that failed, then each block
    /// it fails out of.
    step: String,
    /// What went wrong, as the run's error says it.
    message: String,
    /// The error as the step gave it, while no handler has had it: the run fails with it as it is.
    error: Option<RunnerError>,
    /// Whether the run says so once a loop's attempt goes on past it: not for a step that ran to
    /// its end with a non-zero exit code, whose own transcript says so.
    noted: bool,
}

impl Failure {
    fn new(step: &str, error: RunnerError) -> Self {
        Self {
            step: step.to_owned(),
            message: process_failure(&error),
            error: Some(error),
            noted: true,
        }
    }

    /// The error the run fails with.
    fn into_error(self) -> RunnerError {
        self.error.unwrap_or(RunnerError::Handled(self.message))
    }
}

/// Where a run of `graph` starts, rendering with `template` (its inputs): at its first step, or
/// at its end when it has none.
pub(crate) fn start(graph: &WorkflowGraph, template: TemplateContext) -> Schedule {
    let position = RunPosition {
        node: NodePath::new(),
        scopes: vec![template],
        loops: Vec::new(),
        failures: Vec::new(),
    };
    let mover = Mover::new(graph, position);
    match graph.entry() {
        Some(entry) => mover.go(None, EdgeTarget::Node(entry)),
        None => mover.end(Ending::Succeeded),
    }
}

/// Where a held run of `graph` goes on from: the positions it saved, each at the step it stopped
/// before or at, which runs (again). An error says why it can't: it was saved by a Bruk that
/// walked workflows rather than running their graph, or its workflow no longer has a step where it
/// stopped, in the blocks it stopped in.
pub(crate) fn resume(
    graph: &WorkflowGraph,
    positions: Vec<RunPosition>,
) -> Result<Schedule, String> {
    if positions.is_empty() {
        return Err(
            "the Bruk that held it saved where it stopped in a way this one can't read".to_owned(),
        );
    }
    let mut start = Vec::new();
    for position in positions {
        let node = graph
            .node_at(&position.node)
            .filter(|&node| graph.node(node).step().is_some())
            .ok_or_else(|| {
                format!(
                    "it stopped at '{}', a step its workflow no longer has",
                    position.node
                )
            })?;
        let around = graph.regions_around(node);
        let count = |kind: fn(&RegionKind) -> bool| {
            around
                .iter()
                .filter(|&&region| kind(&graph.region(region).kind))
                .count()
        };
        let composites = count(|kind| matches!(kind, RegionKind::Composite { .. }));
        let loops = count(|kind| matches!(kind, RegionKind::Loop { .. }));
        let handlers = count(|kind| matches!(kind, RegionKind::Handler { .. }));
        if position.scopes.len() != composites + 1
            || position.loops.len() != loops
            || position.failures.len() != handlers
        {
            return Err(format!(
                "it stopped at '{}', which its workflow now has in other blocks",
                position.node
            ));
        }
        start.push(Start { node, position });
    }
    Ok(Schedule {
        attempts: Vec::new(),
        start,
        end: None,
        notices: Vec::new(),
        skipped: Vec::new(),
    })
}

/// Where a run of `graph` goes on once the step at `position` ended as `end` says.
pub(crate) fn advance(graph: &WorkflowGraph, position: RunPosition, end: StepEnd) -> Schedule {
    let Some(node) = graph.node_at(&position.node) else {
        let error = RunnerError::Resume(format!(
            "it was at '{}', a step its workflow doesn't have",
            position.node
        ));
        return Mover::new(graph, position).end(Ending::Failed(error));
    };
    let mut mover = Mover::new(graph, position);
    let graph_node = graph.node(node);
    let (id, name) = graph_node
        .step()
        .map_or(("", ""), |step| (step.id(), step.name()));
    match end {
        StepEnd::Failed(error) => {
            // The steps after it, its `on_failure:` steps first, read that it failed, and why.
            let reason = error.to_string();
            if !id.is_empty() {
                mover
                    .position
                    .scope_mut()
                    .step_outputs
                    .extend(step_outputs(id, 1, "", &reason, ""));
            }
            // A step directly in a loop that failed is a failed step of its attempt.
            let capture = LoopStepCapture {
                exit_code: 1,
                stderr: reason,
                ..LoopStepCapture::default()
            };
            mover.give_attempt(graph_node.region, id, capture);
            mover.fail(node, Failure::new(name, error))
        }
        StepEnd::Done { capture, outputs } => {
            // What a person picked at a gate (BRUK-171) is for its loop's exit conditions too, as
            // is everything else the step gives, a module step's own outputs included (BRUK-173).
            let choice = outputs.get(&format!("{id}.{GATE_CHOICE_OUTPUT}")).cloned();
            let exit_code = capture.exit_code;
            let capture = LoopStepCapture {
                choice,
                ..loop_capture(capture)
            };
            mover.give_attempt(graph_node.region, id, capture);
            mover.give_attempt_outputs(graph_node.region, &outputs);
            mover.position.scope_mut().step_outputs.extend(outputs);
            if exit_code != 0 && graph.attempt_loop(node).is_some() {
                let error = RunnerError::Process(format!(
                    "step '{name}' failed with exit code {exit_code}"
                ));
                let failure = Failure {
                    noted: false,
                    ..Failure::new(name, error)
                };
                return mover.fail(node, failure);
            }
            // A step goes on along its one way on: next, or for a gate, approve.
            let way_on = graph
                .edges_from(node)
                .find(|edge| matches!(edge.kind, EdgeKind::Next | EdgeKind::Approve))
                .map_or(EdgeTarget::End(RunEnd::Succeeded), |edge| edge.to);
            mover.go(Some(node), way_on)
        }
    }
}

/// What a loop's check found.
enum Judged {
    /// The attempt passed: the loop is done.
    Passed,
    /// The attempt didn't pass, and the loop starts this one.
    Again(u32),
    /// The attempt didn't pass, and it was the loop's last.
    OutOfAttempts,
}

/// One move of a run's position through the graph, with the loop attempts it begins and what it
/// says on the way.
struct Mover<'g> {
    graph: &'g WorkflowGraph,
    position: RunPosition,
    attempts: Vec<AttemptStart>,
    notices: Vec<String>,
    skipped: Vec<Skip>,
    /// The failure the move carries, from the step or loop that failed until a handler takes it,
    /// a loop's attempt goes on past it, or the run fails with it.
    failure: Option<Failure>,
}

impl<'g> Mover<'g> {
    fn new(graph: &'g WorkflowGraph, position: RunPosition) -> Self {
        Self {
            graph,
            position,
            attempts: Vec::new(),
            notices: Vec::new(),
            skipped: Vec::new(),
            failure: None,
        }
    }

    fn end(self, end: Ending) -> Schedule {
        Schedule {
            attempts: self.attempts,
            start: Vec::new(),
            end: Some(end),
            notices: self.notices,
            skipped: self.skipped,
        }
    }

    /// Carries `failure`, of the step or loop check `node`, along its failure edge.
    fn fail(mut self, node: NodeId, failure: Failure) -> Schedule {
        self.failure = Some(failure);
        let to = self
            .graph
            .edges_from(node)
            .find(|edge| edge.kind == EdgeKind::Failure)
            .map_or(EdgeTarget::End(RunEnd::Failed), |edge| edge.to);
        self.go(Some(node), to)
    }

    /// Moves the position from `from` (outside the graph when `None`) along an edge to `to`,
    /// leaving and entering blocks on the way, and on from each loop or branch check it comes to,
    /// until it is at a step to start or at the run's end.
    fn go(mut self, mut from: Option<NodeId>, mut to: EdgeTarget) -> Schedule {
        let graph = self.graph;
        loop {
            let left = from.map_or_else(Vec::new, |from| graph.regions_around(from));
            let entered = match to {
                EdgeTarget::Node(target) => graph.regions_around(target),
                EdgeTarget::End(_) => Vec::new(),
            };
            let common = left
                .iter()
                .zip(&entered)
                .take_while(|(left, entered)| left == entered)
                .count();
            for &region in left[common..].iter().rev() {
                self.leave(region);
            }
            let target = match to {
                EdgeTarget::Node(target) => target,
                EdgeTarget::End(RunEnd::Succeeded) => return self.end(Ending::Succeeded),
                EdgeTarget::End(RunEnd::Failed) => {
                    let error = match self.failure.take() {
                        Some(failure) => failure.into_error(),
                        None => RunnerError::Process("the run failed".to_owned()),
                    };
                    return self.end(Ending::Failed(error));
                }
            };
            for &region in &entered[common..] {
                self.enter(region);
            }
            // A failure no handler took is past once the run is at a node again: the attempt of
            // the loop it was directly in goes on after it, for the loop to judge, or the run goes
            // on after what failed, as its `on_failure:` with no steps says.
            let node = graph.node(target);
            if let Some(failure) = self.failure.take().filter(|failure| failure.noted) {
                let lp = match node.kind {
                    NodeKind::LoopCheck(region) => Some(region),
                    _ => graph.attempt_loop(target),
                };
                self.notices.push(match lp {
                    Some(region) => format!(
                        "'{}' failed, and the attempt goes on: loop '{}' judges it. {}",
                        failure.step,
                        loop_def(graph, region).name,
                        sentence(&failure.message)
                    ),
                    None => format!(
                        "'{}' failed, and the run goes on after it, as its on_failure says. {}",
                        failure.step,
                        sentence(&failure.message)
                    ),
                });
            }
            self.position.node = node.path.clone();
            let edge = |kind: EdgeKind| {
                graph
                    .edges_from(target)
                    .find(|edge| edge.kind == kind)
                    .map(|edge| edge.to)
            };
            let region = match node.kind {
                NodeKind::LoopCheck(region) => region,
                NodeKind::BranchCheck(branch) => {
                    let taken = self.take_case(branch);
                    let skipped = graph.skipped_steps(branch, taken);
                    self.skipped
                        .extend(skipped.into_iter().map(|node| Skip { node, branch }));
                    from = Some(target);
                    to = edge(taken.map_or(EdgeKind::Else, EdgeKind::Case))
                        .unwrap_or(EdgeTarget::End(RunEnd::Succeeded));
                    continue;
                }
                NodeKind::Step(_) => {
                    return Schedule {
                        attempts: self.attempts,
                        start: vec![Start {
                            node: target,
                            position: self.position,
                        }],
                        end: None,
                        notices: self.notices,
                        skipped: self.skipped,
                    };
                }
            };
            from = Some(target);
            to = match self.judge(region) {
                Judged::Passed => {
                    edge(EdgeKind::LoopExit).unwrap_or(EdgeTarget::End(RunEnd::Succeeded))
                }
                Judged::Again(attempt) => {
                    self.attempts.push(AttemptStart { region, attempt });
                    // A loop with no steps judges its next attempt at once.
                    edge(EdgeKind::LoopBack).unwrap_or(EdgeTarget::Node(target))
                }
                Judged::OutOfAttempts => {
                    let lp = loop_def(graph, region);
                    self.failure = Some(Failure::new(&lp.name, loop_exhausted(lp)));
                    edge(EdgeKind::Failure).unwrap_or(EdgeTarget::End(RunEnd::Failed))
                }
            };
        }
    }

    /// Goes into `region`: a composite's steps render in a scope of their own, with its inputs as
    /// its step gives them and what the steps before it gave; a loop starts its first attempt; an
    /// `on_failure:` handler takes the failure the move carries, for as long as it runs.
    fn enter(&mut self, region: RegionId) {
        let graph = self.graph;
        match &graph.region(region).kind {
            RegionKind::Composite { step, composite } => {
                let outer = self.position.scope();
                let mut inner = TemplateContext {
                    inputs: BTreeMap::new(),
                    step_outputs: outer.step_outputs.clone(),
                    loop_attempt: None,
                    loop_previous: BTreeMap::new(),
                };
                for (name, param) in &composite.inputs {
                    if let Some(default) = param.default.as_ref() {
                        inner.inputs.insert(name.clone(), default.clone());
                    }
                }
                for (name, expr) in &step.with {
                    inner.inputs.insert(name.clone(), outer.render(expr));
                }
                self.position.scopes.push(inner);
            }
            RegionKind::Loop { .. } => {
                self.position.loops.push(LoopAttempt {
                    attempt: 1,
                    ..LoopAttempt::default()
                });
                self.position.scope_mut().loop_attempt = Some(1);
            }
            RegionKind::Handler { handles, .. } => {
                let step = graph.handled_name(*handles).to_owned();
                let message = match self.failure.take() {
                    Some(failure) => failure.message,
                    None => format!("'{step}' failed"),
                };
                self.notices.push(format!(
                    "'{step}' failed, so its on_failure steps run. {}",
                    sentence(&message)
                ));
                self.position.failures.push(HandledFailure {
                    step,
                    error: message,
                });
            }
            // A branch's steps render in the scope around it, and its check picks its case.
            RegionKind::Branch { .. } | RegionKind::Case { .. } => {}
        }
    }

    /// Takes the case of the branch of `region` whose conditions hold first, reading what the
    /// steps before it gave, or its `else:` (`None`), and gives what it took as
    /// `<branch>.case`: the case's id, `else`, or empty when it has no `else:` (BRUK-173).
    fn take_case(&mut self, region: RegionId) -> Option<usize> {
        let graph = self.graph;
        let block = graph.region(region);
        let RegionKind::Branch { def, .. } = &block.kind else {
            return None;
        };
        let outputs = &self.position.scope().step_outputs;
        let taken = def
            .cases
            .iter()
            .position(|case| case.when.holds(|cond| condition_holds(cond, outputs)));
        let case = match taken {
            Some(index) => def.case_id(index),
            None if def.else_steps.is_some() => ELSE_CASE.to_owned(),
            None => String::new(),
        };
        let key = format!("{}.{BRANCH_CASE_OUTPUT}", def.id);
        // The loop the branch is in judges by it too.
        if graph.attempt_loop_around(block.parent).is_some()
            && let Some(attempt) = self.position.loops.last_mut()
        {
            attempt.outputs.insert(key.clone(), case.clone());
        }
        self.position.scope_mut().step_outputs.insert(key, case);
        taken
    }

    /// Comes out of `region`: a composite gives the scope around it its outputs, under its step's
    /// id, and its first as its `output`; a loop gives what its last step gave. Either is a step of
    /// the loop it is in, if it's in one, which failed when the move carries a failure out of it,
    /// whose failure the failure becomes. Coming out of an `on_failure:` handler, the failure it
    /// handled goes on outwards once it's done with `then: fail`; a failure of one of its steps
    /// goes on outwards with it, named beside it.
    fn leave(&mut self, region: RegionId) {
        let graph = self.graph;
        let block = graph.region(region);
        let mut capture = match &block.kind {
            RegionKind::Composite { step, composite } => {
                let inner = self
                    .position
                    .scopes
                    .pop()
                    .expect("a composite's steps have a scope of their own");
                let outer = self.position.scope_mut();
                let mut primary = String::new();
                for (name, expr) in &composite.outputs {
                    let rendered = inner.render(expr);
                    outer
                        .step_outputs
                        .insert(format!("{}.{name}", step.id), rendered.clone());
                    if primary.is_empty() {
                        primary = rendered;
                    }
                }
                outer
                    .step_outputs
                    .insert(format!("{}.output", step.id), primary.clone());
                LoopStepCapture {
                    output: primary,
                    ..LoopStepCapture::default()
                }
            }
            RegionKind::Loop { .. } => self
                .position
                .loops
                .pop()
                .map(|attempt| attempt.last)
                .unwrap_or_default(),
            // A failure in a case fails the branch: its `on_failure:` takes it, the attempt of the
            // loop it is in goes on past it, saying so, or it goes on outwards.
            RegionKind::Branch { def, .. } => {
                if let Some(failure) = self.failure.as_mut() {
                    failure.step.clone_from(&def.name);
                    failure.noted = true;
                }
                return;
            }
            RegionKind::Case { .. } => return,
            RegionKind::Handler { then, .. } => {
                let handled = self.position.failures.pop();
                self.failure = match (self.failure.take(), handled) {
                    (Some(failure), Some(handled)) => Some(Failure {
                        message: format!(
                            "{}; then its on_failure step '{}' failed too: {}",
                            handled.error, failure.step, failure.message
                        ),
                        step: handled.step,
                        error: None,
                        noted: true,
                    }),
                    (None, Some(handled)) if *then == HandlerThen::Fail => Some(Failure {
                        step: handled.step,
                        message: handled.error,
                        error: None,
                        noted: true,
                    }),
                    (failure, _) => failure,
                };
                return;
            }
        };
        let Some(id) = block.path.id() else {
            return;
        };
        if let Some(failure) = self.failure.as_mut() {
            if capture.exit_code == 0 {
                capture.exit_code = 1;
            }
            if capture.stderr.is_empty() {
                capture.stderr.clone_from(&failure.message);
            }
            failure.step = graph.handled_name(Handles::Region(region)).to_owned();
        }
        self.give_attempt(block.parent, id, capture);
    }

    /// Keeps what the step or block `id`, which just ended, gave in the attempt of the loop it is
    /// directly in, or in a branch directly in (`region` is the region it is directly in), if it
    /// is in one: what the loop's exit conditions read (a gate's `choice` among them), and what
    /// passes the attempt when it has none.
    fn give_attempt(&mut self, region: Option<RegionId>, id: &str, capture: LoopStepCapture) {
        let in_loop = self.graph.attempt_loop_around(region).is_some();
        let Some(attempt) = self.position.loops.last_mut().filter(|_| in_loop) else {
            return;
        };
        let status = if capture.exit_code == 0 {
            "ok"
        } else {
            "failed"
        };
        attempt.outputs.extend([
            (format!("{id}.exit_code"), capture.exit_code.to_string()),
            (format!("{id}.stdout"), capture.stdout.clone()),
            (format!("{id}.stderr"), capture.stderr.clone()),
            (format!("{id}.output"), capture.output.clone()),
            (format!("{id}.{STATUS_OUTPUT}"), status.to_owned()),
        ]);
        if let Some(choice) = &capture.choice {
            attempt
                .outputs
                .insert(format!("{id}.{GATE_CHOICE_OUTPUT}"), choice.clone());
        }
        attempt.last = capture;
    }

    /// Keeps the rest of what a step directly in a loop's attempt (as [`Self::give_attempt`] says)
    /// gave, `outputs`, for its exit conditions: a module step's own outputs, say (BRUK-173).
    fn give_attempt_outputs(
        &mut self,
        region: Option<RegionId>,
        outputs: &BTreeMap<String, String>,
    ) {
        let in_loop = self.graph.attempt_loop_around(region).is_some();
        if let Some(attempt) = self.position.loops.last_mut().filter(|_| in_loop) {
            for (key, value) in outputs {
                attempt
                    .outputs
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }

    /// Judges the attempt the loop of `region` is at, once its last step is done: by its exit
    /// conditions, or its last step's exit code; a loop of a fixed count passes at its last.
    fn judge(&mut self, region: RegionId) -> Judged {
        let lp = loop_def(self.graph, region);
        let max_attempts = lp.max_attempts.max(1);
        let Some(attempt) = self.position.loops.last_mut() else {
            return Judged::OutOfAttempts;
        };
        let passed = match lp.repeat {
            LoopRepeatMode::FixedCount => attempt.attempt >= max_attempts,
            LoopRepeatMode::UntilCheckPasses | LoopRepeatMode::ForEachItem => {
                if lp.exit_conditions.is_empty() {
                    attempt.last.exit_code == 0
                } else {
                    lp.exit_conditions
                        .iter()
                        .all(|cond| condition_holds(cond, &attempt.outputs))
                }
            }
        };
        let scope = self
            .position
            .scopes
            .last_mut()
            .expect("a position always has the workflow's own scope");
        if passed {
            scope.loop_attempt = None;
            scope.loop_previous.clear();
            Judged::Passed
        } else if attempt.attempt < max_attempts {
            let outputs = std::mem::take(&mut attempt.outputs);
            if lp.pass_previous_outputs {
                scope.loop_previous = outputs;
            }
            attempt.attempt += 1;
            scope.loop_attempt = Some(attempt.attempt);
            Judged::Again(attempt.attempt)
        } else {
            scope.loop_attempt = None;
            Judged::OutOfAttempts
        }
    }
}

/// The loop of `region`, as its step has it, less its steps and its `on_failure:`.
fn loop_def(graph: &WorkflowGraph, region: RegionId) -> &LoopNodeDef {
    match &graph.region(region).kind {
        RegionKind::Loop { def, .. } => def,
        _ => unreachable!("a loop's check is in its loop"),
    }
}

/// Why a run fails when its loop `lp` ran out of attempts without passing.
fn loop_exhausted(lp: &LoopNodeDef) -> RunnerError {
    RunnerError::Process(format!(
        "loop '{}' exhausted {} attempts",
        lp.name,
        lp.max_attempts.max(1)
    ))
}

/// What `err` says went wrong, without the "process execution failed" every process error's
/// message starts with.
fn process_failure(err: &RunnerError) -> String {
    match err {
        RunnerError::Process(reason) => reason.clone(),
        other => other.to_string(),
    }
}

/// `message` as a sentence of a notice: capitalised, with a full stop.
fn sentence(message: &str) -> String {
    let message = message.trim().trim_end_matches('.');
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn loop_capture(capture: StepOutputCapture) -> LoopStepCapture {
    let StepOutputCapture {
        exit_code,
        stdout,
        stderr,
        output,
    } = capture;
    LoopStepCapture {
        exit_code,
        stdout,
        stderr,
        output,
        choice: None,
    }
}

/// Whether the condition `cond`, a loop's exit condition or a branch's (BRUK-173), holds for what
/// the steps gave (`outputs`, as `<step>.<field>`): an attempt's steps, or those before a branch.
/// A step's `status` is `ok`, or `failed` once it failed, by its exit code where it isn't kept.
fn condition_holds(cond: &ConditionDef, outputs: &BTreeMap<String, String>) -> bool {
    let step = cond.step.trim();
    let field = cond.field.value();
    let read = |field: &str| outputs.get(&format!("{step}.{field}")).map(String::as_str);
    let status = || read("exit_code").map(|code| if code.trim() == "0" { "ok" } else { "failed" });
    let actual = match read(field) {
        Some(actual) => actual,
        None if field == STATUS_OUTPUT => status().unwrap_or(""),
        None => "",
    };
    let expected = cond.expected.trim();
    match cond.operator {
        ExitOperator::Equals => actual.trim() == expected,
        ExitOperator::NotEquals => actual.trim() != expected,
        ExitOperator::Contains => actual.contains(expected),
        ExitOperator::LessThan => actual
            .trim()
            .parse::<f64>()
            .ok()
            .zip(expected.parse::<f64>().ok())
            .is_some_and(|(a, b)| a < b),
    }
}

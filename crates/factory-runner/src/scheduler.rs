//! The scheduler that runs a workflow's graph (BRUK-169).
//!
//! A run is at positions in its workflow's graph ([`RunPosition`]), one at a time for now: the
//! step it runs next, with the template scopes that step renders in and the attempts of the loops
//! it is in. [`advance`] takes a position and how its step ended and gives where the run goes on
//! ([`Schedule`]): the steps to start, each at its new position, the loop attempts that begin on
//! the way, or how the run ends. It follows the graph's edges: a step's way on, a loop's check
//! passing, starting another attempt or running out (to its fallback step, its gate, or on), and
//! the run's end. Coming out of a composite gives its outputs to the scope around it, and a step or
//! block directly in a loop gives the attempt what its exit conditions read. A step that fails
//! fails the run, through the fallback steps it is in, each of which says what its loop did.
//!
//! It runs no step and sends nothing, so it is tested on its own (`scheduler/tests.rs`). The
//! runner (`lib.rs`) keeps a run's positions on the run's thread, starts each step through the step
//! code, waits before a loop's next attempt, and holds the run before a step that can't run.

use std::collections::BTreeMap;

use factory_types::{ExitField, ExitOperator, LoopRepeatMode};
use factory_workflows::{
    definitions::{LoopExitConditionDef, LoopNodeDef},
    graph::{EdgeKind, EdgeTarget, NodeId, NodeKind, RegionId, RegionKind, RunEnd, WorkflowGraph},
    node_path::NodePath,
    run_hold::{LoopAttempt, LoopStepCapture, RunPosition},
    step_context::TemplateContext,
};

use crate::RunnerError;
use crate::steps::StepOutputCapture;

#[cfg(test)]
mod tests;

/// How the step at a position ended, as the scheduler takes it. A step that stopped or held the
/// run doesn't come here: the run stops, or keeps its positions to go on from.
#[derive(Debug)]
pub(crate) enum StepEnd {
    /// It ran to its end (a step directly in a loop that failed included: the loop judges its
    /// attempt): how it went, and what the steps after it read, as `<step>.<field>`.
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
}

impl Schedule {
    fn ended(attempts: Vec<AttemptStart>, end: Ending) -> Self {
        Self {
            attempts,
            start: Vec::new(),
            end: Some(end),
        }
    }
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
    Failed {
        error: RunnerError,
        /// The fallback steps that ran, or that the failure was in, innermost first, each with
        /// what the transcript of the last step the run started says of it.
        fallbacks: Vec<FallbackRan>,
    },
}

/// A loop's fallback step that ran, after which the run fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FallbackRan {
    /// The loop's id.
    pub(crate) loop_id: String,
    /// The fallback step's id.
    pub(crate) step_id: String,
    /// Why the fallback step failed, when it did.
    pub(crate) failure: Option<String>,
    /// What the transcript of the last step the run started says: that the loop ran out of
    /// attempts and its fallback step ran, how that went, and that the run stops there.
    pub(crate) notice: String,
}

/// Where a run of `graph` starts, rendering with `template` (its inputs): at its first step, or
/// at its end when it has none.
pub(crate) fn start(graph: &WorkflowGraph, template: TemplateContext) -> Schedule {
    let position = RunPosition {
        node: NodePath::new(),
        scopes: vec![template],
        loops: Vec::new(),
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
        let composites = around
            .iter()
            .filter(|&&region| matches!(graph.region(region).kind, RegionKind::Composite { .. }))
            .count();
        if position.scopes.len() != composites + 1
            || position.loops.len() != around.len() - composites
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
    })
}

/// Where a run of `graph` goes on once the step at `position` ended as `end` says.
pub(crate) fn advance(graph: &WorkflowGraph, position: RunPosition, end: StepEnd) -> Schedule {
    let Some(node) = graph.node_at(&position.node) else {
        let error = RunnerError::Resume(format!(
            "it was at '{}', a step its workflow doesn't have",
            position.node
        ));
        return Mover::new(graph, position).end(Ending::Failed {
            error,
            fallbacks: Vec::new(),
        });
    };
    let mut mover = Mover::new(graph, position);
    match end {
        StepEnd::Failed(error) => mover.fail(node, error),
        StepEnd::Done { capture, outputs } => {
            mover.position.scope_mut().step_outputs.extend(outputs);
            let graph_node = graph.node(node);
            if let Some(step) = graph_node.step() {
                mover.give_attempt(graph_node.region, step.id(), loop_capture(capture));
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

/// One move of a run's position through the graph, with the loop attempts it begins on the way.
struct Mover<'g> {
    graph: &'g WorkflowGraph,
    position: RunPosition,
    attempts: Vec<AttemptStart>,
}

impl<'g> Mover<'g> {
    fn new(graph: &'g WorkflowGraph, position: RunPosition) -> Self {
        Self {
            graph,
            position,
            attempts: Vec::new(),
        }
    }

    fn end(self, end: Ending) -> Schedule {
        Schedule::ended(self.attempts, end)
    }

    /// Moves the position from `from` (outside the graph when `None`) along an edge to `to`,
    /// leaving and entering blocks on the way, and on from each loop check it comes to, until it
    /// is at a step to start or at the run's end.
    fn go(mut self, mut from: Option<NodeId>, mut to: EdgeTarget) -> Schedule {
        let graph = self.graph;
        loop {
            let target = match to {
                EdgeTarget::Node(target) => target,
                EdgeTarget::End(RunEnd::Succeeded) => return self.end(Ending::Succeeded),
                EdgeTarget::End(RunEnd::Failed) => return self.fallback_done(from),
            };
            let left = from.map_or_else(Vec::new, |from| graph.regions_around(from));
            let entered = graph.regions_around(target);
            let common = left
                .iter()
                .zip(&entered)
                .take_while(|(left, entered)| left == entered)
                .count();
            for &region in left[common..].iter().rev() {
                self.leave(region);
            }
            for &region in &entered[common..] {
                self.enter(region);
            }
            let node = graph.node(target);
            self.position.node = node.path.clone();
            let NodeKind::LoopCheck(region) = node.kind else {
                return Schedule {
                    attempts: self.attempts,
                    start: vec![Start {
                        node: target,
                        position: self.position,
                    }],
                    end: None,
                };
            };
            let edge = |kind: EdgeKind| {
                graph
                    .edges_from(target)
                    .find(|edge| edge.kind == kind)
                    .map(|edge| edge.to)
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
                Judged::OutOfAttempts => match edge(EdgeKind::Failure) {
                    Some(to) => to,
                    None => {
                        let error = loop_exhausted(loop_def(graph, region));
                        return self.fail(target, error);
                    }
                },
            };
        }
    }

    /// Goes into `region`: a composite's steps render in a scope of their own, with its inputs as
    /// its step gives them and what the steps before it gave; a loop starts its first attempt.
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
        }
    }

    /// Comes out of `region`: a composite gives the scope around it its outputs, under its step's
    /// id, and its first as its `output`; a loop gives what its last step gave. Either is a step of
    /// the loop it is in, if it's in one.
    fn leave(&mut self, region: RegionId) {
        let graph = self.graph;
        let block = graph.region(region);
        let capture = match &block.kind {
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
        };
        if let Some(id) = block.path.id() {
            self.give_attempt(block.parent, id, capture);
        }
    }

    /// Keeps what the step or block `id`, which just ended, gave in the attempt of the loop it is
    /// directly in (`region`), if it is in one: what the loop's exit conditions read, and what
    /// passes the attempt when it has none.
    fn give_attempt(&mut self, region: Option<RegionId>, id: &str, capture: LoopStepCapture) {
        let graph = self.graph;
        let in_loop = region
            .is_some_and(|region| matches!(graph.region(region).kind, RegionKind::Loop { .. }));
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
            (format!("{id}.status"), status.to_owned()),
        ]);
        attempt.last = capture;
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
                        .all(|cond| exit_condition_holds(cond, &attempt.outputs))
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

    /// Fails the run at `node` with `error`. In a loop's fallback step, the failure is the
    /// fallback step's, and the run fails with the loop's reason beside it, saying so in the last
    /// step's transcript; and so on out, for fallback steps in fallback steps.
    fn fail(self, node: NodeId, error: RunnerError) -> Schedule {
        let loops = self.graph.fallback_loops(node);
        let mut fallbacks = Vec::new();
        let error = self.fail_through(node, &loops, error, &mut fallbacks);
        self.end(Ending::Failed { error, fallbacks })
    }

    /// Ends the run once the fallback step `from` is the last of is done: it fails with its loop's
    /// reason, as a failure of the fallback steps around that one.
    fn fallback_done(self, from: Option<NodeId>) -> Schedule {
        let Some(from) = from else {
            return self.end(Ending::Failed {
                error: RunnerError::Process("the run failed".to_owned()),
                fallbacks: Vec::new(),
            });
        };
        let loops = self.graph.fallback_loops(from);
        let Some((&ran, outer)) = loops.split_first() else {
            // Only a loop's fallback step leads to a failed end.
            return self.end(Ending::Failed {
                error: RunnerError::Process("the run failed".to_owned()),
                fallbacks: Vec::new(),
            });
        };
        let lp = loop_def(self.graph, ran);
        let (step_id, step_name) = fallback_step(self.graph, from, ran);
        let mut fallbacks = vec![FallbackRan {
            loop_id: lp.id.clone(),
            step_id,
            failure: None,
            notice: format!("{}. The run stops here, failed.", ran_out(lp, &step_name)),
        }];
        let error = self.fail_through(from, outer, loop_exhausted(lp), &mut fallbacks);
        self.end(Ending::Failed { error, fallbacks })
    }

    /// `error`, a failure at `node`, as the failure of each loop's fallback step in `loops`
    /// (innermost first) that it is in, noting each in `fallbacks`.
    fn fail_through(
        &self,
        node: NodeId,
        loops: &[RegionId],
        mut error: RunnerError,
        fallbacks: &mut Vec<FallbackRan>,
    ) -> RunnerError {
        for &region in loops {
            let lp = loop_def(self.graph, region);
            let max_attempts = lp.max_attempts.max(1);
            let (step_id, step_name) = fallback_step(self.graph, node, region);
            let reason = process_failure(&error);
            fallbacks.push(FallbackRan {
                loop_id: lp.id.clone(),
                step_id,
                failure: Some(reason.clone()),
                notice: format!(
                    "{}, and it failed: {reason}. The run stops here, failed.",
                    ran_out(lp, &step_name)
                ),
            });
            error = RunnerError::Process(format!(
                "loop '{}' exhausted {max_attempts} attempts; its fallback step '{step_name}' \
                 failed: {reason}",
                lp.name
            ));
        }
        error
    }
}

/// The loop of `region`, as its step has it, less its steps and fallback step.
fn loop_def(graph: &WorkflowGraph, region: RegionId) -> &LoopNodeDef {
    match &graph.region(region).kind {
        RegionKind::Loop { def, .. } => def,
        RegionKind::Composite { .. } => unreachable!("a loop's check is in its loop"),
    }
}

/// The id and name of the step or block directly in the loop of `region` that `node` is, or is
/// in: for a node in the loop's fallback step, the fallback step as the workflow has it.
fn fallback_step(graph: &WorkflowGraph, node: NodeId, region: RegionId) -> (String, String) {
    let at = graph.node(node);
    if at.region == Some(region) {
        return at
            .step()
            .map(|step| (step.id().to_owned(), step.name().to_owned()))
            .unwrap_or_default();
    }
    let mut inside = at.region;
    while let Some(id) = inside {
        let block = graph.region(id);
        if block.parent == Some(region) {
            return match &block.kind {
                RegionKind::Composite { step, .. } => (step.id.clone(), step.name.clone()),
                RegionKind::Loop { def, .. } => (def.id.clone(), def.name.clone()),
            };
        }
        inside = block.parent;
    }
    (String::new(), String::new())
}

/// `"'Fix' ran out of its 2 attempts, so its fallback step 'Report failure' ran"`.
fn ran_out(lp: &LoopNodeDef, step_name: &str) -> String {
    let max_attempts = lp.max_attempts.max(1);
    format!(
        "'{}' ran out of its {max_attempts} attempt{}, so its fallback step '{step_name}' ran",
        lp.name,
        if max_attempts == 1 { "" } else { "s" },
    )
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
    }
}

/// Whether the exit condition `cond` holds for what an attempt's steps gave (`outputs`).
fn exit_condition_holds(cond: &LoopExitConditionDef, outputs: &BTreeMap<String, String>) -> bool {
    let field = match cond.field {
        ExitField::ExitCode => "exit_code",
        ExitField::Stdout => "stdout",
        ExitField::Stderr => "stderr",
        ExitField::Status => "status",
    };
    let actual = outputs
        .get(&format!("{}.{field}", cond.step))
        .map(String::as_str)
        .unwrap_or("");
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

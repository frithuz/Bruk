//! The scheduler that runs a workflow's graph (BRUK-169).
//!
//! A run is at positions in its workflow's graph ([`RunPosition`]): each the step it runs next,
//! with the template scopes that step renders in and the attempts of the loops it is in. A run has
//! several once it comes to a parallel block (BRUK-175), one for each lane. [`advance`] takes a
//! position and how its step ended and gives where the run goes on ([`Schedule`]): the steps to
//! start, each at its new position, the lanes that ended, the loop attempts that begin on the way,
//! or how the run ends. It follows the graph's edges: a step's way on, a loop's check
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
//! A step that can run again ([`StepEnd::Retryable`]: a shell command or
//! Comment on issue step) fails with where the run was as it started, its run-view row included
//! (BRUK-250). That place goes with its failure through the `on_failure:` handlers it goes to, and
//! a run that fails with it ends [`Ending::FailedAt`] there, for Retry Step to run the step again.
//! A loop's attempt that goes on past it, a lane that ends with it, a handler that goes on with
//! `then: continue`, or an `on_merge_conflict:` or `pick:` step's failure drops it.
//!
//! A parallel block's fork gives a position for each of its lanes. A lane that ends, done or
//! failed, waits at the block's join ([`RunPosition::lane_end`]); [`settle`] says, from the lanes
//! that ended, which of the block's other lanes the runner stops (under `on_lane_failure: cancel`
//! once one fails, under `join: first` once one succeeds), and once every lane has ended, joins
//! them into one position, which gives what the block gives and goes on after the block or along
//! its failure edge. When the kept lanes' changes conflict, a block with an `on_merge_conflict:`
//! handler (BRUK-177) goes on to its steps, which keep the conflict in the run's position while they
//! run; once they're done, the run comes back to the block's join, and the runner checks whether
//! any conflict is left ([`Schedule::checked`]). A block without one holds the run at its join.
//! A `join: pick` block (BRUK-178) keeps no lane's changes as its lanes join: it goes on to its
//! `pick:` steps, which keep the lanes that succeeded in the run's position while they run. Once
//! they're done, the run comes back to the block's join with the lane they named, and the runner
//! brings that lane's changes in ([`Schedule::picked`], [`past_pick`]).
//!
//! It runs no step and sends nothing, so it is tested on its own (`scheduler/tests.rs`). The
//! runner (`lib.rs`) keeps a run's positions on the run's thread, starts each step through the step
//! code, waits before a loop's next attempt, and holds the run before a step that can't run.

use std::collections::BTreeMap;

use factory_types::{ExitOperator, LoopRepeatMode};
use factory_workflows::{
    definitions::{
        CaseWhen, ConditionDef, ELSE_CASE, JoinMode, LaneFailure, LoopNodeDef, ParallelNodeDef,
        WorkflowNodeDef,
    },
    graph::{
        BRANCH_CASE_OUTPUT, CONFLICTS_OUTPUT, EdgeKind, EdgeTarget, GATE_CHOICE_OUTPUT,
        HandlerThen, Handles, LANES_OUTPUT, NodeId, NodeKind, PICKED_OUTPUT, RegionId, RegionKind,
        RunEnd, STATUS_OUTPUT, WorkflowGraph,
    },
    node_path::NodePath,
    run_hold::{
        HandledFailure, LaneEnd, LanePick, LaneStatus, LoopAttempt, LoopStepCapture, MergeConflict,
        RunPosition,
    },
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
    /// It failed, and it is a step that can run again (BRUK-250), in run-view row `row`: should
    /// the run fail with its failure, it ends where the step was as it started
    /// ([`Ending::FailedAt`]), for Retry Step to run it again in the same row.
    Retryable { error: RunnerError, row: usize },
}

/// Where a run goes on from, as the scheduler gives it.
#[derive(Debug, Default)]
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
    /// The lanes of parallel blocks that ended on the way (BRUK-175), each at its block's join
    /// ([`RunPosition::lane_end`]), for [`settle`].
    pub(crate) ended: Vec<RunPosition>,
    /// The joins of parallel blocks whose `on_merge_conflict:` steps are done (BRUK-177), each a
    /// position with the conflict they resolved ([`RunPosition::conflict`]): the runner checks its
    /// files, and the run goes on after the block once no conflict is left ([`past_conflict`]), or
    /// is held there.
    pub(crate) checked: Vec<RunPosition>,
    /// The joins of `join: pick` parallel blocks whose `pick:` steps are done (BRUK-178), each with
    /// the lane they named: the runner brings that lane's changes in, and the run goes on after the
    /// block ([`past_pick`]).
    pub(crate) picked: Vec<Picked>,
}

/// A `join: pick` parallel block's join the run came back to from its `pick:` steps (BRUK-178).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Picked {
    /// The run's position at the join, which gives the lane as `<block>.picked`.
    pub(crate) position: RunPosition,
    /// What its `pick:` steps chose between.
    pub(crate) pick: LanePick,
    /// The lane they named, one of `pick`'s.
    pub(crate) lane: String,
}

impl Schedule {
    /// Adds what `other` says to what this says: another lane's way on from the same fork.
    fn absorb(&mut self, other: Schedule) {
        self.attempts.extend(other.attempts);
        self.start.extend(other.start);
        self.notices.extend(other.notices);
        self.skipped.extend(other.skipped);
        self.ended.extend(other.ended);
        self.checked.extend(other.checked);
        self.picked.extend(other.picked);
        if self.end.is_none() {
            self.end = other.end;
        }
    }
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
    /// It fails with the failure of a step that can run again (BRUK-250): where the run was as
    /// that step started, its run-view row in [`RunPosition::step_index`], for Retry Step.
    FailedAt(RunnerError, Box<RunPosition>),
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
    /// For the failure of a step that can run again (BRUK-250): where the run was as it started,
    /// with its run-view row, for Retry Step should the run fail with it.
    retry: Option<Box<RunPosition>>,
}

impl Failure {
    fn new(step: &str, error: RunnerError) -> Self {
        Self {
            step: step.to_owned(),
            message: process_failure(&error),
            error: Some(error),
            noted: true,
            retry: None,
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
        step_index: None,
        last_output: String::new(),
        lane_end: None,
        copies: Vec::new(),
        conflict: None,
        resolving: Vec::new(),
        picking: Vec::new(),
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
    let mut ended = Vec::new();
    for position in positions {
        // A lane that had ended waits at its block's join again (BRUK-175).
        if let Some(lane_end) = &position.lane_end {
            let block =
                graph
                    .node_at(&position.node)
                    .and_then(|node| match graph.node(node).kind {
                        NodeKind::Fork(block) => Some(block),
                        _ => None,
                    });
            match block.and_then(|block| graph.parallel_def(block)) {
                Some(def) if def.lane_index(&lane_end.lane).is_some() => {
                    ended.push(position);
                    continue;
                }
                _ => {
                    return Err(format!(
                        "it had a lane '{}' of '{}', which its workflow no longer has",
                        lane_end.lane, position.node
                    ));
                }
            }
        }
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
        let conflict_handlers = count(|kind| matches!(kind, RegionKind::ConflictHandler));
        let pick_handlers = count(|kind| matches!(kind, RegionKind::PickHandler));
        if position.scopes.len() != composites + 1
            || position.loops.len() != loops
            || position.failures.len() != handlers
            || position.resolving.len() != conflict_handlers
            || position.picking.len() != pick_handlers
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
        ended,
        checked: Vec::new(),
        picked: Vec::new(),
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
    let failed = |mut mover: Mover<'_>, error: RunnerError, retry: Option<Box<RunPosition>>| {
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
        mover.position.last_output = process_failure(&error);
        let failure = Failure {
            retry,
            ..Failure::new(name, error)
        };
        mover.fail(node, failure)
    };
    match end {
        StepEnd::Failed(error) => failed(mover, error, None),
        // A step that can run again fails with where the run was as it started (BRUK-250).
        StepEnd::Retryable { error, row } => {
            let at = RunPosition {
                step_index: Some(row),
                ..mover.position.clone()
            };
            failed(mover, error, Some(Box::new(at)))
        }
        StepEnd::Done { capture, outputs } => {
            // What a person picked at a gate (BRUK-171) is for its loop's exit conditions too, as
            // is everything else the step gives, a module step's own outputs included (BRUK-173).
            let choice = outputs.get(&format!("{id}.{GATE_CHOICE_OUTPUT}")).cloned();
            let exit_code = capture.exit_code;
            mover.position.last_output.clone_from(&capture.output);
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

/// What [`settle`] found the runner has to do about the run's parallel blocks (BRUK-175).
#[derive(Debug, Default)]
pub(crate) struct Settled {
    /// The running steps to stop, as their lanes are stopped: under `on_lane_failure: cancel`
    /// another lane of their block failed, under `join: first` another succeeded. How each ends
    /// is past caring: its lane has ended, stopped (see [`in_stopped_lane`]).
    pub(crate) stop: Vec<NodeId>,
    /// Steps with a reserved run-view index that were held when their lane stopped on resume.
    pub(crate) stopped_waiting: Vec<(usize, NodeId)>,
    /// Where the run goes on from each block whose lanes have all ended, joined, in order: the
    /// loop attempts that begin, what the run says, the steps it skips, how it ends, if it does,
    /// and the joins it comes back to from `on_merge_conflict:` steps (BRUK-177), for the runner to
    /// check. The steps it starts are among the run's steps waiting to start already, and the lanes
    /// it ends among those that ended.
    pub(crate) joined: Vec<Schedule>,
    /// The joins of the blocks whose kept lanes' changes conflicted (BRUK-176), each a position
    /// with its conflict ([`RunPosition::conflict`]): the run is held there, and goes on after the
    /// block once no conflict is left ([`past_conflict`]).
    pub(crate) held: Vec<RunPosition>,
}

/// What the runner did with the changes of a parallel block's lanes as they joined (BRUK-176), for
/// [`settle`] to give with the block.
#[derive(Debug, Default)]
pub(crate) struct LaneMerge {
    /// What each lane changed, in lane order, as `lanes.<lane>.changes` says it: `no files
    /// changed` for a lane that only read. Missing for a lane, it says that.
    pub(crate) changes: Vec<String>,
    /// Each lane's whole diff from where the block started, in lane order: empty for a lane that
    /// changed nothing.
    pub(crate) diffs: Vec<String>,
    /// The kept lanes' changes conflict: the run is held at the block's join.
    pub(crate) conflict: Option<MergeConflict>,
    /// Bringing the kept lanes' changes in failed: the block fails, saying why.
    pub(crate) error: Option<String>,
}

/// What brings the changes of a block's lanes in as they join (BRUK-176): given the block, its
/// lanes' ends (in the order the block lists them) and the places of the lanes whose changes it
/// keeps, it says what each lane changed and how bringing them in went.
pub(crate) type Merge<'m> = dyn FnMut(RegionId, &[RunPosition], &[usize]) -> LaneMerge + 'm;

/// Settles the run's parallel blocks once lanes of them ended (BRUK-175). `ended` holds the lanes
/// that ended, each waiting at its block's join, `waiting` the steps the run starts next, and
/// `running` the steps that run. `merge` brings in the changes of a block's kept lanes as it
/// joins (BRUK-176): under `join: all` every lane's, once every lane succeeded; under `join:
/// first` the lane that succeeded first; none from a block that failed, nor from one under `join:
/// pick`, whose `pick:` steps choose the lane whose changes the runner brings in once they're done
/// (BRUK-178).
///
/// A lane another lane's end stops (under `on_lane_failure: cancel` one failed, under `join:
/// first` one succeeded) starts no more steps: those waiting are dropped, and the lanes of the
/// blocks in it that ended with them. Its running steps are for the runner to stop, and once none
/// runs, it has ended, stopped. Once every lane of a block has ended, they join into one position,
/// which gives what the block gives and goes on after the block, or, when the block failed, along
/// its failure edge.
pub(crate) fn settle(
    graph: &WorkflowGraph,
    ended: &mut Vec<RunPosition>,
    waiting: &mut Vec<Start>,
    running: &[NodeId],
    merge: &mut Merge<'_>,
) -> Settled {
    let mut settled = Settled::default();
    loop {
        let mut changed = false;
        for block in ended_blocks(graph, ended) {
            let def = parallel_def(graph, block);
            if !stops_lanes(def, &lane_ends(graph, ended, block)) {
                continue;
            }
            for (lane, lane_def) in def.lanes.iter().enumerate() {
                if lane_end_of(graph, ended, block, lane).is_some() {
                    continue;
                }
                let inside = |node: NodeId| graph.lane_of(node, block) == Some(lane);
                waiting.retain(|start| {
                    let stopped = inside(start.node);
                    if stopped && let Some(index) = start.position.step_index {
                        settled.stopped_waiting.push((index, start.node));
                    }
                    !stopped
                });
                let before = ended.len();
                ended.retain(|position| {
                    ended_block(graph, position).is_none_or(|of| {
                        graph
                            .fork_and_join(of)
                            .is_none_or(|(fork, _)| !inside(fork))
                    })
                });
                changed |= ended.len() != before;
                let busy: Vec<NodeId> = running
                    .iter()
                    .copied()
                    .filter(|&node| inside(node))
                    .collect();
                if busy.is_empty() {
                    let mut stopped = lane_ends(graph, ended, block)
                        .first()
                        .map(|(_, position)| (*position).clone())
                        .expect("a block that stops its lanes has a lane that ended");
                    // Only enclosing copies are shared with the lane we cloned.
                    let block_path = &graph.region(block).path;
                    stopped.copies.retain(|copy| &copy.block != block_path);
                    stopped.last_output.clear();
                    stopped.step_index = None;
                    stopped.lane_end = Some(LaneEnd {
                        lane: lane_def.id.clone(),
                        status: LaneStatus::Stopped,
                        error: String::new(),
                    });
                    ended.push(stopped);
                    changed = true;
                } else {
                    for node in busy {
                        if !settled.stop.contains(&node) {
                            settled.stop.push(node);
                        }
                    }
                }
            }
        }
        // One block joins at a time: what it gives may end a lane of the block it is in.
        let ready = ended_blocks(graph, ended).into_iter().find(|&block| {
            (0..parallel_def(graph, block).lanes.len())
                .all(|lane| lane_end_of(graph, ended, block, lane).is_some())
        });
        if let Some(block) = ready {
            let kept = kept_lanes(graph, ended, block);
            let lanes: Vec<RunPosition> = (0..parallel_def(graph, block).lanes.len())
                .map(|lane| {
                    let at = lane_end_of(graph, ended, block, lane).expect("every lane has ended");
                    ended.remove(at)
                })
                .collect();
            let merged = merge(block, &lanes, &kept);
            match join(graph, block, lanes, merged) {
                Joined::On(mut schedule) => {
                    waiting.append(&mut schedule.start);
                    ended.append(&mut schedule.ended);
                    settled.joined.push(schedule);
                }
                Joined::Held(position) => settled.held.push(position),
            }
            changed = true;
        }
        if !changed {
            return settled;
        }
    }
}

/// The places of the lanes of the block of `block` whose changes its join keeps (BRUK-176), all of
/// whose lanes have ended (`ended`, in the order they ended): under `join: all`, every lane, once
/// every lane succeeded; under `join: first`, the lane that succeeded first; else none, as under
/// `join: pick` (BRUK-178), whose `pick:` steps choose the lane to keep once the lanes join.
fn kept_lanes(graph: &WorkflowGraph, ended: &[RunPosition], block: RegionId) -> Vec<usize> {
    let def = parallel_def(graph, block);
    let ends = lane_ends(graph, ended, block);
    let ok = |position: &RunPosition| {
        position
            .lane_end
            .as_ref()
            .is_some_and(|end| end.status == LaneStatus::Ok)
    };
    match def.join {
        JoinMode::All if ends.iter().all(|(_, position)| ok(position)) => {
            (0..def.lanes.len()).collect()
        }
        JoinMode::All => Vec::new(),
        JoinMode::First => ends
            .iter()
            .find(|(_, position)| ok(position))
            .map(|(lane, _)| vec![*lane])
            .unwrap_or_default(),
        JoinMode::Pick => Vec::new(),
    }
}

/// Where the run goes on from the join of a parallel block it was held at (`position`), as the
/// block's lanes' changes conflicted (BRUK-176), once no conflict is left: after the block, which
/// gives `status` `ok` now.
pub(crate) fn past_conflict(graph: &WorkflowGraph, mut position: RunPosition) -> Schedule {
    let block = graph
        .node_at(&position.node)
        .and_then(|node| match graph.node(node).kind {
            NodeKind::Fork(block) | NodeKind::Join(block) => Some(block),
            _ => None,
        });
    let Some((block, (_, join))) =
        block.and_then(|block| Some((block, graph.fork_and_join(block)?)))
    else {
        let error = RunnerError::Resume(format!(
            "it was held at '{}', a parallel block its workflow no longer has",
            position.node
        ));
        return Mover::new(graph, position).end(Ending::Failed(error));
    };
    let id = &parallel_def(graph, block).id;
    position.conflict = None;
    position
        .scope_mut()
        .step_outputs
        .insert(format!("{id}.{STATUS_OUTPUT}"), "ok".to_owned());
    position.node = graph.node(join).path.clone();
    let next = graph
        .edges_from(join)
        .find(|edge| edge.kind == EdgeKind::Next)
        .map_or(EdgeTarget::End(RunEnd::Succeeded), |edge| edge.to);
    Mover::new(graph, position).go(Some(join), next)
}

/// Where the run goes on from the join of a `join: pick` parallel block (`position`) once the
/// runner brought in the changes of the lane its `pick:` steps named (BRUK-178): after the block,
/// which gives `status` `ok`; or, when it couldn't (`error` says why), along the join's failure
/// edge, the block giving `status` `failed`.
pub(crate) fn past_pick(
    graph: &WorkflowGraph,
    mut position: RunPosition,
    error: Option<String>,
) -> Schedule {
    let Some(error) = error else {
        return past_conflict(graph, position);
    };
    let joined = graph
        .node_at(&position.node)
        .and_then(|node| match graph.node(node).kind {
            NodeKind::Fork(block) | NodeKind::Join(block) => Some(block),
            _ => None,
        })
        .and_then(|block| Some((graph.parallel_def(block)?, graph.fork_and_join(block)?)));
    let Some((def, (_, join))) = joined else {
        let error = RunnerError::Resume(format!(
            "it was at '{}', a parallel block its workflow no longer has",
            position.node
        ));
        return Mover::new(graph, position).end(Ending::Failed(error));
    };
    position
        .scope_mut()
        .step_outputs
        .insert(format!("{}.{STATUS_OUTPUT}", def.id), "failed".to_owned());
    position.node = graph.node(join).path.clone();
    let message = format!(
        "parallel block '{}' couldn't bring in the changes of the lane it picked: {error}",
        def.name
    );
    Mover::new(graph, position).fail(join, Failure::new(&def.name, RunnerError::Handled(message)))
}

/// How a parallel block's lanes joined.
enum Joined {
    /// Into one position, which goes on as the schedule says.
    On(Schedule),
    /// Into one position held at the block's join, as the kept lanes' changes conflicted
    /// (BRUK-176).
    Held(RunPosition),
}

/// Whether `node` is in a lane of a parallel block that another lane's end stops (BRUK-175), given
/// the lanes that ended (`ended`): a step there that ends is done with.
pub(crate) fn in_stopped_lane(graph: &WorkflowGraph, ended: &[RunPosition], node: NodeId) -> bool {
    graph.lanes_around(node).into_iter().any(|(block, lane)| {
        let ends = lane_ends(graph, ended, block);
        stops_lanes(parallel_def(graph, block), &ends)
            && lane_end_of(graph, ended, block, lane).is_none_or(|at| {
                ended[at]
                    .lane_end
                    .as_ref()
                    .is_some_and(|end| end.status == LaneStatus::Stopped)
            })
    })
}

/// The parallel block of `region`.
fn parallel_def(graph: &WorkflowGraph, region: RegionId) -> &ParallelNodeDef {
    graph
        .parallel_def(region)
        .expect("a fork or join is a parallel block's")
}

/// The parallel block whose lane `position` is the end of, if it is a lane's end.
fn ended_block(graph: &WorkflowGraph, position: &RunPosition) -> Option<RegionId> {
    position.lane_end.as_ref()?;
    match graph.node(graph.node_at(&position.node)?).kind {
        NodeKind::Fork(block) | NodeKind::Join(block) => Some(block),
        _ => None,
    }
}

/// The parallel blocks lanes in `ended` are of, in the order they ended.
fn ended_blocks(graph: &WorkflowGraph, ended: &[RunPosition]) -> Vec<RegionId> {
    let mut blocks = Vec::new();
    for block in ended
        .iter()
        .filter_map(|position| ended_block(graph, position))
    {
        if !blocks.contains(&block) {
            blocks.push(block);
        }
    }
    blocks
}

/// The lanes of the block of `block` that ended, as `ended` has them, each with its place.
fn lane_ends<'e>(
    graph: &WorkflowGraph,
    ended: &'e [RunPosition],
    block: RegionId,
) -> Vec<(usize, &'e RunPosition)> {
    let def = parallel_def(graph, block);
    ended
        .iter()
        .filter(|position| ended_block(graph, position) == Some(block))
        .filter_map(|position| {
            let lane = def.lane_index(&position.lane_end.as_ref()?.lane)?;
            Some((lane, position))
        })
        .collect()
}

/// Where in `ended` the end of the lane of place `lane` of the block of `block` is, if it ended.
fn lane_end_of(
    graph: &WorkflowGraph,
    ended: &[RunPosition],
    block: RegionId,
    lane: usize,
) -> Option<usize> {
    let id = &parallel_def(graph, block).lanes.get(lane)?.id;
    ended.iter().position(|position| {
        ended_block(graph, position) == Some(block)
            && position
                .lane_end
                .as_ref()
                .is_some_and(|end| &end.lane == id)
    })
}

/// Whether the lanes of `def` that ended (`ends`) stop its others: under `join: all` with
/// `on_lane_failure: cancel`, one failed; under `join: first`, one is done. Under `join: pick`
/// (BRUK-178) every lane runs to its end.
fn stops_lanes(def: &ParallelNodeDef, ends: &[(usize, &RunPosition)]) -> bool {
    let any = |status: LaneStatus| {
        ends.iter().any(|(_, position)| {
            position
                .lane_end
                .as_ref()
                .is_some_and(|end| end.status == status)
        })
    };
    match def.join {
        JoinMode::All => def.lane_failure() == LaneFailure::Cancel && any(LaneStatus::Failed),
        JoinMode::First => any(LaneStatus::Ok),
        JoinMode::Pick => false,
    }
}

/// Joins the lanes of the parallel block of `block`, which have all ended (`lanes`, in the
/// order the block lists them), into one position (BRUK-175). It renders with what every lane's
/// steps gave, and the block gives `status`, `lanes` (a line for each lane, with what it changed
/// and what its last step gave beneath it), and each lane's `status`, `output`, `changes` and
/// `diff`, as `merged` says what the lanes changed (BRUK-176), and `conflicts` and
/// `conflicts.files`, the files its kept lanes' changes conflict in (BRUK-177), empty when none
/// do. A block whose lanes all succeeded under `join: all`, or one did under `join: first`, goes
/// on after itself; when its kept lanes' changes conflict (its `status` `merge_conflict`), it goes
/// on to its `on_merge_conflict:` steps, carrying the conflict, or without them is held at its
/// join. One of whose lanes succeeded under `join: pick` (BRUK-178) goes on to its `pick:` steps,
/// carrying the lanes that succeeded, with their copies, for them to choose between; it gives
/// `picked`, empty until they do. Any other fails, as does one whose lanes' changes couldn't be
/// brought in. The position leaves the block's lanes' copies behind.
fn join(
    graph: &WorkflowGraph,
    block: RegionId,
    lanes: Vec<RunPosition>,
    merged: LaneMerge,
) -> Joined {
    let def = parallel_def(graph, block);
    let (_, join) = graph
        .fork_and_join(block)
        .expect("a parallel block has a fork and a join");
    let status = |position: &RunPosition| {
        position
            .lane_end
            .as_ref()
            .map_or(LaneStatus::Stopped, |end| end.status)
    };
    let mut base = lanes
        .iter()
        .find(|position| status(position) != LaneStatus::Stopped)
        .or(lanes.first())
        .cloned()
        .expect("a parallel block has at least one lane");
    let block_path = &graph.region(block).path;
    base.copies.retain(|copy| &copy.block != block_path);
    for position in &lanes {
        if let Some(scope) = position.scopes.last() {
            base.scope_mut().step_outputs.extend(
                scope
                    .step_outputs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
        }
    }
    let id = &def.id;
    let mut text = Vec::new();
    let mut failed = Vec::new();
    let outputs = &mut base.scope_mut().step_outputs;
    for (at, (lane, position)) in def.lanes.iter().zip(&lanes).enumerate() {
        let status = status(position);
        let error = position
            .lane_end
            .as_ref()
            .map_or("", |end| end.error.as_str());
        let changes = merged
            .changes
            .get(at)
            .map_or(crate::lanes::NO_CHANGES, String::as_str);
        let mut line = format!("{}: {}, {changes}", lane.id, status.as_str());
        if status == LaneStatus::Failed {
            failed.push((lane.id.as_str(), error));
            if !error.is_empty() {
                line.push_str(": ");
                line.push_str(error);
            }
        }
        text.push(line);
        let output = position.last_output.trim_end();
        if !output.is_empty() && output != error {
            text.extend(
                output
                    .lines()
                    .map(|line| format!("  {line}").trim_end().to_owned()),
            );
        }
        let field = |name: &str| format!("{id}.{LANES_OUTPUT}.{}.{name}", lane.id);
        outputs.insert(field("status"), status.as_str().to_owned());
        outputs.insert(field("output"), position.last_output.clone());
        outputs.insert(field("changes"), changes.to_owned());
        outputs.insert(
            field("diff"),
            merged.diffs.get(at).cloned().unwrap_or_default(),
        );
    }
    let ok = match def.join {
        JoinMode::All => lanes
            .iter()
            .all(|position| status(position) == LaneStatus::Ok),
        JoinMode::First | JoinMode::Pick => lanes
            .iter()
            .any(|position| status(position) == LaneStatus::Ok),
    };
    // Under `join: pick`, its `pick:` steps choose between the lanes that succeeded (BRUK-178).
    let pick = (ok && def.join == JoinMode::Pick).then(|| {
        let mut pick = LanePick {
            block: block_path.clone(),
            lanes: Vec::new(),
            copies: Vec::new(),
        };
        for (lane, position) in def.lanes.iter().zip(&lanes) {
            if status(position) == LaneStatus::Ok {
                pick.lanes.push(lane.id.clone());
                pick.copies.extend(
                    position
                        .copies
                        .last()
                        .filter(|copy| &copy.block == block_path)
                        .cloned(),
                );
            }
        }
        pick
    });
    let text = text.join("\n");
    let status = match (ok, &merged) {
        (true, LaneMerge { error: Some(_), .. }) | (false, _) => "failed",
        (
            true,
            LaneMerge {
                conflict: Some(_), ..
            },
        ) => "merge_conflict",
        (true, _) => "ok",
    };
    outputs.insert(format!("{id}.{STATUS_OUTPUT}"), status.to_owned());
    outputs.insert(format!("{id}.{LANES_OUTPUT}"), text.clone());
    let (conflicts, files) = match (ok, &merged.conflict) {
        (true, Some(conflict)) => (conflict.lines(), conflict.paths()),
        _ => (String::new(), String::new()),
    };
    outputs.insert(format!("{id}.{CONFLICTS_OUTPUT}"), conflicts);
    outputs.insert(format!("{id}.{CONFLICTS_OUTPUT}.files"), files);
    if def.join == JoinMode::Pick {
        outputs.insert(format!("{id}.{PICKED_OUTPUT}"), String::new());
    }
    base.node = graph.node(join).path.clone();
    base.lane_end = None;
    base.step_index = None;
    base.last_output = text;
    if ok && let Some(error) = merged.error {
        let message = format!(
            "parallel block '{}' couldn't bring its lanes' changes in: {error}",
            def.name
        );
        let mover = Mover::new(graph, base);
        return Joined::On(
            mover.fail(join, Failure::new(&def.name, RunnerError::Handled(message))),
        );
    }
    if ok && let Some(conflict) = merged.conflict {
        // Its `on_merge_conflict:` steps resolve it, or have someone do so (BRUK-177).
        if let Some(handler) = graph
            .edges_from(join)
            .find(|edge| edge.kind == EdgeKind::MergeConflict)
        {
            let mut mover = Mover::new(graph, base);
            mover.conflict = Some(conflict);
            return Joined::On(mover.go(Some(join), handler.to));
        }
        base.conflict = Some(conflict);
        return Joined::Held(base);
    }
    let mut mover = Mover::new(graph, base);
    if let Some(pick) = pick {
        let Some(steps) = graph
            .edges_from(join)
            .find(|edge| edge.kind == EdgeKind::Pick)
        else {
            let message = format!(
                "parallel block '{}' has no pick steps to choose the lane it keeps",
                def.name
            );
            return Joined::On(
                mover.fail(join, Failure::new(&def.name, RunnerError::Handled(message))),
            );
        };
        mover.picking = Some(pick);
        return Joined::On(mover.go(Some(join), steps.to));
    }
    if ok {
        let next = graph
            .edges_from(join)
            .find(|edge| edge.kind == EdgeKind::Next)
            .map_or(EdgeTarget::End(RunEnd::Succeeded), |edge| edge.to);
        return Joined::On(mover.go(Some(join), next));
    }
    let message = lanes_failure(def, &failed);
    Joined::On(mover.fail(join, Failure::new(&def.name, RunnerError::Handled(message))))
}

/// Why the parallel block `def` failed, its lanes `failed` having failed, each with its error:
/// "lane 'lint' of parallel block 'Checks' failed: …", or under `join: first` and `join: pick`,
/// "every lane of parallel block 'Checks' failed: 'lint': …; 'test': …".
fn lanes_failure(def: &ParallelNodeDef, failed: &[(&str, &str)]) -> String {
    let each = || {
        failed
            .iter()
            .map(|(lane, error)| format!("'{lane}': {error}"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    if def.join != JoinMode::All {
        return format!(
            "every lane of parallel block '{}' failed: {}",
            def.name,
            each()
        );
    }
    match failed {
        [] => format!("parallel block '{}' failed", def.name),
        [(lane, error)] => format!(
            "lane '{lane}' of parallel block '{}' failed: {error}",
            def.name
        ),
        _ => {
            let names: Vec<String> = failed.iter().map(|(lane, _)| format!("'{lane}'")).collect();
            format!(
                "lanes {} of parallel block '{}' failed: {}",
                and_list(&names),
                def.name,
                each()
            )
        }
    }
}

/// `items` as a list in a sentence: "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    list_with(items, "and")
}

/// `items` as a list in a sentence, the last after `word`: "a", "a or b", "a, b or c".
fn list_with(items: &[String], word: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} {word} {last}", rest.join(", ")),
    }
}

/// The lanes `lanes` (by id) as a list in a sentence, each quoted: "'one' or 'two'".
fn lanes_list(lanes: &[String], word: &str) -> String {
    let quoted: Vec<String> = lanes.iter().map(|lane| format!("'{lane}'")).collect();
    list_with(&quoted, word)
}

/// What a loop's check found.
enum Judged {
    /// The attempt passed: the loop is done.
    Passed,
    /// The attempt didn't pass, and the loop starts this one.
    Again(u32),
    /// The attempt didn't pass, and it was the loop's last.
    OutOfAttempts,
    /// The attempt didn't pass, and the loop's stop conditions held (BRUK-226): it fails at
    /// once, at this attempt, for `reason`, the conditions that held as a diagram says them.
    Stopped { attempt: u32, reason: String },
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
    /// The conflict the move carries from a parallel block's join into its `on_merge_conflict:`
    /// steps (BRUK-177), which keep it in the position while they run.
    conflict: Option<MergeConflict>,
    /// The conflict whose `on_merge_conflict:` steps the move came out of, done, for the block's
    /// join, where the runner checks it (BRUK-177).
    resolved: Option<MergeConflict>,
    /// What a `join: pick` parallel block's `pick:` steps choose between, which the move carries
    /// from its join into them (BRUK-178), and they keep in the position while they run.
    picking: Option<LanePick>,
    /// What the `pick:` steps the move came out of, done, chose between, for the block's join,
    /// which keeps the lane they named (BRUK-178).
    picked: Option<LanePick>,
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
            conflict: None,
            resolved: None,
            picking: None,
            picked: None,
        }
    }

    fn end(self, end: Ending) -> Schedule {
        Schedule {
            attempts: self.attempts,
            start: Vec::new(),
            end: Some(end),
            notices: self.notices,
            skipped: self.skipped,
            ended: Vec::new(),
            checked: Vec::new(),
            picked: Vec::new(),
        }
    }

    /// Ends the lane of place `lane` (from 0; for `None`, the one `from` is in) of the parallel
    /// block whose join is `join`: the position waits there, done, or `failed` with the failure
    /// the move carries (BRUK-175).
    fn end_lane(
        mut self,
        lane: Option<usize>,
        from: Option<NodeId>,
        join: NodeId,
        failed: bool,
    ) -> Schedule {
        let graph = self.graph;
        let NodeKind::Join(block) = graph.node(join).kind else {
            return self.end(Ending::Failed(RunnerError::Process(
                "a lane ended somewhere other than its block's join".to_owned(),
            )));
        };
        let def = parallel_def(graph, block);
        let lane = lane
            .or_else(|| from.and_then(|from| graph.lane_of(from, block)))
            .unwrap_or_default();
        let failure = self.failure.take();
        let (status, error) = match failure {
            Some(failure) => (LaneStatus::Failed, failure.message),
            None if failed => (LaneStatus::Failed, "it failed".to_owned()),
            None => (LaneStatus::Ok, String::new()),
        };
        self.position.node = graph.node(join).path.clone();
        self.position.lane_end = Some(LaneEnd {
            lane: def
                .lanes
                .get(lane)
                .map(|lane| lane.id.clone())
                .unwrap_or_default(),
            status,
            error,
        });
        Schedule {
            attempts: self.attempts,
            start: Vec::new(),
            end: None,
            notices: self.notices,
            skipped: self.skipped,
            ended: vec![self.position],
            checked: Vec::new(),
            picked: Vec::new(),
        }
    }

    /// Forks the position at `fork`, the fork of the parallel block of `block`, into one for each
    /// of its lanes, in the order the workflow lists them (BRUK-175): each goes on to its lane's
    /// first step, or, for a lane with no steps, ends at once.
    fn fork(self, fork: NodeId, block: RegionId) -> Schedule {
        let graph = self.graph;
        let Mover {
            position,
            attempts,
            notices,
            skipped,
            ..
        } = self;
        let mut schedule = Schedule {
            attempts,
            start: Vec::new(),
            end: None,
            notices,
            skipped,
            ended: Vec::new(),
            checked: Vec::new(),
            picked: Vec::new(),
        };
        let mut lanes: Vec<(usize, EdgeTarget)> = graph
            .edges_from(fork)
            .filter_map(|edge| match edge.kind {
                EdgeKind::Fork(lane) => Some((lane, edge.to)),
                _ => None,
            })
            .collect();
        lanes.sort_by_key(|(lane, _)| *lane);
        for (lane, to) in lanes {
            let mut position = position.clone();
            position.last_output.clear();
            let mover = Mover::new(graph, position);
            schedule.absorb(match to {
                EdgeTarget::LaneEnd { join, failed } => {
                    mover.end_lane(Some(lane), Some(fork), join, failed)
                }
                _ => mover.go(Some(fork), to),
            });
        }
        if graph.parallel_def(block).is_none() {
            schedule.end = Some(Ending::Failed(RunnerError::Process(
                "a fork that isn't a parallel block's".to_owned(),
            )));
        }
        schedule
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
                EdgeTarget::Node(target) | EdgeTarget::LaneEnd { join: target, .. } => {
                    graph.regions_around(target)
                }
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
                EdgeTarget::LaneEnd { join, failed } => {
                    return self.end_lane(None, from, join, failed);
                }
                EdgeTarget::End(RunEnd::Succeeded) => return self.end(Ending::Succeeded),
                EdgeTarget::End(RunEnd::Failed) => {
                    let Some(mut failure) = self.failure.take() else {
                        let error = RunnerError::Process("the run failed".to_owned());
                        return self.end(Ending::Failed(error));
                    };
                    let retry = failure.retry.take();
                    let error = failure.into_error();
                    return self.end(match retry {
                        Some(at) => Ending::FailedAt(error, at),
                        None => Ending::Failed(error),
                    });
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
                        ended: Vec::new(),
                        checked: Vec::new(),
                        picked: Vec::new(),
                    };
                }
                NodeKind::Fork(block) => return self.fork(target, block),
                // Lanes come to their block's join as they end ([`settle`]); along an edge, only
                // once its `pick:` steps are done (BRUK-178), with what they chose between, or its
                // `on_merge_conflict:` steps (BRUK-177), with the conflict they resolved, for the
                // runner to check.
                NodeKind::Join(block) => {
                    if let Some(pick) = self.picked.take() {
                        return self.keep_pick(from, target, block, pick);
                    }
                    let Some(conflict) = self.resolved.take() else {
                        return self.end(Ending::Failed(RunnerError::Process(
                            "the run came to a parallel block's join along an edge".to_owned(),
                        )));
                    };
                    self.position.conflict = Some(conflict);
                    return Schedule {
                        attempts: self.attempts,
                        start: Vec::new(),
                        end: None,
                        notices: self.notices,
                        skipped: self.skipped,
                        ended: Vec::new(),
                        checked: vec![self.position],
                        picked: Vec::new(),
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
                Judged::Stopped { attempt, reason } => {
                    let lp = loop_def(graph, region);
                    self.failure = Some(Failure::new(&lp.name, loop_stopped(lp, attempt, &reason)));
                    edge(EdgeKind::Failure).unwrap_or(EdgeTarget::End(RunEnd::Failed))
                }
            };
        }
    }

    /// Goes into `region`: a composite's steps render in a scope of their own, with its inputs as
    /// its step gives them and what the steps before it gave; a loop starts its first attempt; an
    /// `on_failure:` handler takes the failure the move carries, for as long as it runs, an
    /// `on_merge_conflict:` handler the conflict (BRUK-177), and a block's `pick:` steps what they
    /// choose between (BRUK-178).
    fn enter(&mut self, region: RegionId) {
        let graph = self.graph;
        match &graph.region(region).kind {
            RegionKind::Composite { step, composite } => {
                let outer = self.position.scope();
                let mut inner = TemplateContext {
                    bound: false,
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
                let (message, retry) = match self.failure.take() {
                    Some(failure) => (failure.message, failure.retry),
                    None => (format!("'{step}' failed"), None),
                };
                self.notices.push(format!(
                    "'{step}' failed, so its on_failure steps run. {}",
                    sentence(&message)
                ));
                self.position.failures.push(HandledFailure {
                    step,
                    error: message,
                    retry,
                });
            }
            RegionKind::ConflictHandler => {
                if let Some(conflict) = self.conflict.take() {
                    let cause = sentence(&conflict.cause());
                    self.notices.push(format!(
                        "{}, so its on_merge_conflict steps run.",
                        cause.trim_end_matches('.')
                    ));
                    self.position.resolving.push(conflict);
                }
            }
            RegionKind::PickHandler => {
                if let Some(pick) = self.picking.take() {
                    let name = graph
                        .region(region)
                        .parent
                        .and_then(|block| graph.parallel_def(block))
                        .map_or("", |def| def.name.as_str());
                    self.notices.push(format!(
                        "Parallel block '{name}' is done with its lanes, so its pick steps choose the one it keeps: {}.",
                        lanes_list(&pick.lanes, "or")
                    ));
                    self.position.picking.push(pick);
                }
            }
            // A branch's steps render in the scope around it, and its check picks its case. A
            // parallel block's lanes render in the scope around it too, each a copy of it, and its
            // fork starts them.
            RegionKind::Branch { .. }
            | RegionKind::Case { .. }
            | RegionKind::Parallel { .. }
            | RegionKind::Lane { .. } => {}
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
    /// goes on outwards with it, named beside it. Coming out of a parallel block's
    /// `on_merge_conflict:` handler (BRUK-177), done, the conflict it resolved goes to the block's
    /// join; a failure of one of its steps is the block's, which gives `status` `failed`. So it is
    /// coming out of a block's `pick:` steps (BRUK-178), done, with what they chose between.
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
            RegionKind::Case { .. } | RegionKind::Lane { .. } => return,
            RegionKind::ConflictHandler => {
                let resolved = self.position.resolving.pop();
                let def = block.parent.and_then(|parent| graph.parallel_def(parent));
                match (self.failure.as_mut(), def) {
                    (Some(failure), Some(def)) => {
                        failure.message = format!(
                            "parallel block '{}' had a merge conflict, and its on_merge_conflict step '{}' failed: {}",
                            def.name, failure.step, failure.message
                        );
                        failure.error = None;
                        failure.noted = true;
                        failure.retry = None;
                        self.position
                            .scope_mut()
                            .step_outputs
                            .insert(format!("{}.{STATUS_OUTPUT}", def.id), "failed".to_owned());
                    }
                    (Some(_), None) => {}
                    (None, _) => self.resolved = resolved,
                }
                return;
            }
            RegionKind::PickHandler => {
                let pick = self.position.picking.pop();
                let def = block.parent.and_then(|parent| graph.parallel_def(parent));
                match (self.failure.as_mut(), def) {
                    (Some(failure), Some(def)) => {
                        failure.message = format!(
                            "parallel block '{}' couldn't pick a lane: its pick step '{}' failed: {}",
                            def.name, failure.step, failure.message
                        );
                        failure.error = None;
                        failure.noted = true;
                        failure.retry = None;
                        self.position
                            .scope_mut()
                            .step_outputs
                            .insert(format!("{}.{STATUS_OUTPUT}", def.id), "failed".to_owned());
                    }
                    (Some(_), None) => {}
                    (None, _) => self.picked = pick,
                }
                return;
            }
            // Coming out of a parallel block's join (BRUK-175): what it gave is in the scope
            // already; it is a step of the loop it is in, if it's in one, which reads its lanes'
            // fields too.
            RegionKind::Parallel { def, .. } => {
                let prefix = format!("{}.", def.id);
                let given: BTreeMap<String, String> = self
                    .position
                    .scope()
                    .step_outputs
                    .iter()
                    .filter(|(key, _)| key.starts_with(&prefix))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                self.give_attempt_outputs(block.parent, &given);
                LoopStepCapture {
                    output: given
                        .get(&format!("{}.{LANES_OUTPUT}", def.id))
                        .cloned()
                        .unwrap_or_default(),
                    ..LoopStepCapture::default()
                }
            }
            // Retry Step runs again the step whose failure the handler handled, if it can (BRUK-250),
            // whichever of the handler's steps failed after it.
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
                        retry: handled.retry,
                    }),
                    (None, Some(handled)) if *then == HandlerThen::Fail => Some(Failure {
                        step: handled.step,
                        message: handled.error,
                        error: None,
                        noted: true,
                        retry: handled.retry,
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

    /// Comes back to `join`, the join of the `join: pick` parallel block of `block`, from the last
    /// of its `pick:` steps, `last`, done, with what they chose between (`pick`, BRUK-178): the
    /// lane `last` named ([`WorkflowNodeDef::lane_output`], trimmed) goes to the runner to keep
    /// ([`Schedule::picked`]), and the block gives it as `picked`. A name that isn't one of the
    /// lanes that succeeded fails the block, along the join's failure edge.
    fn keep_pick(
        mut self,
        last: Option<NodeId>,
        join: NodeId,
        block: RegionId,
        pick: LanePick,
    ) -> Schedule {
        let graph = self.graph;
        let def = parallel_def(graph, block);
        // Only the last of the `pick:` steps themselves leads back here, not a step of an
        // `on_failure:` of theirs.
        let named = last
            .filter(|&last| graph.node(last).region == graph.pick_handler_of(block))
            .and_then(|last| graph.node(last).step())
            .and_then(WorkflowNodeDef::lane_output)
            .and_then(|key| self.position.scope().step_outputs.get(&key))
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
        let outputs = &mut self.position.scope_mut().step_outputs;
        if !pick.lanes.contains(&named) {
            outputs.insert(format!("{}.{STATUS_OUTPUT}", def.id), "failed".to_owned());
            let lanes = lanes_list(&pick.lanes, "or");
            let message = if named.is_empty() {
                format!(
                    "parallel block '{}' couldn't pick a lane: its pick steps named none, not {lanes}",
                    def.name
                )
            } else {
                format!(
                    "parallel block '{}' couldn't pick a lane: its pick steps named '{}', which isn't {lanes}",
                    def.name,
                    shortened(&named)
                )
            };
            return self.fail(join, Failure::new(&def.name, RunnerError::Handled(message)));
        }
        outputs.insert(format!("{}.{PICKED_OUTPUT}", def.id), named.clone());
        self.notices.push(format!(
            "Parallel block '{}' keeps lane '{named}'.",
            def.name
        ));
        Schedule {
            attempts: self.attempts,
            start: Vec::new(),
            end: None,
            notices: self.notices,
            skipped: self.skipped,
            ended: Vec::new(),
            checked: Vec::new(),
            picked: vec![Picked {
                position: self.position,
                pick,
                lane: named,
            }],
        }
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
    /// conditions, or its last step's exit code; a loop of a fixed count passes at its last. An
    /// attempt that doesn't pass stops the loop at once when its stop conditions hold (BRUK-226),
    /// whatever its repeat mode, and even at its last attempt.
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
        let stop_reason = if passed || lp.stop_conditions.is_empty() {
            None
        } else {
            stop_reason(&lp.stop_conditions, &attempt.outputs)
        };
        if passed {
            scope.loop_attempt = None;
            scope.loop_previous.clear();
            Judged::Passed
        } else if let Some(reason) = stop_reason {
            scope.loop_attempt = None;
            Judged::Stopped {
                attempt: attempt.attempt,
                reason,
            }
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

/// Why a run fails when its loop `lp` stopped at `attempt` because its stop conditions held, as
/// `reason` says them (BRUK-226).
fn loop_stopped(lp: &LoopNodeDef, attempt: u32, reason: &str) -> RunnerError {
    RunnerError::Process(format!(
        "loop '{}' stopped after attempt {attempt}: {reason}",
        lp.name
    ))
}

/// Why `stop` stops a loop whose attempt gave `outputs`, as a diagram says conditions: the first
/// that holds, when one is enough, or all of them; `None` when it doesn't hold. With none, it
/// holds, so the caller checks [`CaseWhen::is_empty`] first.
fn stop_reason(stop: &CaseWhen, outputs: &BTreeMap<String, String>) -> Option<String> {
    match stop {
        CaseWhen::Any(conditions) => conditions
            .iter()
            .find(|cond| condition_holds(cond, outputs))
            .map(ConditionDef::text),
        CaseWhen::All(conditions) => conditions
            .iter()
            .all(|cond| condition_holds(cond, outputs))
            .then(|| {
                conditions
                    .iter()
                    .map(ConditionDef::text)
                    .collect::<Vec<_>>()
                    .join(" && ")
            }),
    }
}

/// What `err` says went wrong, without the "process execution failed" every process error's
/// message starts with.
fn process_failure(err: &RunnerError) -> String {
    match err {
        RunnerError::Process(reason) => reason.clone(),
        other => other.to_string(),
    }
}

/// What a step named, for a message that says it isn't a lane: its first line, cut at 60 characters.
fn shortened(named: &str) -> String {
    let line = named.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(60).collect();
    if short.len() < named.len() {
        short.push('…');
    }
    short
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

//! One owner per live machine attempt. The announcements sent to the UI are
//! deliberately not start signals: a loading agent announces the same step twice.
use super::*;
use factory_modules::telemetry::{
    Context, Operation as Op, Outcome as End, Span, WorkflowEvidence,
};
use factory_workflow_runtime::checkpoint::RunTrace;
use factory_workflow_runtime::execution::{Execution, Visit, VisitResult};

pub(super) fn attempt_number(history: &[Visit], id: &WorkId) -> u32 {
    history
        .iter()
        .filter(|v| v.work.id.path == id.path)
        .count()
        .try_into()
        .unwrap_or(u32::MAX)
}

pub(super) fn outcome(value: &Value, operation: &Operation) -> End {
    if *operation == Operation::Gate && value["choice"] == "request_changes" {
        End::Denied
    } else if value["exit_code"].as_i64().is_some_and(|n| n != 0) {
        End::Failure
    } else {
        End::Success
    }
}

#[derive(Default)]
pub(super) struct Trace {
    project: u64,
    pub(super) state: Option<RunTrace>,
    root: Option<Span>,
    restoring: bool,
    preflight: Option<Span>,
    workflow: Option<Span>,
    scopes: BTreeMap<NodePath, Scope>,
    waiting: Option<Span>,
    seen: usize,
}

struct Scope {
    span: Span,
    // A composite has a visit in the machine. A lane is identified by its
    // enclosing parallel state's entry token and scoped to that visit.
    visit: Option<usize>,
    entry: String,
}

impl Trace {
    pub(super) fn root_context(&self) -> Option<Context> {
        self.root.as_ref().map(Span::context)
    }

    pub(super) fn start(request: &WorkflowRunRequest, previous: Option<&Journal>) -> Self {
        let Some(t) = request.agent_modules.telemetry() else {
            return Self::default();
        };
        let state = match previous {
            // No retrospective grant for legacy or previously unobserved runs.
            Some(saved) => saved.checkpoint().host().trace.clone(),
            None => t.enabled().then(|| RunTrace {
                start_ns: t.now_ns(),
                workflow_id: t.opaque("workflow", &request.workflow.id),
                routes: t.route_ids(),
            }),
        };
        // Keep an explicitly restricted parent even when the grant is empty
        // so nested agents cannot fall back to independent roots.
        let root = factory_runner_api::telemetry::root(
            &t,
            &request.run_id,
            state.as_ref().unwrap_or(&RunTrace {
                start_ns: t.now_ns(),
                workflow_id: String::new(),
                routes: vec![],
            }),
            previous.map_or(&request.workflow.source, |saved| {
                &saved.checkpoint().frozen().workflow.source
            }),
        );
        Self {
            project: request.project_id,
            state,
            restoring: previous.is_some(),
            preflight: Some(root.child(Op::Preflight)),
            root: Some(root),
            ..Self::default()
        }
    }

    pub(super) fn stage(&self, op: Op) -> Option<Span> {
        self.root.as_ref().map(|s| s.child(op))
    }

    pub(super) fn executing(&mut self, resumed: bool) {
        if let Some(span) = self.preflight.take() {
            span.finish(End::Success);
        }
        self.workflow = self.stage(if resumed { Op::Resume } else { Op::Workflow });
    }

    fn parent(&self, path: &NodePath) -> Option<Context> {
        let mut prefix = path.clone();
        while prefix.pop().is_some() {
            if let Some(scope) = self.scopes.get(&prefix) {
                return Some(scope.span.context());
            }
        }
        self.workflow.as_ref().map(Span::context)
    }

    fn at(&self, path: &NodePath, operation: Op) -> Option<Span> {
        let parent = self.parent(path)?;
        let mut span = parent.child(operation);
        span.fields().step_id = Some(parent.telemetry().opaque("step", &path.to_string()));
        Some(span)
    }

    // Observe the runtime at each transition. Composites execute internally
    // and may even reach a final state without dispatching any leaf work.
    pub(super) fn sync(&mut self, execution: &Execution, running: &BTreeMap<WorkId, RunningWork>) {
        if self.workflow.is_none() {
            return;
        }
        let history = execution.history();
        let mut starts = BTreeMap::new();
        for (index, visit) in history.iter().enumerate().skip(self.seen) {
            if self.restoring && !matches!(visit.result, VisitResult::Pending) {
                continue;
            }
            if matches!(
                execution.frozen().bindings.get(&visit.work.src),
                Some(Operation::Composite(_))
            ) {
                starts.insert(
                    visit.work.id.path.clone(),
                    (Some(index), visit.work.id.attempt.clone()),
                );
            }
        }
        self.restoring = false;
        self.seen = history.len();
        for work in execution.pending() {
            if let Ok(lanes) = execution.lane_stack(&work.id) {
                for lane in lanes {
                    starts.insert(lane.block.child(&lane.id), (None, lane.visit));
                }
            }
        }
        let stopped = execution.status() == Status::Stopped;
        // Finish children before parents. Withdrawn workers retain their
        // lane until they acknowledge the stop.
        let mut endings = vec![];
        for (path, scope) in self.scopes.iter().rev() {
            if running.keys().any(|id| id.path.is_within(path)) {
                continue;
            }
            let end = match scope.visit {
                Some(i) => match history[i].result {
                    VisitResult::Pending => continue,
                    VisitResult::Completed(_) => End::Success,
                    VisitResult::Failed(_) => End::Failure,
                    VisitResult::Canceled => End::Cancelled,
                },
                None if starts
                    .get(path)
                    .is_some_and(|(_, entry)| entry == &scope.entry) =>
                {
                    continue;
                }
                None if stopped => End::Cancelled,
                None => End::Success,
            };
            endings.push((path.clone(), end));
        }
        for (path, end) in endings {
            self.scopes.remove(&path).unwrap().span.finish(end);
        }
        for (path, (visit, entry)) in starts {
            if self.scopes.contains_key(&path) {
                continue;
            }
            let op = if visit.is_some() {
                Op::Composite
            } else {
                Op::Lane
            };
            if let Some(mut span) = self.at(&path, op) {
                if let Some(index) = visit {
                    span.bind_step_attempt(&entry);
                    span.fields().step_attempt =
                        Some(attempt_number(&history[..=index], &history[index].work.id));
                }
                self.scopes.insert(path, Scope { span, visit, entry });
            }
        }
    }

    pub(super) fn waiting(&mut self, waiting: bool) {
        if waiting {
            self.waiting = self.workflow.as_ref().map(|s| s.child(Op::MachineWait));
        } else if let Some(span) = self.waiting.take() {
            span.finish(End::Success);
        }
    }

    pub(super) fn skipped(&self, path: &NodePath) {
        if let Some(span) = self.at(path, Op::Step) {
            span.finish(End::Skipped)
        }
    }

    pub(super) fn attempt(
        &self,
        work: &Work,
        operation: &Operation,
        execution: &Execution,
        observe: bool,
    ) -> Attempt {
        let mut step = self.at(&work.id.path, Op::Step);
        if let Some(span) = &mut step {
            let attempt = Some(attempt_number(execution.history(), &work.id));
            span.fields().attempt = attempt;
            span.fields().step_attempt = attempt;
            span.bind_step_attempt(&work.id.attempt);
            if observe {
                span.observe_workflow();
            }
            if execution
                .history()
                .iter()
                .rev()
                .find(|visit| visit.work.id == work.id)
                .is_some_and(|visit| visit.artifacts.is_some())
            {
                span.bind_artifact_step(self.project, &work.id.run_id, &work.id.attempt);
            }
        }
        let action = step.as_ref().and_then(|s| {
            Some(s.child(match operation {
                Operation::Shell => Op::Shell,
                Operation::Gate => Op::Gate,
                Operation::Merge | Operation::VerifyResolution | Operation::AwaitStops => Op::Join,
                Operation::Module(..) | Operation::Comment | Operation::Status => Op::Module,
                _ => return None,
            }))
        });
        Attempt { step, action }
    }

    pub(super) fn executed(&mut self, end: End) {
        if let Some(span) = self.preflight.take() {
            span.finish(end);
        }
        if let Some(span) = self.waiting.take() {
            span.finish(end);
        }
        for (_, scope) in std::mem::take(&mut self.scopes).into_iter().rev() {
            if scope.visit.is_some() && matches!(end, End::Interrupted | End::Held) {
                scope.span.suspend();
            } else {
                scope.span.finish(end);
            }
        }
        if let Some(span) = self.workflow.take() {
            span.finish(end);
        }
    }

    pub(super) fn suspend(&mut self, end: End) {
        self.executed(end);
        if let Some(span) = self.root.take() {
            span.suspend();
        }
    }

    pub(super) fn terminal(&mut self, end: End, active_ms: u64) {
        if let Some(span) = &mut self.root {
            span.fields().active_ns = Some(active_ms.saturating_mul(1_000_000));
        }
        self.finish(end);
    }

    pub(super) fn finish(&mut self, end: End) {
        self.executed(end);
        if let Some(span) = self.root.take() {
            span.finish(end);
        }
    }
}

pub(super) struct Attempt {
    step: Option<Span>,
    action: Option<Span>,
}

impl Attempt {
    pub(super) fn observation(&self) -> Option<(u64, WorkflowEvidence)> {
        let step = self.step.as_ref()?;
        Some((step.start_ns(), step.workflow_evidence()?))
    }

    pub(super) fn context(&self) -> Option<Context> {
        self.action
            .as_ref()
            .or(self.step.as_ref())
            .map(Span::context)
    }

    // A hold or shutdown leaves the same durable attempt pending. Report
    // the action segment, but reserve its parent ID for the single step
    // span closed by the committed result, possibly after a restart.
    pub(super) fn suspend(self, end: End) {
        if let Some(action) = self.action {
            action.finish(end);
        }
        if let Some(step) = self.step {
            step.suspend();
        }
    }

    pub(super) fn finish(self, end: End) {
        if matches!(end, End::Held | End::Interrupted) {
            self.suspend(end);
        } else {
            self.close(end, None, 0);
        }
    }

    pub(super) fn completed(
        self,
        result: &Result<Value, String>,
        operation: &Operation,
        waited_ns: u64,
    ) {
        let code = result
            .as_ref()
            .ok()
            .and_then(|v| v["exit_code"].as_i64())
            .and_then(|n| n.try_into().ok());
        let end = result
            .as_ref()
            .map_or(End::Failure, |value| outcome(value, operation));
        self.close(end, code, waited_ns);
    }

    fn close(self, end: End, code: Option<i32>, waited_ns: u64) {
        for mut span in [self.action, self.step].into_iter().flatten() {
            span.fields().exit_code = code;
            if waited_ns > 0 {
                let now = span.context().telemetry().now_ns();
                span.fields().active_ns = Some(
                    now.saturating_sub(span.start_ns())
                        .saturating_sub(waited_ns),
                );
            }
            span.finish(end);
        }
    }
}

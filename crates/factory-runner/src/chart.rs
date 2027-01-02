//! A machine owns routing and data flow. The host runs only its pending
//! operations, once per durable attempt, using the normal step environment.
use super::*;
use crate::chart_lanes::ChartLanes;
use crate::steps::StepDispatch;
use factory_module_api::steps::StepValueType;
use factory_workflow_runtime::{checkpoint::HostState, session::Session};
use factory_workflows::{
    definitions::{
        AgentTaskStepDef, ApprovalGateStepDef, CommentOnIssueStepDef, ModuleStepDef,
        SetIssueStatusStepDef, ShellCommandStepDef,
    },
    machine::{Event, Status, Work, WorkId},
    registry::{Descriptor, Operation},
};
use serde_json::{Value, json};

mod controls;
mod conversations;
pub(super) mod events;
mod trace;
pub use controls::agents;
use factory_modules::telemetry::{Operation as Op, Outcome as End};
pub(super) mod history;
mod launch;
mod retry;
mod standalone;
pub use factory_runner_api::{Launch, resume_info};
pub use launch::spawn;
#[cfg(test)]
pub(crate) use standalone::save_answer;
pub(super) use standalone::standalone;
pub use standalone::standalone_journal;
mod dispatch;

use dispatch::{completed, dispatch};
use factory_workflow_runtime::journal::{Journal, Phase, Store};

#[cfg(test)]
pub(crate) mod tests;

struct RunningWork {
    trace: trace::Attempt,
    timed_out: bool,
    _interval: factory_logging::Interval,
    index: usize,
    gate: bool,
}
struct Outcome<'a> {
    work: Work,
    desc: Descriptor,
    env: StepEnv<'a>,
    result: std::thread::Result<StepResult>,
}

/// Only the coordinator mutates the interpreter. Workers have a forked
/// environment, a copy of the bound arguments and one operation ID.
struct Driver<'a> {
    logs: Option<events::Logs>,
    trace: &'a mut trace::Trace,
    diagram: factory_workflows::chart::diagram::Diagram,
    lanes: ChartLanes,
    env: StepEnv<'a>,
    session: Session,
    host: HostState,
    journal: Journal,
    store: &'a dyn Store,
    events: mpsc::Receiver<(factory_workflows::run_facts::Moment, RunnerEvent)>,
    recording: crate::recording::Recorder,
    live: &'a mpsc::Sender<RunnerEvent>,
    batch: Vec<String>,
    /// Publish operator requests after their timestamp is durable. Keep subsequent
    /// events behind them so the run view receives the same sequence as recovery.
    after_commit: Vec<RunnerEvent>,
    waiting_reviews: std::collections::BTreeSet<usize>,
    running: BTreeMap<WorkId, RunningWork>,
    started: Instant,
    start_ms: u64,
    held: Option<Box<RunHeldAt>>,
    uncertain: bool,
    fatal: Option<String>,
    failed_step_index: Option<usize>,
    limit: usize,
}

impl<'a> Driver<'a> {
    // Drain other workers and preserve their results while an issued
    // operation awaits verification. No chart transition can reissue it.
    fn blocked(&self) -> bool {
        self.uncertain || self.held.is_some()
    }

    fn flush_events(&mut self) -> Result<(), String> {
        for (at, mut event) in self.events.try_iter() {
            let redact = |word: &str| {
                let word = self.env.redactor.redact(word);
                match &self.env.request.secret_resolver {
                    Some(resolver) => resolver.handled_secrets().redact(&word),
                    None => word,
                }
            };
            match &mut event {
                RunnerEvent::Recorded { fact } => {
                    if let factory_workflows::run_facts::RunFact::ChangesV1 { update } =
                        fact.as_ref()
                        && let Some(id) = &update.gate
                    {
                        self.host.review_seals.entry(id.clone()).or_insert_with(|| {
                            factory_workflows::changes::ReviewSeal {
                                lane: update.lane.clone(),
                                key: update.key.clone(),
                                coverage: update.coverage,
                            }
                        });
                    }
                }
                RunnerEvent::ChartStarted { diagram } => diagram.redact(&redact),
                RunnerEvent::StepStarted { title, .. }
                | RunnerEvent::StepSkipped { title, .. }
                | RunnerEvent::McpProblem {
                    step_title: title, ..
                }
                | RunnerEvent::McpServerFailed {
                    step_title: title, ..
                }
                | RunnerEvent::SecretProblem {
                    step_title: title, ..
                }
                | RunnerEvent::McpServersBlocked {
                    step_title: title, ..
                }
                | RunnerEvent::SessionOpenTimedOut {
                    step_title: title, ..
                }
                | RunnerEvent::PermissionRequested {
                    step_title: title, ..
                }
                | RunnerEvent::QuestionsRequested {
                    step_title: title, ..
                }
                | RunnerEvent::ApprovalRequested {
                    step_title: title, ..
                } => *title = redact(title),
                RunnerEvent::StepStatusChanged {
                    planned: Some(step),
                    ..
                } => step.title = redact(&step.title),
                _ => {}
            }
            self.recording.identify(&self.host.rows, at, &mut event);
            let fact = if matches!(event, RunnerEvent::ChartStarted { .. }) {
                Some(RunnerEvent::Recorded {
                    fact: Box::new(factory_workflows::run_facts::RunFact::ContextV1 {
                        task: redact(&self.host.task),
                    }),
                })
            } else {
                self.recording.observe(&self.host.rows, at, &event)
            };
            for event in std::iter::once(event).chain(fact) {
                self.batch
                    .push(event.to_history_json().map_err(|e| e.to_string())?);
                let request_changed = match &event {
                    RunnerEvent::ApprovalRequested { step_index, .. } => {
                        self.waiting_reviews.insert(*step_index);
                        true
                    }
                    RunnerEvent::StepFinished { step_index, .. } => {
                        self.waiting_reviews.remove(step_index)
                    }
                    RunnerEvent::PermissionRequested { .. }
                    | RunnerEvent::PermissionSettled { .. } => true,
                    _ => false,
                };
                if request_changed || !self.after_commit.is_empty() {
                    self.after_commit.push(event);
                } else {
                    let _ = self.live.send(event);
                }
            }
        }
        self.host.storage = self.env.control.storage_pause();
        self.record_route()?;
        self.host.steering = self
            .env
            .control
            .shared
            .steering_queue
            .lock()
            .expect("steering")
            .iter()
            .map(|note| (note.step, self.env.redactor.redact(&note.text)))
            .collect();
        let used = self.env.usage;
        self.host.usage = RunUsage {
            tokens: used.tokens,
            spent_micros: used.cost_micros,
            cost_is_estimate: used.cost_is_estimate,
            estimated_micros: used.estimated_cost_micros,
            cost_unreported: used.cost_unreported,
        };
        self.host.elapsed_ms = self
            .start_ms
            .saturating_add(self.started.elapsed().as_millis() as u64);
        Ok(())
    }

    fn snapshot_lanes(&mut self) -> Result<(), String> {
        self.host.lane_copies = self.lanes.copies();
        self.host.lane_state = Some(serde_json::to_value(&self.lanes).map_err(|e| e.to_string())?);
        Ok(())
    }

    fn save(&mut self, phase: Phase) -> Result<(), String> {
        self.snapshot_lanes()?;
        self.flush_events()?;
        if let Err(error) =
            self.journal
                .commit(&self.session, &self.host, phase, self.store, &self.batch)
        {
            if phase == Phase::Running
                && self.host.storage.is_some()
                && !self.env.control.is_stopped()
            {
                // The run cannot dispatch while paused. Keep the uncommitted
                // batch, let active workers drain, then require a final commit.
                return Ok(());
            }
            return Err(error);
        }
        self.committed();
        self.batch.clear();
        Ok(())
    }

    fn apply(&mut self, event: Event) -> Result<(), String> {
        if self.env.control.is_paused() || self.blocked() {
            let (id, result) = match event {
                Event::Completed(id, value) => (id, Ok(value)),
                Event::Failed(id, error) => (id, Err(error)),
                Event::Time(_) => return Ok(()),
                Event::External(_) => return Err("Unexpected external event during pause".into()),
            };
            self.journal.undispatched(&id);
            if let Some(logs) = &mut self.logs {
                logs.buffer(&mut self.host, &id);
            }
            self.host.buffered.push((id, result));
            return self.save(Phase::Running);
        }
        self.transition(event)?;
        self.save(Phase::Running)
    }

    fn transition(&mut self, event: Event) -> Result<(), String> {
        // A completion buffered during a hold can withdraw a pending
        // sibling that has no live worker left to acknowledge cancellation.
        let completing = match &event {
            Event::Completed(id, _) | Event::Failed(id, _) => Some(id),
            _ => None,
        };
        let waiting = self
            .session
            .execution
            .pending()
            .iter()
            .filter(|work| Some(&work.id) != completing && !self.running.contains_key(&work.id))
            .filter_map(|work| {
                self.host.rows.iter().find_map(|(&index, id)| {
                    (id == &work.id).then(|| (index, work.id.clone(), work.gate_id()))
                })
            })
            .collect::<Vec<_>>();
        let timed = matches!(event, Event::Time(_));
        let row = completing.and_then(|id| {
            self.host
                .rows
                .iter()
                .rev()
                .find_map(|(&row, other)| (other == id).then_some(row))
        });
        let revision = row.filter(|_| {
            self.session.execution.pending().iter().any(|w| {
                Some(&w.id) == completing && w.src == "bruk.gate" && w.input.get("revise").is_some()
            })
        });
        let emitted = match self.host.transition(&mut self.session, event) {
            Ok(emitted) => emitted,
            Err(message) if let Some(row) = revision => {
                return self
                    .lost_conversation(row, RunnerError::ConversationLost(message).to_string());
            }
            Err(message) => return Err(message),
        };
        // A parallel sibling may have started more recently. Remember the
        // actual completion that took the chart into its terminal error.
        if self.session.execution.status() == Status::Error {
            self.failed_step_index = row;
        }
        if timed {
            self.expire_workers();
        }
        for (index, id, gate) in waiting {
            if self.active(&id) {
                continue;
            }
            self.env
                .control
                .shared
                .questions
                .lock()
                .expect("questions")
                .retain(|key, _| self.host.questions().any(|(_, pending, _)| &pending == key));
            for event in self.lanes.withdrawn(&id, &self.session.execution) {
                let _ = self.env.tx.send(event);
            }
            if let Some(gate) = gate {
                self.env.control.forget_gate_decision(&gate);
                self.host.gate_answers.remove(&gate);
                self.host.review_seals.remove(&gate);
            }
            let _ = self.env.tx.send(history::stopped(index, id.path));
        }
        self.observe(emitted);
        Ok(())
    }

    fn expire_workers(&mut self) {
        for (id, job) in &mut self.running {
            if !self.session.execution.pending().iter().any(|w| &w.id == id) {
                job.timed_out = true;
                if let Some(logs) = &mut self.logs {
                    logs.completed(id, &job.trace);
                }
            }
        }
    }

    fn observe(&mut self, emitted: Vec<Value>) {
        self.trace.sync(&self.session.execution, &self.running);
        for e in emitted {
            if let Some(event) = history::skipped(
                &e,
                &self.session,
                &mut self.host,
                &self.env.request.catalog.charts.registry,
            ) {
                if let RunnerEvent::StepSkipped { node_path, .. } = &event {
                    self.trace.skipped(node_path);
                }
                let _ = self.env.tx.send(event);
            }
        }
    }

    fn active(&self, id: &WorkId) -> bool {
        self.session.execution.pending().iter().any(|w| &w.id == id)
    }

    fn drive(&mut self) -> Result<(), String> {
        if let Some(limit) = self
            .session
            .execution
            .frozen()
            .workflow
            .document()?
            .metadata()
            .max_parallel_steps
        {
            self.limit = limit as usize;
        }
        let initial = self.session.execution.take_emitted();
        self.observe(initial);
        self.restore_questions();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let result = self.turns(scope, &tx, &rx);
            // A failed write may leave an uncertain effect. Never start a
            // dependent request or wait indefinitely on an unanswered gate.
            if result.is_err() {
                self.env.control.stop()
            } else {
                // A hold can end the segment just after its last poll. No
                // later submission on this handle can reach the journal.
                self.env
                    .control
                    .shared
                    .questions
                    .lock()
                    .expect("questions")
                    .clear();
            }
            result
        })
    }

    fn turns<'s>(
        &mut self,
        scope: &'s std::thread::Scope<'s, '_>,
        tx: &mpsc::Sender<Outcome<'a>>,
        rx: &mpsc::Receiver<Outcome<'a>>,
    ) -> Result<(), String>
    where
        'a: 's,
    {
        let mut clock = self.session.execution.now();
        let mut tick = Instant::now();
        let mut waiting = false;
        let mut was_paused = false;
        loop {
            self.flush_events()?;
            // Otherwise a worker waiting on a person can go until the end of
            // its step without a checkpoint, dating both events at the answer.
            if !self.after_commit.is_empty() {
                self.save(Phase::Running)?;
            }
            self.accept_answers()?;
            match self.env.control.run_stop() {
                Some(RunStop::Interrupt) => {
                    for job in std::mem::take(&mut self.running).into_values() {
                        job.trace.suspend(End::Interrupted);
                    }
                    return Ok(());
                }
                Some(RunStop::Operator) if self.session.execution.status() == Status::Active => {
                    self.host.buffered.clear();
                    if let Some(saved) = &mut self.host.workflow_logs {
                        saved.buffered.clear();
                    }
                    self.host.conversations.clear();
                    self.env
                        .control
                        .shared
                        .questions
                        .lock()
                        .expect("questions")
                        .clear();
                    self.session.execution.stop()?;
                    self.save(Phase::Running)?;
                }
                _ => {}
            }
            for (id, job) in &self.running {
                if !self.active(id) {
                    self.lanes.cancel(id);
                    self.env.control.stop_step(job.index);
                } else if self.blocked() || self.env.control.is_paused() {
                    // Wake gates and sessions waiting for permission. Running
                    // processes may still finish and buffer their result.
                    self.env.control.hold_step(job.index);
                }
            }
            let paused = self.env.control.is_paused();
            if paused && !was_paused {
                // The interpreter clock normally moves only at deadlines and
                // completions. Record progress up to the request, without firing
                // a timer or counting time spent waiting for workers.
                let requested = *self.env.control.shared.paused.get().unwrap();
                let at = clock
                    .saturating_add(requested.saturating_duration_since(tick).as_millis() as u64);
                let now = self
                    .session
                    .execution
                    .next_deadline()
                    .map_or(at, |due| at.min(due.saturating_sub(1)));
                if now > self.session.execution.now()
                    && self.session.execution.status() == Status::Active
                {
                    self.transition(Event::Time(now))?;
                }
                log::debug!(target:"bruk::workflow", "workflow.machine.pause run_id={} paused={paused} reason=operator",
                    self.env.request.run_id.escape_debug());
                was_paused = paused;
            }
            if !paused && !self.blocked() && self.session.execution.status() == Status::Active {
                self.settle_buffered()?;
                clock = clock.saturating_add(tick.elapsed().as_millis() as u64);
                tick = Instant::now();
                let now = clock;
                if self
                    .session
                    .execution
                    .next_deadline()
                    .is_some_and(|d| d <= now)
                {
                    self.apply(Event::Time(now))?;
                    continue;
                }
                for work in self.session.execution.pending().to_vec() {
                    if self.env.control.is_stopped()
                        || self.blocked()
                        || self.env.control.is_paused()
                    {
                        break;
                    }
                    if self.running.contains_key(&work.id)
                        || !self.active(&work.id)
                        || self.waiting_for_answer(&work.id)
                    {
                        continue;
                    }
                    let gate = work.gate_id().is_some();
                    if !gate
                        && self.running.values().filter(|r| !r.gate).count() >= self.limit.max(1)
                    {
                        continue;
                    }
                    self.start(scope, tx, work)?;
                }
            }
            if self.running.is_empty()
                && (paused || self.blocked() || self.session.execution.status() != Status::Active)
            {
                return Ok(());
            }
            if !paused {
                let idle = self.running.is_empty() && self.session.execution.pending().is_empty();
                if idle != waiting {
                    waiting = idle;
                    self.trace.waiting(idle);
                    log::debug!(target:"bruk::workflow",
                        "workflow.machine.wait run_id={} waiting={idle} deadline_ms={:?}",
                        self.env.request.run_id.escape_debug(), self.session.execution.next_deadline());
                    let event = if idle {
                        RunnerEvent::MachineWaiting {
                            wait_ms: self
                                .session
                                .execution
                                .next_deadline()
                                .map(|due| due.saturating_sub(clock)),
                        }
                    } else {
                        RunnerEvent::MachineWaitOver
                    };
                    let _ = self.env.tx.send(event);
                    self.save(Phase::Running)?;
                }
            }
            if paused {
                tick = Instant::now();
            }
            let now = clock.saturating_add(tick.elapsed().as_millis() as u64);
            let wait = self
                .session
                .execution
                .next_deadline()
                .map_or(20, |d| d.saturating_sub(now).clamp(1, 20));
            if let Ok(outcome) = rx.recv_timeout(Duration::from_millis(wait)) {
                // A new wait starts when work ends, not at the last timer tick.
                if paused {
                    tick = Instant::now();
                }
                let now = clock.saturating_add(tick.elapsed().as_millis() as u64);
                if !self.env.control.is_paused()
                    && !self.blocked()
                    && self.session.execution.status() == Status::Active
                    && now > self.session.execution.now()
                    && !self.env.control.is_stopped()
                {
                    self.transition(Event::Time(now))?;
                    if !self.active(&outcome.work.id) {
                        self.save(Phase::Running)?
                    }
                }
                self.finish(outcome)?;
            }
        }
    }

    // Failure messages belong to the transcript. They can contain arbitrary text from the
    // process, a provider, or an authored input, even after known secrets were removed.
    fn failed(&self, id: &WorkId, index: usize, code: &str) {
        log::warn!(target: "bruk::workflow",
            "workflow.step.failed run_id={} step_index={index} step={} retryable={} err={code} attempt={}",
            id.run_id.escape_debug(), id.path.to_string().escape_debug(),
            self.session.can_retry_failure(id).unwrap_or(false), id.attempt.escape_debug());
    }

    fn reject_before_dispatch(
        &mut self,
        index: usize,
        id: WorkId,
        trace: trace::Attempt,
        code: &str,
        message: &str,
    ) -> Result<(), String> {
        if let Some(logs) = &mut self.logs {
            logs.completed(&id, &trace);
        }
        trace.finish(End::Failure);
        self.env.control.end_step(index);
        self.failed(&id, index, code);
        let message = self.env.redactor.redact(message);
        if self.host.conversations.contains_key(&index)
            || self
                .host
                .suspended
                .get(&index)
                .is_some_and(|s| s.conversation_access.is_some())
        {
            return self
                .lost_conversation(index, RunnerError::ConversationLost(message).to_string());
        }
        if code == "artifact_input" {
            // The view keeps transcript entries even if onError handles
            // the failure and the run subsequently completes.
            let _ = self.env.tx.send(RunnerEvent::TranscriptAppended {
                step_index: index,
                node_path: id.path.clone(),
                entry: StepTranscriptEntry::Notice {
                    record: None,
                    message: message.clone(),
                },
            });
        }
        let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
            step_index: index,
            node_path: id.path.clone(),
            planned: None,
            status: RunStepStatus::Failed,
            output_preview: message.clone(),
        });
        self.apply(Event::Failed(id, json!({"message":message,"code":code})))
    }

    fn start<'s>(
        &mut self,
        scope: &'s std::thread::Scope<'s, '_>,
        tx: &mpsc::Sender<Outcome<'a>>,
        work: Work,
    ) -> Result<(), String>
    where
        'a: 's,
    {
        let desc = self.session.execution.descriptor(&work.id)?.clone();
        let gate = work.gate_id();
        // Check before allocating the row. A resumed gate, including
        // one restored by Recover Run, keeps its original occurrence.
        let review = if let Some(key) = &gate
            && (self.host.rows.values().any(|old| *old == work.id)
                || self.host.gate_answers.contains_key(key)
                || self.host.review_seals.contains_key(key))
        {
            crate::changes::ReviewOrigin::Reopened(self.host.review_seals.get(key).cloned())
        } else {
            crate::changes::ReviewOrigin::First
        };
        let index = self.host.row(&work.id);
        let gate = gate.is_some();
        let plan = self.plan(&work, &desc);
        let title = plan.title.clone();
        let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
            step_index: index,
            node_path: work.id.path.clone(),
            planned: Some(plan),
            status: RunStepStatus::Queued,
            output_preview: String::new(),
        });
        let service = matches!(
            desc.operation,
            Operation::Merge | Operation::VerifyResolution | Operation::AwaitStops
        );
        if service && self.running.keys().any(|id| !self.active(id)) {
            return Ok(());
        }
        let interval = factory_logging::Interval::step(&work.id.run_id, index);
        let lanes = if service {
            Ok(Vec::new())
        } else {
            self.lane_stack(&work.id)
        };
        log::info!(target: "bruk::workflow",
            "workflow.step.start run_id={} step_index={index} step={} kind={} attempt={} lane={}",
            work.id.run_id.escape_debug(), work.id.path.to_string().escape_debug(), work.src.escape_debug(),
            work.id.attempt.escape_debug(),
            lanes.as_ref().ok().and_then(|stack| stack.last()).map_or("-", |l| l.id.as_str()).escape_debug());
        self.recording.dispatch(
            index,
            &work,
            lanes.as_deref().unwrap_or_default(),
            &self.env.redactor,
        );
        let trace = self.trace.attempt(
            &work,
            &desc.operation,
            &self.session.execution,
            self.logs.is_some(),
        );
        if service {
            return self.service(work, index, trace);
        }
        // Before the step's lane gets its copy, so that no copy is made of a change to the agents'
        // settings that still waits: Undo in the folder it was made in couldn't reach it there.
        if let Ok(stack) = &lanes
            && let Some(hold) = self.check_access(&work, stack)?
        {
            trace.finish(End::Held);
            self.held = Some(hold);
            return Ok(());
        }
        let mut env = self.env.fork(self.env.control.for_step(index));
        env.telemetry = trace.context();
        env.control.suspended = self.host.suspended.get(&index).cloned().map(Arc::new);
        if let Err(message) =
            lanes.and_then(|stack| self.lanes.prepare(stack, &work, index, &desc, &mut env))
        {
            return self.reject_before_dispatch(index, work.id, trace, "workspace", &message);
        }
        let files = match steps::artifacts::inputs(&self.session.execution, &work, &desc) {
            Ok(area) => area,
            Err(message) => {
                self.lanes.stopped(&work.id);
                return self.reject_before_dispatch(
                    index,
                    work.id,
                    trace,
                    "artifact_input",
                    message,
                );
            }
        };
        self.snapshot_lanes()?;
        let destination = match recovery::destination_for(env.request, &work, &|| {
            env.control.is_stopped()
        }) {
            Ok(target) => target,
            Err(message) => {
                self.lanes.stopped(&work.id);
                return self.reject_before_dispatch(index, work.id, trace, "destination", &message);
            }
        };
        if self.env.control.is_paused() || self.env.control.is_stopped() {
            self.env.control.end_step(index);
            self.lanes.stopped(&work.id);
            trace.finish(End::Held);
            return Ok(());
        }
        self.flush_events()?;
        let module = destination.module().cloned();
        self.session
            .execution
            .supplied_artifacts(&work.id, &files.supplied)?;
        if work.src == "bruk.agent"
            && let Some(accounts) = &mut self.host.accounts
        {
            let provider = recovery::dispatch_agent(env.request, &work)?.provider;
            accounts.dispatched(index, &work.id.attempt, &provider)?;
        }
        let id = self.journal.dispatch(
            &self.session,
            &self.host,
            &work.id,
            destination,
            self.store,
            &self.batch,
        )?;
        if work.src == "bruk.agent"
            && let Some(dispatch) = self
                .host
                .accounts
                .as_ref()
                .and_then(|a| a.dispatches.last())
        {
            env.request.access.note_dispatch(dispatch);
        }
        let operation = StepDispatch {
            review,
            checkout_policy: work.checkout_policy(self.session.execution.frozen()),
            id,
            module,
            files,
            conversation: self.host.conversations.get(&index).cloned(),
        };
        self.committed();
        self.batch.clear();
        // Count visits to this invocation, including re-entry and reissue.
        // Its opaque random attempt token remains the durable identity.
        let attempt = matches!(desc.operation, Operation::Module(..)).then(|| {
            self.session
                .execution
                .history()
                .iter()
                .filter(|visit| visit.work.id.path == work.id.path)
                .count()
                .try_into()
                .unwrap_or(u32::MAX)
        });
        let id = work.id.clone();
        if gate {
            self.env.secrets_cache.clear_and_zeroize()
        }
        let done = tx.clone();
        std::thread::Builder::new()
            .name(format!(
                "run-{}-step-{index}",
                work.id.run_id.escape_debug()
            ))
            .spawn_scoped(scope, move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if env.control.is_stopped() {
                        return Err(RunnerError::Stopped).into();
                    }
                    if env.control.is_paused() {
                        return Err(RunnerError::HeldAtGate).into();
                    }
                    use crate::changes::{Point, observe};
                    observe(&env, Point::Begin(&work.id.attempt, !gate));
                    let result =
                        dispatch(&mut env, index, &work, &desc, &title, &operation, attempt);
                    observe(&env, Point::End(&work.id.attempt));
                    result
                }));
                let _ = done.send(Outcome {
                    work,
                    desc,
                    env,
                    result,
                });
            })
            .map_err(|e| {
                self.failed(&id, index, "worker_spawn");
                format!("Cannot start worker for step {index}: {e}")
            })?;
        self.running.insert(
            id,
            RunningWork {
                trace,
                timed_out: false,
                index,
                gate,
                _interval: interval,
            },
        );
        Ok(())
    }

    fn service(&mut self, work: Work, index: usize, trace: trace::Attempt) -> Result<(), String> {
        self.flush_events()?;
        self.snapshot_lanes()?;
        let dest = recovery::destination(self.env.request, &work)?;
        self.journal.dispatch(
            &self.session,
            &self.host,
            &work.id,
            dest,
            self.store,
            &self.batch,
        )?;
        self.committed();
        self.batch.clear();
        if self.env.control.is_paused() || self.env.control.is_stopped() {
            self.journal.undispatched(&work.id);
            trace.finish(End::Held);
            return self.save(Phase::Running);
        }
        let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
            step_index: index,
            node_path: work.id.path.clone(),
            planned: None,
            status: RunStepStatus::Running,
            output_preview: String::new(),
        });
        let result = self.lanes.service(&self.session.execution, &work);
        if result.as_ref().is_ok_and(Option::is_some) && work.src == "bruk.merge" {
            let kept = work.input["block"]
                .as_str()
                .and_then(|block| self.session.execution.workspace_block(&work.id, block).ok())
                .map(|block| {
                    work.input["lanes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(|lane| block.child(lane))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            crate::changes::observe(&self.env, crate::changes::Point::Merged(&kept));
        }
        if let Some(logs) = &mut self.logs
            && !matches!(result, Ok(None))
        {
            logs.completed(&work.id, &trace);
        }
        trace.finish(match &result {
            Ok(Some(_)) => End::Success,
            Ok(None) => End::Held,
            Err(_) => End::Failure,
        });
        self.lanes.merged_settings(&mut self.host.pending_settings);
        if !matches!(result, Ok(None)) {
            let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
                step_index: index,
                node_path: work.id.path.clone(),
                planned: None,
                status: if result.is_ok() {
                    RunStepStatus::Done
                } else {
                    RunStepStatus::Failed
                },
                output_preview: String::new(),
            });
        }
        match result {
            Ok(Some(data)) => self.apply(Event::Completed(work.id, data)),
            Ok(None) => {
                self.journal.undispatched(&work.id);
                if let Some(conflict) = self.lanes.conflict() {
                    let mut hold = self.workspace_hold(&work, conflict.cause())?;
                    hold.merge_conflict = Some(conflict.clone());
                    self.held = Some(hold);
                }
                self.save(Phase::Running)
            }
            Err(e) => {
                self.failed(&work.id, index, "workspace");
                self.apply(Event::Failed(
                    work.id,
                    json!({"message":self.env.redactor.redact(&e),"code":"workspace"}),
                ))
            }
        }
    }

    fn finish(&mut self, outcome: Outcome<'a>) -> Result<(), String> {
        let Outcome {
            work,
            desc,
            env,
            result,
        } = outcome;
        let Some(job) = self.running.remove(&work.id) else {
            log::debug!(target:"bruk::workflow",
                "workflow.machine.stale {} reason=no_worker", work.id.log_fields());
            return Ok(());
        };
        self.env.control.end_step(job.index);
        let lane = env
            .lane
            .as_ref()
            .map(|scope| (scope.lane.clone(), env.working_dir.clone()));
        let waited_ns = env.waited_ns;
        self.env.absorb(env);
        self.lanes.set_redactor(&self.env.redactor);
        if !self.active(&work.id) || self.env.control.is_stopped() {
            log::debug!(target:"bruk::workflow",
                "workflow.machine.stale {} reason=withdrawn", work.id.log_fields());
            job.trace.finish(if job.timed_out {
                End::Timeout
            } else if self.env.control.is_interrupted() {
                End::Interrupted
            } else {
                End::Cancelled
            });
            self.lanes.cancel(&work.id);
            self.lanes.stopped(&work.id);
            let _ = self.env.tx.send(RunnerEvent::StepStatusChanged {
                step_index: job.index,
                node_path: work.id.path.clone(),
                planned: None,
                status: RunStepStatus::Stopped,
                output_preview: String::new(),
            });
            return Ok(());
        }
        let result = result.map_err(|_| {
            log::error!(target: "bruk::workflow",
                "workflow.step.failed {} step_index={} step={} retryable=false err=panic",
                work.id.log_fields(), job.index, work.invoke_id.escape_debug());
            format!("Worker for {} terminated unexpectedly", work.src)
        })?;
        let mut settings_cause = None;
        if let Some(mut change) = result.settings_change {
            if let Some((lane, dir)) = lane {
                change.lane = Some(lane);
                change.dir = Some(dir);
            }
            settings_cause = Some(change.cause());
            self.host.pending_settings.push(change);
        }
        if matches!(result.outcome, Err(RunnerError::OperationInterrupted)) {
            job.trace.finish(End::Interrupted);
            self.uncertain = true;
            log::warn!(target: "bruk::workflow",
                "workflow.machine.interrupted {} reason=missing_reply", work.id.log_fields());
            return self.save(Phase::Running);
        }
        if !matches!(
            result.outcome,
            Err(RunnerError::Held(_) | RunnerError::HeldAtGate)
        ) {
            self.host.suspended.remove(&job.index);
        }
        if result.outcome.is_ok()
            && let Some(turn) = result.turn
            && self.record_turn(&work, job.index, turn)?
        {
            job.trace.suspend(End::Held);
            return Ok(());
        }
        if result.outcome.is_err() {
            self.lanes.stopped(&work.id);
        }
        let raw = match result.outcome {
            Err(error @ RunnerError::ConversationLost(_)) => {
                job.trace.finish(End::Failure);
                return self.lost_conversation(job.index, error.to_string());
            }
            Err(RunnerError::Stopped) => {
                job.trace.finish(End::Cancelled);
                self.env.control.stop();
                return Ok(());
            }
            Err(RunnerError::Held(mut hold)) => {
                job.trace.suspend(if hold.quiet.is_some() {
                    End::Timeout
                } else {
                    End::Held
                });
                hold.ahead = controls::agents(self.env.request, &self.session)?;
                // Held before the step, after a session of its own changed the agents' settings:
                // they are reviewed first, as `check_access` has it for every agent step.
                if hold.step_status().is_none()
                    && let Some(cause) = settings_cause
                {
                    hold.hold = AgentHold {
                        needs_sign_in: false,
                        cause,
                    };
                    hold.settings_changed = true;
                }
                self.held.get_or_insert(hold);
                self.journal.undispatched(&work.id);
                return self.save(Phase::Running);
            }
            Err(RunnerError::Suspended(turn)) => {
                job.trace.finish(End::Held);
                self.host.suspended.insert(job.index, *turn);
                self.journal.undispatched(&work.id);
                return self.save(Phase::Running);
            }
            Err(RunnerError::HeldAtGate) => {
                job.trace.finish(End::Held);
                self.journal.undispatched(&work.id);
                return self.save(Phase::Running);
            }
            Err(e) => {
                let code = match e {
                    RunnerError::Secret(_) => "secret_resolution",
                    RunnerError::Mcp(_) => "mcp",
                    RunnerError::ModuleStep(_) => "module_step",
                    RunnerError::AgentModule(_) => "agent",
                    RunnerError::Worktree(_) => "workspace",
                    RunnerError::CompositeNotFound(_) => "composite_not_found",
                    RunnerError::Process(_) if matches!(desc.operation, Operation::Shell) => {
                        "shell_execution"
                    }
                    RunnerError::Process(_)
                        if matches!(desc.operation, Operation::Comment | Operation::Status) =>
                    {
                        "issue_source"
                    }
                    _ => "execution",
                };
                self.failed(&work.id, job.index, code);
                Err(e.to_string())
            }
            Ok(output) => match completed(&work, &desc, output) {
                Ok(mut value) => match self.lanes.complete(&work.id, &mut value) {
                    Ok(()) => Ok(value),
                    Err(issue) => {
                        if let Some(moved) = issue.moved {
                            let mut hold = self.workspace_hold(&work, issue.message)?;
                            job.trace.finish(End::Held);
                            hold.moved = Some(moved);
                            self.held.get_or_insert(hold);
                            self.journal.undispatched(&work.id);
                            return self.save(Phase::Running);
                        }
                        self.failed(&work.id, job.index, "workspace");
                        Err(issue.message)
                    }
                },
                Err(error) => {
                    self.failed(&work.id, job.index, "invalid_output");
                    self.lanes.stopped(&work.id);
                    Err(error)
                }
            },
        };
        if let Some(logs) = &mut self.logs {
            logs.completed(&work.id, &job.trace);
        }
        job.trace.completed(&raw, &desc.operation, waited_ns);
        let event = match raw {
            Ok(value) => Event::Completed(work.id, value),
            Err(message) => Event::Failed(
                work.id,
                json!({"message":self.env.redactor.redact(&message),"code":"execution"}),
            ),
        };
        self.apply(event)
    }
}

pub(crate) fn published(env: &StepEnv<'_>, url: &str) {
    use factory_workflows::run_facts::{self, RunFact};
    let url = env.redactor.redact(url.trim());
    let url = match &env.request.secret_resolver {
        Some(resolver) => resolver.handled_secrets().redact(&url),
        None => url,
    };
    if run_facts::pull_request(&url).is_some() {
        let _ = env.tx.send(RunnerEvent::Recorded {
            fact: Box::new(RunFact::PullRequestV1 { url }),
        });
    }
}

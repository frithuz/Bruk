//! Execute a frozen workflow against the available implementations. Only
//! the statechart chooses transitions. The host supplies the clock and raw
//! outcomes of the operations exposed by `pending`.

mod artifacts;
pub use artifacts::ArtifactVisit;
mod lanes;
pub use lanes::Lane;
mod preflight;
mod snapshot;
pub use snapshot::Snapshot;
#[cfg(test)]
mod tests;

use factory_workflows::{
    NodePath, RUN_TITLE_INPUT,
    chart::Document,
    events::Observation,
    frozen::Frozen,
    machine::{Event, Machine, Run, Status, Work, WorkId},
    registry::{Descriptor, Operation, Registry, parameter_port},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    pub work: Work,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub result: VisitResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<ArtifactVisit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VisitResult {
    Pending,
    Completed(Value),
    Failed(Value),
    Canceled,
}

struct Child {
    parent: NodePath,
    invocation: Work,
    run: Run,
}

pub struct Execution {
    artifact_store: Option<std::sync::Arc<dyn crate::journal::Store>>,
    frozen: Frozen,
    registry: Registry,
    root: Run,
    children: BTreeMap<NodePath, Child>,
    machines: BTreeMap<String, Machine>,
    pending: Vec<Work>,
    outstanding: BTreeMap<WorkId, usize>,
    history: Vec<Visit>,
    emitted: Vec<Value>,
    taken: Vec<factory_workflows::route::Taken>,
    outcomes: Vec<factory_workflows::route::Outcome>,
    observed: Vec<Observation>,
}

fn compile_children(
    frozen: &Frozen,
    registry: &Registry,
) -> Result<BTreeMap<String, Machine>, String> {
    frozen
        .composites
        .iter()
        .map(|(id, definition)| {
            let machine = registry
                .compile(&definition.document()?)
                .map_err(|e| format!("{id}: {e}"))?;
            Ok((id.clone(), machine))
        })
        .collect()
}

impl Execution {
    pub fn start(
        frozen: Frozen,
        live: &Registry,
        run_id: impl Into<String>,
        inputs: Value,
        now_ms: u64,
    ) -> Result<Self, String> {
        let registry = frozen.registry(live)?;
        let doc = frozen.workflow.document()?;
        let machine = registry.compile(&doc).map_err(|e| e.to_string())?;
        let machines = compile_children(&frozen, &registry)?;
        let inputs = root_inputs(&doc, inputs)?;
        let mut root = machine.start(run_id, inputs, now_ms)?;
        let emitted = root.take_emitted();
        let mut execution = Self {
            artifact_store: None,
            taken: root.take_route(),
            outcomes: vec![],
            observed: root.take_observations(),
            frozen,
            registry,
            root,
            machines,
            emitted,
            children: BTreeMap::new(),
            pending: vec![],
            outstanding: BTreeMap::new(),
            history: vec![],
        };
        execution.sync()?;
        Ok(execution)
    }

    /// Turn-local deltas and the current frame configuration. No guard
    /// is re-evaluated, including when a workflow is restored.
    pub fn take_route(&mut self) -> factory_workflows::route::Route {
        factory_workflows::route::Route {
            taken: std::mem::take(&mut self.taken),
            outcomes: std::mem::take(&mut self.outcomes),
            frames: std::iter::once(&self.root)
                .chain(self.children.values().map(|c| &c.run))
                .filter_map(Run::route_frame)
                .collect(),
            requests: Default::default(),
        }
    }

    pub fn frozen(&self) -> &Frozen {
        &self.frozen
    }
    pub fn pending(&self) -> &[Work] {
        &self.pending
    }

    /// Recheck an exact attempt and obtain its resolved operation for the executor.
    pub fn descriptor(&self, id: &WorkId) -> Result<&Descriptor, String> {
        let job = self
            .pending
            .iter()
            .find(|job| &job.id == id)
            .ok_or_else(|| {
                log::debug!(target:"bruk::workflow", "workflow.machine.stale {} reason=not_pending", id.log_fields());
                "No such pending attempt"
            })?;
        self.registry.resolve(&job.src)
    }

    fn frame(&self, path: &NodePath) -> Option<&Run> {
        if path.is_empty() {
            Some(&self.root)
        } else {
            self.children.get(path).map(|child| &child.run)
        }
    }

    fn frame_mut(&mut self, path: &NodePath) -> Option<&mut Run> {
        if path.is_empty() {
            Some(&mut self.root)
        } else {
            self.children.get_mut(path).map(|child| &mut child.run)
        }
    }

    pub fn conversation_scope(&self, id: &WorkId) -> Result<crate::conversation::Scope, String> {
        let owner = self.owner(id)?;
        Ok(crate::conversation::Scope {
            frame: self
                .children
                .get(&owner)
                .map(|child| child.invocation.id.attempt.clone()),
            lanes: self.lane_stack(id)?,
        })
    }

    pub fn owner(&self, id: &WorkId) -> Result<NodePath, String> {
        self.descriptor(id)?;
        if self.root.is_pending(id) {
            return Ok(NodePath::new());
        }
        self.children
            .iter()
            .find(|(_, child)| child.run.is_pending(id))
            .map(|(path, _)| path.clone())
            .ok_or_else(|| "No such pending attempt".into())
    }

    pub fn apply(&mut self, event: Event) -> Result<Vec<Value>, String> {
        match &event {
            Event::Time(now) => self.advance(*now)?,
            Event::Completed(id, _) | Event::Failed(id, _) => {
                self.deliver(&self.owner(id)?, event)?
            }
            Event::External(_) => self.deliver(&NodePath::new(), event)?,
        }
        self.sync()?;
        Ok(self.take_emitted())
    }

    fn deliver(&mut self, path: &NodePath, event: Event) -> Result<(), String> {
        match &event {
            Event::Completed(id, output) => {
                // Exit codes are numeric. Other fields can contain arbitrary provider data.
                if let Some(code) = output.get("exit_code").and_then(Value::as_i64) {
                    log::debug!(target:"bruk::workflow",
                        "workflow.machine.outcome {} result=completed exit_code={code}", id.log_fields());
                } else {
                    log::debug!(target:"bruk::workflow", "workflow.machine.outcome {} result=completed", id.log_fields());
                }
            }
            Event::Failed(id, _) => {
                log::debug!(target:"bruk::workflow", "workflow.machine.outcome {} result=error", id.log_fields())
            }
            Event::Time(now)
                if self
                    .frame(path)
                    .and_then(Run::next_deadline)
                    .is_some_and(|d| d <= *now) =>
            {
                log::trace!(target:"bruk::workflow", "workflow.machine.timer run_id={} scope={} time_ms={now}",
                    self.run_id().escape_debug(), path.to_string().escape_debug())
            }
            _ => {}
        }
        let frame = self.frame_mut(path).ok_or("No such active scope")?;
        let emitted = frame.apply(event.clone())?;
        let taken = frame.take_route();
        let observed = frame.take_observations();
        self.taken.extend(taken);
        self.observed.extend(observed);
        match event {
            Event::Completed(id, data) => self.finish(&id, VisitResult::Completed(data)),
            Event::Failed(id, data) => self.finish(&id, VisitResult::Failed(data)),
            _ => {}
        }
        self.collect(path, emitted);
        Ok(())
    }

    fn collect(&mut self, path: &NodePath, mut events: Vec<Value>) {
        if !path.is_empty() {
            for event in &mut events {
                if event["type"] == "bruk.skipped" {
                    for key in ["path", "branch"] {
                        if let Some(relative) = event[key].as_str() {
                            event[key] = if relative.is_empty() {
                                path.to_string()
                            } else {
                                format!("{path}/{relative}")
                            }
                            .into();
                        }
                    }
                }
            }
        }
        self.emitted.extend(events);
    }

    /// Advance parents before children at the same deadline. Exiting a
    /// composite on timeout withdraws its children before their timers run.
    fn advance(&mut self, target: u64) -> Result<(), String> {
        // The adapter bounds each delivery. A single large clock jump can
        // itself cause many deliveries by re-entering a short timed wait.
        // Count due deadlines in this turn, independent of elapsed time.
        let mut remaining = 1_000usize;
        loop {
            let deadline = self.next_deadline().filter(|d| *d <= target);
            if deadline.is_some() {
                remaining = remaining.checked_sub(1).ok_or_else(|| {
                    let mut states = self.active_states();
                    for child in self.children.values() {
                        states.extend(child.run.active_states());
                    }
                    format!(
                        "Timer transition budget exhausted in one turn. Active states [{}]",
                        states.join(", ")
                    )
                })?;
            }
            let now = deadline.unwrap_or(target);
            let paths: Vec<_> = self.children.keys().cloned().collect();
            self.deliver(&NodePath::new(), Event::Time(now))?;
            self.sync()?;
            for path in paths {
                if self.children.contains_key(&path) {
                    self.deliver(&path, Event::Time(now))?;
                    self.sync()?;
                }
            }
            // Even when no timers remain, live frames must reach the
            // requested time before the host can deliver another outcome.
            if now == target || self.status() != Status::Active {
                break;
            }
            if self.next_deadline().is_some_and(|d| d <= now) {
                return Err("Automatic timer loop made no progress".into());
            }
        }
        Ok(())
    }

    /// Drain after committing a turn, including observations in children
    /// that have already completed. Snapshots never replay observations.
    pub fn take_observations(&mut self) -> Vec<Observation> {
        std::mem::take(&mut self.observed)
    }

    pub fn take_emitted(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.emitted)
    }

    pub fn reissue(&mut self, id: &WorkId) -> Result<WorkId, String> {
        let path = self.owner(id)?;
        let replacement = self
            .frame_mut(&path)
            .ok_or("Missing retry scope")?
            .reissue(id)?;
        self.sync()?;
        log::debug!(target:"bruk::workflow",
            "workflow.machine.reissued {} previous_attempt={}", replacement.log_fields(), id.attempt.escape_debug());
        Ok(replacement)
    }

    /// Retry Step restores a pending checkpoint. Preserve the actual prior
    /// outcome (including nonzero exits) in place of the synthetic withdrawal.
    pub fn retry_failed(&mut self, previous: &Visit) -> Result<WorkId, String> {
        let id = &previous.work.id;
        let index = *self.outstanding.get(id).ok_or("Missing retry attempt")?;
        if previous.ended_ms.is_none() || self.history[index].work != previous.work {
            return Err("Invalid previous attempt".into());
        }
        let fresh = self.reissue(id)?;
        self.history[index] = previous.clone();
        Ok(fresh)
    }

    pub fn stop(&mut self) -> Result<(), String> {
        self.root.stop()?;
        self.sync()
    }

    fn finish(&mut self, id: &WorkId, result: VisitResult) {
        if let Some(index) = self.outstanding.remove(id) {
            let visit = &mut self.history[index];
            if matches!(result, VisitResult::Canceled) {
                log::debug!(target:"bruk::workflow", "workflow.machine.withdrawn {}", id.log_fields());
            }
            use factory_workflows::route::{Outcome, ResultKind};
            let mut outcome = Outcome {
                attempt: id.attempt.clone(),
                path: id.path.clone(),
                result: match result {
                    VisitResult::Completed(_) => ResultKind::Completed,
                    VisitResult::Failed(_) => ResultKind::Failed,
                    VisitResult::Canceled => ResultKind::Canceled,
                    VisitResult::Pending => unreachable!("finish requires a settled visit"),
                },
                exit_code: None,
                choice: None,
            };
            if let VisitResult::Completed(output) = &result {
                match visit.work.src.as_str() {
                    "bruk.shell" => outcome.exit_code = output["exit_code"].as_i64(),
                    "bruk.gate" => outcome.choice = output["choice"].as_str().map(str::to_owned),
                    _ => {}
                }
            }
            self.outcomes.push(outcome);
            visit.result = result;
            visit.ended_ms = Some(self.root.now());
        }
    }

    fn current(&self) -> Vec<(NodePath, Work)> {
        let mut jobs: Vec<_> = self
            .root
            .pending()
            .iter()
            .map(|w| (NodePath::new(), w.clone()))
            .collect();
        for (path, child) in &self.children {
            jobs.extend(
                child
                    .run
                    .pending()
                    .iter()
                    .map(|w| (path.clone(), w.clone())),
            );
        }
        jobs
    }

    fn withdraw_children(&mut self) {
        // Paths sort an ancestor before its descendants.
        for path in self.children.keys().cloned().collect::<Vec<_>>() {
            let child = &self.children[&path];
            if !self
                .frame(&child.parent)
                .is_some_and(|parent| parent.is_pending(&child.invocation.id))
            {
                self.children.remove(&path);
            }
        }
    }

    /// Start named child machines in memory. Only leaf work reaches the
    /// host. A child that reaches final immediately can itself settle a
    /// parent, so bound this automatic chain independently of event turns.
    fn sync(&mut self) -> Result<(), String> {
        for _ in 0..1000 {
            self.withdraw_children();
            if let Some((path, _)) = self
                .children
                .iter()
                .find(|(_, child)| child.run.status() != Status::Active)
            {
                let child = &self.children[path];
                let descriptor = self.registry.resolve(&child.invocation.src)?;
                let mut event = child_result(&child.run, descriptor, child.invocation.id.clone());
                if let Event::Completed(id, published) = &mut event
                    && let Err(message) = self.child_outputs(child, descriptor, published)
                {
                    event = Event::Failed(
                        id.clone(),
                        json!({"code":"artifact_output","message":message}),
                    );
                }
                let child = self.children.remove(&path.clone()).unwrap();
                if let Event::Failed(id, _) = &event {
                    log_composite_failure(id, "child");
                }
                self.deliver(&child.parent, event)?;
                continue;
            }
            let jobs = self.current();
            let stale: Vec<_> = self
                .outstanding
                .keys()
                .filter(|id| !jobs.iter().any(|(_, job)| &job.id == *id))
                .cloned()
                .collect();
            for id in stale {
                self.finish(&id, VisitResult::Canceled);
            }
            self.pending.clear();
            let mut mounted = false;
            for (parent, job) in jobs {
                let descriptor = self.registry.resolve(&job.src)?;
                if self.frozen.bindings.get(&job.src) != Some(&descriptor.operation) {
                    return Err(format!(
                        "Work is not bound to the frozen source '{}'",
                        job.src
                    ));
                }
                if !self.outstanding.contains_key(&job.id) {
                    log::trace!(target:"bruk::workflow",
                        "workflow.machine.pending {} src={}", job.id.log_fields(), job.src.escape_debug());
                    let artifacts = self.artifact_visit(&parent, &job, descriptor)?;
                    self.outstanding.insert(job.id.clone(), self.history.len());
                    self.history.push(Visit {
                        work: job.clone(),
                        started_ms: self.root.now(),
                        ended_ms: None,
                        result: VisitResult::Pending,
                        artifacts,
                    });
                }
                let Operation::Composite(canonical) = &descriptor.operation else {
                    self.pending.push(job);
                    continue;
                };
                let path = job.id.path.clone();
                if self.children.contains_key(&path) {
                    continue;
                }
                // A composite runs here and never reaches the runner's step dispatcher.
                log::info!(target: "bruk::workflow",
                    "workflow.step.start {} step_index=- step={} kind={} lane=-",
                    job.id.log_fields(), job.invoke_id.escape_debug(), job.src.escape_debug());
                let machine = self
                    .machines
                    .get(canonical)
                    .ok_or_else(|| {
                        log_composite_failure(&job.id, "missing_definition");
                        "Missing composite definition"
                    })?
                    .under_call(self.frame(&parent).ok_or("Missing composite caller")?, &job);
                let input = match self.child_input(&parent, &job, descriptor, None) {
                    Ok(input) => input,
                    Err(message) => {
                        log_composite_failure(&job.id, "binding");
                        self.deliver(
                            &parent,
                            Event::Failed(
                                job.id,
                                json!({"code":"artifact_input","message":message}),
                            ),
                        )?;
                        mounted = true;
                        break;
                    }
                };
                if let Some(files) = &mut self.history[self.outstanding[&job.id]].artifacts {
                    files.inputs = Some(artifacts::versions(&input["artifacts"]));
                }
                match machine.start(&job.id.run_id, input, self.root.now()) {
                    Ok(mut run) => {
                        self.collect(&path, run.take_emitted());
                        self.taken.extend(run.take_route());
                        self.observed.extend(run.take_observations());
                        self.children.insert(
                            path,
                            Child {
                                parent,
                                invocation: job,
                                run,
                            },
                        );
                    }
                    Err(message) => {
                        log_composite_failure(&job.id, "startup");
                        self.deliver(&parent, Event::Failed(job.id, json!({"message":message})))?;
                        mounted = true;
                        break;
                    }
                }
                mounted = true;
            }
            if !mounted {
                return Ok(());
            }
        }
        self.pending.clear();
        Err("Automatic composite invocation limit exceeded".into())
    }

    pub fn scope(&self, path: &NodePath) -> Option<&Value> {
        self.frame(path).map(Run::context)
    }
    pub fn status(&self) -> Status {
        self.root.status()
    }
    pub fn context(&self) -> &Value {
        self.root.context()
    }
    pub fn value(&self) -> Value {
        self.root.value()
    }
    pub fn output(&self) -> Option<&Value> {
        self.root.output()
    }
    pub fn error(&self) -> Option<&Value> {
        self.root.error()
    }
    pub fn history(&self) -> &[Visit] {
        &self.history
    }
    pub fn next_deadline(&self) -> Option<u64> {
        self.root
            .next_deadline()
            .into_iter()
            .chain(
                self.children
                    .values()
                    .filter_map(|child| child.run.next_deadline()),
            )
            .min()
    }
    pub fn now(&self) -> u64 {
        self.root.now()
    }
    pub fn active_states(&self) -> Vec<&str> {
        self.root.active_states()
    }
}

fn root_inputs(doc: &Document, mut inputs: Value) -> Result<Value, String> {
    let values = inputs
        .as_object_mut()
        .ok_or("Expected an object of workflow inputs")?;
    let declared = &doc.metadata().inputs;
    if let Some(title) = values.remove(RUN_TITLE_INPUT) {
        if values.contains_key("run") {
            return Err("Ambiguous run title".into());
        }
        values.insert("run".into(), json!({"title":title}));
    }
    for (name, value) in values.iter() {
        if name == "run"
            && value
                .as_object()
                .is_some_and(|obj| obj.len() == 1 && value["title"].is_string())
        {
            continue;
        }
        if !declared.contains_key(name) {
            return Err(format!("Unknown workflow input '{name}'"));
        }
    }
    for (name, p) in declared {
        let port = parameter_port(name, p)?;
        if !values.contains_key(name)
            && let Some(default) = &p.default
        {
            values.insert(name.clone(), default.clone());
        }
        match values.get(name) {
            Some(value)
                if !port.value_type.accepts(value)
                    || p.required
                        && (value.is_null()
                            || value.as_str().is_some_and(|s| s.trim().is_empty())) =>
            {
                return Err(format!(
                    "Input '{name}' must be {}",
                    port.value_type.describe()
                ));
            }
            None if p.required => return Err(format!("Missing required input '{name}'")),
            _ => {}
        }
    }
    Ok(inputs)
}

fn log_composite_failure(id: &WorkId, err: &str) {
    log::warn!(target: "bruk::workflow",
        "workflow.step.failed {} step_index=- step={} retryable=false err={err}",
        id.log_fields(), id.path.id().unwrap_or("-").escape_debug());
}

fn child_result(run: &Run, desc: &Descriptor, id: WorkId) -> Event {
    if run.status() != Status::Done {
        return Event::Failed(
            id,
            run.error()
                .cloned()
                .unwrap_or_else(|| json!({"message":"Child stopped"})),
        );
    }
    let mut published = json!({});
    for (name, port) in &desc.outputs {
        let Some(value) = run
            .output()
            .and_then(|v| v.get(name))
            .filter(|v| port.value_type.accepts(v))
        else {
            return Event::Failed(
                id,
                json!({"message":format!("Missing or invalid child output '{name}'")}),
            );
        };
        published[name] = value.clone();
    }
    Event::Completed(id, published)
}

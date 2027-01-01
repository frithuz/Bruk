//! In-memory statechart adapter. A machine is immutable and shared. Each
//! run owns its actors, pending work and clock. Applying an event never
//! launches work, reads time, or chooses a transition outside the runtime.

mod bindings;
mod budget;
mod paths;
#[cfg(test)]
mod tests;
mod trace;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use xmachines_runtime::{Actor, InitOptions, Machine as Runtime, work};

use crate::NodePath;
pub use bindings::Bindings;
pub use paths::invocation_paths;

/// Check MachineJSON structure and targets without running or binding code.
pub fn validate(json: &Value) -> Result<(), String> {
    check_durations(json, "$")?;
    Runtime::<Value, Value>::references(json)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

// 8.0.1 probes "ms" and "s" by slicing at byte offsets. Check just
// the strings the loader may parse as durations, never user payloads.
fn check_durations(state: &Value, path: &str) -> Result<(), String> {
    fn check(text: &str, path: &str) -> Result<(), String> {
        let text = text.trim();
        for width in [2, 1] {
            if !text.is_char_boundary(text.len().saturating_sub(width)) {
                return Err(format!(
                    "Expected a duration or delay name with an ASCII suffix at {path}"
                ));
            }
        }
        Ok(())
    }

    if path == "$"
        && let Some(delays) = state["delays"].as_object()
    {
        for (key, item) in delays {
            if let Some(text) = item.get("duration").unwrap_or(item).as_str() {
                check(text, &format!("$.delays.{key}"))?;
            }
        }
    }
    if let Some(after) = state["after"].as_object() {
        for key in after.keys() {
            check(key, &format!("{path}.after.{key}"))?;
        }
    }
    if let Some(text) = state["timeout"].as_str() {
        check(text, &format!("{path}.timeout"))?;
    }
    if let Some(invoke) = state.get("invoke") {
        let items = invoke
            .as_array()
            .map_or(std::slice::from_ref(invoke), Vec::as_slice);
        for (i, item) in items.iter().enumerate() {
            if let Some(text) = item["timeout"].as_str() {
                let at = if invoke.is_array() {
                    format!("{path}.invoke[{i}]")
                } else {
                    format!("{path}.invoke")
                };
                check(text, &format!("{at}.timeout"))?;
            }
        }
    }
    if let Some(states) = state["states"].as_object() {
        for (name, child) in states {
            check_durations(child, &format!("{path}.states.{name}"))?;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct Machine {
    budget: budget::Budget,
    trace: Option<trace::Trace>,
    definition: Arc<Runtime<Value, Value>>,
    project: Option<fn(&Value) -> Value>,
    paths: Arc<BTreeMap<String, NodePath>>,
}

impl Machine {
    pub fn compile(chart: &Value, bindings: &Bindings) -> Result<Self, String> {
        check_durations(chart, "$")?;
        // A macrostep is otherwise unbounded. Preserve smaller authored limits.
        const MAX_ITERATIONS: u64 = 1_000;
        let mut chart = chart.clone();
        if let Some(root) = chart.as_object_mut()
            && let Some(options) = root
                .entry("options")
                .or_insert_with(|| json!({}))
                .as_object_mut()
        {
            let limit = options
                .entry("maxIterations")
                .or_insert_with(|| json!(MAX_ITERATIONS));
            if limit.as_u64().is_some_and(|n| n > MAX_ITERATIONS) {
                *limit = json!(MAX_ITERATIONS);
            }
        }
        let mut paths =
            invocation_paths(&chart).map_err(|(at, message)| format!("{at}: {message}"))?;
        for (id, path) in &bindings.paths {
            if path.id() != Some(id.as_str()) || !paths.contains_key(id) {
                return Err(format!("Invalid path binding for invocation {id}"));
            }
            paths.insert(id.clone(), path.clone());
        }
        let runtime =
            Runtime::from_json(&chart, &bindings.registry()?).map_err(|e| e.to_string())?;
        Ok(Self {
            definition: Arc::new(runtime),
            budget: budget::Budget::new(&chart),
            trace: None,
            project: bindings.project,
            paths: Arc::new(paths),
        })
    }

    /// Reuse the compiled definition at a nested invocation path.
    pub fn under(&self, parent: &NodePath) -> Self {
        let paths = self
            .paths
            .iter()
            .map(|(id, local)| {
                let mut path = parent.clone();
                for part in local.ids() {
                    path.push(part);
                }
                (id.clone(), path)
            })
            .collect();
        Self {
            paths: Arc::new(paths),
            trace: self.trace.as_ref().map(|trace| trace.under(parent)),
            ..self.clone()
        }
    }

    pub fn start(
        &self,
        run_id: impl Into<String>,
        input: Value,
        now_ms: u64,
    ) -> Result<Run, String> {
        let run_id = run_id.into();
        if run_id.trim().is_empty() || now_ms > work::MAX_TIME {
            return Err("Expected a nonempty run ID and a clock within the supported range".into());
        }
        let options = InitOptions {
            execution_id: run_id.clone(),
            time: now_ms,
            input: Some(input),
            ..Default::default()
        };
        let (actor, failure) =
            bindings::evaluate(|| Actor::start_with(self.definition.clone(), options));
        if let Some(error) = failure {
            return Err(error);
        }
        let actor = actor.map_err(|e| self.budget.explain(&e.to_string()))?;
        if let Some(error) = actor.error() {
            return Err(self
                .budget
                .explain(&format!("Cannot start workflow: {error}")));
        }
        Run::new(self, run_id, actor, None)
    }

    /// Reconstitute a pending run. This never replays entry actions or starts work.
    pub fn restore(&self, checkpoint: &Checkpoint) -> Result<Run, String> {
        if checkpoint.run_id.trim().is_empty()
            || checkpoint.snapshot["executionId"] != checkpoint.run_id
        {
            return Err("Machine checkpoint belongs to a different run".into());
        }
        let actor = Actor::restore(self.definition.clone(), &checkpoint.snapshot)
            .map_err(|e| format!("Invalid machine checkpoint: {e}"))?;
        let mut run = Run::new(
            self,
            checkpoint.run_id.clone(),
            actor,
            Some(&checkpoint.outstanding),
        )?;
        if let Some(error) = &checkpoint.binding_error {
            if run.status() == Status::Active {
                return Err("Invalid terminal binding error".into());
            }
            run.diagnostic = Some(error.clone());
        }
        Ok(run)
    }
}

/// Opaque to callers. Persist alongside the frozen definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    run_id: String,
    snapshot: Value,
    outstanding: Vec<WorkId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding_error: Option<Value>,
}

impl Checkpoint {
    pub fn run_id(&self) -> &str {
        &self.run_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Active,
    Done,
    Error,
    Stopped,
}

/// A runtime ID alone can be reused after a rewind. Each new dispatch
/// gets a fresh attempt token generated independently of the snapshot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WorkId {
    pub run_id: String,
    pub path: NodePath,
    pub runtime_id: String,
    pub attempt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    pub id: WorkId,
    pub invoke_id: String,
    pub src: String,
    pub input: Value,
}

/// A nonzero exit or a negative gate answer is a completed result. Failure
/// means that the operation itself could not be performed.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Completed(WorkId, Value),
    Failed(WorkId, Value),
    Time(u64),
    External(Value),
}

pub struct Run {
    observed: Vec<crate::events::Observation>,
    taken: Vec<crate::route::Taken>,
    budget: budget::Budget,
    trace: Option<trace::Trace>,
    diagnostic: Option<Value>,
    run_id: String,
    actor: Actor<Value, Value>,
    project: Option<fn(&Value) -> Value>,
    visible: Option<Value>,
    paths: Arc<BTreeMap<String, NodePath>>,
    pending: Vec<Work>,
}

impl Run {
    fn new(
        machine: &Machine,
        run_id: String,
        actor: Actor<Value, Value>,
        restored: Option<&[WorkId]>,
    ) -> Result<Self, String> {
        let mut run = Run {
            budget: machine.budget.clone(),
            observed: vec![],
            taken: vec![],
            trace: machine.trace.clone(),
            diagnostic: None,
            run_id,
            actor,
            paths: machine.paths.clone(),
            project: machine.project,
            visible: None,
            pending: Vec::new(),
        };
        run.refresh(run.actor.work(), restored)?;
        if let Some(ids) = restored
            && !run.pending.iter().map(|job| &job.id).eq(ids)
        {
            return Err("Outstanding work does not match machine checkpoint".into());
        }
        run.trace_state(if restored.is_some() {
            "restore"
        } else {
            "start"
        });
        Ok(run)
    }

    fn refresh(
        &mut self,
        jobs: Vec<work::Work>,
        restored: Option<&[WorkId]>,
    ) -> Result<(), String> {
        self.diagnostic = self.actor.error().and_then(|e| self.budget.diagnostic(e));
        self.visible = self
            .project
            .zip(self.actor.context())
            .map(|(project, ctx)| project(ctx));
        let previous = std::mem::take(&mut self.pending);
        if self.status() != Status::Active {
            return Ok(());
        }
        let children = self.actor.children();
        for job in jobs {
            let work::Work::Invoke {
                id,
                actor,
                src,
                input,
            } = job
            else {
                return Err("Only invocations may request workflow work".into());
            };
            // Actor addresses are opaque. The root maps each address back
            // to its actual invoke.id even for concurrent calls to one src.
            let (invoke_id, _) = children
                .iter()
                .find(|(_, address)| *address == actor)
                .ok_or_else(|| format!("No active invocation for work {id}"))?;
            let path = self
                .paths
                .get(*invoke_id)
                .cloned()
                .ok_or_else(|| format!("Unknown invocation {invoke_id}"))?;
            let attempt = match restored {
                Some(ids) => ids
                    .get(self.pending.len())
                    .filter(|saved| Uuid::parse_str(&saved.attempt).is_ok())
                    .ok_or("Missing or invalid execution attempt in machine checkpoint")?
                    .attempt
                    .clone(),
                None => previous
                    .iter()
                    .find(|job| job.id.runtime_id == id && job.id.path == path)
                    .map_or_else(|| Uuid::new_v4().to_string(), |job| job.id.attempt.clone()),
            };
            self.pending.push(Work {
                id: WorkId {
                    run_id: self.run_id.clone(),
                    path,
                    runtime_id: id,
                    attempt,
                },
                invoke_id: (*invoke_id).to_owned(),
                src,
                input: input.unwrap_or_else(|| json!({})),
            });
        }
        Ok(())
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Local bound data for committed turns. Never checkpoint or replay it.
    pub fn take_observations(&mut self) -> Vec<crate::events::Observation> {
        std::mem::take(&mut self.observed)
    }

    pub fn take_emitted(&mut self) -> Vec<Value> {
        let events = self.actor.take_root_emitted();
        self.observations(events)
    }

    /// The qualified producer path inside this exact scope.
    pub fn invocation_path(&self, id: &str) -> Option<&NodePath> {
        self.paths.get(id)
    }

    pub fn pending(&self) -> &[Work] {
        &self.pending
    }

    /// Validate a provider callback, gate answer or cancellation against
    /// the exact outstanding attempt before recording any output or usage.
    pub fn is_pending(&self, id: &WorkId) -> bool {
        self.pending.iter().any(|job| &job.id == id)
    }

    /// Issue an intentional retry without touching other requests, even
    /// following a rewind to a point where the actor still awaited this work.
    /// Save the new checkpoint before dispatching the replacement.
    pub fn reissue(&mut self, id: &WorkId) -> Result<WorkId, String> {
        let job = self
            .pending
            .iter_mut()
            .find(|job| &job.id == id)
            .ok_or_else(|| format!("No outstanding work for {} in this attempt", id.path))?;
        job.id.attempt = Uuid::new_v4().to_string();
        Ok(job.id.clone())
    }

    /// Return events emitted by this turn. Refused events leave the run intact.
    /// A chart that fails handling an accepted result has status Error.
    pub fn apply(&mut self, event: Event) -> Result<Vec<Value>, String> {
        let tick =
            matches!(event, Event::Time(now) if self.next_deadline().is_none_or(|due| due > now));
        let input = match event {
            Event::Completed(id, data) => self.result(id, work::Outcome::Resolved, data)?,
            Event::Failed(id, data) => self.result(id, work::Outcome::Rejected, data)?,
            Event::Time(now) => json!({"kind":"time", "now":now}),
            Event::External(event) => {
                if event
                    .get("type")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    return Err("An external event needs a nonempty string type".into());
                }
                event
            }
        };
        if self.status() == Status::Error {
            return Err("The workflow has failed".into());
        }
        let (step, failure) = bindings::evaluate(|| self.actor.apply(&[input]));
        if let Some(error) = failure {
            self.stop()?;
            self.diagnostic = Some(json!({"message":error}));
            return Ok(Vec::new());
        }
        let step = step.map_err(|e| self.budget.explain(e.message()))?;
        // Before refresh the selected invocation still has the attempt
        // that produced this event, even on an immediate self-transition.
        let events = self.observations(step.emitted);
        self.refresh(step.work, None)?;
        if !tick {
            self.trace_state("event");
        }
        Ok(events)
    }

    fn result(&self, id: WorkId, outcome: work::Outcome, data: Value) -> Result<Value, String> {
        if !self.is_pending(&id) {
            return Err(format!(
                "No outstanding work for {} in this attempt",
                id.path
            ));
        }
        Ok(work::Input::Work {
            id: id.runtime_id,
            outcome,
            data: Some(data),
        }
        .to_json())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        bindings::evaluate(|| self.actor.stop())
            .0
            .map_err(|e| e.to_string())?;
        self.trace_stopped_loops();
        self.pending.clear();
        Ok(())
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            run_id: self.run_id.clone(),
            snapshot: self.actor.persist(),
            binding_error: self
                .diagnostic
                .clone()
                .filter(|_| self.actor.status() != xmachines_runtime::Status::Error),
            outstanding: self.pending.iter().map(|job| job.id.clone()).collect(),
        }
    }

    pub fn status(&self) -> Status {
        if self.diagnostic.is_some() {
            return Status::Error;
        }
        match self.actor.status() {
            xmachines_runtime::Status::Active => Status::Active,
            xmachines_runtime::Status::Done => Status::Done,
            xmachines_runtime::Status::Error => Status::Error,
            xmachines_runtime::Status::Stopped => Status::Stopped,
        }
    }

    pub fn context(&self) -> &Value {
        self.visible
            .as_ref()
            .or_else(|| self.actor.context())
            .unwrap_or(&Value::Null)
    }

    pub fn value(&self) -> Value {
        self.actor.value().unwrap_or(Value::Null)
    }

    pub fn output(&self) -> Option<&Value> {
        self.actor.output()
    }

    pub fn error(&self) -> Option<&Value> {
        self.diagnostic.as_ref().or_else(|| self.actor.error())
    }

    pub fn next_deadline(&self) -> Option<u64> {
        (self.status() == Status::Active)
            .then(|| self.actor.next_deadline())
            .flatten()
    }

    pub fn now(&self) -> u64 {
        self.actor.now()
    }

    /// Entry count of a parallel state in this machine, preserved on restore.
    pub fn parallel_visit(&self, path: &NodePath) -> Option<u64> {
        self.actor.context()?[format!("begin/{path}")]["visit"].as_u64()
    }

    pub fn active_states(&self) -> Vec<&str> {
        self.actor.configuration()
    }
}

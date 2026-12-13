//! In-memory statechart adapter. A machine is immutable and shared. Each
//! run owns its actors, pending work and clock. Applying an event never
//! launches work, reads time, or chooses a transition outside the runtime.

mod bindings;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xmachines_runtime::{Actor, InitOptions, Machine as Runtime, work};

use crate::NodePath;
pub use bindings::Bindings;

/// Check MachineJSON structure and targets without running or binding code.
pub fn validate(json: &Value) -> Result<(), String> {
    Runtime::<Value, Value>::references(json)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[derive(Clone)]
pub struct Machine {
    definition: Arc<Runtime<Value, Value>>,
    paths: Arc<BTreeMap<String, NodePath>>,
}

impl Machine {
    pub fn compile(chart: &Value, bindings: &Bindings) -> Result<Self, String> {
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
        let runtime =
            Runtime::from_json(&chart, &bindings.registry()?).map_err(|e| e.to_string())?;
        Ok(Self {
            definition: Arc::new(runtime),
            paths: Arc::new(bindings.paths.clone()),
        })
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
        let actor =
            Actor::start_with(self.definition.clone(), options).map_err(|e| e.to_string())?;
        if let Some(error) = actor.error() {
            return Err(format!("Cannot start workflow: {error}"));
        }
        Run::new(self, run_id, actor)
    }

    /// Reconstitute a pending run. This never replays entry actions or starts work.
    pub fn restore(&self, checkpoint: &Checkpoint) -> Result<Run, String> {
        let actor = Actor::restore(self.definition.clone(), &checkpoint.snapshot)
            .map_err(|e| format!("Invalid machine checkpoint: {e}"))?;
        Run::new(self, checkpoint.run_id.clone(), actor)
    }
}

/// Opaque to callers. Persist alongside the frozen definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    run_id: String,
    snapshot: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Active,
    Done,
    Error,
    Stopped,
}

/// Identifies one outstanding request. Multiple invocations may share a path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WorkId {
    pub run_id: String,
    pub path: NodePath,
    pub runtime_id: String,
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
    run_id: String,
    actor: Actor<Value, Value>,
    paths: Arc<BTreeMap<String, NodePath>>,
    pending: Vec<Work>,
}

impl Run {
    fn new(machine: &Machine, run_id: String, actor: Actor<Value, Value>) -> Result<Self, String> {
        let mut run = Run {
            run_id,
            actor,
            paths: machine.paths.clone(),
            pending: Vec::new(),
        };
        run.refresh(run.actor.work())?;
        Ok(run)
    }

    fn refresh(&mut self, jobs: Vec<work::Work>) -> Result<(), String> {
        self.pending.clear();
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
                .unwrap_or_else(|| NodePath::new().child(invoke_id));
            self.pending.push(Work {
                id: WorkId {
                    run_id: self.run_id.clone(),
                    path,
                    runtime_id: id,
                },
                invoke_id: (*invoke_id).to_owned(),
                src,
                input: input.unwrap_or_else(|| json!({})),
            });
        }
        Ok(())
    }

    pub fn pending(&self) -> &[Work] {
        &self.pending
    }

    /// Return events emitted by this turn. Refused events leave the run intact.
    /// A chart that fails handling an accepted result has status Error.
    pub fn apply(&mut self, event: Event) -> Result<Vec<Value>, String> {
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
        let step = self
            .actor
            .apply(&[input])
            .map_err(|e| e.message().to_owned())?;
        self.refresh(step.work)?;
        Ok(step.emitted)
    }

    fn result(&self, id: WorkId, outcome: work::Outcome, data: Value) -> Result<Value, String> {
        if !self.pending.iter().any(|job| job.id == id) {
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
        self.actor.stop().map_err(|e| e.to_string())?;
        self.pending.clear();
        Ok(())
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            run_id: self.run_id.clone(),
            snapshot: self.actor.persist(),
        }
    }

    pub fn status(&self) -> Status {
        match self.actor.status() {
            xmachines_runtime::Status::Active => Status::Active,
            xmachines_runtime::Status::Done => Status::Done,
            xmachines_runtime::Status::Error => Status::Error,
            xmachines_runtime::Status::Stopped => Status::Stopped,
        }
    }

    pub fn context(&self) -> &Value {
        self.actor.context().unwrap_or(&Value::Null)
    }

    pub fn value(&self) -> Value {
        self.actor.value().unwrap_or(Value::Null)
    }

    pub fn output(&self) -> Option<&Value> {
        self.actor.output()
    }

    pub fn error(&self) -> Option<&Value> {
        self.actor.error()
    }

    pub fn next_deadline(&self) -> Option<u64> {
        (self.status() == Status::Active)
            .then(|| self.actor.next_deadline())
            .flatten()
    }

    pub fn now(&self) -> u64 {
        self.actor.now()
    }

    pub fn active_states(&self) -> Vec<&str> {
        self.actor.configuration()
    }
}

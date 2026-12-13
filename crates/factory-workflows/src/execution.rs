//! Execute a frozen workflow against the available implementations. Only
//! the statechart chooses transitions. The host supplies the clock and raw
//! outcomes of the operations exposed by `pending`.

#[cfg(test)]
mod tests;

use crate::{
    RUN_TITLE_INPUT,
    chart::Document,
    frozen::Frozen,
    machine::{Event, Run, Status, Work, WorkId},
    registry::{Descriptor, Registry, parameter_port},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    pub work: Work,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub result: VisitResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VisitResult {
    Pending,
    Completed(Value),
    Failed(Value),
    Canceled,
}

pub struct Execution {
    frozen: Frozen,
    registry: Registry,
    root: Run,
    history: Vec<Visit>,
    emitted: Vec<Value>,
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
        let inputs = root_inputs(&doc, inputs)?;
        let mut root = machine.start(run_id, inputs, now_ms)?;
        let emitted = root.take_emitted();
        let mut execution = Self {
            frozen,
            registry,
            root,
            emitted,
            history: Vec::new(),
        };
        execution.sync()?;
        Ok(execution)
    }

    pub fn frozen(&self) -> &Frozen {
        &self.frozen
    }

    pub fn pending(&self) -> &[Work] {
        self.root.pending()
    }

    /// Recheck an exact attempt and obtain its resolved operation for the executor.
    pub fn descriptor(&self, id: &WorkId) -> Result<&Descriptor, String> {
        let job = self
            .pending()
            .iter()
            .find(|job| &job.id == id)
            .ok_or("No such pending attempt")?;
        self.registry.resolve(&job.src)
    }

    pub fn apply(&mut self, event: Event) -> Result<Vec<Value>, String> {
        let emitted = self.root.apply(event.clone())?;
        match event {
            Event::Completed(id, value) => self.finish(&id, VisitResult::Completed(value)),
            Event::Failed(id, error) => self.finish(&id, VisitResult::Failed(error)),
            Event::Time(_) | Event::External(_) => {}
        }
        self.emitted.extend(emitted);
        self.sync()?;
        Ok(self.take_emitted())
    }

    pub fn take_emitted(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.emitted)
    }

    pub fn reissue(&mut self, id: &WorkId) -> Result<WorkId, String> {
        let replacement = self.root.reissue(id)?;
        self.sync()?;
        Ok(replacement)
    }

    pub fn stop(&mut self) -> Result<(), String> {
        self.root.stop()?;
        self.sync()
    }

    fn finish(&mut self, id: &WorkId, result: VisitResult) {
        if let Some(visit) = self
            .history
            .iter_mut()
            .rev()
            .find(|visit| &visit.work.id == id)
        {
            visit.result = result;
            visit.ended_ms = Some(self.root.now());
        }
    }

    fn sync(&mut self) -> Result<(), String> {
        for prior in self
            .history
            .iter_mut()
            .filter(|visit| visit.ended_ms.is_none())
        {
            if !self.root.is_pending(&prior.work.id) {
                prior.result = VisitResult::Canceled;
                prior.ended_ms = Some(self.root.now());
            }
        }
        for job in self.root.pending() {
            let descriptor = self.registry.resolve(&job.src)?;
            if self.frozen.bindings.get(&job.src) != Some(&descriptor.operation) {
                return Err(format!(
                    "Work is not bound to the frozen source '{}'",
                    job.src
                ));
            }
            if !self
                .history
                .iter()
                .rev()
                .any(|visit| visit.work.id == job.id)
            {
                self.history.push(Visit {
                    work: job.clone(),
                    started_ms: self.root.now(),
                    ended_ms: None,
                    result: VisitResult::Pending,
                });
            }
        }
        Ok(())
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
        self.root.next_deadline()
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

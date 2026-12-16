//! The machine handles errors. The session remembers *which* operation
//! failed, without deciding where a handler goes or retrying work.
use crate::execution::{Execution, Snapshot};
use factory_workflows::{
    frozen::Frozen,
    machine::{Event, Status, WorkId},
    registry::{Operation, Registry},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetryPoint {
    pub id: WorkId,
    pub before: Snapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionState {
    pub snapshot: Snapshot,
    pub retry: Option<RetryPoint>,
}

pub struct Session {
    pub execution: Execution,
    retry: Option<RetryPoint>,
}

impl Session {
    pub fn start(
        frozen: Frozen,
        live: &Registry,
        run_id: impl Into<String>,
        inputs: Value,
        now_ms: u64,
    ) -> Result<Self, String> {
        let execution = Execution::start(frozen, live, run_id, inputs, now_ms)?;
        let mut session = Self {
            execution,
            retry: None,
        };
        session.settle_failures(&mut vec![])?;
        Ok(session)
    }

    /// A terminal host failure cannot be handled or retried in the chart.
    pub fn abort(&mut self) -> Result<(), String> {
        self.retry = None;
        self.execution.stop()
    }

    pub fn state(&self) -> SessionState {
        SessionState {
            snapshot: self.execution.snapshot(),
            retry: self.retry.clone(),
        }
    }

    pub fn resume(frozen: Frozen, live: &Registry, saved: &SessionState) -> Result<Self, String> {
        let execution = Execution::resume(frozen.clone(), live, &saved.snapshot)?;
        if let Some(point) = &saved.retry {
            let before = Execution::resume(frozen, live, &point.before)?;
            if !eligible(&before, &point.id)?
                || !execution
                    .history()
                    .iter()
                    .any(|v| v.work.id == point.id && v.ended_ms.is_some())
            {
                return Err("Retry point does not belong to this run".into());
            }
        }
        Ok(Self {
            execution,
            retry: saved.retry.clone(),
        })
    }

    /// While a handler runs it may recover. Only an ended, failed machine
    /// can offer a manual retry.
    pub fn retry_point(&self) -> Option<&RetryPoint> {
        self.retry
            .as_ref()
            .filter(|_| self.execution.status() == Status::Error)
    }

    /// Whether failing this pending operation could make Retry Step available.
    /// A later handler can still recover or replace the failure.
    pub fn can_retry_failure(&self, id: &WorkId) -> Result<bool, String> {
        Ok(self.retry.is_none() && eligible(&self.execution, id)?)
    }

    pub fn apply(&mut self, event: Event) -> Result<Vec<Value>, String> {
        let id = match &event {
            Event::Completed(id, _) | Event::Failed(id, _) => Some(id),
            _ => None,
        };
        let point = if let Some(id) = id
            && self.can_retry_failure(id)?
        {
            Some(RetryPoint {
                id: id.clone(),
                before: self.execution.snapshot(),
            })
        } else {
            None
        };
        let rejected = matches!(event, Event::Failed(..));
        let mut emitted = self.execution.apply(event)?;
        // A completed operation is eligible only if this turn explicitly
        // directs it to fail. No exit code, status or answer implies failure.
        if rejected
            || self
                .execution
                .pending()
                .iter()
                .any(|w| w.src == "bruk.fail")
        {
            self.retry = self.retry.take().or(point);
        }
        self.settle_failures(&mut emitted)?;
        Ok(emitted)
    }

    fn settle_failures(&mut self, events: &mut Vec<Value>) -> Result<(), String> {
        // A named failure performs no external work. Bound an authored
        // onError chain that repeatedly enters another failure state.
        for _ in 0..1000 {
            let Some(job) = self
                .execution
                .pending()
                .iter()
                .find(|w| w.src == "bruk.fail")
            else {
                if matches!(self.execution.status(), Status::Done | Status::Stopped)
                    || events.iter().any(|e| e["type"] == "bruk.recovered")
                {
                    self.retry = None;
                }
                return Ok(());
            };
            // Explicit failure states settle here, without dispatching a worker or UI row.
            log::info!(target: "bruk::workflow",
                "workflow.step.start {} step_index=- step={} kind=bruk.fail lane=-",
                job.id.log_fields(), job.invoke_id.escape_debug());
            log::warn!(target: "bruk::workflow",
                "workflow.step.failed {} step_index=- step={} retryable=false err=explicit",
                job.id.log_fields(), job.invoke_id.escape_debug());
            let failure = Event::Failed(
                job.id.clone(),
                json!({"message":job.input["message"],"code":"explicit"}),
            );
            events.extend(self.execution.apply(failure)?);
        }
        Err("Automatic failure handler loop exceeded the transition limit".into())
    }
}

fn eligible(run: &Execution, id: &WorkId) -> Result<bool, String> {
    // A region may be last to finish after its siblings already settled.
    // Rewinding it would reopen a join whose workspaces may be retired.
    Ok(run.pending().len() == 1
        && run.lane_stack(id)?.is_empty()
        && matches!(
            run.descriptor(id)?.operation,
            Operation::Shell | Operation::Comment
        ))
}

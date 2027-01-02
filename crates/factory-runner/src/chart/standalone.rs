//! In-process execution for callers with no project database. Bruk's
//! application launch path supplies the durable SQLite implementation.
use super::*;
use std::sync::LazyLock;

type Key = (PathBuf, String);
static SESSIONS: LazyLock<Mutex<BTreeMap<Key, Journal>>> = LazyLock::new(Default::default);

struct Local(Key);
impl Store for Local {
    fn commit(&self, journal: &Journal, _: &[String]) -> Result<(), String> {
        let mut sessions = SESSIONS.lock().map_err(|e| e.to_string())?;
        if journal.revision() != 1
            && sessions
                .get(&self.0)
                .is_none_or(|j| j.revision() + 1 != journal.revision())
        {
            return Err("The workflow has already advanced".into());
        }
        if matches!(journal.phase(), Phase::Completed | Phase::Stopped)
            || journal.phase() == Phase::Failed && journal.checkpoint().state().retry.is_none()
        {
            sessions.remove(&self.0);
        } else {
            sessions.insert(self.0.clone(), journal.clone());
        }
        Ok(())
    }
}

pub fn standalone_journal(request: &WorkflowRunRequest) -> Option<Journal> {
    SESSIONS
        .lock()
        .ok()?
        .get(&(request.runtime_root(), request.run_id.clone()))
        .cloned()
}

#[cfg(test)]
pub(crate) fn save_answer(request: &WorkflowRunRequest, key: &str, answer: &GateAnswer) {
    let next = standalone_journal(request)
        .unwrap()
        .answering(key, answer)
        .unwrap();
    Local((request.runtime_root(), request.run_id.clone()))
        .commit(&next, &[])
        .unwrap();
}

pub(crate) fn standalone(
    request: WorkflowRunRequest,
    control: RunControlHandle,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    let journal = if request.resume.is_some() {
        standalone_journal(&request)
    } else {
        None
    };
    let frozen = journal.as_ref().map_or_else(
        || {
            if request.resume.is_some() {
                Err("Cannot resume without a matching machine checkpoint".into())
            } else {
                request.catalog.charts.freeze_document(&request.workflow)
            }
        },
        |j| Ok(j.checkpoint().frozen().clone()),
    );
    match frozen {
        Ok(frozen) => {
            let launch = Launch {
                frozen,
                registry: request.catalog.charts.registry.clone(),
                journal,
                store: Arc::new(Local((request.runtime_root(), request.run_id.clone()))),
                task: request.workflow.name.clone(),
                input_keys: request.work_key.clone().into_iter().collect(),
            };
            launch::spawn_with_control(request, launch, control)
        }
        Err(message) => {
            trace::Trace::start(&request, None).finish(End::Failure);
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(RunnerEvent::RunFinished {
                workflow_started: false,
                failed_step_index: None,
                status: RunExecutionState::Failed,
                total_duration_ms: 0,
                total_tokens: 0,
                total_cost_micros: 0,
                cost_is_estimate: false,
                estimated_cost_micros: 0,
                cost_unreported: false,
                summary: message.clone(),
                error: Some(message),
            });
            (control, rx)
        }
    }
}

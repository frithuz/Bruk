//! Resolve the original destination again before recovery. No access token,
//! settings map, command or prompt is a correlation key.
use crate::WorkflowRunRequest;
use factory_workflow_runtime::journal::Destination;
use factory_workflows::machine::Work;

/// The journal owns the right to dispatch. These OS locks also cover the
/// period after a crash where a local worker could still produce an effect.
fn lease(path: &std::path::Path) -> Result<std::fs::File, String> {
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|_| "Cannot access the saved worker lock")?;
    file.try_lock().map_err(
        |_| "The previous worker is still active. Wait for it to exit before recovering this run.",
    )?;
    Ok(file)
}

pub(crate) fn worker_lease(request: &WorkflowRunRequest) -> Result<std::fs::File, String> {
    let root = request.runtime_root();
    std::fs::create_dir_all(&root).map_err(|_| "Cannot access the workflow directory")?;
    lease(&root.join(".worker.lock"))
}

#[cfg(unix)]
pub(crate) fn shell_lease(
    request: &WorkflowRunRequest,
    work: &Work,
) -> Result<std::fs::File, String> {
    let attempt = &work.id.attempt;
    if !attempt.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err("Invalid shell attempt identity".into());
    }
    let root = request.runtime_root();
    std::fs::create_dir_all(&root).map_err(|_| "Cannot access the workflow directory")?;
    lease(&root.join(format!(".shell-{attempt}.lock")))
}

#[cfg(unix)]
fn check_shells(root: &std::path::Path) -> Result<(), String> {
    let error = "Cannot inspect the original shell workers";
    for item in std::fs::read_dir(root).map_err(|_| error)? {
        let entry = item.map_err(|_| error)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".shell-") && name.ends_with(".lock") {
            if !entry.file_type().map_err(|_| error)?.is_file() {
                return Err(error.into());
            }
            let file = std::fs::File::open(entry.path()).map_err(|_| error)?;
            file.try_lock().map_err(|_|"An earlier shell process is still running. Wait for it to exit before recovering this run.")?;
        }
    }
    Ok(())
}

#[test]
#[cfg(unix)]
fn a_shell_no_longer_pending_still_blocks_recovery_until_it_exits() {
    let root = tempfile::tempdir().unwrap();
    let held = lease(&root.path().join(".shell-canceled.lock")).unwrap();
    assert!(check_shells(root.path()).is_err());
    drop(held);
    check_shells(root.path()).unwrap();
}

pub fn destination(request: &WorkflowRunRequest, work: &Work) -> Result<Destination, String> {
    let project = request.project_id.to_string();
    let repository = request.project_root.to_string_lossy();
    match work.src.as_str() {
        "bruk.comment" | "bruk.status" if request.work_key.is_none() => Destination::local(work),
        "bruk.comment" | "bruk.status" => {
            let provider = request
                .issue_source
                .as_ref()
                .ok_or("The original issue source is no longer configured for this project")?;
            let key = request.work_key.as_ref().ok_or("Missing issue target")?;
            if provider.source_id != key.source_id || provider.project.id != request.project_id {
                return Err(
                    "The original issue source is no longer configured for this project".into(),
                );
            }
            let account = format!("{project}/{}", provider.source_id.as_str());
            let target = format!("{}/{}", key.kind.as_str(), key.number);
            Destination::new(&provider.id, &account, &target)
        }
        "bruk.agent" => Destination::new(
            work.input["provider"]
                .as_str()
                .unwrap_or(request.default_provider.as_str()),
            &project,
            &repository,
        ),
        _ => Destination::new(&work.src, &project, &repository),
    }
}

use crate::{
    RUN_WORKTREE_DIR, RunStepStatus, RunnerEvent, chart::history, chart_lanes::ChartLanes,
};
use factory_module_api::CancelToken;
use factory_workflow_runtime::{
    checkpoint::HostState,
    journal::{Evidence, OperationId, RecoveryAccess, Verification},
    session::Session,
};
use factory_workflows::machine::WorkId;
use serde_json::Value;

/// Used on the recovery worker only. These checks consult current app
/// settings and provider registrations. They never invoke a step.
pub struct Providers<'a> {
    pub request: &'a WorkflowRunRequest,
    pub cancel: &'a CancelToken,
}

impl Providers<'_> {
    fn provider(
        &self,
        work: &Work,
    ) -> Result<Option<std::sync::Arc<factory_modules::ModuleHost>>, String> {
        let modules = &self.request.agent_modules;
        let canceled = || self.cancel.is_cancelled();
        if matches!(work.src.as_str(), "bruk.comment" | "bruk.status")
            && self.request.work_key.is_some()
        {
            let source = self
                .request
                .issue_source
                .as_ref()
                .ok_or("Reconnect the original issue source")?;
            return modules
                .wait_for_issue_source(&source.id, || {}, &canceled)
                .map(Some)
                .map_err(|_| "Enable the original issue source before recovery".into());
        }
        if let Some(uses) = work.src.strip_prefix("module/") {
            return modules
                .wait_for_step_type(uses, || {}, &canceled)
                .map(Some)
                .map_err(|_| "Enable the original module before recovery".into());
        }
        Ok(None)
    }
}

impl RecoveryAccess for Providers<'_> {
    fn authorize(&self, session: &Session, host: &HostState) -> Result<(), String> {
        let request = self.request;
        if self.cancel.is_cancelled() {
            return Err("Recovery was stopped".into());
        }
        if request.run_id != session.execution.run_id() || request.work_key != host.work_key {
            return Err("The original work item is unavailable".into());
        }
        if !request.project_root.is_dir() {
            return Err("Restore the original project folder before recovery".into());
        }
        let root = request.runtime_root();
        // The running host holds this from launch through worker shutdown.
        // A shell can outlive the host and inherits its own attempt lock.
        let _worker = worker_lease(request)?;
        // Check the entire run. A canceled sibling may already have been
        // removed from the snapshot when its process was asked to exit.
        #[cfg(unix)]
        check_shells(&root)?;
        let expected = if host.is_isolated_worktree {
            root.join(RUN_WORKTREE_DIR)
        } else {
            request.project_root.clone()
        };
        // A checkpoint before checkout has no working directory yet.
        if !host.working_dir.as_os_str().is_empty()
            && (expected != host.working_dir
                || !expected.is_dir()
                || (host.is_isolated_worktree && expected.is_symlink()))
        {
            return Err("Restore the original run folder before recovery".into());
        }
        if host
            .lane_copies
            .iter()
            .any(|copy| !copy.dir.starts_with(&root) || !copy.dir.is_dir() || copy.dir.is_symlink())
        {
            return Err("Restore the saved lane folders before recovery".into());
        }
        for agent in crate::chart::agents(request, session)? {
            if let Some(hold) = request.access.hold_for(&agent.agent) {
                return Err(hold.cause);
            }
            if request
                .agent_modules
                .not_provided(&agent.agent.provider)
                .is_some()
            {
                return Err(format!("Reconnect the agent for {}", agent.title));
            }
        }
        for work in session.execution.pending() {
            self.destination(work)?;
            self.provider(work)?;
        }
        Ok(())
    }

    fn destination(&self, work: &Work) -> Result<Destination, String> {
        destination(self.request, work)
    }

    fn lookup(&self, work: &Work, id: OperationId) -> Result<Option<Evidence>, String> {
        let Some(host) = self.provider(work)? else {
            return Ok(None);
        };
        if let Some(uses) = work.src.strip_prefix("module/") {
            return Ok(host.verify_step(uses, id, self.cancel));
        }
        if work.src == "bruk.comment"
            && let Some(source) = &self.request.issue_source
        {
            return Ok(host.verify_comment(&source.id, id, self.cancel));
        }
        Ok(None)
    }

    fn retry_history(
        &self,
        host: &HostState,
        work: &Work,
        replacement: &factory_workflows::machine::WorkId,
    ) -> Result<Vec<String>, String> {
        let row = host
            .rows
            .iter()
            .find_map(|(&row, id)| (id == replacement).then_some(row))
            .ok_or("Missing retry row")?;
        let event = RunnerEvent::StepStatusChanged {
            step_index: row,
            node_path: work.id.path.clone(),
            status: RunStepStatus::Queued,
            planned: None,
            output_preview: format!("Retry confirmed for uncertain attempt {}", work.id.attempt),
        };
        Ok(vec![
            event
                .to_history_json()
                .map_err(|_| "Cannot record the retry decision")?,
        ])
    }

    fn history(
        &self,
        session: &Session,
        host: &mut HostState,
        work: &Work,
        evidence: &Evidence,
    ) -> Result<Vec<String>, String> {
        let (status, preview) = match evidence.outcome {
            Verification::Completed(_) => (RunStepStatus::Done, "Verified the original result"),
            Verification::Failed(_) => (RunStepStatus::Failed, "Verified the original error"),
            _ => return Err("An original result is required".into()),
        };
        let row = host.row(&work.id);
        let mut events = vec![RunnerEvent::StepStatusChanged {
            step_index: row,
            node_path: work.id.path.clone(),
            status,
            planned: Some(history::plan(
                work,
                session.execution.descriptor(&work.id)?,
                history::pending_title(session, work),
            )),
            output_preview: preview.into(),
        }];
        let mut totals = crate::steps::RunUsageTotals::default();
        let usage = totals.count(evidence.usage.as_ref());
        events.push(RunnerEvent::StepFinished {
            step_index: row,
            node_path: work.id.path.clone(),
            status,
            duration_ms: 0,
            output_preview: preview.into(),
            tokens_used: usage.tokens,
            cost_micros: usage.cost_micros,
            cost_is_estimate: usage.cost_is_estimate,
            cost_unreported: usage.cost_unreported,
        });
        history_json(events)
    }

    fn observations(
        &self,
        session: &Session,
        host: &mut HostState,
        withdrawn: &[WorkId],
        emitted: &[Value],
    ) -> Result<Vec<String>, String> {
        let mut events = vec![];
        if !withdrawn.is_empty() {
            let mut lanes = host
                .lane_state
                .take()
                .map(serde_json::from_value::<ChartLanes>)
                .transpose()
                .map_err(|e| format!("Invalid lane workspace: {e}"))?;
            for id in withdrawn {
                if let Some(lanes) = &mut lanes {
                    events.extend(lanes.withdrawn(id, &session.execution));
                }
                if let Some(index) = host
                    .rows
                    .iter()
                    .find_map(|(&i, work)| (work == id).then_some(i))
                {
                    events.push(history::stopped(index, id.path.clone()));
                }
            }
            host.lane_state = lanes
                .map(serde_json::to_value)
                .transpose()
                .map_err(|e| e.to_string())?;
        }
        events.extend(emitted.iter().filter_map(|e| {
            history::skipped(e, session, host, &self.request.catalog.charts.registry)
        }));
        history_json(events)
    }
}

fn history_json(events: Vec<RunnerEvent>) -> Result<Vec<String>, String> {
    events
        .into_iter()
        .map(|event| {
            event
                .to_history_json()
                .map_err(|_| "Could not encode recovered step".into())
        })
        .collect()
}

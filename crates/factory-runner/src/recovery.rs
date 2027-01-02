//! Resolve the original destination again before recovery. No access token,
//! settings map, command or prompt is a correlation key.
use crate::WorkflowRunRequest;
use factory_workflow_runtime::journal::Destination;
use factory_workflows::machine::Work;

/// The journal owns the right to dispatch. These OS locks also cover the
/// period after a crash where a local worker could still produce an effect.
fn lease(path: &std::path::Path) -> Result<std::fs::File, String> {
    if path.is_symlink() {
        return Err("Cannot use a linked worker lock".into());
    }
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

fn private_run_dir(request: &WorkflowRunRequest) -> Result<&std::path::Path, String> {
    use std::path::{Component, Path};
    let root = &request.runtime_root;
    if !root.is_absolute()
        || root.file_name().is_none()
        || root.components().any(|part| part == Component::ParentDir)
        || root.is_symlink()
        || root.parent().is_some_and(Path::is_symlink)
    {
        return Err("A workflow requires a private, absolute run directory.".into());
    }
    std::fs::create_dir_all(root).map_err(|_| "Cannot access the workflow directory")?;
    Ok(root)
}

pub(crate) fn worker_lease(request: &WorkflowRunRequest) -> Result<std::fs::File, String> {
    let root = private_run_dir(request)?;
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
    let root = private_run_dir(request)?;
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
    destination_for(request, work, &|| false)
}

pub(crate) fn destination_for(
    request: &WorkflowRunRequest,
    work: &Work,
    stopped: &dyn Fn() -> bool,
) -> Result<Destination, String> {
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
            let destination = Destination::new(&provider.id, &account, &target)?;
            if work.src == "bruk.status" {
                return Ok(destination);
            }
            let host = request
                .agent_modules
                .wait_for_issue_source(&provider.id, || {}, stopped)
                .map_err(|err| match err {
                    factory_modules::NoHost::Stopped => "Run stopped".into(),
                    factory_modules::NoHost::Unavailable(reason) => reason,
                    factory_modules::NoHost::NotProvided(why) => why.to_string(),
                })?;
            let owner = host
                .issue_source(&provider.id)
                .ok_or("Reconnect the original issue source")?;
            Ok(destination.with_module(owner.module_id))
        }
        "bruk.agent" => {
            let agent = dispatch_agent(request, work)?;
            let Some(accounts) = request.access.accounts() else {
                return Destination::new(agent.provider.as_str(), &project, &repository);
            };
            let selected = accounts
                .selected(&agent.provider)
                .ok_or("Review the saved provider account.")?;
            let scope = format!("{project}/{}", selected.id);
            Destination::new(agent.provider.as_str(), &scope, &repository)
        }
        _ => Destination::new(&work.src, &project, &repository),
    }
}

use crate::{RunStepStatus, RunnerEvent, chart::history, chart_lanes::ChartLanes};
use factory_module_api::CancelToken;
use factory_secrets::{CancellationToken, RunSecretsCache, SecretRedactor};
use factory_workflow_runtime::{
    checkpoint::HostState,
    journal::{Evidence, OperationId, RecoveryAccess, Verification},
    session::Session,
};
use factory_workflows::machine::WorkId;
use serde_json::Value;
use std::sync::Arc;

/// Used on the recovery worker only. These checks consult current app
/// settings and provider registrations. They never invoke a step.
pub struct Providers<'a> {
    pub request: &'a WorkflowRunRequest,
    pub cancel: &'a CancelToken,
}

impl Providers<'_> {
    // The execution redactor's lease ended with the worker. Rebuild it
    // locally for receipt validation, without granting an environment.
    fn redactor(&self) -> Result<Arc<SecretRedactor>, String> {
        let Some(resolver) = &self.request.secret_resolver else {
            return Ok(Arc::new(SecretRedactor::empty()));
        };
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let _registration = self.cancel.on_cancel(move || stop.cancel());
        let resolved = resolver.resolve_for_execution(
            self.request.project_id,
            &mut RunSecretsCache::new(),
            &cancel,
        );
        if !resolved.failures.is_empty() {
            return Err("Cannot check the receipt for project secrets".into());
        }
        Ok(Arc::new(SecretRedactor::from_secrets(
            resolved.secret_values(),
        )))
    }

    fn provider(&self, work: &Work) -> Result<Option<Arc<factory_modules::ModuleHost>>, String> {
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
    fn verify_checkout(
        &self,
        host: &factory_workflow_runtime::checkpoint::HostState,
        seal: &factory_workflows::changes::ReviewSeal,
        policy: factory_workflows::changes::CheckoutPolicy,
    ) -> Result<(), String> {
        crate::changes::verify_saved(host, seal, policy).map_err(|_|"Cannot verify the original review. Restore the reviewed checkout or start a new run for a fresh review.".to_owned())
    }

    fn workflow_events(
        &self,
        journal: &factory_workflow_runtime::journal::Journal,
    ) -> Option<Box<dyn factory_workflow_runtime::journal::RecoveryEvents>> {
        crate::chart::events::recovery(&self.request.agent_modules.telemetry()?, journal)
    }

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
        let worker = worker_lease(request)?;
        // Check the entire run. A canceled sibling may already have been
        // removed from the snapshot when its process was asked to exit.
        #[cfg(unix)]
        check_shells(&root)?;
        request.validate_workspace(host)?;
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
        // A concurrent fork may still have a copy of this descriptor
        // until exec. Release the lock before handing off to the runner.
        worker
            .unlock()
            .map_err(|_| "Cannot release workflow lease".to_owned())
    }

    fn destination(&self, work: &Work) -> Result<Destination, String> {
        destination_for(self.request, work, &|| self.cancel.is_cancelled())
    }

    fn lookup(
        &self,
        work: &Work,
        id: OperationId,
        destination: &Destination,
    ) -> Result<Option<Evidence>, String> {
        let Some(host) = self.provider(work)? else {
            return Ok(None);
        };
        Ok(host.with_redactor(self.redactor()?, || {
            if let Some(uses) = work.src.strip_prefix("module/") {
                host.verify_step(uses, id, self.cancel)
            } else if work.src == "bruk.comment" {
                host.verify_comment_for_module(
                    destination.provider(),
                    destination.module()?,
                    id,
                    self.cancel,
                )
            } else {
                None
            }
        }))
    }

    fn inspect_target(
        &self,
        host: &HostState,
        work: &Work,
        operation: OperationId,
    ) -> Vec<factory_workflow_runtime::audit::Observation> {
        crate::steps::publication::reconcile(self.request, self.cancel, host, work, operation)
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

pub(crate) fn dispatch_agent(
    request: &WorkflowRunRequest,
    work: &Work,
) -> Result<factory_workflows::StepAgent, String> {
    let step = factory_workflows::run_hold::preflight_agent(
        &work.invoke_id,
        &work.invoke_id,
        work.input.clone(),
    )
    .ok_or("Cannot resolve agent step")?;
    crate::agent_defaults(request)
        .agent_of(&step)
        .ok_or_else(|| "Cannot resolve the agent definition".into())
}

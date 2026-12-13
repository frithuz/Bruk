//! Resolve the original destination again before recovery. No access token,
//! settings map, command or prompt is a correlation key.
use crate::WorkflowRunRequest;
use factory_workflows::{journal::Destination, machine::Work};

pub fn destination(request: &WorkflowRunRequest, work: &Work) -> Result<Destination, String> {
    let project = request.project_id.to_string();
    let repository = request.project_root.to_string_lossy();
    match work.src.as_str() {
        "bruk.comment" | "bruk.status" if request.work_key.is_none() => Destination::local(work),
        "bruk.comment" | "bruk.status" => {
            let provider = request
                .issue_source
                .as_ref()
                .ok_or("Issue source unavailable")?;
            let key = request.work_key.as_ref().ok_or("Missing issue target")?;
            if provider.source_id != key.source_id || provider.project.id != request.project_id {
                return Err("The project or issue source has changed".into());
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

use crate::{PlannedStepSummary, RUN_WORKTREE_DIR, RunStepStatus, RunnerEvent};
use factory_module_api::CancelToken;
use factory_workflows::{
    NodePath,
    checkpoint::HostState,
    journal::{Evidence, OperationId, RecoveryAccess, Verification},
    session::Session,
};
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

    fn history(
        &self,
        host: &mut HostState,
        work: &Work,
        evidence: &Evidence,
        emitted: &[Value],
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
            planned: Some(PlannedStepSummary {
                step_id: work.invoke_id.clone(),
                node_path: work.id.path.clone(),
                title: work.invoke_id.clone(),
                actor_badge: work.src.clone(),
                step_kind: work.src.clone(),
            }),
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
        for e in emitted {
            if e["type"] == "bruk.skipped"
                && let Ok(path) = serde_json::from_value::<NodePath>(e["path"].clone())
            {
                let id = path.id().unwrap_or_default().to_owned();
                events.push(RunnerEvent::StepSkipped {
                    step_index: host.next_step_index,
                    node_path: path,
                    step_id: id.clone(),
                    title: id,
                    actor_badge: String::new(),
                    step_kind: String::new(),
                    branch: NodePath::new(),
                });
                host.next_step_index += 1;
            }
        }
        events
            .into_iter()
            .map(|e| {
                e.to_history_json()
                    .map_err(|_| "Could not encode verified step".into())
            })
            .collect()
    }
}

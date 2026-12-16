//! Startup only reads local state. The last journal and its ordered events
//! are authoritative if the UI never received the worker's last message.

pub(crate) mod actions;

use super::{
    hold::{HeldRun, HeldRuns},
    registry::runner_registry,
};
use factory_github::work_queue::QueueRunOutcome;
use factory_runner_api::RunnerEvent;
use factory_storage::{PersistedWorkflowRun, ProjectDatabase};
use factory_workflow_runtime::journal::{Journal, Phase};
use factory_workflows::{RunExecutionState, RunStatusEvent, WorkflowDef, run_hold::HeldRunRecord};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct Interrupted {
    pub(crate) checking: Option<factory_module_api::CancelToken>,
    pub(crate) revision: Option<u64>,
    pub(crate) saved: PersistedWorkflowRun,
    pub(crate) journal: Option<Arc<Journal>>,
    pub(crate) error: Option<String>,
}

/// A live runner can lose a reply without Bruk restarting. Expose the same
/// recovery controls as startup, using only its already committed journal.
pub(super) fn keep_interrupted(
    db: Option<&Arc<std::sync::Mutex<ProjectDatabase>>>,
    held: &mut HeldRuns,
    saved: PersistedWorkflowRun,
) {
    let id = saved.id.clone();
    let journal = db
        .and_then(|db| db.lock().ok())
        .and_then(|db| db.workflow_journal(saved.project_id, &id).ok().flatten())
        .filter(|j| {
            matches!(j.phase(), Phase::Interrupted | Phase::Running)
                && j.checkpoint().host().work_key == saved.work_key
        });
    // A failed answer write may leave exactly the same safe wait we
    // discover on restart. A retry can resume it once the answers commit.
    if let Some(journal) = &journal
        && journal.waiting_for_answers()
        && let Ok(record) = restore_hold(journal, &[])
    {
        let mut saved = saved;
        saved.status = RunExecutionState::Paused;
        saved.view.execution_state = saved.status;
        held.interrupted.remove(&id);
        held.runs.insert(id, HeldRun { saved, record });
        return;
    }
    let error = journal
        .is_none()
        .then(|| "Cannot read the interrupted operation. Check storage and reopen Bruk.".into());
    held.failed.remove(&id);
    held.runs.remove(&id);
    held.interrupted.insert(
        id,
        Interrupted {
            checking: None,
            revision: journal.as_ref().map(Journal::revision),
            saved,
            journal: journal.map(Arc::new),
            error,
        },
    );
}

/// Discover before requeuing work or starting automatic intake. An
/// unreadable checkpoint still owns its work item and workspace.
pub(super) fn discover(db: &ProjectDatabase, held: &mut HeldRuns) {
    let Ok(candidates) = db.workflow_journal_candidates() else {
        held.recovery_read_failed = true;
        log::error!(target: "bruk::workflow", "workflow.machine.recovery_failed reason=index_unavailable");
        return;
    };
    for (project, id) in candidates {
        if runner_registry()
            .lock()
            .is_ok_and(|reg| reg.active_runs.contains_key(&id))
        {
            continue;
        }
        let Ok(Some(mut saved)) = db.get_workflow_run_by_id(&id) else {
            held.recovery_read_failed = true;
            log::warn!(target: "bruk::workflow", "workflow.machine.recovery_failed run_id={} reason=run_unavailable", id.escape_debug());
            continue;
        };
        if saved.project_id != project {
            held.recovery_read_failed = true;
            log::warn!(target: "bruk::workflow", "workflow.machine.recovery_failed run_id={} reason=project_mismatch", id.escape_debug());
            continue;
        }
        let mut journal = None;
        let result = project_saved(db, held, &mut saved, &mut journal);
        if matches!(result, Ok(false)) {
            continue;
        }
        let mut error = result.err();
        saved.view.work_key = saved.work_key.clone();
        saved.view.execution_state = saved
            .view
            .execution_state
            .after(RunStatusEvent::Interrupted)
            .unwrap_or(RunExecutionState::Interrupted);
        saved.status = RunExecutionState::Interrupted;
        saved.finished_at = None;
        saved.summary = "Interrupted. Review the saved run before continuing.".into();
        if db.save_workflow_run(&saved).is_err() {
            error =
                Some("Could not save the interrupted run. Check storage and reopen Bruk.".into());
        }
        if let Some(point) = &journal {
            log::info!(
                target: "bruk::workflow",
                "workflow.machine.recovery_discovered run_id={} revision={} phase={:?} issued={}",
                id.escape_debug(), point.revision(), point.phase(), point.issued().len()
            );
        }
        if error.is_some() {
            let reason = if journal.is_some() {
                "interruption_save_failed"
            } else {
                "checkpoint_unavailable"
            };
            log::warn!(target: "bruk::workflow", "workflow.machine.recovery_failed run_id={} reason={reason}", id.escape_debug());
        }
        held.runs.remove(&id);
        held.failed.remove(&id);
        held.interrupted.insert(
            id,
            Interrupted {
                checking: None,
                revision: db
                    .workflow_journal_revision(saved.project_id, &saved.id)
                    .ok(),
                saved,
                journal: journal.map(Arc::new),
                error,
            },
        );
    }
}

fn project_saved(
    db: &ProjectDatabase,
    held: &mut HeldRuns,
    saved: &mut PersistedWorkflowRun,
    result: &mut Option<Journal>,
) -> Result<bool, String> {
    let id = &saved.id;
    let journal=db.workflow_journal(saved.project_id,id)
        .map_err(|_|"The saved checkpoint is unreadable or incompatible. Stop this run to release its work item.")?
        .ok_or("Missing workflow checkpoint")?;
    if journal.phase() == Phase::Held && held.runs.contains_key(id) {
        return Ok(false);
    }
    let host = journal.checkpoint().host();
    if host.work_key != saved.work_key {
        return Err("The checkpoint belongs to a different work item.".into());
    }
    let events = db
        .list_run_events(id)
        .map_err(|_| "Cannot read the saved history")?
        .into_iter()
        .map(|event| {
            RunnerEvent::from_history_json(&event.event_json)
                .map_err(|_| "Cannot decode the saved history")
        })
        .collect::<Result<Vec<_>, _>>()?;
    saved.view = factory_runner_api::run_view_from_history(
        &saved.project_name,
        &saved.workflow_name,
        saved.run_number,
        &events,
    );
    saved.view.work_key = saved.work_key.clone();
    saved.view.accounts = host.accounts.clone();
    saved.view.usage = host.usage.clone();
    saved.branch_name = host.branch_name.clone();
    saved.duration_ms = host.elapsed_ms;
    saved.total_tokens = host.usage.tokens;
    saved.total_cost_micros = host.usage.spent_micros;
    let status = match journal.phase() {
        Phase::Running if journal.waiting_for_answers() => RunExecutionState::Paused,
        Phase::Running | Phase::Interrupted => {
            *result = Some(journal);
            return Ok(true);
        }
        Phase::Paused => RunExecutionState::Paused,
        Phase::Held => host.held_reason.ok_or("Missing hold reason")?,
        Phase::Completed => RunExecutionState::Succeeded,
        Phase::Failed => RunExecutionState::Failed,
        Phase::Stopped => RunExecutionState::Stopped,
    };
    saved.status = status;
    saved.view.execution_state = status;
    saved.finished_at = (status != RunExecutionState::Paused).then_some(
        saved
            .started_at
            .saturating_add((saved.duration_ms / 1000) as i64),
    );
    saved.summary = events
        .iter()
        .rev()
        .find_map(|e| match e {
            RunnerEvent::RunFinished {
                summary, status: s, ..
            } if *s == status => Some(summary.clone()),
            _ => None,
        })
        .unwrap_or_else(|| status.label().into());
    // Persist the terminal or held record if the worker committed before
    // the application could project the matching RunFinished message.
    db.save_workflow_run(saved)
        .map_err(|_| "Cannot restore the final run record")?;
    if status.is_held()
        || (status == RunExecutionState::Failed && journal.checkpoint().state().retry.is_some())
    {
        let record = restore_hold(&journal, &events)?;
        db.save_workflow_run_hold(id, Some(&record))
            .map_err(|_| "Could not restore the held run")?;
        let runs = if status.is_held() {
            &mut held.runs
        } else {
            &mut held.failed
        };
        runs.insert(
            id.clone(),
            HeldRun {
                saved: saved.clone(),
                record,
            },
        );
    }
    if let Some(key) = &saved.work_key
        && status.is_terminal()
        && let Ok(Some(mut queue)) = db.load_project_work_queue(saved.project_id)
    {
        let outcome = match status {
            RunExecutionState::Succeeded => QueueRunOutcome::Succeeded,
            RunExecutionState::Failed => QueueRunOutcome::Failed,
            _ => QueueRunOutcome::Stopped,
        };
        if queue.finish_item_run(key, saved.run_number, outcome)
            && db
                .save_project_work_queue(saved.project_id, &queue)
                .is_err()
        {
            held.recovery_read_failed = true;
        }
    }
    Ok(false)
}

/// Rebuild a pause from the exact same checkpoint on live delivery and restart.
/// A paused timer may have no pending step or agent at all.
pub(super) fn paused_record(db: &ProjectDatabase, saved: &PersistedWorkflowRun) -> Option<HeldRun> {
    let journal = db.workflow_journal(saved.project_id, &saved.id).ok()??;
    if journal.phase() != Phase::Paused || journal.checkpoint().host().work_key != saved.work_key {
        return None;
    }
    Some(HeldRun {
        saved: saved.clone(),
        record: restore_hold(&journal, &[]).ok()?,
    })
}

fn restore_hold(journal: &Journal, events: &[RunnerEvent]) -> Result<HeldRunRecord, String> {
    let checkpoint = journal.checkpoint();
    let host = checkpoint.host();
    let (report, before_step, resume) =
        if journal.phase() == Phase::Paused || journal.waiting_for_answers() {
            let row = host
                .questions()
                .next()
                .and_then(|(index, _, _)| host.rows.get_key_value(&index))
                .or_else(|| host.rows.last_key_value());
            let before = factory_workflows::run_hold::HeldStep {
                index: row.map_or(host.next_step_index, |(&index, _)| index),
                title: "Paused workflow".into(),
                path: row.map(|(_, work)| work.path.clone()).unwrap_or_default(),
            };
            (
                None,
                before,
                (!host.working_dir.as_os_str().is_empty())
                    .then(|| factory_runner_api::resume_info(host)),
            )
        } else {
            events
                .iter()
                .rev()
                .find_map(|event| match event {
                    RunnerEvent::RunHeld { report } if journal.phase() == Phase::Held => {
                        Some((Some(report), report.before.clone(), report.resume.clone()))
                    }
                    RunnerEvent::RunFailedAtStep { report } if journal.phase() == Phase::Failed => {
                        Some((None, report.step.clone(), Some(report.resume.clone())))
                    }
                    _ => None,
                })
                .ok_or("Missing hold details")?
        };
    Ok(HeldRunRecord {
        task: host.task.clone(),
        work_key: host.work_key.clone(),
        input_keys: host.input_keys.clone(),
        pull_request: host.pull_request.clone(),
        checkout_retry: host.checkout_retry,
        checkout_attempts: host.checkout_attempts,
        inputs: host.inputs.clone(),
        workflow: WorkflowDef::from_frozen(checkpoint.frozen())?,
        before_step,
        resume,
        ahead: report.map(|r| r.ahead.clone()).unwrap_or_default(),
        quiet_secs: report.and_then(|r| r.quiet.map(|q| q.as_secs())),
        quiet_subagents: report
            .map(|r| r.quiet_subagents.clone())
            .unwrap_or_default(),
        signed_out: report.is_some_and(|r| r.signed_out),
        moved: report.and_then(|r| r.moved.clone()),
        settings_changed: report.is_some_and(|r| r.settings_changed),
        merge_conflict: report.and_then(|r| r.merge_conflict.clone()),
    })
}

#[cfg(test)]
mod tests;

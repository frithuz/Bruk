//! Startup only reads local state. The last journal and its ordered events
//! are authoritative if the UI never received the worker's last message.

pub(crate) mod actions;

use super::{
    hold::{HeldRun, HeldRuns},
    registry::runner_registry,
};
use factory_github::work_queue::QueueRunOutcome;
use factory_runner_api::{RunHoldReport, RunnerEvent};
use factory_storage::{PersistedWorkflowRun, ProjectDatabase};
use factory_workflow_runtime::{
    checkpoint::HostState,
    journal::{Journal, Phase},
};
use factory_workflows::{
    RunExecutionState, RunResume, RunStatusEvent, WorkflowDef, run_hold::HeldRunRecord,
};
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
        held.runs.insert(
            id,
            HeldRun {
                saved,
                record,
                checkpoint_waits: false,
            },
        );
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
        saved.view.facts.interrupted();
        saved
            .view
            .settle_entries(factory_workflows::RunStepStatus::Failed);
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
    if journal.phase() == Phase::Held
        && let Some(run) = held.runs.get(id)
    {
        if is_current(db, &journal, &run.record) {
            return Ok(false);
        }
        // Bruk quit after the run was held again, and before it saved that hold: the one it has is
        // an earlier one, which can lack a change to the agents' settings that waits (BRUK-924).
        log::warn!(target: "bruk::workflow",
            "workflow.held_runs.stale_record run_id={} revision={}", id.escape_debug(), journal.revision());
    }
    let host = journal.checkpoint().host();
    if host.work_key != saved.work_key {
        return Err("The checkpoint belongs to a different work item.".into());
    }
    let history = db
        .list_run_events(id)
        .map_err(|_| "Cannot read the saved history")?;
    let received = history.last().map(|event| event.at_ms);
    let events = history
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
    // An interrupted run can have a checkpoint after its last
    // RunFinished event, or no such event at all.
    saved.view.total_elapsed = factory_types::format_duration_ms(host.elapsed_ms);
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
    // Active time excludes pauses. Adding it to the start date can
    // expire fresh output on the very first launch after a long hold.
    // Older runners saved the finish event without a segment timestamp.
    let ended = match events.last() {
        Some(RunnerEvent::RunFinished { status: s, .. }) if *s == status => received,
        _ => None,
    };
    saved.finished_at = if status == RunExecutionState::Paused {
        None
    } else {
        saved
            .view
            .facts
            .ended_ms
            .or(ended)
            .map(|ms| ms.div_euclid(1000))
    };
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
                checkpoint_waits: !host.pending_settings.is_empty() && record.resume.is_none(),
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

/// The run's saved events, oldest first. `None` when they can't be read.
fn saved_events(db: &ProjectDatabase, id: &str) -> Option<Vec<RunnerEvent>> {
    let events = db.list_run_events(id).ok()?.into_iter();
    events
        .map(|event| RunnerEvent::from_history_json(&event.event_json).ok())
        .collect()
}

fn last_hold(events: &[RunnerEvent]) -> Option<&RunHoldReport> {
    events.iter().rev().find_map(|event| match event {
        RunnerEvent::RunHeld { report } => Some(&**report),
        _ => None,
    })
}

/// Whether `record` is of the hold the run's checkpoint is at: what it last reported as it was held,
/// with the changes to the agents' settings that still wait. Gate answers are kept later, in both.
fn is_current(db: &ProjectDatabase, journal: &Journal, record: &HeldRunRecord) -> bool {
    let host = journal.checkpoint().host();
    let waiting = record.resume.iter().flat_map(RunResume::waiting_settings);
    if !waiting.eq(&host.pending_settings)
        // What tells that its worktree has to be checked. An older checkpoint can lack it.
        || (host.pull_request.is_some() && record.pull_request != host.pull_request)
    {
        return false;
    }
    if host.pending_settings.is_empty() {
        return true;
    }
    // Two holds can have the same pending changes but stop before different
    // steps. Compare the most recent hold without decoding the full history.
    let Ok(Some(event)) = db.latest_run_hold(journal.run_id()) else {
        return true;
    };
    let Ok(RunnerEvent::RunHeld { mut report }) = RunnerEvent::from_history_json(&event) else {
        return true;
    };
    if let (Some(saved), Some(last)) = (&record.resume, &mut report.resume) {
        last.gate_answers.clone_from(&saved.gate_answers);
    }
    record.before_step == report.before
        && record.settings_changed == report.settings_changed
        && record.resume == report.resume
}

/// How a run is once its worker failed, by its checkpoint. Only that says a run ended: a worker can
/// fail before it has the run, or before it saves how the run ended (BRUK-924).
pub(super) enum AfterFailure {
    Ended,
    /// It waits as it did before the worker, held or paused, which these events say again.
    Waits(Vec<RunnerEvent>),
    /// It didn't end, or nothing can tell. It keeps its files, its work item and what waits in it
    /// until someone recovers or stops it, as `end` says.
    Interrupted {
        end: Box<RunnerEvent>,
        reason: &'static str,
        /// The worker had taken the run over, so its checkpoint has what it went on with.
        taken_over: bool,
    },
}

/// What run `id` is after its worker ended with `failure`. `resume` is where the worker was to go on
/// from, for a run that `resumed`.
pub(super) fn after_failure(
    db: Option<&Arc<std::sync::Mutex<ProjectDatabase>>>,
    project: factory_types::ProjectId,
    id: &str,
    failure: &RunnerEvent,
    resumed: bool,
    resume: Option<&RunResume>,
) -> AfterFailure {
    let interrupted = |reason, journal: Option<&Journal>| AfterFailure::Interrupted {
        end: Box::new(end_as(
            failure,
            RunExecutionState::Interrupted,
            |why| {
                format!(
                    "Interrupted. Bruk couldn't confirm how far the run got, so it keeps its files and its work item. {why}"
                )
            },
            journal,
            resume,
        )),
        reason,
        taken_over: journal
            .is_some_and(|j| matches!(j.phase(), Phase::Running | Phase::Interrupted)),
    };
    let Some(db) = db else {
        // Nothing starts without storage.
        return AfterFailure::Ended;
    };
    let Ok(db) = db.lock() else {
        return interrupted("storage_unavailable", None);
    };
    let journal = match db.workflow_journal(project, id) {
        Ok(Some(journal)) => journal,
        // It failed before it had one.
        Ok(None) if !resumed => return AfterFailure::Ended,
        Ok(None) => return interrupted("checkpoint_missing", None),
        Err(_) => return interrupted("checkpoint_unreadable", None),
    };
    match journal.phase() {
        Phase::Completed | Phase::Failed | Phase::Stopped => AfterFailure::Ended,
        Phase::Running | Phase::Interrupted => interrupted("not_ended", Some(&journal)),
        Phase::Paused => AfterFailure::Waits(vec![end_as(
            failure,
            RunExecutionState::Paused,
            |_| "Paused. This run is saved and can resume after you quit Bruk.".into(),
            Some(&journal),
            resume,
        )]),
        Phase::Held => match still_held(&db, &journal) {
            Some(events) => AfterFailure::Waits(events),
            None => interrupted("history_unreadable", Some(&journal)),
        },
    }
}

/// `failure`, which ended a worker, as the run having stopped as `status` instead, with what it has
/// used so far.
fn end_as(
    failure: &RunnerEvent,
    status: RunExecutionState,
    summary: impl Fn(&str) -> String,
    journal: Option<&Journal>,
    resume: Option<&RunResume>,
) -> RunnerEvent {
    let mut end = failure.clone();
    if let RunnerEvent::RunFinished {
        status: ended,
        summary: text,
        failed_step_index,
        total_duration_ms,
        total_tokens,
        total_cost_micros,
        cost_is_estimate,
        estimated_cost_micros,
        cost_unreported,
        ..
    } = &mut end
    {
        *ended = status;
        *text = summary(text);
        *failed_step_index = None;
        let so_far = journal.map(|j| factory_runner_api::resume_info(j.checkpoint().host()));
        if let Some(so_far) = so_far.as_ref().or(resume) {
            *total_duration_ms = so_far.elapsed_ms;
            *total_tokens = so_far.total_tokens;
            *total_cost_micros = so_far.total_cost_micros;
            *cost_is_estimate = so_far.cost_is_estimate;
            *estimated_cost_micros = so_far.estimated_cost_micros;
            *cost_unreported = so_far.cost_unreported;
        }
    }
    end
}

/// What a run reported as it was last held, when its checkpoint, `journal`, still is there.
fn still_held(db: &ProjectDatabase, journal: &Journal) -> Option<Vec<RunnerEvent>> {
    let host = journal.checkpoint().host();
    let events = saved_events(db, journal.run_id())?;
    let mut report = last_hold(&events)?.clone();
    as_checkpointed(&mut report.resume, host);
    let end = events.into_iter().rev().find(|event| {
        matches!(event, RunnerEvent::RunFinished { status, .. } if Some(*status) == host.held_reason)
    })?;
    Some(vec![
        RunnerEvent::RunHeld {
            report: Box::new(report),
        },
        end,
    ])
}

/// Brings what a run reported as it was held up to date with its checkpoint, which has the gates
/// answered since, and says which changes to the agents' settings wait.
fn as_checkpointed(resume: &mut Option<RunResume>, host: &HostState) {
    if let Some(resume) = resume {
        resume.gate_answers.clone_from(&host.gate_answers);
        resume.set_waiting_settings(host.pending_settings.iter().cloned());
    }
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
        checkpoint_waits: false,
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
    let mut resume = resume;
    if journal.phase() == Phase::Held {
        as_checkpointed(&mut resume, host);
    }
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

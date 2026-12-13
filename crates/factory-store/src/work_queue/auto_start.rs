//! Automatic starts are suspended independently for each intake.

use factory_github::ProjectWorkQueue;
use factory_types::IntakeId;
use factory_workflows::RunExecutionState;

use crate::project_settings::ProjectSettingsState;
use crate::state::Core;

const FAILURES_BEFORE_SUSPENSION: u32 = 2;

/// Called only for the linked queue run that reached workflow execution.
/// Retry Step continues the same run, whose failure was already counted.
pub(crate) fn count_run_end(
    core: &Core,
    settings: &mut ProjectSettingsState,
    queue: &mut ProjectWorkQueue,
    id: IntakeId,
    status: RunExecutionState,
    retried: bool,
) {
    let Some(project) = settings.project_settings.get_mut(&queue.project_name) else {
        return;
    };
    let Some(row) = project.intakes.get(id) else {
        return;
    };
    if row.suspended || retried {
        return;
    }
    let streak = match status {
        RunExecutionState::Failed => row.failure_streak.saturating_add(1),
        RunExecutionState::Succeeded if row.failure_streak > 0 => 0,
        _ => return,
    };
    if let Err(err) = project.intakes.edit(id, |row| {
        row.failure_streak = streak;
        row.suspended = streak >= FAILURES_BEFORE_SUSPENSION;
    }) {
        log::error!(target: "bruk::work_queue", "work_queue.intake.count_failed intake={id} err={err}");
        return;
    }
    if streak >= FAILURES_BEFORE_SUSPENSION {
        log::info!(target: "bruk::work_queue",
            "work_queue.auto_start.set project={:?} intake={id} on=false via=failure_streak failures={streak}",
            queue.project_name);
    }
    queue.intakes = project.intakes.clone();
    settings.persist_project_settings_by_name(core, &queue.project_name);
}

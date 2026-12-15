//! Retry Step for a run that failed at a shell command or Comment on issue step
//! (BRUK-250).
//!
//! As such a run fails, the runner says where the step started
//! (`RunnerEvent::RunFailedAtStep`), and the run is saved failed with that record, as a held run is
//! saved with its own ([`HeldRunRecord`](factory_workflows::HeldRunRecord)), so it is still there
//! after Bruk restarts. The run stays failed: open work moves to Worked on, and its slot is free. Its
//! run view offers Retry Step while its checkout is there, and says why not once it's gone (Keep
//! failed git worktrees was off, or its run folder was older than Log retention). Retry Step runs
//! the step again in the run's checkout, as the same step of the run view and with what the steps
//! before it gave. The run is running again, its work queue item in progress, and it ends as any
//! run does, offering Retry Step again if the step fails again. A run that failed anywhere else (at
//! an agent step, a `fail` step, or a loop out of attempts), or before Bruk kept where to run a
//! step again from, offers none.

use factory_workflows::{RetryableStep, RunExecutionState};
use nsh_core::prelude::*;

use crate::runs::hold::{HeldRun, HeldRuns, held_runs};
use crate::runs::spawn::resume_run;
use crate::runs::view::{RunViews, run_views};
use crate::shell::shell;

/// What the run view says of a run that failed at a step Retry Step can run again, and offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedRunBanner {
    pub run_id: String,
    /// The step it failed at, as its run view names it.
    pub step: String,
    /// What Retry Step does, or why it can't.
    pub message: String,
    /// The run's checkout is still there, so Retry Step is offered.
    pub can_retry: bool,
}

impl HeldRun {
    /// What the run view says of this run, which failed at a step Retry Step can run again, and
    /// offers: Retry Step while the run's checkout is there.
    pub(crate) fn failed_banner(&self) -> FailedRunBanner {
        let step = self.record.before_step.title.clone();
        let resume = self
            .record
            .resume
            .as_ref()
            .filter(|resume| resume.working_dir.is_dir());
        let message = match resume {
            Some(resume) => {
                let checkout = if resume.is_isolated_worktree {
                    "the run's worktree"
                } else {
                    "the project's checkout"
                };
                let mut message = format!(
                    "Step '{step}' failed. Retry Step runs it again in {checkout}, with what the steps before it gave, and the run goes on from there."
                );
                if resume.failed_step == Some(RetryableStep::CommentOnIssue) {
                    message.push_str(
                        " If its comment was posted before it failed, Retry Step posts it again.",
                    );
                }
                message
            }
            None => format!(
                "Step '{step}' failed, and it can't run again: the run's worktree is gone. Bruk removes a failed run's worktree when Keep failed git worktrees is off in Settings \u{203a} Advanced, and a run's folder once it's older than Log retention."
            ),
        };
        FailedRunBanner {
            run_id: self.saved.id.clone(),
            step,
            message,
            can_retry: resume.is_some(),
        }
    }
}

impl RunViews {
    /// The run the run view shows, when it failed at a step Retry Step can run again.
    pub(crate) fn shown_failed_run<'h>(&self, held: &'h HeldRuns) -> Option<&'h HeldRun> {
        let (project, workflow) = &self.active_workflow_run_key;
        let view = self
            .workflow_runs_detail
            .get(&self.active_workflow_run_key)?;
        if view.execution_state != RunExecutionState::Failed {
            return None;
        }
        held.find_failed(project, workflow, view.run_number)
    }
}

/// The run the run view shows, when it failed at a step Retry Step can run again: what it says of
/// it and offers. `None` for any other run.
pub fn active_failed_run_banner() -> Option<FailedRunBanner> {
    run_views().with(|views| {
        held_runs().with(|held| views.shown_failed_run(held).map(HeldRun::failed_banner))
    })
}

/// The queue inspector offers Retry Step only for the failed run still linked to open work.
pub fn queue_failed_run_banner(
    queue: &factory_github::ProjectWorkQueue,
    item: &factory_github::WorkQueueItem,
) -> Option<FailedRunBanner> {
    if item.run_outcome != Some(factory_github::QueueRunOutcome::Failed)
        || !queue.can_requeue(&item.work_key)
    {
        return None;
    }
    held_runs().with(|held| {
        held.failed
            .values()
            .find(|run| {
                run.saved.project_name == queue.project_name
                    && run.record.work_key.as_ref() == Some(&item.work_key)
                    && Some(run.saved.run_number) == item.run_number
                    && (run.saved.workflow_name == item.workflow_name
                        || run.saved.workflow_id == item.workflow_name)
            })
            .map(HeldRun::failed_banner)
    })
}

/// Retry Step on run `run_id`, which failed at a step that can run again: runs that step again in
/// the run's checkout, and the run goes on from there; or says why it can't.
pub fn retry_failed_run(run_id: &str) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some(run) = held_runs().with_untracked(|held| held.failed.get(run_id).cloned()) else {
        log::warn!(target: "bruk::workflow",
            "workflow.run.retry_refused run_id={run_id} reason=no_retry_point");
        return;
    };
    let banner = run.failed_banner();
    if !banner.can_retry {
        log::warn!(target: "bruk::workflow",
            "workflow.run.retry_refused run_id={run_id} reason=missing_checkout");
        shell().update(|shell| shell.status_message = Some(banner.message));
        return;
    }
    let run_number = run.saved.run_number;
    match resume_run(run) {
        Ok(()) => batch(|| {
            held_runs().update(|held| {
                held.failed.remove(run_id);
            });
            shell().update(|shell| {
                shell.status_message = Some(format!(
                    "Retrying step '{}' of run #{run_number}",
                    banner.step
                ));
            });
        }),
        Err(err) => shell().update(|shell| shell.status_message = Some(err)),
    }
}

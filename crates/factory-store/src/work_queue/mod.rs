//! The work queue: each project's issues, the workflows they go to, and starting, reviewing,
//! stopping and requeueing them.

pub(crate) mod auto_start;
pub(crate) mod checks;
pub(crate) mod source;

use std::collections::{BTreeMap, BTreeSet};

use factory_config::ProjectSettings;
use factory_github::{ProjectWorkQueue, WorkQueueError, WorkQueueStage, WorkQueueViewMode};
use factory_secrets::SecretFix;
use factory_types::ProjectId;
use factory_workflows::ProjectWorkflowsOverview;
use nsh_core::prelude::*;

use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::project_settings::project_settings;
use crate::runs::held_back::{QueueWait, queue_wait_untracked, waiting_queue_workflows};
use crate::runs::registry::{QueueItem, runner_registry};
use crate::runs::spawn::{RunInputs, spawn_real_workflow_run};
use crate::shell::{ActiveView, set_status_message, shell};
use crate::state::{Core, PathLookup, core};
use crate::work_queue::source::{SyncKind, spawn_working_label_update, sync_project_issues};
use crate::workflows_overview::workflows;

/// The work queue of each project, and the Work Queue page's controls.
#[derive(Clone, Default)]
pub(crate) struct Queues {
    pub(crate) work_queues: BTreeMap<String, ProjectWorkQueue>,
    pub(crate) work_queue_view_mode: WorkQueueViewMode,
    pub(crate) work_queue_selected_issue: Option<u32>,
    pub(crate) work_queue_inspector_visible: bool,
    pub(crate) work_queue_unmatched_expanded: bool,
    /// The projects one of whose syncs runs, by name: a project's syncs never overlap.
    pub(crate) syncing: BTreeSet<String>,
}

/// The signal that holds [`Queues`]: what reads it draws again when it changes, and only then.
pub(crate) fn queues() -> Signal<Queues> {
    global::<Queues>()
}

impl Queues {
    pub(crate) fn ensure_queue_mut(
        &mut self,
        core: &Core,
        project_name: &str,
    ) -> &mut ProjectWorkQueue {
        let demo = core.demo_mode;
        self.work_queues
            .entry(project_name.to_owned())
            .or_insert_with(|| {
                if demo {
                    ProjectWorkQueue::for_project(project_name)
                } else {
                    ProjectWorkQueue::empty(project_name)
                }
            })
    }

    pub(crate) fn queue_for_name(&self, core: &Core, project_name: &str) -> ProjectWorkQueue {
        self.work_queues
            .get(project_name)
            .cloned()
            .unwrap_or_else(|| {
                if core.demo_mode {
                    ProjectWorkQueue::for_project(project_name)
                } else {
                    ProjectWorkQueue::empty(project_name)
                }
            })
    }

    pub(crate) fn persist_work_queue_by_name(&self, core: &Core, project_name: &str) {
        let Some(project_id) = core.project_id_by_name(project_name) else {
            return;
        };
        let Some(queue) = self.work_queues.get(project_name).cloned() else {
            return;
        };
        if let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock()
            && let Err(err) = db.save_project_work_queue(project_id, &queue)
        {
            log::error!(
                target: "bruk::storage",
                "db.save_work_queue_failed project_id={project_id} project={project_name:?} err={err}"
            );
        }
    }

    pub(crate) fn persist_active_work_queue(&self, core: &Core) {
        let name = core.selected_project_name();
        self.persist_work_queue_by_name(core, &name);
    }

    pub(crate) fn sync_selected_issue_for_active_project(&mut self, core: &Core) {
        let name = core.selected_project_name();
        let selected_issue = self.work_queue_selected_issue;
        let queue = self.ensure_queue_mut(core, &name);
        let valid = selected_issue.is_some_and(|num| queue.item(num).is_some());
        if !valid {
            let default_issue = queue.default_selected_issue();
            self.work_queue_selected_issue = default_issue;
        }
    }
}

pub fn active_work_queue() -> ProjectWorkQueue {
    core().with(|core| {
        queues().with(|queues| {
            let name = core.selected_project_name();
            queues.queue_for_name(core, &name)
        })
    })
}

pub fn work_queue_for_project(id: ProjectId) -> ProjectWorkQueue {
    core().with(|core| {
        queues().with(|queues| {
            let name = core
                .factory
                .project(id)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            queues.queue_for_name(core, &name)
        })
    })
}

pub fn work_queue_view_mode() -> WorkQueueViewMode {
    queues().with(|s| s.work_queue_view_mode)
}

pub fn set_work_queue_view_mode(mode: WorkQueueViewMode) {
    queues().update(|s| {
        s.work_queue_view_mode = mode;
    });
}

pub fn selected_work_queue_issue() -> Option<u32> {
    queues().with(|s| s.work_queue_selected_issue)
}

pub fn select_work_queue_issue(issue_number: u32) {
    queues().update(|s| {
        s.work_queue_selected_issue = Some(issue_number);
        s.work_queue_inspector_visible = true;
    });
}

pub fn work_queue_inspector_visible() -> bool {
    queues().with(|s| s.work_queue_inspector_visible)
}

pub fn toggle_work_queue_inspector() {
    queues().update(|s| {
        s.work_queue_inspector_visible = !s.work_queue_inspector_visible;
    });
}

pub fn work_queue_unmatched_expanded() -> bool {
    queues().with(|s| s.work_queue_unmatched_expanded)
}

/// Whether one of the selected project's syncs runs, Sync's, Test & Sync's or a check Bruk makes
/// by itself.
pub fn work_queue_syncing() -> bool {
    core().with(|core| {
        let project = core.selected_project_name();
        queues().with(|s| s.syncing.contains(&project))
    })
}

/// When the selected project's queued issue starts, as its inspector says it (BRUK-141): when you
/// press Start Now while the project doesn't start matching work by itself, else when a run
/// finishes while every slot is busy, else at the next check of its issue source.
pub fn work_queue_starts_label() -> String {
    let next_check = checks::selected_project_next_check();
    core().with(|core| {
        project_settings().with(|settings| {
            queues().with(|queues| {
                let project = core.selected_project_name();
                let auto_start = settings
                    .project_settings
                    .get(&project)
                    .is_some_and(|ps| ps.auto_start_matching_work && !ps.archived);
                queues
                    .queue_for_name(core, &project)
                    .starts_label(auto_start, next_check)
            })
        })
    })
}

pub fn toggle_work_queue_unmatched_expanded() {
    queues().update(|s| {
        s.work_queue_unmatched_expanded = !s.work_queue_unmatched_expanded;
    });
}

pub fn start_work_queue_issue(issue_number: u32) {
    let mut real_run = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let demo = core.demo_mode;
                    // An issue whose workflow is switched off, can't take issues or is held back
                    // (BRUK-106) waits where it is.
                    if !demo
                        && let Some(wait) = queues
                            .work_queues
                            .get(&name)
                            .and_then(|queue| queue.item(issue_number))
                            .filter(|item| item.stage == WorkQueueStage::ReadyForAgents)
                            .and_then(|item| queue_wait_untracked(&name, &item.workflow_name))
                    {
                        let issue = queues.work_queues.get(&name).map_or_else(
                            || format!("#{issue_number}"),
                            |queue| queue.issue_reference(issue_number),
                        );
                        shell.status_message =
                            Some(format!("Couldn't start {issue}: {}", wait.message()));
                        return;
                    }
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.start_issue(issue_number) {
                        Ok(run_number) => {
                            let issue = queue.issue_reference(issue_number);
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message =
                                Some(format!("Started issue {issue} as run #{run_number}"));
                            queues.persist_active_work_queue(core);
                            if !demo {
                                real_run = Some(name);
                            }
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    if let Some(project_name) = real_run {
        start_queue_item_run(&project_name, issue_number, true);
    }
}

/// Starts the workflow run for a work queue item the queue has just moved to In progress, the
/// item's issue going to the workflow's input of type `issue`, and remembers which run it is so
/// the item moves on when the run ends. The run is linked to the issue and gets the working
/// label. When the run can't start, the item is held in Needs setup with the reason instead of
/// holding a slot with nothing running; when its workflow is switched off, can't take issues or
/// is held back (BRUK-106), it goes back to wait in Ready for agents.
pub(crate) fn start_queue_item_run(project_name: &str, issue_number: u32, announce: bool) {
    let workflow_name = queues().with_untracked(|s| {
        s.work_queues
            .get(project_name)?
            .item(issue_number)
            .map(|item| item.workflow_name.clone())
    });
    let Some(workflow_name) = workflow_name else {
        return;
    };
    let result = spawn_real_workflow_run(
        project_name,
        &workflow_name,
        RunInputs::Issue(issue_number),
        false,
    );
    if let Ok((run_id, _)) = &result
        && let Ok(mut reg) = runner_registry().lock()
    {
        let db = core().with_untracked(|core| core.db.clone());
        reg.queue_items
            .retain(|_, item| !item.is(db.as_ref(), project_name, issue_number));
        reg.queue_items.insert(
            run_id.clone(),
            QueueItem::new(db.as_ref(), project_name, issue_number),
        );
    }
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    {
                        let queue = queues.ensure_queue_mut(core, project_name);
                        let issue = queue.issue_reference(issue_number);
                        match &result {
                            Ok((_, run_number)) => {
                                if let Some(item) = queue
                                    .items
                                    .iter_mut()
                                    .find(|item| item.issue_number == issue_number)
                                {
                                    item.run_number = Some(*run_number);
                                }
                                if announce {
                                    shell.status_message =
                                        Some(format!("Started issue {issue} as run #{run_number}"));
                                }
                            }
                            Err(not_started) => {
                                // Nothing runs, so no run number goes with the item.
                                if not_started.item_waits() {
                                    queue.return_unstarted_item(issue_number);
                                } else {
                                    queue.hold_unstarted_item_for_setup(
                                        issue_number,
                                        &not_started.message(),
                                    );
                                }
                                if announce {
                                    shell.status_message = Some(format!(
                                        "Couldn't start {issue}: {}",
                                        not_started.message()
                                    ));
                                }
                            }
                        }
                        queues.persist_work_queue_by_name(core, project_name);
                    }
                })
            })
        })
    });
    if result.is_ok() {
        spawn_working_label_update(project_name, issue_number, true);
    }
}

/// Moves the issues of `queue` its project starts by itself to In progress and returns them, for
/// the caller to start their runs ([`start_queue_item_run`]): when the project starts matching
/// work automatically (`settings`), the first queued issues whose workflow can take them
/// (`waiting` names those that can't, with why), until as many as it runs at once are in
/// progress. `passing_over` stays queued: the issue whose run just ended, back in Ready for
/// agents when it was stopped.
pub(crate) fn take_matching_work(
    queue: &mut ProjectWorkQueue,
    settings: &ProjectSettings,
    waiting: &BTreeMap<String, QueueWait>,
    passing_over: Option<u32>,
) -> Vec<u32> {
    let mut started = Vec::new();
    if !settings.auto_start_matching_work || settings.archived {
        return started;
    }
    while queue.busy_slots() < settings.max_concurrent_runs as usize {
        match queue.start_next_queued_where(|item| {
            Some(item.issue_number) != passing_over && !waiting.contains_key(&item.workflow_name)
        }) {
            Ok((issue, _)) => started.push(issue),
            Err(_) => break,
        }
    }
    started
}

/// Starts project `project_name`'s queued issues that can start, as many as it runs at once, when
/// it starts matching work by itself: after one of its runs ended (BRUK-141), finished, failed or
/// stopped. `passing_over` is that run's issue, which a stop put back in Ready for agents.
pub(crate) fn start_matching_work(project_name: &str, passing_over: Option<u32>) {
    let taken = core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            workflows().with_untracked(|workflows| {
                queues().with_untracked(|queues| {
                    if core.demo_mode {
                        return None;
                    }
                    let project = settings.project_settings.get(project_name)?;
                    let mut queue = queues.work_queues.get(project_name)?.clone();
                    let waiting = waiting_queue_workflows(core, settings, workflows, &queue);
                    let started = take_matching_work(&mut queue, project, &waiting, passing_over);
                    (!started.is_empty()).then_some((queue, started))
                })
            })
        })
    });
    let Some((queue, started)) = taken else {
        return;
    };
    core().with_untracked(|core| {
        queues().update(|queues| {
            queues.work_queues.insert(project_name.to_owned(), queue);
            queues.persist_work_queue_by_name(core, project_name);
        })
    });
    log::info!(
        target: "bruk::work_queue",
        "work_queue.run_ended.started project={project_name:?} passed_over={passing_over:?} started={started:?}"
    );
    for issue in started {
        start_queue_item_run(project_name, issue, false);
    }
}

pub fn start_next_queued_issue() {
    let mut started_issue = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let demo = core.demo_mode;
                    // Issues whose workflow is switched off, can't take issues or is held back
                    // (BRUK-106) wait; the next one that can start does.
                    let held = if demo {
                        BTreeMap::new()
                    } else {
                        project_settings().with_untracked(|settings| {
                            workflows().with_untracked(|workflows| {
                                queues
                                    .work_queues
                                    .get(&name)
                                    .map_or_else(BTreeMap::new, |queue| {
                                        waiting_queue_workflows(core, settings, workflows, queue)
                                    })
                            })
                        })
                    };
                    let queue = queues.ensure_queue_mut(core, &name);
                    let next = queue
                        .start_next_queued_where(|item| !held.contains_key(&item.workflow_name));
                    if let Err(WorkQueueError::NoQueuedIssues) = next
                        && let Some(wait) = queue
                            .items_in_stage(WorkQueueStage::ReadyForAgents)
                            .first()
                            .and_then(|item| held.get(&item.workflow_name))
                    {
                        shell.status_message =
                            Some(format!("No queued issue can start: {}", wait.message()));
                        return;
                    }
                    match next {
                        Ok((issue_number, run_number)) => {
                            let issue = queue.issue_reference(issue_number);
                            shell.active_view = ActiveView::WorkQueue;
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Started next queued issue {issue} as run #{run_number}"
                            ));
                            queues.persist_active_work_queue(core);
                            if !demo {
                                started_issue = Some((name, issue_number));
                            }
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    if let Some((project_name, issue_number)) = started_issue {
        start_queue_item_run(&project_name, issue_number, true);
    }
}

pub fn reassign_work_queue_workflow(issue_number: u32, workflow_name: &str) {
    let wf = workflow_name.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.reassign_workflow(issue_number, &wf) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            shell.status_message =
                                Some(format!("Assigned {issue} to workflow '{wf}'"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn skip_work_queue_issue(issue_number: u32) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.skip_issue(issue_number) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            let next_selected = queue.default_selected_issue();
                            queues.work_queue_selected_issue = next_selected;
                            shell.status_message = Some(format!("Skipped issue {issue}"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn approve_work_queue_review(issue_number: u32) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.approve_review(issue_number) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message =
                                Some(format!("Approved review gate for {issue} — PR merged"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn request_changes_work_queue_review(issue_number: u32) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.request_changes(issue_number) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message =
                                Some(format!("Requested changes on {issue} — resumed agent run"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

/// Stops the run of an In progress work queue item and puts the item back in Ready for agents.
/// The run's end takes the working label off its issue; an item with no run going has it
/// taken off here.
pub fn stop_work_queue_issue(issue_number: u32) {
    let mut stopped = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.stop_in_progress(issue_number) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message =
                                Some(format!("Stopped run for {issue} and re-queued"));
                            queues.persist_active_work_queue(core);
                            stopped = Some(name);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    let Some(project_name) = stopped else {
        return;
    };
    // The item is back in Ready for agents, so the run is no longer its run: its end leaves the
    // item alone.
    let db = core().with_untracked(|core| core.db.clone());
    let control = runner_registry().lock().ok().and_then(|mut reg| {
        let run_id = reg
            .queue_items
            .iter()
            .find(|(_, item)| item.is(db.as_ref(), &project_name, issue_number))
            .map(|(run_id, _)| run_id.clone())?;
        reg.queue_items.remove(&run_id);
        reg.active_runs.get(&run_id).map(|run| run.control.clone())
    });
    log::info!(
        target: "bruk::work_queue",
        "work_queue.stop project={project_name:?} item={issue_number} run_going={}",
        control.is_some()
    );
    match control {
        Some(control) => control.stop(),
        None => spawn_working_label_update(&project_name, issue_number, false),
    }
}

pub fn requeue_work_queue_issue(issue_number: u32) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.requeue_issue(issue_number) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!("Re-queued issue {issue}"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn queue_unmatched_work_issue(issue_number: u32) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.queue_unmatched_issue(issue_number) {
                        Ok(()) => {
                            let issue = queue.issue_reference(issue_number);
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message =
                                Some(format!("Added issue {issue} to Ready for agents"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn open_work_queue_issue_url(url: &str) {
    let url_owned = url.to_owned();
    let should_open = core().with_untracked(|s| {
        !s.demo_mode
            && matches!(s.path_lookup, PathLookup::SystemPath)
            && (url_owned.starts_with("https://") || url_owned.starts_with("http://"))
    });
    set_status_message(format!("Issue URL: {url_owned}"));
    if should_open {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("/usr/bin/open")
                .arg(&url_owned)
                .spawn();
        }
    }
}

/// Why intake can't send issues to the selected project's workflow `workflow_name` (its name or
/// id), when an issue can't run it: Project Settings › Issues & intake flags the rules and
/// fallback that name it. `None` for a workflow the project doesn't have.
pub fn intake_workflow_problem(workflow_name: &str) -> Option<String> {
    if workflow_name.trim().is_empty() {
        return None;
    }
    core().with(|core| {
        workflows().with(|workflows| {
            let project = core.selected_project_name();
            let overview = workflows.workflows_overview_for_name(core, &project);
            overview_intake_problem(&overview, workflow_name)
        })
    })
}

/// Why intake can't send issues to `overview`'s workflow `workflow_name` (its name or id), when
/// an issue can't run it ([`intake_workflow_problem`]). `None` for a workflow `overview` doesn't
/// list.
pub(crate) fn overview_intake_problem(
    overview: &ProjectWorkflowsOverview,
    workflow_name: &str,
) -> Option<String> {
    let workflow_name = workflow_name.trim();
    if workflow_name.is_empty() {
        return None;
    }
    let entry = overview
        .workflows
        .iter()
        .find(|entry| entry.name == workflow_name || entry.id == workflow_name)?;
    let reason = entry.issue_problem()?;
    Some(format!("An issue can't run '{}': {reason}.", entry.name))
}

pub fn has_queued_work_issues() -> bool {
    core().with(|core| {
        queues().with(|queues| {
            let name = core.selected_project_name();
            queues.queue_for_name(core, &name).waiting_count() > 0
        })
    })
}

/// Resumes all `NeedsSetup` items in the active (or specified) project's work queue.
pub fn resume_queued_work_for_project(project_id: ProjectId) {
    let mut resumed_issues = Vec::new();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    inbox().update(|inbox| {
                        let Some(pname) = core.factory.project(project_id).map(|p| p.name.clone())
                        else {
                            return;
                        };
                        let queue = queues.ensure_queue_mut(core, &pname);
                        resumed_issues = queue.resume_setup_held_items();
                        queues.persist_work_queue_by_name(core, &pname);
                        let cleared = inbox.inbox.clear_secret_problems(|p| {
            matches!(p.fix, SecretFix::ResumeQueuedWork { project_id: pid } if pid == project_id)
        });
                        close_notifications(cleared);
                        inbox.sync_inbox_selection_and_drafts();
                        shell.status_message = Some(format!(
                            "Resumed {} held issue(s) in {pname}.",
                            resumed_issues.len()
                        ));
                    })
                })
            })
        })
    });
    if !resumed_issues.is_empty()
        && let Some(project_name) =
            core().with_untracked(|core| core.factory.project(project_id).map(|p| p.name.clone()))
    {
        sync_project_issues(&project_name, SyncKind::Sync);
    }
}

pub fn resume_work_queue_issue(issue_number: u32) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let pname = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &pname);
                    if let Some(item) = queue
                        .items
                        .iter_mut()
                        .find(|i| i.issue_number == issue_number)
                        && item.stage == WorkQueueStage::NeedsSetup
                    {
                        item.stage = WorkQueueStage::ReadyForAgents;
                        item.status_text = "Queued".to_owned();
                    }
                    let issue = queue.issue_reference(issue_number);
                    queues.persist_work_queue_by_name(core, &pname);
                    shell.status_message = Some(format!("Moved {issue} back to Ready for agents."));
                })
            })
        })
    });
}

//! The work queue: each project's issues, the workflows they go to, and starting, reviewing,
//! stopping and requeueing them.

pub(crate) mod source;

use std::collections::BTreeMap;

use factory_github::{
    ProjectWorkQueue, WorkQueueError, WorkQueueStage, WorkQueueViewMode, work_item_name,
    work_item_reference,
};
use factory_secrets::SecretFix;
use factory_types::ProjectId;
use nsh_core::prelude::*;

use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::project_settings::project_settings;
use crate::runs::held_back::{held_back_queue_workflows, workflow_hold_untracked};
use crate::runs::registry::runner_registry;
use crate::runs::spawn::{NotStarted, spawn_real_workflow_run};
use crate::shell::{ActiveView, set_status_message, shell};
use crate::state::{Core, PathLookup, core};
use crate::work_queue::source::{spawn_working_label_update, sync_issues_for_active_project};
use crate::workflows_overview::workflows;

/// The work queue of each project, and the Work Queue page's controls.
#[derive(Clone, Default)]
pub(crate) struct Queues {
    pub(crate) work_queues: BTreeMap<String, ProjectWorkQueue>,
    pub(crate) work_queue_view_mode: WorkQueueViewMode,
    pub(crate) work_queue_selected_issue: Option<u32>,
    pub(crate) work_queue_inspector_visible: bool,
    pub(crate) work_queue_ad_hoc_open: bool,
    pub(crate) work_queue_unmatched_expanded: bool,
    pub(crate) work_queue_syncing: bool,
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

pub fn work_queue_ad_hoc_open() -> bool {
    queues().with(|s| s.work_queue_ad_hoc_open)
}

pub fn set_work_queue_ad_hoc_open(open: bool) {
    queues().update(|s| {
        s.work_queue_ad_hoc_open = open;
    });
}

pub fn open_work_queue_ad_hoc() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    if let Some(pid) = core.selected_project {
                        shell.expanded_projects.insert(pid);
                    }
                    shell.active_view = ActiveView::WorkQueue;
                    queues.work_queue_ad_hoc_open = true;
                    queues.sync_selected_issue_for_active_project(core);
                })
            })
        })
    });
}

pub fn work_queue_unmatched_expanded() -> bool {
    queues().with(|s| s.work_queue_unmatched_expanded)
}

pub fn work_queue_syncing() -> bool {
    queues().with(|s| s.work_queue_syncing)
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
                    // An issue whose workflow is held back waits where it is (BRUK-106).
                    if !demo
                        && let Some(hold) = queues
                            .work_queues
                            .get(&name)
                            .and_then(|queue| queue.item(issue_number))
                            .filter(|item| item.stage == WorkQueueStage::ReadyForAgents)
                            .and_then(|item| workflow_hold_untracked(&name, &item.workflow_name))
                    {
                        shell.status_message = Some(format!(
                            "Couldn't start {}: {}",
                            work_item_reference(issue_number),
                            hold.refusal()
                        ));
                        return;
                    }
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.start_issue(issue_number) {
                        Ok(run_number) => {
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Started {} as run #{run_number}",
                                work_item_name(issue_number)
                            ));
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

/// Starts the workflow run for a work queue item the queue has just moved to In progress, and
/// remembers which run it is so the item moves on when the run ends. An issue's run is linked to
/// the issue and gets the working label; an ad-hoc run's isn't. When the run can't
/// start, the item is held in Needs setup with the reason instead of holding a slot with nothing
/// running; when its workflow is held back (BRUK-106), it goes back to wait in Ready for agents.
pub(crate) fn start_queue_item_run(project_name: &str, issue_number: u32, announce: bool) {
    let item = queues().with_untracked(|s| {
        s.work_queues
            .get(project_name)?
            .item(issue_number)
            .map(|item| {
                (
                    item.workflow_name.clone(),
                    item.title.clone(),
                    !item.is_ad_hoc(),
                )
            })
    });
    let Some((workflow_name, title, from_tracker)) = item else {
        return;
    };
    let result = spawn_real_workflow_run(
        project_name,
        &workflow_name,
        &title,
        from_tracker.then_some(issue_number),
        false,
    );
    if let Ok((run_id, _)) = &result
        && let Ok(mut reg) = runner_registry().lock()
    {
        reg.queue_items.retain(|_, (queue_project, issue)| {
            !(queue_project == project_name && *issue == issue_number)
        });
        reg.queue_items
            .insert(run_id.clone(), (project_name.to_owned(), issue_number));
    }
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    {
        let queue = queues.ensure_queue_mut(core, project_name);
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
                    shell.status_message = Some(if from_tracker {
                        format!("Started issue #{issue_number} as run #{run_number}")
                    } else {
                        format!("Started ad-hoc run #{run_number} ({workflow_name}): {title}")
                    });
                }
            }
            Err(not_started) => {
                // Nothing runs, so no run number goes with the item.
                match not_started {
                    NotStarted::HeldBack(_) => {
                        queue.return_unstarted_item(issue_number);
                    }
                    NotStarted::Failed(reason) => {
                        queue.hold_unstarted_item_for_setup(issue_number, reason);
                    }
                }
                if announce {
                    shell.status_message = Some(format!(
                        "Couldn't start {}: {}",
                        work_item_reference(issue_number),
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
    if from_tracker && result.is_ok() {
        spawn_working_label_update(project_name, issue_number, true);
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
                    // Issues whose workflow is held back wait; the next one that can start does
                    // (BRUK-106).
                    let held = if demo {
                        BTreeMap::new()
                    } else {
                        project_settings().with_untracked(|settings| {
                            workflows().with_untracked(|workflows| {
                                queues
                                    .work_queues
                                    .get(&name)
                                    .map_or_else(BTreeMap::new, |queue| {
                                        held_back_queue_workflows(core, settings, workflows, queue)
                                    })
                            })
                        })
                    };
                    let queue = queues.ensure_queue_mut(core, &name);
                    let next = queue
                        .start_next_queued_where(|item| !held.contains_key(&item.workflow_name));
                    if let Err(WorkQueueError::NoQueuedIssues) = next
                        && let Some(hold) = queue
                            .items_in_stage(WorkQueueStage::ReadyForAgents)
                            .first()
                            .and_then(|item| held.get(&item.workflow_name))
                    {
                        shell.status_message =
                            Some(format!("No queued issue can start: {}", hold.refusal()));
                        return;
                    }
                    match next {
                        Ok((issue_number, run_number)) => {
                            shell.active_view = ActiveView::WorkQueue;
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Started next queued {} as run #{run_number}",
                                work_item_name(issue_number)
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
                            shell.status_message = Some(format!(
                                "Assigned {} to workflow '{wf}'",
                                work_item_reference(issue_number)
                            ));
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
                            let next_selected = queue.default_selected_issue();
                            queues.work_queue_selected_issue = next_selected;
                            shell.status_message =
                                Some(format!("Skipped {}", work_item_name(issue_number)));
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
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Approved review gate for #{issue_number} — PR merged"
                            ));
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
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Requested changes on #{issue_number} — resumed agent run"
                            ));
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
/// taken off here, and an ad-hoc item has no label to take off.
pub fn stop_work_queue_issue(issue_number: u32) {
    let mut stopped = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    let ad_hoc = queue
                        .item(issue_number)
                        .is_some_and(|item| item.is_ad_hoc());
                    match queue.stop_in_progress(issue_number) {
                        Ok(()) => {
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Stopped run for {} and re-queued",
                                work_item_reference(issue_number)
                            ));
                            queues.persist_active_work_queue(core);
                            stopped = Some((name, ad_hoc));
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    let Some((project_name, ad_hoc)) = stopped else {
        return;
    };
    // The item is back in Ready for agents, so the run is no longer its run: its end leaves the
    // item alone.
    let control = runner_registry().lock().ok().and_then(|mut reg| {
        let run_id = reg
            .queue_items
            .iter()
            .find(|(_, (queue_project, issue))| {
                *queue_project == project_name && *issue == issue_number
            })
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
        None if !ad_hoc => {
            spawn_working_label_update(&project_name, issue_number, false);
        }
        None => {}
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
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message =
                                Some(format!("Re-queued {}", work_item_name(issue_number)));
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
                            queues.work_queue_selected_issue = Some(issue_number);
                            shell.status_message = Some(format!(
                                "Added {} to Ready for agents",
                                work_item_name(issue_number)
                            ));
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

pub fn launch_ad_hoc_work_run(workflow_name: &str, title: &str) -> bool {
    let wf = workflow_name.to_owned();
    let prompt = title.to_owned();
    let mut launched = false;
    let mut real_run = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let demo = core.demo_mode;
                    if !demo && let Some(hold) = workflow_hold_untracked(&name, &wf) {
                        shell.status_message =
                            Some(format!("Couldn't start the ad-hoc run: {}", hold.refusal()));
                        return;
                    }
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.launch_ad_hoc(&wf, &prompt) {
                        Ok((issue_no, run_no)) => {
                            queues.work_queue_selected_issue = Some(issue_no);
                            queues.work_queue_ad_hoc_open = false;
                            shell.status_message = Some(format!(
                                "Started ad-hoc run #{run_no} ({wf}): {}",
                                prompt.trim()
                            ));
                            queues.persist_active_work_queue(core);
                            launched = true;
                            if !demo {
                                real_run = Some((name, issue_no));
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
    // An ad-hoc item isn't a GitHub issue, so its run isn't linked to one.
    if let Some((project_name, item_no)) = real_run {
        start_queue_item_run(&project_name, item_no, true);
    }
    launched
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
    if !resumed_issues.is_empty() {
        sync_issues_for_active_project(false);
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
                    queues.persist_work_queue_by_name(core, &pname);
                    shell.status_message = Some(format!(
                        "Moved {} back to Ready for agents.",
                        work_item_reference(issue_number)
                    ));
                })
            })
        })
    });
}

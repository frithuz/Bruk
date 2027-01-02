//! Keep approval bound to both the exact run and the open profile.
use super::{cleanup::remove_deleted_run_files, registry::runner_registry};
use crate::{
    artifacts::database,
    jobs::run_in_background,
    shell::{ActiveView, set_status_message},
    state::{core, runner, update_app_state},
};
use factory_storage::{ProjectDatabase, RunRemovalImpact, StorageError};
use std::sync::{Arc, Mutex};

pub fn run_deleted(project: &str, number: u32) -> bool {
    core().with(|c| {
        c.registered_projects()
            .any(|p| p.name == project && c.deleted_runs.contains(&(p.id, number)))
    })
}

pub fn selected_run_deleted(number: u32) -> bool {
    core().with(|c| {
        c.selected_project
            .is_some_and(|p| c.deleted_runs.contains(&(p, number)))
    })
}

pub struct RunDeletion {
    db: Arc<Mutex<ProjectDatabase>>,
    pub impact: RunRemovalImpact,
}

const UNAVAILABLE: &str = "Couldn’t check this run. Refresh Run history and try again.";

fn explain(error: StorageError) -> &'static str {
    match error {
        StorageError::RunRemoval(message) => message,
        _ => UNAVAILABLE,
    }
}

fn active(id: &str) -> bool {
    runner_registry()
        .lock()
        .map_or(true, |r| r.active_runs.contains_key(id))
}

pub fn review_run_deletion(id: &str) -> Result<RunDeletion, &'static str> {
    if active(id) {
        return Err("Stop the run before deleting it.");
    }
    let db = database().ok_or("Run deletion is unavailable for this profile.")?;
    let impact = db
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .run_removal_impact(id)
        .map_err(explain)?;
    Ok(RunDeletion { db, impact })
}

impl RunDeletion {
    pub fn delete(self) {
        let Self { db, impact } = self;
        if !database().is_some_and(|current| Arc::ptr_eq(&current, &db)) || active(&impact.id) {
            set_status_message("The run or profile changed. Review the run again.".to_owned());
            return;
        }
        let target = impact.clone();
        let worker = db.clone();
        run_in_background(
            "Deleting run",
            move || {
                let db = worker.lock().map_err(|_| UNAVAILABLE)?;
                match db.delete_reviewed_run(&target) {
                    Ok(()) => Ok(None),
                    Err(e) if matches!(db.run_was_deleted(&target.id), Ok(true)) => {
                        Ok(Some(explain(e)))
                    }
                    Err(e) => Err(explain(e)),
                }
            },
            move |outcome| {
                if !database().is_some_and(|current| Arc::ptr_eq(&current, &db)) {
                    return;
                }
                match outcome.unwrap_or(Err(UNAVAILABLE)) {
                    Ok(warning) => {
                        forget(&db, &impact);
                        set_status_message(
                            warning
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("Run #{} was deleted.", impact.number)),
                        );
                        finish_folders();
                    }
                    Err(message) => set_status_message(message.to_owned()),
                }
            },
        );
    }
}

fn forget(db: &Mutex<ProjectDatabase>, deleted: &RunRemovalImpact) {
    let id = &deleted.id;
    crate::run_page::forget(id);
    update_app_state(|s| {
        s.core
            .deleted_runs
            .insert((deleted.project_id, deleted.number));
        s.runs_overview.saved_run_changed(deleted.project_id);
        s.held.failed.remove(id);
        s.held.interrupted.remove(id);
        s.held.runs.remove(id);
        s.inbox
            .review_notes
            .retain(|gate, _| !super::hold::is_gate_of(gate, id));
        let views = &mut s.run_views;
        views.background_run_views.remove(id);
        views.run_start_gates.remove(id);
        if let Some(key) = views
            .workflow_run_slots
            .iter()
            .find_map(|(key, shown)| (shown == id).then(|| key.clone()))
        {
            views.workflow_run_slots.remove(&key);
            views.workflow_runs_detail.remove(&key);
            if views.active_workflow_run_key == key {
                views.active_workflow_run_key = Default::default();
                views.workflow_run_selected_step = 0;
                if s.shell.active_view == ActiveView::WorkflowRun {
                    s.shell.active_view = ActiveView::RunHistory;
                    s.runs_overview.open_for(deleted.project_id);
                }
            }
        }
        if s.workspace.selected_run.as_ref() == Some(id) {
            s.workspace.select_run(s.core, None);
        }
        s.workspace.saved_run_changed(s.core, deleted.project_id);
        // Retain a recognizable, inert Inbox link, never its answer or note.
        for item in &mut s.inbox.inbox.answered_today {
            if item.project_name == deleted.project && item.run_number == deleted.number {
                item.title = format!("Run #{} was deleted", deleted.number);
                item.subtitle = "Run deleted".to_owned();
                item.outcome = "Deleted".to_owned();
                item.note = None;
                item.context_label.clear();
            }
        }
        if let Some(project) = s.core.registered_project(deleted.project_id) {
            crate::load::reload_run_history(s.workflows, db, project);
        }
        s.dashboard.refresh_dashboard_dataset(s.core, s.chats);
    });
    crate::artifacts::refresh();
    crate::tool_output::refresh();
}

pub(crate) fn finish_folders() {
    let Some(db) = database() else { return };
    let Some(root) = core().with_untracked(|c| c.home.as_ref().map(|h| h.runs_dir())) else {
        return;
    };
    let runner = runner();
    run_in_background(
        "Cleaning up deleted run folders",
        move || {
            let ids = db.lock().ok()?.pending_run_folders().ok()?;
            let mut failed = false;
            for id in ids {
                if remove_deleted_run_files(&root, &id, runner.as_ref()).is_ok() {
                    db.lock().ok()?.finish_run_folder(&id).ok()?;
                } else {
                    failed = true;
                }
            }
            Some(!failed)
        },
        |outcome| {
            if !matches!(outcome, Ok(Some(true))) {
                set_status_message(
                    "Some deleted run files could not be removed. Check storage and reopen Bruk to finish.",
                );
            }
        },
    );
}

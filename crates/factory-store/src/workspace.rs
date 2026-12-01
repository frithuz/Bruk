//! The project workspace: its workflows and runs, and launching one.

use factory_types::{RunId, RunStatus, Workflow, WorkflowId, WorkflowRun};
use factory_workflows::DryRunExecutor;
use nsh_core::prelude::*;

use crate::shell::shell;
use crate::state::core;

/// The project workspace: the workflow and run selected in it.
#[derive(Clone, Default)]
pub(crate) struct Workspace {
    pub(crate) selected_workflow: Option<WorkflowId>,
    pub(crate) selected_run: Option<RunId>,
}

/// The signal that holds [`Workspace`]: what reads it draws again when it changes, and only then.
pub(crate) fn workspace() -> Signal<Workspace> {
    global::<Workspace>()
}

pub fn workflow_ids() -> Vec<WorkflowId> {
    core().with(|s| s.factory.workflows().iter().map(|w| w.id).collect())
}

pub fn workflow_by_id(id: WorkflowId) -> Option<Workflow> {
    core().with(|s| s.factory.workflow(id).cloned())
}

pub fn selected_workflow_id() -> Option<WorkflowId> {
    workspace().with(|s| s.selected_workflow)
}

pub fn selected_workflow() -> Option<Workflow> {
    core().with(|core| {
        workspace().with(|workspace| {
            workspace
                .selected_workflow
                .and_then(|id| core.factory.workflow(id).cloned())
        })
    })
}

pub fn select_workflow(id: WorkflowId) {
    batch(|| {
        shell().update(|shell| {
            workspace().update(|workspace| {
                workspace.selected_workflow = Some(id);
                shell.status_message = None;
            })
        })
    });
}

pub fn run_ids_for_selected_project() -> Vec<RunId> {
    core().with(|s| {
        let Some(project_id) = s.selected_project else {
            return Vec::new();
        };
        s.factory
            .runs_for_project(project_id)
            .into_iter()
            .map(|run| run.id)
            .collect()
    })
}

pub fn run_by_id(id: RunId) -> Option<WorkflowRun> {
    core().with(|s| s.factory.run(id).cloned())
}

pub fn selected_run_id() -> Option<RunId> {
    workspace().with(|s| s.selected_run)
}

pub fn selected_run() -> Option<WorkflowRun> {
    core().with(|core| {
        workspace().with(|workspace| {
            workspace
                .selected_run
                .and_then(|id| core.factory.run(id).cloned())
        })
    })
}

pub fn select_run(id: RunId) {
    workspace().update(|s| {
        s.selected_run = Some(id);
    });
}

pub fn launch_run(task_prompt: &str) -> bool {
    let mut launched = false;
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workspace().update(|workspace| {
                    let (Some(project_id), Some(workflow_id)) =
                        (core.selected_project, workspace.selected_workflow)
                    else {
                        shell.status_message =
                            Some("Select a project and workflow first.".to_owned());
                        return;
                    };
                    match core.factory.start_run(project_id, workflow_id, task_prompt) {
                        Ok(run) => {
                            let run_id = run.id;
                            workspace.selected_run = Some(run_id);
                            shell.status_message = Some(format!("Started run #{run_id}"));
                            launched = true;
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    launched
}

pub fn advance_selected_run() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workspace().with_untracked(|workspace| {
                    let Some(run_id) = workspace.selected_run else {
                        return;
                    };
                    match core.factory.advance_run(run_id, &DryRunExecutor) {
                        Ok(run) => {
                            shell.status_message =
                                Some(format!("Run #{} is now {}", run.id, run.status.label()));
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

pub fn approve_selected_run_step() {
    let is_waiting = core().with_untracked(|core| {
        workspace().with_untracked(|workspace| {
            workspace
                .selected_run
                .and_then(|id| core.factory.run(id))
                .is_some_and(|run| run.status == RunStatus::WaitingForApproval)
        })
    });
    if is_waiting {
        advance_selected_run();
    }
}

pub fn cancel_selected_run() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workspace().with_untracked(|workspace| {
                    let Some(run_id) = workspace.selected_run else {
                        return;
                    };
                    match core.factory.cancel_run(run_id) {
                        Ok(run) => {
                            shell.status_message = Some(format!("Cancelled run #{}", run.id));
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

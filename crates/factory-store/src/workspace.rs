//! The project workspace: its workflows and runs, and launching one.
//!
//! The Workspace page lists the selected project's catalog, as the Workflows page does: its
//! `.agents/bruk/` workflows, Bruk's built-in ones and those of the modules that are on. A
//! workflow switched off in Project Settings › Workflows, or held back from new runs (BRUK-106),
//! says so there and starts no run. The workflow picked there is kept for each project, and a run
//! of it starts from Run…, the form its inputs make, as on the Workflows page.
//!
//! Beside them it lists the project's runs (BRUK-221): those still going, those held before a step
//! and its latest saved ones, each once, newest first, each changing as its run does. Pressing one
//! opens it in the run view, whatever it is.

use std::collections::BTreeMap;

use factory_types::{ProjectId, RunStatus, WorkflowRun};
use factory_workflows::{DryRunExecutor, UnloadedDefinition, WorkflowOverviewEntry};
use nsh_core::prelude::*;

use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::run_form::{entry_switched_off, reset_run_form, run_form};
use crate::runs::held_back::{WorkflowHold, project_workflow_hold};
use crate::runs::hold::{HeldRuns, held_runs};
use crate::runs::project_runs::{ProjectRun, SavedRuns, project_runs};
use crate::runs::spawn::switched_off_message;
use crate::runs::view::{RunViews, open_workflow_run_by_id, run_views};
use crate::shell::shell;
use crate::state::{Core, core};
use crate::workflows_overview::{Workflows, workflows};

/// The project workspace: the workflow picked on it for each project, whether Run… is open, and
/// the runs it lists and the one selected.
#[derive(Clone, Default)]
pub(crate) struct Workspace {
    /// The id of the workflow picked on each project's Workspace page, by project name.
    pub(crate) selected_workflows: BTreeMap<String, String>,
    /// Whether Run… is open on the Workspace page, for the selected project's selected workflow.
    pub(crate) run_open: bool,
    /// The id of the run selected among the selected project's runs.
    pub(crate) selected_run: Option<String>,
    /// The selected project's latest saved runs, which its runs are listed with: read again as its
    /// Workspace page opens, and as one of its runs is saved.
    pub(crate) saved_runs: SavedRuns,
}

/// The signal that holds [`Workspace`]: what reads it draws again when it changes, and only then.
pub(crate) fn workspace() -> Signal<Workspace> {
    global::<Workspace>()
}

impl Workspace {
    /// The selected project's runs, as its Workspace page lists them ([`project_runs`]).
    pub(crate) fn runs(&self, core: &Core, views: &RunViews, held: &HeldRuns) -> Vec<ProjectRun> {
        let Some(project_id) = core.selected_project else {
            return Vec::new();
        };
        project_runs(
            core,
            views,
            held,
            self.saved_runs.of(project_id),
            project_id,
        )
    }

    /// Reads the selected project's latest saved runs again, as its Workspace page opens. The run
    /// selected stays while it's one of the project's runs; otherwise its newest is selected.
    pub(crate) fn follow_selected_project(
        &mut self,
        core: &Core,
        views: &RunViews,
        held: &HeldRuns,
    ) {
        self.saved_runs = SavedRuns::load(core, core.selected_project);
        let runs = self.runs(core, views, held);
        let listed = self
            .selected_run
            .as_ref()
            .is_some_and(|id| runs.iter().any(|run| &run.id == id));
        if !listed {
            self.selected_run = runs.first().map(|run| run.id.clone());
        }
    }

    /// Reads project `project_id`'s latest saved runs again when they are the ones kept: one of
    /// its runs has just been saved, as it ended or was held.
    pub(crate) fn saved_run_changed(&mut self, core: &Core, project_id: ProjectId) {
        if self.saved_runs.project_id == Some(project_id) {
            self.saved_runs = SavedRuns::load(core, Some(project_id));
        }
    }

    /// The workflow selected on project `project`'s Workspace page among its `workflows`: the
    /// one picked there while the project still has it, else the first that can start a run, else
    /// the first.
    pub(crate) fn selected_workflow_among(
        &self,
        project: &str,
        workflows: &[WorkspaceWorkflow],
    ) -> Option<String> {
        self.selected_workflows
            .get(project)
            .filter(|id| workflows.iter().any(|workflow| &workflow.entry.id == *id))
            .cloned()
            .or_else(|| {
                workflows
                    .iter()
                    .find(|workflow| workflow.can_start())
                    .or_else(|| workflows.first())
                    .map(|workflow| workflow.entry.id.clone())
            })
    }
}

/// A workflow the Workspace page lists: the selected project's catalog entry for it, and what
/// keeps it from starting a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceWorkflow {
    pub entry: WorkflowOverviewEntry,
    /// Whether it's switched off in Project Settings › Workflows.
    pub switched_off: bool,
    /// Why new runs of it are held back (BRUK-106), when they are.
    pub hold: Option<WorkflowHold>,
}

impl WorkspaceWorkflow {
    /// Whether a run of it can start: it's neither switched off nor held back.
    pub fn can_start(&self) -> bool {
        !self.switched_off && self.hold.is_none()
    }

    /// Why it starts no run because it's switched off, when it is.
    pub fn switched_off_message(&self) -> Option<String> {
        self.switched_off
            .then(|| switched_off_message(&self.entry.name))
    }
}

/// What the Workspace page's workflow picker shows for the selected project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceWorkflows {
    /// Its catalog's workflows, in the catalog's order.
    pub workflows: Vec<WorkspaceWorkflow>,
    /// The id of the one selected (see [`Workspace::selected_workflow_among`]).
    pub selected: Option<String>,
    /// What didn't load into its catalog (BRUK-142), which the Workflows page lists with why.
    pub unloaded: Vec<UnloadedDefinition>,
}

impl WorkspaceWorkflows {
    /// The workflow selected.
    pub fn selected_workflow(&self) -> Option<&WorkspaceWorkflow> {
        let selected = self.selected.as_deref()?;
        self.workflows
            .iter()
            .find(|workflow| workflow.entry.id == selected)
    }

    /// What to say when definitions didn't load into the project's catalog, so their workflows
    /// aren't listed.
    pub fn unloaded_notice(&self) -> Option<String> {
        if self.unloaded.is_empty() {
            return None;
        }
        let noun = if self.unloaded.len() == 1 {
            "definition"
        } else {
            "definitions"
        };
        let labels = self
            .unloaded
            .iter()
            .map(UnloadedDefinition::label)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "{} {noun} didn't load into this project's catalog: {labels}. The Workflows page says why.",
            self.unloaded.len()
        ))
    }

    /// What to say when none of the project's workflows can start a run: it has none, or each is
    /// switched off or held back.
    pub fn nothing_to_run_notice(&self) -> Option<String> {
        if self.workflows.is_empty() {
            return Some(
                "This project has no workflows. Add one on the Workflows page to run it here."
                    .to_owned(),
            );
        }
        (!self.workflows.iter().any(WorkspaceWorkflow::can_start)).then(|| {
            "None of this project's workflows can start a run now: each is switched off or held back."
                .to_owned()
        })
    }
}

/// The selected project's workflows as its Workspace page lists them (see
/// [`workspace_workflows`]).
pub(crate) fn selected_project_workspace_workflows(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    workspace: &Workspace,
) -> WorkspaceWorkflows {
    let project = core.selected_project_name();
    let project_settings = settings.active_project_settings_clone(core);
    let listed: Vec<WorkspaceWorkflow> = workflows
        .workflows_overview_for_name(core, &project)
        .workflows
        .into_iter()
        .map(|entry| WorkspaceWorkflow {
            switched_off: entry_switched_off(&project_settings, &entry),
            hold: project_workflow_hold(core, settings, workflows, &project, &entry.id),
            entry,
        })
        .collect();
    let selected = workspace.selected_workflow_among(&project, &listed);
    let unloaded = workflows
        .catalogs
        .get(&project)
        .map(|catalog| catalog.unloaded.clone())
        .unwrap_or_default();
    WorkspaceWorkflows {
        workflows: listed,
        selected,
        unloaded,
    }
}

/// The selected project's workflows, for its Workspace page: its `.agents/bruk/` workflows,
/// Bruk's built-in ones and those of the modules that are on (in Demo Mode, its sample ones),
/// each with whether it's switched off or held back, and the one selected.
pub fn workspace_workflows() -> WorkspaceWorkflows {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                workspace().with(|workspace| {
                    selected_project_workspace_workflows(core, settings, workflows, workspace)
                })
            })
        })
    })
}

/// Selects the selected project's workflow `workflow_id` on its Workspace page. Run… closes
/// when it was open for another workflow.
pub fn select_workspace_workflow(workflow_id: &str) {
    let id = workflow_id.to_owned();
    let project = core().with_untracked(Core::selected_project_name);
    let form_for_it =
        run_form().with_untracked(|form| form.project == project && form.workflow_id == id);
    batch(|| {
        shell().update(|shell| {
            workspace().update(|workspace| {
                if !form_for_it {
                    workspace.run_open = false;
                }
                workspace.selected_workflows.insert(project, id);
                shell.status_message = None;
            })
        })
    });
}

/// Whether Run… is open on the Workspace page for the selected project's workflow
/// `workflow_id`. Not once Run… was opened elsewhere for another workflow, which takes its form.
pub fn workspace_run_open(workflow_id: &str) -> bool {
    let project = core().with(Core::selected_project_name);
    // Read untracked: what's typed into the form changes it, which mustn't draw the page again
    // (the box typed in would go). Run… opens for another workflow only on another page.
    workspace().with(|workspace| workspace.run_open)
        && run_form()
            .with_untracked(|form| form.project == project && form.workflow_id == workflow_id)
}

/// Opens Run… on the Workspace page for the selected project's workflow `workflow_id`,
/// selecting it, with its inputs' defaults filled in.
pub fn open_workspace_run_form(workflow_id: &str) {
    let (project, inputs) = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let project = core.selected_project_name();
            let inputs = workflows
                .workflows_overview_for_name(core, &project)
                .workflow(workflow_id)
                .map(|entry| entry.inputs.clone())
                .unwrap_or_default();
            (project, inputs)
        })
    });
    let id = workflow_id.to_owned();
    batch(|| {
        reset_run_form(&project, &id, &inputs);
        workspace().update(|workspace| {
            workspace.selected_workflows.insert(project, id);
            workspace.run_open = true;
        });
    });
}

/// Closes Run… on the Workspace page.
pub fn close_workspace_run_form() {
    workspace().update(|workspace| workspace.run_open = false);
}

/// Reads the selected project's runs again as its Workspace page opens
/// ([`Workspace::follow_selected_project`]), from those going and held as they are.
pub(crate) fn follow_selected_project(core: &Core, workspace: &mut Workspace) {
    run_views().with_untracked(|views| {
        held_runs().with_untracked(|held| workspace.follow_selected_project(core, views, held))
    });
}

/// The selected project's runs, for its Workspace page: those still going, those held before a
/// step and its latest saved ones, each once, newest first, each as its run is now.
pub fn workspace_runs() -> Vec<ProjectRun> {
    core().with(|core| {
        run_views().with(|views| {
            held_runs().with(|held| workspace().with(|workspace| workspace.runs(core, views, held)))
        })
    })
}

/// The id of the run selected on the Workspace page.
pub fn selected_workspace_run_id() -> Option<String> {
    workspace().with(|workspace| workspace.selected_run.clone())
}

/// Selects run `run_id` on the Workspace page and opens it in the run view
/// ([`open_workflow_run_by_id`]).
pub fn open_workspace_run(run_id: &str) {
    workspace().update(|workspace| workspace.selected_run = Some(run_id.to_owned()));
    open_workflow_run_by_id(run_id);
}

/// The dry-run engine's run the Workspace page's inspector shows. The page lists and selects real
/// runs now ([`selected_workspace_run_id`]), which that engine doesn't hold, so there is none:
/// the inspector and the Run menu go over to real runs in BRUK-222.
pub fn selected_run() -> Option<WorkflowRun> {
    None
}

pub fn advance_selected_run() {
    let Some(run_id) = selected_run().map(|run| run.id) else {
        return;
    };
    batch(|| {
        core().update(|core| {
            shell().update(
                |shell| match core.factory.advance_run(run_id, &DryRunExecutor) {
                    Ok(run) => {
                        shell.status_message =
                            Some(format!("Run #{} is now {}", run.id, run.status.label()));
                    }
                    Err(err) => {
                        shell.status_message = Some(err.to_string());
                    }
                },
            )
        })
    });
}

pub fn approve_selected_run_step() {
    if selected_run().is_some_and(|run| run.status == RunStatus::WaitingForApproval) {
        advance_selected_run();
    }
}

pub fn cancel_selected_run() {
    let Some(run_id) = selected_run().map(|run| run.id) else {
        return;
    };
    batch(|| {
        core().update(|core| {
            shell().update(|shell| match core.factory.cancel_run(run_id) {
                Ok(run) => {
                    shell.status_message = Some(format!("Cancelled run #{}", run.id));
                }
                Err(err) => {
                    shell.status_message = Some(err.to_string());
                }
            })
        })
    });
}

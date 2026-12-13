//! Window navigation and menu actions shared with the chart editor.
use crate::{
    chart_editor,
    run_form::reset_run_form,
    shell::{ActiveView, shell},
    state::core,
    workflows_overview::workflows,
};
use nsh_core::prelude::*;

#[derive(Clone, Default)]
pub(crate) struct WorkflowEditors {
    pub(crate) active_workflow_editor_key: (String, String),
    pub(crate) workflow_editor_return_view: ActiveView,
    pub(crate) workflow_editor_inspector_visible: bool,
    pub(crate) workflow_editor_run_open: bool,
}

pub(crate) fn workflow_editors() -> Signal<WorkflowEditors> {
    global::<WorkflowEditors>()
}

pub fn open_workflow_editor_from_overview(id: &str) {
    chart_editor::open(id)
}

pub fn open_workflow_editor_for_selected_overview() {
    let selected = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let name = core.selected_project_name();
            let overview = workflows.workflows_overview_for_name(core, &name);
            workflows
                .workflows_selected_id
                .clone()
                .filter(|id| overview.workflow(id).is_some())
                .or_else(|| overview.default_selected_id())
        })
    });
    if let Some(id) = selected {
        open_workflow_editor_from_overview(&id);
    }
}

pub fn close_workflow_editor() {
    batch(|| {
        shell().update(|shell| {
            workflow_editors().update(|editors| {
                let target = match editors.workflow_editor_return_view {
                    ActiveView::WorkflowEditor => ActiveView::Workflows,
                    other => other,
                };
                shell.active_view = target;

                editors.workflow_editor_run_open = false;

                shell.status_message = None;
            })
        })
    });
}

/// Modules see the named work in the selected state. When several
/// invocations share a state, the first authored invocation is primary.
pub(crate) fn selected_editor_step() -> Option<factory_module_api::commands::SelectedStep> {
    use factory_module_api::{commands::SelectedStep, steps::StepKind};
    use factory_workflows::registry::{Kind, Operation, sites};
    let session = chart_editor::active()?;
    let e = &session.editor;
    let site = sites(e.document().machine())
        .into_iter()
        .find(|s| s.kind == Kind::Invoke && &s.state == e.selected())?;
    let id = site.value["id"].as_str()?;
    let source = site.value["src"].as_str()?;
    let title = session
        .diagram
        .cards
        .iter()
        .find(|card| &card.path == e.selected())
        .map_or(id, |card| card.title.as_str());
    let selected = SelectedStep::new(id, title);
    let Ok(d) = e.registry().resolve(source) else {
        return Some(selected);
    };
    let kind = match &d.operation {
        Operation::Agent => StepKind::AgentTask,
        Operation::Shell => StepKind::ShellCommand,
        Operation::Gate => StepKind::ApprovalGate,
        Operation::Comment => StepKind::CommentOnIssue,
        Operation::Status => StepKind::SetIssueStatus,
        Operation::Fail => StepKind::Fail,
        Operation::Composite(_) => StepKind::Composite,
        Operation::Module(module, step_type) => StepKind::Module {
            module: module.clone(),
            step_type: step_type.clone(),
        },
        _ => return Some(selected),
    };
    Some(selected.with_kind(kind))
}
pub fn workflow_editor_inspector_visible() -> bool {
    workflow_editors().with(|s| s.workflow_editor_inspector_visible)
}

pub fn toggle_workflow_editor_inspector() {
    workflow_editors().update(|s| {
        s.workflow_editor_inspector_visible = !s.workflow_editor_inspector_visible;
    });
}

/// The id of the workflow the editor has open, as it's saved.
pub fn active_workflow_editor_workflow_id() -> String {
    workflow_editors().with(|editors| editors.active_workflow_editor_key.1.clone())
}

/// Whether Run… is open in the workflow editor.
pub fn workflow_editor_run_open() -> bool {
    workflow_editors().with(|s| s.workflow_editor_run_open)
}

/// Opens Run… in the workflow editor for its workflow, as saved, with its inputs' defaults
/// filled in.
pub fn open_workflow_editor_run_form() {
    if chart_editor::pending() || chart_editor::active().is_none_or(|s| !s.editor.can_run()) {
        return;
    }

    let (project, workflow_id) =
        workflow_editors().with_untracked(|editors| editors.active_workflow_editor_key.clone());
    let inputs = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            workflows
                .workflows_overview_for_name(core, &project)
                .workflow(&workflow_id)
                .map(|entry| entry.inputs.clone())
                .unwrap_or_default()
        })
    });
    batch(|| {
        reset_run_form(&project, &workflow_id, &inputs);
        workflow_editors().update(|s| {
            s.workflow_editor_run_open = true;
        });
    });
}

/// Closes Run… in the workflow editor.
pub fn close_workflow_editor_run_form() {
    workflow_editors().update(|s| s.workflow_editor_run_open = false);
}

pub(crate) fn slugify_workflow_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "workflow".to_owned()
    } else {
        trimmed.to_owned()
    }
}

//! The visual workflow editor: a workflow's steps and loops, validating and saving it.

use std::collections::BTreeMap;

use factory_types::{ExitField, ExitOperator, LoopRepeatMode, LoopWaitBetween};
use factory_workflows::{
    AgentModels, BRUK_WORKFLOWS_SUBDIR, BrukCatalog, ClaudeBrukDenials, ClaudeRepositoryHooks,
    DefinitionOrigin, DropSlot, EditorSelection, JoinMode, LaneFailure, MoveOutcome, StepTypeKind,
    ValidationReport, WorkflowEditorDocument,
};
use nsh_core::prelude::*;

use crate::chats::access::SignInNeeded;
use crate::project_settings::project_settings;
use crate::run_form::reset_run_form;
use crate::shell::{ActiveView, shell};
use crate::state::{Core, core};
use crate::workflows_overview::workflows;

/// The open workflow editors and the editor's panels.
#[derive(Clone, Default)]
pub(crate) struct WorkflowEditors {
    pub(crate) workflow_editors: BTreeMap<(String, String), WorkflowEditorDocument>,
    pub(crate) active_workflow_editor_key: (String, String),
    pub(crate) workflow_editor_return_view: ActiveView,
    pub(crate) workflow_editor_palette_search: String,
    pub(crate) workflow_editor_inspector_visible: bool,
    pub(crate) workflow_editor_history_open: bool,
    pub(crate) workflow_editor_run_open: bool,
    pub(crate) workflow_editor_validation: Option<ValidationReport>,
}

/// The signal that holds [`WorkflowEditors`]: what reads it draws again when it changes, and only then.
pub(crate) fn workflow_editors() -> Signal<WorkflowEditors> {
    global::<WorkflowEditors>()
}

impl WorkflowEditors {
    fn ensure_workflow_editor_mut(&mut self, core: &Core) -> &mut WorkflowEditorDocument {
        let key = self.active_workflow_editor_key.clone();
        let demo = core.demo_mode;
        self.workflow_editors.entry(key.clone()).or_insert_with(|| {
            if demo {
                WorkflowEditorDocument::for_workflow_name(&key.0, &key.1)
            } else {
                WorkflowEditorDocument::empty(&key.0, &key.1)
            }
        })
    }

    fn active_workflow_editor_clone(&self, core: &Core) -> WorkflowEditorDocument {
        let (ref project, ref wf_id) = self.active_workflow_editor_key;
        self.workflow_editors
            .get(&self.active_workflow_editor_key)
            .cloned()
            .unwrap_or_else(|| {
                if core.demo_mode {
                    WorkflowEditorDocument::for_workflow_name(project, wf_id)
                } else {
                    WorkflowEditorDocument::empty(project, wf_id)
                }
            })
    }
}

pub fn open_workflow_editor_from_overview(workflow_id: &str) {
    let target_id = workflow_id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().with_untracked(|workflows| {
                    workflow_editors().update(|editors| {
                        let project = core.selected_project_name();
                        let demo = core.demo_mode;
                        let catalog = if demo {
                            None
                        } else {
                            Some(workflows.active_catalog_clone(core))
                        };
                        let entry = workflows
                            .workflows_overview_for_name(core, &project)
                            .workflow(&target_id)
                            .cloned();
                        let key = (project.clone(), target_id.clone());
                        editors
                            .workflow_editors
                            .entry(key.clone())
                            .or_insert_with(|| {
                                if let Some(cat) = catalog.as_ref()
                                    && let Some(wf_def) = cat.resolve_workflow(&target_id)
                                {
                                    WorkflowEditorDocument::from_workflow_def(&project, wf_def, cat)
                                } else if let Some(entry) = entry {
                                    WorkflowEditorDocument::from_overview_entry_with_demo(
                                        &project, &entry, demo,
                                    )
                                } else if demo {
                                    WorkflowEditorDocument::for_workflow_name(&project, &target_id)
                                } else {
                                    WorkflowEditorDocument::empty(&project, &target_id)
                                }
                            });
                        editors.active_workflow_editor_key = key;
                        editors.workflow_editor_return_view = ActiveView::Workflows;
                        editors.workflow_editor_palette_search.clear();
                        editors.workflow_editor_inspector_visible = true;
                        editors.workflow_editor_history_open = false;
                        editors.workflow_editor_run_open = false;
                        editors.workflow_editor_validation = None;
                        shell.active_view = ActiveView::WorkflowEditor;
                        shell.status_message = None;
                    })
                })
            })
        })
    });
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
                editors.workflow_editor_history_open = false;
                editors.workflow_editor_run_open = false;
                editors.workflow_editor_validation = None;
                shell.status_message = None;
            })
        })
    });
}

pub fn open_workflows_from_editor() {
    batch(|| {
        shell().update(|shell| {
            workflow_editors().update(|editors| {
                shell.active_view = ActiveView::Workflows;
                editors.workflow_editor_history_open = false;
                editors.workflow_editor_run_open = false;
                editors.workflow_editor_validation = None;
                shell.status_message = None;
            })
        })
    });
}

pub fn active_workflow_editor() -> WorkflowEditorDocument {
    core()
        .with(|core| workflow_editors().with(|editors| editors.active_workflow_editor_clone(core)))
}

/// The step selected in the Workflow Editor, as modules learn of it; `None` while the selection is
/// a loop or the inputs.
pub(crate) fn selected_editor_step() -> Option<factory_module_api::commands::SelectedStep> {
    let pick = |doc: &WorkflowEditorDocument| {
        let EditorSelection::Step(id) = &doc.selected else {
            return None;
        };
        let step = doc.find_step(id)?;
        let selected = factory_module_api::commands::SelectedStep::new(&step.id, &step.name);
        Some(match step.step_kind() {
            Some(kind) => selected.with_kind(kind),
            None => selected,
        })
    };
    core().with(|core| {
        workflow_editors().with(|editors| {
            match editors
                .workflow_editors
                .get(&editors.active_workflow_editor_key)
            {
                Some(doc) => pick(doc),
                None => pick(&editors.active_workflow_editor_clone(core)),
            }
        })
    })
}

pub fn workflow_editor_palette_search() -> String {
    workflow_editors().with(|s| s.workflow_editor_palette_search.clone())
}

pub fn set_workflow_editor_palette_search(query: &str) {
    let query = query.to_owned();
    workflow_editors().update(|s| {
        s.workflow_editor_palette_search = query;
    });
}

pub fn workflow_editor_inspector_visible() -> bool {
    workflow_editors().with(|s| s.workflow_editor_inspector_visible)
}

pub fn toggle_workflow_editor_inspector() {
    workflow_editors().update(|s| {
        s.workflow_editor_inspector_visible = !s.workflow_editor_inspector_visible;
    });
}

pub fn workflow_editor_history_open() -> bool {
    workflow_editors().with(|s| s.workflow_editor_history_open)
}

pub fn toggle_workflow_editor_history() {
    workflow_editors().update(|s| {
        s.workflow_editor_history_open = !s.workflow_editor_history_open;
        if s.workflow_editor_history_open {
            s.workflow_editor_run_open = false;
        }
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
            s.workflow_editor_history_open = false;
        });
    });
}

/// Closes Run… in the workflow editor.
pub fn close_workflow_editor_run_form() {
    workflow_editors().update(|s| s.workflow_editor_run_open = false);
}

pub fn workflow_editor_validation() -> Option<ValidationReport> {
    workflow_editors().with(|s| s.workflow_editor_validation.clone())
}

pub fn dismiss_workflow_editor_validation() {
    workflow_editors().update(|s| {
        s.workflow_editor_validation = None;
    });
}

pub fn select_workflow_editor_node(selection: EditorSelection) {
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors.ensure_workflow_editor_mut(core).selected = selection;
            editors.workflow_editor_inspector_visible = true;
        })
    });
}

pub fn add_workflow_editor_step(kind: StepTypeKind) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflow_editors().update(|editors| {
                    let doc = editors.ensure_workflow_editor_mut(core);
                    doc.add_from_palette(kind);
                    let title = kind.title();
                    editors.workflow_editor_inspector_visible = true;
                    editors.workflow_editor_validation = None;
                    shell.status_message = Some(format!("Added '{title}' step to workflow"));
                })
            })
        })
    });
}

pub fn add_workflow_editor_catalog_composite(composite_id: &str) {
    let comp_id = composite_id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().with_untracked(|workflows| {
                    workflow_editors().update(|editors| {
                        let catalog = workflows.active_catalog_clone(core);
                        if let Some(composite) = catalog.resolve_composite(&comp_id).cloned() {
                            let name = composite.name.clone();
                            let doc = editors.ensure_workflow_editor_mut(core);
                            doc.add_catalog_composite(&composite);
                            editors.workflow_editor_inspector_visible = true;
                            editors.workflow_editor_validation = None;
                            shell.status_message =
                                Some(format!("Added composite '{name}' to workflow"));
                        }
                    })
                })
            })
        })
    });
}

/// Adds a step of the step type `uses` names (one a module contributes, from the palette's From
/// modules).
pub fn add_workflow_editor_module_step(uses: &str) {
    let Some(step_type) = crate::step_types::module_step_type(uses) else {
        return;
    };
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflow_editors().update(|editors| {
                    let doc = editors.ensure_workflow_editor_mut(core);
                    doc.add_module_step(&step_type);
                    editors.workflow_editor_inspector_visible = true;
                    editors.workflow_editor_validation = None;
                    shell.status_message = Some(format!(
                        "Added '{}' step to workflow",
                        step_type.descriptor.title
                    ));
                })
            })
        })
    });
}

pub fn edit_workflow_editor_inputs(
    edit: impl FnOnce(&mut Vec<factory_workflows::WorkflowInputSpec>),
) {
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            let doc = editors.ensure_workflow_editor_mut(core);
            edit(&mut doc.inputs);
            doc.has_unsaved_changes = true;
            editors.workflow_editor_validation = None;
        })
    });
}

/// Sets one input of the module step `step_id` from its inspector form, or clears it (`None`) so
/// the form's default applies.
pub fn set_workflow_editor_module_step_input(
    step_id: &str,
    input: &str,
    value: Option<serde_json::Value>,
) {
    let step_id = step_id.to_owned();
    let input = input.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .set_module_step_input(&step_id, &input, value);
        })
    });
}

/// Adds an agent task for the catalog agent `agent_id` (one a module adds, from the palette).
pub fn add_workflow_editor_catalog_agent(agent_id: &str) {
    let agent_id = agent_id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().with_untracked(|workflows| {
                    workflow_editors().update(|editors| {
                        let catalog = workflows.active_catalog_clone(core);
                        if let Some(agent) = catalog.raw_agent(&agent_id).cloned() {
                            let doc = editors.ensure_workflow_editor_mut(core);
                            doc.add_catalog_agent(&agent, &catalog);
                            editors.workflow_editor_inspector_visible = true;
                            editors.workflow_editor_validation = None;
                            shell.status_message =
                                Some(format!("Added agent '{}' to workflow", agent.name));
                        }
                    })
                })
            })
        })
    });
}

pub fn update_workflow_editor_step_agent(step_id: &str, agent_ref: Option<&str>) {
    let step_id = step_id.to_owned();
    let agent_owned = agent_ref.map(str::to_owned);
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .update_step_agent(&step_id, agent_owned.as_deref());
        })
    });
}

pub fn update_workflow_editor_step_skills(step_id: &str, raw_skills: &str) {
    let step_id = step_id.to_owned();
    let raw = raw_skills.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .update_step_skills(&step_id, &raw);
        })
    });
}

pub fn remove_workflow_editor_step(step_id: &str) {
    let step_id = step_id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflow_editors().update(|editors| {
                    let doc = editors.ensure_workflow_editor_mut(core);
                    if doc.remove_step(&step_id) {
                        editors.workflow_editor_validation = None;
                        shell.status_message = Some("Removed step from workflow".to_owned());
                    } else {
                        shell.status_message =
                            Some("A workflow must keep at least one step.".to_owned());
                    }
                })
            })
        })
    });
}

/// Moves the step or block `id` to `to` (BRUK-217), as a drag on the canvas drops it, and selects
/// it. Dropped where it was, nothing changes; dropped where it can't go, nothing changes but the
/// status bar, which says why.
pub fn move_workflow_editor_item(id: &str, to: &DropSlot) {
    let outcome = workflow_editors().with_untracked(|editors| {
        editors
            .workflow_editors
            .get(&editors.active_workflow_editor_key)
            .map(|doc| doc.check_move(id, to))
    });
    match outcome {
        Some(MoveOutcome::Moved) => batch(|| {
            core().with_untracked(|core| {
                shell().update(|shell| {
                    workflow_editors().update(|editors| {
                        let doc = editors.ensure_workflow_editor_mut(core);
                        let name = doc
                            .find_step(id)
                            .map(|step| step.name.clone())
                            .or_else(|| doc.find_loop(id).map(|block| block.name.clone()))
                            .or_else(|| doc.find_branch(id).map(|block| block.name.clone()))
                            .or_else(|| doc.find_parallel(id).map(|block| block.name.clone()))
                            .unwrap_or_default();
                        if doc.move_item(id, to) == MoveOutcome::Moved {
                            editors.workflow_editor_inspector_visible = true;
                            editors.workflow_editor_validation = None;
                            shell.status_message = Some(format!("Moved '{name}'"));
                        }
                    })
                })
            })
        }),
        Some(MoveOutcome::Refused(why)) => {
            shell().update(|shell| shell.status_message = Some(why.to_string()));
        }
        Some(MoveOutcome::Unchanged) | None => {}
    }
}

pub fn set_workflow_editor_loop_name(loop_id: &str, name: &str) {
    let loop_id = loop_id.to_owned();
    let name = name.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .set_loop_name(&loop_id, &name);
        })
    });
}

pub fn set_workflow_editor_loop_repeat(loop_id: &str, mode: LoopRepeatMode) {
    let loop_id = loop_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .set_loop_repeat_mode(&loop_id, mode);
        })
    });
}

pub fn set_workflow_editor_loop_max_attempts(loop_id: &str, raw: &str) {
    let loop_id = loop_id.to_owned();
    let parsed = raw.trim().parse::<u32>().ok();
    if let Some(value) = parsed {
        core().with_untracked(|core| {
            workflow_editors().update(|editors| {
                editors
                    .ensure_workflow_editor_mut(core)
                    .set_loop_max_attempts(&loop_id, value);
            })
        });
    }
}

pub fn set_workflow_editor_loop_wait(loop_id: &str, wait: LoopWaitBetween) {
    let loop_id = loop_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .set_loop_wait_between(&loop_id, wait);
        })
    });
}

pub fn toggle_workflow_editor_loop_pass_previous(loop_id: &str) {
    let loop_id = loop_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .toggle_loop_pass_previous(&loop_id);
        })
    });
}

pub fn toggle_workflow_editor_loop_discard_changes(loop_id: &str) {
    let loop_id = loop_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .toggle_loop_discard_changes(&loop_id);
        })
    });
}

pub fn add_workflow_editor_exit_condition(loop_id: &str) {
    let loop_id = loop_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .add_loop_exit_condition(&loop_id);
        })
    });
}

pub fn remove_workflow_editor_exit_condition(loop_id: &str, condition_id: &str) {
    let loop_id = loop_id.to_owned();
    let condition_id = condition_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .remove_loop_exit_condition(&loop_id, &condition_id);
        })
    });
}

pub fn update_workflow_editor_exit_condition(
    loop_id: &str,
    condition_id: &str,
    step_id: Option<String>,
    field: Option<ExitField>,
    operator: Option<ExitOperator>,
    expected: Option<String>,
) {
    let loop_id = loop_id.to_owned();
    let condition_id = condition_id.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .update_loop_exit_condition(
                    &loop_id,
                    &condition_id,
                    step_id,
                    field,
                    operator,
                    expected,
                );
        })
    });
}

/// Adds a stop condition to the loop `loop_id` (BRUK-226).
pub fn add_workflow_editor_stop_condition(loop_id: &str) {
    change_workflow_editor(|doc| doc.add_loop_stop_condition(loop_id));
}

pub fn remove_workflow_editor_stop_condition(loop_id: &str, condition_id: &str) {
    change_workflow_editor(|doc| doc.remove_loop_stop_condition(loop_id, condition_id));
}

pub fn update_workflow_editor_stop_condition(
    loop_id: &str,
    condition_id: &str,
    step_id: Option<String>,
    field: Option<ExitField>,
    operator: Option<ExitOperator>,
    expected: Option<String>,
) {
    change_workflow_editor(|doc| {
        doc.update_loop_stop_condition(loop_id, condition_id, step_id, field, operator, expected)
    });
}

pub fn set_workflow_editor_loop_stop_any(loop_id: &str, any: bool) {
    change_workflow_editor(|doc| doc.set_loop_stop_any(loop_id, any));
}

/// Changes the open editor's workflow with `change`.
fn change_workflow_editor(change: impl FnOnce(&mut WorkflowEditorDocument)) {
    core().with_untracked(|core| {
        workflow_editors().update(|editors| change(editors.ensure_workflow_editor_mut(core)))
    });
}

/// Adds a step of `kind` to the case of place `case` (from 0) of the branch `branch_id`, or to
/// its `else:` for `None` (BRUK-173).
pub fn add_workflow_editor_branch_step(branch_id: &str, case: Option<usize>, kind: StepTypeKind) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflow_editors().update(|editors| {
                    let doc = editors.ensure_workflow_editor_mut(core);
                    if doc.add_branch_step(branch_id, case, kind).is_some() {
                        editors.workflow_editor_inspector_visible = true;
                        editors.workflow_editor_validation = None;
                        shell.status_message =
                            Some(format!("Added '{}' step to the branch", kind.title()));
                    }
                })
            })
        })
    });
}

pub fn set_workflow_editor_branch_name(branch_id: &str, name: &str) {
    change_workflow_editor(|doc| doc.set_branch_name(branch_id, name));
}

pub fn add_workflow_editor_branch_case(branch_id: &str) {
    change_workflow_editor(|doc| doc.add_branch_case(branch_id));
}

pub fn remove_workflow_editor_branch_case(branch_id: &str, index: usize) {
    change_workflow_editor(|doc| doc.remove_branch_case(branch_id, index));
}

pub fn set_workflow_editor_branch_case_id(branch_id: &str, index: usize, id: &str) {
    change_workflow_editor(|doc| doc.set_branch_case_id(branch_id, index, id));
}

pub fn set_workflow_editor_branch_case_any(branch_id: &str, index: usize, any: bool) {
    change_workflow_editor(|doc| doc.set_branch_case_any(branch_id, index, any));
}

pub fn toggle_workflow_editor_branch_else(branch_id: &str) {
    change_workflow_editor(|doc| doc.toggle_branch_else(branch_id));
}

/// Adds a step of `kind` to the lane of place `lane` (from 0) of the parallel block `block_id`
/// (BRUK-175). A shell step added there says it doesn't change the run's files.
pub fn add_workflow_editor_parallel_step(block_id: &str, lane: usize, kind: StepTypeKind) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflow_editors().update(|editors| {
                    let doc = editors.ensure_workflow_editor_mut(core);
                    if doc.add_parallel_step(block_id, lane, kind).is_some() {
                        editors.workflow_editor_inspector_visible = true;
                        editors.workflow_editor_validation = None;
                        shell.status_message =
                            Some(format!("Added '{}' step to the lane", kind.title()));
                    }
                })
            })
        })
    });
}

pub fn set_workflow_editor_parallel_name(block_id: &str, name: &str) {
    change_workflow_editor(|doc| doc.set_parallel_name(block_id, name));
}

pub fn set_workflow_editor_parallel_join(block_id: &str, join: JoinMode) {
    change_workflow_editor(|doc| doc.set_parallel_join(block_id, join));
}

pub fn set_workflow_editor_parallel_lane_failure(block_id: &str, on_lane_failure: LaneFailure) {
    change_workflow_editor(|doc| doc.set_parallel_lane_failure(block_id, on_lane_failure));
}

pub fn add_workflow_editor_parallel_lane(block_id: &str) {
    change_workflow_editor(|doc| doc.add_parallel_lane(block_id));
}

pub fn remove_workflow_editor_parallel_lane(block_id: &str, index: usize) {
    change_workflow_editor(|doc| doc.remove_parallel_lane(block_id, index));
}

pub fn set_workflow_editor_parallel_lane_id(block_id: &str, index: usize, id: &str) {
    change_workflow_editor(|doc| doc.set_parallel_lane_id(block_id, index, id));
}

/// Says whether the shell step `step_id` changes the run's files (BRUK-175): a step that doesn't
/// saves as `writes: false`, and can run in a parallel block's lane.
pub fn set_workflow_editor_step_read_only(step_id: &str, read_only: bool) {
    change_workflow_editor(|doc| doc.set_step_read_only(step_id, read_only));
}

pub fn add_workflow_editor_branch_condition(branch_id: &str, index: usize) {
    change_workflow_editor(|doc| doc.add_branch_condition(branch_id, index));
}

pub fn remove_workflow_editor_branch_condition(branch_id: &str, condition_id: &str) {
    change_workflow_editor(|doc| doc.remove_branch_condition(branch_id, condition_id));
}

pub fn update_workflow_editor_branch_condition(
    branch_id: &str,
    condition_id: &str,
    step_id: Option<String>,
    field: Option<ExitField>,
    operator: Option<ExitOperator>,
    expected: Option<String>,
) {
    change_workflow_editor(|doc| {
        doc.update_branch_condition(branch_id, condition_id, step_id, field, operator, expected);
    });
}

pub fn update_workflow_editor_step_name(step_id: &str, name: &str) {
    let step_id = step_id.to_owned();
    let name = name.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .update_step_name(&step_id, &name);
        })
    });
}

pub fn update_workflow_editor_step_detail(step_id: &str, detail: &str) {
    let step_id = step_id.to_owned();
    let detail = detail.to_owned();
    core().with_untracked(|core| {
        workflow_editors().update(|editors| {
            editors
                .ensure_workflow_editor_mut(core)
                .update_step_detail(&step_id, &detail);
        })
    });
}

pub fn validate_workflow_editor() {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().with_untracked(|workflows| {
                    workflow_editors().update(|editors| {
                        let doc = editors.active_workflow_editor_clone(core);
                        let mut report = if core.demo_mode {
                            doc.validate()
                        } else {
                            let project = &editors.active_workflow_editor_key.0;
                            let catalog = workflows.active_catalog_clone(core);
                            let models = agent_models(core, project);
                            let mut report = doc.validate_with_catalog(&catalog, &models);
                            // The repository's Claude hooks run in the steps that aren't
                            // read-only, and can approve tool calls (BRUK-155).
                            if let Some(root) = core.project_root_by_name(project) {
                                report.add_warnings(doc.repository_hook_warning(
                                    &catalog,
                                    &models,
                                    project_sandbox_mode(project),
                                    &ClaudeRepositoryHooks::read(&root),
                                ));
                                // Its Claude deny rules can keep Bruk's own tools, and so the
                                // subagents, from the steps that declare them (BRUK-156).
                                report.add_warnings(doc.repository_deny_warning(
                                    &catalog,
                                    &models,
                                    &ClaudeBrukDenials::read(&root),
                                ));
                            }
                            report
                        };
                        // Module steps are checked against the step types of the modules that
                        // are on, once the host has said which those are, and so are the
                        // outputs other steps read of them.
                        if let Some(step_types) = crate::step_types::module_step_types_untracked() {
                            report.add_issues(doc.module_step_issues(&step_types));
                            report.add_warnings(doc.module_step_warnings(&step_types));
                        }
                        let project = &editors.active_workflow_editor_key.0;
                        project_settings().with_untracked(|settings| {
                            if let Some(settings) = settings.project_settings.get(project) {
                                report.add_issues(workflows.intake_assignment_issues(
                                    core,
                                    project,
                                    settings.intakes.iter(),
                                    Some(&doc.to_workflow_def()),
                                ));
                            }
                        });
                        let summary = report.summary.clone();
                        editors.workflow_editor_validation = Some(report);
                        shell.status_message = Some(summary);
                    })
                })
            })
        })
    });
}

/// The sandbox mode `project`'s steps run in when their agent definition names none.
fn project_sandbox_mode(project: &str) -> factory_types::ProjectSandboxMode {
    project_settings()
        .with_untracked(|settings| {
            settings
                .project_settings
                .get(project)
                .map(|settings| settings.sandbox_mode)
        })
        .unwrap_or_default()
}

/// What Validate checks the models of a step's subagents against (BRUK-114): `project`'s default
/// agent, for steps that name none, and the models each added agent listed at its last check, but
/// for an agent that needs signing in, which may list fewer than it offers once signed in.
fn agent_models(core: &Core, project: &str) -> AgentModels {
    let default_provider = project_settings().with_untracked(|settings| {
        settings
            .project_settings
            .get(project)
            .map(|settings| settings.default_provider.clone())
    });
    let preferences = &core.preferences;
    preferences
        .agent_accounts()
        .into_iter()
        .filter(|account| {
            preferences
                .agent_modules
                .last_check(account.provider.as_str())
                .and_then(SignInNeeded::from_check)
                .is_none()
        })
        .fold(AgentModels::new(default_provider), |models, account| {
            models.with_offered(account.provider.clone(), &account.available_models)
        })
}

pub fn save_workflow_editor() {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                project_settings().update(|settings| {
                    workflows().update(|workflows| {
                        workflow_editors().update(|editors| {
                            let (project, workflow_id) = editors.active_workflow_editor_key.clone();
                            let doc = editors.ensure_workflow_editor_mut(core);
                            if !doc.input_issues().is_empty() {
                                let report = doc.validate();
                                shell.status_message = Some(report.summary.clone());
                                editors.workflow_editor_validation = Some(report);
                                return;
                            }
                            let wf_def = doc.to_workflow_def();
                            if let Some(settings) = settings.project_settings.get(&project) {
                                let issues = workflows.intake_assignment_issues(
                                    core, &project, settings.intakes.iter(), Some(&wf_def),
                                );
                                if !issues.is_empty() {
                                    let mut report = editors.ensure_workflow_editor_mut(core).validate();
                                    report.add_issues(issues);
                                    shell.status_message = Some(report.summary.clone());
                                    editors.workflow_editor_validation = Some(report);
                                    return;
                                }
                            }
                            if !core.demo_mode
                                && let Some(project_root) = core.project_root_by_name(&project)
                            {
                                let was_copy_on_edit = editors
                                    .ensure_workflow_editor_mut(core)
                                    .origin
                                    .as_ref()
                                    .is_some_and(DefinitionOrigin::is_read_only);
                                match BrukCatalog::save_project_workflow(&project_root, &wf_def) {
                                    Ok(saved_path) => {
                                        let origin = DefinitionOrigin::Project {
                                            file_path: saved_path,
                                        };
                                        let wf_id = wf_def.id.clone();
                                        let saved_to =
                                            origin.display_path(BRUK_WORKFLOWS_SUBDIR, &format!("{wf_id}.yaml"));
                                        let doc = editors.ensure_workflow_editor_mut(core);
                                        doc.origin = Some(origin);
                                        doc.mark_saved();
                                        let wf_name = doc.workflow_name.clone();
                                        workflows.reload_catalog_for_project(core, settings, &project);
                                        workflows.workflows_selected_id = Some(wf_id.clone());
                                        editors.workflow_editor_validation = None;
                                        shell.status_message = Some(if was_copy_on_edit {
                                            format!("Saved project override '{wf_name}' to {saved_to}")
                                        } else {
                                            format!("Saved '{wf_name}' to {saved_to}")
                                        });
                                    }
                                    Err(err) => {
                                        log::error!(
                                            target: "bruk::workflow",
                                            "workflow.editor.save_failed project={project:?} workflow_id={workflow_id:?} err={err}"
                                        );
                                        shell.status_message = Some(format!("Failed to save workflow: {err}"));
                                    }
                                }
                                return;
                            }
                            let (wf_name, step_groups) = {
                                let doc = editors.ensure_workflow_editor_mut(core);
                                doc.mark_saved();
                                (doc.workflow_name.clone(), doc.to_step_groups())
                            };
                            let overview = workflows.ensure_workflows_overview_mut(core, &project);
                            if let Some(entry) = overview.workflow_mut(&workflow_id) {
                                entry.inputs = wf_def.input_specs();
                                entry.step_groups = step_groups;
                                entry.edited_label = "Just now by you".to_owned();
                            }
                            editors.workflow_editor_validation = None;
                            shell.status_message = Some(format!("Saved workflow '{wf_name}'"));
                        })
                    })
                })
            })
        })
    });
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

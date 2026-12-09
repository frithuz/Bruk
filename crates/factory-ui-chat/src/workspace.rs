//! Project workflow workspace: the project's workflows, Run… for the selected one, run history,
//! and step inspector.

use factory_types::{RunId, RunStatus, StepRunStatus};
use nsh_base::{button, theme};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::palette;
use factory_ui_workflows::held_back::{
    held_back_banner, held_back_pill, notice_banner, state_pill,
};
use factory_ui_workflows::run_form::run_form_card;

/// How tall the run history and inspector are, under the project's workflows.
const RUNS_HEIGHT: f32 = 440.0;

pub fn workflow_workspace() -> impl IntoElement {
    view()
        .flex_1()
        .bg(palette::canvas_bg())
        .child(when(
            || store::selected_project().is_none(),
            || {
                view()
                    .test_id("workspace-empty-state")
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(32.0))
                    .gap(px(10.0))
                    .child(
                        text("No project selected")
                            .text_size(px(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text(
                            "Register a local repository to run workflows and inspect run history.",
                        )
                        .text_size(px(13.0))
                        .text_color(palette::text_muted()),
                    )
                    .child(
                        button()
                            .on_press(store::open_register_project)
                            .mt(px(4.0))
                            .h(px(34.0))
                            .px(px(15.0))
                            .rounded(px(8.0))
                            .bg(palette::nav_active_bg())
                            .items_center()
                            .justify_center()
                            .child(
                                text("Register a Project")
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::nav_active_fg()),
                            ),
                    )
            },
        ))
        .child(when(
            || store::selected_project().is_some(),
            || {
                scroll().flex_1().child(
                    view()
                        .p(px(18.0))
                        .gap(px(14.0))
                        .child(workflow_selector_card())
                        .child(
                            view()
                                .h(px(RUNS_HEIGHT))
                                .flex_row()
                                .gap(px(14.0))
                                .child(runs_list_panel())
                                .child(run_inspector_panel()),
                        ),
                )
            },
        ))
}

fn workflow_selector_card() -> impl IntoElement {
    view()
        .p(px(16.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(move || {
                        store::selected_project()
                            .map(|p| p.name)
                            .unwrap_or_else(|| "No project selected".to_owned())
                    })
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            text(move || {
                                store::selected_project()
                                    .map(|p| p.root_path.display().to_string())
                                    .unwrap_or_default()
                            })
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                        )
                        .child(
                            button()
                                .test_id("workspace-project-settings")
                                .accessibility_label("Project Settings")
                                .on_press(store::open_project_settings)
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.8))
                                .child(
                                    text("Project Settings")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        ),
                ),
        )
        .child(dynamic(workflow_picker))
}

/// The selected project's workflows, from its catalog, each marked when it's switched off or held
/// back, and the selected one's Run…, with notices for definitions that didn't load and for a
/// project with nothing that can run.
fn workflow_picker() -> AnyElement {
    let picker = store::workspace_workflows();
    let mut body = view().gap(px(10.0));
    if let Some(message) = picker.unloaded_notice() {
        body = body.child(notice_banner(
            "workspace-unloaded-banner",
            "Didn't load",
            message,
        ));
    }
    if let Some(message) = picker.nothing_to_run_notice() {
        body = body.child(notice_banner(
            "workspace-nothing-to-run-banner",
            "Nothing to run",
            message,
        ));
    }
    if !picker.workflows.is_empty() {
        let mut list = view().flex_row().flex_wrap().items_start().gap(px(8.0));
        for workflow in &picker.workflows {
            let selected = picker.selected.as_deref() == Some(workflow.entry.id.as_str());
            list = list.child(workflow_card(workflow, selected));
        }
        body = body.child(list);
    }
    if let Some(workflow) = picker.selected_workflow() {
        body = body.child(selected_workflow_launcher(workflow));
    }
    body.into_element()
}

/// A workflow of the project's catalog: its name, where it comes from, whether it's switched off
/// or held back, and its description. Pressing it selects it. Its test id is
/// `workspace-workflow-<id>`, its pills' `-off` and `-held` after it.
fn workflow_card(workflow: &store::WorkspaceWorkflow, selected: bool) -> impl IntoElement + use<> {
    let entry = &workflow.entry;
    let test_id = format!("workspace-workflow-{}", entry.id);
    let mut title = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            text(entry.name.clone())
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if let Some(badge) = entry.origin_badge() {
        title = title.child(
            view()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    text(badge)
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );
    }
    if workflow.switched_off {
        title = title.child(state_pill(&format!("{test_id}-off"), "Off"));
    }
    if let Some(hold) = &workflow.hold {
        title = title.child(held_back_pill(&format!("{test_id}-held"), hold));
    }
    let id = entry.id.clone();
    button()
        .test_id(&test_id)
        .accessibility_label(format!("Select workflow {}", entry.name))
        .on_press(move || store::select_workspace_workflow(&id))
        .w(px(250.0))
        .p(px(10.0))
        .gap(px(4.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(if selected {
            palette::card_selected_border()
        } else {
            palette::border_color()
        })
        .bg(if selected {
            palette::card_selected_bg()
        } else {
            palette::card_inset_bg()
        })
        .hover(move |s| {
            if selected {
                s
            } else {
                s.bg(palette::subtle_surface_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(title)
        .child(
            text(entry.description.clone())
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

/// The selected workflow's Run…: a button that opens the form its inputs make, which waits while
/// the workflow is switched off or held back, saying why (`workspace-run`, `workspace-run-card`,
/// `workspace-off-banner`, `workspace-held-banner`).
fn selected_workflow_launcher(workflow: &store::WorkspaceWorkflow) -> impl IntoElement + use<> {
    let entry = &workflow.entry;
    let blocked = !workflow.can_start();
    let run_open = store::workspace_run_open(&entry.id);
    let run_id = entry.id.clone();
    let mut launcher = view().gap(px(10.0)).child(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                text(entry.name.clone())
                    .flex_1()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                button()
                    .test_id("workspace-run")
                    .accessibility_label("Run…")
                    .disabled(blocked)
                    .disabled_style(|s| s.opacity(0.45))
                    .on_press(move || {
                        if run_open {
                            store::close_workspace_run_form();
                        } else {
                            store::open_workspace_run_form(&run_id);
                        }
                    })
                    .px(px(14.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(palette::nav_active_bg())
                    .active(|s| s.opacity(0.8))
                    .child(
                        text("Run…")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::nav_active_fg()),
                    ),
            ),
    );
    if let Some(message) = workflow.switched_off_message() {
        launcher = launcher.child(notice_banner("workspace-off-banner", "Off", message));
    }
    if let Some(hold) = &workflow.hold {
        launcher = launcher.child(held_back_banner("workspace", hold, None));
    }
    if run_open {
        launcher = launcher.child(run_form_card(
            "workspace",
            &entry.id,
            &entry.name,
            blocked,
            store::close_workspace_run_form,
        ));
    }
    launcher
}

fn runs_list_panel() -> impl IntoElement {
    view()
        .w(px(290.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(14.0))
        .gap(px(10.0))
        .child(
            text("Workflow runs")
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .gap(px(8.0))
                    .child(when(
                        || store::run_ids_for_selected_project().is_empty(),
                        || {
                            text("No runs yet.")
                                .text_size(px(12.0))
                                .text_color(palette::text_muted())
                        },
                    ))
                    .child(each(
                        store::run_ids_for_selected_project,
                        |id: &RunId| *id,
                        |id, _| run_row(id.get_untracked()),
                    )),
            ),
        )
}

fn run_row(id: RunId) -> impl IntoElement {
    let is_selected = move || store::selected_run_id() == Some(id);
    button()
        .on_press(move || store::select_run(id))
        .p(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(move || {
            if is_selected() {
                palette::nav_active_bg()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if is_selected() {
                palette::subtle_surface_bg()
            } else {
                palette::card_inset_bg()
            }
        })
        .gap(px(4.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text(move || {
                        store::run_by_id(id)
                            .map(|r| format!("#{} {}", r.id, r.workflow_name))
                            .unwrap_or_default()
                    })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
                )
                .child(
                    text(move || {
                        store::run_by_id(id)
                            .map(|r| r.status.label())
                            .unwrap_or_default()
                    })
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                ),
        )
        .child(
            text(move || {
                store::run_by_id(id)
                    .map(|r| r.task_prompt)
                    .unwrap_or_default()
            })
            .text_size(px(11.5))
            .text_color(palette::text_muted()),
        )
}

fn run_inspector_panel() -> impl IntoElement {
    view()
        .flex_1()
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(16.0))
        .gap(px(14.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("Run inspector")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            button()
                                .disabled(move || {
                                    store::selected_run().is_none_or(|run| run.status.is_terminal())
                                })
                                .on_press(store::advance_selected_run)
                                .px(px(11.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(palette::nav_active_bg())
                                .active(|s| s.opacity(0.8))
                                .disabled_style(|s| s.opacity(0.4))
                                .child(
                                    text(move || match store::selected_run().map(|r| r.status) {
                                        Some(RunStatus::WaitingForApproval) => "Approve Gate",
                                        _ => "Advance Step",
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::nav_active_fg()),
                                ),
                        )
                        .child(
                            button()
                                .disabled(move || {
                                    store::selected_run().is_none_or(|run| run.status.is_terminal())
                                })
                                .on_press(store::cancel_selected_run)
                                .px(px(11.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(move || theme().destructive)
                                .active(|s| s.opacity(0.75))
                                .disabled_style(|s| s.opacity(0.4))
                                .child(
                                    text("Cancel Run")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || theme().destructive),
                                ),
                        ),
                ),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .gap(px(12.0))
                    .child(
                        text(move || match store::selected_run() {
                            Some(run) => format!(
                                "Run #{} · {} ({}/{})",
                                run.id,
                                run.status.label(),
                                run.completed_steps(),
                                run.steps.len()
                            ),
                            None => "Select or start a workflow run to inspect steps and logs."
                                .to_owned(),
                        })
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                    )
                    .child(
                        text(move || {
                            store::selected_run()
                                .map(|run| {
                                    run.steps
                                        .iter()
                                        .enumerate()
                                        .map(|(index, step)| {
                                            let marker = match step.status {
                                                StepRunStatus::Succeeded => "[done]",
                                                StepRunStatus::Running => "[running]",
                                                StepRunStatus::Failed => "[failed]",
                                                StepRunStatus::Skipped => "[skipped]",
                                                StepRunStatus::Pending => "[pending]",
                                            };
                                            format!(
                                                "{}. {} {} ({})",
                                                index + 1,
                                                marker,
                                                step.step_name,
                                                step.kind.label()
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                                .unwrap_or_default()
                        })
                        .text_size(px(13.0))
                        .text_color(palette::text_primary()),
                    )
                    .child(
                        text(move || {
                            store::selected_run()
                                .map(|run| {
                                    run.logs
                                        .iter()
                                        .map(|entry| {
                                            format!("[{}] {}", entry.step_name, entry.message)
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                                .unwrap_or_default()
                        })
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                    ),
            ),
        )
}

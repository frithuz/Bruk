//! Project workflow workspace: the project's workflows, Run… for the selected one, run history,
//! and step inspector.

use factory_types::{RunStatus, StepRunStatus, current_unix_seconds};
use factory_workflows::RunExecutionState;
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

/// The selected project's runs: those still going, those held before a step and its latest saved
/// ones, newest first, each changing as its run does (`workspace-runs`, `workspace-runs-empty`).
fn runs_list_panel() -> impl IntoElement {
    let runs = computed(store::workspace_runs);
    view()
        .test_id("workspace-runs")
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
                        move || runs.with(Vec::is_empty),
                        || {
                            text("No runs yet. Runs of this project's workflows show here as they start.")
                                .test_id("workspace-runs-empty")
                                .text_size(px(12.0))
                                .text_color(palette::text_muted())
                        },
                    ))
                    .child(each(
                        move || runs.get(),
                        |run: &store::ProjectRun| run.id.clone(),
                        |run, _| run_row(run),
                    )),
            ),
        )
}

/// One of the project's runs: its number, workflow and status, what it says of itself, when it
/// started and how long it took, and what it used. Pressing it selects it and opens it in the run
/// view. Its test id is `workspace-run-row-<number>`, its status's `-status` after it.
fn run_row(run: ReadSignal<store::ProjectRun>) -> impl IntoElement {
    let first = run.get_untracked();
    let test_id = format!("workspace-run-row-{}", first.run_number);
    let id = first.id.clone();
    let selected_id = first.id;
    let is_selected =
        move || store::selected_workspace_run_id().as_deref() == Some(selected_id.as_str());
    let is_selected_bg = is_selected.clone();
    button()
        .test_id(&test_id)
        .accessibility_label(format!(
            "Open run #{} {}",
            first.run_number, first.workflow_name
        ))
        .on_press(move || store::open_workspace_run(&id))
        .p(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(move || {
            if is_selected() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if is_selected_bg() {
                palette::card_selected_bg()
            } else {
                palette::card_inset_bg()
            }
        })
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .gap(px(4.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(move || {
                        run.with(|run| format!("#{} {}", run.run_number, run.workflow_name))
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
                )
                .child(
                    text(move || run.with(store::ProjectRun::status_label))
                        .test_id(&format!("{test_id}-status"))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || run.with(|run| status_color(run.state))),
                ),
        )
        .child(when(
            move || run.with(|run| !run.summary.is_empty()),
            move || {
                text(move || run.with(|run| run.summary.clone()))
                    .text_size(px(11.5))
                    .text_color(palette::text_secondary())
            },
        ))
        .child(
            text(move || {
                run.with(|run| {
                    let timing = run.timing_label(current_unix_seconds());
                    match run.usage_label() {
                        Some(usage) => format!("{timing} · {usage}"),
                        None => timing,
                    }
                })
            })
            .text_size(px(11.0))
            .tabular_nums()
            .text_color(palette::text_muted()),
        )
}

/// The color a run's status says itself in, as among a workflow's recent runs.
fn status_color(state: RunExecutionState) -> AdaptiveColor {
    match state {
        RunExecutionState::Running | RunExecutionState::Paused => palette::link_blue(),
        RunExecutionState::NeedsApproval => palette::workflow_now_amber(),
        RunExecutionState::Succeeded => palette::success_text(),
        RunExecutionState::Failed | RunExecutionState::Stopped => palette::destructive_text(),
        RunExecutionState::Frozen
        | RunExecutionState::NeedsSignIn
        | RunExecutionState::TimedOut
        | RunExecutionState::SettingsChanged
        | RunExecutionState::MergeConflict => palette::pill_warning_text(),
    }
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

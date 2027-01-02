//! Recorded details and usage shown in the inspector.
use factory_store as store;
use factory_types::{WorkKind, format_cost_micros};
use factory_ui_kit::long_text::label_value_row;
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_workflows::workflow_run::running_summary;
use factory_workflows::{RunExecutionState, RunStepDetail, RunStepStatus, WorkflowRunViewData};
use nsh_core::prelude::*;

/// What the sidebar says of the run, above its actions.
#[derive(Clone, Debug, PartialEq)]
struct RunDetailsShown {
    /// The issue or pull request it works on: its kind and number.
    work: Option<(&'static str, String)>,
    branch: String,
    /// What it says of itself, unless that's only the branch it runs on.
    summary: Option<String>,
    accounts: Option<String>,
}

impl RunDetailsShown {
    fn of(run: &WorkflowRunViewData) -> Self {
        let summary = if matches!(
            run.execution_state,
            RunExecutionState::Pausing
                | RunExecutionState::Resuming
                | RunExecutionState::WaitingForSetup
        ) {
            run.footer_summary()
        } else if run.execution_state.is_held()
            && let Some(why) = store::run_page::Active.held_summary()
        {
            why
        } else {
            run.subtitle.clone()
        };
        Self {
            work: run.work_key.as_ref().map(|key| {
                let kind = match key.kind {
                    WorkKind::Issue => "Issue",
                    WorkKind::PullRequest => "Pull request",
                };
                (kind, format!("#{}", key.number))
            }),
            branch: run.branch_name.clone(),
            summary: (!summary.is_empty() && summary != running_summary(&run.branch_name))
                .then_some(summary),
            accounts: match &run.accounts {
                Some(accounts) => accounts.history(),
                None if run.steps.iter().any(|s| s.step_kind == "agent_task") => {
                    Some("Account · Unknown".into())
                }
                None => None,
            },
        }
    }
}

/// The run's details (`wf-run-details`), whichever of its steps is selected: its issue and branch,
/// its accounts and its trace viewers (BRUK-918).
pub(super) fn run_details_section() -> impl IntoElement {
    let shown = computed(|| store::run_page::Active.with(RunDetailsShown::of));
    view()
        .test_id("wf-run-details")
        .gap(px(10.0))
        .pb(px(14.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(dynamic(move || shown.with(run_details_view)))
        .child(factory_ui_common::telemetry::actions(
            store::telemetry::Selection::Run,
        ))
}

fn run_details_view(run: &RunDetailsShown) -> AnyElement {
    let mut details = view().gap(px(7.0)).child(
        view()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .pb(px(2.0))
            .child(icons::workflow_branch(13.5, palette::text_muted()))
            .child(
                text("Run")
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_secondary()),
            ),
    );
    if let Some((kind, number)) = run.work.clone() {
        details = details.child(inspector_kv_row(kind, number, false));
    }
    if !run.branch.is_empty() {
        details = details.child(inspector_kv_row("Branch", run.branch.clone(), true));
    }
    if let Some(summary) = &run.summary {
        details = details.child(
            text(summary.clone())
                .test_id("wf-run-summary")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    if let Some(accounts) = &run.accounts {
        details = details.child(
            text(accounts.clone())
                .test_id("wf-run-accounts")
                .selectable(true)
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    details.into_element()
}

pub(super) fn inspector_agent_section(
    step: &RunStepDetail,
    run: &WorkflowRunViewData,
    row: usize,
) -> impl IntoElement {
    let mut history = run.accounts.as_ref().and_then(|a| a.step_history(row));
    if history.is_none() && step.step_kind == "agent_task" {
        history = Some(
            if run.accounts.is_some()
                && matches!(step.status, RunStepStatus::Queued | RunStepStatus::Skipped)
            {
                "Not used".into()
            } else {
                "Unknown".into()
            },
        );
    }
    let agent_value = match &step.agent.agent_scope {
        Some(scope) => format!("{} · {}", step.agent.agent_name, scope),
        None => step.agent.agent_name.clone(),
    };

    let mut section = view()
        .gap(px(7.0))
        .pb(px(12.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .pb(px(2.0))
                .child(icons::user_agent(palette::text_muted()))
                .child(
                    text("Agent")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(inspector_kv_row("Agent", agent_value, false))
        .child(inspector_kv_row(
            "Provider",
            step.agent.provider.clone(),
            false,
        ));
    if let Some(mut value) = history {
        if step.subagents().next().is_some() {
            value.push_str(" (including subagents)");
        }
        section = section.child(inspector_kv_row("Account", value, false));
    }
    section
        .child(inspector_kv_row("Model", step.agent.model.clone(), false))
        .child(inspector_kv_row(
            "Sandbox",
            step.agent.sandbox.clone(),
            false,
        ))
        .child(inspector_kv_row("Config", step.agent.config.clone(), false))
        .child(inspector_kv_row(
            "Approvals",
            step.agent.approvals.clone(),
            false,
        ))
}

pub(super) fn inspector_git_section(step: &RunStepDetail) -> impl IntoElement {
    view()
        .gap(px(7.0))
        .pb(px(12.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .pb(px(2.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icons::git_branch(palette::text_muted()))
                        .child(
                            text("Git")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_secondary()),
                        ),
                )
                .child(
                    view()
                        .px(px(7.5))
                        .py(px(1.5))
                        .rounded(px(5.0))
                        .bg(palette::status_running_bg())
                        .child(
                            text(step.git.mode_badge.clone())
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::link_blue()),
                        ),
                ),
        )
        .child(inspector_kv_row("Machine", step.git.machine.clone(), false))
        .child(inspector_kv_row("Branch", step.git.branch.clone(), true))
        .child(inspector_kv_row(
            "Checkout",
            step.git.checkout.clone(),
            false,
        ))
        .child(inspector_kv_row(
            "Working dir",
            step.git.working_dir.clone(),
            true,
        ))
}

pub(super) fn inspector_progress_section(step: &RunStepDetail) -> impl IntoElement {
    let mut col = view()
        .gap(px(7.0))
        .pb(px(12.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .pb(px(2.0))
                .child(icons::clock_progress(13.5, palette::text_muted()))
                .child(
                    text("Progress")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );

    if let Some(loop_label) = &step.progress.loop_label {
        col = col.child(inspector_kv_row("Loop", loop_label.clone(), false));
    }
    if let Some(exit_when) = &step.progress.exit_when {
        col = col.child(inspector_kv_row("Exit when", exit_when.clone(), false));
    }

    col = col
        .child(inspector_kv_row(
            "Elapsed",
            step.progress.elapsed.clone(),
            false,
        ))
        .child(inspector_kv_row(
            "Tokens",
            step.progress.tokens.clone(),
            false,
        ));
    // Its subagents' included, as they end.
    if step.progress.cost_micros > 0 {
        col = col.child(inspector_kv_row(
            "Cost",
            format_cost_micros(step.progress.cost_micros, step.progress.cost_is_estimate),
            false,
        ));
    }
    col
}

pub(super) fn inspector_inputs_section(step: &RunStepDetail) -> impl IntoElement {
    let mut section = view().gap(px(5.0)).child(
        text("Inputs")
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_muted()),
    );

    for binding in &step.inputs {
        // The name and its source share a line when they fit. When they don't, the source takes
        // the next line, and either one too long for a line of its own wraps inside the sidebar
        // (BRUK-230), so a short name is never squeezed to make room for a long source.
        section = section.child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(8.0))
                .gap_y(px(2.0))
                .px(px(9.0))
                .py(px(5.5))
                .rounded(px(6.5))
                .bg(palette::subtle_surface_bg())
                .child(
                    text(binding.name.clone())
                        .shrink_and_wrap()
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(binding.source.clone())
                        .shrink_and_wrap()
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                ),
        );
    }

    section
}

pub(super) fn inspector_outputs_section(step: &RunStepDetail) -> impl IntoElement {
    let mut chips = view().flex_row().flex_wrap().gap(px(6.0));
    for output in &step.outputs {
        let label = if output.pending {
            format!("{} · pending", output.name)
        } else {
            output.name.clone()
        };
        chips = chips.child(
            view()
                // A chip wider than the sidebar shrinks to a line of its own, and its name wraps
                // inside it (BRUK-230).
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    text(label)
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(if output.pending {
                            palette::text_muted()
                        } else {
                            palette::text_primary()
                        }),
                ),
        );
    }

    view()
        .gap(px(6.0))
        .child(
            text("Outputs")
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        )
        .child(chips)
}

/// What the run has used: its tokens, its steps' subagents' included, and what its steps' agents
/// and services reported it cost. Bruk keeps no price list, so the card says when some of that
/// cost is an agent's own estimate and when it covers only the steps that reported one.
pub(super) fn run_usage_card(run: &WorkflowRunViewData) -> impl IntoElement {
    let usage = &run.usage;
    let mut card = view()
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .gap(px(7.0))
        .child(
            text("Run usage")
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(inspector_kv_row(
            "Tokens",
            format!("{} tok", usage.tokens),
            false,
        ))
        .child(inspector_kv_row(
            "Cost",
            if usage.cost_not_reported() {
                "Not reported".to_owned()
            } else {
                usage.formatted_spent()
            },
            false,
        ));
    if let Some(note) = usage.estimate_note() {
        card = card.child(
            text(note)
                .test_id("wf-run-usage-estimate")
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    if let Some(note) = usage.coverage_note() {
        card = card.child(
            text(note)
                .test_id("wf-run-usage-coverage")
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    card
}

pub(super) fn next_callout_card(title: &str, body: &str) -> impl IntoElement {
    view()
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::callout_amber_border())
        .bg(palette::callout_amber_bg())
        .gap(px(4.0))
        .child(
            text(title.to_owned())
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::attempt_banner_text()),
        )
        .child(
            text(body.to_owned())
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
        )
}

/// A step inspector row of `label` and its `value`, in the app's monospace font when `monospace`.
/// A value too long for the room beside the label wraps there, inside the sidebar, instead of
/// running past its edge (BRUK-230).
fn inspector_kv_row(
    label: &'static str,
    value: String,
    monospace: bool,
) -> Option<impl IntoElement> {
    if value.trim().is_empty() {
        return None;
    }
    let row = label_value_row(label, text(value));
    Some(if monospace { row.mono() } else { row })
}

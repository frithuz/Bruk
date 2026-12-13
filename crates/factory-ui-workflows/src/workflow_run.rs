//! Live Workflow Run view: run header, the workflow's diagram with the run's path over it, Output/Diff
//! tabs and the tabs modules add (`run.tab`), transcript tool cards, steering composer, and
//! right-hand step inspector, with the panels modules add for the selected step
//! (`inspector.panel`), matching `02 Main.png`.

use std::collections::BTreeSet;

use factory_types::{
    DiffFileChange, DiffLineKind, GateChoice, SubagentStatus, SubagentWait, format_cost_micros,
};
use factory_ui_common::module_slots::{module_inspector_panels, shown_module_view_card};
use factory_workflows::{
    BlockKind, DiagramBlock, DiagramCase, DiagramHandler, DiagramItem, DiagramStep, HandlerThen,
    JoinMode, LoopAttempts, LoopRepeatMode, NodePath, RunDetailTab, RunExecutionState, RunPath,
    RunStepDetail, RunStepStatus, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
    ToolStatusTone, WorkflowDiagram, WorkflowRunViewData, workflow_run::StepSubagentRun,
};
use nsh_base::{button, input};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row, mono_block, wrapping_mono_block},
    palette,
};

const INSPECTOR_WIDTH: f32 = 286.0;
/// The width of a step's card in the run's diagram.
const DIAGRAM_STEP_WIDTH: f32 = 188.0;

/// A transcript card people open and close: its step, its entry in the step's transcript, and
/// for an entry of a subagent's run, its place in that run plus one (0 for the step's own).
type CardKey = (usize, usize, usize);

/// The signals the run's canvas keeps of what people opened and closed in it.
#[derive(Clone, Copy)]
struct CanvasUi {
    attempt_details_open: Signal<bool>,
    toggled_tool_cards: Signal<BTreeSet<CardKey>>,
    collapsed_diff_files: Signal<BTreeSet<String>>,
    /// The files of a held run's settings change people folded away (BRUK-154).
    collapsed_settings_files: Signal<BTreeSet<String>>,
}

/// Main Workflow Run split canvas (run detail + steering composer on left, step inspector on right).
///
/// Each part of the canvas reads only what it shows of the run, so an event of the run draws again
/// only the parts it changed, and what changes outside the run (a module's view landing, a check of
/// an agent that leaves the held run's banner as it is) draws none of them. Selecting a step
/// changes how the step cards look in place and draws the Output tab again for it (BRUK-256).
pub fn workflow_run_view() -> impl IntoElement {
    let steer_draft = signal(String::new());
    let ui = CanvasUi {
        attempt_details_open: signal(false),
        toggled_tool_cards: signal(BTreeSet::new()),
        collapsed_diff_files: signal(BTreeSet::new()),
        collapsed_settings_files: signal(BTreeSet::new()),
    };
    let run = computed(store::active_workflow_run);
    let empty = computed(move || run.with(WorkflowRunViewData::is_empty));
    let workflow_name = computed(move || run.with(|run| run.workflow_name.clone()));
    let tab = computed(store::workflow_run_tab);
    // The module tab people chose, while it is in the tab bar. Its view is drawn outside the run's
    // canvas, so it stays on screen as the run goes.
    let module_tab = computed(move || match tab.get() {
        RunDetailTab::Module(reference) => Some(reference),
        _ => None,
    });

    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex_row()
        .bg(palette::canvas_bg())
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(
                    scroll().flex_1().min_h(px(0.0)).child(
                        view()
                            .flex_1()
                            .child(when(
                                move || empty.get(),
                                move || {
                                    dynamic(move || workflow_run_empty_state(&workflow_name.get()))
                                },
                            ))
                            .child(when(move || !empty.get(), move || run_canvas(run, tab, ui)))
                            // The Output and Diff tabs end 2 points further down the canvas than a
                            // module's tab, whose card under the canvas has room of its own.
                            .child(when(
                                move || !empty.get() && module_tab.with(Option::is_none),
                                || view().h(px(2.0)),
                            ))
                            .child(when(
                                move || module_tab.get().is_some(),
                                move || module_tab_content(module_tab),
                            )),
                    ),
                )
                .child(when(
                    // A run held before a step has no step to steer.
                    || {
                        !store::active_workflow_run_state().is_held()
                            && !store::active_workflow_run().is_empty()
                    },
                    move || steering_composer_bar(steer_draft),
                )),
        )
        .child(when(
            || store::workflow_run_inspector_visible() && !store::active_workflow_run().is_empty(),
            step_inspector_panel,
        ))
}

/// The run's canvas (`wf-run-canvas`): its header, why it's held or why it failed, its diagram,
/// its tabs, and the Output or Diff tab, each drawn from what it shows of `run`.
fn run_canvas(
    run: Memo<WorkflowRunViewData>,
    tab: Memo<RunDetailTab>,
    ui: CanvasUi,
) -> impl IntoElement {
    // The step selected, among those the run has.
    let selected = computed(move || {
        let steps = run.with(|run| run.steps.len());
        store::workflow_run_selected_step().min(steps.saturating_sub(1))
    });
    let held = computed(store::active_held_run_banner);
    let failed = computed(store::active_failed_run_banner);
    view()
        .test_id("wf-run-canvas")
        .flex_1()
        .px(px(22.0))
        .pt(px(18.0))
        .pb(px(14.0))
        .gap(px(14.0))
        .child(run_header(run))
        .child(dynamic(move || {
            held.get()
                .map(|banner| held_run_banner(banner, ui.collapsed_settings_files))
        }))
        .child(dynamic(move || failed.get().map(failed_run_banner)))
        .child(run_diagram(run, selected))
        .child(detail_tab_bar(run, tab))
        .child(tab_content(run, tab, selected, ui))
}

/// What the canvas shows under its tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabShown {
    /// The output of the step selected, by its place among the run's steps; nothing while the run
    /// has no steps yet.
    Output(Option<usize>),
    Diff,
    /// A module's tab, whose view shows under the canvas.
    Module,
}

/// The Output tab for the step selected, or the Diff tab, drawn again only when the tab or the
/// step selected changes.
fn tab_content(
    run: Memo<WorkflowRunViewData>,
    tab: Memo<RunDetailTab>,
    selected: Memo<usize>,
    ui: CanvasUi,
) -> impl IntoElement {
    let shown = computed(move || {
        tab.with(|tab| match tab {
            RunDetailTab::Output => TabShown::Output(
                run.with(|run| !run.steps.is_empty())
                    .then(|| selected.get()),
            ),
            RunDetailTab::Diff => TabShown::Diff,
            RunDetailTab::Module(_) => TabShown::Module,
        })
    });
    dynamic(move || match shown.get() {
        TabShown::Output(Some(step_index)) => {
            Some(output_tab_view(run, step_index, ui).into_element())
        }
        TabShown::Diff => Some(diff_tab_view(run, ui.collapsed_diff_files).into_element()),
        TabShown::Output(None) | TabShown::Module => None,
    })
}

fn workflow_run_empty_state(workflow_name: &str) -> impl IntoElement + use<> {
    let title = if workflow_name.trim().is_empty() {
        "No workflow runs yet".to_owned()
    } else {
        format!("No runs for '{workflow_name}' yet")
    };
    view()
        .test_id("wf-run-empty-state")
        .flex_1()
        .items_center()
        .justify_center()
        .py(px(72.0))
        .px(px(24.0))
        .gap(px(10.0))
        .child(
            text(title)
                .text_size(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text("Run a workflow or queue an issue to see live step output, diffs, and execution progress here.")
                .text_center()
                .w(px(420.0))
                .text_size(px(13.0))
                .text_color(palette::text_muted()),
        )
        .child(
            view()
                .pt(px(4.0))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    button()
                        .on_press(store::edit_active_workflow)
                        .h(px(32.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .bg(palette::nav_active_bg())
                        .items_center()
                        .justify_center()
                        .child(
                            text("Edit Workflow")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                )
                .child(
                    button()
                        .on_press(store::open_work_queue)
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .items_center()
                        .justify_center()
                        .child(
                            text("Open Work Queue")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
        )
}

// --- Run Header & Pipeline Strip --------------------------------------------------------

/// What the run's header shows: its number, its state and what its pill says of it, and its
/// subtitle.
#[derive(Clone, Debug, PartialEq)]
struct HeaderShown {
    run_number: u32,
    execution_state: RunExecutionState,
    pill: String,
    subtitle: String,
}

fn run_header(run: Memo<WorkflowRunViewData>) -> impl IntoElement {
    let shown = computed(move || {
        run.with(|run| HeaderShown {
            run_number: run.run_number,
            execution_state: run.execution_state,
            pill: run.status_pill_label(),
            subtitle: match &run.work_key {
                Some(key) => format!("{} · {}", key.label(), run.subtitle),
                None => run.subtitle.clone(),
            },
        })
    });
    dynamic(move || shown.with(run_header_view))
}

fn run_header_view(run: &HeaderShown) -> AnyElement {
    let (pill_bg, pill_fg) = match run.execution_state {
        RunExecutionState::Running => (palette::status_running_bg(), palette::link_blue()),
        RunExecutionState::Paused | RunExecutionState::NeedsApproval => {
            (palette::status_warning_bg(), palette::review_amber())
        }
        RunExecutionState::Succeeded => (palette::status_success_bg(), palette::success_text()),
        RunExecutionState::Failed | RunExecutionState::Stopped => {
            (palette::status_error_bg(), palette::destructive_text())
        }
        // Held before a step (BRUK-105, BRUK-154), at one that timed out (BRUK-116), or for a
        // merge conflict (BRUK-176), as visibly either way.
        RunExecutionState::Frozen
        | RunExecutionState::NeedsSignIn
        | RunExecutionState::TimedOut
        | RunExecutionState::SettingsChanged
        | RunExecutionState::Interrupted
        | RunExecutionState::MergeConflict => {
            (palette::pill_warning_bg(), palette::pill_warning_text())
        }
    };

    let pill_icon = match run.execution_state {
        RunExecutionState::Running => icons::status_running(pill_fg).into_element(),
        RunExecutionState::Paused => icons::pause(pill_fg).into_element(),
        RunExecutionState::NeedsApproval => icons::shield_approval(pill_fg).into_element(),
        RunExecutionState::Succeeded => icons::status_merged(pill_fg).into_element(),
        RunExecutionState::Failed
        | RunExecutionState::Frozen
        | RunExecutionState::NeedsSignIn
        | RunExecutionState::TimedOut
        | RunExecutionState::SettingsChanged
        | RunExecutionState::Interrupted
        | RunExecutionState::MergeConflict => icons::alert_circle(pill_fg).into_element(),
        RunExecutionState::Stopped => icons::stop_square(pill_fg).into_element(),
    };

    view()
        .gap(px(5.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    text(format!("Run #{}", run.run_number))
                        .text_size(px(21.0))
                        .font_weight(FontWeight::BOLD)
                        .tabular_nums()
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .test_id("wf-run-state-pill")
                        .flex_row()
                        .items_center()
                        .gap(px(5.5))
                        .px(px(10.0))
                        .py(px(3.5))
                        .rounded_full()
                        .bg(pill_bg)
                        .child(pill_icon)
                        .child(
                            text(run.pill.clone())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(pill_fg),
                        ),
                ),
        )
        .child(
            text(run.subtitle.clone())
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .into_element()
}

/// Says why the run is held before a step (BRUK-105): frozen, or needing its agent signed in,
/// naming the step and what can't be reached; or that it timed out at a step whose agent went
/// quiet, and for how long (BRUK-116). It offers what gives the run back (adding the agent,
/// Settings › Modules, or the agent's page), Resume once everything it needs is reachable (Retry
/// Step for a run that timed out), Restart Fresh unless an agent needs signing in or the run timed
/// out, and Stop Run. A run held for a change to the agents' settings (BRUK-154) shows how each file
/// changed and offers Keep and Undo in place of Resume. One held for a merge conflict (BRUK-176)
/// names the files and lanes, and offers Keep <lane>'s version for each lane that changed one, and
/// Resume for once people have resolved it themselves.
fn held_run_banner(
    banner: store::HeldRunBanner,
    collapsed_settings_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    // Buttons that don't fit on a line, as with a Keep <lane>'s version for each of three lanes,
    // go on to the next (BRUK-232).
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(8.0));
    for lane in &banner.keep_lane_versions {
        let run_id = banner.run_id.clone();
        let kept = lane.clone();
        actions = actions.child(held_banner_button(
            &format!("wf-held-keep-lane-{lane}"),
            format!("Keep {lane}'s version"),
            move || store::keep_held_run_lane_version(&run_id, &kept),
        ));
    }
    if banner.offers_keep_or_undo {
        let run_id = banner.run_id.clone();
        actions = actions.child(
            button()
                .test_id("wf-held-keep-settings")
                .accessibility_label("Keep")
                .on_press(move || store::keep_held_run_settings(&run_id))
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .child(
                    text("Keep")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
        let run_id = banner.run_id.clone();
        actions = actions.child(held_banner_button(
            "wf-held-undo-settings",
            "Undo".to_owned(),
            move || store::undo_held_run_settings(&run_id),
        ));
    }
    if banner.can_resume {
        let run_id = banner.run_id.clone();
        let (test_id, label) = if banner.retries_checkout {
            ("wf-held-retry-checkout", "Retry Checkout")
        } else if banner.retries_step {
            ("wf-held-retry-step", "Retry Step")
        } else {
            ("wf-held-resume", "Resume")
        };
        actions = actions.child(
            button()
                .test_id(test_id)
                .accessibility_label(label)
                .on_press(move || store::resume_held_run(&run_id))
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .child(
                    text(label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    if let Some(action) = banner.action.clone() {
        let (test_id, label) = match &action {
            store::ChatLockAction::AddAgent(_) => ("wf-held-add-agent", action.label()),
            store::ChatLockAction::OpenModules => ("wf-held-open-modules", action.label()),
            store::ChatLockAction::OpenAgentPage(..) => ("wf-held-open-agent", action.label()),
            store::ChatLockAction::TryAgain(_) => ("wf-held-try-again", action.label()),
        };
        actions = actions.child(held_banner_button(test_id, label, move || match &action {
            store::ChatLockAction::AddAgent(provider) => store::add_agent_in_providers(provider),
            store::ChatLockAction::OpenModules => store::open_modules_preferences(),
            store::ChatLockAction::OpenAgentPage(provider, _) => store::open_agent_page(provider),
            store::ChatLockAction::TryAgain(provider) => store::try_agent_again(provider),
        }));
    }
    if banner.offers_restart_fresh {
        let run_id = banner.run_id.clone();
        actions = actions.child(held_banner_button(
            "wf-held-restart-fresh",
            "Restart Fresh".to_owned(),
            move || store::restart_held_run_fresh(&run_id),
        ));
    }
    actions = actions.child(held_banner_button(
        "wf-held-stop",
        "Stop Run".to_owned(),
        store::stop_workflow_run,
    ));
    view()
        .test_id("wf-held-banner")
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::pill_warning_border())
        .bg(palette::pill_warning_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::pill_warning_text()))
                .child(
                    text(banner.state.label())
                        .test_id("wf-held-state")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                ),
        )
        .child(
            text(banner.message)
                .test_id("wf-held-message")
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(settings_diff_cards(
            &banner.settings_diffs,
            collapsed_settings_files,
        ))
        .child(actions)
}

/// Says that the run failed at a step Retry Step can run again (BRUK-250): a shell command, Open
/// pull request or Comment on issue step. It offers Retry Step while the run's checkout is there,
/// and once it's gone, says why it doesn't.
fn failed_run_banner(banner: store::FailedRunBanner) -> impl IntoElement {
    let mut actions = view().flex_row().items_center().gap(px(8.0));
    if banner.can_retry {
        let run_id = banner.run_id.clone();
        actions = actions.child(
            button()
                .test_id("wf-failed-retry-step")
                .accessibility_label("Retry Step")
                .on_press(move || store::retry_failed_run(&run_id))
                .px(px(14.0))
                .py(px(7.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .active(|s| s.opacity(0.85))
                .child(
                    text("Retry Step")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        );
    }
    view()
        .test_id("wf-failed-banner")
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::pill_error_border())
        .bg(palette::pill_error_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::pill_error_text()))
                .child(
                    text(format!("Failed at '{}'", banner.step))
                        .test_id("wf-failed-step")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                ),
        )
        .child(
            text(banner.message)
                .test_id("wf-failed-message")
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(actions)
}

/// How each file of a held run's settings change changed, as the Diff tab shows a file. Folding a
/// file away draws these again, and nothing else of the banner.
fn settings_diff_cards(
    diffs: &[DiffFileChange],
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    let diffs = diffs.to_vec();
    view()
        .test_id("wf-held-settings-diffs")
        .gap(px(8.0))
        .child(dynamic(move || {
            collapsed_files.with(|collapsed| {
                diffs
                    .iter()
                    .map(|file| {
                        diff_file_card(file, collapsed.contains(&file.path), collapsed_files)
                            .into_element()
                    })
                    .collect::<Vec<_>>()
            })
        }))
}

fn held_banner_button(
    test_id: &str,
    label: String,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(label.clone())
        .on_press(on_press)
        .px(px(14.0))
        .py(px(7.0))
        .rounded(px(7.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

// --- Diagram ---------------------------------------------------------------------------

/// What the diagram's step cards read: each step's card, kept up to date, the step selected, and
/// how many steps the run has.
#[derive(Clone, Copy)]
struct DiagramRun {
    cards: Memo<Vec<StepCard>>,
    selected: Memo<usize>,
    steps: usize,
}

/// What the run's diagram is laid out from: its workflow's diagram, the run's path over it, and
/// how many steps the run has.
#[derive(Clone, Debug, PartialEq)]
struct DiagramShape {
    chart: Option<factory_workflows::chart::diagram::Diagram>,
    diagram: WorkflowDiagram,
    path: RunPath,
    steps: usize,
}

/// What a step's card in the diagram shows.
#[derive(Clone, Debug, Default, PartialEq)]
struct StepCard {
    number: usize,
    title: String,
    status: RunStepStatus,
    duration: Option<String>,
    loop_badge: Option<String>,
    actor_badge: String,
    node_path: NodePath,
}

impl StepCard {
    fn of(step: &RunStepDetail) -> Self {
        Self {
            number: step.number,
            title: step.title.clone(),
            status: step.status,
            duration: step.duration.clone(),
            loop_badge: step.loop_badge.clone(),
            actor_badge: step.actor_badge.clone(),
            node_path: step.node_path.clone(),
        }
    }
}

/// The run's workflow, left to right, with the run's path over it (BRUK-168): each step as its run
/// in the attempt its loop shows, blocks with their steps inside, scrolling sideways when it's
/// long. A run an older Bruk saved has no diagram, and shows its steps in a row, in the order they
/// started.
///
/// It's laid out again only when the run's path over it changes (a step starting, another attempt
/// shown): a step's card follows how the step goes, and whether it's selected, in place.
fn run_diagram(run: Memo<WorkflowRunViewData>, selected: Memo<usize>) -> impl IntoElement {
    let cards = computed(move || run.with(|run| run.steps.iter().map(StepCard::of).collect()));
    let shape = computed(move || {
        let selected = selected.get();
        run.with(|run| DiagramShape {
            chart: run.chart.clone(),
            path: if run.diagram.is_empty() {
                RunPath::default()
            } else {
                run.path_over_diagram(selected)
            },
            diagram: run.diagram.clone(),
            steps: run.steps.len(),
        })
    });
    dynamic(move || {
        shape.with(|shape| {
            let run = DiagramRun {
                cards,
                selected,
                steps: shape.steps,
            };
            if let Some(chart) = &shape.chart {
                return chart_visits(run, chart);
            }
            let content = if shape.diagram.is_empty() {
                let mut row = view().flex_row().items_center();
                for idx in 0..shape.steps {
                    if idx > 0 {
                        row = row.child(diagram_connector());
                    }
                    row = row.child(step_card(run, idx));
                }
                row.into_element()
            } else {
                diagram_row(run, &shape.diagram.items, &shape.path)
            };
            scroll()
                .horizontal()
                .test_id("wf-run-diagram")
                .child(view().flex_row().items_start().pb(px(2.)).child(content))
                .into_element()
        })
    })
}

/// The diagram belongs to the run. Keep each occurrence and its transcript
/// independently selectable even after a later visit changes its result.
fn chart_visits(run: DiagramRun, chart: &factory_workflows::chart::diagram::Diagram) -> AnyElement {
    let rows = run.cards.get();
    let selected = run.selected.get();
    let owners = chart.owners(rows.iter().map(|s| &s.node_path));
    let current = owners.get(selected).cloned().unwrap_or_default();
    let mut visits = std::collections::BTreeMap::<NodePath, Vec<usize>>::new();
    let mut list = view().gap(px(6.));
    for (i, row) in rows.iter().enumerate() {
        let indices = visits.entry(owners[i].clone()).or_default();
        indices.push(i);
        let caption = format!("{} · Visit {}", row.node_path, indices.len());
        list = list
            .child(
                text(caption)
                    .test_id(&format!("wf-visit-{}", row.number))
                    .text_size(px(11.))
                    .text_color(palette::text_secondary()),
            )
            .child(step_card(run, i));
    }
    let badges = visits
        .iter()
        .map(|(path, steps)| {
            let latest = steps
                .iter()
                .find(|i| **i == selected)
                .unwrap_or_else(|| steps.last().unwrap());
            let status = rows[*latest].status.label();
            (path.clone(), format!("{status} · {} visits", steps.len()))
        })
        .collect();
    let select = move |path: NodePath| {
        if let Some(indices) = visits.get(&path)
            && let Some(&step) = indices.last()
        {
            store::select_workflow_run_step(step);
        }
    };
    let chart = crate::chart_diagram::canvas("wf-run", chart, &current, select, &badges, None);
    view()
        .test_id("wf-run-diagram")
        .flex_row()
        .gap(px(12.))
        .h(px(234.))
        .flex_shrink_0()
        .child(view().flex_1().min_w(px(0.)).child(chart))
        .child(
            scroll()
                .test_id("wf-visits")
                .w(px(DIAGRAM_STEP_WIDTH + 16.))
                .child(list),
        )
        .into_element()
}

/// `items` one after another, left to right.
fn diagram_row(run: DiagramRun, items: &[DiagramItem], path: &RunPath) -> AnyElement {
    let mut row = view().flex_row().items_center();
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            row = row.child(diagram_connector());
        }
        row = match item {
            DiagramItem::Step(step) => row.child(diagram_step(run, step, path)),
            DiagramItem::Block(block) => row.child(diagram_block(run, block, path)),
        };
    }
    row.into_element()
}

fn diagram_connector() -> impl IntoElement {
    view()
        .w(px(16.0))
        .h(px(1.5))
        .flex_shrink_0()
        .bg(palette::editor_connector_color())
}

/// A step of the diagram: the card of its run, which selects it, or a card saying it hasn't
/// started when the run hasn't come to it (in the attempt its loop shows); and under it, what runs
/// once it fails (BRUK-170).
fn diagram_step(run: DiagramRun, step: &DiagramStep, path: &RunPath) -> AnyElement {
    let card = match path.step(&step.path).filter(|index| *index < run.steps) {
        Some(index) => step_card(run, index).into_element(),
        None => unstarted_step_card(step).into_element(),
    };
    match &step.on_failure {
        Some(handler) => view()
            .flex_shrink_0()
            .items_start()
            .gap(px(8.0))
            .child(card)
            .child(failure_handler(
                run,
                &step.path,
                "If it fails",
                handler,
                path,
            ))
            .into_element(),
        None => card,
    }
}

/// A step the run hasn't come to: its title and who runs it, queued, and nothing to select.
fn unstarted_step_card(step: &DiagramStep) -> impl IntoElement {
    view()
        .test_id(&format!("wf-diagram-step-{}", step.path))
        .w(px(DIAGRAM_STEP_WIDTH))
        .flex_shrink_0()
        .min_h(px(96.0))
        .p(px(10.0))
        .rounded(px(9.5))
        .border_1()
        .border_color(palette::divider_color())
        .bg(palette::card_inset_bg())
        .justify_between()
        .gap(px(8.0))
        .child(
            view()
                .gap(px(5.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(4.5))
                        .child(icons::status_queued(palette::text_muted()))
                        .child(
                            text(RunStepStatus::Queued.label())
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    text(step.title.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(actor_pill(
            step.actor_badge.clone(),
            palette::divider_color(),
            palette::tag_pill_bg(),
        ))
}

/// The pill of a diagram step's card that says who or what runs it (`Shell · cargo test`,
/// `Claude · implementation-reviewer`). A badge longer than the card is wide shrinks to the card's
/// width and ends with an ellipsis (BRUK-232).
fn actor_pill(
    badge: impl IntoReactive<SharedString>,
    border: impl IntoReactive<AdaptiveColor>,
    bg: impl IntoReactive<AdaptiveColor>,
) -> impl IntoElement {
    view().flex_row().child(
        view()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(5.5))
            .border_1()
            .border_color(border)
            .bg(bg)
            .child(
                text(badge)
                    .shrink_and_truncate()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_muted()),
            ),
    )
}

/// A block of the diagram: what it is and, for a loop, the attempt it shows with a pick of the
/// others; its steps, a row each set of them stacked; when a loop's attempt passes; for a parallel
/// block, what picks the lane it keeps (BRUK-178) and what runs once its lanes' changes conflict
/// (BRUK-177); and what runs once it fails.
fn diagram_block(run: DiagramRun, block: &DiagramBlock, path: &RunPath) -> AnyElement {
    let is_loop = matches!(block.kind, BlockKind::Loop { .. });
    let (icon, badge) = match &block.kind {
        BlockKind::Loop {
            repeat,
            max_attempts,
            ..
        } => (
            icons::loop_arrows(palette::link_blue()).into_element(),
            match path.attempts(&block.path) {
                Some(attempts) => format!("Attempt {} of {max_attempts}", attempts.shown + 1),
                None if *repeat == LoopRepeatMode::FixedCount => format!("{max_attempts} times"),
                None => format!("Up to {max_attempts} attempts"),
            },
        ),
        BlockKind::Composite { uses } => (
            icons::composite_grid(palette::text_muted()).into_element(),
            format!("Composite · {uses}"),
        ),
        BlockKind::Branch { .. } => (
            icons::git_branch(palette::text_muted()).into_element(),
            "Branch · first case that holds".to_owned(),
        ),
        // Its lanes run at once (BRUK-175); the badge says what it waits for.
        BlockKind::Parallel { .. } => (
            icons::parallel_lanes(palette::text_muted()).into_element(),
            format!(
                "Parallel · joins on {}",
                block.kind.joins_when().unwrap_or("all lanes")
            ),
        ),
    };
    let mut header = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(12.0))
        .pt(px(10.0))
        .pb(px(8.0))
        .child(icon)
        .child(
            text(block.title.clone())
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .px(px(8.0))
                .py(px(2.5))
                .rounded_full()
                .bg(palette::editor_loop_pill_bg())
                .child(
                    text(badge)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .tabular_nums()
                        .text_color(if is_loop {
                            palette::link_blue()
                        } else {
                            palette::text_muted()
                        }),
                ),
        );
    if let Some(attempts) = path
        .attempts(&block.path)
        .filter(|attempts| attempts.picks.len() > 1)
    {
        header = header.child(attempt_picker(&block.path, attempts));
    }

    let mut rows = view().gap(px(10.0)).px(px(12.0)).pb(px(12.0));
    match &block.kind {
        // A branch's cases, each saying when it's taken (BRUK-173); the steps of those the run
        // didn't take show as skipped.
        BlockKind::Branch { cases } => {
            for (case, row) in cases.iter().zip(&block.rows) {
                rows = rows.child(branch_case_row(run, &block.path, case, row, path));
            }
        }
        // A parallel block's lanes, one under another as they run side by side (BRUK-175), each
        // with its id and how it ended, over its steps.
        BlockKind::Parallel { lanes, .. } => {
            for (lane, row) in lanes.iter().zip(&block.rows) {
                rows = rows.child(lane_row(run, &block.path, &lane.id, row, path));
            }
        }
        BlockKind::Loop { .. } | BlockKind::Composite { .. } => {
            for row in &block.rows {
                rows = rows.child(diagram_row(run, row, path));
            }
        }
    }

    let mut frame = view()
        .test_id(&format!("wf-diagram-block-{}", block.path))
        .flex_shrink_0()
        .rounded(px(12.0))
        .border_1()
        .border_color(if is_loop {
            palette::editor_loop_divider()
        } else {
            palette::border_color()
        })
        .bg(if is_loop {
            palette::editor_loop_bg()
        } else {
            palette::card_inset_bg()
        })
        .child(header)
        .child(rows);
    if let BlockKind::Loop {
        passes_when: Some(passes_when),
        ..
    } = &block.kind
    {
        frame = frame.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(12.0))
                .pb(px(10.0))
                .child(icons::check(palette::success_text()))
                .child(
                    text("Exit when")
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::success_text()),
                )
                .child(
                    text(passes_when.clone())
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .text_color(palette::text_secondary()),
                ),
        );
    }
    if let BlockKind::Loop {
        stops_when: Some(stops_when),
        ..
    } = &block.kind
    {
        frame = frame.child(
            view()
                .test_id("wf-run-loop-stop-when")
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .px(px(12.0))
                .pb(px(10.0))
                .child(icons::stop_square(palette::pill_error_text()))
                .child(
                    text("Stop when")
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                )
                .child(
                    text(stops_when.clone())
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .text_color(palette::text_secondary()),
                ),
        );
    }
    if !block.pick.is_empty() {
        frame = frame.child(
            view()
                .mx(px(12.0))
                .mb(px(12.0))
                .child(pick_handler(run, block, path)),
        );
    }
    if !block.on_merge_conflict.is_empty() {
        frame = frame.child(
            view()
                .mx(px(12.0))
                .mb(px(12.0))
                .child(conflict_handler(run, block, path)),
        );
    }
    if let Some(handler) = &block.on_failure {
        let when = match block.kind {
            BlockKind::Loop {
                stops_when: Some(_),
                ..
            } => "If out of attempts or stopped",
            BlockKind::Loop { .. } => "If out of attempts",
            BlockKind::Composite { .. } | BlockKind::Branch { .. } | BlockKind::Parallel { .. } => {
                "If it fails"
            }
        };
        frame = frame.child(view().mx(px(12.0)).mb(px(12.0)).child(failure_handler(
            run,
            &block.path,
            when,
            handler,
            path,
        )));
    }
    frame.into_element()
}

/// One of a branch's cases (BRUK-173): its id and when the branch takes it, over its steps.
fn branch_case_row(
    run: DiagramRun,
    branch: &NodePath,
    case: &DiagramCase,
    row: &[DiagramItem],
    path: &RunPath,
) -> impl IntoElement {
    let label = view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            text(case.id.clone())
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(format!("when {}", case.when))
                .app_class("font-mono")
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    let steps: AnyElement = if row.is_empty() {
        text("Nothing runs; the run goes on after the branch.")
            .text_size(px(11.0))
            .text_color(palette::text_muted())
            .into_element()
    } else {
        diagram_row(run, row, path)
    };
    view()
        .test_id(&format!("wf-diagram-case-{branch}-{}", case.id))
        .gap(px(6.0))
        .child(label)
        .child(steps)
}

/// One of a parallel block's lanes (BRUK-175): its id, and how many of its steps run, over its
/// steps, which run at once with the other lanes'.
fn lane_row(
    run: DiagramRun,
    block: &NodePath,
    lane: &str,
    row: &[DiagramItem],
    path: &RunPath,
) -> impl IntoElement {
    let lane_path = format!("{block}/{lane}/");
    let running = computed(move || {
        run.cards.with(|cards| {
            cards
                .iter()
                .filter(|card| {
                    card.status == RunStepStatus::Running
                        && card.node_path.to_string().starts_with(&lane_path)
                })
                .count()
        })
    });
    let label = view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(
            text(lane.to_owned())
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_secondary()),
        )
        .child(when(
            move || running.get() > 0,
            move || {
                text(move || match running.get() {
                    1 => "running".to_owned(),
                    running => format!("{running} running"),
                })
                .text_size(px(11.0))
                .text_color(palette::link_blue())
            },
        ));
    let steps: AnyElement = if row.is_empty() {
        text("No steps; this lane is done at once.")
            .text_size(px(11.0))
            .text_color(palette::text_muted())
            .into_element()
    } else {
        diagram_row(run, row, path)
    };
    view()
        .test_id(&format!("wf-diagram-lane-{block}-{lane}"))
        .gap(px(6.0))
        .pl(px(8.0))
        .border_l_1()
        .border_color(palette::divider_color())
        .child(label)
        .child(steps)
}

/// The attempts a loop has started, one button each, the one its block shows marked: picking one
/// selects the selected step's run in it, or its first step.
fn attempt_picker(loop_path: &NodePath, attempts: &LoopAttempts) -> impl IntoElement {
    let mut row = view().flex_row().items_center().gap(px(4.0));
    for (idx, &pick) in attempts.picks.iter().enumerate() {
        let shown = idx == attempts.shown;
        let number = idx + 1;
        row = row.child(
            button()
                .test_id(&format!("wf-diagram-attempt-{loop_path}-{number}"))
                .accessibility_label(format!("Attempt {number}"))
                .on_press(move || store::select_workflow_run_step(pick))
                .min_w(px(22.0))
                .h(px(22.0))
                .px(px(6.0))
                .rounded(px(6.0))
                .items_center()
                .justify_center()
                .border_1()
                .border_color(if shown {
                    palette::card_selected_border()
                } else {
                    palette::divider_color()
                })
                .bg(if shown {
                    palette::card_selected_bg()
                } else {
                    palette::card_bg()
                })
                .hover(move |s| {
                    if shown {
                        s
                    } else {
                        s.bg(palette::card_inset_bg())
                    }
                })
                .child(
                    text(number.to_string())
                        .text_size(px(11.0))
                        .font_weight(if shown {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .tabular_nums()
                        .text_color(if shown {
                            palette::text_primary()
                        } else {
                            palette::text_muted()
                        }),
                ),
        );
    }
    row
}

/// What runs once the step or block at `owner` fails (for a loop, once it runs out of attempts;
/// `when` says which), and how the run goes on from there: after it, or on with the failure,
/// to the handler around it or the run's end (BRUK-170).
fn failure_handler(
    run: DiagramRun,
    owner: &NodePath,
    when: &str,
    handler: &DiagramHandler,
    path: &RunPath,
) -> impl IntoElement {
    let then = match (handler.then, handler.steps.is_empty()) {
        (HandlerThen::Fail, true) => "The failure goes on.",
        (HandlerThen::Fail, false) => "Then the failure goes on.",
        (HandlerThen::Continue, true) => "The run goes on.",
        (HandlerThen::Continue, false) => "Then the run goes on.",
    };
    let mut handler_view = view()
        .test_id(&format!("wf-diagram-handler-{owner}"))
        .p(px(10.0))
        .gap(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::editor_fallback_border())
        .bg(palette::editor_fallback_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::editor_unsaved_text()))
                .child(
                    text(when.to_owned())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::editor_unsaved_text()),
                ),
        );
    if !handler.steps.is_empty() {
        handler_view = handler_view.child(diagram_row(run, &handler.steps, path));
    }
    handler_view.child(
        text(then)
            .text_size(px(11.0))
            .text_color(palette::text_muted()),
    )
}

/// What picks the lane the parallel block `block` keeps once its lanes are done (its `pick:`,
/// BRUK-178), and how the run goes on from there: with only that lane's changes, after the block.
fn pick_handler(run: DiagramRun, block: &DiagramBlock, path: &RunPath) -> impl IntoElement {
    let then = match block.kind {
        BlockKind::Parallel {
            join: JoinMode::Pick,
            ..
        } => "Then only the lane they named keeps its changes, and the run goes on.",
        _ => "They never run: only `join: pick` runs them.",
    };
    view()
        .test_id(&format!("wf-diagram-pick-handler-{}", block.path))
        .p(px(10.0))
        .gap(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::check(palette::text_secondary()))
                .child(
                    text("Then pick a lane")
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(diagram_row(run, &block.pick, path))
        .child(
            text(then)
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        )
}

/// What runs once the lanes of the parallel block `block` changed files in ways that conflict
/// (its `on_merge_conflict:`, BRUK-177), and how the run goes on from there: after the block once
/// no conflict is left, or held for a person while one is.
fn conflict_handler(run: DiagramRun, block: &DiagramBlock, path: &RunPath) -> impl IntoElement {
    let then = match block.kind {
        BlockKind::Parallel {
            join: JoinMode::First,
            ..
        } => "They never run: only the first lane's changes come in.",
        BlockKind::Parallel {
            join: JoinMode::Pick,
            ..
        } => "They never run: only the picked lane's changes come in.",
        _ => "Then the run goes on once no conflict is left, and waits for you while one is.",
    };
    view()
        .test_id(&format!("wf-diagram-conflict-handler-{}", block.path))
        .p(px(10.0))
        .gap(px(8.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::editor_fallback_border())
        .bg(palette::editor_fallback_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::editor_unsaved_text()))
                .child(
                    text("If lanes conflict")
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::editor_unsaved_text()),
                ),
        )
        .child(diagram_row(run, &block.on_merge_conflict, path))
        .child(
            text(then)
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        )
}

/// The colour of a step's status, in its card.
fn step_status_color(status: RunStepStatus) -> AdaptiveColor {
    match status {
        RunStepStatus::Done => palette::success_text(),
        RunStepStatus::Running => palette::link_blue(),
        RunStepStatus::Paused | RunStepStatus::NeedsApproval => palette::review_amber(),
        RunStepStatus::Queued | RunStepStatus::Stopped | RunStepStatus::Skipped => {
            palette::text_muted()
        }
        RunStepStatus::Failed => palette::destructive_text(),
        RunStepStatus::TimedOut | RunStepStatus::NeedsSignIn => palette::pill_warning_text(),
    }
}

/// The icon of a step's status, in its card.
fn step_status_icon(status: RunStepStatus) -> AnyElement {
    let color = step_status_color(status);
    match status {
        RunStepStatus::Done => icons::status_merged(color).into_element(),
        RunStepStatus::Running => icons::status_running(color).into_element(),
        RunStepStatus::Paused => icons::pause(color).into_element(),
        RunStepStatus::NeedsApproval => icons::shield_approval(color).into_element(),
        RunStepStatus::Queued => icons::status_queued(color).into_element(),
        RunStepStatus::Failed | RunStepStatus::TimedOut | RunStepStatus::NeedsSignIn => {
            icons::alert_circle(color).into_element()
        }
        RunStepStatus::Stopped => icons::stop_square(color).into_element(),
        // A step in a case of a branch the run didn't take (BRUK-173).
        RunStepStatus::Skipped => icons::close_x(color).into_element(),
    }
}

/// The card of the run's step `index`, which selects it: how it stands, how long it took, its
/// title, its loop's badge and who runs it, each following the step in place, and marked while
/// it's selected.
fn step_card(run: DiagramRun, index: usize) -> impl IntoElement {
    let card = computed(move || {
        run.cards
            .with(|cards| cards.get(index).cloned().unwrap_or_default())
    });
    let status = computed(move || card.with(|card| card.status));
    let selected = computed(move || run.selected.get() == index);
    let number = card.with_untracked(|card| card.number);

    let top_section = view()
        .gap(px(5.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(4.5))
                        .min_w(px(0.0))
                        .child(dynamic(move || step_status_icon(status.get())))
                        .child(
                            text(move || status.get().label())
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || step_status_color(status.get())),
                        ),
                )
                .child(
                    text(move || {
                        card.with(|card| card.duration.clone())
                            .unwrap_or_else(|| "—".to_owned())
                    })
                    .text_size(px(11.0))
                    .tabular_nums()
                    .text_color(move || {
                        if selected.get() {
                            palette::text_secondary()
                        } else {
                            palette::text_muted()
                        }
                    }),
                ),
        )
        .child(
            text(move || card.with(|card| format!("{}. {}", card.number, card.title)))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(dynamic(move || {
            card.with(|card| card.loop_badge.clone()).map(|loop_text| {
                let loop_color = if status.get() == RunStepStatus::Failed {
                    palette::destructive_text()
                } else {
                    palette::link_blue()
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(4.5))
                    .child(icons::loop_arrows(loop_color))
                    .child(
                        text(loop_text)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(loop_color),
                    )
            })
        }));

    button()
        .test_id(&format!("wf-step-card-{number}"))
        .accessibility_label(move || {
            Some(SharedString::from(
                card.with(|card| format!("{}. {}", card.number, card.title)),
            ))
        })
        .on_press(move || store::select_workflow_run_step(index))
        .w(px(DIAGRAM_STEP_WIDTH))
        .flex_shrink_0()
        .min_h(px(96.0))
        .p(px(10.0))
        .rounded(px(9.5))
        .border_1()
        .border_color(move || {
            if selected.get() {
                palette::card_selected_border()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if selected.get() {
                palette::card_selected_bg()
            } else {
                palette::card_bg()
            }
        })
        .justify_between()
        .gap(px(8.0))
        .hover(move |s| {
            s.bg(move || {
                if selected.get() {
                    palette::card_selected_bg()
                } else {
                    palette::card_inset_bg()
                }
            })
        })
        .active(|s| s.opacity(0.88))
        .child(top_section)
        .child(actor_pill(
            move || card.with(|card| card.actor_badge.clone()),
            move || {
                if selected.get() {
                    palette::intake_banner_border()
                } else {
                    palette::divider_color()
                }
            },
            move || {
                if selected.get() {
                    palette::card_bg()
                } else {
                    palette::tag_pill_bg()
                }
            },
        ))
}

// --- Sub-Tab Bar ------------------------------------------------------------------------

/// A module's tab of the run view (`run.tab`), as the tab bar shows it.
#[derive(Clone, Debug, PartialEq)]
struct ModuleTabShown {
    test_id: String,
    tab: RunDetailTab,
    title: String,
    module_name: String,
}

/// The run view's tabs (`wf-run-tabs`): Output, Diff with how many files the run changed, and the
/// modules' tabs, each kept as the others come and go, and the one chosen marked in place.
fn detail_tab_bar(run: Memo<WorkflowRunViewData>, active: Memo<RunDetailTab>) -> impl IntoElement {
    let diff_count = computed(move || run.with(|run| run.diffs.len()));
    // The modules' tabs (`run.tab`), each with the module icon and named for its module.
    let module_tabs = computed(|| {
        store::module_run_tabs()
            .into_iter()
            .filter(|tab| tab.available)
            .map(|tab| ModuleTabShown {
                test_id: factory_ui_common::module_chrome::chrome_test_id(
                    "wf-tab-module",
                    &tab.module_id,
                    &tab.view_id,
                ),
                tab: RunDetailTab::Module(tab.reference()),
                title: tab.title.clone(),
                module_name: tab.module_name.clone(),
            })
            .collect::<Vec<_>>()
    });
    view()
        .test_id("wf-run-tabs")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(18.0))
        .border_b_1()
        .border_color(palette::border_color())
        .child(tab_button(
            "wf-tab-output".to_owned(),
            RunDetailTab::Output,
            || "Output".to_owned(),
            active,
            None,
            None,
        ))
        .child(tab_button(
            "wf-tab-diff".to_owned(),
            RunDetailTab::Diff,
            || "Diff".to_owned(),
            active,
            Some(diff_count),
            None,
        ))
        .child(each(
            move || module_tabs.get(),
            |tab: &ModuleTabShown| tab.test_id.clone(),
            move |shown, _| {
                let first = shown.get_untracked();
                tab_button(
                    first.test_id,
                    first.tab,
                    move || shown.with(|shown| shown.title.clone()),
                    active,
                    None,
                    Some(first.module_name),
                )
            },
        ))
}

/// A tab of the run view, marked while it's the one `active`: Bruk's own, or a module's
/// (`module_name`), which carries the module icon.
fn tab_button(
    test_id: String,
    tab: RunDetailTab,
    label: impl Fn() -> String + Clone + 'static,
    active: Memo<RunDetailTab>,
    badge_count: Option<Memo<usize>>,
    module_name: Option<String>,
) -> impl IntoElement {
    let is_active = {
        let tab = tab.clone();
        computed(move || active.with(|active| *active == tab))
    };
    let is_module = module_name.is_some();
    let accessibility_label = {
        let label = label.clone();
        move || {
            Some(SharedString::from(match &module_name {
                Some(module) => format!("{} ({module})", label()),
                None => label(),
            }))
        }
    };
    let mut row = view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .pb(px(9.0))
        .pt(px(2.0));

    if is_module {
        row = row.child(icons::module_puzzle(12.5, move || {
            if is_active.get() {
                palette::text_primary()
            } else {
                palette::text_muted()
            }
        }));
    }

    row = row.child(dynamic(move || {
        let is_active = is_active.get();
        text(label())
            .text_size(px(12.5))
            .font_weight(if is_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if is_active {
                palette::text_primary()
            } else {
                palette::text_muted()
            })
    }));

    if let Some(count) = badge_count {
        row = row.child(
            view()
                .min_w(px(19.0))
                .px(px(6.0))
                .py(px(1.0))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(palette::queue_badge_bg())
                .child(
                    text(move || count.get().to_string())
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .tabular_nums()
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    button()
        .test_id(&test_id)
        .accessibility_label(accessibility_label)
        .on_press(move || store::set_workflow_run_tab(tab.clone()))
        .hover(|s| s.opacity(0.85))
        .active(|s| s.opacity(0.75))
        .child(
            view()
                .child(row)
                .child(view().h(px(2.0)).w_full().rounded_full().bg(move || {
                    if is_active.get() {
                        palette::text_primary()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })),
        )
}

/// The view of the module tab people chose, in its card under the module's badge, drawn while it
/// shows.
fn module_tab_content(module_tab: Memo<Option<String>>) -> impl IntoElement {
    view().px(px(22.0)).pb(px(16.0)).child(dynamic(move || {
        match module_tab
            .get()
            .as_deref()
            .and_then(|tab| tab.split_once('/'))
        {
            Some((module, view_id)) => shown_module_view_card(module, view_id),
            None => view().into_element(),
        }
    }))
}

// --- Output Tab -------------------------------------------------------------------------

/// The Output tab of the run's step `step_index`: its transcript, each entry kept as others land
/// and drawn again only when it changes itself, then what the step waits for, if anything.
fn output_tab_view(
    run: Memo<WorkflowRunViewData>,
    step_index: usize,
    ui: CanvasUi,
) -> impl IntoElement {
    let step = move |run: &WorkflowRunViewData| run.steps.get(step_index).cloned();
    let entries = computed(move || {
        run.with(|run| {
            run.steps
                .get(step_index)
                .map(|step| {
                    step.transcript
                        .iter()
                        .cloned()
                        .enumerate()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let badge = computed(move || {
        run.with(|run| {
            run.steps
                .get(step_index)
                .and_then(|step| {
                    step.transcript.iter().find_map(|entry| match entry {
                        StepTranscriptEntry::AgentTurn { badge, .. } => Some(badge.clone()),
                        _ => None,
                    })
                })
                .unwrap_or_else(|| "Cx".to_owned())
        })
    });
    let project_name = computed(move || run.with(|run| run.project_name.clone()));
    let terminal = computed(move || run.with(|run| run.execution_state.is_terminal()));
    let start_gate = computed(move || {
        if terminal.get() {
            None
        } else {
            store::active_run_start_gate(step_index)
        }
    });
    // The choices of the review gate the step waits at, none for Approve; `None` while it doesn't
    // wait at one.
    let review_gate = computed(move || {
        let (state, step) = run.with(|run| (run.execution_state, step(run)));
        let step = step?;
        (step.status == RunStepStatus::NeedsApproval
            && !state.is_terminal()
            && (!state.is_held()
                || store::workflow_run_waiting_review_steps().contains(&step_index)))
        .then_some(step.gate_choices)
    });

    let stream_col = view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(10.0))
        .child(each(
            move || entries.get(),
            |(index, _): &(usize, StepTranscriptEntry)| *index,
            move |entry, _| transcript_entry(entry, step_index, project_name, ui),
        ))
        .child(dynamic(move || {
            start_gate.with(|gate| {
                gate.as_ref()
                    .map(|gate| start_gate_card(gate).into_element())
            })
        }))
        .child(dynamic(move || {
            review_gate.with(|choices| {
                choices
                    .as_deref()
                    .map(|choices| review_gate_answers(step_index, choices))
            })
        }));

    view().gap(px(12.0)).child(
        view()
            .flex_row()
            .items_start()
            .gap(px(10.0))
            .child(
                view()
                    .w(px(24.0))
                    .h(px(24.0))
                    .mt(px(1.0))
                    .flex_shrink_0()
                    .rounded(px(6.0))
                    .bg(palette::subtle_surface_bg())
                    .border_1()
                    .border_color(palette::divider_color())
                    .items_center()
                    .justify_center()
                    .child(
                        text(move || badge.get())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_secondary()),
                    ),
            )
            .child(stream_col),
    )
}

/// An entry of a step's transcript, drawn again when it changes, or when one of its cards is
/// opened or closed.
fn transcript_entry(
    entry: ReadSignal<(usize, StepTranscriptEntry)>,
    step_index: usize,
    project_name: Memo<String>,
    ui: CanvasUi,
) -> AnyElement {
    let entry_idx = entry.with_untracked(|(index, _)| *index);
    // The entry's cards people opened or closed.
    let toggled = computed(move || {
        ui.toggled_tool_cards.with(|cards| {
            cards
                .range((step_index, entry_idx, 0)..=(step_index, entry_idx, usize::MAX))
                .copied()
                .collect::<BTreeSet<_>>()
        })
    });
    dynamic(move || {
        entry.with(|(_, entry)| {
            transcript_entry_view(
                entry,
                step_index,
                entry_idx,
                &toggled.get(),
                project_name,
                ui,
            )
        })
    })
}

fn transcript_entry_view(
    entry: &StepTranscriptEntry,
    step_index: usize,
    entry_idx: usize,
    toggled_cards: &BTreeSet<CardKey>,
    project_name: Memo<String>,
    ui: CanvasUi,
) -> AnyElement {
    match entry {
        StepTranscriptEntry::AgentTurn {
            attempt_banner,
            body,
            ..
        } => {
            let mut turn = view().gap(px(10.0));
            if let Some(banner) = attempt_banner {
                let banner_summary = banner.summary.clone();
                let banner_details = banner.details.clone();
                let attempt_details_open = ui.attempt_details_open;
                turn = turn
                    .child(
                        view().gap(px(6.0)).child(
                            view().flex_row().child(
                                button()
                                    .test_id("wf-attempt-banner")
                                    .accessibility_label(banner_summary.clone())
                                    .on_press(move || {
                                        attempt_details_open.update(|open| *open = !*open)
                                    })
                                    .px(px(9.0))
                                    .py(px(3.5))
                                    .rounded(px(6.0))
                                    .bg(palette::attempt_banner_bg())
                                    .border_1()
                                    .border_color(palette::attempt_banner_border())
                                    .hover(|s| s.opacity(0.88))
                                    .child(
                                        text(banner_summary)
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette::attempt_banner_text()),
                                    ),
                            ),
                        ),
                    )
                    .child(when(
                        move || attempt_details_open.get(),
                        move || {
                            view()
                                .px(px(11.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .bg(palette::attempt_banner_bg())
                                .border_1()
                                .border_color(palette::attempt_banner_border())
                                .child(
                                    text(banner_details.clone())
                                        .app_class("font-mono")
                                        .text_size(px(11.5))
                                        .text_color(palette::attempt_banner_text()),
                                )
                        },
                    ));
            }
            turn.child(
                text(body.clone())
                    .text_size(px(13.0))
                    .text_color(palette::text_primary()),
            )
            .into_element()
        }
        StepTranscriptEntry::ToolCall {
            verb,
            target,
            status_text,
            status_tone,
            output_lines,
            expanded,
        } => {
            let key = (step_index, entry_idx, 0);
            let is_expanded = *expanded ^ toggled_cards.contains(&key);
            tool_call_card(
                format!("wf-tool-card-{step_index}-{entry_idx}"),
                key,
                verb,
                target,
                status_text,
                *status_tone,
                output_lines,
                is_expanded,
                ui.toggled_tool_cards,
            )
            .into_element()
        }
        StepTranscriptEntry::Subagent { run } => subagent_card(
            (step_index, entry_idx),
            run,
            toggled_cards,
            ui.toggled_tool_cards,
        )
        .into_element(),
        StepTranscriptEntry::SubagentWait { wait } => {
            subagent_wait_card(step_index, entry_idx, wait).into_element()
        }
        StepTranscriptEntry::McpProblem { problem } => {
            factory_ui_common::mcp::mcp_problem_banner(problem.clone(), Some(project_name.get()))
                .into_element()
        }
        StepTranscriptEntry::SecretProblem { problem } => {
            factory_ui_common::secrets::secret_problem_banner(
                problem.clone(),
                Some(project_name.get()),
            )
            .into_element()
        }
        StepTranscriptEntry::Notice { message } => view()
            .test_id("wf-step-notice")
            .p(px(10.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette::border_color())
            .gap(px(3.0))
            .child(
                text("Note")
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::warning_text()),
            )
            .child(
                text(message.clone())
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            )
            .into_element(),
        StepTranscriptEntry::UserSteering { message } => view()
            .p(px(10.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette::intake_banner_border())
            .bg(palette::intake_banner_bg())
            .gap(px(3.0))
            .child(
                text("You steered this step")
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::link_blue()),
            )
            .child(
                text(message.clone())
                    .text_size(px(12.5))
                    .text_color(palette::text_primary()),
            )
            .into_element(),
    }
}

/// Under a step that waits at a review gate: Approve, or the gate's own `choices` (BRUK-171),
/// with what each keeps for a gate that offers a parallel block's lanes (BRUK-178).
fn review_gate_answers(step_index: usize, choices: &[GateChoice]) -> AnyElement {
    let mut answers = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .pt(px(4.0));
    if choices.is_empty() {
        answers = answers.child(gate_answer_button(
            "wf-approve-gate-btn",
            "Approve Review Gate",
            "Approve & Continue",
            move || store::approve_workflow_run_review_gate(step_index),
        ));
    } else {
        for choice in choices {
            let id = choice.id.clone();
            answers = answers.child(gate_answer_button(
                &format!("wf-gate-choice-{}", choice.id),
                &choice.label,
                &choice.label,
                move || store::choose_at_workflow_run_review_gate(step_index, &id),
            ));
        }
    }
    let mut area = view().gap(px(10.0)).child(answers);
    if choices.iter().any(|choice| !choice.files.is_empty()) {
        for choice in choices {
            area = area.child(gate_choice_files(choice));
        }
    }
    area.into_element()
}

/// Under a step that waits for the user before its session opens: what happened, and what the
/// step can do. When its agent couldn't start MCP servers the step needs, it can start again
/// without each of them, or without all of them; when the session didn't open in time, it can try
/// again. Either way the run can be stopped.
/// What one of a gate's choices keeps, for a gate that offers a parallel block's lanes (BRUK-178):
/// the choice's label over the files its lane changed, each with how many lines it gained and lost.
fn gate_choice_files(choice: &GateChoice) -> impl IntoElement + use<> {
    let mut files = view()
        .test_id(&format!("wf-gate-choice-files-{}", choice.id))
        .gap(px(4.0))
        .pt(px(4.0))
        .child(
            text(choice.label.clone())
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if choice.files.is_empty() {
        files = files.child(
            text("No files changed")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    for file in &choice.files {
        files = files.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                // A long path wraps at its slashes beside its counts, which stay whole
                // (BRUK-232).
                .child(
                    text(file.path.clone())
                        .shrink_and_wrap()
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text(format!("+{}", file.additions))
                        .flex_shrink_0()
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .tabular_nums()
                        .text_color(palette::diff_add_text()),
                )
                .child(
                    text(format!("-{}", file.deletions))
                        .flex_shrink_0()
                        .app_class("font-mono")
                        .text_size(px(11.0))
                        .tabular_nums()
                        .text_color(palette::diff_del_text()),
                ),
        );
    }
    files
}

/// A button under a review gate the run waits at that answers it.
fn gate_answer_button(
    test_id: &str,
    accessibility_label: &str,
    label: &str,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .accessibility_label(accessibility_label.to_owned())
        .on_press(on_press)
        .px(px(14.0))
        .py(px(7.0))
        .rounded(px(7.5))
        .bg(palette::nav_active_bg())
        .active(|s| s.opacity(0.85))
        .child(
            text(label.to_owned())
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
}

fn start_gate_card(gate: &store::RunStartGate) -> impl IntoElement {
    let step_index = gate.step_index;
    let agent = store::agent_label(&gate.provider);
    let quoted = |servers: &[String]| -> String {
        let names: Vec<String> = servers.iter().map(|server| format!("'{server}'")).collect();
        match names.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => String::new(),
        }
    };
    let within = |secs: Option<u64>| {
        secs.map_or_else(|| " in time".to_owned(), |secs| format!(" within {secs} s"))
    };
    let mut actions = view().flex_row().flex_wrap().items_center().gap(px(8.0));
    let message = match &gate.why {
        store::StartGateReason::McpServers { servers } => {
            let mut parts = vec![if servers.len() == 1 {
                format!(
                    "{agent} couldn't start MCP server {}, which this step needs.",
                    quoted(servers)
                )
            } else {
                format!(
                    "{agent} couldn't start MCP servers {}, which this step needs.",
                    quoted(servers)
                )
            }];
            if servers.len() == 1 {
                parts.push("Start the step again without it, or stop the run.".to_owned());
                actions = actions.child(gate_button(
                    "wf-mcp-start-without",
                    "Start Without It".to_owned(),
                    true,
                    move || store::start_run_step_without_mcp_servers(step_index),
                ));
            } else {
                parts.push(
                    "Start the step again without one of them, or without all of them, or stop the run."
                        .to_owned(),
                );
                for server in servers {
                    let chosen = server.clone();
                    actions = actions.child(gate_button(
                        "wf-mcp-start-without-one",
                        format!("Start Without '{server}'"),
                        false,
                        move || store::start_run_step_without_mcp_server(step_index, &chosen),
                    ));
                }
                actions = actions.child(gate_button(
                    "wf-mcp-start-without",
                    "Start Without All of Them".to_owned(),
                    true,
                    move || store::start_run_step_without_mcp_servers(step_index),
                ));
            }
            parts.join(" ")
        }
        store::StartGateReason::OpenTimedOut { after_secs } => {
            actions = actions.child(gate_button(
                "wf-open-try-again",
                "Try Again".to_owned(),
                true,
                move || store::try_run_step_again(step_index),
            ));
            format!(
                "{agent} didn't open the session{}. Try again, or stop the run.",
                within(*after_secs)
            )
        }
    };
    actions = actions.child(gate_button(
        "wf-mcp-stop-run",
        "Stop Run".to_owned(),
        false,
        store::stop_workflow_run,
    ));
    view()
        .test_id("wf-mcp-gate")
        .gap(px(8.0))
        .px(px(11.0))
        .py(px(9.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::pill_error_border())
        .bg(palette::pill_error_bg())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(icons::alert_circle(palette::pill_error_text()))
                .child(
                    text("Waiting for you")
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                ),
        )
        .child(
            text(message)
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
        .child(actions)
}

/// A button of a step's start gate: filled for the choice that gets the step going, outlined for
/// the others.
fn gate_button(
    test_id: &'static str,
    label: String,
    primary: bool,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let button = button()
        .test_id(test_id)
        .accessibility_label(label.clone())
        .on_press(on_press)
        .px(px(14.0))
        .py(px(7.0))
        .rounded(px(7.5))
        .active(|s| s.opacity(0.85));
    if primary {
        button.bg(palette::nav_active_bg()).child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
    } else {
        button
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(label)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
    }
}

/// Opens the card `key` when it's closed, and closes it when it's open.
fn toggle_card(cards: Signal<BTreeSet<CardKey>>, key: CardKey) {
    cards.update(|set| {
        if !set.remove(&key) {
            set.insert(key);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn tool_call_card(
    card_test_id: String,
    key: CardKey,
    verb: &str,
    target: &str,
    status_text: &str,
    status_tone: ToolStatusTone,
    output_lines: &[TerminalLine],
    expanded: bool,
    toggled_tool_cards: Signal<BTreeSet<CardKey>>,
) -> impl IntoElement {
    let status_color = match status_tone {
        ToolStatusTone::Neutral => palette::text_secondary(),
        ToolStatusTone::Success => palette::success_text(),
        ToolStatusTone::Running => palette::link_blue(),
        ToolStatusTone::Error => palette::destructive_text(),
    };
    let has_lines = !output_lines.is_empty();

    let header = button()
        .test_id(&card_test_id)
        .accessibility_label(format!("{verb} {target}"))
        .on_press(move || {
            if has_lines {
                toggle_card(toggled_tool_cards, key);
            }
        })
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(9.0))
        .hover(move |s| {
            if has_lines {
                s.bg(palette::card_inset_bg())
            } else {
                s
            }
        })
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(7.5))
                .child(icons::terminal_prompt(palette::text_muted()))
                .child(
                    text(verb.to_owned())
                        .flex_shrink_0()
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    tool_target_text(verb, target)
                        .flex_1()
                        .app_class("font-mono")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            text(status_text.to_owned())
                .flex_shrink_0()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .tabular_nums()
                .text_color(status_color),
        );

    let mut card = view()
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(header);

    if expanded && has_lines {
        card = card.child(
            view()
                .border_t_1()
                .border_color(palette::divider_color())
                .bg(palette::card_inset_bg())
                .px(px(14.0))
                .py(px(11.0))
                .child(
                    wrapping_mono_block(4.5, output_lines.iter().map(terminal_output_row))
                        .test_id(&format!("{card_test_id}-output")),
                ),
        );
    }

    card
}

/// A tool card's target, which the agent titles (`cd ~/acme && cargo test`, `Read
/// /Users/me/acme/src/lib.rs`): one line in the room the card's header leaves it beside the verb
/// and the status, cut with an ellipsis where it's longer (BRUK-232). A file or an address is cut
/// in its middle, so its end shows too; a command at its end.
fn tool_target_text(verb: &str, target: &str) -> Text {
    let target = text(target.to_owned());
    match verb {
        "Read" | "Edit" | "Delete" | "Move" | "Fetch" => target.shrink_and_truncate_middle(),
        _ => target.shrink_and_truncate(),
    }
}

/// The colour that says how a subagent's run stands.
fn subagent_status_color(status: SubagentStatus) -> AdaptiveColor {
    match status {
        SubagentStatus::Queued | SubagentStatus::Stopped => palette::text_secondary(),
        SubagentStatus::Running => palette::link_blue(),
        SubagentStatus::Finished => palette::success_text(),
        SubagentStatus::Failed => palette::destructive_text(),
    }
}

/// The icon that says how a subagent's run stands.
fn subagent_status_icon(status: SubagentStatus) -> AnyElement {
    let color = subagent_status_color(status);
    match status {
        SubagentStatus::Queued => icons::status_queued(color).into_element(),
        SubagentStatus::Running => icons::status_running(color).into_element(),
        SubagentStatus::Finished => icons::check(color).into_element(),
        SubagentStatus::Failed => icons::close_x(color).into_element(),
        SubagentStatus::Stopped => icons::stop_square(color).into_element(),
    }
}

/// A labelled block of a subagent's card: its task, or its report.
fn subagent_section(title: &'static str, body: String) -> impl IntoElement {
    view()
        .gap(px(4.0))
        .child(
            text(title)
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_muted()),
        )
        .child(
            text(body)
                .selectable(true)
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
}

/// A subagent the step's agent started (BRUK-113), where its start call was: folded, it names the
/// subagent, says how it stands and what it took, and quotes its task; open, it shows the whole
/// task, what the subagent did, and its report.
fn subagent_card(
    (step_index, entry_idx): (usize, usize),
    run: &StepSubagentRun,
    toggled_cards: &BTreeSet<CardKey>,
    toggled_tool_cards: Signal<BTreeSet<CardKey>>,
) -> impl IntoElement {
    let key = (step_index, entry_idx, 0);
    let open = toggled_cards.contains(&key);
    let card_id = format!("wf-subagent-{step_index}-{entry_idx}");
    let label = run.label();
    let first_line = run
        .task
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();

    let header = button()
        .test_id(&card_id)
        .accessibility_label(format!("Subagent {label}"))
        .on_press(move || toggle_card(toggled_tool_cards, key))
        .gap(px(4.0))
        .px(px(12.0))
        .py(px(9.0))
        .hover(|s| s.bg(palette::card_inset_bg()))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(7.5))
                        .child(if open {
                            icons::chevron_down(palette::text_muted()).into_element()
                        } else {
                            icons::chevron_right(palette::text_muted()).into_element()
                        })
                        .child(subagent_status_icon(run.status))
                        .child(
                            text("Subagent")
                                .text_size(px(12.5))
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            text(label.clone())
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    view()
                        .test_id(&format!("wf-subagent-status-{}", run.child_id))
                        .flex_shrink_0()
                        .child(
                            text(run.status_line())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(subagent_status_color(run.status)),
                        ),
                ),
        )
        .child(
            text(first_line)
                .truncate()
                .pl(px(42.0))
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );

    let mut card = view()
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(header);

    if open {
        let mut body = view()
            .test_id(&format!("{card_id}-details"))
            .border_t_1()
            .border_color(palette::divider_color())
            .bg(palette::card_inset_bg())
            .px(px(14.0))
            .py(px(11.0))
            .gap(px(10.0))
            .child(subagent_section("Task", run.task.clone()));
        for (nested_idx, entry) in run.entries.iter().enumerate() {
            match entry {
                StepTranscriptEntry::AgentTurn { body: said, .. } => {
                    body = body.child(
                        text(said.clone())
                            .selectable(true)
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    );
                }
                StepTranscriptEntry::ToolCall {
                    verb,
                    target,
                    status_text,
                    status_tone,
                    output_lines,
                    expanded,
                } => {
                    let key = (step_index, entry_idx, nested_idx + 1);
                    let is_expanded = *expanded ^ toggled_cards.contains(&key);
                    body = body.child(tool_call_card(
                        format!("{card_id}-tool-{nested_idx}"),
                        key,
                        verb,
                        target,
                        status_text,
                        *status_tone,
                        output_lines,
                        is_expanded,
                        toggled_tool_cards,
                    ));
                }
                StepTranscriptEntry::Notice { message } => {
                    body = body.child(
                        view()
                            .flex_row()
                            .items_start()
                            .gap(px(6.0))
                            .child(
                                text("Note")
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::warning_text()),
                            )
                            .child(
                                text(message.clone())
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.0))
                                    .text_color(palette::text_primary()),
                            ),
                    );
                }
                // A subagent has no subagents, steering or banners of its own.
                _ => {}
            }
        }
        if run.status.is_over() {
            body = body.child(
                view()
                    .test_id(&format!("{card_id}-report"))
                    .child(subagent_section("Report", run.report.clone())),
            );
        } else if run.entries.is_empty() {
            body = body.child(
                text(if run.status == SubagentStatus::Queued {
                    "Waiting for another subagent to finish\u{2026}"
                } else {
                    "Working\u{2026}"
                })
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
            );
        }
        card = card.child(body);
    }
    card
}

/// A wait of the step's agent for its subagents (BRUK-113): the reports it got and the subagents
/// still to come.
fn subagent_wait_card(
    step_index: usize,
    entry_idx: usize,
    wait: &SubagentWait,
) -> impl IntoElement {
    let mut lines = view().gap(px(2.0)).pl(px(20.0));
    for line in wait.lines() {
        lines = lines.child(
            text(line)
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    view()
        .test_id(&format!("wf-subagent-wait-{step_index}-{entry_idx}"))
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::divider_color())
        .gap(px(4.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.5))
                .child(icons::clock_progress(13.0, palette::text_muted()))
                .child(
                    text("Waited for subagents")
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    text(wait.headline())
                        .flex_1()
                        .min_w(px(0.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(lines)
}

/// A line of a tool's output: its badge (`ERR`, `New`), its text, and what follows it, muted
/// (`+12 −0`). The text wraps beside the badge and the suffix, which stay whole, level with its
/// first line (BRUK-232).
fn terminal_output_row(line: &TerminalLine) -> impl IntoElement {
    let mut row = view().flex_row().items_start().gap(px(10.0));

    if let Some(badge) = &line.badge {
        let color = match line.badge_tone {
            TerminalBadgeTone::Pass => palette::success_text(),
            TerminalBadgeTone::Runs => palette::text_secondary(),
            TerminalBadgeTone::Fail => palette::destructive_text(),
            TerminalBadgeTone::Info => palette::link_blue(),
        };
        row = row.child(
            text(badge.clone())
                .w(px(36.0))
                .flex_shrink_0()
                .app_class("font-mono")
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color),
        );
    }

    row = row.child(
        text(line.text.clone())
            .shrink_and_wrap()
            .app_class("font-mono")
            .text_size(px(12.0))
            .text_color(palette::text_primary()),
    );

    if let Some(suffix) = &line.muted_suffix {
        row = row.child(
            text(suffix.clone())
                .flex_shrink_0()
                .app_class("font-mono")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }

    row
}

// --- Diff Tab ---------------------------------------------------------------------------

/// What the Diff tab shows of the run: what it changed, and in which worktree, and what each
/// writing lane of a parallel block changed.
#[derive(Clone, Debug, PartialEq)]
struct RunDiffs {
    diffs: Vec<DiffFileChange>,
    lane_diffs: Vec<factory_workflows::workflow_run::LaneDiff>,
    worktree_name: String,
}

/// The Diff tab, drawn again as what the run changed does, and as files are folded away.
fn diff_tab_view(
    run: Memo<WorkflowRunViewData>,
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    let diffs = computed(move || {
        run.with(|run| RunDiffs {
            diffs: run.diffs.clone(),
            lane_diffs: run.lane_diffs.clone(),
            worktree_name: run.worktree_name.clone(),
        })
    });
    dynamic(move || diffs.with(|run| diff_tab_body(run, collapsed_files)))
}

fn diff_tab_body(run: &RunDiffs, collapsed_files: Signal<BTreeSet<String>>) -> AnyElement {
    let total_add: usize = run.diffs.iter().map(|d| d.additions).sum();
    let total_del: usize = run.diffs.iter().map(|d| d.deletions).sum();
    let collapsed = collapsed_files.get();
    let all_collapsed =
        !run.diffs.is_empty() && run.diffs.iter().all(|f| collapsed.contains(&f.path));
    let all_paths: Vec<String> = run.diffs.iter().map(|f| f.path.clone()).collect();

    let mut right_meta = view()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(8.0))
        .child(
            text(format!("+{total_add}"))
                .app_class("font-mono")
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::diff_add_text()),
        )
        .child(
            text(format!("−{total_del}"))
                .app_class("font-mono")
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::diff_del_text()),
        );

    if !run.diffs.is_empty() {
        let toggle_label = if all_collapsed {
            "Expand all"
        } else {
            "Collapse all"
        };
        right_meta = right_meta.child(
            button()
                .test_id("wf-run-diff-toggle-all")
                .accessibility_label(toggle_label)
                .on_press(move || {
                    collapsed_files.update(|set| {
                        if all_collapsed {
                            for path in &all_paths {
                                set.remove(path);
                            }
                        } else {
                            for path in &all_paths {
                                set.insert(path.clone());
                            }
                        }
                    });
                })
                .px(px(8.0))
                .py(px(3.5))
                .rounded(px(6.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text(toggle_label)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    // A long worktree name wraps the summary beside the totals and Collapse all, which stay whole
    // (BRUK-232).
    let mut list = view().gap(px(12.0)).child(
        view()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                text(format!(
                    "{} files changed in worktree {}",
                    run.diffs.len(),
                    run.worktree_name
                ))
                .shrink_and_wrap()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
            )
            .child(right_meta),
    );

    if run.diffs.is_empty() && run.lane_diffs.is_empty() {
        list = list.child(
            view()
                .p(px(20.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .items_center()
                .child(
                    text("No file changes recorded for this run yet.")
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                ),
        );
    } else {
        for file in &run.diffs {
            let is_collapsed = collapsed.contains(&file.path);
            list = list.child(diff_file_card(file, is_collapsed, collapsed_files));
        }
    }

    // What each writing lane of a parallel block changed in its copy (BRUK-176), kept after the
    // copy has gone.
    for lane in &run.lane_diffs {
        let files = lane.diffs.len();
        list = list.child(
            text(format!(
                "Lane '{}' of '{}' · {files} file{} changed",
                lane.lane,
                lane.block_name,
                if files == 1 { "" } else { "s" }
            ))
            .test_id(&format!("wf-run-diff-lane-{}-{}", lane.block, lane.lane))
            .pt(px(6.0))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_secondary()),
        );
        for file in &lane.diffs {
            let is_collapsed = collapsed.contains(&file.path);
            list = list.child(diff_file_card(file, is_collapsed, collapsed_files));
        }
    }

    list.into_element()
}

fn diff_file_card(
    file: &DiffFileChange,
    collapsed: bool,
    collapsed_files: Signal<BTreeSet<String>>,
) -> impl IntoElement {
    let toggle_path = file.path.clone();
    let mut card = view()
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            button()
                .accessibility_label(format!("Toggle diff for {}", file.path))
                .on_press(move || {
                    collapsed_files.update(|set| {
                        if !set.remove(&toggle_path) {
                            set.insert(toggle_path.clone());
                        }
                    });
                })
                .w_full()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .px(px(12.0))
                .py(px(8.5))
                .bg(palette::card_inset_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                // A long path wraps at its slashes beside the counts, which stay whole
                // (BRUK-232).
                .child(
                    view()
                        .flex_row()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .items_center()
                        .gap(px(6.0))
                        .child(if collapsed {
                            icons::chevron_right(palette::text_muted()).into_element()
                        } else {
                            icons::chevron_down(palette::text_muted()).into_element()
                        })
                        .child(
                            text(file.path.clone())
                                .shrink_and_wrap()
                                .app_class("font-mono")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text(format!("+{}", file.additions))
                                .app_class("font-mono")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::diff_add_text()),
                        )
                        .child(
                            text(format!("−{}", file.deletions))
                                .app_class("font-mono")
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::diff_del_text()),
                        ),
                ),
        );

    if !collapsed {
        let mut lines_col = view().child(
            text(file.hunk_header.clone())
                .px(px(12.0))
                .py(px(3.0))
                .app_class("font-mono")
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );

        for line in &file.lines {
            let (bg, fg) = match line.kind {
                DiffLineKind::Context => (AdaptiveColor::TRANSPARENT, palette::text_secondary()),
                DiffLineKind::Added => (palette::diff_add_bg(), palette::diff_add_text()),
                DiffLineKind::Removed => (palette::diff_del_bg(), palette::diff_del_text()),
            };
            lines_col = lines_col.child(
                view().px(px(12.0)).py(px(2.5)).bg(bg).child(
                    text(line.text.clone())
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(fg),
                ),
            );
        }
        // Each line stays whole, a lockfile's hash or a minified line too, and the lines scroll
        // sideways to the end of one wider than the card (BRUK-232).
        card = card.child(
            view()
                .border_t_1()
                .border_color(palette::divider_color())
                .py(px(6.0))
                .child(mono_block(lines_col)),
        );
    }

    card
}

// --- Docked Steering Composer -----------------------------------------------------------

fn steering_composer_bar(steer_draft: Signal<String>) -> impl IntoElement {
    let submit = move || {
        let draft = steer_draft.get_untracked();
        if store::steer_workflow_run_step(&draft) {
            steer_draft.set(String::new());
        }
    };

    view()
        .px(px(22.0))
        .pt(px(8.0))
        .pb(px(14.0))
        .gap(px(6.0))
        .child(steering_target_picker())
        .child(
            view()
                // Pressing Send leaves the box ready for the next note, as in a chat's composer.
                .focusable(false)
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .pl(px(12.0))
                .pr(px(6.0))
                .py(px(5.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .child(
                    input()
                        .test_id("wf-run-steer-input")
                        .value(move || steer_draft.get())
                        .on_change(move |value: &str| steer_draft.set(value.to_owned()))
                        .on_submit(move |_: &str| submit())
                        .placeholder("Steer this step — e.g. \"skip the e2e suite\"")
                        .flex_1()
                        .py(px(5.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id("wf-run-steer-send")
                        .accessibility_label("Send")
                        .disabled(move || {
                            steer_draft.with(|text| text.trim().is_empty())
                                || store::active_workflow_run_state().is_terminal()
                        })
                        .on_press(submit)
                        .px(px(14.0))
                        .py(px(6.5))
                        .rounded(px(7.0))
                        .bg(palette::nav_active_bg())
                        .active(|s| s.opacity(0.85))
                        .disabled_style(|s| s.opacity(0.5))
                        .child(
                            text("Send")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
}

/// With several steps running at once (BRUK-175), which of them a steering note goes to: the
/// selected one, picked here, marked in place as another is picked. Nothing while one step runs.
fn steering_target_picker() -> impl IntoElement {
    let running = computed(|| {
        store::active_workflow_run()
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status == RunStepStatus::Running)
            .map(|(index, step)| (index, step.title.clone()))
            .collect::<Vec<_>>()
    });
    let selected = computed(store::workflow_run_selected_step);
    let picked = computed(move || {
        let selected = selected.get();
        running.with(|running| running.iter().any(|(index, _)| *index == selected))
    });
    when(
        move || running.with(|running| running.len() >= 2),
        move || {
            view()
                .test_id("wf-run-steer-target")
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    text(move || {
                        if picked.get() {
                            "Steer"
                        } else {
                            "Several steps are running. Steer"
                        }
                    })
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                )
                .child(each(
                    move || running.get(),
                    |(index, _): &(usize, String)| *index,
                    move |target, _| {
                        let (index, title) = target.get_untracked();
                        let is_selected = computed(move || selected.get() == index);
                        button()
                            .test_id(&format!("wf-run-steer-target-{index}"))
                            .accessibility_label(format!("Steer {title}"))
                            .on_press(move || store::select_workflow_run_step(index))
                            .px(px(9.0))
                            .py(px(3.0))
                            .rounded_full()
                            .border_1()
                            .border_color(move || {
                                if is_selected.get() {
                                    palette::link_blue()
                                } else {
                                    palette::border_color()
                                }
                            })
                            .bg(move || {
                                if is_selected.get() {
                                    palette::card_selected_bg()
                                } else {
                                    palette::card_bg()
                                }
                            })
                            .active(|s| s.opacity(0.85))
                            .child(
                                text(title)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_primary()),
                            )
                    },
                ))
        },
    )
    .otherwise(view)
}

// --- Right Step Inspector ---------------------------------------------------------------

fn step_inspector_panel() -> impl IntoElement {
    // The selected step's callout, kept apart so it comes after the modules' panels, which are
    // built once rather than on every event of the run.
    let callout = computed(|| {
        let run = store::active_workflow_run();
        let selected_idx =
            store::workflow_run_selected_step().min(run.steps.len().saturating_sub(1));
        run.steps
            .get(selected_idx)
            .and_then(|step| step.next_callout.clone())
    });
    view()
        .test_id("wf-inspector-panel")
        .w(px(INSPECTOR_WIDTH))
        .flex_shrink_0()
        .border_l_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(
            scroll().flex_1().child(
                view()
                    .p(px(16.0))
                    .gap(px(14.0))
                    .child(dynamic(move || {
                        let run = store::active_workflow_run();
                        let selected_idx = store::workflow_run_selected_step()
                            .min(run.steps.len().saturating_sub(1));
                        let Some(step) = run.steps.get(selected_idx) else {
                            return view().into_element();
                        };

                        view()
                            .gap(px(14.0))
                            // Step heading
                            .child(
                                view()
                                    .gap(px(3.0))
                                    .child(
                                        text(format!("Step {}", step.number))
                                            .text_size(px(11.5))
                                            .text_color(palette::text_muted()),
                                    )
                                    .child(
                                        text(step.title.clone())
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette::text_primary()),
                                    ),
                            )
                            // Agent section
                            .child(inspector_agent_section(step))
                            // Git section
                            .child(inspector_git_section(step))
                            // Progress section
                            .child(inspector_progress_section(step))
                            // The subagents the step's agent started (BRUK-113)
                            .child(inspector_subagents_section(step))
                            // Inputs section
                            .child(inspector_inputs_section(step))
                            // Outputs section
                            .child(inspector_outputs_section(step))
                            // What the run has used and cost
                            .child(run_usage_card(&run))
                            .into_element()
                    }))
                    // The modules' panels for the step's kind (`inspector.panel`)
                    .child(module_inspector_panels())
                    .child(when(
                        move || callout.get().is_some(),
                        move || {
                            dynamic(move || match callout.get() {
                                Some((title, body)) => {
                                    next_callout_card(&title, &body).into_element()
                                }
                                None => view().into_element(),
                            })
                        },
                    )),
            ),
        )
}

fn inspector_agent_section(step: &RunStepDetail) -> impl IntoElement {
    let agent_value = match &step.agent.agent_scope {
        Some(scope) => format!("{} · {}", step.agent.agent_name, scope),
        None => step.agent.agent_name.clone(),
    };

    view()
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
        ))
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

fn inspector_git_section(step: &RunStepDetail) -> impl IntoElement {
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

fn inspector_progress_section(step: &RunStepDetail) -> impl IntoElement {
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

/// Each subagent the step's agent started (BRUK-113), with how it stands, how long it ran, and
/// what it used and cost. The step's totals above include them.
fn inspector_subagents_section(step: &RunStepDetail) -> AnyElement {
    let runs: Vec<&StepSubagentRun> = step.subagents().collect();
    if runs.is_empty() {
        return view().into_element();
    }
    let mut col = view()
        .test_id("wf-inspector-subagents")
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
                    text(format!("Subagents \u{b7} {}", runs.len()))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );
    for run in runs {
        let usage = run.usage_label();
        col = col.child(
            view()
                .test_id(&format!("wf-inspector-subagent-{}", run.child_id))
                .gap(px(2.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            text(run.label())
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(run.status.label())
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(subagent_status_color(run.status)),
                        ),
                )
                .child(
                    text(if usage.is_empty() {
                        "\u{2014}".to_owned()
                    } else {
                        usage
                    })
                    .tabular_nums()
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                ),
        );
    }
    col.into_element()
}

fn inspector_inputs_section(step: &RunStepDetail) -> impl IntoElement {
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

fn inspector_outputs_section(step: &RunStepDetail) -> impl IntoElement {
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
fn run_usage_card(run: &WorkflowRunViewData) -> impl IntoElement {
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

fn next_callout_card(title: &str, body: &str) -> impl IntoElement {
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
fn inspector_kv_row(label: &'static str, value: String, monospace: bool) -> impl IntoElement {
    let row = label_value_row(label, text(value));
    if monospace { row.mono() } else { row }
}

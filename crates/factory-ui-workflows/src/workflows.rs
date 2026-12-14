//! Project Workflows overview view: filter/sort toolbar, workflows table with 10-run outcome
//! strip, starter template cards, inline create/import drawers, and right-hand workflow inspector
//! matching `12 Workflows.png`.

use factory_ui_common::controls::{button, focus_ring, input, segment, select};
use factory_workflows::{
    ProjectWorkflowsOverview, RecentRunStatus, RunOutcomeDot, UnloadedDefinition, WorkflowNowTone,
    WorkflowOverviewEntry, WorkflowRecentRun, WorkflowStepGroup, WorkflowStepPreview,
    WorkflowTemplateKind, WorkflowsFilter, WorkflowsSort,
};
use nsh_base::{SelectItem, SelectValue};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_common::{
    held_back::{held_back_banner, held_back_pill, notice_banner, state_pill},
    run_form::run_form_card,
};
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row},
    palette,
};

const INSPECTOR_WIDTH: f32 = 300.0;
/// The least the table's Workflow column keeps in a narrow window: it takes the room the other
/// columns leave it, and past this least width they give up room instead (BRUK-235).
const WORKFLOW_COLUMN_MIN_WIDTH: f32 = 120.0;
/// The table's Inputs column, as wide as this while its row has room.
const INPUTS_COLUMN_WIDTH: f32 = 152.0;
/// The least the Inputs column keeps in a narrow window, cutting its lines with an ellipsis.
const INPUTS_COLUMN_MIN_WIDTH: f32 = 96.0;
/// The table's Last 10 runs column, as wide as this while its row has room.
const RUNS_COLUMN_WIDTH: f32 = 178.0;
/// The width and height of a square in a workflow's last ten runs.
const RUN_SQUARE_SIZE: f32 = 14.0;
/// The room between two squares of a workflow's last ten runs.
const RUN_SQUARE_GAP: f32 = 2.5;
/// The least the Last 10 runs column keeps in a narrow window: room for its ten squares.
const RUNS_COLUMN_MIN_WIDTH: f32 = 10.0 * RUN_SQUARE_SIZE + 9.0 * RUN_SQUARE_GAP;
/// The table's Now column, as wide as this while its row has room.
const NOW_COLUMN_WIDTH: f32 = 142.0;
/// The least the Now column keeps in a narrow window, wrapping what it says there.
const NOW_COLUMN_MIN_WIDTH: f32 = 88.0;
/// The least a step's number and name keep in the inspector's step list beside a long actor, such
/// as a shell command or an agent's id, which is cut with an ellipsis instead (BRUK-235).
const STEP_NAME_MIN_WIDTH: f32 = 120.0;

/// Header bar controls shown on the right when `ActiveView::Workflows` is active.
pub fn workflows_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Workflow actions")
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            view()
                .h(px(30.0))
                .w(px(210.0))
                .px(px(9.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .flex_row()
                .items_center()
                .gap(px(6.5))
                .child(icons::search(palette::text_muted()))
                .child(
                    input("Filter workflows")
                        .test_id("wfo-header-filter")
                        .value(store::workflows_search)
                        .on_change(|next: &str| store::set_workflows_search(next))
                        .placeholder("Filter workflows")
                        .flex_1()
                        .min_w(px(0.0))
                        .bg(AdaptiveColor::TRANSPARENT)
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(when(
            || !store::demo_mode(),
            || {
                button()
                    .test_id("wfo-header-reload")
                    .accessibility_label("Reload .agents/bruk")
                    .on_press(store::reload_active_project_catalog)
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .active(|s| s.opacity(0.8))
                    .child(
                        text("Reload")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    )
            },
        ))
        .child(when(
            factory_flags::workflow_overview_actions,
            header_import_button,
        ))
        .child(
            button()
                .test_id("wfo-header-new")
                .accessibility_label("New Workflow")
                .on_press(|| {
                    let open = store::workflows_new_drawer_open();
                    store::set_workflows_new_drawer_open(!open);
                })
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .bg(palette::nav_active_bg())
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .active(|s| s.opacity(0.85))
                .child(icons::plus(palette::nav_active_fg()))
                .child(
                    text("New Workflow")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
}

/// Imports only add to the overview kept in memory so far, so the button sits behind the
/// `workflow-overview-actions` build flag.
fn header_import_button() -> impl IntoElement {
    button()
        .test_id("wfo-header-import")
        .accessibility_label("Import...")
        .on_press(|| {
            let open = store::workflows_import_drawer_open();
            store::set_workflows_import_drawer_open(!open);
        })
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text("Import...")
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

/// Main Workflows overview split canvas (table & templates on left, workflow inspector on right).
pub fn workflows_view() -> impl IntoElement {
    let new_name = signal(String::new());
    let new_desc = signal(String::new());
    let new_is_draft = signal(true);
    let import_path = signal("canary-deploy.bruk-workflow".to_owned());

    let edit_name = signal(String::new());
    let edit_desc = signal(String::new());
    let edit_is_draft = signal(false);

    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex_row()
        .bg(palette::canvas_bg())
        .child(
            scroll().flex_1().min_w(px(0.0)).child(
                // Keep the controls mounted when filtering redraws the table.
                view()
                    .flex_1()
                    .p(px(18.0))
                    .gap(px(14.0))
                    .child(dynamic(|| {
                        let unloaded = store::active_project_unloaded_definitions();
                        (!unloaded.is_empty()).then(|| unloaded_banner(&unloaded))
                    }))
                    .child(filter_and_sort_bar())
                    .child(dynamic(move || {
                        let overview = store::active_workflows_overview();
                        let filter = store::workflows_filter();
                        let sort = store::workflows_sort();
                        let search = store::workflows_search();
                        let rows = overview.filtered_and_sorted(filter, sort, &search);
                        let selected_id = store::selected_workflow_overview_id()
                            .filter(|id| overview.workflow(id).is_some())
                            .or_else(|| rows.first().map(|w| w.id.clone()))
                            .or_else(|| overview.default_selected_id());
                        let new_open = store::workflows_new_drawer_open();
                        let import_open = store::workflows_import_drawer_open();
                        let mut body = view().gap(px(14.0));

                        if new_open {
                            body =
                                body.child(new_workflow_drawer(new_name, new_desc, new_is_draft));
                        }

                        if import_open && factory_flags::workflow_overview_actions() {
                            body = body.child(import_workflow_drawer(import_path));
                        }

                        let total_workflows = overview.workflows.len();
                        body = body.child(workflows_table_card(
                            &rows,
                            total_workflows,
                            selected_id.as_deref(),
                        ));
                        if total_workflows > 0 {
                            body = body.child(run_outcome_legend());
                        }
                        body = body.child(templates_section());

                        body
                    })),
            ),
        )
        .child(when(store::workflows_inspector_visible, move || {
            inspector_panel(edit_name, edit_desc, edit_is_draft)
        }))
}

/// Names each of the project's definitions that didn't load, and why (BRUK-142): they're left out
/// of the catalog, so nothing else on the page shows them.
fn unloaded_banner(unloaded: &[UnloadedDefinition]) -> impl IntoElement + use<> {
    let mut banner = view()
        .test_id("wfo-unloaded-banner")
        .gap(px(7.0))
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
                    text("Didn't load")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_warning_text()),
                ),
        )
        .child(
            text("Bruk left these out of the project's catalog. Fix them, then press Reload.")
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        );
    for (index, item) in unloaded.iter().enumerate() {
        banner = banner.child(
            view()
                .gap(px(2.0))
                .child(
                    text(item.label())
                        .test_id(&format!("wfo-unloaded-{index}"))
                        .selectable(true)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(item.reason.clone())
                        .test_id(&format!("wfo-unloaded-{index}-reason"))
                        .selectable(true)
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                ),
        );
    }
    banner
}

// --- Filter & Sort Bar ------------------------------------------------------------------

fn filter_and_sort_bar() -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(filter_segmented_control())
        .child(sort_dropdown())
}

fn filter_segmented_control() -> impl IntoElement {
    let mut track = nsh_base::toggle_group()
        .axis(nsh_core::geometry::Axis::Horizontal)
        .flex_row()
        .items_center()
        .h(px(30.0))
        .p(px(2.5))
        .rounded(px(8.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0));

    for filter in WorkflowsFilter::ALL {
        track = track.child(filter_segment(*filter));
    }
    track
}

fn filter_segment(filter: WorkflowsFilter) -> impl IntoElement {
    let is_active = move || store::workflows_filter() == filter;

    segment(filter.label(), is_active)
        .test_id(filter.test_id())
        .accessibility_label(filter.label())
        .on_change(move |_: &bool| store::set_workflows_filter(filter))
}

fn sort_dropdown() -> impl IntoElement {
    let trigger = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .h(px(28.0))
        .min_w(px(92.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || store::workflows_sort().label())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            text("Sort by")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            select()
                .test_id("wfo-sort-select")
                .accessibility_label("Sort workflows")
                .items(|| {
                    WorkflowsSort::ALL
                        .iter()
                        .map(|s| SelectItem::new(s.value(), s.label()))
                        .collect::<Vec<_>>()
                })
                .value(|| SelectValue::from(store::workflows_sort().value()))
                .on_change(|value: &Option<SharedString>| {
                    if let Some(raw) = value.as_deref() {
                        store::set_workflows_sort(WorkflowsSort::from_value(raw));
                    }
                })
                .cover(false)
                .placement(Placement::Bottom)
                .align(Align::End)
                .offset(px(4.0))
                .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
                .item_class(
                    "px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium",
                )
                .trigger(trigger),
        )
}

// --- Inline Create & Import Drawers -----------------------------------------------------

fn new_workflow_drawer(
    name: Signal<String>,
    desc: Signal<String>,
    is_draft: Signal<bool>,
) -> impl IntoElement {
    let submit = move || {
        let n = name.get_untracked();
        let d = desc.get_untracked();
        let draft = is_draft.get_untracked();
        if store::create_overview_workflow(&n, &d, draft) {
            name.set(String::new());
            desc.set(String::new());
            is_draft.set(true);
        }
    };

    view()
        .p(px(14.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::card_selected_border())
        .bg(palette::card_bg())
        .gap(px(10.0))
        .child(
            text("Create a new workflow")
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .flex_row()
                .gap(px(10.0))
                .child(labeled_input(
                    "wfo-new-name",
                    "Workflow name",
                    "e.g. Nightly smoke tests",
                    name,
                ))
                .child(labeled_input(
                    "wfo-new-desc",
                    "Short description",
                    "What this workflow automates",
                    desc,
                )),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    button()
                        .test_id("wfo-new-draft-toggle")
                        .on_press(move || is_draft.set(!is_draft.get_untracked()))
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(6.5))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::subtle_surface_bg())
                        .child(
                            text(move || {
                                if is_draft.get() {
                                    "Status: Draft"
                                } else {
                                    "Status: Published"
                                }
                            })
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_secondary()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            button()
                                .on_press(|| store::set_workflows_new_drawer_open(false))
                                .px(px(11.0))
                                .py(px(5.5))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .child(
                                    text("Cancel")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(
                            button()
                                .test_id("wfo-new-submit")
                                .accessibility_label("Create Workflow")
                                .on_press(submit)
                                .px(px(12.0))
                                .py(px(5.5))
                                .rounded(px(7.0))
                                .bg(palette::nav_active_bg())
                                .active(|s| s.opacity(0.85))
                                .child(
                                    text("Create Workflow")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::nav_active_fg()),
                                ),
                        ),
                ),
        )
}

fn import_workflow_drawer(import_path: Signal<String>) -> impl IntoElement {
    let submit = move || {
        let path = import_path.get_untracked();
        if store::import_overview_workflow(&path) {
            import_path.set("canary-deploy.bruk-workflow".to_owned());
        }
    };

    view()
        .p(px(14.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::card_selected_border())
        .bg(palette::card_bg())
        .gap(px(10.0))
        .child(
            text("Import workflow from file")
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(labeled_input(
            "wfo-import-path",
            "Workflow file (.bruk-workflow)",
            "path/to/workflow.bruk-workflow",
            import_path,
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    button()
                        .on_press(|| store::set_workflows_import_drawer_open(false))
                        .px(px(11.0))
                        .py(px(5.5))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text("Cancel")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    button()
                        .test_id("wfo-import-submit")
                        .accessibility_label("Import Workflow")
                        .on_press(submit)
                        .px(px(12.0))
                        .py(px(5.5))
                        .rounded(px(7.0))
                        .bg(palette::nav_active_bg())
                        .active(|s| s.opacity(0.85))
                        .child(
                            text("Import Workflow")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
}

fn labeled_input(
    test_id: &'static str,
    label: &'static str,
    placeholder: &'static str,
    value: Signal<String>,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(4.0))
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        )
        .child(
            input(label)
                .test_id(test_id)
                .value(move || value.get())
                .on_change(move |next: &str| value.set(next.to_owned()))
                .placeholder(placeholder)
                .px(px(9.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::control_bg())
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        )
}

// --- Workflows Table Card ---------------------------------------------------------------

fn workflows_table_card(
    rows: &[WorkflowOverviewEntry],
    total_workflows: usize,
    selected_id: Option<&str>,
) -> impl IntoElement {
    let mut table = view()
        .test_id("wfo-table")
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(table_header_row());

    if rows.is_empty() {
        table = table.child(empty_table_state(total_workflows == 0));
    } else {
        for (idx, workflow) in rows.iter().enumerate() {
            let is_selected = selected_id == Some(workflow.id.as_str());
            let is_last = idx + 1 == rows.len();
            table = table.child(workflow_table_row(workflow, is_selected, is_last));
        }
    }

    table
}

fn table_header_row() -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(9.5))
        .bg(palette::card_inset_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .child(
            text("Workflow")
                .test_id("wfo-table-workflow")
                .flex_1()
                .min_w(px(WORKFLOW_COLUMN_MIN_WIDTH))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        )
        .child(
            table_column(INPUTS_COLUMN_WIDTH, INPUTS_COLUMN_MIN_WIDTH)
                .test_id("wfo-table-inputs")
                .child(column_heading("Inputs")),
        )
        .child(
            table_column(RUNS_COLUMN_WIDTH, RUNS_COLUMN_MIN_WIDTH)
                .test_id("wfo-table-runs")
                .child(column_heading("Last 10 runs")),
        )
        .child(
            table_column(NOW_COLUMN_WIDTH, NOW_COLUMN_MIN_WIDTH)
                .test_id("wfo-table-now")
                .child(column_heading("Now")),
        )
}

/// A heading of the table's columns.
fn column_heading(label: &'static str) -> Text {
    text(label)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_muted())
}

/// One of the table's Inputs, Last 10 runs and Now columns, in its heading and each row: `width`
/// wide while the row has room, and in a narrower window giving up room down to `min_width`, so
/// every column stays in the table (BRUK-235).
fn table_column(width: f32, min_width: f32) -> View {
    view()
        .basis(px(width))
        .flex_shrink(1.0)
        .min_w(px(min_width))
}

fn empty_table_state(no_workflows_yet: bool) -> impl IntoElement {
    if no_workflows_yet {
        return view()
            .test_id("wfo-empty-state")
            .py(px(36.0))
            .px(px(20.0))
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                text("No workflows yet")
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            )
            .child(
                text(if factory_flags::workflow_overview_actions() {
                    "Create a workflow from scratch, import a .bruk-workflow file, or start from a template below."
                } else {
                    "Create a workflow from scratch, or start from a template below."
                })
                .text_center()
                .w(px(420.0))
                .text_size(px(12.5))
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
                            .test_id("wfo-empty-new")
                            .on_press(|| store::set_workflows_new_drawer_open(true))
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(palette::nav_active_bg())
                            .active(|s| s.opacity(0.85))
                            .child(
                                text("New Workflow")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::nav_active_fg()),
                            ),
                    )
                    .child(when(factory_flags::workflow_overview_actions, || {
                        button()
                            .on_press(|| store::set_workflows_import_drawer_open(true))
                            .px(px(11.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::control_bg())
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(
                                text("Import...")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_primary()),
                            )
                    })),
            )
            .into_element();
    }

    view()
        .py(px(28.0))
        .px(px(16.0))
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(
            text("No workflows match the current filter")
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            button()
                .test_id("wfo-reset-filters")
                .on_press(store::reset_workflows_filters)
                .px(px(11.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Reset filters")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .into_element()
}

fn workflow_table_row(
    workflow: &WorkflowOverviewEntry,
    is_selected: bool,
    is_last: bool,
) -> impl IntoElement {
    let row_id = workflow.id.clone();
    let row_test_id = format!("wfo-row-{}", workflow.id);
    let name_for_a11y = workflow.name.clone();

    // Mark issues and pull requests with the work queue's icon. A long name that has no
    // place to break, is cut with an ellipsis (BRUK-235).
    let mut inputs_col = table_column(INPUTS_COLUMN_WIDTH, INPUTS_COLUMN_MIN_WIDTH)
        .test_id(&format!("{row_test_id}-inputs"))
        .gap(px(3.5));
    let mut work_lines = workflow
        .inputs
        .iter()
        .map(|input| input.work_kind.is_some());
    for line in workflow.input_lines() {
        let icon_el: AnyElement = if work_lines.next().unwrap_or(false) {
            icons::work_queue(palette::text_muted()).into_element()
        } else {
            icons::play_filled(palette::text_muted()).into_element()
        };
        inputs_col = inputs_col.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.5))
                .child(icon_el)
                .child(
                    text(line)
                        .shrink_and_truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    let mut dots_row = view().flex_row().items_center().gap(px(RUN_SQUARE_GAP));
    for dot in &workflow.last_ten_runs {
        dots_row = dots_row.child(run_outcome_square(*dot));
    }

    let now_color = match workflow.now_tone {
        WorkflowNowTone::Warning => palette::workflow_now_amber(),
        WorkflowNowTone::Running => palette::link_blue(),
        WorkflowNowTone::Muted => palette::text_muted(),
    };
    let now_weight = match workflow.now_tone {
        WorkflowNowTone::Warning | WorkflowNowTone::Running => FontWeight::SEMIBOLD,
        WorkflowNowTone::Muted => FontWeight::MEDIUM,
    };

    // A name too long for its column is cut with an ellipsis, and badges that don't fit beside it
    // go on to the next line, whole (BRUK-235).
    let mut title_row = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(7.0))
        .gap_y(px(4.0))
        .child(
            text(workflow.name.clone())
                .shrink_and_truncate()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if let Some(badge) = workflow.origin_badge() {
        title_row = title_row.child(
            view()
                .test_id(&format!("{row_test_id}-origin"))
                .flex_shrink_0()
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
    if workflow.is_draft {
        title_row = title_row.child(
            view()
                .flex_shrink_0()
                .px(px(5.5))
                .py(px(1.0))
                .rounded(px(4.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    text("Draft")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                ),
        );
    }
    // Switched off, it starts no run; held back from new runs (BRUK-106), it says so in the
    // words a held run uses.
    if store::workflow_switched_off(&workflow.id) {
        title_row = title_row.child(state_pill(&format!("{row_test_id}-off"), "Off"));
    }
    if let Some(hold) = store::workflow_hold(&workflow.id) {
        title_row = title_row.child(held_back_pill(&format!("{row_test_id}-held"), &hold));
    }

    let mut inner = view()
        .flex_row()
        .items_start()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(11.5))
        .bg(if is_selected {
            palette::card_selected_bg()
        } else {
            AdaptiveColor::TRANSPARENT
        })
        // Every column stays in the row: in a narrow window the Workflow column keeps its least
        // width and the others give up room (BRUK-235).
        .child(
            view()
                .test_id(&format!("{row_test_id}-workflow"))
                .flex_1()
                .min_w(px(WORKFLOW_COLUMN_MIN_WIDTH))
                .gap(px(3.0))
                .child(title_row)
                .child(
                    text(workflow.description.clone())
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(inputs_col)
        .child(
            table_column(RUNS_COLUMN_WIDTH, RUNS_COLUMN_MIN_WIDTH)
                .test_id(&format!("{row_test_id}-runs"))
                .gap(px(5.0))
                .child(dots_row)
                .child(
                    text(workflow.last_run_caption.clone())
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            table_column(NOW_COLUMN_WIDTH, NOW_COLUMN_MIN_WIDTH)
                .test_id(&format!("{row_test_id}-now"))
                .pt(px(1.0))
                .child(
                    text(workflow.now_label.clone())
                        .text_size(px(12.0))
                        .font_weight(now_weight)
                        .text_color(now_color),
                ),
        );

    if !is_last {
        inner = inner.border_b_1().border_color(palette::divider_color());
    }

    button()
        .test_id(&row_test_id)
        .accessibility_label(format!("Select workflow {name_for_a11y}"))
        .selected(is_selected)
        .on_press(move || store::select_workflow_overview(&row_id))
        .hover(move |s| {
            if is_selected {
                s
            } else {
                s.bg(palette::subtle_surface_bg())
            }
        })
        .active(|s| s.opacity(0.92))
        .child(inner)
}

fn run_outcome_square(outcome: RunOutcomeDot) -> impl IntoElement {
    let base = view()
        .w(px(RUN_SQUARE_SIZE))
        .h(px(RUN_SQUARE_SIZE))
        .rounded(px(3.5))
        .flex_shrink_0()
        .items_center()
        .justify_center();

    match outcome {
        RunOutcomeDot::Succeeded => base
            .bg(palette::run_dot_success_bg())
            .child(icons::run_dot_check(palette::nav_active_fg())),
        RunOutcomeDot::FailedOrStopped => base
            .bg(palette::card_bg())
            .border_1()
            .border_color(palette::run_dot_failed_border())
            .child(icons::run_dot_cross(palette::run_dot_failed_border())),
        RunOutcomeDot::RunningOrWaiting => base
            .bg(palette::run_dot_running_bg())
            .child(icons::run_dot_ellipsis(palette::nav_active_fg())),
        RunOutcomeDot::NoneYet => base
            .bg(palette::card_bg())
            .border_1()
            .border_color(palette::run_dot_empty_border()),
    }
}

// --- Legend & Templates -----------------------------------------------------------------

fn run_outcome_legend() -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(16.0))
        .px(px(2.0))
        .child(legend_item(RunOutcomeDot::Succeeded, "Succeeded"))
        .child(legend_item(
            RunOutcomeDot::FailedOrStopped,
            "Failed or stopped",
        ))
        .child(legend_item(
            RunOutcomeDot::RunningOrWaiting,
            "Running or waiting",
        ))
        .child(legend_item(RunOutcomeDot::NoneYet, "No run yet"))
}

fn legend_item(dot: RunOutcomeDot, label: &'static str) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(run_outcome_square(dot))
        .child(
            text(label)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn templates_section() -> impl IntoElement {
    view()
        .mt(px(4.0))
        .gap(px(8.0))
        .child(
            text("Start from a template")
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_secondary()),
        )
        .child(
            view()
                .flex_row()
                .gap(px(10.0))
                .child(template_card(WorkflowTemplateKind::Blank))
                .child(template_card(WorkflowTemplateKind::FixAnIssue))
                .child(template_card(WorkflowTemplateKind::ReviewPullRequest))
                .child(when(
                    factory_flags::workflow_overview_actions,
                    import_template_card,
                )),
        )
}

fn template_card(template: WorkflowTemplateKind) -> impl IntoElement {
    button()
        .test_id(template.test_id())
        .accessibility_label(template.title())
        .on_press(move || store::create_workflow_from_template(template))
        .flex_1()
        .min_w(px(0.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .gap(px(3.0))
                .child(
                    text(template.title())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(template.subtitle())
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
}

fn import_template_card() -> impl IntoElement {
    button()
        .test_id("wfo-template-import")
        .accessibility_label("Import from file...")
        .on_press(|| store::set_workflows_import_drawer_open(true))
        .flex_1()
        .min_w(px(0.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .gap(px(3.0))
                .child(
                    text("Import from file...")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("A .bruk-workflow file")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
}

// --- Right-Hand Workflow Inspector ------------------------------------------------------

fn inspector_panel(
    edit_name: Signal<String>,
    edit_desc: Signal<String>,
    edit_is_draft: Signal<bool>,
) -> impl IntoElement {
    view()
        .test_id("wfo-inspector")
        .w(px(INSPECTOR_WIDTH))
        .flex_shrink_0()
        .bg(palette::card_bg())
        .border_l_1()
        .border_color(palette::border_color())
        .child(scroll().flex_1().child(dynamic(move || {
            let overview = store::active_workflows_overview();
            let selected = resolve_selected_workflow(&overview);
            let editing = store::workflows_editing_selected();
            let run_open = store::workflows_run_open();

            let Some(workflow) = selected else {
                return view().p(px(18.0)).child(
                    text("Select a workflow to inspect its steps and recent runs.")
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                );
            };

            let mut panel = view()
                .p(px(16.0))
                .gap(px(14.0))
                .child(inspector_header(&workflow, run_open));

            if editing && factory_flags::workflow_overview_actions() {
                panel = panel.child(inspector_edit_card(
                    &workflow.id,
                    edit_name,
                    edit_desc,
                    edit_is_draft,
                ));
            }

            if run_open {
                let blocked = store::workflow_switched_off(&workflow.id)
                    || store::workflow_hold(&workflow.id).is_some();
                panel = panel.child(run_form_card(
                    "wfo",
                    &workflow.id,
                    &workflow.name,
                    blocked,
                    store::close_workflows_run_form,
                ));
            }

            panel = panel
                .child(inspector_steps_section(&workflow))
                .child(inspector_metadata_section(&workflow))
                .child(inspector_recent_runs_section(&workflow));

            panel
        })))
}

fn resolve_selected_workflow(overview: &ProjectWorkflowsOverview) -> Option<WorkflowOverviewEntry> {
    store::selected_workflow_overview_id()
        .and_then(|id| overview.workflow(&id).cloned())
        .or_else(|| overview.workflows.first().cloned())
}

fn inspector_header(workflow: &WorkflowOverviewEntry, run_open: bool) -> impl IntoElement {
    let wf_id_for_editor = workflow.id.clone();
    let wf_id_for_run = workflow.id.clone();
    // A workflow switched off, or held back from new runs (BRUK-106), says why, and Run… waits
    // until it can run.
    let off = store::workflow_switched_off_message(&workflow.id);
    let hold = store::workflow_hold(&workflow.id);
    let held = hold.is_some() || off.is_some();

    // A name too long for the inspector wraps onto more lines, and the origin badge goes on to
    // the next line when it doesn't fit beside the name, whole (BRUK-235).
    let mut header_title = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(7.0))
        .gap_y(px(4.0))
        .child(
            text(workflow.name.clone())
                .shrink_and_wrap()
                .text_size(px(15.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    if let Some(badge) = workflow.origin_badge() {
        header_title = header_title.child(
            view()
                .test_id("wfo-inspector-origin")
                .flex_shrink_0()
                .px(px(6.5))
                .py(px(1.5))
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

    view()
        .gap(px(4.0))
        .child(header_title)
        .child(
            text(workflow.description.clone())
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            nsh_base::toolbar()
                .accessibility_label("Selected workflow actions")
                .mt(px(8.0))
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .child(
                    button()
                        .test_id("wfo-inspector-edit")
                        .accessibility_label("Edit")
                        .on_press(move || {
                            store::open_workflow_editor_from_overview(&wf_id_for_editor);
                        })
                        .h(px(29.0))
                        .px(px(12.0))
                        .rounded(px(7.0))
                        .bg(palette::nav_active_bg())
                        .flex_row()
                        .items_center()
                        .gap(px(5.5))
                        .active(|s| s.opacity(0.85))
                        .child(icons::pencil(palette::nav_active_fg()))
                        .child(
                            text("Edit")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                )
                .child(
                    button()
                        .test_id("wfo-inspector-run")
                        .accessibility_label("Run…")
                        .disabled(held)
                        .disabled_style(|s| s.opacity(0.45))
                        .on_press(move || {
                            if run_open {
                                store::close_workflows_run_form();
                            } else {
                                store::open_workflows_run_form(&wf_id_for_run);
                            }
                        })
                        .h(px(29.0))
                        .px(px(11.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Run…")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(inspector_more_menu(workflow)),
        )
        .child(off.map_or_else(
            || view().into_element(),
            |message| {
                view()
                    .mt(px(10.0))
                    .child(notice_banner("wfo-off-banner", "Off", message))
                    .into_element()
            },
        ))
        .child(hold.map_or_else(
            || view().into_element(),
            |hold| {
                view()
                    .mt(px(10.0))
                    .child(held_back_banner("wfo", &hold, None))
                    .into_element()
            },
        ))
        // A step only a branch's case runs that can't run now doesn't hold the workflow back,
        // but runs that take its case are held there (BRUK-173).
        .child(branch_holds_banner(
            "wfo-branch-held-banner",
            &store::workflow_branch_holds(&workflow.id),
        ))
}

/// A banner warning that runs taking a branch's case will be held at its steps in `holds`, which
/// can't run now (BRUK-173), or nothing when there are none. Its test ids are `test_id` and
/// `<test_id>-message`.
pub(crate) fn branch_holds_banner(test_id: &str, holds: &[store::BranchHold]) -> AnyElement {
    if holds.is_empty() {
        return view().into_element();
    }
    view()
        .mt(px(10.0))
        .child(notice_banner(
            test_id,
            "Held if taken",
            store::BranchHold::messages(holds),
        ))
        .into_element()
}

fn inspector_edit_card(
    workflow_id: &str,
    edit_name: Signal<String>,
    edit_desc: Signal<String>,
    edit_is_draft: Signal<bool>,
) -> impl IntoElement {
    let wf_id = workflow_id.to_owned();
    let save = move || {
        store::update_selected_overview_workflow(
            &wf_id,
            &edit_name.get_untracked(),
            &edit_desc.get_untracked(),
            edit_is_draft.get_untracked(),
        );
    };

    view()
        .p(px(11.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::card_selected_border())
        .bg(palette::card_inset_bg())
        .gap(px(8.0))
        .child(
            text("Edit workflow")
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(labeled_input(
            "wfo-edit-name",
            "Name",
            "Workflow name",
            edit_name,
        ))
        .child(labeled_input(
            "wfo-edit-desc",
            "Description",
            "Short summary",
            edit_desc,
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    button()
                        .test_id("wfo-edit-draft-toggle")
                        .on_press(move || edit_is_draft.set(!edit_is_draft.get_untracked()))
                        .px(px(8.0))
                        .py(px(4.5))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .child(
                            text(move || {
                                if edit_is_draft.get() {
                                    "Draft"
                                } else {
                                    "Published"
                                }
                            })
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_secondary()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            button()
                                .on_press(|| store::set_workflows_editing_selected(false))
                                .px(px(9.0))
                                .py(px(4.5))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .child(
                                    text("Cancel")
                                        .text_size(px(11.5))
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(
                            button()
                                .test_id("wfo-edit-save")
                                .accessibility_label("Save Changes")
                                .on_press(save)
                                .px(px(10.0))
                                .py(px(4.5))
                                .rounded(px(6.0))
                                .bg(palette::nav_active_bg())
                                .child(
                                    text("Save")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::nav_active_fg()),
                                ),
                        ),
                ),
        )
}

fn inspector_more_menu(workflow: &WorkflowOverviewEntry) -> impl IntoElement + use<> {
    let id = workflow.id.clone();
    let draft_action = if workflow.is_draft {
        "Publish workflow"
    } else {
        "Move to draft"
    };
    type Action = (&'static str, &'static str, fn(&str));
    let actions: [Action; 4] = [
        (
            "wfo-action-duplicate",
            "Duplicate workflow",
            store::duplicate_overview_workflow,
        ),
        (
            "wfo-action-toggle-draft",
            draft_action,
            store::toggle_overview_workflow_draft,
        ),
        (
            "wfo-action-export",
            "Export .bruk-workflow",
            store::export_overview_workflow,
        ),
        (
            "wfo-action-delete",
            "Delete workflow",
            store::delete_overview_workflow,
        ),
    ];
    let first = if factory_flags::workflow_overview_actions() {
        0
    } else {
        actions.len() - 1
    };
    let count = (actions.len() - first) as u32;
    nsh_base::menu()
        .align(Align::End)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .trigger(
            view()
                .role(AccessibilityRole::Button)
                .focus_visible(focus_ring)
                .test_id("wfo-inspector-more")
                .label("More workflow actions")
                .w(px(29.0))
                .h(px(29.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(icons::more_horizontal(palette::text_secondary())),
        )
        .child(
            nsh_base::menu_list()
                .count(count)
                .w(px(186.0))
                .h(px(30.0 * count as f32))
                .render_item(move |entry: &nsh_base::MenuListEntry| {
                    let (test_id, label, action) = actions[first + entry.index as usize];
                    let id = id.clone();
                    let destructive = test_id == "wfo-action-delete";
                    nsh_base::menu_item()
                        .test_id(test_id)
                        .accessibility_label(label)
                        .destructive(destructive)
                        .on_select(move || {
                            // Browsing or dismissing the menu leaves a draft form untouched.
                            store::set_workflows_editing_selected(false);
                            store::close_workflows_run_form();
                            action(&id);
                        })
                        .h(px(30.0))
                        .focus(|s| s.bg(palette::card_selected_bg()))
                        .focus_visible(focus_ring)
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            text(label)
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if destructive {
                                    palette::destructive_text()
                                } else {
                                    palette::text_primary()
                                }),
                        )
                }),
        )
}

fn inspector_steps_section(workflow: &WorkflowOverviewEntry) -> impl IntoElement {
    let mut list = view().gap(px(5.0)).child(
        text("Steps")
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_muted()),
    );

    for group in &workflow.step_groups {
        match group {
            WorkflowStepGroup::Single(step) => {
                list = list.child(step_row(step, false));
            }
            WorkflowStepGroup::Loop {
                title,
                condition_label,
                steps,
            } => {
                let mut loop_block = view().gap(px(4.0)).child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.5))
                        .bg(palette::card_selected_bg())
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(icons::loop_arrows(palette::link_blue()))
                                // A long loop name wraps before the condition, as the branch
                                // and parallel headings' names do (BRUK-235).
                                .child(
                                    text(title.clone())
                                        .flex_1()
                                        .shrink_and_wrap()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(
                            text(condition_label.clone())
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                );
                for child_step in steps {
                    loop_block = loop_block.child(step_row(child_step, true));
                }
                list = list.child(loop_block);
            }
            // A branch (BRUK-173): each case's label over its steps.
            WorkflowStepGroup::Branch { title, cases } => {
                let mut branch_block = view().gap(px(4.0)).child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.5))
                        .bg(palette::card_selected_bg())
                        .child(icons::git_branch(palette::text_muted()))
                        .child(
                            text(title.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text("Branch")
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_muted()),
                        ),
                );
                for case in cases {
                    branch_block = branch_block.child(
                        text(case.label.clone())
                            .pl(px(16.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_muted()),
                    );
                    for child_step in &case.steps {
                        branch_block = branch_block.child(step_row(child_step, true));
                    }
                }
                list = list.child(branch_block);
            }
            // A parallel block (BRUK-175): each lane's id over its steps, which run at once.
            WorkflowStepGroup::Parallel { title, lanes } => {
                let mut parallel_block = view().gap(px(4.0)).child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.5))
                        .bg(palette::card_selected_bg())
                        .child(icons::parallel_lanes(palette::text_muted()))
                        .child(
                            text(title.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text("Parallel")
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_muted()),
                        ),
                );
                for lane in lanes {
                    parallel_block = parallel_block.child(
                        text(lane.label.clone())
                            .pl(px(16.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_muted()),
                    );
                    for child_step in &lane.steps {
                        parallel_block = parallel_block.child(step_row(child_step, true));
                    }
                }
                list = list.child(parallel_block);
            }
        }
    }

    list
}

/// A step in the inspector's list: its number and name, and who runs it. A long actor, such as a
/// shell command or an agent's id, is cut with an ellipsis, so the step's name keeps at least
/// [`STEP_NAME_MIN_WIDTH`] beside it (BRUK-235).
fn step_row(step: &WorkflowStepPreview, indented: bool) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pl(if indented { px(16.0) } else { px(4.0) })
        .pr(px(4.0))
        .py(px(3.5))
        .child(
            view()
                .flex_1()
                .min_w(px(STEP_NAME_MIN_WIDTH))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(step.number.to_string())
                        .w(px(12.0))
                        .text_size(px(11.5))
                        .tabular_nums()
                        .text_color(palette::text_muted()),
                )
                .child(
                    text(step.name.clone())
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            text(step.actor.clone())
                .shrink_and_truncate()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn inspector_metadata_section(workflow: &WorkflowOverviewEntry) -> impl IntoElement {
    view()
        .pt(px(12.0))
        .border_t_1()
        .border_color(palette::divider_color())
        .gap(px(7.5))
        // A value too long for the room beside its label, such as the path of the file a
        // workflow was loaded from, wraps onto more lines there (BRUK-235).
        .child(label_value_row(
            "Starts from",
            text(workflow.starts_from_label()),
        ))
        .child(label_value_row(
            "Median run",
            text(workflow.median_run_label.clone()),
        ))
        .child(label_value_row(
            "Average cost",
            text(workflow.average_cost_display()),
        ))
        .child(label_value_row(
            "Edited",
            text(workflow.edited_label.clone()),
        ))
}

/// The workflow's latest runs, each opening the run pressed (`wfo-recent-run-<number>`), and
/// All Runs, which opens the project's Run history on this workflow's runs
/// (`wfo-recent-runs-all`; not in Demo Mode, whose sample runs aren't saved).
fn inspector_recent_runs_section(workflow: &WorkflowOverviewEntry) -> impl IntoElement {
    let workflow_id = workflow.id.clone();
    let mut section = view()
        .pt(px(12.0))
        .border_t_1()
        .border_color(palette::divider_color())
        .gap(px(6.5))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text("Recent runs")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                )
                .child(when(
                    || !store::demo_mode(),
                    move || {
                        let workflow_id = workflow_id.clone();
                        button()
                            .test_id("wfo-recent-runs-all")
                            .accessibility_label("All runs of this workflow")
                            .on_press(move || store::open_run_history_for_workflow(&workflow_id))
                            .hover(|s| s.opacity(0.8))
                            .active(|s| s.opacity(0.65))
                            .child(
                                text("All Runs")
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::link_blue()),
                            )
                    },
                )),
        );

    if workflow.recent_runs.is_empty() {
        section = section.child(
            view()
                .px(px(10.0))
                .py(px(10.0))
                .rounded(px(7.5))
                .border_1()
                .border_color(palette::divider_color())
                .bg(palette::card_inset_bg())
                .child(
                    text("No runs yet")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        );
    } else {
        for run in &workflow.recent_runs {
            section = section.child(recent_run_row(&workflow.name, run));
        }
    }

    section
}

/// One of the workflow's latest runs. Pressing it opens that run (BRUK-218); a sample run of Demo
/// Mode, which has no id, opens the workflow's latest.
fn recent_run_row(workflow_name: &str, run: &WorkflowRecentRun) -> impl IntoElement {
    let wf_name = workflow_name.to_owned();
    let run_id = run.run_id.clone();
    let run_test_id = format!("wfo-recent-run-{}", run.run_number);
    let status_color = match run.status {
        RecentRunStatus::Running => palette::link_blue(),
        RecentRunStatus::NeedsYou => palette::workflow_now_amber(),
        RecentRunStatus::Done => palette::success_text(),
        RecentRunStatus::Failed => palette::destructive_text(),
        RecentRunStatus::Frozen
        | RecentRunStatus::NeedsSignIn
        | RecentRunStatus::TimedOut
        | RecentRunStatus::SettingsChanged
        | RecentRunStatus::Interrupted
        | RecentRunStatus::MergeConflict => palette::pill_warning_text(),
    };

    button()
        .test_id(&run_test_id)
        .accessibility_label(format!("Open run #{} {}", run.run_number, run.summary))
        .on_press(move || {
            if run_id.is_empty() {
                store::open_workflow_run_from_overview(&wf_name);
            } else {
                store::open_workflow_run_by_id(&run_id);
            }
        })
        .rounded(px(7.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(8.0))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text(format!("#{}", run.run_number))
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            text(run.summary.clone())
                                .flex_1()
                                .text_size(px(11.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text(run.status.label())
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(status_color),
                ),
        )
}

//! Project Workflows overview view: filter/sort toolbar, workflows table with 10-run outcome
//! strip, starter template cards, creation and import sheets, and right-hand workflow inspector
//! matching `12 Workflows.png`.

use super::table::{column, selection};
use factory_ui_common::controls::{
    button, checkbox, data_table, focus_ring, form_sheet, input, segment, select,
};
use factory_workflows::{
    ProjectWorkflowsOverview, RecentRunStatus, RunOutcomeDot, UnloadedDefinition, WorkflowNowTone,
    WorkflowOverviewEntry, WorkflowRecentRun, WorkflowStepGroup, WorkflowStepPreview,
    WorkflowTemplateKind, WorkflowsFilter, WorkflowsSort,
};
use nsh_base::{
    DataTableCell, DataTableColumn, DataTableHeaderCell, DataTablePress, DataTableRows,
    DataTableSelection, SelectItem, SelectValue,
};
use nsh_core::{element::Input, prelude::*};

use factory_store as store;
use factory_ui_common::{
    held_back::{held_back_banner, held_back_pill, notice_banner, state_pill},
    run_form::run_form_card,
    split::with_inspector,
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
    let edit_name = signal(String::new());
    let edit_desc = signal(String::new());
    let edit_is_draft = signal(false);

    let content = scroll().flex_1().min_w(px(0.0)).child(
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
            .child(workflows_table_card())
            .child(when(
                || !store::active_workflows_overview().workflows.is_empty(),
                run_outcome_legend,
            ))
            .child(templates_section()),
    );
    let inspector = when(store::workflows_inspector_visible, move || {
        inspector_panel(edit_name, edit_desc, edit_is_draft)
    });

    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .bg(palette::canvas_bg())
        .child(with_inspector(
            "Workflow inspector divider",
            content,
            inspector,
            INSPECTOR_WIDTH,
            552.0,
            264.0,
            store::workflows_inspector_visible,
        ))
        .child(new_workflow_sheet())
        .child(when(
            factory_flags::workflow_overview_actions,
            import_workflow_sheet,
        ))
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

// --- Create & Import Sheets -----------------------------------------------------

fn draft_checkbox(id: &'static str, draft: Signal<bool>) -> impl IntoElement {
    checkbox(
        move || draft.get(),
        move || draft.set(!draft.get_untracked()),
    )
    .test_id(id)
    .accessibility_label("Draft")
    .flex_row()
    .items_center()
    .gap(px(6.0))
    .py(px(5.0))
    .child(
        text("Draft")
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_secondary()),
    )
}

/// Keep drafts outside the sheet body so Escape, Cancel and a backdrop
/// press have the same behavior. Only a successful submission clears them.
fn new_workflow_sheet() -> impl IntoElement {
    let name = signal(String::new());
    let description = signal(String::new());
    let draft = signal(true);
    let validation = SheetValidation::new();
    let dismiss = move || {
        validation.error.set(None);
        store::set_workflows_new_drawer_open(false);
    };
    let submit = move || {
        if store::create_overview_workflow(
            &name.get_untracked(),
            &description.get_untracked(),
            draft.get_untracked(),
        ) {
            validation.error.set(None);
            name.set(String::new());
            description.set(String::new());
            draft.set(true);
        } else {
            validation.reject();
        }
    };
    let fields = sheet_body(
        "Create a new workflow",
        "Choose a name and describe the task. Leave Draft checked to start with the workflow switched off.",
    )
    .child(sheet_input(
        "wfo-new-name",
        "Workflow name",
        "e.g. Nightly smoke tests",
        name,
        Some(validation),
        submit,
        dismiss,
    ))
    .child(sheet_input(
        "wfo-new-desc",
        "Short description",
        "What this workflow automates",
        description,
        None,
        submit,
        dismiss,
    ))
    .child(draft_checkbox("wfo-new-draft-toggle", draft))
    .child(sheet_actions(
        "wfo-new-submit",
        "Create Workflow",
        dismiss,
        submit,
    ));

    form_sheet("New Workflow", store::workflows_new_drawer_open, dismiss)
        .child(scroll().flex_1().min_h(px(0.0)).child(fields))
}

fn import_workflow_sheet() -> impl IntoElement {
    const EXAMPLE: &str = "canary-deploy.bruk-workflow";
    let path = signal(EXAMPLE.to_owned());
    let validation = SheetValidation::new();
    let dismiss = move || {
        validation.error.set(None);
        store::set_workflows_import_drawer_open(false);
    };
    let submit = move || {
        if store::import_overview_workflow(&path.get_untracked()) {
            validation.error.set(None);
            path.set(EXAMPLE.to_owned());
        } else {
            validation.reject();
        }
    };
    let fields = sheet_body(
        "Import workflow from file",
        "Enter the path to a .bruk-workflow file to add a draft to this overview.",
    )
    .child(sheet_input(
        "wfo-import-path",
        "Workflow file (.bruk-workflow)",
        "path/to/workflow.bruk-workflow",
        path,
        Some(validation),
        submit,
        dismiss,
    ))
    .child(sheet_actions(
        "wfo-import-submit",
        "Import Workflow",
        dismiss,
        submit,
    ));

    form_sheet(
        "Import Workflow",
        store::workflows_import_drawer_open,
        dismiss,
    )
    .child(scroll().flex_1().min_h(px(0.0)).child(fields))
}

pub(crate) fn sheet_body(title: &'static str, description: &'static str) -> View {
    view()
        .p(px(20.0))
        .gap(px(14.0))
        .child(
            text(title)
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(description)
                .text_size(px(12.5))
                .text_color(palette::text_secondary()),
        )
}

fn sheet_actions(
    id: &'static str,
    label: &'static str,
    dismiss: impl Fn() + 'static,
    submit: impl Fn() + 'static,
) -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(factory_ui_common::settings_form::secondary_button(
            "Cancel".to_owned(),
            dismiss,
        ))
        .child(
            factory_ui_common::settings_form::primary_button(label.to_owned(), submit)
                .test_id(id)
                .accessibility_label(label),
        )
}

/// Report the store's validation or write error inside the modal, where
/// assistive technology can reach it, and focus the field to correct it.
#[derive(Clone, Copy)]
struct SheetValidation {
    error: Signal<Option<String>>,
    field: ElementRef,
}

impl SheetValidation {
    fn new() -> Self {
        Self {
            error: signal(None),
            field: element_ref(),
        }
    }

    fn reject(self) {
        self.error.set(store::status_message());
        self.field.focus();
    }

    fn required_input(self, label: &'static str, field: Input) -> View {
        let field = field
            .element_ref(&self.field)
            .optional_accessibility_description(move || self.error.get().map(SharedString::from))
            .accessibility_state(move || nsh_core::AccessibilityState {
                invalid: self.error.with(Option::is_some),
                ..Default::default()
            });
        labeled_input(label, field).child(dynamic(move || {
            self.error.get().map(|error| {
                text(error)
                    .role(AccessibilityRole::Alert)
                    .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                    .text_size(px(12.0))
                    .text_color(palette::destructive_text())
            })
        }))
    }
}

fn sheet_input(
    id: &'static str,
    label: &'static str,
    placeholder: &'static str,
    value: Signal<String>,
    validation: Option<SheetValidation>,
    submit: impl Fn() + 'static,
    dismiss: impl Fn() + 'static,
) -> View {
    let field = workflow_input(id, label, placeholder, value, validation)
        .submit_behavior(SubmitBehavior::Submit)
        .on_submit(move |_: &str| submit())
        // On desktop the input consumes Escape to leave editing.
        .on_key_press(move |key: &str| {
            if key == "Escape" {
                dismiss();
            }
        });
    match validation {
        Some(validation) => validation.required_input(label, field),
        None => labeled_input(label, field),
    }
}

fn labeled_input(label: &'static str, field: Input) -> View {
    view()
        .min_w(px(0.0))
        .gap(px(4.0))
        .child(
            text(label)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        )
        .child(field)
}

fn workflow_input(
    test_id: &'static str,
    label: &'static str,
    placeholder: &'static str,
    value: Signal<String>,
    validation: Option<SheetValidation>,
) -> Input {
    input(label)
        .test_id(test_id)
        .value(move || value.get())
        .on_change(move |next: &str| {
            value.set(next.to_owned());
            if let Some(validation) = validation {
                validation.error.set(None);
            }
        })
        .placeholder(placeholder)
        .px(px(9.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::control_bg())
        .text_size(px(12.0))
        .text_color(palette::text_primary())
}

// --- Workflows Table Card ---------------------------------------------------------------

/// Keep the grid mounted when an arrow key changes the inspector, or a
/// live run changes its position. Selection follows the workflow ID.
fn workflows_table_card() -> impl IntoElement {
    let overview = computed(store::active_workflows_overview);
    let rows = computed(move || {
        overview.with(|overview| {
            overview.filtered_and_sorted(
                store::workflows_filter(),
                store::workflows_sort(),
                &store::workflows_search(),
            )
        })
    });
    let width = signal(800.0);
    let selected = move || {
        overview.with(|overview| {
            let workflow = resolve_selected_workflow(overview)?;
            rows.with(|rows| rows.iter().position(|w| w.id == workflow.id))
        })
    };
    let choose = move |index: u32| {
        if let Some(id) = rows.with_untracked(|rows| rows.get(index as usize).map(|w| w.id.clone()))
        {
            store::select_workflow_overview(&id);
        }
    };
    let height = computed(move || {
        rows.with(|rows| {
            let inputs = rows.iter().map(|w| w.inputs.len()).max().unwrap_or(0);
            (inputs as f32 * 20.0 + 16.0).max(96.0)
        })
    });
    view()
        .on_layout(move |bounds: &Bounds<Points>| width.set(bounds.size.width.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(
            data_table("Workflows")
                .test_id("wfo-table")
                .h(move || {
                    let count = rows.with(|rows| rows.len());
                    let body = if count == 0 {
                        180.0
                    } else {
                        (count as f32 * height.get()).min(576.0)
                    };
                    Length::from(px(34.0 + body))
                })
                .columns(move || workflow_columns(width.get()))
                .row_height(move || px(height.get()))
                .header_height(px(34.0))
                .data(move || rows.with(|rows| workflow_table_data(rows)))
                .selection(move || Some(selection(selected())))
                .on_selection_change(move |next: &Option<DataTableSelection>| {
                    if let Some(index) = next.and_then(|s| s.row) {
                        choose(index);
                    }
                })
                .on_row_activate(move |index: &u32| choose(*index))
                .on_row_press(move |press: &DataTablePress| {
                    // A press on the current row also reopens its hidden inspector.
                    if !store::workflows_inspector_visible()
                        || store::selected_workflow_overview_id().is_none()
                    {
                        choose(press.row);
                    }
                })
                .render_header_cell(|cell: &DataTableHeaderCell| {
                    view().test_id(&format!("wfo-table-{}", cell.key)).child(
                        text(cell.title.clone())
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_muted()),
                    )
                })
                .render_cell(move |cell: &DataTableCell| {
                    rows.with_untracked(|rows| {
                        rows.get(cell.row as usize).map_or_else(
                            || view().into_element(),
                            |workflow| workflow_cell(workflow, cell),
                        )
                    })
                })
                .empty(dynamic(move || {
                    empty_table_state(overview.with(|o| o.workflows.is_empty()))
                })),
        )
}

/// Distribute the space after the minimum workflow name across the other
/// columns, keeping the ten outcomes in view at narrow widths (BRUK-235).
fn workflow_columns(width: f32) -> Vec<DataTableColumn> {
    let min = WORKFLOW_COLUMN_MIN_WIDTH
        + INPUTS_COLUMN_MIN_WIDTH
        + RUNS_COLUMN_MIN_WIDTH
        + NOW_COLUMN_MIN_WIDTH;
    let max =
        WORKFLOW_COLUMN_MIN_WIDTH + INPUTS_COLUMN_WIDTH + RUNS_COLUMN_WIDTH + NOW_COLUMN_WIDTH;
    let grow = ((width - 2.0 - 4.0 * 12.0 - min) / (max - min)).clamp(0.0, 1.0);
    let sized = |lo: f32, hi: f32| lo + (hi - lo) * grow + 12.0;
    vec![
        column(
            "workflow",
            "Workflow",
            WORKFLOW_COLUMN_MIN_WIDTH + 12.0,
            1.0,
        ),
        column(
            "inputs",
            "Inputs",
            sized(INPUTS_COLUMN_MIN_WIDTH, INPUTS_COLUMN_WIDTH),
            0.0,
        ),
        column(
            "runs",
            "Last 10 runs",
            sized(RUNS_COLUMN_MIN_WIDTH, RUNS_COLUMN_WIDTH),
            0.0,
        ),
        column(
            "now",
            "Now",
            sized(NOW_COLUMN_MIN_WIDTH, NOW_COLUMN_WIDTH),
            0.0,
        ),
    ]
}

fn workflow_table_data(rows: &[WorkflowOverviewEntry]) -> DataTableRows {
    DataTableRows::new(rows.len())
        // Identical display names can refer to different workflow files.
        .texts("id", rows.iter().map(|w| &w.id))
        .texts(
            "workflow",
            rows.iter().map(|w| {
                let mut labels = vec![w.name.clone(), w.description.clone()];
                if let Some(origin) = w.origin_badge() {
                    labels.push(origin.to_owned());
                }
                if w.is_draft {
                    labels.push("Draft".to_owned());
                }
                if store::workflow_switched_off(&w.id) {
                    labels.push("Off".to_owned());
                }
                if let Some(hold) = store::workflow_hold(&w.id) {
                    labels.push(hold.label().to_owned());
                }
                labels.join(" · ")
            }),
        )
        .texts("inputs", rows.iter().map(|w| w.input_lines().join(", ")))
        .texts(
            "runs",
            rows.iter().map(|w| {
                let outcomes = w
                    .last_ten_runs
                    .iter()
                    .map(|outcome| match outcome {
                        RunOutcomeDot::Succeeded => "Succeeded",
                        RunOutcomeDot::FailedOrStopped => "Failed or stopped",
                        RunOutcomeDot::RunningOrWaiting => "Running or waiting",
                        RunOutcomeDot::NoneYet => "No run yet",
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{} · {outcomes}", w.last_run_caption)
            }),
        )
        .texts("now", rows.iter().map(|w| &w.now_label))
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

fn workflow_cell(workflow: &WorkflowOverviewEntry, cell: &DataTableCell) -> AnyElement {
    let row_test_id = format!("wfo-row-{}", workflow.id);
    let field = view().test_id(&format!("{row_test_id}-{}", cell.key));
    match cell.key.as_str() {
        "workflow" => view()
            .test_id(&row_test_id)
            .child(
                field
                    .gap(px(3.0))
                    .child(workflow_title(workflow, &row_test_id))
                    .child(
                        text(workflow.description.clone())
                            .number_of_lines(2)
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                    ),
            )
            .into_element(),
        "inputs" => workflow_inputs(workflow, field).into_element(),
        "runs" => field
            .gap(px(5.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(RUN_SQUARE_GAP))
                    .accessible(true)
                    .label(cell.text.clone())
                    .children(
                        workflow
                            .last_ten_runs
                            .iter()
                            .copied()
                            .map(run_outcome_square),
                    ),
            )
            .child(
                text(workflow.last_run_caption.clone())
                    .text_size(px(11.0))
                    .text_color(palette::text_muted()),
            )
            .into_element(),
        _ => {
            let now_color = match workflow.now_tone {
                WorkflowNowTone::Warning => palette::workflow_now_amber(),
                WorkflowNowTone::Running => palette::link_blue(),
                WorkflowNowTone::Muted => palette::text_muted(),
            };
            let now_weight = match workflow.now_tone {
                WorkflowNowTone::Warning | WorkflowNowTone::Running => FontWeight::SEMIBOLD,
                WorkflowNowTone::Muted => FontWeight::MEDIUM,
            };

            field
                .child(
                    text(workflow.now_label.clone())
                        .text_size(px(12.0))
                        .font_weight(now_weight)
                        .text_color(now_color),
                )
                .into_element()
        }
    }
}

fn workflow_inputs(workflow: &WorkflowOverviewEntry, field: View) -> View {
    // Mark issues and pull requests with the work queue's icon. A long name that has no
    // place to break, is cut with an ellipsis (BRUK-235).
    let mut inputs_col = field.gap(px(3.5));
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

    inputs_col
}

fn workflow_title(workflow: &WorkflowOverviewEntry, row_test_id: &str) -> View {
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

    title_row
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
        .flex_1()
        .min_w(px(0.0))
        .bg(palette::card_bg())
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
                .child(inspector_header(workflow, run_open));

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
                .child(inspector_steps_section(workflow))
                .child(inspector_metadata_section(workflow))
                .child(inspector_recent_runs_section(workflow));

            panel
        })))
}

fn resolve_selected_workflow(
    overview: &ProjectWorkflowsOverview,
) -> Option<&WorkflowOverviewEntry> {
    store::selected_workflow_overview_id()
        .and_then(|id| overview.workflow(&id))
        .or_else(|| overview.workflows.first())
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
            "Name",
            workflow_input("wfo-edit-name", "Name", "Workflow name", edit_name, None),
        ))
        .child(labeled_input(
            "Description",
            workflow_input(
                "wfo-edit-desc",
                "Description",
                "Short summary",
                edit_desc,
                None,
            ),
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(draft_checkbox("wfo-edit-draft-toggle", edit_is_draft))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InspectorAction {
    Duplicate,
    ToggleDraft,
    Export,
    Delete,
}

impl InspectorAction {
    const ORDER: [Self; 4] = [
        Self::Duplicate,
        Self::ToggleDraft,
        Self::Export,
        Self::Delete,
    ];

    fn visible(order: &[Self], overview_actions: bool) -> Vec<Self> {
        order
            .iter()
            .copied()
            .filter(|action| overview_actions || *action == Self::Delete)
            .collect()
    }

    fn item(self, is_draft: bool) -> (&'static str, &'static str, fn(&str)) {
        match self {
            Self::Duplicate => (
                "wfo-action-duplicate",
                "Duplicate workflow",
                store::duplicate_overview_workflow,
            ),
            Self::ToggleDraft => (
                "wfo-action-toggle-draft",
                if is_draft {
                    "Publish workflow"
                } else {
                    "Move to draft"
                },
                store::toggle_overview_workflow_draft,
            ),
            Self::Export => (
                "wfo-action-export",
                "Export .bruk-workflow",
                store::export_overview_workflow,
            ),
            Self::Delete => (
                "wfo-action-delete",
                "Delete workflow",
                store::delete_overview_workflow,
            ),
        }
    }
}

#[test]
fn delete_remains_available_before_gated_workflow_actions() {
    use InspectorAction::*;
    let reordered = [Duplicate, Delete, ToggleDraft, Export];
    assert_eq!(InspectorAction::visible(&reordered, false), [Delete]);
    assert_eq!(InspectorAction::visible(&reordered, true), reordered);
}

fn inspector_more_menu(workflow: &WorkflowOverviewEntry) -> impl IntoElement + use<> {
    let id = workflow.id.clone();
    let is_draft = workflow.is_draft;
    let actions = InspectorAction::visible(
        &InspectorAction::ORDER,
        factory_flags::workflow_overview_actions(),
    );
    let count = actions.len() as u32;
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
                    let action = actions[entry.index as usize];
                    let (test_id, label, run) = action.item(is_draft);
                    let id = id.clone();
                    let destructive = action == InspectorAction::Delete;
                    nsh_base::menu_item()
                        .test_id(test_id)
                        .accessibility_label(label)
                        .destructive(destructive)
                        .on_select(move || {
                            // Browsing or dismissing the menu leaves a draft form untouched.
                            store::set_workflows_editing_selected(false);
                            store::close_workflows_run_form();
                            run(&id);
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

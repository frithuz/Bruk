//! A project's Run history (BRUK-218): every run of the selected project in one list, a page at a
//! time, narrowed by status, workflow and search. Pressing a run opens it in the run view.

use super::table::{column, selection};
use factory_types::current_unix_seconds;
use factory_ui_common::controls::{button, data_table, input, select};
use factory_ui_common::run_status::run_status_color;
use nsh_base::{
    DataTableCell, DataTablePress, DataTableRows, DataTableSelection, PaginationItemKind,
    PaginationItemState, SelectItem, SelectValue, pagination,
};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

/// The workflow filter's value for every workflow.
const ALL_WORKFLOWS_VALUE: &str = "__all_workflows__";
/// The widest a picker's button grows: a longer value, such as a long workflow name, is cut with
/// an ellipsis (BRUK-234).
const PICKER_MAX_WIDTH: f32 = 240.0;

/// The Run history page of the selected project: its filters, one page of its runs and the pages
/// to move among (`runs-page`, `runs-no-project` while no project is selected).
pub fn run_history_view() -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .child(when(
            || store::selected_project().is_none(),
            || {
                view()
                    .test_id("runs-no-project")
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(32.0))
                    .child(
                        text("Select a project to see its runs.")
                            .text_size(px(13.0))
                            .text_color(palette::text_muted()),
                    )
            },
        ))
        .child(when(
            || store::selected_project().is_some(),
            || {
                let page = computed(store::runs_page);
                view()
                    .test_id("runs-page")
                    .flex_1()
                    .min_h(px(0.0))
                    .p(px(18.0))
                    .gap(px(14.0))
                    .child(filters_bar(page))
                    .child(runs_card(page))
            },
        ))
}

/// What the runs are narrowed to: a button for each status filter (`runs-filter-<value>`), the
/// workflow (`runs-workflow-select`), a search (`runs-search`), and Clear Filters while any is
/// set (`runs-clear-filters`).
fn filters_bar(page: Memo<store::RunsPage>) -> impl IntoElement {
    let mut statuses = nsh_base::toggle_group()
        .axis(nsh_core::geometry::Axis::Horizontal)
        .flex_row()
        .items_center()
        .gap(px(6.0));
    for status in store::RunsStatusFilter::ALL {
        statuses = statuses.child(status_filter_button(page, status));
    }
    view()
        .test_id("runs-filters")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(10.0))
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(statuses)
        .child(workflow_filter(page))
        .child(
            view()
                .flex_1()
                .min_w(px(220.0))
                .h(px(30.0))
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
                    input("Search runs")
                        .test_id("runs-search")
                        .value(store::runs_search)
                        .on_change(|next: &str| store::set_runs_search(next))
                        .placeholder(
                            "Search by run, issue or PR number, summary, workflow or branch",
                        )
                        .flex_1()
                        .min_w(px(0.0))
                        .bg(AdaptiveColor::TRANSPARENT)
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(when(
            move || page.with(|page| !page.filters.is_empty()),
            || {
                plain_button(
                    "runs-clear-filters",
                    "Clear Filters",
                    store::clear_runs_filters,
                )
            },
        ))
}

/// The button of status filter `status`, marked while it's the one set.
fn status_filter_button(
    page: Memo<store::RunsPage>,
    status: store::RunsStatusFilter,
) -> impl IntoElement {
    let is_set = move || page.with(|page| page.filters.status == status);
    let is_set_bg = is_set;
    let is_set_text = is_set;
    nsh_base::toggle()
        .focus_visible(factory_ui_common::controls::focus_ring)
        .test_id(&format!("runs-filter-{}", status.value()))
        .accessibility_label(status.label())
        .pressed(is_set)
        .on_change(move |_: &bool| store::set_runs_status_filter(status))
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .border_1()
        .border_color(move || {
            if is_set() {
                palette::nav_active_bg()
            } else {
                palette::border_color()
            }
        })
        .bg(move || {
            if is_set_bg() {
                palette::nav_active_bg()
            } else {
                palette::control_bg()
            }
        })
        .active(|s| s.opacity(0.8))
        .child(
            text(status.label())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_set_text() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
}

/// The workflow the runs are narrowed to: every workflow, or one of the project's.
fn workflow_filter(page: Memo<store::RunsPage>) -> impl IntoElement {
    picker()
        .test_id("runs-workflow-select")
        .accessibility_label("Workflow")
        .items(move || {
            let mut items = vec![SelectItem::new(ALL_WORKFLOWS_VALUE, "All workflows")];
            page.with(|page| {
                for workflow in &page.workflows {
                    items.push(SelectItem::new(workflow.id.clone(), workflow.name.clone()));
                }
            });
            items
        })
        .value(move || {
            SelectValue::from(page.with(|page| {
                page.filters
                    .workflow_id
                    .clone()
                    .unwrap_or_else(|| ALL_WORKFLOWS_VALUE.to_owned())
            }))
        })
        .on_change(|value: &Option<SharedString>| match value.as_deref() {
            None | Some(ALL_WORKFLOWS_VALUE) => store::set_runs_workflow_filter(None),
            Some(id) => store::set_runs_workflow_filter(Some(id)),
        })
        .trigger(picker_trigger(move || {
            page.with(store::RunsPage::workflow_label)
        }))
}

/// A select as the page's pickers look.
fn picker() -> nsh_base::SelectElement {
    select()
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class(
            "px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium",
        )
}

/// What a picker shows of its value. Its button grows with the value up to
/// [`PICKER_MAX_WIDTH`], and a value too long for that is cut with an ellipsis before the
/// chevron, which stays whole (BRUK-234).
fn picker_trigger(value: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .h(px(28.0))
        .min_w(px(140.0))
        .max_w(px(PICKER_MAX_WIDTH))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(value)
                .shrink_and_truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()))
}

/// A plain button of the page.
fn plain_button<F: Fn() + 'static>(
    test_id: &str,
    label: &str,
    on_press: F,
) -> impl IntoElement + use<F> {
    button()
        .test_id(test_id)
        .accessibility_label(label.to_owned())
        .on_press(on_press)
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label.to_owned())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

/// One page of the runs: which runs it shows of how many (`runs-range`), how many a page holds
/// (`runs-page-size`), the runs, what it says in their place while there are none (`runs-empty`
/// for a project without runs, `runs-no-match` when the filters keep none), and the pages
/// (`runs-pagination`).
fn runs_card(page: Memo<store::RunsPage>) -> impl IntoElement {
    let selected = signal(None::<String>);
    // Reset the scroll offset only on explicit changes of page or filters.
    // A newly started or finished run updates the current grid in place.
    let shown = computed(move || {
        page.with(|p| {
            (
                p.project_name.clone(),
                p.page,
                p.page_size,
                p.filters.clone(),
            )
        })
    });
    view()
        .test_id("runs-list")
        .flex_1()
        .min_h(px(0.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .p(px(14.0))
        .gap(px(10.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            text("Runs")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(move || page.with(store::RunsPage::range_label))
                                .test_id("runs-range")
                                .text_size(px(12.0))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(dynamic(move || {
                            let id = selected.get()?;
                            let number = page.with(|p| {
                                p.runs
                                    .iter()
                                    .find(|r| r.id == id && can_delete(r))
                                    .map(|r| r.run_number)
                            })?;
                            Some(plain_button(
                                "runs-delete-selected",
                                &format!("Delete Run #{number}…"),
                                move || confirm_delete(&id),
                            ))
                        }))
                        .child(page_size_picker(page)),
                ),
        )
        .child(dynamic(move || shown.with(|_| runs_table(page, selected))))
        .child(when(
            move || page.with(|page| page.page_count > 1),
            move || pages(page),
        ))
}

/// How many runs a page holds: 20, 50 or 100.
fn page_size_picker(page: Memo<store::RunsPage>) -> impl IntoElement {
    picker()
        .test_id("runs-page-size")
        .accessibility_label("Runs per page")
        .align(Align::End)
        .items(|| {
            store::RUNS_PAGE_SIZES
                .iter()
                .map(|size| SelectItem::new(size.to_string(), format!("{size} per page")))
                .collect::<Vec<_>>()
        })
        .value(move || SelectValue::from(page.with(|page| page.page_size.to_string())))
        .on_change(|value: &Option<SharedString>| {
            if let Some(size) = value.as_deref().and_then(|value| value.parse().ok()) {
                store::set_runs_page_size(size);
            }
        })
        .trigger(picker_trigger(move || {
            page.with(|page| format!("{} per page", page.page_size))
        }))
}

/// The selected record follows its ID as live runs change order. Arrow
/// navigation only moves the highlight. Enter or a pointer press opens it.
fn runs_table(page: Memo<store::RunsPage>, selected: Signal<Option<String>>) -> impl IntoElement {
    let open = move |index: u32| {
        if let Some(id) =
            page.with_untracked(|page| page.runs.get(index as usize).map(|r| r.id.clone()))
        {
            store::open_workflow_run_by_id(&id);
        }
    };
    data_table("Run history")
        .test_id("runs-table")
        .flex_1()
        .min_h(px(0.0))
        .header_height(px(32.0))
        .row_height(px(54.0))
        .columns(vec![
            column("run", "Run", 160.0, 1.0),
            column("source", "Workflow and source", 150.0, 1.0),
            column("status", "Status", 120.0, 0.0),
            column("timing", "Timing and usage", 180.0, 0.5),
            column("delete", "Actions", 104.0, 0.0),
        ])
        .data(move || {
            page.with(|page| {
                let runs = &page.runs;
                let now = current_unix_seconds();
                DataTableRows::new(runs.len())
                    .texts(
                        "run",
                        runs.iter()
                            .map(|run| format!("#{} {}", run.run_number, run.title())),
                    )
                    .texts(
                        "source",
                        runs.iter().map(|run| match run.source_label() {
                            Some(source) => format!("{} · {source}", run.workflow_name),
                            None => run.workflow_name.clone(),
                        }),
                    )
                    .texts("status", runs.iter().map(store::ProjectRun::status_label))
                    .texts(
                        "delete",
                        runs.iter()
                            .map(|r| if can_delete(r) { "Delete Run…" } else { "" }),
                    )
                    .texts(
                        "timing",
                        runs.iter().map(|run| {
                            let timing = run.timing_label(now);
                            match run.usage_label() {
                                Some(usage) => format!("{timing} · {usage}"),
                                None => timing,
                            }
                        }),
                    )
            })
        })
        .selection(move || {
            Some(selection(page.with(|page| {
                selected.with(|id| {
                    page.runs
                        .iter()
                        .position(|run| Some(&run.id) == id.as_ref())
                })
            })))
        })
        .on_selection_change(move |next: &Option<DataTableSelection>| {
            let id = next.and_then(|s| s.row).and_then(|index| {
                page.with_untracked(|page| page.runs.get(index as usize).map(|r| r.id.clone()))
            });
            selected.set(id);
        })
        .on_row_press(move |press: &DataTablePress| {
            if press.column == Some(4) {
                if let Some(id) = page.with_untracked(|p| {
                    p.runs
                        .get(press.row as usize)
                        .filter(|r| can_delete(r))
                        .map(|r| r.id.clone())
                }) {
                    confirm_delete(&id);
                }
            } else {
                open(press.row);
            }
        })
        .on_row_activate(move |index: &u32| open(*index))
        .render_cell(move |cell: &DataTableCell| {
            page.with_untracked(|page| {
                page.runs
                    .get(cell.row as usize)
                    .map_or_else(|| view().into_element(), |run| run_cell(run, cell))
            })
        })
        .empty(dynamic(move || {
            let Some(message) = page.with(store::RunsPage::empty_message) else {
                return view();
            };
            let no_runs = page.with(|page| page.project_total == 0);
            let mut empty = view()
                .test_id(if no_runs {
                    "runs-empty"
                } else {
                    "runs-no-match"
                })
                .py(px(18.0))
                .gap(px(10.0))
                .items_start()
                .child(
                    text(message)
                        .text_size(px(12.5))
                        .text_color(palette::text_muted()),
                );
            if !no_runs {
                empty = empty.child(plain_button(
                    "runs-no-match-clear",
                    "Clear Filters",
                    store::clear_runs_filters,
                ));
            }
            empty
        }))
}

fn run_cell(run: &store::ProjectRun, cell: &DataTableCell) -> AnyElement {
    let id = format!("runs-row-{}", run.run_number);
    let content = text(cell.text.clone())
        .number_of_lines(2)
        .text_size(px(11.5));
    let field = cell.key.as_str();
    let content = match field {
        "run" => {
            let mut title = view().min_w(px(0.0)).flex_1().child(
                text(run.title().to_owned())
                    .shrink_and_truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            );
            if let Some(label) = &run.account_summary {
                title = title.child(
                    text(label.clone())
                        .shrink_and_truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                );
            }
            return view()
                .test_id(&id)
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    text(format!("#{}", run.run_number))
                        .flex_shrink_0()
                        .tabular_nums()
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                )
                .child(title)
                .into_element();
        }
        "status" => content
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(run_status_color(run.state)),
        "delete" if can_delete(run) => content
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::link_blue()),
        "timing" => content.tabular_nums().text_color(palette::text_muted()),
        _ => content.text_color(palette::text_secondary()),
    };
    view()
        .test_id(&format!("{id}-{field}"))
        .child(content)
        .into_element()
}

/// The pages of the runs: Previous, the pages around the one shown, and Next. Each item's test id
/// is `runs-page-<number>`, `runs-page-previous` or `runs-page-next`.
fn pages(page: Memo<store::RunsPage>) -> impl IntoElement {
    view()
        .test_id("runs-pagination")
        .flex_row()
        .items_center()
        .justify_center()
        .child(
            pagination()
                .page(move || page.with(|page| page.page as u32 + 1))
                .total_pages(move || page.with(|page| page.page_count as u32))
                .visible_pages(7)
                .accessibility_label("Run history pages")
                .previous_accessibility_label("Previous page")
                .next_accessibility_label("Next page")
                .render_item(|state: &PaginationItemState| page_item(state))
                .on_change(|to: &u32| store::set_runs_page((*to as usize).saturating_sub(1)))
                .gap(px(4.0)),
        )
}

/// An item of the pages, as `state` says it is.
fn page_item(state: &PaginationItemState) -> AnyElement {
    let (test_id, label) = match state.kind {
        PaginationItemKind::Previous => (
            "runs-page-previous".to_owned(),
            "\u{2039} Previous".to_owned(),
        ),
        PaginationItemKind::Next => ("runs-page-next".to_owned(), "Next \u{203a}".to_owned()),
        PaginationItemKind::Page => (format!("runs-page-{}", state.page), state.page.to_string()),
        PaginationItemKind::Ellipsis => (
            format!("runs-page-gap-{}", state.start.unwrap_or(state.page)),
            "\u{2026}".to_owned(),
        ),
    };
    let current = state.current;
    let ellipsis = state.kind == PaginationItemKind::Ellipsis;
    view()
        .test_id(&test_id)
        .min_w(px(28.0))
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if current {
            palette::nav_active_bg()
        } else if ellipsis {
            palette::transparent()
        } else {
            palette::border_color()
        })
        .bg(if current {
            palette::nav_active_bg()
        } else if ellipsis {
            palette::transparent()
        } else {
            palette::control_bg()
        })
        .when(state.disabled, |v| v.opacity(0.4))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(if current {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .tabular_nums()
                .text_color(if current {
                    palette::nav_active_fg()
                } else {
                    palette::text_primary()
                }),
        )
        .into_element()
}

fn can_delete(run: &store::ProjectRun) -> bool {
    run.kind == store::ProjectRunKind::Saved && run.state.is_terminal() && !store::demo_mode()
}

fn confirm_delete(id: &str) {
    let review = match store::review_run_deletion(id) {
        Ok(review) => review,
        Err(why) => return store::set_status_message(why),
    };
    let run = &review.impact;
    let mut detail = format!(
        "{} · {}. This can’t be undone. Bruk will remove the history, previews, tool results and edits, final diff, reviews, drafts, Seen marks, local artifacts, Retry Step, audit evidence and delivery queue.\n\nTokens and cost stay in totals. Protected worktrees and branches, saved copies, delivered records and all other runs stay.",
        run.project, run.workflow
    );
    if let Some(warning) = &run.audit_warning {
        detail.push_str(&format!("\n\n{warning}"));
    }
    if run.pending_archives != 0 {
        detail.push_str(&format!(
            "\n\nPending artifact deliveries to remove: {}.",
            run.pending_archives
        ));
    }
    factory_ui_common::confirmation::confirm_destructive(
        format!("Delete Run #{}?", run.number),
        detail,
        "Delete Run",
        move || review.delete(),
    );
}

//! A project's Run history (BRUK-218): every run of the selected project in one list, a page at a
//! time, narrowed by status, workflow and search. Pressing a run opens it in the run view.

use factory_types::current_unix_seconds;
use factory_workflows::RunExecutionState;
use nsh_base::{
    PaginationItemKind, PaginationItemState, SelectItem, SelectValue, button, input, pagination,
    select,
};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

/// The workflow filter's value for every workflow.
const ALL_WORKFLOWS_VALUE: &str = "__all_workflows__";
/// The widest a picker's button grows: a longer value, such as a long workflow name, is cut with
/// an ellipsis (BRUK-234).
const PICKER_MAX_WIDTH: f32 = 240.0;

/// The color a run's status says itself in, wherever runs are listed.
pub fn run_status_color(state: RunExecutionState) -> AdaptiveColor {
    match state {
        RunExecutionState::Running | RunExecutionState::Paused => palette::link_blue(),
        RunExecutionState::NeedsApproval => palette::workflow_now_amber(),
        RunExecutionState::Succeeded => palette::success_text(),
        RunExecutionState::Failed | RunExecutionState::Stopped => palette::destructive_text(),
        RunExecutionState::Frozen
        | RunExecutionState::NeedsSignIn
        | RunExecutionState::TimedOut
        | RunExecutionState::SettingsChanged
        | RunExecutionState::Interrupted
        | RunExecutionState::MergeConflict => palette::pill_warning_text(),
    }
}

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
    let mut statuses = view().flex_row().items_center().gap(px(6.0));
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
                    input()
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
    button()
        .test_id(&format!("runs-filter-{}", status.value()))
        .accessibility_label(status.label())
        .on_press(move || store::set_runs_status_filter(status))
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
                .child(page_size_picker(page)),
        )
        .child(
            scroll().flex_1().child(
                view()
                    .gap(px(6.0))
                    .child(dynamic(move || {
                        let Some(message) = page.with(store::RunsPage::empty_message) else {
                            return view().into_element();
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
                        empty.into_element()
                    }))
                    .child(each(
                        move || page.with(|page| page.runs.clone()),
                        |run: &store::ProjectRun| run.id.clone(),
                        |run, _| run_row(run),
                    )),
            ),
        )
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

/// One of the project's runs: its number and what it's called, its status, its workflow, issue
/// and branch, when it started and how long it took, and what it used. Pressing it opens it in the
/// run view, wherever it is. Its test id is `runs-row-<number>`, and its parts' `-status`,
/// `-source` and `-timing` after it.
fn run_row(run: ReadSignal<store::ProjectRun>) -> impl IntoElement {
    let first = run.get_untracked();
    let test_id = format!("runs-row-{}", first.run_number);
    let id = first.id.clone();
    button()
        .test_id(&test_id)
        .accessibility_label(format!(
            "Open run #{} {}",
            first.run_number, first.workflow_name
        ))
        .on_press(move || store::open_workflow_run_by_id(&id))
        .flex_row()
        .items_center()
        .gap(px(14.0))
        .px(px(12.0))
        .py(px(9.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(3.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(move || run.with(|run| format!("#{}", run.run_number)))
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            text(move || run.with(|run| run.title().to_owned()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text(move || {
                        run.with(|run| match run.source_label() {
                            Some(source) => format!("{} \u{b7} {source}", run.workflow_name),
                            None => run.workflow_name.clone(),
                        })
                    })
                    .test_id(&format!("{test_id}-source"))
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .flex_shrink_0()
                .items_end()
                .gap(px(3.0))
                .child(
                    text(move || run.with(store::ProjectRun::status_label))
                        .test_id(&format!("{test_id}-status"))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || run.with(|run| run_status_color(run.state))),
                )
                .child(
                    text(move || {
                        run.with(|run| {
                            let timing = run.timing_label(current_unix_seconds());
                            match run.usage_label() {
                                Some(usage) => format!("{timing} \u{b7} {usage}"),
                                None => timing,
                            }
                        })
                    })
                    .test_id(&format!("{test_id}-timing"))
                    .text_size(px(11.0))
                    .tabular_nums()
                    .text_color(palette::text_muted()),
                ),
        )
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
            AdaptiveColor::TRANSPARENT
        } else {
            palette::border_color()
        })
        .bg(if current {
            palette::nav_active_bg()
        } else if ellipsis {
            AdaptiveColor::TRANSPARENT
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

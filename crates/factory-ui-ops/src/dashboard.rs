//! Dashboard landing page: KPI overview, daily token usage chart/table, project & provider
//! breakdowns, project activity table, highest token runs, wait latency, and insights.

use factory_config::PreferencesTab;
use factory_storage::{
    DashboardInsight, DashboardSnapshot, HighTokenRun, ProjectActivityRow, ProjectTokens,
    ProviderUsage, TokenBucket, format_axis_tokens, format_currency, format_tenths_hours,
    format_tokens, format_wait_minutes,
};
use factory_types::{ProjectColor, format_cost_cents};
use nsh_base::button;
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

const RIGHT_COLUMN_WIDTH: f32 = 344.0;
const CHART_PLOT_HEIGHT: f32 = 196.0;
/// Fits y-axis labels such as "27.5M" on one line.
const CHART_AXIS_WIDTH: f32 = 50.0;
/// The least the "Projects worked on" table's Project column keeps in a narrow window: room for a
/// project's dot, a source such as "· Local runner" and the start of its name. The column takes
/// the room the numeric columns leave it, and past this least width they give up room instead
/// (BRUK-243).
const PROJECT_COLUMN_MIN_WIDTH: f32 = 140.0;

/// One of the "Projects worked on" table's numeric columns, the same in its heading and in each
/// row: `width` wide while the row has room, and in a narrower window giving up room down to
/// `min_width`, room for the values it shows, so every column stays in the card beside the
/// Project column (BRUK-243).
#[derive(Clone, Copy)]
struct NumericColumn {
    heading: &'static str,
    /// Ends the test ids of the column's heading and cells.
    key: &'static str,
    width: f32,
    min_width: f32,
}

/// The "Projects worked on" table's numeric columns, left to right.
const NUMERIC_COLUMNS: [NumericColumn; 6] = [
    NumericColumn {
        heading: "Work items processed",
        key: "work-items",
        width: 128.0,
        min_width: 44.0,
    },
    NumericColumn {
        heading: "PRs merged",
        key: "prs",
        width: 84.0,
        min_width: 44.0,
    },
    NumericColumn {
        heading: "Runs",
        key: "runs",
        width: 56.0,
        min_width: 36.0,
    },
    NumericColumn {
        heading: "Chats",
        key: "chats",
        width: 56.0,
        min_width: 36.0,
    },
    NumericColumn {
        heading: "Succeeded",
        key: "succeeded",
        width: 92.0,
        min_width: 72.0,
    },
    NumericColumn {
        heading: "Cost",
        key: "cost",
        width: 76.0,
        min_width: 64.0,
    },
];

/// Main scrollable Dashboard canvas matching the reference overview layout.
pub fn dashboard_view() -> impl IntoElement {
    static FIRST_BUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let _boot_span =
        factory_logging::boot_log::once_span("boot.ui.dashboard_first_build", &FIRST_BUILD);
    // Memoize the dashboard inputs so store updates that leave them alone (such as background
    // provider probes or usage refreshes completing after boot) do not tear down and rebuild the
    // canvas.
    let dashboard_state = computed(|| {
        (
            store::dashboard_snapshot(),
            store::tokens_show_table(),
            store::project_ids().is_empty(),
        )
    });
    scroll()
        .test_id("dashboard")
        .flex_1()
        .bg(palette::canvas_bg())
        .child(dynamic(move || {
            let (snap, show_table, no_projects) = dashboard_state.get();

            if snap.is_empty() && no_projects {
                return dashboard_empty_state().into_element();
            }

            view()
                .flex_1()
                .p(px(18.0))
                .gap(px(14.0))
                .child(kpi_row(&snap))
                .child(
                    view()
                        .flex_row()
                        .items_stretch()
                        .gap(px(14.0))
                        .child(tokens_per_day_card(&snap, show_table))
                        .child(tokens_by_project_card(&snap)),
                )
                .child(
                    view()
                        .flex_row()
                        .items_start()
                        .gap(px(14.0))
                        .child(projects_worked_on_card(&snap))
                        .child(highest_token_runs_card(&snap)),
                )
                // Both cards give up room when the row is too narrow for what they hold, so they
                // stay inside it and the wait figures shrink inside theirs (BRUK-243).
                .child(
                    view()
                        .flex_row()
                        .items_stretch()
                        .gap(px(14.0))
                        .child(wait_time_card(&snap))
                        .child(worth_a_look_card(&snap)),
                )
                .into_element()
        }))
}

fn dashboard_empty_state() -> impl IntoElement {
    view()
        .test_id("dashboard-empty-state")
        .flex_1()
        .items_center()
        .justify_center()
        .px(px(28.0))
        .py(px(64.0))
        .child(
            card()
                .w(px(520.0))
                .p(px(28.0))
                .items_center()
                .gap(px(14.0))
                .child(
                    view()
                        .w(px(44.0))
                        .h(px(44.0))
                        .rounded(px(11.0))
                        .bg(palette::subtle_surface_bg())
                        .border_1()
                        .border_color(palette::divider_color())
                        .items_center()
                        .justify_center()
                        .child(icons::dashboard(palette::text_secondary())),
                )
                .child(
                    view()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            text("Welcome to Bruk")
                                .text_size(px(18.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(
                                "Register a local repository, connect an AI provider, and run workflows to see activity, token usage, and latency metrics here.",
                            )
                            .text_center()
                            .text_size(px(13.0))
                            .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    view()
                        .pt(px(4.0))
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            button()
                                .test_id("dashboard-empty-register-project")
                                .accessibility_label("Register a Project")
                                .on_press(store::open_register_project)
                                .h(px(34.0))
                                .px(px(15.0))
                                .rounded(px(8.0))
                                .bg(palette::nav_active_bg())
                                .items_center()
                                .justify_center()
                                .active(|s| s.opacity(0.85))
                                .child(
                                    text("Register a Project")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::nav_active_fg()),
                                ),
                        )
                        .child(
                            button()
                                .test_id("dashboard-empty-providers")
                                .accessibility_label("Configure Providers")
                                .on_press(|| store::open_preferences_tab(PreferencesTab::Providers))
                                .h(px(34.0))
                                .px(px(14.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.8))
                                .child(
                                    text("Configure Providers…")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(when(
                            factory_flags::machines,
                            empty_state_machines_button,
                        )),
                )
                .child(
                    view()
                        .w_full()
                        .pt(px(10.0))
                        .mt(px(4.0))
                        .border_t_1()
                        .border_color(palette::divider_color())
                        .items_center()
                        .child(
                            text(
                                "Want to preview visuals with sample data? Enable Demo Mode in the Bruk menu.",
                            )
                            .text_center()
                            .text_size(px(11.5))
                            .text_color(palette::text_muted()),
                        ),
                ),
        )
}

fn empty_state_machines_button() -> impl IntoElement {
    button()
        .test_id("dashboard-empty-machines")
        .accessibility_label("Add a Machine")
        .on_press(store::open_machines)
        .h(px(34.0))
        .px(px(14.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .items_center()
        .justify_center()
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text("Machines")
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

fn card() -> View {
    view()
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
}

// --- Row 1: 6 KPI Cards -----------------------------------------------------------------

fn kpi_row(snap: &DashboardSnapshot) -> impl IntoElement {
    let runs_sub = format!(
        "{} succeeded · {} failed",
        snap.succeeded_runs, snap.failed_runs
    );
    let cost_sub = if snap.cost_unreported {
        format!(
            "Only what reported one · {} billed",
            format_currency(snap.billed_cost_cents)
        )
    } else {
        format!("{} billed", format_currency(snap.billed_cost_cents))
    };

    view()
        .flex_row()
        .items_stretch()
        .gap(px(12.0))
        .child(kpi_card(
            "Work items processed",
            snap.work_items_processed.to_string(),
            snap.work_items_delta_text.clone(),
        ))
        .child(kpi_card(
            "Pull requests merged",
            snap.prs_merged.to_string(),
            snap.prs_delta_text.clone(),
        ))
        .child(kpi_card("Runs", snap.total_runs.to_string(), runs_sub))
        .child(kpi_card(
            "Tokens used",
            format_tokens(snap.total_tokens),
            snap.tokens_delta_text.clone(),
        ))
        .child(kpi_card(
            "Reported cost",
            format_currency(snap.est_cost_cents),
            cost_sub,
        ))
        .child(kpi_card(
            "Agent working time",
            format_tenths_hours(snap.working_time_tenths_hours),
            "Across all runs".to_owned(),
        ))
}

fn kpi_card(label: &'static str, value: String, subtitle: String) -> impl IntoElement {
    card()
        .flex_1()
        .min_w(px(0.0))
        .px(px(14.0))
        .py(px(13.0))
        .gap(px(5.0))
        .child(
            text(label)
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::NORMAL)
                .text_color(palette::text_muted()),
        )
        .child(
            text(value)
                .truncate()
                .text_size(px(26.0))
                .font_weight(FontWeight::BOLD)
                .tabular_nums()
                .text_color(palette::text_primary()),
        )
        .child(
            text(subtitle)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

// --- Row 2 Left: Tokens per day ---------------------------------------------------------

fn tokens_per_day_card(snap: &DashboardSnapshot, show_table: bool) -> impl IntoElement {
    // One entry for each project that used tokens in the period, however many: entries that
    // don't fit beside the title go on to more lines, so the legend never runs over the title,
    // and a name too long for a line of its own is cut with an ellipsis (BRUK-243).
    let mut legend = view()
        .test_id("dashboard-tokens-legend")
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_x(px(12.0))
        .gap_y(px(6.0));
    for (index, project) in snap.project_tokens.iter().enumerate() {
        legend = legend.child(legend_item(index, &project.project_name, project.color));
    }

    // A live period always has its days or weeks, used or not.
    let has_buckets = snap.total_tokens > 0;
    let toggle_label = if show_table {
        "Show chart"
    } else {
        "Show table"
    };

    let mut header_right = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(14.0))
        .child(legend);
    if has_buckets {
        header_right = header_right.child(
            button()
                .on_press(store::toggle_tokens_show_table)
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(4.5))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text(toggle_label)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    card()
        .test_id("dashboard-tokens-per-day")
        .flex_1()
        .min_w(px(0.0))
        .p(px(16.0))
        .gap(px(14.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text("Tokens per day")
                        .test_id("dashboard-tokens-per-day-title")
                        .flex_shrink_0()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(header_right),
        )
        .child(if !has_buckets {
            view()
                .h(px(CHART_PLOT_HEIGHT))
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .child(
                    text("No token usage in this period")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                )
                .child(
                    text("Daily token consumption by project will appear here once runs execute.")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                )
                .into_element()
        } else if show_table {
            tokens_table_view(snap).into_element()
        } else {
            tokens_chart_view(snap).into_element()
        })
}

/// A project's entry in the "Tokens per day" legend, the `index`th: its dot and its name, which
/// is cut with an ellipsis when the entry is alone on a line too narrow for it.
fn legend_item(index: usize, name: &str, color: ProjectColor) -> impl IntoElement {
    view()
        .test_id(&format!("dashboard-tokens-legend-{index}"))
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(project_dot(color))
        .child(
            text(name.to_owned())
                .shrink_and_truncate()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn tokens_chart_view(snap: &DashboardSnapshot) -> impl IntoElement {
    let max_tokens = snap.chart_max_tokens.max(1);
    let mid_tokens = max_tokens / 2;
    let bar_width = if snap.buckets.len() <= 4 { 52.0 } else { 36.0 };

    let mut bars_row = view()
        .absolute()
        .top(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .left(px(0.0))
        .flex_row()
        .items_end()
        .px(px(12.0));

    let mut x_axis_row = view().flex_row().flex_1().min_w(px(0.0)).px(px(12.0));

    for bucket in &snap.buckets {
        bars_row = bars_row.child(stacked_bar_column(bucket, max_tokens, bar_width));
        x_axis_row = x_axis_row.child(
            view().flex_1().min_w(px(0.0)).items_center().child(
                text(bucket.label.clone())
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            ),
        );
    }

    view()
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .items_stretch()
                .child(
                    view()
                        .w(px(CHART_AXIS_WIDTH))
                        .flex_shrink_0()
                        .h(px(CHART_PLOT_HEIGHT))
                        .pr(px(10.0))
                        .justify_between()
                        .items_end()
                        .child(axis_tick(format_axis_tokens(max_tokens)))
                        .child(axis_tick(format_axis_tokens(mid_tokens)))
                        .child(axis_tick("0".to_owned())),
                )
                .child(
                    view()
                        .flex_1()
                        .h(px(CHART_PLOT_HEIGHT))
                        .relative()
                        .child(
                            view()
                                .absolute()
                                .top(px(0.0))
                                .right(px(0.0))
                                .bottom(px(0.0))
                                .left(px(0.0))
                                .justify_between()
                                .child(gridline())
                                .child(gridline())
                                .child(gridline()),
                        )
                        .child(bars_row),
                ),
        )
        .child(view().flex_row().pl(px(CHART_AXIS_WIDTH)).child(x_axis_row))
}

fn axis_tick(label: String) -> impl IntoElement {
    text(label)
        .truncate()
        .text_size(px(11.0))
        .tabular_nums()
        .text_color(palette::text_muted())
}

fn gridline() -> impl IntoElement {
    view().w_full().h(px(1.0)).bg(palette::gridline_color())
}

fn stacked_bar_column(bucket: &TokenBucket, max_tokens: u64, bar_width: f32) -> impl IntoElement {
    // Non-zero segments stacked bottom-to-top (first project at bottom, last at top).
    let non_zero: Vec<&ProjectTokens> = bucket.segments.iter().filter(|s| s.tokens > 0).collect();

    let mut stack = view()
        .w(px(bar_width))
        .gap(px(2.0))
        .items_stretch()
        .justify_end();

    // Render from top segment down to bottom segment.
    for (idx, seg) in non_zero.iter().rev().enumerate() {
        let is_top = idx == 0;
        let is_bottom = idx + 1 == non_zero.len();
        let raw_height = (seg.tokens as f32 / max_tokens as f32) * (CHART_PLOT_HEIGHT - 2.0);
        let seg_height = raw_height.max(3.5);

        let mut bar_seg = view()
            .w_full()
            .h(px(seg_height))
            .bg(palette::project_color(seg.color));

        if is_top && is_bottom {
            bar_seg = bar_seg.rounded_t(px(4.0)).rounded_b(px(1.0));
        } else if is_top {
            bar_seg = bar_seg.rounded_t(px(4.0)).rounded_b(px(1.5));
        } else if is_bottom {
            bar_seg = bar_seg.rounded_t(px(1.5));
        } else {
            bar_seg = bar_seg.rounded(px(1.5));
        }

        stack = stack.child(bar_seg);
    }

    view()
        .flex_1()
        .h_full()
        .items_center()
        .justify_end()
        .child(stack)
}

fn tokens_table_view(snap: &DashboardSnapshot) -> impl IntoElement {
    let project_names: Vec<String> = snap
        .project_tokens
        .iter()
        .map(|p| p.project_name.clone())
        .collect();

    let mut header = view()
        .flex_row()
        .items_center()
        .pb(px(8.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            text("Period")
                .w(px(64.0))
                .flex_shrink_0()
                .truncate()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        );

    for name in &project_names {
        header = header.child(
            text(name.clone())
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_right()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_muted()),
        );
    }

    header = header.child(
        text("Total")
            .w(px(76.0))
            .flex_shrink_0()
            .text_right()
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_muted()),
    );

    let mut rows = view();
    for (idx, bucket) in snap.buckets.iter().enumerate() {
        let mut row = view().flex_row().items_center().py(px(7.0)).child(
            text(bucket.label.clone())
                .w(px(64.0))
                .flex_shrink_0()
                .truncate()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        );

        if idx + 1 < snap.buckets.len() {
            row = row.border_b_1().border_color(palette::divider_color());
        }

        for name in &project_names {
            let value = bucket
                .segments
                .iter()
                .find(|s| &s.project_name == name)
                .map(|s| s.tokens)
                .unwrap_or(0);
            row = row.child(
                text(format_tokens(value))
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_right()
                    .tabular_nums()
                    .text_size(px(12.5))
                    .text_color(palette::text_secondary()),
            );
        }

        row = row.child(
            text(format_tokens(bucket.total_tokens))
                .w(px(76.0))
                .flex_shrink_0()
                .text_right()
                .tabular_nums()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );

        rows = rows.child(row);
    }

    view().child(header).child(rows)
}

// --- Row 2 Right: Tokens by project -----------------------------------------------------

fn tokens_by_project_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let max_project = snap
        .project_tokens
        .iter()
        .map(|p| p.tokens)
        .max()
        .unwrap_or(1)
        .max(1);

    let max_provider = snap
        .providers
        .iter()
        .map(|p| p.tokens)
        .max()
        .unwrap_or(1)
        .max(1);

    let mut project_bars = view().gap(px(12.0));
    if snap.project_tokens.is_empty() {
        project_bars = project_bars.child(
            text("No project token usage yet.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    } else {
        for item in &snap.project_tokens {
            project_bars = project_bars.child(project_token_bar_row(item, max_project));
        }
    }

    let mut provider_bars = view().gap(px(8.0));
    if snap.providers.is_empty() {
        provider_bars = provider_bars.child(
            text("No provider usage recorded yet.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    } else {
        for provider in &snap.providers {
            provider_bars = provider_bars.child(provider_usage_row(provider, max_provider));
        }
    }

    card()
        .w(px(RIGHT_COLUMN_WIDTH))
        .flex_shrink_0()
        .p(px(16.0))
        .gap(px(14.0))
        .child(
            text("Tokens by project")
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(project_bars)
        .child(view().w_full().h(px(1.0)).bg(palette::divider_color()))
        .child(
            view()
                .gap(px(9.0))
                .child(
                    text("By provider")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                )
                .child(provider_bars),
        )
        .child(
            text(snap.provider_footnote.clone())
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        )
}

fn project_token_bar_row(item: &ProjectTokens, max_tokens: u64) -> impl IntoElement {
    let fraction = if item.tokens == 0 {
        0.0
    } else {
        (item.tokens as f32 / max_tokens as f32).clamp(0.05, 1.0)
    };

    view()
        .gap(px(5.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    text(item.project_name.clone())
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_shrink_0()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(format_tokens(item.tokens))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .tabular_nums()
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(format!("{}%", item.share_pct))
                                .w(px(38.0))
                                .truncate()
                                .text_right()
                                .text_size(px(12.0))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
        .child(
            view().w_full().h(px(8.0)).flex_row().child(
                view()
                    .h_full()
                    .w(relative(fraction))
                    .rounded_full()
                    .bg(palette::project_color(item.color)),
            ),
        )
}

fn provider_usage_row(provider: &ProviderUsage, max_tokens: u64) -> impl IntoElement {
    let fraction = if provider.tokens == 0 {
        0.0
    } else {
        (provider.tokens as f32 / max_tokens as f32).clamp(0.05, 1.0)
    };

    view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            text(provider.provider_name.clone())
                .w(px(74.0))
                .flex_shrink_0()
                .truncate()
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        )
        .child(
            view().flex_1().min_w(px(0.0)).h(px(7.0)).flex_row().child(
                view()
                    .h_full()
                    .w(relative(fraction * 0.88))
                    .rounded_full()
                    .bg(palette::provider_bar_fill()),
            ),
        )
        .child(
            text(format_tokens(provider.tokens))
                .min_w(px(40.0))
                .flex_shrink_0()
                .text_right()
                .tabular_nums()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

// --- Row 3 Left: Projects worked on -----------------------------------------------------

fn projects_worked_on_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let mut rows = view();
    if snap.project_rows.is_empty() {
        rows = rows.child(
            view().py(px(18.0)).items_center().child(
                text("No projects worked on yet.")
                    .text_size(px(12.5))
                    .text_color(palette::text_muted()),
            ),
        );
    } else {
        for (idx, row) in snap.project_rows.iter().enumerate() {
            let is_last = idx + 1 == snap.project_rows.len();
            rows = rows.child(project_activity_row(row, idx, is_last));
        }
    }

    // The headings line up with the rows' cells: the same side padding, and the same columns.
    let mut header = view()
        .test_id("dashboard-projects-header")
        .flex_row()
        .items_center()
        .px(px(4.0))
        .pb(px(8.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            table_col_header("Project")
                .test_id("dashboard-projects-heading-project")
                .flex_1()
                .min_w(px(PROJECT_COLUMN_MIN_WIDTH)),
        );
    for column in NUMERIC_COLUMNS {
        header = header.child(table_num_header(column));
    }

    card()
        .test_id("dashboard-projects")
        .flex_1()
        .min_w(px(0.0))
        .p(px(16.0))
        .gap(px(10.0))
        .child(
            text("Projects worked on")
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(header)
        .child(rows)
        .child(
            text("Work items processed includes open and closed issues and pull requests. Each counts once if a run succeeded this period.")
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        )
}

fn table_col_header(label: &'static str) -> Text {
    text(label)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_muted())
        .truncate()
}

/// Right-aligned heading over a numeric column, cut with an ellipsis when a narrow window leaves
/// its column too little room for it.
fn table_num_header(column: NumericColumn) -> Text {
    numeric_column_width(table_col_header(column.heading), column)
        .test_id(&format!("dashboard-projects-heading-{}", column.key))
        .text_right()
}

/// Right-aligned numeric cell in the projects table.
fn table_num_cell(value: String, column: NumericColumn) -> Text {
    numeric_column_width(text(value), column)
        .text_right()
        .tabular_nums()
        .text_size(px(12.5))
        .text_color(palette::text_primary())
}

/// Gives a heading or cell of a numeric column the column's width: `column.width` while its row
/// has room, shrinking down to `column.min_width` in a narrower window, and cut with an ellipsis
/// when what it says is wider than that.
fn numeric_column_width(cell: Text, column: NumericColumn) -> Text {
    cell.shrink_and_truncate()
        .basis(px(column.width))
        .min_w(px(column.min_width))
}

/// A project's row in "Projects worked on", the `index`th: its name and source, and a cell for
/// each numeric column. A long name is cut with an ellipsis before its source, which stays whole.
fn project_activity_row(row: &ProjectActivityRow, index: usize, is_last: bool) -> impl IntoElement {
    let project_name = row.project_name.clone();
    let toggle_filter = move || {
        let current = store::dashboard_project_filter();
        if current.as_deref() == Some(project_name.as_str()) {
            store::set_dashboard_project_filter(None);
        } else {
            store::set_dashboard_project_filter(Some(project_name.clone()));
        }
    };

    let succeeded_text = if row.runs == 0 {
        "0 · 0%".to_owned()
    } else {
        format!("{} · {}%", row.succeeded, row.success_rate_pct())
    };

    let test_id = format!("dashboard-project-{index}");
    let mut container = button()
        .test_id(&test_id)
        .accessibility_label(format!("Filter by {}", row.project_name))
        .on_press(toggle_filter)
        .flex_row()
        .items_center()
        .py(px(10.0))
        .px(px(4.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            view()
                .test_id(&format!("{test_id}-project"))
                .flex_1()
                .min_w(px(PROJECT_COLUMN_MIN_WIDTH))
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(project_dot(row.color))
                .child(
                    text(row.project_name.clone())
                        .test_id(&format!("{test_id}-name"))
                        .shrink_and_truncate()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(format!("· {}", row.source))
                        .test_id(&format!("{test_id}-source"))
                        .flex_shrink_0()
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        );
    let values = [
        row.work_items_processed.to_string(),
        row.prs_merged.to_string(),
        row.runs.to_string(),
        row.chats.to_string(),
        succeeded_text,
        format_cost_cents(row.est_cost_cents, row.cost_is_estimate),
    ];
    for (column, value) in NUMERIC_COLUMNS.into_iter().zip(values) {
        container = container
            .child(table_num_cell(value, column).test_id(&format!("{test_id}-{}", column.key)));
    }

    if !is_last {
        container = container
            .border_b_1()
            .border_color(palette::divider_color());
    }

    container
}

// --- Row 3 Right: Highest token runs & chats --------------------------------------------

fn highest_token_runs_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let mut list = view().gap(px(9.0));
    if snap.highest_token_runs.is_empty() {
        list = list.child(
            text("No runs or chats have used tokens in this selection.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    } else {
        for run in &snap.highest_token_runs {
            list = list.child(high_token_run_item(run));
        }
    }

    card()
        .w(px(RIGHT_COLUMN_WIDTH))
        .flex_shrink_0()
        .p(px(16.0))
        .gap(px(12.0))
        .child(
            text("Highest token runs & chats")
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(list)
}

fn high_token_run_item(run: &HighTokenRun) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .p(px(11.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .child(
            view()
                .w(px(20.0))
                .h(px(20.0))
                .mt(px(1.0))
                .rounded_full()
                .bg(palette::rank_badge_bg())
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    text(run.rank.to_string())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(3.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            text(run.title.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(format_tokens(run.tokens))
                                .flex_shrink_0()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::BOLD)
                                .tabular_nums()
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text(format!("{} · {}", run.project_name, run.subtitle))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                )
                .child(
                    text(if run.is_chat {
                        format!(
                            "{} · {}",
                            format_cost_cents(run.est_cost_cents, run.cost_is_estimate),
                            run.outcome_note
                        )
                    } else {
                        format!(
                            "{} · {} min · {}",
                            format_cost_cents(run.est_cost_cents, run.cost_is_estimate),
                            run.duration_minutes,
                            run.outcome_note
                        )
                    })
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                ),
        )
}

// --- Row 4 Left: Time agents waited on you ----------------------------------------------

fn wait_time_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let wait = &snap.wait_metrics;
    let median_display = if wait.requests_answered == 0 {
        "—".to_owned()
    } else {
        format_wait_minutes(wait.median_answer_minutes)
    };
    let longest_display = if wait.requests_answered == 0 {
        "—".to_owned()
    } else {
        format_wait_minutes(wait.longest_wait_minutes)
    };

    card()
        .test_id("dashboard-wait-time")
        .flex_grow(1.18)
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .p(px(16.0))
        .gap(px(14.0))
        .child(
            text("Time agents waited on you")
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .test_id("dashboard-wait-stats")
                .flex_row()
                .items_start()
                .min_w(px(0.0))
                .gap(px(32.0))
                .child(wait_stat("median", median_display, "Median answer time"))
                .child(wait_stat("longest", longest_display, "Longest wait"))
                .child(wait_stat(
                    "total",
                    format_tenths_hours(wait.total_waiting_tenths_hours),
                    "Agent time spent waiting",
                )),
        )
        .child(
            text(wait.summary_sentence())
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

/// A figure in "Time agents waited on you" and what it measures, `dashboard-wait-<key>`. In a card
/// too narrow for the three side by side, each gives up room and is cut with an ellipsis
/// (BRUK-243).
fn wait_stat(key: &str, value: String, label: &'static str) -> impl IntoElement {
    let test_id = format!("dashboard-wait-{key}");
    view()
        .test_id(&test_id)
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .gap(px(3.0))
        .child(
            text(value)
                .test_id(&format!("{test_id}-value"))
                .shrink_and_truncate()
                .text_size(px(21.0))
                .font_weight(FontWeight::BOLD)
                .tabular_nums()
                .text_color(palette::text_primary()),
        )
        .child(
            text(label)
                .test_id(&format!("{test_id}-label"))
                .shrink_and_truncate()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

// --- Row 4 Right: Worth a look ----------------------------------------------------------

fn worth_a_look_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let mut items = view().gap(px(8.0));
    if snap.insights.is_empty() {
        let empty_msg = if snap.has_activity() {
            "Everything looks healthy for this selection."
        } else {
            "No insights yet. Suggestions will appear here as workflows run."
        };
        items = items.child(
            text(empty_msg)
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    } else {
        for insight in &snap.insights {
            items = items.child(insight_row(insight));
        }
    }

    card()
        .test_id("dashboard-worth-a-look")
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .p(px(16.0))
        .gap(px(12.0))
        .child(
            text("Worth a look")
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(items)
}

fn insight_row(insight: &DashboardInsight) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .bg(palette::subtle_surface_bg())
        .child(
            view()
                .pt(px(1.5))
                .child(icons::alert_circle(palette::warning_icon())),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    text(insight.headline.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(insight.detail.clone())
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
}

pub fn project_dot(color: ProjectColor) -> impl IntoElement {
    view()
        .w(px(8.0))
        .h(px(8.0))
        .rounded(px(2.0))
        .flex_shrink_0()
        .bg(palette::project_color(color))
}

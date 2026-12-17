//! Dashboard landing page with current work above the selected period's usage and history.

mod live;

use std::rc::Rc;

use factory_config::PreferencesTab;
use factory_storage::{
    DashboardInsight, DashboardSnapshot, HighTokenRun, ProjectActivityRow, ProjectTokens,
    ProviderUsage, TokenBucket, format_axis_tokens, format_currency, format_tenths_hours,
    format_tokens, format_wait_minutes,
};
use factory_types::{ProjectColor, format_cost_cents};
use factory_ui_common::controls::{button, data_table};
use nsh_base::{
    DataTableAlign, DataTableCell, DataTableColumn, DataTableHeaderCell, DataTablePress,
    DataTableRows, DataTableSelection,
    plot::{
        AxisPlacement, BandScale, BarCornerRadii, PlotAccessibilityValue, Scale, TickFormat, bar,
        grid, plot, plot_axis,
    },
    table, table_body, table_cell, table_head, table_header, table_row,
};
use nsh_core::{
    element::{RowAccessor, Rows},
    geometry::Percentage,
    prelude::*,
};

use factory_store::{self as store, DashboardTarget};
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
        heading: "Work items",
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
    let snap = computed(|| Rc::new(store::dashboard_snapshot()));
    let empty = computed(move || snap.with(|s| s.is_empty()) && store::project_ids().is_empty());
    // Below the minimum width of the projects table and its neighboring card,
    // stack the cards. Measure the canvas so hiding the sidebar frees the space.
    let stacked = signal(false);
    scroll()
        .test_id("dashboard")
        .on_layout(move |bounds: &Bounds<Points>| {
            stacked.set(bounds.size.width.0 < 36.0 + 480.0 + 14.0 + RIGHT_COLUMN_WIDTH);
        })
        .flex_1()
        .bg(palette::canvas_bg())
        .child(dynamic(move || {
            if empty.get() {
                return dashboard_empty_state().into_element();
            }

            view()
                .flex_1()
                .p(px(18.0))
                .gap(px(14.0))
                .child(live::current_work())
                .child(
                    view()
                        .mt(px(6.0))
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_x(px(12.0))
                        .gap_y(px(4.0))
                        .child(
                            text("Usage and history")
                                .role(AccessibilityRole::Header)
                                .text_size(px(16.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(move || {
                                snap.with(|s| {
                                    format!("{} · {}", s.filter_label, s.date_range_label)
                                })
                            })
                            .shrink_and_truncate()
                            .text_size(px(13.0))
                            .text_color(palette::text_secondary()),
                        ),
                )
                .child(dynamic(move || kpi_row(&snap.get()).into_element()))
                .child(
                    view()
                        .flex_row()
                        .items_stretch()
                        .gap(px(14.0))
                        .style_when(stacked, |s| s.flex_col())
                        .child(dynamic(move || tokens_per_day_card(snap.get(), stacked)))
                        .child(dynamic(move || {
                            tokens_by_project_card(&snap.get(), stacked).into_element()
                        })),
                )
                .child(
                    view()
                        .flex_row()
                        .items_start()
                        .gap(px(14.0))
                        .style_when(stacked, |s| s.flex_col().items_stretch())
                        .child(projects_worked_on_card(snap, stacked))
                        .child(dynamic(move || {
                            highest_token_runs_card(&snap.get(), stacked).into_element()
                        })),
                )
                // Both cards give up room when the row is too narrow for what they hold, so they
                // stay inside it and the wait figures shrink inside theirs (BRUK-243).
                .child(
                    view()
                        .flex_row()
                        .items_stretch()
                        .gap(px(14.0))
                        .child(dynamic(move || wait_time_card(&snap.get()).into_element()))
                        .child(dynamic(move || {
                            worth_a_look_card(&snap.get()).into_element()
                        })),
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
        .py(px(36.0))
        .child(
            view()
                .w_full()
                .max_w(px(520.0))
                .gap(px(12.0))
                .child(crate::home_setup::welcome_header(
                    "Run coding agents on your projects. This dashboard will show their activity, token usage and costs.",
                ))
                .child(
                    setup_action(
                        "Register a Project",
                        "Clone a repository, create one or link an existing clone.",
                        icons::folder(palette::accent_text()),
                        true,
                    )
                    .test_id("dashboard-empty-register-project")
                    .on_press(store::open_register_project),
                )
                .child(
                    setup_action(
                        "Configure Providers…",
                        "Add an agent and sign in to your account.",
                        icons::providers(palette::accent_text()),
                        false,
                    )
                    .test_id("dashboard-empty-providers")
                    .on_press(|| store::open_preferences_tab(PreferencesTab::Providers)),
                )
                .child(when(factory_flags::machines, || {
                    setup_action(
                        "Add a Machine",
                        "Connect a remote machine to run your agents.",
                        icons::machines_toolbar(palette::accent_text()),
                        false,
                    )
                    .test_id("dashboard-empty-machines")
                    .on_press(store::open_machines)
                }))
                .child(
                    view()
                        .mt(px(6.0))
                        .pt(px(16.0))
                        .border_t_1()
                        .border_color(palette::border_color())
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            text("Explore sample projects and runs. You can turn off Demo Mode from the Bruk menu.")
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(13.0))
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            button()
                                .test_id("dashboard-empty-demo")
                                .on_press(|| store::set_demo_mode(true))
                                .rounded(px(8.0))
                                .px(px(12.0))
                                .py(px(8.0))
                                .flex_shrink_0()
                                .bg(palette::card_selected_bg())
                                .hover(|s| s.bg(palette::prefs_tab_active_bg()))
                                .active(|s| s.opacity(0.8))
                                .child(
                                    text("Try Demo Mode")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(palette::accent_text()),
                                ),
                        ),
                ),
        )
}

fn setup_action(
    title: &'static str,
    detail: &'static str,
    icon: impl IntoElement,
    primary: bool,
) -> nsh_base::ButtonElement {
    button()
        .accessibility_label(title)
        .accessibility_hint(detail)
        .flex_row()
        .items_center()
        .gap(px(14.0))
        .px(px(16.0))
        .py(px(15.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(if primary {
            palette::card_selected_border()
        } else {
            palette::border_color()
        })
        .bg(if primary {
            palette::card_selected_bg()
        } else {
            palette::card_bg()
        })
        .hover(|s| s.border_color(palette::card_selected_border()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .size(px(24.0))
                .items_center()
                .justify_center()
                .child(icon),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(3.0))
                .child(
                    text(title)
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(detail)
                        .text_size(px(13.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(icons::chevron_right(if primary {
            palette::accent_text()
        } else {
            palette::text_secondary()
        }))
}

fn card() -> View {
    view()
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
}

/// The same run may appear in all three places. Restore the link that
/// opened it, even if its position or rank has changed in the meantime.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Current,
    Tokens,
    Insight,
}

#[derive(Clone, Default)]
struct ReturnTo(Option<(Section, DashboardTarget)>);

fn dashboard_link(section: Section, target: DashboardTarget) -> nsh_base::ButtonElement {
    let prefix = match section {
        Section::Current => "live",
        Section::Tokens => "tokens",
        Section::Insight => "open",
    };
    let id = match &target {
        DashboardTarget::Run(id) => format!("run-{id}"),
        DashboardTarget::Setup { run_id, step_index } => format!("setup-{run_id}-{step_index}"),
        DashboardTarget::Chat(id) => format!("chat-{id}"),
        DashboardTarget::Request(id) => format!("request-{id}"),
    };
    let row = element_ref();
    let back = global::<ReturnTo>();
    if back.with_untracked(
        |back| matches!(&back.0, Some((from, to)) if *from == section && *to == target),
    ) {
        back.set(ReturnTo::default());
        nsh_core::element::after_answer(move || {
            row.focus();
            row.reveal(nsh_core::RevealOptions::default().animated(false));
        });
    }
    button()
        .test_id(&format!("dashboard-{prefix}-{id}"))
        .element_ref(&row)
        .accessibility_hint("Return to Dashboard with Shift-Command-D")
        .items_stretch()
        .rounded(px(8.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.8))
        .on_press(move || {
            back.set(ReturnTo(Some((section, target.clone()))));
            target.open();
        })
}

// --- Row 1: Activity and usage -----------------------------------------------------------------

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

    let activity = metric_group()
        .test_id("dashboard-activity")
        .child(metric(
            "Work items processed",
            snap.work_items_processed.to_string(),
            snap.work_items_delta_text.clone(),
        ))
        .child(view().w(px(1.0)).bg(palette::divider_color()))
        .child(
            metric(
                "Pull requests merged",
                snap.merge_coverage.display(snap.prs_merged),
                snap.prs_delta_text.clone(),
            )
            .test_id("dashboard-merges"),
        )
        .child(view().w(px(1.0)).bg(palette::divider_color()))
        .child(metric("Runs", snap.total_runs.to_string(), runs_sub));

    let usage = metric_group()
        .test_id("dashboard-usage")
        .child(metric(
            "Tokens used",
            format_tokens(snap.total_tokens),
            snap.tokens_delta_text.clone(),
        ))
        .child(view().w(px(1.0)).bg(palette::divider_color()))
        .child(metric(
            "Reported cost",
            format_currency(snap.est_cost_cents),
            cost_sub,
        ))
        .child(view().w(px(1.0)).bg(palette::divider_color()))
        .child(metric(
            "Agent working time",
            format_tenths_hours(snap.working_time_tenths_hours),
            "Across all runs".to_owned(),
        ));

    view()
        .flex_row()
        .flex_wrap()
        .items_stretch()
        .gap(px(14.0))
        .child(activity)
        .child(usage)
}

// Keep the three related figures together. The second group wraps as a unit.
fn metric_group() -> View {
    card()
        .basis(px(510.0))
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .flex_row()
        .py(px(15.0))
}

fn metric(label: &'static str, value: String, subtitle: String) -> View {
    view()
        .accessible(true)
        .label(format!("{label}, {value}, {subtitle}"))
        .flex_1()
        .min_w(px(0.0))
        .px(px(14.0))
        .gap(px(5.0))
        .child(
            text(label)
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(value)
                .truncate()
                .text_size(px(28.0))
                .font_weight(FontWeight::SEMIBOLD)
                .tabular_nums()
                .text_color(palette::text_primary()),
        )
        .child(
            text(subtitle)
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

// --- Row 2 Left: Tokens per day ---------------------------------------------------------

fn tokens_per_day_card(snap: Rc<DashboardSnapshot>, stacked: Signal<bool>) -> impl IntoElement {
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
        legend = legend.child(legend_item(index, project));
    }

    // A live period always has its days or weeks, used or not.
    let has_buckets = snap.total_tokens > 0;
    let toggle_label = || {
        if store::tokens_show_table() {
            "Show chart"
        } else {
            "Show table"
        }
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
            nsh_base::toggle()
                .focus_visible(factory_ui_common::controls::focus_ring)
                .test_id("dashboard-toggle-table")
                .accessibility_label("Token usage table")
                .pressed(store::tokens_show_table)
                .on_change(|_: &bool| store::toggle_tokens_show_table())
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text(toggle_label)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        );
    }

    card()
        .test_id("dashboard-tokens-per-day")
        .flex_1()
        .style_when(stacked, |s| s.flex_none())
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
                        .role(AccessibilityRole::Header)
                        .test_id("dashboard-tokens-per-day-title")
                        .flex_shrink_0()
                        .text_size(px(15.0))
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
        } else {
            // Only replace the plot. The keyboard stays on the toggle when the view changes.
            dynamic(move || {
                if store::tokens_show_table() {
                    tokens_table_view(&snap).into_element()
                } else {
                    tokens_chart_view(&snap).into_element()
                }
            })
            .into_element()
        })
}

/// A project's entry in the "Tokens per day" legend, the `index`th: its dot and its name, which
/// is cut with an ellipsis when the entry is alone on a line too narrow for it.
fn legend_item(index: usize, project: &ProjectTokens) -> impl IntoElement {
    view()
        .test_id(&format!("dashboard-tokens-legend-{index}"))
        .accessible(true)
        .label(format!(
            "{}, {} tokens in this period",
            project.project_name, project.tokens
        ))
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(project_dot(project.color))
        .child(
            text(project.project_name.clone())
                .shrink_and_truncate()
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

fn project_tokens_in(bucket: &TokenBucket, name: &str) -> u64 {
    bucket
        .segments
        .iter()
        .find(|segment| segment.project_name == name)
        .map_or(0, |segment| segment.tokens)
}

/// One exact breakdown for the tooltip and VoiceOver. The chart and the
/// alternative table use the same project order, including zero days.
fn bucket_summary(bucket: &TokenBucket) -> String {
    use std::fmt::Write;
    let mut summary = format!("{}, {} tokens", bucket.label, bucket.total_tokens);
    for segment in bucket.segments.iter().filter(|s| s.tokens > 0) {
        let _ = write!(summary, ", {} {}", segment.project_name, segment.tokens);
    }
    summary
}

fn token_scale(max_tokens: u64) -> Scale {
    Scale::Linear {
        domain: Some([0.0, max_tokens.max(1) as f64]),
        reverse: false,
    }
}

fn tokens_chart_view(snap: &DashboardSnapshot) -> impl IntoElement {
    let max = snap.chart_max_tokens.max(1);
    let ticks = vec![0.0, (max / 2) as f64, max as f64];
    let columns = snap.project_tokens.iter().map(|project| {
        let values = snap
            .buckets
            .iter()
            .map(|bucket| project_tokens_in(bucket, &project.project_name) as f64)
            .collect();
        (SharedString::from(project.project_name.clone()), values)
    });
    let labels = snap
        .buckets
        .iter()
        .map(|bucket| format!("{}\n{}", format_tokens(bucket.total_tokens), bucket.label))
        .collect::<Vec<_>>();
    let breakdowns = snap.buckets.iter().map(bucket_summary).collect::<Vec<_>>();
    let total = format!(
        "{} tokens. Use the arrow keys to explore each period or choose Show table.",
        snap.total_tokens
    );
    let hovered = signal(None::<u32>);
    let summary = computed(move || {
        hovered
            .get()
            .and_then(|i| breakdowns.get(i as usize).cloned())
            .unwrap_or_else(|| total.clone())
    });

    let mut bands = BandScale::default();
    bands.padding_inner = Percentage(0.3);
    bands.padding_outer = Percentage(0.15);
    bands.max_band_width = Some(px(if snap.buckets.len() <= 4 { 52.0 } else { 36.0 }));
    let mut chart = plot()
        .test_id("dashboard-token-chart")
        .accessibility_label("Token usage by period and project")
        .accessibility_value(move || {
            Some(PlotAccessibilityValue {
                text: Some(summary.get().into()),
                ..Default::default()
            })
        })
        .focus_visible(factory_ui_common::controls::focus_ring)
        .h(px(CHART_PLOT_HEIGHT))
        .data(Rows::from_columns(snap.buckets.len(), columns))
        .x_scale(Scale::Band(bands))
        .y_scale(token_scale(max))
        .on_hover_change(move |index: &Option<u32>| hovered.set(*index))
        .tooltip_content(
            view()
                .p(px(8.0))
                .max_w(px(240.0))
                .rounded(px(7.0))
                .bg(palette::control_bg())
                .border_1()
                .border_color(palette::border_color())
                .child(
                    text(move || summary.get())
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            grid()
                .y(ticks.clone())
                .stroke_width(px(1.0))
                .stroke_color(palette::gridline_color()),
        )
        .child(
            plot_axis()
                .placement(AxisPlacement::Left)
                .tick_values(ticks)
                .format(TickFormat::from_fn(|value, _| {
                    format_axis_tokens(value as u64).into()
                }))
                .label_class("text-xs text-muted-foreground pr-2"),
        )
        .child(
            plot_axis()
                .placement(AxisPlacement::Bottom)
                .format(TickFormat::from_fn(move |_, index| {
                    labels[index].clone().into()
                }))
                .label_class("text-xs text-center text-muted-foreground pt-1.5"),
        );
    for project in &snap.project_tokens {
        chart = chart.child(
            bar()
                .value(RowAccessor::key(project.project_name.clone()))
                .stack("projects")
                .corner_radii(BarCornerRadii::all(px(2.0)))
                .fill_color(palette::project_color(project.color)),
        );
    }
    // PlotAxis draws outside the marks so short bars stay legible.
    view().pl(px(CHART_AXIS_WIDTH)).pb(px(40.0)).child(chart)
}

fn tokens_table_view(snap: &DashboardSnapshot) -> impl IntoElement {
    let mut heading = table_row()
        .pb(px(8.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(table_head().w(px(64.0)).child(table_col_header("Period")));
    for project in &snap.project_tokens {
        heading = heading.child(
            table_head()
                .flex_1()
                .min_w(px(0.0))
                .child(table_col_header(project.project_name.clone()).text_right()),
        );
    }
    heading = heading.child(
        table_head()
            .w(px(76.0))
            .child(table_col_header("Total").text_right()),
    );

    let mut body = table_body();
    for (idx, bucket) in snap.buckets.iter().enumerate() {
        let mut row = table_row().items_center().py(px(7.0)).child(
            table_cell().w(px(64.0)).child(
                text(bucket.label.clone())
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            ),
        );
        if idx + 1 < snap.buckets.len() {
            row = row.border_b_1().border_color(palette::divider_color());
        }
        for project in &snap.project_tokens {
            let value = project_tokens_in(bucket, &project.project_name);
            row = row.child(
                table_cell().flex_1().min_w(px(0.0)).child(
                    text(format_tokens(value))
                        .label(format!(
                            "{}, {}, {value} tokens",
                            bucket.label, project.project_name
                        ))
                        .truncate()
                        .text_right()
                        .tabular_nums()
                        .text_size(px(12.5))
                        .text_color(palette::text_secondary()),
                ),
            );
        }
        row = row.child(
            table_cell().w(px(76.0)).child(
                text(format_tokens(bucket.total_tokens))
                    .label(format!(
                        "{}, total {} tokens",
                        bucket.label, bucket.total_tokens
                    ))
                    .text_right()
                    .tabular_nums()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_primary()),
            ),
        );
        body = body.child(row);
    }
    // Many project columns can scroll instead of squeezing amounts to zero.
    scroll().horizontal().child(
        table()
            .accessibility_label("Token usage by period and project")
            .min_w(px(140.0 + 92.0 * snap.project_tokens.len() as f32))
            .flex_grow(1.0)
            .child(table_header().child(heading))
            .child(body),
    )
}

fn comparison_bar(value: u64, max: u64, color: palette::Color) -> View {
    view().accessibility_elements_hidden(true).child(
        plot()
            .h_full()
            .interactive(false)
            .data(Rows::from_columns(
                1,
                [("tokens".into(), vec![value as f64])],
            ))
            .x_scale(token_scale(max))
            .y_scale(Scale::Band(BandScale::default()))
            .child(
                bar()
                    .value(RowAccessor::key("tokens"))
                    .corner_radii(BarCornerRadii::all(px(4.0)))
                    .fill_color(color),
            ),
    )
}

// --- Row 2 Right: Tokens by project -----------------------------------------------------

fn tokens_by_project_card(snap: &DashboardSnapshot, stacked: Signal<bool>) -> impl IntoElement {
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
        .style_when(stacked, |s| s.w_full())
        .flex_shrink_0()
        .p(px(16.0))
        .gap(px(14.0))
        .child(
            text("Tokens by project")
                .role(AccessibilityRole::Header)
                .text_size(px(15.0))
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
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

fn project_token_bar_row(item: &ProjectTokens, max_tokens: u64) -> impl IntoElement {
    view()
        .accessible(true)
        .label(format!(
            "{}, {} tokens, {}%",
            item.project_name, item.tokens, item.share_pct
        ))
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
            comparison_bar(item.tokens, max_tokens, palette::project_color(item.color))
                .w_full()
                .h(px(8.0)),
        )
}

fn provider_usage_row(provider: &ProviderUsage, max_tokens: u64) -> impl IntoElement {
    view()
        .accessible(true)
        .label(format!(
            "{}, {} tokens",
            provider.provider_name, provider.tokens
        ))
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
            comparison_bar(provider.tokens, max_tokens, palette::provider_bar_fill())
                .flex_1()
                .min_w(px(0.0))
                .h(px(7.0)),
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

fn projects_worked_on_card(
    snap: Memo<Rc<DashboardSnapshot>>,
    stacked: Signal<bool>,
) -> impl IntoElement {
    let rows = computed(move || snap.with(|snap| snap.project_rows.clone()));
    let width = signal(0.0);
    // Keep the keyboard selection by project identity across filter and live
    // updates. Only a click or Enter changes the filter, not an arrow key.
    let selected = signal(None::<String>);
    let project_at = move |index: u32| {
        rows.with_untracked(|rows| rows.get(index as usize).map(|r| r.project_name.clone()))
    };
    let activate = move |index| {
        if let Some(name) = project_at(index) {
            let clear = store::dashboard_project_filter().as_ref() == Some(&name);
            selected.set(Some(name.clone()));
            store::set_dashboard_project_filter((!clear).then_some(name));
        }
    };
    let table = data_table("Projects worked on")
        .test_id("dashboard-activity-table")
        .row_height(px(36.0))
        .header_height(px(28.0))
        .h(move || px(28.0 + 36.0 * rows.with(Vec::len).clamp(1, 10) as f32))
        .columns(move || activity_columns(width.get()))
        .data(move || rows.with(|rows| activity_data(rows)))
        .selection(move || {
            let name = store::dashboard_project_filter().or_else(|| selected.get());
            let mut selection = DataTableSelection::default();
            selection.row = rows.with(|rows| {
                rows.iter()
                    .position(|row| Some(&row.project_name) == name.as_ref())
                    .map(|i| i as u32)
            });
            Some(selection)
        })
        .on_selection_change(move |selection: &Option<DataTableSelection>| {
            selected.set(selection.and_then(|s| s.row).and_then(project_at));
        })
        .on_row_press(move |press: &DataTablePress| activate(press.row))
        .on_row_activate(move |row: &u32| activate(*row))
        .render_header_cell(|header: &DataTableHeaderCell| {
            let text = table_col_header(header.title.clone())
                .w_full()
                .test_id(&format!("dashboard-projects-heading-{}", header.key));
            if header.column == 0 {
                text
            } else {
                text.text_right()
            }
        })
        .render_cell(move |cell: &DataTableCell| {
            rows.with_untracked(|rows| {
                rows.get(cell.row as usize)
                    .map_or_else(|| view().into_element(), |row| activity_cell(row, cell))
            })
        })
        .empty(
            view().items_center().child(
                text("No projects worked on yet.")
                    .text_size(px(12.5))
                    .text_color(palette::text_muted()),
            ),
        );
    card()
        .test_id("dashboard-projects")
        .flex_1()
        .style_when(stacked, |s| s.flex_none())
        .min_w(px(0.0))
        .p(px(16.0))
        .gap(px(10.0))
        .child(
            text("Projects worked on")
                .role(AccessibilityRole::Header)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            view()
                .on_layout(move |bounds: &Bounds<Points>| width.set(bounds.size.width.0))
                .child(table),
        )
        .child(
            text("Work items processed includes open and closed issues and pull requests. Each counts once if a run succeeded this period.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            text("PRs merged counts confirmed merges among synced pull requests. A + marks a partial count. A dash means the count is unavailable.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

fn table_col_header(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_muted())
        .truncate()
}

/// Reserve room for the source beside the project name. Shrink each
/// numeric column toward its minimum before allowing horizontal scrolling.
fn activity_columns(width: f32) -> Vec<DataTableColumn> {
    let min: f32 = NUMERIC_COLUMNS.iter().map(|column| column.min_width).sum();
    let full: f32 = NUMERIC_COLUMNS.iter().map(|column| column.width).sum();
    let share = ((width - PROJECT_COLUMN_MIN_WIDTH - min) / (full - min)).clamp(0.0, 1.0);
    let mut project = DataTableColumn::default();
    project.key = "project".into();
    project.title = Some("Project".into());
    project.width = Some(px(PROJECT_COLUMN_MIN_WIDTH));
    project.grow = Some(1.0);
    let mut columns = vec![project];
    for spec in NUMERIC_COLUMNS {
        let mut column = DataTableColumn::default();
        column.key = spec.key.into();
        column.title = Some(spec.heading.into());
        column.align = DataTableAlign::End;
        column.width = Some(px(
            (spec.min_width + share * (spec.width - spec.min_width)).floor()
        ));
        columns.push(column);
    }
    columns
}

fn activity_data(rows: &[ProjectActivityRow]) -> DataTableRows {
    DataTableRows::new(rows.len())
        .texts(
            "project",
            rows.iter()
                .map(|row| format!("{} · {}", row.project_name, row.source)),
        )
        .numbers(
            "work-items",
            rows.iter().map(|row| f64::from(row.work_items_processed)),
        )
        .texts(
            "prs",
            rows.iter()
                .map(|row| row.merge_coverage.display(row.prs_merged)),
        )
        .numbers("runs", rows.iter().map(|row| f64::from(row.runs)))
        .numbers("chats", rows.iter().map(|row| f64::from(row.chats)))
        .texts(
            "succeeded",
            rows.iter()
                .map(|row| format!("{} · {}%", row.succeeded, row.success_rate_pct())),
        )
        .texts(
            "cost",
            rows.iter()
                .map(|row| format_cost_cents(row.est_cost_cents, row.cost_is_estimate)),
        )
}

fn activity_cell(row: &ProjectActivityRow, cell: &DataTableCell) -> AnyElement {
    let test_id = format!("dashboard-project-{}", cell.row);
    if cell.column > 0 {
        let title = NUMERIC_COLUMNS[cell.column as usize - 1].heading;
        return text(cell.text.clone())
            .test_id(&format!("{test_id}-{}", cell.key))
            .label(format!("{}, {title}, {}", row.project_name, cell.text))
            .w_full()
            .truncate()
            .text_right()
            .tabular_nums()
            .text_size(px(12.5))
            .text_color(palette::text_primary())
            .into_element();
    }
    view()
        .test_id(&test_id)
        .accessible(true)
        .label(format!("Filter by {}, {}", row.project_name, row.source))
        .child(
            view()
                .test_id(&format!("{test_id}-project"))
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
        )
        .into_element()
}

// --- Row 3 Right: Highest token runs & chats --------------------------------------------

fn highest_token_runs_card(snap: &DashboardSnapshot, stacked: Signal<bool>) -> impl IntoElement {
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
        .style_when(stacked, |s| s.w_full())
        .flex_shrink_0()
        .p(px(16.0))
        .gap(px(12.0))
        .child(
            text("Highest token runs & chats")
                .role(AccessibilityRole::Header)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(list)
}

fn high_token_run_item(run: &HighTokenRun) -> AnyElement {
    let row = view()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .py(px(6.0))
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
                        .text_size(px(12.0))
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
                                .text_color(if run.id.is_some() {
                                    palette::link_blue()
                                } else {
                                    palette::text_primary()
                                }),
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
                        .text_size(px(12.0))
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
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
                ),
        );
    let Some(id) = run.id.as_ref() else {
        let row = if run.is_chat {
            view()
                .test_id(&format!("dashboard-deleted-chat-{}", run.rank))
                .child(row)
                .child(
                    text("Deleted chat · Usage is kept, but the transcript can’t be opened.")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                )
        } else {
            row
        };
        return row.accessible(true).into_element();
    };
    let (kind, target) = if run.is_chat {
        ("chat", DashboardTarget::Chat(id.clone()))
    } else {
        ("run", DashboardTarget::Run(id.clone()))
    };
    dashboard_link(Section::Tokens, target)
        .accessibility_label(format!(
            "Open {kind} {} in {}, {} tokens",
            run.title, run.project_name, run.tokens
        ))
        .child(row)
        .into_element()
}

// --- Row 4 Left: Time agents waited on you ----------------------------------------------

fn wait_time_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let wait = &snap.wait_metrics;
    let duration = |count, minutes| match (count, minutes) {
        (0, _) => "—".to_owned(),
        (_, 0) => "<1 min".to_owned(),
        _ => format_wait_minutes(minutes),
    };
    let median_display = duration(wait.measured_answers, wait.median_answer_minutes);
    let longest_display = duration(wait.measured_waits, wait.longest_wait_minutes);
    let total_display = match (wait.measured_waits, wait.total_waiting_tenths_hours) {
        (0, _) => "—".to_owned(),
        (_, 0) => "<0.1 h".to_owned(),
        (_, total) => format_tenths_hours(total),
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
                .role(AccessibilityRole::Header)
                .text_size(px(15.0))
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
                    total_display,
                    "Agent time spent waiting",
                )),
        )
        .child(
            text(wait.summary_sentence())
                .test_id("dashboard-request-summary")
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
        .accessible(true)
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
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
}

// --- Row 4 Right: Worth a look ----------------------------------------------------------

fn worth_a_look_card(snap: &DashboardSnapshot) -> impl IntoElement {
    let mut items = view().gap(px(8.0));
    if snap.insights.is_empty() {
        let empty_msg = if snap.failed_runs > 0 {
            "Some runs failed in this selection."
        } else if snap.total_runs > 0 {
            "No failed runs recorded for this selection."
        } else {
            "No runs recorded for this selection."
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
                .role(AccessibilityRole::Header)
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(items)
}

fn insight_row(insight: &DashboardInsight) -> AnyElement {
    let row = view()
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
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        );
    if let Some(id) = &insight.run_id {
        dashboard_link(Section::Insight, DashboardTarget::Run(id.clone()))
            .accessibility_label(format!(
                "Open run in {} · {}",
                insight.project_name.as_deref().unwrap_or_default(),
                insight.headline
            ))
            .hover(|s| s.opacity(0.8))
            .child(row)
            .into_element()
    } else {
        row.accessible(true).into_element()
    }
}

pub fn project_dot(color: ProjectColor) -> impl IntoElement {
    view()
        .w(px(8.0))
        .h(px(8.0))
        .rounded(px(2.0))
        .flex_shrink_0()
        .bg(palette::project_color(color))
}

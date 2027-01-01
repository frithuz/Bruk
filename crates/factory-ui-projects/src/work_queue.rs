//! Project Work Queue view: intake banner, Board/List modes, unmatched issues drawer,
//! and right-hand issue inspector matching `04 WorkQueue.png`.

use factory_config::ProjectSettingsTab;
use factory_github::{
    ProjectWorkQueue, UnmatchedIssue, WorkQueueItem, WorkQueueStage, WorkQueueViewMode,
};
use factory_ui_common::controls::{button, focus_ring, select};
use nsh_base::text_view::{
    Inline, MarkdownPlugin, MarkdownPlugins, ParseContext, TextViewPart, TextViewParts, mdast,
};
use nsh_base::{
    DataTableCell, DataTableColumn, DataTableRows, DataTableSelection, SelectItem, SelectValue,
};
use nsh_core::{LineHeight, prelude::*};

use factory_store as store;
use factory_types::{ProjectSourceId, WorkKey, WorkKind};
use factory_ui_common::held_back::{held_back_banner, notice_banner};
use factory_ui_common::markdown::untrusted_markdown;
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row},
    palette,
};
use std::collections::{BTreeMap, BTreeSet};

const INSPECTOR_WIDTH: f32 = 294.0;
/// The list view's Workflow column, as wide as this while its row has room.
const LIST_WORKFLOW_WIDTH: f32 = 170.0;
/// The list view's Status column, as wide as this while its row has room.
const LIST_STATUS_WIDTH: f32 = 180.0;
/// The least a list row's or an unmatched issue's title keeps in a narrow window: past it, the
/// columns, labels and reason beside it give up room instead (BRUK-233).
const ROW_TITLE_MIN_WIDTH: f32 = 120.0;

/// Main Work Queue split view (board/list canvas on left, contextual inspector on right).
pub fn work_queue_view() -> impl IntoElement {
    let filters = signal(QueueFilter::default());
    let project = computed(store::selected_project_id);

    let queue = scroll().flex_1().min_w(px(0.0)).child(dynamic(move || {
        if project.get().is_none() {
            return view()
                .test_id("wq-no-project-empty")
                .flex_1()
                .items_center()
                .justify_center()
                .py(px(72.0))
                .px(px(24.0))
                .gap(px(10.0))
                .child(
                    text("No project selected")
                        .text_size(px(17.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Register a local repository to manage its issue intake and work queue.")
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
                .into_element();
        }

        let labels = computed(|| {
            QueueLabels::new(
                &store::active_project_settings(),
                &store::active_work_queue(),
            )
        });
        let filter = computed(move || filters.get().for_project(&store::active_project_settings()));

        // Keep the table mounted when the inspector selection or live rows change.
        let active = computed(store::active_work_queue);
        let mode = computed(store::work_queue_view_mode);
        let empty = computed(move || {
            active.with(|queue| {
                queue.items.is_empty()
                    && queue.unmatched_issues.is_empty()
                    && queue.repo_slug.is_empty()
            }) && labels.with(|labels| labels.names.len() <= 1)
        });
        let visible = computed(move || {
            let mut queue = active.get();
            let filter = filter.get();
            // Only narrow the view's copy. Starts, slots and queue positions stay project-wide.
            queue.items.retain(|item| filter.matches(&item.work_key));
            queue
                .unmatched_issues
                .retain(|item| filter.matches(&item.work_key));
            queue
        });
        let selection = computed(move || visible.with(|queue| filter.get().selection(queue)));

        let has_filters = computed(move || {
            labels.with(|labels| labels.names.len() > 1 || labels.kinds.len() > 1)
                || filter.with(|filter| filter.kind.is_some())
        });
        // Keep the filter groups in place when a choice updates the results.
        view()
            .flex_1()
            .p(px(18.0))
            .gap(px(14.0))
            .child(intake_banner())
            .child(dynamic(move || {
                let labels = labels.get();
                if has_filters.get() {
                    Some(QueueFilter::controls(&labels, filters, filter))
                } else {
                    None
                }
            }))
            .child(dynamic(move || {
                let labels = labels.get();
                let settings = store::active_project_settings();
                let filter = filter.get();
                let errors = settings
                    .sources
                    .iter()
                    .filter(|s| filter.source.as_ref().is_none_or(|id| id == &s.id))
                    .filter_map(|s| {
                        let error = s.settings.last_error.as_deref()?.trim();
                        if error.is_empty() {
                            return None;
                        }
                        Some(if labels.names.len() > 1 {
                            format!("{} · {error}", labels.names[&s.id])
                        } else {
                            error.to_owned()
                        })
                    })
                    .collect::<Vec<_>>();
                (!errors.is_empty()).then(|| sync_error_banner(errors.join("\n")))
            }))
            .child(dynamic(move || {
                if empty.get() {
                    return work_queue_empty_card().into_element();
                }
                match mode.get() {
                    WorkQueueViewMode::Board => {
                        board_view(&visible.get(), &labels.get(), selection.get().as_ref())
                            .into_element()
                    }
                    WorkQueueViewMode::List => list_view(visible, labels, selection).into_element(),
                }
            }))
            .child(dynamic(move || {
                let queue = visible.get();
                (!queue.unmatched_issues.is_empty())
                    .then(|| unmatched_issues_footer(&queue, &labels.get()))
            }))
            .into_element()
    }));
    factory_ui_common::split::with_inspector(
        "Work Queue inspector divider",
        queue,
        when(store::work_queue_inspector_visible, move || {
            inspector_panel(filters)
        }),
        INSPECTOR_WIDTH,
        480.0,
        252.0,
        store::work_queue_inspector_visible,
    )
    .bg(palette::canvas_bg())
}

// --- Intake Banner ----------------------------------------------------------------------

fn intake_banner() -> impl IntoElement {
    let summary_text = || store::active_work_queue().intake_summary_sentence();

    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(14.0))
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(10.0))
        .bg(palette::intake_banner_bg())
        .border_1()
        .border_color(palette::intake_banner_border())
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(icons::funnel(palette::link_blue()))
                .child(
                    text(summary_text)
                        .flex_1()
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            button()
                .test_id("wq-edit-intake-rules")
                .accessibility_label("Edit intake rules")
                .on_press(|| store::open_project_settings_tab(ProjectSettingsTab::IssuesAndIntake))
                .flex_shrink_0()
                .hover(|s| s.opacity(0.8))
                .active(|s| s.opacity(0.65))
                .child(
                    view()
                        .border_b_1()
                        .border_color(palette::link_blue())
                        .child(
                            text("Edit intake rules")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                ),
        )
}

fn sync_error_banner(message: String) -> impl IntoElement {
    view()
        .test_id("wq-sync-error-banner")
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::destructive_text())
        .bg(palette::card_bg())
        .child(
            text(format!("Sync error: {message}"))
                .flex_1()
                .text_size(px(12.5))
                .text_color(palette::destructive_text()),
        )
        .child(
            button()
                .on_press(|| store::open_project_settings_tab(ProjectSettingsTab::IssuesAndIntake))
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(4.5))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Open Settings")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
}

// --- Empty State & Board View (3-column Kanban matching 04 WorkQueue.png) ---------------

fn work_queue_empty_card() -> impl IntoElement {
    view()
        .test_id("wq-empty-state")
        .p(px(36.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(
            view()
                .w(px(40.0))
                .h(px(40.0))
                .rounded(px(10.0))
                .bg(palette::subtle_surface_bg())
                .border_1()
                .border_color(palette::divider_color())
                .items_center()
                .justify_center()
                .child(icons::work_queue(palette::text_secondary())),
        )
        .child(
            text("Work queue is empty")
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            text(
                "Pick an issue source in Project Settings to pull matching issues in automatically. To run a workflow yourself, use Run… on the Workflows page.",
            )
            .text_center()
            .w(px(440.0))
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
                        .test_id("wq-empty-configure-source")
                        .accessibility_label("Configure Issue Source")
                        .on_press(|| {
                            store::open_project_settings_tab(ProjectSettingsTab::IssuesAndIntake)
                        })
                        .h(px(32.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .bg(palette::nav_active_bg())
                        .items_center()
                        .justify_center()
                        .active(|s| s.opacity(0.85))
                        .child(
                            text("Configure Issue Source…")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
        )
}

#[derive(Clone, Default, PartialEq)]
struct QueueFilter {
    project: String,
    source: Option<ProjectSourceId>,
    kind: Option<WorkKind>,
}

impl QueueFilter {
    fn for_project(self, settings: &factory_config::ProjectSettings) -> Self {
        if self.project == settings.project_name
            && self
                .source
                .as_ref()
                .is_none_or(|id| settings.sources.get(id).is_some())
        {
            self
        } else {
            Self {
                project: settings.project_name.clone(),
                ..Self::default()
            }
        }
    }

    fn matches(&self, key: &WorkKey) -> bool {
        self.source.as_ref().is_none_or(|id| id == &key.source_id)
            && self.kind.is_none_or(|kind| kind == key.kind)
    }

    fn selection(&self, queue: &ProjectWorkQueue) -> Option<WorkKey> {
        store::selected_work_queue_issue()
            .filter(|key| self.matches(key) && queue.work_item(key).is_some())
            .or_else(|| {
                WorkQueueStage::ALL.iter().find_map(|stage| {
                    queue
                        .items
                        .iter()
                        .find(|item| item.stage == *stage && self.matches(&item.work_key))
                        .map(|item| item.work_key.clone())
                })
            })
    }

    fn controls(labels: &QueueLabels, filters: Signal<Self>, filter: Memo<Self>) -> View {
        let group = || {
            nsh_base::toggle_group()
                .axis(nsh_core::geometry::Axis::Horizontal)
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
        };
        let mut row = view()
            .test_id("wq-filters")
            .flex_row()
            .flex_wrap()
            .gap(px(6.0));
        if labels.names.len() > 1 {
            let mut sources = group();
            for (id, label) in std::iter::once((None, "All sources")).chain(
                labels
                    .names
                    .iter()
                    .map(|(id, name)| (Some(id.clone()), name.as_str())),
            ) {
                let test_id = id.as_ref().map_or_else(
                    || "sources".to_owned(),
                    |id| format!("source-{}", id.as_str()),
                );
                let current = id.clone();
                sources = sources.child(filter_choice(
                    &test_id,
                    label,
                    move || filter.with(|f| f.source == current),
                    move || {
                        filters.set(Self {
                            source: id.clone(),
                            ..filter.get_untracked()
                        });
                    },
                ));
            }
            row = row.child(sources);
        }
        if labels.kinds.len() > 1 {
            let mut kinds = group();
            for kind in std::iter::once(None).chain(labels.kinds.iter().copied().map(Some)) {
                let (id, name) = match kind {
                    None => ("kinds", "All kinds"),
                    Some(WorkKind::Issue) => ("issue", "Issues"),
                    Some(WorkKind::PullRequest) => ("pull_request", "Pull requests"),
                };
                kinds = kinds.child(filter_choice(
                    id,
                    name,
                    move || filter.with(|f| f.kind == kind),
                    move || {
                        filters.set(Self {
                            kind,
                            ..filter.get_untracked()
                        });
                    },
                ));
            }
            row = row.child(kinds);
        }
        row.child(when(
            move || filter.with(|f| f.source.is_some() || f.kind.is_some()),
            move || {
                button()
                    .test_id("wq-filter-clear")
                    .accessibility_label("Clear filters")
                    .on_press(move || filters.set(Self::default()))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(palette::control_bg())
                    .hover(|s| s.opacity(0.8))
                    .child(
                        text("Clear filters")
                            .text_size(px(12.0))
                            .text_color(palette::text_primary()),
                    )
            },
        ))
    }
}

fn filter_choice(
    id: &str,
    label: &str,
    active: impl Fn() -> bool + Clone + 'static,
    on_pick: impl Fn() + 'static,
) -> nsh_base::ToggleElement {
    nsh_base::toggle()
        .test_id(&format!("wq-filter-{id}"))
        .focus_visible(factory_ui_common::controls::focus_ring)
        .accessibility_label(label.to_owned())
        .max_w(relative(1.0))
        .pressed(active.clone())
        .on_change(move |_: &bool| on_pick())
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(palette::control_bg())
        .pressed_style(|s| s.bg(palette::nav_active_bg()))
        .hover(|s| s.opacity(0.8))
        .child(
            text(label.to_owned())
                .shrink_and_truncate_middle()
                .text_size(px(12.0))
                .style_when(active.clone(), |s| s.font_weight(FontWeight::SEMIBOLD))
                .text_color(move || {
                    if active() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
}

/// Resolve module names and capabilities once per render, including kinds
/// that have no work in the current listing.
#[derive(Clone, PartialEq)]
struct QueueLabels {
    names: BTreeMap<ProjectSourceId, String>,
    kinds: BTreeSet<WorkKind>,
    compact: bool,
}

impl QueueLabels {
    fn new(settings: &factory_config::ProjectSettings, queue: &ProjectWorkQueue) -> Self {
        let sources = store::issue_sources();
        let names: BTreeMap<_, _> = settings
            .sources
            .iter()
            .map(|source| {
                (
                    source.id.clone(),
                    store::issue_source_name(&sources, &source.module_source_id),
                )
            })
            .collect();
        let kinds: BTreeSet<_> = settings
            .sources
            .iter()
            .filter_map(|source| {
                sources
                    .iter()
                    .find(|info| info.descriptor.id.as_str() == source.module_source_id)
            })
            .flat_map(|info| info.descriptor.work_kinds.iter().copied())
            .chain(settings.intakes.iter().map(|row| row.kind))
            .chain(queue.items.iter().map(|item| item.work_key.kind))
            .chain(queue.unmatched_issues.iter().map(|item| item.work_key.kind))
            .collect();
        let compact = names.len() == 1 && kinds.len() == 1;
        Self {
            names,
            kinds,
            compact,
        }
    }

    fn name<'a>(&'a self, key: &'a WorkKey) -> &'a str {
        self.names
            .get(&key.source_id)
            .map_or(key.source_id.as_str(), String::as_str)
    }

    fn label(&self, key: &WorkKey) -> Option<String> {
        if self.compact && self.names.contains_key(&key.source_id) {
            return None;
        }
        let kind = match key.kind {
            WorkKind::Issue => "Issue",
            WorkKind::PullRequest => "Pull request",
        };
        Some(format!("{} · {kind}", self.name(key)))
    }
}

fn work_title(label: Option<String>, title: impl IntoElement) -> View {
    let mut block = view().gap(px(2.0));
    if let Some(label) = label {
        block = block.child(
            text(label)
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    block.child(title)
}

fn accessible_reference(label: Option<&str>, reference: String) -> String {
    match label {
        Some(label) => format!("{label} {reference}"),
        None => reference,
    }
}

fn work_id(key: &WorkKey) -> String {
    format!(
        "{}-{}-{}",
        key.source_id.as_str(),
        key.kind.as_str(),
        key.number
    )
}

fn work_action<F: Fn(&WorkKey) + 'static>(key: &WorkKey, action: F) -> impl Fn() + use<F> {
    let key = key.clone();
    move || action(&key)
}

fn board_view(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
    selected_issue: Option<&WorkKey>,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap(px(14.0))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(14.0))
                .child(lane_container(
                    queue,
                    labels,
                    WorkQueueStage::ReadyForAgents,
                    selected_issue,
                ))
                .child(lane_container(
                    queue,
                    labels,
                    WorkQueueStage::WorkedOn,
                    selected_issue,
                ))
                .child(lane_container(
                    queue,
                    labels,
                    WorkQueueStage::Done,
                    selected_issue,
                )),
        )
        .child(view().flex_1().min_w(px(0.0)).child(lane_container(
            queue,
            labels,
            WorkQueueStage::InProgress,
            selected_issue,
        )))
        .child(view().flex_1().min_w(px(0.0)).child(lane_container(
            queue,
            labels,
            WorkQueueStage::NeedsYou,
            selected_issue,
        )))
}

fn lane_container(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
    stage: WorkQueueStage,
    selected_issue: Option<&WorkKey>,
) -> impl IntoElement {
    let items = queue.items_in_stage(stage);
    let count = items.len();

    let mut lane = view()
        .p(px(10.0))
        .rounded(px(12.0))
        .bg(palette::lane_bg())
        .gap(px(9.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .px(px(2.0))
                .child(
                    text(stage.label())
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .test_id(&format!("wq-count-{stage:?}"))
                        .min_w(px(20.0))
                        .px(px(6.5))
                        .py(px(1.5))
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .bg(palette::queue_badge_bg())
                        .child(
                            text(count.to_string())
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        ),
                ),
        );

    if items.is_empty() {
        lane = lane.child(
            view()
                .px(px(10.0))
                .py(px(14.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .child(
                    text("No work in this column")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        );
    } else {
        for item in items {
            let is_selected = selected_issue == Some(&item.work_key);
            lane = lane.child(issue_card(item, labels.label(&item.work_key), is_selected));
        }
    }

    lane
}

fn next_in_queue(item: &WorkQueueItem) -> bool {
    item.stage == WorkQueueStage::ReadyForAgents && item.status_text == "Next in queue"
}

fn issue_card(item: &WorkQueueItem, label: Option<String>, is_selected: bool) -> impl IntoElement {
    let work_id = work_id(&item.work_key);
    let stage = item.stage;
    // Waiting for a workflow switched off, that can't take issues, or held back from new runs
    // (BRUK-106).
    let wait = store::work_queue_item_wait(&item.work_key);
    let held = wait.as_ref().is_some_and(store::QueueWait::blocks_manual);

    let workflow_line = match item.run_number {
        Some(run_no) if store::selected_run_deleted(run_no) => {
            format!("{} · run #{run_no} was deleted", item.workflow_name)
        }
        Some(run_no) => format!("{} · run #{run_no}", item.workflow_name),
        None => item.workflow_name.clone(),
    };

    let card_bg = if is_selected {
        palette::card_selected_bg()
    } else {
        palette::card_bg()
    };
    let card_border = if is_selected {
        palette::card_selected_border()
    } else {
        palette::border_color()
    };

    let mut card = view()
        .test_id(&format!("wq-issue-card-{work_id}"))
        .p(px(11.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(card_border)
        .bg(card_bg)
        .gap(px(8.0));

    if is_selected {
        card = card.border_2();
    }

    // Upper clickable region selects this issue in the right inspector.
    let card_test_id = format!("wq-card-{work_id}");
    let select_body = button()
        .test_id(&card_test_id)
        .accessibility_label(format!(
            "{} {}",
            accessible_reference(label.as_deref(), item.reference()),
            item.title
        ))
        .on_press(work_action(&item.work_key, store::select_work_queue_issue))
        .gap(px(6.0))
        // A label too long for the room beside the reference shrinks its pill, which cuts it with
        // an ellipsis; the reference stays whole (BRUK-233).
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_row()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(5.0))
                        .child(icons::issue_open(palette::text_muted()))
                        .child(
                            text(item.reference())
                                .text_size(px(11.5))
                                .tabular_nums()
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(label_pill(&item.label)),
        )
        .child(work_title(
            label,
            text(item.title.clone())
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        ));
    let select_body = if item.completed_in_tracker() && item.run_outcome.is_none() {
        select_body
    } else {
        select_body.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(icons::workflow_branch(12.5, palette::text_muted()))
                // Cut with an ellipsis at the card's edge (BRUK-233).
                .child(
                    text(workflow_line)
                        .shrink_and_truncate()
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
    };

    // The status takes the room Start Now or Review leaves it, which stay whole (BRUK-233).
    let mut footer = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pt(px(2.0))
        .child(
            button()
                .on_press(work_action(&item.work_key, store::select_work_queue_issue))
                .flex_1()
                .min_w(px(0.0))
                .child(match &wait {
                    Some(wait) => waiting_status(&card_test_id, wait).into_element(),
                    None => status_indicator(item).into_element(),
                }),
        );

    if next_in_queue(item) {
        let start_id = format!("wq-card-start-{work_id}");
        footer = footer.child(
            button()
                .test_id(&start_id)
                .accessibility_label("Start Now")
                .disabled(held)
                .disabled_style(|s| s.opacity(0.45))
                .on_press(work_action(&item.work_key, store::start_work_queue_issue))
                .flex_shrink_0()
                .px(px(9.5))
                .py(px(4.0))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text("Start Now")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        );
    } else if stage == WorkQueueStage::NeedsYou {
        let review_id = format!("wq-card-review-{work_id}");
        footer = footer.child(
            button()
                .test_id(&review_id)
                .accessibility_label("Review")
                .on_press(work_action(&item.work_key, store::select_work_queue_issue))
                .flex_shrink_0()
                .px(px(9.5))
                .py(px(4.0))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text("Review")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        );
    }

    card.child(select_body).child(footer)
}

/// An issue's label as a pill. In a row with too little room for it the pill shrinks, down to
/// nothing if it must, and cuts the label with an ellipsis (BRUK-233).
fn label_pill(label: &str) -> impl IntoElement {
    view()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .px(px(7.5))
        .py(px(1.5))
        .rounded_full()
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::tag_pill_bg())
        .child(
            text(label.to_owned())
                .shrink_and_truncate()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
}

/// What an item waiting for its workflow says in place of its status: `"Frozen · held back"`
/// (test id `<prefix>-held`) for a workflow held back from new runs, else `"Off · waiting"` or
/// `"Can't take issues · waiting"` (`<prefix>-waits`). Too long for the room it has, it's cut with
/// an ellipsis (BRUK-233).
fn waiting_status(prefix: &str, wait: &store::QueueWait) -> impl IntoElement + use<> {
    let (test_id, status) = match wait.hold() {
        Some(hold) => (
            format!("{prefix}-held"),
            format!("{} \u{b7} held back", hold.label()),
        ),
        None => (
            format!("{prefix}-waits"),
            format!("{} \u{b7} waiting", wait.label()),
        ),
    };
    view()
        .test_id(&test_id)
        .flex_row()
        .items_center()
        .gap(px(5.5))
        .child(icons::alert_circle(palette::pill_warning_text()))
        .child(
            text(status)
                .shrink_and_truncate()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::pill_warning_text()),
        )
}

/// An item's status on its card and in its list row, after an icon for its stage. Too long for the
/// room it has, such as a Needs setup reason, it's cut with an ellipsis; the inspector shows it
/// whole (BRUK-233).
fn status_indicator(item: &WorkQueueItem) -> impl IntoElement + use<> {
    let (icon, color, weight) = match item.stage {
        WorkQueueStage::ReadyForAgents => (
            icons::status_queued(palette::text_muted()).into_element(),
            palette::text_muted(),
            FontWeight::NORMAL,
        ),
        WorkQueueStage::InProgress => (
            icons::status_running(palette::link_blue()).into_element(),
            palette::link_blue(),
            FontWeight::MEDIUM,
        ),
        WorkQueueStage::NeedsYou => (
            icons::status_review(palette::review_amber()).into_element(),
            palette::review_amber(),
            FontWeight::MEDIUM,
        ),
        WorkQueueStage::NeedsSetup => (
            icons::alert_circle(palette::pill_warning_text()).into_element(),
            palette::pill_warning_text(),
            FontWeight::MEDIUM,
        ),
        WorkQueueStage::WorkedOn => (
            icons::status_review(palette::text_secondary()).into_element(),
            palette::text_secondary(),
            FontWeight::MEDIUM,
        ),
        WorkQueueStage::Done => (
            icons::status_merged(palette::success_text()).into_element(),
            palette::success_text(),
            FontWeight::MEDIUM,
        ),
    };

    let status = view()
        .flex_row()
        .items_center()
        .gap(px(5.5))
        .child(icon)
        .child(
            text(item.status_text.clone())
                .shrink_and_truncate()
                .text_size(px(11.5))
                .font_weight(weight)
                .text_color(color),
        );
    if !next_in_queue(item) {
        return status;
    }

    // Give the countdown its own line so the minutes fit beside Start Now and in the
    // list's Status column. Only the next item needs to follow the clock (BRUK-910).
    let intake = item.intake_id;
    view().child(status).child(dynamic(move || {
        let timing = store::work_queue_next_check_timing(intake)?;
        Some(
            text(timing)
                .text_size(px(11.0))
                .tabular_nums()
                .text_color(color),
        )
    }))
}

// --- List View --------------------------------------------------------------------------

fn list_view(
    queue: Memo<ProjectWorkQueue>,
    labels: Memo<QueueLabels>,
    selection: Memo<Option<WorkKey>>,
) -> impl IntoElement {
    let mut stack = view().gap(px(12.0));
    for &stage in WorkQueueStage::ALL {
        let rows = computed(move || {
            queue.with(|queue| {
                labels.with(|labels| {
                    queue
                        .items_in_stage(stage)
                        .into_iter()
                        .map(|item| ListRow::new(item, labels))
                        .collect::<Vec<_>>()
                })
            })
        });
        let count = computed(move || rows.with(Vec::len));
        let group = view()
            .rounded(px(12.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_bg())
            .overflow_hidden()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .px(px(14.0))
                    .py(px(9.0))
                    .bg(palette::lane_bg())
                    .border_b_1()
                    .border_color(palette::divider_color())
                    .child(
                        text(stage.label())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        view()
                            .test_id(&format!("wq-count-{stage:?}"))
                            .min_w(px(20.0))
                            .px(px(6.5))
                            .py(px(1.0))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .bg(palette::queue_badge_bg())
                            .child(
                                text(move || count.get().to_string())
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .tabular_nums()
                                    .text_color(palette::text_muted()),
                            ),
                    ),
            );

        stack = stack.child(
            group.child(
                when(
                    move || count.get() > 0,
                    move || stage_table(stage, rows, selection),
                )
                .otherwise(|| {
                    view().px(px(14.0)).py(px(12.0)).child(
                        text("No work in this stage")
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    )
                }),
            ),
        );
    }
    stack
}

#[derive(Clone, PartialEq)]
struct ListRow {
    item: WorkQueueItem,
    label: Option<String>,
    workflow: String,
    wait: Option<store::QueueWait>,
}

impl ListRow {
    fn new(item: &WorkQueueItem, labels: &QueueLabels) -> Self {
        let workflow = match item.run_number {
            _ if item.completed_in_tracker() && item.run_outcome.is_none() => String::new(),
            Some(run_no) if store::selected_run_deleted(run_no) => {
                format!("{} · run #{run_no} was deleted", item.workflow_name)
            }
            Some(run_no) => format!("{} · run #{run_no}", item.workflow_name),
            None => item.workflow_name.clone(),
        };
        Self {
            item: item.clone(),
            label: labels.label(&item.work_key),
            workflow,
            wait: store::work_queue_item_wait(&item.work_key),
        }
    }

    fn action(&self) -> &'static str {
        match self.item.stage {
            WorkQueueStage::ReadyForAgents => "Start Now",
            WorkQueueStage::NeedsYou => "Review",
            _ => "",
        }
    }

    fn cell(&self, column: &str) -> AnyElement {
        let item = &self.item;
        let id = format!("wq-list-row-{}", work_id(&item.work_key));
        let cell = view()
            .size_full()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(6.0));
        match column {
            "Issue" => cell
                .test_id(&id)
                .child(icons::issue_open(palette::text_muted()))
                .child(
                    text(item.reference())
                        .text_size(px(12.0))
                        .tabular_nums()
                        .text_color(palette::text_muted()),
                )
                .child(
                    work_title(
                        self.label.clone(),
                        text(item.title.clone())
                            .shrink_and_truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    )
                    .flex_1()
                    .min_w(px(ROW_TITLE_MIN_WIDTH)),
                )
                .child(label_pill(&item.label))
                .into_element(),
            "Workflow" => {
                let cell = cell.test_id(&format!("{id}-workflow"));
                if self.workflow.is_empty() {
                    return cell.into_element();
                }
                cell.child(icons::workflow_branch(12.0, palette::text_muted()))
                    .child(
                        text(self.workflow.clone())
                            .shrink_and_truncate()
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    )
                    .into_element()
            }
            "Status" => view()
                .size_full()
                .justify_center()
                .px(px(6.0))
                .test_id(&format!("{id}-status"))
                .child(match &self.wait {
                    Some(wait) => waiting_status(&id, wait).into_element(),
                    None => status_indicator(item).into_element(),
                })
                .into_element(),
            "Action" => {
                let action = match item.stage {
                    WorkQueueStage::ReadyForAgents => store::start_work_queue_issue,
                    WorkQueueStage::NeedsYou => store::select_work_queue_issue,
                    _ => return view().into_element(),
                };
                cell.child(
                    button()
                        .accessibility_label(format!("{} {}", self.action(), item.reference()))
                        .disabled(
                            self.wait
                                .as_ref()
                                .is_some_and(store::QueueWait::blocks_manual)
                                && item.stage == WorkQueueStage::ReadyForAgents,
                        )
                        .disabled_style(|s| s.opacity(0.45))
                        .on_press(work_action(&item.work_key, action))
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(6.5))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text(self.action())
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .into_element()
            }
            _ => view().into_element(),
        }
    }
}

fn stage_table(
    stage: WorkQueueStage,
    rows: Memo<Vec<ListRow>>,
    selection: Memo<Option<WorkKey>>,
) -> impl IntoElement {
    let width = signal(0.0_f32);
    let actions = matches!(
        stage,
        WorkQueueStage::ReadyForAgents | WorkQueueStage::NeedsYou
    );
    let table = stage_grid(stage, rows, selection).columns(move || {
        let room = width.get() - 314.0 - if actions { 94.0 } else { 0.0 };
        let scale = (room / (LIST_WORKFLOW_WIDTH + LIST_STATUS_WIDTH)).clamp(0.32, 1.);
        let column = |key: &'static str, width| {
            let mut col = DataTableColumn::default();
            col.key = key.into();
            col.width = Some(px(width));
            col
        };
        let mut issue = column("Issue", 314.);
        issue.grow = Some(1.);
        let mut columns = vec![
            issue,
            column("Workflow", LIST_WORKFLOW_WIDTH * scale),
            column("Status", LIST_STATUS_WIDTH * scale),
        ];
        if actions {
            let mut action = column("Action", 94.);
            action.selectable = Some(false);
            columns.push(action);
        }
        columns
    });
    view()
        .on_layout(move |bounds: &Bounds<Points>| width.set(bounds.size.width.0))
        .child(table)
}

fn stage_grid(
    stage: WorkQueueStage,
    rows: Memo<Vec<ListRow>>,
    selection: Memo<Option<WorkKey>>,
) -> nsh_base::DataTableElement {
    let select = move |index: u32| {
        if let Some(key) =
            rows.with_untracked(|rows| rows.get(index as usize).map(|r| r.item.work_key.clone()))
        {
            store::select_work_queue_issue(&key);
        }
    };
    factory_ui_common::controls::data_table(stage.label())
        .test_id(&format!("wq-table-{stage:?}"))
        .w_full()
        .h(move || px(28.0 + 52.0 * rows.with(Vec::len).min(12) as f32))
        .row_height(px(52.0))
        .header_height(px(28.0))
        .data(move || {
            rows.with(|rows| {
                DataTableRows::new(rows.len())
                    .texts(
                        "Issue",
                        rows.iter().map(|r| {
                            format!(
                                "{} {} {}",
                                accessible_reference(r.label.as_deref(), r.item.reference()),
                                r.item.title,
                                r.item.label
                            )
                        }),
                    )
                    .texts("Workflow", rows.iter().map(|r| &r.workflow))
                    .texts(
                        "Status",
                        rows.iter().map(|r| match &r.wait {
                            Some(wait) => wait.hold().map_or_else(
                                || format!("{} · waiting", wait.label()),
                                |hold| format!("{} · held back", hold.label()),
                            ),
                            None => r.item.status_text.clone(),
                        }),
                    )
                    .texts("Action", rows.iter().map(ListRow::action))
            })
        })
        .render_cell(move |cell: &DataTableCell| {
            rows.with(|rows| {
                rows.get(cell.row as usize)
                    .map_or_else(|| view().into_element(), |r| r.cell(cell.key.as_str()))
            })
        })
        .selection(move || {
            // None leaves NSH's internal selection alone. Explicitly clear the
            // other stage tables when the inspector moves to another item.
            let mut result = DataTableSelection::default();
            result.row = selection
                .get()
                .and_then(|selected| {
                    rows.with(|rows| rows.iter().position(|r| r.item.work_key == selected))
                })
                .map(|index| index as u32);
            Some(result)
        })
        .on_selection_change(move |next: &Option<DataTableSelection>| {
            if let Some(row) = next.and_then(|s| s.row) {
                select(row);
            }
        })
        .on_row_press(move |press: &nsh_base::DataTablePress| {
            // A click can reopen the inspector even if the row was already selected.
            if !store::work_queue_inspector_visible() {
                select(press.row);
            }
        })
        .on_row_activate(move |index: &u32| select(*index))
}

// --- Unmatched Issues Footer Disclosure -------------------------------------------------

fn unmatched_issues_footer(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
) -> impl IntoElement + use<> {
    let expanded = computed(store::work_queue_unmatched_expanded);
    let count = queue.unmatched_issues.len();
    let disclosure_label = if queue
        .unmatched_issues
        .iter()
        .any(|item| item.work_key.kind == WorkKind::PullRequest)
    {
        if count == 1 {
            "1 open pull request doesn't match the intake rules".to_owned()
        } else {
            format!("{count} open items don't match the intake rules")
        }
    } else if count == 1 {
        "1 open issue doesn't match the intake rules".to_owned()
    } else {
        format!("{count} open issues don't match the intake rules")
    };

    let queue = queue.clone();
    let labels = labels.clone();
    nsh_base::collapsible()
        .open(expanded)
        .pt(px(2.0))
        .gap(px(10.0))
        .child(
            button()
                .test_id("wq-unmatched-toggle")
                .expanded(move || Some(expanded.get()))
                .accessibility_label(disclosure_label.clone())
                .on_press(store::toggle_work_queue_unmatched_expanded)
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .hover(|s| s.opacity(0.8))
                .child(dynamic(move || {
                    if expanded.get() {
                        icons::chevron_down(palette::link_blue()).into_element()
                    } else {
                        icons::chevron_right(palette::link_blue()).into_element()
                    }
                }))
                .child(
                    text(disclosure_label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::link_blue()),
                ),
        )
        .content(dynamic(move || {
            let mut section = view().gap(px(10.0));
            for (id, rules) in &queue.source_rules {
                if rules.trusted_authors_only
                    && queue
                        .unmatched_issues
                        .iter()
                        .any(|item| &item.work_key.source_id == id)
                    && let Some(name) = labels.names.get(id)
                {
                    section = section.child(
                        text(format!(
                            "{name} · Bruk automatically queues work only from {}.",
                            rules.trusted_authors
                        ))
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                    );
                }
            }
            let mut card = view()
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_bg())
                .overflow_hidden();

            let total = queue.unmatched_issues.len();
            for (idx, issue) in queue.unmatched_issues.iter().enumerate() {
                card = card.child(unmatched_issue_row(
                    issue,
                    labels.label(&issue.work_key),
                    idx + 1 == total,
                ));
            }
            section.child(card)
        }))
}

fn unmatched_issue_row(
    issue: &UnmatchedIssue,
    label: Option<String>,
    is_last: bool,
) -> impl IntoElement {
    let work_id = work_id(&issue.work_key);
    let reference = issue.reference();
    let queue_label = format!(
        "Queue {}",
        accessible_reference(label.as_deref(), reference.clone())
    );
    let mut row = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(12.0))
        .py(px(8.5));

    if !is_last {
        row = row.border_b_1().border_color(palette::divider_color());
    }

    // Labels too many for the room beside the title go on to more lines (BRUK-233).
    let mut labels_row = view()
        .test_id(&format!("wq-unmatched-labels-{work_id}"))
        .flex_row()
        .flex_wrap()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .items_center()
        .gap(px(5.0));
    for label in &issue.labels {
        labels_row = labels_row.child(label_pill(label));
    }

    // The title keeps its least width, and the labels and the reason shrink beside it, wrapping,
    // so none of them reaches Queue (BRUK-233).
    row.child(
        view()
            .test_id(&format!("wq-unmatched-{work_id}"))
            .flex_1()
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                text(reference.clone())
                    .min_w(px(38.0))
                    .text_size(px(11.5))
                    .tabular_nums()
                    .text_color(palette::text_muted()),
            )
            .child(
                work_title(
                    label,
                    text(issue.title.clone())
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                )
                .flex_1()
                .min_w(px(ROW_TITLE_MIN_WIDTH)),
            )
            .child(labels_row)
            .child(
                text(issue.reason.clone())
                    .shrink_and_wrap()
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            ),
    )
    .child({
        let work_key = issue.work_key.clone();
        let queue_btn_id = format!("wq-queue-unmatched-{work_id}");
        button()
            .test_id(&queue_btn_id)
            .accessibility_label(queue_label)
            .on_press(move || store::queue_unmatched_work_issue(&work_key))
            .px(px(9.0))
            .py(px(3.5))
            .rounded(px(6.5))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text("Queue")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
    })
}

// --- Right Inspector Panel --------------------------------------------------------------

fn inspector_panel(filters: Signal<QueueFilter>) -> impl IntoElement {
    view()
        .test_id("wq-inspector-panel")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::card_bg())
        .child(scroll().flex_1().child(dynamic(move || {
            let queue = store::active_work_queue();
            let selected_issue = filters
                .get()
                .for_project(&store::active_project_settings())
                .selection(&queue);

            let Some(item) = selected_issue.as_ref().and_then(|key| queue.work_item(key)) else {
                return view()
                    .p(px(18.0))
                    .gap(px(6.0))
                    .child(
                        text("No item selected")
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text("Select an item to inspect its intake rule and actions.")
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    )
                    .into_element();
            };

            inspector_content(&queue, item).into_element()
        })))
}

fn inspector_content(queue: &ProjectWorkQueue, item: &WorkQueueItem) -> impl IntoElement {
    let issue_url = item.issue_url.clone();
    let settings = store::active_project_settings();
    let labels = QueueLabels::new(&settings, queue);
    let tracker_short = labels.name(&item.work_key);
    let tracker_open_label = format!("Open on {tracker_short}");
    // repo_slug belongs to the most recent listing, which may be another source.
    let heading = if labels.names.len() > 1 {
        accessible_reference(labels.label(&item.work_key).as_deref(), item.reference())
    } else {
        format!("{} {}", queue.repo_slug, item.reference())
    };
    let mut heading_block = view()
        .gap(px(5.0))
        .child(
            text(heading)
                .text_size(px(12.0))
                .tabular_nums()
                .text_color(palette::text_muted()),
        )
        .child(
            text(item.title.clone())
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        );
    // NSH also exposes the destination as a hyperlink and a hover hint.
    // Apply the same scheme check as open_work_queue_issue_url before mounting it.
    if issue_url.starts_with("https://") || issue_url.starts_with("http://") {
        heading_block = heading_block.child(
            view().flex_row().child(
                nsh_base::link()
                    .href(issue_url)
                    .open_with(nsh_base::LinkOpenWith::App)
                    .focus_visible(focus_ring)
                    .accessibility_label(tracker_open_label.clone())
                    .on_open(|url: &SharedString| store::open_work_queue_issue_url(url))
                    .hover(|s| s.opacity(0.8))
                    .child(
                        view()
                            .border_b_1()
                            .border_color(palette::link_blue())
                            .child(
                                text(tracker_open_label)
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::link_blue()),
                            ),
                    ),
            ),
        );
    }

    let mut panel = view()
        .p(px(18.0))
        .gap(px(14.0))
        // Issue heading block
        .child(heading_block)
        .child(issue_description(&item.description));

    // Why it waits, when its workflow is switched off, can't take issues, or is held back from
    // new runs (BRUK-106).
    let mut held_banner: Option<AnyElement> = None;
    let completed_in_tracker = item.completed_in_tracker();
    // Metadata key-value rows
    let mut meta = view().gap(px(7.5));
    if !completed_in_tracker || item.run_outcome.is_some() {
        meta = meta.child(metadata_row(
            "Intake",
            item.intake_id
                .and_then(|id| queue.intakes.get(id))
                .map_or_else(|| item.matched_rule.clone(), |intake| intake.name.clone()),
            palette::text_primary(),
        ));
    }

    if let Some(pr) = queue
        .snapshot(&item.work_key)
        .and_then(|issue| issue.pull_request.as_ref())
    {
        for (label, value) in [
            ("Branch", pr.branch.as_str()),
            ("Base", pr.base.as_str()),
            ("Draft", if pr.draft { "Yes" } else { "No" }),
        ] {
            meta = meta.child(metadata_row(
                label,
                value.to_owned(),
                palette::text_primary(),
            ));
        }
    }

    match item.stage {
        WorkQueueStage::ReadyForAgents => {
            let intake = item.intake_id.and_then(|id| settings.intakes.get(id));
            for row in store::accounts::workflow_accounts(
                &settings,
                &item.workflow_name,
                &Default::default(),
                intake.map(|row| &row.accounts),
                false,
            ) {
                meta = meta.child(metadata_row(
                    "Account",
                    format!(
                        "{} · {} · {}",
                        store::agent_label(&row.provider),
                        row.name,
                        row.source
                    ),
                    palette::text_primary(),
                ));
            }
            let wait = store::work_queue_item_wait(&item.work_key);
            match &wait {
                Some(store::QueueWait::HeldBack(hold)) => {
                    let note = if store::selected_project_id()
                        .is_some_and(store::project_auto_starts_work)
                    {
                        "It starts by itself once everything its workflow needs is reachable again."
                    } else {
                        "Start it once everything its workflow needs is reachable again."
                    };
                    held_banner = Some(
                        held_back_banner("wq-inspector", hold, Some(note.to_owned()))
                            .into_element(),
                    );
                }
                Some(wait) => {
                    held_banner = Some(
                        notice_banner("wq-inspector-waits-banner", wait.label(), wait.message())
                            .into_element(),
                    );
                }
                // Its run is held only if it takes a branch's case whose step can't run now
                // (BRUK-173).
                None => {
                    let branch_holds = store::work_queue_item_branch_holds(&item.work_key);
                    if !branch_holds.is_empty() {
                        held_banner = Some(
                            notice_banner(
                                "wq-inspector-branch-held-banner",
                                "Held if taken",
                                store::BranchHold::messages(&branch_holds),
                            )
                            .into_element(),
                        );
                    }
                }
            }
            if let Some((pos, total)) = queue.queue_position(&item.work_key) {
                meta = meta.child(metadata_row(
                    "Queue position",
                    format!("{pos} of {total}"),
                    palette::text_primary(),
                ));
            }
            // An issue that waits for its workflow says why above instead (BRUK-141). The label
            // reads the time on its own, so only it is drawn again as the next check nears.
            if wait.is_none() {
                meta = meta.child(starts_row(item.intake_id));
            }
        }
        WorkQueueStage::InProgress => {
            let wf = match item.run_number {
                Some(run_no) if store::selected_run_deleted(run_no) => {
                    format!("{} · run #{run_no} was deleted", item.workflow_name)
                }
                Some(run_no) => format!("{} · run #{run_no}", item.workflow_name),
                None => item.workflow_name.clone(),
            };
            meta = meta
                .child(metadata_row("Workflow", wf, palette::text_primary()))
                .child(metadata_row(
                    "Status",
                    item.status_text.clone(),
                    palette::link_blue(),
                ));
        }
        WorkQueueStage::NeedsYou => {
            let wf = match item.run_number {
                Some(run_no) if store::selected_run_deleted(run_no) => {
                    format!("{} · run #{run_no} was deleted", item.workflow_name)
                }
                Some(run_no) => format!("{} · run #{run_no}", item.workflow_name),
                None => item.workflow_name.clone(),
            };
            meta = meta
                .child(metadata_row("Workflow", wf, palette::text_primary()))
                .child(metadata_row(
                    "Gate",
                    item.status_text.clone(),
                    palette::review_amber(),
                ));
        }
        WorkQueueStage::NeedsSetup => {
            meta = meta
                .child(metadata_row(
                    "Workflow",
                    item.workflow_name.clone(),
                    palette::text_primary(),
                ))
                .child(metadata_row(
                    "Blocked by",
                    item.status_text.clone(),
                    palette::pill_warning_text(),
                ));
        }
        WorkQueueStage::Done | WorkQueueStage::WorkedOn => {
            if let (Some(run), Some(outcome)) = (item.run_number, item.run_outcome) {
                meta = meta
                    .child(metadata_row(
                        "Workflow",
                        item.workflow_name.clone(),
                        palette::text_primary(),
                    ))
                    .child(metadata_row(
                        "Run outcome",
                        if store::selected_run_deleted(run) {
                            format!("Run #{run} was deleted")
                        } else {
                            outcome.status(run)
                        },
                        palette::text_secondary(),
                    ));
            }
            if completed_in_tracker {
                meta = meta.child(metadata_row(
                    "Outcome",
                    item.status_text.clone(),
                    palette::success_text(),
                ));
            }
        }
    }

    if let Some(banner) = held_banner {
        panel = panel.child(banner);
    }
    panel = panel.child(meta);

    // Stage-specific action buttons
    panel = panel.child(inspector_actions(queue, item));

    if completed_in_tracker || item.stage == WorkQueueStage::WorkedOn {
        return panel;
    }

    let Some(source) = settings.sources.get(&item.work_key.source_id) else {
        return panel;
    };
    if !source.settings.add_working_label {
        return panel;
    }
    let updates = view().pt(px(6.0)).gap(px(6.0)).child(
        text(match item.work_key.kind {
            WorkKind::Issue => "Bruk will update the issue",
            WorkKind::PullRequest => "Bruk will update the pull request",
        })
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_secondary()),
    );
    panel.child(updates.child(bullet_item("Add label agent-working when the run starts")))
}

/// The issue's description as Markdown (BRUK-202), as its issue source shows it, with its line
/// breaks. Whoever can edit the issue at the source wrote it, so it is untrusted Markdown, like a
/// module's.
fn issue_description(description: &str) -> impl IntoElement {
    issue_body().description(description.to_owned())
}

// Give the Markdown its own component scope. The lazy resizable panel
// places its children in the group's context, so a dynamic region alone
// cannot keep the description's typography and line breaks local to it.
#[derive(Debug, Clone, PartialEq, Props)]
struct IssueBodyProps {
    description: Prop<SharedString>,
}

#[component]
fn IssueBody(props: IssueBodyProps, _: Scope<NoEvent>) -> impl IntoElement {
    provide_context(description_parts());
    provide_context(MarkdownPlugins::new().with(LineBreaks));
    untrusted_markdown(props.description.get_untracked())
}

/// A description's typography in the sidebar: its text is the inspector's own, as a plain
/// description was drawn before Markdown, its headings are under the issue's title, and its code
/// is a little smaller than its text.
fn description_parts() -> TextViewParts {
    TextViewParts::new()
        .part(TextViewPart::Root, |s| {
            s.text_size(px(12.5))
                .line_height(LineHeight::Normal)
                .text_color(palette::text_secondary())
                .gap(px(10.0))
        })
        .part(TextViewPart::Heading, |s| {
            s.line_height(LineHeight::Normal)
                .letter_spacing(px(0.0))
                .text_color(palette::text_primary())
        })
        .part(TextViewPart::Heading1, |s| s.text_size(px(14.0)))
        .part(TextViewPart::Heading2, |s| s.text_size(px(13.5)))
        .part(TextViewPart::Heading3, |s| s.text_size(px(13.0)))
        .part(TextViewPart::Heading4, |s| s.text_size(px(12.5)))
        .part(TextViewPart::Heading5, |s| s.text_size(px(12.5)))
        .part(TextViewPart::Heading6, |s| s.text_size(px(12.5)))
        .part(TextViewPart::Code, |s| s.text_size(px(11.5)))
        .part(TextViewPart::CodeBlock, |s| {
            s.text_size(px(11.5)).line_height(LineHeight::Multiple(1.5))
        })
        .part(TextViewPart::Table, |s| {
            s.text_size(px(12.0))
                .line_height(LineHeight::Multiple(1.45))
        })
        .part(TextViewPart::TableHeaderCell, |s| s.text_size(px(11.5)))
}

/// Reads a line break inside a paragraph as a line break, as GitHub shows an issue's body, where
/// Markdown would make it a space: a description written as plain text keeps its lines.
struct LineBreaks;

impl MarkdownPlugin for LineBreaks {
    fn name(&self) -> &str {
        "line-breaks"
    }

    fn inline(&self, node: &mdast::Node, _cx: &mut ParseContext<'_>) -> Option<Inline> {
        match node {
            mdast::Node::Text(text) if text.value.contains('\n') => {
                Some(Inline::text(text.value.clone()))
            }
            _ => None,
        }
    }
}

/// An inspector row of `label` and its `value`, which wraps beside the label inside the sidebar
/// instead of running past its edge (BRUK-201).
fn metadata_row(
    label: &'static str,
    value: String,
    value_color: palette::Color,
) -> impl IntoElement {
    label_value_row(label, text(value)).value_color(value_color)
}

/// When the selected queued issue starts: when Start Now is pressed, when a run finishes, or at
/// the next check of the project's issue source (`wq-inspector-starts`).
fn starts_row(intake: Option<factory_types::IntakeId>) -> impl IntoElement {
    label_value_row(
        "Starts",
        text(move || store::work_queue_starts_label(intake)).test_id("wq-inspector-starts"),
    )
}

fn workflow_picker(queue: &ProjectWorkQueue, item: &WorkQueueItem) -> impl IntoElement + use<> {
    let key = item.work_key.clone();
    let current = item.workflow_name.clone();
    let mut names: Vec<_> = queue.workflows.iter().map(|wf| wf.name.clone()).collect();
    if !store::demo_mode() {
        for entry in store::active_workflows_overview().workflows {
            if !entry.is_draft
                && factory_workflows::intake_problem(&entry.inputs, item.work_key.kind).is_none()
                && !names.contains(&entry.name)
            {
                names.push(entry.name);
            }
        }
    }
    let options = names
        .into_iter()
        .map(|name| SelectItem::new(name.clone(), name))
        .collect::<Vec<_>>();
    select()
        .test_id("wq-inspector-use-another-workflow")
        .accessibility_label("Assign workflow")
        .disabled(options.is_empty())
        .disabled_style(|s| s.opacity(0.5))
        .items(options)
        .value(SelectValue::from(current.clone()))
        .on_change(move |value: &Option<SharedString>| {
            if let Some(name) = value.as_deref() {
                store::reassign_work_queue_workflow(&key, name);
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .popup_style(|s| s.w(px(250.)))
        .item_class("rounded-md focus:bg-accent")
        .render_item(move |entry: &nsh_base::SelectEntry| {
            let is_current = entry.title.as_str() == current;
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(5.0))
                // Let a long name wrap beside the check (BRUK-233).
                .child(
                    text(entry.title.clone())
                        .shrink_and_wrap()
                        .text_size(px(12.0))
                        .font_weight(if is_current {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(palette::text_primary()),
                )
                .child(is_current.then(|| icons::check(palette::link_blue())))
        })
        .trigger(
            view()
                .px(px(11.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Use Another Workflow...")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
}

fn inspector_actions(queue: &ProjectWorkQueue, item: &WorkQueueItem) -> impl IntoElement {
    match item.stage {
        WorkQueueStage::ReadyForAgents => view()
            .gap(px(8.0))
            .child(
                view().flex_row().child(
                    button()
                        .test_id("wq-inspector-start-now")
                        .accessibility_label("Start Now")
                        .disabled(
                            store::work_queue_item_wait(&item.work_key)
                                .is_some_and(|wait| wait.blocks_manual()),
                        )
                        .disabled_style(|s| s.opacity(0.45))
                        .on_press(work_action(&item.work_key, store::start_work_queue_issue))
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(7.5))
                        .bg(palette::nav_active_bg())
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Start Now")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(workflow_picker(queue, item))
                    .child(
                        button()
                            .test_id("wq-inspector-skip")
                            .accessibility_label("Skip")
                            .on_press(work_action(&item.work_key, store::skip_work_queue_issue))
                            .px(px(11.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::control_bg())
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .active(|s| s.opacity(0.8))
                            .child(
                                text("Skip")
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_primary()),
                            ),
                    ),
            ),
        WorkQueueStage::InProgress => view().flex_row().gap(px(8.0)).child(
            button()
                .test_id("wq-inspector-stop")
                .on_press(work_action(&item.work_key, store::stop_work_queue_issue))
                .px(px(12.0))
                .py(px(6.5))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Stop Run")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        ),
        WorkQueueStage::NeedsYou => view()
            .gap(px(8.0))
            .child(
                view().flex_row().child(
                    button()
                        .test_id("wq-inspector-approve")
                        .on_press(work_action(
                            &item.work_key,
                            store::approve_work_queue_review,
                        ))
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(7.5))
                        .bg(palette::nav_active_bg())
                        .active(|s| s.opacity(0.8))
                        .child(
                            text("Approve Review")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::nav_active_fg()),
                        ),
                ),
            )
            .child(
                view().flex_row().child(
                    button()
                        .test_id("wq-inspector-request-changes")
                        .on_press(work_action(
                            &item.work_key,
                            store::request_changes_work_queue_review,
                        ))
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(
                            text("Request Changes")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_primary()),
                        ),
                ),
            ),
        WorkQueueStage::NeedsSetup => view()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .child(
                button()
                    .test_id("wq-inspector-resume-setup")
                    .on_press(work_action(&item.work_key, store::resume_work_queue_issue))
                    .px(px(14.0))
                    .py(px(7.0))
                    .rounded(px(7.5))
                    .bg(palette::nav_active_bg())
                    .active(|s| s.opacity(0.8))
                    .child(
                        text("Resume Issue")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::nav_active_fg()),
                    ),
            )
            .child(
                button()
                    .test_id("wq-inspector-open-secrets")
                    .on_press(|| {
                        store::open_preferences_tab(factory_config::PreferencesTab::Secrets)
                    })
                    .px(px(11.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .child(
                        text("Open Secrets…")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    ),
            ),
        // There's nothing left to do for an issue the tracker completed.
        WorkQueueStage::Done => view(),
        WorkQueueStage::WorkedOn if !queue.can_requeue(&item.work_key) => view(),
        WorkQueueStage::WorkedOn => {
            let mut actions = view().gap(px(8.0));
            if let Some(failed) = store::queue_failed_run_banner(queue, item) {
                actions = actions.child(
                    text(failed.message)
                        .text_size(px(12.0))
                        .text_color(palette::text_secondary()),
                );
                if failed.can_retry {
                    actions = actions.child(queue_action(
                        "wq-inspector-retry",
                        "Retry Step",
                        move || store::retry_failed_run(&failed.run_id),
                    ));
                }
            }
            actions.child(queue_action(
                "wq-inspector-requeue",
                "Re-queue Issue",
                work_action(&item.work_key, store::requeue_work_queue_issue),
            ))
        }
    }
}

fn queue_action(
    id: &'static str,
    label: &'static str,
    action: impl Fn() + 'static,
) -> impl IntoElement {
    view().flex_row().child(
        button()
            .test_id(id)
            .on_press(action)
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .child(
                text(label)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            ),
    )
}

fn bullet_item(body: &str) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap(px(7.0))
        .child(
            text("•")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        )
        .child(
            text(body.to_owned())
                .flex_1()
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[component]
    fn ReorderedQueue() -> impl IntoElement {
        let rows = computed(|| {
            let key = WorkKey::new(ProjectSourceId::new("github"), WorkKind::Issue, 331);
            let queue = ProjectWorkQueue::sample_api_gateway();
            let item = queue.work_item(&key).unwrap();
            vec![ListRow {
                workflow: item.workflow_name.clone(),
                item: item.clone(),
                label: None,
                wait: None,
            }]
        });
        let columns = ["Issue", "Status", "Workflow", "Unknown", "Action"].map(|key| {
            let mut column = DataTableColumn::default();
            column.key = key.into();
            column
        });
        stage_grid(WorkQueueStage::ReadyForAgents, rows, computed(|| None))
            .columns(columns.to_vec())
    }

    #[test]
    fn reordered_columns_align_visible_and_accessible_cells_with_their_headers() {
        let config = nsh_engine::EngineConfig::new(nsh_testing::windowed_root::<ReorderedQueue>());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.set_viewport(Size::new(px(850.), px(240.))).unwrap();
        app.wait_for("role:button[Start Now #331]").unwrap();
        let screen = app.screen();
        let bounds = |selector: &str| screen.layout(selector).unwrap().unwrap().bounds;
        for (key, value) in [
            ("Workflow", "Fix issue"),
            ("Status", "Next in queue"),
            ("Action", "Start Now"),
        ] {
            let cell = format!("role:cell[{value}]");
            let header = bounds(&format!("role:columnheader[{key}]"));
            assert!(header.size.width.0 > 0., "{key}");
            assert_eq!(bounds(&cell).origin.x, header.origin.x, "{key}");
            assert!(
                screen.matches(&format!("{cell} >> text:{value}")).unwrap(),
                "{key}"
            );
        }
        // The unmapped column must not fall through to the action renderer.
        assert_eq!(screen.count("role:button[Start Now #331]").unwrap(), 1);
    }
}

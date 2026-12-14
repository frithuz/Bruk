//! Project Work Queue view: intake banner, Board/List modes, unmatched issues drawer,
//! and right-hand issue inspector matching `04 WorkQueue.png`.

use factory_config::ProjectSettingsTab;
use factory_github::{
    ProjectWorkQueue, UnmatchedIssue, WorkQueueItem, WorkQueueStage, WorkQueueViewMode,
};
use factory_ui_common::controls::button;
use nsh_base::text_view::{
    Inline, MarkdownPlugin, MarkdownPlugins, ParseContext, TextViewPart, TextViewParts, mdast,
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
    let workflow_picker_open = signal(false);
    let filters = signal(QueueFilter::default());
    let project = computed(store::selected_project_id);

    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex_row()
        .bg(palette::canvas_bg())
        .child(scroll().flex_1().min_w(px(0.0)).child(dynamic(move || {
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

            let labels = computed(|| QueueLabels::new(
                &store::active_project_settings(),
                &store::active_work_queue(),
            ));
            let filter = computed(move || filters.get().for_project(&store::active_project_settings()));

            let has_filters = computed(move || {
                labels.with(|labels| labels.names.len() > 1 || labels.kinds.len() > 1)
                    || filter.with(|filter| filter.kind.is_some())
            });
            // Keep the filter groups in place when a choice updates the results.
            view().flex_1().p(px(18.0)).gap(px(14.0))
                .child(intake_banner())
                .child(dynamic(move || {
                    let labels = labels.get();
                    if has_filters.get() {
                        Some(QueueFilter::controls(&labels, filters, filter, workflow_picker_open))
                    } else {
                        None
                    }
                }))
                .child(dynamic(move || {
                    let labels = labels.get();
                    let settings = store::active_project_settings();
                    let mut queue = store::active_work_queue();
                    let filter = filter.get();
                    let is_unconfigured_empty = queue.items.is_empty()
                        && queue.unmatched_issues.is_empty()
                        && queue.repo_slug.is_empty()
                        && labels.names.len() <= 1;

                    // Only narrow the view's copy. Starts, slots and queue positions stay project-wide.
                    queue.items.retain(|item| filter.matches(&item.work_key));
                    queue.unmatched_issues.retain(|item| filter.matches(&item.work_key));
                    let view_mode = store::work_queue_view_mode();
                    let selected_issue = filter.selection(&queue);
                    let unmatched_expanded = store::work_queue_unmatched_expanded();
                    let mut body = view().flex_1().gap(px(14.0));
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
                    if !errors.is_empty() {
                        body = body.child(sync_error_banner(errors.join("\n")));
                    }

                    if is_unconfigured_empty {
                        body = body.child(work_queue_empty_card());
                    } else {
                        body = match view_mode {
                            WorkQueueViewMode::Board => {
                                body.child(board_view(&queue, &labels, selected_issue.as_ref(), workflow_picker_open))
                            }
                            WorkQueueViewMode::List => {
                                body.child(list_view(&queue, &labels, selected_issue.as_ref(), workflow_picker_open))
                            }
                        };
                    }

                    if !queue.unmatched_issues.is_empty() {
                        body = body.child(unmatched_issues_footer(&queue, &labels, unmatched_expanded));
                    }
                    body
                }))
                .into_element()
        })))
        .child(when(store::work_queue_inspector_visible, move || {
            inspector_panel(workflow_picker_open, filters)
        }))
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

    fn controls(
        labels: &QueueLabels,
        filters: Signal<Self>,
        filter: Memo<Self>,
        picker: Signal<bool>,
    ) -> View {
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
                        picker.set(false);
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
                        picker.set(false);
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
                    .on_press(move || {
                        picker.set(false);
                        filters.set(Self::default());
                    })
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

fn select_item(key: &WorkKey, picker: Signal<bool>) -> impl Fn() + use<> {
    work_action(key, move |key| {
        picker.set(false);
        store::select_work_queue_issue(key);
    })
}

fn board_view(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
    selected_issue: Option<&WorkKey>,
    workflow_picker_open: Signal<bool>,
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
                    workflow_picker_open,
                ))
                .child(lane_container(
                    queue,
                    labels,
                    WorkQueueStage::WorkedOn,
                    selected_issue,
                    workflow_picker_open,
                ))
                .child(lane_container(
                    queue,
                    labels,
                    WorkQueueStage::Done,
                    selected_issue,
                    workflow_picker_open,
                )),
        )
        .child(view().flex_1().min_w(px(0.0)).child(lane_container(
            queue,
            labels,
            WorkQueueStage::InProgress,
            selected_issue,
            workflow_picker_open,
        )))
        .child(view().flex_1().min_w(px(0.0)).child(lane_container(
            queue,
            labels,
            WorkQueueStage::NeedsYou,
            selected_issue,
            workflow_picker_open,
        )))
}

fn lane_container(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
    stage: WorkQueueStage,
    selected_issue: Option<&WorkKey>,
    workflow_picker_open: Signal<bool>,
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
            lane = lane.child(issue_card(
                item,
                labels.label(&item.work_key),
                is_selected,
                workflow_picker_open,
            ));
        }
    }

    lane
}

fn issue_card(
    item: &WorkQueueItem,
    label: Option<String>,
    is_selected: bool,
    workflow_picker_open: Signal<bool>,
) -> impl IntoElement {
    let work_id = work_id(&item.work_key);
    let stage = item.stage;
    let is_next_in_queue =
        stage == WorkQueueStage::ReadyForAgents && item.status_text == "Next in queue";
    // Waiting for a workflow switched off, that can't take issues, or held back from new runs
    // (BRUK-106).
    let wait = store::work_queue_item_wait(&item.work_key);
    let held = wait.is_some();

    let workflow_line = match item.run_number {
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
        .on_press(select_item(&item.work_key, workflow_picker_open))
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
                .on_press(select_item(&item.work_key, workflow_picker_open))
                .flex_1()
                .min_w(px(0.0))
                .child(match &wait {
                    Some(wait) => waiting_status(&card_test_id, wait).into_element(),
                    None => status_indicator(stage, &item.status_text).into_element(),
                }),
        );

    if is_next_in_queue {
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
                .on_press(select_item(&item.work_key, workflow_picker_open))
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
fn status_indicator(stage: WorkQueueStage, status_text: &str) -> impl IntoElement {
    let status_owned = status_text.to_owned();
    let (icon, color, weight) = match stage {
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

    view()
        .flex_row()
        .items_center()
        .gap(px(5.5))
        .child(icon)
        .child(
            text(status_owned)
                .shrink_and_truncate()
                .text_size(px(11.5))
                .font_weight(weight)
                .text_color(color),
        )
}

// --- List View --------------------------------------------------------------------------

fn list_view(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
    selected_issue: Option<&WorkKey>,
    workflow_picker_open: Signal<bool>,
) -> impl IntoElement {
    let mut stack = view().gap(px(12.0));

    for stage in WorkQueueStage::ALL {
        let items = queue.items_in_stage(*stage);
        let mut group = view()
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
                                text(items.len().to_string())
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .tabular_nums()
                                    .text_color(palette::text_muted()),
                            ),
                    ),
            );

        if items.is_empty() {
            group = group.child(
                view().px(px(14.0)).py(px(12.0)).child(
                    text("No work in this stage")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
            );
        } else {
            let total = items.len();
            for (idx, item) in items.into_iter().enumerate() {
                let is_selected = selected_issue == Some(&item.work_key);
                let is_last = idx + 1 == total;
                group = group.child(list_issue_row(
                    item,
                    labels.label(&item.work_key),
                    is_selected,
                    is_last,
                    workflow_picker_open,
                ));
            }
        }

        stack = stack.child(group);
    }

    stack
}

fn list_issue_row(
    item: &WorkQueueItem,
    label: Option<String>,
    is_selected: bool,
    is_last: bool,
    workflow_picker_open: Signal<bool>,
) -> impl IntoElement {
    let work_id = work_id(&item.work_key);
    let stage = item.stage;
    let workflow_line = match item.run_number {
        Some(run_no) => format!("{} · run #{run_no}", item.workflow_name),
        None => item.workflow_name.clone(),
    };
    let wait = store::work_queue_item_wait(&item.work_key);
    let held = wait.is_some();

    let mut row = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(14.0))
        .py(px(10.0))
        .bg(if is_selected {
            palette::card_selected_bg()
        } else {
            palette::card_bg()
        });

    if !is_last {
        row = row.border_b_1().border_color(palette::divider_color());
    }

    let list_row_id = format!("wq-list-row-{work_id}");
    row = row
        .child(
            button()
                .test_id(&list_row_id)
                .accessibility_label(format!(
                    "{} {}",
                    accessible_reference(label.as_deref(), item.reference()),
                    item.title
                ))
                .on_press(select_item(&item.work_key, workflow_picker_open))
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(icons::issue_open(palette::text_muted()))
                .child(
                    text(item.reference())
                        .min_w(px(40.0))
                        .text_size(px(12.0))
                        .tabular_nums()
                        .text_color(palette::text_muted()),
                )
                .child(
                    work_title(
                        label,
                        text(item.title.clone())
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    )
                    .flex_1()
                    .min_w(px(ROW_TITLE_MIN_WIDTH)),
                )
                .child(label_pill(&item.label))
                // The Workflow and Status columns cut what's too long for them with an ellipsis.
                // In a window too narrow for them beside the title's least width, they give up
                // room (BRUK-233).
                .child({
                    let column = list_column(LIST_WORKFLOW_WIDTH)
                        .test_id(&format!("{list_row_id}-workflow"));
                    if item.completed_in_tracker() && item.run_outcome.is_none() {
                        column
                    } else {
                        column
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .child(icons::workflow_branch(12.0, palette::text_muted()))
                            .child(
                                text(workflow_line)
                                    .shrink_and_truncate()
                                    .text_size(px(12.0))
                                    .text_color(palette::text_muted()),
                            )
                    }
                })
                .child(
                    list_column(LIST_STATUS_WIDTH)
                        .test_id(&format!("{list_row_id}-status"))
                        .child(match &wait {
                            Some(wait) => waiting_status(&list_row_id, wait).into_element(),
                            None => status_indicator(stage, &item.status_text).into_element(),
                        }),
                ),
        )
        .child(match stage {
            WorkQueueStage::ReadyForAgents => button()
                .disabled(held)
                .disabled_style(|s| s.opacity(0.45))
                .on_press(work_action(&item.work_key, store::start_work_queue_issue))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Start Now")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .into_element(),
            WorkQueueStage::NeedsYou => button()
                .on_press(select_item(&item.work_key, workflow_picker_open))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text("Review")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .into_element(),
            _ => view().w(px(68.0)).into_element(),
        });

    row
}

/// A column of a list row, `width` wide while the row has room, narrower in a row that hasn't.
fn list_column(width: f32) -> View {
    view().basis(px(width)).flex_shrink(1.0).min_w(px(0.0))
}

// --- Unmatched Issues Footer Disclosure -------------------------------------------------

fn unmatched_issues_footer(
    queue: &ProjectWorkQueue,
    labels: &QueueLabels,
    expanded: bool,
) -> impl IntoElement {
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

    let mut section = view().pt(px(2.0)).gap(px(10.0)).child(
        button()
            .test_id("wq-unmatched-toggle")
            .accessibility_label(disclosure_label.clone())
            .on_press(store::toggle_work_queue_unmatched_expanded)
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .hover(|s| s.opacity(0.8))
            .child(if expanded {
                icons::chevron_down(palette::link_blue()).into_element()
            } else {
                icons::chevron_right(palette::link_blue()).into_element()
            })
            .child(
                text(disclosure_label)
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::link_blue()),
            ),
    );

    if expanded && !queue.unmatched_issues.is_empty() {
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
        section = section.child(card);
    }

    section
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

fn inspector_panel(
    workflow_picker_open: Signal<bool>,
    filters: Signal<QueueFilter>,
) -> impl IntoElement {
    view()
        .test_id("wq-inspector-panel")
        .w(px(INSPECTOR_WIDTH))
        .flex_shrink_0()
        .border_l_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .child(scroll().flex_1().child(dynamic(move || {
            let queue = store::active_work_queue();
            let selected_issue = filters
                .get()
                .for_project(&store::active_project_settings())
                .selection(&queue);
            let picker_open = workflow_picker_open.get();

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

            inspector_content(&queue, item, picker_open, workflow_picker_open).into_element()
        })))
}

fn inspector_content(
    queue: &ProjectWorkQueue,
    item: &WorkQueueItem,
    picker_open: bool,
    workflow_picker_open: Signal<bool>,
) -> impl IntoElement {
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
    if !issue_url.is_empty() {
        heading_block = heading_block.child(
            view().flex_row().child(
                button()
                    .accessibility_label(tracker_open_label.clone())
                    .on_press(move || {
                        store::open_work_queue_issue_url(&issue_url);
                    })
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
                        outcome.status(run),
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
    panel = panel.child(inspector_actions(
        queue,
        item,
        picker_open,
        workflow_picker_open,
    ));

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
    let description = SharedString::from(description.to_owned());
    // A region of its own, so what it provides reaches this text view and nothing else in the
    // inspector.
    dynamic(move || {
        provide_context(description_parts());
        provide_context(MarkdownPlugins::new().with(LineBreaks));
        untrusted_markdown(description.clone())
    })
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
    value_color: AdaptiveColor,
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

fn inspector_actions(
    queue: &ProjectWorkQueue,
    item: &WorkQueueItem,
    picker_open: bool,
    workflow_picker_open: Signal<bool>,
) -> impl IntoElement {
    let start_key = item.work_key.clone();
    let skip_key = item.work_key.clone();

    match item.stage {
        WorkQueueStage::ReadyForAgents => {
            let mut block = view()
                .gap(px(8.0))
                .child(
                    view().flex_row().child(
                        button()
                            .test_id("wq-inspector-start-now")
                            .accessibility_label("Start Now")
                            .disabled(store::work_queue_item_wait(&item.work_key).is_some())
                            .disabled_style(|s| s.opacity(0.45))
                            .on_press(move || {
                                workflow_picker_open.set(false);
                                store::start_work_queue_issue(&start_key);
                            })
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
                        .child(
                            button()
                                .test_id("wq-inspector-use-another-workflow")
                                .accessibility_label("Use Another Workflow...")
                                .on_press(move || workflow_picker_open.set(!picker_open))
                                .px(px(11.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .active(|s| s.opacity(0.8))
                                .child(
                                    text("Use Another Workflow...")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(
                            button()
                                .test_id("wq-inspector-skip")
                                .accessibility_label("Skip")
                                .on_press(move || {
                                    workflow_picker_open.set(false);
                                    store::skip_work_queue_issue(&skip_key);
                                })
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
                );

            if picker_open {
                let mut picker = view()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_inset_bg())
                    .gap(px(4.0))
                    .child(
                        text("Assign workflow")
                            .px(px(6.0))
                            .pb(px(2.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_muted()),
                    );

                for wf in &queue.workflows {
                    let wf_name = wf.name.clone();
                    let wf_press = wf_name.clone();
                    let key = item.work_key.clone();
                    let is_current = item.workflow_name == wf_name;
                    picker = picker.child(
                        button()
                            .on_press(move || {
                                store::reassign_work_queue_workflow(&key, &wf_press);
                                workflow_picker_open.set(false);
                            })
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(if is_current {
                                palette::subtle_surface_bg()
                            } else {
                                AdaptiveColor::TRANSPARENT
                            })
                            .hover(|s| s.bg(palette::sidebar_hover_bg()))
                            // A name too long for the inspector wraps beside the check, which
                            // stays whole (BRUK-233).
                            .child(
                                text(wf_name)
                                    .shrink_and_wrap()
                                    .text_size(px(12.0))
                                    .font_weight(if is_current {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(palette::text_primary()),
                            )
                            .child(if is_current {
                                icons::check(palette::link_blue()).into_element()
                            } else {
                                view().into_element()
                            }),
                    );
                }

                block = block.child(picker);
            }

            block
        }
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

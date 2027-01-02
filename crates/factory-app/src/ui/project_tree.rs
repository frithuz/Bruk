//! Projects in the sidebar. Native Shell owns the tab stop, keyboard navigation,
//! focus, disclosure, typeahead and scrolling. Selection can move without opening a page.

use std::collections::HashMap;

use factory_types::{ProjectColor, ProjectId};
use factory_ui_common::controls::focus_ring;
use factory_ui_kit::{icons, long_text::TextInRow, palette, sidebar};
use factory_workflows::RunExecutionState;
use nsh_base::{Tree, TreeApi, TreeEntry, TreeItem, tree};
use nsh_core::prelude::*;

use super::{ActiveView, store};

#[derive(PartialEq)]
struct WorkflowStatus {
    running: usize,
    failed: bool,
}

#[derive(Default, PartialEq)]
struct Projects {
    roots: Vec<TreeItem>,
    statuses: HashMap<SharedString, WorkflowStatus>,
}

// Read a queue once per expanded project. The native tree needs only the names and
// stable keys, so a changing badge can refresh without invalidating the tree's rows.
fn projects_and_statuses() -> Projects {
    let mut data = Projects::default();
    for (id, name) in store::recent_projects() {
        let mut project = TreeItem::new(id.to_string(), name).expandable(true);
        if store::is_project_expanded(id) {
            project = project
                .child(TreeItem::new(format!("{id}/workspace"), "Workspace"))
                .child(TreeItem::new(format!("{id}/queue"), "Work queue"))
                .child(TreeItem::new(format!("{id}/workflows"), "Workflows"));
            let queue = store::work_queue_for_project(id);
            let demo = store::demo_mode().then(|| store::workflows_overview_for_project(id));
            for wf in &queue.workflows {
                // Use the full name, since distinct names can share a test-id slug.
                let key = SharedString::from(format!("{id}/workflow/{}", wf.name));
                data.statuses.insert(
                    key.clone(),
                    WorkflowStatus {
                        running: demo
                            .as_ref()
                            .and_then(|overview| {
                                overview.workflows.iter().find(|w| w.name == wf.name)
                            })
                            .map_or_else(
                                || queue.running_count_for_workflow(&wf.name),
                                |w| w.active_runs as usize,
                            ),
                        failed: wf.has_failed_run,
                    },
                );
                project = project.child(TreeItem::new(key, wf.name.clone()));
            }
            project = project
                .child(TreeItem::new(format!("{id}/agents"), "Agents"))
                .child(TreeItem::new(format!("{id}/chats"), "Chats"))
                .child(TreeItem::new(format!("{id}/history"), "Run history"));
        }
        data.roots.push(project);
    }
    data
}

fn page() -> Option<SharedString> {
    let id = store::selected_project_id()?;
    Some(
        match store::active_view() {
            ActiveView::Workspace => format!("{id}/workspace"),
            ActiveView::WorkQueue => format!("{id}/queue"),
            ActiveView::Workflows => format!("{id}/workflows"),
            ActiveView::Agents | ActiveView::AgentEditor => format!("{id}/agents"),
            ActiveView::WorkflowRun => {
                format!("{id}/workflow/{}", store::active_workflow_run_key().1)
            }
            ActiveView::Chat => format!("{id}/chats"),
            ActiveView::RunHistory => format!("{id}/history"),
            ActiveView::ProjectSettings => id.to_string(),
            _ => return None,
        }
        .into(),
    )
}

fn destination(key: &str) -> (ProjectId, &str) {
    let (project, path) = key.split_once('/').unwrap_or((key, ""));
    (
        project
            .parse()
            .expect("project tree key starts with its project ID"),
        path,
    )
}

fn open(key: &str) {
    let (id, path) = destination(key);
    match path {
        "" | "workspace" => store::select_project(id),
        "queue" => store::open_work_queue_for_project(id),
        "workflows" => store::open_workflows_for_project(id),
        "agents" => store::agent_editor::open_agents_for_project(id),
        "chats" => store::open_chats_for_project(id),
        "history" => store::open_run_history_for_project(id),
        _ => {
            if let Some(name) = path.strip_prefix("workflow/") {
                store::open_project_workflow(id, name);
            }
        }
    }
}

pub(super) fn projects() -> impl IntoElement {
    let handle = component_ref::<Tree>();
    let active = computed(page);
    let selected = signal(None::<SharedString>);
    effect(move || selected.set(active.get()));
    let data = computed(projects_and_statuses);
    let roots = computed(move || data.with(|data| data.roots.clone()));

    tree()
        .component_ref(&handle)
        .test_id("sidebar-project-tree")
        .accessibility_label("Projects")
        .flex_1()
        .min_h(px(0.0))
        .mx(px(-3.0))
        .items(roots)
        .selected(move || selected.get())
        .on_selected_change(move |key: &SharedString| selected.set(Some(key.clone())))
        .expanded(|| {
            Some(
                store::project_ids()
                    .into_iter()
                    .filter(|id| store::is_project_expanded(*id))
                    .map(|id| SharedString::from(id.to_string()))
                    .collect::<Vec<_>>(),
            )
        })
        .on_expand(|key: &SharedString| store::toggle_project_expanded(destination(key).0))
        .on_collapse(|key: &SharedString| store::toggle_project_expanded(destination(key).0))
        .on_action(|key: &SharedString| open(key))
        .item_class("group")
        .render_item(move |entry: &TreeEntry| {
            let (id, path) = destination(&entry.id);
            let key = entry.id.clone();
            // A click on the label opens the page immediately. The chevron area belongs
            // to the tree, whose native press expands or collapses the project.
            let link = view().focusable(false).accessible(false).on_press(move || {
                selected.set(Some(key.clone()));
                if let Some(api) = handle.api::<TreeApi>() {
                    api.focus();
                }
                open(&key);
            });
            let content = if entry.folder {
                project(link, id, entry.label.clone()).into_element()
            } else if path.starts_with("workflow/") {
                workflow(link, id, entry, data).into_element()
            } else {
                destination_row(link, id, path, entry).into_element()
            };
            view()
                .mx(px(3.0))
                .my(px(3.0))
                .ml(if entry.folder { px(3.0) } else { px(13.0) })
                .rounded(px(7.0))
                .group_focus_visible(focus_ring)
                .child(content)
        })
}

fn project(link: View, id: ProjectId, name: SharedString) -> impl IntoElement {
    let color = palette::project_color(ProjectColor::for_project_name(&name));
    let is_expanded = move || store::is_project_expanded(id);
    view()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .child(
            view()
                .w(px(24.0))
                .h(sidebar::metric(30.0, 6.0))
                .rounded(px(5.0))
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .child(dynamic(move || sidebar::disclosure(is_expanded()))),
        )
        .child(
            link.test_id(&format!("sidebar-project-{id}"))
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(7.5))
                .px(px(6.0))
                .py(sidebar::row_padding(7.0))
                .rounded(px(7.0))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .active(|s| s.opacity(0.8))
                .child(icons::folder(color).in_sidebar())
                .child(
                    text(name)
                        .shrink_and_truncate()
                        .text_size(sidebar::label(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
}

/// Highlight the open page independently of the native tree's keyboard focus.
fn destination_row(link: View, id: ProjectId, path: &str, entry: &TreeEntry) -> View {
    let key = entry.id.clone();
    // The native tree can release a row after the sidebar that
    // created it. Keep its subscription local to that row.
    let active = computed(move || page().as_ref() == Some(&key));
    let icon_color = move || ink(active, palette::text_secondary());
    let (slug, icon) = match path {
        "workspace" => ("workspace", icons::dashboard(icon_color)),
        "queue" => ("work-queue", icons::work_queue(icon_color)),
        "workflows" => ("workflows", icons::workflow_branch(14.0, icon_color)),
        "agents" => ("agents", icons::user_agent(icon_color)),
        "chats" => ("chats", icons::chat_bubbles(14.0, icon_color)),
        "history" => ("run-history", icons::clock_progress(12.5, icon_color)),
        _ => unreachable!("unknown project destination {path}"),
    };
    let test_id = format!("sidebar-{slug}-{id}");
    let mut row = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .px(px(9.0))
        .py(sidebar::row_padding(6.0))
        .rounded(px(7.0))
        .bg(move || {
            if active.get() {
                palette::nav_active_bg()
            } else {
                palette::transparent()
            }
        })
        .child(
            view()
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(icon.in_sidebar())
                .child(
                    text(entry.label.clone())
                        .text_size(sidebar::label(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || ink(active, palette::text_primary())),
                ),
        );
    if !matches!(path, "workspace" | "agents") {
        row = row.child(badges(id, path, active, &test_id));
    }
    link.test_id(&test_id)
        .rounded(px(7.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.85))
        .child(row)
}

fn ink(active: Memo<bool>, normal: palette::Color) -> palette::Color {
    if active.get() {
        palette::nav_active_fg()
    } else {
        normal
    }
}

fn badges(id: ProjectId, path: &str, active: Memo<bool>, test_id: &str) -> View {
    let mut badges = view()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(6.0));
    if matches!(path, "workflows" | "history") {
        let held = format!("{test_id}-held");
        badges = badges.child(dynamic(move || {
            let Some((state, count)) = store::held_runs_for_project(id) else {
                return view().into_element();
            };
            text(format!("{count} {}", state.label().to_lowercase()))
                .test_id(&held)
                .shrink_and_truncate()
                .text_size(sidebar::label(11.5))
                .font_weight(FontWeight::MEDIUM)
                .tabular_nums()
                .text_color(ink(active, palette::pill_warning_text()))
                .into_element()
        }));
    }
    let muted = move || ink(active, palette::text_muted());
    let count = move |value: usize| {
        text(value.to_string())
            .text_size(sidebar::label(11.0))
            .font_weight(FontWeight::MEDIUM)
            .tabular_nums()
            .text_color(muted)
    };
    match path {
        "queue" => badges.child(
            // Keep the count at the end of a long tracker name visible (BRUK-237).
            text(move || {
                let q = store::work_queue_for_project(id);
                let tracker = q.tracker_short_label();
                if tracker.is_empty() || q.source_rules.len() > 1 {
                    q.active_queue_count().to_string()
                } else {
                    format!("{tracker} · {}", q.active_queue_count())
                }
            })
            .test_id(&format!("{test_id}-badge"))
            .shrink_and_truncate_middle()
            .text_size(sidebar::label(11.0))
            .font_weight(FontWeight::MEDIUM)
            .tabular_nums()
            .text_color(muted),
        ),
        "workflows" => badges.child(dynamic(move || {
            count(store::workflows_overview_for_project(id).workflows.len())
        })),
        "chats" => badges.child(dynamic(move || {
            let (total, running) = store::chat_counts_for_project(id);
            if running > 0 {
                icons::status_running(ink(active, palette::link_blue()))
                    .in_sidebar()
                    .into_element()
            } else {
                count(total).into_element()
            }
        })),
        "history" => badges.child(dynamic(move || {
            let counts = store::run_counts_for_project(id);
            if counts.running + counts.needs_approval + counts.waiting > 0 && !store::demo_mode() {
                view()
                    .test_id(&format!("sidebar-run-history-{id}-running"))
                    .child(icons::status_running(ink(active, palette::link_blue())).in_sidebar())
                    .into_element()
            } else {
                count(store::work_queue_for_project(id).total_run_count() as usize).into_element()
            }
        })),
        _ => badges,
    }
}

fn workflow(link: View, id: ProjectId, entry: &TreeEntry, data: Memo<Projects>) -> View {
    let name = entry.label.clone();
    let key = entry.id.clone();
    let slug = name
        .to_ascii_lowercase()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let wf_test_id = format!("sidebar-workflow-{id}-{slug}");
    link.test_id(&wf_test_id).child(dynamic(move || {
        let (failed, running) = data.with(|data| {
            data.statuses
                .get(&key)
                .map(|status| (status.failed, status.running))
                .unwrap_or_default()
        });
        let is_active = store::active_view() == ActiveView::WorkflowRun
            && store::selected_project_id() == Some(id)
            && store::active_workflow_run_key().1 == name.as_str();
        let show_running_ring = is_active
            && matches!(
                store::active_workflow_run_state(),
                RunExecutionState::Running
                    | RunExecutionState::Pausing
                    | RunExecutionState::Resuming
            );
        let held = store::held_runs_for_workflow(id, &name);
        let trailing: AnyElement = if show_running_ring {
            icons::status_running(palette::nav_active_fg())
                .in_sidebar()
                .into_element()
        } else if let Some((state, count)) = held {
            // Runs held before a step (BRUK-105), as visibly as a failed one.
            text(if count == 1 {
                state.label().to_owned()
            } else {
                format!("{count} {}", state.label().to_lowercase())
            })
            .test_id(&format!("{wf_test_id}-held"))
            // Cut with an ellipsis rather than leave the workflow's name no room
            // (BRUK-237).
            .shrink_and_truncate()
            .text_size(sidebar::label(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if is_active {
                palette::nav_active_fg()
            } else {
                palette::pill_warning_text()
            })
            .into_element()
        } else if failed {
            text("Failed")
                .shrink_and_truncate()
                .text_size(sidebar::label(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_active {
                    palette::nav_active_fg()
                } else {
                    palette::destructive_text()
                })
                .into_element()
        } else if running > 0 {
            let label = if store::demo_mode() {
                "active"
            } else {
                "running"
            };
            text(format!("{running} {label}"))
                .shrink_and_truncate()
                .text_size(sidebar::label(11.5))
                .tabular_nums()
                .text_color(if is_active {
                    palette::nav_active_fg()
                } else {
                    palette::text_muted()
                })
                .into_element()
        } else {
            view().into_element()
        };

        view()
            .rounded(px(6.5))
            .hover(move |s| {
                if is_active {
                    s
                } else {
                    s.bg(palette::sidebar_hover_bg())
                }
            })
            .active(|s| s.opacity(0.85))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(9.0))
                    .py(sidebar::row_padding(6.0))
                    .rounded(px(6.5))
                    .bg(if is_active {
                        palette::nav_active_bg()
                    } else {
                        palette::transparent()
                    })
                    .child(
                        view()
                            .flex_1()
                            // Keep half the row for the name even with a long badge (BRUK-237).
                            // In compact mode this still leaves room for "1 running" at Large.
                            .min_w(relative(0.5))
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .child(
                                icons::workflow_branch(
                                    12.5,
                                    if is_active {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_muted()
                                    },
                                )
                                .in_sidebar(),
                            )
                            .child(
                                text(name.clone())
                                    .flex_1()
                                    .shrink_and_truncate()
                                    .text_size(sidebar::label(12.5))
                                    .font_weight(if is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if is_active {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_primary()
                                    }),
                            ),
                    )
                    .child(trailing),
            )
    }))
}

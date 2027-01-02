//! Main macOS desktop shell: unified header toolbar, left navigation rail, and active canvas.

mod command_palette;
pub(crate) mod documentation;
pub(crate) mod licenses;
mod project_tree;

pub(crate) use factory_ui_chat::{chat, workspace};
pub(crate) use factory_ui_kit::{icons, palette};
pub(crate) use factory_ui_ops::{
    dashboard, home_setup, inbox, machines, menubar, register_project,
};
pub(crate) use factory_ui_preferences::preferences;
pub(crate) use factory_ui_projects::{project_settings, work_queue};
pub(crate) use factory_ui_workflows::{
    agent_editor, agents, chart_editor as workflow_editor, runs, workflow_run, workflows,
};

use factory_config::PreferencesTab;
use factory_github::WorkQueueViewMode;
use factory_module_api::commands::CommandSource;
use factory_storage::DashboardGranularity;
use factory_ui_common::controls::{button, segment, select};
use factory_ui_common::module_chrome;
use factory_ui_kit::{long_text::TextInRow, sidebar};
use factory_workflows::RunExecutionState;
use nsh_base::{SelectItem, SelectValue};
use nsh_core::prelude::*;

use crate::store::{self, ActiveView};

const ALL_PROJECTS_VALUE: &str = "__all_projects__";
/// The widest the Dashboard's project filter grows: a longer project name is cut with an ellipsis
/// (BRUK-237).
const PROJECT_FILTER_MAX_WIDTH: f32 = 220.0;
/// Top-level macOS shell matching the reference Dashboard layout.
pub(crate) fn shell() -> impl IntoElement {
    static FIRST_BUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let _boot_span = crate::boot_log::once_span("boot.ui.shell_first_build", &FIRST_BUILD);
    shell_with(content_pane(), workflow_run_header_controls)
}

/// Let layout tests exercise a page with the actual sidebar, title
/// bar and footer before switching the application's content router.
pub fn shell_with<C: IntoElement + 'static>(
    content: impl IntoElement,
    controls: fn() -> C,
) -> impl IntoElement {
    view()
        .flex_1()
        .bg(palette::canvas_bg())
        .child(when(
            || store::active_view() == ActiveView::WorkflowEditor,
            workflow_editor::workflow_editor_header,
        ))
        .child(when(
            || store::active_view() != ActiveView::WorkflowEditor,
            move || top_header_bar(controls),
        ))
        .child(when(
            || store::manual_start_warning().is_some(),
            manual_start_dialog,
        ))
        .child(when(store::updater_banner_visible, update_banner))
        .child(module_shortcuts())
        .child(when(
            store::command_palette_open,
            command_palette::command_palette,
        ))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                .child(when(
                    || {
                        store::sidebar_visible()
                            && store::active_view() != ActiveView::WorkflowEditor
                    },
                    sidebar,
                ))
                .child(content),
        )
        .child(when(
            || showing_run() || !store::module_statusbar_items().is_empty(),
            footer_bar,
        ))
}

/// Whether the window shows a run, with its summary in the footer bar.
fn showing_run() -> bool {
    store::active_view() == ActiveView::WorkflowRun && !store::active_workflow_run().is_empty()
}

/// Binds the shortcuts of the modules' commands that apply to what the window shows. Bruk has
/// already left out any that one of its own commands, or an earlier module, uses.
fn module_shortcuts() -> impl IntoElement {
    dynamic(|| {
        for (shortcut, reference) in store::module_shortcuts() {
            let bindable = nsh_core::keymap::Keystroke::parse_with(shortcut.as_str(), true)
                .is_ok_and(|stroke| stroke.reserved(nsh_core::platform::Os::MacOs).is_none());
            if bindable {
                // As the menus' shortcuts do, it works whichever of Bruk's windows is in front.
                let options = KeyOptions {
                    scope: KeyScope::App,
                    ..KeyOptions::default()
                };
                nsh_core::element::on_key_with(shortcut.as_str(), options, move |_| {
                    store::run_module_command(&reference, CommandSource::Shortcut);
                });
            }
        }
        view()
    })
}

/// The window's header: the sidebar toggle and what the window shows on the left, the page's
/// controls and the modules' toolbar items on the right. In a window too narrow for both, the left
/// gives up room and cuts the title and subtitle with an ellipsis, so the controls stay whole and
/// in the window (BRUK-237).
fn top_header_bar<C: IntoElement + 'static>(controls: fn() -> C) -> impl IntoElement {
    nsh_base::title_bar()
        .test_id("app-header")
        .h(px(54.0))
        .bg(palette::header_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .pl(px(14.0))
                .pr(px(18.0))
                .child(
                    view()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            button()
                                .accessibility_label("Toggle Sidebar")
                                .expanded(|| Some(store::sidebar_visible()))
                                .on_press(store::toggle_sidebar)
                                .size(px(30.0))
                                .rounded(px(6.0))
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                                .active(|s| s.opacity(0.75))
                                .child(icons::sidebar_toggle(palette::text_secondary())),
                        )
                        .child(when(
                            || {
                                store::active_profile()
                                    .is_some_and(|p| p.channel() == factory_types::Channel::Dev)
                            },
                            || {
                                text(store::profile_title())
                                    .test_id("app-dev-profile")
                                    .max_w(px(190.0))
                                    .shrink_and_truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette::text_secondary())
                            },
                        ))
                        .child(header_title_block()),
                )
                .child(
                    nsh_base::toolbar()
                        .accessibility_label("View controls")
                        .test_id("app-header-controls")
                        .flex_shrink_0()
                        .flex_row()
                        .items_center()
                        .child(when(
                            // The welcome page has no data to filter. Keep the filters out of its tab order.
                            || {
                                store::active_view() == ActiveView::Dashboard
                                    && (!store::project_ids().is_empty()
                                        || !store::dashboard_snapshot().is_empty())
                            },
                            dashboard_header_controls,
                        ))
                        .child(when(
                            || store::active_view() == ActiveView::Inbox,
                            inbox::inbox_header_controls,
                        ))
                        .child(when(
                            || store::active_view() == ActiveView::Machines,
                            machines::machines_header_controls,
                        ))
                        .child(when(
                            || store::active_view() == ActiveView::WorkQueue,
                            work_queue_header_controls,
                        ))
                        .child(when(
                            || store::active_view() == ActiveView::Workflows,
                            workflows::workflows_header_controls,
                        ))
                        .child(when(
                            || store::active_view() == ActiveView::Agents,
                            agents::agents_header_controls,
                        ))
                        .child(when(
                            || store::active_view() == ActiveView::WorkflowRun,
                            controls,
                        ))
                        .child(module_chrome::module_toolbar_items()),
                ),
        )
}

/// What the window shows, and a line about it, one line each: the header is too short to wrap
/// them, so a long one is cut with an ellipsis (BRUK-237).
fn header_title_block() -> impl IntoElement {
    view()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .gap(px(1.0))
        .child(
            text(move || match store::active_view() {
                ActiveView::Dashboard => "Dashboard".to_owned(),
                ActiveView::Inbox => "Inbox".to_owned(),
                ActiveView::Machines => "Machines".to_owned(),
                ActiveView::WorkQueue => "Work queue".to_owned(),
                ActiveView::Workflows => "Workflows".to_owned(),
                ActiveView::Agents => "Agents".to_owned(),
                ActiveView::AgentEditor => {
                    store::agent_editor::with_agent_editor(|open| {
                        match open.draft.agent.name.trim() {
                            "" => "New agent".to_owned(),
                            name => name.to_owned(),
                        }
                    })
                    .unwrap_or_else(|| "Agent".to_owned())
                }
                ActiveView::WorkflowEditor => store::chart_editor::active()
                    .map(|s| s.editor.document().metadata().name.clone())
                    .unwrap_or_default(),
                ActiveView::WorkflowRun => store::active_workflow_run().workflow_name,
                ActiveView::ProjectSettings => "Project settings".to_owned(),
                ActiveView::RegisterProject => "Register Project".to_owned(),
                ActiveView::Chat => store::active_chat_meta()
                    .map(|chat| chat.title)
                    .unwrap_or_else(|| "New chat".to_owned()),
                ActiveView::Workspace => store::selected_project()
                    .map(|p| p.name)
                    .unwrap_or_else(|| "Workspace".to_owned()),
                ActiveView::RunHistory => "Run history".to_owned(),
            })
            .test_id("app-header-title")
            .role(AccessibilityRole::Header)
            .shrink_and_truncate()
            .text_size(px(16.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
        )
        .child(
            text(move || match store::active_view() {
                ActiveView::Dashboard => {
                    if store::project_ids().is_empty() && store::dashboard_snapshot().is_empty() {
                        "No activity yet".to_owned()
                    } else {
                        "Dates apply to usage and history only".to_owned()
                    }
                }
                ActiveView::Inbox => store::inbox_state().header_subtitle(),
                ActiveView::Machines => store::machines_fleet().header_subtitle(),
                ActiveView::WorkQueue => {
                    let queue = store::active_work_queue();
                    if queue.project_name.is_empty() {
                        "No project selected".to_owned()
                    } else if let settings = store::active_project_settings()
                        && settings.sources.iter().count() > 1
                    {
                        let sources = store::issue_sources();
                        let names = settings
                            .sources
                            .iter()
                            .map(|s| store::issue_source_name(&sources, &s.module_source_id))
                            .collect::<Vec<_>>();
                        format!("{} · {}", queue.project_name, names.join(" + "))
                    } else if queue.repo_slug.is_empty() {
                        format!("{} · No issue source connected", queue.project_name)
                    } else {
                        format!(
                            "{} · {} · {}",
                            queue.project_name, queue.tracker_name, queue.repo_slug
                        )
                    }
                }
                ActiveView::Workflows => {
                    let overview = store::active_workflows_overview();
                    if overview.project_name.is_empty() {
                        "No project selected".to_owned()
                    } else {
                        overview.header_subtitle()
                    }
                }
                ActiveView::Agents => {
                    let list = store::agent_editor::agent_list();
                    if list.project.is_empty() {
                        "No project selected".to_owned()
                    } else {
                        format!("{} · {} agents", list.project, list.agents.len())
                    }
                }
                ActiveView::AgentEditor => {
                    let project = store::selected_project()
                        .map(|p| p.name)
                        .unwrap_or_default();
                    let path = store::agent_editor::with_agent_editor(|open| {
                        (!open.draft.agent.id.is_empty()).then(|| open.draft.shown_path())
                    })
                    .flatten();
                    match path {
                        Some(path) => format!("{project} › Agents · {path}"),
                        None => format!("{project} › Agents"),
                    }
                }
                ActiveView::WorkflowEditor => {
                    let name = store::selected_project()
                        .map(|p| p.name)
                        .unwrap_or_default();
                    format!("{name} › Workflows")
                }
                ActiveView::WorkflowRun => {
                    let run = store::active_workflow_run();
                    if run.is_empty() {
                        format!("{} · No runs yet", run.project_name)
                    } else {
                        format!("{} · Run #{}", run.project_name, run.run_number)
                    }
                }
                ActiveView::ProjectSettings => {
                    let settings = store::active_project_settings();
                    if settings.project_name.is_empty() {
                        "No project selected".to_owned()
                    } else {
                        format!(
                            "{} · {}",
                            settings.project_name,
                            store::project_settings_tab().label()
                        )
                    }
                }
                ActiveView::RegisterProject => "Clone, create or link a repository".to_owned(),
                ActiveView::Chat => match store::selected_project() {
                    Some(project) => format!("{} · Chats", project.name),
                    None => "No project selected".to_owned(),
                },
                ActiveView::Workspace => store::selected_project()
                    .map(|p| format!("{} · {}", p.default_branch, p.root_path.display()))
                    .unwrap_or_else(|| "Select a project to run workflows".to_owned()),
                ActiveView::RunHistory => {
                    if store::selected_project().is_some() {
                        store::runs_page().header_subtitle()
                    } else {
                        "No project selected".to_owned()
                    }
                }
            })
            .test_id("app-header-subtitle")
            .shrink_and_truncate()
            .text_size(px(12.5))
            .text_color(palette::text_muted()),
        )
}

/// Request a pause or resume the saved run.
fn workflow_run_pause_button() -> impl IntoElement {
    button()
        .test_id("wf-header-pause")
        .accessibility_label(move || {
            Some(SharedString::from(
                if store::active_workflow_run_state() == RunExecutionState::Paused {
                    "Resume Run"
                } else {
                    "Pause Run"
                },
            ))
        })
        .disabled(|| {
            let state = store::active_workflow_run_state();
            !state.can_pause() && state != RunExecutionState::Paused
        })
        .on_press(store::toggle_pause_workflow_run)
        .w(px(32.0))
        .h_full()
        .rounded(px(7.0))
        .items_center()
        .justify_center()
        .border_r_1()
        .border_color(palette::divider_color())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.75))
        .disabled_style(|s| s.opacity(0.35))
        .child(dynamic(|| {
            if store::active_workflow_run_state() == RunExecutionState::Paused {
                icons::play_filled(palette::text_primary()).into_element()
            } else {
                icons::pause(palette::text_primary()).into_element()
            }
        }))
}

fn workflow_run_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Workflow run")
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            button()
                .test_id("wf-header-search")
                .accessibility_label("Search or run a command")
                .on_press(store::toggle_command_palette)
                .h(px(30.0))
                .w(px(236.0))
                .px(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.85))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .child(icons::search(palette::text_muted()))
                        .child(
                            text("Search or run a command")
                                .text_size(px(12.0))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    view()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.5))
                        .bg(palette::subtle_surface_bg())
                        .border_1()
                        .border_color(palette::divider_color())
                        .child(
                            text("⌘K")
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .h(px(30.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .child(workflow_run_pause_button())
                .child(
                    button()
                        .test_id("wf-header-stop")
                        .accessibility_label("Stop Run")
                        .disabled(|| store::active_workflow_run_state().is_terminal())
                        .on_press(store::stop_workflow_run)
                        .w(px(32.0))
                        .h_full()
                        .rounded(px(7.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .active(|s| s.opacity(0.75))
                        .disabled_style(|s| s.opacity(0.35))
                        .child(icons::stop_square(palette::text_primary())),
                ),
        )
        .child(
            button()
                .test_id("wf-header-edit")
                .accessibility_label("Edit Workflow")
                .on_press(store::edit_active_workflow)
                .h(px(30.0))
                .px(px(11.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .flex_row()
                .items_center()
                .gap(px(6.5))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(icons::pencil(palette::text_secondary()))
                .child(
                    text("Edit Workflow")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
}

fn work_queue_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Work queue")
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(work_queue_mode_segmented_control())
        .child(
            button()
                .test_id("wq-header-sync")
                .accessibility_label("Sync")
                .disabled(store::all_issue_sources_syncing)
                .on_press(store::sync_work_queue)
                .h(px(30.0))
                .px(px(11.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .disabled_style(|s| s.opacity(0.55))
                .child(icons::sync_arrows(palette::text_secondary()))
                .child(
                    text(|| {
                        let multiple = store::active_project_settings().sources.iter().count() > 1;
                        match (multiple, store::work_queue_syncing()) {
                            (true, true) => "Syncing sources…",
                            (true, false) => "Sync all",
                            (false, true) => "Syncing…",
                            (false, false) => "Sync",
                        }
                    })
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
                ),
        )
}

fn work_queue_mode_segmented_control() -> impl IntoElement {
    nsh_base::toggle_group()
        .flex_row()
        .items_center()
        .h(px(30.0))
        .p(px(2.5))
        .rounded(px(8.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0))
        .child(work_queue_mode_segment(WorkQueueViewMode::Board))
        .child(work_queue_mode_segment(WorkQueueViewMode::List))
}

fn work_queue_mode_segment(mode: WorkQueueViewMode) -> impl IntoElement {
    let is_active = move || store::work_queue_view_mode() == mode;

    segment(mode.label(), is_active)
        .on_change(move |_: &bool| store::set_work_queue_view_mode(mode))
}

fn dashboard_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Dashboard")
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(period_navigator())
        .child(granularity_segmented_control())
        .child(project_filter_dropdown())
}

fn period_navigator() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Usage period")
        .flex_row()
        .items_center()
        .h(px(30.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .child(
            button()
                .accessibility_label("Previous period")
                .disabled(move || !store::dashboard_snapshot().can_step_prev)
                .on_press(|| store::step_dashboard_period(-1))
                .w(px(28.0))
                .h_full()
                .rounded(px(7.0))
                .items_center()
                .justify_center()
                .border_r_1()
                .border_color(palette::divider_color())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.75))
                .disabled_style(|s| s.opacity(0.35))
                .child(icons::chevron_left(palette::text_secondary())),
        )
        .child(
            view()
                .px(px(12.0))
                .h_full()
                .items_center()
                .justify_center()
                .child(
                    text(move || store::dashboard_snapshot().period_label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            button()
                .accessibility_label("Next period")
                .disabled(move || !store::dashboard_snapshot().can_step_next)
                .on_press(|| store::step_dashboard_period(1))
                .w(px(28.0))
                .h_full()
                .rounded(px(7.0))
                .items_center()
                .justify_center()
                .border_l_1()
                .border_color(palette::divider_color())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.75))
                .disabled_style(|s| s.opacity(0.35))
                .child(icons::chevron_right(palette::text_secondary())),
        )
}

fn granularity_segmented_control() -> impl IntoElement {
    nsh_base::toggle_group()
        .flex_row()
        .items_center()
        .h(px(30.0))
        .p(px(2.5))
        .rounded(px(8.0))
        .bg(palette::segmented_track_bg())
        .gap(px(2.0))
        .child(granularity_segment(DashboardGranularity::Week))
        .child(granularity_segment(DashboardGranularity::Month))
}

fn granularity_segment(granularity: DashboardGranularity) -> impl IntoElement {
    let is_active = move || store::dashboard_granularity() == granularity;

    segment(granularity.label(), is_active)
        .on_change(move |_: &bool| store::set_dashboard_granularity(granularity))
}

/// The Dashboard's project filter. Its button grows with the project's name up to
/// [`PROJECT_FILTER_MAX_WIDTH`], and a name too long for that is cut with an ellipsis before the
/// chevron, which stays whole (BRUK-237).
fn project_filter_dropdown() -> impl IntoElement {
    let trigger = view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .h(px(30.0))
        .min_w(px(120.0))
        .max_w(px(PROJECT_FILTER_MAX_WIDTH))
        .px(px(11.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                store::dashboard_project_filter().unwrap_or_else(|| "All projects".to_owned())
            })
            .shrink_and_truncate()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id("dashboard-project-filter")
        .accessibility_label("Project filter")
        .items(move || {
            let mut items = vec![SelectItem::new(ALL_PROJECTS_VALUE, "All projects")];
            for name in store::dashboard_filter_options() {
                items.push(SelectItem::new(name.clone(), name));
            }
            items
        })
        .value(move || {
            let selected = store::dashboard_project_filter()
                .unwrap_or_else(|| ALL_PROJECTS_VALUE.to_owned());
            SelectValue::from(selected)
        })
        .on_change(|value: &Option<SharedString>| match value.as_deref() {
            None | Some(ALL_PROJECTS_VALUE) => store::set_dashboard_project_filter(None),
            Some(project) => store::set_dashboard_project_filter(Some(project.to_owned())),
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::End)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(trigger)
}

// --- Left Sidebar -----------------------------------------------------------------------

fn sidebar() -> impl IntoElement {
    view()
        .test_id("sidebar")
        .role(AccessibilityRole::Navigation)
        .label("Main navigation")
        .w(move || {
            if store::preferences().appearance.compact_sidebar {
                px(188.0)
            } else {
                px(210.0)
            }
        })
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .px(px(10.0))
        .py(px(12.0))
        .gap(px(12.0))
        .child(
            view()
                .gap(px(4.0))
                .child(sidebar_dashboard_item())
                .child(sidebar_inbox_item())
                .child(when(factory_flags::machines, sidebar_machines_item)),
        )
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .gap(px(4.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(8.0))
                        .pb(px(2.0))
                        .child(
                            text("Projects")
                                .role(AccessibilityRole::Header)
                                .text_size(sidebar::label(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_muted()),
                        )
                        .child(
                            button()
                                .accessibility_label("Register Project")
                                .selected(|| store::active_view() == ActiveView::RegisterProject)
                                .on_press(store::open_register_project)
                                .size(sidebar::metric(28.0, 3.0))
                                .rounded(px(6.0))
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                                .selected_style(|s| s.bg(palette::nav_active_bg()))
                                .active(|s| s.opacity(0.75))
                                .child(
                                    icons::plus(move || {
                                        if store::active_view() == ActiveView::RegisterProject {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::text_muted()
                                        }
                                    })
                                    .in_sidebar(),
                                ),
                        ),
                )
                .child(when(
                    || store::project_ids().is_empty(),
                    || {
                        view()
                            .px(px(8.0))
                            .gap(px(8.0))
                            .child(
                                text(|| {
                                    if store::archived_project_ids().is_empty() {
                                        "No projects yet"
                                    } else {
                                        "No active projects"
                                    }
                                })
                                .text_size(sidebar::label(12.5))
                                .text_color(palette::text_muted()),
                            )
                            .child(
                                button()
                                    .test_id("sidebar-empty-register-project")
                                    .accessibility_label(|| {
                                        Some(SharedString::from(
                                            if store::archived_project_ids().is_empty() {
                                                "Register a Project"
                                            } else {
                                                "Archived projects"
                                            },
                                        ))
                                    })
                                    .on_press(store::open_register_project)
                                    .py(sidebar::row_padding(7.0))
                                    .rounded(px(7.0))
                                    .border_1()
                                    .border_color(palette::border_color())
                                    .bg(palette::control_bg())
                                    .items_center()
                                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                                    .active(|s| s.opacity(0.8))
                                    .child(
                                        text(|| {
                                            if store::archived_project_ids().is_empty() {
                                                "Register Project"
                                            } else {
                                                "Archived projects"
                                            }
                                        })
                                        .text_size(sidebar::label(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::accent_text()),
                                    ),
                            )
                    },
                ))
                .child(when(
                    || !store::project_ids().is_empty(),
                    project_tree::projects,
                ))
                // Module views have their own controls and tab order outside the tree.
                .child(when(
                    || !store::module_sidebar_sections().is_empty(),
                    || {
                        scroll()
                            .max_h(relative(0.45))
                            .child(factory_ui_common::module_slots::module_sidebar_sections())
                    },
                )),
        )
        .child(when(
            || store::active_view() == ActiveView::WorkQueue,
            || {
                view()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(palette::divider_color())
                    .child(sidebar_agent_slots_summary())
            },
        ))
}

fn sidebar_agent_slots_summary() -> impl IntoElement {
    view()
        .px(px(10.0))
        .gap(px(1.5))
        .child(
            text("Agent slots")
                .text_size(sidebar::label(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(move || store::active_work_queue().agent_slots_summary())
                .text_size(sidebar::label(11.5))
                .tabular_nums()
                .text_color(palette::text_muted()),
        )
}

fn sidebar_item(
    destination: ActiveView,
    title: &'static str,
    icon: icons::Icon,
) -> nsh_base::ButtonElement {
    let selected = move || store::active_view() == destination;
    button()
        .selected(selected)
        .rounded(px(8.0))
        .flex_row()
        .items_center()
        .gap(px(9.0))
        .px(px(10.0))
        .h(sidebar::metric(35.0, 6.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .selected_style(|s| s.bg(palette::nav_active_bg()))
        .active(|s| s.opacity(0.85))
        .child(icon.in_sidebar())
        .child(
            text(title)
                .flex_1()
                .shrink_and_truncate()
                .text_size(sidebar::label(14.0))
                .font_weight(FontWeight::MEDIUM)
                .style_when(selected, |s| s.font_weight(FontWeight::SEMIBOLD))
                .text_color(move || {
                    if selected() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_primary()
                    }
                }),
        )
}

fn sidebar_tint(destination: ActiveView) -> palette::Color {
    if store::active_view() == destination {
        palette::nav_active_fg()
    } else {
        palette::text_secondary()
    }
}

fn sidebar_dashboard_item() -> impl IntoElement {
    sidebar_item(
        ActiveView::Dashboard,
        "Dashboard",
        icons::dashboard(|| sidebar_tint(ActiveView::Dashboard)),
    )
    .test_id("sidebar-dashboard-btn")
    .accessibility_label("Dashboard")
    .on_press(store::open_dashboard)
}

fn sidebar_inbox_item() -> impl IntoElement {
    sidebar_item(
        ActiveView::Inbox,
        "Inbox",
        icons::inbox(|| sidebar_tint(ActiveView::Inbox)),
    )
    .test_id("sidebar-inbox-btn")
    .accessibility_label(|| {
        Some(SharedString::from(format!(
            "Inbox, {} pending",
            store::pending_inbox_count()
        )))
    })
    .on_press(store::open_inbox)
    .child(when(
        || store::pending_inbox_count() > 0,
        || {
            let selected = || store::active_view() == ActiveView::Inbox;
            view()
                .min_w(px(22.0))
                .px(px(7.0))
                .py(px(2.0))
                .rounded_full()
                .items_center()
                .bg(move || {
                    if selected() {
                        palette::nav_active_fg()
                    } else {
                        palette::badge_orange_bg()
                    }
                })
                .child(
                    text(|| store::pending_inbox_count().to_string())
                        .text_size(sidebar::label(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .tabular_nums()
                        .text_color(move || {
                            if selected() {
                                palette::nav_active_bg()
                            } else {
                                palette::badge_orange_fg()
                            }
                        }),
                )
        },
    ))
}

fn sidebar_machines_item() -> impl IntoElement {
    sidebar_item(
        ActiveView::Machines,
        "Machines",
        icons::machines(|| sidebar_tint(ActiveView::Machines)),
    )
    .test_id("sidebar-machines-btn")
    .accessibility_label(|| {
        let count = store::machines().len();
        Some(SharedString::from(format!("Machines, {count} registered")))
    })
    .on_press(store::open_machines)
    .child(
        text(|| store::machines().len().to_string())
            .text_size(sidebar::label(12.0))
            .font_weight(FontWeight::MEDIUM)
            .tabular_nums()
            .text_color(|| sidebar_tint(ActiveView::Machines)),
    )
}

// --- Content Router ---------------------------------------------------------------------

fn content_pane() -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(when(
                    || store::active_view() == ActiveView::Dashboard,
                    dashboard::dashboard_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::Inbox,
                    inbox::inbox_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::Machines,
                    machines::machines_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::WorkQueue,
                    work_queue::work_queue_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::Workflows,
                    workflows::workflows_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::Agents,
                    agents::agents_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::AgentEditor,
                    agent_editor::agent_editor_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::WorkflowEditor,
                    workflow_editor::workflow_editor_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::WorkflowRun,
                    workflow_run::workflow_run_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::ProjectSettings,
                    project_settings::project_settings_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::Workspace,
                    workspace::workflow_workspace,
                ))
                .child(when(
                    || store::active_view() == ActiveView::RunHistory,
                    runs::run_history_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::RegisterProject,
                    register_project::register_project_view,
                ))
                .child(when(
                    || store::active_view() == ActiveView::Chat,
                    chat::chat_view,
                )),
        )
        .child(when(|| store::status_message().is_some(), status_banner))
}

/// The window's footer bar: the open run's summary on the run view, and the status bar items of
/// the modules that are on, at its right end. The run's summary takes the room the modules' items
/// leave it, so a long one, such as one naming a long branch, is cut with an ellipsis before
/// those items give up any (BRUK-237).
fn footer_bar() -> impl IntoElement {
    view()
        .test_id("app-footer")
        .h(px(28.0))
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .gap(px(14.0))
        .px(px(14.0))
        .bg(palette::header_bg())
        .border_t_1()
        .border_color(palette::border_color())
        .child(when(showing_run, run_footer_summary))
        // The run's summary fills the room before the items when it shows.
        .child(when(|| !showing_run(), || view().flex_1()))
        .child(module_chrome::module_status_items())
        .child(when(showing_run, active_modules_button))
}

/// The open run's state, where it runs, how long it took and what it cost. It takes the room the
/// footer's other items leave it, from its left: a summary too long for that room is cut with an
/// ellipsis, and Elapsed and the cost stay whole after it (BRUK-237).
fn run_footer_summary() -> impl IntoElement {
    dynamic(|| {
        let run = store::active_workflow_run();
        let dot_color = match run.execution_state {
            RunExecutionState::Running | RunExecutionState::Succeeded => {
                palette::provider_dot_green()
            }
            RunExecutionState::Paused
            | RunExecutionState::Pausing
            | RunExecutionState::Resuming
            | RunExecutionState::WaitingForSetup
            | RunExecutionState::NeedsApproval
            | RunExecutionState::Frozen
            | RunExecutionState::NeedsSignIn
            | RunExecutionState::TimedOut
            | RunExecutionState::SettingsChanged
            | RunExecutionState::Interrupted
            | RunExecutionState::MergeConflict => palette::review_amber(),
            RunExecutionState::Failed | RunExecutionState::Stopped => palette::destructive_text(),
        };
        view()
            .test_id("run-footer-summary")
            // From nothing, so the items after it keep their room; it takes what they leave.
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex_row()
            .items_center()
            .gap(px(14.0))
            .child(
                view()
                    .flex_shrink(1.0)
                    .min_w(px(0.0))
                    .flex_row()
                    .items_center()
                    .gap(px(6.5))
                    .child(view().w(px(6.5)).h(px(6.5)).rounded_full().bg(dot_color))
                    .child(
                        text(run.footer_summary())
                            .test_id("run-footer-summary-text")
                            .shrink_and_truncate()
                            .text_size(px(11.0))
                            .text_color(palette::text_secondary()),
                    ),
            )
            .child(
                text(format!("Elapsed {}", run.total_elapsed))
                    .test_id("run-footer-elapsed")
                    .text_size(px(11.0))
                    .tabular_nums()
                    .text_color(palette::text_muted()),
            )
            .child(
                text(run.usage.cost_label())
                    .test_id("run-footer-cost")
                    .text_size(px(11.0))
                    .tabular_nums()
                    .text_color(palette::text_muted()),
            )
    })
}

fn active_modules_button() -> impl IntoElement {
    button()
        .test_id("run-footer-active-modules")
        .accessibility_label("Active modules")
        .on_press(|| store::open_preferences_tab(PreferencesTab::Modules))
        .hover(|s| s.opacity(0.8))
        .child(
            text(move || {
                let count = store::active_workflow_run().active_modules_count;
                format!("{count} modules active")
            })
            .text_size(px(11.0))
            .text_color(palette::text_muted()),
        )
}

/// The status line: what the last action said, such as a module command's result or an error. A
/// message too long for one line, such as one naming a long path, wraps onto more (a path at its
/// slashes), so it can be read whole (BRUK-237).
fn status_banner() -> impl IntoElement {
    view()
        .test_id("status-line")
        .flex_row()
        .items_center()
        .justify_between()
        .px(px(18.0))
        .py(px(7.0))
        .bg(palette::header_bg())
        .border_t_1()
        .border_color(palette::border_color())
        .child(
            text(move || store::status_message().unwrap_or_default())
                .test_id("status-line-text")
                .accessibility_live_region(|| nsh_core::LiveRegion::Polite)
                .shrink_and_wrap()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn manual_start_dialog() -> impl IntoElement {
    let untrusted = store::manual_start_warning().is_some_and(|message| !message.is_empty());
    let title = if untrusted {
        "Run work from an untrusted author?"
    } else {
        "Review accounts"
    };
    let panel = view()
        .test_id("manual-start-dialog")
        .w(px(440.0))
        .p(px(20.0))
        .gap(px(14.0))
        .rounded(px(12.0))
        .bg(palette::card_bg())
        .child(text(title).font_weight(FontWeight::SEMIBOLD).text_color(palette::text_primary()))
        .child(scroll().max_h(px(360.0)).child(dynamic(move || {
            let mut body = view().gap(px(10.0));
            if untrusted {
                body = body.child(text(store::manual_start_warning().unwrap_or_default())
                    .text_size(px(13.0)).text_color(palette::text_primary()))
                    .child(text("The workflow may act on instructions from this author. Only continue if you’ve reviewed the work. This allows one run and leaves trust settings unchanged.")
                    .text_size(px(13.0)).text_color(palette::text_secondary()));
            }
            let rows = store::manual_account_rows();
            if !rows.is_empty() {
                body = body.child(text(store::manual_start_summary()).text_size(px(13.0)).text_color(palette::text_secondary()));
            }
            for row in rows {
                body = body.child(factory_ui_common::accounts::account_picker(
                    "manual", row, false, store::set_manual_account,
                ));
            }
            body
        })))
        .child(view().flex_row().justify_end().gap(px(8.0))
            .child(secondary_button("Cancel", store::cancel_manual_start))
            .child(dynamic(|| {
                if store::manual_account_rows().iter().any(|row| row.problem.is_some()) {
                    return text("Review account setup").text_size(px(12.0)).text_color(palette::warning_text()).into_element();
                }
                primary_button("Run Once", store::confirm_manual_start).into_element()
            })));
    nsh_base::dialog()
        .label(title)
        .animation(nsh_core::ModalAnimation::None)
        .on_cancel(store::cancel_manual_start)
        .child(
            view()
                .flex_1()
                .p(px(20.0))
                .items_center()
                .justify_center()
                .bg(rgba(0x00000055))
                .child(panel),
        )
}

fn update_banner() -> impl IntoElement {
    use crate::updater::{UpdaterState, format_bytes};

    view()
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(8.0))
        .bg(palette::subtle_surface_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .child(dynamic(|| {
            let state = store::updater_state();
            let message = match &state {
                UpdaterState::Available(update) => match &update.install_blocked_reason {
                    Some(reason) => format!("Bruk v{} is available. {reason}", update.version),
                    None => format!("Bruk v{} is available.", update.version),
                },
                UpdaterState::Downloading {
                    update,
                    received,
                    total,
                } => match (total, state.download_percent()) {
                    (Some(total), Some(pct)) => format!(
                        "Downloading Bruk v{} — {} / {} ({pct}%)",
                        update.version,
                        format_bytes(*received),
                        format_bytes(*total)
                    ),
                    _ => format!(
                        "Downloading Bruk v{} — {}",
                        update.version,
                        format_bytes(*received)
                    ),
                },
                UpdaterState::ReadyToRestart { version, .. } => {
                    format!("Bruk v{version} is ready to install.")
                }
                UpdaterState::Installing { version } => format!("Installing Bruk v{version}…"),
                UpdaterState::StagedOnQuit { version } => {
                    format!("Bruk v{version} will install when you quit.")
                }
                _ => String::new(),
            };

            let mut actions = view().flex_row().items_center().gap(px(8.0));
            match &state {
                UpdaterState::Available(update) if update.can_install => {
                    actions = actions.child(primary_button(
                        "Download Update",
                        store::download_available_update,
                    ));
                }
                UpdaterState::Available(_) => {
                    actions =
                        actions.child(primary_button("Download", store::open_update_download_url));
                }
                UpdaterState::ReadyToRestart { .. } => {
                    actions = actions
                        .child(secondary_button(
                            "Install on Quit",
                            store::stage_update_for_quit,
                        ))
                        .child(primary_button(
                            "Restart to Update",
                            store::install_and_restart_update,
                        ));
                }
                UpdaterState::StagedOnQuit { .. } => {
                    actions = actions.child(secondary_button(
                        "Restart Now",
                        store::restart_for_staged_update,
                    ));
                }
                _ => {}
            }

            if !state.is_busy() {
                actions = actions.child(secondary_button("Later", store::dismiss_updater_banner));
            }

            view()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    text(message)
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                )
                .child(actions)
        }))
}

fn primary_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .on_press(on_press)
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(palette::nav_active_bg())
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
}

fn secondary_button(label: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    button()
        .on_press(on_press)
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::card_bg()))
        .active(|s| s.opacity(0.8))
        .child(
            text(label)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

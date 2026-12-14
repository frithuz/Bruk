//! Main macOS desktop shell: unified header toolbar, left navigation rail, and active canvas.

mod command_palette;
pub(crate) mod documentation;
pub(crate) mod licenses;

pub(crate) use factory_ui_chat::{chat, workspace};
pub(crate) use factory_ui_kit::{icons, palette};
pub(crate) use factory_ui_ops::{
    dashboard, home_setup, inbox, machines, menubar, register_project,
};
pub(crate) use factory_ui_preferences::preferences;
pub(crate) use factory_ui_projects::{project_settings, work_queue};
pub(crate) use factory_ui_workflows::{
    chart_editor as workflow_editor, runs, workflow_run, workflows,
};

use factory_config::PreferencesTab;
use factory_github::WorkQueueViewMode;
use factory_module_api::commands::CommandSource;
use factory_storage::DashboardGranularity;
use factory_types::{ProjectColor, ProjectId};
use factory_ui_common::module_chrome;
use factory_ui_kit::long_text::TextInRow;
use factory_workflows::RunExecutionState;
use nsh_base::{SelectItem, SelectValue, button, select};
use nsh_core::prelude::*;

use crate::store::{self, ActiveView};

const ALL_PROJECTS_VALUE: &str = "__all_projects__";
/// The widest the Dashboard's project filter grows: a longer project name is cut with an ellipsis
/// (BRUK-237).
const PROJECT_FILTER_MAX_WIDTH: f32 = 220.0;
/// The least a workflow's row in the sidebar leaves its icon and name beside a long badge, such as
/// Agent settings changed, which is cut with an ellipsis instead (BRUK-237).
const SIDEBAR_WORKFLOW_NAME_MIN_WIDTH: f32 = 80.0;

/// Top-level macOS shell matching the reference Dashboard layout.
pub(crate) fn shell() -> impl IntoElement {
    static FIRST_BUILD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let _boot_span = crate::boot_log::once_span("boot.ui.shell_first_build", &FIRST_BUILD);
    view()
        .flex_1()
        .bg(palette::canvas_bg())
        .child(when(
            || store::active_view() == ActiveView::WorkflowEditor,
            workflow_editor::workflow_editor_header,
        ))
        .child(when(
            || store::active_view() != ActiveView::WorkflowEditor,
            top_header_bar,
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
                .child(content_pane()),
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
fn top_header_bar() -> impl IntoElement {
    view()
        .test_id("app-header")
        .h(px(54.0))
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .pl(move || {
            let inset = nsh_core::element::desktop::title_bar().left.0;
            if inset > 0.0 {
                px(inset + 10.0)
            } else {
                px(14.0)
            }
        })
        .pr(px(18.0))
        .bg(palette::header_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .window_drag(true)
        .child(
            view()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    view().window_drag(false).child(
                        button()
                            .accessibility_label("Toggle Sidebar")
                            .on_press(store::toggle_sidebar)
                            .w(px(26.0))
                            .h(px(26.0))
                            .rounded(px(6.0))
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(palette::sidebar_hover_bg()))
                            .active(|s| s.opacity(0.75))
                            .child(icons::sidebar_toggle(palette::text_secondary())),
                    ),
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
            view()
                .test_id("app-header-controls")
                .flex_shrink_0()
                .flex_row()
                .items_center()
                .child(when(
                    || store::active_view() == ActiveView::Dashboard,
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
                    || store::active_view() == ActiveView::WorkflowRun,
                    workflow_run_header_controls,
                ))
                .child(module_chrome::module_toolbar_items()),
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
            .shrink_and_truncate()
            .text_size(px(14.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
        )
        .child(
            text(move || match store::active_view() {
                ActiveView::Dashboard => {
                    let snap = store::dashboard_snapshot();
                    if snap.is_empty() {
                        "No activity yet".to_owned()
                    } else {
                        format!("{} · {}", snap.filter_label, snap.date_range_label)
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
                ActiveView::RegisterProject => {
                    "Clone into your Bruk folder or link an existing clone".to_owned()
                }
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
            .text_size(px(11.5))
            .text_color(palette::text_muted()),
        )
}

/// Pauses or resumes the open run. Pausing only changes what the run view shows so far, so it
/// sits behind the `run-pause` build flag.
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
            !matches!(
                store::active_workflow_run_state(),
                RunExecutionState::Running | RunExecutionState::Paused
            )
        })
        .on_press(store::toggle_pause_workflow_run)
        .w(px(32.0))
        .h_full()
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
    view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .window_drag(false)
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
                .overflow_hidden()
                .child(when(factory_flags::run_pause, workflow_run_pause_button))
                .child(
                    button()
                        .test_id("wf-header-stop")
                        .accessibility_label("Stop Run")
                        .disabled(|| store::active_workflow_run_state().is_terminal())
                        .on_press(store::stop_workflow_run)
                        .w(px(32.0))
                        .h_full()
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
    view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .window_drag(false)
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
    view()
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

    button()
        .on_press(move || store::set_work_queue_view_mode(mode))
        .px(px(11.0))
        .h_full()
        .rounded(px(6.0))
        .items_center()
        .justify_center()
        .bg(move || {
            if is_active() {
                palette::control_bg()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .active(|s| s.opacity(0.8))
        .child(
            text(mode.label())
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_active() {
                        palette::text_primary()
                    } else {
                        palette::text_muted()
                    }
                }),
        )
}

fn dashboard_header_controls() -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .window_drag(false)
        .child(period_navigator())
        .child(granularity_segmented_control())
        .child(project_filter_dropdown())
}

fn period_navigator() -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .h(px(30.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .overflow_hidden()
        .child(
            button()
                .accessibility_label("Previous period")
                .disabled(move || !store::dashboard_snapshot().can_step_prev)
                .on_press(|| store::step_dashboard_period(-1))
                .w(px(28.0))
                .h_full()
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
    view()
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

    button()
        .on_press(move || store::set_dashboard_granularity(granularity))
        .px(px(11.0))
        .h_full()
        .rounded(px(6.0))
        .items_center()
        .justify_center()
        .bg(move || {
            if is_active() {
                palette::control_bg()
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .active(|s| s.opacity(0.8))
        .child(
            text(granularity.label())
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if is_active() {
                        palette::text_primary()
                    } else {
                        palette::text_muted()
                    }
                }),
        )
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
        .gap(px(16.0))
        .child(
            view()
                .gap(px(2.0))
                .child(sidebar_dashboard_item())
                .child(sidebar_inbox_item())
                .child(when(factory_flags::machines, sidebar_machines_item)),
        )
        .child(
            scroll().flex_1().child(
                view()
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
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_muted()),
                            )
                            .child(
                                button()
                                    .accessibility_label("Register Project")
                                    .on_press(store::open_register_project)
                                    .w(px(22.0))
                                    .h(px(22.0))
                                    .rounded(px(6.0))
                                    .items_center()
                                    .justify_center()
                                    .bg(move || {
                                        if store::active_view() == ActiveView::RegisterProject {
                                            palette::nav_active_bg()
                                        } else {
                                            AdaptiveColor::TRANSPARENT
                                        }
                                    })
                                    .hover(|s| s.bg(palette::sidebar_hover_bg()))
                                    .active(|s| s.opacity(0.75))
                                    .child(icons::plus(move || {
                                        if store::active_view() == ActiveView::RegisterProject {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::text_muted()
                                        }
                                    })),
                            ),
                    )
                    .child(when(
                        || store::project_ids().is_empty(),
                        || {
                            view()
                                .mx(px(4.0))
                                .mt(px(4.0))
                                .p(px(10.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(palette::divider_color())
                                .bg(palette::card_bg())
                                .gap(px(6.0))
                                .child(
                                    text("No projects yet")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::text_secondary()),
                                )
                                .child(
                                    text("Register a local repository to get started.")
                                        .text_size(px(11.0))
                                        .text_color(palette::text_muted()),
                                )
                                .child(
                                    button()
                                        .test_id("sidebar-empty-register-project")
                                        .accessibility_label("Register a Project")
                                        .on_press(store::open_register_project)
                                        .mt(px(2.0))
                                        .px(px(8.0))
                                        .py(px(4.5))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::control_bg())
                                        .items_center()
                                        .justify_center()
                                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                                        .active(|s| s.opacity(0.8))
                                        .child(
                                            text("Register Project")
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(palette::text_primary()),
                                        ),
                                )
                        },
                    ))
                    .child(each(
                        store::project_ids,
                        |id: &ProjectId| *id,
                        |id, _| sidebar_project_row(id.get_untracked()),
                    ))
                    // The modules' sections for the selected project (`sidebar.section`)
                    .child(factory_ui_common::module_slots::module_sidebar_sections()),
            ),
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
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(move || store::active_work_queue().agent_slots_summary())
                .text_size(px(11.5))
                .tabular_nums()
                .text_color(palette::text_muted()),
        )
}

fn sidebar_dashboard_item() -> impl IntoElement {
    let is_active = || store::active_view() == ActiveView::Dashboard;
    button()
        .test_id("sidebar-dashboard-btn")
        .accessibility_label("Dashboard")
        .on_press(store::open_dashboard)
        .rounded(px(7.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(move || {
                    if is_active() {
                        palette::nav_active_bg()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .child(icons::dashboard(move || {
                    if is_active() {
                        palette::nav_active_fg()
                    } else {
                        palette::text_secondary()
                    }
                }))
                .child(
                    text("Dashboard")
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if is_active() {
                                palette::nav_active_fg()
                            } else {
                                palette::text_primary()
                            }
                        }),
                ),
        )
}

fn sidebar_inbox_item() -> impl IntoElement {
    let is_active = || store::active_view() == ActiveView::Inbox;
    button()
        .test_id("sidebar-inbox-btn")
        .on_press(store::open_inbox)
        .rounded(px(7.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(move || {
                    if is_active() {
                        palette::nav_active_bg()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(9.0))
                        .child(icons::inbox(move || {
                            if is_active() {
                                palette::nav_active_fg()
                            } else {
                                palette::text_secondary()
                            }
                        }))
                        .child(
                            text("Inbox")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || {
                                    if is_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_primary()
                                    }
                                }),
                        ),
                )
                .child(when(
                    || store::pending_inbox_count() > 0,
                    move || {
                        view()
                            .min_w(px(22.0))
                            .px(px(7.0))
                            .py(px(1.5))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .bg(move || {
                                if is_active() {
                                    AdaptiveColor::new(rgba(0xFFFFFF38), rgba(0xFFFFFF38))
                                } else {
                                    palette::badge_orange_bg()
                                }
                            })
                            .child(
                                text(move || store::pending_inbox_count().to_string())
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .tabular_nums()
                                    .text_color(palette::nav_active_fg()),
                            )
                    },
                )),
        )
}

fn sidebar_machines_item() -> impl IntoElement {
    let is_active = || store::active_view() == ActiveView::Machines;
    button()
        .test_id("sidebar-machines-btn")
        .accessibility_label(move || {
            let count = store::machines().len();
            Some(SharedString::from(format!("Machines, {count} registered")))
        })
        .on_press(store::open_machines)
        .rounded(px(7.0))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(7.0))
                .bg(move || {
                    if is_active() {
                        palette::nav_active_bg()
                    } else {
                        AdaptiveColor::TRANSPARENT
                    }
                })
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(9.0))
                        .child(icons::machines(move || {
                            if is_active() {
                                palette::nav_active_fg()
                            } else {
                                palette::text_secondary()
                            }
                        }))
                        .child(
                            text("Machines")
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || {
                                    if is_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_primary()
                                    }
                                }),
                        ),
                )
                .child(
                    text(move || store::machines().len().to_string())
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .tabular_nums()
                        .text_color(move || {
                            if is_active() {
                                palette::nav_active_fg()
                            } else {
                                palette::text_muted()
                            }
                        }),
                ),
        )
}

fn sidebar_project_row(id: ProjectId) -> impl IntoElement {
    let is_selected = move || {
        store::active_view() == ActiveView::Workspace && store::selected_project_id() == Some(id)
    };
    let is_expanded = move || store::is_project_expanded(id);

    view()
        .gap(px(2.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .child(
                    button()
                        .accessibility_label(move || {
                            let name = store::project_by_id(id).map(|p| p.name).unwrap_or_default();
                            Some(SharedString::from(if is_expanded() {
                                format!("Collapse {name}")
                            } else {
                                format!("Expand {name}")
                            }))
                        })
                        .on_press(move || store::toggle_project_expanded(id))
                        .w(px(20.0))
                        .h(px(24.0))
                        .rounded(px(5.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::sidebar_hover_bg()))
                        .child(dynamic(move || {
                            if is_expanded() {
                                icons::chevron_down(palette::text_muted()).into_element()
                            } else {
                                icons::chevron_right(palette::text_muted()).into_element()
                            }
                        })),
                )
                .child(
                    button()
                        .test_id(&format!("sidebar-project-{id}"))
                        .flex_1()
                        .min_w(px(0.0))
                        .on_press(move || store::select_project(id))
                        .rounded(px(7.0))
                        .hover(|s| s.bg(palette::sidebar_hover_bg()))
                        .active(|s| s.opacity(0.8))
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(7.5))
                                .px(px(6.0))
                                .py(px(5.5))
                                .rounded(px(7.0))
                                .bg(move || {
                                    if is_selected() {
                                        palette::nav_active_bg()
                                    } else {
                                        AdaptiveColor::TRANSPARENT
                                    }
                                })
                                .child(icons::folder(move || {
                                    if is_selected() {
                                        palette::nav_active_fg()
                                    } else {
                                        let color = store::project_by_id(id)
                                            .map(|p| ProjectColor::for_project_name(&p.name))
                                            .unwrap_or(ProjectColor::Blue);
                                        palette::project_color(color)
                                    }
                                }))
                                // A long name is cut with an ellipsis at the sidebar's edge
                                // (BRUK-237).
                                .child(
                                    text(move || {
                                        store::project_by_id(id).map(|p| p.name).unwrap_or_default()
                                    })
                                    .shrink_and_truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || {
                                        if is_selected() {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::text_primary()
                                        }
                                    }),
                                ),
                        ),
                ),
        )
        .child(when(is_expanded, move || sidebar_project_children(id)))
}

fn sidebar_project_children(id: ProjectId) -> impl IntoElement {
    let is_work_queue_active = move || {
        store::active_view() == ActiveView::WorkQueue && store::selected_project_id() == Some(id)
    };

    let work_queue_test_id = format!("sidebar-work-queue-{id}");

    view()
        .pl(px(10.0))
        .pb(px(4.0))
        .gap(px(3.0))
        .child(
            button()
                .test_id(&work_queue_test_id)
                .accessibility_label(move || {
                    let name = store::project_by_id(id).map(|p| p.name).unwrap_or_default();
                    Some(SharedString::from(format!("Work queue for {name}")))
                })
                .on_press(move || store::open_work_queue_for_project(id))
                .rounded(px(7.0))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .active(|s| s.opacity(0.85))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(move || {
                            if is_work_queue_active() {
                                palette::nav_active_bg()
                            } else {
                                AdaptiveColor::TRANSPARENT
                            }
                        })
                        .child(
                            view()
                                .flex_shrink_0()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(icons::work_queue(move || {
                                    if is_work_queue_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_secondary()
                                    }
                                }))
                                .child(
                                    text("Work queue")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || {
                                            if is_work_queue_active() {
                                                palette::nav_active_fg()
                                            } else {
                                                palette::text_primary()
                                            }
                                        }),
                                ),
                        )
                        // The issue tracker and how many issues are queued. Too long for the
                        // row, it's cut in its middle, so the count at its end still shows
                        // (BRUK-237).
                        .child(
                            text(move || {
                                let q = store::work_queue_for_project(id);
                                let tracker = q.tracker_short_label();
                                if tracker.is_empty() || q.source_rules.len() > 1 {
                                    q.active_queue_count().to_string()
                                } else {
                                    format!("{tracker} · {}", q.active_queue_count())
                                }
                            })
                            .test_id(&format!("sidebar-work-queue-{id}-badge"))
                            .shrink_and_truncate_middle()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .tabular_nums()
                            .text_color(move || {
                                if is_work_queue_active() {
                                    palette::nav_active_fg()
                                } else {
                                    palette::text_muted()
                                }
                            }),
                        ),
                ),
        )
        .child({
            let is_workflows_active = move || {
                store::active_view() == ActiveView::Workflows
                    && store::selected_project_id() == Some(id)
            };
            let workflows_test_id = format!("sidebar-workflows-{id}");

            button()
                .test_id(&workflows_test_id)
                .accessibility_label(move || {
                    let name = store::project_by_id(id).map(|p| p.name).unwrap_or_default();
                    Some(SharedString::from(format!("Workflows for {name}")))
                })
                .on_press(move || store::open_workflows_for_project(id))
                .rounded(px(7.0))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .active(|s| s.opacity(0.85))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(move || {
                            if is_workflows_active() {
                                palette::nav_active_bg()
                            } else {
                                AdaptiveColor::TRANSPARENT
                            }
                        })
                        .child(
                            view()
                                .flex_shrink_0()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(icons::workflow_branch(14.0, move || {
                                    if is_workflows_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_secondary()
                                    }
                                }))
                                .child(
                                    text("Workflows")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || {
                                            if is_workflows_active() {
                                                palette::nav_active_fg()
                                            } else {
                                                palette::text_primary()
                                            }
                                        }),
                                ),
                        )
                        .child(
                            view()
                                .flex_shrink(1.0)
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                // Runs held before a step (BRUK-105), as visibly as they are
                                // anywhere else, cut with an ellipsis before the count when it's
                                // too long for the row (BRUK-237).
                                .child(dynamic(move || {
                                    let Some((state, count)) = store::held_runs_for_project(id)
                                    else {
                                        return view().into_element();
                                    };
                                    text(format!("{count} {}", state.label().to_lowercase()))
                                        .test_id(&format!("sidebar-workflows-{id}-held"))
                                        .shrink_and_truncate()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .tabular_nums()
                                        .text_color(if is_workflows_active() {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::pill_warning_text()
                                        })
                                        .into_element()
                                }))
                                .child(
                                    text(move || {
                                        store::workflows_overview_for_project(id)
                                            .workflows
                                            .len()
                                            .to_string()
                                    })
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .tabular_nums()
                                    .text_color(move || {
                                        if is_workflows_active() {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::text_muted()
                                        }
                                    }),
                                ),
                        ),
                )
        })
        .child(dynamic(move || {
            let queue = store::work_queue_for_project(id);
            let active_view = store::active_view();
            let active_key = store::active_workflow_run_key();
            let active_run = store::active_workflow_run();
            let mut list = view().gap(px(1.5));
            for wf in &queue.workflows {
                let wf_name = wf.name.clone();
                let wf_click = wf_name.clone();
                let slug = wf_name
                    .to_ascii_lowercase()
                    .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
                let wf_test_id = format!("sidebar-workflow-{id}-{slug}");
                let is_active = active_view == ActiveView::WorkflowRun
                    && active_key.0 == queue.project_name
                    && active_key.1 == wf_name;
                let running = queue.running_count_for_workflow(&wf.name);
                let show_running_ring = is_active
                    && matches!(
                        active_run.execution_state,
                        RunExecutionState::Running | RunExecutionState::Paused
                    );

                let held = store::held_runs_for_workflow(id, &wf.name);
                let trailing: AnyElement = if show_running_ring {
                    icons::status_running(palette::nav_active_fg()).into_element()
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
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_active {
                        palette::nav_active_fg()
                    } else {
                        palette::pill_warning_text()
                    })
                    .into_element()
                } else if wf.has_failed_run {
                    text("Failed")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_active {
                            palette::nav_active_fg()
                        } else {
                            palette::destructive_text()
                        })
                        .into_element()
                } else if running > 0 {
                    text(format!("{running} running"))
                        .text_size(px(10.5))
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

                list = list.child(
                    button()
                        .test_id(&wf_test_id)
                        .accessibility_label(format!("Workflow {wf_name}"))
                        .on_press(move || store::open_project_workflow(id, &wf_click))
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
                                .py(px(5.0))
                                .rounded(px(6.5))
                                .bg(if is_active {
                                    palette::nav_active_bg()
                                } else {
                                    AdaptiveColor::TRANSPARENT
                                })
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(SIDEBAR_WORKFLOW_NAME_MIN_WIDTH))
                                        .flex_row()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(icons::workflow_branch(
                                            12.5,
                                            if is_active {
                                                palette::nav_active_fg()
                                            } else {
                                                palette::text_muted()
                                            },
                                        ))
                                        .child(
                                            text(wf_name)
                                                .flex_1()
                                                .shrink_and_truncate()
                                                .text_size(px(12.0))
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
                        ),
                );
            }
            list
        }))
        .child({
            let is_chats_active = move || {
                store::active_view() == ActiveView::Chat && store::selected_project_id() == Some(id)
            };
            let chats_test_id = format!("sidebar-chats-{id}");
            button()
                .test_id(&chats_test_id)
                .accessibility_label(move || {
                    let name = store::project_by_id(id).map(|p| p.name).unwrap_or_default();
                    Some(SharedString::from(format!("Chats for {name}")))
                })
                .on_press(move || store::open_chats_for_project(id))
                .rounded(px(7.0))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .active(|s| s.opacity(0.85))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(move || {
                            if is_chats_active() {
                                palette::nav_active_bg()
                            } else {
                                AdaptiveColor::TRANSPARENT
                            }
                        })
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(icons::chat_bubbles(14.0, move || {
                                    if is_chats_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_secondary()
                                    }
                                }))
                                .child(
                                    text("Chats")
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(move || {
                                            if is_chats_active() {
                                                palette::nav_active_fg()
                                            } else {
                                                palette::text_primary()
                                            }
                                        }),
                                ),
                        )
                        .child(dynamic(move || {
                            let (total, running) = store::chat_counts_for_project(id);
                            let color = if is_chats_active() {
                                palette::nav_active_fg()
                            } else {
                                palette::text_muted()
                            };
                            if running > 0 {
                                icons::status_running(if is_chats_active() {
                                    palette::nav_active_fg()
                                } else {
                                    palette::link_blue()
                                })
                                .into_element()
                            } else {
                                text(total.to_string())
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .tabular_nums()
                                    .text_color(color)
                                    .into_element()
                            }
                        })),
                )
        })
        .child({
            let is_run_history_active = move || {
                store::active_view() == ActiveView::RunHistory
                    && store::selected_project_id() == Some(id)
            };
            let run_history_test_id = format!("sidebar-run-history-{id}");
            button()
                .test_id(&run_history_test_id)
                .accessibility_label(move || {
                    let name = store::project_by_id(id).map(|p| p.name).unwrap_or_default();
                    Some(SharedString::from(format!("Run history for {name}")))
                })
                .on_press(move || store::open_run_history_for_project(id))
                .rounded(px(6.5))
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded(px(6.5))
                        .bg(move || {
                            if is_run_history_active() {
                                palette::nav_active_bg()
                            } else {
                                AdaptiveColor::TRANSPARENT
                            }
                        })
                        .child(
                            view()
                                .flex_shrink_0()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .child(icons::clock_progress(12.5, move || {
                                    if is_run_history_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_muted()
                                    }
                                }))
                                .child(text("Run history").text_size(px(12.0)).text_color(
                                    move || {
                                        if is_run_history_active() {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::text_primary()
                                        }
                                    },
                                )),
                        )
                        .child(
                            view()
                                .flex_shrink(1.0)
                                .min_w(px(0.0))
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                // Runs held before a step (BRUK-105), as the Workflows row marks
                                // them.
                                .child(dynamic(move || {
                                    let Some((state, count)) = store::held_runs_for_project(id)
                                    else {
                                        return view().into_element();
                                    };
                                    text(format!("{count} {}", state.label().to_lowercase()))
                                        .test_id(&format!("sidebar-run-history-{id}-held"))
                                        .shrink_and_truncate()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .tabular_nums()
                                        .text_color(if is_run_history_active() {
                                            palette::nav_active_fg()
                                        } else {
                                            palette::pill_warning_text()
                                        })
                                        .into_element()
                                }))
                                // Runs going, or waiting for approval, as the Chats row marks
                                // chats running; else how many runs the project has had.
                                .child(dynamic(move || {
                                    let counts = store::run_counts_for_project(id);
                                    if counts.running + counts.needs_approval > 0 {
                                        return view()
                                            .test_id(&format!("sidebar-run-history-{id}-running"))
                                            .child(icons::status_running(
                                                if is_run_history_active() {
                                                    palette::nav_active_fg()
                                                } else {
                                                    palette::link_blue()
                                                },
                                            ))
                                            .into_element();
                                    }
                                    text(
                                        store::work_queue_for_project(id)
                                            .total_run_count()
                                            .to_string(),
                                    )
                                    .text_size(px(11.0))
                                    .tabular_nums()
                                    .text_color(if is_run_history_active() {
                                        palette::nav_active_fg()
                                    } else {
                                        palette::text_muted()
                                    })
                                    .into_element()
                                })),
                        ),
                )
        })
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
                .shrink_and_wrap()
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        )
}

fn manual_start_dialog() -> impl IntoElement {
    let title = "Run work from an untrusted author?";
    let panel = view()
        .test_id("manual-start-dialog")
        .w(px(440.0))
        .p(px(20.0))
        .gap(px(14.0))
        .rounded(px(12.0))
        .bg(palette::card_bg())
        .child(text(title).font_weight(FontWeight::SEMIBOLD).text_color(palette::text_primary()))
        .child(scroll().max_h(px(180.0)).child(
            text(|| store::manual_start_warning().unwrap_or_default())
                .text_size(px(13.0))
                .text_color(palette::text_primary())
        ))
        .child(text("The workflow may act on instructions from this author. Only continue if you’ve reviewed the work. This allows one run and leaves trust settings unchanged.")
            .text_size(px(13.0)).text_color(palette::text_secondary()))
        .child(view().flex_row().justify_end().gap(px(8.0))
            .child(secondary_button("Cancel", store::cancel_manual_start))
            .child(primary_button("Run Once", store::confirm_manual_start)));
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

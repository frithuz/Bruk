//! The main window around the pages: the sidebar, which page shows, the menu bar popover and the
//! status line.

use std::collections::BTreeSet;

use factory_config::{DefaultLandingView, InboxFilter};
use factory_types::ProjectId;
use factory_workflows::RunDetailTab;
use nsh_core::geometry::{Bounds, Points};
use nsh_core::prelude::*;

use crate::chats::chats;
use crate::dashboard::{dashboard, refresh_dashboard_if_out_of_date};
use crate::home::HomeSetupDraft;
use crate::inbox::inbox;
use crate::main_window::main_window;
use crate::projects::project_forms;
use crate::runs::overview::runs_overview;
use crate::runs::view::run_views;
use crate::state::core;
use crate::work_queue::queues;
use crate::workspace::{follow_selected_project, workspace};

/// Failures need to be visible even though the URL may carry credentials.
pub(crate) fn open_external_url(url: String, source: &'static str) {
    let answer = nsh_core::element::open_url(url);
    Owner::detached().run(|| {
        spawn(async move {
            if !answer.await {
                log::warn!(target: "bruk::app", "url.open_failed source={source}");
            }
        });
    });
}

/// The main window around the pages: which page shows, the sidebar, the menu bar popover, the
/// status line, and first-launch setup.
#[derive(Clone, Default)]
pub(crate) struct Shell {
    pub(crate) home_setup: Option<HomeSetupDraft>,
    pub(crate) active_view: ActiveView,
    pub(crate) expanded_projects: BTreeSet<ProjectId>,
    pub(crate) menubar_popover_open: bool,
    pub(crate) menubar_anchor_bounds: Option<Bounds<Points>>,
    pub(crate) sidebar_visible: bool,
    pub(crate) status_message: Option<String>,
}

/// The signal that holds [`Shell`]: what reads it draws again when it changes, and only then.
pub(crate) fn shell() -> Signal<Shell> {
    global::<Shell>()
}

/// Primary screen shown in the main content area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ActiveView {
    #[default]
    Dashboard,
    Inbox,
    Machines,
    WorkQueue,
    Workflows,
    WorkflowEditor,
    /// A project's agents.
    Agents,
    AgentEditor,
    WorkflowRun,
    ProjectSettings,
    Workspace,
    /// A project's Run history: every run of it, a page at a time (BRUK-218).
    RunHistory,
    RegisterProject,
    Chat,
}

pub(crate) fn landing_to_active_view(landing: DefaultLandingView) -> ActiveView {
    match landing {
        DefaultLandingView::Dashboard => ActiveView::Dashboard,
        DefaultLandingView::Inbox => ActiveView::Inbox,
        DefaultLandingView::Machines if factory_flags::machines() => ActiveView::Machines,
        // A saved Machines landing view from a build that had the flag on.
        DefaultLandingView::Machines => ActiveView::Dashboard,
        DefaultLandingView::Workspace => ActiveView::Workspace,
    }
}

pub fn sidebar_visible() -> bool {
    shell().with(|s| s.sidebar_visible)
}

pub fn toggle_sidebar() {
    shell().update(|s| {
        s.sidebar_visible = !s.sidebar_visible;
    });
}

pub fn active_view() -> ActiveView {
    shell().with(|s| s.active_view)
}

pub fn open_dashboard() {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats().with_untracked(|chats| {
                    dashboard().update(|dashboard| {
                        shell.active_view = ActiveView::Dashboard;
                        shell.status_message = None;
                        // Bruk left open past midnight would otherwise keep showing yesterday's weeks and
                        // months until a run or chat next changed them.
                        if !core.demo_mode && dashboard.dashboard_dataset.is_out_of_date() {
                            dashboard.refresh_dashboard_dataset(core, chats);
                        }
                    })
                })
            })
        })
    });
}

pub fn open_inbox() {
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                shell.menubar_popover_open = false;
                inbox.inbox.forget_answered_before_today();
                shell.active_view = ActiveView::Inbox;
                inbox.inbox_waiting_rules_open = false;
                inbox.inbox_feedback = None;
                shell.status_message = None;
                inbox.sync_inbox_selection_and_drafts();
            })
        })
    });
    main_window().focus();
}

pub fn open_inbox_for_request(id: &str) {
    let target = id.to_owned();
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                shell.menubar_popover_open = false;
                inbox.inbox.forget_answered_before_today();
                let mut selected_answered = false;
                if let Some(req) = inbox.inbox.pending_by_id(&target) {
                    if !inbox.inbox_filter.matches(req.kind) {
                        inbox.inbox_filter = InboxFilter::All;
                    }
                    inbox.inbox_selected_id = Some(target);
                } else if inbox.inbox.answered_by_id(&target).is_some() {
                    inbox.inbox_answered_expanded = true;
                    inbox.inbox_selected_id = Some(target);
                    selected_answered = true;
                }
                shell.active_view = ActiveView::Inbox;
                inbox.inbox_waiting_rules_open = false;
                inbox.inbox_feedback = None;
                shell.status_message = None;
                if !selected_answered {
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    main_window().focus();
}

pub fn menubar_popover_open() -> bool {
    shell().with(|s| s.menubar_popover_open)
}

pub fn menubar_anchor_bounds() -> Option<Bounds<Points>> {
    shell().with(|s| s.menubar_anchor_bounds)
}

pub fn open_menubar_popover(bounds: Option<Bounds<Points>>) {
    shell().update(|s| {
        s.menubar_anchor_bounds = bounds;
        s.menubar_popover_open = true;
    });
}

pub fn toggle_menubar_popover(bounds: Option<Bounds<Points>>) {
    shell().update(|s| {
        if s.menubar_popover_open {
            s.menubar_popover_open = false;
        } else {
            s.menubar_anchor_bounds = bounds;
            s.menubar_popover_open = true;
        }
    });
}

pub fn close_menubar_popover() {
    shell().update(|s| {
        s.menubar_popover_open = false;
    });
}

pub fn open_machines() {
    if !factory_flags::machines() {
        return;
    }
    shell().update(|s| {
        s.active_view = ActiveView::Machines;
        s.status_message = None;
    });
}

pub fn open_register_project() {
    batch(|| {
        shell().update(|shell| {
            project_forms().update(|forms| {
                shell.active_view = ActiveView::RegisterProject;
                forms.registration_error = None;
            })
        })
    });
}

/// Opens the Workspace page on the selected project, or the first one.
pub fn open_workspace() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workspace().update(|workspace| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    shell.active_view = ActiveView::Workspace;
                    follow_selected_project(core, workspace);
                })
            })
        })
    });
    refresh_dashboard_if_out_of_date();
}

pub fn open_work_queue() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    if let Some(pid) = core.selected_project {
                        shell.expanded_projects.insert(pid);
                    }
                    shell.active_view = ActiveView::WorkQueue;
                    queues.sync_selected_issue_for_active_project(core);
                    shell.status_message = None;
                })
            })
        })
    });
}

pub fn open_work_queue_for_project(id: ProjectId) {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let project_changed = core.selected_project != Some(id);
                    core.selected_project = Some(id);
                    shell.expanded_projects.insert(id);
                    shell.active_view = ActiveView::WorkQueue;
                    if project_changed {
                        queues.work_queue_selected_issue = None;
                        queues.work_queue_unmatched_expanded = false;
                    }
                    queues.sync_selected_issue_for_active_project(core);
                    shell.status_message = None;
                })
            })
        })
    });
}

pub fn open_project_workflow(project_id: ProjectId, workflow_name: &str) {
    let target = workflow_name.to_owned();
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    core.selected_project = Some(project_id);
                    shell.expanded_projects.insert(project_id);
                    let project_name = core
                        .factory
                        .project(project_id)
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    let step_index = run_views
                        .ensure_workflow_run_mut(&project_name, &target)
                        .active_step_index;
                    run_views.active_workflow_run_key = (project_name, target);
                    run_views.workflow_run_selected_step = step_index;
                    run_views.workflow_run_tab = RunDetailTab::Output;
                    shell.active_view = ActiveView::WorkflowRun;
                    shell.status_message = None;
                })
            })
        })
    });
    // What holds a held run may come from an agent's last check, which may be out of date.
    crate::runs::hold::recheck_shown_held_run_agents();
}

/// Opens the Run history page on project `project_id` (BRUK-218): every run of it, a page at a
/// time. It shows what it showed for the project it was last opened on, and starts from the first
/// page with nothing narrowed for another.
pub fn open_run_history_for_project(project_id: ProjectId) {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                runs_overview().update(|overview| {
                    core.selected_project = Some(project_id);
                    shell.expanded_projects.insert(project_id);
                    shell.active_view = ActiveView::RunHistory;
                    overview.open_for(project_id);
                    shell.status_message = None;
                })
            })
        })
    });
}

/// Run › Run History (⌘Y): opens the Run history page on the selected project, or the first one.
pub fn open_run_history() {
    let project_id = core().with_untracked(|core| {
        core.selected_project
            .or_else(|| core.factory.projects().first().map(|p| p.id))
    });
    if let Some(project_id) = project_id {
        open_run_history_for_project(project_id);
    }
}

pub fn status_message() -> Option<String> {
    shell().with(|s| s.status_message.clone())
}

pub fn set_status_message(message: impl Into<String>) {
    let message = message.into();
    shell().update(|s| {
        s.status_message = Some(message);
    });
}

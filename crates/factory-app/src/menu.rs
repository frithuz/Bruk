//! Native macOS application menu bar (`Bruk`, `File`, `Edit`, `View`,
//! `Project`, `Workflow`, `Run`, `Window`, `Help`).
//!
//! Implemented commands are wired to live application state and native AppKit
//! actions; unimplemented commands remain visible as disabled entries matching
//! the reference menu specification.

use std::collections::BTreeMap;

use factory_config::{PreferencesTab, ProjectSettingsTab};
use factory_module_api::commands::{CommandSource, ModuleMenu};
use factory_store::{ModuleMenuEntry, ModuleRunTab};
use factory_types::ProjectId;
use factory_workflows::{RunDetailTab, RunExecutionState};
use nsh_core::{
    desktop::{MenuRole, WindowMode},
    element::{
        desktop::{MenuItem, set_application_menu},
        reveal_path,
    },
    file_dialog::OpenDialog,
    prelude::*,
};

use crate::store::{self, main_window};

/// Inline SVG puzzle-piece template icon for "From modules" section headers.
const MODULES_ICON_URI: &str = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyMCAyMCIgZmlsbD0ibm9uZSIgc3Ryb2tlPSJibGFjayIgc3Ryb2tlLXdpZHRoPSIxLjUiIHN0cm9rZS1saW5lY2FwPSJyb3VuZCIgc3Ryb2tlLWxpbmVqb2luPSJyb3VuZCI+PHBhdGggZD0iTTcuNSA0LjJhMS43IDEuNyAwIDAgMSAzLjQgMGgzLjNhMS4zIDEuMyAwIDAgMSAxLjMgMS4zdjMuM2ExLjcgMS43IDAgMCAxIDAgMy40djMuM2ExLjMgMS4zIDAgMCAxLTEuMyAxLjNINS41YTEuMyAxLjMgMCAwIDEtMS4zLTEuM1Y1LjVhMS4zIDEuMyAwIDAgMSAxLjMtMS4zaDJaIi8+PC9zdmc+";

/// Minimal reactive slice of application state that affects the menu bar (and the command
/// palette's list of Bruk's own commands).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MenuSnapshot {
    pub(crate) demo_mode: bool,
    pub(crate) sidebar_visible: bool,
    pub(crate) is_full_screen: bool,
    pub(crate) recent_projects: Vec<(ProjectId, String)>,
    pub(crate) has_selected_project: bool,
    pub(crate) on_work_queue: bool,
    pub(crate) on_workflows: bool,
    pub(crate) on_workflow_editor: bool,
    pub(crate) on_workflow_run: bool,
    pub(crate) inspector_visible: bool,
    pub(crate) has_queued_issues: bool,
    pub(crate) can_pause_run: bool,
    pub(crate) workflow_run_paused: bool,
    pub(crate) can_stop_run: bool,
    pub(crate) can_approve_step: bool,
    pub(crate) has_projects: bool,
    pub(crate) updater_state: crate::updater::UpdaterState,
    /// The modules' items for each menu's *From modules* group.
    pub(crate) module_menus: BTreeMap<ModuleMenu, Vec<ModuleMenuEntry>>,
    /// The modules' run view tabs, which the `View` menu's *From modules* group switches to.
    pub(crate) module_run_tabs: Vec<ModuleRunTab>,
}

pub(crate) fn current_menu_snapshot() -> MenuSnapshot {
    let demo_mode = store::demo_mode();
    let sidebar_visible = store::sidebar_visible();
    let is_full_screen = main_window()
        .state()
        .is_some_and(|state| state.mode == WindowMode::FullScreen);
    let recent_projects = store::recent_projects();
    let has_projects = !recent_projects.is_empty();
    let has_selected_project = store::selected_project().is_some();
    let active_view = store::active_view();
    let on_work_queue = active_view == store::ActiveView::WorkQueue;
    let on_workflows = active_view == store::ActiveView::Workflows;
    let on_workflow_editor = active_view == store::ActiveView::WorkflowEditor;
    let on_workflow_run = active_view == store::ActiveView::WorkflowRun;
    let inspector_visible = if on_workflow_run {
        store::workflow_run_inspector_visible()
    } else if on_workflow_editor {
        store::workflow_editor_inspector_visible()
    } else if on_workflows {
        store::workflows_inspector_visible()
    } else {
        store::work_queue_inspector_visible()
    };
    let has_queued_issues = store::has_queued_work_issues();
    let (can_pause_run, workflow_run_paused, can_stop_run, can_approve_step) = if on_workflow_run {
        let run_state = store::active_workflow_run_state();
        let can_pause = matches!(
            run_state,
            RunExecutionState::Running | RunExecutionState::Paused
        );
        let paused = run_state == RunExecutionState::Paused;
        let can_stop = !run_state.is_terminal();
        let can_approve = !run_state.is_terminal()
            && (!run_state.is_held() || !store::workflow_run_waiting_review_steps().is_empty());
        (can_pause, paused, can_stop, can_approve)
    } else if active_view == store::ActiveView::Workspace {
        // The run selected on the Workspace page, still going, held or saved (BRUK-222).
        let inspected = store::workspace_run_inspector();
        let can_stop = inspected
            .as_ref()
            .is_some_and(store::InspectedRun::can_stop);
        let can_approve = inspected
            .as_ref()
            .is_some_and(store::InspectedRun::can_approve_step);
        (false, false, can_stop, can_approve)
    } else {
        (false, false, false, false)
    };

    MenuSnapshot {
        demo_mode,
        sidebar_visible,
        is_full_screen,
        recent_projects,
        has_selected_project,
        on_work_queue,
        on_workflows,
        on_workflow_editor,
        on_workflow_run,
        inspector_visible,
        has_queued_issues,
        can_pause_run,
        workflow_run_paused,
        can_stop_run,
        can_approve_step,
        has_projects,
        updater_state: store::updater_state(),
        module_menus: ModuleMenu::ALL
            .into_iter()
            .map(|menu| (menu, store::module_menu_entries(menu)))
            .filter(|(_, entries)| !entries.is_empty())
            .collect(),
        module_run_tabs: store::module_run_tabs(),
    }
}

/// Installs the reactive macOS application menu bar for the root app surface.
pub(crate) fn install_application_menu() {
    let snapshot = computed(current_menu_snapshot);
    effect(move || {
        let state = snapshot.get();
        set_application_menu(build_application_menu(&state));
    });
}

fn build_application_menu(snapshot: &MenuSnapshot) -> Vec<MenuItem> {
    vec![
        app_menu(snapshot),
        file_menu(snapshot),
        edit_menu(),
        view_menu(snapshot),
        project_menu(snapshot),
        workflow_menu(snapshot),
        run_menu(snapshot),
        window_menu(),
        help_menu(),
    ]
}

// --- Top-Level Menus --------------------------------------------------------------------

fn app_menu(snapshot: &MenuSnapshot) -> MenuItem {
    MenuItem::submenu(
        factory_types::Channel::current().name(),
        [
            MenuItem::role(MenuRole::About),
            MenuItem::new("Licenses…").on_select(crate::ui::licenses::open_licenses),
            update_menu_item(&snapshot.updater_state),
            MenuItem::separator(),
            MenuItem::new("Settings…")
                .shortcut("mod+,")
                .on_select(store::open_preferences),
            MenuItem::new("Modules…").on_select(open_modules_preferences),
            MenuItem::separator(),
            MenuItem::new("Demo Mode")
                .checked(snapshot.demo_mode)
                .on_select(store::toggle_demo_mode),
            MenuItem::separator(),
            MenuItem::submenu("Services", []).disabled(true),
            MenuItem::separator(),
            MenuItem::role(MenuRole::Hide),
            MenuItem::role(MenuRole::HideOthers),
            MenuItem::role(MenuRole::ShowAll),
            MenuItem::separator(),
            MenuItem::role(MenuRole::Quit),
        ],
    )
}

fn file_menu(snapshot: &MenuSnapshot) -> MenuItem {
    let recent_menu = if snapshot.recent_projects.is_empty() {
        MenuItem::submenu("Open Recent", []).disabled(true)
    } else {
        let items: Vec<MenuItem> = snapshot
            .recent_projects
            .iter()
            .map(|(id, name)| {
                let project_id = *id;
                MenuItem::new(name.clone()).on_select(move || {
                    store::select_project(project_id);
                    main_window().focus();
                })
            })
            .collect();
        MenuItem::submenu("Open Recent", items)
    };

    let mut items = vec![
        MenuItem::new("New Workflow")
            .shortcut("mod+n")
            .disabled(!snapshot.has_projects)
            .on_select(open_new_workflow),
        MenuItem::new("New Chat")
            .shortcut("mod+t")
            .disabled(!snapshot.has_projects)
            .on_select(open_new_chat),
        MenuItem::new("New Project…")
            .shortcut("mod+shift+n")
            .on_select(open_new_project),
        MenuItem::new("Open Project…")
            .shortcut("mod+o")
            .on_select(open_project_dialog),
        recent_menu,
        MenuItem::separator(),
    ];
    if factory_flags::workflow_overview_actions() {
        items.extend([
            MenuItem::new("Import Workflow…")
                .disabled(!snapshot.has_projects)
                .on_select(open_import_workflow),
            MenuItem::new("Export Workflow…")
                .shortcut("mod+shift+e")
                .disabled(!snapshot.on_workflows)
                .on_select(store::export_selected_overview_workflow),
            MenuItem::separator(),
        ]);
    }
    // Use `on_select` instead of `MenuRole::Close` so `MenuItem::window_menu`
    // binds AppKit's `windowsMenu` to the `Window` submenu rather than `File`.
    items.push(
        MenuItem::new("Close Window")
            .shortcut("mod+w")
            .on_select(close_active_window),
    );
    MenuItem::submenu("File", items)
}

fn edit_menu() -> MenuItem {
    MenuItem::submenu(
        "Edit",
        [
            MenuItem::role(MenuRole::Undo),
            MenuItem::role(MenuRole::Redo),
            MenuItem::separator(),
            MenuItem::role(MenuRole::Cut),
            MenuItem::role(MenuRole::Copy),
            MenuItem::role(MenuRole::Paste),
            MenuItem::role(MenuRole::SelectAll),
            MenuItem::separator(),
            MenuItem::new("Find…").shortcut("mod+f").disabled(true),
            MenuItem::new("Find in Run Output")
                .shortcut("alt+mod+f")
                .disabled(true),
        ],
    )
}

fn view_menu(snapshot: &MenuSnapshot) -> MenuItem {
    let sidebar_label = if snapshot.sidebar_visible {
        "Hide Sidebar"
    } else {
        "Show Sidebar"
    };
    let full_screen_label = if snapshot.is_full_screen {
        "Exit Full Screen"
    } else {
        "Enter Full Screen"
    };
    let is_full_screen = snapshot.is_full_screen;

    let has_inspector = has_inspector(snapshot);
    let inspector_label = if has_inspector && snapshot.inspector_visible {
        "Hide Inspector"
    } else {
        "Show Inspector"
    };

    let mut items = vec![
        MenuItem::new(sidebar_label)
            .shortcut("ctrl+cmd+s")
            .on_select(store::toggle_sidebar),
        MenuItem::new(inspector_label)
            .shortcut("alt+mod+i")
            .disabled(!has_inspector)
            .on_select(toggle_active_inspector),
        MenuItem::new("Command Palette")
            .shortcut("mod+k")
            .on_select(toggle_command_palette),
        MenuItem::separator(),
        MenuItem::new("Output")
            .shortcut("mod+1")
            .disabled(!snapshot.on_workflow_run)
            .on_select(|| store::set_workflow_run_tab(RunDetailTab::Output)),
        MenuItem::new("Diff")
            .shortcut("mod+2")
            .disabled(!snapshot.on_workflow_run)
            .on_select(|| store::set_workflow_run_tab(RunDetailTab::Diff)),
        MenuItem::new("Logs").shortcut("mod+3").disabled(true),
        MenuItem::separator(),
        MenuItem::new("Wrap Transcript Lines").disabled(true),
        // Use `on_select` instead of `MenuRole::ToggleFullScreen` so AppKit's
        // `windowsMenu` stays attached to the `Window` submenu.
        MenuItem::new(full_screen_label)
            .shortcut("ctrl+cmd+f")
            .on_select(move || toggle_full_screen(is_full_screen)),
    ];
    items.extend(from_modules_group(snapshot, ModuleMenu::View));
    MenuItem::submenu("View", items)
}

/// Whether the page the window shows has an inspector to show or hide.
pub(crate) fn has_inspector(snapshot: &MenuSnapshot) -> bool {
    snapshot.on_work_queue
        || snapshot.on_workflows
        || snapshot.on_workflow_editor
        || snapshot.on_workflow_run
}

fn project_menu(snapshot: &MenuSnapshot) -> MenuItem {
    let mut items = vec![
        MenuItem::new("Work Queue")
            .shortcut("mod+0")
            .disabled(!snapshot.has_projects)
            .on_select(open_work_queue_window),
        MenuItem::new("Sync Issues")
            .shortcut("mod+shift+i")
            .disabled(!snapshot.has_projects)
            .on_select(sync_project_issues),
        MenuItem::new("Issue Source & Intake…")
            .disabled(!snapshot.has_projects)
            .on_select(|| store::open_project_settings_tab(ProjectSettingsTab::IssuesAndIntake)),
        MenuItem::separator(),
        MenuItem::new("Project Settings…")
            .shortcut("mod+shift+,")
            .disabled(!snapshot.has_projects)
            .on_select(store::open_project_settings),
        MenuItem::new("Environment Variables…")
            .disabled(!snapshot.has_projects)
            .on_select(|| store::open_project_settings_tab(ProjectSettingsTab::Environment)),
        MenuItem::new("Show in Finder")
            .shortcut("alt+mod+o")
            .disabled(!snapshot.has_selected_project)
            .on_select(reveal_selected_project_in_finder),
        MenuItem::separator(),
        MenuItem::new("Archive Project…").disabled(true),
    ];
    items.extend(from_modules_group(snapshot, ModuleMenu::Project));
    MenuItem::submenu("Project", items)
}

fn workflow_menu(snapshot: &MenuSnapshot) -> MenuItem {
    let mut items = vec![
        MenuItem::new("Edit Workflow")
            .shortcut("mod+e")
            .disabled(!(snapshot.on_workflow_run || snapshot.on_workflows))
            .on_select(edit_active_workflow),
        MenuItem::new("Switch Canvas and YAML")
            .shortcut("alt+mod+n")
            .disabled(!snapshot.on_workflow_editor)
            .on_select(store::chart_editor::toggle_source),
        MenuItem::new("Validate")
            .shortcut("mod+shift+v")
            .disabled(!snapshot.on_workflow_editor)
            .on_select(store::chart_editor::validate),
        MenuItem::separator(),
    ];
    if factory_flags::workflow_overview_actions() {
        items.push(
            MenuItem::new("Duplicate")
                .disabled(!snapshot.on_workflows)
                .on_select(store::duplicate_selected_overview_workflow),
        );
    }
    items.extend([
        MenuItem::new("Undo Workflow Edit")
            .disabled(!snapshot.on_workflow_editor)
            .on_select(store::chart_editor::undo),
        MenuItem::new("Redo Workflow Edit")
            .disabled(!snapshot.on_workflow_editor)
            .on_select(store::chart_editor::redo),
    ]);
    items.extend(from_modules_group(snapshot, ModuleMenu::Workflow));
    MenuItem::submenu("Workflow", items)
}

fn run_menu(snapshot: &MenuSnapshot) -> MenuItem {
    let pause_label = if snapshot.workflow_run_paused {
        "Resume"
    } else {
        "Pause"
    };
    let mut items = vec![
        MenuItem::new("Run…")
            .shortcut("mod+r")
            .disabled(!snapshot.has_projects)
            .on_select(open_run_form),
        MenuItem::new("Start Next Queued Issue")
            .shortcut("alt+mod+enter")
            .disabled(!snapshot.has_queued_issues)
            .on_select(store::start_next_queued_issue),
        MenuItem::separator(),
    ];
    if factory_flags::run_pause() {
        items.push(
            MenuItem::new(pause_label)
                .shortcut("mod+.")
                .disabled(!snapshot.can_pause_run)
                .on_select(store::toggle_pause_workflow_run),
        );
    }
    items.extend([
        MenuItem::new("Stop")
            .shortcut("mod+shift+.")
            .disabled(!snapshot.can_stop_run)
            .on_select(stop_active_run),
        MenuItem::new("Retry Failed Step")
            .shortcut("alt+mod+r")
            .disabled(true),
        MenuItem::separator(),
        MenuItem::new("Approve Step")
            .shortcut("mod+enter")
            .disabled(!snapshot.can_approve_step)
            .on_select(approve_active_step),
        MenuItem::new("Request Changes…").disabled(true),
        MenuItem::separator(),
        MenuItem::new("Run History")
            .shortcut("mod+y")
            .disabled(!snapshot.has_projects)
            .on_select(open_run_history),
    ]);
    items.extend(from_modules_group(snapshot, ModuleMenu::Run));
    MenuItem::submenu("Run", items)
}

fn window_menu() -> MenuItem {
    let mut items = vec![
        MenuItem::role(MenuRole::Minimize),
        MenuItem::role(MenuRole::Zoom),
        MenuItem::separator(),
        MenuItem::new("Dashboard")
            .shortcut("mod+shift+d")
            .on_select(open_dashboard_window),
        MenuItem::new("Inbox")
            .shortcut("mod+i")
            .on_select(open_inbox_window),
    ];
    if factory_flags::machines() {
        items.push(
            MenuItem::new("Machines")
                .shortcut("alt+mod+m")
                .on_select(open_machines_window),
        );
    }
    items.extend([
        MenuItem::new("Run Monitor")
            .shortcut("mod+shift+m")
            .disabled(true),
        MenuItem::separator(),
        MenuItem::new("Bring All to Front").disabled(true),
    ]);
    MenuItem::submenu("Window", items)
}

fn help_menu() -> MenuItem {
    // macOS AppKit automatically inserts the native Help Search field at the top of
    // a top-level menu titled "Help".
    MenuItem::submenu(
        "Help",
        [
            MenuItem::new("Documentation").on_select(crate::ui::documentation::open),
            MenuItem::new("Workflow Reference")
                .on_select(crate::ui::documentation::workflow_reference),
            MenuItem::new("Module API").on_select(crate::ui::documentation::module_api),
            MenuItem::separator(),
            MenuItem::new("Report an Issue…").disabled(true),
        ],
    )
}

fn from_modules_header() -> MenuItem {
    MenuItem::new("From modules")
        .icon(MODULES_ICON_URI)
        .disabled(true)
}

/// The *From modules* group at the bottom of `menu`: the items modules that are on add to it,
/// under a header, each running its module's command; nothing when there are none. Modules can't
/// add items anywhere else.
fn from_modules_group(snapshot: &MenuSnapshot, menu: ModuleMenu) -> Vec<MenuItem> {
    // The `View` menu switches to the modules' run view tabs first, as it does to Output and Diff.
    let tabs: Vec<MenuItem> = match menu {
        ModuleMenu::View => snapshot
            .module_run_tabs
            .iter()
            .map(|tab| {
                let target = RunDetailTab::Module(tab.reference());
                MenuItem::new(tab.title.clone())
                    .disabled(!(snapshot.on_workflow_run && tab.available))
                    .on_select(move || store::set_workflow_run_tab(target.clone()))
            })
            .collect(),
        _ => Vec::new(),
    };
    let entries = snapshot
        .module_menus
        .get(&menu)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if tabs.is_empty() && entries.is_empty() {
        return Vec::new();
    }
    let mut items = vec![MenuItem::separator(), from_modules_header()];
    items.extend(tabs);
    for entry in entries {
        let reference = entry.reference.clone();
        let mut item = MenuItem::new(entry.title.clone())
            .disabled(!entry.enabled)
            .on_select(move || store::run_module_command(&reference, CommandSource::Menu));
        if let Some(shortcut) = &entry.shortcut {
            item = item.shortcut(shortcut.as_str());
        }
        items.push(item);
    }
    items
}

fn update_menu_item(state: &crate::updater::UpdaterState) -> MenuItem {
    if crate::updater::updates_enabled() {
        release_update_menu_item(state)
    } else {
        MenuItem::new("Rebuild Bruk Dev to Update").disabled(true)
    }
}

fn release_update_menu_item(state: &crate::updater::UpdaterState) -> MenuItem {
    use crate::updater::UpdaterState;
    match state {
        UpdaterState::Checking => MenuItem::new("Checking for Updates…").disabled(true),
        UpdaterState::Downloading { .. } => {
            let label = match state.download_percent() {
                Some(pct) => format!("Downloading Update ({pct}%)…"),
                None => "Downloading Update…".to_owned(),
            };
            MenuItem::new(label).disabled(true)
        }
        UpdaterState::Installing { .. } => MenuItem::new("Installing Update…").disabled(true),
        UpdaterState::ReadyToRestart { version, .. } => {
            MenuItem::new(format!("Restart to Update (v{version})…"))
                .on_select(store::install_and_restart_update)
        }
        UpdaterState::Available(update) if update.can_install => {
            MenuItem::new(format!("Download Update (v{})…", update.version)).on_select(|| {
                store::download_available_update();
                main_window().focus();
            })
        }
        UpdaterState::Available(update) => {
            MenuItem::new(format!("Download Update (v{})…", update.version))
                .on_select(store::open_update_download_url)
        }
        UpdaterState::StagedOnQuit { version } => {
            MenuItem::new(format!("Update Ready on Quit (v{version})")).disabled(true)
        }
        UpdaterState::Idle
        | UpdaterState::UpToDate { .. }
        | UpdaterState::Unavailable(_)
        | UpdaterState::Error(_) => MenuItem::new("Check for Updates…").on_select(|| {
            store::open_preferences_tab(PreferencesTab::General);
            store::check_for_updates();
        }),
    }
}

// --- Menu Action Handlers ---------------------------------------------------------------

pub(crate) fn open_modules_preferences() {
    store::open_preferences_tab(PreferencesTab::Modules);
}

pub(crate) fn open_new_project() {
    store::open_register_project();
    main_window().focus();
}

pub(crate) fn open_project_dialog() {
    let mut dialog = OpenDialog::folders()
        .title("Open Project Folder")
        .button_label("Open Project");
    if let Some(dir) = store::default_projects_dir_path() {
        dialog = dialog.directory(dir);
    }
    let answer = pick_paths(dialog);
    spawn(async move {
        if let Ok(Some(paths)) = answer.await
            && let Some(chosen) = paths.into_iter().next()
        {
            store::open_or_register_project_path(&chosen);
            main_window().focus();
        }
    });
}

/// Opens the command palette, or closes it. It's in the main window and its keys are that window's,
/// so the window comes forward with it.
fn toggle_command_palette() {
    store::toggle_command_palette();
    if store::command_palette_open() {
        main_window().focus();
    }
}

fn close_active_window() {
    if crate::ui::documentation::close_if_focused() {
        return;
    }
    if store::preferences_open() && store::preferences_focused() {
        store::close_preferences();
    } else if !crate::ui::licenses::close_licenses_if_focused() {
        main_window().close();
    }
}

fn toggle_full_screen(is_full_screen: bool) {
    let next_mode = if is_full_screen {
        WindowMode::Normal
    } else {
        WindowMode::FullScreen
    };
    main_window().set_mode(next_mode);
}

fn reveal_selected_project_in_finder() {
    let Some(project) = store::selected_project() else {
        return;
    };
    let path = project.root_path;
    let answer = reveal_path(path.clone());
    spawn(async move {
        if let Err(err) = answer.await {
            store::set_status_message(format!(
                "Could not show '{}' in Finder: {err}",
                path.display()
            ));
        }
    });
}

/// Run › Run History (⌘Y): the selected project's Run history, or the first project's.
pub(crate) fn open_run_history() {
    store::open_run_history();
    main_window().focus();
}

pub(crate) fn open_dashboard_window() {
    store::open_dashboard();
    main_window().focus();
}

pub(crate) fn open_inbox_window() {
    store::open_inbox();
}

fn open_machines_window() {
    store::open_machines();
    main_window().focus();
}

pub(crate) fn open_work_queue_window() {
    store::open_work_queue();
    main_window().focus();
}

pub(crate) fn sync_project_issues() {
    store::open_work_queue();
    store::sync_work_queue();
    main_window().focus();
}

/// Run…: for the workflow the editor has open, or else the Workflows page's selected one.
pub(crate) fn open_run_form() {
    store::open_run_form();
    main_window().focus();
}

pub(crate) fn open_new_workflow() {
    store::open_new_workflow_drawer();
    main_window().focus();
}

pub(crate) fn open_new_chat() {
    store::start_new_chat();
    main_window().focus();
}

fn open_import_workflow() {
    store::open_import_workflow_drawer();
    main_window().focus();
}

pub(crate) fn edit_active_workflow() {
    if store::active_view() == store::ActiveView::Workflows {
        store::open_workflow_editor_for_selected_overview();
    } else {
        store::edit_active_workflow();
    }
}

pub(crate) fn toggle_active_inspector() {
    match store::active_view() {
        store::ActiveView::WorkflowRun => store::toggle_workflow_run_inspector(),
        store::ActiveView::WorkflowEditor => store::toggle_workflow_editor_inspector(),
        store::ActiveView::Workflows => store::toggle_workflows_inspector(),
        store::ActiveView::WorkQueue => store::toggle_work_queue_inspector(),
        _ => {}
    }
}

/// Run › Stop: the run the run view shows, or the one selected on the Workspace page.
pub(crate) fn stop_active_run() {
    match store::active_view() {
        store::ActiveView::WorkflowRun => store::stop_workflow_run(),
        store::ActiveView::Workspace => store::stop_selected_workspace_run(),
        _ => {}
    }
}

/// Run › Approve Step: the gate the run view's run waits at, or the one the run selected on the
/// Workspace page waits at.
pub(crate) fn approve_active_step() {
    match store::active_view() {
        store::ActiveView::WorkflowRun => store::approve_selected_workflow_run_review_gate(),
        store::ActiveView::Workspace => store::approve_selected_workspace_run_step(),
        _ => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use factory_module_api::commands::KeyShortcut;

    use super::*;

    pub(crate) fn sample_snapshot() -> MenuSnapshot {
        MenuSnapshot {
            demo_mode: false,
            sidebar_visible: true,
            is_full_screen: false,
            recent_projects: vec![(1, "api-gateway".to_owned()), (2, "mobile-app".to_owned())],
            has_selected_project: true,
            on_work_queue: true,
            on_workflows: false,
            on_workflow_editor: false,
            on_workflow_run: false,
            inspector_visible: true,
            has_queued_issues: true,
            can_pause_run: false,
            workflow_run_paused: false,
            can_stop_run: false,
            can_approve_step: false,
            has_projects: true,
            updater_state: crate::updater::UpdaterState::Idle,
            module_menus: BTreeMap::new(),
            module_run_tabs: Vec::new(),
        }
    }

    /// Every shortcut the menu bar binds, as its items write them.
    fn menu_shortcuts(menu: &[MenuItem]) -> Vec<String> {
        let debug = format!("{menu:?}");
        debug
            .split("shortcut: Some(\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn modules_never_get_a_shortcut_the_menu_bar_uses() {
        let mut snap = sample_snapshot();
        snap.on_workflow_run = true;
        let reserved: Vec<String> = store::BUILTIN_SHORTCUTS
            .iter()
            .map(|shortcut| KeyShortcut::parse(shortcut).unwrap().as_str().to_owned())
            .collect();
        let shortcuts = menu_shortcuts(&build_application_menu(&snap));
        assert!(shortcuts.len() > 25, "{shortcuts:?}");
        for shortcut in shortcuts {
            let normal = KeyShortcut::parse(&shortcut).unwrap();
            assert!(
                reserved.contains(&normal.as_str().to_owned()),
                "{shortcut} is bound by the menu bar but missing from BUILTIN_SHORTCUTS"
            );
        }
    }

    #[test]
    fn from_modules_groups_show_only_the_items_modules_add() {
        let mut snap = sample_snapshot();
        let menus = format!("{:?}", build_application_menu(&snap));
        assert!(!menus.contains("From modules"), "{menus}");
        for placeholder in ["Coverage", "Post Update to Chat", "Set Run Budget…"] {
            assert!(!menus.contains(placeholder), "{placeholder} in {menus}");
        }

        snap.module_menus.insert(
            ModuleMenu::Project,
            vec![ModuleMenuEntry {
                module_name: "Deploy Watch".to_owned(),
                reference: "acme.deploy/sync".to_owned(),
                title: "Sync Deploy Status".to_owned(),
                shortcut: Some(KeyShortcut::parse("mod+shift+u").unwrap()),
                enabled: true,
            }],
        );
        let project = format!("{:?}", project_menu(&snap));
        let header = project.find("From modules").expect(&project);
        let item = project.find("Sync Deploy Status").expect(&project);
        assert!(header < item, "{project}");
        assert!(project.contains("shift+mod+u"), "{project}");
        assert!(!format!("{:?}", view_menu(&snap)).contains("From modules"));
        assert!(!format!("{:?}", run_menu(&snap)).contains("Sync Deploy Status"));
    }

    #[test]
    fn the_view_menu_switches_to_the_modules_run_tabs() {
        let mut snap = sample_snapshot();
        snap.module_run_tabs = vec![ModuleRunTab {
            module_id: "acme.coverage".to_owned(),
            module_name: "Coverage Watch".to_owned(),
            view_id: "coverage".to_owned(),
            title: "Coverage".to_owned(),
            available: false,
        }];
        let view = format!("{:?}", view_menu(&snap));
        let header = view.find("From modules").expect(&view);
        let item = view.find("\"Coverage\"").expect(&view);
        assert!(header < item, "{view}");
        assert!(!format!("{:?}", run_menu(&snap)).contains("Coverage"));
        // Without module tabs or items, the View menu has no From modules group.
        snap.module_run_tabs.clear();
        assert!(!format!("{:?}", view_menu(&snap)).contains("From modules"));
    }

    #[test]
    fn the_command_palette_opens_from_every_page() {
        let snap = sample_snapshot();
        assert!(!snap.on_workflow_run);
        let view = format!("{:?}", view_menu(&snap));
        assert!(view.contains("Command Palette"), "{view}");
    }

    #[test]
    fn builds_all_nine_top_level_menus_with_valid_shortcuts() {
        let menu = build_application_menu(&sample_snapshot());
        assert_eq!(menu.len(), 9);
        let debug = format!("{menu:?}");
        for expected in [
            "Bruk",
            "Demo Mode",
            "File",
            "Edit",
            "View",
            "Project",
            "Workflow",
            "Run",
            "Window",
            "Help",
        ] {
            assert!(
                debug.contains(expected),
                "expected top-level menu '{expected}' in {debug}"
            );
        }
        assert!(
            !debug.contains("Software Factory"),
            "did not expect legacy 'Software Factory' label in {debug}"
        );
    }

    #[test]
    fn licenses_comes_right_after_about_bruk() {
        let menu = format!("{:?}", app_menu(&sample_snapshot()));
        let about = menu.find("About").expect(&menu);
        let licenses = menu.find("Licenses…").expect(&menu);
        let settings = menu.find("Settings…").expect(&menu);
        assert!(about < licenses && licenses < settings, "{menu}");
    }

    #[test]
    fn demo_mode_menu_item_appears_under_bruk_menu() {
        let mut snap = sample_snapshot();
        snap.demo_mode = false;
        let off = format!("{:?}", app_menu(&snap));
        assert!(off.contains("Bruk"));
        assert!(off.contains("Demo Mode"));
        assert!(!off.contains("Software Factory"));

        snap.demo_mode = true;
        let on = format!("{:?}", app_menu(&snap));
        assert!(on.contains("Bruk"));
        assert!(on.contains("Demo Mode"));
    }

    #[test]
    fn sidebar_and_fullscreen_labels_reflect_snapshot_state() {
        let mut snap = sample_snapshot();
        let initial = format!("{:?}", view_menu(&snap));
        assert!(initial.contains("Hide Sidebar"));
        assert!(initial.contains("Enter Full Screen"));

        snap.sidebar_visible = false;
        snap.is_full_screen = true;
        let toggled = format!("{:?}", view_menu(&snap));
        assert!(toggled.contains("Show Sidebar"));
        assert!(toggled.contains("Exit Full Screen"));
    }

    #[test]
    fn pause_and_workflow_file_actions_follow_their_build_flags() {
        let mut snap = sample_snapshot();
        snap.on_workflows = true;

        let run = format!("{:?}", run_menu(&snap));
        assert_eq!(run.contains("Pause"), factory_flags::run_pause(), "{run}");
        assert!(run.contains("Stop"));

        let overview_actions = factory_flags::workflow_overview_actions();
        let file = format!("{:?}", file_menu(&snap));
        assert_eq!(
            file.contains("Import Workflow…"),
            overview_actions,
            "{file}"
        );
        assert_eq!(
            file.contains("Export Workflow…"),
            overview_actions,
            "{file}"
        );
        assert!(file.contains("Close Window"));

        let workflow = format!("{:?}", workflow_menu(&snap));
        assert_eq!(
            workflow.contains("Duplicate"),
            overview_actions,
            "{workflow}"
        );
        for action in [
            "Switch Canvas and YAML",
            "Validate",
            "Undo Workflow Edit",
            "Redo Workflow Edit",
        ] {
            assert!(workflow.contains(action), "{workflow}");
        }
    }

    #[test]
    fn recent_projects_populate_open_recent_submenu() {
        let snap = sample_snapshot();
        let file = format!("{:?}", file_menu(&snap));
        assert!(file.contains("Open Recent"));
        assert!(file.contains("api-gateway"));
        assert!(file.contains("mobile-app"));
    }

    #[test]
    fn app_menu_update_item_reflects_updater_state() {
        let mut snap = sample_snapshot();
        if !crate::updater::updates_enabled() {
            let app = format!("{:?}", app_menu(&snap));
            assert!(app.contains("Rebuild Bruk Dev to Update"));
            assert!(!app.contains("Check for Updates…"));
        }
        assert!(
            format!("{:?}", release_update_menu_item(&snap.updater_state))
                .contains("Check for Updates…")
        );

        snap.updater_state = crate::updater::UpdaterState::Available(crate::updater::AvailableUpdate {
            version: "0.2.0".to_owned(),
            notes: None,
            url: "https://github.com/frithuz/Bruk/releases/latest/download/Bruk-0.2.0-macos-aarch64.tar.gz".to_owned(),
            sha256: Some("a".repeat(64)),
            size: Some(1024),
            can_install: true,
            install_blocked_reason: None,
        });
        assert!(
            format!("{:?}", release_update_menu_item(&snap.updater_state))
                .contains("Download Update (v0.2.0)…")
        );

        snap.updater_state = crate::updater::UpdaterState::ReadyToRestart {
            version: "0.2.0".to_owned(),
            notes: None,
            archive_path: std::path::PathBuf::from("/tmp/Bruk-0.2.0.tar.gz"),
        };
        assert!(
            format!("{:?}", release_update_menu_item(&snap.updater_state))
                .contains("Restart to Update (v0.2.0)…")
        );
    }
}

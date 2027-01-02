//! Bruk's own commands, as the command palette (⌘K) lists them beside the modules' (BRUK-82):
//! the menu bar's, each available where its menu item is, with the same shortcut.

use factory_module_api::commands::KeyShortcut;
use factory_store::run_page as nav;

use crate::{
    menu::{self, MenuSnapshot},
    store,
};

/// One of Bruk's own commands.
#[derive(Clone)]
pub(crate) struct BuiltinCommand {
    /// Unique among Bruk's commands, for test ids.
    pub(crate) id: &'static str,
    pub(crate) title: &'static str,
    /// As Bruk's menus write it (`"mod+shift+d"`).
    pub(crate) shortcut: Option<&'static str>,
    /// More words the palette's search finds it by.
    pub(crate) keywords: &'static [&'static str],
    pub(crate) run: fn(),
}

impl From<store::run_page::Command> for BuiltinCommand {
    fn from(action: store::run_page::Command) -> Self {
        Self::new(action.id, action.label, action.perform)
            .shortcut(action.shortcut)
            .keywords(match action.id {
                "run-activity" => &["run", "view", "output", "transcript", "calls"],
                "run-changes" => &["run", "view", "diff", "review"],
                _ => &["run", "view"],
            })
    }
}

impl BuiltinCommand {
    const fn new(id: &'static str, title: &'static str, run: fn()) -> Self {
        Self {
            id,
            title,
            shortcut: None,
            keywords: &[],
            run,
        }
    }

    const fn shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    const fn keywords(mut self, keywords: &'static [&'static str]) -> Self {
        self.keywords = keywords;
        self
    }

    /// Its shortcut as macOS shows it (`"⇧⌘D"`).
    pub(crate) fn shortcut_label(&self) -> Option<String> {
        self.shortcut
            .and_then(|shortcut| KeyShortcut::parse(shortcut).ok())
            .map(|shortcut| shortcut.label())
    }

    /// Whether `query` (lower case) finds it.
    pub(crate) fn matches_query(&self, query: &str) -> bool {
        query.is_empty()
            || self.title.to_lowercase().contains(query)
            || self.keywords.iter().any(|keyword| keyword.contains(query))
    }
}

/// Bruk's commands that are available now, given what the menu bar shows.
pub(crate) fn builtin_commands(snapshot: &MenuSnapshot) -> Vec<BuiltinCommand> {
    let mut commands = vec![
        BuiltinCommand::new("dashboard", "Go to Dashboard", menu::open_dashboard_window)
            .shortcut("mod+shift+d"),
        BuiltinCommand::new("inbox", "Go to Inbox", menu::open_inbox_window)
            .shortcut("mod+i")
            .keywords(&["approvals", "permissions"]),
    ];
    let has_projects = snapshot.has_projects;
    if has_projects {
        commands.extend([
            BuiltinCommand::new(
                "work-queue",
                "Go to Work Queue",
                menu::open_work_queue_window,
            )
            .shortcut("mod+0")
            .keywords(&["issues"]),
            BuiltinCommand::new("run-history", "Go to Run History", menu::open_run_history)
                .shortcut("mod+y"),
            BuiltinCommand::new("new-chat", "New Chat", menu::open_new_chat).shortcut("mod+t"),
            BuiltinCommand::new("new-workflow", "New Workflow", menu::open_new_workflow)
                .shortcut("mod+n"),
        ]);
    }
    commands.extend([
        BuiltinCommand::new("new-project", "New Project…", menu::open_new_project)
            .shortcut("mod+shift+n"),
        BuiltinCommand::new("open-project", "Open Project…", menu::open_project_dialog)
            .shortcut("mod+o"),
        BuiltinCommand::new("settings", "Settings…", store::open_preferences)
            .shortcut("mod+,")
            .keywords(&["preferences"]),
        BuiltinCommand::new("modules", "Modules…", menu::open_modules_preferences)
            .keywords(&["extensions", "plugins"]),
        BuiltinCommand::new(
            "documentation",
            "Documentation",
            crate::ui::documentation::open,
        )
        .keywords(&["help", "manual", "docs"]),
        BuiltinCommand::new("licenses", "Licenses…", crate::ui::licenses::open_licenses).keywords(
            &[
                "acknowledgements",
                "sbom",
                "cyclonedx",
                "spdx",
                "software bill of materials",
                "notices",
                "open source",
                "third-party",
                "about",
            ],
        ),
        BuiltinCommand::new("toggle-sidebar", "Toggle Sidebar", store::toggle_sidebar)
            .shortcut("ctrl+cmd+s"),
    ]);
    if menu::has_inspector(snapshot) {
        commands.push(
            BuiltinCommand::new(
                "toggle-inspector",
                "Toggle Inspector",
                menu::toggle_active_inspector,
            )
            .shortcut("alt+mod+i")
            .keywords(&["step inspector"]),
        );
    }
    if has_projects {
        commands.extend([
            BuiltinCommand::new(
                "project-settings",
                "Project Settings…",
                store::open_project_settings,
            )
            .shortcut("mod+shift+,"),
            BuiltinCommand::new("sync-issues", "Sync Issues", menu::sync_project_issues)
                .shortcut("mod+shift+i"),
            BuiltinCommand::new("run-workflow", "Run…", menu::open_run_form).shortcut("mod+r"),
        ]);
    }
    if snapshot.has_queued_issues {
        commands.push(
            BuiltinCommand::new(
                "start-next",
                "Start Next Queued Issue",
                store::start_next_queued_issue,
            )
            .shortcut("alt+mod+enter"),
        );
    }
    if snapshot.has_selected_project && !snapshot.demo_mode {
        commands.push(BuiltinCommand::new(
            "archive-project",
            "Archive Project…",
            menu::archive_selected_project,
        ));
    }
    if snapshot.on_workflow_run || snapshot.on_workflows {
        commands.push(
            BuiltinCommand::new("edit-workflow", "Edit Workflow", menu::edit_active_workflow)
                .shortcut("mod+e"),
        );
    }
    if snapshot.on_workflow_editor {
        commands.push(
            BuiltinCommand::new(
                "validate",
                "Validate Workflow",
                store::chart_editor::validate,
            )
            .shortcut("mod+shift+v"),
        );
    }
    if snapshot.on_workflow_run {
        commands.extend(
            nav::COMMANDS
                .into_iter()
                .chain(nav::FOCUS_COMMANDS)
                .map(BuiltinCommand::from),
        );
        if snapshot.in_activity {
            commands.push(nav::FIND.into());
        }
    }
    if snapshot.can_pause_run {
        commands.push(
            BuiltinCommand::new(
                "pause",
                if snapshot.workflow_run_paused {
                    "Resume Run"
                } else {
                    "Pause Run"
                },
                store::toggle_pause_workflow_run,
            )
            .shortcut("mod+."),
        );
    }
    if snapshot.can_stop_run {
        commands.push(
            BuiltinCommand::new("stop", "Stop Run", menu::stop_active_run).shortcut("mod+shift+."),
        );
    }
    if snapshot.can_approve_step {
        commands.push(
            BuiltinCommand::new("approve", "Approve Step", menu::approve_active_step)
                .shortcut("mod+enter"),
        );
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_page_palette_uses_the_same_reserved_keys_as_the_menu() {
        for (i, action) in store::run_page::COMMANDS.into_iter().enumerate() {
            assert!(store::BUILTIN_SHORTCUTS.contains(&action.shortcut));
            let command = BuiltinCommand::from(action);
            assert!(command.matches_query("run"));
            assert_eq!(command.shortcut_label(), Some(format!("⌘{}", i + 1)));
        }
    }

    #[test]
    fn every_builtin_command_shortcut_is_one_of_bruks_and_shows_as_macos_does() {
        let mut snapshot = menu::tests::sample_snapshot();
        snapshot.on_workflow_run = true;
        snapshot.can_stop_run = true;
        snapshot.can_approve_step = true;
        snapshot.can_pause_run = true;
        let reserved: Vec<String> = store::BUILTIN_SHORTCUTS
            .iter()
            .map(|shortcut| KeyShortcut::parse(shortcut).unwrap().as_str().to_owned())
            .collect();
        let commands = builtin_commands(&snapshot);
        assert!(commands.iter().any(|command| command.title == "Changes"));
        for command in &commands {
            if let Some(shortcut) = command.shortcut {
                let normal = KeyShortcut::parse(shortcut).unwrap();
                assert!(reserved.contains(&normal.as_str().to_owned()), "{shortcut}");
                assert!(command.shortcut_label().is_some());
            }
        }
        let dashboard = commands.iter().find(|c| c.id == "dashboard").unwrap();
        assert_eq!(dashboard.shortcut_label().as_deref(), Some("⇧⌘D"));
        assert!(dashboard.matches_query("dash"));
        let inbox = commands.iter().find(|c| c.id == "inbox").unwrap();
        assert!(inbox.matches_query("approvals"));
    }

    #[test]
    fn commands_follow_what_the_menu_bar_offers() {
        let mut snapshot = menu::tests::sample_snapshot();
        snapshot.has_projects = false;
        snapshot.has_queued_issues = false;
        let ids: Vec<&str> = builtin_commands(&snapshot).iter().map(|c| c.id).collect();
        assert!(!ids.contains(&"work-queue"), "{ids:?}");
        assert!(!ids.contains(&"run-changes"), "{ids:?}");
        assert!(!ids.contains(&"start-next"), "{ids:?}");
        assert!(ids.contains(&"open-project"), "{ids:?}");
    }
}

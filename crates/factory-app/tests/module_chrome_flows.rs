//! Headless Native Shell UI tests for the commands and window chrome modules add (BRUK-82): the
//! command palette (⌘K) from any page, a command's shortcut (never one of Bruk's), toolbar buttons
//! and toolbar menus at the trailing end of the header, status bar items in the footer, and each
//! shown where its `when` holds.
//!
//! Each app a test starts loads a fake Deploy Watch module of its own beside Bruk's offline
//! built-in modules, so the tests here run side by side.

mod common;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use factory_module_api::{
    CancelToken, CommandId, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    StatusBarItemId, ToolbarItemId,
    agent::IconRef,
    commands::{
        CommandContribution, CommandHandler, CommandOutcome, CommandRequest, CommandSource,
        KeyShortcut, MenuItemContribution, ModuleMenu, RunState, StatusBarItemContribution,
        ToolbarItemContribution, ToolbarMenuEntry, View, When,
    },
};
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

/// Every command one test's Deploy Watch module ran, in order, shared by the test and the module.
#[derive(Clone, Default)]
struct Ran(Arc<Mutex<Vec<CommandRequest>>>);

impl Ran {
    fn lock(&self) -> MutexGuard<'_, Vec<CommandRequest>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> Vec<CommandRequest> {
        self.lock().clone()
    }
}

fn id(command: &'static str) -> CommandId {
    CommandId::from_static(command)
}

struct Deploys(Ran);

impl CommandHandler for Deploys {
    fn run_command(
        &self,
        _ctx: &ModuleContext,
        request: CommandRequest,
        _cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        self.0.lock().push(request.clone());
        let source = format!("{:?}", request.source);
        match request.command.as_str() {
            "sync" => {
                Ok(CommandOutcome::done()
                    .with_message(format!("Deploy status synced from {source}.")))
            }
            "rollback" => {
                Ok(CommandOutcome::done().with_message(format!("Rolled back from {source}.")))
            }
            "report" => Ok(CommandOutcome::done().with_message("Opened the run report.")),
            "broken" => Err(ModuleError::other("the deploy service refused")),
            _ => Ok(CommandOutcome::done()),
        }
    }
}

struct DeployWatch(Ran);

impl Module for DeployWatch {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.deploy"),
            "Deploy Watch",
            "1.0.0",
        )
        .with_command(
            CommandContribution::new(id("sync"), "Sync Deploy Status")
                .with_description("Asks every environment what it runs")
                .with_keyword("refresh")
                .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap()),
        )
        .with_command(CommandContribution::new(id("rollback"), "Roll Back Deploy"))
        .with_command(
            CommandContribution::new(id("report"), "Open Run Report")
                .with_when(When::view(View::WorkflowRun).and(When::has_run())),
        )
        .with_command(
            // ⌘K is Bruk's: the palette opens instead, and the command keeps no shortcut.
            CommandContribution::new(id("steal"), "Steal the Palette Key")
                .with_shortcut(KeyShortcut::parse("mod+k").unwrap()),
        )
        .with_command(CommandContribution::new(id("broken"), "Break Things"))
        .with_menu_item(MenuItemContribution::new(ModuleMenu::Project, id("sync")))
        .with_toolbar_item(
            ToolbarItemContribution::button(
                ToolbarItemId::from_static("sync"),
                "Sync Deploys",
                id("sync"),
            )
            .with_icon(IconRef::Named {
                name: "sync".into(),
            })
            .with_when(When::view(View::Dashboard)),
        )
        .with_toolbar_item(
            ToolbarItemContribution::menu(
                ToolbarItemId::from_static("deploys"),
                "Deploys",
                [
                    ToolbarMenuEntry::new(id("sync")),
                    ToolbarMenuEntry::new(id("rollback")).with_title("Roll Back"),
                ],
            )
            .with_when(When::parse(r#"view == "dashboard" || view == "workflow_run""#).unwrap()),
        )
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys OK")
                .with_tooltip("Every environment runs what main says")
                .with_command(id("sync")),
        )
        .with_statusbar_item(
            StatusBarItemContribution::new(
                StatusBarItemId::from_static("run"),
                "Watching this run",
            )
            .with_when(When::run_state(RunState::Running)),
        )
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(Deploys(self.0.clone())))
    }
}

/// Puts a Deploy Watch module beside Bruk's offline built-in modules in the apps this test starts
/// while it holds the first of what this returns, and gives the commands the module runs.
fn with_deploy_watch() -> (ModulesInPlace, Ran) {
    let ran = Ran::default();
    let mut modules = factory_store::offline_builtin_modules();
    modules.push(Arc::new(DeployWatch(ran.clone())));
    (use_modules(modules), ran)
}

#[test]
fn module_commands_run_from_the_palette_shortcuts_toolbar_and_status_bar() {
    let (_modules, ran) = with_deploy_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));

    // The footer shows on every page once a module has a status bar item there, and the toolbar
    // item that applies on the Dashboard is at the end of its header.
    app.wait_for("Deploys OK").unwrap();
    assert!(
        app.screen()
            .matches("id:module-toolbar-acme-deploy-sync")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:module-toolbar-acme-deploy-deploys")
            .unwrap()
    );
    assert!(!app.screen().shows("Watching this run"));

    // A toolbar button runs its command, which says what it did in the status line.
    app.press("id:module-toolbar-acme-deploy-sync").unwrap();
    app.wait_for("Deploy status synced from Toolbar.").unwrap();

    // The palette opens from any page with ⌘K, lists the module's commands under its name, with
    // the shortcut Bruk kept for it, beside Bruk's own commands.
    app.press_key("mod+k").unwrap();
    app.wait_for("Sync Deploy Status").unwrap();
    assert!(app.screen().shows("Go to Dashboard"));
    assert!(app.screen().shows("From modules"));
    assert!(app.screen().shows("Deploy Watch"));
    assert!(app.screen().shows("⇧⌘U"));
    // A command whose `when` doesn't hold here isn't listed.
    assert!(!app.screen().shows("Open Run Report"));
    // ⌘K stayed Bruk's: the module's command that asked for it is listed without it.
    assert!(app.screen().shows("Steal the Palette Key"));
    assert!(ran.all().iter().all(|request| request.command != "steal"));

    app.type_text("id:command-palette-input", "refresh")
        .unwrap();
    app.wait_for_within("Sync Deploy Status", std::time::Duration::from_secs(2))
        .unwrap();
    assert!(!app.screen().shows("Go to Dashboard"));
    app.press("id:palette-module-acme-deploy-acme-deploy-sync")
        .unwrap();
    app.wait_for("Deploy status synced from Palette.").unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());

    // The shortcut runs the command from anywhere.
    app.press_key("mod+shift+u").unwrap();
    app.wait_for("Deploy status synced from Shortcut.").unwrap();

    // The status bar item runs its command.
    app.press("id:module-status-acme-deploy-status").unwrap();
    app.wait_for("Deploy status synced from StatusBar.")
        .unwrap();

    // A toolbar menu lists its commands.
    app.press("id:module-toolbar-acme-deploy-deploys").unwrap();
    let menu = app.menu().expect("the toolbar item opens a menu");
    let labels: Vec<&str> = menu.iter().map(|entry| entry.label.as_str()).collect();
    assert_eq!(labels, ["Sync Deploy Status", "Roll Back"]);
    app.choose_menu_item("Roll Back").unwrap();
    app.wait_for("Rolled back from Toolbar.").unwrap();

    // A command that fails says so.
    app.press_key("mod+k").unwrap();
    app.wait_for("Break Things").unwrap();
    app.press("id:palette-module-acme-deploy-acme-deploy-broken")
        .unwrap();
    app.wait_for("Break Things didn't finish: the deploy service refused")
        .unwrap();

    // Every command learned what the window showed when it was chosen.
    let sources: Vec<CommandSource> = ran.all().iter().map(|request| request.source).collect();
    assert_eq!(
        sources,
        [
            CommandSource::Toolbar,
            CommandSource::Palette,
            CommandSource::Shortcut,
            CommandSource::StatusBar,
            CommandSource::Toolbar,
            CommandSource::Palette,
        ]
    );
    assert!(
        ran.all()
            .iter()
            .all(|request| request.context.view == View::Dashboard)
    );
    assert!(ran.all().iter().all(|request| request.context.has_projects));
}

#[test]
fn module_chrome_follows_what_the_window_shows() {
    let (_modules, ran) = with_deploy_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Deploys OK").unwrap();

    // On a running run, the Dashboard's toolbar button goes, the toolbar menu stays, the run's
    // status bar item joins the footer beside the run's summary, and the palette offers the
    // command that only applies to a run.
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    app.wait_for("Watching this run").unwrap();
    assert!(app.screen().shows("Elapsed 4:02"));
    assert!(app.screen().shows("Deploys OK"));
    assert!(
        !app.screen()
            .matches("id:module-toolbar-acme-deploy-sync")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:module-toolbar-acme-deploy-deploys")
            .unwrap()
    );

    app.press("id:wf-header-search").unwrap();
    app.wait_for("Open Run Report").unwrap();
    assert!(app.screen().shows("Switch to Diff tab"));
    app.press("id:palette-module-acme-deploy-acme-deploy-report")
        .unwrap();
    app.wait_for("Opened the run report.").unwrap();
    let report = ran.all().pop().unwrap();
    assert_eq!(report.command, "report");
    assert_eq!(report.context.view, View::WorkflowRun);
    assert_eq!(report.context.run_state, Some(RunState::Running));

    // Return runs the highlighted command, the first match until Down moves the highlight.
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette").unwrap();
    app.type_text("id:command-palette-input", "deploy").unwrap();
    app.wait_for_within("Roll Back Deploy", std::time::Duration::from_secs(2))
        .unwrap();
    app.press_key("down").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("Rolled back from Palette.").unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());

    // Escape closes the palette.
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:command-palette", std::time::Duration::from_secs(2))
        .unwrap();

    // On the Inbox, only the footer's module item is left.
    app.press_key("mod+i").unwrap();
    app.wait_for("Blocking a run · oldest first").unwrap();
    assert!(app.screen().shows("Deploys OK"));
    assert!(!app.screen().shows("Watching this run"));
    assert!(
        !app.screen()
            .matches("id:module-toolbar-acme-deploy-deploys")
            .unwrap()
    );
}

#[test]
fn preferences_list_what_a_module_adds_and_turning_it_off_takes_it_away() {
    let (_modules, ran) = with_deploy_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Deploys OK").unwrap();
    let wait = std::time::Duration::from_secs(10);

    // Settings › Modules lists the module's commands, with the shortcut Bruk kept, and where
    // its items go.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-deploy", wait)
        .unwrap();
    app.press("id:prefs-module-row-acme-deploy").unwrap();
    app.wait_for("id:prefs-module-acme-deploy-contributes")
        .unwrap();
    assert!(app.screen().shows("Commands"));
    assert!(app.screen().shows(
        "Sync Deploy Status (⇧⌘U), Roll Back Deploy, Open Run Report, Steal the Palette Key, Break Things"
    ));
    assert!(app.screen().shows(
        "Project menu: Sync Deploy Status · Toolbar: Sync Deploys, Deploys · Status bar: Deploys OK, Watching this run"
    ));

    // Turned off, everything it added leaves the window, and its shortcut does nothing.
    app.press("id:prefs-module-acme-deploy-switch").unwrap();
    app.wait_for_within("id:prefs-module-acme-deploy-off", wait)
        .unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_gone("Deploys OK", wait).unwrap();
    assert!(
        !app.screen()
            .matches("id:module-toolbar-acme-deploy-sync")
            .unwrap()
    );
    app.press_key("mod+shift+u").unwrap();
    app.press_key("mod+k").unwrap();
    app.wait_for("Go to Dashboard").unwrap();
    assert!(!app.screen().shows("Sync Deploy Status"));
    assert!(!app.screen().shows("From modules"));
    assert!(ran.all().is_empty(), "{:?}", ran.all());
}

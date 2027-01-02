//! Headless Native Shell UI tests for the commands and window chrome modules add (BRUK-82): the
//! command palette (⌘K) from any page, a command's shortcut (never one of Bruk's), toolbar buttons
//! and toolbar menus at the trailing end of the header, status bar items in the footer, and each
//! shown where its `when` holds.
//!
//! Each app a test starts loads a fake Deploy Watch module of its own beside Bruk's offline
//! built-in modules, so the tests here run side by side.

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
use crate::common::*;

/// Every command one test's Deploy Watch module ran, in order, shared by the test and the module.
#[derive(Clone, Default)]
struct Ran(Arc<Mutex<Vec<Invocation>>>);

struct Invocation {
    reference: String,
    request: CommandRequest,
}

impl Ran {
    fn lock(&self) -> MutexGuard<'_, Vec<Invocation>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> Vec<CommandRequest> {
        self.lock()
            .iter()
            .map(|call| call.request.clone())
            .collect()
    }
}

fn id(command: &'static str) -> CommandId {
    CommandId::from_static(command)
}

struct Deploys(Ran);

impl CommandHandler for Deploys {
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        _cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        self.0.lock().push(Invocation {
            reference: factory_module_api::commands::command_ref(ctx.module_id(), &request.command),
            request: request.clone(),
        });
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

struct DeployWatch {
    ran: Ran,
    stage: bool,
}

impl Module for DeployWatch {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest = ModuleManifest::new(
            ModuleId::from_static("acme.deploy"),
            "Deploy Watch",
            "1.0.0",
        )
        .with_command(
            CommandContribution::new(id("sync"), "Sync Deploy Status")
                .with_description("Asks every environment what it runs")
                .with_keyword("refresh")
                .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap()),
        );
        if self.stage {
            manifest = manifest.with_command(CommandContribution::new(id("stage"), "Stage Deploy"));
        }
        manifest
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
                .with_when(
                    When::parse(r#"view == "dashboard" || view == "workflow_run""#).unwrap(),
                ),
            )
            .with_statusbar_item(
                StatusBarItemContribution::new(
                    StatusBarItemId::from_static("status"),
                    "Deploys OK",
                )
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
        Some(Arc::new(Deploys(self.ran.clone())))
    }
}

/// Puts a Deploy Watch module beside Bruk's offline built-in modules in the apps this test starts
/// while it holds the first of what this returns, and gives the commands the module runs.
fn with_deploy_watch() -> (ModulesInPlace, Ran) {
    deploy_watch(false)
}

fn deploy_watch(stage: bool) -> (ModulesInPlace, Ran) {
    let ran = Ran::default();
    let mut modules = factory_store::offline_builtin_modules();
    modules.push(Arc::new(DeployWatch {
        ran: ran.clone(),
        stage,
    }));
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

    app.type_text("label:Search commands", "refresh").unwrap();
    app.wait_for_within("Sync Deploy Status", std::time::Duration::from_secs(2))
        .unwrap();
    assert!(!app.screen().shows("Go to Dashboard"));
    app.press("id:palette-module-acme-deploy-acme-deploy-sync")
        .unwrap();
    app.wait_for("Deploy status synced from Palette.").unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());

    // The shortcut runs the command from anywhere, Preferences in front included.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-surface").unwrap();
    assert!(app.window_state("preferences").unwrap().unwrap().focused);
    app.press_key("mod+shift+u").unwrap();
    app.wait_for("Deploy status synced from Shortcut.").unwrap();
    app.press_window_close("preferences").unwrap();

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
fn return_runs_only_the_highlighted_module_command() {
    let usual = rollback_from_palette(false);
    let with_stage = rollback_from_palette(true);
    assert_eq!(
        with_stage,
        usual + 1,
        "Stage Deploy should precede rollback"
    );
}

fn rollback_from_palette(stage: bool) -> usize {
    let (_modules, ran) = deploy_watch(stage);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("Watching this run").unwrap();
    let field = "label:Search commands";
    let rollback = "id:palette-module-acme-deploy-acme-deploy-rollback";
    let browse = |app: &mut App| {
        app.press_key("mod+k").unwrap();
        app.wait_for(field).unwrap();
        app.type_text(field, "deploy").unwrap();
        assert_eq!(
            app.screen()
                .matches("id:palette-module-acme-deploy-acme-deploy-stage")
                .unwrap(),
            stage
        );
        let steps = app.highlight_to(field, rollback, 100).unwrap();
        assert_eq!(
            app.screen().active_descendant(field).unwrap(),
            Some(
                app.screen()
                    .id("role:option[Roll Back Deploy (Deploy Watch)]")
                    .unwrap()
            )
        );
        assert!(ran.all().is_empty());
        steps
    };

    let steps = browse(&mut app);
    app.press_key("escape").unwrap(); // Clear the query.
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:command-palette", std::time::Duration::from_secs(2))
        .unwrap();
    app.wait_until_idle().unwrap();
    assert!(ran.all().is_empty());

    assert_eq!(browse(&mut app), steps);
    app.press_key("enter").unwrap();
    app.wait_for("Rolled back from Palette.").unwrap();
    app.wait_until_idle().unwrap();
    assert!(!app.screen().matches("id:command-palette").unwrap());
    let calls = ran.lock();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].reference, "acme.deploy/rollback");
    assert_eq!(calls[0].request.source, CommandSource::Palette);
    steps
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
    app.wait_for("label:Search commands").unwrap();
    // The command list only mounts the rows near its viewport.
    app.type_text("label:Search commands", "report").unwrap();
    app.wait_for("Open Run Report").unwrap();
    app.press("id:palette-module-acme-deploy-acme-deploy-report")
        .unwrap();
    app.wait_for("Opened the run report.").unwrap();
    let report = ran.all().pop().unwrap();
    assert_eq!(report.command, "report");
    assert_eq!(report.context.view, View::WorkflowRun);
    assert_eq!(report.context.run_state, Some(RunState::Running));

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

// ---- Long text in the window's frame (BRUK-237) -------------------------------------------------

/// A path too long for one line of the status line, with no place to break but its slashes.
const LONG_PATH: &str = "/Users/someone/Projects/acme/services/billing-api/deploy/environments/production/regions/us-east-1/clusters/blue/config.yaml";
/// A toolbar button's title too long for the header.
const LONG_TOOLBAR_TITLE: &str = "Sync Every Deploy Environment We Run in Production";
/// A status bar item's text as long as a module may give one, too long for its widest.
const LONG_STATUS_TEXT: &str = "Synced 2 min ago \u{b7} origin/feature/ledger";

/// What a Long Lines module's Check Deploys command says, failing.
fn long_error() -> String {
    format!("couldn't read {LONG_PATH}: permission denied")
}

struct LongLinesCommands;

impl CommandHandler for LongLinesCommands {
    fn run_command(
        &self,
        _ctx: &ModuleContext,
        _request: CommandRequest,
        _cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        Err(ModuleError::other(long_error()))
    }
}

/// The ids of a Long Lines module's status bar items after its first, enough of them to fill the
/// footer of a narrow window.
const MORE_STATUS_ITEMS: [&str; 4] = ["staging", "canary", "preview", "edge"];

/// A module whose toolbar button on the Dashboard, status bar items and command's error are all
/// longer than the room the window gives them.
struct LongLines;

impl Module for LongLines {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest =
            ModuleManifest::new(ModuleId::from_static("acme.long"), "Long Lines", "1.0.0")
                .with_command(CommandContribution::new(id("check"), "Check Deploys"))
                .with_toolbar_item(
                    ToolbarItemContribution::button(
                        ToolbarItemId::from_static("sync"),
                        LONG_TOOLBAR_TITLE,
                        id("check"),
                    )
                    .with_when(When::view(View::Dashboard)),
                )
                .with_statusbar_item(
                    StatusBarItemContribution::new(
                        StatusBarItemId::from_static("synced"),
                        LONG_STATUS_TEXT,
                    )
                    .with_command(id("check")),
                );
        for item in MORE_STATUS_ITEMS {
            manifest = manifest.with_statusbar_item(StatusBarItemContribution::new(
                StatusBarItemId::from_static(item),
                LONG_STATUS_TEXT,
            ));
        }
        manifest
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(LongLinesCommands))
    }
}

/// In a window 960 points wide, a long error naming a long path wraps in the status line and shows
/// whole inside it. A module's long toolbar title and status bar texts
/// are cut with an ellipsis, so they stay in the header beside Bruk's own controls, and in the
/// footer, five of them, too many for it at their widest (BRUK-237).
#[test]
fn long_module_text_stays_inside_the_status_line_header_and_footer() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let mut modules = factory_store::offline_builtin_modules();
    modules.push(Arc::new(LongLines));
    let _modules = use_modules(modules);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(database_with_a_long_run(&temp));
    let item = "id:module-status-acme-long-synced";
    app.wait_for(item).unwrap();
    app.set_viewport(Size::new(px(960.0), px(920.0))).unwrap();

    app.press(item).unwrap();
    let message = format!("Check Deploys didn't finish: {}", long_error());
    app.wait_for(&text_reading(&message)).unwrap();
    let layout = Layout::of(app.screen());
    let (line, text) = ("id:status-line", "id:status-line-text");
    layout.assert_wraps(text);
    layout.assert_inside(text, line);
    assert!(
        layout.edges(line).right <= 960.0,
        "{line} {:?}",
        layout.edges(line)
    );

    // The toolbar button's title is cut, and the button and the Dashboard's controls stay in the
    // header.
    let (header, button) = ("id:app-header", "id:module-toolbar-acme-long-sync");
    let title = format!("{button} >> text:{LONG_TOOLBAR_TITLE}");
    layout.assert_truncated(&title, EllipsizeMode::Tail);
    layout.assert_inside(&title, button);
    layout.assert_inside(button, header);
    layout.assert_inside("id:dashboard-project-filter", header);
    assert!(layout.edges(header).right <= 960.0);

    // Each status bar item's text is cut inside the footer, shorter than its widest, as five of
    // them at their widest wouldn't fit.
    let footer = "id:app-footer";
    assert!(layout.edges(footer).right <= 960.0);
    layout.assert_inside("id:module-status-items", footer);
    let items = std::iter::once(item.to_owned()).chain(
        MORE_STATUS_ITEMS
            .iter()
            .map(|id| format!("id:module-status-acme-long-{id}")),
    );
    for item in items {
        let status = format!("{item} >> text:{LONG_STATUS_TEXT}");
        layout.assert_truncated(&status, EllipsizeMode::Tail);
        layout.assert_inside(&status, &item);
        layout.assert_inside(&item, footer);
        assert!(layout.edges(&status).width() < 200.0);
    }
}

/// A workflow name too long for the header of a run's view.
const LONG_RUN_WORKFLOW_NAME: &str =
    "Triage, fix and ship every issue the tracker sends us for the billing service";
/// A branch name too long for the footer beside Elapsed, the cost and the modules' items.
const LONG_BRANCH: &str =
    "agent/triage-fix-and-ship-every-issue-the-tracker-sends-us-for-the-billing-service-run-1";

/// Saves a finished run #1 of a workflow with a long name, on a branch with a long name, in a
/// project registered as `payments` in a database in `temp`, and gives the database's path.
fn database_with_a_long_run(temp: &TempDir) -> std::path::PathBuf {
    let db_path = temp.path().join("factory.db");
    let dir = temp.path().join("payments");
    std::fs::create_dir_all(&dir).unwrap();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let project = db.register_project("payments", &dir, "main", "").unwrap();
    let mut view = factory_core::WorkflowRunViewData::empty("payments", LONG_RUN_WORKFLOW_NAME);
    view.run_number = 1;
    view.execution_state = factory_core::RunExecutionState::Succeeded;
    view.worktree_name = "run-1".to_owned();
    view.branch_name = LONG_BRANCH.to_owned();
    view.total_elapsed = "4:02".to_owned();
    view.usage.spent_micros = 840_000;
    db.save_workflow_run(&factory_core::PersistedWorkflowRun {
        id: "run-triage-1".to_owned(),
        project_id: project.id,
        project_name: project.name.clone(),
        workflow_id: "triage".to_owned(),
        workflow_name: LONG_RUN_WORKFLOW_NAME.to_owned(),
        run_number: 1,
        status: view.execution_state,
        provider: "Claude".to_owned(),
        work_key: None,
        branch_name: LONG_BRANCH.to_owned(),
        total_tokens: 0,
        total_cost_micros: 840_000,
        duration_ms: 242_000,
        summary: format!("Completed '{LONG_RUN_WORKFLOW_NAME}' (1 step)"),
        view,
        started_at: 1_000,
        finished_at: Some(1_242),
    })
    .unwrap();
    db_path
}

/// In a window 960 points wide, a run's long workflow name is cut with an ellipsis in the header,
/// so the run's controls and the module's toolbar menu stay whole and in the window, and a long
/// branch name cuts the footer's summary, so Elapsed, the cost and the module's status bar item
/// stay whole and in the window too (BRUK-237).
#[test]
fn a_long_workflow_name_and_branch_leave_the_run_views_controls_in_a_narrow_window() {
    use nsh_core::{
        EllipsizeMode,
        prelude::{Size, px},
    };

    let (_modules, _ran) = with_deploy_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(database_with_a_long_run(&temp));
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("id:runs-row-1").unwrap();
    app.press("id:runs-row-1").unwrap();
    app.wait_for("id:run-footer-summary").unwrap();
    app.wait_for("id:module-status-acme-deploy-status").unwrap();
    app.set_viewport(Size::new(px(960.0), px(920.0))).unwrap();
    let layout = Layout::of(app.screen());

    let header = "id:app-header";
    assert_eq!(layout.edges(header).right, 960.0);
    layout.assert_truncated("id:app-header-title", EllipsizeMode::Tail);
    layout.assert_inside("id:app-header-title", header);
    layout.assert_one_line("id:app-header-subtitle");
    for control in [
        "id:wf-header-search",
        "id:wf-header-edit",
        "id:module-toolbar-acme-deploy-deploys",
    ] {
        layout.assert_inside(control, header);
    }
    for control in ["id:wf-header-pause", "id:wf-header-stop"] {
        layout.assert_inside(control, "id:rp-toolbar");
        layout.assert_inside(control, "id:rp-page");
    }
    layout.assert_one_line("id:wf-header-edit >> text:Edit Workflow");
    assert!(
        layout.edges("id:app-header-title").right <= layout.edges("id:app-header-controls").left
    );

    let footer = "id:app-footer";
    let summary = "id:run-footer-summary-text";
    layout.assert_truncated(summary, EllipsizeMode::Tail);
    layout.assert_inside(summary, footer);
    for whole in ["id:run-footer-elapsed", "id:run-footer-cost"] {
        layout.assert_one_line(whole);
        layout.assert_inside(whole, footer);
        assert!(layout.edges(summary).right <= layout.edges(whole).left);
    }
    let item = "id:module-status-acme-deploy-status";
    layout.assert_inside(item, footer);
    layout.assert_one_line(&format!("{item} >> text:Deploys OK"));
    layout.assert_inside("id:run-footer-active-modules", footer);
    assert!(layout.edges("id:run-footer-cost").right <= layout.edges(item).left);
}

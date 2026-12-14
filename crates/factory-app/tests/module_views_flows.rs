//! Headless Native Shell UI tests for modules' declarative views (BRUK-83): a status bar item that
//! opens its module's view in a popover, every kind of node drawn with Bruk's own controls under
//! the module's badge, controls that call the module back, a module asking for its view to be
//! drawn again from a thread of its own, what the view reads of the window, and a view that fails
//! showing its error in its card while the rest of the window carries on.
//!
//! Each app a test starts loads a fake Coverage Watch module of its own beside Bruk's offline
//! built-in modules, so the tests here run side by side.

mod common;

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use factory_module_api::{
    Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, StatusBarItemId,
    ViewId,
    commands::StatusBarItemContribution,
    settings::SelectChoice,
    views::{
        Badge, Button, ButtonStyle, Callout, CodeBlock, KeyValue, KeyValueList, Markdown, Metric,
        Metrics, ProgressBar, Select, Stack, Table, TableColumn, TableRow, Text, TextStyle, Toggle,
        Tone, ViewAction, ViewActionOutcome, ViewActionValue, ViewContribution, ViewDocument,
        ViewNode, ViewProvider, ViewRequest,
    },
};
use factory_workflows::WorkflowRunViewData;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct State {
    watching: bool,
    threshold: String,
    synced: u32,
    polled: bool,
    /// What the poll waits for, on its thread, before it finishes, when a test holds it.
    poll_release: Option<std::sync::mpsc::Receiver<()>>,
    /// The Deploys view fails until this is set.
    deploys_fixed: bool,
    actions: Vec<String>,
}

/// What one test's Coverage Watch module does and has done, shared by the test and the module.
#[derive(Clone, Default)]
struct Watch(Arc<Mutex<State>>);

impl Watch {
    fn state<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut lock(&self.0))
    }
}

fn coverage() -> ViewId {
    ViewId::from_static("coverage")
}

fn deploys() -> ViewId {
    ViewId::from_static("deploys")
}

struct Views {
    ctx: Arc<Mutex<Option<ModuleContext>>>,
    watch: Watch,
}

impl Views {
    fn coverage(&self, ctx: &ModuleContext) -> Result<ViewDocument, ModuleError> {
        let workspace = ctx.workspace();
        let mut document = ViewDocument::new()
            .with_node(Text::new("Coverage of this run").with_style(TextStyle::Heading));
        match workspace.selected_project()? {
            Some(project) => {
                document = document.with_node(
                    KeyValueList::new()
                        .with_item(KeyValue::new("Project", project.name))
                        .with_item(
                            KeyValue::new("Default branch", project.default_branch)
                                .with_monospace(true),
                        ),
                );
            }
            None => {
                document = document.with_node(Callout::new(Tone::Info, "Select a project"));
            }
        }
        if let Some(run) = workspace.active_run()? {
            let diff = workspace.run_diff()?.unwrap_or_default();
            let mut table = Table::new([TableColumn::new("File"), TableColumn::new("Added")])
                .with_empty_text("No files changed");
            for file in diff.files.iter().take(3) {
                table = table.with_row(TableRow::new([
                    file.path.clone(),
                    format!("+{}", file.additions),
                ]));
            }
            document = document
                .with_node(
                    Badge::new(format!("Run #{} of {}", run.run_number, run.workflow_name))
                        .with_tone(Tone::Success),
                )
                .with_node(
                    Metrics::new()
                        .with_item(Metric::new("Files changed", diff.files.len().to_string()))
                        .with_item(
                            Metric::new("Steps", run.steps.len().to_string())
                                .with_detail("in this run"),
                        ),
                )
                .with_node(table);
            if let Some(step) = workspace.selected_step()? {
                document = document.with_node(Text::new(format!("Selected step: {}", step.title)));
            }
        }
        let (watching, threshold, synced, polled) = self
            .watch
            .state(|s| (s.watching, s.threshold.clone(), s.synced, s.polled));
        Ok(document
            .with_node(ProgressBar::new("Uploading coverage", 3, 4).with_detail("3 of 4 reports"))
            .with_node(
                Callout::new(Tone::Warning, "Coverage fell").with_body("Down 1.2% since main."),
            )
            .with_node(Markdown::new("Read the **coverage guide** first."))
            .with_node(CodeBlock::new("cargo llvm-cov --html").with_language("sh"))
            .with_node(ViewNode::Divider)
            .with_node(
                Stack::horizontal()
                    .with_child(Badge::new(if watching {
                        "Watching"
                    } else {
                        "Not watching"
                    }))
                    .with_child(
                        Text::new(format!("Synced {synced} times")).with_style(TextStyle::Caption),
                    ),
            )
            .with_node(Toggle::new("watch", "Watch this project", watching))
            .with_node(
                Select::new(
                    "threshold",
                    "Fail under",
                    [
                        SelectChoice::new("80", "80%"),
                        SelectChoice::new("90", "90%"),
                    ],
                )
                .with_selected(threshold),
            )
            .with_node(Button::new("sync", "Sync Now").with_style(ButtonStyle::Primary))
            .with_node(Button::new("poll", "Poll in the Background"))
            .with_node(Text::new(if polled {
                "Poll finished"
            } else {
                "No poll yet"
            })))
    }
}

impl ViewProvider for Views {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        if request.view == deploys() {
            if !self.watch.state(|s| s.deploys_fixed) {
                return Err(ModuleError::other("the deploy service is down"));
            }
            return Ok(ViewDocument::new().with_node(Text::new("All environments deployed")));
        }
        self.coverage(ctx)
    }

    fn on_view_action(
        &self,
        ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        self.watch
            .state(|s| s.actions.push(action.action_id.clone()));
        match (action.action_id.as_str(), action.value) {
            ("watch", ViewActionValue::Toggle { on }) => {
                self.watch.state(|s| s.watching = on);
                Ok(ViewActionOutcome::refresh())
            }
            ("threshold", ViewActionValue::Select { value }) => {
                self.watch.state(|s| s.threshold = value);
                Ok(ViewActionOutcome::refresh().with_message("Coverage threshold saved."))
            }
            ("sync", ViewActionValue::Press) => {
                self.watch.state(|s| s.synced += 1);
                Ok(ViewActionOutcome::render(self.coverage(ctx)?).with_message("Coverage synced."))
            }
            ("poll", ViewActionValue::Press) => {
                let ctx = lock(&self.ctx).clone().expect("initialised");
                let release = self.watch.state(|s| s.poll_release.take());
                let watch = self.watch.clone();
                std::thread::spawn(move || {
                    // Until the test lets it go, or gives up and drops the sender.
                    if let Some(release) = release {
                        let _ = release.recv();
                    }
                    watch.state(|s| s.polled = true);
                    ctx.ui_refresh().refresh_view(&coverage()).unwrap();
                });
                Ok(ViewActionOutcome::refresh().with_message("Polling\u{2026}"))
            }
            (other, _) => Err(ModuleError::unsupported(format!("the action `{other}`"))),
        }
    }
}

struct CoverageWatch {
    ctx: Arc<Mutex<Option<ModuleContext>>>,
    watch: Watch,
}

impl Module for CoverageWatch {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.coverage"),
            "Coverage Watch",
            "1.0.0",
        )
        .with_capability(Capability::WorkspaceRead)
        .with_view(ViewContribution::new(coverage(), "Coverage"))
        .with_view(ViewContribution::new(deploys(), "Deploys"))
        .with_statusbar_item(
            StatusBarItemContribution::new(
                StatusBarItemId::from_static("coverage"),
                "Coverage 87%",
            )
            .with_view(coverage()),
        )
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("deploys"), "Deploys")
                .with_view(deploys()),
        )
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        *lock(&self.ctx) = Some(ctx.clone());
        Ok(())
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(Views {
            ctx: Arc::clone(&self.ctx),
            watch: self.watch.clone(),
        }))
    }
}

/// Puts a Coverage Watch module beside Bruk's offline built-in modules in the apps this test
/// starts while it holds the first of what this returns, and gives what the module does.
fn with_coverage_watch() -> (ModulesInPlace, Watch) {
    let watch = Watch(Arc::new(Mutex::new(State {
        threshold: "80".into(),
        ..State::default()
    })));
    let mut modules = factory_store::offline_builtin_modules();
    modules.push(Arc::new(CoverageWatch {
        ctx: Arc::default(),
        watch: watch.clone(),
    }));
    (use_modules(modules), watch)
}

const CARD: &str = "id:module-view-acme-coverage-coverage";

fn open_coverage(app: &mut App) {
    app.press("id:module-status-acme-coverage-coverage")
        .unwrap();
    app.wait_for("Coverage of this run").unwrap();
}

#[test]
fn a_status_bar_item_opens_its_view_drawn_with_bruks_controls() {
    let (_modules, _watch) = with_coverage_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Coverage 87%").unwrap();

    // On a run, the view reads the selected project, the open run, its step and its changes.
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    open_coverage(&mut app);
    let demo = WorkflowRunViewData::for_workflow("api-gateway", "Release prep");
    app.wait_for("Run #42 of Release prep").unwrap();
    assert!(app.screen().matches(CARD).unwrap());
    // The card names its module with Bruk's module badge.
    assert!(app.screen().matches(&format!("{CARD}-badge")).unwrap());
    assert!(app.screen().shows("Coverage Watch"));
    assert!(app.screen().shows("Coverage"));
    app.wait_for("role:table[File, Added]").unwrap();
    app.wait_for("role:columnheader[File]").unwrap();
    app.wait_for("role:progressbar[Uploading coverage, 3 of 4 reports]")
        .unwrap();
    // Key-value list, metrics, table.
    assert!(app.screen().shows("Project"));
    assert!(app.screen().shows("api-gateway"));
    assert!(app.screen().shows("Files changed"));
    assert!(app.screen().shows(&demo.diffs.len().to_string()));
    if let Some(first) = demo.diffs.first() {
        assert!(app.screen().shows(&first.path), "{}", first.path);
    }
    assert!(app.screen().shows("in this run"));
    // Progress, callout, Markdown, code, the horizontal stack.
    assert!(app.screen().shows("Uploading coverage"));
    assert!(app.screen().shows("3 of 4 reports"));
    assert!(app.screen().shows("Coverage fell"));
    assert!(app.screen().shows("Down 1.2% since main."));
    assert!(app.screen().shows("Read the coverage guide first."));
    assert!(app.screen().shows("cargo llvm-cov --html"));
    assert!(app.screen().shows("Not watching"));
    assert!(app.screen().shows("Synced 0 times"));
    // The controls, each by its action id.
    for control in ["watch", "threshold", "sync", "poll"] {
        assert!(
            app.screen()
                .matches(&format!("{CARD}-action-{control}"))
                .unwrap(),
            "{control}"
        );
    }
    assert!(app.screen().shows("80%"));
}

#[test]
fn a_views_controls_call_its_module_and_show_what_it_draws_next() {
    let (_modules, watch) = with_coverage_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Coverage 87%").unwrap();
    open_coverage(&mut app);
    app.wait_for("Synced 0 times").unwrap();

    // A button: the module returns the view drawn again, and says so in the status line, while
    // the popover stays open.
    app.press(&format!("{CARD}-action-sync")).unwrap();
    app.wait_for("Synced 1 times").unwrap();
    app.wait_for("Coverage synced.").unwrap();
    assert!(app.screen().matches(CARD).unwrap());

    // A toggle: the module asks Bruk to draw it again.
    app.press(&format!("{CARD}-action-watch")).unwrap();
    app.wait_for("Watching").unwrap();

    // Browsing a select must not call the module before confirmation.
    let threshold = format!("{CARD}-action-threshold");
    app.press(&threshold).unwrap();
    app.wait_for("role:option[90%]").unwrap();
    app.press_key("down").unwrap();
    assert_eq!(watch.state(|s| s.threshold.clone()), "80");
    app.press_key("escape").unwrap();
    assert_eq!(watch.state(|s| s.actions.clone()), ["sync", "watch"]);
    app.press(&threshold).unwrap();
    app.press_key("end").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("90%").unwrap();

    assert_eq!(
        watch.state(|s| s.actions.clone()),
        ["sync", "watch", "threshold"]
    );
    assert!(watch.state(|s| s.watching));
    assert_eq!(watch.state(|s| s.threshold.clone()), "90");
}

#[test]
fn a_module_draws_its_view_again_from_a_thread_of_its_own() {
    let (_modules, watch) = with_coverage_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Coverage 87%").unwrap();
    open_coverage(&mut app);
    app.wait_for("No poll yet").unwrap();

    // The module finishes its poll later, on its own thread, and asks for the view again.
    let (release_poll, poll_released) = std::sync::mpsc::channel();
    watch.state(|s| s.poll_release = Some(poll_released));
    app.press(&format!("{CARD}-action-poll")).unwrap();
    app.wait_for("Polling\u{2026}").unwrap();
    assert!(app.screen().shows("No poll yet"));
    assert!(!watch.state(|s| s.polled));
    release_poll.send(()).unwrap();
    app.wait_for_within("Poll finished", Duration::from_secs(10))
        .unwrap();
    assert!(watch.state(|s| s.polled));
}

#[test]
fn a_view_that_fails_shows_its_error_in_its_card_and_nothing_else_breaks() {
    let (_modules, watch) = with_coverage_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Coverage 87%").unwrap();

    app.press("id:module-status-acme-coverage-deploys").unwrap();
    app.wait_for("id:module-view-acme-coverage-deploys-error")
        .unwrap();
    assert!(app.screen().shows("Coverage Watch couldn't show this view"));
    assert!(app.screen().shows("the deploy service is down"));
    assert!(
        app.screen()
            .matches("id:module-view-acme-coverage-deploys-badge")
            .unwrap()
    );
    // The window carries on: the footer, the other item, the pages.
    assert!(app.screen().shows("Coverage 87%"));
    assert!(app.screen().shows("Work items processed"));

    // Fixed, Try Again draws it.
    watch.state(|s| s.deploys_fixed = true);
    app.press("id:module-view-acme-coverage-deploys-retry")
        .unwrap();
    app.wait_for("All environments deployed").unwrap();
    assert!(
        !app.screen()
            .matches("id:module-view-acme-coverage-deploys-error")
            .unwrap()
    );
}

#[test]
fn preferences_list_a_modules_views_and_what_it_reads() {
    let (_modules, _watch) = with_coverage_watch();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.wait_for("Coverage 87%").unwrap();
    let wait = Duration::from_secs(10);

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-coverage", wait)
        .unwrap();
    app.press("id:prefs-module-row-acme-coverage").unwrap();
    app.wait_for("id:prefs-module-acme-coverage-contributes")
        .unwrap();
    assert!(app.screen().shows("Views"));
    assert!(app.screen().shows("Coverage, Deploys"));
    assert!(app.screen().shows("Status bar: Coverage 87%, Deploys"));
    assert!(app.screen().shows("See what Bruk shows"));

    // Turned off, its status bar items, and so its views, leave the window.
    app.press("id:prefs-module-acme-coverage-switch").unwrap();
    app.wait_for_within("id:prefs-module-acme-coverage-off", wait)
        .unwrap();
    app.press_key("mod+w").unwrap();
    app.wait_for_gone("Coverage 87%", wait).unwrap();
}

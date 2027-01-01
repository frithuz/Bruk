//! Headless Native Shell UI tests for the places modules put their declarative views in Bruk's
//! window (BRUK-84): a section of the sidebar under Projects for the selected project, a tab of
//! the run view beside Output and Diff, and panels of the step inspector, in the run view and the
//! Workflow Editor, for the kinds of step they name. Each carries its module's badge, and a view
//! that fails shows its error in its own card while the rest of the window carries on.
//!
//! Each app a test starts loads a fake Run Insights module of its own beside Bruk's offline
//! built-in modules, so the tests here run side by side. The tests of the narrowest places a module
//! shows in, the sidebar and the Workflow Editor's inspector, load a fake Review Radar module
//! instead, whose view and step form are full of text longer than those places have room for.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    StepTypeId, ViewId,
    commands::When,
    settings::{
        Field, FieldKind, InfoRow, Link, Notice, NoticeTone, SelectChoice, SettingAction,
        SettingsSchema, SettingsSection,
    },
    steps::{
        StepExecOutcome, StepExecRequest, StepKind, StepLogSink, StepPort, StepTypeDescriptor,
        WorkflowStepHandler,
    },
    views::{
        Badge, Button, CodeBlock, ColumnAlign, InspectorPanelContribution, KeyValue, KeyValueList,
        Metric, Metrics, ProgressBar, RunTabContribution, Select, SidebarSectionContribution,
        Stack, Table, TableColumn, TableRow, Text, Toggle, Tone, ViewAction, ViewActionOutcome,
        ViewContribution, ViewDocument, ViewProvider, ViewRequest,
    },
};
use tempfile::TempDir;

#[allow(unused_imports)]
use crate::common::*;

#[derive(Default)]
struct State {
    /// The Agent cost panel fails while this is set.
    cost_failing: bool,
    recounts: u32,
}

/// What one test's Run Insights module does and has done, shared by the test and the module.
#[derive(Clone, Default)]
struct Insights(Arc<Mutex<State>>);

impl Insights {
    fn state<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn view(id: &'static str) -> ViewId {
    ViewId::from_static(id)
}

struct Views(Insights);

impl ViewProvider for Views {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        let context = &request.context;
        let step = context.step.as_ref();
        let step_name = step.map_or("no step", |step| step.name.as_str()).to_owned();
        Ok(match request.view.as_str() {
            "deploys" => ViewDocument::new().with_node(Text::new(format!(
                "Deploys for {}",
                context
                    .project
                    .as_ref()
                    .map_or("no project", |project| project.name.as_str())
            ))),
            "coverage" => {
                let entries = step
                    .and_then(|step| step.number)
                    .and_then(|number| ctx.workspace().step_output(number).ok().flatten())
                    .map_or(0, |output| output.entries.len());
                ViewDocument::new()
                    .with_node(Text::new(format!("Coverage at {step_name}")))
                    .with_node(Text::new(format!("{entries} output entries read")))
            }
            "cost" => {
                if self.0.state(|s| s.cost_failing) {
                    return Err(ModuleError::other("the billing API is down"));
                }
                let kind = step
                    .and_then(|step| step.kind.as_ref())
                    .map_or_else(|| "unknown".to_owned(), StepKind::to_string);
                ViewDocument::new()
                    .with_node(Text::new(format!("Cost of {step_name}")))
                    .with_node(Text::new(format!("A step of kind {kind}")))
                    .with_node(Text::new(format!(
                        "Recounted {} times",
                        self.0.state(|s| s.recounts)
                    )))
                    .with_node(Button::new("recount", "Recount"))
            }
            _ => ViewDocument::new().with_node(Text::new(format!("Notes on {step_name}"))),
        })
    }

    fn on_view_action(
        &self,
        _ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        self.0.state(|s| s.recounts += 1);
        let step = action
            .context
            .step
            .map(|step| step.name)
            .unwrap_or_default();
        Ok(ViewActionOutcome::refresh().with_message(format!("Recounted {step}.")))
    }
}

struct RunInsights(Insights);

impl Module for RunInsights {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.insights"),
            "Run Insights",
            "1.0.0",
        )
        .with_capability(Capability::WorkspaceRead)
        .with_view(ViewContribution::new(view("deploys"), "Deploys"))
        .with_view(ViewContribution::new(view("coverage"), "Coverage"))
        .with_view(ViewContribution::new(view("cost"), "Agent cost"))
        .with_view(ViewContribution::new(view("gate"), "Gate notes"))
        .with_sidebar_section(SidebarSectionContribution::new(view("deploys")))
        .with_run_tab(RunTabContribution::new(view("coverage")))
        .with_inspector_panel(
            InspectorPanelContribution::new(view("cost")).with_step_kind(StepKind::AgentTask),
        )
        .with_inspector_panel(
            InspectorPanelContribution::new(view("gate"))
                .with_step_kind(StepKind::ApprovalGate)
                .with_when(When::parse("view == \"workflow_run\"").unwrap()),
        )
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(Views(self.0.clone())))
    }
}

/// Puts a Run Insights module beside Bruk's offline built-in modules in the apps this test starts
/// while it holds the first of what this returns, and gives what the module does.
pub(super) fn run_insights_for_test() -> ModulesInPlace {
    with_run_insights().0
}

fn with_run_insights() -> (ModulesInPlace, Insights) {
    let insights = Insights::default();
    let mut modules = factory_store::offline_builtin_modules();
    modules.push(Arc::new(RunInsights(insights.clone())));
    (use_modules(modules), insights)
}

const SECTION: &str = "id:module-sidebar-acme-insights-deploys";
const COVERAGE_TAB: &str = "id:wf-tab-module-acme-insights-coverage";
const COVERAGE_CARD: &str = "id:module-view-acme-insights-coverage";
const COST_CARD: &str = "id:module-view-acme-insights-cost";
const GATE_CARD: &str = "id:module-view-acme-insights-gate";

/// Opens run #42 of Release prep, and waits for the module view it shows to be drawn: the Agent
/// cost panel, for its selected step, an agent task (BRUK-255), so what the test reads next
/// starts from a run view whose module views have landed.
fn open_release_prep_run(app: &mut App) {
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    wait_for_event(app, |event| {
        *event
            == AppEvent::ModuleViewDrawn {
                view: "acme.insights/cost".to_owned(),
            }
    });
}

/// A wait after a redraw names the press that may have been lost (BRUK-253).
/// Force a redraw in a fixture so this test does not depend on a control
/// losing keyboard focus in the app.
#[test]
fn a_wait_that_fails_after_a_press_whose_view_was_drawn_again_names_the_press() {
    use nsh_core::prelude::*;
    use nsh_engine::EngineConfig;
    use nsh_testing::Headless;

    #[component]
    fn Redraw() -> impl IntoElement {
        let generation = signal(0);
        view().child(dynamic(move || {
            nsh_base::button()
                .test_id("redraw")
                .on_press(move || generation.update(|n| *n += 1))
                .child(text(format!("Redraw {}", generation.get())))
        }))
    }

    let mut config = EngineConfig::new(nsh_testing::windowed_root::<Redraw>());
    on_a_mac(&mut config);
    let mut app = App::new(Headless::start(config).unwrap());
    app.wait_for("id:redraw").unwrap();
    app.press("id:redraw").unwrap();
    let failure = app
        .wait_for_within("Nothing shows this", Duration::from_millis(100))
        .unwrap_err();
    assert!(
        failure.contains(
            "The last step that acted, press(\"id:redraw\"), went to a view the \
             app drew again as the step went: `id:redraw` names a new one now."
        ),
        "{failure}"
    );
}

/// A module's view landing leaves the run's canvas as it is (BRUK-256): its step cards, its tabs
/// and the Output tab stay in place, and a press sent as the view lands goes where it was sent.
/// Selecting a step changes how its card looks and which step the Output tab shows, and leaves the
/// cards and tabs in place too.
#[test]
fn a_module_view_landing_leaves_the_runs_canvas_in_place() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);
    app.wait_for(COVERAGE_TAB).unwrap();

    let recount = format!("{COST_CARD}-action-recount");
    let cost_drawn = |event: &AppEvent| {
        *event
            == AppEvent::ModuleViewDrawn {
                view: "acme.insights/cost".to_owned(),
            }
    };
    app.keeps_pressables("id:wf-run-canvas", |app| {
        app.press(&recount).unwrap();
        wait_for_event(app, cost_drawn);
    })
    .unwrap();
    app.wait_for("Recounted 1 times").unwrap();

    app.keeps_pressables("id:wf-run-diagram", |app| {
        app.press("id:wf-step-card-2").unwrap();
    })
    .unwrap();
    app.keeps_pressables("id:wf-run-tabs", |app| {
        app.press("id:wf-step-card-3").unwrap();
    })
    .unwrap();
    app.wait_for("Cost of Fix until tests pass").unwrap();

    // Pressed as the view lands, the Diff tab opens.
    app.press(&recount).unwrap();
    app.press_now("id:wf-tab-diff").unwrap();
    app.wait_for("id:wf-run-diff-toggle-all").unwrap();
    app.wait_for("Recounted 2 times").unwrap();
}

/// A module's view landing leaves the command palette's rows in place (BRUK-256), so a row pressed
/// as one lands runs its command.
#[test]
fn a_module_view_landing_leaves_the_command_palettes_rows_in_place() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);
    app.wait_for(COVERAGE_TAB).unwrap();
    app.press_key("mod+k").unwrap();
    app.wait_for("id:palette-tab-acme-insights-coverage")
        .unwrap();

    let recount = format!("{COST_CARD}-action-recount");
    app.keeps_pressables("id:command-palette", |app| {
        app.press(&recount).unwrap();
        wait_for_event(app, |event| {
            *event
                == AppEvent::ModuleViewDrawn {
                    view: "acme.insights/cost".to_owned(),
                }
        });
    })
    .unwrap();
    app.wait_for("Recounted 1 times").unwrap();

    // Pressed as the view lands, Switch to Coverage tab opens the tab.
    app.press(&recount).unwrap();
    app.press_now("id:palette-tab-acme-insights-coverage")
        .unwrap();
    app.wait_for("Coverage at Fix until tests pass").unwrap();
    app.wait_for("Recounted 2 times").unwrap();
}

#[test]
fn a_sidebar_section_shows_its_view_for_the_selected_project_and_folds_away() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);

    // Under Projects, titled with its view's title and carrying the module's badge.
    app.wait_for_within("Deploys for api-gateway", Duration::from_secs(10))
        .unwrap();
    assert!(app.screen().matches(SECTION).unwrap());
    assert!(app.screen().matches(&format!("{SECTION}-badge")).unwrap());
    assert!(app.screen().shows("Run Insights"));
    assert!(app.screen().shows("Deploys"));

    // Folded away, its view isn't drawn; opened again, it is.
    app.tab_to(&format!("{SECTION}-toggle"));
    app.press_key("space").unwrap();
    assert_eq!(
        app.screen()
            .accessibility_state(&format!("{SECTION}-toggle"))
            .unwrap()
            .expanded,
        Some(false)
    );
    app.wait_for_gone("Deploys for api-gateway", Duration::from_secs(5))
        .unwrap();
    assert!(app.screen().matches(SECTION).unwrap());
    app.press_key("enter").unwrap();
    app.wait_for("Deploys for api-gateway").unwrap();

    // The section stays with the project on other pages.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-inspector-edit").unwrap();
    // The module redraws its section asynchronously for the new page.
    app.wait_for("Deploys for api-gateway").unwrap();
}

#[test]
fn a_run_tab_sits_beside_output_and_diff_and_shows_its_view_for_the_selected_step() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);

    app.wait_for(COVERAGE_TAB).unwrap();
    assert!(app.screen().matches("role:tablist[Run details]").unwrap());
    app.tab_to("id:wf-tab-output");
    app.press_key("right").unwrap();
    assert!(app.screen().selected("id:wf-tab-diff").unwrap());
    app.press_key("right").unwrap();
    app.wait_for("Coverage at Fix until tests pass").unwrap();
    assert!(app.screen().selected(COVERAGE_TAB).unwrap());
    assert!(app.screen().matches(COVERAGE_CARD).unwrap());
    assert!(
        app.screen()
            .matches(&format!("{COVERAGE_CARD}-badge"))
            .unwrap()
    );
    // It reads the selected step's output through the workspace service.
    let demo = factory_workflows::WorkflowRunViewData::sample_release_prep();
    assert!(app.screen().shows(&format!(
        "{} output entries read",
        demo.steps[2].transcript.len()
    )));

    // Selecting another step draws it again, for that step.
    app.press("id:wf-step-card-1").unwrap();
    app.wait_for("Coverage at Gather changes").unwrap();
    // Selecting a step draws every view the window shows again. The command palette's rows stay in
    // place as each one lands (BRUK-256).

    // Output (⌘1) leaves the tab; the command palette switches back to it.
    app.press_key("mod+1").unwrap();
    app.wait_for_gone("Coverage at Gather changes", Duration::from_secs(5))
        .unwrap();
    app.press_key("mod+k").unwrap();
    app.wait_for("label:Search commands").unwrap();
    app.type_text("label:Search commands", "coverage").unwrap();
    app.wait_for("id:palette-tab-acme-insights-coverage")
        .unwrap();
    assert!(app.screen().shows("Switch to Coverage tab"));
    app.press("id:palette-tab-acme-insights-coverage").unwrap();
    app.wait_for("Coverage at Gather changes").unwrap();
}

/// The run page's lower panel, under the divider between the diagram and the tabs (BRUK-915).
const DETAIL_PANEL: &str = "id:wf-run-detail-panel";
/// The run page's upper panel, holding the workflow diagram (BRUK-915).
const DIAGRAM_PANEL: &str = "id:wf-run-diagram-panel";

/// A module's tab shows its view only inside the run page's lower panel, with the tab bar and
/// Output and Diff, and keeps it there when the divider moves (BRUK-915).
#[test]
fn a_run_tabs_view_shows_only_inside_the_lower_panel_of_the_run_split() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);
    app.wait_for(COVERAGE_TAB).unwrap();
    app.wait_for(DETAIL_PANEL).unwrap();

    let layout = Layout::of(app.screen());
    layout.assert_inside("id:wf-run-tabs", DETAIL_PANEL);
    layout.assert_within_sides("id:wf-attempt-banner", DETAIL_PANEL);
    assert!(layout.edges("id:wf-attempt-banner").top >= layout.edges(DETAIL_PANEL).top);

    app.press("id:wf-tab-diff").unwrap();
    app.wait_for("id:wf-run-diff-toggle-all").unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_within_sides("id:wf-run-diff-toggle-all", DETAIL_PANEL);
    assert!(layout.edges("id:wf-run-diff-toggle-all").top >= layout.edges(DETAIL_PANEL).top);

    app.press(COVERAGE_TAB).unwrap();
    app.wait_for("Coverage at Fix until tests pass").unwrap();
    assert_eq!(app.screen().count(COVERAGE_CARD).unwrap(), 1);
    let card_in_panel = |app: &App| {
        let layout = Layout::of(app.screen());
        let (card, panel) = (layout.edges(COVERAGE_CARD), layout.edges(DETAIL_PANEL));
        layout.assert_inside("id:wf-run-tabs", DETAIL_PANEL);
        layout.assert_within_sides(COVERAGE_CARD, DETAIL_PANEL);
        assert!(
            card.top >= panel.top,
            "the module view {card:?} starts above the lower panel {panel:?}"
        );
        assert!(
            card.top >= layout.edges("id:wf-run-tabs").bottom,
            "the module view {card:?} should sit under the tab bar"
        );
        assert!(
            card.top >= layout.edges(DIAGRAM_PANEL).bottom,
            "the module view {card:?} should be below the diagram's panel"
        );
    };
    card_in_panel(&app);

    app.tab_to("id:split-Run diagram divider");
    app.press_key("down").unwrap();
    app.press_key("down").unwrap();
    assert!(app.screen().selected(COVERAGE_TAB).unwrap());
    assert_eq!(app.screen().count(COVERAGE_CARD).unwrap(), 1);
    card_in_panel(&app);
}

#[test]
fn turning_a_modules_tab_off_leaves_the_run_view_on_output() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    let wait = Duration::from_secs(10);
    open_release_prep_run(&mut app);
    app.wait_for(COVERAGE_TAB).unwrap();
    app.press(COVERAGE_TAB).unwrap();
    app.wait_for("Coverage at Fix until tests pass").unwrap();

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-insights", wait)
        .unwrap();
    app.press("id:prefs-module-row-acme-insights").unwrap();
    app.press("id:prefs-module-acme-insights-switch").unwrap();
    app.wait_for_within("id:prefs-module-acme-insights-off", wait)
        .unwrap();
    app.press_key("mod+w").unwrap();

    // Its tab, panels and section leave the window, and the run view shows Output again.
    app.wait_for_gone(COVERAGE_TAB, wait).unwrap();
    assert!(app.screen().selected("id:wf-tab-output").unwrap());
    assert!(!app.screen().matches(COVERAGE_CARD).unwrap());
    assert!(!app.screen().matches(COST_CARD).unwrap());
    assert!(!app.screen().matches(SECTION).unwrap());
    app.wait_for("npm test").unwrap();
}

#[test]
fn inspector_panels_show_for_the_kinds_of_step_they_name_in_the_run_and_the_editor() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);

    // Step 3 is an agent task: the Agent cost panel shows beside Run usage, not Gate notes.
    app.wait_for("Cost of Fix until tests pass").unwrap();
    assert!(app.screen().matches(COST_CARD).unwrap());
    assert!(app.screen().matches(&format!("{COST_CARD}-badge")).unwrap());
    assert!(app.screen().shows("A step of kind agent_task"));
    assert!(app.screen().shows("Run usage"));
    assert!(!app.screen().matches(GATE_CARD).unwrap());

    // A panel's controls call the module back with the step they're for.
    app.press(&format!("{COST_CARD}-action-recount")).unwrap();
    app.wait_for("Recounted 1 times").unwrap();
    app.wait_for("Recounted Fix until tests pass.").unwrap();

    // Step 4 is an approval gate: Gate notes in place of Agent cost.
    app.press("id:wf-step-card-4").unwrap();
    app.wait_for("Notes on Review gate").unwrap();
    assert!(app.screen().matches(GATE_CARD).unwrap());
    assert!(!app.screen().matches(COST_CARD).unwrap());

    // In the Workflow Editor, the panel for agent tasks shows for one; Gate notes keeps to the
    // run view, as its `when` says.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-inspector-edit").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("id:wfe-state-plan").unwrap();
    assert!(!app.screen().matches(COST_CARD).unwrap());
    app.press("id:wfe-state-plan").unwrap();
    app.wait_for("Cost of Read issue & plan").unwrap();
    assert!(app.screen().shows("A step of kind agent_task"));
    app.press("id:wfe-state-fix").unwrap();
    app.wait_for_gone("Cost of Read issue & plan", Duration::from_secs(5))
        .unwrap();
    app.press("id:wfe-state-review").unwrap();
    app.wait_for("id:wfe-field/states/review/invoke/input/prompt")
        .unwrap();
    assert!(!app.screen().matches(GATE_CARD).unwrap());
}

#[test]
fn a_panel_that_fails_shows_its_error_in_its_card_and_the_inspector_carries_on() {
    let (_modules, insights) = with_run_insights();
    insights.state(|s| s.cost_failing = true);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);

    app.wait_for(&format!("{COST_CARD}-error")).unwrap();
    assert!(app.screen().shows("Run Insights couldn't show this view"));
    assert!(app.screen().shows("the billing API is down"));
    assert!(app.screen().matches(&format!("{COST_CARD}-badge")).unwrap());
    // The rest of the inspector and the window carry on.
    assert!(app.screen().shows("Run usage"));
    assert!(app.screen().shows("Cost $0.84"));
    app.wait_for("Deploys for api-gateway").unwrap();

    insights.state(|s| s.cost_failing = false);
    app.press(&format!("{COST_CARD}-retry")).unwrap();
    app.wait_for("Cost of Fix until tests pass").unwrap();
    assert!(!app.screen().matches(&format!("{COST_CARD}-error")).unwrap());
}

#[test]
fn preferences_say_where_a_module_shows_its_views() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    let wait = Duration::from_secs(10);
    // Let Run Insights load before pressing ⌘,: its Coverage tab rebuilds the application menu,
    // and a press that lands mid-rebuild chooses an item that's gone.
    app.wait_for_within("Deploys for api-gateway", wait)
        .unwrap();

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-modules").unwrap();
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-acme-insights", wait)
        .unwrap();
    app.press("id:prefs-module-row-acme-insights").unwrap();
    app.wait_for("id:prefs-module-acme-insights-contributes")
        .unwrap();
    assert!(app.screen().shows("Shown in"));
    assert!(app.screen().shows(
        "Sidebar: Deploys · Run view: Coverage · Step inspector: Agent cost (agent tasks), Gate notes (approval gates)"
    ));
}

// ---- The narrowest places a module shows in (BRUK-248) -----------------------------------------

/// The Review Radar view's title, too long for the sidebar beside the module's badge.
const RADAR_TITLE: &str = "Open pull requests awaiting your review";
/// A key-value list's value, one word: wider than the room a 120-point key column leaves it in the
/// sidebar.
const LAST_DEPLOY: &str = "Succeeded";
/// A monospace value with places to break only at its slashes and dashes.
const BRANCH: &str = "release/2026-12-ledger-sync-for-multi-currency";
/// Cells of a three-column table, too long for their column in the sidebar.
const PR_TITLE: &str = "#4821 Ledger sync for multi-currency invoices";
const PR_AUTHOR: &str = "payments-release-bot";
const TOGGLE_LABEL: &str = "Only show pull requests assigned to me";
const SELECT_LABEL: &str = "Show pull requests from";
/// The option the pop-up menu shows, too long for it in the sidebar.
const TEAM: &str = "Everyone on the payments and billing team";
const PROGRESS_LABEL: &str = "Indexing repository 1,234 / 5,678";
const METRIC_DETAIL: &str = "Across payments-platform and ledger-service";
const BADGE_TEXT: &str = "Needs review from the payments platform team";
const STACK_TEXT: &str = "Synced with GitHub two minutes ago";
const BUTTON_LABEL: &str = "Request review from everyone on the payments team";
/// A line of code with a hash that has no place to break.
const CODE: &str = "git checkout 3f9c2a1b7e4d5c6a8b9f0e1d2c3b4a5f6e7d8c9b";

/// The Review Radar step form's labels.
const STEP_LABELS: [&str; 4] = [
    "Environment",
    "Deploy configuration file",
    "Inference profile",
    "API key",
];
/// What the API key's pop-up shows while no secret is picked, too long for it in the inspector.
const SECRET_PLACEHOLDER: &str = "Choose the Bedrock API key for this deploy";
/// An inference profile's description, too long to sit beside its label in the inspector.
const PROFILE_DESCRIPTION: &str = "Cross-region \u{b7} us-east-1, us-west-2 \u{b7} on demand";
/// A value typed in for the inference profile: an ARN, with no place to break.
const PROFILE_ARN: &str =
    "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/a1b2c3d4e5f6";
/// A path typed in for the deploy configuration, as long as the box.
const CONFIG_PATH: &str = "deploy/environments/production-eu-central-1/bedrock.yaml";
const ENDPOINT: &str = "https://bedrock-runtime.us-east-1.amazonaws.com/model/invoke";
const QUOTA_LINK: &str = "Read about Bedrock quotas for application inference profiles";

struct RadarViews;

impl ViewProvider for RadarViews {
    fn render_view(
        &self,
        _ctx: &ModuleContext,
        _request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        Ok(ViewDocument::new()
            .with_node(
                KeyValueList::new()
                    .with_item(KeyValue::new("Last deploy", LAST_DEPLOY).with_tone(Tone::Success))
                    .with_item(KeyValue::new("Branch", BRANCH).with_monospace(true)),
            )
            .with_node(
                Table::new([
                    TableColumn::new("Pull request"),
                    TableColumn::new("Author"),
                    TableColumn::new("Checks").with_align(ColumnAlign::Trailing),
                ])
                .with_row(TableRow::new([PR_TITLE, PR_AUTHOR, "Passed"])),
            )
            .with_node(Toggle::new("mine", TOGGLE_LABEL, false))
            .with_node(
                Select::new(
                    "team",
                    SELECT_LABEL,
                    [
                        SelectChoice::new("payments", TEAM),
                        SelectChoice::new("everyone", "Everyone"),
                    ],
                )
                .with_selected("payments"),
            )
            .with_node(ProgressBar::new(PROGRESS_LABEL, 1_234, 5_678))
            .with_node(
                Metrics::new().with_item(Metric::new("Open", "12").with_detail(METRIC_DETAIL)),
            )
            .with_node(
                Stack::horizontal()
                    .with_child(Badge::new(BADGE_TEXT).with_tone(Tone::Warning))
                    .with_child(Text::new(STACK_TEXT)),
            )
            .with_node(Button::new("request", BUTTON_LABEL))
            .with_node(CodeBlock::new(CODE).with_language("sh")))
    }

    fn on_view_action(
        &self,
        _ctx: &ModuleContext,
        _action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        Ok(ViewActionOutcome::refresh())
    }
}

/// The Review Radar's *Deploy with Bedrock* step type, whose form has a text box, a path with
/// Choose…, a pop-up that takes a value typed in, a secret picker, a read-only row, a callout with
/// a link and a destructive button.
struct RadarDeploy;

impl WorkflowStepHandler for RadarDeploy {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(
            StepTypeId::from_static("deploy"),
            "Deploy with Bedrock",
            "DB",
        )
        .with_subtitle("Deploys the release through an inference profile")
        .with_input(StepPort::text("environment", STEP_LABELS[0]))
        .with_input(StepPort::text("config", STEP_LABELS[1]))
        .with_input(StepPort::text("profile", STEP_LABELS[2]))
        .with_input(StepPort::text("api_key", STEP_LABELS[3]))
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let profiles = vec![
            SelectChoice::new("sonnet", "Claude Sonnet").with_description(PROFILE_DESCRIPTION),
            SelectChoice::new("haiku", "Claude Haiku"),
        ];
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("deploy", "Deploy")
                .with_item(Field::new("environment", STEP_LABELS[0], FieldKind::text()))
                .with_item(Field::new(
                    "config",
                    STEP_LABELS[1],
                    FieldKind::Path {
                        pick_directory: false,
                    },
                ))
                .with_item(Field::new(
                    "profile",
                    STEP_LABELS[2],
                    FieldKind::Choice {
                        options: profiles,
                        allow_custom: true,
                    },
                ))
                .with_item(Field::new(
                    "api_key",
                    STEP_LABELS[3],
                    FieldKind::SecretPicker {
                        placeholder: Some(SECRET_PLACEHOLDER.to_owned()),
                    },
                ))
                .with_item(InfoRow::new("endpoint", "Endpoint", ENDPOINT).with_monospace(true))
                .with_item(
                    Notice::new("quota", NoticeTone::Info, "Bedrock quotas apply", "")
                        .with_link(Link::new(QUOTA_LINK, "https://example.com/quotas")),
                )
                .with_item(
                    SettingAction::new("forget", "Remove Saved API Key").with_destructive(true),
                ),
        ))
    }

    fn execute(
        &self,
        _ctx: &ModuleContext,
        _request: StepExecRequest,
        _log: &dyn StepLogSink,
        _cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        Ok(StepExecOutcome::succeeded("Deployed"))
    }
}

/// A module whose sidebar section and step form hold text longer than the room they're given.
struct ReviewRadar;

impl Module for ReviewRadar {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.radar"), "Review Radar", "1.0.0")
            .with_view(ViewContribution::new(view("pulls"), RADAR_TITLE))
            .with_sidebar_section(SidebarSectionContribution::new(view("pulls")))
            .with_step_type(StepTypeId::from_static("deploy"))
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(RadarViews))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(RadarDeploy)]
    }
}

/// Puts a Review Radar module beside Bruk's offline built-in modules in the apps this test starts
/// while it holds what this returns.
fn with_review_radar() -> ModulesInPlace {
    let mut modules = factory_store::offline_builtin_modules();
    modules.push(Arc::new(ReviewRadar));
    use_modules(modules)
}

const RADAR_SECTION: &str = "id:module-sidebar-acme-radar-pulls";
const RADAR_VIEW: &str = "id:module-view-acme-radar-pulls";

/// In the sidebar, normal and compact, the Review Radar's long title is cut beside its badge, and
/// each part of its view stays inside the sidebar: the key-value list's values beside their keys,
/// the table's cells cut in their columns, the toggle's and the select's labels wrapping beside
/// their controls, the pop-up's text cut, the progress label, metric, badge, stack and button
/// shrinking to the sidebar, and the code's line whole, to scroll to (BRUK-248).
#[test]
fn a_module_view_stays_inside_the_sidebar_in_its_normal_and_compact_widths() {
    use nsh_core::EllipsizeMode;

    for (compact, width) in [(false, 210.0), (true, 188.0)] {
        let _modules = with_review_radar();
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("demo.db");
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let mut prefs = factory_core::AppPreferences::empty();
        prefs.appearance.compact_sidebar = compact;
        db.save_preferences(&prefs).unwrap();
        drop(db);
        let mut app = start_with_demo_db(db_path);
        // On a run's page, which shows no view of the Review Radar's but its section.
        app.press("id:sidebar-workflow-1-release-prep").unwrap();
        app.wait_for("api-gateway · Run #42").unwrap();
        let in_section = |text: &str| format!("{RADAR_SECTION} >> text:{text}");
        app.wait_for_within(&in_section(BUTTON_LABEL), Duration::from_secs(10))
            .unwrap();
        // Opening the run draws the section's view again: the layout is read once it has landed.
        app.wait_until_idle().unwrap();
        let layout = Layout::of(app.screen());
        let sidebar = "id:sidebar";
        assert_eq!(layout.edges(sidebar).width(), width, "compact: {compact}");
        layout.assert_within_sides(RADAR_SECTION, sidebar);

        // The title is cut with an ellipsis before the module's badge, both inside the header.
        let (header, toggle, title, badge) = (
            format!("{RADAR_SECTION}-header"),
            format!("{RADAR_SECTION}-toggle"),
            format!("{RADAR_SECTION}-title"),
            format!("{RADAR_SECTION}-badge"),
        );
        layout.assert_truncated(&title, EllipsizeMode::Tail);
        layout.assert_inside(&title, &toggle);
        layout.assert_inside(&badge, &header);
        layout.assert_inside(&header, RADAR_SECTION);
        assert!(layout.edges(&toggle).right <= layout.edges(&badge).left);

        // Each part of the view, inside the section.
        let parts = [
            in_section("Last deploy"),
            in_section(LAST_DEPLOY),
            in_section(BRANCH),
            in_section(PR_TITLE),
            in_section(PR_AUTHOR),
            in_section("Passed"),
            in_section(TOGGLE_LABEL),
            format!("{RADAR_VIEW}-action-mine"),
            in_section(SELECT_LABEL),
            format!("{RADAR_VIEW}-action-team"),
            in_section(PROGRESS_LABEL),
            in_section(METRIC_DETAIL),
            in_section(BADGE_TEXT),
            in_section(STACK_TEXT),
            format!("{RADAR_VIEW}-action-request"),
        ];
        for part in &parts {
            layout.assert_inside(part, RADAR_SECTION);
        }

        // A key keeps to one line, and a one-word value fits beside it.
        layout.assert_one_line(&in_section("Last deploy"));
        layout.assert_one_line(&in_section(LAST_DEPLOY));
        assert!(
            layout.edges(&in_section("Last deploy")).right
                <= layout.edges(&in_section(LAST_DEPLOY)).left
        );
        // Long cells are cut in their columns, which don't overlap.
        layout.assert_truncated(&in_section(PR_TITLE), EllipsizeMode::Tail);
        layout.assert_truncated(&in_section(PR_AUTHOR), EllipsizeMode::Tail);
        assert!(
            layout.edges(&in_section(PR_TITLE)).right <= layout.edges(&in_section(PR_AUTHOR)).left
        );
        assert!(
            layout.edges(&in_section(PR_AUTHOR)).right <= layout.edges(&in_section("Passed")).left
        );
        // The toggle's label wraps beside its switch, the select's beside its pop-up, whose text is
        // cut.
        layout.assert_wraps(&in_section(TOGGLE_LABEL));
        assert!(
            layout.edges(&in_section(TOGGLE_LABEL)).right
                <= layout.edges(&format!("{RADAR_VIEW}-action-mine")).left
        );
        let pop_up = format!("{RADAR_VIEW}-action-team");
        layout.assert_truncated(&format!("{pop_up} >> text:{TEAM}"), EllipsizeMode::Tail);
        assert!(layout.edges(&in_section(SELECT_LABEL)).right <= layout.edges(&pop_up).left);
        // The badge's text is cut, and the button's label wraps inside it.
        layout.assert_truncated(&in_section(BADGE_TEXT), EllipsizeMode::Tail);
        layout.assert_wraps(&in_section(BUTTON_LABEL));
        layout.assert_inside(
            &in_section(BUTTON_LABEL),
            &format!("{RADAR_VIEW}-action-request"),
        );
        // The code's line is whole, starting inside the section, to scroll to its end.
        layout.assert_lines_whole(&in_section(CODE));
        assert!(layout.edges(&in_section(CODE)).left >= layout.edges(RADAR_SECTION).left);
    }
}

/// In the Workflow Editor's inspector, a Review Radar step's form puts each control under its
/// label, inside the card: the text box with Save, the path's with Save and Choose…, the pop-up
/// keeping a long inference profile ARN in its field, its options' long descriptions, the
/// secret picker with its long placeholder cut, the read-only row, the callout's link and the
/// destructive button's question (BRUK-248).
#[test]
fn a_module_steps_settings_form_stays_inside_the_workflow_editors_inspector() {
    let wait = Duration::from_secs(10);
    let _modules = with_review_radar();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-inspector-edit").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("id:wfe-state-plan").unwrap();
    app.type_text("id:wfe-new-key", "Deploy").unwrap();
    app.press("id:wfe-add-state").unwrap();
    app.type_text("id:wfe-new-invoke-id", "push").unwrap();
    let palette_card = "id:wfe-add-module/acme.radar/deploy";
    app.wait_for_within(palette_card, wait).unwrap();
    app.press(palette_card).unwrap();
    app.wait_for("id:wfe-module-step-push-environment").unwrap();
    app.type_text(
        "id:wfe-module-step-push-environment",
        "production-eu-central-1",
    )
    .unwrap();
    app.type_text("id:wfe-module-step-push-config", CONFIG_PATH)
        .unwrap();
    app.wait_for("id:wfe-module-step-push-environment-save")
        .unwrap();
    app.wait_for("id:wfe-module-step-push-config-save").unwrap();

    let (inspector, card) = ("id:wfe-inspector", "id:wfe-module-step-push-section-deploy");
    let control = |id: &str| format!("id:wfe-module-step-push-{id}");
    let in_card = |text: &str| format!("{card} >> text:{text}");
    let layout = Layout::of(app.screen());
    layout.assert_within_sides(card, inspector);
    // Each label on one line, its control under it, all inside the card.
    for (label, id) in STEP_LABELS
        .iter()
        .zip(["environment", "config", "profile", "api_key"])
    {
        layout.assert_one_line(&in_card(label));
        layout.assert_inside(&in_card(label), card);
        layout.assert_inside(&control(id), card);
        assert!(
            layout.edges(&in_card(label)).bottom <= layout.edges(&control(id)).top,
            "{label} isn't above its control"
        );
    }
    for id in ["environment-save", "config-save", "config-choose"] {
        layout.assert_inside(&control(id), card);
    }
    assert!(
        layout.edges(&control("environment")).right
            <= layout.edges(&control("environment-save")).left
    );
    assert!(layout.edges(&control("config")).right <= layout.edges(&control("config-save")).left);
    assert!(
        layout.edges(&control("config-save")).right <= layout.edges(&control("config-choose")).left
    );
    // The placeholder belongs to the empty native input.
    assert_eq!(
        app.screen().input_text(&control("api_key")).unwrap(),
        Some("")
    );
    assert!(
        app.screen()
            .matches(&format!("{card} >> role:combobox[API key]"))
            .unwrap()
    );
    // The read-only row's label keeps to one line and its value wraps beside it; the callout's link
    // wraps inside the callout.
    let info = control("info-endpoint");
    layout.assert_inside(&info, card);
    layout.assert_one_line(&format!("{info} >> text:Endpoint"));
    layout.assert_inside(&format!("{info} >> text:{ENDPOINT}"), &info);
    let notice = control("notice-quota");
    layout.assert_inside(&notice, card);
    layout.assert_wraps(&format!("{notice} >> text:{QUOTA_LINK}"));
    layout.assert_inside(&format!("{notice} >> text:{QUOTA_LINK}"), &notice);

    // The pop-up's options: a long description shares the row with its label, inside the card.
    app.press(&control("profile")).unwrap();
    app.wait_for(&control("profile-custom")).unwrap();
    let option = control("profile-option-sonnet");
    let layout = Layout::of(app.screen());
    layout.assert_within_sides(&option, inspector);
    layout.assert_inside(&format!("{option} >> text:Claude Sonnet"), &option);
    layout.assert_inside(&format!("{option} >> text:{PROFILE_DESCRIPTION}"), &option);
    assert!(
        layout
            .edges(&format!("{option} >> text:Claude Sonnet"))
            .right
            <= layout
                .edges(&format!("{option} >> text:{PROFILE_DESCRIPTION}"))
                .left
    );
    layout.assert_inside(&control("profile-custom-use"), card);

    // A long custom value remains accessible inside the narrow field.
    app.press_key("escape").unwrap();
    app.type_text(&control("profile-custom"), PROFILE_ARN)
        .unwrap();
    app.press(&control("profile-custom-use")).unwrap();
    app.wait_until("the custom profile is selected", wait, |screen| {
        screen.input_text(&control("profile")).unwrap() == Some(PROFILE_ARN)
    })
    .unwrap();
    Layout::of(app.screen()).assert_inside(&control("profile"), card);

    // Asking to forget the key leaves the inspector and the draft intact.
    let alert = app.open_alert(&control("action-forget"));
    assert_eq!(alert.title.as_deref(), Some("Remove Saved API Key?"));
    assert_eq!(alert.message.as_deref(), Some("This can't be undone."));
    app.choose_alert("Cancel");
    assert_eq!(
        app.screen().input_text(&control("profile")).unwrap(),
        Some(PROFILE_ARN)
    );
    Layout::of(app.screen()).assert_inside(&control("action-forget"), card);
}

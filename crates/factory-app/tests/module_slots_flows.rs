//! Headless Native Shell UI tests for the places modules put their declarative views in Bruk's
//! window (BRUK-84): a section of the sidebar under Projects for the selected project, a tab of
//! the run view beside Output and Diff, and panels of the step inspector, in the run view and the
//! Workflow Editor, for the kinds of step they name. Each carries its module's badge, and a view
//! that fails shows its error in its own card while the rest of the window carries on.
//!
//! Each app a test starts loads a fake Run Insights module of its own beside Bruk's offline
//! built-in modules, so the tests here run side by side.

mod common;

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use factory_module_api::{
    Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, ViewId,
    commands::When,
    steps::StepKind,
    views::{
        Button, InspectorPanelContribution, RunTabContribution, SidebarSectionContribution, Text,
        ViewAction, ViewActionOutcome, ViewContribution, ViewDocument, ViewProvider, ViewRequest,
    },
};
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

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

fn open_release_prep_run(app: &mut nsh_testing::Headless) {
    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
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
    app.press(&format!("{SECTION}-toggle")).unwrap();
    app.wait_for_gone("Deploys for api-gateway", Duration::from_secs(5))
        .unwrap();
    assert!(app.screen().matches(SECTION).unwrap());
    app.press(&format!("{SECTION}-toggle")).unwrap();
    app.wait_for("Deploys for api-gateway").unwrap();

    // The section stays with the project on other pages.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-inspector-edit").unwrap();
    assert!(app.screen().shows("Deploys for api-gateway"));
}

#[test]
fn a_run_tab_sits_beside_output_and_diff_and_shows_its_view_for_the_selected_step() {
    let (_modules, _insights) = with_run_insights();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("demo.db"));
    open_release_prep_run(&mut app);

    app.wait_for(COVERAGE_TAB).unwrap();
    assert!(app.screen().matches("id:wf-tab-output").unwrap());
    assert!(app.screen().matches("id:wf-tab-diff").unwrap());
    app.press(COVERAGE_TAB).unwrap();
    app.wait_for("Coverage at Fix until tests pass").unwrap();
    assert!(app.screen().matches(COVERAGE_CARD).unwrap());
    assert!(
        app.screen()
            .matches(&format!("{COVERAGE_CARD}-badge"))
            .unwrap()
    );
    // It reads the selected step's output through the workspace service.
    let demo = factory_workflows::WorkflowRunViewData::for_workflow("api-gateway", "Release prep");
    assert!(app.screen().shows(&format!(
        "{} output entries read",
        demo.steps[2].transcript.len()
    )));

    // Selecting another step draws it again, for that step.
    app.press("id:wf-step-card-1").unwrap();
    app.wait_for("Coverage at Gather changes").unwrap();

    // Output (⌘1) leaves the tab; the command palette switches back to it.
    app.press_key("mod+1").unwrap();
    app.wait_for_gone("Coverage at Gather changes", Duration::from_secs(5))
        .unwrap();
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette-input").unwrap();
    app.type_text("id:command-palette-input", "coverage")
        .unwrap();
    app.wait_for("id:palette-tab-acme-insights-coverage")
        .unwrap();
    assert!(app.screen().shows("Switch to Coverage tab"));
    app.press("id:palette-tab-acme-insights-coverage").unwrap();
    app.wait_for("Coverage at Gather changes").unwrap();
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
    app.wait_for("Unsaved changes").unwrap();
    assert!(!app.screen().matches(COST_CARD).unwrap());
    app.press("id:wfe-node-step-read-plan").unwrap();
    app.wait_for("Cost of Read issue & plan").unwrap();
    assert!(app.screen().shows("A step of kind agent_task"));
    app.press("id:wfe-node-step-run-tests").unwrap();
    app.wait_for_gone("Cost of Read issue & plan", Duration::from_secs(5))
        .unwrap();
    app.press("id:wfe-node-step-review-gate").unwrap();
    app.wait_for("Step 4 · Approval gate").unwrap();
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
    assert!(app.screen().shows("Deploys for api-gateway"));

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

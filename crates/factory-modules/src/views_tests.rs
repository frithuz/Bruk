//! Views (BRUK-83) through the host: drawing them, their controls, drawing them again, and what
//! modules read of Bruk's window.

use std::sync::{Arc, Mutex, mpsc};

use factory_module_api::{
    Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, StatusBarItemId,
    ViewId,
    commands::{CommandContext, RunState, SelectedStep, StatusBarItemContribution, View},
    services::{
        DiffSnapshot, ProjectSnapshot, RunSnapshot, StepOutput, StepSnapshot, StepState,
        WorkspaceReadService,
    },
    steps::StepKind,
    views::{
        Button, InspectorPanelContribution, RunTabContribution, SidebarSectionContribution, Text,
        Toggle, ViewAction, ViewActionOutcome, ViewActionValue, ViewContribution, ViewDocument,
        ViewNode, ViewProvider, ViewRequest,
    },
};
use factory_secrets::SecretRedactor;

use crate::{HostError, MemorySettings, ModuleHost, ModuleHostConfig, ViewRefreshSink, lock};

const SECRET: &str = "sk-live-VIEW-0123456789";

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Draw,
    Leak,
    Invalid,
    Fail,
    Panic,
    Hold,
}

struct Panel {
    behaviour: Mutex<Behaviour>,
    on: Mutex<bool>,
    actions: Mutex<Vec<ViewAction>>,
    renders: Mutex<u32>,
    hold: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl Panel {
    fn new() -> Self {
        Self {
            behaviour: Mutex::new(Behaviour::Draw),
            on: Mutex::new(false),
            actions: Mutex::default(),
            renders: Mutex::new(0),
            hold: Mutex::new(None),
        }
    }

    fn behave(&self, behaviour: Behaviour) {
        *lock(&self.behaviour) = behaviour;
    }

    fn document(&self) -> ViewDocument {
        ViewDocument::new()
            .with_node(Text::new("Deploys"))
            .with_node(Toggle::new("watch", "Watch", *lock(&self.on)))
            .with_node(Button::new("sync", "Sync"))
    }
}

impl ViewProvider for Panel {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        *lock(&self.renders) += 1;
        match *lock(&self.behaviour) {
            Behaviour::Draw => {
                let project = ctx
                    .workspace()
                    .selected_project()
                    .ok()
                    .flatten()
                    .map_or_else(|| "none".to_owned(), |project| project.name);
                let mut document = self.document().with_node(Text::new(format!(
                    "{} on {} for {project}",
                    request.view,
                    request.context.view.as_str()
                )));
                if let Some(step) = &request.context.step {
                    document = document.with_node(Text::new(format!("step {}", step.name)));
                }
                Ok(document)
            }
            Behaviour::Leak => Ok(self
                .document()
                .with_node(Text::new(format!("token {SECRET}")))),
            Behaviour::Invalid => Ok(ViewDocument::new()
                .with_node(Button::new("go", "Go"))
                .with_node(Button::new("go", "Go"))),
            Behaviour::Fail => Err(ModuleError::other(format!(
                "the deploy API refused {SECRET}"
            ))),
            Behaviour::Panic => panic!("the panel broke"),
            Behaviour::Hold => {
                if let Some((started, release)) = lock(&self.hold).take() {
                    started.send(()).unwrap();
                    release.recv().unwrap();
                }
                Ok(self.document())
            }
        }
    }

    fn on_view_action(
        &self,
        _ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        lock(&self.actions).push(action.clone());
        match action.value {
            ViewActionValue::Toggle { on } => {
                *lock(&self.on) = on;
                Ok(ViewActionOutcome::refresh().with_message(format!("Watching with {SECRET}")))
            }
            _ => Ok(ViewActionOutcome::render(
                ViewDocument::new().with_node(Text::new("Synced")),
            )),
        }
    }
}

struct DeployModule {
    id: &'static str,
    panel: Option<Arc<Panel>>,
    views: bool,
    capabilities: Vec<Capability>,
    ctx: Mutex<Option<ModuleContext>>,
}

impl DeployModule {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            panel: Some(Arc::new(Panel::new())),
            views: true,
            capabilities: vec![Capability::WorkspaceRead],
            ctx: Mutex::new(None),
        }
    }

    fn panel(&self) -> Arc<Panel> {
        Arc::clone(self.panel.as_ref().unwrap())
    }

    fn ctx(&self) -> ModuleContext {
        lock(&self.ctx).clone().unwrap()
    }
}

fn status() -> ViewId {
    ViewId::from_static("status")
}

impl Module for DeployModule {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest =
            ModuleManifest::new(ModuleId::new(self.id).unwrap(), "Deploy Watch", "1");
        for capability in &self.capabilities {
            manifest = manifest.with_capability(capability.clone());
        }
        if !self.views {
            return manifest;
        }
        manifest
            .with_view(ViewContribution::new(status(), "Deploys"))
            .with_statusbar_item(
                StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys")
                    .with_view(status()),
            )
            .with_sidebar_section(SidebarSectionContribution::new(status()))
            .with_run_tab(RunTabContribution::new(status()))
            .with_inspector_panel(
                InspectorPanelContribution::new(status()).with_step_kind(StepKind::AgentTask),
            )
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        *lock(&self.ctx) = Some(ctx.clone());
        Ok(())
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        self.panel
            .as_ref()
            .map(|panel| Arc::clone(panel) as Arc<dyn ViewProvider>)
    }
}

fn host(modules: Vec<Arc<dyn Module>>) -> (tempfile::TempDir, ModuleHost) {
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_settings(Arc::new(MemorySettings::new())),
        modules,
    );
    (home, host)
}

fn request() -> ViewRequest {
    ViewRequest::new(status(), CommandContext::new(View::Dashboard))
}

fn texts(document: &ViewDocument) -> Vec<String> {
    document
        .nodes
        .iter()
        .filter_map(|node| match node {
            ViewNode::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

fn redact_secret(host: &ModuleHost) {
    host.set_app_redactor(Some(Arc::new(SecretRedactor::from_raw_pairs([(
        "DEPLOY_TOKEN".to_owned(),
        SECRET.to_owned(),
    )]))));
}

#[test]
fn views_come_from_the_modules_that_are_on() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let (_home, host) = host(vec![deploys]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());

    let views = host.views();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].module_id, "acme.deploy");
    assert_eq!(views[0].module_name, "Deploy Watch");
    assert_eq!(views[0].view("status").unwrap().title, "Deploys");
    assert_eq!(host.chrome()[0].view("status").unwrap().title, "Deploys");
    assert_eq!(
        host.chrome()[0].statusbar_items[0].view.as_ref(),
        Some(&status())
    );
    // And the places it puts them.
    assert_eq!(views[0].sidebar_sections[0].view, status());
    assert_eq!(views[0].run_tabs[0].view, status());
    assert_eq!(
        views[0].inspector_panels[0].step_kinds,
        [StepKind::AgentTask]
    );

    host.set_module_enabled("acme.deploy", false).unwrap();
    assert!(host.views().is_empty());
    assert!(matches!(
        host.render_view("acme.deploy", request()),
        Err(HostError::ModuleOff { module }) if module == "Deploy Watch"
    ));
    host.set_module_enabled("acme.deploy", true).unwrap();
    assert_eq!(host.views().len(), 1);
}

#[test]
fn a_view_drawn_for_a_step_learns_which_step_it_is() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let (_home, host) = host(vec![deploys]);
    let context = CommandContext::new(View::WorkflowEditor)
        .with_step(SelectedStep::new("implement", "Implement").with_kind(StepKind::AgentTask));
    let document = host
        .render_view("acme.deploy", ViewRequest::new(status(), context))
        .unwrap();
    assert_eq!(
        texts(&document),
        [
            "Deploys",
            "status on workflow_editor for none",
            "step Implement"
        ]
    );
}

#[test]
fn a_module_must_return_a_view_provider_exactly_when_it_lists_views() {
    let mut missing = DeployModule::new("acme.missing");
    missing.panel = None;
    let mut stray = DeployModule::new("acme.stray");
    stray.views = false;
    let (_home, host) = host(vec![Arc::new(missing), Arc::new(stray)]);
    let failures: Vec<String> = host
        .failures()
        .iter()
        .map(|failure| failure.error.to_string())
        .collect();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(
        failures[0]
            .contains("module `acme.missing` lists views but doesn't return a view provider"),
        "{failures:?}"
    );
    assert!(
        failures[1].contains(
            "module `acme.stray` returns a view provider, but its manifest lists no views"
        ),
        "{failures:?}"
    );
    assert!(host.views().is_empty());
}

#[test]
fn views_are_drawn_checked_and_without_secrets() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let panel = deploys.panel();
    let (_home, host) = host(vec![deploys]);
    redact_secret(&host);

    let document = host.render_view("acme.deploy", request()).unwrap();
    assert_eq!(
        texts(&document),
        ["Deploys", "status on dashboard for none"]
    );

    panel.behave(Behaviour::Leak);
    let document = host.render_view("acme.deploy", request()).unwrap();
    let said = texts(&document).join(" ");
    assert!(!said.contains(SECRET), "{said}");
    assert!(said.contains("token "), "{said}");

    panel.behave(Behaviour::Invalid);
    let err = host.render_view("acme.deploy", request()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "the view `acme.deploy/status` isn't one Bruk can draw: nodes[1] (a button) uses the action id `go`, as another control of the view does"
    );

    panel.behave(Behaviour::Fail);
    let err = host.render_view("acme.deploy", request()).unwrap_err();
    assert!(
        err.to_string().starts_with("the deploy API refused"),
        "{err}"
    );
    assert!(!err.to_string().contains(SECRET), "{err}");

    panel.behave(Behaviour::Panic);
    let err = host.render_view("acme.deploy", request()).unwrap_err();
    assert_eq!(err.to_string(), "the module panicked while drawing a view");

    assert!(matches!(
        host.render_view(
            "acme.deploy",
            ViewRequest::new(ViewId::from_static("history"), CommandContext::default())
        ),
        Err(HostError::UnknownView(view)) if view == "acme.deploy/history"
    ));
    assert!(matches!(
        host.render_view("acme.nowhere", request()),
        Err(HostError::UnknownModule(module)) if module == "acme.nowhere"
    ));
}

#[test]
fn controls_reach_the_module_only_when_the_view_people_saw_has_them() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let panel = deploys.panel();
    let (_home, host) = host(vec![deploys]);
    redact_secret(&host);
    let shown = host.render_view("acme.deploy", request()).unwrap();

    // The module returns no document: the host asks for the view again.
    let renders = *lock(&panel.renders);
    let outcome = host
        .view_action(
            "acme.deploy",
            &shown,
            ViewAction::new(
                status(),
                "watch",
                ViewActionValue::Toggle { on: true },
                CommandContext::new(View::Inbox),
            ),
        )
        .unwrap();
    assert_eq!(*lock(&panel.renders), renders + 1);
    let message = outcome.message.unwrap();
    assert!(message.starts_with("Watching with "), "{message}");
    assert!(!message.contains(SECRET), "{message}");
    let document = outcome.document.unwrap();
    assert!(matches!(
        document.control("watch"),
        Some(factory_module_api::views::Control::Toggle(toggle)) if toggle.on
    ));
    assert_eq!(texts(&document)[1], "status on inbox for none");

    // It returns one: that is what shows.
    let outcome = host
        .view_action(
            "acme.deploy",
            &shown,
            ViewAction::new(
                status(),
                "sync",
                ViewActionValue::Press,
                CommandContext::default(),
            ),
        )
        .unwrap();
    assert_eq!(texts(&outcome.document.unwrap()), ["Synced"]);

    // A control the view didn't show, or a value that doesn't fit it, never reaches the module.
    let before = lock(&panel.actions).len();
    let err = host
        .view_action(
            "acme.deploy",
            &shown,
            ViewAction::new(
                status(),
                "deploy",
                ViewActionValue::Press,
                CommandContext::default(),
            ),
        )
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "action `deploy` names no control the view shows"
    );
    assert!(matches!(
        host.view_action(
            "acme.deploy",
            &shown,
            ViewAction::new(
                status(),
                "sync",
                ViewActionValue::Toggle { on: true },
                CommandContext::default()
            ),
        ),
        Err(HostError::InvalidViewAction(_))
    ));
    assert_eq!(lock(&panel.actions).len(), before);
}

struct Sink(Mutex<Vec<(String, String)>>);

impl ViewRefreshSink for Sink {
    fn refresh_view(&self, module: &ModuleId, view: &ViewId) {
        lock(&self.0).push((module.to_string(), view.to_string()));
    }
}

#[test]
fn a_module_asks_the_window_to_draw_its_view_again() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let (_home, host) = host(vec![Arc::clone(&deploys) as Arc<dyn Module>]);
    let ctx = deploys.ctx();

    // No window yet: the request goes nowhere, and that's fine.
    ctx.ui_refresh().refresh_view(&status()).unwrap();

    let sink = Arc::new(Sink(Mutex::default()));
    host.set_view_refresh_sink(Some(sink.clone()));
    std::thread::spawn(move || ctx.ui_refresh().refresh_view(&status()))
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(
        *lock(&sink.0),
        [("acme.deploy".to_owned(), "status".to_owned())]
    );

    let err = deploys
        .ctx()
        .ui_refresh()
        .refresh_view(&ViewId::from_static("history"))
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "module `acme.deploy` lists no view `history`"
    );
    assert_eq!(lock(&sink.0).len(), 1);
}

struct Window;

impl WorkspaceReadService for Window {
    fn selected_project(&self) -> Result<Option<ProjectSnapshot>, ModuleError> {
        Ok(Some(
            ProjectSnapshot::new(7, "api-gateway", "/tmp/api")
                .with_description(format!("uses {SECRET}")),
        ))
    }

    fn active_run(&self) -> Result<Option<RunSnapshot>, ModuleError> {
        Ok(Some(
            RunSnapshot::new("api-gateway", "Release prep", 42, RunState::Running)
                .with_step(StepSnapshot::new(1, "Plan", StepState::Done)),
        ))
    }

    fn selected_step(&self) -> Result<Option<StepSnapshot>, ModuleError> {
        Ok(Some(StepSnapshot::new(1, "Plan", StepState::Done)))
    }

    fn step_output(&self, step: usize) -> Result<Option<StepOutput>, ModuleError> {
        Ok(Some(StepOutput::new(step)))
    }

    fn run_diff(&self) -> Result<Option<DiffSnapshot>, ModuleError> {
        Ok(Some(DiffSnapshot::new()))
    }
}

#[test]
fn modules_read_what_the_window_shows_only_with_their_capability() {
    let reader = Arc::new(DeployModule::new("acme.reader"));
    let mut nosy = DeployModule::new("acme.nosy");
    nosy.capabilities.clear();
    let nosy = Arc::new(nosy);
    let (_home, host) = host(vec![
        Arc::clone(&reader) as Arc<dyn Module>,
        Arc::clone(&nosy) as Arc<dyn Module>,
    ]);
    redact_secret(&host);

    // No window: nothing is selected.
    assert_eq!(reader.ctx().workspace().selected_project().unwrap(), None);
    assert_eq!(reader.ctx().workspace().active_run().unwrap(), None);

    host.set_workspace(Some(Arc::new(Window)));
    let project = reader
        .ctx()
        .workspace()
        .selected_project()
        .unwrap()
        .unwrap();
    assert_eq!(project.name, "api-gateway");
    assert!(
        !project.description.contains(SECRET),
        "{}",
        project.description
    );
    assert_eq!(
        reader
            .ctx()
            .workspace()
            .active_run()
            .unwrap()
            .unwrap()
            .run_number,
        42
    );
    assert_eq!(
        reader
            .ctx()
            .workspace()
            .selected_step()
            .unwrap()
            .unwrap()
            .title,
        "Plan"
    );
    assert_eq!(
        reader
            .ctx()
            .workspace()
            .step_output(1)
            .unwrap()
            .unwrap()
            .step,
        1
    );
    assert!(reader.ctx().workspace().run_diff().unwrap().is_some());

    // A view drawn with it.
    let document = host.render_view("acme.reader", request()).unwrap();
    assert_eq!(texts(&document)[1], "status on dashboard for api-gateway");

    let err = nosy.ctx().workspace().active_run().unwrap_err();
    assert_eq!(
        err.to_string(),
        "module `acme.nosy` can't do this without the `workspace_read` capability"
    );
    let document = host.render_view("acme.nosy", request()).unwrap();
    assert_eq!(texts(&document)[1], "status on dashboard for none");
}

#[test]
fn a_module_drawing_a_view_cannot_be_turned_off_under_it() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let panel = deploys.panel();
    let (_home, host) = host(vec![deploys]);
    let host = Arc::new(host);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *lock(&panel.hold) = Some((started_tx, release_rx));
    panel.behave(Behaviour::Hold);

    let drawing = {
        let host = Arc::clone(&host);
        std::thread::spawn(move || host.render_view("acme.deploy", request()))
    };
    started_rx.recv().unwrap();
    assert!(matches!(
        host.set_module_enabled("acme.deploy", false),
        Err(HostError::ModuleBusy { .. })
    ));
    release_tx.send(()).unwrap();
    drawing.join().unwrap().unwrap();
    host.set_module_enabled("acme.deploy", false).unwrap();
}

#[test]
fn pending_view_jobs_hold_the_original_provider_and_stop_at_shutdown() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let panel = deploys.panel();
    let (_home, host) = host(vec![deploys]);
    let host = Arc::new(host);
    let job = host.prepare_render_view("acme.deploy", request()).unwrap();
    assert!(matches!(
        host.set_module_enabled("acme.deploy", false),
        Err(HostError::ModuleBusy { .. })
    ));
    assert_eq!(*lock(&panel.renders), 0);
    let shown = job().unwrap();
    let prepare = || {
        host.prepare_view_action(
            "acme.deploy",
            shown.clone(),
            ViewAction::new(
                status(),
                "watch",
                ViewActionValue::Toggle { on: true },
                CommandContext::default(),
            ),
        )
        .unwrap()
    };
    let click = prepare();
    assert!(matches!(
        host.set_module_enabled("acme.deploy", false),
        Err(HostError::ModuleBusy { .. })
    ));
    assert!(lock(&panel.actions).is_empty());
    assert!(click().unwrap().document.is_some());
    assert_eq!(*lock(&panel.renders), 2);
    drop(prepare());
    host.set_module_enabled("acme.deploy", false).unwrap();
    host.set_module_enabled("acme.deploy", true).unwrap();
    let obsolete = prepare();
    let repaint = host.prepare_render_view("acme.deploy", request()).unwrap();
    host.shutdown();
    assert!(matches!(obsolete(), Err(HostError::ShutDown)));
    assert!(matches!(repaint(), Err(HostError::ShutDown)));
    assert_eq!(lock(&panel.actions).len(), 1);
    assert_eq!(*lock(&panel.renders), 2);
}

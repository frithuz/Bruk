//! A module with a view (BRUK-83), written against the public API the way a module crate would
//! write it and tested with the test host: it draws what Bruk's window shows (the selected
//! project, the open run, its selected step, that step's output and the run's changes), handles
//! its controls, and asks Bruk to draw it again when its state changes in the background.

use std::sync::{Arc, Mutex};

use factory_module_api::{
    Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, StatusBarItemId,
    ViewId,
    commands::{CommandContext, ProjectRef, RunState, StatusBarItemContribution, View},
    services::{
        DiffFile, DiffSnapshot, ProjectSnapshot, RunSnapshot, StepOutput, StepOutputEntry,
        StepSnapshot, StepState,
    },
    settings::SelectChoice,
    testing::TestHost,
    views::{
        Badge, Button, ButtonStyle, Callout, KeyValue, KeyValueList, Metric, Metrics, Select,
        Table, TableColumn, TableRow, Text, TextStyle, Toggle, Tone, ViewAction, ViewActionOutcome,
        ViewActionValue, ViewContribution, ViewDocument, ViewNode, ViewProvider, ViewRequest,
    },
};

fn view_id() -> ViewId {
    ViewId::from_static("coverage")
}

#[derive(Default)]
struct State {
    watching: bool,
    threshold: String,
    synced: u32,
}

/// Shows the coverage of the open run's changes in a status bar popover.
#[derive(Default)]
struct CoverageWatch {
    state: Arc<Mutex<State>>,
    ctx: Arc<Mutex<Option<ModuleContext>>>,
}

impl Module for CoverageWatch {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("acme.coverage"),
            "Coverage Watch",
            "1.0.0",
        )
        .with_capability(Capability::WorkspaceRead)
        .with_view(
            ViewContribution::new(view_id(), "Coverage")
                .with_description("What the open run's changes cover"),
        )
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("coverage"), "Coverage")
                .with_view(view_id()),
        )
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        *self.ctx.lock().unwrap() = Some(ctx.clone());
        Ok(())
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(CoverageView {
            state: Arc::clone(&self.state),
        }))
    }
}

impl CoverageWatch {
    /// What a background poll would do when it finds new numbers.
    fn poll_finished(&self) -> Result<(), ModuleError> {
        self.state.lock().unwrap().synced += 1;
        let ctx = self.ctx.lock().unwrap().clone().expect("initialised");
        ctx.ui_refresh().refresh_view(&view_id())
    }
}

struct CoverageView {
    state: Arc<Mutex<State>>,
}

impl ViewProvider for CoverageView {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        assert_eq!(request.view, view_id());
        let state = self.state.lock().unwrap();
        let workspace = ctx.workspace();
        let mut document =
            ViewDocument::new().with_node(Text::new("Coverage").with_style(TextStyle::Heading));
        let Some(project) = workspace.selected_project()? else {
            return Ok(document.with_node(Callout::new(Tone::Info, "Select a project")));
        };
        document = document.with_node(
            KeyValueList::new()
                .with_item(KeyValue::new("Project", project.name))
                .with_item(KeyValue::new("Branch", project.default_branch).with_monospace(true)),
        );
        if let Some(run) = workspace.active_run()? {
            let diff = workspace.run_diff()?.unwrap_or_default();
            let mut table = Table::new([TableColumn::new("File"), TableColumn::new("Added")])
                .with_empty_text("No files changed");
            for file in &diff.files {
                table = table.with_row(TableRow::new([
                    file.path.clone(),
                    file.additions.to_string(),
                ]));
            }
            document = document
                .with_node(
                    Badge::new(format!("{} · Run #{}", run.workflow_name, run.run_number))
                        .with_tone(if run.state == RunState::Failed {
                            Tone::Error
                        } else {
                            Tone::Success
                        }),
                )
                .with_node(
                    Metrics::new().with_item(Metric::new("Files", diff.files.len().to_string())),
                )
                .with_node(table);
            if let Some(step) = workspace.selected_step()? {
                let said = workspace
                    .step_output(step.number)?
                    .map(|output| output.entries.len())
                    .unwrap_or(0);
                document = document.with_node(Text::new(format!(
                    "Step {}: {} ({said} entries)",
                    step.number, step.title
                )));
            }
        }
        Ok(document
            .with_node(ViewNode::Divider)
            .with_node(Toggle::new("watch", "Watch this project", state.watching))
            .with_node(
                Select::new(
                    "threshold",
                    "Fail under",
                    [
                        SelectChoice::new("80", "80%"),
                        SelectChoice::new("90", "90%"),
                    ],
                )
                .with_selected(state.threshold.clone()),
            )
            .with_node(Button::new("sync", "Sync Now").with_style(ButtonStyle::Primary))
            .with_node(
                Text::new(format!("Synced {} times", state.synced)).with_style(TextStyle::Caption),
            ))
    }

    fn on_view_action(
        &self,
        ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        match (action.action_id.as_str(), action.value) {
            ("watch", ViewActionValue::Toggle { on }) => {
                self.state.lock().unwrap().watching = on;
                // Bruk asks for the view again.
                Ok(ViewActionOutcome::refresh())
            }
            ("threshold", ViewActionValue::Select { value }) => {
                self.state.lock().unwrap().threshold = value;
                Ok(ViewActionOutcome::refresh().with_message("Threshold saved."))
            }
            ("sync", ViewActionValue::Press) => {
                self.state.lock().unwrap().synced += 1;
                let request = ViewRequest::new(action.view_id, action.context);
                Ok(ViewActionOutcome::render(self.render_view(ctx, &request)?)
                    .with_message("Synced."))
            }
            (other, _) => Err(ModuleError::unsupported(format!("the action `{other}`"))),
        }
    }
}

fn module() -> CoverageWatch {
    CoverageWatch {
        state: Arc::new(Mutex::new(State {
            watching: false,
            threshold: "80".into(),
            synced: 0,
        })),
        ctx: Arc::default(),
    }
}

fn context() -> CommandContext {
    CommandContext::new(View::WorkflowRun)
        .with_projects(true)
        .with_project(ProjectRef::new(7, "api-gateway"))
        .with_run_state(RunState::Running)
}

fn texts(nodes: &[ViewNode]) -> Vec<String> {
    let mut out = Vec::new();
    for node in nodes {
        match node {
            ViewNode::Text(text) => out.push(text.text.clone()),
            ViewNode::Badge(badge) => out.push(badge.text.clone()),
            ViewNode::Callout(callout) => out.push(callout.title.clone()),
            ViewNode::KeyValueList(list) => {
                out.extend(
                    list.items
                        .iter()
                        .map(|item| format!("{}: {}", item.key, item.value)),
                );
            }
            ViewNode::Metrics(metrics) => {
                out.extend(
                    metrics
                        .items
                        .iter()
                        .map(|m| format!("{} {}", m.label, m.value)),
                );
            }
            ViewNode::Table(table) => {
                out.extend(table.rows.iter().map(|row| row.cells.join(" ")));
            }
            ViewNode::Stack(stack) => out.extend(texts(&stack.children)),
            _ => {}
        }
    }
    out
}

fn open_run(host: &TestHost) {
    let workspace = host.workspace();
    workspace.set_project(Some(
        ProjectSnapshot::new(7, "api-gateway", "/tmp/api-gateway").with_default_branch("main"),
    ));
    workspace.set_run(Some(
        RunSnapshot::new("api-gateway", "Release prep", 42, RunState::Running)
            .with_branch("bruk/release-prep")
            .with_current_step(2)
            .with_step(StepSnapshot::new(1, "Plan", StepState::Done))
            .with_step(
                StepSnapshot::new(2, "Implement", StepState::Running)
                    .with_agent("implementer")
                    .with_provider("Claude"),
            ),
    ));
    workspace.set_step_output(
        StepOutput::new(2)
            .with_entry(StepOutputEntry::AgentMessage {
                text: "Changing the router.".into(),
            })
            .with_entry(StepOutputEntry::Steering {
                message: "Keep the old route.".into(),
            }),
    );
    workspace.set_diff(Some(
        DiffSnapshot::new()
            .with_file(
                DiffFile::new("src/router.rs", 12, 3)
                    .with_patch("@@ -1,3 +1,12 @@\n+fn route() {}"),
            )
            .with_file(DiffFile::new("src/lib.rs", 1, 0)),
    ));
}

#[test]
fn a_view_draws_what_the_window_shows() {
    let dir = tempfile::tempdir().unwrap();
    let module = module();
    let host = TestHost::for_module(&module, dir.path());
    host.load(&module).unwrap();
    let provider = host.view_provider(&module).unwrap().unwrap();

    // Nothing selected yet.
    let empty = host
        .render_view(provider.as_ref(), view_id(), context())
        .unwrap();
    assert_eq!(texts(&empty.nodes), ["Coverage", "Select a project"]);

    open_run(&host);
    let document = host
        .render_view(provider.as_ref(), view_id(), context())
        .unwrap();
    assert_eq!(
        texts(&document.nodes),
        [
            "Coverage",
            "Project: api-gateway",
            "Branch: main",
            "Release prep · Run #42",
            "Files 2",
            "src/router.rs 12",
            "src/lib.rs 1",
            "Step 2: Implement (2 entries)",
            "Synced 0 times",
        ]
    );
    assert!(host.workspace().read_count() >= 5);

    // Another step selected in the run view.
    host.workspace().select_step(Some(1));
    let document = host
        .render_view(provider.as_ref(), view_id(), context())
        .unwrap();
    assert!(texts(&document.nodes).contains(&"Step 1: Plan (0 entries)".to_owned()));
}

#[test]
fn controls_call_the_module_and_bruk_shows_what_it_draws_next() {
    let dir = tempfile::tempdir().unwrap();
    let module = module();
    let host = TestHost::for_module(&module, dir.path());
    host.load(&module).unwrap();
    open_run(&host);
    let provider = host.view_provider(&module).unwrap().unwrap();
    let shown = host
        .render_view(provider.as_ref(), view_id(), context())
        .unwrap();

    let toggle = ViewAction::new(
        view_id(),
        "watch",
        ViewActionValue::Toggle { on: true },
        context(),
    );
    let outcome = host.view_action(provider.as_ref(), &shown, toggle).unwrap();
    let shown = outcome.document.unwrap();
    assert!(matches!(
        shown.control("watch"),
        Some(factory_module_api::views::Control::Toggle(toggle)) if toggle.on
    ));

    let choose = ViewAction::new(
        view_id(),
        "threshold",
        ViewActionValue::Select { value: "90".into() },
        context(),
    );
    let outcome = host.view_action(provider.as_ref(), &shown, choose).unwrap();
    assert_eq!(outcome.message.as_deref(), Some("Threshold saved."));
    let shown = outcome.document.unwrap();
    assert!(matches!(
        shown.control("threshold"),
        Some(factory_module_api::views::Control::Select(select))
            if select.selected_option().map(|o| o.label.as_str()) == Some("90%")
    ));

    let press = ViewAction::new(view_id(), "sync", ViewActionValue::Press, context());
    let outcome = host.view_action(provider.as_ref(), &shown, press).unwrap();
    assert_eq!(outcome.message.as_deref(), Some("Synced."));
    assert!(texts(&outcome.document.unwrap().nodes).contains(&"Synced 1 times".to_owned()));

    // Only what the view shows can be used.
    let stale = ViewAction::new(view_id(), "deploy", ViewActionValue::Press, context());
    let err = host
        .view_action(provider.as_ref(), &shown, stale)
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "action `deploy` names no control the view shows"
    );
    let wrong = ViewAction::new(
        view_id(),
        "threshold",
        ViewActionValue::Select {
            value: "100".into(),
        },
        context(),
    );
    assert!(host.view_action(provider.as_ref(), &shown, wrong).is_err());
}

#[test]
fn a_module_asks_bruk_to_draw_its_view_again() {
    let dir = tempfile::tempdir().unwrap();
    let module = module();
    let host = TestHost::for_module(&module, dir.path());
    host.load(&module).unwrap();

    let poller = {
        let module = CoverageWatch {
            state: Arc::clone(&module.state),
            ctx: Arc::clone(&module.ctx),
        };
        std::thread::spawn(move || module.poll_finished())
    };
    poller.join().unwrap().unwrap();
    assert_eq!(host.ui_refresh().take(), [view_id()]);

    // A view the manifest doesn't list can't be drawn again.
    let ctx = host.context();
    let err = ctx
        .ui_refresh()
        .refresh_view(&ViewId::from_static("history"))
        .unwrap_err();
    assert_eq!(err.to_string(), "the module lists no view `history`");
    assert!(host.ui_refresh().refreshed().is_empty());
}

#[test]
fn reading_the_workspace_needs_its_capability() {
    struct Nosy;
    impl Module for Nosy {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.nosy"), "Nosy", "1")
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let host = TestHost::for_module(&Nosy, dir.path());
    open_run(&host);
    let ctx = host.context();
    let err = ctx.workspace().active_run().unwrap_err();
    assert_eq!(
        err.to_string(),
        "module `acme.nosy` can't do this without the `workspace_read` capability"
    );
    assert!(ctx.workspace().selected_project().is_err());
    assert!(ctx.workspace().run_diff().is_err());
    assert_eq!(host.workspace().read_count(), 0);
}

#[test]
fn listed_views_have_to_come_with_a_provider_and_documents_have_to_be_valid() {
    struct Forgetful;
    impl Module for Forgetful {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.forgetful"), "Forgetful", "1")
                .with_view(ViewContribution::new(view_id(), "Coverage"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let host = TestHost::for_module(&Forgetful, dir.path());
    let Err(err) = host.load(&Forgetful) else {
        panic!("a module without its view provider loaded");
    };
    assert!(
        err.to_string()
            .contains("lists views but doesn't return a view provider"),
        "{err}"
    );

    struct Sloppy;
    impl ViewProvider for Sloppy {
        fn render_view(
            &self,
            _ctx: &ModuleContext,
            _request: &ViewRequest,
        ) -> Result<ViewDocument, ModuleError> {
            Ok(ViewDocument::new()
                .with_node(Button::new("go", "Go"))
                .with_node(Button::new("go", "Go again")))
        }
    }
    impl Module for Sloppy {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.sloppy"), "Sloppy", "1")
        }
        fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
            Some(Arc::new(Sloppy))
        }
    }
    let host = TestHost::for_module(&Sloppy, dir.path());
    let Err(err) = host.load(&Sloppy) else {
        panic!("a view provider without views loaded");
    };
    assert!(
        err.to_string()
            .contains("returns a view provider, but its manifest lists no views"),
        "{err}"
    );
    let err = host.render_view(&Sloppy, view_id(), context()).unwrap_err();
    assert_eq!(
        err.to_string(),
        "the view `coverage` isn't one Bruk can draw: nodes[1] (a button) uses the action id `go`, as another control of the view does"
    );
}

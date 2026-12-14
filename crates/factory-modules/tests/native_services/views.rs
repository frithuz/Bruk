//! Exercise the window's view calls and nested workspace reads over real SDK stdio.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use factory_module_api::{
    Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, StatusBarItemId,
    ViewId,
    commands::{
        CommandContext, ProjectRef, RunState, SelectedStep, StatusBarItemContribution, View, When,
    },
    services::{
        DiffFile, DiffSnapshot, ProjectSnapshot, RunSnapshot, StepLane, StepOutput,
        StepOutputEntry, StepSnapshot, StepState,
    },
    settings::SelectChoice,
    steps::StepKind,
    testing::MemoryWorkspace,
    views::{
        Button, Control, InspectorPanelContribution, MAX_VIEW_TEXT_LEN, RunTabContribution, Select,
        SidebarSectionContribution, Stack, Text, Toggle, ViewAction, ViewActionOutcome,
        ViewActionValue, ViewContribution, ViewDocument, ViewProvider, ViewRequest,
    },
};
use factory_modules::{HostError, ModuleHost, ModuleHostConfig, ModuleViews};
use factory_secrets::SecretRedactor;

use super::{OWNED, Window, assert_redacted, install, start_peer};

const ID: &str = "acme.views";

pub(super) struct Probe;

impl Module for Probe {
    fn manifest(&self) -> ModuleManifest {
        let project = ViewId::from_static("project");
        let run = ViewId::from_static("run");
        let step = ViewId::from_static("step");
        let status = ViewId::from_static("status");
        ModuleManifest::new(ModuleId::from_static(ID), "Checks", "1")
            .with_capability(Capability::WorkspaceRead)
            .with_view(ViewContribution::new(project.clone(), "Project"))
            .with_view(ViewContribution::new(run.clone(), "Run"))
            .with_view(ViewContribution::new(step.clone(), "Step"))
            .with_view(ViewContribution::new(status.clone(), "Status"))
            .with_sidebar_section(
                SidebarSectionContribution::new(project).with_when(When::has_selected_project()),
            )
            .with_run_tab(RunTabContribution::new(run).with_when(When::has_run()))
            .with_inspector_panel(
                InspectorPanelContribution::new(step).with_step_kind(StepKind::AgentTask),
            )
            .with_statusbar_item(
                StatusBarItemContribution::new(StatusBarItemId::from_static("checks"), "Checks")
                    .with_view(status),
            )
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(Panel::default()))
    }
}

#[derive(Default)]
struct Panel {
    watching: AtomicBool,
    attempts: AtomicUsize,
}

fn controls(watching: bool, selected: &str) -> ViewDocument {
    let mut stack = Stack::vertical()
        .with_child(Toggle::new("watch", "Watch", watching))
        .with_child(Button::new("stop", "Stop").with_disabled(!watching))
        .with_child(
            Select::new(
                "filter",
                "Show",
                [
                    SelectChoice::new("all", "All"),
                    SelectChoice::new("failed", "Failed"),
                ],
            )
            .with_selected(selected),
        );
    if !watching {
        stack = stack.with_child(Button::new("sync", "Sync"));
    }
    ViewDocument::new().with_node(stack)
}

impl ViewProvider for Panel {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        let workspace = ctx.workspace();
        let text = match request.view.as_str() {
            "project" => {
                let project = workspace.selected_project()?.unwrap();
                assert_eq!(request.context.project.as_ref().unwrap().id, project.id);
                project.name
            }
            "run" => {
                let run = workspace.active_run()?.unwrap();
                assert_eq!(run.running_steps, [1, 2]);
                let step = workspace.selected_step()?.unwrap();
                assert_eq!(
                    request.context.step.as_ref().unwrap().number,
                    Some(step.number)
                );
                assert_eq!(run.step(step.number), Some(&step));
                let output = workspace.step_output(step.number)?.unwrap();
                let diff = workspace.run_diff()?.unwrap();
                // Check inside the provider, before the host scrubs the returned document.
                assert_redacted(&format!("{output:?} {diff:?}"));
                let [StepOutputEntry::AgentMessage { text }] = output.entries.as_slice() else {
                    panic!("missing step output");
                };
                format!(
                    "{} {} {text} {}",
                    run.run_number,
                    step.lane.unwrap().lane,
                    diff.files[0].patch
                )
            }
            "step" => return Ok(controls(self.watching.load(Ordering::Relaxed), "all")),
            "status" => match self.attempts.fetch_add(1, Ordering::Relaxed) {
                0 => return Err(ModuleError::invalid_input(format!("Offline {OWNED}"))),
                1 => {
                    return Ok(ViewDocument::new()
                        .with_node(Button::new(OWNED, "Sync"))
                        .with_node(Button::new(OWNED, "Sync again")));
                }
                _ => format!("Connected {OWNED}"),
            },
            _ => unreachable!(),
        };
        Ok(ViewDocument::new().with_node(Text::new(text)))
    }

    fn on_view_action(
        &self,
        ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        // Every dispatch is observable, including any that should have been rejected.
        ctx.ui_refresh()
            .refresh_view(&ViewId::from_static("status"))?;
        assert_eq!(action.view_id, "step");
        assert_eq!(action.context, selection(2));
        let outcome = match (action.action_id.as_str(), action.value) {
            ("watch", ViewActionValue::Toggle { on }) => {
                self.watching.store(on, Ordering::Relaxed);
                ViewActionOutcome::refresh()
            }
            ("filter", ViewActionValue::Select { value }) => {
                ViewActionOutcome::render(controls(self.watching.load(Ordering::Relaxed), &value))
            }
            ("sync", ViewActionValue::Press) => ViewActionOutcome::render(
                controls(false, "all").with_node(Text::new(format!("Synced {OWNED}"))),
            ),
            ("stop", ViewActionValue::Press) => ViewActionOutcome::render(
                ViewDocument::new().with_node(Text::new("x".repeat(MAX_VIEW_TEXT_LEN + 1))),
            ),
            _ => unreachable!(),
        };
        Ok(outcome.with_message(format!("Updated {OWNED}")))
    }
}

fn selection(number: usize) -> CommandContext {
    let name = if number == 1 { "lint" } else { "test" };
    CommandContext::new(View::WorkflowRun)
        .with_projects(true)
        .with_project(ProjectRef::new(7, "Demo"))
        .with_run_state(RunState::Running)
        .with_step(
            SelectedStep::new(name, name)
                .with_number(number)
                .with_kind(StepKind::AgentTask),
        )
}

fn parallel_run(source: &MemoryWorkspace, number: u32) {
    let mut run =
        RunSnapshot::new("Demo", "Checks", number, RunState::Running).with_current_step(1);
    for (step, name) in [(1, "lint"), (2, "test")] {
        run = run.with_running_step(step).with_step(
            StepSnapshot::new(step, name, StepState::Running)
                .with_kind(StepKind::AgentTask)
                .with_lane(StepLane::new("checks", name)),
        );
    }
    source.set_run(Some(run));
    for step in [1, 2] {
        source.set_step_output(
            StepOutput::new(step).with_entry(StepOutputEntry::AgentMessage {
                text: format!("output-{step} {OWNED}"),
            }),
        );
    }
    source.set_diff(Some(DiffSnapshot::new().with_file(
        DiffFile::new("test", 1, 0).with_patch(format!("+{number} {OWNED}")),
    )));
}

fn actions(host: &ModuleHost, view: &ViewId, window: &Window) -> Vec<ViewActionOutcome> {
    use ViewActionValue::{Press, Select, Toggle};
    let shown = host
        .render_view(ID, ViewRequest::new(view.clone(), selection(2)))
        .unwrap();
    assert_eq!(shown, controls(false, "all"));
    let act = |shown, id: &str, value| {
        host.view_action(
            ID,
            shown,
            ViewAction::new(view.clone(), id, value, selection(2)),
        )
    };
    for (id, value) in [
        ("stop", Press),
        ("watch", Press),
        (
            "filter",
            Select {
                value: OWNED.into(),
            },
        ),
        ("missing", Press),
    ] {
        let error = act(&shown, id, value).unwrap_err();
        assert!(matches!(error, HostError::InvalidViewAction(_)));
        assert_redacted(&format!("{error:?}"));
    }
    assert!(window.refreshes.lock().unwrap().is_empty());

    let sync = act(&shown, "sync", Press).unwrap();
    let synced = sync.document.as_ref().unwrap();
    assert_eq!(
        synced,
        &controls(false, "all").with_node(Text::new("Synced [secret:token]"))
    );
    let watched = act(synced, "watch", Toggle { on: true }).unwrap();
    let updated = watched.document.as_ref().unwrap();
    assert_eq!(updated, &controls(true, "all"));
    assert!(matches!(
        act(updated, "sync", Press),
        Err(HostError::InvalidViewAction(_))
    ));
    let filtered = act(
        updated,
        "filter",
        Select {
            value: "failed".into(),
        },
    )
    .unwrap();
    let current = filtered.document.as_ref().unwrap();
    assert!(matches!(
        current.control("filter"),
        Some(Control::Select(select)) if select.selected.as_deref() == Some("failed")
    ));
    assert!(matches!(
        act(current, "stop", Press),
        Err(HostError::InvalidView { .. })
    ));
    assert_eq!(
        *window.refreshes.lock().unwrap(),
        vec![(ModuleId::from_static(ID), ViewId::from_static("status")); 4],
    );
    let outcomes = vec![sync, watched, filtered];
    for outcome in &outcomes {
        assert_eq!(outcome.message.as_deref(), Some("Updated [secret:token]"));
    }
    outcomes
}

fn exercise(remote: bool) -> (ModuleViews, Vec<ViewActionOutcome>) {
    let temp = tempfile::tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(temp.path()),
        if remote {
            vec![]
        } else {
            vec![Arc::new(Probe)]
        },
    ));
    let window = Arc::new(Window::default());
    let source = Arc::new(MemoryWorkspace::new());
    host.set_workspace(Some(source.clone()));
    host.set_view_refresh_sink(Some(window.clone()));
    host.set_app_redactor(Some(Arc::new(SecretRedactor::from_raw_pairs([(
        "token".into(),
        OWNED.into(),
    )]))));
    if remote {
        install(&host, temp.path(), "views-peer", &Probe);
        start_peer(&host);
    }
    let [views] = host.views().try_into().unwrap();
    assert_eq!(views.module_id, ID);
    assert_eq!(views.module_name, "Checks");
    let section = &views.sidebar_sections[0];
    let tab = &views.run_tabs[0];
    let panel = &views.inspector_panels[0];
    for condition in [&section.when, &tab.when] {
        let when = condition.as_ref().unwrap();
        assert!(when.matches(&selection(1)));
        assert!(!when.matches(&CommandContext::default()));
    }
    assert!(panel.is_for(Some(&StepKind::AgentTask)));
    assert!(!panel.is_for(Some(&StepKind::ShellCommand)));
    let status = host.chrome()[0].statusbar_items[0].view.clone().unwrap();
    let render =
        |view: &ViewId, context| host.render_view(ID, ViewRequest::new(view.clone(), context));
    let error = render(&status, selection(1)).unwrap_err();
    assert!(
        matches!(&error, HostError::Module(ModuleError::InvalidInput { message }) if message.starts_with("Offline "))
    );
    assert_redacted(&format!("{error:?}"));
    let invalid = render(&status, selection(1)).unwrap_err();
    assert!(matches!(&invalid, HostError::InvalidView { view, .. } if view == "acme.views/status"));
    assert_redacted(&format!("{invalid:?}"));

    for (id, name) in [(8, "Other"), (7, "Demo")] {
        source.set_project(Some(ProjectSnapshot::new(id, name, "/demo")));
        let context = CommandContext::new(View::Dashboard).with_project(ProjectRef::new(id, name));
        assert_eq!(
            render(&section.view, context).unwrap(),
            ViewDocument::new().with_node(Text::new(name))
        );
    }
    for run in [12, 13] {
        parallel_run(&source, run);
        for (step, name) in [(1, "lint"), (2, "test")] {
            source.select_step(Some(step));
            let expected =
                format!("{run} {name} output-{step} [secret:token] +{run} [secret:token]");
            assert_eq!(
                render(&tab.view, selection(step)).unwrap(),
                ViewDocument::new().with_node(Text::new(expected))
            );
        }
    }
    let outcomes = actions(&host, &panel.view, &window);
    assert_eq!(
        render(&status, selection(2)).unwrap(),
        ViewDocument::new().with_node(Text::new("Connected [secret:token]"))
    );
    host.shutdown();
    (views, outcomes)
}

pub(super) fn parity() {
    assert_eq!(exercise(true), exercise(false));
}

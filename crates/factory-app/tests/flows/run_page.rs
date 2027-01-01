//! Mount the replacement page directly until the application switches.
use crate::common::{App, Layout, resize_window_holding, start_window};
use factory_core::{PersistedWorkflowRun, ProjectDatabase};
use factory_store::{
    self as store,
    run_page::{self as nav, Destination, Screen, Selection},
};
use factory_ui_workflows::run_page::{find_menu_item, run_page_view, view_menu_items};
use factory_workflows::{
    RunExecutionState, RunStepDetail, RunStepStatus, WorkflowRunViewData, run_description::StepKey,
};
use nsh_core::{
    element::{
        Root,
        desktop::{MenuItem, set_application_menu, window},
    },
    prelude::*,
};
use tempfile::TempDir;

#[component]
fn RunWindow() -> impl IntoElement {
    effect(|| {
        let mut commands = view_menu_items(true);
        commands.push(
            MenuItem::new("Inspector")
                .shortcut("alt+mod+i")
                .on_select(store::toggle_workflow_run_inspector),
        );
        commands.push(find_menu_item(matches!(nav::screen(), Screen::Activity(_))));
        set_application_menu(vec![MenuItem::submenu("View", commands)]);
    });
    window().id("run").content(|| {
        view().flex_1().child(run_page_view()).child(
            view()
                .flex_row()
                .gap(px(5.))
                .child(
                    nsh_base::button()
                        .test_id("fixture-other")
                        .on_press(|| store::open_workflow_run_by_id("run-2"))
                        .child(text("Run two")),
                )
                .child(
                    nsh_base::button()
                        .test_id("fixture-first")
                        .on_press(|| store::open_workflow_run_by_id("run-1"))
                        .child(text("Run one")),
                )
                .child(
                    nsh_base::button()
                        .test_id("fixture-review")
                        .on_press(|| {
                            nav::follow(
                                Destination {
                                    run: "run-2".into(),
                                    screen: Screen::Changes(Some("gate".into())),
                                },
                                Some(Selection::Gate("gate".into())),
                                Some("request".into()),
                            );
                        })
                        .child(text("Review")),
                )
                .child(
                    nsh_base::button()
                        .test_id("fixture-future")
                        .on_press(|| {
                            nav::inspect(Selection::Step(StepKey::Path(
                                "future/job".parse().unwrap(),
                            )))
                        })
                        .child(text("Future")),
                )
                .child(
                    view()
                        .test_id("fixture-selection")
                        .child(text(|| format!("{:?}", nav::selection())).truncate()),
                )
                .child(
                    view()
                        .test_id("fixture-active")
                        .child(text(|| format!("{:?}", store::active_view()))),
                )
                .child(
                    view()
                        .test_id("fixture-find")
                        .child(text(|| nav::find_revision().to_string())),
                ),
        )
    })
}

fn fixture(n: u32) -> WorkflowRunViewData {
    let mut run = WorkflowRunViewData::starting("payments", "Fix issue", n);
    run.execution_state = RunExecutionState::Succeeded;
    run.steps = vec![RunStepDetail {
        number: 1,
        title: "Read the issue".into(),
        status: RunStepStatus::Done,
        node_path: "plan/read".parse().unwrap(),
        ..Default::default()
    }];
    run.facts.sequence = 1;
    run.facts.task = Some("This is a very long title with an important ending. ".repeat(12));
    run
}

fn save(db: &ProjectDatabase, run: WorkflowRunViewData) {
    let n = run.run_number;
    db.save_workflow_run(&PersistedWorkflowRun {
        id: format!("run-{n}"),
        project_id: 1,
        project_name: run.project_name.clone(),
        workflow_id: "fix-issue".into(),
        workflow_name: run.workflow_name.clone(),
        run_number: n,
        status: run.execution_state,
        provider: "Coder".into(),
        work_key: run.work_key.clone(),
        branch_name: String::new(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 1_000,
        summary: "Recorded result".into(),
        view: run,
        started_at: 1_740_000_000,
        finished_at: Some(1_740_000_001),
    })
    .unwrap();
}

fn setup(first: WorkflowRunViewData) -> TempDir {
    let dir = TempDir::new().unwrap();
    let db = ProjectDatabase::open(dir.path().join("factory.db")).unwrap();
    db.register_project("payments", dir.path(), "main", "")
        .unwrap();
    save(&db, first);
    save(&db, fixture(2));
    dir
}
fn start(dir: &TempDir) -> App {
    let db = dir.path().join("factory.db");
    let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
        store::init_with_database_path(&db, factory_runner::LocalRunner);
        store::open_workflow_run_by_id("run-1");
    });
    app.wait_for("id:rp-headline").unwrap();
    app
}
fn selected(app: &App, name: &str) {
    for tab in ["story", "route", "timeline"] {
        assert_eq!(
            app.screen()
                .accessibility_state(&format!("id:rp-{tab}"))
                .unwrap()
                .selected,
            tab == name,
            "{tab} should be selected only for {name}"
        );
    }
}

#[test]
fn views_follow_the_session_but_preserve_each_runs_selection() {
    let dir = setup(fixture(1));
    let mut app = start(&dir);
    selected(&app, "story");
    app.tab_to("id:rp-story");
    app.press_key("right").unwrap();
    selected(&app, "route");
    app.press_key("right").unwrap();
    selected(&app, "timeline");
    app.press("id:fixture-future").unwrap();
    app.press("id:rp-activity").unwrap();
    app.wait_for("id:rp-back >> text:Back to Timeline").unwrap();
    app.press_key("mod+5").unwrap();
    app.press_key("mod+f").unwrap();
    app.wait_for("id:fixture-find >> text:0").unwrap();
    app.wait_for("id:rp-back >> text:Back to Activity").unwrap();
    app.press("id:rp-back").unwrap();
    app.press_key("mod+f").unwrap();
    app.wait_for("id:fixture-find >> text:1").unwrap();
    app.press("id:rp-back").unwrap();
    app.press("id:fixture-other").unwrap();
    app.wait_for("payments · Run #2").unwrap();
    selected(&app, "timeline");
    app.wait_for("id:fixture-selection >> text:None").unwrap();
    app.press_key("mod+2").unwrap();
    app.press("id:fixture-first").unwrap();
    selected(&app, "route");
    assert!(
        !app.screen()
            .matches("id:fixture-selection >> text:None")
            .unwrap()
    );
    drop(app);
    let mut app = start(&dir);
    selected(&app, "story");
    app.wait_for("id:fixture-selection >> text:None").unwrap();
}
#[test]
fn temporary_destinations_return_in_order_without_changing_the_main_preference() {
    let dir = setup(fixture(1));
    let mut app = start(&dir);
    app.press_key("mod+3").unwrap();
    app.press("id:fixture-review").unwrap();
    app.wait_for("id:rp-back >> text:Back to Inbox").unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-back >> text:Back to Changes").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("id:rp-back >> text:Back to Inbox").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("id:fixture-active >> text:Inbox").unwrap();
    selected(&app, "timeline");
    app.press_key("mod+1").unwrap();
    selected(&app, "story");
}
#[test]
fn header_wraps_and_exposes_the_complete_title() {
    let dir = setup(fixture(1));
    let mut app = start(&dir);
    for width in [1150., 620., 420.] {
        resize_window_holding(&mut app, "id:rp-page", Size::new(px(width), px(720.)));
        let layout = Layout::of(app.screen());
        for control in [
            "rp-switcher",
            "rp-activity",
            "wf-header-pause",
            "wf-header-stop",
        ] {
            layout.assert_inside(&format!("id:{control}"), "id:rp-toolbar");
        }
        assert_eq!(layout.lines("id:rp-context-text"), 2);
    }
    app.press("id:rp-context").unwrap();
    assert!(Layout::of(app.screen()).lines("id:rp-context-text") > 2);
    app.press("id:rp-context").unwrap();
    assert!(
        app.screen()
            .accessibility_state("id:wf-header-stop")
            .unwrap()
            .disabled
    );
    assert!(
        app.screen()
            .accessibility_state("id:wf-header-pause")
            .unwrap()
            .disabled
    );
}

fn tool(name: &str) -> factory_workflows::StepTranscriptEntry {
    factory_workflows::StepTranscriptEntry::ToolCall {
        record: None,
        verb: "Ran".into(),
        target: name.into(),
        status_text: "finished".into(),
        status_tone: factory_workflows::ToolStatusTone::Success,
        output_lines: vec![],
        expanded: false,
    }
}

#[test]
fn inspector_tracks_the_selected_try_and_only_its_evidence() {
    let mut run = fixture(1);
    run.steps[0].status = RunStepStatus::Failed;
    run.steps[0].agent.model = "first-model".into();
    run.steps[0].transcript = vec![tool("removed"), tool("second"), tool("third")];
    let mut last = run.steps[0].clone();
    last.number = 2;
    last.agent.model = "last-model".into();
    last.transcript.clear();
    last.status = RunStepStatus::Done;
    run.steps.push(last);
    run.active_step_index = 1;
    let dir = setup(run);
    let mut app = start(&dir);
    app.wait_for("id:rp-try-1 >> text:Selected · Try 2 · Done")
        .unwrap();
    assert!(!app.screen().matches("id:wf-run-details").unwrap());
    app.tab_to("id:rp-try-0");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-try-0 >> text:Selected · Try 1 · Failed")
        .unwrap();
    app.wait_for("id:rp-all-calls >> text:Show all 3 tool calls")
        .unwrap();
    app.wait_for("id:rp-latest >> text:Ran third  finished")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:rp-latest >> text:Ran removed  finished")
            .unwrap()
    );
    app.press("id:rp-technical").unwrap();
    app.wait_for("id:wf-inspector-panel >> text:first-model")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:wf-inspector-panel >> text:Inputs")
            .unwrap()
    );
    app.press("id:rp-all-calls").unwrap();
    app.wait_for("id:rp-back").unwrap();
    app.press("id:rp-back").unwrap();
    app.press_key("mod+3").unwrap();
    app.press_key("alt+mod+i").unwrap();
    assert!(!app.screen().matches("id:wf-inspector-panel").unwrap());
    app.press_key("alt+mod+i").unwrap();
    app.wait_for("id:wf-inspector-panel >> text:first-model")
        .unwrap();
    app.press("id:rp-follow").unwrap();
    app.wait_for("id:wf-inspector-panel >> text:last-model")
        .unwrap();
}
#[test]
fn hidden_panel_does_not_hide_parallel_requests() {
    let mut run = fixture(1);
    run.execution_state = RunExecutionState::NeedsApproval;
    run.steps.clear();
    for i in 0..2 {
        run.steps.push(RunStepDetail {
            number: i + 1,
            node_path: format!("gate{i}/review").parse().unwrap(),
            title: format!("Review {i}"),
            status: RunStepStatus::NeedsApproval,
            gate_id: Some(format!("original-{i}")),
            ..Default::default()
        });
    }
    let dir = setup(run);
    let mut app = start(&dir);
    app.press_key("alt+mod+i").unwrap();
    app.wait_for("id:rp-request-0").unwrap();
    app.press("id:rp-request-1").unwrap();
    app.wait_for("id:rp-explanation >> text:Review 1").unwrap();
    app.press("id:rp-request-0").unwrap();
    app.wait_for("id:rp-explanation >> text:Review 0").unwrap();
}

#[test]
fn future_stop_uses_frozen_words_and_keeps_raw_conditions_closed() {
    use factory_workflows::chart::diagram::{Call, Card, Diagram, Edge};
    let mut run = fixture(1);
    let card = Card {
        part: None,
        story: Default::default(),
        description: Some("Verify the account totals.".into()),
        path: "future".parse().unwrap(),
        title: "Check totals".into(),
        kind: "atomic".into(),
        entry: true,
        lane: false,
        invocations: vec![Call {
            id: "job".into(),
            src: "shell_command".into(),
        }],
        edges: vec![Edge {
            note: Some("When the totals agree".into()),
            condition: None,
            index: Some(0),
            counter: None,
            join: None,
            guard_type: None,
            trigger: "onDone".into(),
            invoke_id: Some("job".into()),
            guard: Some("event.result == 0".into()),
            targets: vec!["report".parse().unwrap()],
        }],
    };
    let target = Card {
        title: "Report".into(),
        path: "report".parse().unwrap(),
        entry: false,
        invocations: vec![],
        edges: vec![],
        ..card.clone()
    };
    run.chart = Some(Diagram {
        cards: vec![card, target],
        ..Default::default()
    });
    let dir = setup(run);
    let mut app = start(&dir);
    app.press("id:fixture-future").unwrap();
    app.wait_for("id:rp-explanation >> text:Not started")
        .unwrap();
    app.wait_for("id:rp-explanation >> text:Verify the account totals.")
        .unwrap();
    app.wait_for("id:rp-explanation >> text:When the totals agree → Report")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:wf-inspector-panel >> text:onDone · event.result == 0 → Report")
            .unwrap()
    );
    app.press("id:rp-technical").unwrap();
    app.wait_for("id:wf-inspector-panel >> text:onDone · event.result == 0 → Report")
        .unwrap();
}

fn recorded_tool(name: &str, running: bool) -> factory_workflows::StepTranscriptEntry {
    use factory_workflows::transcript::{EntryId, EntryRecord};
    let mut call = tool(name);
    let mut meta = EntryRecord::new(EntryId::new_v4());
    meta.started_ms = Some(factory_types::current_unix_millis() - 12000);
    meta.recorded_ms = meta.started_ms.unwrap();
    if let factory_workflows::StepTranscriptEntry::ToolCall {
        status_tone,
        status_text,
        ..
    } = &mut call
    {
        if running {
            *status_tone = factory_workflows::ToolStatusTone::Running;
            *status_text = "Running".into();
        } else {
            meta.exit_code = Some(2);
        }
    }
    *call.metadata() = Some(Box::new(meta));
    call
}

fn call_name(app: &App) -> String {
    app.screen()
        .accessibility(Some("id:rp-current-call"))
        .unwrap()
        .unwrap()
        .name
}

#[test]
fn latest_call_has_the_real_result_and_a_complete_name_in_each_view() {
    let mut run = fixture(1);
    let target = format!("npx {} --noEmit", "a".repeat(320));
    run.steps[0].transcript.push(recorded_tool(&target, false));
    let dir = setup(run);
    let mut app = start(&dir);
    for k in ["mod+1", "mod+2", "mod+3"] {
        app.press_key(k).unwrap();
        assert_eq!(call_name(&app), format!("Last tool call, {target}, exit 2"));
        let layout = Layout::of(app.screen());
        layout.assert_truncated("id:rp-call-command", nsh_core::EllipsizeMode::Middle);
        layout.assert_within_sides("id:rp-current-call", "id:rp-heading");
    }
    app.tab_to("id:rp-current-call");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-back >> text:Back to Timeline").unwrap();
}

#[test]
fn child_calls_count_once_and_elapsed_does_not_change_the_accessible_name() {
    use factory_workflows::{StepTranscriptEntry as Entry, workflow_run::StepSubagentRun};
    for overlap in [false, true] {
        let mut run = fixture(1);
        run.execution_state = RunExecutionState::Running;
        let child = recorded_tool("cargo check", true);
        run.steps[0].status = RunStepStatus::Running;
        run.steps[0].transcript = vec![
            recorded_tool("build", overlap),
            Entry::Subagent {
                record: None,
                run: StepSubagentRun {
                    entries: vec![child.clone(), child],
                    ..Default::default()
                },
            },
        ];
        let dir = setup(run);
        let mut app = start(&dir);
        if overlap {
            assert_eq!(call_name(&app), "2 tool calls running");
        } else {
            assert_eq!(call_name(&app), "Running now, cargo check");
            app.wait_for("id:rp-elapsed").unwrap();
        }
        app.press("id:rp-current-call").unwrap();
        app.wait_for("id:rp-back").unwrap();
    }
}

#[test]
fn silence_before_work_agent_silence_and_a_storage_hold_are_distinct() {
    use factory_workflows::{
        output::{Failure, StoragePause},
        transcript::EntryId,
    };
    let mut run = fixture(1);
    let dir = setup(run.clone());
    let app = start(&dir);
    assert!(!app.screen().matches("id:rp-current-call").unwrap());
    drop(app);
    run.execution_state = RunExecutionState::Running;
    run.steps[0].status = RunStepStatus::Running;
    run.steps[0].step_kind = "agent_task".into();
    run.steps[0].agent.agent_name = "Codex".into();
    let dir = setup(run.clone());
    let app = start(&dir);
    assert_eq!(call_name(&app), "Waiting for Codex");
    drop(app);
    run.facts.storage = Some(StoragePause {
        entry: EntryId::new_v4(),
        step: 0,
        reason: Failure::DiskFull,
    });
    let dir = setup(run);
    let app = start(&dir);
    assert_eq!(call_name(&app), "The disk is full, Step 1");
}

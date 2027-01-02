//! Exercise the page in isolation, including legacy destinations and synthetic events.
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

pub(super) mod activity;
pub(super) mod change;
mod demo;
pub(super) mod inbox;
pub(super) mod review;
pub(super) mod route;
mod speech;
pub(super) mod timeline;

#[component]
pub(super) fn RunWindow() -> impl IntoElement {
    store::watch_window_for_module_views();
    let in_run = computed(|| store::active_view() != store::ActiveView::Inbox);
    let activity = computed(|| matches!(nav::screen(), Screen::Activity(_)));
    effect(move || {
        let run = in_run.get();
        let mut commands = view_menu_items(run);
        use factory_workflows::RunDetailTab;
        commands.push(
            MenuItem::new("Old output link")
                .shortcut("alt+mod+o")
                .on_select(|| store::set_workflow_run_tab(RunDetailTab::Output)),
        );
        commands.push(
            MenuItem::new("Old diff link")
                .shortcut("alt+mod+l")
                .on_select(|| store::set_workflow_run_tab(RunDetailTab::Diff)),
        );
        commands.push(
            MenuItem::new("Inbox")
                .shortcut("mod+i")
                .on_select(store::open_inbox),
        );
        commands.push(
            MenuItem::new("Refresh fixture")
                .shortcut("mod+r")
                .on_select(|| store::open_workflow_run_by_id("run-1")),
        );
        commands.push(
            MenuItem::new("Inspector")
                .shortcut("alt+mod+i")
                .on_select(store::toggle_workflow_run_inspector),
        );
        commands.push(
            MenuItem::new("Refresh output")
                .shortcut("alt+mod+r")
                .on_select(store::tool_output::refresh),
        );
        commands.push(
            MenuItem::new("Missing entry")
                .shortcut("alt+mod+m")
                .on_select(|| {
                    nav::open(Screen::Activity(nav::Activity::Entry(
                        factory_workflows::run_description::EntryKey::Recorded(
                            factory_workflows::transcript::EntryId::new_v4(),
                        ),
                    )))
                }),
        );
        commands.push(
            MenuItem::new("Competing reviews")
                .shortcut("alt+mod+g")
                .on_select(|| {
                    store::inbox_approve_review();
                    store::approve_selected_workflow_run_review_gate();
                }),
        );
        commands.push(
            MenuItem::new("Approve displayed review")
                .shortcut("mod+enter")
                .disabled(!run)
                .on_select(store::approve_selected_workflow_run_review_gate),
        );
        commands.push(
            MenuItem::new("Delete previous fixture")
                .shortcut("alt+mod+d")
                .on_select(|| store::review_run_deletion("run-3").unwrap().delete()),
        );
        commands.push(
            MenuItem::new("Revert the working change")
                .shortcut("alt+mod+e")
                .on_select(|| {
                    use factory_workflows::{
                        changes::{Coverage, Update},
                        run_facts::RunFact,
                    };
                    nav::replay(factory_runner::RunnerEvent::Recorded {
                        fact: Box::new(RunFact::ChangesV1 {
                            update: Box::new(Update {
                                key: "reverted".into(),
                                lane: None,
                                files: vec![],
                                coverage: Coverage::Complete,
                                writers: vec![],
                                attempts: Default::default(),
                                patches: Default::default(),
                                gate: None,
                                merged: vec![],
                            }),
                        }),
                    });
                }),
        );
        commands.push(
            MenuItem::new("Run again")
                .shortcut("mod+alt+n")
                .on_select(|| {
                    store::open_workflows_for_project(1);
                    store::open_workflows_run_form("release");
                    assert!(store::start_run_from_form("release"));
                }),
        );
        commands.push(
            MenuItem::new("Go to review")
                .shortcut("mod+alt+b")
                .on_select(|| {
                    let req = store::inbox_state()
                        .pending
                        .into_iter()
                        .find(|r| store::review::target(&r.id).is_some())
                        .unwrap();
                    store::open_inbox_for_request(&req.id);
                }),
        );
        commands.push(
            MenuItem::new("Pause or resume")
                .shortcut("mod+.")
                .disabled(!run)
                .on_select(store::toggle_pause_workflow_run),
        );
        commands.push(
            MenuItem::new("Stop")
                .shortcut("mod+shift+.")
                .disabled(!run)
                .on_select(store::stop_workflow_run),
        );
        commands.push(find_menu_item(run && activity.get()));
        set_application_menu(vec![MenuItem::submenu("View", commands)]);
    });
    window().id("run").content(|| {
        let inbox = computed(|| store::active_view() == store::ActiveView::Inbox);
        view()
            .flex_1()
            .child(when(move || inbox.get(), factory_ui_ops::inbox::inbox_view))
            .child(when(move || !inbox.get(), run_page_view))
            .child(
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
    db.save_workflow_run(&record(run)).unwrap();
}
fn record(run: WorkflowRunViewData) -> PersistedWorkflowRun {
    let n = run.run_number;
    PersistedWorkflowRun {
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
    }
}

pub(crate) fn setup(first: WorkflowRunViewData) -> TempDir {
    let dir = TempDir::new().unwrap();
    let db = ProjectDatabase::open(dir.path().join("factory.db")).unwrap();
    db.register_project("payments", dir.path(), "main", "")
        .unwrap();
    save(&db, first);
    save(&db, fixture(2));
    dir
}
pub(crate) fn start(dir: &TempDir) -> App {
    let db = dir.path().join("factory.db");
    let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
        store::init_with_database_path(&db, factory_runner::LocalRunner);
        store::open_workflow_run_by_id("run-1");
    });
    app.wait_for("id:rp-headline").unwrap();
    app
}
pub(crate) fn selected(app: &App, name: &str) {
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
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("payments · Run #2"));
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
fn old_links_open_activity_and_changes_without_picking_a_main_view() {
    let dir = setup(fixture(1));
    let mut app = start(&dir);
    selected(&app, "story");
    app.press_key("mod+3").unwrap();
    app.press_key("alt+mod+o").unwrap();
    app.wait_for("id:rp-log-heading").unwrap();
    app.wait_for("id:rp-back >> text:Back to Timeline").unwrap();
    app.press_key("alt+mod+l").unwrap();
    app.wait_for("id:rp-change-scroll").unwrap();
    app.wait_for("id:rp-back >> text:Back to Activity").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-log-heading").unwrap();
    app.press_key("escape").unwrap();
    selected(&app, "timeline");
    app.press_key("alt+mod+o").unwrap();
    drop(app);
    let app = start(&dir);
    selected(&app, "story");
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
    app.wait_for("id:inbox-detail-pane").unwrap();
    assert!(!app.screen().matches("id:rp-page").unwrap());
    app.press("id:fixture-first").unwrap();
    app.wait_for("id:rp-page").unwrap();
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
    app.wait_for("id:rp-request >> nth=0").unwrap();
    app.press("id:rp-request >> nth=1").unwrap();
    app.wait_for("id:rp-explanation >> text:Review 1").unwrap();
    app.press("id:rp-request >> nth=0").unwrap();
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
            step_kind: None,
            conversation: false,
            agent: None,
            revise: None,
            id: "job".into(),
            src: "shell_command".into(),
        }],
        edges: vec![Edge {
            reenter: false,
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

pub(crate) fn in_progress() -> WorkflowRunViewData {
    let mut run = fixture(1);
    run.execution_state = RunExecutionState::Running;
    let first = &mut run.steps[0];
    first.step_kind = "agent_task".into();
    first.step_id = "read".into();
    first.agent.agent_name = "Reader".into();
    first.status = RunStepStatus::Running;
    run
}

pub(crate) fn refresh(app: &mut App, dir: &TempDir, run: WorkflowRunViewData) {
    save(
        &ProjectDatabase::open(dir.path().join("factory.db")).unwrap(),
        run,
    );
    app.press_key("mod+r").unwrap();
}
#[test]
fn questions_and_gates_keep_the_draft_and_its_recipient() {
    let mut run = in_progress();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    let input = "id:wf-run-steer-input";
    app.wait_for("Tell Reader something while it works")
        .unwrap();
    app.type_text(input, "Check totals").unwrap();
    let before = app.screen().id(input).unwrap();
    run.steps.push(RunStepDetail {
        title: "Propose a fix".into(),
        step_kind: "agent_task".into(),
        number: 2,
        status: RunStepStatus::WaitingForAnswers,
        node_path: "patch/job".parse().unwrap(),
        question_round: Some(factory_workflows::QuestionRound {
            id: "question-1".into(),
            questions: vec![factory_types::AgentQuestion {
                question: "Which branch?".into(),
                options: vec!["main".into()],
            }],
        }),
        ..Default::default()
    });
    run.steps.push(RunStepDetail {
        title: "Review a patch".into(),
        step_kind: "approval_gate".into(),
        number: 3,
        status: RunStepStatus::NeedsApproval,
        node_path: "review/job".parse().unwrap(),
        gate_id: Some("review-1".into()),
        ..Default::default()
    });
    run.active_step_index = 2;
    refresh(&mut app, &dir, run.clone());
    app.wait_for("id:wf-run-questions").unwrap();
    assert_eq!(before, app.screen().id(input).unwrap());
    app.press_key("x").unwrap();
    assert_eq!(
        app.screen().input_text(input).unwrap(),
        Some("Check totalsx")
    );
    app.wait_for("id:wf-run-suggestion-0-0").unwrap();
    app.press("id:rp-request >> nth=1").unwrap();
    app.wait_for("id:rp-explanation >> text:Review a patch")
        .unwrap();
    app.wait_for("Tell Reader something while it works")
        .unwrap();
    app.press_key("mod+3").unwrap();
    app.wait_for("id:wf-run-answer-0").unwrap();
    run.steps[0].status = RunStepStatus::Done;
    run.steps[1].status = RunStepStatus::Running;
    run.steps[1].agent.agent_name = "Patcher".into();
    run.steps[1].question_round = None;
    run.active_step_index = 1;
    refresh(&mut app, &dir, run);
    app.wait_for("id:wf-run-steer-select").unwrap();
    assert!(
        app.screen()
            .accessibility_state("id:wf-run-steer-send")
            .unwrap()
            .disabled
    );
    app.press("id:wf-run-steer-select").unwrap();
    app.press("role:option[Propose a fix]").unwrap();
    app.wait_for("Tell Patcher something while it works")
        .unwrap();
    assert_eq!(
        app.screen().input_text(input).unwrap(),
        Some("Check totalsx")
    );
}

#[test]
fn modules_follow_the_selected_step_and_remain_available_at_narrow_widths() {
    let _modules = crate::module_slots_flows::run_insights_for_test();
    let mut run = in_progress();
    run.steps.push(RunStepDetail {
        step_id: "gate".into(),
        title: "Read changes".into(),
        step_kind: "approval_gate".into(),
        number: 2,
        status: RunStepStatus::NeedsApproval,
        node_path: "review/job".parse().unwrap(),
        gate_id: Some("review-1".into()),
        ..Default::default()
    });
    let dir = setup(run);
    let mut app = start(&dir);
    app.wait_for("Cost of Read the issue").unwrap();
    app.press("id:wf-tab-module-acme-insights-coverage")
        .unwrap();
    app.wait_for("Coverage at Read the issue").unwrap();
    app.press("id:rp-request >> nth=0").unwrap();
    app.wait_for("Notes on Read changes").unwrap();
    app.wait_for("Coverage at Read changes").unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for("Back to Coverage").unwrap();
    app.press("id:rp-back").unwrap();
    app.wait_for("Coverage at Read changes").unwrap();
    app.press_key("mod+2").unwrap();
    resize_window_holding(&mut app, "id:rp-page", Size::new(px(700.), px(800.)));
    app.press("id:rp-more").unwrap();
    app.press("role:option[Coverage · Run Insights]").unwrap();
    app.wait_for("Coverage at Read changes").unwrap();
}

pub(super) fn saved(path: std::path::PathBuf, id: String) -> App {
    start_window(Root::new::<RunWindow>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner);
        store::open_workflow_run_by_id(&id);
    })
}

pub(super) fn launch(dir: &TempDir, definition: &str) -> App {
    crate::common::look_for_relay_flag();
    let path = dir.path().join("factory.db");
    let repo = dir.path().join("project");
    let defs = repo.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&defs).unwrap();
    std::fs::write(defs.join("release.yaml"), definition).unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("project", &repo, "main", "").unwrap();
    start_window(Root::new::<RunWindow>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner);
        store::open_workflows_for_project(1);
        store::open_workflows_run_form("release");
        assert!(
            store::start_run_from_form("release"),
            "{:?}",
            store::status_message()
        );
    })
}

#[test]
fn output_storage_hold_works_in_each_view_and_resume_saves_the_affected_output() {
    use crate::common::wait_for_run_saved;
    let temp = TempDir::new().unwrap();
    let output = temp.path().join("tool-output");
    std::fs::write(&output, "unavailable").unwrap();
    let mut app = launch(
        &temp,
        r#"id: release
meta: {bruk: {name: Release}}
initial: Report
states:
  Report:
    invoke:
      id: report
      src: bruk.shell
      input: {command: 'printf checked'}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let id = wait_for_run_saved(&mut app, 1, RunExecutionState::Paused);
    let db = ProjectDatabase::open(temp.path().join("factory.db")).unwrap();
    let paused = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let entry = paused.view.facts.storage.unwrap().entry;
    for key in ["mod+1", "mod+2", "mod+3"] {
        app.press_key(key).unwrap();
        app.wait_for("id:wf-output-cleanup").unwrap();
        app.wait_for("id:wf-held-message").unwrap();
        assert!(
            app.screen()
                .texts()
                .iter()
                .any(|s| s.contains("Check step 1") && s.contains("Resume"))
        );
        assert!(!app.screen().matches("id:wf-run-steer-input").unwrap());
        assert!(
            !app.screen()
                .accessibility_state("id:wf-header-stop")
                .unwrap()
                .disabled
        );
    }
    std::fs::remove_file(output).unwrap();
    app.press("id:wf-header-pause").unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let page = db.tool_output(1, &id, entry, None);
    assert_eq!(page.state, factory_workflows::output::State::Complete);
    assert!(page.parts.iter().any(|part| part.text == "checked"));
}

pub(crate) fn story_fixture() -> WorkflowRunViewData {
    use factory_workflows::{
        catalog::{Catalog, builtins},
        chart::diagram::Diagram,
        registry::Registry,
        route::Frame,
    };
    let mut run = in_progress();
    let catalog = Catalog::load(None, &builtins(), &[], Registry::default());
    run.chart = Some(
        Diagram::frozen(
            &catalog.freeze("builtin/fix-issue").unwrap(),
            &catalog.registry,
        )
        .unwrap(),
    );
    run.steps[0].status = RunStepStatus::Done;
    let mut implement = run.steps[0].clone();
    implement.number = 2;
    implement.node_path = "fix/fix_loop/implement/implement".parse().unwrap();
    implement.title = "Implement fix".into();
    implement.agent.agent_name = "Codex".into();
    implement.status = RunStepStatus::Running;
    run.steps.push(implement);
    run.active_step_index = 1;
    run.facts.route.frames = vec![
        Frame {
            active: vec!["fix".parse().unwrap()],
            ..Default::default()
        },
        Frame {
            path: "fix/fix_loop".parse().unwrap(),
            active: vec!["implement".parse().unwrap()],
            counters: [("attempt".into(), 1)].into_iter().collect(),
            ..Default::default()
        },
    ];
    run
}

#[test]
fn story_draws_three_sections_from_one_snapshot_and_wraps_at_narrow_widths() {
    let dir = setup(story_fixture());
    let mut app = start(&dir);
    app.wait_for("id:rp-so-far >> text:So far").unwrap();
    app.wait_for("id:rp-right-now >> text:Right now").unwrap();
    app.wait_for("id:rp-next >> text:What’s next").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|s| s.contains("writing the fix"))
    );
    for width in [1320., 970., 470.] {
        resize_window_holding(&mut app, "id:rp-page", Size::new(px(width), px(920.)));
        let l = Layout::of(app.screen());
        for section in ["rp-so-far", "rp-right-now", "rp-next"] {
            l.assert_within_sides(&format!("id:{section}"), "id:rp-story-scroll");
        }
        assert!(
            l.edges("id:rp-story-scroll").height() > 110.,
            "{width} {:?} {:?}",
            l.edges("id:rp-story-scroll"),
            l.edges("id:rp-summary-scroll")
        );
        if width > 1000. {
            l.assert_inside("id:rp-right-now", "id:rp-story-scroll");
        }
    }
    app.press_key("mod+2").unwrap();
    assert!(!app.screen().matches("id:rp-right-now").unwrap());
    app.press_key("mod+1").unwrap();
    app.wait_for("id:rp-right-now").unwrap();
}

#[test]
fn wrapped_story_link_is_one_stop_and_the_paragraph_reads_as_a_sentence() {
    let mut run = story_fixture();
    let card = run
        .chart
        .as_mut()
        .unwrap()
        .definitions
        .values_mut()
        .flat_map(|d| d.cards.iter_mut())
        .find(|card| card.title == "Implement fix")
        .unwrap();
    card.story.doing =
        Some("writing a fix for the account totals in the export and the refund history".into());
    let dir = setup(run.clone());
    let mut app = start(&dir);
    resize_window_holding(&mut app, "id:rp-page", Size::new(px(510.), px(960.)));
    let link = "id:rp-right-now-step";
    app.tab_to(link);
    assert_eq!(app.screen().count(link).unwrap(), 1);
    let layout = Layout::of(app.screen());
    layout.assert_wraps("id:rp-right-now-step-words");
    layout.assert_inside("id:rp-right-now-step-words", link);
    layout.assert_within_sides(link, "id:rp-story-scroll");
    let group = app
        .screen()
        .accessibility(Some("id:rp-right-now-paragraph"))
        .unwrap()
        .unwrap();
    assert!(
        group.name.starts_with(
            "Codex is writing a fix for the account totals in the export and the refund history."
        ),
        "{group:?}"
    );
    let node = app.screen().accessibility(Some(link)).unwrap().unwrap();
    assert_eq!(node.role, Some(AccessibilityRole::Link));
    assert_eq!(node.name, "Implement fix, Running, opens details");
    app.press_key("enter").unwrap();
    app.wait_for("id:rp-follow").unwrap();
    assert!(app.screen().selected(link).unwrap());
    let before = app.screen().id(link).unwrap();
    run.facts.route.frames[1]
        .counters
        .insert("attempt".into(), 2);
    refresh(&mut app, &dir, run);
    assert_eq!(app.screen().id(link).unwrap(), before);
    assert!(app.has_focus_ring(link));
    app.press_key("space").unwrap();
    assert!(app.screen().selected(link).unwrap());
    app.tab_to("id:rp-next-step >> nth=0");
    app.press_key("space").unwrap();
    app.wait_for("id:rp-explanation >> text:Run tests").unwrap();
    app.wait_for("id:rp-explanation >> text:After “Implement fix”")
        .unwrap();
}

#[test]
fn the_same_try_moves_into_history_without_losing_keyboard_focus() {
    let mut run = story_fixture();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.tab_to("id:rp-right-now-step");
    app.press_key("space").unwrap();
    let again = run.steps[1].clone();
    run.steps[1].status = RunStepStatus::Done;
    run.steps.push(RunStepDetail { number: 3, ..again });
    run.active_step_index = 2;
    refresh(&mut app, &dir, run);
    let old = "id:rp-so-far-step >> nth=1";
    app.wait_for(old).unwrap();
    assert!(app.has_focus_ring(old));
    assert!(app.screen().selected(old).unwrap());
    assert!(!app.screen().selected("id:rp-right-now-step").unwrap());
    app.wait_for("id:rp-try-0 >> text:Selected · Try 1 · Done")
        .unwrap();
}

#[test]
fn a_future_link_follows_its_visit_and_a_removed_link_returns_to_the_section() {
    let mut run = story_fixture();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.tab_to("id:rp-next-step >> nth=0");
    app.press_key("space").unwrap();
    run.steps[1].status = RunStepStatus::Done;
    run.steps.push(RunStepDetail {
        number: 3,
        node_path: "fix/fix_loop/test/run_tests".parse().unwrap(),
        title: "Run tests".into(),
        step_kind: "shell_command".into(),
        status: RunStepStatus::Running,
        ..Default::default()
    });
    run.active_step_index = 2;
    run.facts.route.frames[1].active = vec!["test".parse().unwrap()];
    refresh(&mut app, &dir, run.clone());
    let running = "id:rp-right-now-step";
    app.wait_for(running).unwrap();
    assert!(app.has_focus_ring(running));
    assert!(app.screen().selected(running).unwrap());
    run.execution_state = RunExecutionState::Interrupted;
    refresh(&mut app, &dir, run);
    assert!(!app.screen().matches(running).unwrap());
    assert!(app.has_focus_ring("id:rp-right-now-heading"));
}

#[test]
fn long_story_expands_at_the_same_position_and_stays_open_on_return() {
    let mut run = fixture(1);
    run.steps = (0..100)
        .map(|n| RunStepDetail {
            title: format!("Incident number {n}"),
            number: n + 1,
            node_path: format!("items/incident{n}").parse().unwrap(),
            status: if n % 3 == 0 {
                RunStepStatus::Skipped
            } else {
                RunStepStatus::Done
            },
            ..Default::default()
        })
        .collect();
    let dir = setup(run);
    let mut app = start(&dir);
    let toggle = "id:rp-whole-story";
    let links = "id:rp-so-far-step";
    app.wait_for("Show the whole story").unwrap();
    assert_eq!(app.screen().count(links).unwrap(), 4);
    app.tab_to(toggle);
    let start = Layout::of(app.screen()).edges(toggle).top;
    app.press_key("space").unwrap();
    app.wait_for("Show the short story").unwrap();
    assert!(app.has_focus_ring(toggle));
    assert_eq!(Layout::of(app.screen()).edges(toggle).top, start);
    assert_eq!(app.screen().count(links).unwrap(), 100);
    app.press_key("mod+2").unwrap();
    app.press_key("mod+1").unwrap();
    app.wait_for("Show the short story").unwrap();
    assert_eq!(app.screen().count(links).unwrap(), 100);
    app.press(toggle).unwrap();
    assert_eq!(app.screen().count(links).unwrap(), 4);
}

#[test]
fn story_question_link_focuses_the_matching_answer() {
    let mut run = in_progress();
    run.steps[0].status = RunStepStatus::WaitingForAnswers;
    run.steps[0].question_round = Some(factory_workflows::QuestionRound {
        id: "round-two".into(),
        questions: vec![factory_types::AgentQuestion {
            question: "Ship which?".into(),
            options: vec![],
        }],
    });
    let dir = setup(run);
    let mut app = start(&dir);
    app.tab_to("id:rp-right-now-step");
    app.press_key("space").unwrap();
    assert!(app.has_focus_ring("id:wf-run-answer-0"));
}

#[test]
fn ended_stories_show_a_time_and_valid_results_or_the_complete_failure() {
    let mut run = fixture(1);
    run.facts.pull_requests = vec![
        "https://example.org/team/repo/pull/13".into(),
        "file:///private".into(),
    ];
    let dir = setup(run.clone());
    let mut app = start(&dir);
    app.wait_for("id:rp-right-now >> text:How it ended")
        .unwrap();
    app.wait_for("id:rp-right-now-heading >> text:/2025/")
        .unwrap();
    app.wait_for("id:rp-pull-request >> text:/Open pull request #13/")
        .unwrap();
    assert!(!app.screen().matches("text:/file:/").unwrap());
    assert!(!app.screen().matches("id:rp-next").unwrap());
    run.execution_state = RunExecutionState::Failed;
    run.steps.clear();
    run.facts.run_error = Some("First line\nSecond line\nThird line\nLast detail".into());
    refresh(&mut app, &dir, run.clone());
    app.wait_for("id:rp-right-now >> text:Third").unwrap();
    assert!(!app.screen().matches("id:rp-pull-request").unwrap());
    assert!(!app.screen().matches("id:rp-run-error").unwrap());
    app.press("id:rp-diagnostic").unwrap();
    app.wait_for("text:/Last detail/").unwrap();
    run.execution_state = RunExecutionState::Stopped;
    refresh(&mut app, &dir, run);
    app.wait_for("id:rp-right-now >> text:stopped.").unwrap();
    assert!(!app.screen().matches("id:rp-diagnostic").unwrap());
    assert!(!app.screen().matches("id:rp-next").unwrap());
}

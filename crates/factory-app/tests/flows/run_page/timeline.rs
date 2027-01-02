use super::*;
mod history;
use chrono::{Local, TimeZone};
use factory_workflows::run_facts::{Moment, RunFact, Timing, WaitingFor};

const START: i64 = 1_740_000_000_000;
fn event(run: &mut WorkflowRunViewData, row: usize, id: &str, tick: i64, change: Timing) {
    run.facts.apply(
        &run.steps,
        &RunFact::TimingV1 {
            at: Moment {
                tick_ms: tick as u64,
                unix_ms: START + tick,
                segment: 1,
            },
            row,
            attempt: id.into(),
            change,
        },
    );
}
pub(super) fn begin(run: &mut WorkflowRunViewData, row: usize, id: &str, tick: i64) {
    event(
        run,
        row,
        id,
        tick,
        Timing::Start {
            lanes: vec![],
            configured_agent: None,
        },
    );
}
fn waiting(run: &mut WorkflowRunViewData, row: usize, id: &str, tick: i64, reason: WaitingFor) {
    event(run, row, id, tick, Timing::Wait { reason });
}
pub(super) fn finish(
    run: &mut WorkflowRunViewData,
    row: usize,
    id: &str,
    tick: i64,
    status: RunStepStatus,
) {
    event(
        run,
        row,
        id,
        tick,
        Timing::End {
            status,
            duration_ms: None,
        },
    );
    run.steps[row].status = status;
}
pub(crate) fn busy() -> WorkflowRunViewData {
    let mut run = in_progress();
    run.facts.task = Some("Make totals balance".into());
    run.steps[0].agent.provider = "Codex".into();
    let mut test = run.steps[0].clone();
    test.node_path = "test/job".parse().unwrap();
    test.title = "Test the patch".into();
    test.number = 2;
    run.steps.push(test);
    let mut machine = RunStepDetail {
        title: "Build".into(),
        node_path: "build/job".parse().unwrap(),
        number: 3,
        step_kind: "shell_command".into(),
        ..Default::default()
    };
    machine.git.machine = "This Mac".into();
    run.steps.push(machine);
    begin(&mut run, 0, "plan", 0);
    begin(&mut run, 1, "test", 10_000);
    finish(&mut run, 1, "test", 10_005, RunStepStatus::Failed);
    waiting(&mut run, 0, "plan", 60_000, WaitingFor::Questions);
    event(&mut run, 0, "plan", 120_000, Timing::Work);
    waiting(&mut run, 0, "plan", 180_000, WaitingFor::Permission);
    begin(&mut run, 2, "build", 180_010);
    finish(&mut run, 2, "build", 235_000, RunStepStatus::Done);
    event(&mut run, 0, "plan", 260_000, Timing::Work);
    finish(&mut run, 0, "plan", 300_000, RunStepStatus::Done);
    run.execution_state = RunExecutionState::Succeeded;
    run.facts.ended_ms = Some(START + 300_000);
    run
}

fn show(app: &mut App) {
    app.press_key("mod+3").unwrap();
    app.wait_for("id:rp-time-table").unwrap();
}

#[test]
fn stacks_calls_and_selects_the_exact_try_from_an_accessible_table() {
    let mut run = busy();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    show(&mut app);
    for (key, role) in [
        ("id:rp-time-table", AccessibilityRole::Table),
        ("id:rp-time-row >> nth=0", AccessibilityRole::Row),
        ("id:rp-plot >> nth=0", AccessibilityRole::Cell),
    ] {
        assert_eq!(
            app.screen().accessibility(Some(key)).unwrap().unwrap().role,
            Some(role)
        );
    }
    app.wait_for("text:Reader · Codex").unwrap();
    app.wait_for("text:This Mac").unwrap();
    app.wait_for("text:/Succeeded/").unwrap();
    let you = "id:rp-time-row >> nth=1";
    app.wait_for(&format!("{you} >> text:You")).unwrap();
    assert_eq!(
        app.screen()
            .count(&format!("{you} >> id:rp-time-bar"))
            .unwrap(),
        2
    );
    app.wait_for(&format!("{you} >> text:Wait ended >> nth=0"))
        .unwrap();
    let short = "id:rp-time-bar >> nth=1";
    let item = app.screen().accessibility(Some(short)).unwrap().unwrap();
    assert_eq!(item.role, Some(AccessibilityRole::Button));
    for term in [
        "Test the patch",
        "try 1",
        "Started",
        "5 ms",
        "Didn’t pass",
        "Minimum display width",
    ] {
        assert!(item.name.contains(term), "{item:?}");
    }
    let frame = Layout::of(app.screen());
    assert!(frame.edges(short).top > frame.edges("id:rp-time-bar >> nth=0").bottom);
    app.tab_to(short);
    app.press_key("space").unwrap();
    app.wait_for("id:rp-explanation >> text:Test the patch")
        .unwrap();
    assert!(app.screen().selected(short).unwrap());
    let visit = app.screen().id(short).unwrap();
    run.execution_state = RunExecutionState::Running;
    run.facts.ended_ms = None;
    run.steps[1].status = RunStepStatus::Running;
    begin(&mut run, 1, "retry", 301_000);
    refresh(&mut app, &dir, run.clone());
    app.wait_for("text:/Now/").unwrap();
    assert_eq!(app.screen().id(short).unwrap(), visit);
    assert!(app.has_focus_ring(short));
    assert!(app.screen().selected(short).unwrap());
    app.wait_for("id:rp-try-1").unwrap();
    for (state, label) in [
        (RunExecutionState::Failed, "Failed"),
        (RunExecutionState::Stopped, "Stopped"),
    ] {
        run.execution_state = state;
        run.facts.ended_ms = Some(START + 360_000);
        refresh(&mut app, &dir, run.clone());
        app.wait_for(&format!("text:/{label}/")).unwrap();
    }
}

#[test]
fn a_shared_break_marks_both_ends_and_dates_when_crossing_midnight() {
    let mut r = busy();
    let midnight = Local
        .with_ymd_and_hms(2025, 2, 22, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let at = midnight + 123_000;
    begin(&mut r, 1, "retry", at - START);
    finish(
        &mut r,
        1,
        "retry",
        at - START + 100_000,
        RunStepStatus::Done,
    );
    r.facts.ended_ms = Some(at + 100_000);
    let dir = setup(r);
    let mut app = start(&dir);
    show(&mut app);
    app.wait_for("id:rp-axis >> text:/Feb 22/").unwrap();
    app.wait_for("id:rp-scale-notes >> text:/time compressed/")
        .unwrap();
    assert!(app.screen().count("id:rp-break").unwrap() >= 3);
    for width in [950., 490., 380.] {
        resize_window_holding(&mut app, "id:rp-page", Size::new(px(width), px(900.)));
        let l = Layout::of(app.screen());
        l.assert_within_sides("id:rp-time-table", "id:rp-timeline-scroll");
        l.assert_within_sides("id:rp-through", "id:rp-timeline-scroll");
        l.assert_within_sides("id:rp-time-bar >> nth=0", "id:rp-timeline-scroll");
    }
}

#[test]
fn a_partial_upgrade_keeps_only_known_intervals_on_the_scale() {
    let mut r = busy();
    r.facts.tries.retain(|t| t.row != 2);
    let d = setup(r);
    let mut app = start(&d);
    show(&mut app);
    assert_eq!(app.screen().count("id:rp-untimed-try").unwrap(), 1);
    app.wait_for("id:rp-untimed >> text:/Build/").unwrap();
    app.press("id:rp-untimed-try").unwrap();
    app.wait_for("id:rp-explanation >> text:Build").unwrap();
    app.press_key("mod+2").unwrap();
    app.wait_for("id:rp-route-stop-2 >> text:Build").unwrap();
    assert!(app.screen().selected("id:rp-route-stop-2").unwrap());
    assert_eq!(app.screen().count("id:rp-route-marker").unwrap(), 3);
}

fn upcoming_fix() -> WorkflowRunViewData {
    let mut r = story_fixture();
    r.steps[0].node_path = "plan/read_plan".parse().unwrap();
    r.steps[0].title = "Read issue & plan".into();
    begin(&mut r, 0, "read", 0);
    finish(&mut r, 0, "read", 60_000, RunStepStatus::Done);
    begin(&mut r, 1, "edit", 60_001);
    r.facts.tries[1].configured_agent = Some("implementer".into());
    r
}
#[test]
fn next_steps_have_no_time_scale_and_follow_saved_assignments() {
    let mut run = upcoming_fix();
    let d = setup(run.clone());
    let mut app = start(&d);
    show(&mut app);
    let count = factory_workflows::run_description::Description::from_view(&run)
        .upcoming
        .steps
        .iter()
        .filter(|n| n.src != "bruk.fail")
        .count();
    assert!(count > 5);
    assert_eq!(app.screen().count("id:rp-upcoming").unwrap(), 5);
    app.wait_for(&format!("text:See {} more on the Route map", count - 5))
        .unwrap();
    let next = "id:rp-upcoming";
    let mut width = None;
    for i in 0..5 {
        let key = format!("{next} >> nth={i}");
        let el = app.screen().accessibility(Some(&key)).unwrap().unwrap();
        for forbidden in ["AM", "PM", "%", "seconds", "minutes", "so far", "Now"] {
            assert!(!el.name.contains(forbidden), "{el:?}");
        }
        let edges = Layout::of(app.screen()).edges(&key);
        if let Some(w) = width {
            assert_eq!(edges.width(), w);
        }
        width = Some(edges.width());
        Layout::of(app.screen()).assert_within_sides(&key, "id:rp-timeline-scroll");
    }
    app.wait_for("id:rp-new-actors >> text:Run tests").unwrap();
    let alternative = (0..5)
        .map(|i| format!("{next} >> nth={i}"))
        .find(|id| {
            app.screen()
                .accessibility(Some(id))
                .unwrap()
                .unwrap()
                .name
                .contains("fifth attempt")
        })
        .unwrap();
    app.press(&alternative).unwrap();
    app.wait_for("id:rp-explanation >> text:/fifth attempt/ >> nth=0")
        .unwrap();
    let known = "id:rp-time-row >> nth=1 >> id:rp-upcoming >> nth=0";
    app.wait_for(&format!("{known} >> text:Polish for review"))
        .unwrap();
    app.tab_to(known);
    app.press_key("space").unwrap();
    app.wait_for("id:rp-explanation >> text:Polish for review")
        .unwrap();
    assert!(app.screen().selected(known).unwrap());
    app.wait_for("id:rp-ahead >> text:/return to/ >> nth=0")
        .unwrap();
    resize_window_holding(&mut app, "id:rp-page", Size::new(px(470.), px(940.)));
    assert_eq!(
        app.screen().count("id:rp-ahead >> id:rp-upcoming").unwrap(),
        5
    );
    app.press("id:rp-more-stops").unwrap();
    app.wait_for("id:rp-route-scroll").unwrap();
    app.press_key("mod+3").unwrap();
    run.execution_state = RunExecutionState::Stopped;
    refresh(&mut app, &d, run);
    assert!(!app.screen().matches(next).unwrap());
    assert!(!app.screen().matches("id:rp-ahead-title").unwrap());
}

#[test]
fn questions_and_multiple_pending_reviews_precede_the_work_and_have_separate_targets() {
    let mut run = in_progress();
    begin(&mut run, 0, "work", 0);
    let dir = setup(run.clone());
    let mut app = start(&dir);
    show(&mut app);
    app.wait_for("id:rp-needed >> text:No action needed right now")
        .unwrap();
    for (i, gate) in ["patch", "docs"].iter().enumerate() {
        run.steps.push(RunStepDetail {
            title: format!("Review {gate}"),
            step_kind: "approval_gate".into(),
            gate_id: Some(format!("gate-{gate}")),
            node_path: format!("phase/{gate}").parse().unwrap(),
            number: i + 2,
            status: RunStepStatus::NeedsApproval,
            ..Default::default()
        });
        begin(&mut run, i + 1, gate, 1000);
        waiting(&mut run, i + 1, gate, 1100, WaitingFor::Review);
    }
    run.steps.push(RunStepDetail {
        number: 4,
        title: "Confirm the name".into(),
        step_kind: "agent_task".into(),
        node_path: "name/change".parse().unwrap(),
        status: RunStepStatus::WaitingForAnswers,
        question_round: Some(factory_workflows::QuestionRound {
            id: "round-a".into(),
            questions: vec![factory_types::AgentQuestion {
                question: "Which product?".into(),
                options: vec![],
            }],
        }),
        ..Default::default()
    });
    begin(&mut run, 3, "agent", 1200);
    waiting(&mut run, 3, "agent", 2600, WaitingFor::Questions);
    refresh(&mut app, &dir, run);
    app.wait_for("id:rp-needed >> text:You’re needed").unwrap();
    assert_eq!(app.screen().count("id:rp-time-request").unwrap(), 3);
    app.wait_for("id:rp-needed >> text:/Now · Review docs · Since/")
        .unwrap();
    let l = Layout::of(app.screen());
    assert!(l.edges("id:rp-needed").bottom < l.edges("id:rp-time-table").top);
    app.press_key("alt+mod+i").unwrap();
    app.press("id:rp-time-request >> nth=1").unwrap();
    app.wait_for("id:rp-explanation >> text:Review docs")
        .unwrap();
    app.press("id:rp-time-request >> nth=0").unwrap();
    app.wait_for("id:rp-explanation >> text:Review patch")
        .unwrap();
    app.tab_to("id:rp-time-request >> nth=2");
    app.press_key("space").unwrap();
    assert!(app.has_focus_ring("id:wf-run-answer-0"));
}

#[test]
fn conditional_review_beyond_the_visible_boxes_and_conversation_are_still_announced() {
    use factory_workflows::{
        chart::{Document, diagram::Diagram},
        projection::Projection,
        registry::Registry,
        route::Frame,
    };
    use serde_json::json;
    let mut states = json!({});
    for i in 0..6 {
        states[format!("s{i}")] = json!({"invoke":{"id":format!("a{i}"),"src":"bruk.agent",
            "input":{"agent":"Reader","conversation":i==2},"onDone":{"target":format!("s{}",i+1)}}});
    }
    states["s6"] = json!({"invoke":{"id":"check","src":"bruk.shell","onDone":[
        {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"review"},
        {"target":"done"}]}});
    states["review"] = json!({"meta":{"bruk":{"name":"Decide about release"}},"invoke":{"id":"gate","src":"bruk.gate","onDone":{"target":"done"}}});
    states["done"] = json!({"type":"final"});
    let doc =
        Document::parse(&json!({"id":"late","initial":"s0","states":states}).to_string()).unwrap();
    let mut r = in_progress();
    r.steps[0].node_path = "s0/a0".parse().unwrap();
    r.chart = Some(Diagram::build(
        &doc,
        &Projection::build(&doc, &Registry::default()),
    ));
    r.facts.route.frames = vec![Frame {
        active: vec!["s0".parse().unwrap()],
        ..Default::default()
    }];
    begin(&mut r, 0, "read", 0);
    let d = setup(r);
    let mut app = start(&d);
    show(&mut app);
    app.wait_for("id:rp-next-review >> text:Decide about release")
        .unwrap();
    app.wait_for("id:rp-next-review >> text:/Conditional · It passes/")
        .unwrap();
    app.wait_for("id:rp-needed >> text:/Reader may have questions/")
        .unwrap();
    assert_eq!(app.screen().count("id:rp-upcoming").unwrap(), 5);
    assert!(
        !app.screen()
            .matches("id:rp-upcoming >> text:Decide about release")
            .unwrap()
    );
    app.press("id:rp-next-review >> text:Decide about release")
        .unwrap();
    app.wait_for("id:rp-explanation >> text:Decide about release")
        .unwrap();
}

// Use the same workflow for every run. A workflow name or slot can
// never identify one of the rows here.
fn neighbor(n: u32) -> PersistedWorkflowRun {
    let mut v = in_progress();
    v.run_number = n;
    v.facts.task = Some(format!("Fix report {n}"));
    begin(&mut v, 0, &format!("start{n}"), i64::from(n) * 1000);
    if n == 5 {
        v.execution_state = RunExecutionState::Paused;
        v.steps[0].status = RunStepStatus::Paused;
    }
    if n == 7 {
        v.execution_state = RunExecutionState::NeedsApproval;
        v.steps[0].status = RunStepStatus::NeedsApproval;
        v.steps[0].gate_id = Some("check7".into());
    }
    let mut r = record(v);
    r.started_at += match n {
        1 => 0,
        2 => -30,
        _ => i64::from(n),
    };
    r.finished_at = None;
    if n == 9 {
        r.project_id = 2;
    }
    r
}

#[component]
fn CompareWindow() -> impl IntoElement {
    window().id("run").content(|| {
        view().flex_1().child(run_page_view()).child(
            text(|| {
                if store::active_view() == store::ActiveView::RunHistory {
                    let history = store::runs_page();
                    format!(
                        "{} · {}",
                        history.project_name,
                        history.filters.status.label()
                    )
                } else {
                    String::new()
                }
            })
            .test_id("compare-filter"),
        )
    })
}

fn comparing(dir: &TempDir, first: Option<PersistedWorkflowRun>) -> App {
    let path = dir.path().join("factory.db");
    let mut rows = (1..=9).map(neighbor).collect::<Vec<_>>();
    rows.push(record(fixture(10)));
    if let Some(r) = first {
        rows[0] = r;
    }
    let mut app = start_window(Root::new::<CompareWindow>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner);
        nav::others::simulate(rows.clone());
        store::open_workflow_run_by_id("run-1");
        nav::switch(nav::Main::Timeline);
    });
    app.wait_for("id:rp-time-table").unwrap();
    app
}

#[test]
fn compare_by_id_and_return_to_the_same_scroll_selection_and_button() {
    let dir = setup(in_progress());
    let mut app = comparing(&dir, None);
    app.wait_for("Also running in payments").unwrap();
    assert_eq!(app.screen().count("id:rp-other").unwrap(), 5);
    for (index, n) in [5, 7, 2, 3, 4].into_iter().enumerate() {
        let id = format!("id:rp-other >> nth={index}");
        let name = app.screen().accessibility(Some(&id)).unwrap().unwrap().name;
        assert!(
            name.contains(&format!("Fix issue #{n} · Fix report {n}")),
            "{name}"
        );
        assert_eq!(name.contains("Needs you"), index < 2, "{name}");
        assert_eq!(name.contains("Before this timeline"), n == 2, "{name}");
    }
    let row = "id:rp-other >> nth=2";
    let plot = "id:rp-plot >> nth=0";
    let spans = Layout::of(app.screen());
    let earlier = spans.edges(&format!("{row} >> id:rp-other-bar"));
    assert!((earlier.left - spans.edges(plot).left).abs() <= 1.);
    assert!((earlier.right - spans.edges(plot).right).abs() <= 1.);
    app.press("id:rp-time-bar").unwrap();
    app.tab_to(row);
    let top = Layout::of(app.screen()).edges(row).top;
    app.press_key("space").unwrap();
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("payments · Run #2"));
    selected(&app, "timeline");
    app.tab_to("id:rp-back");
    app.press_key("space").unwrap();
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("payments · Run #1"));
    assert!(app.screen().selected("id:rp-time-bar").unwrap());
    assert!(app.has_focus_ring(row));
    let after = Layout::of(app.screen()).edges(row).top;
    assert!((after - top).abs() <= 1., "was {top}, now {after}");
    app.press("id:rp-all-active").unwrap();
    app.wait_for("text:payments · Active & held").unwrap();
}

#[test]
fn no_live_comparison_after_the_run_ends() {
    let dir = setup(busy());
    let app = comparing(&dir, Some(record(busy())));
    assert!(!app.screen().matches("id:rp-compared").unwrap());
}

#[test]
fn a_finished_neighbor_leaves_the_list_and_focus_returns_to_timeline() {
    let dir = setup(in_progress());
    let mut app = comparing(&dir, None);
    app.tab_to("id:rp-other >> nth=2");
    app.press_key("space").unwrap();
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("payments · Run #2"));
    app.press("id:wf-header-stop").unwrap();
    app.wait_for("text:This run was stopped").unwrap();
    app.tab_to("id:rp-back");
    app.press_key("space").unwrap();
    assert!(activity::name(&app, "id:rp-toolbar").ends_with("payments · Run #1"));
    assert!(app.has_focus_ring("id:rp-timeline"));
    assert!(
        !app.screen()
            .matches("id:rp-compared >> text:/Fix report 2/")
            .unwrap()
    );
}

#[test]
fn older_runs_show_the_current_timestamp_without_implying_a_shared_axis() {
    let dir = setup(in_progress());
    let mut first = neighbor(1);
    first.view.facts.tries.clear();
    let path = dir.path().join("factory.db");
    let mut app = start_window(Root::new::<CompareWindow>(|| ()), move || {
        store::init_with_database_path(&path, factory_runner::LocalRunner);
        nav::others::simulate(vec![first.clone(), neighbor(2)]);
        store::open_workflow_run_by_id("run-1");
        nav::switch(nav::Main::Timeline);
    });
    app.wait_for("id:rp-compared >> text:/Off scale · As of/")
        .unwrap();
    assert_eq!(app.screen().count("id:rp-other").unwrap(), 1);
    assert_eq!(app.screen().count("id:rp-other-bar").unwrap(), 0);
    assert!(!app.screen().matches("id:rp-all-active").unwrap());
}

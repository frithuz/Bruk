use super::*;
use factory_workflows::{
    chart::{Document, diagram::Diagram},
    projection::Projection,
    registry::Registry,
    run_description::{Description, map::Plan},
};
use serde_json::json;

fn fix() -> WorkflowRunViewData {
    let mut r = story_fixture();
    r.steps[0].node_path = "plan/read_plan".parse().unwrap();
    r.steps[0].title = "Read issue & plan".into();
    r
}
pub(crate) fn stop(run: &WorkflowRunViewData, job: &str) -> String {
    let p = Plan::new(run, &Description::from_view(run));
    let id = p
        .stops
        .iter()
        .position(|s| matches!(&s.key,StepKey::Path(path) if path.id()==Some(job)))
        .unwrap();
    format!("id:rp-route-stop-{id}")
}
fn show(app: &mut App) {
    app.press_key("mod+2").unwrap();
    app.wait_for("id:rp-route-marker >> nth=0").unwrap();
}
#[test]
fn each_stop_is_one_native_button_and_selects_the_exact_step() {
    let run = fix();
    let d = setup(run.clone());
    let mut app = start(&d);
    show(&mut app);
    let plan = stop(&run, "read_plan");
    let fix = stop(&run, "implement");
    let tests = stop(&run, "run_tests");
    assert_eq!(app.screen().count("id:rp-route-marker").unwrap(), 8);
    assert!(!app.screen().matches("id:rp-part-toggle").unwrap());
    assert!(!app.screen().matches("id:rp-all-parts").unwrap());
    assert!(
        app.screen()
            .accessibility(Some("id:rp-tracks"))
            .unwrap()
            .is_none()
    );
    let accessible = app.screen().accessibility(Some(&fix)).unwrap().unwrap();
    assert_eq!(accessible.role, Some(AccessibilityRole::Button));
    assert!(
        accessible
            .name
            .contains("Implement fix. Happening now. Codex"),
        "{accessible:?}"
    );
    app.tab_to(&plan);
    app.assert_focus_after("tab", &fix);
    app.press_key("space").unwrap();
    assert!(app.screen().selected(&fix).unwrap());
    app.wait_for("id:rp-explanation >> text:Implement fix")
        .unwrap();
    app.wait_for("id:rp-connections >> text:/To Run tests/")
        .unwrap();
    assert!(!app.screen().matches("text:Where it can go").unwrap());
    app.press_key("alt+mod+i").unwrap();
    assert!(!app.screen().matches("id:wf-inspector-panel").unwrap());
    app.press(&tests).unwrap();
    app.wait_for("id:rp-explanation >> text:Run tests").unwrap();
    app.wait_for("id:rp-connections >> text:/Back to Implement fix/")
        .unwrap();
    assert!(app.screen().selected(&tests).unwrap());
    for width in [1260., 840., 460.] {
        resize_window_holding(&mut app, "id:rp-page", Size::new(px(width), px(920.)));
        let l = Layout::of(app.screen());
        l.assert_within_sides(&tests, "id:rp-route-scroll");
        let marker = l.edges(&format!("{tests} >> id:rp-route-marker"));
        assert!(marker.width() >= 40. && marker.height() >= 40.);
        assert!(app.screen().selected(&tests).unwrap());
    }
    app.press_key("mod+1").unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
}

pub(crate) fn advance(run: &mut WorkflowRunViewData, path: &str, title: &str) {
    run.steps[run.active_step_index].status = RunStepStatus::Done;
    run.active_step_index = run.steps.len();
    run.steps.push(RunStepDetail {
        title: title.into(),
        number: run.active_step_index + 1,
        step_kind: "shell_command".into(),
        status: RunStepStatus::Running,
        node_path: path.parse().unwrap(),
        ..Default::default()
    });
}

#[test]
fn follows_work_until_a_stop_is_selected_or_the_reader_scrolls_away() {
    let mut run = fix();
    let d = setup(run.clone());
    let mut app = start(&d);
    show(&mut app);
    let viewport = "id:rp-route-scroll";
    let report = stop(&run, "report_review");
    let prior = stop(&run, "implement");
    let original = app.screen().id(&prior).unwrap();
    let before = Layout::of(app.screen()).edges(&report);
    advance(&mut run, "report/report_review", "Report review");
    refresh(&mut app, &d, run.clone());
    app.wait_for(&format!("{report} >> text:Happening now"))
        .unwrap();
    assert!(Layout::of(app.screen()).edges(&report).top < before.top);
    Layout::of(app.screen()).assert_inside(&report, viewport);
    assert_eq!(app.screen().id(&prior).unwrap(), original);
    app.tab_to(&report);
    app.press_key("space").unwrap();
    assert!(app.has_focus_ring(&report));
    advance(
        &mut run,
        "fix/fix_loop/implement/implement",
        "Implement fix",
    );
    refresh(&mut app, &d, run.clone());
    app.wait_for(&format!("{prior} >> text:Happening now"))
        .unwrap();
    assert!(app.has_focus_ring(&report));
    assert!(app.screen().selected(&report).unwrap());
    Layout::of(app.screen()).assert_inside(&report, viewport);
    app.press("id:rp-route-follow").unwrap();
    Layout::of(app.screen()).assert_inside(&prior, viewport);
    let was = Layout::of(app.screen()).edges(&report);
    app.wheel(viewport, Point::new(px(0.), px(1800.))).unwrap();
    app.wait_for("id:rp-route-follow").unwrap();
    let after = Layout::of(app.screen()).edges(&report);
    assert!(after.top < was.top);
    advance(&mut run, "fix/fix_loop/test/run_tests", "Run tests");
    refresh(&mut app, &d, run);
    assert_eq!(Layout::of(app.screen()).edges(&report), after);
}

fn seven() -> WorkflowRunViewData {
    let mut lanes = json!({});
    for i in 0..7 {
        lanes[format!("member{i}")] = json!({"initial":"check","states":{
            "check":{"meta":{"bruk":{"name":format!("Review {i}")}},"invoke":{"src":"bruk.agent","id":format!("reader{i}"),"onDone":{"target":"end"}}},
            "end":{"type":"final"}
        }});
    }
    let doc=Document::parse(&json!({"id":"many","initial":"all","states":{
        "all":{"type":"parallel","states":lanes,"onDone":{"target":"done","actions":[{"type":"bruk.join","params":{"field":"findings","policy":"all"}}]}},
        "done":{"type":"final"}
    }}).to_string()).unwrap();
    let mut r = in_progress();
    r.chart = Some(Diagram::build(
        &doc,
        &Projection::build(&doc, &Registry::default()),
    ));
    r.steps[0].node_path = "all/member1/check/reader1".parse().unwrap();
    r.steps[0].title = "Review 1".into();
    r
}
#[test]
fn expands_seven_lanes_without_the_inspector_and_returns_focus_on_collapse() {
    let run = seven();
    let job = stop(&run, "reader1");
    let d = setup(run);
    let mut app = start(&d);
    app.press_key("alt+mod+i").unwrap();
    app.press_key("mod+2").unwrap();
    let control = "id:rp-lanes-toggle";
    app.tab_to(control);
    app.wait_for("text:/7 parallel lanes/").unwrap();
    assert!(!app.screen().matches(&job).unwrap());
    app.press_key("space").unwrap();
    app.wait_for(&job).unwrap();
    assert_eq!(app.screen().count("id:rp-route-marker").unwrap(), 7);
    app.tab_to(&job);
    app.press_key("enter").unwrap();
    app.wait_for("id:rp-explanation >> text:Review 1").unwrap();
    app.shift_tab_to(control);
    app.press_key("space").unwrap();
    assert!(app.has_focus_ring(control));
    assert!(!app.screen().matches(&job).unwrap());
    app.press_key("enter").unwrap();
    assert!(app.screen().selected(&job).unwrap());
}

pub(crate) fn feature() -> WorkflowRunViewData {
    let mut run = in_progress();
    let catalog = factory_workflows::BrukCatalog::load_for_project(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    );
    run.workflow_name = "Implement Feature".into();
    run.chart = Some(
        Diagram::frozen(
            &catalog.charts.freeze("project/implement-feature").unwrap(),
            &catalog.charts.registry,
        )
        .unwrap(),
    );
    run.facts.task = Some("Add a second receipt".into());
    run.steps[0].title = "Challenge the issue".into();
    run.steps[0].node_path = "challenge/challenge".parse().unwrap();
    advance(&mut run, "red/red", "Write failing tests");
    run
}

pub(crate) fn part(app: &App, index: usize, open: bool) {
    let selector = format!("id:rp-part-toggle >> nth={index}");
    let control = app.screen().accessibility_state(&selector).unwrap();
    assert_eq!(control.expanded, Some(open), "part {index}");
}

#[test]
fn folds_feature_by_part_and_preserves_manual_choices_when_work_returns() {
    let mut run = feature();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    show(&mut app);
    let red = stop(&run, "red");
    let tidy = stop(&run, "refactor");
    let count = app.screen().count("id:rp-part-toggle").unwrap();
    assert_eq!(count, 5);
    for i in 0..count {
        part(&app, i, i == 1);
    }
    let heading = app
        .screen()
        .accessibility(Some("id:rp-part-name >> nth=1"))
        .unwrap()
        .unwrap();
    assert_eq!(heading.role, Some(AccessibilityRole::Header));
    assert!(
        heading
            .name
            .contains("Build it, tests first · Happening now")
    );
    app.wait_for("text:1 completed.").unwrap();
    Layout::of(app.screen()).assert_inside(&red, "id:rp-route-scroll");
    advance(&mut run, "refactor/refactor", "Simplify the feature");
    refresh(&mut app, &dir, run.clone());
    app.wait_for(&tidy).unwrap();
    assert!(!app.screen().matches(&red).unwrap());
    part(&app, 1, false);
    part(&app, 2, true);
    app.press("id:rp-all-parts").unwrap();
    for i in 0..count {
        part(&app, i, true);
    }
    app.press("id:rp-current-part").unwrap();
    for i in 0..count {
        part(&app, i, i == 2);
    }
    // Reset has no lasting effect on the old part when the run advances.
    advance(&mut run, "red/red", "Write failing tests");
    refresh(&mut app, &dir, run.clone());
    part(&app, 1, true);
    part(&app, 2, false);
    advance(&mut run, "refactor/refactor", "Simplify the feature");
    refresh(&mut app, &dir, run.clone());
    let build = "id:rp-part-toggle >> nth=1";
    app.tab_to("id:rp-part-toggle >> nth=2");
    app.shift_tab_to(build);
    app.press_key("space").unwrap();
    app.wait_for(&red).unwrap();
    assert!(app.has_focus_ring(build));
    app.press_key("enter").unwrap();
    part(&app, 1, false);
    advance(&mut run, "red/red", "Write failing tests");
    refresh(&mut app, &dir, run.clone());
    part(&app, 1, false);
    part(&app, 2, true);
    assert!(app.has_focus_ring(build));
    app.wait_for("text:/Build it, tests first · Happening now/")
        .unwrap();
    app.press_key("mod+1").unwrap();
    app.press_key("mod+2").unwrap();
    part(&app, 1, false);
    app.press_key("mod+1").unwrap();
    app.press("id:rp-right-now-step").unwrap();
    app.press_key("mod+2").unwrap();
    app.wait_for(&red).unwrap();
    part(&app, 1, true);
    assert!(app.screen().selected(&red).unwrap());
    Layout::of(app.screen()).assert_inside(&red, "id:rp-route-scroll");
}

#[test]
fn requests_stay_visible_when_parts_return_or_fold() {
    let mut run = feature();
    let dir = setup(run.clone());
    let mut app = start(&dir);
    show(&mut app);
    advance(&mut run, "refactor/refactor", "Simplify the feature");
    run.steps[1].status = RunStepStatus::NeedsApproval;
    run.steps[1].gate_id = Some("recheck".into());
    refresh(&mut app, &dir, run.clone());
    part(&app, 1, true);
    part(&app, 2, true);
    app.press("id:rp-part-toggle >> nth=1").unwrap();
    part(&app, 1, false);
    app.wait_for("text:/Build it, tests first · Needs you/")
        .unwrap();
}

#[test]
fn before_diagrams_clocks_and_entry_ids_the_recorded_steps_still_open_everywhere() {
    let mut run = fixture(1);
    run.facts = Default::default();
    let mut next = run.steps[0].clone();
    run.steps[0].status = RunStepStatus::Failed;
    run.steps[0].transcript = vec![tool("First check")];
    next.number = 2;
    next.duration = Some("3m 10s".into());
    next.transcript = vec![tool("Another check")];
    run.steps.push(next);
    run.active_step_index = 1;
    let d = setup(run);
    let mut app = start(&d);
    app.wait_for("id:rp-so-far >> text:/Read the issue/")
        .unwrap();
    show(&mut app);
    app.wait_for(
        "text:This run was saved without its route, so steps are shown in the order they ran.",
    )
    .unwrap();
    assert_eq!(app.screen().count("id:rp-route-marker").unwrap(), 2);
    app.wait_for("id:rp-route-stop-0 >> text:Didn’t pass")
        .unwrap();
    app.wait_for("id:rp-route-stop-1 >> text:Done").unwrap();
    app.wait_for("id:rp-route-stop-1 >> text:Took 3m 10s")
        .unwrap();
    let l = Layout::of(app.screen());
    let first = l.edges("id:rp-route-stop-0 >> id:rp-route-marker");
    let second = l.edges("id:rp-route-stop-1 >> id:rp-route-marker");
    assert_eq!(first.left, second.left);
    assert!(second.top > first.bottom);
    app.press("id:rp-route-stop-0").unwrap();
    app.wait_for("id:rp-explanation >> text:/First check/")
        .unwrap();
    assert!(!app.screen().matches("id:rp-route-jump").unwrap());
    app.press_key("mod+3").unwrap();
    app.wait_for("text:Times weren’t recorded for this run")
        .unwrap();
    assert_eq!(app.screen().count("id:rp-untimed-try").unwrap(), 2);
    assert!(!app.screen().matches("id:rp-time-table").unwrap());
    app.press("id:rp-untimed-try >> nth=1").unwrap();
    app.wait_for("id:rp-try-1").unwrap();
    app.press("id:rp-activity").unwrap();
    app.wait_for("id:rp-log >> text:Another check").unwrap();
    app.press("id:rp-log-entry >> nth=0").unwrap();
    app.wait_for("id:rp-open-entry").unwrap();
}

#[test]
fn older_composite_owners_link_all_visits_and_unknown_paths_keep_every_recorded_stop() {
    let mut run = fix();
    let chart = run.chart.as_mut().unwrap();
    chart.calls.clear();
    chart.definitions.clear();
    advance(&mut run, "fix/fix_loop/test/run_tests", "Run tests");
    let d = setup(run.clone());
    let mut app = start(&d);
    show(&mut app);
    app.press(&stop(&run, "fix_loop")).unwrap();
    assert_eq!(app.screen().count("id:rp-saved-visit").unwrap(), 2);
    app.press("id:rp-saved-visit >> nth=0").unwrap();
    app.wait_for("id:rp-explanation >> text:Implement fix")
        .unwrap();
    advance(&mut run, "other/job", "Check stored data");
    refresh(&mut app, &d, run);
    app.wait_for("text:/The saved route is incomplete, so steps/")
        .unwrap();
    assert_eq!(app.screen().count("id:rp-route-marker").unwrap(), 4);
    app.wait_for("id:rp-route-stop-3 >> text:Check stored data")
        .unwrap();
    assert!(app.screen().selected("id:rp-route-stop-1").unwrap());
}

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
                            nav::select(Some(Selection::Step(StepKey::Path(
                                "future/job".parse().unwrap(),
                            ))))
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

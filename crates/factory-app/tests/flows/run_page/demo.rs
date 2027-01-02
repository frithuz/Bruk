//! The sample journal has the same addresses and actions as a live run.
//! Keep a different real project and its history in the same profile.
use super::*;
use crate::common::enable_demo_mode_in_db;
use factory_workflows::run_description::Description;
use nsh_core::element::on_host_event;
use std::sync::{Arc, Mutex};

const OPENED: i64 = 1_800_000_000_000;

struct Samples {
    app: App,
    read: Arc<Mutex<Option<WorkflowRunViewData>>>,
}

impl Samples {
    fn open(dir: &TempDir) -> Self {
        let path = dir.path().join("factory.db");
        enable_demo_mode_in_db(&path);
        let read = Arc::new(Mutex::new(None));
        let found = read.clone();
        let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
            nav::set_clock(Some(OPENED));
            store::init_with_database_path(&path, factory_runner::LocalRunner);
            store::open_workflow_run_by_id("demo-1-42");
            let current = found.clone();
            effect(move || {
                let out = current.clone();
                on_host_event("read", move |_| {
                    *out.lock().unwrap() = Some(nav::Active.with_untracked(Clone::clone));
                });
                on_host_event("run", |id| {
                    store::open_workflow_run_by_id(id.as_str().unwrap())
                });
                on_host_event("mode", |mode| {
                    let enter = mode.as_bool().unwrap();
                    nav::set_clock(Some(OPENED + 3_600_000));
                    store::set_demo_mode(enter);
                    store::open_workflow_run_by_id(if enter { "demo-1-41" } else { "run-1" });
                });
            });
        });
        app.wait_for("id:rp-headline").unwrap();
        assert!(activity::name(&app, "id:rp-toolbar").ends_with("api-gateway · Run #42"));
        Self { app, read }
    }

    fn view(&mut self) -> WorkflowRunViewData {
        self.app.send_host_event("read", true.into()).unwrap();
        self.read.lock().unwrap().take().unwrap()
    }

    fn show(&mut self, project: u64, number: u32) -> WorkflowRunViewData {
        self.app
            .send_host_event("run", format!("demo-{project}-{number}").into())
            .unwrap();
        let view = self.view();
        assert_eq!(view.run_number, number);
        view
    }
}

#[test]
fn the_same_facts_in_every_sample_view() {
    use RunExecutionState::*;
    let dir = setup(fixture(1));
    let mut sample = Samples::open(&dir);
    for (project, n, state) in [
        (1, 42, Running),
        (1, 41, NeedsApproval),
        (1, 38, Succeeded),
        (1, 39, Failed),
        (3, 6, Paused),
        (2, 12, WaitingForSetup),
        (3, 7, WaitingForSetup),
        (1, 44, WaitingForSetup),
        (1, 45, WaitingForSetup),
    ] {
        let view = sample.show(project, n);
        assert_eq!(view.execution_state, state, "{} #{n}", view.project_name);
        let d = Description::from_view(&view);
        assert!(d.calls > 0 && !d.entries.is_empty());
        let first = view.facts.tries[0].started_ms.unwrap();
        assert!(first <= OPENED);
        if n == 42 {
            assert_eq!(OPENED - first, 242_000);
            assert_eq!(d.at_row(2).unwrap().ordinal, 2);
            assert!(d.steps.iter().any(|s| s.part.is_some()));
        }
        let headline = d.headline(&view);
        let app = &mut sample.app;
        for (i, tab) in ["story", "route", "timeline"].into_iter().enumerate() {
            app.press_key(&format!("mod+{}", i + 1)).unwrap();
            selected(app, tab);
            app.wait_for(&format!("id:rp-{tab}-scroll")).unwrap();
            assert_eq!(
                activity::name(app, "id:rp-headline"),
                headline.text,
                "{tab} · #{n}"
            );
            assert!(
                activity::name(app, "id:rp-activity").contains(&format!("{} tool call", d.calls))
            );
        }
        app.press_key("mod+4").unwrap();
        app.wait_for("id:rp-log-entry >> nth=0").unwrap();
        assert_eq!(
            app.screen().count("id:rp-log-entry").unwrap(),
            d.entries.len(),
            "#{n}"
        );
        app.press_key("mod+5").unwrap();
        let files = &view.facts.changes.latest.as_ref().unwrap().files;
        for item in files {
            app.wait_for(&format!("id:rp-change-file >> text:{}", item.file.path))
                .unwrap();
        }
        app.press_key("mod+1").unwrap();
    }
}

#[test]
fn demo_revisions_use_the_original_even_when_the_working_copy_changes() {
    let dir = setup(fixture(1));
    let mut sample = Samples::open(&dir);
    let view = sample.show(1, 41);
    let gate = "req-71d0";
    let snapshot = &view.facts.changes.gates[gate];
    let app = &mut sample.app;
    app.press_key("mod+alt+b").unwrap();
    app.wait_for("id:inbox-note-input").unwrap();
    app.type_text("id:inbox-note-input", "Handle timeouts")
        .unwrap();
    inbox::open_change(app);
    assert_eq!(
        app.screen().input_text("id:change-review-note").unwrap(),
        Some("Handle timeouts")
    );
    app.press_key("alt+mod+e").unwrap();
    app.press("id:change-approve").unwrap();
    app.wait_for("text:/The checkout changed/ >> nth=0")
        .unwrap();
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:No files changed in this snapshot.")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-change-file >> text:src/auth/retry.ts")
        .unwrap();
    app.press("id:change-decline").unwrap();
    assert_eq!(
        activity::name(app, "id:rp-change-decision >> id:review-preview"),
        "Handle timeouts"
    );
    app.press("id:rp-change-decision >> id:review-send")
        .unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
    let now = sample.view();
    assert_eq!(now.execution_state, RunExecutionState::Running);
    assert_eq!(now.active_step_index, 1);
    assert_eq!(&now.facts.changes.gates[gate], snapshot);
    assert_eq!(now.facts.tries.last().unwrap().ordinal, 2);
    assert_eq!(
        now.facts.route.outcomes.last().unwrap().choice.as_deref(),
        Some("request_changes")
    );
    assert!(now.facts.changes.latest.unwrap().files.is_empty());
}

#[test]
fn sample_answers_outputs_and_drafts_live_for_one_visit_only() {
    let dir = setup(fixture(1));
    let db = ProjectDatabase::open(dir.path().join("factory.db")).unwrap();
    let saved = db.list_all_workflow_runs().unwrap();
    let mut sample = Samples::open(&dir);
    let old = sample.show(1, 41);
    let app = &mut sample.app;
    app.press_key("mod+4").unwrap();
    app.press("id:rp-log-entry >> text:/src\\/auth\\/retry.ts/ >> nth=0")
        .unwrap();
    app.wait_for("id:rp-output >> text:/maxAttempts/ >> nth=0")
        .unwrap();
    app.press_key("mod+1").unwrap();
    app.type_text("id:rp-review-note", "for this request")
        .unwrap();
    sample.show(2, 12);
    sample.show(1, 41);
    let app = &mut sample.app;
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("for this request")
    );
    app.send_host_event("mode", false.into()).unwrap();
    app.wait_for("id:rp-headline").unwrap();
    assert!(activity::name(app, "id:rp-toolbar").ends_with("payments · Run #1"));
    assert!(!app.screen().shows("for this request"));
    app.send_host_event("mode", true.into()).unwrap();
    app.wait_for("id:rp-headline").unwrap();
    assert!(activity::name(app, "id:rp-toolbar").ends_with("api-gateway · Run #41"));
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("")
    );
    app.press_key("mod+alt+b").unwrap();
    inbox::open_change(app);
    app.press("id:change-approve").unwrap();
    app.wait_for("id:rp-story-scroll").unwrap();
    let approved = sample.view();
    assert_eq!(approved.execution_state, RunExecutionState::Succeeded);
    assert_eq!(approved.facts.tries.len(), 5);
    assert_eq!(
        approved.facts.tries[0].started_ms.unwrap() - old.facts.tries[0].started_ms.unwrap(),
        3_600_000
    );
    assert_eq!(
        approved.steps[0].transcript[0].id(),
        old.steps[0].transcript[0].id()
    );
    assert_eq!(
        approved
            .facts
            .route
            .outcomes
            .iter()
            .filter_map(|x| x.choice.as_deref())
            .collect::<Vec<_>>(),
        ["approve"]
    );
    assert_eq!(db.list_all_workflow_runs().unwrap(), saved);
}

//! Recorded activity through the real Dashboard, without Demo Mode.
use crate::common::{App, start_with_db};
use chrono::{DateTime, Datelike, Local, TimeDelta, Utc};
use factory_core::{PersistedWorkflowRun, ProjectDatabase, RunExecutionState, WorkflowRunViewData};
use factory_github::ProjectWorkQueue;
use factory_module_api::issues::{Issue, IssueList, PullRequest, TrackerState};
use factory_types::{ProjectIntake, ProjectSourceId, WorkKind};
use serde_json::json;
use tempfile::TempDir;

fn pull(repo: &str, number: u32, state: &str, at: i64) -> Issue {
    let issue = Issue::new(
        number,
        "Build",
        format!("https://github.com/{repo}/pull/{number}"),
    )
    .with_pull_request(PullRequest::new("feature", "main", "abc", false, "ref"))
    .with_tracker_state(TrackerState::new(state, state, state != "open"));
    if state == "open" {
        issue
    } else {
        issue
            .with_state("CLOSED")
            .with_completed_at(DateTime::<Utc>::from_timestamp(at, 0).unwrap().to_rfc3339())
    }
}

fn save_pulls(
    db: &ProjectDatabase,
    project: &factory_types::Project,
    pulls: Vec<Issue>,
    complete: bool,
) {
    let mut queue = ProjectWorkQueue::empty(&project.name);
    let source = ProjectSourceId::new("github");
    let kind = WorkKind::PullRequest;
    queue
        .intakes
        .add(ProjectIntake::new("Review", source.clone(), kind))
        .unwrap();
    let list = IssueList::new(format!("acme/{}", project.name), pulls).with_complete(complete);
    for _ in 0..2 {
        queue.apply_issue_list(&source, kind, "GitHub", &list);
    }
    db.save_project_work_queue(project.id, &queue).unwrap();
}

fn save_run(
    db: &ProjectDatabase,
    project: &factory_types::Project,
    at: i64,
    status: RunExecutionState,
) {
    let mut view = WorkflowRunViewData::empty(&project.name, "Check");
    view.execution_state = status;
    db.save_workflow_run(&PersistedWorkflowRun {
        id: project.name.clone(),
        project_id: project.id,
        project_name: project.name.clone(),
        workflow_id: "check".into(),
        workflow_name: "Check".into(),
        run_number: 1,
        status,
        provider: "Claude".into(),
        work_key: None,
        branch_name: "feature".into(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: "Check".into(),
        view,
        started_at: at,
        finished_at: Some(at + 3600),
    })
    .unwrap();
}

fn assert_merges(app: &App, total: &str, rows: &[(&str, &str)]) {
    assert!(
        app.screen()
            .matches(&format!("id:dashboard-merges >> text:{total}"))
            .unwrap(),
        "expected {total} merged, got {:?}",
        app.screen().texts()
    );
    for &(name, expected) in rows {
        let row = super::project_table_row(app, name);
        let id = app.screen().id(&format!("{row}-prs")).unwrap();
        let nodes = app.screen().layout_nodes();
        let node = nodes.iter().find(|n| n.id == id).unwrap();
        assert_eq!(
            node.text.as_ref().unwrap().text.text.as_str(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn dashboard_dates_merges_requests_and_failures_by_their_own_local_week_and_month() {
    let today = Local::now().date_naive();
    let monday = today - TimeDelta::days(today.weekday().num_days_from_monday().into());
    for (unit, first) in [("Week", monday), ("Month", today.with_day(1).unwrap())] {
        let boundary = first
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .earliest()
            .unwrap()
            .timestamp();
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("bruk.db");
        let db = ProjectDatabase::open(&path).unwrap();
        for (name, minutes) in [("api", 4), ("web", 10)] {
            let project = db
                .register_project(name, temp.path().join(name), "main", "")
                .unwrap();
            let repo = format!("acme/{name}");
            let mut pulls = vec![
                pull(&repo, 7, "merged", boundary),
                pull(&repo, 8, "open", boundary),
                pull(&repo, 9, "closed", boundary),
            ];
            if name == "api" {
                pulls.push(pull(&repo, 6, "merged", boundary - 1));
            }
            save_pulls(&db, &project, pulls, true);
            save_run(
                &db,
                &project,
                boundary - 60,
                if name == "api" {
                    RunExecutionState::Failed
                } else {
                    RunExecutionState::Succeeded
                },
            );
            let event = |seconds, value: serde_json::Value| {
                db.append_run_events(
                    name,
                    project.id,
                    (boundary + seconds) * 1000,
                    &[value.to_string()],
                )
                .unwrap()
            };
            event(-60, json!({"kind":"run_started"}));
            if name == "api" {
                event(
                    -1,
                    json!({"kind":"approval_requested","gate_id":"gate","step_index":1}),
                );
            }
            event(0, json!({"kind":"questions_requested","id":"round"}));
            if name == "api" {
                event(
                    119,
                    json!({"kind":"step_finished","status":"done","step_index":1}),
                );
            }
            event(minutes * 60, json!({"kind":"answers_saved","id":"round"}));
            event(1200, json!({"kind":"run_finished"}));
        }
        drop(db);
        let mut app = start_with_db(path);
        if unit == "Month" {
            app.press("role:button[Month]").unwrap();
        }
        app.wait_for("2 requests answered · 2 questions").unwrap();
        assert!(app.screen().shows("7 min"));
        assert!(app.screen().shows("10 min"));
        assert!(app.screen().shows("0.2 h"));
        assert_merges(&app, "2", &[("api", "1"), ("web", "1")]);
        assert!(!app.screen().shows("Check #1 failed"));
        app.press("role:grid[Projects worked on] >> text:web")
            .unwrap();
        app.wait_for("1 request answered · 1 question").unwrap();
        assert!(!app.screen().shows("7 min"));
        assert!(app.screen().shows("10 min"));
        assert_merges(&app, "1", &[("web", "1")]);
        app.press("role:button[Previous period]").unwrap();
        app.wait_for("1 succeeded · 0 failed").unwrap();
        assert!(!app.screen().shows("Check #1 failed"));
        assert_merges(&app, "0", &[("web", "0")]);
        app.press("role:grid[Projects worked on] >> text:web")
            .unwrap();
        app.wait_for("Check #1 failed").unwrap();
        app.wait_for("1 request answered · 1 review").unwrap();
        assert!(app.screen().shows("2 min"));
        assert_merges(&app, "1", &[("api", "1"), ("web", "0")]);
    }
}

#[test]
fn dashboard_marks_partial_and_missing_history_and_counts_shared_pulls_once() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let now = Local::now().timestamp();
    for name in ["one", "two", "unknown"] {
        let project = db
            .register_project(name, temp.path().join(name), "main", "")
            .unwrap();
        if name == "unknown" {
            save_run(&db, &project, now, RunExecutionState::Succeeded);
        } else {
            let repo = if name == "one" {
                "acme/shared"
            } else {
                "Acme/Shared"
            };
            save_pulls(
                &db,
                &project,
                vec![pull(repo, 4, "merged", now)],
                name == "one",
            );
        }
    }
    drop(db);
    let mut app = start_with_db(path);
    app.wait_for("Partial PR history").unwrap();
    assert_merges(&app, "1+", &[("one", "1"), ("two", "1+"), ("unknown", "—")]);
    app.press("role:grid[Projects worked on] >> text:unknown")
        .unwrap();
    app.wait_for("No PR sync history").unwrap();
    assert_merges(&app, "—", &[("unknown", "—")]);
    assert!(
        app.screen()
            .shows("Request history is incomplete for this selection.")
    );
    assert!(
        !app.screen()
            .shows("No workflow requests recorded in this period.")
    );
}

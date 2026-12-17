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
    let mut view = WorkflowRunViewData::starting(&project.name, "Check", 1);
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

#[test]
fn dashboard_follows_current_work_across_periods_projects_and_a_successful_rerun() {
    use crate::common::{Gate, wait_for_run_saved};
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let wait = Gate::new(temp.path().join("wait"));
    let finish = Gate::new(temp.path().join("finish"));
    for name in ["api", "web"] {
        let repo = temp.path().join(name);
        let dir = repo.join(".agents/bruk/workflows");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("check.yaml"), format!(r#"id: check
meta: {{bruk: {{name: Check}}}}
initial: prepare
states:
  prepare:
    invoke:
      id: wait
      src: bruk.shell
      input: {{command: read _ < {}}}
      onDone: {{target: review}}
  review:
    invoke: {{id: review, src: bruk.gate, input: {{prompt: 'Ship this change?'}}, onDone: {{target: publish}}}}
  publish:
    invoke:
      id: finish
      src: bruk.shell
      input: {{command: read _ < {}}}
      onDone: {{target: done}}
  done: {{type: final}}
"#, wait.path().display(), finish.path().display())).unwrap();
        let project = db.register_project(name, &repo, "main", "").unwrap();
        save_run(
            &db,
            &project,
            super::in_last_week(),
            RunExecutionState::Failed,
        );
    }
    drop(db);
    let mut app = start_with_db(path);
    app.wait_for("label:Failed, 2").unwrap();
    assert!(app.screen().shows("No token usage in this period"));
    app.press("id:dashboard-live-run-web").unwrap();
    app.wait_for("web · Run #1").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.press("role:grid[Projects worked on] >> text:api")
        .unwrap();
    app.wait_for("label:Failed, 1").unwrap();
    assert!(!app.screen().matches("id:dashboard-live-run-web").unwrap());
    app.press("role:button[Previous period]").unwrap();
    app.wait_for("0 succeeded · 1 failed").unwrap();
    app.press("id:dashboard-tokens-run-api").unwrap();
    app.wait_for("api · Run #1").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("Last week").unwrap();
    app.press("id:dashboard-open-run-api").unwrap();
    app.wait_for("api · Run #1").unwrap();

    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-check").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.press("id:wfo-run-start").unwrap();
    app.wait_for("api · Run #2").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("label:Running, 1").unwrap();
    assert!(app.screen().matches("label:Failed, 0").unwrap());
    assert!(app.screen().shows("Last week"));
    assert!(app.screen().shows("0 succeeded · 1 failed"));
    wait.open();
    app.wait_for("label:Ready for review, 1").unwrap();
    assert!(app.screen().matches("label:Running, 0").unwrap());
    assert!(app.screen().matches("label:Needs attention, 0").unwrap());
    app.press("id:dashboard-live >> role:button").unwrap();
    app.wait_for("Ship this change?").unwrap();
    app.press("id:inbox-approve-review").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("label:Running, 1").unwrap();
    assert!(app.screen().matches("label:Ready for review, 0").unwrap());
    finish.open();
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    app.wait_for("No current work for this selection.").unwrap();
    assert!(app.screen().matches("id:dashboard-open-run-api").unwrap());
    app.press("role:grid[Projects worked on] >> text:api")
        .unwrap();
    app.wait_for("label:Failed, 1").unwrap();
    assert!(app.screen().matches("id:dashboard-live-run-web").unwrap());
    assert!(!app.screen().matches("id:dashboard-live-run-api").unwrap());
}

#[test]
fn dashboard_opens_identically_named_chats_by_id_and_keeps_deleted_usage() {
    use factory_core::{ChatEntry, ChatSession, ChatSessionStatus, ChatUsageDelta};
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("api", temp.path().join("api"), "main", "")
        .unwrap();
    let now = Local::now().timestamp();
    for (id, tokens) in [("gone", 300), ("one", 200), ("two", 100)] {
        let mut chat = ChatSession::new(
            id,
            project.id,
            "api",
            factory_types::default_provider(),
            None,
            None,
            factory_types::ProjectSandboxMode::WorkspaceWrite,
            now,
        );
        chat.title = "Build notes".into();
        chat.entries.push(ChatEntry::User {
            text: format!("Message in {id}"),
            sent_at: now,
            attachments: vec![],
        });
        if id != "two" {
            chat.status = ChatSessionStatus::Failed;
        }
        db.save_chat_session(&chat).unwrap();
        db.record_chat_usage(
            &chat,
            ChatUsageDelta {
                tokens,
                ..Default::default()
            },
            now,
        )
        .unwrap();
    }
    db.delete_chat_session("gone").unwrap();
    drop(db);
    let mut app = start_with_db(path);
    app.wait_for("label:Failed, 1").unwrap();
    assert!(
        app.screen()
            .matches("id:dashboard-usage >> text:600")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:dashboard-deleted-chat-1 >> text:300")
            .unwrap()
    );
    assert!(
        app.screen()
            .shows("Deleted chat · Usage is kept, but the transcript can’t be opened.")
    );
    assert!(
        !app.screen()
            .matches("id:dashboard-tokens-chat-gone")
            .unwrap()
    );
    app.tab_to("id:dashboard-tokens-chat-two");
    app.press_key("enter").unwrap();
    app.wait_for("Message in two").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.wait_for("id:dashboard-live-chat-one").unwrap();
    app.assert_focus_after("shift+tab", "id:dashboard-tokens-chat-one");
    app.press_key("enter").unwrap();
    app.wait_for("Message in one").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.press("id:dashboard-live-chat-one").unwrap();
    app.wait_for("Message in one").unwrap();
}

#[test]
fn dashboard_resolves_only_the_same_work_key_and_returns_to_an_expanded_list() {
    use factory_types::WorkKey;
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("api", temp.path().join("api"), "main", "")
        .unwrap();
    save_run(
        &db,
        &project,
        Local::now().timestamp(),
        RunExecutionState::Failed,
    );
    let mut run = db.get_workflow_run_by_id("api").unwrap().unwrap();
    // Same project, workflow and timestamp. Only the GitHub issue gets a
    // successful rerun. A pull request and another source share its number.
    for number in 2..=10 {
        let (source, kind, item) = match number {
            2 => ("github", WorkKind::PullRequest, 7),
            3 => ("plan", WorkKind::Issue, 7),
            10 => ("github", WorkKind::Issue, 7),
            _ => ("github", WorkKind::Issue, number),
        };
        run.id = format!("check-{number}");
        run.run_number = number;
        run.view.run_number = number;
        run.work_key = Some(WorkKey::new(ProjectSourceId::new(source), kind, item));
        if number == 10 {
            run.status = RunExecutionState::Succeeded;
            run.view.execution_state = run.status;
        }
        db.save_workflow_run(&run).unwrap();
    }
    drop(db);

    let mut app = start_with_db(path);
    app.wait_for("label:Failed, 8").unwrap();
    assert!(app.screen().shows("1 succeeded · 9 failed"));
    let older = "id:dashboard-live-run-check-2";
    assert!(!app.screen().matches(older).unwrap());
    app.press("id:dashboard-live-expand").unwrap();
    assert!(
        app.screen()
            .matches("id:dashboard-live-run-check-3")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:dashboard-live-run-check-7")
            .unwrap()
    );
    app.press(&format!("{older} >> text:Check #2 · Pull request #7"))
        .unwrap();
    app.wait_for("api · Run #2").unwrap();
    app.press_key("mod+shift+d").unwrap();
    app.wait_for(older).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("api · Run #2").unwrap();
}

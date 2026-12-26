//! Archive and restore through both entry points, across real profile reopens.
use super::run_with_report;
use crate::common::*;
use factory_core::{
    AgentProviderId, ChatSession, ChatUsageDelta, EnvScope, Exposure, ProjectDatabase,
    ProjectSandboxMode, ProjectSettings, SecretKind, SecretRecord, current_unix_seconds,
};
use std::fs;
use tempfile::TempDir;

const REGISTER: &str = "role:button[Register Project]";
const ARCHIVE: &str = "id:register-tracked-project-1-archive";
const RESTORE: &str = "id:register-archived-project-1-restore";
const REMOVE: &str = "id:register-archived-project-1-remove";
const SIDEBAR: &str = "id:sidebar-project-1";

#[test]
fn linked_and_managed_checkouts_keep_one_registration_across_quit_and_restore() {
    for managed in [false, true] {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("Bruk");
        let path = home.join("bruk.db");
        let origin = init_origin_repo(&temp.path().join("project"));
        let mut app = start_with_db(path.clone());
        app.press(REGISTER).unwrap();
        if managed {
            app.type_text("id:register-clone-source", origin.to_str().unwrap())
                .unwrap();
            app.press("role:button[Clone Repository]").unwrap();
        } else {
            app.press("id:register-mode-link").unwrap();
            app.type_text("text:Project name", "project").unwrap();
            app.type_text("text:Repository path", origin.to_str().unwrap())
                .unwrap();
            app.press("role:button[Link Project]").unwrap();
        }
        app.wait_for("Registered project 'project'").unwrap();
        let db = ProjectDatabase::open(&path).unwrap();
        let registered = db.list_projects().unwrap();
        assert_eq!(registered.len(), 1);
        let root = &registered[0].root_path;
        assert_eq!(root.starts_with(home.join("projects")), managed);
        fs::write(root.join("untracked"), "keep").unwrap();
        let alert = app.open_alert(ARCHIVE);
        let message = alert.message.unwrap();
        for phrase in [
            "automatic starts",
            "held or interrupted runs",
            root.to_str().unwrap(),
        ] {
            assert!(message.contains(phrase));
        }
        app.choose_alert("Cancel");
        app.wait_for(SIDEBAR).unwrap();
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-general").unwrap();
        app.open_alert("id:ps-general-archive");
        app.choose_alert("Archive Project");
        app.wait_for(RESTORE).unwrap();
        assert!(!app.screen().matches(SIDEBAR).unwrap());
        assert_eq!(db.list_projects().unwrap(), registered);
        assert!(db.load_project_settings(1).unwrap().unwrap().archived);
        app.press_window_close("main").unwrap();
        assert!(app.quit());
        drop(app);

        let mut app = start_with_db(path.clone());
        assert!(!app.screen().matches(SIDEBAR).unwrap());
        app.on_open_dialog(vec![root.clone()]).unwrap();
        app.press_key("mod+o").unwrap();
        app.wait_for("Archived projects").unwrap();
        app.wait_for("text:/is archived. Choose Restore/").unwrap();
        app.wait_for(if managed {
            "In Bruk folder"
        } else {
            "External clone"
        })
        .unwrap();
        app.tab_to(RESTORE);
        let alert = app.open_alert(RESTORE);
        assert!(alert.message.unwrap().contains("automatic starts off"));
        assert!(!alert.buttons.iter().any(|b| b.text == "Restore and Resume"));
        app.choose_alert("Restore");
        app.wait_for(SIDEBAR).unwrap();
        app.wait_for("Restored project “project”.").unwrap();
        app.press_window_close("main").unwrap();
        drop(app);

        let mut app = start_with_db(path);
        app.wait_for(SIDEBAR).unwrap();
        app.press(REGISTER).unwrap();
        assert!(!app.screen().matches(RESTORE).unwrap());
        assert_eq!(db.list_projects().unwrap(), registered);
        assert!(!db.load_project_settings(1).unwrap().unwrap().archived);
        assert!(db.list_all_workflow_runs().unwrap().is_empty());
        assert_eq!(fs::read(root.join("untracked")).unwrap(), b"keep");
    }
}

#[test]
fn archive_rechecks_unfinished_runs_when_confirmed() {
    let temp = TempDir::new().unwrap();
    let (mut app, db, run_id, _) = run_with_report(&temp);
    app.press(REGISTER).unwrap();
    app.open_alert(ARCHIVE);
    let mut run = db.get_workflow_run_by_id(&run_id).unwrap().unwrap();
    run.status = factory_core::RunExecutionState::Interrupted;
    run.finished_at = None;
    db.save_workflow_run(&run).unwrap();
    app.choose_alert("Archive Project");
    app.wait_for("text:/Check Run history for paused/").unwrap();
    assert!(app.screen().matches(SIDEBAR).unwrap());
    assert!(!app.screen().matches(RESTORE).unwrap());
    assert!(
        !db.load_project_settings(1)
            .unwrap()
            .is_some_and(|s| s.archived)
    );
}

#[test]
fn archived_history_usage_chat_and_bindings_survive_a_missing_checkout() {
    let temp = TempDir::new().unwrap();
    let (app, db, run, file) = run_with_report(&temp);
    drop(app);
    let path = temp.path().join("bruk.db");
    let project = db.list_projects().unwrap().pop().unwrap();
    let root = &project.root_path;
    let mut settings = ProjectSettings::empty("project", root.to_str().unwrap(), "main");
    settings.auto_start_matching_work = true;
    settings.branch_prefix = "test/".into();
    db.save_project_settings(1, &settings).unwrap();
    let secret = SecretRecord::new_keychain(
        "TOKEN",
        SecretKind::Env {
            scope: EnvScope::Project(1),
            exposure: Exposure::AgentAndSteps,
        },
        0,
    );
    db.insert_secret_row(&secret).unwrap();
    let now = current_unix_seconds();
    let mut chat = ChatSession::new(
        "first",
        1,
        "project",
        AgentProviderId::from_static("claude"),
        None,
        None,
        ProjectSandboxMode::WorkspaceWrite,
        now,
    );
    chat.title = "Earlier discussion".into();
    db.save_chat_session(&chat).unwrap();
    db.record_chat_usage(
        &chat,
        ChatUsageDelta {
            tokens: 12345,
            cost_micros: 250_000,
            ..Default::default()
        },
        now,
    )
    .unwrap();
    let usage = |app: &App| {
        app.screen()
            .accessibility(Some("id:dashboard-token-chart"))
            .unwrap()
            .unwrap()
            .value
            .unwrap()
    };
    let mut app = start_with_db(path.clone());
    app.wait_for("id:dashboard-token-chart").unwrap();
    let before = usage(&app);
    assert!(before.contains("12345 tokens"));
    app.press(REGISTER).unwrap();
    app.open_alert(ARCHIVE);
    app.choose_alert("Archive Project");
    app.wait_for(RESTORE).unwrap();
    let removal = app.open_alert(REMOVE);
    assert!(removal.message.unwrap().contains("1 artifact version"));
    assert!(removal.buttons.iter().any(|b| b.text == "Export Records…"));
    app.choose_alert("Cancel");
    app.press_window_close("main").unwrap();
    drop(app);

    let moved = temp.path().join("moved");
    fs::rename(root, &moved).unwrap();
    let mut app = start_with_db(path);
    app.wait_for("id:dashboard-token-chart").unwrap();
    assert_eq!(usage(&app), before);
    app.press("id:dashboard-tokens-chat-first").unwrap();
    app.wait_for(RESTORE).unwrap();
    assert!(!app.screen().matches(SIDEBAR).unwrap());
    let blocked = app.open_alert(RESTORE);
    assert!(blocked.message.unwrap().contains(root.to_str().unwrap()));
    assert_eq!(blocked.buttons.len(), 1);
    app.choose_alert("Close");
    assert!(db.load_project_settings(1).unwrap().unwrap().archived);
    fs::rename(moved, root).unwrap();
    let alert = app.open_alert(RESTORE);
    assert!(alert.buttons.iter().any(|b| b.text == "Restore and Resume"));
    app.choose_alert("Restore");
    app.wait_for("Earlier discussion").unwrap();
    app.wait_for("id:workspace-run-row-1").unwrap();
    let saved = db.load_project_settings(1).unwrap().unwrap();
    assert!(!saved.archived && !saved.auto_start_matching_work);
    assert_eq!(saved.branch_prefix, "test/");
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    assert!(!db.list_run_events(&run).unwrap().is_empty());
    assert_eq!(db.artifact_versions(1, &run).unwrap().len(), 1);
    assert_eq!(fs::read(file).unwrap(), b"pass");
    assert!(db.get_secret(&secret.id).unwrap().is_some());
    assert!(db.list_tombstones().unwrap().is_empty());
    assert_eq!(db.list_projects().unwrap(), [project]);
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-release").unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.wait_for("id:wf-run-state-pill").unwrap();
}

#[test]
fn removing_an_archived_project_still_needs_confirmation_and_keeps_other_projects() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let repo = init_origin_repo(&temp.path().join("one"));
    db.register_project("one", &repo, "trunk", "").unwrap();
    let other = db
        .register_project("two", temp.path().join("two"), "main", "")
        .unwrap();
    let mut app = start_with_db(path);
    app.press(REGISTER).unwrap();
    app.open_alert(ARCHIVE);
    app.choose_alert("Archive Project");
    app.wait_for(RESTORE).unwrap();
    assert!(app.screen().matches("id:sidebar-project-2").unwrap());
    let review = app.open_alert(REMOVE);
    assert!(review.message.unwrap().contains("permanently deletes"));
    app.choose_alert("Remove Project");
    app.wait_for_gone(RESTORE, RUN_WAIT).unwrap();
    assert_eq!(db.list_projects().unwrap(), [other]);
    assert!(repo.join("README.md").is_file());
}

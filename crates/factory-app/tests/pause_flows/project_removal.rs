//! Register Project, using the same completed shell workflow and local files as the run view.
use super::{launch, run_with_report};
use crate::common::*;
use factory_core::{
    AgentProviderId, ChatSession, EnvScope, Exposure, ProjectDatabase, ProjectSandboxMode,
    RunExecutionState, SecretKind, SecretRecord,
    secrets::{MemoryStore, SecretStore, keychain_account_key},
};
use factory_storage::TwoStoreSecrets;
use std::{fs, sync::Arc};
use tempfile::TempDir;

const REMOVE: &str = "id:register-tracked-project-1-actions >> role:button[Remove]";
const EXPORT: &str = "Export Records…";

fn chat(project: u64, id: &str) -> ChatSession {
    let mut chat = ChatSession::new(
        id,
        project,
        "project",
        AgentProviderId::from_static("claude"),
        None,
        None,
        ProjectSandboxMode::WorkspaceWrite,
        factory_core::current_unix_seconds(),
    );
    chat.title = "private-chat-title".into();
    chat
}

#[test]
fn cancel_and_escape_keep_history_and_only_a_fresh_confirmation_deletes() {
    let temp = TempDir::new().unwrap();
    let (app, db, run, file) = run_with_report(&temp);
    drop(app);
    let repo = temp.path().join("project");
    let checkout = repo.join("untracked.txt");
    fs::write(&checkout, "keep me").unwrap();
    let other = db
        .register_project("elsewhere", temp.path().join("other"), "main", "")
        .unwrap();
    db.save_chat_session(&chat(1, "first")).unwrap();
    db.save_chat_session(&chat(other.id, "other")).unwrap();
    let secret = SecretRecord::new_keychain(
        "PRIVATE_TOKEN",
        SecretKind::Env {
            scope: EnvScope::Project(1),
            exposure: Exposure::AgentAndSteps,
        },
        0,
    );
    db.insert_secret_row(&secret).unwrap();
    let key = keychain_account_key(&db.ensure_db_instance_id().unwrap(), &secret.id);
    let store = Arc::new(MemoryStore::new());
    store
        .set(
            &key,
            &secret.name,
            &"never-export-this-value".to_owned().into(),
        )
        .unwrap();
    let mut app = start_with_db_and_secret_store(temp.path().join("bruk.db"), store.clone());
    let records = db.audit_status(&run).unwrap().count;
    assert!(records > 0);
    assert!(db.audit_delivery_warning(Some(1)).unwrap().is_none());
    assert_eq!(db.pending_archive_count(Some(1)).unwrap(), 0);

    let unchanged = || {
        assert_eq!(db.list_projects().unwrap().len(), 2);
        assert_eq!(db.list_chat_sessions().unwrap().len(), 2);
        assert_eq!(
            db.get_workflow_run_by_id(&run).unwrap().unwrap().status,
            RunExecutionState::Succeeded
        );
        assert_eq!(db.audit_status(&run).unwrap().count, records);
        assert_eq!(fs::read(&file).unwrap(), b"pass");
        assert!(db.get_secret(&secret.id).unwrap().is_some());
        assert!(store.get(&key).unwrap().is_some());
        assert!(db.list_tombstones().unwrap().is_empty());
    };
    app.press("role:button[Register Project]").unwrap();
    let alert = app.open_alert(REMOVE);
    assert!(alert.title.unwrap().contains("“project”"));
    assert_eq!(alert.buttons[0].text, "Cancel");
    assert!(alert.cancelable);
    let message = alert.message.unwrap();
    for phrase in [
        "repository and its files stay",
        repo.to_str().unwrap(),
        "permanently deletes",
        "1 saved run",
        "1 chat",
        "1 artifact version",
        "1 project credential",
        &format!("{records} audit record"),
    ] {
        assert!(message.contains(phrase), "missing {phrase:?} in {message}");
    }
    app.choose_alert("Cancel");
    app.wait_until_idle().unwrap();
    unchanged();

    app.open_alert(REMOVE);
    // Escape closes a cancelable native alert with no action.
    app.answer_dialog(nsh_testing::DialogAnswer::Dismiss)
        .unwrap();
    app.wait_until_idle().unwrap();
    unchanged();

    let path = temp.path().join("history.json");
    app.on_pick_save_path(Some(path.clone())).unwrap();
    app.open_alert(REMOVE);
    app.choose_alert(EXPORT);
    app.wait_for("Exported project records. Choose Remove again to delete the project.")
        .unwrap();
    unchanged();
    let data = fs::read_to_string(&path).unwrap();
    let history: serde_json::Value = serde_json::from_str(&data).unwrap();
    assert_eq!(history["runs"][0]["status"], "succeeded");
    assert_eq!(history["runs"][0]["run_number"], 1);
    assert_eq!(history["chats"].as_array().unwrap().len(), 1);
    assert_eq!(history["artifacts"][0]["byte_count"], 4);
    assert_eq!(history["audit"][0]["format"], "bruk.audit.v1");
    assert_eq!(
        history["audit"][0]["records"].as_array().unwrap().len() as u64,
        records
    );
    let manifest: serde_json::Value =
        serde_json::from_str(history["audit"][0]["manifest"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(manifest["run_id"], run);
    for private in [
        "PRIVATE_TOKEN",
        "never-export-this-value",
        &secret.id,
        "private-chat-title",
        "printf pass",
        "elsewhere",
    ] {
        assert!(!data.contains(private), "exported {private}");
    }

    app.open_alert(REMOVE);
    app.choose_alert("Remove Project");
    app.wait_for_gone("id:register-tracked-project-1", RUN_WAIT)
        .unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(db.list_projects().unwrap(), vec![other]);
    assert_eq!(db.list_chat_sessions().unwrap()[0].id, "other");
    assert_eq!(db.list_chat_sessions().unwrap().len(), 1);
    assert!(db.get_workflow_run_by_id(&run).unwrap().is_none());
    assert_eq!(db.audit_status(&run).unwrap().count, 0);
    assert!(db.get_secret(&secret.id).unwrap().is_none());
    // The desktop deliberately skips in-memory stores in its Keychain worker.
    // Verify the queued account and run the same sweep with the test store enabled.
    assert_eq!(
        db.list_tombstones().unwrap(),
        [(secret.id.clone(), key.clone())]
    );
    assert_eq!(db.sweep_secret_tombstones(store.as_ref(), true).unwrap(), 1);
    assert!(store.get(&key).unwrap().is_none());
    assert!(!file.exists());
    assert_eq!(fs::read_to_string(checkout).unwrap(), "keep me");
    assert_eq!(fs::read_to_string(path).unwrap(), data);
}

#[test]
fn canceling_or_failing_to_export_keeps_the_project_and_its_records() {
    let temp = TempDir::new().unwrap();
    let (mut app, db, run, file) = run_with_report(&temp);
    app.press("role:button[Register Project]").unwrap();
    app.on_pick_save_path(None).unwrap();
    app.open_alert(REMOVE);
    app.choose_alert(EXPORT);
    app.wait_until_idle().unwrap();
    assert!(app.pending_dialog().is_none());
    assert!(db.get_workflow_run_by_id(&run).unwrap().is_some());

    let existing = temp.path().join("existing.json");
    fs::write(&existing, "keep this file").unwrap();
    app.on_pick_save_path(Some(existing.clone())).unwrap();
    app.open_alert(REMOVE);
    app.choose_alert(EXPORT);
    app.wait_for("text:/Could not export project records/")
        .unwrap();
    assert_eq!(fs::read_to_string(existing).unwrap(), "keep this file");
    assert!(app.pending_dialog().is_none());
    assert_eq!(db.list_projects().unwrap().len(), 1);
    assert!(db.get_workflow_run_by_id(&run).unwrap().is_some());
    assert!(db.audit_status(&run).unwrap().count > 0);
    assert_eq!(fs::read(file).unwrap(), b"pass");
}

#[test]
fn a_new_chat_while_reviewing_an_empty_project_requires_another_decision() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    db.register_project("empty", temp.path(), "main", "")
        .unwrap();
    let mut app = start_with_db(path);
    app.press("role:button[Register Project]").unwrap();
    let alert = app.open_alert(REMOVE);
    assert!(alert.message.unwrap().contains("0 saved runs"));
    db.save_chat_session(&chat(1, "new")).unwrap();
    app.choose_alert("Remove Project");
    app.wait_for("text:/The project changed/").unwrap();
    assert_eq!(db.list_projects().unwrap().len(), 1);
    assert_eq!(db.list_chat_sessions().unwrap().len(), 1);
    assert!(app.open_alert(REMOVE).message.unwrap().contains("1 chat"));
    app.choose_alert("Cancel");
}

#[test]
fn a_live_gate_blocks_removal_and_a_paused_run_warns_about_pending_audit_deliveries() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let mut db = ProjectDatabase::open(&path).unwrap();
    let repo = temp.path().join("repo");
    let defs = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&defs).unwrap();
    fs::write(
        defs.join("release.yaml"),
        r#"id: release
meta: {bruk: {name: Release}}
initial: Review
states:
  Review:
    invoke: {id: review, src: bruk.gate, input: {prompt: May I proceed?}, onDone: {target: done}}
  done: {type: final}
"#,
    )
    .unwrap();
    db.register_project("project", &repo, "main", "").unwrap();
    db.enable_in_memory_audit_store();
    db.save_audit_preferences(
        1,
        false,
        Some("https://example.org/v1/logs".into()),
        "Bearer test-only".to_owned().into(),
    )
    .unwrap();
    let mut app = start_with_db(path);
    launch(&mut app, 1);
    app.wait_for("Review required").unwrap();
    app.press("role:button[Register Project]").unwrap();
    let archive = "id:register-tracked-project-1-archive";
    let blocked = app.open_alert(archive);
    assert!(blocked.message.unwrap().contains("active runs and chats"));
    assert_eq!(blocked.buttons.len(), 1);
    app.choose_alert("Close");
    let alert = app.open_alert(REMOVE);
    assert!(alert.message.unwrap().contains("Active runs: 1"));
    assert!(!alert.buttons.iter().any(|b| b.text == "Remove Project"));
    app.choose_alert("Cancel");
    app.press("id:sidebar-project-1").unwrap();
    app.press("id:workspace-run-row-1").unwrap();
    app.press("id:workspace-inspector-open").unwrap();
    app.wait_for("id:wf-run-state-pill").unwrap();
    app.press_key("mod+.").unwrap();
    let run = wait_for_run_saved(&mut app, 1, RunExecutionState::Paused);
    app.press("role:button[Register Project]").unwrap();
    let blocked = app.open_alert(archive);
    assert!(blocked.message.unwrap().contains("Run history"));
    assert_eq!(blocked.buttons.len(), 1);
    app.choose_alert("Close");
    assert!(app.screen().matches("id:sidebar-project-1").unwrap());
    let alert = app.open_alert(REMOVE);
    let message = alert.message.unwrap();
    assert!(message.contains("Unfinished runs: 1"));
    assert!(message.contains("1 project credential"));
    assert!(message.contains("unresolved deliveries"));
    assert!(message.contains("deletes the queue"));
    assert!(!message.contains("Bearer test-only"));
    app.choose_alert("Cancel");
    app.wait_until_idle().unwrap();
    assert!(db.audit_delivery_warning(Some(1)).unwrap().is_some());
    app.open_alert(REMOVE);
    app.choose_alert("Remove Project");
    app.wait_for_gone("id:register-tracked-project-1", RUN_WAIT)
        .unwrap();
    assert!(db.get_workflow_run_by_id(&run).unwrap().is_none());
    assert!(db.unfinished_workflow_runs().unwrap().is_empty());
    assert!(db.audit_delivery_warning(Some(1)).unwrap().is_none());
}

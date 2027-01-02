use super::*;
use factory_core::RunExecutionState as State;

const WORKFLOW: &str = r#"id: release
meta: {bruk: {name: Release}}
initial: write
states:
  write:
    meta: {bruk: {name: Write the report}}
    invoke:
      id: writer
      src: bruk.agent
      input: {provider: claude, prompt: Write the report, conversation: true}
      onDone: {target: review}
  review:
    meta: {bruk: {name: Check the report}}
    invoke:
      id: decision
      src: bruk.gate
      input: {prompt: Check the report., revise: writer}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: write
        - target: done
  done: {type: final}
"#;

fn begin(temp: &TempDir, fake: &Fake) -> App {
    add_agents(
        &temp.path().join("factory.db"),
        &[AgentProviderId::from_static("claude")],
    );
    init_repo(&temp.path().join("project"));
    fake.script(|turn| {
        std::fs::write(turn.working_dir.join("report.txt"), "Totals\n").unwrap();
        turn.reply("I wrote the report.");
        done()
    });
    let mut app = crate::run_page::launch(temp, WORKFLOW);
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-add-note").unwrap();
    app
}

pub(crate) fn with_review(answer: impl FnOnce(&mut App)) {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = begin(&temp, &fake);
    answer(&mut app);
    wait_for_run_saved(&mut app, 1, State::Succeeded);
    assert_eq!(fake.prompt_texts().len(), 2);
}

fn write_note(app: &mut App) {
    app.press("id:rp-add-note").unwrap();
    app.type_text("id:rp-part-note", "Add the tax.").unwrap();
    app.wait_for("id:rp-change-decision >> text:1 section note")
        .unwrap();
    app.wait_for("id:wf-inspector-panel >> text:1 section note")
        .unwrap();
    app.type_text("id:rp-review-note", "General concern.")
        .unwrap();
}

const PREVIEW: &str = "1. Write the report (report.txt)\nAdd the tax.\n\nGeneral concern.";

fn preview(app: &mut App) {
    app.press("id:change-decline").unwrap();
    app.wait_until("the exact revision note on both surfaces", WAIT, |s| {
        s.texts().iter().filter(|t| **t == PREVIEW).count() == 2
    })
    .unwrap();
    app.wait_for("id:rp-change-decision >> text:/another revision/")
        .unwrap();
}

#[test]
fn send_one_review_with_the_exact_section_context_and_the_general_note_once() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = begin(&temp, &fake);
    app.tab_to("id:rp-add-note");
    app.press_key("space").unwrap();
    app.press_key("a").unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-part-note").unwrap(),
        Some("a")
    );
    app.tab_to("id:rp-remove-note");
    app.press_key("space").unwrap();
    assert!(app.has_focus_ring("id:rp-add-note"));
    write_note(&mut app);
    let field = app.screen().id("id:rp-part-note").unwrap();
    app.press_key("alt+mod+e").unwrap();
    app.wait_for("text:Written before this part changed")
        .unwrap();
    assert_eq!(app.screen().id("id:rp-part-note").unwrap(), field);
    app.press("id:rp-show-latest").unwrap();
    app.wait_for("text:No files changed in this snapshot.")
        .unwrap();
    assert!(!app.screen().matches("id:rp-part-note").unwrap());
    app.press("id:rp-back").unwrap();
    app.wait_for("text:Written before this part changed")
        .unwrap();
    app.press_key("mod+4").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for("id:rp-part-note").unwrap();
    preview(&mut app);
    app.press("id:rp-change-decision >> id:review-send")
        .unwrap();
    app.press_key("mod+1").unwrap();
    app.wait_for_within("id:review-row-3", WAIT).unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    let id = wait_for_run_saved(&mut app, 1, State::Succeeded);
    let db = ProjectDatabase::open(temp.path().join("factory.db")).unwrap();
    let run = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    assert!(db.review_drafts().unwrap().is_empty());
    assert_eq!(fake.prompt_texts().len(), 2);
    assert!(run.view.steps[1].transcript.iter().any(|entry|matches!(entry,
        factory_workflows::StepTranscriptEntry::UserSteering{message,..} if message==&format!("Requested changes: {PREVIEW}"))));
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-log-entry >> text:/Requested changes/ >> nth=0")
        .unwrap();
    let row = (0..app.screen().count("id:rp-log-entry").unwrap())
        .map(|n| format!("id:rp-log-entry >> nth={n}"))
        .find(|selector| {
            app.screen()
                .accessibility(Some(selector))
                .unwrap()
                .is_some_and(|a| a.name.contains("Requested changes"))
        })
        .unwrap();
    app.press(&row).unwrap();
    app.wait_until("accepted note in Activity", WAIT, |s| {
        s.texts().iter().any(|t| t.contains(PREVIEW))
    })
    .unwrap();
}

#[test]
fn approve_only_discards_unsent_section_notes_after_confirmation_and_success() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = begin(&temp, &fake);
    write_note(&mut app);
    let alert = app.open_alert("id:change-approve");
    assert!(alert.title.unwrap().contains("discard 1 section note"));
    app.choose_alert("Cancel");
    app.wait_for("id:rp-part-note").unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-part-note").unwrap(),
        Some("Add the tax.")
    );
    let root = temp.path().join("project");
    let dir = git(&root, &["worktree", "list", "--porcelain"])
        .lines()
        .filter_map(|s| s.strip_prefix("worktree "))
        .next_back()
        .map(PathBuf::from)
        .unwrap();
    std::fs::write(dir.join("later.txt"), "later").unwrap();
    app.open_alert("id:wf-approve-gate-btn");
    app.choose_alert("Discard and approve");
    app.wait_for("id:rp-change-decision >> text:/checkout changed/")
        .unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-part-note").unwrap(),
        Some("Add the tax.")
    );
    std::fs::remove_file(dir.join("later.txt")).unwrap();
    app.answer_dialogs_myself();
    app.press_key("mod+enter").unwrap();
    assert_eq!(app.pending_dialog().unwrap().buttons.len(), 2);
    app.choose_alert("Discard and approve");
    let id = wait_for_run_saved(&mut app, 1, State::Succeeded);
    let db = ProjectDatabase::open(temp.path().join("factory.db")).unwrap();
    let run = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let saved = serde_json::to_string(&run.view.steps).unwrap();
    assert!(saved.contains("General concern."));
    assert!(!saved.contains("Add the tax."));
    assert!(db.review_drafts().unwrap().is_empty());
}

#[test]
fn the_original_notes_reopen_on_a_held_review_and_the_accepted_answer_waits_for_resume() {
    use crate::run_page::RunWindow;
    use nsh_core::element::Root;
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = begin(&temp, &fake);
    write_note(&mut app);
    preview(&mut app);
    app.press("id:rp-change-decision >> id:review-cancel")
        .unwrap();
    app.press("id:wf-header-pause").unwrap();
    let id = wait_for_run_saved(&mut app, 1, State::Paused);
    let path = temp.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    assert_eq!(db.review_drafts().unwrap()[0].1.combined(), PREVIEW);
    drop(app);
    let run = id.clone();
    let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
        factory_store::init_with_database_path(&path, factory_runner::LocalRunner);
        factory_store::open_workflow_run_by_id(&run);
    });
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-part-note").unwrap();
    assert_eq!(
        app.screen().input_text("id:rp-part-note").unwrap(),
        Some("Add the tax.")
    );
    assert_eq!(
        app.screen().input_text("id:rp-review-note").unwrap(),
        Some("General concern.")
    );
    preview(&mut app);
    app.press("id:rp-change-decision >> id:review-send")
        .unwrap();
    app.wait_for("id:rp-change-decision >> text:Saved for resume")
        .unwrap();
    assert!(db.review_drafts().unwrap().is_empty());
    assert_eq!(fake.prompt_texts().len(), 1);
    app.press_key("mod+4").unwrap();
    app.wait_for("id:rp-saved-review >> text:Saved for resume")
        .unwrap();
    app.wait_until("saved for resume", WAIT, |s| {
        s.texts().iter().any(|t| t.contains(PREVIEW))
    })
    .unwrap();
    app.press("id:wf-header-pause").unwrap();
    app.press_key("mod+1").unwrap();
    app.wait_for_within("id:review-row-3", WAIT).unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    assert_eq!(wait_for_run_saved(&mut app, 1, State::Succeeded), id);
    assert_eq!(fake.prompt_texts().len(), 2);
}

#[test]
fn a_project_secret_typed_across_edits_is_redacted_in_a_checked_preview_and_on_disk() {
    use crate::run_page::RunWindow;
    use factory_core::secrets::{MemoryStore, SecretStore, keychain_account_key};
    use nsh_core::element::Root;
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let mut app = begin(&temp, &fake);
    app.press("id:wf-header-pause").unwrap();
    let run = wait_for_run_saved(&mut app, 1, State::Paused);
    drop(app);
    let path = temp.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.get_workflow_run_by_id(&run).unwrap().unwrap().project_id;
    let secret = factory_core::SecretRecord::new_keychain(
        "SECTION_TOKEN",
        factory_core::SecretKind::Env {
            scope: factory_core::EnvScope::Project(project),
            exposure: factory_core::Exposure::AgentAndSteps,
        },
        0,
    );
    db.insert_secret_row(&secret).unwrap();
    let store = Arc::new(MemoryStore::new());
    let key = keychain_account_key(&db.ensure_db_instance_id().unwrap(), &secret.id);
    let private = "private-section-value";
    store
        .set(&key, &secret.name, &private.to_owned().into())
        .unwrap();
    let mut app = start_window(Root::new::<RunWindow>(|| ()), move || {
        factory_store::replace_secret_store(store.clone());
        factory_store::init_with_database_path(&path, factory_runner::LocalRunner);
        factory_store::open_workflow_run_by_id(&run);
    });
    app.wait_for("id:wf-approve-gate-btn").unwrap();
    app.press_key("mod+5").unwrap();
    app.press("id:rp-add-note").unwrap();
    app.type_text("id:rp-part-note", "Check private-").unwrap();
    app.type_text("id:rp-part-note", "section-value").unwrap();
    app.paste(
        "id:rp-review-note",
        &nsh_core::PasteEvent::new(format!("General {private}")),
    )
    .unwrap();
    app.press("id:change-decline").unwrap();
    let expected = "1. Write the report (report.txt)\nCheck [secret:SECTION_TOKEN]\n\nGeneral [secret:SECTION_TOKEN]";
    app.wait_until("redacted preview", WAIT, |s| s.texts().contains(&expected))
        .unwrap();
    assert_eq!(db.review_drafts().unwrap()[0].1.combined(), expected);
    app.press("id:rp-change-decision >> id:review-send")
        .unwrap();
    app.wait_for("id:rp-change-decision >> text:Saved for resume")
        .unwrap();
    let held = db.list_held_workflow_runs().unwrap();
    let json = serde_json::to_string(&held[0].1).unwrap();
    assert!(!json.contains(private));
    assert!(json.contains("[secret:SECTION_TOKEN]"));
    assert!(db.review_drafts().unwrap().is_empty());
}

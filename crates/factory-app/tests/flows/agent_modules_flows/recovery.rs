//! Crash after an agent receives its work, before it returns a result.
//! The parent exercises the real app and a second fake agent instance.
use super::*;
use std::fs;

const CHILD: &str = "BRUK_RECOVERY_AGENT_CHILD";

#[test]
fn an_uncertain_agent_needs_a_specific_retry_after_restart() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
        fake.script(|turn| {
            fs::write(turn.working_dir.join("received"), "received").unwrap();
            std::process::exit(71);
        });
        let path = root.join("bruk.db");
        let repo = root.join("checkout");
        let workflows = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("review.yaml"),
            r#"id: review
meta: {bruk: {name: Review}}
initial: build
states:
  build:
    invoke:
      id: build
      src: bruk.shell
      input: {command: "echo started >> starts; echo built"}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.agent
      input: {provider: claude, prompt: "Review {{ steps.build.output }}"}
      onDone: {target: done}
  done: {type: final}
"#,
        )
        .unwrap();
        let mut app = start_with_claude(path.clone());
        wait_until(&mut app, "checking Claude at launch", || {
            saved_check(&path) == Some(ready_as("me@example.com"))
        });
        link_project(&mut app, "checkout", &repo);
        start_run(&mut app, "review");
        app.wait_for("the fake agent must terminate this process")
            .unwrap();
        unreachable!();
    }

    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_modules_flows::recovery::an_uncertain_agent_needs_a_specific_retry_after_restart",
            "--nocapture",
        ])
        .env(CHILD, root)
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(71),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(root.join("checkout/received").is_file());
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
    let original = db
        .workflow_journal(run.project_id, &run.id)
        .unwrap()
        .unwrap();
    assert_eq!(original.issued().len(), 1);
    let request = original.issued()[0].operation_id();
    let mut app = start_with_db(path.clone());
    wait_until(&mut app, "checking Claude at restart", || {
        saved_check(&path) == Some(ready_as("me@example.com"))
    });
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("id:inbox-held-open-run").unwrap();
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for("id:wf-recovery-check").unwrap();
    app.press("id:wf-recovery-check").unwrap();
    app.wait_for("id:wf-recovery-warning").unwrap();
    assert!(fake.prompt_texts().is_empty());
    app.open_alert(&format!("id:wf-recovery-retry-{request}"));
    app.choose_alert("Confirm Retry");
    app.wait_for("id:wf-recovery-continue").unwrap();
    assert!(fake.prompt_texts().is_empty());
    app.press("id:wf-recovery-continue").unwrap();
    assert_eq!(
        wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded),
        run.id
    );
    assert_eq!(fake.prompt_texts(), ["Review built"]);
    assert_eq!(
        fs::read_to_string(root.join("checkout/starts")).unwrap(),
        "started\n"
    );
}

const REPLY_SECRET: &str = "sample-private-value-98765";

fn restart_at_questions(
    fake: &Fake,
    root: &Path,
) -> (App, PathBuf, Arc<factory_core::secrets::MemoryStore>) {
    const QUESTIONS_CHILD: &str = "BRUK_QUESTIONS_CHILD";
    fake.script(|turn| {
        if turn.text == "Make a plan" {
            let reply = turn.bruk().call(
                "ask_questions",
                json!({"questions":[
                    {"question":"Scope?", "options":["Small","Large"]},
                    {"question":"Deadline?"}
                ]}),
            );
            assert!(reply.contains("recorded"), "{reply}");
            turn.reply("Waiting for scope.");
        } else if turn.text.contains("Small") && turn.text.contains("Friday") {
            turn.hold();
            turn.bruk().call(
                "ask_questions",
                json!({"questions":[{"question":"Time zone?", "options":[REPLY_SECRET]}]}),
            );
            turn.reply("One more question.");
        } else if turn.text.contains("Eastern") {
            turn.reply("Draft one");
        } else if turn.text.contains("Include dates") {
            turn.reply("Revised draft");
        } else {
            panic!("unexpected prompt {:?}", turn.text);
        }
        turn.usage(used(100, 20).with_cost_micros(500));
        done()
    });
    if let Some(root) = std::env::var_os(QUESTIONS_CHILD).map(PathBuf::from) {
        let path = root.join("bruk.db");
        let repo = root.join("checkout");
        let workflows = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("review.yaml"),
            r#"id: review
meta: {bruk: {name: Review}}
initial: plan
states:
  plan:
    invoke:
      id: planner
      src: bruk.agent
      input: {provider: claude, prompt: Make a plan, conversation: true}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.gate
      input: {revise: planner, prompt: "{{ steps.planner.output }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: plan
        - target: done
  done: {type: final}
"#,
        )
        .unwrap();
        let mut app = start_with_claude(path.clone());
        wait_until(&mut app, "checking Claude at launch", || {
            saved_check(&path) == Some(ready_as("me@example.com"))
        });
        link_project(&mut app, "checkout", &repo);
        start_run(&mut app, "review");
        app.press("id:sidebar-inbox-btn").unwrap();
        app.wait_for_within("id:inbox-send-answers", WAIT).unwrap();
        std::process::exit(71);
    }
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_modules_flows::recovery::workflow_questions_survive_restart_and_answers_do_not_approve_review",
            "--nocapture",
        ])
        .env(QUESTIONS_CHILD, root)
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(71),
        "{}\n{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );

    // A fresh resolver has never read the project's secret before this answer.
    use factory_core::secrets::{MemoryStore, SecretStore, keychain_account_key};
    let path = root.join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db.list_all_workflow_runs().unwrap()[0].project_id;
    let secret = factory_core::SecretRecord::new_keychain(
        "REPLY_TOKEN",
        factory_core::SecretKind::Env {
            scope: factory_core::EnvScope::Project(project),
            exposure: factory_core::Exposure::AgentAndSteps,
        },
        0,
    );
    db.insert_secret_row(&secret).unwrap();
    let store = Arc::new(MemoryStore::new());
    let key = keychain_account_key(&db.ensure_db_instance_id().unwrap(), &secret.id);
    store
        .set(&key, &secret.name, &REPLY_SECRET.to_owned().into())
        .unwrap();
    let mut app = start_with_db_and_secret_store(path.clone(), store.clone());
    wait_until(&mut app, "checking Claude at restart", || {
        saved_check(&path) == Some(ready_as("me@example.com"))
    });
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("id:inbox-answer-1", WAIT).unwrap();
    (app, path, store)
}

#[test]
fn workflow_questions_can_be_stopped_after_restart() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let (mut app, path, _) = restart_at_questions(&fake, temp.path());
    app.press("id:inbox-stop-conversation").unwrap();
    app.wait_for_gone("id:inbox-send-answers", WAIT).unwrap();
    let id = wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Stopped);
    let db = ProjectDatabase::open(&path).unwrap();
    let run = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let journal = db.workflow_journal(run.project_id, &id).unwrap().unwrap();
    assert!(journal.checkpoint().host().questions().next().is_none());
    assert!(fake.prompt_texts().is_empty());
}

#[test]
fn workflow_questions_survive_restart_and_answers_do_not_approve_review() {
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let (mut app, path, store) = restart_at_questions(&fake, temp.path());
    app.press("id:inbox-suggestion-0-0").unwrap();
    app.paste(
        "id:inbox-answer-1",
        &nsh_core::PasteEvent::new(format!("Friday {REPLY_SECRET}")),
    )
    .unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
    let checkpoint = || {
        db.workflow_journal(run.project_id, &run.id)
            .unwrap()
            .unwrap()
    };
    let revision = checkpoint().revision();
    store.set_status(factory_core::secrets::StoreStatus::Locked);
    app.press("id:inbox-send-answers").unwrap();
    app.wait_for_within("text:/Could not check project secrets/", WAIT)
        .unwrap();
    assert_eq!(checkpoint().revision(), revision);
    assert!(fake.prompt_texts().is_empty());
    store.set_status(factory_core::secrets::StoreStatus::Available);
    app.press("id:inbox-send-answers").unwrap();
    wait_until(&mut app, "agent received the redacted answer", || {
        fake.state().turn_held
    });
    let saved = serde_json::to_string(&checkpoint()).unwrap();
    for text in [&saved, &fake.prompt_texts()[0]] {
        assert!(!text.contains(REPLY_SECRET));
        assert!(text.contains("Friday [secret:REPLY_TOKEN]"));
    }
    fake.state().release_turn = true;
    app.wait_for_within("Time zone?", WAIT).unwrap();
    let saved = serde_json::to_string(&checkpoint()).unwrap();
    assert!(!saved.contains(REPLY_SECRET));
    let pending = checkpoint();
    let (_, _, questions) = pending.checkpoint().host().questions().next().unwrap();
    assert_eq!(questions[0].options, ["[secret:REPLY_TOKEN]"]);
    app.paste(
        "id:inbox-answer-0",
        &nsh_core::PasteEvent::new(format!("Eastern {REPLY_SECRET}")),
    )
    .unwrap();
    app.press("id:inbox-send-answers").unwrap();
    app.wait_for_within("id:inbox-approve-review", WAIT)
        .unwrap();
    app.wait_for("Draft one").unwrap();
    app.paste(
        "id:inbox-note-input",
        &nsh_core::PasteEvent::new("Include dates"),
    )
    .unwrap();
    app.press("id:inbox-request-changes").unwrap();
    app.wait_for("What should change?").unwrap();
    app.press("id:review-cancel").unwrap();
    assert_eq!(
        app.screen().input_text("id:inbox-note-input").unwrap(),
        Some("Include dates")
    );
    app.press("id:inbox-request-changes").unwrap();
    app.press("id:review-send").unwrap();
    app.wait_for("id:rp-page").unwrap();
    app.press_key("mod+i").unwrap();
    app.wait_for_within("Revised draft", WAIT).unwrap();
    app.paste(
        "id:inbox-note-input",
        &nsh_core::PasteEvent::new(format!("Ready {REPLY_SECRET}")),
    )
    .unwrap();
    app.press("id:inbox-approve-review").unwrap();
    let id = wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded);
    let db = ProjectDatabase::open(&path).unwrap();
    let run = db.get_workflow_run_by_id(&id).unwrap().unwrap();
    let stored = serde_json::to_string(&run.view).unwrap();
    assert!(!stored.contains(REPLY_SECRET));
    assert!(stored.contains("Ready [secret:REPLY_TOKEN]"));
    assert_eq!(run.view.usage.tokens, 4 * 120);
    assert_eq!(run.view.usage.spent_micros, 4 * 500);
    assert_eq!(run.view.steps[0].progress.tokens_used, 3 * 120);
    assert_eq!(run.view.steps[2].progress.tokens_used, 120);
    assert!(run.view.steps[0].next_callout.is_none());
    assert_eq!(fake.prompt_texts().len(), 3);
    assert!(fake.prompt_texts()[1].contains("Eastern [secret:REPLY_TOKEN]"));
    assert!(
        fake.prompt_texts()
            .iter()
            .all(|text| !text.contains(REPLY_SECRET))
    );
    assert_eq!(
        fake.state().sessions[0].resumed.as_deref(),
        Some("fake-session-1")
    );
    let transcript = format!("{:?}", run.view.steps[0].transcript);
    for text in [
        "Waiting for scope.",
        "Friday",
        "One more question.",
        "Eastern",
        "Draft one",
    ] {
        assert_eq!(transcript.matches(text).count(), 1, "{transcript}");
    }
}

/// An answer isn't lost when Claude turns out to be signed out as its session reopens. The run
/// waits with it, Claude counts as signed out and is checked again at once, and Resume sends the
/// answer once, in the same session.
#[test]
fn an_answer_waits_until_the_agent_is_signed_in_and_is_then_sent_once() {
    use factory_core::RunExecutionState as State;
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    fake.script(|turn| {
        if turn.text == "Interview" {
            let reply = turn.bruk().call(
                "ask_questions",
                json!({"questions":[{"question":"When?", "options":["Today"]}]}),
            );
            assert!(reply.contains("recorded"), "{reply}");
        } else {
            turn.reply("Ready");
        }
        done()
    });
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let repo = temp.path().join("checkout");
    write_interview(&repo);
    let mut app = start_with_claude(path.clone());
    wait_until(&mut app, "checking Claude", || {
        saved_check(&path) == Some(ready_as("me@example.com"))
    });
    link_project(&mut app, "checkout", &repo);
    start_run(&mut app, "interview");
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("id:inbox-send-answers", WAIT).unwrap();

    // Signed out in another app while the question waits.
    {
        let mut state = fake.state();
        state.login_gone = true;
        state.open_sign_outs = 1;
    }
    app.press("id:inbox-suggestion-0-0").unwrap();
    app.press("id:inbox-send-answers").unwrap();
    wait_for_run_saved(&mut app, 1, State::NeedsSignIn);
    open_held_run_from_inbox(&mut app, 1);
    wait_held(
        &mut app,
        "Needs sign-in",
        "Stopped before step 'ask': Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to resume.",
    );
    assert!(!app.screen().matches("id:wf-held-resume").unwrap());
    assert_eq!(fake.prompt_texts(), ["Interview"]);

    app.press_now("id:wf-held-open-agent").unwrap();
    sign_in_with_key(&mut app, &fake);
    app.press_window_close("preferences").unwrap();
    app.wait_for_within(
        "Everything this run needs is reachable again. Resume to go on from step 'ask', or restart it fresh.",
        WAIT,
    )
    .unwrap();
    app.press_now("id:wf-held-resume").unwrap();
    wait_for_run_saved(&mut app, 1, State::Succeeded);
    let prompts = fake.prompt_texts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[1].contains("Today"), "{prompts:?}");
    assert_eq!(
        fake.state().sessions[1].resumed.as_deref(),
        Some("fake-session-1")
    );
}

#[test]
fn workflow_questions_acknowledged_before_a_pause_survive_turn_continuation() {
    resume_first_turn(false);
}

#[test]
fn a_suspended_first_turn_cannot_reopen_under_a_different_sandbox() {
    resume_first_turn(true);
}

/// Gives the project at `repo` the workflow `interview`, one Claude step that can ask questions.
fn write_interview(repo: &Path) {
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).unwrap();
    fs::write(
        workflows.join("interview.yaml"),
        r#"id: interview
meta: {bruk: {name: Interview}}
initial: ask
states:
  ask:
    invoke:
      id: interviewer
      src: bruk.agent
      input: {provider: claude, prompt: Interview, conversation: true}
      onDone: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
}

fn resume_first_turn(change_sandbox: bool) {
    use factory_core::RunExecutionState as State;
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    fake.script(|turn| {
        if turn.text == "Interview" {
            let reply = turn.bruk().call(
                "ask_questions",
                json!({"questions":[
                    {"question":"When?", "options":["Today"]}, {"question":"Who?"}
                ]}),
            );
            assert!(reply.contains("recorded"));
            turn.hold();
            return PromptOutcome::new(StopReason::Suspended);
        }
        turn.reply("Ready");
        done()
    });
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    let repo = temp.path().join("checkout");
    write_interview(&repo);
    {
        let mut app = start_with_claude(path.clone());
        wait_until(&mut app, "checking Claude", || {
            saved_check(&path) == Some(ready_as("me@example.com"))
        });
        link_project(&mut app, "checkout", &repo);
        start_run(&mut app, "interview");
        wait_until(&mut app, "questions recorded", || fake.state().turn_held);
        app.press_key("mod+i").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Pausing…").unwrap();
        fake.state().release_turn = true;
        wait_for_run_saved(&mut app, 1, State::Paused);
        app.wait_for_within("Paused · progress saved. Safe to quit Bruk.", WAIT)
            .unwrap();
        assert!(!app.screen().matches("id:inbox-send-answers").unwrap());
    }
    if change_sandbox {
        use factory_types::ProjectSandboxMode;
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db.list_all_workflow_runs().unwrap()[0].project_id;
        let mut settings = db
            .load_project_settings(project)
            .unwrap()
            .unwrap_or_else(|| {
                factory_config::ProjectSettings::for_project(
                    "checkout",
                    repo.to_str().unwrap(),
                    "main",
                )
            });
        settings.sandbox_mode = match settings.sandbox_mode {
            ProjectSandboxMode::ReadOnly => ProjectSandboxMode::WorkspaceWrite,
            _ => ProjectSandboxMode::ReadOnly,
        };
        db.save_project_settings(project, &settings).unwrap();
    }
    let mut app = start_with_db(path);
    app.press_key("mod+i").unwrap();
    app.wait_for("Resume All Work").unwrap();
    app.press("id:inbox-pause-all").unwrap();
    if change_sandbox {
        wait_for_run_saved(&mut app, 1, State::Failed);
        assert_eq!(fake.state().sessions.len(), 1);
        return;
    }
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for_within("id:inbox-answer-1", WAIT).unwrap();
    assert_eq!(fake.prompt_texts(), ["Interview"]);
    app.press("id:inbox-suggestion-0-0").unwrap();
    app.paste("id:inbox-answer-1", &nsh_core::PasteEvent::new("The team"))
        .unwrap();
    app.press("id:inbox-send-answers").unwrap();
    wait_for_run_saved(&mut app, 1, State::Succeeded);
    let prompts = fake.prompt_texts();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("Today") && prompts[1].contains("The team"));
}

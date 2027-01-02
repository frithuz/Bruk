//! Check account choices at the provider boundary and in the UI, including after restart.
use super::*;
use factory_core::RunExecutionState;
use factory_types::{ProjectIntake, WorkKind};

fn select_account(app: &mut App, prefix: &str, name: &str) {
    let option = format!("role:option[{name}]");
    press_for(app, &format!("id:{prefix}-account-claude"), &option);
    app.press(&option).unwrap();
}

fn add_accounts(
    prefs: &mut factory_core::AppPreferences,
    provider: &AgentProviderId,
) -> (String, String) {
    let personal = prefs.add_agent_account(provider);
    prefs.rename_agent_account(&personal, "Personal").unwrap();
    let work = prefs.add_named_agent_account(provider, "Work").unwrap();
    (personal, work)
}

fn wait_for_accounts(app: &mut App, db: &ProjectDatabase) {
    wait_until(app, "all logins ready", || {
        all_accounts_ready(&db.load_preferences().unwrap().unwrap())
    });
}

#[test]
fn approval_changes_apply_to_runs_and_the_original_chat_account() {
    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let (temp, db, project) = completion_project();
    let path = temp.path().join("factory.db");
    let claude = AgentProviderId::from_static("claude");
    let mut prefs = factory_core::AppPreferences::empty();
    let (personal, work) = add_accounts(&mut prefs, &claude);
    db.save_preferences(&prefs).unwrap();
    let mut app = start_with_db(path);
    wait_for_accounts(&mut app, &db);
    let providers = |app: &mut App| {
        app.press_key("mod+shift+,").unwrap();
        press_for(app, "id:ps-tab-providers", "Available accounts");
    };
    app.press("id:sidebar-project-1").unwrap();
    providers(&mut app);
    app.press("id:ps-restrict-claude").unwrap();
    app.wait_for("Approve an account to use this provider in the project.")
        .unwrap();
    app.press("role:checkbox[Work]").unwrap();
    select_account(&mut app, "ps", "Work");
    let settings = db.load_project_settings(project).unwrap().unwrap();
    assert!(settings.account_allowed(&claude, &work));
    assert!(!settings.account_allowed(&claude, &personal));
    assert_eq!(settings.account_defaults[&claude], work);

    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-review-it").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("Inherit · Work (Project)").unwrap();
    press_for(&mut app, "id:wfo-account-claude", "role:option[Work]");
    assert!(!app.screen().matches("role:option[Personal]").unwrap());
    app.press_key("escape").unwrap();
    app.press("id:wfo-run-start").unwrap();
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);

    app.press("id:sidebar-chats-1").unwrap();
    press_for(&mut app, "id:chat-new-account", "role:option[Work]");
    assert!(!app.screen().matches("role:option[Personal]").unwrap());
    app.press_key("escape").unwrap();
    send_and_wait(&mut app, &fake, "Check this work", 2);
    providers(&mut app);
    app.press("role:checkbox[Work]").unwrap();
    app.press("role:checkbox[Personal]").unwrap();
    app.wait_for("Work needs approval for this project.")
        .unwrap();
    select_account(&mut app, "ps", "Personal");
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for("id:chat-locked-banner").unwrap();
    app.wait_for("text:/Work isn't approved/").unwrap();
    assert_eq!(fake.state().sessions.len(), 2);
    providers(&mut app);
    app.press("role:checkbox[Work]").unwrap();
    app.press("id:sidebar-chats-1").unwrap();
    send_and_wait(&mut app, &fake, "Continue the same work", 3);
    let state = fake.state();
    assert!(state.sessions.iter().all(|s| s.account == work));
    assert_eq!(
        state.sessions[2].resumed.as_ref(),
        Some(&state.sessions[1].id)
    );
}

#[test]
fn queued_accounts_are_resolved_at_start_and_overrides_last_one_run() {
    let fake = Fake::ready();
    fake.state().linked_account = Some("claude".into());
    fake.script(|turn| {
        if turn.fake.state().prompts.len() == 1 {
            turn.hold();
        }
        default_turn(turn)
    });
    let _modules = with_modules(vec![
        Arc::new(FakeModule(fake.clone())),
        Arc::new(FakeIssuesModule {
            on_list: Some(Arc::new(|mut list| {
                list.issues[0] = list.issues[0].clone().with_label("external");
                for n in [8, 9] {
                    list.issues
                        .push(Issue::new(n, "Managed", "").with_author_trusted(true));
                }
                Ok(list)
            })),
            ..FakeIssuesModule::new(false)
        }),
    ]);
    let (temp, db, project) = completion_project();
    let path = temp.path().join("factory.db");
    let claude = AgentProviderId::from_static("claude");
    let mut prefs = factory_core::AppPreferences::empty();
    let linked = prefs.add_agent_account(&claude);
    prefs.rename_agent_account(&linked, "Linked").unwrap();
    let personal = prefs.add_named_agent_account(&claude, "Personal").unwrap();
    let work = prefs.add_named_agent_account(&claude, "Work").unwrap();
    prefs.set_default_agent_account(&claude, &work).unwrap();
    db.save_preferences(&prefs).unwrap();
    let mut settings = db.load_project_settings(project).unwrap().unwrap();
    settings.max_concurrent_runs = 1;
    settings
        .approved_accounts
        .insert(claude.clone(), [personal.clone(), work.clone()].into());
    let source = settings.sources.first().unwrap().id.clone();
    let first = settings.intakes.iter().next().unwrap().id;
    settings
        .intakes
        .edit(first, |row| {
            row.filters.push(IssueFilterClause::label("external"));
            row.accounts.insert(claude.clone(), linked.clone());
        })
        .unwrap();
    let mut other = ProjectIntake::new("Managed", source, WorkKind::Issue);
    let second = other.id;
    other.workflow_name = Some("review-it".into());
    settings.intakes.add(other).unwrap();
    db.save_project_settings(project, &settings).unwrap();

    let mut app = start_with_db(path.clone());
    sync_intake(&mut app);
    wait_until(&mut app, "first eligible item running", || {
        fake.state().turn_held
    });
    assert_eq!(fake.state().sessions[0].account, work);
    let queue = db.load_project_work_queue(project).unwrap().unwrap();
    let blocked = queue.items.iter().find(|i| i.work_key.number == 7).unwrap();
    assert_eq!(blocked.intake_id, Some(first));
    assert_eq!(blocked.run_number, None);
    assert_eq!(queue.busy_slots(), 1);

    // The active issue keeps Work. The second eligible issue will use Personal.
    app.press_key("mod+shift+,").unwrap();
    app.press(&format!("id:ps-intake-edit-{second}")).unwrap();
    select_account(&mut app, "ps-intake", "Personal");
    app.press("id:ps-intake-preview").unwrap();
    app.wait_for_within("Eligible items match this intake.", WAIT)
        .unwrap();
    assert_eq!(db.load_project_work_queue(project).unwrap().unwrap(), queue);
    app.press("id:ps-rule-save").unwrap();
    app.wait_for_gone("id:ps-intake-dialog", WAIT).unwrap();
    fake.state().release_turn = true;
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    assert_eq!(fake.state().sessions[1].account, personal);
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 2);

    app.press("id:sidebar-work-queue-1").unwrap();
    app.press("id:wq-card-test-issues-issue-7").unwrap();
    app.wait_for_within("text:/Linked isn't approved/", WAIT)
        .unwrap();
    app.press("id:wq-inspector-start-now").unwrap();
    app.wait_for("Review accounts").unwrap();
    select_account(&mut app, "manual", "Work");
    app.press("role:button[Run Once]").unwrap();
    wait_for_run_saved(&mut app, 3, RunExecutionState::Succeeded);
    let saved = db.load_project_settings(project).unwrap().unwrap();
    assert_eq!(saved.intakes.get(first).unwrap().accounts[&claude], linked);
    assert_eq!(saved.intakes.get(first).unwrap().failure_streak, 0);
    assert_eq!(
        saved.intakes.get(second).unwrap().accounts[&claude],
        personal
    );
    assert_eq!(fake.state().sessions[2].account, work);
    let run = saved_run(&path, 3);
    assert_eq!(run.work_key.unwrap().number, 7);
    let accounts = run.view.accounts.unwrap();
    assert!(!accounts.automatic);
    assert_eq!(accounts.dispatches.len(), 1);
    assert_eq!(accounts.dispatches[0].account.id, work);
    // Direct Run… starts from the provider default. The intake choice stays local to the queue.
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-review-it").unwrap();
    app.press("id:wfo-inspector-run").unwrap();
    app.wait_for("Inherit · Work (Provider)").unwrap();
    select_account(&mut app, "wfo", "Personal");
    app.press("id:wfo-run-start").unwrap();
    wait_for_run_saved(&mut app, 4, RunExecutionState::Succeeded);
    assert_eq!(fake.state().sessions[3].account, personal);
    start_run(&mut app, "review-it");
    wait_for_run_saved(&mut app, 5, RunExecutionState::Succeeded);
    assert_eq!(fake.state().sessions[4].account, work);
    assert_eq!(fake.state().sessions.len(), 5);
}

/// BRUK-917: the queue starts work with a linked login without Start Now.
#[test]
fn a_linked_account_starts_queued_work_by_itself() {
    let fake = Fake::ready();
    fake.state().linked_account = Some("claude".into());
    let _modules = with_fake_and_issues(&fake);
    let (temp, db, _) = completion_project();
    let path = temp.path().join("factory.db");
    let mut prefs = factory_core::AppPreferences::empty();
    let linked = prefs.add_agent_account(&AgentProviderId::from_static("claude"));
    db.save_preferences(&prefs).unwrap();
    let mut app = start_with_db(path.clone());
    wait_for_accounts(&mut app, &db);
    assert_eq!(
        db.load_preferences().unwrap().unwrap().agent_accounts()[0].login_ownership,
        factory_module_api::agent::LoginOwnership::Linked
    );
    sync_intake(&mut app);
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let accounts = saved_run(&path, 1).view.accounts.unwrap();
    assert!(accounts.automatic);
    assert_eq!(accounts.dispatches[0].account.id, linked);
}

#[test]
fn a_confirmed_account_change_survives_restart_and_retries_only_the_held_step() {
    use factory_core::secrets::{MemoryStore, SecretStore, keychain_account_key};
    const SENTINEL: &str = "held-secret-sentinel-733";
    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let (temp, db, project) = completion_project();
    let path = temp.path().join("factory.db");
    let repo = temp.path().join("completion");
    let workflow = repo.join(".agents/bruk/workflows/review-it.yaml");
    let yaml = std::fs::read_to_string(&workflow).unwrap().replace(
        "command: echo built",
        r#"command: 'test -n "$HELD_TOKEN" && echo built >> build-count && echo built'"#,
    );
    std::fs::write(workflow, yaml).unwrap();
    let secret = factory_core::SecretRecord::new_keychain(
        "HELD_TOKEN",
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
        .set(&key, &secret.name, &SENTINEL.to_owned().into())
        .unwrap();
    let claude = AgentProviderId::from_static("claude");
    let mut prefs = factory_core::AppPreferences::empty();
    let (personal, work) = add_accounts(&mut prefs, &claude);
    db.save_preferences(&prefs).unwrap();
    let start = || start_with_db_and_secret_store(path.clone(), store.clone());
    let id = {
        let mut app = start();
        wait_for_accounts(&mut app, &db);
        fake.state().login_gone = true;
        start_run(&mut app, "review-it");
        let id = wait_for_run_saved(&mut app, 1, RunExecutionState::NeedsSignIn);
        assert_view_rebuilds_from_history(&mut app, &path, &saved_run(&path, 1));
        id
    };

    // Even a successful login check on restart can't restore a revoked approval.
    fake.state().login_gone = false;
    let mut settings = db.load_project_settings(project).unwrap().unwrap();
    settings
        .approved_accounts
        .insert(claude.clone(), [work.clone()].into());
    db.save_project_settings(project, &settings).unwrap();
    {
        let mut app = start();
        open_held_run_from_inbox(&mut app, 1);
        let action = "id:wf-held-change-account-0";
        app.wait_for_within(action, WAIT).unwrap();
        app.wait_until_idle().unwrap();
        assert!(!app.screen().matches("id:wf-held-retry-step").unwrap());
        let alert = app.open_alert(action);
        assert!(
            alert
                .message
                .unwrap()
                .contains("Claude · Work instead of Personal")
        );
        app.choose_alert("Cancel");
        assert!(
            saved_run(&path, 1)
                .view
                .accounts
                .unwrap()
                .changes
                .is_empty()
        );
        app.open_alert(action);
        app.choose_alert("Change Account");
        app.wait_for_within("id:wf-held-retry-step", WAIT).unwrap();
        let run = saved_run(&path, 1);
        assert_view_rebuilds_from_history(&mut app, &path, &run);
        let accounts = run.view.accounts.unwrap();
        assert_eq!(accounts.changes.len(), 1);
        assert_eq!(accounts.changes[0].replacement.id, work);
        assert_eq!(accounts.changes[0].after_dispatches, 1);
        assert_eq!(fake.prompt_texts(), ["Review built"]);
    }

    let mut app = start();
    open_held_run_from_inbox(&mut app, 1);
    app.wait_for_within("id:wf-held-retry-step", WAIT).unwrap();
    app.press("id:wf-held-retry-step").unwrap();
    assert_eq!(
        wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded),
        id
    );
    let run = saved_run(&path, 1);
    assert_view_rebuilds_from_history(&mut app, &path, &run);
    assert_eq!(db.list_all_workflow_runs().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(repo.join("build-count")).unwrap(),
        "built\n"
    );
    assert_eq!(fake.prompt_texts(), ["Review built", "Review built"]);
    let sessions = fake.state().sessions.clone();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].account, personal);
    assert_eq!(sessions[1].account, work);
    assert_ne!(sessions[0].id, sessions[1].id);
    assert!(sessions.iter().all(|s| s.resumed.is_none()));
    let accounts = run.view.accounts.as_ref().unwrap();
    assert_eq!(accounts.original[&claude].id, personal);
    assert_eq!(accounts.changes.len(), 1);
    assert_eq!(accounts.dispatches.len(), 2);
    assert_eq!(accounts.dispatches[0].account.id, personal);
    assert_eq!(accounts.dispatches[1].account.id, work);
    assert_eq!(accounts.dispatches[0].row, accounts.dispatches[1].row);
    assert_ne!(
        accounts.dispatches[0].attempt,
        accounts.dispatches[1].attempt
    );
    let history = "Configured · Claude · Personal\nAfter dispatch 1 (step 2) · Claude · Personal → Claude · Work\nUsed · Claude · Personal, Claude · Work";
    app.press("id:rp-technical").unwrap();
    assert!(app.screen().shows(history), "{:?}", app.screen().texts());
    let journal = db.workflow_journal(project, &id).unwrap().unwrap();
    assert!(!serde_json::to_string(&journal).unwrap().contains(SENTINEL));
    assert!(!serde_json::to_string(&run.view).unwrap().contains(SENTINEL));
    for event in db.list_run_events(&id).unwrap() {
        assert!(!event.event_json.contains(SENTINEL));
        assert!(!event.event_json.contains(&work));
    }
    let audit = String::from_utf8(db.audit_export(&id).unwrap()).unwrap();
    assert!(!audit.contains(SENTINEL));
    assert!(!audit.contains(&work));
}

#[test]
fn a_conditional_provider_is_configured_even_when_only_the_first_provider_runs() {
    let claude = Fake::ready();
    claude.script(|turn| {
        turn.reply(if turn.text.contains("include") {
            "include"
        } else {
            "skip"
        });
        done()
    });
    let codex = Fake::ready_as("codex", "Codex");
    let _modules = with_fakes(&[&claude, &codex]);
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("mixed");
    let path = temp.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let mut prefs = factory_core::AppPreferences::empty();
    let (_, claude_work) = add_accounts(&mut prefs, &AgentProviderId::from_static("claude"));
    let (_, codex_work) = add_accounts(&mut prefs, &AgentProviderId::from_static("codex"));
    db.save_preferences(&prefs).unwrap();
    let dir = repo.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("mixed.yaml"),
        r#"id: mixed
meta:
  bruk:
    name: Mixed
    inputs:
      topic: {required: true}
      review: {required: true}
initial: Plan
states:
  Plan:
    invoke:
      id: plan
      src: bruk.agent
      input: {provider: claude, prompt: "{{ inputs.topic }} {{ inputs.review }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.output == 'include'"}}
          target: Review
        - target: done
  Review:
    invoke:
      id: review
      src: bruk.agent
      input: {provider: codex, prompt: "Review {{ inputs.topic }}"}
      onDone: {target: done}
  done: {type: final}
"#,
    )
    .unwrap();
    let mut app = start_with_db(path.clone());
    wait_for_accounts(&mut app, &db);
    link_project(&mut app, "mixed", &repo);
    for (n, review, used) in [
        (1, "skip", "Claude · Work"),
        (2, "include", "Claude · Work, Codex · Work"),
    ] {
        app.press("id:sidebar-workflows-1").unwrap();
        app.wait_for("id:wfo-row-mixed").unwrap();
        app.press("id:wfo-row-mixed").unwrap();
        app.press("id:wfo-inspector-run").unwrap();
        app.wait_for("Codex account · conditional").unwrap();
        app.type_text("id:wfo-run-input-topic", "Docs").unwrap();
        app.type_text("id:wfo-run-input-review", review).unwrap();
        for provider in ["claude", "codex"] {
            press_for(
                &mut app,
                &format!("id:wfo-account-{provider}"),
                "role:option[Work]",
            );
            app.press("role:option[Work]").unwrap();
        }
        app.press("id:wfo-run-start").unwrap();
        wait_for_run_saved(&mut app, n, RunExecutionState::Succeeded);
        let history = format!("Configured · Claude · Work, Codex · Work\nUsed · {used}");
        app.press("id:rp-technical").unwrap();
        assert!(app.screen().shows(&history), "{:?}", app.screen().texts());
        let accounts = saved_run(&path, n).view.accounts.unwrap();
        assert_eq!(accounts.original.len(), 2);
        assert_eq!(accounts.dispatches.len(), n as usize);
        assert_eq!(codex.state().sessions.len(), n as usize - 1);
    }
    assert_eq!(claude.prompt_texts(), ["Docs skip", "Docs include"]);
    assert_eq!(codex.prompt_texts(), ["Review Docs"]);
    assert!(
        claude
            .state()
            .sessions
            .iter()
            .all(|session| session.account == claude_work)
    );
    assert_eq!(codex.state().sessions[0].account, codex_work);
}

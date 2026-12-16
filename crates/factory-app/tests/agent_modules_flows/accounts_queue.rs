//! Observe requests at the provider after a sync, an intake edit and a one-time override.
use super::*;
use factory_core::RunExecutionState;
use factory_types::{ProjectIntake, WorkKind};

fn select_account(app: &mut App, prefix: &str, name: &str) {
    let option = format!("role:option[{name}]");
    press_for(app, &format!("id:{prefix}-account-claude"), &option);
    app.press(&option).unwrap();
}

#[test]
fn approval_changes_apply_to_runs_and_the_original_chat_account() {
    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let (temp, db, project) = completion_project();
    let path = temp.path().join("factory.db");
    let claude = AgentProviderId::from_static("claude");
    let mut prefs = factory_core::AppPreferences::empty();
    let personal = prefs.add_agent_account(&claude);
    prefs.rename_agent_account(&personal, "Personal").unwrap();
    let work = prefs.add_named_agent_account(&claude, "Work").unwrap();
    db.save_preferences(&prefs).unwrap();
    let mut app = start_with_db(path);
    wait_until(&mut app, "both logins ready", || {
        db.load_preferences()
            .unwrap()
            .unwrap()
            .agent_accounts()
            .iter()
            .all(|a| a.automatic_eligible())
    });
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
    app.wait_for_within("text:/Bruk-managed login/", WAIT)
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

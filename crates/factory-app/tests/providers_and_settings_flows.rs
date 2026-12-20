//! Headless Native Shell UI tests for the agents in Settings › Providers, fonts, MCP, secrets,
//! and the Inbox item about the agents' move to their modules.
//!
//! The account test loads the built-in agent modules with fake ACP peers. Flows that run
//! an agent live in `agent_modules_flows.rs`.

mod common;

use factory_types::AgentProviderId;
use nsh_testing::WAIT;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

const MOVED_TITLE: &str = "Agents now run through Bruk\u{2019}s agent modules";

/// The preferences saved in `db_path` (loading migrates them, as a launch does).
fn saved_preferences(db_path: &std::path::Path) -> factory_core::AppPreferences {
    factory_core::ProjectDatabase::open(db_path)
        .unwrap()
        .load_preferences()
        .unwrap()
        .unwrap_or_else(factory_core::AppPreferences::empty)
}

/// Writes preferences into `db_path` as a Bruk that still ran the agents' CLIs saved them
/// (schema 4), with `added` on its account list besides Claude.
fn save_preferences_from_the_cli_era(db_path: &std::path::Path, added: &[AgentProviderId]) {
    let mut prefs = factory_core::AppPreferences::empty();
    // Claude was always on the list then.
    prefs.add_agent_account(&AgentProviderId::from_static("claude"));
    for provider in added {
        prefs.add_agent_account(provider);
    }
    prefs.schema_version = 4;
    factory_core::ProjectDatabase::open(db_path)
        .unwrap()
        .save_preferences(&prefs)
        .unwrap();
}

/// Picks `date` with the expiry date picker whose button is `picker`, its calendar opening on the
/// month of `opens_on`: turns to `date`'s month and presses its day, which closes the calendar.
fn pick_expiry(app: &mut App, picker: &str, opens_on: chrono::NaiveDate, date: chrono::NaiveDate) {
    use chrono::Datelike;

    app.press(&format!("id:{picker}")).unwrap();
    app.wait_for("label:Next month").unwrap();
    let months =
        (date.year() - opens_on.year()) * 12 + date.month() as i32 - opens_on.month() as i32;
    let turn = if months < 0 {
        "label:Previous month"
    } else {
        "label:Next month"
    };
    for _ in 0..months.abs() {
        app.press(turn).unwrap();
    }
    let day = format!("label:{}", date.format("%Y-%m-%d"));
    app.wait_for(&day).unwrap();
    app.press(&day).unwrap();
    app.wait_for_gone("label:Next month", WAIT).unwrap();
}

/// How many agents Project Settings › Providers lists under Available accounts.
fn project_settings_accounts(app: &nsh_testing::Headless) -> usize {
    app.screen()
        .texts()
        .iter()
        .filter(|t| t.ends_with(" · Inherited from Settings"))
        .count()
}

#[test]
fn every_agent_is_added_on_request_and_can_be_removed() {
    use factory_modules::testing::{BuiltinAgent, ModuleUnderTest};

    // Project Settings offers accounts only while their providers are available.
    let _modules = use_modules(
        BuiltinAgent::ALL
            .map(|agent| ModuleUnderTest::new(agent, agent.fake()).module())
            .into(),
    );
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    {
        let mut app = start_with_db(db_path.clone());

        // Register a project so we can also check Project Settings › Providers.
        app.press("id:dashboard-empty-register-project").unwrap();
        app.wait_for("Add a project").unwrap();
        app.press("id:register-mode-link").unwrap();
        app.type_text("text:Project name", "my-service").unwrap();
        app.type_text("text:Repository path", "/workspace/my-service")
            .unwrap();
        app.press("role:button[Link Project]").unwrap();
        app.wait_for("Registered project 'my-service'").unwrap();

        // Project Settings › Providers has no agents until one is added.
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-providers").unwrap();
        app.wait_for("Available accounts").unwrap();
        assert_eq!(project_settings_accounts(&app), 0);
        assert!(app.screen().shows("None added yet · Add one in Settings"));
        assert!(!app.screen().matches("role:radio[Codex]").unwrap());

        // Settings › Providers lists no agents, Claude included. (The main window goes back to
        // the Dashboard first: Project Settings' default provider picker shows Claude, the
        // project's default.)
        app.press_key("mod+shift+d").unwrap();
        open_provider_settings(&mut app);
        app.wait_for("No agents yet").unwrap();
        assert!(
            !app.screen()
                .matches("role:tablist[Agent accounts]")
                .unwrap()
        );
        for agent in ["Claude", "Codex", "Antigravity"] {
            assert!(
                !app.screen().matches(&format!("role:tab[{agent}]")).unwrap(),
                "{agent} is listed"
            );
        }
        assert!(
            app.screen()
                .shows("Add an agent to run workflow steps and chats.")
        );
        assert!(
            app.screen().shows(
                "Bruk runs Claude, Codex and Antigravity through its agent modules, installing and updating each agent itself."
            )
        );

        // Add Account offers every agent.
        app.press("role:button[Add Account]").unwrap();
        app.wait_for("role:menuitem[Add Claude]").unwrap();
        assert!(app.screen().shows("Add Codex"));
        assert!(app.screen().shows("Add Antigravity"));

        // Adding Claude lists it, selects it, and shows its module's page with Remove.
        app.press("role:menuitem[Add Claude]").unwrap();
        app.wait_for("Added Claude.").unwrap();
        assert!(app.screen().matches("role:tab[Claude]").unwrap());
        assert!(!app.screen().shows("No agents yet"));
        assert!(
            app.screen()
                .matches("id:prefs-claude-module-check")
                .unwrap()
        );
        assert!(app.screen().matches("id:prefs-claude-remove").unwrap());
        assert!(
            saved_preferences(&db_path)
                .agent_account("claude")
                .is_some()
        );

        // Then Codex and Antigravity; the menu shows Claude rather than adding it again.
        app.press("role:button[Add Account]").unwrap();
        app.wait_for("Show Claude").unwrap();
        app.press("role:menuitem[Add Codex]").unwrap();
        app.wait_for("Added Codex.").unwrap();
        assert!(app.screen().matches("role:tab[Codex]").unwrap());
        assert!(app.screen().matches("id:prefs-codex-module-check").unwrap());
        assert!(app.screen().matches("id:prefs-codex-remove").unwrap());
        app.press("role:button[Add Account]").unwrap();
        app.wait_for("Show Codex").unwrap();
        app.press("role:menuitem[Add Antigravity]").unwrap();
        app.wait_for("Added Antigravity.").unwrap();
        assert!(app.screen().matches("role:tab[Antigravity]").unwrap());
        assert!(
            app.screen()
                .matches("id:prefs-antigravity-module-check")
                .unwrap()
        );
        // All three accounts share one keyboard stop. The Add Account menu
        // stays a separate control, and the active entry follows its pane.
        let list = "role:tablist[Agent accounts]";
        assert_eq!(
            app.screen().count(&format!("{list} >> role:tab")).unwrap(),
            3
        );
        app.tab_to("id:prefs-tab-providers");
        app.assert_focus_after("tab", "role:tab[Antigravity]");
        app.assert_focus_after("up", "role:tab[Codex]");
        assert!(app.screen().selected("role:tab[Codex]").unwrap());
        app.wait_for("id:prefs-codex-remove").unwrap();
        app.assert_focus_after("home", "role:tab[Claude]");
        app.wait_for("id:prefs-claude-remove").unwrap();
        app.assert_focus_after("tab", "role:button[Add Account]");
        app.assert_focus_after("shift+tab", "role:tab[Claude]");
        app.assert_focus_after("end", "role:tab[Antigravity]");
        app.assert_focus_after("shift+tab", "id:prefs-tab-providers");
        assert!(app.pending_dialog().is_none());
        let saved = saved_preferences(&db_path);
        assert!(saved.agent_account("codex").is_some());
        assert!(saved.agent_account("antigravity").is_some());
        app.press_window_close("preferences").unwrap();

        // Once added, all three appear in Project Settings › Providers.
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-providers").unwrap();
        app.wait_for("Available accounts").unwrap();
        app.wait_until(
            "Project Settings to list the added agents",
            std::time::Duration::from_secs(5),
            |screen| {
                screen
                    .texts()
                    .iter()
                    .filter(|t| t.ends_with(" · Inherited from Settings"))
                    .count()
                    == 3
            },
        )
        .unwrap();
    }

    // Reopen: the added agents persisted. Remove Codex, then Claude.
    {
        let mut reopened = start_with_db(db_path.clone());
        open_provider_settings(&mut reopened);
        select_provider(&mut reopened, "role:tab[Codex]", "id:prefs-codex-remove");
        // Tab to the trigger. The native alert must offer a safe default
        // and dismiss without consuming the trigger's keyboard focus.
        reopened.answer_dialogs_myself();
        reopened.tab_to("id:prefs-codex-remove");
        reopened.press_key("space").unwrap();
        let alert = reopened.pending_dialog().unwrap();
        assert_eq!(alert.title.as_deref(), Some("Remove Codex from Bruk?"));
        assert!(alert.cancelable);
        assert_eq!(alert.buttons.len(), 2);
        assert_eq!(alert.buttons[0].style, nsh_core::DialogButtonStyle::Cancel);
        assert_eq!(
            alert.buttons[1].style,
            nsh_core::DialogButtonStyle::Destructive
        );
        reopened
            .answer_dialog(nsh_testing::DialogAnswer::Dismiss)
            .unwrap();
        assert!(saved_preferences(&db_path).agent_account("codex").is_some());
        reopened.press_key("space").unwrap();
        reopened.choose_alert("Cancel");
        assert!(saved_preferences(&db_path).agent_account("codex").is_some());
        reopened.press_key("space").unwrap();
        reopened.choose_alert("Remove");
        reopened.wait_for("Removed Codex.").unwrap();
        assert!(!reopened.screen().matches("role:tab[Codex]").unwrap());
        // The original trigger went away. Focus returns to Add Account.
        reopened.press_key("down").unwrap();
        reopened.wait_for("role:menuitem[Add Codex]").unwrap();
        reopened.press_key("escape").unwrap();
        reopened
            .wait_for_gone("role:menuitem[Add Codex]", WAIT)
            .unwrap();

        select_provider(&mut reopened, "role:tab[Claude]", "id:prefs-claude-remove");
        let alert = reopened.open_alert("id:prefs-claude-remove");
        assert_eq!(alert.title.as_deref(), Some("Remove Claude from Bruk?"));
        reopened.choose_alert("Remove");
        reopened.wait_for("Removed Claude.").unwrap();
        assert!(!reopened.screen().matches("role:tab[Claude]").unwrap());
        assert!(reopened.screen().matches("role:tab[Antigravity]").unwrap());
        reopened.press_window_close("preferences").unwrap();
    }
    let saved = saved_preferences(&db_path);
    assert!(saved.agent_account("claude").is_none());
    assert!(saved.agent_account("codex").is_none());
    assert!(saved.agent_account("antigravity").is_some());

    // Reopen again: Claude and Codex stay removed. Removing the last agent empties the list.
    let mut after_remove = start_with_db(db_path.clone());
    open_provider_settings(&mut after_remove);
    select_provider(
        &mut after_remove,
        "role:tab[Antigravity]",
        "id:prefs-antigravity-remove",
    );
    assert!(!after_remove.screen().matches("role:tab[Claude]").unwrap());
    assert!(!after_remove.screen().matches("role:tab[Codex]").unwrap());
    let alert = after_remove.open_alert("id:prefs-antigravity-remove");
    assert_eq!(
        alert.title.as_deref(),
        Some("Remove Antigravity from Bruk?")
    );
    after_remove.choose_alert("Remove");
    after_remove.wait_for("No agents yet").unwrap();
    assert!(
        !after_remove
            .screen()
            .matches("role:tablist[Agent accounts]")
            .unwrap()
    );
    after_remove.assert_focus_after("shift+tab", "id:prefs-tab-providers");
    assert!(saved_preferences(&db_path).agent_accounts().is_empty());
}

#[test]
fn upgrading_from_the_agent_clis_files_a_setup_item_until_it_is_dismissed() {
    let temp = TempDir::new().unwrap();

    // A fresh Bruk folder has nothing to say about the move.
    {
        let mut app = start_with_db(temp.path().join("fresh.db"));
        app.press_key("mod+i").unwrap();
        app.wait_for("No waiting requests · Idle").unwrap();
        assert!(!app.screen().shows(MOVED_TITLE));
    }

    // Preferences from a Bruk that ran the agents' CLIs, with Codex added.
    let db_path = temp.path().join("factory.db");
    save_preferences_from_the_cli_era(&db_path, &[AgentProviderId::from_static("codex")]);
    {
        let mut app = start_with_db(db_path.clone());
        app.press_key("mod+i").unwrap();
        app.wait_for(MOVED_TITLE).unwrap();
        assert!(
            app.screen()
                .shows("Install and sign in to each agent before its next step or chat")
        );
        // A note for each agent on the list: Claude, which was always there then, Codex as it
        // was added, and not Antigravity, which wasn't.
        assert!(app.screen().shows(
            "Claude: install it in Settings \u{203a} Providers (200 MB or more) and sign in again. Its login is its own now, apart from Claude Code's."
        ));
        assert!(app.screen().shows(
            "Codex: install it in Settings \u{203a} Providers (about 160 MB, and Node.js and pnpm if you don\u{2019}t have them). It uses your existing Codex login, unless Codex keeps it in the Keychain: then sign in again."
        ));
        // It's about every agent the user has, so it shows no one agent's badge.
        assert!(!app.screen().matches("id:inbox-why-agent-badge").unwrap());
        assert!(
            !app.screen()
                .texts()
                .iter()
                .any(|t| t.starts_with("Antigravity:")),
            "{:?}",
            app.screen().texts()
        );
        assert!(app.screen().shows(
            "Chats that ran through a CLI start a new conversation with their next message."
        ));
        assert!(
            app.screen()
                .matches("id:inbox-agents-moved-open-settings")
                .unwrap()
        );

        app.press("id:inbox-agents-moved-dismiss").unwrap();
        app.wait_for("No waiting requests · Idle").unwrap();
        assert!(!app.screen().shows(MOVED_TITLE));
    }
    assert!(
        !saved_preferences(&db_path)
            .agent_modules
            .move_notice_pending
    );

    // Dealt with, it isn't filed again.
    let mut app = start_with_db(db_path);
    app.press_key("mod+i").unwrap();
    app.wait_for("No waiting requests · Idle").unwrap();
    assert!(!app.screen().shows(MOVED_TITLE));
}

#[test]
fn the_agents_moved_item_opens_the_providers_settings_and_goes() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    // Neither Codex nor Antigravity was added, so only Claude gets a note.
    save_preferences_from_the_cli_era(&db_path, &[]);

    let mut app = start_with_db(db_path.clone());
    app.press_key("mod+i").unwrap();
    app.wait_for(MOVED_TITLE).unwrap();
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("Codex:") || t.starts_with("Antigravity:")),
        "{:?}",
        app.screen().texts()
    );

    app.press("id:inbox-agents-moved-open-settings").unwrap();
    app.wait_for("id:prefs-claude-module-check").unwrap();
    assert!(app.window_state("preferences").unwrap().is_some());
    app.press_window_close("preferences").unwrap();
    app.wait_for("No waiting requests · Idle").unwrap();
    assert!(!app.screen().shows(MOVED_TITLE));
    assert!(
        !saved_preferences(&db_path)
            .agent_modules
            .move_notice_pending
    );
}

#[test]
fn font_choices_stay_on_one_row_at_default_and_minimum_settings_widths() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("settings.db"));
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-appearance").unwrap();
    for width in [1040.0, 860.0, 760.0] {
        resize_settings(&mut app, width);
        let layout = Layout::of(app.screen());
        for font in ["ui", "mono"] {
            let id = |option| format!("id:prefs-{font}-font-{option}");
            let first = layout.edges(&id("default"));
            let mut right = first.right;
            for option in ["system", "custom", "choose"] {
                let next = layout.edges(&id(option));
                assert!(
                    next.left >= right && next.top < first.bottom && next.bottom > first.top,
                    "{font} font {option} at {width}pt: {next:?} must sit beside {first:?}"
                );
                right = next.right;
            }
            layout.assert_inside(&id("choose"), "id:prefs-surface");
        }
    }
}

#[test]
fn appearance_font_preferences_default_to_atkinson_and_persist_user_overrides() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    {
        let mut app = start_with_db(db_path.clone());
        app.press_key("mod+,").unwrap();
        app.wait_for("id:prefs-tab-appearance").unwrap();
        app.press("id:prefs-tab-appearance").unwrap();
        app.wait_for("UI font").unwrap();
        assert!(app.screen().shows("Code & monospace font"));
        assert!(
            app.screen().shows(
                "Default typeface for menus, labels, and app UI (Atkinson Hyperlegible Next)."
            )
        );
        assert!(app.screen().shows(
            "Monospace typeface for code, logs, commands, and keys (Atkinson Hyperlegible Mono)."
        ));

        // Verify native Font Panel picker triggers exist and are safe in headless tests.
        app.press("id:prefs-ui-font-choose").unwrap();
        app.press("id:prefs-mono-font-choose").unwrap();

        // Switch UI font to System and Code & monospace font to Custom("JetBrains Mono").
        app.press("id:prefs-ui-font-system").unwrap();
        app.press("id:prefs-mono-font-custom").unwrap();
        app.wait_for("id:prefs-mono-font-input").unwrap();
        app.type_text("id:prefs-mono-font-input", "JetBrains Mono")
            .unwrap();
        app.press("id:prefs-mono-font-apply").unwrap();

        app.press_window_close("preferences").unwrap();
    }

    // Verify persisted font overrides in SQLite.
    {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let saved = db.load_preferences().unwrap().unwrap();
        assert_eq!(
            saved.appearance.ui_font,
            factory_core::FontPreference::System
        );
        assert_eq!(
            saved.appearance.mono_font,
            factory_core::FontPreference::Custom("JetBrains Mono".to_owned())
        );
    }

    // Reopen app and verify custom monospace font input stays populated, then switch back to Atkinson.
    let mut reopened = start_with_db(db_path.clone());
    reopened.press_key("mod+,").unwrap();
    reopened.wait_for("id:prefs-tab-appearance").unwrap();
    reopened.press("id:prefs-tab-appearance").unwrap();
    reopened.wait_for("id:prefs-mono-font-input").unwrap();
    reopened.press("id:prefs-ui-font-default").unwrap();
    reopened.press("id:prefs-mono-font-default").unwrap();

    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let restored = db.load_preferences().unwrap().unwrap();
    assert_eq!(
        restored.appearance.ui_font,
        factory_core::FontPreference::Default
    );
    assert_eq!(
        restored.appearance.mono_font,
        factory_core::FontPreference::Default
    );
}

#[test]
fn demo_mcp_servers_show_reviewed_tools_local_startup_and_environment() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("api-gateway · Issues & intake").unwrap();
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("Demo Mode · Sample configuration").unwrap();
    assert!(!app.screen().matches("id:ps-mcp-open-file").unwrap());
    assert!(app.screen().shows("Trusted for read-only chats"));
    assert!(app.screen().shows("Off in read-only chats"));
    app.press("id:ps-mcp-review-issues").unwrap();
    use nsh_core::Checked::{False, True};
    let checked = |app: &App, id: &str| {
        app.screen()
            .accessibility_state(id)
            .unwrap()
            .checked
            .unwrap()
    };
    app.wait_for("id:ps-mcp-reads-issues-get_issue").unwrap();
    assert_eq!(checked(&app, "id:ps-mcp-reads-issues-get_issue"), True);
    assert_eq!(checked(&app, "id:ps-mcp-reads-issues-search_issues"), False);
    assert_eq!(checked(&app, "id:ps-mcp-changes-issues-create_issue"), True);
    assert_eq!(checked(&app, "id:ps-mcp-changes-issues-add_comment"), False);
    let update = "id:ps-mcp-auto-issues-project/planning-update_issue";
    let create = "id:ps-mcp-auto-issues-project/planning-create_issue";
    assert_eq!(checked(&app, update), False);
    app.press(update).unwrap();
    assert_eq!(checked(&app, update), True);
    assert_eq!(checked(&app, create), False);
    app.press("id:ps-mcp-changes-issues-update_issue").unwrap();
    app.wait_for_gone(update, WAIT).unwrap();
    app.press("id:ps-mcp-changes-issues-update_issue").unwrap();
    app.wait_for(update).unwrap();
    assert_eq!(checked(&app, update), False);
    for (group, tool) in [("reads", "search_issues"), ("changes", "add_comment")] {
        let toggle = format!("id:ps-mcp-{group}-all-issues");
        let row = format!("id:ps-mcp-{group}-issues-{tool}");
        app.press(&toggle).unwrap();
        assert_eq!(checked(&app, &row), True);
        assert_eq!(checked(&app, &toggle), True);
        app.press(&toggle).unwrap();
        assert_eq!(checked(&app, &row), False);
        assert_eq!(checked(&app, &toggle), False);
    }
    app.press("id:ps-mcp-changes-issues-add_comment").unwrap();
    app.press("id:ps-mcp-move-issues-add_comment").unwrap();
    app.wait_for("id:ps-mcp-reads-issues-add_comment").unwrap();
    assert_eq!(checked(&app, "id:ps-mcp-reads-issues-add_comment"), False);
    assert!(
        !app.screen()
            .matches("id:ps-mcp-changes-issues-add_comment")
            .unwrap()
    );
    app.wait_for("Saving with no tools selected will stop trusting this server.")
        .unwrap();
    app.press("id:ps-mcp-save-issues").unwrap();
    app.wait_for_gone("Trusted for read-only chats", WAIT)
        .unwrap();

    app.press("id:ps-mcp-review-project-docs").unwrap();
    app.wait_for("Trust command and save").unwrap();
    app.press("id:ps-mcp-reads-project-docs-search_docs")
        .unwrap();
    app.press("id:ps-mcp-save-project-docs").unwrap();
    app.wait_for("id:ps-mcp-revoke-project-docs").unwrap();
    app.press("id:ps-tab-environment").unwrap();
    app.wait_for("id:ps-mcp-needed-row-ISSUES_TOKEN").unwrap();
    assert!(
        app.screen()
            .matches("id:ps-mcp-needed-row-LOG_LEVEL")
            .unwrap()
    );
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("id:ps-mcp-revoke-project-docs").unwrap();
    assert!(!app.screen().matches("id:ps-mcp-revoke-issues").unwrap());
}

#[test]
fn demo_mcp_examples_leave_registered_projects_and_their_files_alone() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("widget");
    std::fs::create_dir(&repo).unwrap();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let project = db.register_project("widget", &repo, "main", "").unwrap();
    let before = db.load_project_settings(project.id).unwrap();
    {
        let mut app = start_with_demo_db(db_path.clone());
        app.press_key("mod+shift+,").unwrap();
        app.wait_for("api-gateway · Issues & intake").unwrap();
        assert!(!app.screen().shows("widget"));
        app.press("id:ps-tab-mcp-servers").unwrap();
        app.wait_for("id:ps-mcp-revoke-issues").unwrap();
        app.press("id:ps-mcp-revoke-issues").unwrap();
        app.wait_for_gone("Trusted for read-only chats", WAIT)
            .unwrap();
    }
    assert_eq!(db.load_project_settings(project.id).unwrap(), before);
    assert!(!repo.join(".agents/mcp_config.json").exists());
    assert!(!repo.join(".mcp.json").exists());
    std::fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"wiki":{"url":"https://wiki.example/mcp"}}}"#,
    )
    .unwrap();
    // The repository's file only applies to the real project.
    let mut prefs = db.load_preferences().unwrap().unwrap();
    prefs.demo_mode = false;
    db.save_preferences(&prefs).unwrap();
    let mut app = start_with_db(db_path);
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("widget · Issues & intake").unwrap();
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("id:ps-mcp-review-wiki").unwrap();
    assert!(app.screen().matches("id:ps-mcp-open-file").unwrap());
    assert!(!app.screen().matches("id:ps-mcp-review-issues").unwrap());
}

#[test]
fn project_mcp_servers_come_from_the_repository_file_without_approval() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("mcp-service");
    std::fs::create_dir_all(repo.join(".agents")).unwrap();
    std::fs::write(
        repo.join(".agents/mcp_config.json"),
        r#"{"mcpServers":{"playwright":{"command":"npx","args":["-y","@playwright/mcp"],"env":{"LOG_LEVEL":"debug","GITHUB_TOKEN":"${GITHUB_TOKEN}"}},"docs":{"url":"https://docs.example/mcp","headers":{"Authorization":"Bearer ${DOCS_TOKEN}","X-Api-Key":"sk-written-out"}},"old":{"command":"old-server","disabled":true}}}"#,
    )
    .unwrap();

    let mut app = start_with_db(db_path.clone());
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "mcp-service").unwrap();
    app.type_text("text:Repository path", &repo.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'mcp-service'").unwrap();

    app.press_key("mod+shift+,").unwrap();
    app.wait_for("mcp-service · Issues & intake").unwrap();
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("Project servers").unwrap();
    // The file's path, and a button that opens it.
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.ends_with("mcp-service/.agents/mcp_config.json")),
        "{:?}",
        app.screen().texts()
    );
    assert!(app.screen().matches("id:ps-mcp-open-file").unwrap());
    // Each server as the file defines it.
    assert!(app.screen().shows("npx -y @playwright/mcp"));
    assert!(app.screen().shows("https://docs.example/mcp"));
    assert!(app.screen().shows("old-server"));
    assert_eq!(app.screen().count("id:ps-mcp-server-disabled").unwrap(), 1);
    // Env variables and headers by name; values only where they're written with ${VAR}.
    assert!(app.screen().shows("GITHUB_TOKEN=${GITHUB_TOKEN}"));
    assert!(app.screen().shows("LOG_LEVEL=•••"));
    assert!(app.screen().shows("Authorization: Bearer ${DOCS_TOKEN}"));
    assert!(app.screen().shows("X-Api-Key: •••"));
    assert!(
        !app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("sk-written-out"))
    );
    assert!(app.screen().shows("Needs DOCS_TOKEN"));
    // The repository still defines the servers. Trust is separate and local to this project.
    assert!(!app.screen().matches("id:ps-mcp-approve").unwrap());
    assert!(!app.screen().matches("id:mcp-add-server").unwrap());
    assert!(!app.screen().matches("id:ps-mcp-file-error").unwrap());
    assert!(!app.screen().matches("id:ps-mcp-server-error").unwrap());

    app.press("id:ps-mcp-review-docs").unwrap();
    app.wait_for("Connect and list tools").unwrap();
    app.press("id:ps-mcp-list-docs").unwrap();
    app.wait_for("Set DOCS_TOKEN in Project Settings › Environment before loading tools.")
        .unwrap();
    assert!(!app.screen().matches("id:ps-mcp-save-docs").unwrap());
}

fn request_tracker_tools(
    temp: &TempDir,
    repo: &std::path::Path,
) -> (App, factory_core::ProjectDatabase, factory_types::Project) {
    let server = factory_test_peer::Peer::McpDiscovery
        .install(temp.path())
        .unwrap();
    let config = serde_json::json!({"mcpServers":{"tracker":{
        "command":server, "env":{"TEAM":"${TEAM:-example}"}
    }}});
    std::fs::write(repo.join(".mcp.json"), config.to_string()).unwrap();
    let db_path = temp.path().join("factory.db");
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let project = db.register_project("helpdesk", repo, "main", "").unwrap();
    let mut app = start_with_db(db_path);
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("helpdesk · Issues & intake").unwrap();
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("id:ps-mcp-review-tracker").unwrap();
    app.press("id:ps-mcp-review-tracker").unwrap();
    app.wait_for("Start and list tools").unwrap();
    assert!(!repo.join("starts").exists());
    assert!(!repo.join("requests").exists());
    app.press("id:ps-mcp-list-tracker").unwrap();
    (app, db, project)
}

fn assert_discovery_stopped(app: &mut App, repo: &std::path::Path) {
    use factory_types::child_process::DEFAULT_GRACE;

    let starts = std::fs::read_to_string(repo.join("starts")).unwrap();
    let pid = starts.trim().parse::<u32>().expect("exactly one discovery");
    // The supervisor retains the PID through the process group's kill grace.
    app.poll_until(
        &format!("discovery server {pid} to be reaped"),
        DEFAULT_GRACE + std::time::Duration::from_secs(2),
        |_| {
            !std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .output()
                .unwrap()
                .status
                .success()
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("requests")).unwrap(),
        "initialize\nnotifications/initialized\ntools/list\ntools/list\n"
    );
}

#[test]
fn rejected_mcp_discovery_exposes_no_private_diagnostic_or_partial_grant() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("helpdesk");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("reject-page"), []).unwrap();
    let (mut app, db, project) = request_tracker_tools(&temp, &repo);
    app.wait_for("The server rejected tool discovery. Check its settings and credentials.")
        .unwrap();
    assert!(
        !app.screen()
            .texts()
            .join(" ")
            .contains("private tracker diagnostic")
    );
    assert!(!app.screen().matches("id:ps-mcp-save-tracker").unwrap());
    assert!(
        !app.screen()
            .matches("id:ps-mcp-reads-tracker-get_issue")
            .unwrap()
    );
    assert!(
        db.load_project_settings(project.id)
            .unwrap()
            .is_none_or(|s| s.chat_mcp_trust.is_empty())
    );
    assert_discovery_stopped(&mut app, &repo);
}

#[test]
fn local_mcp_discovery_waits_for_consent_and_saves_only_selected_tools() {
    use factory_config::mcp::ChatToolEffect;
    use nsh_core::Checked::{False, True};
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("helpdesk");
    std::fs::create_dir(&repo).unwrap();
    let agents = repo.join(".agents/bruk/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("planning.md"), "---\nname: Planning\nsandbox: read_only\ntools:\n  allow: [mcp__tracker__get_issue, mcp__tracker__create_issue]\n---\nPlan the work.").unwrap();
    let (mut app, db, project) = request_tracker_tools(&temp, &repo);
    let read = "id:ps-mcp-reads-tracker-get_issue";
    let write = "id:ps-mcp-changes-tracker-create_issue";
    let other = "id:ps-mcp-changes-tracker-mystery";
    app.wait_for(read).unwrap();
    for row in [read, write, other] {
        assert_eq!(
            app.screen().accessibility_state(row).unwrap().checked,
            Some(False)
        );
    }
    app.press(read).unwrap();
    let exception = "id:ps-mcp-auto-tracker-project/planning-create_issue";
    assert!(!app.screen().matches(exception).unwrap());
    app.press(write).unwrap();
    app.wait_for(exception).unwrap();
    assert_eq!(
        app.screen().accessibility_state(exception).unwrap().checked,
        Some(False)
    );
    app.press(exception).unwrap();
    assert_eq!(
        app.screen().accessibility_state(read).unwrap().checked,
        Some(True)
    );
    app.press("id:ps-mcp-save-tracker").unwrap();
    app.wait_for("Trusted for read-only chats").unwrap();
    let saved_trust = || {
        db.load_project_settings(project.id)
            .unwrap()
            .unwrap()
            .chat_mcp_trust
    };
    let trust = saved_trust();
    assert_eq!(
        trust["tracker"].effect("get_issue"),
        Some(ChatToolEffect::ReadOnly)
    );
    assert_eq!(
        trust["tracker"].effect("create_issue"),
        Some(ChatToolEffect::Mutation)
    );
    assert_eq!(trust["tracker"].effect("mystery"), None);
    assert_eq!(trust["tracker"].agent_write_count(), 1);
    app.wait_for("Saved agent exceptions · 1").unwrap();
    app.press("id:ps-mcp-review-tracker").unwrap();
    app.wait_for(read).unwrap();
    assert_eq!(
        app.screen().accessibility_state(exception).unwrap().checked,
        Some(True)
    );
    app.press(exception).unwrap();
    app.press("id:ps-mcp-save-tracker").unwrap();
    app.wait_for_gone(exception, WAIT).unwrap();
    assert_eq!(saved_trust()["tracker"].agent_write_count(), 0);
    app.press("id:ps-mcp-review-tracker").unwrap();
    app.wait_for(read).unwrap();
    assert_eq!(
        app.screen().accessibility_state(read).unwrap().checked,
        Some(True)
    );
    app.press("id:ps-mcp-revoke-tracker").unwrap();
    app.wait_for_gone("Trusted for read-only chats", WAIT)
        .unwrap();
    assert!(saved_trust().is_empty());
    assert_discovery_stopped(&mut app, &repo);
}

#[test]
fn an_mcp_file_that_doesnt_parse_shows_a_banner_naming_its_line() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("broken-mcp");
    std::fs::create_dir_all(&repo).unwrap();
    // The comma after "a"'s entry is missing.
    std::fs::write(
        repo.join(".mcp.json"),
        "{\n  \"mcpServers\": {\n    \"a\": {\"command\": \"x\"}\n    \"b\": {\"command\": \"y\"}\n  }\n}\n",
    )
    .unwrap();

    let mut app = start_with_db(db_path.clone());
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "broken-mcp").unwrap();
    app.type_text("text:Repository path", &repo.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'broken-mcp'").unwrap();

    app.press_key("mod+shift+,").unwrap();
    app.wait_for("broken-mcp · Issues & intake").unwrap();
    app.press("id:ps-tab-mcp-servers").unwrap();
    app.wait_for("id:ps-mcp-file-error").unwrap();
    assert!(app.screen().shows(".mcp.json, line 4"));
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.starts_with("The file isn't valid JSON: ")
                && t.ends_with("until then none of its servers load.")),
        "{:?}",
        app.screen().texts()
    );
    // The file can still be opened to fix it.
    assert!(app.screen().matches("id:ps-mcp-open-file").unwrap());
}

#[test]
fn project_settings_refuses_a_branch_prefix_git_cant_name_a_branch_with() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("prefix-demo");
    std::fs::create_dir_all(&repo).unwrap();
    let saved_prefix = || {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let project = db.list_projects().unwrap().remove(0);
        db.load_project_settings(project.id)
            .unwrap()
            .map(|settings| settings.branch_prefix)
    };

    let mut app = start_with_db(db_path.clone());
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "prefix-demo").unwrap();
    app.type_text("text:Repository path", &repo.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'prefix-demo'").unwrap();

    app.press_key("mod+shift+,").unwrap();
    app.wait_for("prefix-demo · Issues & intake").unwrap();
    app.press("id:ps-tab-general").unwrap();
    app.wait_for("id:ps-general-prefix").unwrap();
    // Each edit redraws the field, so a whole prefix goes in as one paste.
    app.clear("id:ps-general-prefix").unwrap();
    app.paste("id:ps-general-prefix", &nsh_core::PasteEvent::new("bot-"))
        .unwrap();
    assert_eq!(saved_prefix().as_deref(), Some("bot-"));

    // A space can't go in a branch name: the prefix stays as it was, and Project Settings says
    // why.
    app.paste("id:ps-general-prefix", &nsh_core::PasteEvent::new(" b/"))
        .unwrap();
    app.wait_for(
        "branch prefix 'bot- b/' doesn't make a valid git branch name, as in 'bot- b/chat-sample'",
    )
    .unwrap();
    assert_eq!(saved_prefix().as_deref(), Some("bot-"));
}

fn open_audit_settings(app: &mut App, project: u64) {
    app.press(&format!("id:sidebar-project-{project}")).unwrap();
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("id:ps-tab-general").unwrap();
    app.press("id:ps-tab-general").unwrap();
    app.wait_for("id:ps-audit-save").unwrap();
}

#[test]
fn personal_audit_settings_are_explicit_per_project_and_persist_without_a_git_origin() {
    use nsh_core::Checked::{False, True};
    const IDENTITY: &str = "id:ps-audit-identity";
    const DELIVERY: &str = "id:ps-audit-delivery";
    const ENDPOINT: &str = "id:ps-audit-endpoint";
    const AUTH: &str = "id:ps-audit-authorization";
    const URL: &str = "https://logs.example.org/v1/logs";
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    {
        let db = factory_core::ProjectDatabase::open(&path).unwrap();
        for name in ["first", "second"] {
            let root = temp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            db.register_project(name, root, "main", "").unwrap();
        }
    }
    let checked = |app: &App, id| {
        app.screen()
            .accessibility_state(id)
            .unwrap()
            .checked
            .unwrap()
    };
    let save = |app: &mut App| {
        app.press("id:ps-audit-save").unwrap();
        app.wait_for("id:ps-audit-saved").unwrap();
    };
    {
        let mut app = start_with_db(path.clone());
        open_audit_settings(&mut app, 1);
        assert_eq!(checked(&app, IDENTITY), False);
        assert_eq!(checked(&app, DELIVERY), False);
        assert!(!app.screen().matches(ENDPOINT).unwrap());
        app.press(IDENTITY).unwrap();
        assert!(app.screen().shows("Local only"));
        save(&mut app);
        app.wait_for("Personal · Git identity on · Local only")
            .unwrap();
        app.press(IDENTITY).unwrap();
        app.press(DELIVERY).unwrap();
        app.wait_for(AUTH).unwrap();
        app.type_text(ENDPOINT, "http://insecure.example.org")
            .unwrap();
        app.type_text(AUTH, "Bearer synthetic-secret").unwrap();
        assert!(!app.screen().shows("Bearer synthetic-secret"));
        app.press("id:ps-audit-save").unwrap();
        app.wait_for("id:ps-audit-error").unwrap();
        assert!(app.screen().texts().iter().any(|s| s.contains("/v1/logs")));
        assert_eq!(app.screen().input_text(AUTH).unwrap(), Some(""));
        app.clear(ENDPOINT).unwrap();
        app.type_text(ENDPOINT, URL).unwrap();
        app.press("id:ps-audit-save").unwrap();
        app.wait_for("id:ps-audit-error").unwrap();
        assert!(
            app.screen()
                .texts()
                .iter()
                .any(|s| s.contains("complete Authorization"))
        );
        app.type_text(AUTH, "Bearer synthetic-secret").unwrap();
        save(&mut app);
        app.wait_for(&format!("Personal · Git identity off · {URL}"))
            .unwrap();
        assert_eq!(app.screen().input_text(AUTH).unwrap(), Some(""));
        app.type_text(AUTH, "Bearer replacement").unwrap();
        save(&mut app);
        assert_eq!(app.screen().input_text(AUTH).unwrap(), Some(""));
        // A blank header keeps the saved credential for an unchanged endpoint.
        app.press(IDENTITY).unwrap();
        save(&mut app);
        app.type_text(AUTH, "Bearer unsaved").unwrap();
        open_audit_settings(&mut app, 2);
        assert_eq!(checked(&app, IDENTITY), False);
        assert_eq!(checked(&app, DELIVERY), False);
        app.press(DELIVERY).unwrap();
        assert_eq!(app.screen().input_text(ENDPOINT).unwrap(), Some(""));
        assert_eq!(app.screen().input_text(AUTH).unwrap(), Some(""));
    }
    {
        let mut app = start_with_db(path.clone());
        open_audit_settings(&mut app, 1);
        assert_eq!(checked(&app, IDENTITY), True);
        assert_eq!(checked(&app, DELIVERY), True);
        assert_eq!(app.screen().input_text(ENDPOINT).unwrap(), Some(URL));
        assert_eq!(app.screen().input_text(AUTH).unwrap(), Some(""));
        app.press(DELIVERY).unwrap();
        save(&mut app);
        app.wait_for("Personal · Git identity on · Local only")
            .unwrap();
    }
    let mut app = start_with_db(path);
    open_audit_settings(&mut app, 1);
    assert_eq!(checked(&app, IDENTITY), True);
    assert_eq!(checked(&app, DELIVERY), False);
    app.press(DELIVERY).unwrap();
    assert_eq!(app.screen().input_text(ENDPOINT).unwrap(), Some(""));
}

#[test]
fn invalid_organization_settings_supersede_an_open_personal_audit_editor() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bruk.db");
    factory_core::ProjectDatabase::open(&path)
        .unwrap()
        .register_project("app", temp.path(), "main", "")
        .unwrap();
    let mut app = start_with_db(path);
    open_audit_settings(&mut app, 1);
    app.press("id:ps-audit-identity").unwrap();
    let evidence = temp.path().join("Evidence");
    std::fs::create_dir_all(&evidence).unwrap();
    std::fs::write(evidence.join("settings.json"), "{}").unwrap();
    app.press("id:ps-audit-save").unwrap();
    app.wait_for("id:ps-audit-managed").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|s| s.contains("Invalid evidence settings"))
    );
    assert!(!app.screen().matches("id:ps-audit-delivery").unwrap());
    assert!(!app.screen().matches("id:ps-audit-save").unwrap());
    std::fs::remove_file(evidence.join("settings.json")).unwrap();
    app.press("id:ps-audit-reload").unwrap();
    app.wait_for("id:ps-audit-save").unwrap();
    assert!(app.screen().shows("Local only"));
}

#[test]
fn secrets_preferences_and_project_environment_flows() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    let repo = temp.path().join("secret-demo");
    std::fs::create_dir_all(&repo).unwrap();

    let mut app = start_with_db(db_path.clone());

    // Register a project first.
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "secret-demo").unwrap();
    app.type_text("text:Repository path", &repo.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'secret-demo'").unwrap();

    // Open Preferences -> Secrets tab and add an App Env secret.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for("id:prefs-secrets-store-status").unwrap();
    assert!(app.screen().shows("Keychain available"));

    app.press("id:prefs-secrets-add-app-btn").unwrap();
    app.wait_for("id:prefs-secrets-app-name-input").unwrap();
    app.type_text("id:prefs-secrets-app-name-input", "SHARED_API_TOKEN")
        .unwrap();
    app.type_text(
        "id:prefs-secrets-app-value-input",
        "sk_live_app_secret_99887766",
    )
    .unwrap();
    app.press("id:prefs-secrets-app-save").unwrap();
    app.wait_for("Saved app secret 'SHARED_API_TOKEN' in Keychain.")
        .unwrap();
    assert!(app.screen().shows("SHARED_API_TOKEN"));
    // Plaintext secret value must NEVER be shown on screen.
    assert!(!app.screen().shows("sk_live_app_secret_99887766"));

    // Open Project Settings -> Environment via the Project menu shortcut (⇧⌘,).
    app.press_window_close("preferences").unwrap();
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("secret-demo · Issues & intake").unwrap();
    app.press("id:ps-tab-environment").unwrap();
    app.wait_for("Inherited from App Secrets").unwrap();
    assert!(app.screen().shows("SHARED_API_TOKEN"));

    // Exclude the inherited App secret for this project, then add a project secret.
    app.press("id:ps-inherited-exclude").unwrap();
    app.wait_for("Excluded in this project").unwrap();

    app.press("id:ps-env-add-btn").unwrap();
    app.wait_for("id:ps-env-key-input").unwrap();
    app.type_text("id:ps-env-key-input", "PROJ_SECRET_KEY")
        .unwrap();
    app.type_text("id:ps-env-value-input", "proj_super_secret_55443322")
        .unwrap();
    app.press("id:ps-env-secret-checkbox").unwrap();
    app.press("id:ps-env-save").unwrap();
    app.wait_for("Saved secret 'PROJ_SECRET_KEY' in Keychain.")
        .unwrap();
    assert!(app.screen().shows("PROJ_SECRET_KEY"));
    assert!(!app.screen().shows("proj_super_secret_55443322"));

    // Verify SQLite stores metadata only and zero plaintext secret bytes!
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let records = db.list_secrets().unwrap();
    assert_eq!(records.len(), 2);
    let raw_db_bytes = std::fs::read(&db_path).unwrap();
    let raw_db_text = String::from_utf8_lossy(&raw_db_bytes);
    assert!(!raw_db_text.contains("sk_live_app_secret_99887766"));
    assert!(!raw_db_text.contains("proj_super_secret_55443322"));
}

#[test]
fn replacing_and_deleting_an_app_secret_finish_once_the_keychain_is_done() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    let mut app = start_with_db(db_path.clone());

    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-secrets-add-app-btn").unwrap();
    app.wait_for("id:prefs-secrets-app-name-input").unwrap();
    app.type_text("id:prefs-secrets-app-name-input", "ROTATING_TOKEN")
        .unwrap();
    app.type_text("id:prefs-secrets-app-value-input", "first_value_00001111")
        .unwrap();
    app.press("id:prefs-secrets-app-save").unwrap();
    app.wait_for("Saved app secret 'ROTATING_TOKEN' in Keychain.")
        .unwrap();
    // The form closes once the secret is saved.
    app.wait_for_gone("id:prefs-secrets-app-name-input", WAIT)
        .unwrap();

    let id = factory_core::ProjectDatabase::open(&db_path)
        .unwrap()
        .list_secrets()
        .unwrap()[0]
        .id
        .clone();

    // Update… opens with the value empty: Bruk never shows it. Saving nothing new is refused.
    app.press("id:prefs-secret-update-ROTATING_TOKEN").unwrap();
    app.wait_for("id:prefs-secret-update-input").unwrap();
    assert_eq!(
        app.screen()
            .input_text("id:prefs-secret-update-input")
            .unwrap(),
        Some("")
    );
    app.press("id:prefs-secret-update-save").unwrap();
    app.wait_for("Enter the new value.").unwrap();

    app.type_text("id:prefs-secret-update-input", "second_value_22223333")
        .unwrap();
    app.press("id:prefs-secret-update-save").unwrap();
    app.wait_for("Updated 'ROTATING_TOKEN'.").unwrap();
    app.wait_for_gone("id:prefs-secret-update-input", WAIT)
        .unwrap();
    // Neither the row nor the stored metadata keeps a value fragment.
    assert!(!app.screen().shows("3333"));
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let records = db.list_secrets().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, id);
    assert!(
        !serde_json::to_string(&records[0])
            .unwrap()
            .contains("…3333")
    );

    // With the value left empty, Update… changes only the expiry date.
    let today = factory_core::secrets::local_today();
    let later = today + chrono::Days::new(40);
    app.press("id:prefs-secret-update-ROTATING_TOKEN").unwrap();
    app.wait_for("id:prefs-secret-update-expiry").unwrap();
    assert!(app.screen().shows("No expiry date"));
    pick_expiry(&mut app, "prefs-secret-update-expiry", today, later);
    app.wait_for(&format!(
        "Expires {}",
        factory_core::secrets::format_expiry_date(later)
    ))
    .unwrap();
    app.press("id:prefs-secret-update-save").unwrap();
    app.wait_for("Updated the expiry date of 'ROTATING_TOKEN'.")
        .unwrap();
    app.wait_for(&format!(
        "Expires {}",
        factory_core::secrets::format_expiry_date(later)
    ))
    .unwrap();
    let record = db.get_secret(&id).unwrap().unwrap();
    assert_eq!(record.expires_on, Some(later));
    assert!(!serde_json::to_string(&record).unwrap().contains("…3333"));

    app.press("id:prefs-secret-delete-ROTATING_TOKEN").unwrap();
    app.wait_for("Deleted secret 'ROTATING_TOKEN'.").unwrap();
    assert!(db.list_secrets().unwrap().is_empty());
    // Its Keychain item went too, so nothing is left for the next launch to sweep.
    assert!(db.list_tombstones().unwrap().is_empty());
}

/// Credentials of every kind, from Settings › Secrets: each kind is the row's badge, an expiry
/// date shows how soon it comes, a project's GitHub sign-in offers only GitHub tokens, and
/// updating a token in place preserves the project’s selection (BRUK-203).
#[test]
fn credentials_of_any_kind_show_when_they_expire_and_take_new_values_in_place() {
    use factory_core::secrets::{CredentialKind, format_expiry_date};
    use nsh_core::PasteEvent;

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    let repo = temp.path().join("token-demo");
    std::fs::create_dir_all(&repo).unwrap();
    let today = factory_core::secrets::local_today();
    let in_five_days = today + chrono::Days::new(5);
    let yesterday = today - chrono::Days::new(1);
    let next_year = today + chrono::Days::new(365);

    let mut app = start_with_db(db_path.clone());
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", "token-demo").unwrap();
    app.type_text("text:Repository path", &repo.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'token-demo'").unwrap();

    // A GitHub token that expires in five days, then an API key that expired yesterday.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for("No credentials saved yet.").unwrap();
    app.press("id:prefs-secrets-add-credential-btn").unwrap();
    app.wait_for("id:prefs-secrets-credential-name-input")
        .unwrap();
    app.type_text("id:prefs-secrets-credential-name-input", "Work GitHub")
        .unwrap();
    app.paste(
        "id:prefs-secrets-credential-value-input",
        &PasteEvent::new("ghp_first_value_1111"),
    )
    .unwrap();
    pick_expiry(
        &mut app,
        "prefs-secrets-credential-expiry",
        today,
        in_five_days,
    );
    app.press("id:prefs-secrets-credential-save").unwrap();
    app.wait_for("Saved GitHub token 'Work GitHub' in Keychain.")
        .unwrap();
    app.wait_for_gone("id:prefs-secrets-credential-name-input", WAIT)
        .unwrap();
    assert!(app.screen().shows(&format!(
        "Expires in 5 days \u{b7} {}",
        format_expiry_date(in_five_days)
    )));
    assert!(app.screen().shows("No project signs in with it yet"));

    app.press("id:prefs-secrets-add-credential-btn").unwrap();
    app.wait_for("id:prefs-secrets-credential-name-input")
        .unwrap();
    app.press("id:prefs-secrets-credential-kind-api_key")
        .unwrap();
    app.type_text("id:prefs-secrets-credential-name-input", "Plan key")
        .unwrap();
    app.paste(
        "id:prefs-secrets-credential-value-input",
        &PasteEvent::new("plan_key_aaaa9999"),
    )
    .unwrap();
    // A date already past can be picked too: the key shows as expired.
    pick_expiry(
        &mut app,
        "prefs-secrets-credential-expiry",
        today,
        yesterday,
    );
    app.press("id:prefs-secrets-credential-save").unwrap();
    app.wait_for("Saved API key 'Plan key' in Keychain.")
        .unwrap();
    app.wait_for(&format!("Expired \u{b7} {}", format_expiry_date(yesterday)))
        .unwrap();
    assert!(app.screen().shows("API key"));
    assert!(app.screen().shows("GitHub token"));
    assert!(!app.screen().shows("ghp_first_value_1111"));
    assert!(!app.screen().shows("plan_key_aaaa9999"));

    // The kinds and dates are kept in Bruk's database.
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let saved = db.list_secrets().unwrap();
    let token = saved.iter().find(|s| s.name == "Work GitHub").unwrap();
    let token_id = token.id.clone();
    assert_eq!(token.credential_kind(), Some(CredentialKind::GitHubToken));
    assert_eq!(token.expires_on, Some(in_five_days));
    let plan_key = saved.iter().find(|s| s.name == "Plan key").unwrap();
    assert_eq!(plan_key.credential_kind(), Some(CredentialKind::ApiKey));
    assert_eq!(plan_key.expires_on, Some(yesterday));

    // The project's GitHub sign-in offers the GitHub token, saying it expires soon, and not the
    // API key.
    app.press_window_close("preferences").unwrap();
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("token-demo · Issues & intake").unwrap();
    app.press("id:ps-tab-general").unwrap();
    app.wait_for("id:ps-use-token-btn").unwrap();
    app.press("id:ps-use-token-btn").unwrap();
    app.press("id:ps-saved-tokens").unwrap();
    assert!(app.screen().shows("Work GitHub \u{b7} Expires in 5 days"));
    assert!(!app.screen().matches("role:option[Plan key]").unwrap());
    app.press("role:option[Work GitHub · Expires in 5 days]")
        .unwrap();
    app.wait_for("Personal access token \u{b7} Work GitHub (Keychain)")
        .unwrap();

    // Update the token in Settings › Secrets: a new value and a new expiry date, the id kept.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for("Used by: token-demo").unwrap();
    app.press("id:prefs-credential-update-Work GitHub").unwrap();
    app.wait_for("id:prefs-credential-update-input").unwrap();
    assert_eq!(
        app.screen()
            .input_text("id:prefs-credential-update-input")
            .unwrap(),
        Some("")
    );
    // The expiry date shows as it is; × clears it, and the calendar then opens on this month.
    assert!(
        app.screen()
            .shows(&format!("Expires {}", format_expiry_date(in_five_days)))
    );
    app.paste(
        "id:prefs-credential-update-input",
        &PasteEvent::new("ghp_second_value_2222"),
    )
    .unwrap();
    app.press("id:prefs-credential-update-expiry-clear")
        .unwrap();
    app.wait_for("No expiry date").unwrap();
    pick_expiry(&mut app, "prefs-credential-update-expiry", today, next_year);
    app.press("id:prefs-credential-update-save").unwrap();
    app.wait_for("Updated 'Work GitHub'.").unwrap();
    app.wait_for_gone("id:prefs-credential-update-input", WAIT)
        .unwrap();
    assert!(!app.screen().shows("2222"));
    assert!(
        app.screen()
            .shows(&format!("Expires {}", format_expiry_date(next_year)))
    );
    let token = db.get_secret(&token_id).unwrap().unwrap();
    assert_eq!(token.name, "Work GitHub");
    assert!(!serde_json::to_string(&token).unwrap().contains("…2222"));
    assert_eq!(token.expires_on, Some(next_year));

    // The project keeps the same token and picks up its new expiry.
    app.press_window_close("preferences").unwrap();
    app.wait_for("Personal access token \u{b7} Work GitHub (Keychain)")
        .unwrap();
    assert!(!app.screen().shows("Expires in 5 days"));
}

const LONG_APP_SECRET_NAME: &str = "GITHUB_PERSONAL_ACCESS_TOKEN";
/// An app secret saved as "MCP servers only", whose Switch to Agent and Steps leaves its heading
/// even less room.
const UNDELIVERED_SECRET_NAME: &str = "LINEAR_TRIAGE_AGENT_API_KEY";
/// A credential's name too long for a line of its own beside Update… and Delete.
const LONG_CREDENTIAL_NAME: &str = "Acme platform engineering release signing token for the production and staging deploy \
     pipelines";
/// Opens Settings › Secrets in `app`, once `shows` is on it.
fn open_settings_secrets(app: &mut App, shows: &str) {
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for(shows).unwrap();
}

/// Lays the Settings window out at its default, intermediate and minimum widths and
/// has `check` look at it at each width.
fn at_secrets_widths(app: &mut App, check: impl Fn(&Layout<'_>, f32)) {
    for width in [1040.0, 860.0, 760.0] {
        resize_settings(app, width);
        let layout = Layout::of(app.screen());
        assert_eq!(layout.edges("id:prefs-surface").width(), width);
        check(&layout, width);
    }
}

/// Long names and labels must leave the buttons usable at the minimum width.
#[test]
fn long_secret_names_and_labels_stay_clear_of_their_buttons() {
    use factory_core::{
        EnvScope, Exposure, InternalPurpose, SecretKind, SecretRecord, Sharing,
        secrets::{CredentialKind, format_expiry_date},
    };
    use nsh_core::EllipsizeMode;

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    let in_five_days = factory_core::secrets::local_today() + chrono::Days::new(5);
    {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let app_secret = |exposure| SecretKind::Env {
            scope: EnvScope::App {
                shared_with: Sharing::AllProjects,
            },
            exposure,
        };
        let mut long = SecretRecord::new_keychain(
            LONG_APP_SECRET_NAME,
            app_secret(Exposure::AgentAndSteps),
            100,
        );
        long.binding.item_label =
            "Production deployment token for billing and product services".to_owned();
        long.expires_on = Some(in_five_days);
        db.insert_secret_row(&long).unwrap();
        let undelivered = SecretRecord::new_keychain(
            UNDELIVERED_SECRET_NAME,
            app_secret(Exposure::RemovedMcpOnly),
            101,
        );
        db.insert_secret_row(&undelivered).unwrap();
        let short = SecretRecord::new_keychain("API_KEY", app_secret(Exposure::AgentAndSteps), 102);
        db.insert_secret_row(&short).unwrap();
        let mut credential = SecretRecord::new_keychain(
            LONG_CREDENTIAL_NAME,
            SecretKind::Internal {
                purpose: InternalPurpose::Credential {
                    credential: CredentialKind::GitHubToken,
                },
            },
            103,
        );
        credential.expires_on = Some(in_five_days);
        db.insert_secret_row(&credential).unwrap();
    }

    let mut app = start_with_db(db_path);
    open_settings_secrets(
        &mut app,
        &format!("id:prefs-secret-row-{LONG_APP_SECRET_NAME}"),
    );
    let expires = format!(
        "Expires in 5 days \u{b7} {}",
        format_expiry_date(in_five_days)
    );
    at_secrets_widths(&mut app, |layout, width| {
        let surface = "id:prefs-surface";
        // A short status keeps to one line in its pill, as it did.
        let storage = "id:prefs-secrets-storage-card";
        layout.assert_within_sides(storage, surface);
        layout.assert_inside("id:prefs-secrets-store-status-pill", storage);
        layout.assert_one_line("id:prefs-secrets-store-status");

        // The long secret's heading goes on to more lines clear of its buttons, which stay whole
        // inside the card.
        let card = "id:prefs-secrets-app-card";
        layout.assert_within_sides(card, surface);
        let row = format!("id:prefs-secret-row-{LONG_APP_SECRET_NAME}");
        let actions = format!("id:prefs-secret-actions-{LONG_APP_SECRET_NAME}");
        let heading = format!("id:prefs-secret-heading-{LONG_APP_SECRET_NAME}");
        let name = format!("id:prefs-secret-name-{LONG_APP_SECRET_NAME}");
        let value = format!("id:prefs-secret-value-{LONG_APP_SECRET_NAME}");
        let expiry = format!("id:prefs-secret-expiry-{LONG_APP_SECRET_NAME}");
        layout.assert_within_sides(&row, card);
        layout.assert_inside(&actions, &row);
        for (button, label) in [
            ("share", "All Projects"),
            ("update", "Update\u{2026}"),
            ("delete", "Delete"),
        ] {
            let button = format!("id:prefs-secret-{button}-{LONG_APP_SECRET_NAME}");
            layout.assert_inside(&button, &actions);
            layout.assert_one_line(&format!("{button} >> text:{label}"));
        }
        let badge = format!("{heading} >> text:Keychain");
        let expiry_text = format!("{expiry} >> text:{expires}");
        layout.assert_one_line(&name);
        layout.assert_one_line(&badge);
        layout.assert_one_line(&expiry_text);
        for part in [&name, &badge, &value, &expiry] {
            layout.assert_inside(part, &row);
            assert!(
                layout.edges(part).right <= layout.edges(&actions).left,
                "{part} runs under the buttons at {width} points"
            );
        }
        assert!(layout.edges(&value).top >= layout.edges(&name).bottom);
        if width == 760.0 {
            layout.assert_truncated(&value, EllipsizeMode::Middle);
        }

        // Who gets it wraps beside the broad exposure warning, which goes on to a line of its own
        // at 760 points, both clear of the buttons.
        let sharing = format!("id:prefs-secret-sharing-{LONG_APP_SECRET_NAME}");
        let warning = format!("id:prefs-secret-broad-exposure-{LONG_APP_SECRET_NAME}");
        for part in [&sharing, &warning] {
            layout.assert_inside(part, &row);
            assert!(
                layout.edges(part).right <= layout.edges(&actions).left,
                "{part} runs under the buttons at {width} points"
            );
        }
        if width == 760.0 {
            let (who, broad) = (layout.edges(&sharing), layout.edges(&warning));
            assert!(broad.top >= who.bottom, "{broad:?} is beside {who:?}");
        }

        // A secret saved as "MCP servers only" keeps its heading and who gets it clear of Switch
        // to Agent and Steps.
        let row = format!("id:prefs-secret-row-{UNDELIVERED_SECRET_NAME}");
        let actions = format!("id:prefs-secret-actions-{UNDELIVERED_SECRET_NAME}");
        layout.assert_within_sides(&row, card);
        layout.assert_inside(&actions, &row);
        layout.assert_one_line(&format!(
            "id:prefs-secret-deliver-{UNDELIVERED_SECRET_NAME} >> text:Switch to Agent and Steps"
        ));
        for part in ["name", "value", "sharing"] {
            let part = format!("id:prefs-secret-{part}-{UNDELIVERED_SECRET_NAME}");
            layout.assert_inside(&part, &row);
            assert!(
                layout.edges(&part).right <= layout.edges(&actions).left,
                "{part} runs under the buttons at {width} points"
            );
        }

        // A short secret keeps its heading on one line, uncut.
        let (name, value) = (
            "id:prefs-secret-name-API_KEY",
            "id:prefs-secret-value-API_KEY",
        );
        layout.assert_one_line(name);
        layout.assert_one_line(value);
        assert!(layout.edges(value).top < layout.edges(name).bottom);

        // The credential's long name is cut with an ellipsis clear of Update… and Delete.
        let card = "id:prefs-secrets-credentials-card";
        layout.assert_within_sides(card, surface);
        let row = format!("id:prefs-credential-row-{LONG_CREDENTIAL_NAME}");
        let actions = format!("id:prefs-credential-actions-{LONG_CREDENTIAL_NAME}");
        let name = format!("id:prefs-credential-name-{LONG_CREDENTIAL_NAME}");
        layout.assert_within_sides(&row, card);
        layout.assert_inside(&actions, &row);
        for (button, label) in [("update", "Update\u{2026}"), ("delete", "Delete")] {
            layout.assert_one_line(&format!(
                "id:prefs-credential-{button}-{LONG_CREDENTIAL_NAME} >> text:{label}"
            ));
        }
        layout.assert_truncated(&name, EllipsizeMode::Tail);
        for part in ["name", "value", "expiry"] {
            let part = format!("id:prefs-credential-{part}-{LONG_CREDENTIAL_NAME}");
            layout.assert_inside(&part, &row);
            assert!(
                layout.edges(&part).right <= layout.edges(&actions).left,
                "{part} runs under the buttons at {width} points"
            );
        }
    });
    app.press("id:prefs-secrets-add-app-btn").unwrap();
    app.wait_for("id:prefs-secrets-app-form").unwrap();
    assert!(!app.screen().shows("id:prefs-secrets-src-picker"));
}

/// An OS error saying why the Keychain can't be reached, as Linux's D-Bus gives, too long for one
/// line of the Secret Storage card.
const LONG_KEYCHAIN_ERROR: &str = "Platform secure storage failure: DBus error: \
     org.freedesktop.DBus.Error.ServiceUnknown: The name org.freedesktop.secrets was not provided \
     by any .service files";

/// A long Keychain error can be read in full on the Secret Storage card at the Settings window's
/// default and minimum widths: it wraps inside the status pill, which stays inside the card, and
/// the description keeps its room beside it (BRUK-247).
#[test]
fn a_long_keychain_error_wraps_inside_the_secret_storage_card() {
    use factory_core::secrets::{MemoryStore, StoreStatus};

    let temp = TempDir::new().unwrap();
    let store = std::sync::Arc::new(MemoryStore::new());
    store.set_status(StoreStatus::Unavailable(LONG_KEYCHAIN_ERROR.to_owned()));
    let mut app = start_with_db_and_secret_store(temp.path().join("bruk.db"), store);
    open_settings_secrets(&mut app, "id:prefs-secrets-store-status");
    assert!(
        app.screen()
            .shows(&format!("Keychain unavailable: {LONG_KEYCHAIN_ERROR}"))
    );
    at_secrets_widths(&mut app, |layout, width| {
        let (card, description, pill, status) = (
            "id:prefs-secrets-storage-card",
            "id:prefs-secrets-storage-description",
            "id:prefs-secrets-store-status-pill",
            "id:prefs-secrets-store-status",
        );
        layout.assert_within_sides(card, "id:prefs-surface");
        layout.assert_inside(pill, card);
        layout.assert_wraps(status);
        layout.assert_inside(status, pill);
        layout.assert_inside(description, card);
        let (described, pilled) = (layout.edges(description), layout.edges(pill));
        assert!(described.right <= pilled.left);
        assert!(
            described.width() >= pilled.width(),
            "the description has {described:?} beside {pilled:?} at {width} points"
        );
    });
}

#[test]
fn telemetry_and_langfuse_open_from_the_sidebar_before_visiting_modules() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_db(temp.path().join("settings.db"));
    let telemetry = "id:prefs-tab-telemetry";
    let langfuse = "id:prefs-tab-module-bruk-langfuse";
    let switch = "id:prefs-module-bruk-langfuse-switch";
    app.press_key("mod+,").unwrap();
    app.wait_for_within(langfuse, WAIT).unwrap();
    let layout = Layout::of(app.screen());
    let sidebar = "id:prefs-sidebar";
    assert!(layout.edges(sidebar).right <= layout.edges("id:prefs-content").left);
    layout.assert_inside(telemetry, sidebar);
    layout.assert_inside(langfuse, sidebar);
    assert!(layout.edges(telemetry).bottom <= layout.edges(langfuse).top);
    assert!(layout.edges(langfuse).bottom <= layout.edges("id:prefs-tab-advanced").top);

    app.press(telemetry).unwrap();
    app.wait_for("id:prefs-otel-open").unwrap();
    assert!(app.shows("Bruk does not collect any app telemetry."));
    let layout = Layout::of(app.screen());
    let note = "id:prefs-telemetry-privacy";
    layout.assert_inside(note, "id:prefs-content");
    assert!(layout.edges(note).bottom <= layout.edges("id:prefs-exporter-bruk-langfuse").top);
    assert!(layout.edges(note).bottom <= layout.edges("id:prefs-otel-open").top);
    app.tab_to(telemetry);
    app.assert_focus_after("down", langfuse);
    assert!(app.screen().selected(langfuse).unwrap());
    assert!(!app.screen().selected(telemetry).unwrap());
    app.wait_for("Telemetry › Langfuse").unwrap();
    app.wait_for("id:prefs-module-bruk-langfuse-off").unwrap();
    app.press(switch).unwrap();
    app.wait_for_within("id:prefs-module-bruk-langfuse-setting-project", WAIT)
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:prefs-module-bruk-langfuse-about")
            .unwrap()
    );
    assert!(app.shows("Artifact access"));

    app.press(telemetry).unwrap();
    app.press("id:prefs-exporter-bruk-langfuse").unwrap();
    app.wait_for("id:prefs-module-bruk-langfuse-setting-project")
        .unwrap();
    assert!(app.screen().selected(langfuse).unwrap());
    app.press(telemetry).unwrap();
    app.press("id:prefs-otel-open").unwrap();
    app.wait_for_within("id:prefs-otel-apply", WAIT).unwrap();
    app.wait_for("id:prefs-otel-section-module.bruk.langfuse")
        .unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for("id:prefs-reset-defaults").unwrap();
    assert!(!app.screen().matches("id:prefs-otel-open").unwrap());
}

#[test]
fn settings_tabs_radios_and_add_account_keep_keyboard_focus() {
    let temp = TempDir::new().unwrap();
    let db = temp.path().join("settings.db");
    let mut app = start_with_db(db.clone());
    app.press_key("mod+,").unwrap();
    app.wait_for("role:tablist[Preferences]").unwrap();
    assert!(app.screen().selected("id:prefs-tab-general").unwrap());
    app.tab_to("id:prefs-tab-general");
    app.press_key("down").unwrap();
    assert!(app.screen().selected("id:prefs-tab-appearance").unwrap());

    app.press_key("tab").unwrap();
    app.press_key("right").unwrap();
    assert!(app.screen().selected("role:radio[Light]").unwrap());
    app.press_key("right").unwrap();
    assert!(app.screen().selected("role:radio[Dark]").unwrap());
    app.press_key("shift+tab").unwrap();
    app.press_key("down").unwrap();
    app.wait_for("No agents yet").unwrap();

    let trigger = "role:button[Add Account]";
    app.assert_focus_after("tab", trigger);
    app.press_key("down").unwrap();
    app.wait_for("role:menu").unwrap();
    app.press_key("down").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menu", WAIT).unwrap();
    assert!(app.has_focus_ring(trigger));
    assert!(app.screen().shows("No agents yet"));
    assert!(saved_preferences(&db).agent_accounts().is_empty());

    app.press_key("down").unwrap();
    app.wait_for("role:menu").unwrap();
    // Menu items show keyboard focus with a filled background.
    app.move_to("Add Account", "down", "Add Codex", 50, |app| {
        let menu = app.screen().accessibility(Some("role:menu")).unwrap()?;
        menu.children.into_iter().find_map(|item| {
            let selector = format!("role:menuitem[{}]", item.name);
            app.screen()
                .view_style(&selector)
                .unwrap()?
                .background_color
                .map(|_| item.name)
        })
    })
    .unwrap();
    assert!(saved_preferences(&db).agent_accounts().is_empty());
    app.press_key("enter").unwrap();
    app.wait_for("Added Codex.").unwrap();
    app.wait_until_idle().unwrap();
    let saved = saved_preferences(&db);
    assert_eq!(saved.agent_accounts().len(), 1);
    assert!(saved.agent_account("codex").is_some());
}

#[test]
fn project_settings_uses_vertical_tabs_and_independent_answer_choices() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("settings.db"));
    app.press_key("mod+shift+,").unwrap();
    let rail = "role:tablist[Project Settings]";
    app.wait_for(rail).unwrap();
    app.tab_to("id:ps-tab-issues-intake");
    let tabs = app
        .screen()
        .accessibility(Some(rail))
        .unwrap()
        .unwrap()
        .children;
    let current = tabs.iter().position(|tab| tab.selected).unwrap();
    assert_eq!(tabs[current].name, "Issues & intake");
    let next = tabs.get(current + 1).unwrap_or(&tabs[0]);
    for (key, tab) in [("down", next), ("end", tabs.last().unwrap())] {
        app.press_key(key).unwrap();
        let selector = format!("role:tab[{}]", tab.name);
        assert!(
            app.has_focus_ring(&selector),
            "{key} should focus {selector}"
        );
        assert!(
            app.screen().selected(&selector).unwrap(),
            "{key} should select {selector}"
        );
        let panel = match tab.name.as_str() {
            "General" => "id:ps-general-branch",
            "Issues & intake" => "id:ps-intake-rules-table",
            "Providers" => "id:ps-providers-model",
            "Workflows" => "Discovered workflows",
            "Environment" => "id:ps-env-vars-card",
            "MCP servers" => "id:ps-mcp-file-path",
            "Agents & limits" => "id:ps-network-requests-deny",
            other => panic!("missing project settings panel check for {other}"),
        };
        app.wait_for(panel).unwrap();
    }

    let agents = "id:ps-tab-agents-limits";
    app.focus_to(rail, "up", agents, tabs.len()).unwrap();
    assert!(app.screen().selected(agents).unwrap());
    app.wait_for("id:ps-network-requests-deny").unwrap();
    app.press("id:ps-network-requests-deny").unwrap();
    app.tab_to("id:ps-network-requests-deny");
    app.press_key("right").unwrap();
    assert!(app.screen().selected("id:ps-network-requests-ask").unwrap());
    app.press_key("left").unwrap();
    assert!(
        app.screen()
            .selected("id:ps-network-requests-deny")
            .unwrap()
    );
}

#[test]
fn the_ssh_socket_preset_fills_a_draft_until_apply() {
    let temp = TempDir::new().unwrap();
    let db = temp.path().join("ssh.db");
    let mut app = start_with_db(db.clone());
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    let field = "id:prefs-ssh-auth-sock";
    let preset = "id:prefs-ssh-preset";
    app.press(preset).unwrap();
    app.press_key("end").unwrap();
    app.press_key("escape").unwrap();
    assert_eq!(app.screen().input_text(field).unwrap(), Some(""));
    app.press(preset).unwrap();
    app.press_key("end").unwrap();
    app.press_key("enter").unwrap();
    let chosen = factory_config::SSH_AGENT_PRESETS
        .last()
        .unwrap()
        .socket_path;
    assert_eq!(app.screen().input_text(field).unwrap(), Some(chosen));
    assert!(saved_preferences(&db).advanced.ssh_auth_sock.is_empty());
    app.press("role:button[Apply]").unwrap();
    assert_eq!(saved_preferences(&db).advanced.ssh_auth_sock, chosen);
}

#[test]
fn step_settings_fields_follow_their_ranges_and_save_keyboard_changes() {
    let temp = TempDir::new().unwrap();
    let db = temp.path().join("numbers.db");
    let mut app = start_with_db(db.clone());
    app.press_key("mod+,").unwrap();
    app.press("id:prefs-tab-general").unwrap();
    let subagents = "role:spinbutton[Subagents at once]";
    app.clear(subagents).unwrap();
    app.type_text(subagents, "2").unwrap();
    app.press_key("up").unwrap();
    app.press_key("up").unwrap();
    assert_eq!(saved_preferences(&db).general.max_concurrent_subagents, 4);

    app.press("id:prefs-tab-advanced").unwrap();
    let retention = "role:spinbutton[Log retention in days]";
    app.clear(retention).unwrap();
    app.type_text(retention, "7").unwrap();
    app.press_key("down").unwrap();
    assert_eq!(saved_preferences(&db).advanced.log_retention_days, 7);
    app.press_key("up").unwrap();
    assert_eq!(saved_preferences(&db).advanced.log_retention_days, 14);
    app.clear(retention).unwrap();
    app.press_key("tab").unwrap();
    assert_eq!(app.screen().input_text(retention).unwrap(), Some("14"));
}

#[test]
fn permissions_policy_preserves_its_nonuniform_timeout_steps() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("settings.db"));
    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-tab-agents-limits").unwrap();
    let timeout = "role:spinbutton[Answer within, in minutes]";
    app.type_text(timeout, "").unwrap();
    for (key, minutes) in [("up", "15"), ("up", "30"), ("down", "15"), ("down", "10")] {
        app.press_key(key).unwrap();
        assert_eq!(app.screen().input_text(timeout).unwrap(), Some(minutes));
    }
    app.clear(timeout).unwrap();
    app.type_text(timeout, "9").unwrap();
    assert_eq!(app.screen().input_text(timeout).unwrap(), Some("9"));
    app.press_key("down").unwrap();
    assert_eq!(app.screen().input_text(timeout).unwrap(), Some("5"));
}

//! Headless Native Shell UI tests for the agents in Settings › Providers, fonts, MCP, secrets,
//! and the Inbox item about the agents' move to their modules.
//!
//! No agent module loads in these tests (see `common::load_test_modules`); flows that run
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
fn pick_expiry(
    app: &mut nsh_testing::Headless,
    picker: &str,
    opens_on: chrono::NaiveDate,
    date: chrono::NaiveDate,
) {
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
        assert!(!app.screen().matches("role:button[Codex]").unwrap());

        // Settings › Providers lists no agents, Claude included. (The main window goes back to
        // the Dashboard first: Project Settings' default provider picker shows Claude, the
        // project's default.)
        app.press_key("mod+shift+d").unwrap();
        app.press_key("mod+,").unwrap();
        app.wait_for("No agents yet").unwrap();
        for agent in ["Claude", "Codex", "Antigravity"] {
            assert!(
                !app.screen()
                    .matches(&format!("role:button[{agent}]"))
                    .unwrap(),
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
        app.wait_for("role:button[Add Claude]").unwrap();
        assert!(app.screen().shows("Add Codex"));
        assert!(app.screen().shows("Add Antigravity"));

        // Adding Claude lists it, selects it, and shows its module's page with Remove.
        app.press("role:button[Add Claude]").unwrap();
        app.wait_for("Added Claude.").unwrap();
        assert!(app.screen().matches("role:button[Claude]").unwrap());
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
        app.press("role:button[Add Codex]").unwrap();
        app.wait_for("Added Codex.").unwrap();
        assert!(app.screen().matches("role:button[Codex]").unwrap());
        assert!(app.screen().matches("id:prefs-codex-module-check").unwrap());
        assert!(app.screen().matches("id:prefs-codex-remove").unwrap());
        app.press("role:button[Add Account]").unwrap();
        app.wait_for("Show Codex").unwrap();
        app.press("role:button[Add Antigravity]").unwrap();
        app.wait_for("Added Antigravity.").unwrap();
        assert!(app.screen().matches("role:button[Antigravity]").unwrap());
        assert!(
            app.screen()
                .matches("id:prefs-antigravity-module-check")
                .unwrap()
        );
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
        reopened.press_key("mod+,").unwrap();
        select_provider(&mut reopened, "role:button[Codex]", "id:prefs-codex-remove");
        reopened.press("id:prefs-codex-remove").unwrap();
        reopened.wait_for("Remove Codex from Bruk?").unwrap();
        reopened.press("id:prefs-codex-confirm-remove").unwrap();
        reopened.wait_for("Removed Codex.").unwrap();
        assert!(!reopened.screen().matches("role:button[Codex]").unwrap());

        select_provider(
            &mut reopened,
            "role:button[Claude]",
            "id:prefs-claude-remove",
        );
        reopened.press("id:prefs-claude-remove").unwrap();
        reopened.wait_for("Remove Claude from Bruk?").unwrap();
        reopened.press("id:prefs-claude-confirm-remove").unwrap();
        reopened.wait_for("Removed Claude.").unwrap();
        assert!(!reopened.screen().matches("role:button[Claude]").unwrap());
        assert!(
            reopened
                .screen()
                .matches("role:button[Antigravity]")
                .unwrap()
        );
        reopened.press_window_close("preferences").unwrap();
    }
    let saved = saved_preferences(&db_path);
    assert!(saved.agent_account("claude").is_none());
    assert!(saved.agent_account("codex").is_none());
    assert!(saved.agent_account("antigravity").is_some());

    // Reopen again: Claude and Codex stay removed. Removing the last agent empties the list.
    let mut after_remove = start_with_db(db_path.clone());
    after_remove.press_key("mod+,").unwrap();
    select_provider(
        &mut after_remove,
        "role:button[Antigravity]",
        "id:prefs-antigravity-remove",
    );
    assert!(
        !after_remove
            .screen()
            .matches("role:button[Claude]")
            .unwrap()
    );
    assert!(!after_remove.screen().matches("role:button[Codex]").unwrap());
    after_remove.press("id:prefs-antigravity-remove").unwrap();
    after_remove
        .wait_for("Remove Antigravity from Bruk?")
        .unwrap();
    after_remove
        .press("id:prefs-antigravity-confirm-remove")
        .unwrap();
    after_remove.wait_for("No agents yet").unwrap();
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
    // Nothing to approve, no servers of Bruk's own to add, and no error to show.
    assert!(!app.screen().matches("id:ps-mcp-approve").unwrap());
    assert!(!app.screen().matches("id:mcp-add-server").unwrap());
    assert!(!app.screen().matches("id:ps-mcp-file-error").unwrap());
    assert!(!app.screen().matches("id:ps-mcp-server-error").unwrap());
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
    // The new value's last four show at once; the secret keeps its id.
    assert!(app.screen().shows("…3333"));
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let records = db.list_secrets().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, id);
    assert_eq!(records[0].preview.as_deref(), Some("…3333"));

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
    assert_eq!(record.preview.as_deref(), Some("…3333"));

    app.press("id:prefs-secret-delete-ROTATING_TOKEN").unwrap();
    app.wait_for("Deleted secret 'ROTATING_TOKEN'.").unwrap();
    assert!(db.list_secrets().unwrap().is_empty());
    // Its Keychain item went too, so nothing is left for the next launch to sweep.
    assert!(db.list_tombstones().unwrap().is_empty());
}

/// Credentials of every kind, from Settings › Secrets: each kind is the row's badge, an expiry
/// date shows how soon it comes, a project's GitHub sign-in offers only GitHub tokens, and
/// updating a token's value in place shows its new last four on the project's Sign-in row too
/// (BRUK-203).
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
    app.wait_for("id:ps-select-pat-Work GitHub").unwrap();
    assert!(app.screen().shows("Work GitHub \u{b7} Expires in 5 days"));
    assert!(!app.screen().matches("id:ps-select-pat-Plan key").unwrap());
    app.press("id:ps-select-pat-Work GitHub").unwrap();
    app.wait_for("Personal access token \u{b7} Work GitHub (…1111)")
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
    assert!(app.screen().shows("…2222"));
    assert!(
        app.screen()
            .shows(&format!("Expires {}", format_expiry_date(next_year)))
    );
    let token = db.get_secret(&token_id).unwrap().unwrap();
    assert_eq!(token.name, "Work GitHub");
    assert_eq!(token.preview.as_deref(), Some("…2222"));
    assert_eq!(token.expires_on, Some(next_year));

    // The project signs in with the same token, and its Sign-in row shows the new last four.
    app.press_window_close("preferences").unwrap();
    app.wait_for("Personal access token \u{b7} Work GitHub (…2222)")
        .unwrap();
    assert!(!app.screen().shows("Expires in 5 days"));
}

/// A secret read from a secret manager takes a new reference in place: Update… opens with the
/// field empty, and the secret keeps its id and name (BRUK-203).
#[test]
fn a_manager_secret_takes_a_new_reference_in_place() {
    use factory_core::{
        AppPreferences, CommandManagerConfig, EnvScope, Exposure, SecretKind, SecretRecord,
        SecretSource, Sharing,
    };

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    let deploy_key = {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let mut prefs = AppPreferences::empty();
        prefs.secrets.command_managers.push(CommandManagerConfig {
            id: "bws".to_owned(),
            name: "Bitwarden".to_owned(),
            program: "bws".to_owned(),
            args: vec!["secret".to_owned(), "get".to_owned(), "{ref}".to_owned()],
            timeout_secs: 30,
            auth_env: Default::default(),
            not_found_pattern: None,
            enabled: true,
        });
        db.save_preferences(&prefs).unwrap();
        let deploy_key = SecretRecord::new_manager_ref(
            "DEPLOY_KEY",
            SecretKind::Env {
                scope: EnvScope::App {
                    shared_with: Sharing::AllProjects,
                },
                exposure: Exposure::AgentAndSteps,
            },
            "bws",
            "old-reference-0001",
            100,
        );
        db.insert_secret_row(&deploy_key).unwrap();
        deploy_key.id
    };

    let mut app = start_with_db(db_path.clone());
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for("old-reference-0001").unwrap();
    app.press("id:prefs-secret-update-DEPLOY_KEY").unwrap();
    app.wait_for("id:prefs-secret-update-input").unwrap();
    assert_eq!(
        app.screen()
            .input_text("id:prefs-secret-update-input")
            .unwrap(),
        Some("")
    );
    app.press("id:prefs-secret-update-save").unwrap();
    app.wait_for("Enter the new reference.").unwrap();
    app.type_text("id:prefs-secret-update-input", "new-reference-0002")
        .unwrap();
    app.press("id:prefs-secret-update-save").unwrap();
    app.wait_for("Updated 'DEPLOY_KEY'.").unwrap();
    app.wait_for("new-reference-0002").unwrap();
    assert!(!app.screen().shows("old-reference-0001"));

    let record = factory_core::ProjectDatabase::open(&db_path)
        .unwrap()
        .get_secret(&deploy_key)
        .unwrap()
        .unwrap();
    assert_eq!(record.name, "DEPLOY_KEY");
    assert_eq!(
        record.source,
        SecretSource::Manager {
            manager: "bws".to_owned(),
            reference: "new-reference-0002".to_owned(),
        }
    );
}

#[test]
fn resetting_preferences_deletes_the_secrets_only_they_referred_to() {
    use factory_core::{
        AppPreferences, CommandManagerConfig, EnvScope, Exposure, InternalPurpose, SecretKind,
        SecretRecord, Sharing,
    };

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("bruk.db");
    // A command manager reading its token from a secret, and an app secret of the user's own.
    let (manager_token, app_secret) = {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let manager_token = SecretRecord::new_keychain(
            "Bitwarden access token",
            SecretKind::Internal {
                purpose: InternalPurpose::ManagerAuth {
                    manager: "bws".to_owned(),
                },
            },
            100,
        );
        db.insert_secret_row(&manager_token).unwrap();
        let app_secret = SecretRecord::new_keychain(
            "SHARED_API_TOKEN",
            SecretKind::Env {
                scope: EnvScope::App {
                    shared_with: Sharing::AllProjects,
                },
                exposure: Exposure::AgentAndSteps,
            },
            100,
        );
        db.insert_secret_row(&app_secret).unwrap();
        let mut prefs = AppPreferences::empty();
        prefs.secrets.command_managers.push(CommandManagerConfig {
            id: "bws".to_owned(),
            name: "Bitwarden".to_owned(),
            program: "bws".to_owned(),
            args: vec!["secret".to_owned(), "get".to_owned(), "{ref}".to_owned()],
            timeout_secs: 30,
            auth_env: [("BWS_ACCESS_TOKEN".to_owned(), manager_token.id.clone())].into(),
            not_found_pattern: None,
            enabled: true,
        });
        db.save_preferences(&prefs).unwrap();
        (manager_token.id, app_secret.id)
    };

    let mut app = start_with_db(db_path.clone());
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-secrets").unwrap();
    app.press("id:prefs-tab-secrets").unwrap();
    app.wait_for("id:prefs-secrets-op-token-btn").unwrap();
    app.press("id:prefs-secrets-op-token-btn").unwrap();
    app.wait_for("id:prefs-secrets-op-token-input").unwrap();
    app.type_text(
        "id:prefs-secrets-op-token-input",
        "ops_service_account_44445555",
    )
    .unwrap();
    app.press("id:prefs-secrets-op-token-save").unwrap();
    app.wait_for("Saved 1Password service account token in Keychain.")
        .unwrap();
    app.wait_for_gone("id:prefs-secrets-op-token-input", WAIT)
        .unwrap();
    let op_token = saved_preferences(&db_path)
        .secrets
        .one_password
        .service_account_secret_id
        .expect("the token is saved");

    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for("id:prefs-reset-defaults").unwrap();
    app.press("id:prefs-reset-defaults").unwrap();
    app.wait_for("Restored default settings.").unwrap();

    // The token and the manager's secret go, Keychain items and all, on a worker thread; the app
    // secret stays. Nothing on screen shows the deletes (the Secrets tab isn't open), so wait for
    // the worker rather than for the screen.
    factory_store::wait_for_background_jobs();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    assert_eq!(db.list_secrets().unwrap().len(), 1);
    assert_eq!(db.list_secrets().unwrap()[0].id, app_secret);
    assert!(db.get_secret(&op_token).unwrap().is_none());
    assert!(db.get_secret(&manager_token).unwrap().is_none());
    assert!(db.list_tombstones().unwrap().is_empty());
}

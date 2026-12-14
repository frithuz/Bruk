//! Headless Native Shell UI tests for the controls behind the `pending-settings`, `run-pause`
//! and `workflow-overview-actions` build flags.
//!
//! Build flags are process-wide, so every test in this binary turns those flags on first and
//! tests that need them off live in the other test binaries.

mod common;

use factory_flags::Flag;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

fn enable_flagged_controls() {
    for flag in [
        Flag::PendingSettings,
        Flag::RunPause,
        Flag::WorkflowOverviewActions,
    ] {
        factory_flags::testing::enable(flag);
    }
}

#[test]
fn run_view_pauses_and_resumes_from_the_header_run_menu_and_command_palette() {
    enable_flagged_controls();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press("id:sidebar-workflow-1-release-prep").unwrap();
    app.wait_for("api-gateway · Run #42").unwrap();
    assert!(app.screen().shows("Running · step 3 of 5"));

    // The header's Pause and Resume.
    app.press("id:wf-header-pause").unwrap();
    app.wait_for("Paused · step 3 of 5").unwrap();
    app.press("id:wf-header-pause").unwrap();
    app.wait_for("Running · step 3 of 5").unwrap();

    // Run › Pause (⌘.).
    app.press_key("mod+.").unwrap();
    app.wait_for("Paused · step 3 of 5").unwrap();

    // The command palette's Pause or Resume Run.
    app.press("id:wf-header-search").unwrap();
    app.wait_for("Pause or Resume Run").unwrap();
    app.press("Pause or Resume Run").unwrap();
    app.wait_for("Running · step 3 of 5").unwrap();
}

#[test]
fn inbox_and_menu_bar_pause_and_resume_all_agents() {
    enable_flagged_controls();
    let temp = TempDir::new().unwrap();

    {
        let mut app = start_with_demo_db(temp.path().join("demo.db"));
        app.press_key("mod+i").unwrap();
        app.wait_for("Blocking a run · oldest first").unwrap();
        assert!(app.screen().shows("Pause All Agents"));
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Resume All Agents").unwrap();
        app.press("id:inbox-pause-all").unwrap();
        app.wait_for("Pause All Agents").unwrap();
    }

    let popover_db = temp.path().join("popover.db");
    enable_demo_mode_in_db(&popover_db);
    let mut app = start_menubar_popover(popover_db);
    app.wait_for("Waiting on you · 5").unwrap();
    assert!(app.screen().shows("3 agents working"));
    assert!(app.screen().shows("Pause All Agents"));
    app.press("id:menubar-pause-agents").unwrap();
    app.wait_for("Agents paused").unwrap();
    assert!(app.screen().shows("Resume All Agents"));
    app.press("id:menubar-pause-agents").unwrap();
    app.wait_for("3 agents working").unwrap();
}

#[test]
fn project_settings_and_preferences_offer_the_pending_settings() {
    enable_flagged_controls();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    // Issues & intake: the issue comment option.
    app.press_key("mod+shift+,").unwrap();
    app.wait_for("api-gateway · Issues & intake").unwrap();
    app.press("id:ps-source-edit-github").unwrap();
    assert!(
        app.screen()
            .shows("Comment with the run link and the final summary")
    );
    app.press("id:ps-update-comment-summary").unwrap();

    // Workflows: only the reload toggle.
    app.press("id:ps-tab-workflows").unwrap();
    app.wait_for("Discovered workflows").unwrap();
    assert!(
        !app.screen()
            .shows("Require review gate before opening pull request")
    );
    assert!(app.screen().shows("Reload workflow files automatically"));

    // Environment: the Shell & dotenv card.
    app.press("id:ps-tab-environment").unwrap();
    app.wait_for("Shell & dotenv").unwrap();
    assert!(app.screen().shows("Load .env.local from repository root"));
    assert!(app.screen().shows("Inherit host PATH and toolchain shims"));

    // Agents & limits: loop attempts, step timeout and CI approval, and no monthly budget.
    app.press("id:ps-tab-agents-limits").unwrap();
    app.wait_for("Concurrency & timeouts").unwrap();
    assert!(app.screen().shows("Max loop attempts per step"));
    assert!(app.screen().shows("Step timeout"));
    assert!(app.screen().shows("Guardrails"));
    assert!(
        app.screen()
            .shows("Require approval before editing CI or deploy config")
    );
    assert!(!app.screen().shows("Monthly project budget"));

    // Settings › Advanced: Verbose step logs.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-advanced").unwrap();
    app.press("id:prefs-tab-advanced").unwrap();
    app.wait_for("Verbose step logs").unwrap();
}

#[test]
fn workflows_overview_imports_exports_drafts_and_duplicates_workflows() {
    enable_flagged_controls();
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("api-gateway · 6 workflows · 2 running")
        .unwrap();
    assert!(app.screen().shows("Import..."));
    assert!(app.screen().shows("Import from file..."));
    assert!(app.screen().shows("A .bruk-workflow file"));

    // Validate the file path inside the sheet, then import a workflow.
    app.press("id:wfo-header-import").unwrap();
    app.wait_for("role:dialog[Import Workflow] >> text:Import workflow from file")
        .unwrap();
    app.clear("id:wfo-import-path").unwrap();
    app.submit("id:wfo-import-path").unwrap();
    app.wait_for("role:alert[file path cannot be empty]")
        .unwrap();
    app.type_text("id:wfo-import-path", "canary-deploy.bruk-workflow")
        .unwrap();
    app.press("id:wfo-import-submit").unwrap();
    app.wait_for_gone(
        "role:dialog[Import Workflow]",
        std::time::Duration::from_secs(2),
    )
    .unwrap();
    app.wait_for("Canary deploy").unwrap();
    assert!(app.screen().shows("api-gateway · 7 workflows · 2 running"));

    // Export, move to draft and duplicate Fix issue from the inspector's More menu.
    app.press("id:wfo-row-fix-issue").unwrap();
    app.wait_for("Fix until tests pass · max 5").unwrap();
    app.press("id:wfo-inspector-more").unwrap();
    for (id, label) in [
        ("duplicate", "Duplicate workflow"),
        ("toggle-draft", "Move to draft"),
        ("export", "Export .bruk-workflow"),
        ("delete", "Delete workflow"),
    ] {
        let item = format!("id:wfo-action-{id}");
        assert!(app.screen().enabled(&item).unwrap(), "{item}");
        assert!(
            app.screen()
                .matches(&format!("{item} >> text:{label}"))
                .unwrap(),
            "{item}"
        );
    }
    app.press("id:wfo-action-export").unwrap();
    app.wait_for("Exported 'Fix issue' to fix-issue.bruk-workflow")
        .unwrap();
    app.press("id:wfo-inspector-more").unwrap();
    app.press("id:wfo-action-toggle-draft").unwrap();
    app.wait_for("Moved to draft 'Fix issue'").unwrap();
    app.press("id:wfo-inspector-more").unwrap();
    app.wait_for("id:wfo-action-toggle-draft >> text:Publish workflow")
        .unwrap();
    app.press("id:wfo-action-duplicate").unwrap();
    app.wait_for("Duplicated workflow as 'Fix issue copy'")
        .unwrap();
    assert!(app.screen().shows("api-gateway · 8 workflows · 2 running"));

    // File › Export Workflow… (⇧⌘E) exports the selected workflow.
    app.press("id:wfo-row-security-audit").unwrap();
    app.wait_for("Map auth & token paths").unwrap();
    app.press_key("mod+shift+e").unwrap();
    app.wait_for("Exported 'Security audit' to security-audit.bruk-workflow")
        .unwrap();
}

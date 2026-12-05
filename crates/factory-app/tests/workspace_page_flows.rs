//! Headless Native Shell UI tests for the project Workspace page and Run History, behind the
//! `workspace-page` build flag.
//!
//! Build flags are process-wide, so every test in this binary turns the flag on first and tests
//! that need it off live in the other test binaries.

mod common;

use factory_flags::Flag;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

#[test]
fn opens_registered_project_and_runs_workflow_to_completion() {
    factory_flags::testing::enable(Flag::WorkspacePage);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");

    let mut app = start_with_db(db_path);

    // Open project registration, save a project, then open its workspace.
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();

    app.type_text("text:Project name", "payments").unwrap();
    app.type_text("text:Repository path", "/workspace/payments")
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for("Registered project 'payments'").unwrap();

    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("Run Workflow").unwrap();

    // Select the 3-step Bug Triage & Fix workflow and run it through completion.
    app.press("Bug Triage & Fix").unwrap();
    app.type_text(
        "text:Describe work for the AI workflow to execute...",
        "Fix retry backoff jitter",
    )
    .unwrap();
    app.press("role:button[Run Workflow]").unwrap();
    app.wait_for("Started run #1").unwrap();
    app.wait_for("Run #1 · Queued (0/3)").unwrap();

    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Running (1/3)").unwrap();
    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Running (2/3)").unwrap();
    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Succeeded (3/3)").unwrap();
}

#[test]
fn run_history_opens_the_workspace_where_run_menu_shortcuts_control_its_runs() {
    factory_flags::testing::enable(Flag::WorkspacePage);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    // Run › Run History (⌘Y) opens the project workspace.
    app.press_key("mod+y").unwrap();
    app.wait_for("Workflow runs").unwrap();

    // Start the 4-step Feature Implementation workflow (ends with a Human Gate).
    app.type_text(
        "text:Describe work for the AI workflow to execute...",
        "Ship menubar commands",
    )
    .unwrap();
    app.press("role:button[Run Workflow]").unwrap();
    app.wait_for("Run #1 · Queued (0/4)").unwrap();

    // Advance 4 times to reach the WaitingForApproval gate.
    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Running (1/4)").unwrap();
    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Running (2/4)").unwrap();
    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Running (3/4)").unwrap();
    app.press("role:button[Advance Step]").unwrap();
    app.wait_for("Run #1 · Awaiting Approval (3/4)").unwrap();

    // Run › Approve Step (⌘↩) approves the waiting human gate.
    app.press_key("mod+enter").unwrap();
    app.wait_for("Run #1 · Succeeded (4/4)").unwrap();

    // Start a second run and cancel it via Run › Stop (⇧⌘.).
    app.type_text(
        "text:Describe work for the AI workflow to execute...",
        "Cancelable run",
    )
    .unwrap();
    app.press("role:button[Run Workflow]").unwrap();
    app.wait_for("Run #2 · Queued (0/4)").unwrap();

    app.press_key("mod+shift+.").unwrap();
    app.wait_for("Cancelled run #2").unwrap();
    assert!(app.screen().shows("Run #2 · Cancelled (0/4)"));
}

#[test]
fn projects_open_on_the_workspace_and_preferences_offer_it_as_the_landing_view() {
    factory_flags::testing::enable(Flag::WorkspacePage);
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    // A project click opens its Workspace page, and so does its Run history row.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Run inspector").unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("api-gateway · GitHub Issues · acme/api-gateway")
        .unwrap();
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("Run inspector").unwrap();

    // The command palette offers Run History.
    app.press_key("mod+k").unwrap();
    app.wait_for("id:command-palette-input").unwrap();
    app.type_text("id:command-palette-input", "go to").unwrap();
    app.wait_for("Go to Run History").unwrap();
    app.press_key("escape").unwrap();

    // Preferences offers it as the landing view.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-general").unwrap();
    app.press("id:prefs-tab-general").unwrap();
    app.wait_for("Default landing view").unwrap();
    assert!(app.screen().shows("Workspace"));
}

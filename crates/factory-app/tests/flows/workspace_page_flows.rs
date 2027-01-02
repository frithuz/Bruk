//! Headless Native Shell UI tests for the project Workspace page and Run History: real catalog
//! workflows and runs, the project's summary and the pages it opens.

use std::path::Path;

use tempfile::TempDir;

#[allow(unused_imports)]
use crate::common::*;

/// Writes `files`, by name, into `root`'s `.agents/bruk/workflows`.
fn project_with_workflows(root: &Path, files: &[(&str, &str)]) {
    let workflows = root.join(".agents/bruk/workflows");
    std::fs::create_dir_all(&workflows).unwrap();
    for (name, yaml) in files {
        std::fs::write(workflows.join(name), yaml).unwrap();
    }
}

/// Registers the repository at `root` as project `name` from the Register Project page, which
/// the sidebar opens.
fn register_project(app: &mut App, name: &str, root: &Path) {
    app.press("role:button[Register Project]").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", name).unwrap();
    app.type_text("text:Repository path", &root.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for(&format!("Registered project '{name}'"))
        .unwrap();
}

/// The Workspace page lists the selected project's catalog, its own workflows beside Bruk's
/// built-in ones, marks those that can't start, and starts a real run of the selected one from
/// its inputs (BRUK-220). Switching projects lists the other project's workflows.
#[test]
fn lists_the_projects_catalog_and_starts_a_real_run_from_its_inputs() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[
            (
                "ship.yaml",
                r##"id: ship
meta:
  bruk:
    name: Ship
    inputs:
      note: {required: true, description: What ships.}
description: Ships a release
initial: Check
states:
  Check:
    invoke:
      id: check
      src: bruk.shell
      input:
        command: echo "shipping $NOTE"
        env: {NOTE: "{{ inputs.note }}"}
      onDone: {target: done}
  done: {type: final}
"##,
            ),
            (
                "nameless.yaml",
                r##"initial: done
states: {done: {type: final}}
"##,
            ),
        ],
    );
    let ledger = temp.path().join("ledger");
    project_with_workflows(
        &ledger,
        &[(
            "audit.yaml",
            r##"id: audit
meta: {bruk: {name: Audit}}
description: Audits the books
initial: Audit
states:
  Audit:
    invoke: {id: audit, src: bruk.shell, input: {command: echo audited}, onDone: {target: done}}
  done: {type: final}
"##,
        )],
    );

    let mut app = start_with_db(db_path.clone());
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();

    // The project's own workflow is listed beside Bruk's built-in ones, which run agents and,
    // with none added, are held back. The file that didn't load is named.
    app.wait_for("id:workspace-workflow-ship").unwrap();
    assert!(app.screen().shows("Ships a release"));
    assert!(app.screen().shows("Project"));
    assert!(app.screen().shows("Built-in"));
    assert!(
        app.screen()
            .matches("id:workspace-workflow-fix-issue-held")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:workspace-workflow-review-pr-held")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:workspace-workflow-ship-held")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:workspace-unloaded-banner")
            .unwrap()
    );
    assert!(app.screen().shows(
        "1 definition didn't load into this project's catalog: .agents/bruk/workflows/nameless.yaml. The Workflows page says why."
    ));
    assert!(
        !app.screen()
            .matches("id:workspace-nothing-to-run-banner")
            .unwrap()
    );

    // A held-back workflow says why, and Run… waits.
    app.press("id:workspace-workflow-fix-issue").unwrap();
    app.wait_for("id:workspace-held-banner").unwrap();
    assert!(!app.screen().enabled("id:workspace-run").unwrap());

    // Run… for Ship asks for its note, and Start waits for it.
    app.press("id:workspace-workflow-ship").unwrap();
    app.wait_for_gone(
        "id:workspace-held-banner",
        std::time::Duration::from_secs(10),
    )
    .unwrap();
    assert!(app.screen().enabled("id:workspace-run").unwrap());
    app.press("id:workspace-run").unwrap();
    app.wait_for("id:workspace-run-card").unwrap();
    assert!(app.screen().shows("note · required"));
    assert!(app.screen().shows("What ships."));
    assert!(app.screen().shows("Give it note to start."));
    assert!(!app.screen().enabled("id:workspace-run-start").unwrap());

    // Start runs it on the runner with the note, and its run view replaces the page.
    app.type_text("id:workspace-run-input-note", "the release")
        .unwrap();
    app.press("id:workspace-run-start").unwrap();
    app.wait_for("Completed 'Ship' (1 step)").unwrap();
    assert!(!app.screen().matches("id:workspace-run-card").unwrap());
    let runs = factory_core::ProjectDatabase::open(&db_path)
        .unwrap()
        .list_all_workflow_runs()
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].workflow_id, "ship");
    assert_eq!(runs[0].status, factory_core::RunExecutionState::Succeeded);
    let output: Vec<&str> = runs[0]
        .view
        .steps
        .iter()
        .flat_map(|step| &step.transcript)
        .filter_map(|entry| match entry {
            factory_core::StepTranscriptEntry::ToolCall { output_lines, .. } => Some(output_lines),
            _ => None,
        })
        .flatten()
        .map(|line| line.text.as_str())
        .collect();
    assert!(output.contains(&"shipping the release"), "{output:?}");

    // Switched off in Project Settings › Workflows, Ship stays selected, marked Off, and Run…
    // waits. Nothing else can run, and the page says so.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-workflow-ship").unwrap();
    app.press("id:workspace-project-settings").unwrap();
    app.wait_for("id:ps-tab-workflows").unwrap();
    app.press("id:ps-tab-workflows").unwrap();
    app.wait_for("id:ps-workflow-switch-ship").unwrap();
    app.press("id:ps-workflow-switch-ship").unwrap();
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-workflow-ship-off").unwrap();
    app.wait_for("id:workspace-off-banner").unwrap();
    assert!(app.screen().shows(
        "'Ship' is switched off. Switch it on in Project Settings \u{203a} Workflows to run it."
    ));
    assert!(!app.screen().enabled("id:workspace-run").unwrap());
    assert!(
        app.screen()
            .matches("id:workspace-nothing-to-run-banner")
            .unwrap()
    );

    // Another project lists its own workflows, and selects the first that can start.
    register_project(&mut app, "ledger", &ledger);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-workflow-audit").unwrap();
    assert!(app.screen().shows("Audits the books"));
    assert!(!app.screen().matches("id:workspace-workflow-ship").unwrap());
    assert!(
        !app.screen()
            .matches("id:workspace-unloaded-banner")
            .unwrap()
    );
    assert!(!app.screen().matches("id:workspace-off-banner").unwrap());
    assert!(app.screen().enabled("id:workspace-run").unwrap());

    // Back on payments, Ship is still selected.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-off-banner").unwrap();
    assert!(!app.screen().matches("id:workspace-workflow-audit").unwrap());
}

/// Starts a run of the selected project's workflow `id`, which asks for nothing, from the Workspace
/// page, and waits for its run view to say `started`.
fn run_from_workspace(app: &mut App, id: &str, started: &str) {
    app.press(&format!("id:workspace-workflow-{id}")).unwrap();
    app.press("id:workspace-run").unwrap();
    app.wait_for("id:workspace-run-card").unwrap();
    app.press("id:workspace-run-start").unwrap();
    app.wait_for(started).unwrap();
}

/// The Workspace page lists the project's runs: a run going says so until it ends (BRUK-221).
/// Pressing one selects it, and the inspector shows it, its steps as SQLite saved them; Open Run
/// there opens that one in the run view, an older run of a workflow as well as its latest
/// (BRUK-222).
#[test]
fn lists_the_projects_runs_and_opens_any_of_them() {
    let temp = TempDir::new().unwrap();
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[
            (
                "tag.yaml",
                r##"id: tag
meta: {bruk: {name: Tag}}
description: Tags a release
initial: Tag
states:
  Tag:
    invoke: {id: tag, src: bruk.shell, input: {command: echo tagged}, onDone: {target: done}}
  done: {type: final}
"##,
            ),
            (
                "slow.yaml",
                r##"id: slow
meta: {bruk: {name: Slow}}
description: Takes its time
initial: Wait
states:
  Wait:
    invoke: {id: wait, src: bruk.shell, input: {command: sleep 3}, onDone: {target: done}}
  done: {type: final}
"##,
            ),
        ],
    );
    let mut app = start_with_db(temp.path().join("factory.db"));
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-runs-empty").unwrap();

    // Tag runs twice, and each ends.
    run_from_workspace(&mut app, "tag", "Completed 'Tag' (1 step)");
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-run-row-1 >> text:Done").unwrap();
    assert!(!app.screen().matches("id:workspace-runs-empty").unwrap());
    run_from_workspace(&mut app, "tag", "Completed 'Tag' (1 step)");

    // Slow is listed as running while it goes, and as done once it ends, without leaving the page.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-run-row-2 >> text:Done").unwrap();
    run_from_workspace(&mut app, "slow", "Started run #3 (Slow)");
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-run-row-3 >> text:Running")
        .unwrap();
    app.wait_for_within(
        "id:workspace-run-row-3 >> text:Done",
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    assert!(app.screen().shows("Completed 'Slow' (1 step)"));

    // Tag's first run is inspected: its one step is done, and it can't be stopped. Open Run opens
    // it, though its run view showed its second.
    app.press("id:workspace-run-row-1").unwrap();
    app.wait_for("Run #1 \u{b7} Tag").unwrap();
    assert!(app.screen().shows("1 of 1 steps done"));
    assert!(app.screen().shows("1. Tag \u{b7} Done"));
    assert!(
        app.screen()
            .matches("id:workspace-inspector >> text:Done")
            .unwrap()
    );
    assert!(!app.screen().matches("id:workspace-inspector-stop").unwrap());
    app.press("id:workspace-inspector-open").unwrap();
    app.wait_for("id:rp-state").unwrap();
    assert!(crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #1"));

    // Back on the page, it's still the one selected.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Run #1 \u{b7} Tag").unwrap();
    app.press("id:workspace-run-row-3").unwrap();
    app.wait_for("Run #3 \u{b7} Slow").unwrap();
    app.press("id:workspace-inspector-open").unwrap();
    app.wait_for("id:rp-state").unwrap();
    assert!(crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #3"));
}

/// From the Workspace page's inspector, Stop Run stops the run selected while it goes, and so does
/// Run › Stop (⇧⌘.). A run waiting at an approval gate says so, Review in Inbox opens the Inbox
/// on it, and Run › Approve Step (⌘↩) approves it there (BRUK-222).
///
/// A run stopped from the page shows as stopped at once, but it ends a moment later, once its
/// step's command is gone: only then is it saved, the status line says how it ended, and the page
/// draws its workflows again. The test waits for each run to be saved as it ended (BRUK-255), and
/// each step for the app to be idle (BRUK-254), so a press on Run… or Start never lands on a button
/// that has just gone.
#[test]
fn stops_a_running_run_and_approves_a_waiting_gate_from_the_workspace() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[
            (
                "slow.yaml",
                r##"id: slow
meta: {bruk: {name: Slow}}
description: Takes its time
initial: Wait
states:
  Wait:
    invoke: {id: wait, src: bruk.shell, input: {command: sleep 30}, onDone: {target: done}}
  done: {type: final}
"##,
            ),
            (
                "gate.yaml",
                r##"id: gate
meta: {bruk: {name: Gate}}
description: Waits for a person
initial: Approval
states:
  Approval:
    invoke: {id: approve, src: bruk.gate, input: {prompt: 'Ship it?'}, onDone: {target: done}}
  done: {type: final}
"##,
            ),
        ],
    );
    let mut app = start_with_db(db_path);
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-inspector-empty").unwrap();

    // The page selects the run started, going; Stop Run stops it.
    run_from_workspace(&mut app, "slow", "Started run #1 (Slow)");
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Run #1 \u{b7} Slow").unwrap();
    app.wait_for("id:workspace-inspector >> text:Running")
        .unwrap();
    app.wait_for("Step 1 of 1 \u{b7} Wait \u{b7} Running")
        .unwrap();
    app.press("id:workspace-inspector-stop").unwrap();
    wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Stopped);
    assert!(
        app.screen()
            .matches("id:workspace-run-row-1 >> text:Stopped")
            .unwrap()
    );
    assert!(!app.screen().matches("id:workspace-inspector-stop").unwrap());

    // Run › Stop stops the run selected.
    run_from_workspace(&mut app, "slow", "Started run #2 (Slow)");
    app.press("id:sidebar-project-1").unwrap();
    app.press("id:workspace-run-row-2").unwrap();
    app.wait_for("Run #2 \u{b7} Slow").unwrap();
    app.wait_for("id:workspace-inspector-stop").unwrap();
    app.press_key("mod+shift+.").unwrap();
    wait_for_run_saved(&mut app, 2, factory_core::RunExecutionState::Stopped);
    assert!(
        app.screen()
            .matches("id:workspace-run-row-2 >> text:Stopped")
            .unwrap()
    );

    // A run at its gate says so, and Review in Inbox opens its Inbox item.
    run_from_workspace(&mut app, "gate", "id:wf-approve-gate-btn");
    app.press("id:sidebar-project-1").unwrap();
    app.press("id:workspace-run-row-3").unwrap();
    app.wait_for("Waiting for approval at step 1 \u{b7} Approval")
        .unwrap();
    assert!(app.screen().shows("Waiting in the Inbox: Approval"));
    app.press("id:workspace-inspector-review").unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();
    assert!(app.screen().shows("Ship it?"));

    // Back on the page, Run › Approve Step approves it, and the run goes on to its end.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Run #3 \u{b7} Gate").unwrap();
    app.press_key("mod+enter").unwrap();
    wait_for_run_saved(&mut app, 3, factory_core::RunExecutionState::Succeeded);
    assert!(
        app.screen()
            .matches("id:workspace-run-row-3 >> text:Done")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:workspace-inspector-waiting")
            .unwrap()
    );
}

/// A workflow whose one shell step waits at `gate` until the test lets it go: `id` and `name`.
fn gated_workflow(id: &str, name: &str, gate: &Gate) -> String {
    format!(
        r##"id: {id}
meta:
  bruk:
    name: {name}
description: Waits for the test
initial: Wait
states:
  Wait:
    invoke:
      id: wait
      src: bruk.shell
      input:
        command: read _ < {}
      onDone: {{target: done}}
  done: {{type: final}}
"##,
        gate.path().display()
    )
}

/// A run ending draws its row, the run counts and the status line again, but nothing else on the
/// Workspace page: the workflows, Run… and its form's Start, the runs' rows and the inspector of
/// another run keep their buttons (BRUK-256). Start pressed at once as a run ends starts its run.
#[test]
fn a_run_ending_leaves_the_workspaces_buttons_in_place() {
    let temp = TempDir::new().unwrap();
    let first = Gate::new(temp.path().join("first-gate"));
    let second = Gate::new(temp.path().join("second-gate"));
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[
            (
                "tag.yaml",
                r##"id: tag
meta: {bruk: {name: Tag}}
description: Tags a release
initial: Tag
states:
  Tag:
    invoke: {id: tag, src: bruk.shell, input: {command: echo tagged}, onDone: {target: done}}
  done: {type: final}
"##,
            ),
            ("first.yaml", &gated_workflow("first", "First", &first)),
            ("second.yaml", &gated_workflow("second", "Second", &second)),
        ],
    );
    let mut app = start_with_db(temp.path().join("factory.db"));
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-runs-empty").unwrap();

    // First waits at its gate while Tag runs and ends, and Tag's run is the one inspected.
    run_from_workspace(&mut app, "first", "Started run #1 (First)");
    app.press("id:sidebar-project-1").unwrap();
    run_from_workspace(&mut app, "tag", "Completed 'Tag' (1 step)");
    app.press("id:sidebar-project-1").unwrap();
    app.press("id:workspace-run-row-2").unwrap();
    app.wait_for("Run #2 \u{b7} Tag").unwrap();
    app.press("id:workspace-workflow-tag").unwrap();
    app.press("id:workspace-run").unwrap();
    app.wait_for("id:workspace-run-start").unwrap();

    // First's end changes its row in place, and leaves every button on the page where it was.
    app.keeps_pressables("id:workspace-page", |app| {
        first.open();
        wait_for_run_saved(app, 1, factory_core::RunExecutionState::Succeeded);
    })
    .unwrap();
    assert!(
        app.screen()
            .matches("id:workspace-run-row-1 >> text:Done")
            .unwrap()
    );
    assert!(app.screen().matches("id:workspace-run-card").unwrap());

    // Start, pressed at once as Second ends, starts Tag's run all the same.
    run_from_workspace(&mut app, "second", "Started run #3 (Second)");
    app.press("id:sidebar-project-1").unwrap();
    app.press("id:workspace-workflow-tag").unwrap();
    app.press("id:workspace-run").unwrap();
    app.wait_for("id:workspace-run-start").unwrap();
    second.open();
    app.press_now("id:workspace-run-start").unwrap();
    wait_for_run_saved(&mut app, 4, factory_core::RunExecutionState::Succeeded);
    wait_for_run_saved(&mut app, 3, factory_core::RunExecutionState::Succeeded);
}

/// Saves run #1 of the workflow Fix in the project at `root`, registered as `payments` in the
/// database at `db_path`, as held before its step Plan, which Claude runs.
fn save_held_run(db_path: &Path, root: &Path) {
    use factory_workflows::{AgentStepRef, HeldRunRecord, HeldStep, NodePath, StepAgent};

    let db = factory_core::ProjectDatabase::open(db_path).unwrap();
    let project = db.register_project("payments", root, "main", "").unwrap();
    let mut view = factory_core::WorkflowRunViewData::empty("payments", "Fix");
    view.run_number = 1;
    view.execution_state = factory_core::RunExecutionState::Frozen;
    view.steps = vec![factory_workflows::RunStepDetail {
        title: "Plan".to_owned(),
        ..Default::default()
    }];
    db.save_workflow_run(&factory_storage::PersistedWorkflowRun {
        id: "run-held-1".to_owned(),
        project_id: project.id,
        project_name: project.name.clone(),
        workflow_id: "fix".to_owned(),
        workflow_name: "Fix".to_owned(),
        run_number: 1,
        status: factory_core::RunExecutionState::Frozen,
        provider: "Claude".to_owned(),
        work_key: None,
        branch_name: String::new(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: "Stopped before step 'Plan'".to_owned(),
        view,
        started_at: factory_core::current_unix_seconds(),
        finished_at: None,
    })
    .unwrap();
    let workflow = factory_core::WorkflowDef::parse_yaml(
        "fix",
        r##"id: fix
meta: {bruk: {name: Fix}}
initial: Plan
states:
  Plan:
    invoke: {id: plan, src: bruk.agent, input: {provider: claude, prompt: Plan it}, onDone: {target: done}}
  done: {type: final}
"##,
        factory_core::DefinitionOrigin::BuiltIn,
        "fix.yaml",
    )
    .unwrap();
    let record = HeldRunRecord {
        task: "Fix".to_owned(),
        input_keys: Vec::new(),
        pull_request: None,
        checkout_retry: Default::default(),
        checkout_attempts: None,
        work_key: None,
        inputs: Default::default(),
        workflow,
        before_step: HeldStep {
            index: 0,
            title: "Plan".to_owned(),
            path: NodePath::new().child("plan"),
        },
        ahead: vec![AgentStepRef {
            step_id: "plan".to_owned(),
            title: "Plan".to_owned(),
            agent: StepAgent {
                provider: factory_types::AgentProviderId::from_static("claude"),
                model: None,
            },
        }],
        resume: None,
        quiet_secs: None,
        quiet_subagents: Vec::new(),
        signed_out: false,
        moved: None,
        settings_changed: false,
        merge_conflict: None,
    };
    db.save_workflow_run_hold("run-held-1", Some(&record))
        .unwrap();
}

/// A run held before a step shows on the Workspace page with why it's held, and Stop Run there
/// ends it where it stopped; it then shows as stopped (BRUK-222).
#[test]
fn a_held_run_says_why_on_the_workspace_and_stops_there() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    std::fs::create_dir_all(&payments).unwrap();
    save_held_run(&db_path, &payments);
    let mut app = start_with_db(db_path.clone());

    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Run #1 \u{b7} Fix").unwrap();
    app.wait_for("id:workspace-inspector-held").unwrap();
    assert!(app.screen().shows("Step 1 of 1 \u{b7} Plan \u{b7} Queued"));
    assert!(app.screen().matches("id:workspace-inspector-open").unwrap());
    // Its Inbox item only says it's held, which the inspector says itself.
    assert!(
        !app.screen()
            .matches("id:workspace-inspector-review")
            .unwrap()
    );
    app.press("id:workspace-inspector-stop").unwrap();
    app.wait_for("id:workspace-run-row-1 >> text:Stopped")
        .unwrap();
    app.wait_for_gone(
        "id:workspace-inspector-held",
        std::time::Duration::from_secs(10),
    )
    .unwrap();
    assert!(!app.screen().matches("id:workspace-inspector-stop").unwrap());
    assert_eq!(
        factory_core::ProjectDatabase::open(&db_path)
            .unwrap()
            .get_workflow_run_by_id("run-held-1")
            .unwrap()
            .map(|run| run.status),
        Some(factory_core::RunExecutionState::Stopped)
    );
}

/// A fresh project's Workspace page sums it up without runs, Inbox items, an issue source, usage
/// or chats, says its built-in workflows are held back, and opens its Work queue, Workflows,
/// Chats, a new chat and Project Settings (BRUK-223).
#[test]
fn a_fresh_project_sums_up_cleanly_and_opens_its_pages_from_the_workspace() {
    let temp = TempDir::new().unwrap();
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[(
            "tag.yaml",
            r##"id: tag
meta: {bruk: {name: Tag}}
description: Tags a release
initial: Tag
states:
  Tag:
    invoke: {id: tag, src: bruk.shell, input: {command: echo tagged}, onDone: {target: done}}
  done: {type: final}
"##,
        )],
    );
    let mut app = start_with_db(temp.path().join("factory.db"));
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-runs-summary").unwrap();

    // Nothing goes, waits, is queued, was used or was asked yet.
    assert!(
        app.screen()
            .matches("id:workspace-runs-summary >> text:Nothing running, waiting or held")
            .unwrap()
    );
    assert!(app.screen().matches("id:workspace-inbox-empty").unwrap());
    assert!(app.screen().shows("Waiting in Inbox"));
    assert!(
        app.screen()
            .matches("id:workspace-queue-summary >> text:0 queued \u{b7} 0 in progress")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:workspace-queue-summary >> text:No issue source connected")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:workspace-queue-summary-intake")
            .unwrap()
    );
    assert!(app.screen().shows("Usage \u{b7} This week"));
    assert!(
        app.screen()
            .matches("id:workspace-usage-summary >> text:0 tokens")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:workspace-usage-summary >> text:Reported cost $0.00")
            .unwrap()
    );
    assert!(app.screen().matches("id:workspace-chats-empty").unwrap());

    // Bruk's built-in workflows run agents, and none is added: the page says they're held back,
    // and nothing else needs fixing.
    assert!(
        app.screen()
            .matches("id:workspace-held-back-banner")
            .unwrap()
    );
    assert!(app.screen().shows(
        "3 workflows are held back from new runs: Fix issue (Frozen), Local feature development (Frozen), Review a pull request (Frozen). Select one below to see why and what gives it back."
    ));
    for banner in [
        "id:workspace-unloaded-banner",
        "id:workspace-source-error-banner",
        "id:workspace-intake-banner",
    ] {
        assert!(!app.screen().matches(banner).unwrap(), "{banner}");
    }

    // The header and the work queue's card open the Work queue.
    app.press("id:workspace-open-work-queue").unwrap();
    app.wait_for("id:wq-empty-state").unwrap();
    assert!(
        app.screen()
            .shows("payments \u{b7} No issue source connected")
    );
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-open-queue-summary").unwrap();
    app.press("id:workspace-open-queue-summary").unwrap();
    app.wait_for("id:wq-empty-state").unwrap();

    // Workflows, Chats and New chat.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-open-workflows").unwrap();
    app.press("id:workspace-open-workflows").unwrap();
    app.wait_for("id:wfo-header-new").unwrap();
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-open-chats").unwrap();
    app.press("id:workspace-open-chats").unwrap();
    app.wait_for("payments \u{b7} Chats").unwrap();
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-new-chat").unwrap();
    assert!(!app.screen().shows("payments \u{b7} Chats"));
    app.press("id:workspace-new-chat").unwrap();
    app.wait_for("payments \u{b7} Chats").unwrap();

    // Project Settings.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-project-settings").unwrap();
    app.press("id:workspace-project-settings").unwrap();
    app.wait_for("id:ps-tab-workflows").unwrap();
}

/// The Workspace page follows the project as it changes: a run waiting at its gate counts as
/// needing approval and its Inbox item is listed, which another project's page doesn't list;
/// pressing it opens the Inbox on it, and once it's approved the page has nothing waiting
/// (BRUK-223).
#[test]
fn the_workspace_follows_the_projects_runs_and_inbox_items_as_they_change() {
    let temp = TempDir::new().unwrap();
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[(
            "gate.yaml",
            r##"id: gate
meta: {bruk: {name: Gate}}
description: Waits for a person
initial: Approval
states:
  Approval:
    invoke: {id: approve, src: bruk.gate, input: {prompt: 'Ship it?'}, onDone: {target: done}}
  done: {type: final}
"##,
        )],
    );
    let ledger = temp.path().join("ledger");
    std::fs::create_dir_all(&ledger).unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-inbox-empty").unwrap();

    run_from_workspace(&mut app, "gate", "id:wf-approve-gate-btn");
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-runs-summary >> text:1 needs approval")
        .unwrap();
    assert!(
        app.screen()
            .matches("id:workspace-runs-summary >> text:1")
            .unwrap()
    );
    app.wait_for("role:button[Open in Inbox: Approval]")
        .unwrap();
    assert!(app.screen().shows("Waiting in Inbox \u{b7} 1"));
    assert!(!app.screen().matches("id:workspace-inbox-empty").unwrap());

    // Another project's page doesn't list it.
    register_project(&mut app, "ledger", &ledger);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-inbox-empty").unwrap();
    assert!(
        app.screen()
            .matches("id:workspace-runs-summary >> text:Nothing running, waiting or held")
            .unwrap()
    );

    // Back on payments, pressing it opens the Inbox on it, where it's approved.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("role:button[Open in Inbox: Approval]")
        .unwrap();
    app.press("role:button[Open in Inbox: Approval]").unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();
    assert!(app.screen().shows("Ship it?"));
    app.press("id:inbox-approve-review").unwrap();

    // The run ends, and nothing waits any more.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-run-row-1 >> text:Done").unwrap();
    app.wait_for("id:workspace-inbox-empty").unwrap();
    app.wait_for("id:workspace-runs-summary >> text:Nothing running, waiting or held")
        .unwrap();
}

/// The project's latest chats show on its Workspace page, and pressing one opens it (BRUK-223).
#[test]
fn the_projects_latest_chats_open_from_the_workspace() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    std::fs::create_dir_all(&payments).unwrap();
    {
        let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
        let project = db
            .register_project("payments", &payments, "main", "")
            .unwrap();
        let mut chat = factory_core::ChatSession::new(
            "chat-auth",
            project.id,
            "payments",
            factory_core::AgentProviderId::from_static("claude"),
            None,
            None,
            factory_core::ProjectSandboxMode::WorkspaceWrite,
            factory_core::current_unix_seconds(),
        );
        chat.title = "Where is auth handled".to_owned();
        db.save_chat_session(&chat).unwrap();
    }
    let mut app = start_with_db(db_path);

    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-chat-chat-auth").unwrap();
    assert!(
        app.screen()
            .matches("id:workspace-chats >> text:Where is auth handled")
            .unwrap()
    );
    assert!(!app.screen().matches("id:workspace-chats-empty").unwrap());
    assert!(
        !app.screen()
            .matches("id:workspace-chat-chat-auth-running")
            .unwrap()
    );
    app.press("id:workspace-chat-chat-auth").unwrap();
    app.wait_for("payments \u{b7} Chats").unwrap();
    assert!(app.screen().shows("Where is auth handled"));
}

/// Follow one occurrence through the UI even while a newer run of the
/// same workflow exists. The saved profile has its own project #1 and run #41.
#[test]
fn demo_review_and_history_open_the_same_run_and_preserve_the_real_profile() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let db = factory_core::ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("payments", temp.path(), "main", "")
        .unwrap();
    save_ended_runs(&path, &project, 41..=41);
    let mut prefs = factory_core::AppPreferences::empty();
    prefs.appearance.compact_sidebar = true;
    db.save_preferences(&prefs).unwrap();
    // The headless shell drives context menus only. Invoke the Bruk menu's
    // handler on the window thread for both mode switches.
    let mut app = start_window(
        factory_app::root_with_db_path_and_path_env(path, Default::default()),
        || {
            nsh_core::prelude::effect(|| {
                nsh_core::element::on_host_event("toggle-demo", |_| {
                    factory_store::toggle_demo_mode()
                })
            });
        },
    );
    app.wait_for("payments").unwrap();
    let saved = db.list_all_workflow_runs().unwrap();
    app.send_host_event("toggle-demo", true.into()).unwrap();
    app.wait_for("id:sidebar-run-history-1 >> text:45").unwrap();
    app.wait_for("id:dashboard-live-request-req-71d0").unwrap();
    assert!(!app.screen().shows("payments"));
    app.press("id:dashboard-live-request-req-71d0").unwrap();
    let branch = "fix/issue-318-auth-503-retry";
    let tests = "48 passed · 0 failed · 0 skipped (1.8s)";
    let files = ["src/auth/retry.ts", "src/auth/retry.test.ts"];
    app.wait_for("api-gateway › Fix issue #318 › run #41 · This Mac")
        .unwrap();
    let effect = "Approving opens the pull request and completes the run. Request changes to send the fix back to Codex.";
    assert!(app.screen().shows(effect));
    assert!(app.screen().shows("Review gate · step 4 of 5"));
    assert!(app.screen().shows(&format!("{branch} → main")));
    assert!(app.screen().shows(tests));
    for file in files {
        assert!(app.screen().shows(file));
    }
    app.press("id:inbox-open-run").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    assert!(
        app.screen()
            .matches("id:run-footer-summary >> text:Needs approval")
            .unwrap()
    );
    app.press("id:rp-technical").unwrap();
    for detail in [
        "Issue",
        "#318",
        branch,
        "Retry transient 503 responses from the auth service",
    ] {
        assert!(
            app.screen()
                .matches(&format!("id:wf-run-details >> text:{detail}"))
                .unwrap(),
            "{detail}"
        );
    }
    app.press_key("mod+4").unwrap();
    app.wait_for(&format!("id:rp-log-entry >> text:{tests} >> nth=0"))
        .unwrap();
    assert!(app.screen().shows(effect));
    assert!(!app.screen().shows("release/2.8"));
    app.press_key("mod+5").unwrap();
    app.wait_for("id:rp-change-scroll").unwrap();
    for file in files {
        assert!(app.screen().shows(file));
    }

    app.press("id:sidebar-project-1").unwrap();
    app.press("id:workspace-run-row-41").unwrap();
    app.wait_for("Step 4 of 5 · Review gate · Needs approval")
        .unwrap();
    assert!(app.screen().shows(&format!("Issue #318 · Branch {branch}")));
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("Showing 1–20 of 45").unwrap();
    app.press("id:runs-page-3").unwrap();
    app.wait_for("Showing 41–45 of 45").unwrap();
    app.press("id:runs-page-1").unwrap();
    app.press("id:runs-row-45").unwrap();
    app.wait_for("api-gateway · Run #45").unwrap();
    app.press_key("mod+i").unwrap();
    app.press("id:inbox-row-req-vitest").unwrap();
    app.wait_for("Always Allow adds this rule to the Dependency upgrade workflow")
        .unwrap();
    app.press("id:inbox-open-run").unwrap();
    app.wait_for("api-gateway · Run #44").unwrap();
    app.press("id:sidebar-run-history-1").unwrap();
    app.type_text("id:runs-search", "#318").unwrap();
    app.press("id:runs-filter-active").unwrap();
    app.wait_for("Showing 1–1 of 1").unwrap();
    assert!(
        app.screen()
            .shows(&format!("Fix issue · Issue #318 · Branch {branch}"))
    );
    app.press("id:runs-row-41").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    app.press("id:wf-approve-gate-btn").unwrap();
    app.wait_for("id:run-footer-summary >> text:Succeeded")
        .unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for(&format!(
        "id:rp-log-entry >> text:Opened a pull request from {branch} into main."
    ))
    .unwrap();
    app.press_key("mod+y").unwrap();
    app.wait_for("id:runs-no-match").unwrap();
    app.press("id:runs-filter-done").unwrap();
    app.wait_for("id:runs-row-41-status >> text:Done").unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    app.press("id:wq-card-github-issue-318").unwrap();
    app.wait_for("Run #41 succeeded").unwrap();
    app.press_key("mod+i").unwrap();
    assert!(!app.screen().matches("id:inbox-row-req-71d0").unwrap());
    app.press("id:inbox-answered-toggle").unwrap();
    app.press("id:inbox-answered-row-req-71d0").unwrap();
    app.press("id:inbox-open-run").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    assert!(
        app.screen()
            .matches("id:run-footer-summary >> text:Succeeded")
            .unwrap()
    );

    app.send_host_event("toggle-demo", true.into()).unwrap();
    app.wait_for("payments").unwrap();
    assert!(!app.screen().shows("api-gateway"));
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("payments · 1 run").unwrap();
    assert!(app.screen().shows("Fixed thing 41"));
    assert_eq!(db.list_projects().unwrap(), [project]);
    assert_eq!(db.list_all_workflow_runs().unwrap(), saved);
    assert_eq!(db.load_preferences().unwrap(), Some(prefs));
    assert!(db.load_project_work_queue(1).unwrap().is_none());
}

#[test]
fn demo_request_changes_restarts_only_the_reviewed_run() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    app.press("id:dashboard-live-request-req-71d0").unwrap();
    app.press("id:inbox-request-changes").unwrap();
    app.press("id:review-send").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("Codex · addressing review feedback").unwrap();
    app.press("id:sidebar-run-history-1").unwrap();
    app.type_text("id:runs-search", "issue-318-auth").unwrap();
    app.wait_for("Showing 1–1 of 1").unwrap();
    app.press("id:runs-row-41").unwrap();
    app.wait_for("api-gateway · Run #41").unwrap();
    app.press_key("mod+4").unwrap();
    app.wait_for("text:/Addressing review feedback/").unwrap();
    assert!(!app.screen().matches("id:wf-approve-gate-btn").unwrap());
    app.press_key("mod+i").unwrap();
    assert!(app.screen().matches("id:inbox-row-req-8f2c").unwrap());
    assert!(!app.screen().matches("id:inbox-row-req-71d0").unwrap());
}

/// In Demo Mode the Workspace page sums up the sample project: its Inbox items, which open in the
/// Inbox, its work queue and issue source, and what it used this week as the Dashboard counts it,
/// with nothing held back (BRUK-223).
#[test]
fn demo_mode_sums_up_the_sample_project_on_its_workspace() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));
    let tokens = (0..3)
        .find_map(|i| {
            let label = app
                .screen()
                .accessibility(Some(&format!("id:dashboard-tokens-legend-{i}")))
                .unwrap()?
                .name;
            label
                .strip_prefix("api-gateway, ")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .unwrap();

    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-runs-summary").unwrap();
    assert!(
        app.screen()
            .matches("id:workspace-runs-summary >> text:2 running · 1 needs approval · 2 waiting")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:workspace-queue-summary >> text:GitHub \u{b7} acme/api-gateway")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:workspace-queue-summary-intake")
            .unwrap()
    );
    assert!(app.screen().shows("Waiting in Inbox \u{b7} 3"));
    assert!(
        app.screen()
            .matches("role:button[Open in Inbox: Review before the pull request]")
            .unwrap()
    );

    assert!(app.screen().shows("Usage · This week"));
    assert!(
        app.screen()
            .matches(&format!(
                "id:workspace-usage-summary >> text:{} tokens",
                factory_storage::format_tokens(tokens)
            ))
            .unwrap()
    );
    // Demo Mode starts no real runs, so nothing is held back, and nothing else needs fixing.
    assert!(!app.screen().matches("id:workspace-health").unwrap());

    // An item opens in the Inbox, selected.
    app.press("role:button[Open in Inbox: Review before the pull request]")
        .unwrap();
    app.wait_for("id:inbox-approve-review").unwrap();

    // The header opens the sample's Work queue.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-open-work-queue").unwrap();
    app.press("id:workspace-open-work-queue").unwrap();
    app.wait_for("api-gateway \u{b7} GitHub \u{b7} acme/api-gateway")
        .unwrap();
}

/// The Workspace page lists Demo Mode's sample workflows for the project, and Run… there starts
/// one from its inputs as on the Workflows page.
#[test]
fn the_workspace_starts_a_sample_workflow_from_its_inputs() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Workflow runs").unwrap();
    app.wait_for("id:workspace-workflow-fix-issue").unwrap();

    // Fix issue asks for its required issue: Start waits until one is picked.
    app.press("id:workspace-workflow-fix-issue").unwrap();
    app.press("id:workspace-run").unwrap();
    app.wait_for("id:workspace-run-card").unwrap();
    assert!(app.screen().shows("issue · issue · required"));
    assert!(!app.screen().enabled("id:workspace-run-start").unwrap());
    let search = "role:combobox[Search issues for issue]";
    app.type_text(search, "not in this project").unwrap();
    app.wait_for("No issues match “not in this project”.")
        .unwrap();
    app.press_key("escape").unwrap();
    assert_eq!(app.screen().input_text(search).unwrap(), Some(""));
    app.type_text(search, "  #331  ").unwrap();
    app.wait_for("id:workspace-run-issue-issue-github-issue-331")
        .unwrap();
    assert!(!app.screen().enabled("id:workspace-run-start").unwrap());
    app.press_key("enter").unwrap();
    assert!(app.screen().enabled("id:workspace-run-start").unwrap());

    // A keyboard user can clear the selected issue without starting the run.
    app.press_key("down").unwrap();
    app.wait_for("role:option[None]").unwrap();
    app.type_text(search, "None").unwrap();
    app.press_key("enter").unwrap();
    assert!(!app.screen().enabled("id:workspace-run-start").unwrap());
    app.type_text(search, "331").unwrap();
    app.press_key("enter").unwrap();
    assert!(app.screen().enabled("id:workspace-run-start").unwrap());
    app.press("id:workspace-run-start").unwrap();
    app.wait_for("Started run #46 (Fix issue)").unwrap();
    assert!(!app.screen().matches("id:workspace-run-card").unwrap());
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("Showing 1–20 of 46").unwrap();
    app.press("id:runs-row-46").unwrap();
    app.wait_for("api-gateway · Run #46").unwrap();
}

/// In Demo Mode, a project click opens its Workspace page, and its Run history row and Run › Run
/// History (⌘Y) its Run history, including the simulated runs. The command
/// palette offers Run History, and Preferences the Workspace as the landing view.
#[test]
fn projects_open_on_the_workspace_and_preferences_offer_it_as_the_landing_view() {
    let temp = TempDir::new().unwrap();
    let mut app = start_with_demo_db(temp.path().join("factory.db"));

    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("Run inspector").unwrap();
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("api-gateway · 45 runs").unwrap();
    assert!(app.screen().matches("id:runs-row-41").unwrap());
    assert!(!app.screen().matches("Run inspector").unwrap());
    app.press("id:sidebar-work-queue-1").unwrap();
    app.wait_for("api-gateway · GitHub · acme/api-gateway")
        .unwrap();
    app.press_key("mod+y").unwrap();
    app.wait_for("Showing 1–20 of 45").unwrap();

    // The command palette offers Run History.
    app.press_key("mod+k").unwrap();
    app.wait_for("label:Search commands").unwrap();
    app.type_text("label:Search commands", "go to").unwrap();
    app.wait_for("Go to Run History").unwrap();
    app.press_key("escape").unwrap(); // Clear the query.
    app.press_key("escape").unwrap(); // Dismiss the palette.

    // Preferences offers it as the landing view.
    app.press_key("mod+,").unwrap();
    app.wait_for("id:prefs-tab-general").unwrap();
    app.press("id:prefs-tab-general").unwrap();
    app.wait_for("Default landing view").unwrap();
    assert!(app.screen().shows("Workspace"));
}

/// Saves runs `numbers` of project `project`'s workflow Fix in the database at `db_path`, a minute
/// apart: every third failed and the others done, and #12 worked on issue 12 on its own branch.
fn save_ended_runs(
    db_path: &Path,
    project: &factory_types::Project,
    numbers: std::ops::RangeInclusive<u32>,
) {
    let db = factory_core::ProjectDatabase::open(db_path).unwrap();
    let day_ago = factory_core::current_unix_seconds() - 86_400;
    for number in numbers {
        let status = if number % 3 == 0 {
            factory_core::RunExecutionState::Failed
        } else {
            factory_core::RunExecutionState::Succeeded
        };
        let mut view = factory_core::WorkflowRunViewData::empty(&project.name, "Fix");
        view.run_number = number;
        view.execution_state = status;
        let started_at = day_ago + i64::from(number) * 60;
        db.save_workflow_run(&factory_storage::PersistedWorkflowRun {
            id: format!("run-fix-{number}"),
            project_id: project.id,
            project_name: project.name.clone(),
            workflow_id: "fix".to_owned(),
            workflow_name: "Fix".to_owned(),
            run_number: number,
            status,
            provider: "Claude".to_owned(),
            work_key: (number == 12).then(|| {
                factory_types::WorkKey::new(
                    factory_types::ProjectSourceId::new("github"),
                    factory_types::WorkKind::Issue,
                    12,
                )
            }),
            branch_name: if number == 12 {
                "agent/issue-12".to_owned()
            } else {
                String::new()
            },
            total_tokens: 1_200,
            total_cost_micros: 840_000,
            duration_ms: 72_000,
            summary: format!("Fixed thing {number}"),
            view,
            started_at,
            finished_at: Some(started_at + 72),
        })
        .unwrap();
    }
}

/// A project's Run history lists its runs 20 to a page, newest first, and moves among the pages;
/// a run on any of them opens in the run view, and the page is kept for when the Run history
/// opens again. Its runs narrow by status and search, it says when none is kept, and 50 to a page
/// fit 45 runs on one (BRUK-218).
#[test]
fn the_run_history_pages_through_a_projects_runs_and_opens_any_of_them() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    std::fs::create_dir_all(&payments).unwrap();
    let project = factory_core::ProjectDatabase::open(&db_path)
        .unwrap()
        .register_project("payments", &payments, "main", "")
        .unwrap();
    save_ended_runs(&db_path, &project, 1..=45);
    let mut app = start_with_db(db_path);

    // Its Run history row opens it on the newest 20 of its 45 runs.
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("Showing 1\u{2013}20 of 45").unwrap();
    assert!(app.screen().shows("payments \u{b7} 45 runs"));
    assert!(
        app.screen()
            .matches("id:runs-row-45-status >> text:Failed")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:runs-row-44-status >> text:Done")
            .unwrap()
    );
    assert!(app.screen().shows("Fixed thing 44"));
    assert!(!app.screen().matches("id:runs-row-25").unwrap());
    assert!(app.screen().matches("id:runs-pagination").unwrap());

    // Next shows the next 20, and the third page the oldest 5.
    app.press("id:runs-page-next").unwrap();
    app.wait_for("Showing 21\u{2013}40 of 45").unwrap();
    assert!(app.screen().matches("id:runs-row-25").unwrap());
    assert!(!app.screen().matches("id:runs-row-45").unwrap());
    app.press("id:runs-page-3").unwrap();
    app.wait_for("Showing 41\u{2013}45 of 45").unwrap();
    assert!(app.screen().matches("id:runs-row-5").unwrap());
    assert!(!app.screen().matches("id:runs-row-6").unwrap());

    // Arrows select without opening. Enter opens the highlighted run.
    app.wait_for("role:grid[Run history]").unwrap();
    app.tab_to("id:runs-table");
    app.press_key("end").unwrap();
    app.press_key("up").unwrap();
    assert!(app.screen().matches("id:runs-row-2").unwrap());
    app.press_key("enter").unwrap();
    app.wait_for("id:rp-state").unwrap();
    assert!(crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #2"));
    assert!(!app.screen().matches("id:runs-page").unwrap());

    // Back on the Run history, it's on the same page, and Previous goes back one.
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("Showing 41\u{2013}45 of 45").unwrap();
    app.press("id:runs-page-previous").unwrap();
    app.wait_for("Showing 21\u{2013}40 of 45").unwrap();

    // Failed & stopped keeps every third run, from the first page, on one.
    app.press("id:runs-filter-failed").unwrap();
    app.wait_for("Showing 1\u{2013}15 of 15").unwrap();
    assert!(app.screen().matches("id:runs-row-45").unwrap());
    assert!(!app.screen().matches("id:runs-row-44").unwrap());
    assert!(!app.screen().matches("id:runs-pagination").unwrap());
    assert!(app.screen().matches("id:runs-clear-filters").unwrap());

    // A search for issue 12 keeps its run, which says its issue and branch; it failed, so none is
    // done.
    app.press("id:runs-filter-all").unwrap();
    app.type_text("id:runs-search", "#12").unwrap();
    app.wait_for("Showing 1\u{2013}1 of 1").unwrap();
    assert!(
        app.screen()
            .shows("Fix \u{b7} Issue #12 \u{b7} Branch agent/issue-12")
    );
    assert!(
        app.screen()
            .matches("id:runs-row-12-status >> text:Failed")
            .unwrap()
    );
    app.press("id:runs-filter-done").unwrap();
    app.wait_for("id:runs-no-match").unwrap();
    assert!(app.screen().shows("No runs match these filters."));
    app.press("id:runs-no-match-clear").unwrap();
    app.wait_for("Showing 1\u{2013}20 of 45").unwrap();
    assert!(!app.screen().matches("id:runs-clear-filters").unwrap());

    // 50 to a page fit all 45 on one.
    app.press("id:runs-page-size").unwrap();
    app.press("role:option[50 per page]").unwrap();
    app.wait_for("Showing 1\u{2013}45 of 45").unwrap();
    assert!(!app.screen().matches("id:runs-pagination").unwrap());
}

/// A project's Run history follows its runs as they go: one held before a step is listed and
/// marked on its sidebar row, and one started is listed as running, marked on the row as well,
/// then as done once it ends, without leaving the page. The Workspace page's All Runs opens it
/// (BRUK-218).
#[test]
fn the_run_history_follows_runs_as_they_go_and_marks_held_ones() {
    use factory_ui_kit::palette;

    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[(
            "slow.yaml",
            r##"id: slow
meta: {bruk: {name: Slow}}
description: Takes its time
initial: Wait
states:
  Wait:
    invoke: {id: wait, src: bruk.shell, input: {command: sleep 3}, onDone: {target: done}}
  done: {type: final}
"##,
        )],
    );
    save_held_run(&db_path, &payments);
    let mut app = start_with_db(db_path);

    // The held run is listed, kept among those active and marked on the sidebar row.
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-runs-all").unwrap();
    let status_color = |app: &App, selector: &str| app.screen().span_style(selector).unwrap().color;
    let theme = palette::Theme::default();
    let held = status_color(&app, "id:workspace-run-row-1-status >> text:Frozen");
    assert_eq!(held, theme.color(palette::pill_warning_text()).light.into());
    assert_eq!(
        status_color(&app, "id:workspace-inspector-status >> text:Frozen"),
        held
    );
    app.press("id:workspace-runs-all").unwrap();
    app.wait_for("id:runs-row-1-status >> text:Frozen").unwrap();
    assert_eq!(
        status_color(&app, "id:runs-row-1-status >> text:Frozen"),
        held
    );
    assert!(app.screen().shows("Stopped before step 'Plan'"));
    assert!(
        app.screen()
            .matches("id:sidebar-run-history-1-held")
            .unwrap()
    );
    app.press("id:runs-filter-active").unwrap();
    app.wait_for("Showing 1\u{2013}1 of 1").unwrap();
    app.press("id:runs-filter-done").unwrap();
    app.wait_for("id:runs-no-match").unwrap();
    app.press("id:runs-filter-all").unwrap();

    // Slow, started, is listed as running and marked so on the row, then as done once it ends.
    app.press("id:sidebar-project-1").unwrap();
    run_from_workspace(&mut app, "slow", "Started run #2 (Slow)");
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("id:runs-row-2-status >> text:Running")
        .unwrap();
    assert_eq!(
        status_color(&app, "id:runs-row-2-status >> text:Running"),
        theme.color(palette::link_blue()).light.into()
    );
    assert!(
        app.screen()
            .matches("id:sidebar-run-history-1-running")
            .unwrap()
    );
    assert!(app.screen().shows("Showing 1\u{2013}2 of 2"));
    app.wait_for_within(
        "id:runs-row-2-status >> text:Done",
        std::time::Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(
        status_color(&app, "id:runs-row-2-status >> text:Done"),
        theme.color(palette::success_text()).light.into()
    );
    app.wait_for_gone(
        "id:sidebar-run-history-1-running",
        std::time::Duration::from_secs(10),
    )
    .unwrap();
    assert!(app.screen().shows("Showing 1\u{2013}2 of 2"));
    assert!(
        app.screen()
            .matches("id:runs-row-1-status >> text:Frozen")
            .unwrap()
    );
}

/// On the Workflows page, a workflow's Recent runs each open the run pressed, an older one as well
/// as its latest, and All Runs opens the project's Run history on that workflow's runs (BRUK-218).
#[test]
fn a_workflows_recent_runs_open_the_run_pressed_and_all_its_runs() {
    let temp = TempDir::new().unwrap();
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[(
            "tag.yaml",
            r##"id: tag
meta: {bruk: {name: Tag}}
description: Tags a release
initial: Tag
states:
  Tag:
    invoke: {id: tag, src: bruk.shell, input: {command: echo tagged}, onDone: {target: done}}
  done: {type: final}
"##,
        )],
    );
    let mut app = start_with_db(temp.path().join("factory.db"));
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    app.wait_for("id:workspace-runs-empty").unwrap();
    run_from_workspace(&mut app, "tag", "Completed 'Tag' (1 step)");
    app.press("id:sidebar-project-1").unwrap();
    app.wait_for("id:workspace-run-row-1 >> text:Done").unwrap();
    run_from_workspace(&mut app, "tag", "Completed 'Tag' (1 step)");

    // Tag's first run opens, though its run view showed its second.
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-row-tag").unwrap();
    app.press("id:wfo-row-tag").unwrap();
    app.wait_for("id:wfo-recent-run-1").unwrap();
    app.press("id:wfo-recent-run-1").unwrap();
    app.wait_for("id:rp-state").unwrap();
    assert!(crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #1"));

    // All Runs opens the Run history on Tag's runs.
    app.press("id:sidebar-workflows-1").unwrap();
    app.press("id:wfo-row-tag").unwrap();
    app.wait_for("id:wfo-recent-runs-all").unwrap();
    app.press("id:wfo-recent-runs-all").unwrap();
    app.wait_for("Showing 1\u{2013}2 of 2").unwrap();
    assert!(
        app.screen()
            .matches("id:runs-workflow-select >> text:Tag")
            .unwrap()
    );
    assert!(app.screen().matches("id:runs-clear-filters").unwrap());
    assert!(app.screen().matches("id:runs-row-2").unwrap());
    assert!(app.screen().matches("id:runs-row-1").unwrap());
}

/// A workflow name too long for the Run history's workflow filter and for one line of a
/// workflow's tile on the Workspace page.
const LONG_WORKFLOW_NAME: &str = "Triage and fix every issue the tracker sends us each week";

/// The Run history's workflow filter grows with a short workflow name, but stops at its widest
/// for a long one, which it cuts with an ellipsis before its chevron, and stays in the filter bar
/// (BRUK-234).
#[test]
fn the_run_history_workflow_filter_cuts_a_long_workflow_name() {
    use nsh_core::EllipsizeMode;

    /// The widest the filter's button grows.
    const MAX_WIDTH: f32 = 240.0;
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[(
            "triage.yaml",
            &format!(
                r##"id: triage
meta:
  bruk:
    name: {LONG_WORKFLOW_NAME}
description: Triages issues
initial: Triage
states:
  Triage:
    invoke: {{id: triage, src: bruk.shell, input: {{command: echo triaged}}, onDone: {{target: done}}}}
  done: {{type: final}}
"##
            ),
        )],
    );
    factory_core::ProjectDatabase::open(&db_path)
        .unwrap()
        .register_project("payments", &payments, "main", "")
        .unwrap();
    let mut app = start_with_db(db_path);
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("id:runs-filters").unwrap();
    let (filter, bar) = ("id:runs-workflow-select", "id:runs-filters");

    // All workflows keeps to one line, uncut, in a button narrower than its widest.
    let short = format!("{filter} >> text:All workflows");
    let layout = Layout::of(app.screen());
    layout.assert_one_line(&short);
    layout.assert_inside(&short, filter);
    assert!(
        layout.edges(filter).width() < MAX_WIDTH,
        "{:?}",
        layout.edges(filter)
    );

    // The long name is cut with an ellipsis in a button at its widest, which leaves its chevron
    // room after the name and stays in the filter bar.
    app.press(filter).unwrap();
    app.press(&format!("role:option[{LONG_WORKFLOW_NAME}]"))
        .unwrap();
    let long = format!("{filter} >> text:{LONG_WORKFLOW_NAME}");
    app.wait_for(&long).unwrap();
    let layout = Layout::of(app.screen());
    let button = layout.edges(filter);
    assert!(
        (button.width() - MAX_WIDTH).abs() < 0.5,
        "{filter} is {button:?}"
    );
    layout.assert_inside(filter, bar);
    layout.assert_inside(&long, filter);
    layout.assert_truncated(&long, EllipsizeMode::Tail);
    // The chevron, 13 points wide, after an 8-point gap and before the 10-point padding.
    assert!(
        layout.edges(&long).right + 8.0 + 13.0 <= button.right - 10.0 + 0.5,
        "{:?} leaves no room for the chevron in {button:?}",
        layout.edges(&long)
    );
}

/// A definition pack whose name makes its workflows' origin badge, `Definition pack · <name>`, too
/// long for a workflow's tile on the Workspace page.
const LONG_PACK_NAME: &str = "acme-platform-engineering-shared";

/// The Workspace page keeps a workflow's long name and its long definition pack badge inside the
/// workflow's tile: the name wraps onto more lines, and the badge, on the line after it, is cut
/// with an ellipsis. A short name keeps its short badge beside it, both on one line, uncut
/// (BRUK-240).
#[test]
fn a_long_workflow_name_and_pack_badge_stay_inside_their_workspace_tile() {
    use nsh_core::EllipsizeMode;

    let temp = TempDir::new().unwrap();
    let payments = temp.path().join("payments");
    project_with_workflows(
        &payments,
        &[(
            "ship.yaml",
            r##"id: ship
meta: {bruk: {name: Ship}}
description: Ships a release
initial: Ship
states:
  Ship:
    invoke: {id: ship, src: bruk.shell, input: {command: echo shipped}, onDone: {target: done}}
  done: {type: final}
"##,
        )],
    );
    let pack = temp.path().join(LONG_PACK_NAME);
    std::fs::create_dir_all(pack.join("workflows")).unwrap();
    std::fs::write(
        pack.join("workflows/triage.yaml"),
        format!(
            r##"id: triage
meta:
  bruk:
    name: {LONG_WORKFLOW_NAME}
description: Triages issues
initial: Triage
states:
  Triage:
    invoke: {{id: triage, src: bruk.shell, input: {{command: echo triaged}}, onDone: {{target: done}}}}
  done: {{type: final}}
"##
        ),
    )
    .unwrap();
    std::fs::write(
        payments.join(".agents/bruk/bruk.yaml"),
        format!(
            "schema_version: 1\nmodules:\n  - name: {LONG_PACK_NAME}\n    source:\n      path: {}\n",
            pack.display()
        ),
    )
    .unwrap();
    let mut app = start_with_db(temp.path().join("factory.db"));
    register_project(&mut app, "payments", &payments);
    app.press("role:button[Open Workspace]").unwrap();
    let tile = "id:workspace-workflow-triage";
    app.wait_for(tile).unwrap();
    let layout = Layout::of(app.screen());

    // The long name wraps inside the tile, and the badge is cut on the line after it.
    let name = format!("{tile} >> text:{LONG_WORKFLOW_NAME}");
    let badge = format!("{tile}-origin");
    let badge_text = format!("{badge} >> text:Definition pack \u{b7} {LONG_PACK_NAME}");
    layout.assert_inside(&name, tile);
    layout.assert_wraps(&name);
    layout.assert_inside(&badge, tile);
    layout.assert_inside(&badge_text, &badge);
    layout.assert_truncated(&badge_text, EllipsizeMode::Tail);
    assert!(layout.edges(&badge).top >= layout.edges(&name).bottom);

    // A short name keeps its short badge beside it, both on one line, uncut.
    let tile = "id:workspace-workflow-ship";
    let (name, badge) = (format!("{tile} >> text:Ship"), format!("{tile}-origin"));
    layout.assert_one_line(&name);
    layout.assert_one_line(&format!("{badge} >> text:Project"));
    layout.assert_inside(&badge, tile);
    let (name, badge) = (layout.edges(&name), layout.edges(&badge));
    assert!(
        badge.left > name.right && badge.top < name.bottom,
        "{badge:?} isn't beside {name:?}"
    );
}

#[test]
fn keyboard_selection_deletes_only_the_requested_failed_run() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo = temp.path().join("payments");
    std::fs::create_dir_all(&repo).unwrap();
    let db = factory_core::ProjectDatabase::open(&db_path).unwrap();
    let project = db.register_project("payments", &repo, "main", "").unwrap();
    save_ended_runs(&db_path, &project, 1..=3);
    let mut app = start_with_db(db_path);
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("id:runs-row-3").unwrap();
    app.tab_to("id:runs-table");
    app.press_key("home").unwrap();
    app.wait_for("Delete Run #3…").unwrap();
    app.answer_dialogs_myself();
    app.tab_to("id:runs-delete-selected");
    app.press_key("space").unwrap();
    app.choose_alert("Delete Run");
    app.wait_for("Showing 1–2 of 2").unwrap();
    assert!(!app.screen().matches("id:runs-row-3").unwrap());
    assert!(db.get_workflow_run_by_id("run-fix-2").unwrap().is_some());
    assert!(db.run_was_deleted("run-fix-3").unwrap());
    app.press("id:runs-row-2").unwrap();
    app.wait_for("id:rp-state").unwrap();
    assert!(crate::run_page::activity::name(&app, "id:app-header-subtitle").ends_with(" · Run #2"));
}

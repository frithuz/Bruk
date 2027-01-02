//! The visual editor against a project catalog, using real NSH events.

use std::{fs, path::PathBuf};

use crate::common::{App, Layout};
use factory_ui_workflows::chart_editor::{workflow_editor_header, workflow_editor_view};
use factory_workflows::chart::Document;
use nsh_core::{element::Root, prelude::*};
use tempfile::TempDir;

mod words;

#[component]
fn EditorWindow() -> impl IntoElement {
    nsh_core::element::desktop::window()
        .id("editor")
        .content(|| {
            view()
                .flex_1()
                .child(workflow_editor_header())
                .child(workflow_editor_view())
        })
}

struct Fixture {
    _temp: TempDir,
    db: PathBuf,
    file: PathBuf,
}

impl Fixture {
    fn new(source: &str) -> Self {
        let temp = TempDir::new().unwrap();
        let db = temp.path().join("factory.db");
        let repo = temp.path().join("repo");
        let dir = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ship.yaml");
        fs::write(&file, source).unwrap();
        factory_core::ProjectDatabase::open(&db)
            .unwrap()
            .register_project("repo", &repo, "main", "")
            .unwrap();
        Self {
            _temp: temp,
            db,
            file,
        }
    }

    fn start(&self) -> App {
        let db = self.db.clone();
        let mut app = crate::common::start_window(Root::new::<EditorWindow>(|| ()), move || {
            factory_store::init_with_database_path(&db, factory_runner::LocalRunner);
            factory_store::open_workflows_for_project(1);
            factory_store::chart_editor::open("ship");
        });
        app.wait_for("id:wfe-add-state").unwrap();
        app
    }

    fn read(&self) -> Document {
        Document::parse_draft(&fs::read_to_string(&self.file).unwrap()).unwrap()
    }
}

#[test]
fn keyboard_and_route_navigation_reveal_long_titles_beyond_the_first_screen() {
    use std::fmt::Write;
    let mut source = String::from(
        "id: ship\ninitial: review\nstates:\n  review:\n    invoke:\n      id: approve\n      src: bruk.gate\n      onDone: {target: item47}\n",
    );
    let long = "Inspect review changes ".repeat(10);
    for index in 0..48 {
        writeln!(
            source,
            "  item{index}: {{type: final, meta: {{bruk: {{name: '{long}{index}'}}}}}}"
        )
        .unwrap();
    }
    let fixture = Fixture::new(&source);
    let mut app = fixture.start();
    app.press_key("down").unwrap();
    app.wait_for("id:wfe-selected >> id:wfe-state-review")
        .unwrap();
    app.press("label:Go to item47").unwrap();
    app.wait_for("id:wfe-selected >> id:wfe-state-item47")
        .unwrap();
    app.wait_until_idle().unwrap();
    let layout = Layout::of(app.screen());
    layout.assert_inside("id:wfe-state-item47", "id:wfe-diagram-scroll");
    layout.assert_wraps("id:wfe-state-item47 >> text:/Inspect review changes/");
    app.press_key("up").unwrap();
    app.wait_for("id:wfe-selected >> id:wfe-state-item46")
        .unwrap();
    app.wait_until_idle().unwrap();
    Layout::of(app.screen()).assert_inside("id:wfe-state-item46", "id:wfe-diagram-scroll");
    assert_eq!(fs::read_to_string(&fixture.file).unwrap(), source);
}

#[test]
fn create_workflow_states_and_bind_named_shell_work() {
    let fixture =
        Fixture::new("# handwritten\nid: ship\nmeta: {bruk: {draft: true}}\nstates: {}\n");
    let mut app = fixture.start();
    app.type_text("id:wfe-field/meta/bruk/name", "Ship release")
        .unwrap();
    app.type_text("id:wfe-field/meta/bruk/max_parallel_steps", "4")
        .unwrap();
    app.press("id:wfe-apply").unwrap();
    app.type_text("id:wfe-new-key", "build").unwrap();
    app.press("id:wfe-add-initial").unwrap();
    app.wait_for("id:wfe-state-build").unwrap();
    app.type_text("id:wfe-new-invoke-id", "compile").unwrap();
    app.press("id:wfe-add-bruk.shell").unwrap();
    app.wait_for("id:wfe-field/states/build/invoke/input/command")
        .unwrap();
    for (label, id) in [
        ("State key", "wfe-new-key"),
        ("Selected state key", "wfe-state-key"),
        (
            "Invocation ID · compile",
            "wfe-field/states/build/invoke/id",
        ),
    ] {
        assert_eq!(
            app.screen().id(&format!("label:{label}")).unwrap(),
            app.screen().id(&format!("id:{id}")).unwrap()
        );
    }
    let layout = Layout::of(app.screen());
    for tab in ["details", "transitions", "actions", "scope"] {
        layout.assert_inside(&format!("id:wfe-tab-{tab}"), "id:wfe-inspector");
    }
    layout.assert_inside("id:wfe-header-run", "id:wfe-header");
    layout.assert_within_sides(
        "id:wfe-field/states/build/invoke/input/command",
        "id:wfe-inspector",
    );
    app.type_text(
        "id:wfe-field/states/build/invoke/input/command",
        "cargo build",
    )
    .unwrap();
    app.press("id:wfe-apply").unwrap();
    app.type_text("id:wfe-new-key", "done").unwrap();
    app.press("id:wfe-add-state").unwrap();
    app.press("id:wfe-state-final").unwrap();
    app.press("id:wfe-undo").unwrap();
    app.wait_for("Mark final").unwrap();
    app.press("id:wfe-redo").unwrap();
    app.wait_for("Unset final").unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    let doc = fixture.read();
    assert!(doc.source().starts_with("# handwritten\n"));
    assert_eq!(doc.metadata().max_parallel_steps, Some(4));
    assert_eq!(doc.metadata().name, "Ship release");
    assert_eq!(doc.machine()["initial"], "build");
    let invoke = &doc.machine()["states"]["build"]["invoke"];
    assert_eq!(invoke["id"], "compile");
    assert_eq!(invoke["src"], "bruk.shell");
    assert_eq!(invoke["input"]["command"], "cargo build");
    assert_eq!(doc.machine()["states"]["done"]["type"], "final");
    drop(app);
    let mut app = fixture.start();
    app.press("id:wfe-state-build").unwrap();
    app.wait_for("id:wfe-field/states/build/invoke/input/command")
        .unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(fixture.read().source(), doc.source());
}

#[test]
fn create_a_choice_in_the_inspector_and_run_the_saved_guard_order() {
    let fixture = Fixture::new(
        r#"id: ship
initial: build
states:
  build:
    invoke:
      id: compile
      src: bruk.shell
      input: {command: compile}
  ok: {type: final}
  failed: {type: final}
"#,
    );
    let mut app = fixture.start();
    app.press("id:wfe-state-build").unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    let ptr = "/states/build/invoke";
    for target in ["ok", "failed", "ok"] {
        app.type_text(&format!("id:wfe-target{ptr}"), target)
            .unwrap();
        app.press(&format!("id:wfe-add{ptr}/onDone")).unwrap();
    }
    for (index, condition) in ["event.output.exit_code == 0", "event.output.exit_code < 2"]
        .iter()
        .enumerate()
    {
        app.press(&format!("id:wfe-when{ptr}/onDone/{index}"))
            .unwrap();
        app.type_text(
            &format!("id:wfe-field{ptr}/onDone/{index}/guard/params/expr"),
            condition,
        )
        .unwrap();
        app.press("id:wfe-apply").unwrap();
    }
    let outcome = |app: &mut App| {
        app.press("id:wfe-header-save").unwrap();
        app.wait_until_idle().unwrap();
        let machine = factory_workflows::registry::Registry::default()
            .compile(&fixture.read())
            .unwrap();
        let mut run = machine.start("test", serde_json::json!({}), 0).unwrap();
        run.apply(factory_workflows::machine::Event::Completed(
            run.pending()[0].id.clone(),
            serde_json::json!({"exit_code":0}),
        ))
        .unwrap();
        run.active_states().join(",")
    };
    assert!(outcome(&mut app).contains("ok"));
    app.press(&format!("id:wfe-order{ptr}/onDone/1/0")).unwrap();
    assert!(outcome(&mut app).contains("failed"));
    app.press("id:wfe-undo").unwrap();
    assert!(outcome(&mut app).contains("ok"));
}

#[test]
fn author_nested_parallel_gates_with_repeated_local_state_names() {
    let fixture =
        Fixture::new("id: ship\ninitial: review\nstates:\n  review: {}\n  done: {type: final}\n");
    let mut app = fixture.start();
    app.press("id:wfe-state-review").unwrap();
    app.press("id:wfe-tab-scope").unwrap();
    app.press("id:wfe-parallel").unwrap();
    for lane in ["design", "code"] {
        app.press("id:wfe-state-review").unwrap();
        app.press("id:wfe-tab-scope").unwrap();
        app.type_text("id:wfe-child-name", lane).unwrap();
        app.press("id:wfe-child").unwrap();
        app.type_text("id:wfe-child-name", "ask").unwrap();
        app.press("id:wfe-child-initial").unwrap();
        app.type_text("id:wfe-new-invoke-id", lane).unwrap();
        app.press("id:wfe-add-bruk.gate").unwrap();
        app.press("id:wfe-tab-transitions").unwrap();
        let invoke = format!("/states/review/states/{lane}/states/ask/invoke");
        app.type_text(&format!("id:wfe-target{invoke}"), "ok")
            .unwrap();
        app.press(&format!("id:wfe-add{invoke}/onDone")).unwrap();
        app.type_text("id:wfe-new-key", "ok").unwrap();
        app.press("id:wfe-add-state").unwrap();
        app.press("id:wfe-tab-details").unwrap();
        app.press("id:wfe-state-final").unwrap();
        app.press("id:wfe-tab-actions").unwrap();
        app.press("id:wfe-lane-ok").unwrap();
    }
    app.press("id:wfe-state-review").unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    app.type_text("id:wfe-target/states/review", "done")
        .unwrap();
    app.press("id:wfe-add/states/review/onDone").unwrap();
    app.press("id:wfe-join-all/states/review/onDone").unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    let doc = fixture.read();
    assert_eq!(doc.machine()["states"]["review"]["type"], "parallel");
    let machine = factory_workflows::registry::Registry::default()
        .compile(&doc)
        .unwrap();
    let mut run = machine.start("test", serde_json::json!({}), 0).unwrap();
    assert_eq!(run.pending().len(), 2);
    for task in run.pending().to_vec() {
        run.apply(factory_workflows::machine::Event::Completed(
            task.id,
            serde_json::json!({"choice":"ok","output":"ok"}),
        ))
        .unwrap();
    }
    assert_eq!(run.status(), factory_workflows::machine::Status::Done);
    drop(app);
    let mut app = fixture.start();
    app.press("id:wfe-state-review/design/ask").unwrap();
    app.wait_for("id:wfe-field/states/review/states/design/states/ask/invoke/id")
        .unwrap();
    app.press("id:wfe-state-review/code/ask").unwrap();
    app.wait_for("id:wfe-field/states/review/states/code/states/ask/invoke/id")
        .unwrap();
}

const ANNOTATED: &str = r#"# Check before release
id: ship
initial: wait
states:
  wait:
    description: A deliberate pause
    after:
      '5s': {target: ask, description: "Do this only once"} # keep both notes
  ask:
    invoke:
      id: approve
      description: Ask a human
      src: bruk.gate
      input:
        prompt: |-
          Ready to deploy?
          Release branch
      onDone:
        - description: Accepted
          guard: {type: bruk.when, params: {expr: "event.output.choice == 'approve'"}}
          target: done
        - description: Request a revision
          target: wait
  done: {type: final}
"#;

#[test]
fn export_uses_the_current_buffer_without_saving_or_applying_the_draft() {
    let fixture = Fixture::new(ANNOTATED);
    let mut app = fixture.start();
    let path = fixture.db.with_file_name("workflow.json");
    let field = "id:wfe-field/meta/bruk/name";
    app.type_text(field, "Private edit").unwrap();
    Layout::of(app.screen()).assert_inside("id:wfe-header-export", "id:wfe-header");
    app.on_save_dialog(None).unwrap();
    app.press("id:wfe-header-export").unwrap();
    app.wait_for("id:wfe-export-full").unwrap();
    Layout::of(app.screen()).assert_wraps("text:/Check for secrets/");
    app.press("id:wfe-export-full").unwrap();
    app.wait_until_idle().unwrap();
    assert!(!path.exists());
    assert!(app.screen().matches("id:wfe-apply").unwrap());

    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("id:wfe-header-export").unwrap();
    app.press("id:wfe-export-full").unwrap();
    app.wait_for("Exported workflow JSON").unwrap();
    let full: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(full["meta"]["bruk"]["name"], "Private edit");
    assert_eq!(
        full["states"]["ask"]["invoke"]["description"],
        "Ask a human"
    );
    assert!(app.screen().matches("id:wfe-apply").unwrap());
    assert_eq!(fixture.read().source(), ANNOTATED);

    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-yaml").unwrap();
    app.clear("id:wfe-yaml").unwrap();
    app.type_text(
        "id:wfe-yaml",
        &ANNOTATED.replace("target: ask", "target: done"),
    )
    .unwrap();
    app.press("id:wfe-header-export").unwrap();
    app.press("id:wfe-export-xstate").unwrap();
    app.wait_until_idle().unwrap();
    let diagram: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(diagram["states"]["s1"]["on"]["after_1"]["target"], "#s3");
    assert!(!diagram.to_string().contains("Ready to deploy?"));
    assert!(app.screen().shows("Unsaved changes"));
    assert_eq!(fixture.read().source(), ANNOTATED);
}

#[test]
fn broken_yaml_cannot_export_the_previous_chart() {
    let fixture = Fixture::new(ANNOTATED);
    let mut app = fixture.start();
    let path = fixture.db.with_file_name("untouched.json");
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("id:wfe-toggle-source").unwrap();
    app.clear("id:wfe-yaml").unwrap();
    app.type_text("id:wfe-yaml", "states: [").unwrap();
    app.press("id:wfe-header-export").unwrap();
    app.press("id:wfe-export-xstate").unwrap();
    app.wait_for("id:wfe-message").unwrap();
    assert!(app.screen().file_requests().is_empty());
    assert!(!path.exists());
    assert_eq!(fixture.read().source(), ANNOTATED);
}

#[test]
fn a_visual_delay_edit_changes_one_token_and_an_external_comment_stays_visible() {
    let fixture = Fixture::new(ANNOTATED);
    let mut app = fixture.start();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(fixture.read().source(), ANNOTATED);
    app.press("id:wfe-state-wait").unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    app.clear("id:wfe-trigger-key/states/wait/after/5s")
        .unwrap();
    app.type_text("id:wfe-trigger-key/states/wait/after/5s", "12s")
        .unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    let expected = ANNOTATED.replace("'5s'", "'12s'");
    assert_eq!(
        fixture.read().source(),
        expected,
        "{:?}",
        app.screen().texts()
    );
    app.press("id:wfe-state-ask").unwrap();
    let branch = "/states/ask/invoke/onDone";
    app.press(&format!("id:wfe-order{branch}/1/0")).unwrap();
    app.press("id:wfe-undo").unwrap();
    app.press("id:wfe-redo").unwrap();
    app.press("id:wfe-undo").unwrap();
    app.press("id:wfe-tab-details").unwrap();
    app.type_text("id:wfe-field/states/ask/meta/bruk/name", "Review request")
        .unwrap();
    let external = format!("{expected}# new external comment\n");
    fs::write(&fixture.file, &external).unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(fixture.read().source(), external);
    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-external").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("new external comment"))
    );
    assert!(
        app.screen()
            .input_text("id:wfe-yaml")
            .unwrap()
            .unwrap()
            .contains("Review request")
    );
    assert!(!app.screen().enabled("id:wfe-header-run").unwrap());
}

#[test]
fn an_unresolved_output_blocks_run_in_the_inspector_and_source_view() {
    let fixture = Fixture::new(ANNOTATED);
    let mut app = fixture.start();
    app.press("id:wfe-state-ask").unwrap();
    let field = "id:wfe-field/states/ask/invoke/input/prompt";
    app.clear(field).unwrap();
    app.type_text(field, "{{ steps.missing.output }}").unwrap();
    app.press("id:wfe-header-validate").unwrap();
    app.wait_for("id:wfe-diagnostic-0").unwrap();
    assert!(!app.screen().enabled("id:wfe-header-run").unwrap());
    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-yaml").unwrap();
    assert!(
        app.screen()
            .texts()
            .iter()
            .any(|t| t.contains("/states/ask/invoke/input/prompt"))
    );
    assert!(!app.screen().enabled("id:wfe-header-run").unwrap());
    app.press("id:wfe-diagnostic-0").unwrap();
    app.wait_for(field).unwrap();
    app.clear(field).unwrap();
    app.type_text(field, "Ready?").unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert!(app.screen().enabled("id:wfe-header-run").unwrap());
    assert_eq!(
        fixture.read().machine()["states"]["ask"]["invoke"]["input"]["prompt"],
        "Ready?"
    );
}

/// Two regions use the same local state name. The second pass must replace
/// neither the first visits nor the diagram that was frozen at launch.
#[test]
fn edited_revision_chart_keeps_both_visits_and_independent_gate_choices_after_restart() {
    let fixture = Fixture::new(
        r#"id: ship
meta: {bruk: {name: Release review}}
context: {round: 0}
initial: Build
states:
  Build:
    entry: [{type: bruk.increment, params: {field: round}}]
    invoke:
      id: build
      src: bruk.shell
      input:
        command: echo old
        env: {LABEL: "revision-{{ context.round }}"}
      onDone: {target: Review}
  Review:
    type: parallel
    states:
      code:
        initial: ask
        states:
          ask:
            meta: {bruk: {name: Code review}}
            invoke:
              id: code_review
              src: bruk.gate
              input:
                prompt: Review the code
                choices: [{id: tested, label: Tests pass}]
              onDone: {target: done}
          done: {type: final}
      design:
        initial: ask
        states:
          ask:
            meta: {bruk: {name: Design review}}
            invoke:
              id: design_review
              src: bruk.gate
              input:
                prompt: Review the design
                choices: [{id: checked, label: Design checked}]
              onDone: {target: done}
          done: {type: final}
    onDone: {target: Decision}
  Decision:
    always:
      - guard: {type: bruk.when, params: {expr: context.round == 1}}
        target: done
      - target: Build
  done: {type: final}
"#,
    );
    let change = |app: &mut App, at: &str, value: &str| {
        let field = format!("id:wfe-field{at}");
        app.wait_for(&field).unwrap();
        app.clear(&field).unwrap();
        app.type_text(&field, value).unwrap();
        app.press("id:wfe-apply").unwrap();
    };
    {
        let mut app = fixture.start();
        app.press("id:wfe-state-Build").unwrap();
        change(
            &mut app,
            "/states/Build/invoke/input/command",
            r#"echo "$LABEL""#,
        );
        app.press("id:wfe-state-Review/design/ask").unwrap();
        change(
            &mut app,
            "/states/Review/states/design/states/ask/invoke/input/prompt",
            "Check the latest mockup",
        );
        app.press("id:wfe-state-Decision").unwrap();
        app.press("id:wfe-tab-transitions").unwrap();
        change(
            &mut app,
            "/states/Decision/always/0/guard/params/expr",
            "context.round == 2",
        );
        app.press("id:wfe-header-save").unwrap();
        app.wait_until_idle().unwrap();
        assert!(
            fixture.read().source().contains("context.round == 2"),
            "{:?}",
            app.screen().texts()
        );
    }
    let mut app = crate::common::start_with_db(fixture.db.clone());
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-row-ship").unwrap();
    app.press("id:wfo-row-ship").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("id:wfe-state-Decision-edge-1 >> text:↰  Build")
        .unwrap();
    app.press("id:wfe-header-run").unwrap();
    app.wait_for("id:wfe-run-start").unwrap();
    app.press("id:wfe-run-start").unwrap();

    for visit in 1..=2 {
        app.wait_for("id:wf-run-state-Review/code/ask-badge >> text:/Needs approval/")
            .unwrap();
        app.wait_for("id:wf-run-state-Review/design/ask-badge >> text:/Needs approval/")
            .unwrap();
        app.press("id:wf-run-state-Review/design/ask").unwrap();
        app.wait_for("id:wf-gate-choice-checked").unwrap();
        assert!(!app.screen().matches("id:wf-gate-choice-tested").unwrap());
        app.press("id:wf-gate-choice-checked").unwrap();
        app.press("id:sidebar-inbox-btn").unwrap();
        app.wait_for("id:inbox-gate-choice-tested").unwrap();
        assert!(
            !app.screen()
                .matches("id:inbox-gate-choice-checked")
                .unwrap()
        );
        app.press("id:inbox-gate-choice-tested").unwrap();
        if visit == 1 {
            app.press("id:sidebar-run-history-1").unwrap();
            app.wait_for("id:runs-row-1").unwrap();
            app.press("id:runs-row-1").unwrap();
            app.wait_for("Build/build · Visit 2").unwrap();
        }
    }
    crate::common::wait_for_run_saved(&mut app, 1, factory_core::RunExecutionState::Succeeded);
    let db = factory_core::ProjectDatabase::open(&fixture.db).unwrap();
    let run = db.list_all_workflow_runs().unwrap().pop().unwrap();
    crate::common::assert_view_rebuilds_from_history(&mut app, &fixture.db, &run);
    let builds = run
        .view
        .steps
        .iter()
        .filter(|step| {
            step.node_path.to_string() == "Build/build"
                && step.status != factory_core::RunStepStatus::Skipped
        })
        .collect::<Vec<_>>();
    assert_eq!(builds.len(), 2);
    for (index, build) in builds.iter().enumerate() {
        assert!(format!("{:?}", build.transcript).contains(&format!("revision-{}", index + 1)));
    }
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for("id:wfo-row-ship").unwrap();
    app.press("id:wfo-row-ship").unwrap();
    app.press("id:wfo-inspector-edit").unwrap();
    app.wait_for("id:wfe-state-Review/design/ask").unwrap();
    app.press("id:wfe-state-Review/design/ask").unwrap();
    change(
        &mut app,
        "/states/Review/states/design/states/ask/meta/bruk/name",
        "New review title",
    );
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert!(fixture.read().source().contains("New review title"));
    drop(app);

    let mut app = crate::common::start_with_db(fixture.db.clone());
    app.press("id:sidebar-run-history-1").unwrap();
    app.wait_for("id:runs-row-1").unwrap();
    app.press("id:runs-row-1").unwrap();
    app.wait_for("id:wf-run-state-Review/design/ask >> text:Design review")
        .unwrap();
    assert!(!app.screen().shows("New review title"));
    assert!(!app.screen().shows("Build/build · Visit 3"));
    app.press("id:wf-run-state-Review/design/ask").unwrap();
    app.wait_for("id:wf-run-selected >> id:wf-run-state-Review/design/ask")
        .unwrap();
    app.wait_until_idle().unwrap();
    Layout::of(app.screen()).assert_inside(
        "id:wf-run-state-Review/design/ask",
        "id:wf-run-diagram-scroll",
    );
    app.press("id:wf-run-state-Review").unwrap();
    app.wait_for("id:wf-run-selected >> id:wf-run-state-Review")
        .unwrap();
    app.press_key("up").unwrap();
    app.wait_for("id:wf-run-selected >> id:wf-run-state-Build")
        .unwrap();
    app.wait_until_idle().unwrap();
    Layout::of(app.screen()).assert_inside("id:wf-run-state-Build", "id:wf-run-diagram-scroll");
    app.wait_for(&format!("Step {}", builds[1].number)).unwrap();
    for (index, build) in builds.iter().enumerate() {
        app.press(&format!("id:wf-step-card-{}", build.number))
            .unwrap();
        let tool = build
            .transcript
            .iter()
            .position(|event| matches!(event, factory_core::StepTranscriptEntry::ToolCall { .. }))
            .unwrap();
        app.press(&format!("id:wf-tool-card-{}-{tool}", build.number - 1))
            .unwrap();
        app.wait_for(&format!("revision-{}", index + 1)).unwrap();
    }
}

#[test]
fn annotated_operation_survives_visual_edits_and_dispatches_only_declared_inputs() {
    use factory_module_api::{
        CancelToken, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, StepTypeId,
        settings::SettingsMap,
        steps::{
            StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor,
            WorkflowStepHandler,
        },
    };
    use std::sync::{Arc, mpsc};
    #[derive(Clone)]
    struct Capture(mpsc::Sender<SettingsMap>);
    impl Module for Capture {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static("acme.capture"), "Capture", "0.1.0")
                .with_step_type(StepTypeId::from_static("send"))
        }
        fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
            vec![Arc::new(self.clone())]
        }
    }
    impl WorkflowStepHandler for Capture {
        fn descriptor(&self) -> StepTypeDescriptor {
            StepTypeDescriptor::new(StepTypeId::from_static("send"), "Send", "S")
                .with_input(StepPort::text("description", "Description").with_required(true))
                .with_input(StepPort::text("prompt", "Prompt").with_required(true))
        }
        fn execute(
            &self,
            _ctx: &ModuleContext,
            request: StepExecRequest,
            _log: &dyn StepLogSink,
            _cancel: &CancelToken,
        ) -> Result<StepExecOutcome, ModuleError> {
            self.0.send(request.inputs).unwrap();
            Ok(StepExecOutcome::succeeded("approved"))
        }
    }

    let (tx, rx) = mpsc::channel();
    let _modules = crate::common::use_modules(vec![Arc::new(Capture(tx))]);
    let source = r#"# a hand-written chart
id: ship
meta: {bruk: {name: Ship}}
initial: group
states:
  group:
    initial: enter
    states:
      enter:
        after:
          '5ms': {target: ask} # brief pause
      # move this review
      ask:
        description: A state note
        invoke:
          id: post
          src: module/acme.capture/send
          description: An invocation note
          input:
            description: Real input
            prompt: |-
              Review the changes.
              Approve this build?
          onDone:
            - description: Other builds
              guard: {type: bruk.when, params: {expr: "event.output.output == 'no'"}}
              target: done
            - description: Approved builds
              guard: {type: bruk.when, params: {expr: "event.output.output == 'approved'"}}
              target: done
      done: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;
    let fixture = Fixture::new(source);
    let open = || {
        let mut app = crate::common::start_with_db(fixture.db.clone());
        app.press("id:sidebar-workflows-1").unwrap();
        app.wait_for("id:wfo-row-ship").unwrap();
        app.press("id:wfo-row-ship").unwrap();
        app.press("id:wfo-inspector-edit").unwrap();
        app.wait_for("id:wfe-add-module/acme.capture/send").unwrap();
        app
    };
    let mut app = open();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(fixture.read().source(), source);
    app.press("id:wfe-state-group/enter").unwrap();
    app.press("id:wfe-tab-transitions").unwrap();
    let delay = "id:wfe-trigger-key/states/group/states/enter/after/5ms";
    app.clear(delay).unwrap();
    app.type_text(delay, "12ms").unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    assert_eq!(fixture.read().source(), source.replace("'5ms'", "'12ms'"));
    app.press("id:wfe-state-group/ask").unwrap();
    app.press("id:wfe-order/states/group/states/ask/invoke/onDone/1/0")
        .unwrap();
    app.press("id:wfe-undo").unwrap();
    app.press("id:wfe-redo").unwrap();
    app.press("id:wfe-tab-scope").unwrap();
    app.press("id:wfe-move-to").unwrap();
    app.press("text:/").unwrap();
    app.press("id:wfe-move").unwrap();
    app.wait_for("id:wfe-state-ask").unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    let doc = fixture.read();
    let ask = &doc.authored()["states"]["ask"];
    assert_eq!(ask["description"], "A state note");
    assert_eq!(ask["invoke"]["description"], "An invocation note");
    assert_eq!(ask["invoke"]["onDone"][0]["description"], "Approved builds");
    assert_eq!(ask["invoke"]["onDone"][1]["description"], "Other builds");
    assert!(doc.source().contains("# move this review\n  ask:"));
    assert!(doc.source().contains("# brief pause"));
    drop(app);
    let mut app = open();
    app.press("id:wfe-state-ask").unwrap();
    app.wait_for("id:wfe-module-step-post-description").unwrap();
    app.press("id:wfe-header-run").unwrap();
    app.wait_for("id:wfe-run-start").unwrap();
    app.press("id:wfe-run-start").unwrap();
    app.wait_for("Completed 'Ship' (1 step)").unwrap();
    let args = rx.try_recv().unwrap();
    assert_eq!(args.len(), 2);
    assert_eq!(args["description"], "Real input");
    assert_eq!(args["prompt"], "Review the changes.\nApprove this build?");
    assert!(rx.try_recv().is_err());
}

#[test]
fn shell_file_contracts_round_trip_through_canvas_yaml_save_and_export() {
    let fixture = Fixture::new(
        r#"id: ship
initial: check
states:
  check:
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'printf ok > "$BRUK_OUTPUT_DIR/report"'}
      onDone: {target: inspect}
  inspect:
    invoke:
      id: inspect
      src: bruk.shell
      input: {command: 'test -s "$BRUK_INPUT_DIR/copy"'}
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let mut app = fixture.start();
    app.press("id:wfe-state-check").unwrap();
    let outputs = "/states/check/invoke/input/artifacts/outputs";
    app.type_text(&format!("id:wfe-file-name{outputs}"), "report")
        .unwrap();
    app.press(&format!("id:wfe-file-add{outputs}")).unwrap();
    let media = format!("id:wfe-field{outputs}/report/media_type");
    app.clear(&media).unwrap();
    app.type_text(&media, "text/markdown").unwrap();
    app.press("id:wfe-apply").unwrap();
    app.press("id:wfe-state-inspect").unwrap();
    let inputs = "/states/inspect/invoke/input/artifacts/inputs";
    app.type_text(&format!("id:wfe-file-name{inputs}"), "copy")
        .unwrap();
    app.press(&format!("id:wfe-file-add{inputs}")).unwrap();
    app.press(&format!("id:wfe-file-source{inputs}/copy"))
        .unwrap();
    app.press("text:check.report · text/markdown").unwrap();
    app.press(&format!("id:wfe-toggle{inputs}/copy/required"))
        .unwrap();
    app.press("id:wfe-toggle-source").unwrap();
    app.wait_for("id:wfe-yaml").unwrap();
    let yaml = app
        .screen()
        .input_text("id:wfe-yaml")
        .unwrap()
        .unwrap()
        .to_owned();
    assert!(yaml.contains("text/markdown"), "{yaml}");
    app.clear("id:wfe-yaml").unwrap();
    app.type_text("id:wfe-yaml", &yaml.replace("text/markdown", "text/plain"))
        .unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    let doc = fixture.read();
    let spec = doc.authored().pointer(&format!("{inputs}/copy")).unwrap();
    assert_eq!(spec["media_type"], "text/plain");
    assert_eq!(spec["required"], false);
    assert_eq!(spec["from"], r#"steps["check"].artifacts["report"]"#);
    drop(app);
    let mut app = fixture.start();
    let export = fixture.db.with_file_name("ship.json");
    app.on_save_dialog(Some(export.clone())).unwrap();
    app.press("id:wfe-header-export").unwrap();
    app.press("id:wfe-export-full").unwrap();
    app.wait_for("Exported workflow JSON").unwrap();
    let bytes = fs::read_to_string(export).unwrap();
    assert!(!bytes.contains(fixture._temp.path().to_str().unwrap()));
    assert!(!bytes.contains("artifact_versions"));
    assert_eq!(
        &serde_json::from_str::<serde_json::Value>(&bytes).unwrap(),
        doc.authored()
    );
}

#[test]
fn workflow_events_round_trip_from_canvas_to_yaml_save_reload_and_export() {
    let fixture = Fixture::new(
        r#"id: ship
initial: review
states:
  review:
    invoke:
      id: gate
      src: bruk.gate
      onDone: {target: done}
  done: {type: final}
"#,
    );
    let mut app = fixture.start();
    let schema = "/meta/bruk/telemetry";
    let events = format!("{schema}/events");
    let fields = format!("{events}/team.reviewed/fields");
    app.press("id:wfe-events-add").unwrap();
    app.type_text(
        &format!("id:wfe-field{schema}/workflow_id"),
        "team.shipping",
    )
    .unwrap();
    app.press("id:wfe-apply").unwrap();
    app.type_text(&format!("id:wfe-events-name{events}"), "team.reviewed")
        .unwrap();
    app.press(&format!("id:wfe-events-add{events}")).unwrap();
    app.type_text(&format!("id:wfe-events-name{fields}"), "reviewer")
        .unwrap();
    app.press(&format!("id:wfe-events-add{fields}")).unwrap();
    let kind = format!("id:wfe-field{fields}/reviewer/type");
    app.clear(&kind).unwrap();
    app.type_text(&kind, "category").unwrap();
    app.press("id:wfe-apply").unwrap();
    app.type_text(
        &format!("id:wfe-field{fields}/reviewer/values"),
        r#"["editor","proofreader"]"#,
    )
    .unwrap();
    app.press("id:wfe-apply").unwrap();
    app.press("id:wfe-state-review").unwrap();
    app.type_text(
        &format!("id:wfe-field{schema}/steps/review~1gate"),
        "team.signoff",
    )
    .unwrap();
    app.type_text("id:wfe-field/states/review/meta/bruk/name", "Private label")
        .unwrap();
    app.press("id:wfe-apply").unwrap();
    for site in [
        "/states/review/meta/bruk/on_completion/gate",
        "/states/review/invoke/onDone/meta/bruk/emit",
    ] {
        if site.ends_with("/emit") {
            app.press("id:wfe-tab-transitions").unwrap();
        }
        app.press(&format!("id:wfe-events-pick{site}")).unwrap();
        app.press("text:team.reviewed").unwrap();
        app.type_text(
            &format!("id:wfe-field{site}/team.reviewed/reviewer"),
            "editor",
        )
        .unwrap();
        app.press("id:wfe-apply").unwrap();
        app.wait_for(&format!("id:wfe-events-preview{site}/team.reviewed"))
            .unwrap();
    }
    app.press("id:wfe-toggle-source").unwrap();
    let yaml = app
        .screen()
        .input_text("id:wfe-yaml")
        .unwrap()
        .unwrap()
        .to_owned();
    assert!(yaml.contains("team.shipping") && yaml.contains("team.signoff"));
    app.clear("id:wfe-yaml").unwrap();
    app.type_text(
        "id:wfe-yaml",
        &yaml.replace("Private label", "Another label"),
    )
    .unwrap();
    app.press("id:wfe-header-save").unwrap();
    app.wait_until_idle().unwrap();
    let doc = fixture.read();
    let metadata = doc.metadata().telemetry.as_ref().unwrap();
    assert_eq!(metadata.steps["review/gate"], "team.signoff");
    assert_eq!(
        doc.authored()["states"]["review"]["meta"]["bruk"]["name"],
        "Another label"
    );
    drop(app);
    let mut app = fixture.start();
    app.press("id:wfe-state-review").unwrap();
    app.wait_for("id:wfe-events-preview/states/review/meta/bruk/on_completion/gate/team.reviewed")
        .unwrap();
    let export = fixture.db.with_file_name("events.json");
    app.on_save_dialog(Some(export.clone())).unwrap();
    app.press("id:wfe-header-export").unwrap();
    app.press("id:wfe-export-full").unwrap();
    app.wait_for("Exported workflow JSON").unwrap();
    assert_eq!(
        &serde_json::from_slice::<serde_json::Value>(&fs::read(export).unwrap()).unwrap(),
        doc.authored()
    );
}

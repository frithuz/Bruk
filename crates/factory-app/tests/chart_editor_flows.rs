//! The visual editor against a project catalog, using real NSH events.

mod common;

use std::{fs, path::PathBuf};

use common::{App, manual_clock, on_a_mac};
use factory_ui_workflows::chart_editor::{workflow_editor_header, workflow_editor_view};
use factory_workflows::chart::Document;
use nsh_core::{
    element::{Registry, Root},
    prelude::*,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use tempfile::TempDir;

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
        let mut config = EngineConfig::new(Root::new::<EditorWindow>(|| ()));
        let mut registry = Registry::new();
        registry.setup(move || {
            factory_store::replace_builtin_modules(factory_store::offline_builtin_modules());
            factory_store::init_with_database_path(&db);
            factory_store::open_workflows_for_project(1);
            factory_store::chart_editor::open("ship");
        });
        config.ui_sets.push(registry);
        on_a_mac(&mut config);
        config.viewport = Size::new(px(1360.), px(920.));
        config.clock = manual_clock();
        let mut app = App::new(Headless::start(config).unwrap());
        app.wait_for("id:wfe-add-state").unwrap();
        app
    }

    fn read(&self) -> Document {
        Document::parse_draft(&fs::read_to_string(&self.file).unwrap()).unwrap()
    }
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

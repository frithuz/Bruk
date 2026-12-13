use super::*;
use factory_module_api::definitions::DefinitionBundle;
use serde_json::json;
use std::fs;
use tempfile::tempdir;

const SOURCE: &str = r#"# handwritten
id: build
meta:
  owner: "keep me"
  bruk: {name: 'Check', max_parallel_steps: 2}
initial: build
states:
  build:
    meta: {bruk: {name: "Compile"}}
    invoke:
      id: compile
      src: bruk.shell
      input:
        command: |-
          cargo check
          cargo test
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 0"}}
          target: ok
        - target: failed
      onError: {target: failed}
  ok: {type: final}
  failed: {type: final}
"#;

fn catalog(root: &Path) -> Catalog {
    Catalog::load(
        Some(root),
        &DefinitionBundle::new().with_workflow("build", SOURCE),
        &[],
        Registry::default(),
    )
}

#[test]
fn edit_save_and_reopen_a_project_override_with_both_views_in_sync() {
    let tmp = tempdir().unwrap();
    let cat = catalog(tmp.path());
    let mut editor = Editor::open(cat.workflow("build").unwrap(), &cat.registry);
    assert!(editor.can_run(), "{:?}", editor.errors());
    editor.select(&NodePath::new().child("build"));
    editor
        .set("/states/build/meta/bruk/name", json!("Test"))
        .unwrap();
    let expected = SOURCE.replace("\"Compile\"", "\"Test\"");
    assert_eq!(editor.source(), expected);
    assert!(!editor.can_run());
    editor.undo();
    assert_eq!(editor.source(), SOURCE);
    editor.redo();
    let path = editor
        .save(tmp.path(), &cat, DefinitionKind::Workflow)
        .unwrap();
    assert!(editor.can_run());
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    let next = catalog(tmp.path());
    let mut editor = Editor::open(next.workflow("build").unwrap(), &next.registry);
    assert_eq!(editor.source(), expected);
    assert_eq!(
        next.workflow("builtin/build").unwrap().document.source(),
        SOURCE
    );
    editor
        .save(tmp.path(), &next, DefinitionKind::Workflow)
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    editor
        .replace_source(&expected.replace("cargo check", "cargo fmt"))
        .unwrap();
    fs::write(&path, format!("{expected}# external edit\n")).unwrap();
    assert!(
        editor
            .save(tmp.path(), &next, DefinitionKind::Workflow)
            .is_err()
    );
    assert!(editor.dirty());
    assert!(editor.source().contains("cargo fmt"));
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .ends_with("# external edit\n")
    );
}

#[test]
fn yaml_and_canvas_report_the_same_error_at_the_owning_state() {
    let tmp = tempdir().unwrap();
    let cat = catalog(tmp.path());
    let mut editor = Editor::open(cat.workflow("build").unwrap(), &cat.registry);
    let bad = SOURCE.replace("bruk.shell", "module/missing/run");
    editor.replace_source(&bad).unwrap();
    let err = editor.errors().first().unwrap();
    assert_eq!(editor.owner(&err.pointer).to_string(), "build");
    assert!(err.line >= 10 && err.column > 1, "{err}");
    assert!(
        editor
            .save(tmp.path(), &cat, DefinitionKind::Workflow)
            .is_err()
    );
    assert!(!editor.can_run());
    editor.set("/meta/bruk/draft", json!(true)).unwrap();
    editor
        .save(tmp.path(), &cat, DefinitionKind::Workflow)
        .unwrap();
    assert!(!editor.can_run());
    let next = catalog(tmp.path());
    let mut editor = Editor::open(next.workflow("build").unwrap(), &next.registry);
    assert_eq!(
        editor.document().machine()["states"]["build"]["invoke"]["src"],
        "module/missing/run"
    );
    editor
        .set("/states/build/invoke/src", json!("bruk.shell"))
        .unwrap();
    assert!(editor.errors().is_empty());
    assert!(!editor.can_run());
    let invalid = "id: build\nstates: [";
    assert!(editor.replace_source(invalid).is_err());
    assert_eq!(editor.source(), invalid);
    assert!(
        editor
            .save(tmp.path(), &cat, DefinitionKind::Workflow)
            .is_err()
    );
    assert!(editor.delete("/states/ok").is_err());
    editor.undo();
    assert!(editor.errors().is_empty());
    editor.undo();
    assert!(!editor.errors().is_empty());
    editor.redo();
    assert!(editor.errors().is_empty());
}

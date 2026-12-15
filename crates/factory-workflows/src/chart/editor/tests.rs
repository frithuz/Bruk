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

#[test]
fn visual_edits_create_typed_named_work_repair_references_and_keep_ids() {
    let mut editor = Editor::new(
        Document::parse("id: example\n").unwrap(),
        &Registry::default(),
    );
    let root = NodePath::new();
    let start = root.child("start");
    let end = root.child("end");
    editor.add_state(&root, "start", true).unwrap();
    editor.add_state(&root, "end", false).unwrap();
    editor.mark_final(&end, true).unwrap();
    assert!(editor.add_invocation(&start, "bruk.shell", " ").is_err());
    editor.add_invocation(&start, "bruk.shell", "task").unwrap();
    assert!(editor.add_invocation(&start, "bruk.gate", "task").is_err());
    editor
        .set("/states/start/invoke/input/command", json!("make test"))
        .unwrap();
    editor
        .set("/states/start/invoke/input/writes", json!(false))
        .unwrap();
    editor
        .set("/states/start/invoke/onDone", json!({"target":"end"}))
        .unwrap();
    editor.set("/output",json!({"text":"steps.task {{ steps.task.output }} {{ steps['task'].output }}","raw":"{{ steps.task.exit_code }}","literal":"{{ 'steps.task.output' }}"})).unwrap();
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    assert!(editor.remove_state(&start).is_err());
    assert!(editor.remove_state(&end).is_err());
    editor.rename_state(&end, "finish").unwrap();
    editor.rename_state(&start, "enter").unwrap();
    let before = editor.source().to_owned();
    let doc = editor.document().machine();
    assert_eq!(doc["initial"], "enter");
    assert_eq!(doc["states"]["enter"]["invoke"]["id"], "task");
    assert_eq!(
        doc["states"]["enter"]["invoke"]["onDone"]["target"],
        "finish"
    );
    editor
        .rename_invocation("/states/enter/invoke", "new_task")
        .unwrap();
    let doc = Document::parse(editor.source()).unwrap();
    assert_eq!(
        doc.machine()["output"]["text"],
        "steps.task {{ steps.new_task.output }} {{ steps['new_task'].output }}"
    );
    assert_eq!(
        doc.machine()["output"]["literal"],
        "{{ 'steps.task.output' }}"
    );
    assert_eq!(
        doc.machine()["output"]["raw"],
        "{{ steps.new_task.exit_code }}"
    );
    assert_eq!(
        doc.machine()["states"]["enter"]["invoke"]["input"]["writes"],
        false
    );
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    editor.undo();
    assert_eq!(editor.source(), before);
}

#[test]
fn appending_a_second_invocation_keeps_the_first_invocation_comments_and_notes() {
    let doc = Document::parse(
        &SOURCE.replace("id: compile", "id: compile # mine\n      description: Keep"),
    )
    .unwrap();
    let mut editor = Editor::new(doc, &Registry::default());
    editor
        .add_invocation(&NodePath::new().child("build"), "bruk.gate", "gate")
        .unwrap();
    assert!(editor.source().contains("id: compile # mine"));
    assert_eq!(
        editor
            .document()
            .description("/states/build/invoke/0")
            .unwrap()
            .0,
        "Keep"
    );
    assert_eq!(
        editor.document().machine()["states"]["build"]["invoke"][1]["src"],
        "bruk.gate"
    );
}

#[test]
fn editing_and_renaming_file_declarations_leaves_frozen_versions_unchanged() {
    let tmp = tempdir().unwrap();
    let cat = catalog(tmp.path());
    let mut editor = Editor::open(cat.workflow("build").unwrap(), &cat.registry);
    editor
        .set(
            "/states/build/invoke/input/artifacts/outputs/report",
            json!({"path":"report.json","media_type":"application/json","max_bytes":1234}),
        )
        .unwrap();
    editor.set("/states/ok", json!({"invoke":{"id":"inspect","src":"bruk.shell","input":{
        "command":"verify", "artifacts":{"inputs":{"data":{"path":"in","from":"steps.compile.artifacts.report","media_type":"application/json"}}}
    },"onDone":{"target":"failed"}}})).unwrap();
    editor
        .rename_invocation("/states/build/invoke", "check")
        .unwrap();
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    assert_eq!(
        editor.document().machine()["states"]["ok"]["invoke"]["input"]["artifacts"]["inputs"]["data"]
            ["from"],
        "steps.check.artifacts.report"
    );
    editor
        .save(tmp.path(), &cat, DefinitionKind::Workflow)
        .unwrap();
    let saved = catalog(tmp.path());
    let frozen = saved.freeze("build").unwrap();
    editor
        .replace_source(&editor.source().replace("1234", "5678"))
        .unwrap();
    editor
        .save(tmp.path(), &saved, DefinitionKind::Workflow)
        .unwrap();
    let changed = catalog(tmp.path());
    assert_ne!(frozen.digest, changed.freeze("build").unwrap().digest);
    let run = frozen
        .registry(&changed.registry)
        .unwrap()
        .compile(&frozen.workflow.document().unwrap())
        .unwrap()
        .start("run", json!({}), 0)
        .unwrap();
    assert_eq!(
        run.pending()[0].input["artifacts"]["outputs"]["report"]["max_bytes"],
        1234
    );
}

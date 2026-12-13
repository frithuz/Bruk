use super::*;
use crate::machine::{Bindings, Event, Machine, Status};
use serde_json::json;

const SIMPLE: &str = r#"# Build and report
id: compile
meta:
  owner: Ada
  bruk:
    name: "Compile"
    max_parallel_steps: 3
    inputs:
      verbose: {type: boolean, default: true}
      empty: {default: null}
    draft: false
initial: check
states:
  failure: {type: final}
  check:
    invoke:
      id: build
      src: bruk.shell
      input: {command: 'cargo check'}
      onDone: {target: success}
      onError: {target: failure}
  success: {type: final}
"#;

#[test]
fn yaml_is_the_machine_and_preserves_every_authored_byte() {
    for source in [
        SIMPLE.into(),
        SIMPLE
            .replace("initial: check\n", "")
            .replace("id: compile", "initial: check\nid: compile"),
    ] {
        let doc = Document::parse(&source).unwrap();
        assert_eq!(doc.source(), source);
        assert_eq!(doc.machine()["meta"]["owner"], "Ada");
        assert_eq!(doc.metadata().inputs["verbose"].default, Some(json!(true)));
        assert_eq!(doc.metadata().inputs["empty"].default, Some(Value::Null));
        assert_eq!(doc.metadata().inputs["empty"].r#type, "string");
        assert_eq!(doc.metadata().max_parallel_steps, Some(3));
        let state_keys = doc.machine()["states"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>();
        assert_eq!(state_keys, ["failure", "check", "success"]);
        let cmd = doc.location("/states/check/invoke/input/command").unwrap();
        assert_eq!(&source[cmd.value.clone()], "'cargo check'");
        let saved = Document::parse(doc.source()).unwrap();
        assert_eq!(saved, doc);
        let mut bindings = Bindings::default();
        bindings.invoke("bruk.shell").unwrap();
        let machine = Machine::compile(saved.machine(), &bindings).unwrap();
        for success in [true, false] {
            let mut run = machine.start("run", json!({}), 0).unwrap();
            let job = &run.pending()[0];
            assert_eq!(job.invoke_id, "build");
            assert_eq!(job.input["command"], "cargo check");
            let result = if success {
                Event::Completed(job.id.clone(), json!({}))
            } else {
                Event::Failed(job.id.clone(), json!("launch failed"))
            };
            run.apply(result).unwrap();
            assert_eq!(run.status(), Status::Done);
            assert_eq!(run.value(), if success { "success" } else { "failure" });
        }
    }
}

#[test]
fn nested_parallel_lists_preserve_order_and_require_explicit_ids() {
    let yaml = r#"
id: parallel
type: parallel
states:
  left:
    initial: check
    states:
      check:
        id: specific
        invoke:
          - {id: test, src: bruk.shell}
          - id: lint
            src: bruk.shell
            onDone:
              - {guard: {type: ok}, target: pass}
              - {target: fail}
      fail: {type: final}
      pass: {type: final}
  right: {invoke: {id: other, src: bruk.shell}}
"#;
    let doc = Document::parse(yaml).unwrap();
    assert_eq!(doc.metadata().name, "parallel");
    assert_eq!(
        doc.machine()["states"]["left"]["states"]["check"]["invoke"][1]["onDone"][0]["target"],
        "pass"
    );
    for (source, path) in [
        (yaml.replace("id: other, ", ""), "/states/right/invoke/id"),
        (
            yaml.replace("id: lint", "id: ' '"),
            "/states/left/states/check/invoke/1/id",
        ),
        (
            yaml.replace("id: test, ", ""),
            "/states/left/states/check/invoke/0/id",
        ),
        (
            yaml.replace("id: other", "id: test"),
            "/states/right/invoke/id",
        ),
    ] {
        let err = Document::parse(&source).unwrap_err();
        assert_eq!(err.pointer, path);
        assert!(err.line > 1);
    }
}

#[test]
fn malformed_or_non_json_yaml_is_located_and_never_coerced() {
    for tail in [
        "steps: []",
        "nodes: []",
        "machine: {}",
        "id: duplicate",
        "context: {1: foo}",
        "context: {a: .inf}",
        "context: 1e999",
        "context: !!binary aGk=",
        "context: &a value",
        "context: {x: true, 'x': false}",
        "---\nid: second",
        "states: {work: {}}",
        "meta: {bruk: {max_parallel_steps: 42}}",
    ] {
        let error = Document::parse(&format!("id: test\n{tail}\n")).unwrap_err();
        assert!(
            error.line > 0 && error.column > 0 && !error.message.is_empty(),
            "{tail}: {error}"
        );
    }
    let source = SIMPLE.replace("target: success", "target: missing");
    let draft = Document::parse_draft(&source).unwrap();
    assert_eq!(draft.source(), source);
    assert!(
        draft
            .validate()
            .unwrap_err()
            .pointer
            .starts_with("/states/check/invoke/onDone")
    );
}

#[test]
fn source_locations_count_utf8_bytes_without_touching_crlf() {
    let raw = "id: build\r\ncontext: { 'é/~': 'à', next: 'on' }\r\n";
    let doc = Document::parse(raw).unwrap();
    let accented = doc.location("/context/é~1~0").unwrap();
    assert_eq!(&raw[accented.value.clone()], "'à'");
    assert_eq!(&raw[accented.key.clone().unwrap()], "'é/~'");
    assert_eq!(doc.machine()["context"]["next"], "on");
}

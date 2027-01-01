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

const ANNOTATED: &str = r#"id: annotated
description: "{{ inputs.private }}"
meta:
  description: {a: literal}
  $description: "a metadata note"
  bruk:
    inputs:
      description:
        type: string
        description: Input help
context:
  description: "context data"
  $description: "{{ context.secret }}"
  $$description: "literal dollar"
initial: description
states:
  $description: "all states"
  description:
    description: Outer
    initial: read
    states:
      read:
        # Keep this comment too
        description: Inner
        invoke:
          - id: ask
            description: |-
              line one
              {{ event.unavailable }}
            src: module/provider/ask
            input:
              description: "literal provider argument"
              $description: "provider note"
              body:
                - description: 12
                  $description: "list item note"
            onDone:
              - description: "first"
                guard:
                  type: passed
                  description: "guard note"
                actions:
                  - type: "@xstate.assign"
                    description: "action note"
                    context: {result: accepted}
                target: accept
              - target: reject
      accept: {type: final}
      reject: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn annotations_follow_configuration_objects_while_open_maps_keep_literal_data() {
    let doc = Document::parse(ANNOTATED).unwrap();
    assert_eq!(doc.source(), ANNOTATED);
    assert_eq!(doc.description("").unwrap().0, "{{ inputs.private }}");
    assert_eq!(doc.description("/states").unwrap().0, "all states");
    assert_eq!(doc.description("/states/description").unwrap().0, "Outer");
    assert_eq!(
        doc.metadata().inputs["description"].description,
        "Input help"
    );
    let nested = "/states/description/states/read";
    assert_eq!(doc.description(nested).unwrap().0, "Inner");
    let invoke = format!("{nested}/invoke/0");
    for (suffix, text) in [
        ("", "line one\n{{ event.unavailable }}"),
        ("/input", "provider note"),
        ("/input/body/0", "list item note"),
        ("/onDone/0", "first"),
        ("/onDone/0/guard", "guard note"),
        ("/onDone/0/actions/0", "action note"),
    ] {
        let (note, location) = doc.description(&format!("{invoke}{suffix}")).unwrap();
        assert_eq!(note, text);
        assert!(location.line > 10);
    }
    assert_eq!(
        doc.machine()["context"],
        json!({"description":"context data","$description":"literal dollar"})
    );
    assert_eq!(doc.machine()["meta"]["description"], json!({"a":"literal"}));
    assert_eq!(
        doc.machine().pointer(&invoke).unwrap()["input"],
        json!({"description":"literal provider argument","body":[{"description":12}]})
    );
    assert!(
        doc.machine()
            .pointer(&invoke)
            .unwrap()
            .get("description")
            .is_none()
    );
    assert_eq!(doc.authored()["context"]["$$description"], "literal dollar");
    assert_eq!(Document::parse(doc.source()).unwrap(), doc);
}

#[test]
fn notes_cannot_reach_expressions_work_or_the_execution_digest() {
    let plain = r#"id: annotated
meta:
  description: {a: literal}
  bruk: {inputs: {description: {type: string}}}
context: {description: "context data", $$description: "literal dollar"}
initial: description
states:
  description:
    initial: read
    states:
      read:
        invoke:
          - id: ask
            src: module/provider/ask
            input:
              description: "literal provider argument"
              body: [{description: 12}]
            onDone:
              - guard: {type: passed}
                actions: [{type: "@xstate.assign", context: {result: accepted}}]
                target: accept
              - target: reject
      accept: {type: final}
      reject: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;
    let doc = Document::parse(ANNOTATED).unwrap();
    let other = Document::parse(plain).unwrap();
    assert_eq!(doc.machine(), other.machine());
    assert_eq!(doc.digest(), other.digest());
    assert_ne!(
        doc.digest(),
        Document::parse(&plain.replace("provider argument", "actual edit"))
            .unwrap()
            .digest()
    );
    for doc in [doc, other] {
        let mut bindings = Bindings::default();
        bindings.invoke("module/provider/ask").unwrap();
        bindings.guard("passed", |ctx, event, _| {
            Ok(ctx["description"] == "context data"
                && event["output"]["$description"] == "unaltered")
        });
        let machine = Machine::compile(doc.machine(), &bindings).unwrap();
        let mut run = machine.start("run", json!({}), 0).unwrap();
        let work = &run.pending()[0];
        assert_eq!(
            work.input,
            json!({"description":"literal provider argument","body":[{"description":12}]})
        );
        run.apply(Event::Completed(
            work.id.clone(),
            json!({"description":"actual output","$description":"unaltered"}),
        ))
        .unwrap();
        assert_eq!(run.context()["result"], "accepted");
        assert_eq!(run.value(), "done");
    }
}

#[test]
fn notes_are_strings_and_never_hide_invalid_siblings() {
    let error =
        Document::parse(&ANNOTATED.replace("description: Outer", "description: 2")).unwrap_err();
    assert_eq!(error.pointer, "/states/description/description");
    assert_eq!(error.line, 19);
    let error = Document::parse(&ANNOTATED.replace(
        "description: Outer",
        "description: Outer\n    description: Second",
    ))
    .unwrap_err();
    assert_eq!(error.pointer, "/states/description/description");
    assert_eq!(error.line, 20);
    assert!(
        Document::parse(
            &ANNOTATED.replace("src: module", "unknown: true\n            src: module")
        )
        .unwrap_err()
        .message
        .contains("unknown")
    );
    assert!(Document::parse("id: demo\ninitial: start\nstates: {$description: no-state}").is_err());
}

const HANDWRITTEN: &str = r#"# Keep this header
id: precise
initial: phase
states:
  phase:
    initial: wait
    states:
      wait:
        after:
          # The first pause
          '5s': {target: choose}  # keep inline
      choose:
        always:
          # Preferred
          - description: 'fast'
            guard: {type: fast}
            target: work # work first
          # Next best
          - description: 'safe'
            guard: {type: safe}
            target: work
          - target: finish

      # Belongs to work
      work:
        description: "keep me"
        invoke:
          id: review
          src: bruk.agent
          input:
            prompt: |-
              Hello, friend.
              Read #1 now.
          onDone: {target: finish}
      finish: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn a_visual_delay_edit_touches_only_that_duration_and_checks_the_opened_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("stage.yaml");
    let raw = HANDWRITTEN.replace('\n', "\r\n");
    std::fs::write(&path, &raw).unwrap();
    let doc = Document::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc.save_checked(&path, Some(&raw)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    let mut history = History::new(doc);
    history
        .edit(|d| d.rename("/states/phase/states/wait/after/5s", "10s"))
        .unwrap();
    let pending = raw.replace("'5s'", "'10s'");
    assert_eq!(history.current().source(), pending);
    history.undo();
    assert_eq!(history.current().source(), raw);
    history.redo();
    assert_eq!(history.current().source(), pending);
    let external = raw.replace("# keep inline", "# independent notes");
    std::fs::write(&path, &external).unwrap();
    assert!(
        history
            .current()
            .save_checked(&path, Some(&raw))
            .unwrap_err()
            .message
            .contains("outside")
    );
    assert_eq!(history.current().source(), pending);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
    assert!(history.current().save_checked(&path, None).is_err());
    let new_path = tmp.path().join("override.yaml");
    history.current().save_checked(&new_path, None).unwrap();
    assert_eq!(std::fs::read_to_string(&new_path).unwrap(), pending);
}

#[test]
fn alternative_notes_and_comments_move_together_and_undo_is_byte_exact() {
    let path = "/states/phase/states/choose/always";
    let mut history = History::new(Document::parse(HANDWRITTEN).unwrap());
    history.edit(|d| d.reorder(path, 0, 1)).unwrap();
    let changed = history.current();
    changed.validate().unwrap();
    assert_eq!(changed.description(&format!("{path}/0")).unwrap().0, "safe");
    let current = changed.source().to_owned();
    assert!(current.find("# Next best").unwrap() < current.find("# Preferred").unwrap());
    assert!(current.contains("# Preferred\n          - description: 'fast'"));
    assert!(current.contains("target: work # work first\n          - target: finish"));
    history.undo();
    assert_eq!(history.current().source(), HANDWRITTEN);
    history.redo();
    assert_eq!(history.current().source(), current);
}

#[test]
fn nested_moves_rename_and_retarget_without_losing_or_reflowing_data() {
    let mut history = History::new(Document::parse(HANDWRITTEN).unwrap());
    let parent = "/states/phase/states";
    history
        .edit(|doc| {
            let mut doc = doc.set(&format!("{parent}/later"), json!({"type":"final"}))?;
            doc = doc.delete(&format!("{parent}/later"))?;
            doc = doc.rename(&format!("{parent}/work"), "revised")?;
            doc = doc.move_member(&format!("{parent}/revised"), "/states")?;
            for i in 0..2 {
                doc = doc.set(
                    &format!("{parent}/choose/always/{i}/target"),
                    json!("#precise.revised"),
                )?;
            }
            doc = doc.set("/states/revised/invoke/onDone/target", json!("done"))?;
            doc.validate()?;
            Ok(doc)
        })
        .unwrap();
    let doc = history.current();
    assert_eq!(doc.machine()["states"]["revised"]["invoke"]["id"], "review");
    assert!(
        doc.source()
            .contains("  # Belongs to work\n  revised:\n    description: \"keep me\"")
    );
    assert!(
        doc.source()
            .contains("          Hello, friend.\n          Read #1 now.")
    );
    assert!(doc.source().contains("      finish: {type: final}\n"));
    history.undo();
    assert_eq!(history.current().source(), HANDWRITTEN);
}

#[test]
fn edits_inside_flow_collections_preserve_their_neighbors() {
    let raw = "id: x\ninitial: a\nstates: {a: {on: {go: [{guard: {type: one}, target: b}, {target: c}]}}, b: {}, c: {type: final}}\n";
    let doc = Document::parse(raw).unwrap();
    let path = "/states/a/on/go";
    let doc = doc
        .reorder(path, 0, 1)
        .unwrap()
        .set("/states/b/type", json!("final"))
        .unwrap();
    assert!(
        doc.source()
            .contains("go: [{target: c}, {guard: {type: one}, target: b}]")
    );
    let doc = doc
        .delete("/states/b/type")
        .unwrap()
        .push(path, json!({"target":"a"}))
        .unwrap();
    assert!(doc.source().contains("b: {}, c: {type: final}"));
    assert_eq!(doc.machine().pointer(path).unwrap()[2]["target"], "a");
    let before = doc.source().to_owned();
    assert!(doc.rename("/states/b", "c").is_err());
    assert!(doc.move_member("/states/a", "/states/a/on").is_err());
    assert_eq!(doc.source(), before);
}

#[test]
fn an_invalid_edit_does_not_overwrite_a_valid_workflow() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("saved.yaml");
    let doc = Document::parse(SIMPLE).unwrap();
    doc.save_checked(&path, None).unwrap();
    let bad = doc.delete("/states/success").unwrap();
    assert!(bad.save_checked(&path, Some(SIMPLE)).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SIMPLE);
    let draft = bad.set("/meta/bruk/draft", json!(true)).unwrap();
    draft.save_checked(&path, Some(SIMPLE)).unwrap();
    let reopened = Document::parse_draft(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(reopened.metadata().draft);
    assert!(reopened.validate().is_err());
}
#[test]
fn a_multiline_prompt_can_change_without_affecting_the_next_key() {
    let doc = Document::parse(HANDWRITTEN).unwrap();
    let changed = doc
        .set(
            "/states/phase/states/work/invoke/input/prompt",
            json!("Do the work.\nReport back."),
        )
        .unwrap();
    assert_eq!(
        changed.source(),
        HANDWRITTEN
            .replace("Hello, friend.", "Do the work.")
            .replace("Read #1 now.", "Report back.")
    );
    let altered = changed
        .delete("/states/phase/states/choose/always/0/description")
        .unwrap();
    assert!(altered.source().contains("- guard: {type: fast}"));
    assert!(altered.source().contains("# Preferred"));
}

#[test]
fn state_story_is_literal_and_does_not_change_execution() {
    let plain = SIMPLE.replace(
        "command: 'cargo check'",
        "command: 'cargo check', story: {done: data}",
    );
    let words = "    meta: {bruk: {story: {doing: compiling, done: compiled, next: compile}}}\n";
    let annotated = plain.replace(
        "    invoke:",
        &format!("{words}    description: Why compile\n    invoke:"),
    );
    let original = Document::parse(&plain).unwrap();
    let doc = Document::parse(&annotated).unwrap();
    assert_eq!(doc.digest(), original.digest());
    assert_eq!(doc.machine(), original.machine());
    assert_eq!(
        doc.machine()["states"]["check"]["invoke"]["input"]["story"]["done"],
        "data"
    );
    let removed = Document::parse(&annotated.replace(words, "")).unwrap();
    assert_eq!(removed.digest(), original.digest());
    let projection =
        crate::projection::Projection::build(&doc, &crate::registry::Registry::default());
    let diagram = diagram::Diagram::build(&doc, &projection);
    let saved: diagram::Diagram = serde_json::from_value(json!(diagram)).unwrap();
    let card = saved
        .cards
        .iter()
        .find(|c| c.path.id() == Some("check"))
        .unwrap();
    assert_eq!(card.description.as_deref(), Some("Why compile"));
    assert_eq!(card.story.doing.as_deref(), Some("compiling"));
    assert_eq!(card.story.done.as_deref(), Some("compiled"));
    assert_eq!(card.story.next.as_deref(), Some("compile"));
    let other = SIMPLE.replace(
        "    invoke:",
        "    meta: {owner: team, bruk: {name: Build}, priority: low}\n    invoke:",
    );
    let more = other.replace("name: Build", "story: {doing: compiling}, name: Build");
    assert_eq!(
        Document::parse(&other).unwrap().digest(),
        Document::parse(&more).unwrap().digest()
    );
}

#[test]
fn story_diagnostics_point_to_the_offending_field() {
    for bad in [
        "doing: '  '",
        "done: 20",
        "next: null",
        "typo: text",
        &format!("doing: {}", "é".repeat(121)),
    ] {
        let source = format!(
            "id: a\ninitial: b\nstates:\n  b:\n    meta:\n      bruk:\n        story:\n          {bad}\n"
        );
        let err = Document::parse(&source).unwrap_err();
        assert_eq!(err.line, 8, "{err}");
        assert_eq!(
            err.pointer,
            format!(
                "/states/b/meta/bruk/story/{}",
                bad.split(':').next().unwrap()
            )
        );
    }
}

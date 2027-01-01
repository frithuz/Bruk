use super::*;
use factory_module_api::definitions::DefinitionBundle;

const ROOT: &str = r#"
id: build
meta:
  bruk:
    inputs:
      command: {required: true}
      prompt: {default: no}
initial: run
states:
  run:
    invoke:
      id: test
      src: composite/outer
      input: {cmd: "{{ inputs.command }}"}
      onDone: {target: done}
  done: {type: final}
"#;
const OUTER: &str = r#"
id: outer
meta:
  bruk:
    inputs:
      cmd: {required: true}
initial: run
states:
  run:
    invoke:
      id: test
      src: composite/inner
      input: {cmd: "{{ inputs.cmd }}"}
      onDone: {target: done}
  done: {type: final}
"#;
const INNER: &str = r#"
id: inner
meta:
  bruk:
    inputs:
      cmd: {required: true}
initial: work
states:
  work:
    invoke:
      id: verify
      src: bruk.shell
      input: {command: "{{ inputs.cmd }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: passed
        - target: missed
  passed: {type: final}
  missed: {type: final}
"#;
fn load(root: &str, outer: &str, inner: &str) -> Catalog {
    Catalog::load(
        None,
        &DefinitionBundle::new()
            .with_workflow("build", root)
            .with_composite("inner", inner)
            .with_composite("outer", outer),
        &[],
        Registry::default(),
    )
}

#[test]
fn launch_metadata_uses_frozen_digests_and_only_explicit_ids() {
    let frozen = load(ROOT, OUTER, INNER).freeze("build").unwrap();
    let snapshot = frozen.launch_metadata(|d| match d.canonical_id.as_str() {
        "builtin/build" => Some("example.build".into()),
        _ => None,
    });
    snapshot.validate().unwrap();
    let workflow = snapshot.workflow.as_ref().unwrap();
    assert_eq!(workflow.id.as_deref(), Some("example.build"));
    assert_eq!(workflow.source_sha256, Some(hash(ROOT)));
    assert_eq!(
        workflow.execution_sha256,
        Some(Document::parse(ROOT).unwrap().digest())
    );
    assert_eq!(snapshot.composites.len(), 2);
    assert_eq!(snapshot.composites[0].source_sha256, Some(hash(INNER)));
    assert_eq!(snapshot.composites[1].source_sha256, Some(hash(OUTER)));
    assert_eq!(snapshot.frozen_execution_sha256, Some(frozen.digest));
    let encoded = serde_json::to_string(&snapshot).unwrap();
    assert!(!encoded.contains("builtin/") && !encoded.contains("inputs.cmd"));
}

#[test]
fn static_preflight_follows_frozen_children_without_a_live_catalog() {
    let frozen = load(ROOT, OUTER, INNER).freeze("build").unwrap();
    let live = Registry::default();
    let planned = frozen.planned_work(&live, &[]).unwrap();
    let [job] = planned.as_slice() else {
        panic!("Expected just the nested shell command, got {planned:?}");
    };
    assert_eq!(job.path.to_string(), "run/test/run/test/work/verify");
    assert_eq!(job.input["command"], "{{ inputs.cmd }}");
    assert_eq!(frozen.planned_work(&live, &["build.run"]).unwrap(), planned);
    assert!(
        frozen
            .planned_work(&live, &["build.done"])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn reopen_after_child_edit_or_removal() {
    let first = load(ROOT, OUTER, INNER).freeze("build").unwrap();
    let bytes = serde_json::to_vec(&first).unwrap();
    let changed = load(
        ROOT,
        OUTER,
        &INNER.replace("{{ inputs.cmd }}", "echo changed"),
    );
    assert_ne!(first.digest, changed.freeze("build").unwrap().digest);
    let restored: Frozen = serde_json::from_slice(&bytes).unwrap();
    for live in [changed.registry, Registry::default()] {
        let registry = restored.registry(&live).unwrap();
        let doc = restored.composites["builtin/inner"].document().unwrap();
        let run = registry
            .compile(&doc)
            .unwrap()
            .start("run", serde_json::json!({"cmd":"original"}), 0)
            .unwrap();
        assert_eq!(run.pending()[0].input["command"], "original");
        assert_eq!(run.pending()[0].id.path.to_string(), "work/verify");
    }
    let mut damaged = restored;
    damaged
        .composites
        .get_mut("builtin/inner")
        .unwrap()
        .source
        .push_str("# edit");
    assert!(damaged.validate().is_err());
}

#[test]
fn notes_and_comments_change_source_but_execution_tracks_order_and_values() {
    let original = load(ROOT, OUTER, INNER).freeze("build").unwrap();
    let note = INNER.replace(
        "id: verify",
        "id: verify\n      description: '{{ invisible }}' # a note",
    );
    let with_note = load(ROOT, OUTER, &note).freeze("build").unwrap();
    assert_ne!(
        original.composites["builtin/inner"].revision,
        with_note.composites["builtin/inner"].revision
    );
    assert_eq!(original.digest, with_note.digest);
    for changed in [
        INNER.replace("== 0", "== 1"),
        INNER.replace(
            "passed: {type: final}\n  missed: {type: final}",
            "missed: {type: final}\n  passed: {type: final}",
        ),
        INNER.replace("target: passed", "target: missed"),
    ] {
        assert_ne!(
            original.digest,
            load(ROOT, OUTER, &changed).freeze("build").unwrap().digest
        );
    }
    let qualified = ROOT.replace("composite/outer", "composite/builtin/outer");
    assert_ne!(
        original.digest,
        load(&qualified, OUTER, INNER)
            .freeze("build")
            .unwrap()
            .digest
    );
}

#[test]
fn recursive_missing_and_untrusted_calls_fail_before_launch() {
    for (root, outer, reason) in [
        (
            ROOT.to_string(),
            OUTER.replace("composite/inner", "composite/outer"),
            "Recursive",
        ),
        (
            ROOT.to_string(),
            OUTER.replace("composite/inner", "composite/missing"),
            "missing",
        ),
        (
            ROOT.replace("inputs.command", "inputs.prompt"),
            OUTER.to_string(),
            "untrusted",
        ),
        (
            ROOT.to_string(),
            OUTER.replace("inputs.cmd", "event.output"),
            "untrusted",
        ),
    ] {
        let err = load(&root, &outer, INNER).freeze("build").unwrap_err();
        assert!(err.contains(reason), "{err}");
    }
}

#[test]
fn frozen_composite_keeps_its_own_words_and_source_checks() {
    let legacy = load(ROOT, OUTER, INNER).freeze("build").unwrap();
    let annotated = INNER.replace(
        "  work:\n",
        "  work:\n    meta: {bruk: {story: {doing: checking}}}\n",
    );
    let mut frozen = load(ROOT, OUTER, &annotated).freeze("build").unwrap();
    assert_eq!(legacy.digest, frozen.digest);
    let old = legacy
        .composites
        .values()
        .find(|d| d.source == INNER)
        .unwrap();
    assert!(
        old.document()
            .unwrap()
            .authored()
            .pointer("/states/work/meta")
            .is_none()
    );
    let child = frozen
        .composites
        .values_mut()
        .find(|d| d.source == annotated)
        .unwrap();
    assert_ne!(old.revision, child.revision);
    assert_eq!(
        child.document().unwrap().authored()["states"]["work"]["meta"]["bruk"]["story"]["doing"],
        "checking"
    );
    child.source = child.source.replace("checking", "rewritten");
    assert!(child.document().is_err());
}

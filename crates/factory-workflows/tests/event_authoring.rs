use factory_workflows::{
    GateAnswer,
    chart::Document,
    events::{self, Attribute, OccurrenceKind},
    machine::{Event, Status},
    projection::Projection,
    registry::Registry,
};
use serde_json::json;
use std::sync::Arc;

const CHECK: &str = include_str!("../../../examples/workflow-events/document.yaml");
const REVIEW: &str = include_str!("../../../examples/workflow-events/review.yaml");
const VERSION: &str = "c986c853-3be7-401d-8509-4fad28c92d83";

#[derive(Debug)]
struct Policy(bool);

impl events::BindingPolicy for Policy {
    fn allows(&self, _: &str) -> bool {
        self.0
    }
    fn opaque(&self, _: &str, key: &str) -> String {
        assert!(key.contains("main"));
        "a".repeat(32)
    }
    fn artifact_version(&self, run: &str, version: &str) -> bool {
        run == "real" && version == VERSION
    }
}

fn enabled() -> Registry {
    Registry::default().with_event_bindings(Arc::new(Policy(true)))
}

#[test]
fn shell_completion_is_typed_and_independent_of_artifacts() {
    let doc = Document::parse(CHECK).unwrap();
    assert_eq!(
        doc.metadata().telemetry.as_ref().unwrap(),
        &serde_json::from_str(include_str!(
            "../../../examples/workflow-events/document.json"
        ))
        .unwrap()
    );
    let machine = enabled().compile(&doc).unwrap();
    for (code, state) in [(0, "accepted"), (1, "revise")] {
        let mut run = machine.start("real", json!({}), 0).unwrap();
        let work = run.pending()[0].id.clone();
        let emitted = run
            .apply(Event::Completed(
                work.clone(),
                json!({"exit_code":code,"stdout":"SECRET"}),
            ))
            .unwrap();
        assert!(!emitted.iter().any(|e| e["type"] == "bruk.observation"));
        assert_eq!(run.value(), state);
        let observed = run.take_observations();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].kind, OccurrenceKind::Completion);
        assert_eq!(observed[0].work.as_ref(), Some(&work));
        let fields = observed[0].fields.as_ref().unwrap();
        assert_eq!(fields["passed"], Attribute::Boolean(code == 0));
        assert_eq!(
            fields["criterion"],
            Attribute::Category("citations".to_owned())
        );
        assert!(!fields.contains_key("issues"));
        assert!(!format!("{observed:?}").contains("SECRET"));
    }
}

#[test]
fn only_selected_routes_see_the_gate_answer_and_permitted_optional_version() {
    let machine = enabled()
        .compile(&Document::parse(REVIEW).unwrap())
        .unwrap();
    for (id, version) in [
        ("real", None),
        ("real", Some(VERSION)),
        ("other", Some(VERSION)),
    ] {
        let mut run = machine.start(id, json!({}), 0).unwrap();
        for approve in [false, true] {
            let write = run.pending()[0].id.clone();
            let result = version.map_or(json!({}), |v| json!({"artifacts":{"draft":v}}));
            run.apply(Event::Completed(write, result)).unwrap();
            let gate = &run.pending()[0];
            let note = Some("SECRET".into());
            let answer = if approve {
                GateAnswer::Approve { note }
            } else {
                GateAnswer::RequestChanges { note }
            };
            let decision = gate
                .answer_gate(&gate.gate_id().unwrap(), &answer, &[])
                .unwrap();
            run = machine.restore(&run.checkpoint()).unwrap();
            run.apply(decision).unwrap();
            let observed = run.take_observations();
            assert_eq!(observed.len(), 1);
            let event = &observed[0];
            assert_eq!(event.kind, OccurrenceKind::Transition);
            assert!(!format!("{event:?}").contains("SECRET"));
            if !approve {
                assert_eq!(event.name, "publishing.revision_requested");
                let fields = event.fields.as_ref().unwrap();
                assert_eq!(fields["revision"], Attribute::Count(1));
                assert_eq!(fields["document"], Attribute::Reference("a".repeat(32)));
                assert_eq!(run.context()["context"]["revision"], 1);
            } else {
                assert_eq!(run.status(), Status::Done);
                assert_eq!(run.value(), "approved");
                assert_eq!(event.name, "publishing.reviewed");
                if id == "other" {
                    assert!(event.fields.is_err());
                } else {
                    let fields = event.fields.as_ref().unwrap();
                    assert_eq!(fields["answer"], Attribute::Category("approve".into()));
                    assert_eq!(
                        fields.get("draft").cloned(),
                        version.map(|v| Attribute::ArtifactVersion(v.into()))
                    );
                }
            }
        }
    }
}

#[test]
fn runtime_errors_and_disabled_bindings_leave_guards_and_retries_alone() {
    let source = REVIEW
        .replace("context.revision + 1", "1 / context.revision")
        .replace(
            "values: [approve, request_changes]",
            "values: [request_changes]",
        );
    let doc = Document::parse(&source).unwrap();
    for (reg, visible) in [
        (Registry::default(), false),
        (
            Registry::default().with_event_bindings(Arc::new(Policy(false))),
            false,
        ),
        (enabled(), true),
    ] {
        let mut run = reg
            .compile(&doc)
            .unwrap()
            .start("real", json!({}), 0)
            .unwrap();
        for answer in [
            GateAnswer::RequestChanges { note: None },
            GateAnswer::Approve {
                note: Some("PRIVATE".into()),
            },
        ] {
            run.apply(Event::Completed(run.pending()[0].id.clone(), json!({})))
                .unwrap();
            let gate = &run.pending()[0];
            let event = gate
                .answer_gate(&gate.gate_id().unwrap(), &answer, &[])
                .unwrap();
            run.apply(event).unwrap();
            let bound = run.take_observations();
            assert_eq!(bound.len(), usize::from(visible));
            if visible {
                assert_eq!(bound[0].fields, Err("workflow event binding failed"));
            }
            assert_eq!(run.context()["context"]["revision"], 1);
        }
        assert_eq!(run.value(), "approved");
        assert_eq!(run.status(), Status::Done);
    }
}

fn rejected(source: &str, at: &str) {
    let doc = Document::parse_draft(source).unwrap();
    let projection = Projection::build(&doc, &Registry::default());
    assert!(
        projection
            .errors
            .iter()
            .any(|d| d.pointer.ends_with(at) && d.line > 1),
        "{at}: {:?}",
        projection.errors
    );
    assert!(projection.event_previews(&doc).is_empty());
    assert!(Registry::default().compile(&doc).is_err());
}

#[test]
fn errors_have_locations_and_private_or_missing_sources_are_not_bindable() {
    rejected(
        "id: test\nmeta: {bruk: {telemetry: [1, null, {}, {}]}}",
        "/meta/bruk/telemetry",
    );
    rejected(
        "id: test\nmeta: {bruk: {telemetry: {schema_version: 1, events: {test.done: [{}]}}}}",
        "/events/test.done",
    );
    for (from, to, at) in [
        (
            "initial: quality",
            "initial: {target: quality, meta: {bruk: {on_completion: {}}}}",
            "/initial/meta/bruk/on_completion",
        ),
        ("type: boolean", "type: text", "/passed/type"),
        ("publishing.documents", "bad-label", "/workflow_id"),
        (
            "quality/check",
            "quality/missing",
            "/steps/quality~1missing",
        ),
        (
            "issues: {type: count",
            "trace_id: {type: count",
            "/fields/trace_id",
        ),
        (
            "issues: {type: count",
            "recipient: {type: count",
            "/fields/recipient",
        ),
        (
            "passed: \"{{ event.output.exit_code == 0 }}\"",
            "extra: true",
            "/passed",
        ),
        ("criterion: citations", "criterion: unknown", "/criterion"),
        (
            "event.output.exit_code == 0",
            "len(event.output.stdout) > 0",
            "/passed",
        ),
        (
            "event.output.exit_code == 0",
            "steps.check.output != ''",
            "/passed",
        ),
        (
            "event.output.exit_code == 0",
            "event.output.exit_code",
            "/passed",
        ),
        (
            "event.output.exit_code == 0",
            "steps.unknown.exit_code == 0",
            "/passed",
        ),
        (
            "publishing.quality_checked",
            "run.metadata",
            "/events/run.metadata",
        ),
        (
            "check:\n            publishing.quality_checked",
            "check:\n            testing.unknown",
            "/testing.unknown",
        ),
    ] {
        rejected(&CHECK.replacen(from, to, 1), at);
    }
    for expr in [
        "steps.prepare.artifacts.private",
        "event.output.note",
        "context.draft",
        "steps.prepare.artifacts.draft ?? 'fake'",
    ] {
        rejected(
            &REVIEW.replace(
                "{{ steps.prepare.artifacts.draft }}",
                &format!("{{{{ {expr} }}}}"),
            ),
            "/publishing.reviewed/draft",
        );
    }
    rejected(
        &REVIEW.replace("{{ event.output.choice }}", "{{ event.output.note }}"),
        "/publishing.reviewed/answer",
    );
    rejected(
        &REVIEW.replace("{{ event.output.choice }}", "{{ steps.prepare.stdout }}"),
        "/publishing.reviewed/answer",
    );
}

#[test]
fn unavailable_routes_and_sibling_lanes_are_errors_even_for_optional_fields() {
    let yaml = r#"
id: isolate
meta: {bruk: {telemetry: {schema_version: 1, events: {test.checked: {fields: {count: {type: count, optional: true}}}}}}}
initial: block
states:
  block:
    type: parallel
    states:
      one: {invoke: {id: first, src: bruk.shell, input: {command: test}}}
      two:
        invoke:
          id: second
          src: bruk.shell
          input: {command: test}
          onError:
            meta: {bruk: {emit: {test.checked: {count: "{{ steps.first.exit_code }}"}}}}
"#;
    for expr in [
        "steps.first.exit_code",
        "steps.second.exit_code",
        "event.output.exit_code",
    ] {
        rejected(
            &yaml.replace("steps.first.exit_code", expr),
            "/test.checked/count",
        );
    }
}

#[test]
fn renaming_local_sites_repairs_event_selectors_and_preserves_shared_ids() {
    use factory_workflows::chart::{ExportFormat, editor::Editor};
    let source = CHECK.replace("event.output.exit_code == 0", "steps.check.exit_code == 0");
    let mut editor = Editor::new(Document::parse(&source).unwrap(), &Registry::default());
    editor
        .rename_invocation("/states/quality/invoke", "run-check")
        .unwrap();
    editor
        .rename_state(&"quality".parse().unwrap(), "evaluate")
        .unwrap();
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    let doc = editor.document();
    assert_eq!(
        doc.metadata().telemetry.as_ref().unwrap().steps["evaluate/run-check"],
        "publishing.check"
    );
    let previews = editor.projection().event_previews(doc);
    let at = "/states/evaluate/meta/bruk/on_completion/run-check/publishing.quality_checked";
    assert_eq!(previews[at].step_id.as_deref(), Some("publishing.check"));
    assert!(
        editor
            .consumers("run-check")
            .contains(&format!("{at}/passed"))
    );
    assert_eq!(
        &editor.export_json(ExportFormat::Full).unwrap(),
        doc.authored()
    );
    assert!(
        !editor
            .export_json(ExportFormat::XState)
            .unwrap()
            .to_string()
            .contains("publishing")
    );
    let mut editor = Editor::new(Document::parse(REVIEW).unwrap(), &Registry::default());
    editor
        .rename_invocation("/states/write/invoke", "produce")
        .unwrap();
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    assert!(
        editor
            .source()
            .contains("{{ steps.produce.artifacts.draft }}")
    );
}

#[test]
fn unmatched_guard_keeps_the_completion_but_does_not_create_a_transition() {
    let source = r#"
id: guarded
meta:
  bruk:
    telemetry:
      schema_version: 1
      events:
        team.tested: {fields: {}}
        team.accepted: {fields: {}}
        team.unavailable: {fields: {}}
initial: test
states:
  test:
    meta: {bruk: {on_completion: {check: {team.tested: {}}}}}
    invoke:
      id: check
      src: bruk.shell
      input: {command: test}
      onDone:
        guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
        meta: {bruk: {emit: {team.accepted: {}}}}
        target: end
      onError:
        meta: {bruk: {emit: {team.unavailable: {}}}}
        target: end
  end: {type: final}
"#;
    let machine = enabled()
        .compile(&Document::parse(source).unwrap())
        .unwrap();
    for (code, expected, state) in [
        (Some(0), vec!["team.tested", "team.accepted"], "end"),
        (Some(1), vec!["team.tested"], "test"),
        (None, vec!["team.unavailable"], "end"),
    ] {
        let mut run = machine.start("one", json!({}), 0).unwrap();
        let work = run.pending()[0].id.clone();
        let event = match code {
            Some(n) => Event::Completed(work, json!({"exit_code":n})),
            None => Event::Failed(work, json!({"message":"PRIVATE"})),
        };
        assert!(run.apply(event).unwrap().is_empty());
        assert_eq!(run.value(), state);
        assert_eq!(
            run.take_observations()
                .into_iter()
                .map(|o| o.name)
                .collect::<Vec<_>>(),
            expected
        );
    }
    rejected(
        &source.replace(
            "schema_version: 1",
            "schema_version: 1\n      recipient: PRIVATE",
        ),
        "/meta/bruk/telemetry",
    );
    rejected(
        &source.replace(
            "emit: {team.accepted",
            "recipient: PRIVATE, emit: {team.accepted",
        ),
        "/onDone/meta/bruk/recipient",
    );
}

#[test]
fn initialized_counters_cannot_be_replaced_with_private_context() {
    let source = REVIEW.replace(
        "type: bruk.increment, params: {field: revision}",
        "type: bruk.assign, params: {field: revision, value: \"{{ event.output.note }}\"}",
    );
    rejected(&source, "/publishing.revision_requested/revision");
}

#[test]
fn previews_reject_invalid_computations_and_omit_explicitly_absent_values() {
    for expr in [
        "event.output.exit_code + 1",
        "event.output.exit_code ?? false",
        "event.output.exit_code && true",
        "false && event.output.stdout == ''",
        "len(event.output.exit_code) == 0",
    ] {
        rejected(
            &CHECK.replace("event.output.exit_code == 0", expr),
            "/passed",
        );
    }
    let source = CHECK.replace(
        "criterion: citations",
        "criterion: citations\n              issues: null",
    );
    let doc = Document::parse(&source).unwrap();
    let graph = Projection::build(&doc, &enabled());
    let previews = graph.event_previews(&doc);
    assert_eq!(previews.len(), 1, "{:?}", graph.errors);
    assert!(
        !previews
            .values()
            .next()
            .unwrap()
            .fields
            .contains_key("issues")
    );
    let mut run = enabled()
        .compile(&doc)
        .unwrap()
        .start("r", json!({}), 0)
        .unwrap();
    run.apply(Event::Completed(
        run.pending()[0].id.clone(),
        json!({"exit_code":0}),
    ))
    .unwrap();
    assert!(
        !run.take_observations()[0]
            .fields
            .as_ref()
            .unwrap()
            .contains_key("issues")
    );
}

#[test]
fn removing_work_on_the_canvas_removes_its_event_metadata_in_the_same_edit() {
    use factory_workflows::chart::editor::Editor;
    let mut editor = Editor::new(Document::parse(CHECK).unwrap(), &Registry::default());
    editor.remove_item("/states/quality/invoke").unwrap();
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    assert!(
        editor
            .document()
            .metadata()
            .telemetry
            .as_ref()
            .unwrap()
            .steps
            .is_empty()
    );
    assert!(
        editor
            .document()
            .authored()
            .pointer("/states/quality/meta/bruk/on_completion/check")
            .is_none()
    );
    editor.undo();
    assert_eq!(editor.source(), CHECK);
    editor.set_initial(&"accepted".parse().unwrap()).unwrap();
    editor.remove_state(&"quality".parse().unwrap()).unwrap();
    assert!(editor.errors().is_empty(), "{:?}", editor.errors());
    assert!(
        editor
            .document()
            .metadata()
            .telemetry
            .as_ref()
            .unwrap()
            .steps
            .is_empty()
    );
}

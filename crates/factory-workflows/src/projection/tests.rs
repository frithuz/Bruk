use super::*;

#[test]
fn manual_and_launch_checks_agree_on_bad_targets() {
    for raw in [
        "id: m\nstates: {a: {}}",
        "id: m\ninitial: a\nstates: {a: {always: {target: nowhere}}}",
        "id: m\ninitial: a\nstates: {a: {id: shared}, b: {id: shared}}",
        "id: m\ninitial: a\nstates: {a: {always: {target: [a,a]}}}",
    ] {
        let doc = Document::parse_draft(raw).unwrap();
        let registry = Registry::default();
        let view = Projection::build(&doc, &registry);
        assert!(view.validate().is_err(), "{raw}");
        assert!(registry.compile(&doc).is_err());
    }
}

const BRANCH: &str = r##"
id: flow
initial: session
states:
  session:
    id: entry
    initial: {target: review}
    states:
      review:
        invoke:
          id: question
          src: bruk.gate
          onDone:
            - guard: {type: bruk.when, params: {expr: event.output.choice == 'approve'}}
              target: "#approved"
            - target: revise
      revise: {on: {ready: {target: review}}}
      approved: {id: approved, type: final}
    onDone: {target: passed}
    on: {again: {target: .review}}
  passed: {type: final}
  lost: {}
"##;

#[test]
fn ordered_conditions_and_join_match_live_visits_after_reordering_states() {
    use crate::machine::{Event, Status};
    use serde_json::json;
    for source in [
        BRANCH.to_owned(),
        BRANCH
            .replace("  lost: {}", "")
            .replace("  session:", "  lost: {}\n  session:"),
    ] {
        let doc = Document::parse(&source).unwrap();
        let registry = Registry::default();
        let view = Projection::build(&doc, &registry);
        view.validate().unwrap();
        assert_eq!(view.warnings.len(), 1);
        assert_eq!(view.warnings[0].pointer, "/states/lost");
        assert_eq!(view.path("entry").unwrap().to_string(), "session");
        assert_eq!(
            view.path("flow.session.review").unwrap().to_string(),
            "session/review"
        );
        assert_eq!(
            view.invocations["question"].to_string(),
            "session/review/question"
        );
        let edges: Vec<_> = view
            .transitions
            .iter()
            .filter(|t| t.invoke_id.as_deref() == Some("question"))
            .collect();
        assert!(edges[0].guard.is_some());
        assert_eq!(edges[0].to[0].to_string(), "session/approved");
        assert!(edges[1].guard.is_none());
        assert_eq!(edges[1].to[0].to_string(), "session/revise");
        assert_eq!(
            view.transitions
                .iter()
                .find(|t| t.trigger == "on/again")
                .unwrap()
                .to[0]
                .to_string(),
            "session/review"
        );
        let mut run = registry
            .compile(&doc)
            .unwrap()
            .start("a", json!({}), 0)
            .unwrap();
        let answer = |choice: &str| json!({"choice":choice, "note":"", "output":"", "exit_code":0, "status":"ok"});
        let first = run.pending()[0].id.clone();
        assert_eq!(first.path, view.invocations["question"]);
        run.apply(Event::Completed(first.clone(), answer("request_changes")))
            .unwrap();
        assert!(
            run.active_states()
                .iter()
                .any(|id| view.path(id) == Some(&edges[1].to[0]))
        );
        run.apply(Event::External(json!({"type":"ready"}))).unwrap();
        let next = run.pending()[0].id.clone();
        assert_eq!(next.path, first.path);
        assert_ne!(next.attempt, first.attempt);
        run.apply(Event::Completed(next, answer("approve")))
            .unwrap();
        assert_eq!(run.status(), Status::Done);
        assert_eq!(run.value(), "passed");
    }
}

const PARALLEL: &str = r#"
id: design
initial: jobs
context: {shared: "start", counts: {a: 0, b: 0}}
states:
  jobs:
    type: parallel
    states:
      frontend:
        initial: review
        states:
          review:
            entry: [{type: bruk.increment, params: {field: counts.a}}]
            invoke:
              - id: frontend_review
                src: bruk.gate
                input: {prompt: "{{ context.shared }}"}
                onDone: {target: done}
          done: {type: final}
      backend:
        initial: review
        states:
          review:
            invoke:
              id: backend_review
              src: bruk.gate
              onDone:
                actions: [{type: bruk.assign, params: {field: counts.b, value: 2}}]
                target: done
          done:
            type: final
            exit: [{type: bruk.reset, params: {field: counts.b}}]
    onDone: {target: joined}
  joined:
    entry: [{type: bruk.reset, params: {field: counts.a}}]
    type: final
"#;

#[test]
fn regions_share_state_keys_but_own_fields_and_invocation_ids() {
    let registry = Registry::default();
    let doc = Document::parse(PARALLEL).unwrap();
    let view = Projection::build(&doc, &registry);
    view.validate().unwrap();
    for lane in ["frontend", "backend"] {
        let id = format!("{lane}_review");
        assert_eq!(
            view.invocations[&id].to_string(),
            format!("jobs/{lane}/review/{id}")
        );
    }
    let dups =
        Document::parse_draft(&PARALLEL.replace("backend_review", "frontend_review")).unwrap();
    let errors = Projection::build(&dups, &registry).errors;
    for at in [
        "/states/jobs/states/frontend/states/review/invoke/0/id",
        "/states/jobs/states/backend/states/review/invoke/id",
    ] {
        assert!(
            errors.iter().any(|e| e.pointer == at && e.line > 1),
            "{errors:?}"
        );
    }
    for collision in [
        PARALLEL.replace("counts.b, value", "counts, value"),
        PARALLEL.replace("counts.a}}]", "counts.b}}]"),
        PARALLEL.replace("counts.b}}]", "counts.a}}]"),
    ] {
        let doc = Document::parse(&collision).unwrap();
        let err = registry.compile(&doc).err().unwrap();
        assert!(
            ["jobs/frontend", "jobs/backend", "counts"]
                .iter()
                .all(|s| err.message.contains(s)),
            "{err}"
        );
    }
    let early =
        Document::parse(&PARALLEL.replace("context.shared", "steps.backend_review.note")).unwrap();
    assert!(
        registry
            .compile(&early)
            .err()
            .unwrap()
            .message
            .contains("before the join")
    );
}

#[test]
fn composite_contracts_are_checked_at_call_and_reference_locations() {
    let child = Document::parse(
        r#"
id: summarize
meta: {bruk: {inputs: {urgent: {type: boolean, required: true}}, outputs: {title: {}}}}
initial: done
states: {done: {type: final}}
output: {title: result}
"#,
    )
    .unwrap();
    let mut registry = Registry::default();
    registry
        .composite("summarize", "project/summarize", &child)
        .unwrap();
    let caller = r#"
id: caller
meta: {bruk: {inputs: {urgent: {type: boolean}, text: {type: string}}}}
initial: call
states:
  call:
    invoke:
      id: summary
      src: composite/summarize
      input: {urgent: "{{ inputs.urgent }}"}
      onDone: {target: read}
  read:
    invoke:
      id: display
      src: bruk.gate
      input: {prompt: "{{ steps.summary.title }}"}
"#;
    let view = Projection::build(&Document::parse(caller).unwrap(), &registry);
    view.validate().unwrap();
    assert!(view.warnings.is_empty());
    for (from, to, suffix) in [
        (
            "urgent: \"{{ inputs.urgent }}\"",
            "",
            "call/invoke/input/urgent",
        ),
        (
            "urgent: \"{{ inputs.urgent }}\"",
            "extra: true",
            "call/invoke/input/extra",
        ),
        ("inputs.urgent", "inputs.text", "call/invoke/input/urgent"),
        ("inputs.urgent", "inputs.parent", "call/invoke/input/urgent"),
        (
            "summary.title",
            "summary.private",
            "read/invoke/input/prompt",
        ),
    ] {
        let doc = Document::parse(&caller.replace(from, to)).unwrap();
        let error = registry.compile(&doc).err().unwrap();
        assert!(error.pointer.ends_with(suffix), "{error}");
    }
}

#[test]
fn a_read_available_on_only_one_path_gives_a_warning() {
    let source = r#"
id: m
initial: route
states:
  route: {on: {skip: {target: end}, ask: {target: gate}}}
  gate:
    invoke: {id: choose, src: bruk.gate, onDone: {target: end}}
  end:
    invoke:
      id: show
      src: bruk.gate
      input: {prompt: "{{ steps.choose.note ?? 'none' }}"}
"#;
    let view = Projection::build(&Document::parse(source).unwrap(), &Registry::default());
    view.validate().unwrap();
    assert_eq!(view.warnings[0].pointer, "/states/end/invoke/input/prompt");
}

#[test]
fn artifact_contracts_are_checked_at_the_declaration_or_use_site() {
    let source = r#"
id: files
initial: write
states:
  write:
    invoke:
      id: produce
      src: bruk.shell
      input:
        command: writer
        artifacts:
          outputs:
            data: {path: out, media_type: application/json, schema: {version: 1, properties: {status: {type: string}}}}
      onDone: {target: read}
  read:
    invoke:
      id: consume
      src: bruk.shell
      input:
        command: reader
        artifacts:
          inputs:
            item: {from: steps.produce.artifacts.data, path: in, media_type: application/json, schema: {version: 1, properties: {status: {type: string}}}}
      onDone: {target: done}
  done: {type: final}
"#;
    let registry = Registry::default();
    let check = |s: &str| Projection::build(&Document::parse(s).unwrap(), &registry);
    check(source).validate().unwrap();
    let reordered = source
        .replace("properties: {status: {type: string}}", "properties: {status: {type: string}, count: {type: integer}}, required: [status, count]")
        .replacen("[status, count]", "[count, status]", 1);
    check(&reordered).validate().unwrap();
    for (broken, suffix) in [
        (source.replace("{path: out, media_type: application/json, schema: {version: 1, properties: {status: {type: string}}}}", "[out, application/json]"), "/outputs/data"),
        (source.replacen("{type: string}", "[string]", 1), "/outputs/data/schema"),
        (source.replace("steps.produce", "steps.unknown"), "/item/from"),
        (source.replace("artifacts.data", "artifacts.absent"), "/item/from"),
        (source.replace("steps.produce.artifacts.data", "context.forged"), "/item/from"),
        (source.replace("steps.produce.artifacts.data", "steps.produce.artifacts.data ?? 'id'"), "/item/from"),
        (source.replacen("version: 1", "version: 2", 1), "/item/from"),
        (source.replace("path: in", "path: ../in"), "/item/path"),
        (source.replacen("application/json", "text/markdown", 1), "/data/schema"),
        (source.replace("item: {from", "other: {path: IN, media_type: application/json, from: steps.produce.artifacts.data}\n            item: {from"), "/other/path"),
    ] {
        let view = check(&broken);
        assert!(view.errors.iter().any(|e| e.pointer.ends_with(suffix) && e.line > 1), "{suffix}: {:#?}", view.errors);
    }
    let duplicate = source.replace("data: {path:", "data: {}\n            data: {path:");
    let err = Document::parse(&duplicate).unwrap_err();
    assert!(err.pointer.ends_with("/outputs/data"));
    assert!(err.message.contains("duplicate"));
}

#[test]
fn an_artifact_binding_cannot_cross_parallel_regions_before_the_join() {
    let doc = Document::parse(r#"
id: regions
initial: split
states:
  split:
    type: parallel
    states:
      one:
        invoke:
          id: write
          src: bruk.shell
          input:
            command: writer
            artifacts: {outputs: {plan: {path: plan, media_type: text/markdown}}}
      two:
        invoke:
          id: read
          src: bruk.shell
          input:
            command: reader
            artifacts: {inputs: {plan: {path: plan, media_type: text/markdown, from: steps.write.artifacts.plan}}}
"#).unwrap();
    let view = Projection::build(&doc, &Registry::default());
    assert!(
        view.errors
            .iter()
            .any(|d| d.message.contains("before the join")
                && d.pointer.ends_with("/inputs/plan/from")),
        "{:?}",
        view.errors
    );
}

const REVISION: &str = r#"
id: review
initial: plan
states:
  plan:
    invoke:
      id: planner
      src: bruk.agent
      input: {conversation: true, prompt: Plan}
      onDone: {target: review}
  review:
    invoke:
      id: signoff
      src: bruk.gate
      input: {revise: planner}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: plan
        - target: done
  done: {type: final}
"#;

#[test]
fn a_revision_requires_a_conversation_and_a_return_transition() {
    let chart = REVISION;
    let registry = Registry::default();
    registry.compile(&Document::parse(chart).unwrap()).unwrap();
    for invalid in [
        chart.replace("conversation: true", "conversation: false"),
        chart.replace("revise: planner", "revise: plan"),
        chart.replace("target: plan", "target: done"),
        chart.replace(
            "revise: planner",
            "revise: planner, choices: [accept, pass]",
        ),
    ] {
        let doc = Document::parse(&invalid).unwrap();
        assert!(registry.compile(&doc).is_err(), "{invalid}");
    }
}

#[test]
fn revision_requires_a_completed_conversation_on_the_way_to_the_gate() {
    let registry = Registry::default();
    for invalid in [
        REVISION.replace("initial: plan", "initial: review"),
        REVISION.replace("onDone: {target: review}", "onError: {target: review}"),
        REVISION.replace(
            "onDone: {target: review}",
            "onDone: {target: review}\n      onError: {target: review}",
        ),
    ] {
        let doc = Document::parse(&invalid).unwrap();
        let diagnostic = registry.compile(&doc).err().expect(&invalid);
        assert_eq!(diagnostic.pointer, "/states/review/invoke/input/revise");
        assert!(diagnostic.message.contains("'planner' to complete"));
    }
}

#[test]
fn request_changes_must_be_able_to_reach_the_planner_in_branch_order() {
    let registry = Registry::default();
    let returning_on_fallback = REVISION.replace(
        "target: plan\n        - target: done",
        "target: done\n        - target: plan",
    );
    let condition = "event.output.choice == 'request_changes'";
    for invalid in [
        REVISION.replace(condition, "event.output.choice == 'approve'"),
        REVISION.replace(condition, "steps.signoff.choice != 'request_changes'"),
        REVISION.replace(
            condition,
            "context.ready && event.output.choice == 'approve'",
        ),
        // The first matching branch shadows the return edge.
        returning_on_fallback.clone(),
        returning_on_fallback.replace(
            condition,
            "context.skip || !(event.output.choice == 'approve')",
        ),
    ] {
        let doc = Document::parse(&invalid).unwrap();
        let view = Projection::build(&doc, &registry);
        let diagnostic = view.validate().expect_err(&invalid);
        assert_eq!(diagnostic.pointer, "/states/review/invoke/input/revise");
        assert!(diagnostic.message.contains("Request Changes"));
        assert_eq!(registry.compile(&doc).err(), Some(diagnostic));
    }
    for valid in [
        returning_on_fallback.replace(condition, "'approve' == event.output.choice"),
        REVISION.replace(condition, "steps['signoff'].choice != 'approve'"),
        // The operator's note and the context are unknown until the run.
        REVISION.replace(
            condition,
            "event.output.choice == 'request_changes' && (context.ready ?? false)",
        ),
        REVISION.replace(condition, "exists(context.revision)"),
        returning_on_fallback.replace(condition, "event.output.note == 'skip'"),
    ] {
        let doc = Document::parse(&valid).unwrap();
        registry.compile(&doc).unwrap();
    }
}

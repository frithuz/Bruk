use super::*;
use factory_module_api::{
    ModuleId, StepTypeId,
    definitions::DefinitionBundle,
    steps::{StepPort, StepTypeDescriptor},
};
use factory_workflows::{catalog::Catalog, registry::Operation};

fn freeze(yaml: &str) -> Frozen {
    let bundle = DefinitionBundle::new().with_workflow("build", yaml);
    Catalog::load(None, &bundle, &[], Registry::default())
        .freeze("build")
        .unwrap()
}

#[test]
fn an_artifact_read_requires_the_pending_port_and_exact_producer_output() {
    use crate::{
        artifact::Input,
        journal::{Journal, Store},
    };

    struct PrivateFile;
    impl Store for PrivateFile {
        fn commit(&self, _: &Journal, _: &[String]) -> Result<(), String> {
            unreachable!()
        }

        fn artifact_input(&self, input: Input<'_>) -> Result<Option<Vec<u8>>, &'static str> {
            if input.name != "private" {
                return Err("wrong output");
            }
            Ok(Some(b"private contents".to_vec()))
        }
    }
    let frozen = freeze(
        r#"
id: build
initial: create
states:
  create:
    invoke:
      id: write
      src: bruk.shell
      input:
        command: produce
        artifacts:
          outputs:
            private: {path: private, media_type: text/plain}
            report: {path: report, media_type: text/plain}
      onDone: {target: consume}
  consume:
    invoke:
      id: read
      src: bruk.agent
      input:
        prompt: Review
        artifacts:
          inputs: {file: {from: steps.write.artifacts.report, path: file, media_type: text/plain}}
"#,
    );
    let mut run = Execution::start(frozen, &Registry::default(), "one", json!({}), 0).unwrap();
    run.bind_artifact_store(std::sync::Arc::new(PrivateFile));
    let write = run.pending()[0].id.clone();
    // A forged result reuses the real private file's ID for a public port.
    run.apply(Event::Completed(
        write.clone(),
        json!({"artifacts": {"private": "id", "report": "id"}}),
    ))
    .unwrap();
    let read = &run.pending()[0].id;
    assert_eq!(run.read_input(read, "file"), Err("wrong output"));
    assert!(run.read_input(read, "private").is_err());
    assert!(run.read_input(&write, "file").is_err());
}

#[test]
fn only_raw_results_and_authored_targets_decide_where_to_go() {
    let frozen = freeze(
        r#"
id: build
meta: {bruk: {inputs: {file: {required: true}}}}
initial: review
states:
  unavailable: {type: final}
  built: {type: final}
  review:
    invoke:
      id: frontend_review
      src: bruk.shell
      input: {command: 'test -f "$FILE"', env: {FILE: "{{ inputs.file }}"}}
      onDone: {target: built}
      onError: {target: unavailable}
"#,
    );
    let start = |name: &str, inputs: Value| {
        Execution::start(frozen.clone(), &Registry::default(), name, inputs, 0)
    };
    assert!(start("missing", json!({})).is_err());
    assert!(start("extra", json!({"file":"ok","unexpected":42})).is_err());
    let mut left = start("one", json!({"file":"a"})).unwrap();
    let mut right = start("two", json!({"file":"b"})).unwrap();
    let a = left.pending()[0].clone();
    let b = right.pending()[0].clone();
    assert_eq!(a.invoke_id, "frontend_review");
    assert_eq!(a.id.path.to_string(), "review/frontend_review");
    assert_eq!(left.descriptor(&a.id).unwrap().operation, Operation::Shell);
    assert!(left.descriptor(&b.id).is_err());
    assert_eq!(a.input["env"]["FILE"], "a");
    assert_eq!(b.input["env"]["FILE"], "b");
    let outcome = Event::Completed(a.id, json!({"exit_code":1}));
    left.apply(outcome.clone()).unwrap();
    assert_eq!(left.value(), "built");
    assert_eq!(right.status(), Status::Active);
    assert!(left.apply(outcome).is_err());
    assert_eq!(left.history().len(), 1);
    right
        .apply(Event::Failed(b.id, json!({"message":"cannot start"})))
        .unwrap();
    assert_eq!(right.value(), "unavailable");
    assert_eq!(right.status(), Status::Done);
}

#[test]
fn direct_module_binding_preserves_description_payload_only() {
    let mut registry = Registry::default();
    let module = ModuleId::new("tracker.one").unwrap();
    let step = StepTypeDescriptor::new(StepTypeId::new("post").unwrap(), "Post", "P")
        .with_input(StepPort::text("description", "Description").with_required(true));
    registry.module(module.clone(), &step, &[]).unwrap();
    let bundle = DefinitionBundle::new().with_workflow(
        "build",
        r#"
id: build
initial: send
states:
  send:
    invoke:
      id: report
      description: "{{ this is not an expression }}"
      src: module/tracker.one/post
      input: {description: for-provider}
      onDone: {target: sent}
  sent: {type: final}
"#,
    );
    let frozen = Catalog::load(None, &bundle, &[], registry.clone())
        .freeze("build")
        .unwrap();
    assert!(Execution::start(frozen.clone(), &Registry::default(), "a", json!({}), 0).is_err());
    let run = Execution::start(frozen, &registry, "a", json!({}), 0).unwrap();
    let work = &run.pending()[0];
    assert_eq!(work.src, "module/tracker.one/post");
    assert_eq!(work.input, json!({"description":"for-provider"}));
    assert_eq!(
        run.descriptor(&work.id).unwrap().operation,
        Operation::Module(module, step.id)
    );
}

#[test]
fn initial_final_is_done_without_work() {
    let frozen = freeze("id: build\ninitial: done\nstates: {done: {type: final}}\n");
    let run = Execution::start(frozen, &Registry::default(), "a", json!({}), 0).unwrap();
    assert_eq!(run.status(), Status::Done);
    assert!(run.pending().is_empty());
    assert!(run.history().is_empty());
}

const INNER: &str = r#"
id: inner
meta:
  bruk:
    inputs:
      summary: {default: local}
      enabled: {type: boolean, required: true}
    outputs:
      result: {type: string}
      enabled: {type: boolean}
context: {private: 2}
initial: ask
states:
  ask:
    invoke:
      id: check
      src: bruk.gate
      input: {prompt: "{{ inputs.summary }}"}
      onDone: {target: test}
  test:
    invoke:
      id: test
      src: bruk.shell
      input:
        command: 'echo "$NOTE"'
        env: {NOTE: "{{ steps.check.output }}"}
      onDone: {target: done}
  done: {type: final}
output: {result: "{{ steps.test.stdout }}", enabled: "{{ inputs.enabled }}", private: "{{ context.private }}"}
"#;

fn nested() -> Frozen {
    let bundle = DefinitionBundle::new()
        .with_workflow(
            "test",
            r#"
id: test
meta:
  bruk:
    inputs:
      enabled: {type: boolean, required: true}
      summary: {default: parent}
initial: first
states:
  first:
    invoke:
      id: check
      src: composite/outer
      input: {enabled: "{{ inputs.enabled }}"}
      onDone: {target: second}
  second:
    invoke:
      id: other
      src: composite/outer
      input: {summary: "{{ steps.check.result }}", enabled: false}
      onDone: {target: done}
  done: {type: final}
output: {first: "{{ steps.check }}",second: "{{ steps.other }}"}
"#,
        )
        .with_composite(
            "outer",
            r#"
id: outer
meta:
  bruk:
    inputs:
      enabled: {type: boolean, required: true}
      summary: {default: child}
    outputs:
      result: {type: string}
      enabled: {type: boolean}
initial: run
states:
  run:
    invoke:
      id: check
      src: composite/inner
      input: {enabled: "{{ inputs.enabled }}", summary: "{{ inputs.summary }}"}
      onDone: {target: done}
  done: {type: final}
output: {result: "{{ steps.check.result }}", enabled: "{{ steps.check.enabled }}"}
"#,
        )
        .with_composite("inner", INNER);
    let catalog = Catalog::load(None, &bundle, &[], Registry::default());
    assert!(catalog.diagnostics.is_empty(), "{:?}", catalog.diagnostics);
    catalog.freeze("test").unwrap()
}

fn complete(run: &mut Execution, result: Value) {
    run.apply(Event::Completed(run.pending()[0].id.clone(), result))
        .unwrap();
}

#[test]
fn child_inputs_results_and_attempts_are_private_and_survive_restore() {
    let frozen = nested();
    let mut run = Execution::start(
        frozen.clone(),
        &Registry::default(),
        "nested",
        json!({"enabled":true}),
        0,
    )
    .unwrap();
    assert_eq!(run.pending()[0].input["prompt"], "child");
    assert_eq!(
        run.pending()[0].id.path.to_string(),
        "first/check/run/check/ask/check"
    );
    complete(&mut run, json!({"output":"use this note"}));
    assert_eq!(run.pending()[0].input["env"]["NOTE"], "use this note");
    let bytes = serde_json::to_vec(&run.snapshot()).unwrap();
    let mut restored = Execution::resume(
        frozen,
        &Registry::default(),
        &serde_json::from_slice(&bytes).unwrap(),
    )
    .unwrap();
    assert_eq!(restored.pending(), run.pending());
    assert_eq!(restored.history(), run.history());
    for instance in [&mut run, &mut restored] {
        complete(instance, json!({"stdout":"one"}));
        assert_eq!(
            instance.context()["steps"],
            json!({"check":{"result":"one","enabled":true}})
        );
        assert_eq!(instance.pending()[0].input["prompt"], "one");
        assert_eq!(
            instance.pending()[0].id.path.to_string(),
            "second/other/run/check/ask/check"
        );
        complete(instance, json!({"output":"second note"}));
        assert_eq!(instance.pending()[0].input["env"]["NOTE"], "second note");
        complete(instance, json!({"stdout":"two"}));
        assert_eq!(instance.status(), Status::Done);
        assert_eq!(
            instance.output(),
            Some(
                &json!({"first":{"result":"one","enabled":true},"second":{"result":"two","enabled":false}})
            )
        );
    }
    assert_eq!(run.output(), restored.output());
}

#[test]
fn latest_step_and_explicit_copy_survive_reentry() {
    let frozen = freeze(
        r#"
id: build
initial: question
states:
  question:
    invoke:
      id: check
      src: bruk.gate
      onDone:
        - guard: {type: bruk.when, params: {expr: "steps.check.choice == 'repeat'"}}
          actions: [{type: bruk.assign, params: {field: first, value: "{{ steps.check.output }}"}}]
          target: question
          reenter: true
        - target: done
  done: {type: final}
output: {first: "{{ context.first }}", last: "{{ steps.check.output }}"}
"#,
    );
    let mut run = Execution::start(frozen, &Registry::default(), "visit", json!({}), 0).unwrap();
    complete(&mut run, json!({"choice":"repeat","output":"first"}));
    complete(&mut run, json!({"choice":"done","output":"second"}));
    assert_eq!(
        run.output(),
        Some(&json!({"first":"first","last":"second"}))
    );
    assert_eq!(run.history().len(), 2);
    assert_ne!(run.history()[0].work.id, run.history()[1].work.id);
}

#[test]
fn a_late_region_observes_the_entry_snapshot_until_the_join() {
    let frozen = freeze(
        r#"
id: build
context: {left: original, right: old}
initial: pair
states:
  pair:
    type: parallel
    states:
      left:
        initial: ask
        states:
          ask:
            invoke:
              id: a
              src: bruk.gate
              onDone:
                target: done
                actions: [{type: bruk.assign, params: {field: left, value: "{{ event.output.note }}"}}]
          done: {type: final}
      right:
        initial: ask
        states:
          ask:
            invoke:
              id: b
              src: bruk.gate
              onDone:
                target: more
                actions: [{type: bruk.assign, params: {field: right, value: "{{ context.left }}"}}]
          more:
            invoke:
              id: later
              src: bruk.gate
              input: {prompt: "{{ context.left }} {{context.right}} {{ steps.b.note }}"}
              onDone: {target: done}
          done: {type: final}
    onDone: {target: joined}
  joined: {type: final}
output: {left: "{{ context.left }}",right: "{{ context.right }}", a: "{{ steps.a.note }}", b: "{{ steps.b.note }}"}
"#,
    );
    for order in [["a", "b"], ["b", "a"]] {
        let mut run =
            Execution::start(frozen.clone(), &Registry::default(), "pair", json!({}), 0).unwrap();
        for name in order {
            let work = run
                .pending()
                .iter()
                .find(|job| job.invoke_id == name)
                .unwrap();
            run.apply(Event::Completed(work.id.clone(), json!({"note":name})))
                .unwrap();
        }
        assert_eq!(run.pending()[0].input["prompt"], "original original b");
        complete(&mut run, json!({}));
        assert_eq!(
            run.output(),
            Some(&json!({"left":"a","right":"original","a":"a","b":"b"}))
        );
    }
}

#[test]
fn clock_reaches_the_requested_time_after_a_deadline_and_restore() {
    let frozen = freeze(
        r#"
id: build
initial: wait
states:
  wait:
    after: {20ms: {target: gate}}
  gate:
    invoke: {id: review, src: bruk.gate, onDone: {target: cooldown}}
  cooldown:
    after: {20ms: {target: done}}
  done: {type: final}
"#,
    );
    let live = Registry::default();
    let mut run = Execution::start(frozen.clone(), &live, "r", json!({}), 0).unwrap();
    run.apply(Event::Time(35)).unwrap();
    assert_eq!(run.now(), 35);
    assert_eq!(run.history()[0].started_ms, 20);
    let mut run = Execution::resume(frozen, &live, &run.snapshot()).unwrap();
    run.apply(Event::Completed(run.pending()[0].id.clone(), json!({})))
        .unwrap();
    assert_eq!(run.next_deadline(), Some(55));
    run.apply(Event::Time(54)).unwrap();
    assert_eq!(run.status(), Status::Active);
    run.apply(Event::Time(55)).unwrap();
    assert_eq!(run.status(), Status::Done);
}

#[test]
fn deadline_budget_is_per_event_and_counts_no_idle_time() {
    let yaml = r#"
id: build
initial: tick
states:
  tick:
    after: {1ms: {target: tick, reenter: true}}
"#;
    let live = Registry::default();
    let mut repeated = Execution::start(freeze(yaml), &live, "r", json!({}), 0).unwrap();
    repeated.apply(Event::Time(600)).unwrap();
    repeated.apply(Event::Time(1_200)).unwrap();
    let error = repeated.apply(Event::Time(10_000)).unwrap_err();
    assert!(
        error.contains("budget") && error.contains("build.tick"),
        "{error}"
    );

    let frozen = freeze(&yaml.replace("1ms", "86400000ms"));
    let run = Execution::start(frozen.clone(), &live, "long", json!({}), 0).unwrap();
    let mut run = Execution::resume(frozen, &live, &run.snapshot()).unwrap();
    run.apply(Event::Time(86_400_001)).unwrap();
    assert_eq!(run.now(), 86_400_001);
    assert_eq!(run.next_deadline(), Some(172_800_000));
}

#[test]
fn traces_nested_attempts_without_publishing_diagnostics_or_payloads() {
    let records = crate::test_log::capture(|| {
        let mut run = Execution::start(
            nested(),
            &Registry::default(),
            "trace-child",
            json!({"enabled":true}),
            0,
        )
        .unwrap();
        assert!(run.take_emitted().is_empty());
        let previous = run.pending()[0].id.clone();
        let replacement = run.reissue(&previous).unwrap();
        assert!(
            run.apply(Event::Completed(previous, json!({"output":"private-late"})))
                .is_err()
        );
        let emitted = run
            .apply(Event::Completed(
                replacement,
                json!({"output":"private-note"}),
            ))
            .unwrap();
        assert!(emitted.is_empty());
        complete(&mut run, json!({"stdout":"private-reply","exit_code":0}));
        run.stop().unwrap();
    });
    let messages = records
        .iter()
        .map(|(_, line)| line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!messages.contains("private-"));
    for part in [
        "reason=start scope=/ active=[",
        "path=first/check/run/check/ask/check invoke=check attempt=",
        "machine.transition run_id=trace-child path=first/check/run/check/ask ",
        "trigger=onDone to=[first/check/run/check/test]",
        "src=composite/outer",
        "machine.reissued",
        "machine.stale",
        "machine.withdrawn",
    ] {
        assert!(messages.contains(part), "Missing {part} in {messages}");
    }
    // Each outer and inner invocation starts once. The machine trace itself
    // stays at debug or trace even when step starts are kept on disk.
    let mut starts = 0;
    for (level, line) in records {
        if line.starts_with("workflow.step.start run_id=trace-child ") {
            assert_eq!(level, log::Level::Info);
            assert!(line.contains(" kind=composite/"), "{line}");
            starts += 1;
        } else {
            assert!(level >= log::Level::Debug, "{line}");
        }
    }
    assert_eq!(starts, 4);
}

#[test]
fn frozen_composite_binds_its_own_transition_once_and_keeps_the_child_private() {
    use factory_workflows::events::{Attribute, BindingPolicy, OccurrenceKind};
    #[derive(Debug)]
    struct Local;
    impl BindingPolicy for Local {
        fn allows(&self, _: &str) -> bool {
            true
        }
        fn opaque(&self, _: &str, _: &str) -> String {
            unreachable!()
        }
    }
    let registry = Registry::default().with_event_bindings(std::sync::Arc::new(Local));
    let parent = r#"
id: build
initial: check
states:
  check:
    invoke:
      id: call
      src: composite/documents
      onDone: {target: done}
  done: {type: final}
"#;
    let child=include_str!("../../../../examples/workflow-events/document.yaml")
        .replace("          target: accepted","          target: accepted\n          meta: {bruk: {emit: {publishing.quality_checked: {criterion: readability, passed: true}}}}");
    let bundled = |source: &str| {
        DefinitionBundle::new()
            .with_workflow("build", parent)
            .with_composite("documents", source)
    };
    let freeze = |source: &str| {
        Catalog::load(None, &bundled(source), &[], Registry::default())
            .freeze("build")
            .unwrap()
    };
    let original = freeze(&child);
    let edited = freeze(&child.replace("readability, passed", "citations, passed"));
    assert_ne!(original.digest, edited.digest);
    let run = Execution::start(original.clone(), &registry, "example", json!({}), 0).unwrap();
    let mut run = Execution::resume(original.clone(), &registry, &run.snapshot()).unwrap();
    let work = run.pending()[0].id.clone();
    assert!(run.take_observations().is_empty());
    complete(&mut run, json!({"exit_code":0,"stdout":"PRIVATE"}));
    assert_eq!(run.status(), Status::Done);
    let events = run.take_observations();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, OccurrenceKind::Completion);
    assert_eq!(events[1].kind, OccurrenceKind::Transition);
    assert_eq!(events[1].parent.to_string(), "check/call");
    assert_eq!(events[1].work.as_ref(), Some(&work));
    assert_eq!(
        events[1].fields.as_ref().unwrap()["criterion"],
        Attribute::Category("readability".into())
    );
    assert!(!format!("{events:?}").contains("PRIVATE"));
    assert!(
        Execution::resume(original, &registry, &run.snapshot())
            .unwrap()
            .take_observations()
            .is_empty()
    );
}

#[test]
fn frozen_diagrams_resolve_nested_calls_without_expanding_siblings() {
    use factory_workflows::chart::diagram::Diagram;
    let f = nested();
    let diagram = Diagram::frozen(&f, &Registry::default()).unwrap();
    let saved = serde_json::to_string(&diagram).unwrap();
    drop(f);
    let mut restored: Diagram = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored.definitions.len(), 2);
    for path in ["first/check", "second/other"] {
        let invocation: NodePath = format!("{path}/run/check/ask/check").parse().unwrap();
        let (owner, card) = restored.resolve(&invocation).unwrap();
        assert_eq!(owner.to_string(), format!("{path}/run/check/ask"));
        assert_eq!(card.path.to_string(), "ask");
        assert_eq!(
            restored.owners([&invocation])[0].to_string(),
            path.split('/').next().unwrap()
        );
    }
    restored.definitions.clear();
    let path = "first/check/run/check/ask/check".parse().unwrap();
    assert_eq!(restored.resolve(&path).unwrap().0.to_string(), "first");
}

#[test]
fn route_records_exact_edge_counter_and_machine_only_steps() {
    let frozen = freeze(
        r#"
id: build
context: {round: 0, private: do-not-copy}
initial: choose
states:
  choose:
    always:
      - guard: {type: bruk.attempts_left, params: {field: round, limit: 1}}
        target: check
      - target: check
  check:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: run
      src: bruk.shell
      input: {command: echo}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: done
  done: {type: final}
"#,
    );
    let registry = Registry::default();
    let diagram = factory_workflows::chart::diagram::Diagram::frozen(&frozen, &registry).unwrap();
    let mut run = Execution::start(frozen.clone(), &registry, "route", json!({}), 0).unwrap();
    let start = run.take_route();
    assert_eq!(start.frames[0].counters["round"], 1);
    assert_eq!(start.taken[0].edge, 0);
    assert!(
        !serde_json::to_string(&start)
            .unwrap()
            .contains("do-not-copy")
    );
    assert_eq!(run.take_route().taken.len(), 0);
    let mut restored = Execution::resume(frozen, &registry, &run.snapshot()).unwrap();
    assert!(restored.take_route().taken.is_empty());
    let id = restored.pending()[0].id.attempt.clone();
    complete(&mut restored, json!({"exit_code":127,"output":"secret"}));
    let end = restored.take_route();
    assert_eq!(end.outcomes[0].exit_code, Some(127));
    assert_eq!(end.taken[0].attempt.as_ref(), Some(&id));
    let (card, edge) = diagram
        .edge(&end.taken[0].frame, end.taken[0].edge)
        .unwrap();
    assert_eq!(edge, &card.edges[1]);
    assert!(!serde_json::to_string(&end).unwrap().contains("secret"));
}

#[test]
fn route_exposes_join_status_but_no_private_lane_values() {
    let workflow = freeze(
        r#"
id: build
initial: check
states:
  check:
    type: parallel
    states:
      design:
        initial: done
        states:
          done: {type: final, entry: {type: bruk.lane, params: {status: ok, value: sensitive}}}
      tests:
        initial: done
        states:
          done: {type: final, entry: {type: bruk.lane, params: {status: ok, value: sensitive}}}
    onDone:
      actions: [{type: bruk.join, params: {field: reviews, policy: all}}]
      target: done
  done: {type: final}
"#,
    );
    let mut run = Execution::start(workflow, &Registry::default(), "joined", json!({}), 0).unwrap();
    let route = run.take_route();
    let result = route.taken.iter().find_map(|t| t.join.as_ref()).unwrap();
    assert!(result.ok);
    assert_eq!(result.lanes.len(), 2);
    assert!(result.lanes.iter().all(|l| l.kept && l.status == "ok"));
    assert!(!serde_json::to_string(&route).unwrap().contains("sensitive"));
}

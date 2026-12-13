use super::*;
use factory_module_api::definitions::DefinitionBundle;
use factory_workflows::{
    catalog::Catalog,
    machine::{Event, Status},
};
use serde_json::{Value, json};

fn launch(yaml: &str, inputs: Value) -> Session {
    let defs = DefinitionBundle::new()
        .with_workflow("test", yaml)
        .with_composite(
            "inner",
            r#"
id: inner
meta:
  bruk:
    inputs: {ready: {type: boolean, required: true}}
    outputs: {decision: {type: string}}
context: {private: child}
initial: review
states:
  review:
    invoke:
      id: ask
      src: bruk.gate
      input: {prompt: "{{ inputs.ready && context.private == 'child' }} ready"}
      onDone: {target: done}
  done: {type: final}
output: {decision: "{{ steps.ask.choice }}", extra: hide}
"#,
        );
    let catalog = Catalog::load(None, &defs, &[], Registry::default());
    let frozen = catalog.freeze("test").unwrap();
    Session::start(frozen, &catalog.registry, "run.12", inputs, 50).unwrap()
}

fn roundtrip(session: &Session, host: HostState) -> Session {
    let checkpoint = Checkpoint::capture(session, host.clone()).unwrap();
    let bytes = serde_json::to_vec(&checkpoint).unwrap();
    let restored: Checkpoint = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(restored.run_id(), "run.12");
    assert_eq!(restored.host(), &host);
    let run = restored.restore(&Registry::default()).unwrap();
    assert_eq!(run.execution.pending(), session.execution.pending());
    assert_eq!(run.execution.history(), session.execution.history());
    assert_eq!(run.execution.context(), session.execution.context());
    assert_eq!(
        run.execution.active_states(),
        session.execution.active_states()
    );
    assert_eq!(
        run.execution.next_deadline(),
        session.execution.next_deadline()
    );
    run
}

const RETRY: &str = r#"
id: test
meta:
  bruk:
    inputs: {name: {required: true}}
    delays:
      wait: {type: bruk.backoff, params: {field: attempt, base_ms: 500, max_ms: 6000, jitter: 0.5}}
context: {attempt: 0}
initial: work
states:
  work:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: test
      src: bruk.shell
      input: {command: 'echo "$NAME"', env: {NAME: "{{ inputs.name }}"}}
      timeout: 2m
      onTimeout: {target: timeout}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - actions: [{type: bruk.assign, params: {field: latest, value: "{{ event.output.stdout }}"}}]
          target: pause
  pause:
    after: {wait: {target: work}}
  done: {type: final}
  timeout: {type: final}
"#;

#[test]
fn restore_does_not_resample_or_replay_timers_entries_or_previous_events() {
    let mut session = launch(RETRY, json!({"name":"sample"}));
    let mut host = HostState {
        working_dir: "/tmp/repo".into(),
        branch_name: "test".into(),
        elapsed_ms: 15,
        ..Default::default()
    };
    host.usage.tokens = 121;
    let mut attempts = BTreeSet::new();
    for i in 0..2 {
        assert_eq!(
            session.execution.next_deadline(),
            Some(session.execution.now() + 120000)
        );
        let id = session.execution.pending()[0].id.clone();
        assert!(attempts.insert(id.attempt.clone()));
        assert_eq!(host.row(&id), i);
        assert_eq!(host.row(&id), i);
        session
            .apply(Event::Completed(
                id,
                json!({"exit_code":1,"stdout":i.to_string(),"ratio":1.0000000000000002}),
            ))
            .unwrap();
        let deadline = session.execution.next_deadline().unwrap();
        session = roundtrip(&session, host.clone());
        let data = session.execution.context();
        assert_eq!(data["context"]["attempt"], i + 1);
        assert_eq!(data["context"]["latest"], i.to_string());
        assert_eq!(data["steps"]["test"]["stdout"], i.to_string());
        assert_eq!(data["inputs"]["name"], "sample");
        assert!(session.execution.pending().is_empty());
        session.apply(Event::Time(deadline)).unwrap();
        session = roundtrip(&session, host.clone());
    }
    let id = session.execution.pending()[0].id.clone();
    session
        .apply(Event::Completed(id, json!({"exit_code":0})))
        .unwrap();
    assert_eq!(session.execution.value(), "done");
    assert_eq!(
        session.execution.context()["steps"]["test"],
        json!({"exit_code":0})
    );
}

#[test]
fn restore_private_composite_after_sibling_finishes_and_answer_once() {
    let mut session = launch(
        r#"
id: test
context: {left: old}
initial: lanes
states:
  lanes:
    type: parallel
    states:
      left:
        initial: start
        states:
          start:
            invoke:
              id: a
              src: bruk.shell
              input: {command: "true"}
              onDone:
                actions: [{type: bruk.assign, params: {field: left, value: new}}]
                target: end
          end: {type: final}
      right:
        initial: child
        states:
          child:
            invoke:
              id: review
              src: composite/inner
              input: {ready: true}
              onDone:
                actions: [{type: bruk.assign, params: {field: right, value: "{{ context.left }}"}}]
                target: end
          end: {type: final}
    onDone: {target: done}
  done: {type: final}
output: {review: "{{ steps.review }}",left: "{{ context.left }}",right: "{{ context.right }}"}
"#,
        json!({}),
    );
    let id = session.execution.pending()[0].id.clone();
    session
        .apply(Event::Completed(id, json!({"exit_code":0})))
        .unwrap();
    let gate = session.execution.pending()[0].clone();
    let answer = GateAnswer::Approve {
        note: Some("accepted".into()),
    };
    let gate_id = gate.gate_id().unwrap();
    let mut host = HostState {
        held_reason: Some(RunExecutionState::NeedsApproval),
        ..Default::default()
    };
    host.row(&gate.id);
    host.gate_answers.insert(gate_id.clone(), answer.clone());
    let mut run = roundtrip(&session, host);
    let child = run.execution.owner(&gate.id).unwrap();
    assert_eq!(
        run.execution.scope(&child).unwrap()["inputs"]["ready"],
        true
    );
    let event = gate.answer_gate(&gate_id, &answer, &[]).unwrap();
    run.apply(event.clone()).unwrap();
    assert_eq!(run.execution.status(), Status::Done);
    assert_eq!(
        run.execution.output(),
        Some(&json!({"review":{"decision":"approve"},"left":"new","right":"old"}))
    );
    assert!(run.apply(event).is_err());
}

#[test]
fn unsupported_versions_mismatched_work_and_corruption_cannot_resume() {
    let session = launch(RETRY, json!({"name":"unprinted input"}));
    let checkpoint = Checkpoint::capture(&session, HostState::default()).unwrap();
    assert!(!format!("{checkpoint:?}").contains("unprinted"));
    for (pointer, value) in [
        ("/runtime", json!("changed")),
        ("/format", json!(999)),
        ("/frozen/format", json!(999)),
        ("/frozen/digest", json!("changed")),
        (
            "/frozen/workflow/source",
            json!(RETRY.replace("echo", "printf")),
        ),
        (
            "/state/snapshot/root/outstanding/0/path",
            json!("work/wrong"),
        ),
        (
            "/state/snapshot/root/outstanding/0/attempt",
            json!("foreign"),
        ),
        ("/state/snapshot/root/run_id", json!("wrong")),
    ] {
        let mut broken = serde_json::to_value(&checkpoint).unwrap();
        *broken.pointer_mut(pointer).unwrap() = value;
        let decoded: Checkpoint = serde_json::from_value(broken).unwrap();
        assert!(decoded.restore(&Registry::default()).is_err(), "{pointer}");
    }
    assert!(serde_json::from_value::<Checkpoint>(json!({"positions":[]})).is_err());
    let done = launch(
        "id: test\ninitial: done\nstates: {done: {type: final}}",
        json!({}),
    );
    assert_eq!(
        roundtrip(&done, HostState::default()).execution.status(),
        Status::Done
    );
}

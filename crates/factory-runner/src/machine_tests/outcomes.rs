//! Feed the same raw result into different authored transitions. These
//! examples exercise the full parser, registry, actor, history and restart
//! paths. The last test also checks history rows from real shell invocations.
use super::*;

fn reply(run: &mut Session, id: &str, data: Value) -> Vec<Value> {
    let work = job(run, id);
    run.apply(Event::Completed(work.id, data)).unwrap()
}

fn visits(run: &Session) -> Vec<&str> {
    run.execution
        .history()
        .iter()
        .map(|visit| visit.work.invoke_id.as_str())
        .collect()
}

const EXIT: &str = r#"
id: test
initial: probe
context: {attempt: 0}
states:
  probe:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: check
      src: bruk.shell
      input: {command: probe}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: continue
        - guard: {type: bruk.when, params: {expr: "context.attempt < 1"}}
          target: probe
          reenter: true
        - target: fail
      onError: {target: unavailable}
  continue:
    invoke:
      id: publish
      src: bruk.comment
      input: {body: "Exit {{ steps.check.exit_code }} gave {{ steps.check.stdout }}"}
      onDone: {target: done}
  fail:
    invoke: {id: rejected, src: bruk.fail, input: {message: "Exit {{ steps.check.exit_code }}"}}
  unavailable:
    invoke: {id: alert, src: bruk.comment, input: {body: "{{ event.error.message }}"}, onDone: {target: done}}
  done: {type: final}
"#;

#[test]
fn the_same_exit_can_continue_repeat_or_fail_but_launch_errors_use_on_error() {
    let exit = finished(127, "reported 127");

    let mut pass = start(&EXIT.replace("exit_code == 0", "exit_code == 127"));
    reply(&mut pass, "check", exit.clone());
    assert_eq!(visits(&pass), ["check", "publish"]);
    assert_eq!(
        job(&pass, "publish").input["body"],
        "Exit 127 gave reported 127"
    );
    reply(&mut pass, "publish", json!({}));
    assert_eq!(pass.execution.status(), Status::Done);
    assert!(pass.retry_point().is_none());

    let mut repeat = start(&EXIT.replace("attempt < 1", "attempt < 2"));
    let first = job(&repeat, "check").id;
    reply(&mut repeat, "check", exit.clone());
    let mut repeat = resume(&repeat);
    let second = job(&repeat, "check").id;
    assert_eq!(first.path, second.path);
    assert_ne!(first.attempt, second.attempt);
    assert!(repeat.apply(Event::Completed(first, exit.clone())).is_err());
    assert_eq!(job(&repeat, "check").id, second);
    assert_eq!(repeat.execution.context()["context"]["attempt"], 2);
    reply(&mut repeat, "check", finished(0, "second"));
    assert_eq!(job(&repeat, "publish").input["body"], "Exit 0 gave second");
    assert_eq!(visits(&repeat), ["check", "check", "publish"]);

    let mut fail = start(EXIT);
    let original = job(&fail, "check").id;
    reply(&mut fail, "check", exit);
    assert_eq!(fail.execution.status(), Status::Error);
    assert_eq!(fail.retry_point().unwrap().id, original);
    assert!(
        fail.execution
            .error()
            .unwrap()
            .to_string()
            .contains("Exit 127")
    );
    assert!(matches!(
        fail.execution.history()[0].result,
        VisitResult::Completed(_)
    ));

    let mut launch = start(EXIT);
    let work = job(&launch, "check");
    launch
        .apply(Event::Failed(
            work.id,
            json!({"message":"Cannot start process"}),
        ))
        .unwrap();
    assert_eq!(job(&launch, "alert").input["body"], "Cannot start process");
    assert_eq!(visits(&launch), ["check", "alert"]);
    assert!(matches!(
        launch.execution.history()[0].result,
        VisitResult::Failed(_)
    ));
}

const APPROVAL: &str = r#"
id: test
initial: review
states:
  review:
    invoke:
      id: approve
      src: bruk.gate
      input: {prompt: "Ready?"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'approve'"}}
          target: done
        - target: revise
      onError: {target: unavailable}
  revise:
    invoke:
      id: edit
      src: bruk.agent
      input: {prompt: "Please revise. {{ steps.approve.note }}"}
      onDone: {target: review}
  unavailable:
    invoke: {id: offline, src: bruk.fail, input: {message: "Approval unavailable. {{ event.error.message }}"}}
  done: {type: final}
"#;

#[test]
fn negative_gate_answer_revisits_the_gate_while_a_gate_error_fails() {
    let mut run = start(APPROVAL);
    let first = job(&run, "approve");
    let id = first.gate_id().unwrap();
    let negative = factory_workflows::GateAnswer::RequestChanges {
        note: Some("Add tests".into()),
    };
    run.apply(first.answer_gate(&id, &negative, &[]).unwrap())
        .unwrap();
    assert_eq!(
        job(&run, "edit").input["prompt"],
        "Please revise. Add tests"
    );
    reply(&mut run, "edit", finished(0, "fixed"));
    let mut run = resume(&run);
    let next = job(&run, "approve");
    assert!(next.answer_gate(&id, &negative, &[]).is_err());
    let approve = factory_workflows::GateAnswer::Approve { note: None };
    run.apply(
        next.answer_gate(&next.gate_id().unwrap(), &approve, &[])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(visits(&run), ["approve", "edit", "approve"]);
    assert_eq!(run.execution.status(), Status::Done);

    let mut run = start(APPROVAL);
    run.apply(Event::Failed(
        job(&run, "approve").id,
        json!({"message":"offline"}),
    ))
    .unwrap();
    assert_eq!(visits(&run), ["approve", "offline"]);
    assert!(
        run.execution
            .error()
            .unwrap()
            .to_string()
            .contains("Approval unavailable. offline")
    );
    assert!(run.retry_point().is_none());
}

const COUNT: &str = r#"
id: test
initial: check
context: {attempt: 0}
states:
  check:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: probe
      src: bruk.shell
      input: {command: test}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 127 || contains(event.output.stderr, 'fatal')"}}
          target: stop
        - guard: {type: bruk.when, params: {expr: "event.output.stdout == 'note'"}}
          target: note
        - target: next
  note:
    meta: {bruk: {name: Record check}}
    invoke: {id: report, src: bruk.comment, input: {body: "Attempt {{ context.attempt }}"}, onDone: {target: next}}
  next:
    always:
      - guard: {type: bruk.attempts_left, params: {field: attempt, limit: 3}}
        target: check
      - target: done
  stop:
    invoke:
      id: reject
      src: bruk.fail
      input: {message: "Stopped at {{ context.attempt }}. {{ steps.probe.stderr }}"}
      onError: {target: recover}
  recover:
    invoke: {id: rescue, src: bruk.comment, input: {body: "{{ event.error.message }}"}, onDone: {target: done}}
  done: {type: final}
"#;

#[test]
fn a_fixed_count_uses_the_current_visits_outputs_and_skips_only_the_unselected_work() {
    let mut run = start(COUNT);
    reply(&mut run, "probe", finished(0, "note"));
    assert_eq!(job(&run, "report").input["body"], "Attempt 1");
    reply(&mut run, "report", json!({}));
    let skips = reply(&mut run, "probe", finished(1, "no report"));
    let skipped = skips.iter().find(|e| e["path"] == "note/report").unwrap();
    assert_eq!(skipped["branch"], "check");
    assert_eq!(skipped["title"], "Record check");
    assert_eq!(skipped["src"], "bruk.comment");
    let mut run = resume(&run);
    reply(&mut run, "probe", finished(0, "note"));
    assert_eq!(job(&run, "report").input["body"], "Attempt 3");
    reply(&mut run, "report", json!({}));
    assert_eq!(
        visits(&run),
        ["probe", "report", "probe", "probe", "report"]
    );
    assert_eq!(run.execution.status(), Status::Done);
    assert_eq!(run.execution.context()["context"]["attempt"], 3);
}

#[test]
fn either_early_stop_condition_reaches_the_nearest_handler_and_preserves_the_error() {
    for (code, text) in [(127, "unavailable"), (1, "fatal error")] {
        let mut run = start(COUNT);
        reply(&mut run, "probe", finished(0, "skip"));
        reply(&mut run, "probe", finished(code, text));
        let mut run = resume(&run);
        assert_eq!(
            job(&run, "rescue").input["body"],
            format!("Stopped at 2. {text}")
        );
        reply(&mut run, "rescue", json!({}));
        assert_eq!(visits(&run), ["probe", "probe", "reject", "rescue"]);
        assert_eq!(run.execution.status(), Status::Done);
        assert!(run.state().retry.is_none());
    }
}

#[test]
fn an_immediate_recovery_transition_can_continue_without_handler_work() {
    let mut run = start(&EXIT.replace(
        "onError: {target: unavailable}",
        "onError: {target: done, actions: [{type: bruk.recover}]}",
    ));
    run.apply(Event::Failed(
        job(&run, "check").id,
        json!({"message":"unavailable"}),
    ))
    .unwrap();
    assert_eq!(visits(&run), ["check"]);
    assert_eq!(run.execution.status(), Status::Done);
    assert!(run.state().retry.is_none());
}

#[test]
fn attempt_errors_skip_the_rest_of_the_body_and_the_handler_can_resume_or_fail() {
    let machine = r#"
id: test
initial: try
context: {attempt: 0}
states:
  try:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: build
      src: bruk.shell
      input: {command: build}
      onDone: {target: test}
      onError:
        - guard: {type: bruk.attempts_left, params: {field: attempt, limit: 2}}
          target: try
          reenter: true
          actions: [{type: bruk.recover}]
        - target: explain
  test:
    invoke: {id: test, src: bruk.shell, input: {command: test}, onDone: {target: done}}
  explain:
    invoke:
      id: explain
      src: bruk.comment
      input: {body: "Attempt {{ context.attempt }}. {{ event.error.message }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.output == 'resolved'"}}
          target: done
          actions: [{type: bruk.recover}]
        - target: exhausted
  exhausted:
    invoke: {id: reject, src: bruk.fail, input: {message: "Exhausted after {{ context.attempt }}"}}
  done: {type: final}
"#;
    let mut run = start(machine);
    for error in ["first failure", "second failure"] {
        let id = job(&run, "build").id;
        run.apply(Event::Failed(id, json!({"message":error})))
            .unwrap();
    }
    assert_eq!(visits(&run), ["build", "build", "explain"]);
    assert_eq!(
        job(&run, "explain").input["body"],
        "Attempt 2. second failure"
    );
    let mut recovered = resume(&run);
    reply(&mut recovered, "explain", finished(0, "resolved"));
    assert_eq!(recovered.execution.status(), Status::Done);
    assert!(recovered.state().retry.is_none());
    reply(&mut run, "explain", finished(0, "not resolved"));
    assert_eq!(run.execution.status(), Status::Error);
    assert!(
        run.execution
            .error()
            .unwrap()
            .to_string()
            .contains("Exhausted after 2")
    );
    assert_eq!(
        run.retry_point().unwrap().id,
        run.execution.history()[1].work.id
    );
}

#[test]
fn a_run_records_the_skipped_branch_but_counts_only_executed_rows() {
    use crate::{RunnerEvent, spawn_workflow_run, tests::tool_only_request};
    use factory_workflows::workflow_run::RunExecutionState;
    use std::time::Duration;
    let source = r#"
id: test
initial: check
states:
  check:
    invoke:
      id: probe
      src: bruk.shell
      input: {command: "exit 127"}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: optional
        - target: publish
  optional:
    meta: {bruk: {name: Extra checks}}
    invoke: {id: verify, src: bruk.shell, input: {command: "touch unexpected"}, onDone: {target: publish}}
  publish:
    invoke: {id: publish, src: bruk.shell, input: {command: "echo delivered"}, onDone: {target: done}}
  done: {type: final}
"#;
    let dir = tempfile::tempdir().unwrap();
    let mut request = tool_only_request(dir.path(), source, dir.path().join("rt"));
    request.use_isolated_worktrees = false;
    let (control, rx) = spawn_workflow_run(request);
    let mut started = vec![];
    let mut skipped = vec![];
    loop {
        let event = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|e| {
                control.stop();
                panic!("workflow did not finish: {e}");
            });
        match event {
            RunnerEvent::StepStarted { step_id, .. } => started.push(step_id),
            RunnerEvent::StepSkipped {
                branch,
                node_path,
                step_id,
                title,
                step_kind,
                actor_badge,
                ..
            } => {
                assert_eq!(branch.to_string(), "check");
                assert_eq!(node_path.to_string(), "optional/verify");
                assert_eq!(title, "Extra checks");
                assert_eq!(step_kind, "shell_command");
                assert!(!actor_badge.is_empty());
                skipped.push(step_id);
            }
            RunnerEvent::RunFinished {
                status,
                error,
                summary,
                ..
            } => {
                assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
                assert!(summary.ends_with("(2 steps)"), "{summary}");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(started, ["probe", "publish"]);
    assert_eq!(skipped, ["verify"]);
    assert!(!dir.path().join("unexpected").exists());
}

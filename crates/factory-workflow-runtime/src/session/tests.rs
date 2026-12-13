use super::*;
use crate::execution::VisitResult;
use factory_module_api::definitions::DefinitionBundle;
use factory_workflows::catalog::Catalog;

const MACHINE: &str = r#"
id: test
initial: run
states:
  run:
    invoke:
      id: check
      src: bruk.shell
      input: {command: check}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: done
        - target: report
      onError: {target: handler}
  handler:
    invoke:
      id: note
      src: bruk.comment
      input: {body: "{{ event.error.message }}"}
      onDone: {target: done, actions: [{type: bruk.recover}]}
  report:
    invoke: {id: failure, src: bruk.fail, input: {message: check_failed}}
  repair:
    invoke: {id: fix, src: bruk.agent, input: {prompt: remediate}, onDone: {target: done}}
  done: {type: final}
"#;

fn start(yaml: &str) -> Session {
    let registry = Registry::default();
    let catalog = Catalog::load(
        None,
        &DefinitionBundle::new().with_workflow("test", yaml),
        &[],
        registry.clone(),
    );
    Session::start(
        catalog.freeze("test").unwrap(),
        &registry,
        "run",
        json!({}),
        0,
    )
    .unwrap()
}

#[test]
fn same_exit_can_repair_fail_or_continue() {
    for target in ["repair", "report", "done"] {
        let mut run = start(&MACHINE.replace("target: report", &format!("target: {target}")));
        let id = run.execution.pending()[0].id.clone();
        run.apply(Event::Completed(id.clone(), json!({"exit_code":1})))
            .unwrap();
        assert!(matches!(
            run.execution.history()[0].result,
            VisitResult::Completed(_)
        ));
        match target {
            "repair" => assert_eq!(run.execution.pending()[0].invoke_id, "fix"),
            "report" => assert_eq!(run.retry_point().unwrap().id, id),
            _ => assert_eq!(run.execution.status(), Status::Done),
        }
        assert_eq!(run.retry_point().is_some(), target == "report");
    }
}

#[test]
fn restore_in_handler_then_recover_or_preserve_both_errors() {
    let mut run = start(MACHINE);
    let id = run.execution.pending()[0].id.clone();
    run.apply(Event::Failed(
        id.clone(),
        json!({"message":"could not launch"}),
    ))
    .unwrap();
    assert!(run.retry_point().is_none());
    let job = &run.execution.pending()[0];
    assert_eq!(job.input["body"], "could not launch");
    let mut restored = Session::resume(
        run.execution.frozen().clone(),
        &Registry::default(),
        &run.state(),
    )
    .unwrap();
    restored
        .apply(Event::Failed(
            job.id.clone(),
            json!({"message":"tracker down"}),
        ))
        .unwrap();
    assert_eq!(restored.retry_point().unwrap().id, id);
    assert_eq!(restored.execution.history().len(), 2);
    for (visit, text) in restored
        .execution
        .history()
        .iter()
        .zip(["could not launch", "tracker down"])
    {
        assert!(matches!(&visit.result,VisitResult::Failed(e) if e["message"]==text));
    }
    run.apply(Event::Completed(job.id.clone(), json!({})))
        .unwrap();
    assert_eq!(run.execution.status(), Status::Done);
    assert!(run.state().retry.is_none());
}

#[test]
fn unhandled_launch_failure_stays_an_error_and_stop_does_not_open_a_handler() {
    let mut failed = start(&MACHINE.replace("      onError: {target: handler}", ""));
    failed
        .apply(Event::Failed(
            failed.execution.pending()[0].id.clone(),
            json!({"message":"launch error"}),
        ))
        .unwrap();
    assert_eq!(failed.execution.status(), Status::Error);
    let mut stopped = start(MACHINE);
    stopped.execution.stop().unwrap();
    assert_eq!(stopped.execution.status(), Status::Stopped);
    assert!(stopped.execution.pending().is_empty());
    assert!(stopped.retry_point().is_none());
}

const RETRY: &str = r#"
id: test
context: {attempt: 0}
initial: begin
states:
  begin:
    entry: [{type: bruk.reset, params: {field: attempt}}]
    always: {target: test}
  test:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    invoke:
      id: check
      src: bruk.shell
      input: {command: check}
      timeout: 2m
      onTimeout: {target: retry}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 0}}
          target: passed
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 127}}
          target: failed
        - target: retry
  retry:
    always:
      - guard: {type: bruk.attempts_left, params: {field: attempt, limit: 3}}
        target: discard
      - target: failed
  discard:
    invoke: {id: discard, src: bruk.reset, onDone: {target: wait}}
  wait:
    after:
      5s: {target: test}
  failed:
    invoke: {id: exhausted, src: bruk.fail, input: {message: exhausted}}
  passed: {type: final}
output: {attempts: "{{ context.attempt }}"}
"#;

fn reply(session: &mut Session, exit: i32) {
    let id = session.execution.pending()[0].id.clone();
    session
        .apply(Event::Completed(id, json!({"exit_code":exit})))
        .unwrap();
}

#[test]
fn a_timeout_withdraws_only_its_attempt_and_restore_retains_the_delay() {
    for exit in [0, 1] {
        let mut run = start(RETRY);
        let late = run.execution.pending()[0].id.clone();
        assert_eq!(run.execution.next_deadline(), Some(120_000));
        run.apply(Event::Time(120_000)).unwrap();
        for now in [120_000, 125_000] {
            let job = &run.execution.pending()[0];
            assert_eq!(job.src, "bruk.reset");
            assert!(run.execution.next_deadline().is_none());
            reply(&mut run, 0);
            let saved = run.state();
            run = Session::resume(run.execution.frozen().clone(), &Registry::default(), &saved)
                .unwrap();
            assert_eq!(run.execution.next_deadline(), Some(now + 5_000));
            run.apply(Event::Time(now + 4_999)).unwrap();
            assert!(run.execution.pending().is_empty());
            run.apply(Event::Time(now + 5_000)).unwrap();
            assert_ne!(late, run.execution.pending()[0].id);
            assert!(
                run.apply(Event::Completed(late.clone(), json!({"exit_code":0})))
                    .is_err()
            );
            if now == 120_000 {
                reply(&mut run, 1);
            }
        }
        reply(&mut run, exit);
        assert_eq!(
            run.execution.status(),
            if exit == 0 {
                Status::Done
            } else {
                Status::Error
            }
        );
        assert!(run.execution.next_deadline().is_none());
        assert!(run.execution.pending().is_empty());
        assert_eq!(
            run.execution
                .history()
                .iter()
                .filter(|v| v.work.invoke_id == "check")
                .count(),
            3
        );
        if exit == 0 {
            assert_eq!(run.execution.output().unwrap()["attempts"], 3);
        }
    }
}

#[test]
fn missing_command_stops_early_and_stop_cancels_a_wait() {
    let mut run = start(RETRY);
    reply(&mut run, 127);
    assert_eq!(run.execution.status(), Status::Error);
    assert!(run.execution.next_deadline().is_none());
    assert!(
        run.execution
            .history()
            .iter()
            .all(|v| v.work.invoke_id != "discard")
    );
    let mut run = start(RETRY);
    reply(&mut run, 1);
    reply(&mut run, 0);
    assert_eq!(run.execution.next_deadline(), Some(5000));
    run.execution.stop().unwrap();
    assert!(run.execution.pending().is_empty());
    assert_eq!(run.execution.status(), Status::Stopped);
}

#[test]
fn last_outstanding_parallel_region_cannot_reopen_a_failed_join() {
    let mut session = start(
        r#"
id: test
initial: checks
states:
  checks:
    type: parallel
    states:
      fast: {initial: end, states: {end: {type: final}}}
      slow:
        initial: run
        states:
          run: {invoke: {id: check, src: bruk.shell, input: {command: check}, onDone: {target: end}}}
          end: {type: final}
    onDone: {target: failure}
  failure:
    invoke: {id: failed, src: bruk.fail, input: {message: Failed}}
"#,
    );
    assert_eq!(session.execution.pending().len(), 1);
    reply(&mut session, 1);
    assert_eq!(session.execution.status(), Status::Error);
    assert!(session.retry_point().is_none());
}

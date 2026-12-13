use super::*;
use crate::{catalog::Catalog, execution::VisitResult};
use factory_module_api::definitions::DefinitionBundle;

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

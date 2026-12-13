use super::*;
use crate::{
    catalog::Catalog,
    machine::{Event, Status, Work},
    registry::Registry,
    session::Session,
};
use factory_module_api::definitions::DefinitionBundle;

fn start(source: &str) -> Session {
    let bundle = DefinitionBundle::new().with_workflow("flow", source);
    let catalog = Catalog::load(None, &bundle, &[], Registry::default());
    let frozen = catalog.freeze("flow").unwrap_or_else(|e| panic!("{e}"));
    Session::start(frozen, &Registry::default(), "run", json!({}), 0).unwrap()
}

fn reopen(run: &Session) -> Session {
    let saved = serde_json::to_value(run.state()).unwrap();
    Session::resume(
        run.execution.frozen().clone(),
        &Registry::default(),
        &serde_json::from_value(saved).unwrap(),
    )
    .unwrap()
}

fn work(run: &Session, id: &str) -> Work {
    run.execution
        .pending()
        .iter()
        .find(|job| job.invoke_id == id)
        .unwrap_or_else(|| panic!("Missing {id}: {:?}", run.execution.pending()))
        .clone()
}

fn complete(run: &mut Session, id: &str, value: Value) {
    let job = work(run, id);
    run.apply(Event::Completed(job.id, value)).unwrap();
}

const ALL: &str = r#"
id: flow
context: {started: ready, frontend_findings: old, backend_findings: old}
initial: reviews
states:
  reviews:
    type: parallel
    states:
      frontend:
        initial: ask
        states:
          ask:
            invoke:
              id: fe
              src: bruk.gate
              input: {prompt: "{{ context.started }}"}
              onDone:
                target: ok
                actions: [{type: bruk.assign, params: {field: frontend_findings, value: "{{ event.output.output }}"}}]
              onError: {target: failed}
          ok:
            type: final
            entry: [{type: bruk.lane, params: {status: ok, value: "{{ event.output }}"}}]
          failed:
            type: final
            entry: [{type: bruk.lane, params: {status: failed, value: unavailable}}]
      backend:
        initial: ask
        states:
          ask:
            invoke:
              id: be
              src: bruk.gate
              input: {prompt: "{{ context.started }}"}
              onDone:
                target: ok
                actions: [{type: bruk.assign, params: {field: backend_findings, value: "{{ context.frontend_findings }} {{ event.output.output }}"}}]
              onError: {target: failed}
          ok:
            type: final
            entry: [{type: bruk.lane, params: {status: ok, value: "{{ event.output }}"}}]
          failed:
            type: final
            entry: [{type: bruk.lane, params: {status: failed}}]
    onDone:
      actions: [{type: bruk.join, params: {field: results}}]
      target: check
  check:
    always:
      - guard: {type: bruk.when, params: {expr: "context.results.status == 'ok'"}}
        target: merge
      - target: handler
  merge:
    invoke:
      id: apply
      src: bruk.merge
      input: {block: reviews, lanes: "{{ context.results.kept }}"}
      onDone: {target: report}
      onError: {target: handler}
  report:
    invoke:
      id: review
      src: bruk.gate
      input: {prompt: "{{ context.frontend_findings }} {{ context.backend_findings }}"}
      onDone: {target: done}
  handler: {type: final}
  done: {type: final}
"#;

fn result(id: &str) -> Value {
    json!({"output":id,"changes":{"summary":id,"diff":format!("+{id}")}})
}

#[test]
fn all_lanes_survive_restore_and_publish_in_declared_order() {
    let mut joined = None;
    for [a, b] in [["fe", "be"], ["be", "fe"]] {
        let mut run = start(ALL);
        assert_eq!(run.execution.pending().len(), 2);
        let lane = run.execution.lane_stack(&work(&run, "fe").id).unwrap();
        assert_eq!(lane[0].block.to_string(), "reviews");
        assert_eq!(lane[0].id, "frontend");
        assert!(!lane[0].writes);
        assert!(
            run.execution
                .pending()
                .iter()
                .all(|w| w.input["prompt"] == "ready")
        );
        complete(&mut run, a, result(a));
        let pending = work(&run, b);
        run = reopen(&run);
        assert_eq!(run.execution.pending(), [pending]);
        complete(&mut run, b, result(b));
        let results = run.execution.context()["context"]["results"].clone();
        assert_eq!(results["status"], "ok");
        assert_eq!(results["lanes"][0]["output"], "fe");
        assert_eq!(results["lanes"][1]["changes"]["diff"], "+be");
        assert_eq!(results["lanes"][1]["status"], "ok");
        assert_eq!(
            work(&run, "apply").input["lanes"],
            json!(["frontend", "backend"])
        );
        if let Some(previous) = joined.replace(results.clone()) {
            assert_eq!(previous, results);
        }
        complete(&mut run, "apply", json!({"conflicts":[]}));
        assert_eq!(work(&run, "review").input["prompt"], "fe old be");
    }
}

#[test]
fn wait_for_siblings_routes_failure_without_applying_any_changes() {
    let mut run = start(ALL);
    let failed = work(&run, "fe");
    run.apply(Event::Failed(failed.id, json!({"message":"unreachable"})))
        .unwrap();
    assert_eq!(run.execution.pending().len(), 1);
    complete(&mut run, "be", result("be"));
    assert_eq!(run.execution.value(), "handler");
    assert_eq!(run.execution.status(), Status::Done);
    let joined = &run.execution.context()["context"]["results"];
    assert_eq!(joined["status"], "failed");
    assert_eq!(joined["lanes"][0]["output"], "unavailable");
    assert_eq!(joined["kept"], json!([]));
    assert!(
        !run.execution
            .history()
            .iter()
            .any(|v| v.work.src == "bruk.merge")
    );
}

#[test]
fn nested_join_has_a_fresh_snapshot_inside_each_outer_visit() {
    let mut run = start(
        r#"
id: flow
context: {other: before, count: 0}
initial: round
states:
  round:
    type: parallel
    entry: [{type: bruk.increment, params: {field: count}}]
    states:
      main:
        initial: pair
        states:
          pair:
            type: parallel
            states:
              empty:
                initial: done
                states: {done: {type: final}}
              writing:
                initial: task
                states:
                  task:
                    invoke:
                      id: edit
                      src: bruk.shell
                      input: {command: edit}
                      onDone: {target: done}
                  done:
                    type: final
                    entry: [{type: bruk.lane, params: {status: ok, value: "{{ event.output }}"}}]
            onDone:
              actions: [{type: bruk.join, params: {field: inner}}]
              target: inspect
          inspect:
            invoke:
              id: check
              src: bruk.gate
              input: {prompt: "{{ context.other }} {{ context.inner.lanes[1].output }}"}
              onDone: {target: done}
          done: {type: final}
      other:
        initial: ask
        states:
          ask:
            invoke:
              id: write
              src: bruk.gate
              onDone:
                actions: [{type: bruk.assign, params: {field: other, value: "{{ event.output.output }}"}}]
                target: done
          done: {type: final}
    onDone:
      - guard: {type: bruk.attempts_left, params: {field: count, limit: 2}}
        target: round
        reenter: true
      - target: done
  done: {type: final}
"#,
    );
    for (visit, previous) in [("one", "before"), ("two", "one")] {
        let lanes = run.execution.lane_stack(&work(&run, "edit").id).unwrap();
        assert_eq!(lanes.len(), 2);
        assert_eq!(lanes[1].block.to_string(), "round/main/pair");
        assert!(lanes.iter().all(|l| l.writes));
        complete(&mut run, "write", result(visit));
        complete(&mut run, "edit", result(visit));
        let joined = &run.execution.context()["context"]["inner"];
        assert_eq!(joined["kept"], json!(["empty", "writing"]));
        assert_eq!(
            work(&run, "check").input["prompt"],
            format!("{previous} {visit}")
        );
        complete(&mut run, "check", json!({}));
    }
    assert_eq!(run.execution.status(), Status::Done);
}

fn racing(policy: &str, guard: &str) -> Session {
    let early = r#"
    always:
      guard: {type: GUARD}
      actions: [{type: bruk.join, params: {field: results}}]
      target: stopping
    onDone:
      actions: [{type: bruk.join, params: {field: results}}]
      target: check
  stopping:
    invoke:
      id: stopped
      src: bruk.await_stops
      input: {block: reviews}
      onDone: {target: check}
"#;
    let source=ALL.replace("\n    onDone:\n      actions: [{type: bruk.join, params: {field: results}}]\n      target: check\n",early)
        .replace("GUARD",guard)
        .replace("field: results}",&format!("field: results, policy: {policy}}}"));
    start(&source)
}

fn reject(run: &mut Session, id: &str) {
    let work = work(run, id);
    run.apply(Event::Failed(work.id, json!({"message":"unreachable"})))
        .unwrap();
}

#[test]
fn first_success_withdraws_the_loser_and_waits_for_acknowledgment() {
    for (winner, loser, kept) in [("fe", "be", "frontend"), ("be", "fe", "backend")] {
        let mut run = racing("first", "bruk.lane_succeeded");
        let late = work(&run, loser);
        complete(&mut run, winner, result(winner));
        let waiting = work(&run, "stopped");
        assert_eq!(run.execution.pending(), std::slice::from_ref(&waiting));
        assert!(
            run.execution.history().iter().any(
                |v| v.work.id == late.id && v.result == crate::execution::VisitResult::Canceled
            )
        );
        run = reopen(&run);
        let context = run.execution.context().clone();
        assert!(run.apply(Event::Completed(late.id, result(loser))).is_err());
        assert_eq!(&context, run.execution.context());
        assert_eq!(run.execution.pending(), [waiting]);
        complete(&mut run, "stopped", json!({}));
        assert_eq!(work(&run, "apply").input["lanes"], json!([kept]));
    }
}

#[test]
fn first_success_keeps_going_after_failure_but_detects_exhaustion() {
    for success in [false, true] {
        let mut run = racing("first", "bruk.lane_succeeded");
        reject(&mut run, "fe");
        assert_eq!(run.execution.pending().len(), 1);
        if success {
            complete(&mut run, "be", result("be"));
            if run.execution.pending()[0].src == "bruk.await_stops" {
                complete(&mut run, "stopped", json!({}));
            }
            assert_eq!(work(&run, "apply").input["lanes"], json!(["backend"]));
        } else {
            reject(&mut run, "be");
            assert_eq!(run.execution.value(), "handler");
            assert_eq!(
                run.execution.context()["context"]["results"]["kept"],
                json!([])
            );
        }
    }
}

#[test]
fn cancel_on_failure_never_applies_a_late_success() {
    let mut run = racing("cancel", "bruk.lane_failed");
    let late = work(&run, "be");
    reject(&mut run, "fe");
    assert!(run.apply(Event::Completed(late.id, result("be"))).is_err());
    assert_eq!(
        run.execution.context()["context"]["results"]["lanes"][1]["status"],
        "stopped"
    );
    complete(&mut run, "stopped", json!({}));
    assert_eq!(run.execution.value(), "handler");
    assert!(
        !run.execution
            .history()
            .iter()
            .any(|v| v.work.src == "bruk.merge")
    );
}

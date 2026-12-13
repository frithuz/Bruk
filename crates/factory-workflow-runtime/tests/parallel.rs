use factory_module_api::definitions::DefinitionBundle;
use factory_workflow_runtime::{execution::VisitResult, session::Session};
use factory_workflows::{
    ConflictFile, GateAnswer,
    catalog::Catalog,
    machine::{Event, Status, Work},
    registry::Registry,
};
use serde_json::{Value, json};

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
            run.execution
                .history()
                .iter()
                .any(|v| v.work.id == late.id && v.result == VisitResult::Canceled)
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

fn picking(agent: bool) -> Session {
    let src = if agent { "bruk.agent" } else { "bruk.gate" };
    let choices = if agent { "" } else { "choices: lanes," };
    let select = r#"
  select:
    invoke:
      id: picker
      src: SOURCE
      input: {CHOICES prompt: Decide, lanes: "{{ context.results.lanes }}"}
      onDone:
        - guard: {type: bruk.valid_pick, params: {field: results}}
          actions: [{type: bruk.pick, params: {field: results}}]
          target: merge
        - target: handler
      onError: {target: handler}
  merge:
"#
    .replace("SOURCE", src)
    .replace("CHOICES", choices);
    let yaml = ALL
        .replace("field: results}", "field: results, policy: pick}")
        .replace("target: merge", "target: select")
        .replace("\n  merge:\n", &select);
    start(&yaml)
}

#[test]
fn picker_offers_only_eligible_results_and_keeps_exactly_one_lane() {
    for agent in [true, false] {
        let mut run = picking(agent);
        reject(&mut run, "fe");
        complete(&mut run, "be", result("be"));
        let picker = work(&run, "picker");
        assert_eq!(picker.input["lanes"].as_array().unwrap().len(), 1);
        assert_eq!(picker.input["lanes"][0]["id"], "backend");
        let args = picker.dispatch_input();
        assert!(args.get("lanes").is_none());
        assert!(args["prompt"].as_str().unwrap().contains("+be"));
        assert_eq!(
            run.execution.context()["context"]["results"]["kept"],
            json!([])
        );
        run = reopen(&run);
        assert_eq!(work(&run, "picker"), picker);
        if agent {
            complete(&mut run, "picker", json!({"output":"  backend\n"}));
        } else {
            assert_eq!(args["choices"][0]["id"], "backend");
            let choose = |name: &str| {
                picker.answer_gate(
                    &picker.gate_id().unwrap(),
                    &GateAnswer::Choice {
                        id: name.to_owned(),
                        note: None,
                    },
                    &[],
                )
            };
            assert!(choose("frontend").is_err());
            run.apply(choose("backend").unwrap()).unwrap();
        }
        assert_eq!(work(&run, "apply").input["lanes"], json!(["backend"]));
        assert_eq!(
            run.execution.context()["context"]["results"]["picked"],
            "backend"
        );
        assert_eq!(
            run.execution.context()["context"]["results"]["output"],
            "be"
        );
        complete(&mut run, "apply", json!({"conflicts":[]}));
        assert_eq!(
            run.execution.context()["context"]["results"]["lanes"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn picker_and_merge_failures_follow_authored_transitions() {
    for case in [
        "all_failed",
        "invalid",
        "failed_lane",
        "picker_error",
        "merge_error",
    ] {
        let mut run = picking(true);
        reject(&mut run, "fe");
        if case == "all_failed" {
            reject(&mut run, "be");
        } else {
            complete(&mut run, "be", result("be"));
            match case {
                "invalid" => complete(&mut run, "picker", json!({"output":"elsewhere"})),
                "failed_lane" => complete(&mut run, "picker", json!({"output":"frontend"})),
                "picker_error" => reject(&mut run, "picker"),
                _ => {
                    complete(&mut run, "picker", json!({"output":"backend"}));
                    reject(&mut run, "apply");
                }
            }
        }
        assert_eq!(run.execution.value(), "handler", "{case}");
        assert_eq!(
            run.execution
                .history()
                .iter()
                .any(|v| v.work.src == "bruk.merge"),
            case == "merge_error"
        );
    }
}

fn resolving(shell: bool) -> Session {
    let resolver = if shell {
        r#"src: bruk.shell
      input: {command: resolve, env: {FILE: "{{ steps.apply.files[0] }}"}}"#
    } else {
        r#"src: bruk.gate
      input:
        prompt: "Resolve {{ steps.apply.conflicts[0].path }}"
        choices: [{id: frontend, label: Front}, {id: backend, label: Back}]"#
    };
    let handler = r#"
      onDone:
        - guard: {type: bruk.has_conflicts}
          target: resolve
        - target: report
      onError: {target: handler}
  resolve:
    invoke:
      id: resolver
      RESOLVER
      onDone: {target: verify}
      onError: {target: handler}
  verify:
    invoke:
      id: inspect
      src: bruk.verify_resolution
      input: {block: reviews, conflicts: "{{ steps.apply.conflicts }}"KEEP}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.resolved == true"}}
          target: report
        - target: handler
"#
    .replace("RESOLVER", resolver)
    .replace(
        "KEEP",
        if shell {
            ""
        } else {
            r#", keep: "{{ steps.resolver.choice }}""#
        },
    );
    let mut run = start(&ALL.replace("\n      onDone: {target: report}\n", &handler));
    complete(&mut run, "fe", result("fe"));
    complete(&mut run, "be", result("be"));
    run
}

fn conflict() -> ConflictFile {
    ConflictFile {
        path: "common.txt".into(),
        lanes: vec!["frontend".into(), "backend".into()],
    }
}

#[test]
fn clean_merge_bypasses_handler_and_unhandled_conflict_stays_at_join() {
    let mut clean = resolving(false);
    let job = work(&clean, "apply");
    let outcome = clean
        .execution
        .merge_result(&job.id, &[], json!({}))
        .unwrap()
        .unwrap();
    complete(&mut clean, "apply", outcome);
    assert_eq!(clean.execution.value(), "report");
    let mut run = start(ALL);
    complete(&mut run, "fe", result("fe"));
    complete(&mut run, "be", result("be"));
    let job = work(&run, "apply");
    assert!(
        run.execution
            .merge_result(&job.id, &[conflict()], json!({}))
            .unwrap()
            .is_none()
    );
    let mut restored = reopen(&run);
    assert_eq!(restored.execution.pending(), std::slice::from_ref(&job));
    let outcome = restored
        .execution
        .merge_result(&job.id, &[], json!({}))
        .unwrap()
        .unwrap();
    complete(&mut restored, "apply", outcome);
    assert_eq!(restored.execution.value(), "report");
    assert_eq!(
        restored
            .execution
            .history()
            .iter()
            .filter(|v| v.work.src == "bruk.merge")
            .count(),
        1
    );
}

#[test]
fn resolution_must_be_verified_after_resolver_and_after_restore() {
    for shell in [true, false] {
        let mut run = resolving(shell);
        let job = work(&run, "apply");
        let outcome = run
            .execution
            .merge_result(&job.id, &[conflict()], json!({}))
            .unwrap()
            .unwrap();
        complete(&mut run, "apply", outcome);
        let mut failed = reopen(&run);
        reject(&mut failed, "resolver");
        assert_eq!(failed.execution.value(), "handler");
        assert_eq!(
            failed.execution.context()["steps"]["apply"]["files"][0],
            "common.txt"
        );
        run = reopen(&run);
        if shell {
            assert_eq!(work(&run, "resolver").input["env"]["FILE"], "common.txt");
            complete(&mut run, "resolver", json!({"exit_code":0}));
        } else {
            assert_eq!(work(&run, "resolver").input["prompt"], "Resolve common.txt");
            complete(&mut run, "resolver", json!({"choice":"backend"}));
            assert_eq!(work(&run, "inspect").input["keep"], "backend");
        }
        assert_eq!(
            work(&run, "inspect").input["conflicts"],
            json!([conflict()])
        );
        let mut unresolved = reopen(&run);
        complete(&mut unresolved, "inspect", json!({"resolved":false}));
        assert_eq!(unresolved.execution.value(), "handler");
        complete(&mut run, "inspect", json!({"resolved":true}));
        assert_eq!(run.execution.value(), "report");
        assert_eq!(
            run.execution
                .history()
                .iter()
                .filter(|v| v.work.src == "bruk.merge")
                .count(),
            1
        );
    }
}

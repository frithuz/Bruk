use factory_module_api::definitions::DefinitionBundle;
use factory_workflow_runtime::session::Session;
use factory_workflows::{
    GateAnswer,
    catalog::{Catalog, builtins},
    machine::{Event, Status, Work},
    registry::Registry,
};
use serde_json::{Value, json};

fn start(bundle: DefinitionBundle, key: &str, inputs: Value) -> Session {
    let reg = Registry::default();
    let catalog = Catalog::load(None, &bundle, &[], reg.clone());
    assert!(catalog.diagnostics.is_empty(), "{:#?}", catalog.diagnostics);
    Session::start(catalog.freeze(key).unwrap(), &reg, "run", inputs, 0).unwrap()
}

fn next(run: &Session, id: &str) -> Work {
    let [w] = run.execution.pending() else {
        panic!("Expected {id}, got {:?}", run.execution.error())
    };
    assert_eq!(w.invoke_id, id);
    w.clone()
}

fn complete(run: &mut Session, id: &str, v: Value) {
    run.apply(Event::Completed(next(run, id).id, v)).unwrap();
}

fn answer(run: &mut Session, id: &str, changes: Option<&str>) {
    let w = next(run, id);
    let a = match changes {
        Some(note) => GateAnswer::RequestChanges {
            note: Some(note.into()),
        },
        None => GateAnswer::Approve { note: None },
    };
    run.apply(w.answer_gate(&w.gate_id().unwrap(), &a, &[]).unwrap())
        .unwrap();
}

fn fix() -> Session {
    let mut run = start(
        builtins(),
        "fix-issue",
        json!({"issue":{"key":"BRUK-1"},"run":{"title":"Title"}}),
    );
    complete(&mut run, "read_plan", json!({"output":"plan"}));
    complete(&mut run, "implement", json!({"output":"changed"}));
    run
}

#[test]
fn revision_and_approval() {
    let mut run = fix();
    complete(
        &mut run,
        "run_tests",
        json!({"exit_code":1,"stderr":"missing file"}),
    );
    assert!(
        next(&run, "implement").input["prompt"]
            .as_str()
            .unwrap()
            .contains("missing file")
    );
    complete(&mut run, "implement", json!({"output":"fixed"}));
    complete(&mut run, "run_tests", json!({"exit_code":0,"stdout":"ok"}));
    complete(&mut run, "polish", json!({"output":"ready"}));
    answer(&mut run, "review_gate", Some("Narrow the scope"));
    assert!(
        next(&run, "polish").input["prompt"]
            .as_str()
            .unwrap()
            .contains("Narrow the scope")
    );
    complete(&mut run, "polish", json!({"output":"revised"}));
    answer(&mut run, "review_gate", None);
    assert_eq!(next(&run, "open_pr").input["env"]["PR_TITLE"], "Title");
    complete(
        &mut run,
        "open_pr",
        json!({"exit_code":0,"stdout":"https://pr"}),
    );
    assert_eq!(run.execution.status(), Status::Done);
}

#[test]
fn exhaustion_and_early_exit_report_once() {
    let mut run = fix();
    complete(&mut run, "run_tests", json!({"exit_code":0,"stdout":"ok"}));
    for _ in 0..3 {
        complete(&mut run, "polish", json!({"output":"ready"}));
        answer(&mut run, "review_gate", Some("again"));
    }
    complete(&mut run, "report_review", json!({}));
    assert_eq!(run.execution.status(), Status::Error);
    let mut run = fix();
    complete(
        &mut run,
        "run_tests",
        json!({"exit_code":127,"stderr":"missing command"}),
    );
    complete(&mut run, "report_failure", json!({}));
    assert_eq!(run.execution.status(), Status::Error);
    let mut run = fix();
    run.apply(Event::Failed(
        next(&run, "run_tests").id,
        json!({"message":"no shell"}),
    ))
    .unwrap();
    assert_eq!(run.execution.status(), Status::Error);
    assert!(
        run.execution
            .error()
            .unwrap()
            .to_string()
            .contains("no shell")
    );
}

#[test]
fn findings_require_approval() {
    for note in [None, Some("decline")] {
        let mut run = start(builtins(), "review-pr", json!({"pr":{"key":"PR-1"}}));
        complete(&mut run, "review_diff", json!({"output":"findings"}));
        answer(&mut run, "review_decision", note);
        if note.is_none() {
            assert_eq!(next(&run, "post_findings").input["body"], "findings");
            complete(&mut run, "post_findings", json!({}));
            assert_eq!(run.execution.status(), Status::Done);
        } else {
            assert_eq!(run.execution.status(), Status::Error);
        }
    }
}

#[test]
fn publish_consumes_only_public_child_output() {
    for (input, title) in [
        ("{}", "Automated workflow changes"),
        ("{summary: Custom}", "Custom"),
    ] {
        for code in [0, 1] {
            let caller=r#"
id: caller
initial: call
states:
  call:
    invoke:
      id: send
      src: composite/review-and-open-pr
      input: INPUT
      onDone: {target: share}
  share:
    invoke: {id: share, src: bruk.comment, input: {body: "{{ steps.send.pr_url }}"}, onDone: {target: done}}
  done: {type: final}
"#.replace("INPUT",input);
            let mut run = start(
                builtins().with_workflow("caller", caller),
                "caller",
                json!({}),
            );
            answer(&mut run, "review_gate", None);
            assert_eq!(next(&run, "open_pr").input["env"]["PR_TITLE"], title);
            complete(
                &mut run,
                "open_pr",
                json!({"exit_code":code,"stdout":"https://pr"}),
            );
            if code == 0 {
                assert_eq!(next(&run, "share").input["body"], "https://pr");
                complete(&mut run, "share", json!({}));
                assert_eq!(run.execution.status(), Status::Done);
            } else {
                assert_eq!(run.execution.status(), Status::Error);
            }
        }
    }
}

//! The executor sees operations and gives back data. Only the definition knows
//! what a result means. Exercise the same public API a runner uses.
use factory_workflows::machine::{Bindings, Event, Machine, Status};
use serde_json::{Value, json};

#[test]
fn simultaneous_invocations_report_to_their_own_guards_after_restore() {
    let mut bindings = Bindings::default();
    bindings.invoke("bruk.shell").unwrap();
    bindings.guard("passed", |_, event, params| {
        Ok(event["output"]["exit_code"] == params["code"])
    });
    let lane = |id: &str| {
        json!({
            "initial": "test",
            "states": {
                "test": {
                    "invoke": {
                        "id": id, "src": "bruk.shell", "input": {"command": id},
                        "onDone": [
                            {"guard": {"type": "passed", "params": {"code": 0}}, "target": "passed"},
                            {"target": "failed"}
                        ],
                        "onError": {"target": "unavailable"}
                    }
                },
                "passed": {"type":"final"}, "failed": {}, "unavailable": {}
            }
        })
    };
    let machine = Machine::compile(
        &json!({
            "id": "checks", "type": "parallel",
            "states": {"a": lane("frontend"), "b": lane("backend")}
        }),
        &bindings,
    )
    .unwrap();
    let mut run = machine.start("build", Value::Null, 0).unwrap();
    let [first, second] = run.pending() else {
        panic!("expected both jobs at start")
    };
    assert_eq!(first.input["command"], "frontend");
    assert_eq!(second.input["command"], "backend");
    let first = first.clone();
    let second = second.clone();
    run.apply(Event::Completed(second.id, json!({"exit_code": 0})))
        .unwrap();
    assert_eq!(run.value(), json!({"a":"test", "b":"passed"}));
    let checkpoint = run.checkpoint();
    let mut resumed = machine.restore(&checkpoint).unwrap();
    assert_eq!(resumed.pending(), std::slice::from_ref(&first));
    resumed
        .apply(Event::Completed(first.id.clone(), json!({"exit_code": 1})))
        .unwrap();
    assert_eq!(resumed.value(), json!({"a":"failed", "b":"passed"}));

    let mut unavailable = machine.restore(&checkpoint).unwrap();
    unavailable
        .apply(Event::Failed(first.id.clone(), json!("launch error")))
        .unwrap();
    assert_eq!(
        unavailable.value(),
        json!({"a":"unavailable", "b":"passed"})
    );
    run.apply(Event::Completed(first.id, json!({"exit_code": 0})))
        .unwrap();
    assert_eq!(run.status(), Status::Done);
}

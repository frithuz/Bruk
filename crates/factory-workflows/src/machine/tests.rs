use super::*;

fn sample() -> Machine {
    let mut bindings = Bindings::default();
    bindings.invoke("bruk.shell").unwrap();
    bindings.context("init", |inputs| {
        Ok(json!({"name": inputs.unwrap()["name"]}))
    });
    bindings.expr("command", |ctx, _, _| Ok(json!({"name":ctx["name"]})));
    bindings.expr("record", |_, event, _| Ok(event["output"].clone()));
    bindings.guard("passed", |_, event, params| {
        Ok(event["output"]["exit"] == params["expected"])
    });
    bindings.delay("pause", |_, _| Ok(5));
    Machine::compile(
        &json!({
            "id":"build",
            "initial":"start",
            "context":{"@code":"init","@lang":"rust"},
            "states":{
                "start":{"invoke":{
                    "id":"compile","src":"bruk.shell","input":{"@code":"command","@lang":"rust"},
                    "onDone":[
                        {"guard":{"type":"passed","params":{"expected":0}}, "target":"ok",
                         "context":{"result":{"@code":"record","@lang":"rust"}}},
                        {"target":"wait"}
                    ],
                    "onError":{"target":"failed"}
                }},
                "wait":{"after":{"pause":{"target":"start"}}},
                "ok":{"type":"final"},
                "failed":{"type":"final"}
            }
        }),
        &bindings,
    )
    .unwrap()
}

#[test]
fn independent_instances_and_one_completion_after_restore() {
    let machine = sample();
    let left = machine.start("a", json!({"name":"left"}), 0).unwrap();
    let right = machine.start("b", json!({"name":"right"}), 0).unwrap();
    let job = &left.pending()[0];
    assert_eq!(job.invoke_id, "compile");
    assert_eq!(job.src, "bruk.shell");
    assert_eq!(job.input, json!({"name":"left"}));
    let bytes = serde_json::to_vec(&left.checkpoint()).unwrap();
    let mut restored = machine
        .restore(&serde_json::from_slice(&bytes).unwrap())
        .unwrap();
    assert_eq!(restored.pending(), left.pending());
    let event = Event::Completed(job.id.clone(), json!({"exit":0}));
    restored.apply(event.clone()).unwrap();
    assert_eq!(restored.status(), Status::Done);
    assert_eq!(restored.value(), "ok");
    assert_eq!(restored.context()["result"]["exit"], 0);
    assert!(restored.apply(event).is_err());
    assert!(restored.pending().is_empty());
    assert_eq!(right.context(), &json!({"name":"right"}));
    assert_eq!(right.pending()[0].input, json!({"name":"right"}));
    assert_eq!(right.status(), Status::Active);
}

#[test]
fn malformed_charts_and_events_have_diagnostics_and_never_settle_work() {
    let chart = json!({"initial":"start","states":{"start":{"always":{"target":"missing"}}}});
    assert!(validate(&chart).unwrap_err().contains("$.states.start"));
    let machine = sample();
    let mut run = machine.start("a", json!({}), 0).unwrap();
    let before = run.checkpoint();
    for event in [
        json!({"type":12}),
        json!({"type":"xstate.done.actor"}),
        json!({"kind":"work","id":run.pending()[0].id.runtime_id,"outcome":"resolved"}),
    ] {
        let error = run.apply(Event::External(event)).unwrap_err();
        assert!(error.contains("type"), "{error}");
        assert_eq!(run.checkpoint(), before);
    }
    run.apply(Event::Failed(
        run.pending()[0].id.clone(),
        json!("did not start"),
    ))
    .unwrap();
    assert_eq!(run.value(), "failed");
}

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

#[test]
fn repeat_and_retry_cannot_accept_previous_attempts_after_rewind() {
    let machine = sample();
    let mut run = machine.start("run", json!({}), 10).unwrap();
    let first = run.pending()[0].id.clone();
    assert_eq!(first.path.to_string(), "start/compile");
    run.apply(Event::Completed(first.clone(), json!({"exit":1})))
        .unwrap();
    assert_eq!(run.next_deadline(), Some(15));
    let wait = run.checkpoint();
    run.apply(Event::Time(15)).unwrap();
    let second = run.pending()[0].id.clone();
    assert_ne!(second.attempt, first.attempt);
    assert_eq!(second.path, first.path);

    let mut rewound = machine.restore(&wait).unwrap();
    rewound.apply(Event::Time(15)).unwrap();
    let repeated = rewound.pending()[0].id.clone();
    assert_eq!(second.runtime_id, repeated.runtime_id);
    assert_ne!(second.attempt, repeated.attempt);

    let pending = rewound.checkpoint();
    let mut retry = machine.restore(&pending).unwrap();
    assert!(retry.is_pending(&repeated));
    let current = retry.reissue(&repeated).unwrap();
    assert_eq!(current.runtime_id, repeated.runtime_id);
    let mut retry = machine.restore(&retry.checkpoint()).unwrap();
    let before = retry.checkpoint();
    for stale in [first, second, repeated] {
        assert_ne!(stale.attempt, current.attempt);
        assert!(retry.reissue(&stale).is_err());
        assert!(
            retry
                .apply(Event::Failed(stale.clone(), json!("late")))
                .is_err()
        );
        assert!(
            retry
                .apply(Event::Completed(stale, json!({"exit":0})))
                .is_err()
        );
        assert_eq!(retry.checkpoint(), before);
    }
    retry
        .apply(Event::Completed(current, json!({"exit":0})))
        .unwrap();
    assert_eq!(retry.status(), Status::Done);
}

#[test]
fn duplicate_and_canceled_gate_results_cannot_change_the_winner_or_usage() {
    let mut bindings = Bindings::default();
    bindings.invoke("bruk.gate").unwrap();
    bindings.expr("answer", |_, event, _| Ok(event["output"].clone()));
    let lane = |id: &str| {
        json!({"invoke": {
            "id":id, "src":"bruk.gate", "onDone":{
                "target":"#accepted","context":{"answer":{"@code":"answer","@lang":"rust"}}
            }
        }})
    };
    let machine = Machine::compile(&json!({
        "initial":"race","states":{
            "race":{"type":"parallel","states":{"left":lane("left_gate"),"right":lane("right_gate")}},
            "accepted":{"id":"accepted","type":"final"}
        }
    }), &bindings).unwrap();
    let mut run = machine.start("run", json!({}), 0).unwrap();
    let first = run.pending()[0].id.clone();
    let other = run.pending()[1].id.clone();
    let winner = run.reissue(&first).unwrap();
    assert!(run.is_pending(&other));
    let mut usage = 0;
    let mut deliver = |run: &mut Run, id: WorkId, choice: &str| {
        run.apply(Event::Completed(id, json!({"choice":choice})))?;
        usage += 1;
        Ok::<_, String>(())
    };
    deliver(&mut run, winner.clone(), "approved").unwrap();
    assert_eq!(run.status(), Status::Done);
    let after = run.checkpoint();
    for id in [first, winner, other] {
        assert!(!run.is_pending(&id));
        assert!(deliver(&mut run, id, "request_changes").is_err());
        assert_eq!(run.checkpoint(), after);
    }
    assert_eq!(usage, 1);
    assert_eq!(run.context()["answer"]["choice"], "approved");
}

#[test]
fn restored_work_is_tied_to_its_run_and_qualified_path() {
    let machine = sample();
    let run = machine.start("build-1", json!({}), 0).unwrap();
    let mut other = machine.start("build-2", json!({}), 0).unwrap();
    assert!(!other.is_pending(&run.pending()[0].id));
    let mut bad = run.checkpoint();
    bad.run_id = "build-2".into();
    assert!(machine.restore(&bad).is_err());
    let mut bad = run.checkpoint();
    bad.outstanding[0].path = NodePath::new().child("compile");
    assert!(machine.restore(&bad).is_err());
    other.stop().unwrap();
    assert!(other.pending().is_empty());
}

#[test]
fn every_invocation_has_one_id_independent_of_state_ids_or_array_positions() {
    let mut chart = json!({"states":{
        "review":{"id":"first","invoke":[{"id":"left"},{"id":"right"}]},
        "outer":{"states":{"review":{"id":"second","invoke":{"id":"left"}}}}
    }});
    let (at, message) = invocation_paths(&chart).unwrap_err();
    assert_eq!(at, "/states/outer/states/review/invoke/id");
    assert!(message.contains("/states/review/invoke/0/id"));
    chart["states"]["outer"]["states"]["review"]["invoke"]["id"] = json!("nested");
    assert_eq!(
        invocation_paths(&chart).unwrap()["nested"].to_string(),
        "outer/review/nested"
    );
    chart["states"]["review"]["invoke"][1]["id"] = json!(" ");
    assert_eq!(
        invocation_paths(&chart).unwrap_err().0,
        "/states/review/invoke/1/id"
    );
    assert!(invocation_paths(&json!({"id":"state","invoke":{"src":"work"}})).is_err());
}

#[test]
fn malformed_multibyte_delays_are_diagnostics_and_literal_text_survives() {
    for (field, chart) in [
        ("$.after.⏱", json!({"after":{"⏱":{"target":"a"}}})),
        (
            "$.delays.wait",
            json!({"delays":{"wait":{"duration":"éx"}}}),
        ),
        (
            "$.states.a.timeout",
            json!({"states":{"a":{"timeout":"1秒"}}}),
        ),
        (
            "$.invoke[0].timeout",
            json!({"invoke":[{"id":"a","timeout":"1秒"}]}),
        ),
    ] {
        assert!(validate(&chart).unwrap_err().contains(field));
        assert!(
            Machine::compile(&chart, &Bindings::default())
                .err()
                .unwrap()
                .contains(field)
        );
    }
    let chart = json!({"context":{"timeout":"1秒","after":{"⏱":"待つ"}}});
    validate(&chart).unwrap();
    Machine::compile(&chart, &Bindings::default()).unwrap();
}

#[test]
fn an_invalid_input_during_child_initialization_publishes_no_work() {
    let mut bindings = Bindings::default();
    bindings.invoke("worker").unwrap();
    bindings.expr("invalid", |_, _, _| Err("Missing input".into()));
    let machine=Machine::compile(&json!({
        "initial":"start","states":{
            "start":{"invoke":{"id":"first","src":"worker","onDone":{"target":"next"}}},
            "next":{"invoke":{"id":"second","src":"worker","input":{"@code":"invalid","@lang":"rust"}}}
        }
    }),&bindings).unwrap();
    let mut run = machine.start("test", json!({}), 0).unwrap();
    let first = run.pending()[0].id.clone();
    let emitted = run.apply(Event::Completed(first, json!({}))).unwrap();
    assert!(emitted.is_empty());
    for failed in [&run, &machine.restore(&run.checkpoint()).unwrap()] {
        assert!(failed.pending().is_empty());
        assert_eq!(failed.status(), Status::Error);
        assert_eq!(failed.error().unwrap()["message"], "Missing input");
    }
}

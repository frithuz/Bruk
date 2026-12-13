//! Native MachineJSON fixtures shared by runner integration tests. Each
//! invocation declares its own target. State order only selects the initial
//! state and preserves the author's presentation order.
use crate::WorkflowRunRequest;
use factory_workflow_runtime::execution::Execution;
use factory_workflows::definitions::{DefinitionOrigin, WorkflowDef};
use serde_json::{Value, json};

pub(crate) type State = (String, Value);

pub(crate) fn machine(id: &str, states: Vec<State>) -> Value {
    let initial = states.first().map_or("done", |s| s.0.as_str()).to_owned();
    let mut states = Value::Object(states.into_iter().collect());
    states["done"] = json!({"type":"final"});
    json!({"id":id,"meta":{"bruk":{"name":"Work"}},"initial":initial,"states":states,"context":{"attempt":0}})
}

pub(crate) fn definition(chart: Value) -> WorkflowDef {
    WorkflowDef::parse_yaml(
        chart["id"].as_str().unwrap(),
        &chart.to_string(),
        DefinitionOrigin::BuiltIn,
        "test.yaml",
    )
    .unwrap()
}

pub(crate) fn saved(request: &WorkflowRunRequest) -> Execution {
    crate::chart::standalone_journal(request)
        .expect("held chart")
        .checkpoint()
        .restore(&request.catalog.charts.registry)
        .unwrap()
        .execution
}

pub(crate) fn invoke(id: &str, next: &str, name: &str, src: &str, input: Value) -> State {
    (
        id.into(),
        json!({"meta":{"bruk":{"name":name}},"invoke":{"id":id,"src":src,"input":input,"onDone":{"target":next}}}),
    )
}

pub(crate) fn agent_step(
    id: &str,
    next: &str,
    agent: Option<&str>,
    prompt: &str,
    mcp: &[&str],
) -> State {
    let mut input = json!({"prompt":prompt,"mcp":mcp,"provider":"claude"});
    if let Some(agent) = agent {
        input["agent"] = json!(agent);
    }
    invoke(id, next, &format!("Step {id}"), "bruk.agent", input)
}

pub(crate) fn shell(id: &str, next: &str, command: &str) -> State {
    invoke(
        id,
        next,
        &format!("Shell {id}"),
        "bruk.shell",
        json!({"command":command}),
    )
}

pub(crate) fn read_only(id: &str, next: &str, command: &str) -> State {
    let mut job = shell(id, next, command);
    job.1["invoke"]["input"]["writes"] = json!(false);
    job
}

pub(crate) fn gate(id: &str, next: &str) -> State {
    invoke(
        id,
        next,
        &format!("Gate {id}"),
        "bruk.gate",
        json!({"prompt":"Go on?"}),
    )
}

pub(crate) fn failure(id: &str, message: &str) -> State {
    (
        id.into(),
        json!({"invoke":{"id":id,"src":"bruk.fail","input":{"message":message}}}),
    )
}

pub(crate) fn guarded(mut step: State, transitions: Value) -> State {
    step.1["invoke"]["onDone"] = transitions;
    step
}

pub(crate) fn counted(mut step: State) -> State {
    step.1["entry"] = json!([{"type":"bruk.increment","params":{"field":"attempt"}}]);
    step
}

pub(crate) fn parallel(
    id: &str,
    next: &str,
    policy: &str,
    lanes: Vec<(&str, Vec<State>)>,
) -> State {
    let mut regions = json!({});
    for (key, states) in lanes {
        let initial = states[0].0.clone();
        let mut states = Value::Object(states.into_iter().collect());
        for (target, status) in [("done", "ok"), ("failed", "failed")] {
            states[target] = json!({"type":"final","entry":[{"type":"bruk.lane","params":{"status":status,"value":"{{ event.output ?? null }}"}}]});
        }
        regions[key] = json!({"initial":initial,"states":states});
    }
    let join = json!([{"type":"bruk.join","params":{"field":id,"policy":policy}}]);
    let block = format!("{id}/workers");
    let mut states = json!({
        "workers":{"type":"parallel","states":regions,"onDone":{"actions":join,"target":"assess"}},
        "assess":{"always":[
            {"guard":{"type":"bruk.when","params":{"expr":format!("context.{id}.status == 'ok'")}},"target":"merge"},
            {"target":"failure"}
        ]},
        "merge":{"invoke":{"id":format!("merge_{id}"),"src":"bruk.merge",
            "input":{"block":block,"lanes":format!("{{{{ context.{id}.kept }}}}")},"onDone":{"target":"finished"}}},
        "failure":{"invoke":{"id":format!("failure_{id}"),"src":"bruk.fail","input":{"message":format!("A lane failed in {id}")}}},
        "finished":{"type":"final"}
    });
    if matches!(policy, "first" | "cancel") {
        let guard = if policy == "first" {
            "bruk.lane_succeeded"
        } else {
            "bruk.lane_failed"
        };
        states["workers"]["always"] =
            json!({"guard":{"type":guard},"actions":join,"target":"stopping"});
        states["stopping"] = json!({"invoke":{"id":format!("stop_{id}"),"src":"bruk.await_stops","input":{"block":block},"onDone":{"target":"assess"}}});
    }
    (
        id.to_owned(),
        json!({"initial":"workers","states":states,"onDone":{"target":next}}),
    )
}

pub(crate) fn with_resolution(block: &mut State, resolver: State, keep: Option<&str>) {
    let (id, definition) = block;
    let states = &mut definition["states"];
    states["merge"]["invoke"]["onDone"] = json!([
        {"guard":{"type":"bruk.has_conflicts"},"target":resolver.0},
        {"target":"finished"}
    ]);
    states[resolver.0] = resolver.1;
    states["verify"] = json!({"invoke":{"id":"verify","src":"bruk.verify_resolution",
    "input":{"block":format!("{id}/workers"),"conflicts":format!("{{{{ steps.merge_{id}.conflicts }}}}")},
    "onDone":[
        {"guard":{"type":"bruk.when","params":{"expr":"event.output.resolved == true"}},"target":"finished"},
        {"target":"failure"}
    ]}});
    if let Some(keep) = keep {
        states["verify"]["invoke"]["input"]["keep"] = json!(keep);
    }
}

pub(crate) fn with_pick(block: &mut State, mut picker: State) {
    let (id, definition) = block;
    let states = &mut definition["states"];
    states["assess"]["always"][0]["target"] = json!(picker.0);
    picker.1["invoke"]["onDone"] = json!([
        {"guard":{"type":"bruk.valid_pick","params":{"field":id}},
         "actions":[{"type":"bruk.pick","params":{"field":id}}],"target":"merge"},
        {"target":"failure"}
    ]);
    states[picker.0] = picker.1;
}

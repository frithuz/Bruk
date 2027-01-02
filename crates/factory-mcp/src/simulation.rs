use crate::server::Help;
use crate::{draft::analyze, operations::OFFLINE};
use factory_workflow_runtime::{execution::Execution, session::Session};
use factory_workflows::{
    NodePath,
    machine::{Event, Status, Work},
    projection::Transition,
    registry::SimulationObserver,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub fn register(help: &mut Help) {
    help.add(
        "simulate_workflow",
        "Follow synthetic completed, failed and timer outcomes. Attempts start at 1 per path.",
        simulate,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Simulation {
    #[schemars(length(max = crate::draft::MAX_YAML_BYTES))]
    yaml: String,
    #[serde(default)]
    inputs: serde_json::Map<String, Value>,
    #[serde(default)]
    #[schemars(length(max = 64))]
    outcomes: Vec<Outcome>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Outcome {
    Timer,
    Completed {
        invoke_id: String,
        attempt: usize,
        path: Option<String>,
        output: Value,
    },
    Failed {
        invoke_id: String,
        attempt: usize,
        path: Option<String>,
        error: Value,
    },
}

#[derive(Default, Debug)]
struct Edges(Mutex<Vec<Value>>);
impl SimulationObserver for Edges {
    fn transition(&self, parent: &NodePath, edge: &Transition) {
        let mut edges = self.0.lock().unwrap();
        if edges.len() <= 256 {
            edges.push(json!({
                "parent": parent,
                "from": edge.from,
                "to": edge.to,
                "trigger": edge.trigger,
                "pointer": edge.pointer
            }));
        }
    }
}
fn attempt(run: &Execution, job: &Work) -> usize {
    run.history()
        .iter()
        .filter(|v| v.work.id.path == job.id.path)
        .count()
}
fn snapshot(run: &Execution) -> Value {
    let pending = run
        .pending()
        .iter()
        .map(|w| {
            json!({
                "invoke_id": w.invoke_id,
                "path": w.id.path,
                "attempt": attempt(run, w),
                "src": w.src
            })
        })
        .collect::<Vec<_>>();
    json!({
        "time_ms": run.now(),
        "states": run.active_states(),
        "pending": pending,
        "timer_ms": run.next_deadline()
    })
}
fn simulate(a: Simulation) -> Result<Value, &'static str> {
    if a.outcomes.len() > 64 {
        return Err("Exceeded 64 synthetic events.");
    }
    let analysis = analyze(&a.yaml)?;
    let Some(frozen) = analysis.frozen else {
        return Ok(analysis.report());
    };
    let edges = Arc::new(Edges::default());
    let registry = OFFLINE.registry.clone().for_simulation(edges.clone());
    let mut session = Session::start(frozen, &registry, "simulation", Value::Object(a.inputs), 0)
        .map_err(
        |_| "Cannot start this draft. Check declared inputs and automatic transitions.",
    )?;
    let mut trace = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    let mut events = a.outcomes.into_iter();
    let mut limit = None;
    loop {
        let run = &session.execution;
        let mut frame = snapshot(run);
        let transitions = std::mem::take(&mut *edges.0.lock().unwrap());
        count += transitions.len();
        if count > 256 {
            limit = Some("256 transitions");
            break;
        }
        frame["transitions"] = Value::Array(transitions);
        bytes += frame.to_string().len();
        if bytes > 96 * 1024 {
            limit = Some("96 KiB trace");
            break;
        }
        trace.push(frame);
        let Some(outcome) = events.next() else { break };
        let event = match &outcome {
            Outcome::Timer => {
                let at = run.next_deadline().ok_or("No pending timer.")?;
                if at > 86_400_000 {
                    limit = Some("24 hours simulated time");
                    break;
                }
                Event::Time(at)
            }
            Outcome::Completed {
                invoke_id,
                attempt: n,
                path,
                ..
            }
            | Outcome::Failed {
                invoke_id,
                attempt: n,
                path,
                ..
            } => {
                let mut matching = run.pending().iter().filter(|w| {
                    w.invoke_id == *invoke_id
                        && path.as_ref().is_none_or(|p| *p == w.id.path.to_string())
                });
                let job = matching.next().ok_or("No such pending invocation.")?;
                if matching.next().is_some() {
                    return Err("Ambiguous invocation. Supply the pending path.");
                }
                if *n != attempt(run, job) {
                    return Err("Wrong attempt. Use the pending attempt number.");
                }
                match outcome {
                    Outcome::Completed { output, .. } => Event::Completed(job.id.clone(), output),
                    Outcome::Failed { error, .. } => Event::Failed(job.id.clone(), error),
                    _ => unreachable!(),
                }
            }
        };
        if let Err(e) = session.apply(event) {
            if e.contains("limit") || e.contains("budget") {
                limit = Some("automatic transition budget");
                break;
            }
            return Err("Cannot apply this outcome. Check expected fields and types.");
        }
    }
    let status = match session.execution.status() {
        Status::Active => "waiting",
        Status::Done => "completed",
        Status::Error => "failed",
        Status::Stopped => "stopped",
    };
    Ok(json!({
        "status": if limit.is_some() { "limit" } else { status },
        "limit": limit,
        "trace": trace
    }))
}

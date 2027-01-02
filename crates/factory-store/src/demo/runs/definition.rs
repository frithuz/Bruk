//! Freeze the sample overview once, including the route back to the
//! writer. No workflow is installed, executed or read from a checkout.
use super::*;
use factory_runner_api::PlannedStepSummary;
use factory_workflows::{
    chart::{Document, diagram::Diagram},
    projection::Projection,
    registry::Registry,
};
use serde_json::{Value, json};

pub(super) struct Definition {
    pub steps: Vec<PlannedStepSummary>,
    pub diagram: Diagram,
}

fn words(title: &str) -> Option<[&'static str; 3]> {
    Some(match title {
        "Read issue & plan" => ["planning the fix", "planned the fix", "plan the fix"],
        "Implement fix" => ["writing the fix", "wrote the fix", "write the fix"],
        "Run tests" | "Run test suite" => ["running the tests", "ran the tests", "run the tests"],
        "Gather changes" => [
            "collecting release notes",
            "collected release notes",
            "collect release notes",
        ],
        "Draft changelog" => [
            "writing the changelog",
            "wrote the changelog",
            "write the changelog",
        ],
        "Fix until tests pass" => [
            "updating the version and checking the tests",
            "updated the version and checked the tests",
            "update the version and check the tests",
        ],
        "Open pull request" => [
            "opening the pull request",
            "opened the pull request",
            "open the pull request",
        ],
        _ => return None,
    })
}

impl Definition {
    pub fn new(
        overview: &ProjectWorkflowsOverview,
        name: &str,
        example: Option<&Example>,
        release: Option<&[RunStepDetail]>,
    ) -> Self {
        let mut tasks = Vec::new();
        if let Some(rows) = release {
            for row in rows {
                tasks.push((row.title.as_str(), row.actor_badge.as_str()));
            }
        } else if let Some(entry) = overview.workflows.iter().find(|w| w.name == name) {
            for group in &entry.step_groups {
                match group {
                    WorkflowStepGroup::Single(step) => {
                        tasks.push((step.name.as_str(), step.actor.as_str()))
                    }
                    WorkflowStepGroup::Loop { steps, .. } => tasks.extend(
                        steps
                            .iter()
                            .map(|step| (step.name.as_str(), step.actor.as_str())),
                    ),
                    WorkflowStepGroup::Branch { title, .. }
                    | WorkflowStepGroup::Parallel { title, .. } => {
                        tasks.push((title.as_str(), "Bruk"))
                    }
                }
            }
        }
        if tasks.is_empty() {
            tasks.push(("Run workflow", "Claude"));
        }
        let mut states = json!({});
        let mut steps = Vec::new();
        for (i, &(title, who)) in tasks.iter().enumerate() {
            let who = example
                .filter(|e| {
                    e.row == i
                        && e.request.as_ref().is_some_and(|r| {
                            matches!(
                                r.body,
                                AttentionRequestBody::Permission(_)
                                    | AttentionRequestBody::Question(_)
                            )
                        })
                })
                .map_or(who, |e| e.agent.as_str());
            // Sample overviews use a dash for work done by the app.
            let who = if who == "—" { "Bruk" } else { who };
            let state = format!("s{i}");
            let id = format!("action{i}");
            let next = if i + 1 == tasks.len() {
                "done".into()
            } else {
                format!("s{}", i + 1)
            };
            let (src, kind, mut input) = match who {
                _ if title == "Review gate" => (
                    "bruk.gate",
                    "approval_gate",
                    json!({"prompt": "Review the change."}),
                ),
                "Shell" | "Issue source" | "Bruk" => {
                    ("bruk.shell", "shell_command", json!({"command":"npm test"}))
                }
                _ => (
                    "bruk.agent",
                    "agent_task",
                    json!({"agent":who.to_lowercase(),"prompt":title}),
                ),
            };
            let mut meta = json!({"name":title});
            if let Some([doing, done, next]) = words(title) {
                meta["story"] = json!({ "doing":doing, "done":done, "next":next });
            }
            if tasks.len() >= 5 {
                meta["part"] = Value::from(if i == 0 {
                    "Plan"
                } else if i >= tasks.len() - 2 {
                    "Review and share"
                } else {
                    "Make and check the change"
                });
            }
            let mut route = json!({"target": next});
            if src == "bruk.gate" && i > 1 {
                let writer = if release.is_some() { 2 } else { 1 };
                input["revise"] = json!(format!("action{writer}"));
                route = json!([
                    {"description":"You approve the change", "guard":{"type":"bruk.when","params":{"expr":"event.output.choice == 'approve'"}}, "target":next},
                    {"description":"You ask for changes", "target":format!("s{writer}")}
                ]);
            } else if title == "Run test suite" && i > 0 {
                route = json!([
                    {"description":"The checks pass","guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":next},
                    {"description":"Another repair is needed","target":format!("s{}",i-1)}
                ]);
            } else if title == "Fix until tests pass" {
                route = json!([
                    {"description":"The tests pass", "guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}}, "target":next},
                    {"description":"Two assertions failed", "guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":5}}, "target": state, "reenter": true},
                    {"target":"failed"}
                ]);
                states["failed"] = json!({"invoke":{"id":"fail","src":"bruk.fail","input":{"message":"The tests failed."}}});
            }
            let mut node = json!({"meta":{"bruk":meta},"invoke":{"id":id,"src":src,"input":input,"onDone":route}});
            if matches!(title, "Fix until tests pass" | "Update call sites") {
                node["entry"] = json!([{"type":"bruk.increment","params":{"field":"attempt"}}]);
            }
            states[&state] = node;
            steps.push(PlannedStepSummary {
                node_path: NodePath::new().child(&state).child(&id),
                step_id: id,
                title: title.into(),
                actor_badge: who.into(),
                step_kind: kind.into(),
            });
        }
        states["done"] = json!({"type":"final"});
        let source = json!({"id":"sample","initial":"s0","context":{"attempt":0},"states":states});
        let doc = Document::parse(&source.to_string()).expect("valid demo definition");
        let mut diagram = Diagram::build(&doc, &Projection::build(&doc, &Registry::default()));
        for call in diagram.cards.iter_mut().flat_map(|c| &mut c.invocations) {
            call.step_kind = steps
                .iter()
                .find(|s| s.step_id == call.id)
                .map(|s| s.step_kind.clone());
        }
        Self { steps, diagram }
    }
}

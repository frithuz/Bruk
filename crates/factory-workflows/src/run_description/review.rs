//! Resolve only the first proven transition for an offered answer.
//! A partial scope may rule a guard out, but never supplies a value
//! the workflow has not yet recorded.
mod draft;
pub use draft::{Draft, DraftKey, Note, Section};

use super::*;
use crate::{
    GateAnswer,
    chart::diagram::{Card, Diagram, Edge},
    expressions::Expression,
};
use serde_json::json;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Effect {
    Revise,
    End,
    Repeat,
    Continue,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionShown {
    pub label: String,
    pub answer: GateAnswer,
    pub effect: Effect,
    pub explanation: String,
}

pub fn options(view: &View, row: usize, note: &str) -> Vec<OptionShown> {
    let Some(step) = view.steps.get(row) else {
        return vec![];
    };
    let note = (!note.trim().is_empty()).then(|| note.to_owned());
    let show = |label: &str, answer: GateAnswer| {
        let (effect, explanation) = route(view, &step.node_path, &answer).unwrap_or_else(|| {
            (
                Effect::Unknown,
                "The workflow decides what follows. It may continue or end.".into(),
            )
        });
        let label = if matches!(answer, GateAnswer::RequestChanges { .. }) {
            match effect {
                Effect::Revise => "Ask for changes",
                Effect::End => "Decline and end run",
                _ => "Decline",
            }
        } else {
            label
        };
        OptionShown {
            label: label.to_owned(),
            effect,
            answer,
            explanation,
        }
    };
    if step.gate_choices.is_empty() {
        vec![
            show("Approve", GateAnswer::Approve { note: note.clone() }),
            show("Decline", GateAnswer::RequestChanges { note }),
        ]
    } else {
        step.gate_choices
            .iter()
            .map(|choice| {
                show(
                    &choice.label,
                    GateAnswer::Choice {
                        id: choice.id.clone(),
                        note: note.clone(),
                    },
                )
            })
            .collect()
    }
}

fn route(view: &View, path: &NodePath, answer: &GateAnswer) -> Option<(Effect, String)> {
    let chart = view.chart.as_ref()?;
    let (owner, gate) = chart.resolve(path)?;
    let (frame, diagram) = chart.scope(&owner);
    let id = path.id()?;
    let call = gate
        .invocations
        .iter()
        .find(|c| c.id == id && c.src == "bruk.gate" && owner.child(id) == *path)?;
    let (choice, note) = match answer {
        GateAnswer::Approve { note } => ("approve", note),
        GateAnswer::RequestChanges { note } => ("request_changes", note),
        GateAnswer::Choice { id, note } => (id.as_str(), note),
    };
    let note = note.as_deref().unwrap_or_default();
    let output =
        json!({"choice":choice,"note":note,"output":note,"exit_code":0,"status":"completed"});
    let scope = json!({"event":{"output":output},"steps":{(id):output}});
    for edge in gate
        .edges
        .iter()
        .filter(|e| e.trigger == "onDone" && e.invoke_id.as_deref() == Some(id))
    {
        let follows = if let Some((field, limit)) = &edge.counter {
            view.facts
                .route
                .frames
                .iter()
                .find(|f| f.path == frame)?
                .counters
                .get(field)?
                < limit
        } else if edge.guard_type.as_deref() == Some("bruk.when") {
            Expression::parse(edge.guard.as_deref()?)
                .ok()?
                .known_boolean(&scope)?
        } else if edge.guard.is_none() && edge.guard_type.is_none() {
            true
        } else {
            return None;
        };
        if !follows {
            continue;
        }
        let target = destination(diagram, edge)?;
        if gate.path == target.path {
            if !edge.reenter {
                return None;
            }
            return Some((
                Effect::Repeat,
                edge.note
                    .clone()
                    .unwrap_or_else(|| "The workflow asks for this decision again.".into()),
            ));
        }
        let words = target
            .story
            .next
            .as_ref()
            .map_or_else(|| format!("“{}”", target.title), |s| s.clone());
        if frame.is_empty()
            && let Some(end) = terminal(diagram, target)
        {
            let text = if fails(target) || target.kind == "Final" {
                format!("The run {end}.")
            } else {
                format!("Next step · {words}. The run then {end}.")
            };
            return Some((Effect::End, text));
        }
        let revision = matches!(answer, GateAnswer::RequestChanges { .. })
            && target.invocations.iter().any(|c| {
                c.src == "bruk.agent"
                    && (call.revise.as_ref() == Some(&c.id)
                        || next(target).is_some_and(|e| {
                            e.targets.as_slice() == std::slice::from_ref(&gate.path)
                        }))
            });
        if revision {
            return Some((
                Effect::Revise,
                format!(
                    "The workflow goes back to “{}” for another revision.",
                    target.title
                ),
            ));
        }
        let text = format!("Next step · {words}.");
        return Some((Effect::Continue, text));
    }
    None
}

fn destination<'a>(d: &'a Diagram, e: &Edge) -> Option<&'a Card> {
    let [path] = e.targets.as_slice() else {
        return None;
    };
    d.cards.iter().find(|c| &c.path == path)
}

fn next(card: &Card) -> Option<&Edge> {
    let [edge] = card.edges.as_slice() else {
        return None;
    };
    (edge.guard.is_none()
        && edge.guard_type.is_none()
        && matches!(edge.trigger.as_str(), "always" | "onDone"))
    .then_some(edge)
}
fn fails(card: &Card) -> bool {
    card.invocations.iter().any(|c| c.src == "bruk.fail")
}
fn terminal<'a>(scope: &'a Diagram, mut card: &'a Card) -> Option<&'static str> {
    for _ in 0..scope.cards.len() {
        if fails(card) && !card.edges.iter().any(|e| e.trigger == "onError") {
            return Some("ends in failure");
        }
        if card.kind == "Final" && card.path.ids().len() == 1 {
            return Some("ends");
        }
        if card.kind != "State"
            || card
                .invocations
                .iter()
                .any(|c| matches!(c.src.as_str(), "bruk.gate" | "bruk.agent"))
        {
            return None;
        }
        card = next(card).and_then(|e| destination(scope, e))?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RunStepDetail,
        catalog::{Catalog, builtins},
        registry::Registry,
        route::Frame,
    };
    fn gate(name: &str, path: &str) -> View {
        let catalog = Catalog::load(None, &builtins(), &[], Registry::default());
        let diagram = if name == "review-and-open-pr" {
            let doc = crate::chart::Document::parse(include_str!(
                "../../builtins/charts/review-and-open-pr.yaml"
            ))
            .unwrap();
            Diagram::build(
                &doc,
                &crate::projection::Projection::build(&doc, &catalog.registry),
            )
        } else {
            Diagram::frozen(
                &catalog.freeze(&format!("builtin/{name}")).unwrap(),
                &catalog.registry,
            )
            .unwrap()
        };
        View {
            chart: Some(diagram),
            steps: vec![RunStepDetail {
                node_path: path.parse().unwrap(),
                status: Status::NeedsApproval,
                ..Default::default()
            }],
            ..Default::default()
        }
    }
    #[test]
    fn fixed_rounds_and_unknown_counters_follow_the_actual_frozen_route() {
        let mut r = gate("fix-issue", "review/review_gate");
        let decisions = options(&r, 0, "");
        assert!(
            decisions[0].explanation.contains("pull request"),
            "{decisions:?}"
        );
        assert_eq!(decisions[1].effect, Effect::Unknown);
        r.facts.route.frames.push(Frame {
            path: NodePath::new(),
            invocation: None,
            active: vec![],
            counters: BTreeMap::from([("round".into(), 2)]),
        });
        let answer = &options(&r, 0, "cover rollback")[1];
        assert_eq!(answer.label, "Ask for changes");
        assert!(answer.explanation.contains("Polish for review"));
        assert_eq!(
            answer.answer,
            GateAnswer::RequestChanges {
                note: Some("cover rollback".into())
            }
        );
        r.facts.route.frames[0].counters.insert("round".into(), 3);
        let answer = &options(&r, 0, "")[1];
        assert_eq!(answer.label, "Decline and end run");
        assert_eq!(
            answer.explanation,
            "Next step · post the last review note on the issue. The run then ends in failure."
        );
        assert_eq!(answer.answer, GateAnswer::RequestChanges { note: None });
    }
    #[test]
    fn an_internal_transition_does_not_promise_a_repeat() {
        let mut r = gate("fix-issue", "review/review_gate");
        let card = r
            .chart
            .as_mut()
            .unwrap()
            .cards
            .iter_mut()
            .find(|c| c.path.to_string() == "review")
            .unwrap();
        card.edges[0].targets = vec![card.path.clone()];
        assert_eq!(options(&r, 0, "")[0].effect, Effect::Unknown);
    }

    #[test]
    fn both_publication_reviews_explain_where_approval_leads() {
        let mut r = gate("review-and-open-pr", "review/review_gate");
        let catalog = crate::BrukCatalog::load_for_project(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        );
        let chart = Diagram::frozen(
            &catalog.charts.freeze("project/implement-feature").unwrap(),
            &catalog.charts.registry,
        )
        .unwrap();
        for major in [false, true] {
            if major {
                r.chart = Some(chart.clone());
                r.steps[0].node_path = "approve_major/approve_major".parse().unwrap();
            }
            let decisions = options(&r, 0, "Ready");
            assert_eq!(decisions[1].effect, Effect::End);
            assert!(
                decisions[0].explanation.contains("pull request"),
                "{decisions:?}"
            );
            assert_eq!(
                decisions[0].answer,
                GateAnswer::Approve {
                    note: Some("Ready".into())
                }
            );
        }
    }

    #[test]
    fn local_choices_use_ids_and_empty_reasons_repeat_the_request() {
        let mut r = gate(
            "local-feature",
            "implementation_review/implementation_review",
        );
        r.steps[0].gate_choices = [
            ("approve", "Approve implementation"),
            ("targeted", "Targeted edit"),
            ("back_to_red", "Back to RED"),
        ]
        .map(|(id, label)| factory_types::GateChoice {
            id: id.into(),
            label: label.into(),
            files: vec![],
        })
        .into();
        let decisions = options(&r, 0, "  ");
        assert_eq!(decisions.len(), 3);
        assert!(
            decisions
                .iter()
                .all(|d| matches!(d.answer, GateAnswer::Choice { .. }))
        );
        assert_eq!(decisions[1].effect, Effect::Continue);
        assert_eq!(decisions[2].effect, Effect::Repeat);
        let redo = &options(&r, 0, "Missing test")[2];
        assert_eq!(redo.effect, Effect::Continue);
        assert!(redo.explanation.contains("failing tests"));
        assert_eq!(
            redo.answer,
            GateAnswer::Choice {
                id: "back_to_red".into(),
                note: Some("Missing test".into())
            }
        );
    }
}

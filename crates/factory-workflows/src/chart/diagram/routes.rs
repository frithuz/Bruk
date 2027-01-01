//! Literal descriptions take precedence over a deliberately small vocabulary.
//! A label describes an alternative. It must never drive a gate decision.
use super::Edge;
use crate::{
    chart::Document,
    expressions::Expression,
    projection::{Projection, Transition},
    registry::helpers::AttemptsLeft,
};
use serde_json::Value;

impl Edge {
    pub fn route_words(&self) -> Option<&str> {
        self.note
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self.condition.as_deref())
    }
}

pub(super) fn condition(
    edge: &Transition,
    invoke: Option<&Value>,
    projection: &Projection,
    doc: &Document,
) -> Option<String> {
    let Some(guard) = edge.guard.as_ref() else {
        return matches!(edge.trigger.as_str(), "onError" | "onTimeout")
            .then(|| "It can’t finish".into());
    };
    if AttemptsLeft::parse(guard).is_ok() {
        return Some(format!("Up to {} times", guard["params"]["limit"]));
    }
    let fallback = || Some("Depending on the result".to_owned());
    if edge.trigger != "onDone" || guard["type"] != "bruk.when" {
        return fallback();
    }
    let Some(invoke) = invoke else {
        return fallback();
    };
    let Some(test) = guard["params"]["expr"]
        .as_str()
        .and_then(|s| Expression::parse(s).ok())
    else {
        return fallback();
    };
    let Some((field, value)) = test.result_equality(edge.invoke_id.as_deref()?) else {
        return fallback();
    };
    match (invoke["src"].as_str(), field) {
        (Some("bruk.shell"), "exit_code") if value.as_i64() == Some(0) => Some("It passes".into()),
        (Some("bruk.gate"), "choice") if value.is_string() => {
            if let Some(choices) = invoke["input"]["choices"]
                .as_array()
                .filter(|c| !c.is_empty())
            {
                return choices
                    .iter()
                    .find(|c| c["id"] == *value)
                    .and_then(|c| c["label"].as_str())
                    .map(|name| format!("You choose {name}"))
                    .or_else(fallback);
            }
            match value.as_str() {
                Some("approve") => Some("You approve".into()),
                Some("request_changes") => {
                    // Only a direct edit and unconditional return to review
                    // establish a revision here. More complex routes need the
                    // actual run's counters and recorded decisions.
                    let revises = matches!(edge.to.as_slice(), [target] if
                        projection.state(target).and_then(|state| doc.machine().pointer(&state.pointer))
                            .is_some_and(|s| s["invoke"]["src"] == "bruk.agent")
                        && projection.transitions.iter().find(|back| &back.from == target && back.trigger == "onDone")
                            .is_some_and(|back| back.guard.is_none()
                            && back.to.as_slice() == std::slice::from_ref(&edge.from)));
                    Some(
                        if revises {
                            "You ask for changes"
                        } else {
                            "You decline"
                        }
                        .into(),
                    )
                }
                _ => fallback(),
            }
        }
        _ => fallback(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chart::diagram::Diagram, registry::Registry};
    use serde_json::json;

    fn route(src: &str, guard: Value, choices: Value, target: &str, note: Option<&str>) -> Edge {
        let mut transition = json!({"guard":guard,"target":target});
        if let Some(words) = note {
            transition["description"] = json!(words);
        }
        let raw = json!({
            "id":"demo","initial":"run","states":{
                "run":{"invoke":{"src":src,"id":"job","input":{"choices":choices},"onDone":transition}},
                "edit":{"invoke":{"src":"bruk.agent","id":"change","onDone":{"target":"run"}}},
                "done":{"type":"final"}
            }
        });
        let doc = Document::parse(&raw.to_string()).unwrap();
        let diagram = Diagram::build(&doc, &Projection::build(&doc, &Registry::default()));
        diagram.cards[1].edges[0].clone()
    }

    fn when(s: &str) -> Value {
        json!({"type":"bruk.when","params":{"expr":s}})
    }

    #[test]
    fn recognizes_only_an_isolated_result_for_the_right_operation() {
        for (src, expr, expected) in [
            ("bruk.shell", "event.output.exit_code == 0", "It passes"),
            ("bruk.shell", "0 == steps.job.exit_code", "It passes"),
            (
                "bruk.shell",
                "steps.other.exit_code == 0",
                "Depending on the result",
            ),
            (
                "bruk.shell",
                "event.output.exit_code == 0 && context.pass",
                "Depending on the result",
            ),
            (
                "bruk.shell",
                "event.output.other_exit_code == 0",
                "Depending on the result",
            ),
            (
                "bruk.gate",
                "event.output.exit_code == 0",
                "Depending on the result",
            ),
            (
                "bruk.gate",
                "event.output.choice == 'approve'",
                "You approve",
            ),
            (
                "bruk.gate",
                "event.output.choice == 'request_changes'",
                "You decline",
            ),
        ] {
            let edge = route(src, when(expr), json!([]), "done", None);
            assert_eq!(edge.route_words(), Some(expected), "{expr}");
            assert_eq!(edge.guard.as_deref(), Some(expr));
            let annotated = route(src, when(expr), json!([]), "done", Some("Authored note"));
            assert_eq!(annotated.route_words(), Some("Authored note"));
            assert_eq!(annotated.guard, edge.guard);
        }
    }

    #[test]
    fn distinguishes_choices_revisions_limits_and_operation_errors() {
        let choices = json!([{"id":"edit","label":"Edit again"}]);
        assert_eq!(
            route(
                "bruk.gate",
                when("event.output.choice == 'edit'"),
                choices,
                "edit",
                None
            )
            .route_words(),
            Some("You choose Edit again")
        );
        assert_eq!(
            route(
                "bruk.gate",
                when("event.output.choice == 'request_changes'"),
                json!([]),
                "edit",
                None
            )
            .route_words(),
            Some("You ask for changes")
        );
        let guard = json!({"type":"bruk.attempts_left","params":{"field":"round","limit":3}});
        assert_eq!(
            route("bruk.agent", guard, json!([]), "edit", None).route_words(),
            Some("Up to 3 times")
        );
        for trigger in ["onError", "timeout: 10s, onTimeout"] {
            let doc = Document::parse(&format!("id: a\ninitial: b\nstates:\n  b:\n    invoke: {{id: job, src: bruk.shell, {trigger}: {{target: b}}}}")).unwrap();
            let diagram = Diagram::build(&doc, &Projection::build(&doc, &Registry::default()));
            assert_eq!(
                diagram.cards[1].edges[0].route_words(),
                Some("It can’t finish")
            );
        }
    }
}

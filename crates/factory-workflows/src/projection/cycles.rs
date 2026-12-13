//! Follow only mandatory automatic steps. A guard, work result, external
//! event or actual delay ends the proof. The runtime still bounds each turn.

use super::{Projection, State, StateKind, Transition};
use crate::{NodePath, chart::Document};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Vertex {
    state: NodePath,
    // A raised event delivered in an already active state may raise another
    // event without exiting, entering or scheduling new work.
    event: Option<String>,
}

impl Vertex {
    fn entry(path: &NodePath) -> Self {
        Self {
            state: path.clone(),
            event: None,
        }
    }
}

fn raised(actions: &Value) -> Option<String> {
    let list = actions
        .as_array()
        .map_or(std::slice::from_ref(actions), Vec::as_slice);
    let action = list.iter().find(|item| item["type"] == "@xstate.raise")?;
    if action["delay"].as_f64().is_some_and(|ms| ms > 0.) {
        return None;
    }
    Some(format!("on/{}", action["event"]["type"].as_str()?))
}

fn zero_delay(chart: &Value, name: &str) -> bool {
    let spec = &chart["delays"][name];
    let duration = spec.get("duration").unwrap_or(spec);
    if let Some(ms) = duration.as_f64() {
        return ms == 0.;
    }
    let text = duration.as_str().unwrap_or(name).trim();
    // Durations have already passed MachineJSON validation. Do not
    // mistake a named, dynamically resolved delay for a literal.
    text.contains('0') && text.bytes().all(|b| b"0.mMsShHPpTtDd".contains(&b))
}

impl Projection {
    pub(super) fn check_cycles(&mut self, doc: &Document) {
        let chart = doc.machine();
        let mut edges = BTreeMap::<Vertex, Vertex>::new();
        let mut first = BTreeMap::new();
        for edge in &self.transitions {
            if edge.invoke_id.is_none() {
                first
                    .entry((&edge.from, edge.trigger.as_str()))
                    .or_insert(edge);
            }
        }
        let follow = |edge: &Transition| -> Option<Vertex> {
            if edge.guard.is_some() || edge.to.len() > 1 {
                return None;
            }
            let raw = chart.pointer(&edge.pointer)?;
            let to = edge.to.first().unwrap_or(&edge.from);
            let reenters = to != &edge.from || raw["reenter"] == true;
            let event = raised(&raw["actions"]);
            if !reenters && event.is_none() && edge.trigger != "always" {
                return None;
            }
            Some(Vertex {
                state: to.clone(),
                event,
            })
        };
        for ((path, trigger), edge) in &first {
            if trigger.starts_with("on/")
                && let Some(to) = follow(edge)
            {
                edges.insert(
                    Vertex {
                        state: (*path).clone(),
                        event: Some((*trigger).into()),
                    },
                    to,
                );
            }
        }

        for state in &self.states {
            let path = &state.path;
            let Some(node) = chart.pointer(&state.pointer) else {
                continue;
            };
            let first_edge = |trigger| first.get(&(path, trigger)).copied();
            let next = if let Some(edge) = first_edge("always").or_else(|| first_edge("choice")) {
                follow(edge)
            } else if let Some(initial) = &state.initial {
                Some(Vertex::entry(initial))
            } else if state.kind == StateKind::Final {
                let mut parent = path.clone();
                parent.pop();
                first
                    .get(&(&parent, "onDone"))
                    .and_then(|edge| follow(edge))
            } else if state.kind == StateKind::Parallel && self.immediately_complete(state) {
                first_edge("onDone").and_then(follow)
            } else if let Some(trigger) = raised(&node["entry"]) {
                Some(Vertex {
                    state: path.clone(),
                    event: Some(trigger),
                })
            } else {
                node["after"].as_object().and_then(|timers| {
                    timers
                        .keys()
                        .find(|name| zero_delay(chart, name))
                        .and_then(|name| first.get(&(path, &*format!("after/{name}"))).copied())
                        .and_then(follow)
                })
            };
            if let Some(next) = next {
                edges.insert(Vertex::entry(path), next);
            }
        }

        // Outdegree at most one. Walk each vertex once, without recursing
        // through potentially large author-defined chains.
        let mut seen = BTreeSet::new();
        for mut at in edges.keys() {
            let mut chain = Vec::new();
            while seen.insert(at) {
                chain.push(at);
                let Some(next) = edges.get(at) else { break };
                at = next;
                if seen.contains(at)
                    && let Some(start) = chain.iter().position(|v| *v == at)
                {
                    let states = chain[start..]
                        .iter()
                        .chain([&at])
                        .map(|v| {
                            if v.state.is_empty() {
                                doc.id().to_owned()
                            } else {
                                v.state.to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" → ");
                    if let Some(state) = self.state(&at.state) {
                        self.errors.push(doc.diagnostic(&state.pointer,format!(
                            "Automatic cycle never yields: {states}. Add a guard, wait or invocation."
                        )));
                    }
                    break;
                }
            }
        }
    }

    fn immediately_complete(&self, state: &State) -> bool {
        let mut children = self.children(&state.path).peekable();
        children.peek().is_some()
            && children.all(|child| {
                child.kind == StateKind::Final
                    || child
                        .initial
                        .as_ref()
                        .and_then(|p| self.state(p))
                        .is_some_and(|s| s.kind == StateKind::Final)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        machine::{Event, Machine, Status},
        registry::Registry,
    };
    use serde_json::json;

    fn machine(body: &str) -> Result<Machine, String> {
        let doc = Document::parse(&format!("id: flow\ninitial: spin\n{body}"))
            .map_err(|e| e.to_string())?;
        Registry::default().compile(&doc).map_err(|e| e.to_string())
    }

    #[test]
    fn unconditional_automatic_cycles_are_invalid_even_via_entry_or_completion() {
        for states in [
            "spin: {always: {target: spin}}",
            "spin: {always: {target: next}}, next: {always: {target: spin}}",
            "spin: {initial: finished, states: {finished: {type: final}}, onDone: {target: next}}, next: {always: {target: spin}}",
            "spin: {after: {0ms: {target: spin, reenter: true}}}",
            "spin: {entry: [{type: '@xstate.raise', event: {type: again}}], on: {again: {target: spin, reenter: true}}}",
            "spin: {on: {a: {actions: [{type: '@xstate.raise', event: {type: b}}]}, b: {actions: [{type: '@xstate.raise', event: {type: a}}]}}}",
        ] {
            let error = machine(&format!("states: {{{states}}}")).err().unwrap();
            assert!(
                error.contains("Automatic cycle") && error.contains("spin"),
                "{states}: {error}"
            );
        }
    }

    #[test]
    fn guards_are_runtime_bounded_and_name_the_affected_paths() {
        let doc = r#"
options: {maxIterations: 8}
context: {again: true}
states:
  spin:
    initial: check
    states:
      check:
        always:
          - guard: {type: bruk.when, params: {expr: context.again == true}}
            target: repeat
          - target: work
      repeat: {always: {target: check}}
      work: {invoke: {id: approval, src: bruk.gate}}
"#;
        let error = machine(doc)
            .unwrap()
            .start("r", json!({}), 0)
            .err()
            .unwrap();
        assert!(
            error.contains("budget")
                && error.contains("spin/check")
                && error.contains("spin/repeat"),
            "{error}"
        );
        let subsequent = doc.replace("initial: check", "initial: ready").replace("      check:", "      ready: {invoke: {id: start_gate, src: bruk.gate, onDone: {target: check}}}\n      check:");
        let mut run = machine(&subsequent)
            .unwrap()
            .start("r", json!({}), 0)
            .unwrap();
        let job = run.pending()[0].id.clone();
        run.apply(Event::Completed(job, json!({}))).unwrap();
        assert_eq!(run.status(), Status::Error);
        assert!(run.pending().is_empty());
        assert!(run.error().unwrap().to_string().contains("spin/check"));
    }

    #[test]
    fn zero_delay_data_dependent_reentry_is_bounded_per_turn() {
        let source = r#"
context: {again: true}
states:
  spin:
    after:
      0ms:
        guard: {type: bruk.when, params: {expr: context.again == true}}
        target: spin
        reenter: true
"#;
        let mut run = machine(source).unwrap().start("r", json!({}), 0).unwrap();
        run.apply(Event::Time(0)).unwrap();
        let error = run.error().unwrap().to_string();
        assert!(
            error.contains("budget") && error.contains("spin"),
            "{error}"
        );
        assert!(run.pending().is_empty());
    }

    #[test]
    fn bounded_retries_and_unbounded_yielding_visits_survive_restore_and_stop() {
        let source = r#"
context: {attempt: 0}
states:
  spin:
    entry: [{type: bruk.increment, params: {field: attempt}}]
    always:
      - guard: {type: bruk.attempts_left, params: {field: attempt, limit: 3}}
        target: spin
        reenter: true
      - target: approval
  approval:
    invoke:
      id: answer
      src: bruk.gate
      onDone: {target: pause}
  pause:
    after: {1ms: {target: approval}}
"#;
        let machine = machine(source).unwrap();
        let mut run = machine.start("r", json!({}), 0).unwrap();
        assert_eq!(run.context()["context"]["attempt"], 3);
        for tick in 1..=1030 {
            let job = run.pending()[0].id.clone();
            run.apply(Event::Completed(job, json!({"choice":"revise"})))
                .unwrap();
            assert_eq!(run.next_deadline(), Some(tick));
            if tick == 41 {
                let saved = run.checkpoint();
                run = machine.restore(&saved).unwrap();
                assert_eq!(run.checkpoint(), saved);
            }
            run.apply(Event::Time(tick)).unwrap();
        }
        run.stop().unwrap();
        assert!(run.pending().is_empty());
        assert_eq!(run.status(), Status::Stopped);
    }
}

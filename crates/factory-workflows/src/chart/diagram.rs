//! A finite rendering of the containment tree. Edges point to cards by
//! qualified path. Following an edge never expands or duplicates a state.

use crate::{
    NodePath,
    projection::{Projection, StateKind},
    registry::{Kind, sites},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::Document;

mod frozen;
mod routes;
pub use frozen::qualify;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Diagram {
    pub cards: Vec<Card>,
    /// Display only the kind and field of a counter operation. Never
    /// retain an expression, input, or assigned value for the map.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counters: Vec<CounterChange>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub calls: BTreeMap<NodePath, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub definitions: BTreeMap<String, Diagram>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    #[serde(default, skip_serializing_if = "Story::is_empty")]
    pub story: Story,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub path: NodePath,
    pub title: String,
    pub kind: String,
    pub entry: bool,
    pub lane: bool,
    pub invocations: Vec<Call>,
    pub edges: Vec<Edge>,
}

/// Optional, literal words from the workflow at launch. Old diagrams have none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Story {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

impl Story {
    fn is_empty(&self) -> bool {
        self.doing.is_none() && self.done.is_none() && self.next.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_kind: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conversation: bool,
    /// Only a literal agent id is a known future assignment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revise: Option<String>,
    pub id: String,
    pub src: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reenter: bool,
    /// A note is display text, never evidence that this route was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counter: Option<(String, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_type: Option<String>,
    pub trigger: String,
    pub invoke_id: Option<String>,
    pub guard: Option<String>,
    pub targets: Vec<NodePath>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterChange {
    pub state: NodePath,
    pub on: CounterEvent,
    pub field: String,
    pub reset: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CounterEvent {
    Entry,
    Exit,
    Transition(usize),
}

impl Diagram {
    pub fn build(doc: &Document, projection: &Projection) -> Self {
        let mut calls = BTreeMap::<_, Vec<Call>>::new();
        let declarations = sites(doc.machine());
        let mut invocations = BTreeMap::new();
        for site in declarations.iter().filter(|site| site.kind == Kind::Invoke) {
            if let Some(id) = site.value["id"].as_str() {
                invocations.insert((&site.state, id), site.value);
            }
            calls.entry(site.state.clone()).or_default().push(Call {
                step_kind: None,
                conversation: site.value["src"] == "bruk.agent"
                    && site.value["input"]["conversation"] == true,
                agent: site.value["input"]["agent"]
                    .as_str()
                    .filter(|id| {
                        site.value["src"] == "bruk.agent"
                            && !id.is_empty()
                            && !id.contains(['$', '{'])
                    })
                    .map(str::to_owned),
                revise: site.value["input"]["revise"].as_str().map(str::to_owned),
                id: site.value["id"].as_str().unwrap_or("?").into(),
                src: site.value["src"].as_str().unwrap_or("?").into(),
            });
        }
        let mut routes = BTreeMap::<_, Vec<Edge>>::new();
        for (index, edge) in projection.transitions.iter().enumerate() {
            let guard = edge.guard.as_ref().map(|g| {
                g["params"]["expr"]
                    .as_str()
                    .or_else(|| g["type"].as_str())
                    .unwrap_or("?")
                    .into()
            });
            let invoke = edge
                .invoke_id
                .as_deref()
                .and_then(|id| invocations.get(&(&edge.from, id)).copied());
            routes.entry(&edge.from).or_default().push(Edge {
                reenter: doc
                    .machine()
                    .pointer(&edge.pointer)
                    .is_some_and(|e| e["reenter"] == true),
                index: Some(index),
                counter: edge
                    .guard
                    .as_ref()
                    .filter(|g| g["type"] == "bruk.attempts_left")
                    .and_then(|g| {
                        Some((
                            g["params"]["field"].as_str()?.to_owned(),
                            u32::try_from(g["params"]["limit"].as_u64()?).ok()?,
                        ))
                    }),
                join: edge.join.as_ref().map(|(_, policy)| policy.clone()),
                guard_type: edge
                    .guard
                    .as_ref()
                    .and_then(|g| g["type"].as_str())
                    .map(str::to_owned),
                note: doc.description(&edge.pointer).map(|(s, _)| s.to_owned()),
                condition: routes::condition(edge, invoke, projection, doc),
                trigger: edge.trigger.clone(),
                invoke_id: edge.invoke_id.clone(),
                guard,
                targets: edge.to.clone(),
            });
        }
        let cards = projection
            .states
            .iter()
            .map(|state| {
                let path = state.path.clone();
                let mut parent = path.clone();
                let enclosing = parent.pop().and_then(|_| projection.state(&parent));
                let title = doc
                    .machine()
                    .pointer(&state.pointer)
                    .and_then(|node| node["meta"]["bruk"]["name"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| path.id())
                    .unwrap_or(&doc.metadata().name);
                let kind = match state.kind {
                    StateKind::Atomic => "State",
                    StateKind::Compound => "Group",
                    StateKind::Parallel => "Parallel",
                    StateKind::Choice => "Choice",
                    StateKind::History => "History",
                    StateKind::Final => "Final",
                };
                Card {
                    part: doc.part(&state.path).map(str::to_owned),
                    story: doc
                        .authored()
                        .pointer(&format!("{}/meta/bruk/story", state.pointer))
                        .and_then(|raw| Story::deserialize(raw).ok())
                        .unwrap_or_default(),
                    description: doc
                        .description(&state.pointer)
                        .map(|(text, _)| text.to_owned()),
                    title: title.into(),
                    kind: kind.into(),
                    entry: enclosing.and_then(|p| p.initial.as_ref()) == Some(&path),
                    lane: enclosing.is_some_and(|p| p.kind == StateKind::Parallel),
                    edges: routes.remove(&path).unwrap_or_default(),
                    invocations: calls.remove(&path).unwrap_or_default(),
                    path,
                }
            })
            .collect();
        let counters = declarations
            .iter()
            .filter(|site| site.kind == Kind::Action)
            .filter_map(|site| {
                let reset = match site.value["type"].as_str()? {
                    "bruk.increment" => false,
                    "bruk.reset" => true,
                    _ => return None,
                };
                let pointer = &projection.state(&site.state)?.pointer;
                let on = match site.pointer.strip_prefix(pointer)?.split('/').nth(1)? {
                    "entry" => CounterEvent::Entry,
                    "exit" => CounterEvent::Exit,
                    _ => CounterEvent::Transition(projection.transitions.iter().position(|e| {
                        site.pointer
                            .strip_prefix(&e.pointer)
                            .is_some_and(|rest| rest.starts_with("/actions"))
                    })?),
                };
                Some(CounterChange {
                    state: site.state.clone(),
                    on,
                    field: site.value["params"]["field"].as_str()?.to_owned(),
                    reset,
                })
            })
            .collect();
        Self {
            cards,
            counters,
            ..Default::default()
        }
    }

    /// First mention determines the order, even across retries or a return
    /// to an earlier part. Ungrouped work has its own unnamed part.
    pub fn parts(&self) -> Vec<Option<&str>> {
        let mut parts = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for card in &self.cards {
            if (card.part.is_some() || !card.invocations.is_empty())
                && seen.insert(card.part.as_deref())
            {
                parts.push(card.part.as_deref());
            }
        }
        parts
    }

    /// Look up a visit by path, never by the composite's reusable name.
    pub fn part_for(&self, path: &NodePath) -> Option<&str> {
        let owner = self.owners([path]).pop()?;
        self.cards
            .iter()
            .find(|card| card.path == owner)?
            .part
            .as_deref()
    }

    /// Associate a run row with the nearest visible invocation. The row
    /// itself retains its full path into a composite, and two calls of the
    /// same composite still appear under two distinct cards.
    pub fn owners<'a>(&self, paths: impl IntoIterator<Item = &'a NodePath>) -> Vec<NodePath> {
        let calls = self
            .cards
            .iter()
            .flat_map(|card| {
                card.invocations
                    .iter()
                    .map(move |call| (card.path.child(&call.id), &card.path))
            })
            .collect::<BTreeMap<_, _>>();
        paths
            .into_iter()
            .map(|path| {
                let mut p = path.clone();
                loop {
                    if let Some(owner) = calls.get(&p) {
                        return (*owner).clone();
                    }
                    if p.pop().is_none() {
                        return NodePath::new();
                    }
                }
            })
            .collect()
    }

    pub fn relative(&self, current: &NodePath, delta: isize) -> Option<&NodePath> {
        let index = self.cards.iter().position(|card| &card.path == current)?;
        Some(&self.cards[index.saturating_add_signed(delta).min(self.cards.len() - 1)].path)
    }

    /// Move a card and its contained cards together on the canvas. This
    /// changes only the view, leaving authored order and guard priority alone.
    pub fn move_card(&mut self, path: &NodePath, up: bool) {
        let mut parent = path.clone();
        if parent.pop().is_none() {
            return;
        }
        let slots = self
            .cards
            .iter()
            .enumerate()
            .filter(|(_, card)| {
                card.path.ids().len() == path.ids().len() && card.path.is_within(&parent)
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let Some(index) = slots.iter().position(|i| &self.cards[*i].path == path) else {
            return;
        };
        let first = if up {
            let Some(i) = index.checked_sub(1) else {
                return;
            };
            i
        } else {
            index
        };
        let Some(&middle) = slots.get(first + 1) else {
            return;
        };
        let start = slots[first];
        let end = self.cards[middle + 1..]
            .iter()
            .position(|c| !c.path.is_within(&self.cards[middle].path))
            .map_or(self.cards.len(), |offset| middle + 1 + offset);
        self.cards[start..end].rotate_left(middle - start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Registry;
    use serde_json::json;

    fn draw(raw: &str) -> Diagram {
        let doc = Document::parse(raw).unwrap();
        Diagram::build(&doc, &Projection::build(&doc, &Registry::default()))
    }

    #[test]
    fn a_cycle_and_two_incoming_edges_have_one_card_per_state() {
        let doc = Document::parse(
            r#"
id: demo
initial: decide
states:
  decide:
    always:
      - {guard: {type: bruk.when, params: {expr: 'context.skip == true'}}, target: done}
      - {target: nested}
  nested:
    initial: check
    states:
      check:
        on:
          retry: {target: check}
          again: {target: '#demo.decide'}
          finish: {target: '#demo.done'}
  done: {type: final}
"#,
        )
        .unwrap();
        let mut diagram = Diagram::build(&doc, &Projection::build(&doc, &Registry::default()));
        let original = diagram.clone();
        let decide = NodePath::new().child("decide");
        let check = NodePath::new().child("nested").child("check");
        let done = NodePath::new().child("done");
        assert_eq!(diagram.cards.len(), 5);
        assert_eq!(
            diagram.cards[1].edges[0].guard.as_deref(),
            Some("context.skip == true")
        );
        assert_eq!(diagram.cards[3].path, check);
        assert_eq!(
            diagram.cards[3].edges[0].targets,
            std::slice::from_ref(&check)
        );
        assert_eq!(
            diagram.cards[3].edges[1].targets,
            std::slice::from_ref(&decide)
        );
        assert_eq!(
            diagram
                .cards
                .iter()
                .flat_map(|c| &c.edges)
                .filter(|e| e.targets.contains(&done))
                .count(),
            2
        );
        diagram.move_card(&decide, false);
        assert_eq!(diagram.cards[2].path, check);
        assert_eq!(diagram.cards[3], original.cards[1]);
        assert_eq!(diagram.relative(&check, 1), Some(&decide));
        assert_eq!(draw(doc.source()), original);
        assert_eq!(
            serde_json::from_value::<Diagram>(json!(diagram)).unwrap(),
            diagram
        );
    }

    #[test]
    fn identical_child_names_in_many_lanes_are_independently_addressable() {
        let long = "Review ".repeat(40);
        let mut machine = json!({"id":"all","type":"parallel","states":{}});
        for i in 0..128 {
            machine["states"][format!("lane_{i}")] = json!({
                "initial":"review",
                "states":{"review":{"meta":{"bruk":{"name":long}},"invoke":{"id":format!("call_{i}"),"src":"bruk.gate","input":{"prompt":"Continue?"}}}}
            });
        }
        let diagram = draw(&machine.to_string());
        assert_eq!(diagram.cards.len(), 257);
        let mut current = NodePath::new();
        for index in 0..128 {
            let lane = diagram.relative(&current, 1).unwrap();
            assert_eq!(lane.id().unwrap(), format!("lane_{index}"));
            current = diagram.relative(lane, 1).unwrap().clone();
            let card = &diagram.cards[2 * index + 2];
            assert_eq!(card.path.to_string(), format!("lane_{index}/review"));
            assert_eq!(card.title, long);
            assert!(card.entry);
            assert!(diagram.cards[2 * index + 1].lane);
        }
    }

    #[test]
    fn parts_are_inherited_ordered_and_scoped_to_the_call() {
        let yaml = r#"
id: parts
initial: outer
states:
  outer:
    meta: {bruk: {part: Build}}
    initial: one
    states:
      one:
        invoke: {id: first, src: composite/work}
      two:
        meta: {bruk: {part: Review}}
        invoke: {id: second, src: composite/work}
  back:
    meta: {bruk: {part: Build}}
    invoke: {id: third, src: composite/work}
  last:
    meta: {bruk: {name: Publish}}
    invoke: {id: fourth, src: bruk.shell, input: {command: test}}
"#;
        let doc = Document::parse(yaml).unwrap();
        let projection = Projection::build(&doc, &Registry::default());
        assert!(
            projection
                .warnings
                .iter()
                .any(|w| w.message == "Publish has no part")
        );
        let diagram = Diagram::build(&doc, &projection);
        assert_eq!(diagram.parts(), [Some("Build"), Some("Review"), None]);
        for (path, part) in [
            ("outer/one/first/test/do", Some("Build")),
            ("outer/two/second/test/do", Some("Review")),
            ("back/third/test/do", Some("Build")),
            ("last/fourth", None),
        ] {
            assert_eq!(diagram.part_for(&path.parse().unwrap()), part);
        }
        let plain = yaml
            .replace("    meta: {bruk: {part: Build}}\n", "")
            .replace("        meta: {bruk: {part: Review}}\n", "");
        assert_eq!(doc.digest(), Document::parse(&plain).unwrap().digest());
        assert_eq!(draw(&plain).parts(), [None]);
    }

    #[test]
    fn parts_validate_where_written_and_leave_no_executable_metadata() {
        let plain = "id: test\ninitial: run\nstates:\n  run: {type: final}";
        for part in ["''", "true", &"x".repeat(61), "Ship"] {
            let with = plain.replace(
                "type: final",
                &format!("type: final, meta: {{bruk: {{part: {part}}}}}"),
            );
            if part == "Ship" {
                assert_eq!(
                    Document::parse(&with).unwrap().digest(),
                    Document::parse(plain).unwrap().digest()
                );
            } else {
                let err = Document::parse(&with).unwrap_err();
                assert_eq!(err.line, 4);
                assert_eq!(err.pointer, "/states/run/meta/bruk/part");
            }
        }
    }

    #[test]
    fn repeat_visits_and_composite_children_retain_their_own_callers() {
        let mut diagram = Diagram::default();
        for path in ["first", "second"] {
            diagram.cards.push(
                serde_json::from_value(json!({
                    "path":path,"invocations":[{"id":"call","src":"composite/review"}],
                    "entry":false,"lane":false,"kind":"State","title":"Review","edges":[]
                }))
                .unwrap(),
            );
        }
        let rows: Vec<NodePath> = [
            "first/call/ask/gate",
            "second/call/ask/gate",
            "first/call/ask/gate",
        ]
        .into_iter()
        .map(|s| s.parse().unwrap())
        .collect();
        let owners = diagram.owners(&rows);
        assert_eq!(
            owners.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["first", "second", "first"]
        );
    }
}

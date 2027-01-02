//! What can still happen. This reads a saved configuration and never
//! advances a machine or supplies an imagined result to a guard.
use super::{
    Status, View,
    graph::{Graph, Index, Link},
};
use crate::{
    NodePath,
    chart::diagram::{Edge, qualify},
    expressions::Expression,
    route::Route,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Upcoming {
    pub steps: Vec<Next>,
    pub loops: Vec<Repeat>,
    pub actions: Vec<Action>,
    /// Includes branches through routing states with no visible work.
    pub choices: Vec<Choice>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Next {
    pub path: NodePath,
    pub title: String,
    pub phrase: Option<String>,
    pub src: String,
    pub step_kind: Option<String>,
    pub agent: Option<String>,
    pub conversation: bool,
    /// Every remaining successful route includes this work. A pending
    /// decision can still defer it or end the run before it starts.
    pub required: bool,
    pub conditions: Vec<String>,
    pub lanes: Vec<NodePath>,
    pub after_join: Option<String>,
}

impl Next {
    pub fn conditional(&self) -> bool {
        !self.required || !self.conditions.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub path: NodePath,
    pub pending: bool,
    pub title: String,
    pub condition: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub from: NodePath,
    pub to: NodePath,
    pub target: String,
    pub condition: String,
    pub exits: Vec<i64>,
    pub terminal: bool,
    pub failure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repeat {
    pub from: NodePath,
    pub to: NodePath,
    pub destination: String,
    pub condition: Option<String>,
    pub limit: Option<u32>,
    pub remaining: Option<u32>,
    pub recorded: Option<usize>,
}

fn title(view: &View, path: &NodePath) -> String {
    view.steps
        .iter()
        .rev()
        .find(|s| s.node_path == *path)
        .map(|s| s.title.clone())
        .or_else(|| {
            view.chart
                .as_ref()?
                .resolve(path)
                .map(|(_, c)| c.title.clone())
        })
        .unwrap_or_else(|| path.to_string())
}

impl Upcoming {
    pub fn from_view(view: &View) -> Self {
        let mut result = Self::default();
        if view.execution_state.is_terminal() {
            return result;
        }
        let route = &view.facts.route;
        let mut pending = BTreeSet::new();
        for path in route.requests.values().chain(
            view.steps
                .iter()
                .filter(|s| matches!(s.status, Status::NeedsApproval | Status::WaitingForAnswers))
                .map(|s| &s.node_path),
        ) {
            if !path.is_empty() && pending.insert(path.clone()) {
                result.actions.push(Action {
                    path: path.clone(),
                    pending: true,
                    title: title(view, path),
                    condition: None,
                });
            }
        }
        let Some(chart) = view.chart.as_ref() else {
            return result;
        };
        let mut graph = Graph::new(chart);
        let mut active = Vec::new();
        for frame in &route.frames {
            for state in &frame.active {
                let path = qualify(&frame.path, state);
                if let Some(&i) = graph.states.get(&path) {
                    active.push(i);
                } else {
                    graph.incomplete = true;
                }
            }
        }
        let configuration = active.clone();
        active.retain(|&i| {
            !configuration
                .iter()
                .any(|&j| graph.nodes[j].path.is_within(&graph.nodes[i].path))
        });
        if active.is_empty() {
            return result;
        }
        let mut current = pending.clone();
        for step in &view.steps {
            if matches!(
                step.status,
                Status::Running
                    | Status::Paused
                    | Status::NeedsSignIn
                    | Status::WaitingForAnswers
                    | Status::NeedsApproval
            ) {
                current.insert(step.node_path.clone());
            }
        }
        let root_paths: BTreeSet<_> = active
            .iter()
            .map(|&i| graph.nodes[i].path.clone())
            .collect();
        let reachable = graph.reachable(&active);
        let returns = graph.returns();
        for &(from, to) in &returns {
            if reachable[from] {
                result.loops.push(repeat(&graph, route, &returns, from, to));
            }
        }
        // Prune exhausted branches only at the observed decision. At
        // another state the counter could have been reset or incremented.
        for node in &mut graph.nodes {
            if !root_paths.contains(&qualify(&node.frame, &node.card.path)) {
                continue;
            }
            let mut settled = BTreeSet::new();
            node.links.retain(|link| {
                let Some(edge) = link.via else {
                    return true;
                };
                let group = (&edge.trigger, &edge.invoke_id);
                if settled.contains(&group) {
                    return false;
                }
                if let Some((_, remaining)) = count(route, &node.frame, edge) {
                    if remaining == 0 {
                        return false;
                    }
                    if edge.targets.len() == 1 {
                        settled.insert(group);
                    }
                }
                true
            });
        }
        let required = graph.required(&active);
        let order = graph.upcoming_order(&active, &returns);
        let mut hints = vec![Hints::default(); graph.nodes.len()];
        for i in order {
            let node = &graph.nodes[i];
            let mut here = std::mem::take(&mut hints[i]);
            if let Some(policy) = node.join {
                here.join = Some(join_words(policy).to_owned());
            }
            if let Some(work) = node.work {
                // Keep the pending choice on the first visible step of
                // its branch, even if every successful route ultimately
                // passes that step. It can still be skipped this round.
                let conditional = !required[i] || here.decision;
                if !current.contains(&node.path) {
                    if work.src == "bruk.gate" && !pending.contains(&node.path) {
                        result.actions.push(Action {
                            path: node.path.clone(),
                            pending: false,
                            title: node.card.title.clone(),
                            condition: conditional.then(|| here.condition()),
                        });
                    }
                    result.steps.push(Next {
                        path: node.path.clone(),
                        title: node.card.title.clone(),
                        phrase: node.card.story.next.clone(),
                        src: work.src.clone(),
                        step_kind: work.step_kind.clone(),
                        agent: work.agent.clone(),
                        conversation: work.conversation,
                        required: required[i],
                        conditions: if conditional {
                            here.conditions.clone()
                        } else {
                            vec![]
                        },
                        lanes: node.lanes.clone(),
                        after_join: here.join.take(),
                    });
                }
                here.decision = false;
                if required[i] {
                    here.conditions.clear();
                }
            }
            for link in &node.links {
                let next = &mut hints[link.to];
                if let Some(join) = &here.join {
                    next.join = Some(join.clone());
                }
                if let Some(edge) = link.via
                    && (edge.guard.is_some()
                        || node.links.len() > 1
                        || edge.note.is_some()
                        || edge.trigger == "onError")
                {
                    let target = &graph.nodes[link.to];
                    let exits = exit_codes(edge);
                    let condition = words(edge, &exits);
                    let failure = target
                        .card
                        .invocations
                        .iter()
                        .any(|call| call.src == "bruk.fail");
                    result.choices.push(Choice {
                        from: node.path.clone(),
                        to: target.path.clone(),
                        target: target.card.title.clone(),
                        condition: condition.clone(),
                        exits,
                        terminal: failure
                            || (target.card.kind == "Final"
                                && target.frame.is_empty()
                                && target.card.path.ids().len() == 1),
                        failure,
                    });
                    if edge.guard.is_some() || node.links.len() > 1 || edge.trigger == "onError" {
                        next.decision |= pending.contains(&node.path);
                        next.add(&condition);
                        continue;
                    }
                }
                next.decision |= here.decision;
                for condition in &here.conditions {
                    next.add(condition);
                }
            }
        }
        result
    }
}

#[derive(Clone, Default)]
struct Hints {
    decision: bool,
    conditions: Vec<String>,
    join: Option<String>,
}
impl Hints {
    fn add(&mut self, condition: &str) {
        if !self.conditions.iter().any(|c| c == condition) {
            self.conditions.push(condition.to_owned());
        }
    }
    fn condition(&self) -> String {
        if self.conditions.is_empty() {
            "Depending on the result".into()
        } else {
            self.conditions.join(" or ")
        }
    }
}

pub fn join_words(policy: &str) -> &'static str {
    match policy {
        "all" => "After all lanes finish",
        "first" => "After the first success",
        "pick" => "After one lane is picked",
        "cancel" => "After all finish or one fails",
        _ => "After the lanes join",
    }
}

fn count(route: &Route, frame: &NodePath, edge: &Edge) -> Option<(u32, u32)> {
    let (field, limit) = edge.counter.as_ref()?;
    let value = route
        .frames
        .iter()
        .find(|f| f.path == *frame)?
        .counters
        .get(field)?;
    Some((*limit, limit.saturating_sub(*value)))
}
fn exit_codes(edge: &Edge) -> Vec<i64> {
    (|| {
        if edge.guard_type.as_deref() != Some("bruk.when") {
            return None;
        }
        Expression::parse(edge.guard.as_deref()?)
            .ok()?
            .exit_codes(edge.invoke_id.as_deref()?)
    })()
    .unwrap_or_default()
}
fn words(edge: &Edge, exits: &[i64]) -> String {
    if let Some(note) = &edge.note {
        return note.clone();
    }
    if !exits.is_empty() && exits != [0] {
        return format!(
            "Exit {}",
            exits
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(" or ")
        );
    }
    edge.route_words().unwrap_or("Otherwise").to_owned()
}

pub(super) fn repeat(
    graph: &Graph<'_>,
    route: &Route,
    returns: &BTreeSet<(Index, Index)>,
    from: Index,
    to: Index,
) -> Repeat {
    let path = cycle(graph, returns, from, to);
    let source = &graph.nodes[from];
    let dest = &graph.nodes[to];
    let visible = path
        .iter()
        .find_map(|(i, _)| graph.nodes[*i].work.map(|_| &graph.nodes[*i]))
        .unwrap_or(dest);
    let previous = path
        .iter()
        .rev()
        .find_map(|(i, _)| graph.nodes[*i].work.map(|_| &graph.nodes[*i]))
        .unwrap_or(source);
    let counter = path.iter().rev().find_map(|(i, link)| {
        let e = link.via?;
        let (_, limit) = e.counter.as_ref()?;
        Some((
            *limit,
            count(route, &graph.nodes[*i].frame, e).map(|(_, left)| left),
        ))
    });
    let condition = path.iter().rev().find_map(|(i, l)| {
        let e = l.via?;
        (e.guard.is_some() || graph.nodes[*i].links.len() > 1).then(|| words(e, &exit_codes(e)))
    });
    let edges = source
        .links
        .iter()
        .filter(|l| l.to == to)
        .filter_map(|l| l.via?.index)
        .collect::<BTreeSet<_>>();
    let recorded = (!edges.is_empty() && (!route.frames.is_empty() || !route.taken.is_empty()))
        .then(|| {
            route
                .taken
                .iter()
                .filter(|event| event.frame == source.frame && edges.contains(&event.edge))
                .count()
        });
    Repeat {
        from: previous.path.clone(),
        to: visible.path.clone(),
        destination: visible.card.title.clone(),
        condition,
        limit: counter.map(|(n, _)| n),
        remaining: counter.and_then(|(_, left)| left),
        recorded,
    }
}

/// One shortest witness per return, never all simple paths. Ignore
/// nested returns so their counters cannot become the outer limit.
fn cycle<'a>(
    graph: &Graph<'a>,
    returns: &BTreeSet<(Index, Index)>,
    from: Index,
    to: Index,
) -> Vec<(Index, Link<'a>)> {
    let mut queue = VecDeque::from([to]);
    let mut previous = BTreeMap::new();
    while let Some(i) = queue.pop_front() {
        if i == from {
            break;
        }
        for link in &graph.nodes[i].links {
            if !returns.contains(&(i, link.to))
                && link.to != to
                && let std::collections::btree_map::Entry::Vacant(slot) = previous.entry(link.to)
            {
                slot.insert((i, *link));
                queue.push_back(link.to);
            }
        }
    }
    let mut path = Vec::new();
    if let Some(link) = graph.nodes[from].links.iter().find(|l| l.to == to) {
        path.push((from, *link));
    }
    let mut at = from;
    while let Some((parent, link)) = previous.remove(&at) {
        path.push((parent, link));
        at = parent;
    }
    path.reverse();
    path
}

/// A reason for the next operator action, independent of how many
/// upcoming steps fit on screen. Shared with the other-run summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestAhead {
    pub path: NodePath,
    pub title: String,
    pub when: String,
}
impl Upcoming {
    pub fn next_request(&self, view: &View) -> Option<RequestAhead> {
        let action = self.actions.iter().find(|a| !a.pending)?;
        let at = self.steps.iter().position(|s| s.path == action.path)?;
        let step = &self.steps[at];
        let previous = self.steps[..at]
            .iter()
            .rev()
            .find(|s| s.required && s.src != "bruk.fail" && s.lanes == step.lanes);
        let active = view
            .steps
            .iter()
            .filter(|s| s.status == Status::Running)
            .filter(|s| {
                step.lanes
                    .last()
                    .is_none_or(|lane| s.node_path.is_within(lane))
            })
            .collect::<Vec<_>>();
        let when = if let Some(note) = &action.condition {
            if note == "Depending on the result" {
                note.clone()
            } else {
                format!("Conditional · {note}")
            }
        } else if let Some(join) = &step.after_join {
            join.clone()
        } else if let Some(prior) = previous.filter(|s| !s.title.is_empty()) {
            format!("After “{}”", prior.title)
        } else if let [job] = active.as_slice()
            && !job.title.is_empty()
        {
            format!("After “{}”", job.title)
        } else if !step.lanes.is_empty() {
            "In a parallel lane".into()
        } else {
            "If the run continues".into()
        };
        Some(RequestAhead {
            path: step.path.clone(),
            title: step.title.clone(),
            when,
        })
    }
}

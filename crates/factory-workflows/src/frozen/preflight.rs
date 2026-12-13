//! Plan only work common to every successful continuation. This is a query
//! over the frozen graph, never a dispatcher or a choice of runtime target.

use super::{Definition, Frozen};
use crate::{
    NodePath,
    expressions::Expression,
    projection::{Projection, StateKind, Transition},
    registry::{Kind, Operation, Registry, sites},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedWork {
    pub title: String,
    pub path: NodePath,
    pub src: String,
    /// Authored input. Agent, model and provider are literal fields. Other
    /// values may be templates until the runtime requests the work.
    pub input: Value,
}

impl Frozen {
    /// Plan from the root configuration. An empty configuration means initial entry.
    pub fn planned_work(
        &self,
        live: &Registry,
        active: &[&str],
    ) -> Result<Vec<PlannedWork>, String> {
        self.planned_work_in_frames(
            &self.registry(live)?,
            &BTreeMap::from([(NodePath::new(), active.to_vec())]),
        )
    }

    /// Plan with the registry returned by [Self::registry] and the active
    /// states of each frame, keyed by its invocation path. A missing frame
    /// starts at its initial state.
    pub fn planned_work_in_frames(
        &self,
        registry: &Registry,
        frames: &BTreeMap<NodePath, Vec<&str>>,
    ) -> Result<Vec<PlannedWork>, String> {
        enum Next<'a> {
            Call(NodePath, &'a Definition),
            Leaf(PlannedWork),
        }
        let mut todo = vec![Next::Call(NodePath::new(), &self.workflow)];
        let mut initial = BTreeMap::new();
        let mut result = Vec::new();
        // Repeated references can expand an acyclic composite graph exponentially.
        // Bound speculative work only. Actual pending jobs are always checked.
        let mut remaining = 16384usize;
        while let Some(next) = todo.pop() {
            let (prefix, definition) = match next {
                Next::Call(prefix, definition) => (prefix, definition),
                Next::Leaf(job) => {
                    result.push(job);
                    continue;
                }
            };
            if remaining == 0 {
                continue;
            }
            remaining -= 1;
            let jobs = if let Some(active) = frames.get(&prefix) {
                required(definition, registry, active)?
            } else {
                let key = &definition.canonical_id;
                if !initial.contains_key(key) {
                    initial.insert(key, required(definition, registry, &[])?);
                }
                initial[key].clone()
            };
            for mut job in jobs.into_iter().rev() {
                let mut path = prefix.clone();
                for key in job.path.ids() {
                    path.push(key);
                }
                job.path = path;
                if let Operation::Composite(id) = &registry.resolve(&job.src)?.operation {
                    let child = self
                        .composites
                        .get(id)
                        .ok_or_else(|| format!("Missing frozen composite {id}"))?;
                    todo.push(Next::Call(job.path, child));
                } else {
                    todo.push(Next::Leaf(job));
                }
            }
        }
        Ok(result)
    }
}

// Each continuation is one possible route, with all of its destinations
// required together (parallel regions or a multi-target transition).
// A route with no destinations is a normal exit. No routes means failure.
type Routes = Vec<Vec<usize>>;

enum Query {
    CanFinishWithout(Option<usize>),
    MustReach(usize),
}

struct Graph {
    routes: Vec<Routes>,
    parents: Vec<Vec<usize>>,
}

impl Graph {
    fn new(routes: Vec<Routes>) -> Self {
        let mut parents = vec![vec![]; routes.len()];
        for (from, edges) in routes.iter().enumerate() {
            for to in edges.iter().flatten() {
                parents[*to].push(from);
            }
        }
        Self { routes, parents }
    }

    // A single monotone propagation. Each vertex can change once. In a
    // cycle with no successful exit, only count provably forced prefixes.
    fn closure(&self, query: Query) -> Vec<bool> {
        let mut found = vec![false; self.routes.len()];
        let mut queue: VecDeque<_> = (0..self.routes.len()).collect();
        while let Some(i) = queue.pop_front() {
            if found[i] {
                continue;
            }
            let routes = &self.routes[i];
            let yes = match query {
                Query::MustReach(target) => {
                    i == target
                        || (!routes.is_empty()
                            && routes.iter().all(|route| route.iter().any(|v| found[*v])))
                }
                Query::CanFinishWithout(skip) => {
                    Some(i) != skip && routes.iter().any(|route| route.iter().all(|v| found[*v]))
                }
            };
            if yes {
                found[i] = true;
                queue.extend(&self.parents[i]);
            }
        }
        found
    }
}

fn required(
    definition: &Definition,
    registry: &Registry,
    active: &[&str],
) -> Result<Vec<PlannedWork>, String> {
    let doc = definition.document()?;
    let view = Projection::inspect(&doc, registry);
    view.validate().map_err(|e| e.to_string())?;
    let ids: BTreeMap<_, _> = view
        .states
        .iter()
        .enumerate()
        .map(|(i, s)| (&s.path, i))
        .collect();
    let active = active
        .iter()
        .map(|id| {
            view.path(id)
                .ok_or_else(|| format!("Unknown active state {id}"))
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let roots = if active.is_empty() {
        vec![0]
    } else {
        active
            .iter()
            .filter(|p| !active.iter().any(|other| other.is_within(p)))
            .map(|p| ids[*p])
            .collect()
    };
    let mut invocations = vec![vec![]; ids.len()];
    for site in sites(doc.machine())
        .into_iter()
        .filter(|s| s.kind == Kind::Invoke)
    {
        let id = site.value["id"].as_str().ok_or("Missing invocation ID")?;
        invocations[ids[&site.state]].push(PlannedWork {
            title: site.title(doc.machine()),
            path: site.state.child(id),
            src: site.value["src"]
                .as_str()
                .ok_or("Missing invocation source")?
                .to_owned(),
            input: site
                .value
                .get("input")
                .cloned()
                .unwrap_or_else(|| json!({})),
        });
    }
    let mut transitions = vec![vec![]; ids.len()];
    for edge in &view.transitions {
        transitions[ids[&edge.from]].push(edge);
    }
    let mut graph = vec![];
    for (i, state) in view.states.iter().enumerate() {
        let mut routes = vec![];
        let outgoing = &transitions[i];
        let immediate = outgoing
            .iter()
            .filter(|t| matches!(t.trigger.as_str(), "always" | "choice"))
            .copied()
            .collect::<Vec<_>>();
        if !immediate.is_empty() {
            routes.extend(options(&immediate, &ids, &Value::Null));
            // A transient state may exit before dispatching its invocations.
            invocations[i].clear();
        } else if let Some(initial) = &state.initial {
            routes.push(vec![ids[initial]]);
        } else if state.kind == StateKind::Parallel {
            routes.push(view.children(&state.path).map(|s| ids[&s.path]).collect());
        } else if state.kind == StateKind::Final {
            let mut owner = state.path.clone();
            while owner.pop().is_some() {
                let done = transitions[ids[&owner]]
                    .iter()
                    .filter(|t| t.trigger == "onDone" && t.invoke_id.is_none())
                    .copied()
                    .collect::<Vec<_>>();
                if !done.is_empty() {
                    routes.extend(options(&done, &ids, &Value::Null));
                    break;
                }
                let mut parent = owner.clone();
                if parent.pop().is_none()
                    || view
                        .state(&parent)
                        .is_none_or(|p| p.kind != StateKind::Parallel)
                {
                    break;
                }
            }
            if routes.is_empty() {
                routes.push(vec![]);
            }
        } else if !invocations[i].is_empty() {
            for job in &invocations[i] {
                let operation = &registry.resolve(&job.src)?.operation;
                if *operation == Operation::Fail {
                    continue;
                }
                let done = outgoing
                    .iter()
                    .filter(|t| t.trigger == "onDone" && t.invoke_id.as_deref() == job.path.id())
                    .copied()
                    .collect::<Vec<_>>();
                for scope in successful_scopes(job, operation) {
                    routes.extend(options(&done, &ids, &scope));
                }
            }
        } else {
            let mut groups = BTreeMap::<_, Vec<_>>::new();
            for edge in outgoing.iter().filter(|t| {
                t.trigger.starts_with("on/")
                    || t.trigger.starts_with("after/")
                    || t.trigger == "history"
            }) {
                groups.entry(&edge.trigger).or_default().push(*edge);
            }
            for choices in groups.values() {
                routes.extend(options(choices, &ids, &Value::Null));
            }
            if routes.is_empty() {
                routes.push(vec![]);
            }
        }
        graph.push(routes);
    }
    let graph = Graph::new(graph);
    let finish = graph.closure(Query::CanFinishWithout(None));
    let mut result = vec![];
    for (i, jobs) in invocations
        .into_iter()
        .enumerate()
        .filter(|(_, jobs)| !jobs.is_empty())
    {
        let avoid = graph.closure(Query::CanFinishWithout(Some(i)));
        let mandatory = roots.iter().any(|r| finish[*r] && !avoid[*r])
            || (roots.iter().any(|r| !finish[*r]) && {
                let forced = graph.closure(Query::MustReach(i));
                roots.iter().any(|r| !finish[*r] && forced[*r])
            });
        if mandatory {
            result.extend(jobs);
        }
    }
    Ok(result)
}

fn successful_scopes(job: &PlannedWork, operation: &Operation) -> Vec<Value> {
    let choices = if *operation == Operation::Gate {
        match job.input.get("choices") {
            Some(Value::Array(items)) => items.iter().map(|item| item["id"].as_str()).collect(),
            None => vec![Some("approve")],
            _ => vec![None],
        }
    } else {
        vec![None]
    };
    choices
        .into_iter()
        .map(|choice| {
            let mut result = if matches!(
                operation,
                Operation::Gate | Operation::Shell | Operation::Agent
            ) {
                json!({"exit_code":0,"status":"completed"})
            } else {
                json!({})
            };
            if let Some(choice) = choice {
                result["choice"] = json!(choice);
            }
            json!({"event":{"output":result},"steps":{(job.path.id().unwrap()):result}})
        })
        .collect()
}

// Intersect all possible branches, respecting declaration order. Reading
// unknown data is never proof that a guard will pass or fail.
fn options(edges: &[&Transition], ids: &BTreeMap<&NodePath, usize>, scope: &Value) -> Routes {
    let mut result = vec![];
    for edge in edges {
        let known = match &edge.guard {
            None => Some(true),
            Some(guard) => guard["params"]["expr"]
                .as_str()
                .and_then(|s| Expression::parse(s).ok())
                .filter(|expr| {
                    expr.references()
                        .iter()
                        .all(|path| path.iter().try_fold(scope, |v, key| v.get(key)).is_some())
                })
                .and_then(|expr| expr.evaluate(scope).ok()?.as_bool()),
        };
        if known != Some(false) {
            result.push(edge.to.iter().map(|p| ids[p]).collect());
        }
        if known == Some(true) {
            return result;
        }
    }
    result.push(vec![]);
    result
}

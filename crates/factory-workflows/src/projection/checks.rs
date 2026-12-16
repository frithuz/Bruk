mod events;
use super::{Projection, StateKind, completion_scope, possible_targets};
use crate::{
    NodePath,
    artifacts::{Artifacts, FileSpec},
    chart::{Document, child},
    expressions::{Expression, Template},
    registry::{Descriptor, Kind, Operation, Registry, Site, helpers::Action, parameter_port},
};
use factory_module_api::steps::StepValueType as Type;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

type Guaranteed = BTreeMap<NodePath, BTreeSet<String>>;

impl Projection {
    pub(super) fn check(&mut self, doc: &Document, registry: &Registry, sites: &[Site<'_>]) {
        let mut declarations = BTreeMap::new();
        let mut descriptors = BTreeMap::new();
        let mut artifacts = BTreeMap::new();
        for site in sites.iter().filter(|s| s.kind == Kind::Invoke) {
            let Some(id) = site.value["id"].as_str() else {
                continue;
            };
            if let Some(first) = declarations.insert(id, &site.pointer) {
                self.errors.push(doc.diagnostic(
                    &child(first, "id"),
                    format!("Invocation '{id}' is also declared at {}/id", site.pointer),
                ));
            }
            let src = site.value["src"].as_str().unwrap_or_default();
            if let Ok(descriptor) = registry.resolve(src) {
                descriptors.insert(id, descriptor);
                if let Ok(Some(spec)) = descriptor.artifacts(&site.value["input"]) {
                    artifacts.insert(id, spec);
                }
            }
        }
        let guaranteed = self.guaranteed_results();
        for state in &self.states {
            if !guaranteed.contains_key(&state.path) {
                self.warnings.push(doc.diagnostic(
                    &state.pointer,
                    format!("State '{}' is unreachable", state.path),
                ));
            }
        }
        self.check_writes(doc, sites);
        let reads = Reads {
            doc,
            descriptors,
            artifacts,
            guaranteed,
        };
        reads.check_events(self, sites);
        if let Some(interface) = &doc.metadata().artifacts {
            for (name, output) in &interface.outputs {
                let at = format!("/meta/bruk/artifacts/outputs/{name}/from");
                reads.check_source(self, &sites[0], &at, output);
            }
        }
        for site in sites {
            let (field, value) = match site.kind {
                Kind::Guard => {
                    if let Some(source) = site.value["params"]["expr"].as_str()
                        && let Ok(expr) = Expression::parse(source)
                    {
                        for path in expr.references() {
                            reads.check(
                                self,
                                site,
                                &format!("{}/params/expr", site.pointer),
                                &path,
                            );
                        }
                    }
                    continue;
                }
                Kind::Invoke => {
                    self.check_revision(doc, site, sites, &reads.guaranteed);
                    reads.check_artifacts(self, site);
                    ("/input", &site.value["input"])
                }
                Kind::Action => ("/params/value", &site.value["params"]["value"]),
                Kind::Output => ("", site.value),
                _ => continue,
            };
            let Ok(template) = Template::parse(value) else {
                continue;
            };
            for (sub, path, direct) in template.bindings() {
                let at = format!("{}{field}{sub}", site.pointer);
                let found = reads.check(self, site, &at, &path);
                if direct
                    && site.kind == Kind::Invoke
                    && let Some(name) = sub.strip_prefix('/')
                    && let Some(ty) = found
                    && let Some(callee) = site.value["id"]
                        .as_str()
                        .and_then(|id| reads.descriptors.get(id))
                    && let Some(arg) = callee.inputs.get(name)
                {
                    let expected = arg.port.value_type;
                    if ty != expected
                        && ty != Type::Json
                        && expected != Type::Json
                        && !matches!(
                            (ty, expected),
                            (Type::Integer, Type::Number) | (Type::Number, Type::Integer)
                        )
                    {
                        self.errors.push(doc.diagnostic(
                            &at,
                            format!("Expected {}, got {}", expected.describe(), ty.describe()),
                        ));
                    }
                }
            }
        }
    }

    /// A read may be unavailable if a path reaches this state without passing
    /// through the invocation's onDone. Intersect results at merges, never
    /// assume a guard holds. Every revisit only shrinks the known set.
    fn guaranteed_results(&self) -> Guaranteed {
        let mut edges: BTreeMap<&NodePath, Vec<(&NodePath, Option<&String>)>> = BTreeMap::new();
        for state in &self.states {
            if let Some(initial) = &state.initial {
                edges.entry(&state.path).or_default().push((initial, None));
            }
            if state.kind == StateKind::Parallel {
                for child in self
                    .children(&state.path)
                    .filter(|c| c.kind != StateKind::History)
                {
                    edges
                        .entry(&state.path)
                        .or_default()
                        .push((&child.path, None));
                }
            }
        }
        for edge in &self.transitions {
            let output = edge.invoke_id.as_ref().filter(|_| edge.trigger == "onDone");
            for to in &edge.to {
                edges.entry(&edge.from).or_default().push((to, output));
            }
        }
        let mut reached = Guaranteed::from([(NodePath::new(), BTreeSet::new())]);
        let mut pending = VecDeque::from([NodePath::new()]);
        while let Some(state) = pending.pop_front() {
            let Some(next) = edges.get(&state) else {
                continue;
            };
            for &(to, id) in next {
                let mut known = reached[&state].clone();
                if let Some(id) = id {
                    known.insert(id.clone());
                }
                let mut path = to.clone();
                while !path.is_empty() {
                    if let Some(old) = reached.get_mut(&path) {
                        let before = old.len();
                        old.retain(|id| known.contains(id));
                        if old.len() != before {
                            pending.push_back(path.clone());
                        }
                    } else {
                        reached.insert(path.clone(), known.clone());
                        pending.push_back(path.clone());
                    }
                    path.pop();
                }
            }
        }
        reached
    }

    fn check_revision(
        &mut self,
        doc: &Document,
        site: &Site<'_>,
        sites: &[Site<'_>],
        guaranteed: &Guaranteed,
    ) {
        let Some(id) = site.value["input"]["revise"].as_str() else {
            return;
        };
        if site.value["src"] != "bruk.gate" {
            return;
        }
        let target = sites.iter().find(|s| {
            s.kind == Kind::Invoke
                && s.value["id"] == id
                && s.value["src"] == "bruk.agent"
                && s.value["input"]["conversation"] == true
        });
        let valid = target.is_some_and(|target| {
            let same_lane = self
                .states
                .iter()
                .filter(|s| s.kind == StateKind::Parallel)
                .all(|s| region(&s.path, &site.state) == region(&s.path, &target.state));
            let Some(gate) = site.value["id"].as_str() else {
                return false;
            };
            let done = self.transitions.iter().filter(|edge| {
                edge.from == site.state
                    && edge.trigger == "onDone"
                    && edge.invoke_id.as_deref() == Some(gate)
            });
            let scope = completion_scope(
                gate,
                &serde_json::json!({"choice":"request_changes","status":"completed","exit_code":0}),
            );
            same_lane
                && possible_targets(done, &scope)
                    .iter()
                    .any(|targets| targets.contains(&target.state))
        });
        let at = format!("{}/input/revise", site.pointer);
        if !valid {
            self.errors.push(doc.diagnostic(
                &at,
                "Reference a conversational agent in this lane and route Request Changes back to its state in onDone",
            ));
        } else if guaranteed
            .get(&site.state)
            .is_some_and(|ids| !ids.contains(id))
        {
            self.errors.push(doc.diagnostic(
                &at,
                format!("Request Changes requires conversation '{id}' to complete successfully on every path to this gate"),
            ));
        }
    }

    fn check_writes(&mut self, doc: &Document, sites: &[Site<'_>]) {
        let writes: Vec<_> = sites
            .iter()
            .filter(|s| s.kind == Kind::Action)
            .filter(|s| {
                Action::parse(s.value).is_ok()
                    || matches!(s.value["type"].as_str(), Some("bruk.join" | "bruk.pick"))
            })
            .filter_map(|s| s.value["params"]["field"].as_str().map(|key| (s, key)))
            .collect();
        for parallel in self.states.iter().filter(|s| s.kind == StateKind::Parallel) {
            let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
            for &(site, key) in &writes {
                let Some(owner) = region(&parallel.path, &site.state) else {
                    continue;
                };
                for (&field, &other) in &owners {
                    let related = |a: &str, b: &str| {
                        a.strip_prefix(b)
                            .is_some_and(|r| r.is_empty() || r.starts_with('.'))
                    };
                    if owner != other && (related(key, field) || related(field, key)) {
                        self.errors.push(doc.diagnostic(&format!("{}/params/field",site.pointer),
                            format!("Parallel regions '{}' and '{}' both write context.{field} or context.{key}",
                                parallel.path.child(other), parallel.path.child(owner))));
                    }
                }
                owners.insert(key, owner);
            }
        }
    }
}

fn region<'a>(parallel: &NodePath, path: &'a NodePath) -> Option<&'a str> {
    path.is_within(parallel)
        .then(|| path.ids()[parallel.ids().len()].as_str())
}

struct Reads<'a> {
    doc: &'a Document,
    descriptors: BTreeMap<&'a str, &'a Descriptor>,
    artifacts: BTreeMap<&'a str, Artifacts>,
    guaranteed: Guaranteed,
}

impl Reads<'_> {
    fn check_artifacts(&self, view: &mut Projection, site: &Site<'_>) {
        let Some(id) = site.value["id"].as_str() else {
            return;
        };
        let Some(files) = self.artifacts.get(id) else {
            return;
        };
        for (name, input) in &files.inputs {
            let at = format!("{}/input/artifacts/inputs/{name}/from", site.pointer);
            self.check_source(view, site, &at, input);
        }
    }

    fn check_source(&self, view: &mut Projection, site: &Site<'_>, at: &str, input: &FileSpec) {
        let source = if let Some((step, output)) = input.source() {
            let path = [
                "steps".into(),
                step.clone(),
                "artifacts".into(),
                output.clone(),
            ];
            self.check(view, site, at, &path);
            self.artifacts
                .get(step.as_str())
                .and_then(|s| s.outputs.get(&output))
        } else if let Some(name) = input.input_source() {
            self.doc
                .metadata()
                .artifacts
                .as_ref()
                .and_then(|s| s.inputs.get(&name))
        } else {
            None
        };
        let Some(source) = source else {
            view.errors.push(
                self.doc
                    .diagnostic(at, "Source has no declared artifact in this machine"),
            );
            return;
        };
        if let Err(message) = input.compatible(source) {
            view.errors.push(self.doc.diagnostic(at, message));
        }
    }

    fn check(
        &self,
        view: &mut Projection,
        site: &Site<'_>,
        at: &str,
        path: &[String],
    ) -> Option<Type> {
        let completed = view
            .transitions
            .iter()
            .find(|t| {
                t.trigger == "onDone"
                    && t.from == site.state
                    && at
                        .strip_prefix(&t.pointer)
                        .is_some_and(|s| s.starts_with('/'))
            })
            .and_then(|t| t.invoke_id.clone());
        self.check_path(view, site, at, path, completed.as_deref())
    }

    fn check_path(
        &self,
        view: &mut Projection,
        site: &Site<'_>,
        at: &str,
        path: &[String],
        completed: Option<&str>,
    ) -> Option<Type> {
        let [root, key, rest @ ..] = path else {
            return None;
        };
        if root == "inputs" {
            if key == "artifacts"
                && let Some(interface) = &self.doc.metadata().artifacts
            {
                if rest.len() == 1 && interface.inputs.contains_key(&rest[0]) {
                    return Some(Type::Text);
                }
                view.errors.push(
                    self.doc
                        .diagnostic(at, "Expected a declared artifact input"),
                );
                return None;
            }
            if key == "run" && rest == ["title"] {
                return Some(Type::Text);
            }
            let Some(input) = self.doc.metadata().inputs.get(key) else {
                view.errors.push(
                    self.doc
                        .diagnostic(at, format!("Unknown input '{key}' in this machine")),
                );
                return None;
            };
            return rest
                .is_empty()
                .then(|| parameter_port(key, input).ok().map(|p| p.value_type))
                .flatten();
        }
        let id = if root == "steps" {
            let Some(path) = view.invocations.get(key) else {
                view.errors.push(
                    self.doc
                        .diagnostic(at, format!("Unknown invocation '{key}' in this machine")),
                );
                return None;
            };
            let mut declaration = path.clone();
            declaration.pop();
            for parallel in view.states.iter().filter(|s| s.kind == StateKind::Parallel) {
                if let Some(here) = region(&parallel.path, &site.state)
                    && let Some(there) = region(&parallel.path, &declaration)
                    && here != there
                {
                    view.errors.push(self.doc.diagnostic(
                        at,
                        format!(
                            "Region '{}' cannot read steps.{key} from '{}' before the join",
                            parallel.path.child(here),
                            parallel.path.child(there)
                        ),
                    ));
                    return None;
                }
            }
            if completed != Some(key)
                && !self
                    .guaranteed
                    .get(&site.state)
                    .is_some_and(|ids| ids.contains(key))
            {
                view.warnings.push(
                    self.doc
                        .diagnostic(at, format!("steps.{key} may be unavailable on this path")),
                );
            }
            key.as_str()
        } else if root == "event" && key == "output" {
            completed?
        } else {
            return None;
        };
        let descriptor = self.descriptors.get(id)?;
        let field = rest.first()?;
        if field == "artifacts" && descriptor.accepts_artifacts() && rest.len() > 1 {
            if rest.len() != 2
                || !self
                    .artifacts
                    .get(id)
                    .is_some_and(|f| f.outputs.contains_key(&rest[1]))
            {
                view.errors.push(self.doc.diagnostic(
                    at,
                    "Expected a declared artifact version on this invocation",
                ));
                return None;
            }
            return Some(Type::Text);
        }
        let Some(port) = descriptor.outputs.get(field) else {
            if matches!(descriptor.operation, Operation::Composite(_)) {
                view.errors.push(
                    self.doc
                        .diagnostic(at, format!("{} does not publish '{field}'", descriptor.src)),
                );
            } else {
                view.warnings.push(
                    self.doc
                        .diagnostic(at, format!("{} may not produce '{field}'", descriptor.src)),
                );
            }
            return None;
        };
        (rest.len() == 1).then_some(port.value_type)
    }
}

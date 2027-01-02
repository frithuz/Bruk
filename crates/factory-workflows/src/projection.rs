//! Read-only view of a single machine. The graph records every declared
//! alternative, including edges out of nested states and repeated visits.
//! Static checks use only known values. The interpreter selects transitions at runtime.

mod checks;
mod cycles;
#[cfg(test)]
mod tests;

use crate::{
    NodePath,
    chart::{Diagnostic, Document},
    expressions::Expression,
    machine::invocation_paths,
    registry::{Kind, Registry, Site, sites},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateKind {
    Atomic,
    Compound,
    Parallel,
    Final,
    History,
    Choice,
}

impl StateKind {
    fn of(node: &Value) -> Self {
        match node["type"].as_str() {
            Some("parallel") => Self::Parallel,
            Some("final") => Self::Final,
            Some("choice") => Self::Choice,
            Some("compound") => Self::Compound,
            Some("history") => Self::History,
            _ if node["states"].as_object().is_some_and(|s| !s.is_empty()) => Self::Compound,
            _ if node.get("history").is_some() => Self::History,
            _ => Self::Atomic,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub path: NodePath,
    pub pointer: String,
    pub kind: StateKind,
    pub initial: Option<NodePath>,
    /// Explicit state ID, independent of any invocation ID.
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub from: NodePath,
    /// Empty for a targetless action, multiple entries for parallel targets.
    pub to: Vec<NodePath>,
    pub pointer: String,
    pub trigger: String,
    pub invoke_id: Option<String>,
    pub guard: Option<Value>,
    pub join: Option<(String, String)>,
}

/// Completion guards can read the same result through either selector.
pub(crate) fn completion_scope(id: &str, output: &Value) -> Value {
    json!({"event":{"output":output},"steps":{(id):output}})
}

/// Alternatives are tried in order. An unknown guard leaves both branches
/// possible. An empty destination list also represents falling through.
pub(crate) fn possible_targets<'a>(
    edges: impl IntoIterator<Item = &'a Transition>,
    scope: &Value,
) -> Vec<&'a [NodePath]> {
    let mut targets = Vec::new();
    for edge in edges {
        let known = match &edge.guard {
            None => Some(true),
            Some(guard) => guard["params"]["expr"]
                .as_str()
                .and_then(|source| Expression::parse(source).ok())
                .and_then(|expr| expr.known_boolean(scope)),
        };
        if known != Some(false) {
            targets.push(edge.to.as_slice());
        }
        if known == Some(true) {
            return targets;
        }
    }
    targets.push(&[]);
    targets
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Projection {
    /// Document order, starting with the root at the empty path.
    pub states: Vec<State>,
    pub transitions: Vec<Transition>,
    pub invocations: BTreeMap<String, NodePath>,
    pub errors: Vec<Diagnostic>,
    pub warnings: Vec<Diagnostic>,
    pub(crate) attachments: Vec<crate::events::Attachment>,
    index: BTreeMap<NodePath, usize>,
    ids: BTreeMap<String, NodePath>,
}

impl Projection {
    /// Includes the registry's type and binding diagnostics, even for editable drafts.
    pub fn build(doc: &Document, registry: &Registry) -> Self {
        let mut view = Self::inspect(doc, registry);
        if let Err(error) = registry.compile(doc)
            && !view.errors.contains(&error)
        {
            view.errors.push(error);
        }
        view
    }

    /// Synthetic examples only. No workflow data, guards or operations
    /// are evaluated. Keys locate the exact attachment in the editor.
    pub fn event_previews(&self, doc: &Document) -> BTreeMap<String, crate::events::Preview> {
        let Some(schema) = &doc.metadata().telemetry else {
            return BTreeMap::new();
        };
        if !self.errors.is_empty() {
            return BTreeMap::new();
        }
        self.attachments
            .iter()
            .map(|a| (a.pointer.clone(), a.preview(schema)))
            .collect()
    }

    pub fn validate(&self) -> Result<(), Diagnostic> {
        self.errors.first().map_or(Ok(()), |err| Err(err.clone()))
    }

    pub fn state(&self, path: &NodePath) -> Option<&State> {
        self.index.get(path).map(|i| &self.states[*i])
    }

    /// Document-order index of a path already resolved by this projection.
    pub(crate) fn ordinal(&self, path: &NodePath) -> usize {
        self.index[path]
    }

    /// Maps both explicit and generated runtime state IDs to diagram nodes.
    pub fn path(&self, runtime_id: &str) -> Option<&NodePath> {
        self.ids.get(runtime_id)
    }

    pub fn children<'a>(&'a self, parent: &'a NodePath) -> impl Iterator<Item = &'a State> {
        self.states.iter().filter(move |s| {
            s.path.ids().len() == parent.ids().len() + 1 && s.path.is_within(parent)
        })
    }

    /// Used inside the compiler, so every launch runs the same ownership checks.
    pub(crate) fn inspect(doc: &Document, registry: &Registry) -> Self {
        let declarations = sites(doc.machine());
        let mut view = Self::structure(doc, &declarations);
        view.check(doc, registry, &declarations);
        view.check_cycles(doc);
        // A partially grouped workflow still runs. Call out each omission
        // at its state so the editor can show it beside the step.
        if view
            .states
            .iter()
            .any(|state| doc.part(&state.path).is_some())
        {
            for site in declarations
                .iter()
                .filter(|site| site.kind == Kind::Invoke && doc.part(&site.state).is_none())
            {
                let state = &view.states[view.ordinal(&site.state)];
                view.warnings.push(doc.diagnostic(
                    &format!("{}/meta/bruk/part", state.pointer),
                    format!("{} has no part", site.title(doc.machine())),
                ));
            }
        }
        view
    }

    /// Resolve paths without requiring installed operations or a runnable workflow.
    pub(crate) fn structure(doc: &Document, declarations: &[Site<'_>]) -> Self {
        let mut view = Self {
            invocations: invocation_paths(doc.machine()).unwrap_or_default(),
            errors: doc.diagnostics().to_vec(),
            ..Self::default()
        };
        for site in declarations.iter().filter(|s| s.kind == Kind::State) {
            let path = &site.state;
            let id = site.value["id"].as_str().map(str::to_owned);
            let runtime_id = id.clone().unwrap_or_else(|| {
                std::iter::once(doc.id())
                    .chain(path.ids().iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(".")
            });
            view.ids.insert(runtime_id, path.clone());
            view.index.insert(path.clone(), view.states.len());
            view.states.push(State {
                path: path.clone(),
                pointer: site.pointer.clone(),
                kind: StateKind::of(site.value),
                initial: None,
                id,
            });
        }
        for site in declarations {
            let source = &site.state;
            let value = site.value;
            match &site.kind {
                Kind::State => {
                    let index = view.index[source];
                    if view.states[index].kind == StateKind::History {
                        view.transitions.push(Transition {
                            from: source.clone(),
                            to: view.targets(source, &value["target"]),
                            pointer: site.pointer.clone(),
                            trigger: "history".into(),
                            invoke_id: None,
                            guard: None,
                            join: None,
                        });
                    }
                    let initial = &value["initial"];
                    if let Some(key) = initial.as_str().or_else(|| initial["target"].as_str()) {
                        view.states[index].initial = view.below(source.clone(), key);
                    }
                }
                Kind::Transition { trigger, invoke_id } => {
                    view.transitions.push(Transition {
                        from: source.clone(),
                        to: view.targets(source, &value["target"]),
                        pointer: site.pointer.clone(),
                        trigger: trigger.clone(),
                        invoke_id: invoke_id.clone(),
                        join: value.get("actions").and_then(|actions| {
                            actions
                                .as_array()
                                .map_or(std::slice::from_ref(actions), Vec::as_slice)
                                .iter()
                                .find(|a| a["type"] == "bruk.join")
                                .and_then(|a| {
                                    Some((
                                        a["params"]["field"].as_str()?.to_owned(),
                                        a["params"]["policy"].as_str().unwrap_or("all").to_owned(),
                                    ))
                                })
                        }),
                        guard: value.get("guard").or_else(|| value.get("when")).cloned(),
                    });
                }
                _ => {}
            }
        }
        view
    }

    fn targets(&self, source: &NodePath, target: &Value) -> Vec<NodePath> {
        target
            .as_array()
            .map_or(std::slice::from_ref(target), Vec::as_slice)
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|target| {
                let mut base = source.clone();
                let relative = if let Some(child) = target.strip_prefix('.') {
                    child
                } else {
                    if !target.starts_with('#') {
                        base.pop()?;
                    }
                    target
                };
                self.below(base, relative)
            })
            .collect()
    }

    // MachineJSON keeps escaped dots in the key. Other escapes quote one character.
    fn below(&self, mut base: NodePath, key: &str) -> Option<NodePath> {
        if let Some(id) = key.strip_prefix('#') {
            return self.path(id).cloned();
        }
        let mut segment = String::new();
        let mut chars = key.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '.' if segment.is_empty() => break,
                '.' => {
                    base.push(&segment);
                    segment.clear();
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        if next == '.' {
                            segment.push('\\');
                        }
                        segment.push(next);
                    }
                }
                other => segment.push(other),
            }
        }
        if !segment.is_empty() {
            base.push(&segment);
        }
        self.index.contains_key(&base).then_some(base)
    }
}

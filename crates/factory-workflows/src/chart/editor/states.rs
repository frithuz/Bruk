use super::Editor;
use crate::{
    NodePath,
    chart::{Diagnostic, Document, child},
    expressions::{Expression, Template},
    projection::StateKind,
    registry::{Kind, sites},
};
use serde_json::{Value, json};

fn valid_key(key: &str) -> bool {
    !key.trim().is_empty()
        && key.trim() == key
        && !key.contains(['/', '.', '#', '\\'])
        && !key.chars().any(char::is_control)
}

pub(super) fn parent(path: &NodePath) -> NodePath {
    let mut parent = path.clone();
    parent.pop();
    parent
}

fn initial_pointer(doc: &Document, pointer: &str) -> String {
    let initial = child(pointer, "initial");
    if doc
        .authored()
        .pointer(&initial)
        .is_some_and(Value::is_object)
    {
        child(&initial, "target")
    } else {
        initial
    }
}

impl Editor {
    pub fn state_pointer(&self, path: &NodePath) -> Result<String, Diagnostic> {
        self.projection()
            .state(path)
            .map(|s| s.pointer.clone())
            .ok_or_else(|| {
                self.document()
                    .diagnostic("", format!("unknown state '{path}'"))
            })
    }

    pub fn add_state(
        &mut self,
        scope: &NodePath,
        key: &str,
        initial: bool,
    ) -> Result<(), Diagnostic> {
        let parent = self.state_pointer(scope)?;
        let target = child(&child(&parent, "states"), key);
        if !valid_key(key) || self.document().authored().pointer(&target).is_some() {
            return Err(self.document().diagnostic(
                &target,
                "choose a distinct state key without /, ., # or backslash",
            ));
        }
        self.edit(|doc| {
            let doc = doc.set(&target, json!({}))?;
            if initial {
                doc.set(&initial_pointer(&doc, &parent), json!(key))
            } else {
                Ok(doc)
            }
        })?;
        self.select(&scope.child(key));
        Ok(())
    }

    pub fn set_initial(&mut self, path: &NodePath) -> Result<(), Diagnostic> {
        let at = self.state_pointer(&parent(path))?;
        let key = path
            .id()
            .ok_or_else(|| self.document().diagnostic(&at, "choose a child state"))?;
        self.set(&initial_pointer(self.document(), &at), json!(key))
    }

    pub fn mark_final(&mut self, path: &NodePath, final_state: bool) -> Result<(), Diagnostic> {
        let at = self.state_pointer(path)?;
        let state = &self.projection().state(path).unwrap();
        if path.is_empty()
            || !matches!(state.kind, StateKind::Atomic | StateKind::Final)
            || (final_state
                && (self
                    .document()
                    .machine()
                    .pointer(&at)
                    .is_some_and(|s| s.get("invoke").is_some())
                    || self
                        .projection()
                        .transitions
                        .iter()
                        .any(|t| t.from == *path)))
        {
            return Err(self.document().diagnostic(
                &at,
                "a final state cannot contain child states, work or outgoing transitions",
            ));
        }
        let pointer = child(&at, "type");
        if final_state {
            self.set(&pointer, json!("final"))
        } else if state.kind == StateKind::Final {
            self.delete(&pointer)
        } else {
            Ok(())
        }
    }

    pub fn remove_state(&mut self, path: &NodePath) -> Result<(), Diagnostic> {
        let pointer = self.state_pointer(path)?;
        for state in &self.projection().states {
            if state.initial.as_ref() == Some(path) {
                return Err(self.document().diagnostic(
                    &child(&state.pointer, "initial"),
                    "choose a new initial state before removing this state",
                ));
            }
        }
        if let Some(edge) = self
            .projection()
            .transitions
            .iter()
            .find(|edge| !within(&edge.from, path) && edge.to.iter().any(|to| within(to, path)))
        {
            return Err(self.document().diagnostic(
                &edge.pointer,
                "retarget this transition before removing its destination",
            ));
        }
        self.remove_item(&pointer)
    }

    pub fn rename_state(&mut self, path: &NodePath, key: &str) -> Result<(), Diagnostic> {
        let parent = parent(path);
        let pointer = self.state_pointer(path)?;
        if !valid_key(key) || path.is_empty() {
            return Err(self
                .document()
                .diagnostic(&pointer, "choose a state key without /, ., # or backslash"));
        }
        let new = parent.child(key);
        let mut doc = self.retarget(path, &new)?;
        if self
            .projection()
            .state(&parent)
            .and_then(|s| s.initial.as_ref())
            == Some(path)
        {
            doc = doc.set(
                &initial_pointer(&doc, &self.state_pointer(&parent)?),
                json!(key),
            )?;
        }
        self.edit(|_| doc.rename(&pointer, key))?;
        self.select(&new);
        Ok(())
    }

    /// Repair only edges that rely on the old location. Explicit IDs stay
    /// fixed. Edges inside a moved subtree keep their relative targets.
    pub(super) fn retarget(&self, old: &NodePath, new: &NodePath) -> Result<Document, Diagnostic> {
        let mut doc = self.document().clone();
        let moved = |path: &NodePath| {
            if !within(path, old) {
                return path.clone();
            }
            let mut result = new.clone();
            for key in &path.ids()[old.ids().len()..] {
                result.push(key);
            }
            result
        };
        for path in self
            .projection()
            .invocations
            .values()
            .filter(|path| path.is_within(old))
        {
            let key = child("/meta/bruk/telemetry/steps", &path.to_string());
            if doc.authored().pointer(&key).is_some() {
                doc = doc.rename(&key, &moved(path).to_string())?;
            }
        }
        for edge in &self.projection().transitions {
            let pointer = child(&edge.pointer, "target");
            let Some(raw) = self.document().machine().pointer(&pointer) else {
                continue;
            };
            let items = raw
                .as_array()
                .map_or(std::slice::from_ref(raw), Vec::as_slice);
            if items.len() != edge.to.len() {
                return Err(doc.diagnostic(&pointer, "resolve this target before moving a state"));
            }
            for (i, (item, to)) in items.iter().zip(&edge.to).enumerate() {
                let from = moved(&edge.from);
                let target = moved(to);
                let text = item.as_str().unwrap_or_default();
                let explicit = self.projection().state(to).and_then(|s| s.id.as_deref());
                if text.starts_with('#') && (explicit.is_some() || target == *to) {
                    continue;
                }
                if target == *to && from == edge.from {
                    continue;
                }
                let reference = if !text.starts_with('#')
                    && !from.is_empty()
                    && parent(&from) == parent(&target)
                    && !target.is_empty()
                {
                    target.id().unwrap().to_owned()
                } else if let Some(id) = explicit {
                    format!("#{id}")
                } else {
                    format!(
                        "#{}",
                        std::iter::once(doc.id())
                            .chain(target.ids().iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join(".")
                    )
                };
                let at = if raw.is_array() {
                    format!("{pointer}/{i}")
                } else {
                    pointer.clone()
                };
                doc = doc.set(&at, json!(reference))?;
            }
        }
        Ok(doc)
    }

    pub fn add_invocation(
        &mut self,
        path: &NodePath,
        src: &str,
        id: &str,
    ) -> Result<(), Diagnostic> {
        let at = child(&self.state_pointer(path)?, "invoke");
        self.registry()
            .resolve(src)
            .map_err(|e| self.document().diagnostic(&at, e))?;
        if self.projection().state(path).unwrap().kind == StateKind::Final {
            return Err(self
                .document()
                .diagnostic(&at, "a final state cannot invoke work"));
        }
        self.check_id(&at, id)?;
        self.edit(|doc| doc.append_object(&at, json!({"id":id,"src":src,"input":{}})))
    }

    pub(super) fn check_id(&self, at: &str, id: &str) -> Result<(), Diagnostic> {
        if id.trim().is_empty()
            || id.contains('/')
            || id.chars().any(char::is_control)
            || sites(self.document().machine())
                .iter()
                .any(|site| site.kind == Kind::Invoke && site.value["id"] == id)
        {
            return Err(self.document().diagnostic(
                &child(at, "id"),
                "enter a unique, nonempty invocation ID without /",
            ));
        }
        Ok(())
    }

    pub fn rename_invocation(&mut self, pointer: &str, id: &str) -> Result<(), Diagnostic> {
        let at = child(pointer, "id");
        let old = self
            .document()
            .machine()
            .pointer(&at)
            .and_then(Value::as_str)
            .unwrap_or_default();
        if old == id && !id.trim().is_empty() {
            return Ok(());
        }
        self.check_id(pointer, id)?;
        let mut doc = self.document().set(&at, json!(id))?;
        if !old.is_empty()
            && let Some(path) = self.projection().invocations.get(old)
        {
            if let Some(interface) = &self.document().metadata().artifacts {
                for (name, file) in &interface.outputs {
                    if let Some(source) = &file.from {
                        let field = format!("/meta/bruk/artifacts/outputs/{name}/from");
                        let mut text = source.clone();
                        let error = |e| self.document().diagnostic(&field, e);
                        Expression::parse(source)
                            .map_err(error)?
                            .rename_step(&mut text, 0, old, id)
                            .map_err(error)?;
                        if text != *source {
                            doc = doc.set(&field, json!(text))?;
                        }
                    }
                }
            }
            let state = parent(path);
            let step = child("/meta/bruk/telemetry/steps", &path.to_string());
            if doc.authored().pointer(&step).is_some() {
                doc = doc.rename(&step, &state.child(id).to_string())?;
            }
            for site in sites(self.document().machine()) {
                let suffix = match site.kind {
                    Kind::State => "/meta/bruk/on_completion",
                    Kind::Transition { .. } => "/meta/bruk/emit",
                    Kind::Invoke => "/input",
                    Kind::Action => "/params/value",
                    Kind::Output => "",
                    Kind::Guard => "/params/expr",
                };
                let field = format!("{}{suffix}", site.pointer);
                let Some(value) = site.value.pointer(suffix) else {
                    continue;
                };
                let error = |e| self.document().diagnostic(&field, e);
                if site.kind == Kind::Guard {
                    if let Some(source) = value.as_str() {
                        let mut expression = source.to_owned();
                        Expression::parse(source)
                            .map_err(error)?
                            .rename_step(&mut expression, 0, old, id)
                            .map_err(error)?;
                        if expression != source {
                            doc = doc.set(&field, json!(expression))?;
                        }
                    }
                } else {
                    if site.kind == Kind::Invoke
                        && site.value["src"]
                            .as_str()
                            .and_then(|src| self.registry().resolve(src).ok())
                            .is_some_and(|d| d.accepts_artifacts())
                        && let Some(inputs) = value["artifacts"]["inputs"].as_object()
                    {
                        for (name, spec) in inputs {
                            if let Some(source) = spec["from"].as_str() {
                                let mut text = source.to_owned();
                                Expression::parse(source)
                                    .map_err(error)?
                                    .rename_step(&mut text, 0, old, id)
                                    .map_err(error)?;
                                if text != source {
                                    let at = child(&format!("{field}/artifacts/inputs"), name);
                                    doc = doc.set(&child(&at, "from"), json!(text))?;
                                }
                            }
                        }
                    }
                    let template = Template::parse(value).map_err(error)?;
                    for (sub, text) in template.rename_step(old, id).map_err(error)? {
                        doc = doc.set(&format!("{field}{sub}"), json!(text))?;
                    }
                }
            }
            // Change the key after repairing expressions beneath it.
            let completion = child(
                &format!("{}/meta/bruk/on_completion", self.state_pointer(&state)?),
                old,
            );
            if doc.authored().pointer(&completion).is_some() {
                doc = doc.rename(&completion, id)?;
            }
        }
        self.edit(|_| Ok(doc))
    }
}

pub(super) fn within(path: &NodePath, root: &NodePath) -> bool {
    path == root || path.is_within(root)
}

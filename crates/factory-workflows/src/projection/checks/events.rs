//! Event metadata lives on executable sites, never inside operation inputs.
//! A completion belongs to an invocation in its own state. Transition
//! bindings belong to a single ordered alternative, including targetless
//! routes. An observation cannot introduce a new route.
use super::*;
use crate::{
    events::{self, Attachment, Field, FieldType, OccurrenceKind, Provenance},
    step_context::is_untrusted_run_input,
};
use serde_json::Value;

impl Reads<'_> {
    pub(super) fn check_events(&self, view: &mut Projection, sites: &[Site<'_>]) {
        if let Some(schema) = &self.doc.metadata().telemetry {
            for path in schema.steps.keys() {
                if !view.invocations.values().any(|id| id.to_string() == *path) {
                    let at = child(&format!("{}/steps", events::DECLARATIONS), path);
                    view.errors
                        .push(self.doc.diagnostic(&at, "expected a local invocation path"));
                }
            }
        }
        for site in sites {
            if !matches!(site.kind, Kind::State | Kind::Transition { .. }) {
                continue;
            }
            let meta = &site.value["meta"]["bruk"];
            if meta.is_null() && site.value.get("initial").is_none() {
                continue;
            }
            let base = format!("{}/meta/bruk", site.pointer);
            if meta.get("emit").is_some() || meta.get("on_completion").is_some() {
                for key in [
                    "recipient",
                    "destination",
                    "endpoint",
                    "exporter",
                    "routing",
                    "run.metadata",
                ] {
                    if meta.get(key).is_some() {
                        view.errors.push(self.doc.diagnostic(
                            &child(&base, key),
                            "workflow events cannot set host metadata or delivery",
                        ));
                    }
                }
            }
            match &site.kind {
                Kind::State => {
                    if meta.get("emit").is_some() {
                        view.errors.push(
                            self.doc
                                .diagnostic(&child(&base, "emit"), "emit belongs on a transition"),
                        );
                    }
                    for key in ["emit", "on_completion", "telemetry"] {
                        let path = format!("/initial/meta/bruk/{key}");
                        if site.value.pointer(&path).is_some() {
                            view.errors.push(self.doc.diagnostic(
                                &format!("{}{path}", site.pointer),
                                "initial routes cannot declare or emit workflow events",
                            ));
                        }
                    }
                    if !site.state.is_empty() && meta.get("telemetry").is_some() {
                        view.errors.push(self.doc.diagnostic(
                            &child(&base, "telemetry"),
                            "declare workflow events at the machine root",
                        ));
                    }
                    let Some(completions) = meta.get("on_completion") else {
                        continue;
                    };
                    let at = child(&base, "on_completion");
                    let Some(map) = completions.as_object() else {
                        view.errors.push(
                            self.doc.diagnostic(
                                &at,
                                "expected a mapping from invocation IDs to events",
                            ),
                        );
                        continue;
                    };
                    for (id, events) in map {
                        let at = child(&at, id);
                        let Some(invocation) = sites.iter().find(|s| {
                            s.kind == Kind::Invoke && s.state == site.state && s.value["id"] == *id
                        }) else {
                            view.errors.push(
                                self.doc
                                    .diagnostic(&at, "expected an invocation in this state"),
                            );
                            continue;
                        };
                        self.attach(view, sites, invocation, &at, events);
                    }
                }
                Kind::Transition { trigger, .. } => {
                    for key in ["telemetry", "on_completion"] {
                        if meta.get(key).is_some() {
                            view.errors.push(
                                self.doc
                                    .diagnostic(&child(&base, key), "use emit on a transition"),
                            );
                        }
                    }
                    if let Some(events) = meta.get("emit") {
                        let at = child(&base, "emit");
                        if trigger == "choice" || site.value.get("reject").is_some() {
                            view.errors.push(
                                self.doc
                                    .diagnostic(&at, "expected an action-bearing transition"),
                            );
                        } else {
                            self.attach(view, sites, site, &at, events);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn attach(
        &self,
        view: &mut Projection,
        sites: &[Site<'_>],
        site: &Site<'_>,
        at: &str,
        events: &Value,
    ) {
        let Some(events) = events.as_object() else {
            view.errors.push(
                self.doc
                    .diagnostic(at, "expected a mapping from declared event names to fields"),
            );
            return;
        };
        let (kind, invoke, completed) = match &site.kind {
            Kind::Invoke => (
                OccurrenceKind::Completion,
                site.value["id"].as_str(),
                site.value["id"].as_str(),
            ),
            Kind::Transition { trigger, invoke_id } => (
                OccurrenceKind::Transition,
                invoke_id.as_deref(),
                invoke_id.as_deref().filter(|_| trigger == "onDone"),
            ),
            _ => return,
        };
        for (name, raw) in events {
            let pointer = child(at, name);
            let Some(spec) = self
                .doc
                .metadata()
                .telemetry
                .as_ref()
                .and_then(|d| d.events.get(name))
            else {
                view.errors.push(
                    self.doc
                        .diagnostic(&pointer, "undeclared or reserved workflow event"),
                );
                continue;
            };
            let Some(fields) = raw.as_object() else {
                view.errors.push(
                    self.doc
                        .diagnostic(&pointer, "expected an event field mapping"),
                );
                continue;
            };
            let before = view.errors.len();
            let mut bindings = BTreeMap::new();
            for (key, value) in fields {
                let field = child(&pointer, key);
                let Some(spec) = spec.fields.get(key) else {
                    view.errors.push(
                        self.doc
                            .diagnostic(&field, "undeclared or reserved event field"),
                    );
                    continue;
                };
                if spec.optional && value.is_null() {
                    continue;
                }
                let result = Expression::binding(value).and_then(|expr| {
                    self.check_binding(
                        &mut Route {
                            view,
                            sites,
                            site,
                            at: &field,
                            completed,
                        },
                        spec,
                        &expr,
                    )?;
                    Ok(expr)
                });
                match result {
                    Ok(expr) => {
                        bindings.insert(key.clone(), expr);
                    }
                    Err(reason) => view.errors.push(self.doc.diagnostic(&field, reason)),
                }
            }
            for (key, spec) in &spec.fields {
                if !spec.optional && !fields.contains_key(key) {
                    view.errors.push(
                        self.doc
                            .diagnostic(&child(&pointer, key), "missing required event field"),
                    );
                }
            }
            if view.errors.len() == before {
                // Provenance comes from the resolved sources. A later
                // comparison of an agent's output is still a claim. Never
                // promote an authored category or formula to a host fact.
                let sources = bindings
                    .values()
                    .flat_map(Expression::references)
                    .filter_map(|path| (path.first()?.as_str() == "steps").then(|| path[1].clone()))
                    .chain(completed.map(str::to_owned))
                    .filter_map(|id| self.descriptors.get(id.as_str()).map(|d| &d.operation))
                    .collect::<Vec<_>>();
                let provenance = if sources.contains(&&Operation::Agent) {
                    Provenance::AgentClaim
                } else if sources.contains(&&Operation::Gate) {
                    Provenance::OperatorChoice
                } else if kind == OccurrenceKind::Completion
                    && bindings.is_empty()
                    && sources.contains(&&Operation::Shell)
                {
                    Provenance::HostObservation
                } else {
                    Provenance::WorkflowAssertion
                };
                view.attachments.push(Attachment {
                    state: site.state.clone(),
                    pointer,
                    target: site.pointer.clone(),
                    invoke: invoke.map(str::to_owned),
                    kind,
                    provenance,
                    name: name.clone(),
                    declaration: spec.clone(),
                    bindings,
                });
            }
        }
    }

    fn check_binding(
        &self,
        route: &mut Route<'_, '_>,
        spec: &Field,
        expr: &Expression,
    ) -> Result<(), &'static str> {
        if spec.kind == FieldType::ArtifactVersion
            && expr.artifact_source().is_none()
            && expr.artifact_input().is_none()
        {
            return Err(
                "expected one direct steps.ID.artifacts.NAME or inputs.artifacts.NAME selector",
            );
        }
        if expr.references().is_empty() {
            return expr
                .evaluate(&Value::Null)
                .ok()
                .and_then(|v| events::sample(spec, &v))
                .map(|_| ())
                .ok_or("invalid literal for this event field");
        }
        let ty = expr.binding_type(&mut |path| self.event_source(route, path, spec.kind))?;
        match (ty, spec.kind) {
            (Some(Type::Number), FieldType::Count | FieldType::Reference)
            | (Some(Type::Bool), FieldType::Boolean)
            | (Some(Type::Text), FieldType::Category | FieldType::ArtifactVersion) => Ok(()),
            _ => Err("incompatible event field type"),
        }
    }

    fn event_source(
        &self,
        route: &mut Route<'_, '_>,
        path: &[String],
        kind: FieldType,
    ) -> Result<Type, &'static str> {
        const PRIVATE: &str = "source is private or unsupported for workflow events";
        const MISSING: &str = "source unavailable on this route";
        let [root, key, rest @ ..] = path else {
            return Err(PRIVATE);
        };
        if root == "context" {
            // Only counters with a known initial type and counter-only
            // writers. Never allow an assignment to smuggle private output.
            if !rest.is_empty()
                || !self.doc.machine()["context"][key].is_u64()
                || route.sites.iter().any(|s| {
                    s.kind == Kind::Action
                        && s.value["params"]["field"]
                            .as_str()
                            .and_then(|f| f.split('.').next())
                            == Some(key)
                        && !matches!(
                            s.value["type"].as_str(),
                            Some("bruk.increment" | "bruk.reset")
                        )
                })
            {
                return Err(PRIVATE);
            }
            return Ok(Type::Integer);
        }
        let current = if root == "steps" {
            if route.completed != Some(key)
                && !self
                    .guaranteed
                    .get(&route.site.state)
                    .is_some_and(|ids| ids.contains(key))
            {
                return Err(MISSING);
            }
            Some(key.as_str())
        } else if root == "event" && key == "output" {
            Some(route.completed.ok_or(MISSING)?)
        } else if root == "inputs" && !is_untrusted_run_input(key) {
            None
        } else {
            return Err(PRIVATE);
        };
        let ty = self
            .check_path(route.view, route.site, route.at, path, route.completed)
            .ok_or(MISSING)?;
        match ty {
            Type::Bool | Type::Integer => Ok(ty),
            Type::Text if kind == FieldType::ArtifactVersion => {
                // A module can have ordinary JSON ports named artifacts.
                let declared = if let Some(id) = current {
                    rest.len() == 2
                        && self
                            .artifacts
                            .get(id)
                            .is_some_and(|a| a.outputs.contains_key(&rest[1]))
                } else {
                    rest.len() == 1
                        && self
                            .doc
                            .metadata()
                            .artifacts
                            .as_ref()
                            .is_some_and(|a| a.inputs.contains_key(&rest[0]))
                };
                declared.then_some(ty).ok_or(PRIVATE)
            }
            Type::Text
                if rest == ["choice"]
                    && current
                        .and_then(|id| self.descriptors.get(id))
                        .is_some_and(|d| d.operation == Operation::Gate) =>
            {
                Ok(ty)
            }
            _ => Err(PRIVATE),
        }
    }
}

struct Route<'a, 'd> {
    view: &'a mut Projection,
    sites: &'a [Site<'d>],
    site: &'a Site<'d>,
    at: &'a str,
    completed: Option<&'a str>,
}

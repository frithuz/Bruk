//! Bind the computation sites in place. Targets, guard order, state order,
//! invocation ids and event descriptors pass straight to the interpreter.
use super::{
    Kind, Registry, Site,
    helpers::{Action, AttemptsLeft, Backoff},
    sites,
};
use crate::{
    chart::{Diagnostic, Document, child},
    events::OccurrenceKind,
    expressions::{Expression, Template},
    machine::{Bindings, Machine},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use uuid::Uuid;

pub(super) fn code(pointer: &str) -> Value {
    json!({"@code":pointer,"@lang":"rust"})
}

fn no_inline_code(value: &Value, at: &str) -> Result<(), String> {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                no_inline_code(item, &format!("{at}/{i}"))?;
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                let path = child(at, key);
                if matches!(key.as_str(), "@code" | "@expr" | "@lang" | "@exprLang") {
                    return Err(path);
                }
                no_inline_code(item, &path)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Registry {
    pub fn compile(&self, doc: &Document) -> Result<Machine, Diagnostic> {
        if self.observer.is_some() {
            return self.compile_with_sample(doc, || 0.5);
        }
        self.compile_with_sample(doc, || {
            let bytes = *Uuid::new_v4().as_bytes();
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as f64 / u32::MAX as f64
        })
    }

    pub fn compile_with_sample(
        &self,
        doc: &Document,
        sample: impl Fn() -> f64 + Clone + Send + Sync + 'static,
    ) -> Result<Machine, Diagnostic> {
        doc.validate()?;
        let mut chart = doc.machine().clone();
        no_inline_code(&chart, "").map_err(|at| {
            doc.diagnostic(
                &at,
                "inline code is unsupported, use a named implementation",
            )
        })?;
        for key in ["actions", "guards", "actors"] {
            if chart.get(key).is_some() {
                return Err(doc.diagnostic(
                    &child("", key),
                    "use implementation names directly, without aliases",
                ));
            }
        }
        let trusted = doc
            .metadata()
            .inputs
            .iter()
            .filter(|(name, p)| {
                p.r#type == "string" && !crate::step_context::is_untrusted_run_input(name)
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut bindings = Bindings::default();
        let initial = chart.get("context").cloned().unwrap_or(json!({}));
        if !initial.is_object() {
            return Err(doc.diagnostic("/context", "expected an object"));
        }
        bindings.context("start", move |input| {
            Ok(json!({"context":initial,"inputs":input,"steps":{}}))
        });
        chart["context"] = code("start");
        let view = Arc::new(crate::projection::Projection::inspect(doc, self));
        let scopes = Arc::new(super::scope::scopes(&view));
        for (name, spec) in &doc.metadata().delays {
            let delay = Backoff::parse(spec)
                .map_err(|msg| doc.diagnostic(&child("/meta/bruk/delays", name), msg))?;
            let sample = sample.clone();
            let scopes = Arc::clone(&scopes);
            bindings.delay(name, move |ctx, _| {
                let scope = ctx["delayScope"]
                    .as_str()
                    .and_then(|at| scopes.get(at))
                    .ok_or("Missing scope for named delay")?;
                delay.millis(&scope.read(ctx, &Value::Null)["context"], sample())
            });
        }
        let declarations = sites(doc.machine());
        for site in &declarations {
            let scope = &scopes[&site.state.to_string()];
            if super::parallel::bind(site, &declarations, scope, &mut chart, &mut bindings)
                .map_err(|message| doc.diagnostic(&site.pointer, message))?
            {
                continue;
            }
            self.bind_site(site, scope.clone(), &trusted, &mut chart, &mut bindings)
                .map_err(|message| {
                    let (suffix, detail) = message
                        .split_once(": ")
                        .filter(|(k, _)| k.starts_with('/'))
                        .unwrap_or(("", &message));
                    doc.diagnostic(&format!("{}{suffix}", site.pointer), detail)
                })?;
        }
        view.validate()?;
        super::trace::instrument(&view, &mut chart);
        // Instrument original route pointers before scope rewrites a
        // guarded onDone object to an array and adds its fallback.
        if let Some(policy) = &self.policy {
            super::events::instrument(
                OccurrenceKind::Transition,
                policy,
                &view,
                &scopes,
                &mut chart,
                &mut bindings,
            );
        }
        super::scope::instrument(self, &declarations, &scopes, &mut chart, &mut bindings);
        if let Some(policy) = &self.policy {
            super::events::instrument(
                OccurrenceKind::Completion,
                policy,
                &view,
                &scopes,
                &mut chart,
                &mut bindings,
            );
        }
        Machine::compile(&chart, &bindings)
            .map(|m| m.with_projection(view, self.observer.clone(), self.policy.clone()))
            .map_err(|e| doc.diagnostic("", e))
    }

    fn bind_site(
        &self,
        site: &Site<'_>,
        scope: super::scope::Scope,
        trusted: &BTreeSet<String>,
        chart: &mut Value,
        bindings: &mut Bindings,
    ) -> Result<(), String> {
        let ptr = site.pointer.clone();
        let value = site.value;
        let node = chart.pointer_mut(&ptr).ok_or("missing source object")?;
        match &site.kind {
            Kind::State => {
                if value.get("route").is_some() {
                    return Err("/route: use explicit guarded transitions".into());
                }
            }
            Kind::Transition { .. } => {
                if value.get("context").is_some() {
                    return Err(
                        "/context: update context with an explicit bruk.assign action".into(),
                    );
                }
            }
            Kind::Invoke => {
                let src = value["src"]
                    .as_str()
                    .ok_or("/src: expected a named source")?;
                let descriptor = self.resolve(src).map_err(|e| format!("/src: {e}"))?.clone();
                let input = value.get("input").cloned().unwrap_or(json!({}));
                descriptor
                    .validate(&input, trusted)
                    .map_err(|e| format!("/input{e}"))?;
                let files = descriptor.artifacts(&input)?.unwrap_or_default().inputs;
                let template = Template::parse(&input).map_err(|e| {
                    if e.starts_with('/') {
                        format!("/input{e}")
                    } else {
                        format!("/input: {e}")
                    }
                })?;
                bindings.invoke(src)?;
                let at = format!("{ptr}/input");
                node["input"] = code(&at);
                bindings.expr(at.clone(), move |ctx, event, _| {
                    let visible = scope.read(ctx, event);
                    let mut args = template
                        .evaluate(&visible)
                        .and_then(|v| descriptor.bind(v))
                        .map_err(|e| format!("{at}: {e}"))?;
                    // Persist only visible IDs in pending work. A skipped step
                    // is handled by invoke.onError at dispatch, not as a
                    // template evaluation error in the statechart.
                    for (name, spec) in &files {
                        if let Some(id) = spec.select(&visible)
                            && (spec.version.is_none()
                                || spec.source().is_some_and(|(step, _)| {
                                    scope.visible_file(ctx, &step, id, true)
                                }))
                        {
                            args["artifact_versions"][name] = json!(id);
                        }
                    }
                    Ok(args)
                });
            }
            Kind::Output => {
                let template = Template::parse(value)?;
                *node = code(&ptr);
                bindings.expr(ptr.clone(), move |ctx, event, _| {
                    template
                        .evaluate(&scope.read(ctx, event))
                        .map_err(|e| format!("{ptr}: {e}"))
                });
            }
            Kind::Guard => {
                *node = json!({"type":ptr});
                match value["type"].as_str() {
                    Some("bruk.attempts_left") => {
                        let guard = AttemptsLeft::parse(value)?;
                        bindings.guard(ptr.clone(), move |ctx, event, _| {
                            guard
                                .evaluate(&scope.read(ctx, event)["context"])
                                .map_err(|e| format!("{ptr}: {e}"))
                        });
                    }
                    Some("bruk.when") => {
                        if value.as_object().is_none_or(|o| o.len() != 2)
                            || value["params"].as_object().is_none_or(|o| o.len() != 1)
                        {
                            return Err("expected only type and params.expr".into());
                        }
                        let source = value["params"]["expr"]
                            .as_str()
                            .ok_or("/params/expr: expected an expression")?;
                        let guard =
                            Expression::parse(source).map_err(|e| format!("/params/expr: {e}"))?;
                        bindings.guard(ptr.clone(), move |ctx, event, _| {
                            guard
                                .evaluate(&scope.read(ctx, event))
                                .and_then(|v| {
                                    v.as_bool()
                                        .ok_or_else(|| "guard must return a boolean".into())
                                })
                                .map_err(|e| format!("{ptr}/params/expr: {e}"))
                        });
                    }
                    _ => return Err("/type: expected bruk.when or bruk.attempts_left".into()),
                }
            }
            Kind::Action => {
                if value == &json!({"type":"bruk.recover"}) {
                    *node = json!({"type":"@xstate.emit","event":{"type":"bruk.recovered"}});
                    return Ok(());
                }
                if matches!(
                    value["type"].as_str(),
                    Some("@xstate.raise" | "@xstate.emit")
                ) {
                    if value["event"]["type"]
                        .as_str()
                        .is_some_and(|t| t.starts_with("xstate.") || t.starts_with("bruk."))
                    {
                        return Err("/event/type: reserved event".into());
                    }
                    return Ok(());
                }
                let action = Action::parse(value)?;
                let assignment = if let Action::Assign { value, .. } = &action {
                    Some(Template::parse(value)?)
                } else {
                    None
                };
                *node = code(&ptr);
                bindings.expr(ptr.clone(), move |ctx, event, _| {
                    let mut context = scope.read(ctx, event)["context"].take();
                    let mut action = action.clone();
                    if let (Some(template), Action::Assign { value, .. }) =
                        (&assignment, &mut action)
                    {
                        *value = template
                            .evaluate(&scope.read(ctx, event))
                            .map_err(|e| format!("{ptr}/params/value: {e}"))?;
                    }
                    action
                        .apply(&mut context)
                        .map_err(|e| format!("{ptr}: {e}"))?;
                    let value = action
                        .field()
                        .split('.')
                        .fold(&context, |value, key| &value[key]);
                    Ok(scope.write(ctx, format!("field/{}", action.field()), value))
                });
            }
        }
        Ok(())
    }
}

//! XState merges top-level context keys. Give each declared write its own
//! key so concurrent actions on one event cannot replace a sibling's patch.
//! Each slot holds only the latest write. On parallel entry take a single
//! read snapshot, then a region sees just its own subsequent updates.

pub(super) mod artifacts;
use super::{Kind, Registry, Site};
use crate::{
    NodePath,
    machine::Bindings,
    projection::{Projection, StateKind},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default, Clone)]
pub(super) struct Scope {
    state: NodePath,
    view: Arc<Projection>,
    /// Snapshot key and qualified lane prefix, for the nearest parallel.
    lane: Option<(String, String)>,
}

pub(super) fn scopes(view: &Arc<Projection>) -> BTreeMap<String, Scope> {
    view.states
        .iter()
        .map(|site| {
            let state = &site.path;
            let lane = view
                .states
                .iter()
                .filter(|s| s.kind == StateKind::Parallel && state.is_within(&s.path))
                .max_by_key(|s| s.path.ids().len())
                .map(|s| {
                    let owner = &state.ids()[s.path.ids().len()];
                    (format!("begin/{}", s.path), s.path.child(owner).to_string())
                });
            (
                state.to_string(),
                Scope {
                    state: state.clone(),
                    view: Arc::clone(view),
                    lane,
                },
            )
        })
        .collect()
}

impl Scope {
    pub(super) fn lane_visit(&self, raw: &Value) -> Option<u64> {
        let (key, _) = self.lane.as_ref()?;
        raw[key]["visit"].as_u64()
    }

    // Eventless guards in *every* active region are evaluated with the event
    // that triggered the turn. Identify its origin before exposing any data.
    fn sibling_event(&self, event: &Value) -> bool {
        if self.lane.is_none() {
            return false;
        }
        let origin = match event["type"].as_str() {
            Some("xstate.done.actor" | "xstate.error.actor" | "xstate.snapshot.actor") => {
                event["actorId"]
                    .as_str()
                    .and_then(|id| self.view.invocations.get(id))
                    .and_then(|path| path.ids().split_last().map(|(_, state)| state))
            }
            Some("xstate.done.state") => event["stateId"]
                .as_str()
                .and_then(|id| self.view.path(id))
                .map(NodePath::ids),
            _ => None,
        };
        let Some(origin) = origin else {
            return false;
        };
        let Some(depth) = self
            .state
            .ids()
            .iter()
            .zip(origin)
            .position(|(here, there)| here != there)
        else {
            return false;
        };
        let mut parent = self.state.clone();
        while parent.ids().len() > depth {
            parent.pop();
        }
        self.view
            .state(&parent)
            .is_some_and(|s| s.kind == StateKind::Parallel)
    }

    pub(super) fn read(&self, raw: &Value, event: &Value) -> Value {
        let mut result = self
            .lane
            .as_ref()
            .map(|(key, _)| raw[key]["base"].clone())
            .filter(Value::is_object)
            .unwrap_or_else(
                || json!({"inputs":raw["inputs"], "steps":{}, "context":raw["context"]}),
            );
        let mut writes: Vec<_> = slots(raw)
            .filter(|(_, record)| {
                let Some((key, lane)) = &self.lane else {
                    return true;
                };
                let origin = record[1].as_str().unwrap_or_default();
                record[0].as_u64() > raw[key]["revision"].as_u64()
                    && (origin == lane
                        || origin
                            .strip_prefix(lane)
                            .is_some_and(|suffix| suffix.starts_with('/')))
            })
            .collect();
        writes.sort_by_key(|(_, record)| record[0].as_u64());
        for (key, record) in writes {
            if let Some(field) = key.strip_prefix("field/") {
                let mut dest = &mut result["context"];
                for key in field.split('.') {
                    if !dest.is_object() {
                        *dest = json!({});
                    }
                    dest = &mut dest[key];
                }
                *dest = record[2].clone();
            } else if let Some(id) = key.strip_prefix("step/") {
                result["steps"][id] = record[2].clone();
            }
        }
        let mut event = event.clone();
        if self.sibling_event(&event) {
            if let Some(fields) = event.as_object_mut() {
                fields.remove("output");
                fields.remove("error");
                fields.remove("snapshot");
            }
        } else if event["type"] == "xstate.done.actor"
            && let Some(id) = event["actorId"].as_str()
        {
            // A completion guard runs before its transition actions.
            result["steps"][id] = event["output"].clone();
        }
        self.filter_files(raw, &mut result["steps"]);
        result["event"] = event;
        result
    }

    pub(super) fn write(&self, raw: &Value, key: String, value: &Value) -> Value {
        json!({"context":{(key):[revision(raw)+1, self.state, value]}})
    }
}

fn slots(raw: &Value) -> impl Iterator<Item = (&String, &Value)> {
    raw.as_object().into_iter().flatten().filter(|(key, _)| {
        key.starts_with("field/") || key.starts_with("step/") || key.starts_with("lane/")
    })
}
fn revision(raw: &Value) -> u64 {
    slots(raw)
        .filter_map(|(_, record)| record[0].as_u64())
        .max()
        .unwrap_or_default()
}

pub(super) fn project(raw: &Value) -> Value {
    let mut value = Scope::default().read(raw, &Value::Null);
    value.as_object_mut().unwrap().remove("event");
    value
}

pub(super) fn with_action(list: &mut Value, code: &Value, before: bool) {
    if !list.is_array() {
        *list = if list.is_null() {
            json!([])
        } else {
            Value::Array(vec![list.take()])
        };
    }
    let items = list.as_array_mut().unwrap();
    if before {
        items.insert(0, code.clone());
    } else {
        items.push(code.clone());
    }
}

pub(super) fn instrument(
    registry: &Registry,
    sites: &[Site<'_>],
    scopes: &BTreeMap<String, Scope>,
    chart: &mut Value,
    bindings: &mut Bindings,
) {
    bindings.project = Some(project);
    for site in sites {
        let code = super::compile::code(&site.pointer);
        let path = site.state.to_string();
        let scope = scopes[&path].clone();
        if site.kind == Kind::State
            && (site.value.get("after").is_some() || site.value["timeout"].is_string())
        {
            // The runtime schedules all this state's timers just after entry
            // and supplies only context and event to a named delay. Record
            // the scheduling scope without renaming the authored delay.
            let key = format!("delay{}", site.pointer);
            let state = chart.pointer_mut(&site.pointer).unwrap();
            with_action(&mut state["entry"], &super::compile::code(&key), false);
            bindings.expr(key, move |_, _, _| {
                Ok(json!({"context":{"delayScope":path}}))
            });
        }
        match site.kind {
            Kind::State if site.value["type"] == "parallel" => {
                let state = chart.pointer_mut(&site.pointer).unwrap();
                with_action(&mut state["entry"], &code, false);
                let key = format!("begin/{}", site.state);
                bindings.expr(&site.pointer, move |raw, event, _| {
                    let mut base = scope.read(raw, event);
                    base.as_object_mut().unwrap().remove("event");
                    let visit=raw[&key]["visit"].as_u64().unwrap_or(0).checked_add(1).ok_or("Parallel visit overflow")?;
                    Ok(json!({"context":{(key.clone()):{"base":base,"revision":revision(raw),"visit":visit}}}))
                });
            }
            Kind::Invoke => {
                let id = site.value["id"].as_str().unwrap().to_owned();
                let key = format!("step/{id}");
                let files = site.value["src"]
                    .as_str()
                    .and_then(|src| registry.resolve(src).ok())
                    .and_then(|d| d.artifacts(&site.value["input"]).ok().flatten())
                    .is_some_and(|f| !f.outputs.is_empty());
                if files {
                    // A new visit withdraws the implicit binding even if it
                    // fails, times out or is canceled without an onDone.
                    let parent = site.pointer.rsplit_once("/invoke").unwrap().0;
                    let entry = &mut chart.pointer_mut(parent).unwrap()["entry"];
                    let clear = format!("clear{}", site.pointer);
                    with_action(entry, &super::compile::code(&clear), false);
                    let (key, scope) = (key.clone(), scope.clone());
                    bindings.expr(clear, move |raw, _, _| {
                        let mut prior = raw[&key][2].clone();
                        if let Some(output) = prior.as_object_mut()
                            && output.remove("artifacts").is_some()
                        {
                            return Ok(scope.write(raw, key.clone(), &prior));
                        }
                        Ok(json!({"context":{}}))
                    });
                }
                bindings.expr(&site.pointer, move |raw, event, _| {
                    let mut patch = scope.write(raw, key.clone(), &event["output"]);
                    if files {
                        scope.record_files(raw, &id, &event["output"], &mut patch);
                    }
                    Ok(patch)
                });
                let done = &mut chart.pointer_mut(&site.pointer).unwrap()["onDone"];
                // Retain a completed result even when no transition takes it.
                if done.is_null() {
                    *done = json!({});
                }
                if !done.is_array() && done.get("guard").is_some() {
                    *done = Value::Array(vec![done.take()]);
                }
                if let Some(items) = done.as_array_mut() {
                    if items.iter().all(|item| item.get("guard").is_some()) {
                        items.push(json!({}));
                    }
                    for item in items {
                        with_action(&mut item["actions"], &code, true);
                    }
                } else {
                    with_action(&mut done["actions"], &code, true);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;

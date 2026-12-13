//! XState merges top-level context keys. Give each declared write its own
//! key so concurrent actions on one event cannot replace a sibling's patch.
//! Each slot holds only the latest write. On parallel entry take a single
//! read snapshot, then a region sees just its own subsequent updates.

use super::{Kind, Site};
use crate::{NodePath, machine::Bindings};
use serde_json::{Value, json};

#[derive(Default, Clone)]
pub(super) struct Scope {
    state: String,
    /// Snapshot key and qualified lane prefix, for the nearest parallel.
    lane: Option<(String, String)>,
}

impl Scope {
    pub(super) fn at(state: &NodePath, sites: &[Site<'_>]) -> Self {
        let lane = sites
            .iter()
            .filter(|s| {
                s.kind == Kind::State && s.value["type"] == "parallel" && state.is_within(&s.state)
            })
            .max_by_key(|s| s.state.ids().len())
            .map(|s| {
                let owner = &state.ids()[s.state.ids().len()];
                (
                    format!("begin/{}", s.state),
                    s.state.child(owner).to_string(),
                )
            });
        Self {
            state: state.to_string(),
            lane,
        }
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
        // A completion guard runs before its transition actions.
        if event["type"] == "xstate.done.actor"
            && let Some(id) = event["actorId"].as_str()
        {
            result["steps"][id] = event["output"].clone();
        }
        result["event"] = event.clone();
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

fn with_action(list: &mut Value, code: &Value, before: bool) {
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

pub(super) fn instrument(sites: &[Site<'_>], chart: &mut Value, bindings: &mut Bindings) {
    bindings.project = Some(project);
    for site in sites {
        let code = super::compile::code(&site.pointer);
        let scope = Scope::at(&site.state, sites);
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
                let key = format!("step/{}", site.value["id"].as_str().unwrap());
                bindings.expr(&site.pointer, move |raw, event, _| {
                    Ok(scope.write(raw, key.clone(), &event["output"]))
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

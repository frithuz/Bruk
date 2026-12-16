//! A picker sees settled, successful lane options. The chart owns the
//! decision to pick and the transition for an invalid or unavailable choice.

use super::{Bindings, Kind, Scope, Site, Value, code, json, parameters};
use crate::{machine::Work, registry::Operation};
use std::collections::BTreeSet;

pub(in crate::registry) fn filter(operation: &Operation, input: &mut Value) -> Result<(), String> {
    if !matches!(operation, Operation::Gate | Operation::Agent) {
        return Ok(());
    }
    let Some(options) = input.get_mut("lanes") else {
        return Ok(());
    };
    let lanes = options
        .as_array_mut()
        .ok_or("Picker needs joined lane results")?;
    let mut offered = BTreeSet::new();
    lanes.retain(|v| v["status"] == "ok");
    for lane in lanes.iter() {
        if !lane["id"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && offered.insert(s))
        {
            return Err("Picker needs unique successful lane IDs".into());
        }
    }
    if lanes.is_empty() {
        return Err("Picker has no successful lanes".into());
    }
    Ok(())
}

impl Work {
    /// Convert the pending picker to regular gate or agent arguments. Keep
    /// the original structured options in the pending request and snapshot.
    pub fn dispatch_input(&self) -> Value {
        let mut args = self.input.clone();
        if matches!(self.src.as_str(), "bruk.shell" | "bruk.agent" | "bruk.gate")
            && let Some(map) = args.as_object_mut()
        {
            map.remove("artifact_versions");
            // Conversation identities and routing belong to the workflow host.
            map.remove("conversation");
            map.remove("revise");
            if self.src != "bruk.shell" {
                map.remove("artifacts");
            }
        }
        if !matches!(self.src.as_str(), "bruk.gate" | "bruk.agent") {
            return args;
        }
        let Some(lanes) = args.as_object_mut().and_then(|map| map.remove("lanes")) else {
            return args;
        };
        if self.src == "bruk.gate" {
            args["choices"] = Value::Array(
                lanes
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|lane| {
                        let id = lane["id"].as_str().unwrap_or_default();
                        let files = lane["changes"]["files"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        json!({"id":id,"label":format!("Keep {id}"),"files":files})
                    })
                    .collect(),
            );
        }
        let prompt = args["prompt"].as_str().unwrap_or_default();
        args["prompt"] = json!(format!("{prompt}\n\nSuccessful lanes (JSON data)\n{lanes}"));
        args
    }
}

pub(super) fn bind(
    site: &Site<'_>,
    scope: Scope,
    chart: &mut Value,
    bindings: &mut Bindings,
) -> Result<(), String> {
    let ptr = &site.pointer;
    let value = site.value;
    let guard = site.kind == Kind::Guard;
    let (_, field) = parameters(
        value,
        if guard {
            "bruk.valid_pick"
        } else {
            "bruk.pick"
        },
        &[],
    )?;
    let node = chart.pointer_mut(ptr).ok_or("Missing picker binding")?;
    if guard {
        *node = json!({"type":ptr});
        bindings.guard(ptr, move |raw, event, _| {
            Ok(selection(&scope.read(raw, event), &field).is_some())
        });
    } else {
        *node = code(ptr);
        bindings.expr(ptr, move |raw, event, _| {
            let selected = selection(&scope.read(raw, event), &field)
                .ok_or("Expected a successful lane ID")?;
            let mut patch = scope.write(raw, format!("field/{field}"), &selected);
            super::super::scope::artifacts::pick_files(raw, &mut patch, &field, &selected);
            Ok(patch)
        });
    }
    Ok(())
}

fn selection(values: &Value, field: &str) -> Option<Value> {
    let response = &values["event"]["output"];
    if response["exit_code"].as_i64().is_some_and(|exit| exit != 0) {
        return None;
    }
    let id = response
        .get("choice")
        .unwrap_or(&response["output"])
        .as_str()?
        .trim();
    let mut result = field
        .split('.')
        .try_fold(&values["context"], |v, k| v.get(k))?
        .clone();
    let chosen = result["lanes"]
        .as_array()?
        .iter()
        .find(|v| v["id"] == id && v["status"] == "ok")?;
    result["output"] = chosen["output"].clone();
    result["picked"] = json!(id);
    result["kept"] = json!([id]);
    Some(result)
}

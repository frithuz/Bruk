//! A visible step result and a saved context ID must obey the same lane
//! boundary. Keep the producing lane visits and the actual join decisions
//! outside user context, so an assignment to `kept` cannot publish a file.
use super::{Scope, StateKind};
use crate::NodePath;
use serde_json::{Value, json};

impl Scope {
    pub(super) fn record_files(&self, raw: &Value, id: &str, output: &Value, patch: &mut Value) {
        let Some(files) = output["artifacts"].as_object() else {
            return;
        };
        if self.lane.is_none() || files.is_empty() {
            return;
        }
        let mut lanes = vec![];
        for state in &self.view.states {
            let block = &state.path;
            if state.kind == StateKind::Parallel && self.state.is_within(block) {
                let lane = &self.state.ids()[block.ids().len()];
                let visit = &raw[format!("begin/{block}")]["visit"];
                lanes.push(json!([block, visit, lane]));
                patch["context"][format!("files/{block}")] = visit.clone();
            }
        }
        for version in files.values().filter_map(Value::as_str) {
            patch["context"][format!("file/{id}/{version}")] = json!(lanes);
        }
    }

    pub(in crate::registry) fn visible_file(
        &self,
        raw: &Value,
        id: &str,
        version: &str,
        pinned: bool,
    ) -> bool {
        let Some(lanes) = raw[format!("file/{id}/{version}")].as_array() else {
            return true;
        };
        lanes.iter().all(|entry| {
            let (Some(block), Some(visit), Some(lane)) =
                (entry[0].as_str(), entry[1].as_u64(), entry[2].as_str())
            else {
                return false;
            };
            let current = raw[format!("begin/{block}")]["visit"] == visit;
            if !current && !pinned {
                return false;
            }
            let Ok(path) = block.parse::<NodePath>() else {
                return false;
            };
            if current && self.state.is_within(&path) {
                return self.state.ids()[path.ids().len()] == lane;
            }
            raw[format!("kept/{block}/{visit}")]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == lane))
        })
    }

    pub(super) fn filter_files(&self, raw: &Value, steps: &mut Value) {
        let Some(steps) = steps.as_object_mut() else {
            return;
        };
        for (id, result) in steps {
            let Some(output) = result.as_object_mut() else {
                continue;
            };
            if let Some(files) = output.get_mut("artifacts").and_then(Value::as_object_mut) {
                let count = files.len();
                files.retain(|_, value| {
                    value
                        .as_str()
                        .is_none_or(|v| self.visible_file(raw, id, v, false))
                });
                if count > 0 && files.is_empty() {
                    output.remove("artifacts");
                }
            }
        }
    }
}

pub(in crate::registry) fn join_files(
    raw: &Value,
    patch: &mut Value,
    block: &NodePath,
    field: &str,
    joined: &Value,
    pick: bool,
) {
    let Some(visit) = raw[format!("files/{block}")].as_u64() else {
        return;
    };
    if raw[format!("begin/{block}")]["visit"] != visit {
        return;
    }
    let key = format!("kept/{block}/{visit}");
    patch["context"][&key] = joined["kept"].clone();
    if pick {
        let revision = &patch["context"][format!("field/{field}")][0];
        let ticket = json!([key, revision]);
        patch["context"][format!("picker/{field}")] = ticket;
    }
}

pub(in crate::registry) fn pick_files(
    raw: &Value,
    patch: &mut Value,
    field: &str,
    selected: &Value,
) {
    let ticket = &raw[format!("picker/{field}")];
    if let Some(key) = ticket[0].as_str()
        && ticket[1] == raw[format!("field/{field}")][0]
        && raw[format!("field/{field}")][2]["successful"]
            .as_array()
            .is_some_and(|ids| ids.contains(&selected["picked"]))
    {
        patch["context"][key] = selected["kept"].clone();
    }
}

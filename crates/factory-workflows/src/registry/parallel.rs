//! Native parallel regions determine entry, exit and completion. Named
//! actions record a terminal result and publish a snapshot at the join.
//! Lane records stay out of the expression scope until explicitly joined.

use super::{Kind, Site, compile::code, helpers::parameters, scope::Scope};
use crate::{NodePath, expressions::Template, machine::Bindings};
use serde_json::{Value, json};

pub(super) mod picker;

pub(super) fn bind(
    site: &Site<'_>,
    sites: &[Site<'_>],
    scope: &Scope,
    chart: &mut Value,
    bindings: &mut Bindings,
) -> Result<bool, String> {
    if matches!(
        (&site.kind, site.value["type"].as_str()),
        (Kind::Guard, Some("bruk.valid_pick")) | (Kind::Action, Some("bruk.pick"))
    ) {
        picker::bind(site, scope.clone(), chart, bindings)?;
        return Ok(true);
    }
    if site.kind == Kind::Guard {
        if site.value["type"] == "bruk.has_conflicts" {
            if site.value.as_object().is_none_or(|o| o.len() != 1) {
                return Err("bruk.has_conflicts takes no arguments".into());
            }
            if !sites.iter().any(|s| {
                s.kind == Kind::Invoke
                    && s.value["src"] == "bruk.merge"
                    && site.pointer.starts_with(&format!("{}/onDone/", s.pointer))
            }) {
                return Err("bruk.has_conflicts belongs on a merge completion transition".into());
            }
            bindings.guard(&site.pointer, |_, event, _| {
                event["output"]["conflicts"]
                    .as_array()
                    .map(|files| !files.is_empty())
                    .ok_or_else(|| "Missing conflict list".into())
            });
            *chart
                .pointer_mut(&site.pointer)
                .ok_or("Missing conflict guard")? = json!({"type":site.pointer});
            return Ok(true);
        }
        let status = match site.value["type"].as_str() {
            Some("bruk.lane_succeeded") => "ok",
            Some("bruk.lane_failed") => "failed",
            _ => return Ok(false),
        };
        if site.value.as_object().is_none_or(|o| o.len() != 1) {
            return Err("Lane status guards take no arguments".into());
        }
        let group = Group::owner(&site.state, sites)?;
        bindings.guard(&site.pointer, move |raw, _, _| {
            Ok(group.members.iter().any(|id| {
                group
                    .record(raw, id)
                    .is_some_and(|(_, v)| v["status"] == status)
            }))
        });
        *chart
            .pointer_mut(&site.pointer)
            .ok_or("Missing lane guard")? = json!({"type":site.pointer});
        return Ok(true);
    }
    if site.kind != Kind::Action {
        return Ok(false);
    }
    let scope = scope.clone();
    let ptr = &site.pointer;
    let value = site.value;
    match value["type"].as_str() {
        Some("bruk.lane") => {
            let nearest = sites
                .iter()
                .rev()
                .find(|s| {
                    s.kind == Kind::State
                        && s.value["type"] == "parallel"
                        && site.state.is_within(&s.state)
                })
                .ok_or("bruk.lane needs a parallel region")?;
            let index = nearest.state.ids().len();
            let id = site.state.ids()[index].clone();
            let state = sites
                .iter()
                .find(|s| s.kind == Kind::State && s.state == site.state)
                .ok_or("Invalid lane state")?;
            if state.value["type"] != "final"
                || !ptr.starts_with(&format!("{}/entry", state.pointer))
                || site.state.ids().len() > index + 2
            {
                return Err("bruk.lane belongs in the entry of a region final state".into());
            }
            if value.as_object().is_none_or(|m| m.len() != 2)
                || value["params"]
                    .as_object()
                    .is_none_or(|m| m.keys().any(|k| !matches!(k.as_str(), "status" | "value")))
            {
                return Err("expected only params.status and params.value".into());
            }
            let status = match value["params"]["status"].as_str() {
                Some("ok") => "ok",
                Some("failed") => "failed",
                _ => return Err("/params/status: expected ok or failed".into()),
            };
            let template = Template::parse(&value["params"]["value"])?;
            let key = format!("lane/{}", nearest.state.child(&id));
            bindings.expr(ptr, move |raw, event, _| {
                let value = template.evaluate(&scope.read(raw, event))?;
                let output = value.get("output").unwrap_or(&value);
                let record =
                    json!({"id":id,"status":status,"output":output,"changes":value["changes"]});
                Ok(scope.write(raw, key.clone(), &record))
            });
        }
        Some("bruk.join") => {
            let (params, field) = parameters(value, "bruk.join", &["policy"])?;
            let policy = match params.get("policy") {
                None => Policy::All,
                Some(v) if v == "all" => Policy::All,
                Some(v) if v == "first" => Policy::First,
                Some(v) if v == "cancel" => Policy::Cancel,
                Some(v) if v == "pick" => Policy::Pick,
                _ => return Err("Expected join policy all, first, cancel or pick".into()),
            };
            let block = Group::owner(&site.state, sites)?;
            let transition = sites
                .iter()
                .find(|s| {
                    s.state == site.state
                        && matches!(
                            s.kind,
                            Kind::Transition {
                                invoke_id: None,
                                ..
                            }
                        )
                        && ptr.starts_with(&format!("{}/actions", s.pointer))
                })
                .ok_or("A join is an action on the parallel completion or early exit transition")?;
            let complete =
                matches!(&transition.kind,Kind::Transition{trigger,..} if trigger=="onDone");
            if !complete
                && !matches!(
                    (policy, transition.value["guard"]["type"].as_str()),
                    (Policy::First, Some("bruk.lane_succeeded"))
                        | (Policy::Cancel, Some("bruk.lane_failed"))
                )
            {
                return Err("An early join requires the corresponding terminal lane guard".into());
            }
            bindings.expr(ptr, move |raw, _, _| {
                let joined = block.join(raw, policy, complete);
                let mut patch = scope.write(raw, format!("field/{field}"), &joined);
                super::scope::artifacts::join_files(
                    raw,
                    &mut patch,
                    &block.path,
                    &field,
                    &joined,
                    matches!(policy, Policy::Pick),
                );
                Ok(patch)
            });
        }
        _ => return Ok(false),
    }
    *chart.pointer_mut(ptr).ok_or("Missing parallel action")? = code(ptr);
    Ok(true)
}

#[derive(Clone, Copy)]
enum Policy {
    All,
    First,
    Cancel,
    Pick,
}

struct Group {
    path: NodePath,
    members: Vec<String>,
}

impl Group {
    fn owner(path: &NodePath, sites: &[Site<'_>]) -> Result<Self, String> {
        let owner = sites
            .iter()
            .find(|s| s.kind == Kind::State && s.state == *path && s.value["type"] == "parallel")
            .ok_or("Expected an action on the owning parallel state")?;
        let members = owner.value["states"]
            .as_object()
            .ok_or("Missing parallel regions")?
            .iter()
            .filter(|(_, s)| s["type"] != "history")
            .map(|(key, _)| key.clone())
            .collect();
        Ok(Self {
            path: path.clone(),
            members,
        })
    }

    // Ignore a terminal record from a prior visit even after restore.
    fn record<'a>(&self, raw: &'a Value, id: &str) -> Option<(u64, &'a Value)> {
        let start = raw[format!("begin/{}", self.path)]["revision"].as_u64()?;
        let slot = &raw[format!("lane/{}", self.path.child(id))];
        let revision = slot[0].as_u64()?;
        (revision > start).then_some((revision, &slot[2]))
    }

    fn join(&self, raw: &Value, policy: Policy, complete: bool) -> Value {
        let mut lanes = Vec::new();
        let mut successful = vec![];
        let mut winner = None;
        for id in &self.members {
            let (revision, lane) = if let Some((revision, value)) = self.record(raw, id) {
                (revision, value.clone())
            } else {
                // A region with no output participates in a normal join.
                // Only unfinished regions are marked stopped on early exit.
                (
                    u64::MAX,
                    json!({"id":id,"status":if complete{"ok"}else{"stopped"},"output":null,"changes":null}),
                )
            };
            if lane["status"] == "ok" {
                successful.push(id);
                if winner.is_none_or(|(first, _)| revision < first) {
                    winner = Some((revision, id));
                }
            }
            lanes.push(lane);
        }
        let kept = match policy {
            Policy::First => winner.into_iter().map(|(_, id)| id).collect(),
            Policy::All | Policy::Cancel if successful.len() == lanes.len() => successful.clone(),
            _ => vec![],
        };
        let ok = match policy {
            Policy::Pick => !successful.is_empty(),
            _ => !kept.is_empty() || lanes.is_empty(),
        };
        json!({"status":if ok{"ok"}else{"failed"},"lanes":lanes,"successful":successful,"kept":kept})
    }
}

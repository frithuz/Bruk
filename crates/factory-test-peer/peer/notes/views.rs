use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use super::{Rpc, error};

#[derive(Default)]
enum Import {
    #[default]
    Pending,
    Offline,
    Invalid,
    Done,
}

#[derive(Default)]
pub(super) struct Views {
    pins: HashMap<String, HashSet<String>>,
    read: bool,
    import: Import,
}

fn string(value: &Value) -> Result<&str> {
    value.as_str().context("missing UI context")
}

fn text(value: impl AsRef<str>) -> Value {
    json!({"kind":"text","text":value.as_ref()})
}

pub(super) fn command(request: &Value) -> Result<Value> {
    let context = &request["context"];
    let mut message = format!(
        "{} from {} on {}",
        string(&request["command"])?,
        string(&request["source"])?,
        string(&context["view"])?
    );
    if request["command"] == "report" {
        message.push_str(&format!(
            " for {} ({})",
            string(&context["project"]["name"])?,
            string(&context["run_state"])?
        ));
    }
    Ok(json!({"message":message}))
}

impl Views {
    pub(super) fn render(&mut self, request: &Value) -> Result<Value> {
        let view = string(&request["view"])?;
        let context = &request["context"];
        if view == "inbox" {
            return Ok(json!({"result":{"nodes":[
                text(if self.read {"All caught up"}else{"One unread note"}),
                {"kind":"button","label":"Mark Read","action_id":"read"}
            ]}}));
        }
        let project = string(&context["project"]["name"])?;
        let pins = self.pins.entry(project.into()).or_default();
        if view == "pins" {
            return Ok(
                json!({"result":{"nodes":[text(format!("{project} pins: {}",pins.len()))]}}),
            );
        }
        let step = string(&context["step"]["name"])?;
        if view == "task" {
            ensure!(
                context["step"]["kind"] == "agent_task",
                "unexpected inspector step"
            );
            return Ok(json!({"result":{"nodes":[
                {"kind":"toggle","action_id":"pin","label":format!("Pin {step}"),"on":pins.contains(step)},
                {"kind":"button","action_id":"share","label":"Share","disabled":!pins.contains(step)}
            ]}}));
        }
        ensure!(view == "history", "unknown Notes view");
        let mut nodes = vec![
            text(format!("Notes for {step}")),
            text(format!("Pins at last refresh: {}", pins.len())),
        ];
        match self.import {
            Import::Offline => {
                self.import = Import::Invalid;
                return Ok(error("other", "Notes service offline"));
            }
            Import::Invalid => {
                self.import = Import::Done;
                nodes =
                    vec![json!({"kind":"button","action_id":"Bad ID","label":"Invalid import"})];
            }
            Import::Done => nodes.push(text("Imported notes")),
            Import::Pending => {
                nodes.push(json!({"kind":"button","action_id":"import","label":"Import Notes"}))
            }
        }
        Ok(json!({"result":{"nodes":nodes}}))
    }

    pub(super) fn act(&mut self, action: &Value, rpc: &mut Rpc) -> Result<Value> {
        let context = &action["context"];
        let control = (string(&action["view_id"])?, string(&action["action_id"])?);
        if control == ("task", "pin") {
            ensure!(
                action["value"] == json!({"kind":"toggle","on":true}),
                "wrong toggle value"
            );
            let step = string(&context["step"]["name"])?;
            let project = string(&context["project"]["name"])?;
            self.pins
                .get_mut(project)
                .context("unrendered project")?
                .insert(step.into());
            rpc.request(1, "host.ui_refresh.refresh_view", json!({"view":"pins"}))?;
            return Ok(json!({"message":format!("Pinned {step}")}));
        }
        ensure!(
            action["value"] == json!({"kind":"press"}),
            "wrong button value"
        );
        match control {
            ("task", "share") => {
                let step = string(&context["step"]["name"])?;
                let project = string(&context["project"]["name"])?;
                ensure!(
                    self.pins
                        .get(project)
                        .is_some_and(|pins| pins.contains(step)),
                    "sharing unpinned step"
                );
                Ok(json!({"document":{"nodes":[text(format!("Shared {step}"))]}}))
            }
            ("history", "import") => {
                self.import = Import::Offline;
                Ok(json!({}))
            }
            ("inbox", "read") => {
                self.read = true;
                Ok(json!({"message":"Marked as read"}))
            }
            _ => bail!("unexpected Notes action"),
        }
    }
}

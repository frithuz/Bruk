//! The runtime bounds microsteps (maxIterations) and same-time timer
//! delivery (maxSteps). Its Actor API keeps the error code, but discards
//! SystemError::InfiniteLoop's recent state values. Attach source paths for
//! automatic transitions without persisting a second execution history.

use crate::{
    NodePath,
    registry::{Kind, sites},
};
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone)]
pub(super) struct Budget(Arc<str>);

impl Budget {
    pub fn new(chart: &Value) -> Self {
        let paths = sites(chart)
            .into_iter()
            .filter(|site| match &site.kind {
                Kind::Transition {
                    trigger,
                    invoke_id: None,
                } => {
                    matches!(trigger.as_str(), "choice" | "always" | "onDone")
                        || trigger.starts_with("after/")
                }
                Kind::Action => site.value["type"] == "@xstate.raise",
                _ => false,
            })
            .map(|site| site.state)
            .collect::<BTreeSet<NodePath>>();
        let paths = paths
            .into_iter()
            .map(|path| {
                if path.is_empty() {
                    chart["id"].as_str().unwrap_or("root").to_owned()
                } else {
                    path.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        Self(paths.into())
    }

    pub fn explain(&self, message: &str) -> String {
        if message.contains("XState error E16 (")
            || message.contains("System transition exceeded maxSteps")
        {
            format!(
                "Transition budget exhausted in one turn. Check automatic states [{}]. {message}",
                self.0
            )
        } else {
            message.to_owned()
        }
    }

    pub fn diagnostic(&self, error: &Value) -> Option<Value> {
        let message = error["message"].as_str()?;
        let detail = self.explain(message);
        if message == detail {
            return None;
        }
        let mut result = error.clone();
        result["message"] = Value::String(detail);
        Some(result)
    }
}

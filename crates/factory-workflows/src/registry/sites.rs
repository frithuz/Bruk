//! Walk only executable positions. An argument or output whose name happens
//! to be "states", "guard", or "actions" is data.
use serde_json::Value;

use crate::{NodePath, chart::child};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    State,
    Invoke,
    Transition {
        trigger: String,
        invoke_id: Option<String>,
    },
    Action,
    Guard,
    Output,
}

#[derive(Clone, Debug)]
pub struct Site<'a> {
    pub state: NodePath,
    pub pointer: String,
    pub kind: Kind,
    pub value: &'a Value,
}

pub fn sites(root: &Value) -> Vec<Site<'_>> {
    let mut result = Vec::new();
    visit(&mut result, &NodePath::new(), "", root);
    result
}

fn entries<'a>(object: &'a Value, at: &str, key: &str) -> Vec<(String, &'a Value)> {
    let field = child(at, key);
    match object.get(key) {
        None => vec![],
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| (format!("{field}/{i}"), item))
            .collect(),
        Some(item) => vec![(field, item)],
    }
}

fn visit<'a>(out: &mut Vec<Site<'a>>, path: &NodePath, at: &str, node: &'a Value) {
    let mut emit = |kind, pointer: String, value| {
        out.push(Site {
            state: path.clone(),
            pointer,
            kind,
            value,
        })
    };
    emit(Kind::State, at.into(), node);
    if let Some(value) = node.get("output") {
        emit(Kind::Output, child(at, "output"), value);
    }
    for key in ["entry", "exit"] {
        for (pointer, item) in entries(node, at, key) {
            emit(Kind::Action, pointer, item);
        }
    }
    let mut transitions = Vec::new();
    for key in ["on", "after"] {
        if let Some(items) = node[key].as_object() {
            for event in items.keys() {
                for (ptr, item) in entries(&node[key], &child(at, key), event) {
                    transitions.push((format!("{key}/{event}"), None, ptr, item));
                }
            }
        }
    }
    for key in ["always", "onDone", "onError", "onTimeout", "choice"] {
        for (ptr, item) in entries(node, at, key) {
            transitions.push((key.into(), None, ptr, item));
        }
    }
    for (pointer, invocation) in entries(node, at, "invoke") {
        emit(Kind::Invoke, pointer.clone(), invocation);
        for key in [
            "onDone",
            "onError",
            "onTimeout",
            "onSnapshot",
            "onRejection",
        ] {
            for (ptr, item) in entries(invocation, &pointer, key) {
                transitions.push((
                    key.into(),
                    invocation["id"].as_str().map(str::to_owned),
                    ptr,
                    item,
                ));
            }
        }
    }
    for (trigger, invoke_id, pointer, item) in transitions {
        emit(
            Kind::Transition { trigger, invoke_id },
            pointer.clone(),
            item,
        );
        for key in ["guard", "when"] {
            if let Some(guard) = item.get(key) {
                emit(Kind::Guard, child(&pointer, key), guard);
            }
        }
        for (ptr, action) in entries(item, &pointer, "actions") {
            emit(Kind::Action, ptr, action);
        }
    }
    if let Some(children) = node["states"].as_object() {
        for (key, state) in children {
            visit(
                out,
                &path.child(key),
                &child(&child(at, "states"), key),
                state,
            );
        }
    }
}

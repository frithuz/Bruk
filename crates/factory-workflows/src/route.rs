//! The interpreter's observed choices, kept apart from its live context.
use crate::NodePath;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub frame: NodePath,
    pub invocation: Option<String>,
    /// Position in the frozen projection. Two edges can have identical endpoints.
    pub edge: usize,
    pub attempt: Option<String>,
    pub join: Option<JoinResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinResult {
    pub ok: bool,
    pub lanes: Vec<LaneResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneResult {
    pub id: String,
    pub status: String,
    pub kept: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub path: NodePath,
    pub invocation: Option<String>,
    pub active: Vec<NodePath>,
    /// Only integer values named by attempts_left guards in this frame.
    pub counters: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub attempt: String,
    pub path: NodePath,
    pub result: ResultKind,
    pub exit_code: Option<i64>,
    pub choice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Completed,
    Failed,
    Canceled,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub taken: Vec<Taken>,
    pub outcomes: Vec<Outcome>,
    pub frames: Vec<Frame>,
    pub requests: BTreeMap<String, NodePath>,
}

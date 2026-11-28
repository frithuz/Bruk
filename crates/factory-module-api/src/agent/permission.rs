//! Asking the host whether a tool call may go ahead.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{FileDiff, FileLocation, ToolKind};

/// What choosing a [`PermissionOption`] means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

impl PermissionOptionKind {
    pub fn allows(self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowAlways)
    }
}

/// One answer the agent offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PermissionOption {
    pub id: String,
    pub label: String,
    pub kind: PermissionOptionKind,
}

impl PermissionOption {
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        kind: PermissionOptionKind,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
        }
    }
}

/// The agent asks to go ahead with a tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PermissionRequest {
    /// The [`ToolCall::id`](super::ToolCall::id) it is about.
    pub tool_call_id: String,
    pub title: String,
    pub kind: ToolKind,
    /// The command line, for [`ToolKind::Execute`].
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub locations: Vec<FileLocation>,
    #[serde(default)]
    pub diffs: Vec<FileDiff>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    pub options: Vec<PermissionOption>,
}

impl PermissionRequest {
    pub fn new(tool_call_id: impl Into<String>, title: impl Into<String>, kind: ToolKind) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            title: title.into(),
            kind,
            command: None,
            locations: Vec::new(),
            diffs: Vec::new(),
            raw_input: None,
            options: Vec::new(),
        }
    }

    /// The first option of `kind`.
    pub fn option(&self, kind: PermissionOptionKind) -> Option<&PermissionOption> {
        self.options.iter().find(|option| option.kind == kind)
    }

    /// Selects the first option whose kind is in `preferred`, trying the kinds in order, or
    /// cancels when the agent offers none of them.
    pub fn choose(&self, preferred: &[PermissionOptionKind]) -> PermissionDecision {
        preferred
            .iter()
            .find_map(|kind| self.option(*kind))
            .map_or(PermissionDecision::Cancelled, |option| {
                PermissionDecision::selected(&option.id)
            })
    }
}

setters!(PermissionRequest {
    with_command(command): some String;
    with_location(locations): push FileLocation;
    with_diff(diffs): push FileDiff;
    with_raw_input(raw_input): some_exact Value;
    with_option(options): push PermissionOption;
});

/// The host's answer to a [`PermissionRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PermissionDecision {
    /// One of the request's options, by id.
    Selected { option_id: String },
    /// No answer: the turn is being cancelled, or none of the options was acceptable. Treat it as
    /// a refusal.
    Cancelled,
}

impl PermissionDecision {
    pub fn selected(option_id: impl Into<String>) -> Self {
        Self::Selected {
            option_id: option_id.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> PermissionRequest {
        PermissionRequest::new("t1", "Run cargo test", ToolKind::Execute)
            .with_command("cargo test")
            .with_option(PermissionOption::new(
                "always",
                "Always",
                PermissionOptionKind::AllowAlways,
            ))
            .with_option(PermissionOption::new(
                "once",
                "Once",
                PermissionOptionKind::AllowOnce,
            ))
            .with_option(PermissionOption::new(
                "no",
                "No",
                PermissionOptionKind::RejectOnce,
            ))
    }

    #[test]
    fn choose_follows_the_preference_order() {
        let request = request();
        assert_eq!(
            request.choose(&[PermissionOptionKind::AllowOnce]),
            PermissionDecision::selected("once")
        );
        assert_eq!(
            request.choose(&[
                PermissionOptionKind::RejectAlways,
                PermissionOptionKind::RejectOnce
            ]),
            PermissionDecision::selected("no")
        );
        assert_eq!(
            request.choose(&[PermissionOptionKind::RejectAlways]),
            PermissionDecision::Cancelled
        );
    }

    #[test]
    fn decisions_are_tagged_by_outcome() {
        assert_eq!(
            serde_json::to_value(PermissionDecision::selected("once")).unwrap(),
            serde_json::json!({ "outcome": "selected", "option_id": "once" })
        );
        assert_eq!(
            serde_json::to_value(PermissionDecision::Cancelled).unwrap(),
            serde_json::json!({ "outcome": "cancelled" })
        );
    }
}

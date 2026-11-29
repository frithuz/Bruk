//! `session/request_permission`: the agent's request as the module API's [`PermissionRequest`],
//! and the host's answer back in ACP's shape.

use agent_client_protocol::v1::schema::{
    self as acp, RequestPermissionOutcome, RequestPermissionResponse, SelectedPermissionOutcome,
};
use factory_module_api::agent::{
    PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest, ToolKind,
};
use serde_json::Value;

use super::events::{self, ToolInfo};

/// The command line of an `execute` tool call's input: `command` (a string, or a list of
/// arguments) or `cmd`.
pub(crate) fn command_of(raw_input: &Value) -> Option<String> {
    let fields = raw_input.as_object()?;
    ["command", "cmd"]
        .iter()
        .find_map(|key| match fields.get(*key)? {
            Value::String(command) => Some(command.clone()),
            Value::Array(args) => {
                let args: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
                (!args.is_empty()).then(|| args.join(" "))
            }
            _ => None,
        })
}

fn option_kind(kind: &acp::PermissionOptionKind) -> PermissionOptionKind {
    match kind {
        acp::PermissionOptionKind::AllowOnce => PermissionOptionKind::AllowOnce,
        acp::PermissionOptionKind::AllowAlways => PermissionOptionKind::AllowAlways,
        acp::PermissionOptionKind::RejectAlways => PermissionOptionKind::RejectAlways,
        _ => PermissionOptionKind::RejectOnce,
    }
}

/// The request for the host, filled in from what the session knows about the tool call when
/// the agent leaves fields out. Options in `persistent` are `AllowAlways`.
pub(crate) fn request(
    parsed: &acp::RequestPermissionRequest,
    known: Option<&ToolInfo>,
    persistent: &[&str],
) -> PermissionRequest {
    let call = &parsed.tool_call;
    let fields = &call.fields;
    let title = fields
        .title
        .clone()
        .or_else(|| known.map(|known| known.title.clone()))
        .unwrap_or_else(|| "Tool call".to_owned());
    let kind = fields
        .kind
        .as_ref()
        .map(events::tool_kind)
        .or_else(|| known.map(|known| known.kind))
        .unwrap_or_default();
    let raw_input = fields
        .raw_input
        .clone()
        .or_else(|| known.and_then(|known| known.raw_input.clone()));
    let locations = match fields.locations.as_deref() {
        Some(locations) => events::locations(locations),
        None => known
            .map(|known| known.locations.clone())
            .unwrap_or_default(),
    };
    let (_, diffs) = fields
        .content
        .as_deref()
        .map(events::tool_content)
        .unwrap_or_default();

    let mut request = PermissionRequest::new(call.tool_call_id.to_string(), title, kind);
    if kind == ToolKind::Execute
        && let Some(command) = raw_input.as_ref().and_then(command_of)
    {
        request = request.with_command(command);
    }
    for location in locations {
        request = request.with_location(location);
    }
    for diff in diffs {
        request = request.with_diff(diff);
    }
    if let Some(raw) = raw_input {
        request = request.with_raw_input(raw);
    }
    for option in &parsed.options {
        let id = option.option_id.to_string();
        let kind = if persistent.contains(&id.as_str()) {
            PermissionOptionKind::AllowAlways
        } else {
            option_kind(&option.kind)
        };
        request = request.with_option(PermissionOption::new(id, option.name.clone(), kind));
    }
    request
}

/// The answer for the agent. A decision for an option the agent didn't offer is a refusal.
pub(crate) fn response(
    decision: &PermissionDecision,
    request: &PermissionRequest,
) -> RequestPermissionResponse {
    let outcome = match decision {
        PermissionDecision::Selected { option_id }
            if request.options.iter().any(|option| option.id == *option_id) =>
        {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id.clone()))
        }
        _ => RequestPermissionOutcome::Cancelled,
    };
    RequestPermissionResponse::new(outcome)
}

/// The answer that refuses without choosing.
pub(crate) fn cancelled() -> RequestPermissionResponse {
    RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::FileLocation;
    use serde_json::json;

    use super::*;
    use crate::client::PERSISTENT_OPTION_IDS;

    fn parse(value: Value) -> acp::RequestPermissionRequest {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn requests_fill_in_from_the_known_tool_call() {
        let parsed = parse(json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t1" },
            "options": [
                { "optionId": "allow-once", "name": "Yes", "kind": "allow_once" },
                { "optionId": "allow-with-updates", "name": "Yes, and allow `cargo *`", "kind": "allow_once" },
                { "optionId": "reject", "name": "No", "kind": "reject_once" }
            ]
        }));
        let known = ToolInfo {
            title: "cargo test".into(),
            kind: ToolKind::Execute,
            raw_input: Some(json!({ "command": ["cargo", "test"] })),
            locations: vec![FileLocation::new("/w")],
        };
        let request = request(&parsed, Some(&known), PERSISTENT_OPTION_IDS);
        assert_eq!(request.tool_call_id, "t1");
        assert_eq!(request.title, "cargo test");
        assert_eq!(request.kind, ToolKind::Execute);
        assert_eq!(request.command.as_deref(), Some("cargo test"));
        assert_eq!(request.locations, [FileLocation::new("/w")]);
        let kinds: Vec<_> = request.options.iter().map(|option| option.kind).collect();
        assert_eq!(
            kinds,
            [
                PermissionOptionKind::AllowOnce,
                PermissionOptionKind::AllowAlways,
                PermissionOptionKind::RejectOnce
            ]
        );
    }

    #[test]
    fn codex_persistent_options_are_allow_always() {
        let parsed = parse(json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t2", "title": "Edit a.rs", "kind": "edit",
                "content": [{ "type": "diff", "path": "/w/a.rs", "newText": "x" }] },
            "options": [
                { "optionId": "allow_once", "name": "Yes, proceed", "kind": "allow_once" },
                { "optionId": "allow_for_session", "name": "Yes, and don't ask again", "kind": "allow_once" },
                { "optionId": "accept_execpolicy_amendment", "name": "Yes, and don't ask again for commands that start with", "kind": "allow_once" },
                { "optionId": "cancel", "name": "No", "kind": "reject_once" }
            ]
        }));
        let request = request(&parsed, None, PERSISTENT_OPTION_IDS);
        assert_eq!(request.diffs.len(), 1);
        assert_eq!(request.command, None);
        assert_eq!(
            request
                .option(PermissionOptionKind::AllowAlways)
                .map(|o| o.id.as_str()),
            Some("allow_for_session")
        );
        assert_eq!(
            request
                .options
                .iter()
                .filter(|option| option.kind == PermissionOptionKind::AllowAlways)
                .count(),
            2
        );
    }

    #[test]
    fn answers_only_select_offered_options() {
        let parsed = parse(json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t1", "title": "Run", "kind": "execute" },
            "options": [{ "optionId": "yes", "name": "Yes", "kind": "allow_once" }]
        }));
        let request = request(&parsed, None, &[]);
        assert_eq!(
            serde_json::to_value(response(&PermissionDecision::selected("yes"), &request)).unwrap(),
            json!({ "outcome": { "outcome": "selected", "optionId": "yes" } })
        );
        assert_eq!(
            serde_json::to_value(response(&PermissionDecision::selected("other"), &request))
                .unwrap(),
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }

    #[test]
    fn commands_come_from_strings_or_argument_lists() {
        assert_eq!(
            command_of(&json!({ "command": "ls -la" })).as_deref(),
            Some("ls -la")
        );
        assert_eq!(
            command_of(&json!({ "cmd": ["git", "status"] })).as_deref(),
            Some("git status")
        );
        assert_eq!(command_of(&json!({ "path": "a" })), None);
    }
}

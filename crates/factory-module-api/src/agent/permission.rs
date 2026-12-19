//! Asking the host whether a tool call may go ahead.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{FileDiff, FileLocation, ToolKind, is_mcp_tool_of};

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
    /// The host the agent asks to reach, when the request is for network access (Claude's
    /// sandbox asks per host, as a [`ToolKind::Other`] request with the host in its input). The
    /// module fills it in from the agent's input so the host's policy never reads
    /// [`raw_input`](Self::raw_input), whose shape differs from agent to agent.
    #[serde(default)]
    pub network_host: Option<String>,
    /// Approving lets the tool call run outside the agent's command sandbox altogether, rather
    /// than inside it with more access (a Codex `workspace-write` escalation runs completely
    /// unsandboxed). The host's policy and its approval prompts tell these apart from sandboxed
    /// commands.
    #[serde(default)]
    pub escapes_sandbox: bool,
    /// The tool, as Claude names it (`Bash`, `Edit`, `mcp__linear__create_issue`), when the
    /// module can tell. The host checks the session's tool lists against it, and against
    /// [`kind`](Self::kind) without it (see [`ToolPolicy`](super::ToolPolicy)). Leave it out of
    /// a network request ([`network_host`](Self::network_host)), which the project's network
    /// policy decides.
    #[serde(default)]
    pub tool_name: Option<String>,
    /// The MCP server whose tool the call is, when the agent says so in a way only its module
    /// can read (Codex's MCP tool approvals, Antigravity's `_meta.mcp.server`). A Claude request
    /// says it in [`tool_name`](Self::tool_name) (`mcp__<server>__<tool>`) instead. Fill in
    /// [`tool_name`](Self::tool_name) too when the agent says which tool
    /// ([`mcp_tool_name`](super::mcp_tool_name)): the host checks a call that names only its
    /// server against the tool lists by server, and refuses it when they allow only some of the
    /// server's tools. The host answers requests for Bruk's own server
    /// ([`BRUK_MCP_SERVER`](super::BRUK_MCP_SERVER)) itself; see
    /// [`PermissionRequest::is_for_mcp_server`].
    #[serde(default)]
    pub mcp_server: Option<String>,
    /// Complete arguments of this pending MCP call, for review before a change.
    /// Leave absent if the provider cannot supply them. Never infer them from a title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_arguments: Option<Value>,
    /// The request is to call an MCP tool, but neither it nor the tool call before it says which
    /// server's, so the module can't fill in [`mcp_server`](Self::mcp_server) (since API 0.3). The
    /// host refuses it in every mode, saying so in the transcript: it can't check the call against
    /// the session's MCP servers and tool lists, and it isn't a command, so it mustn't be asked
    /// about as one.
    #[serde(default)]
    pub mcp_server_unknown: bool,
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
            network_host: None,
            escapes_sandbox: false,
            tool_name: None,
            mcp_server: None,
            mcp_arguments: None,
            mcp_server_unknown: false,
            options: Vec::new(),
        }
    }

    /// Whether the request is about a tool of the MCP server `server`: by
    /// [`mcp_server`](Self::mcp_server) when it has one, and otherwise by a
    /// [`tool_name`](Self::tool_name) of `mcp__<server>__<tool>`. A server named `bruk__x` has
    /// tools Claude would name `mcp__bruk__x__<tool>`, so its name decides.
    pub fn is_for_mcp_server(&self, server: &str) -> bool {
        match self.mcp_server.as_deref() {
            Some(named) => named == server,
            None => self
                .tool_name
                .as_deref()
                .is_some_and(|tool| is_mcp_tool_of(tool, server)),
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
    with_network_host(network_host): some String;
    with_escapes_sandbox(escapes_sandbox): exact bool;
    with_tool_name(tool_name): some String;
    with_mcp_server(mcp_server): some String;
    with_mcp_arguments(mcp_arguments): some_exact Value;
    with_mcp_server_unknown(mcp_server_unknown): exact bool;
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
    fn network_and_sandbox_escapes_are_structured_fields() {
        let network = PermissionRequest::new("t2", "Reach example.com", ToolKind::Other)
            .with_raw_input(serde_json::json!({ "host": "example.com" }))
            .with_network_host("example.com");
        let escalation = PermissionRequest::new("t3", "Run make", ToolKind::Execute)
            .with_command("make")
            .with_escapes_sandbox(true);

        let json = serde_json::to_value([&network, &escalation]).unwrap();
        assert_eq!(json[0]["network_host"], "example.com");
        assert_eq!(json[0]["escapes_sandbox"], false);
        assert_eq!(json[1]["network_host"], serde_json::Value::Null);
        assert_eq!(json[1]["escapes_sandbox"], true);
        let back: Vec<PermissionRequest> = serde_json::from_value(json).unwrap();
        assert_eq!(back, [network, escalation]);
    }

    #[test]
    fn requests_without_the_structured_fields_still_parse() {
        let request: PermissionRequest = serde_json::from_value(serde_json::json!({
            "tool_call_id": "t1",
            "title": "Run cargo test",
            "kind": "execute",
            "command": "cargo test",
            "options": [{ "id": "once", "label": "Once", "kind": "allow_once" }],
        }))
        .unwrap();
        assert_eq!(request.network_host, None);
        assert!(!request.escapes_sandbox);
        assert_eq!(request.tool_name, None);
        assert_eq!(request.mcp_server, None);
        assert!(!request.mcp_server_unknown);
    }

    #[test]
    fn requests_name_their_mcp_server_by_field_or_by_tool_name() {
        let codex = PermissionRequest::new("t1", "mcp.bruk.wait", ToolKind::Execute)
            .with_mcp_server("bruk");
        let claude = PermissionRequest::new("t2", "bruk: wait", ToolKind::Other)
            .with_tool_name("mcp__bruk__wait_for_subagents");
        for request in [&codex, &claude] {
            assert!(request.is_for_mcp_server("bruk"), "{request:?}");
            assert!(!request.is_for_mcp_server("linear"), "{request:?}");
        }
        let lookalike = PermissionRequest::new("t3", "Bash", ToolKind::Execute)
            .with_tool_name("mcp__brukish__x");
        assert!(!lookalike.is_for_mcp_server("bruk"));
        // Codex names both: the server's name decides.
        let named = PermissionRequest::new("t5", "mcp.bruk.wait", ToolKind::Execute)
            .with_mcp_server("bruk")
            .with_tool_name("mcp__bruk__wait");
        assert!(named.is_for_mcp_server("bruk"));
        let spelled_alike = PermissionRequest::new("t6", "mcp.bruk__x.y", ToolKind::Execute)
            .with_mcp_server("bruk__x")
            .with_tool_name("mcp__bruk__x__y");
        assert!(!spelled_alike.is_for_mcp_server("bruk"));
        assert!(spelled_alike.is_for_mcp_server("bruk__x"));
        assert!(!PermissionRequest::new("t4", "Edit", ToolKind::Edit).is_for_mcp_server("bruk"));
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

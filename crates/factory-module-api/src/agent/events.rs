//! What a session reports while it runs, and the host callbacks it reports to.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{PermissionDecision, PermissionRequest, SessionConfigOption};

/// What a tool call does, so the host can apply the sandbox policy and pick an icon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    /// The agent asks to switch to another of its modes, such as Claude's "Approve Plan", which
    /// offers `bypassPermissions`. The host refuses these in every session (see
    /// [`ToolKind::always_refused`]).
    SwitchMode,
    #[default]
    Other,
}

impl ToolKind {
    /// Whether the tool can change files or run commands, which a
    /// [`SandboxMode::ReadOnly`](super::SandboxMode::ReadOnly) session refuses.
    pub fn changes_things(self) -> bool {
        matches!(self, Self::Edit | Self::Delete | Self::Move | Self::Execute)
    }

    /// Whether the host's permission policy refuses a request of this kind in every
    /// [`SandboxMode`](super::SandboxMode), full access included: a
    /// [`ToolKind::SwitchMode`]. The step's or chat's mode decides what the agent may do, so the
    /// agent can't switch itself into another one (out of a plan into `bypassPermissions`, say).
    pub fn always_refused(self) -> bool {
        matches!(self, Self::SwitchMode)
    }
}

/// Where a tool call stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolCallStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
}

/// A file a tool call touches, and optionally a line in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileLocation {
    pub path: PathBuf,
    /// 1-based.
    #[serde(default)]
    pub line: Option<u32>,
}

impl FileLocation {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            line: None,
        }
    }
}

setters!(FileLocation {
    with_line(line): some_exact u32;
});

/// Only the provider can identify a deletion or rename. Empty text is
/// a valid file body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EditOperation {
    Create,
    Modify,
    Delete,
    Rename,
}

/// A change to one file. `old_text` is `None` for a new file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FileDiff {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<EditOperation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing_text: bool,
    #[serde(default)]
    pub old_text: Option<String>,
    pub new_text: String,
}

impl FileDiff {
    pub fn unavailable(path: impl Into<PathBuf>) -> Self {
        Self {
            missing_text: true,
            ..Self::new(path, "")
        }
    }

    pub fn new(path: impl Into<PathBuf>, new_text: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            old_path: None,
            operation: None,
            binary: None,
            missing_text: false,
            old_text: None,
            new_text: new_text.into(),
        }
    }
}

setters!(FileDiff {
    with_old_text(old_text): some String;
    with_operation(operation): some_exact EditOperation;
    with_binary(binary): some_exact bool;
});

/// A tool call the agent started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolCall {
    /// Unique within the session; updates and permission requests refer to it.
    pub id: String,
    /// Synthesized from an update. No start time was observed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub update_only: bool,
    /// For people (`"Read src/main.rs"`, `"cargo test"`).
    pub title: String,
    /// The server this tool belongs to, when identified by the agent. Only a completed
    /// call demonstrates access. This field has no effect on permission decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    #[serde(default)]
    pub kind: ToolKind,
    #[serde(default)]
    pub status: ToolCallStatus,
    /// The tool's input as the agent gave it.
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub locations: Vec<FileLocation>,
    #[serde(default)]
    pub diffs: Vec<FileDiff>,
}

impl ToolCall {
    pub fn new(id: impl Into<String>, title: impl Into<String>, kind: ToolKind) -> Self {
        Self {
            id: id.into(),
            update_only: false,
            title: title.into(),
            mcp_server: None,
            kind,
            status: ToolCallStatus::Pending,
            raw_input: None,
            locations: Vec::new(),
            diffs: Vec::new(),
        }
    }
}

setters!(ToolCall {
    with_mcp_server(mcp_server): some String;
    with_status(status): exact ToolCallStatus;
    with_raw_input(raw_input): some_exact Value;
    with_location(locations): push FileLocation;
    with_diff(diffs): push FileDiff;
});

/// A change to a tool call. Fields left `None` or empty are unchanged; locations and diffs add to
/// the earlier ones unless replace_diffs is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolCallUpdate {
    pub id: String,
    #[serde(default)]
    pub status: Option<ToolCallStatus>,
    #[serde(default)]
    pub title: Option<String>,
    /// The server of a call whose identity became known after it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
    /// What the tool gave back, as text for the transcript.
    #[serde(default)]
    pub output_text: Option<String>,
    /// A delta continues the preceding result. The default is a complete
    /// replacement snapshot, including a snapshot containing zero bytes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub append_output: bool,
    /// A supplied snapshot replaces every previous edit in this call.
    /// Other modules can instead report consecutive edits to one file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace_diffs: bool,
    /// The provider reported content Bruk cannot display as text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsupported_output: bool,
    /// An actual command exit status, when identified by the adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub raw_output: Option<Value>,
    #[serde(default)]
    pub locations: Vec<FileLocation>,
    #[serde(default)]
    pub diffs: Vec<FileDiff>,
}

impl ToolCallUpdate {
    pub fn with_output_delta(mut self, text: impl Into<String>) -> Self {
        self.append_output = true;
        self.output_text = Some(text.into());
        self
    }

    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: None,
            title: None,
            mcp_server: None,
            output_text: None,
            append_output: false,
            replace_diffs: false,
            unsupported_output: false,
            exit_code: None,
            raw_output: None,
            locations: Vec::new(),
            diffs: Vec::new(),
        }
    }
}

setters!(ToolCallUpdate {
    with_mcp_server(mcp_server): some String;
    with_status(status): some_exact ToolCallStatus;
    with_title(title): some String;
    with_output_text(output_text): some String;
    with_raw_output(raw_output): some_exact Value;
    with_location(locations): push FileLocation;
    with_diff(diffs): push FileDiff;
});

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanPriority {
    High,
    #[default]
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanEntryStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

/// One step of the agent's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PlanEntry {
    pub content: String,
    #[serde(default)]
    pub priority: PlanPriority,
    #[serde(default)]
    pub status: PlanEntryStatus,
}

impl PlanEntry {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            priority: PlanPriority::Medium,
            status: PlanEntryStatus::Pending,
        }
    }
}

setters!(PlanEntry {
    with_priority(priority): exact PlanPriority;
    with_status(status): exact PlanEntryStatus;
});

/// What a [`UsageReport`] counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UsageScope {
    /// This turn so far.
    #[default]
    Turn,
    /// The whole session so far.
    SessionTotal,
    /// What the agent used after its last turn had ended, by its own work between turns (Claude's
    /// when a background command finishes), sent as it comes. The next turn doesn't count it
    /// again; a chat adds it to the turn that came before. Since API 0.3.
    AfterTurn,
}

/// Tokens and money used, and how full the context window is.
///
/// Each token is counted in one field only, so they add up to
/// [`total_tokens`](Self::total_tokens): whatever the agent's own counts include, take the cached
/// tokens out of `input_tokens` and the reasoning tokens out of `output_tokens`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct UsageReport {
    pub scope: UsageScope,
    /// Input that was neither read from nor written to the prompt cache.
    pub input_tokens: u64,
    /// Output without the reasoning tokens.
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    /// Tokens now in the context window. Reported when
    /// [`AgentCapabilities::supports_context_window`](super::AgentCapabilities::supports_context_window)
    /// is set.
    pub context_used_tokens: Option<u64>,
    pub context_window_tokens: Option<u64>,
    /// Cost in millionths of a US dollar. Reported when
    /// [`AgentCapabilities::supports_cost_reporting`](super::AgentCapabilities::supports_cost_reporting)
    /// is set. Leave it `None` when the agent doesn't say (never a made-up zero, and never a
    /// figure the module works out itself): the host has no price list, so the tokens count and
    /// the cost stays unknown, and a total that includes them says it covers only what reported a
    /// cost.
    pub cost_micros: Option<u64>,
    /// [`cost_micros`](Self::cost_micros) is the agent's own figure at list prices rather than
    /// what was billed: Claude reports API-rate totals for subscription, Amazon Bedrock and Google
    /// Vertex AI logins. The host shows such costs as estimates.
    pub cost_is_estimate: bool,
    /// The model the tokens were used with, as the agent names it (`gpt-6.2-sol`,
    /// `gemini-4-neon-high`).
    pub model: Option<String>,
}

impl UsageReport {
    pub fn new(scope: UsageScope) -> Self {
        Self {
            scope,
            ..Self::default()
        }
    }

    /// Input, output, cache and reasoning tokens together.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.reasoning_tokens)
    }
}

setters!(UsageReport {
    with_input_tokens(input_tokens): exact u64;
    with_output_tokens(output_tokens): exact u64;
    with_cache_read_tokens(cache_read_tokens): exact u64;
    with_cache_write_tokens(cache_write_tokens): exact u64;
    with_reasoning_tokens(reasoning_tokens): exact u64;
    with_context_used_tokens(context_used_tokens): some_exact u64;
    with_context_window_tokens(context_window_tokens): some_exact u64;
    with_cost_micros(cost_micros): some_exact u64;
    with_cost_is_estimate(cost_is_estimate): exact bool;
    with_model(model): some String;
});

/// Where one of the session's MCP servers stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpServerState {
    Starting,
    Ready,
    /// The server couldn't start or stopped working; the session carries on without it. A
    /// failure that stops the session is an
    /// [`AgentError::McpServerFailed`](super::AgentError::McpServerFailed) instead.
    Failed,
}

/// Something that happened in a session.
///
/// # Redaction
///
/// The host redacts secrets from every event before Bruk shows or stores it. Message and thought
/// text arrives in chunks, and a secret can be split across chunks, so the host holds back the
/// end of each stream until it knows no secret continues there. It flushes the message stream only
/// at [`AgentEvent::MessageBoundary`] and the thought stream only at
/// [`AgentEvent::ThoughtBoundary`] (and both when the turn ends). Every other event is metadata
/// and never flushes either stream, so send a boundary when a message or thought block is
/// complete, not before each tool call or usage update.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentEvent {
    /// More of the agent's reply.
    MessageChunk {
        text: String,
    },
    /// The reply block is complete.
    MessageBoundary,
    /// More of the agent's visible reasoning.
    ThoughtChunk {
        text: String,
    },
    /// The reasoning block is complete.
    ThoughtBoundary,
    ToolCallStarted(ToolCall),
    ToolCallUpdated(ToolCallUpdate),
    /// The agent's whole plan, replacing the previous one.
    PlanUpdated {
        entries: Vec<PlanEntry>,
    },
    Usage(UsageReport),
    /// The agent switched to another mode (one of the `"mode"` [`SessionConfigOption`]s).
    ModeChanged {
        mode_id: String,
    },
    /// The session's options changed; the list replaces the previous one.
    ConfigOptionsUpdated {
        options: Vec<SessionConfigOption>,
    },
    McpServerStatus {
        server_name: String,
        state: McpServerState,
        #[serde(default)]
        message: Option<String>,
    },
    /// Something people should know that doesn't stop the turn.
    Warning {
        message: String,
    },
}

impl AgentEvent {
    pub fn message(text: impl Into<String>) -> Self {
        Self::MessageChunk { text: text.into() }
    }

    pub fn thought(text: impl Into<String>) -> Self {
        Self::ThoughtChunk { text: text.into() }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self::Warning {
            message: message.into(),
        }
    }
}

/// Host-owned parent and local OTLP trace receiver for one managed
/// provider launch. Never put collector credentials or baggage here.
pub struct NativeTrace {
    pub endpoint: String,
    pub traceparent: String,
    pub tracestate: String,
    pub resource: String,
}

/// Provider evidence outside the ordinary tool transcript. A delta may
/// split a secret. Only the host may assemble it for an approved preview.
pub enum ToolEvidence<'a> {
    Mcp,
    Terminal {
        delta: Option<&'a str>,
        exit_code: Option<i32>,
    },
}

/// How a session reports to the host. The host passes these to
/// [`AgentProvider::open_session`](super::AgentProvider::open_session); every call can come from
/// any thread.
pub trait AgentSessionCallbacks: Send + Sync {
    /// Whether this launch needs a native eligibility check. The host
    /// still verifies consent and versions when the provider requests it.
    fn native_trace_requested(&self) -> bool {
        false
    }

    /// Request only after checking effective policy and launch isolation.
    /// Pass the installed build versions. A refusal means host spans only.
    fn native_trace(
        &self,
        _adapter: &str,
        _runtime: &str,
        _sdk: Option<&str>,
    ) -> Option<NativeTrace> {
        None
    }

    /// Local correlation key for diagnostics, available before the agent assigns a session id.
    fn session_key(&self) -> Option<u64> {
        None
    }

    fn on_event(&self, event: AgentEvent);

    /// Additional facts for an announced call, before its result update.
    fn on_tool_evidence(&self, _id: &str, _evidence: ToolEvidence<'_>) {}

    /// Identify a managed Antigravity launch before session startup. Only
    /// a host with separate local transcript consent may read that source.
    fn on_antigravity_launch(&self, _version: &str) {}

    /// Local response usage is a separate grant from native tracing.
    fn codex_rollout_requested(&self) -> bool {
        false
    }

    fn on_codex_launch(&self, _adapter: &str, _runtime: &str) {}

    /// The wire message ID, used locally to reject mismatched usage detail.
    fn on_acp_message_id(&self, _id: &str) {}

    /// ACP's stop before an adapter interprets provider-specific failure evidence.
    fn on_acp_stop(&self, _reason: super::StopReason) {}

    /// Evidence for the prompt's report. The regular Usage event remains
    /// the sole accounting source, including on a failed prompt.
    fn on_acp_usage(
        &self,
        _configured: Option<&str>,
        _reported: Option<&str>,
        _tokens_reported: bool,
        _snapshot_only: bool,
    ) {
    }

    /// Asks whether the agent may go ahead with a tool call, and blocks until the host decides
    /// (from the session's [`SandboxMode`](super::SandboxMode) and the project's network policy,
    /// or by asking the user, which can take minutes: call it off the thread that reads the
    /// agent's messages). The host never chooses
    /// [`PermissionOptionKind::AllowAlways`](super::PermissionOptionKind::AllowAlways) or
    /// [`PermissionOptionKind::RejectAlways`](super::PermissionOptionKind::RejectAlways), and
    /// people can only allow a request once.
    ///
    /// The host decides from the request's structured fields, never from its
    /// [`raw_input`](PermissionRequest::raw_input), so fill in
    /// [`network_host`](PermissionRequest::network_host) and
    /// [`escapes_sandbox`](PermissionRequest::escapes_sandbox) when they apply. It refuses every
    /// [`ToolKind::SwitchMode`] request ([`ToolKind::always_refused`]).
    fn request_permission(&self, request: PermissionRequest) -> PermissionDecision;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_tagged_and_round_trip() {
        let events = vec![
            AgentEvent::message("Hel"),
            AgentEvent::MessageBoundary,
            AgentEvent::ToolCallStarted(
                ToolCall::new("t1", "Edit README.md", ToolKind::Edit)
                    .with_diff(FileDiff::new("README.md", "new").with_old_text("old")),
            ),
            AgentEvent::Usage(
                UsageReport::new(UsageScope::Turn)
                    .with_input_tokens(10)
                    .with_output_tokens(5)
                    .with_cost_micros(1_250),
            ),
            AgentEvent::McpServerStatus {
                server_name: "linear".into(),
                state: McpServerState::Failed,
                message: Some("exited with 1".into()),
            },
        ];
        let json = serde_json::to_value(&events).unwrap();
        assert_eq!(
            json[0],
            serde_json::json!({ "event": "message_chunk", "text": "Hel" })
        );
        assert_eq!(json[1], serde_json::json!({ "event": "message_boundary" }));
        assert_eq!(json[2]["event"], "tool_call_started");
        assert_eq!(json[2]["kind"], "edit");
        assert_eq!(json[3]["event"], "usage");
        assert_eq!(json[3]["scope"], "turn");
        let back: Vec<AgentEvent> = serde_json::from_value(json).unwrap();
        assert_eq!(back, events);
    }

    #[test]
    fn costs_are_billed_unless_marked_as_estimates() {
        let billed: UsageReport = serde_json::from_value(serde_json::json!({
            "scope": "turn",
            "input_tokens": 10,
            "cost_micros": 1_250,
        }))
        .unwrap();
        assert_eq!(billed.cost_micros, Some(1_250));
        assert!(!billed.cost_is_estimate);

        let estimate = UsageReport::new(UsageScope::SessionTotal)
            .with_cost_micros(3_000)
            .with_cost_is_estimate(true);
        let json = serde_json::to_value(&estimate).unwrap();
        assert_eq!(json["cost_is_estimate"], true);
        assert_eq!(
            serde_json::from_value::<UsageReport>(json).unwrap(),
            estimate
        );

        let after = UsageReport::new(UsageScope::AfterTurn).with_cost_micros(500);
        let json = serde_json::to_value(&after).unwrap();
        assert_eq!(json["scope"], "after_turn");
        assert_eq!(serde_json::from_value::<UsageReport>(json).unwrap(), after);
    }

    #[test]
    fn only_mode_switches_are_always_refused() {
        let kinds = [
            ToolKind::Read,
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Search,
            ToolKind::Execute,
            ToolKind::Think,
            ToolKind::Fetch,
            ToolKind::SwitchMode,
            ToolKind::Other,
        ];
        let refused: Vec<_> = kinds
            .into_iter()
            .filter(|kind| kind.always_refused())
            .collect();
        assert_eq!(refused, [ToolKind::SwitchMode]);
    }

    #[test]
    fn total_tokens_adds_every_kind() {
        let usage = UsageReport::new(UsageScope::SessionTotal)
            .with_input_tokens(1)
            .with_output_tokens(2)
            .with_cache_read_tokens(3)
            .with_cache_write_tokens(4)
            .with_reasoning_tokens(5);
        assert_eq!(usage.total_tokens(), 15);
    }
}

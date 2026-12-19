//! Versioned OpenTelemetry records. There is deliberately no free-form map of
//! attributes, raw exception message, command line or provider resource here.
use crate::agent::UsageReport;
use serde::{Deserialize, Serialize};

pub mod workflow;

pub const SCHEMA_VERSION: u16 = 1;
pub const SCOPE: &str = "dev.bruk";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub service_name: String,
    pub service_version: String,
    pub environment: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpanContext {
    pub trace_id: String,
    pub span_id: String,
}
pub fn valid_id(value: &str, width: usize) -> bool {
    value.len() == width
        && value.bytes().any(|b| b != b'0')
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
impl SpanContext {
    pub fn valid(&self) -> bool {
        valid_id(&self.trace_id, 32) && valid_id(&self.span_id, 16)
    }
    pub fn traceparent(&self) -> String {
        format!("00-{}-{}-01", self.trace_id, self.span_id)
    }
}

macro_rules! vocabulary {
    ($name:ident { $($key:ident => $value:literal),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $value)] $key),* }
        impl $name {
            pub fn as_str(self)-> &'static str { match self { $(Self::$key=>$value),* } }
        }
    };
}
vocabulary!(Operation {
    Run=>"workflow.run", Resume=>"workflow.resume", Checkout=>"workflow.checkout",
    Preflight=>"workflow.preflight", Workflow=>"workflow.execute", Composite=>"workflow.composite",
    Lane=>"workflow.lane", Join=>"workflow.join", Step=>"workflow.step", Shell=>"workflow.shell",
    Module=>"workflow.module", Gate=>"workflow.gate", Cleanup=>"workflow.cleanup",
    Approval=>"wait.approval", Permission=>"wait.permission", Availability=>"wait.agent",
    MachineWait=>"wait.machine", Chat=>"chat.turn", Steering=>"chat.steer",
    Turn=>"agent.turn", Session=>"agent.session", Prompt=>"agent.prompt", Tool=>"agent.tool",
    Delegation=>"agent.child", Queue=>"wait.queue", ChildWait=>"wait.child",
    Interaction=>"agent.interaction", ProviderDetail=>"agent.provider_detail", ModelRequest=>"model.request", HttpAttempt=>"http.attempt",
    Title=>"model.title", Usage=>"agent.usage", Recovery=>"workflow.recovery",
});
vocabulary!(Outcome { Success=>"success", Failure=>"failure", Cancelled=>"cancelled", Timeout=>"timeout",
    Denied=>"denied", Skipped=>"skipped", Held=>"held", Interrupted=>"interrupted",
    Unknown=>"unknown", Retry=>"retry", Refused=>"refused" });
vocabulary!(Failure {
    Authentication=>"authentication", Quota=>"quota", Timeout=>"timeout",
    Refusal=>"refusal", Process=>"process", Protocol=>"protocol",
    Unavailable=>"unavailable", Mcp=>"mcp", Workspace=>"workspace", Other=>"other",
});
vocabulary!(Source { Host=>"host", Acp=>"acp", Native=>"native", Module=>"module", Transcript=>"transcript", CodexRollout=>"codex_rollout" });
vocabulary!(Confidence { Verified=>"verified", Uncertain=>"uncertain", Unknown=>"unknown" });
vocabulary!(Area { Workflow=>"workflow", Chat=>"chat", Agent=>"agent" });
vocabulary!(Role { Lead=>"lead", Child=>"child" });
vocabulary!(ToolKind { Read=>"read", Edit=>"edit", Command=>"command", Mcp=>"mcp", Search=>"search", Other=>"other", Delegate=>"delegate", Wait=>"wait" });
vocabulary!(ToolOutput { Captured=>"captured", Empty=>"empty", Missing=>"missing", Withheld=>"withheld",
    Oversized=>"oversized", Filtered=>"filtered", Unsupported=>"unsupported" });

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Content {
    pub prompt: Option<String>,
    pub reply: Option<String>,
    pub tool_input: Option<String>,
    pub tool_output: Option<String>,
}
impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Content(..)")
    }
}

/// IDs are opaque. A span's own ID identifies its execution even across loops.
/// Usage here is additive. Supporting breakdowns belong in events.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fields {
    pub run_id: Option<String>,
    pub workflow_id: Option<String>,
    pub workflow_version: Option<String>,
    pub step_id: Option<String>,
    pub step_execution_id: Option<String>,
    pub step_attempt: Option<u32>,
    pub session_id: Option<String>,
    pub resume_requested: Option<bool>,
    pub turn_id: Option<String>,
    pub child_id: Option<String>,
    pub tool_id: Option<String>,
    pub agent_id: Option<String>,
    pub role: Option<Role>,
    pub provider: Option<String>,
    pub reported_provider: Option<String>,
    pub configured_model: Option<String>,
    pub requested_model: Option<String>,
    pub reported_model: Option<String>,
    pub attempt: Option<u32>,
    pub tool_kind: Option<ToolKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_output_status: Option<ToolOutput>,
    pub exit_code: Option<i32>,
    pub http_status: Option<u16>,
    pub stop: Option<Outcome>,
    /// The wire stop precedes any provider error normalization.
    pub acp_stop: Option<crate::agent::StopReason>,
    pub failure: Option<Failure>,
    pub provider_outcome: Option<Outcome>,
    pub source: Option<Source>,
    pub confidence: Option<Confidence>,
    pub incomplete: bool,
    /// False on cost-only or context-only observations, even if storage
    /// uses zero in its mandatory numeric token fields.
    pub tokens_reported: Option<bool>,
    pub usage: Option<UsageReport>,
    pub active_ns: Option<u64>,
    pub content: Content,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub time_ns: u64,
    pub operation: Operation,
    pub outcome: Outcome,
    pub source: Source,
    pub tokens: Option<u64>,
    /// Non-additive response detail. Output includes reasoning when the
    /// provider cannot separate the two at response scope.
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpanData {
    pub context: SpanContext,
    pub parent_id: Option<String>,
    pub area: Area,
    pub operation: Operation,
    pub start_ns: u64,
    pub end_ns: u64,
    pub outcome: Outcome,
    pub fields: Fields,
    pub events: Vec<Event>,
}

vocabulary!(Aggregation { Counter=>"counter", Histogram=>"histogram", Gauge=>"gauge" });
/// Delta points. Count and sum for each histogram sample are 1 and value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metric {
    pub name: String,
    pub unit: String,
    pub aggregation: Aggregation,
    pub value: f64,
    pub start_ns: u64,
    pub end_ns: u64,
    pub operation: Operation,
    pub outcome: Outcome,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub role: Option<Role>,
    pub kind: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "signal",
    content = "record",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Record {
    Trace(Box<SpanData>),
    Metric(Metric),
}

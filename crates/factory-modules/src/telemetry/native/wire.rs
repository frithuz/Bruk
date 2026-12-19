//! Strict subset of OTLP trace v1. Unknown resource, status message,
//! exception and attribute payloads are discarded at the decoder boundary.
//! Protobuf envelopes contain length-delimited messages. Decode individual
//! spans separately to bound allocations even on a malformed repeated field.
use super::*;
use prost::Message;
use serde::Deserialize;
use serde_json::Value;

#[derive(Message)]
struct Export {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    resources: Vec<prost::bytes::Bytes>,
}
#[derive(Message)]
struct Group {
    #[prost(bytes = "bytes", repeated, tag = "2")]
    children: Vec<prost::bytes::Bytes>,
}
#[derive(Message)]
struct BinarySpan {
    #[prost(bytes, tag = "1")]
    trace: Vec<u8>,
    #[prost(bytes, tag = "2")]
    id: Vec<u8>,
    #[prost(bytes, tag = "4")]
    parent: Vec<u8>,
    #[prost(string, tag = "5")]
    name: String,
    #[prost(fixed64, tag = "7")]
    start: u64,
    #[prost(fixed64, tag = "8")]
    end: u64,
    #[prost(message, repeated, tag = "9")]
    attributes: Vec<Attribute>,
    #[prost(message, repeated, tag = "11")]
    events: Vec<Observation>,
    #[prost(message, optional, tag = "15")]
    status: Option<Status>,
}
#[derive(Message)]
struct Status {
    #[prost(int32, tag = "3")]
    code: i32,
}
#[derive(Message)]
struct Observation {
    #[prost(fixed64, tag = "1")]
    time: u64,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(message, repeated, tag = "3")]
    attributes: Vec<Attribute>,
}
#[derive(Message)]
struct Attribute {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<Scalar>,
}
#[derive(Message)]
struct Scalar {
    #[prost(string, optional, tag = "1")]
    string: Option<String>,
    #[prost(int64, optional, tag = "3")]
    number: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonSpan {
    trace_id: String,
    span_id: String,
    parent_span_id: String,
    name: String,
    start_time_unix_nano: Value,
    end_time_unix_nano: Value,
    #[serde(default)]
    attributes: Vec<Value>,
    #[serde(default)]
    status: Value,
}
fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}
fn outcome(code: i64) -> Outcome {
    match code {
        1 => Outcome::Success,
        2 => Outcome::Failure,
        _ => Outcome::Unknown,
    }
}

impl JsonSpan {
    fn parse(self) -> Option<SpanData> {
        let get = |key: &str| {
            self.attributes
                .iter()
                .find(|item| item["key"] == key)
                .map(|item| &item["value"])
        };
        let string = |key: &str| get(key)?["stringValue"].as_str();
        let op = match self.name.as_str() {
            "claude_code.interaction" => Operation::Interaction,
            "claude_code.llm_request"
                if string("query_source_safe") == Some("generate_session_title") =>
            {
                Operation::Title
            }
            "claude_code.llm_request" => Operation::ModelRequest,
            "claude_code.tool" | "claude_code.tool.execution" => Operation::Tool,
            "claude_code.tool.blocked_on_user" => Operation::Permission,
            _ => return None,
        };
        let success = get("success").and_then(|v| v["boolValue"].as_bool());
        let mut span = SpanData {
            context: SpanContext {
                trace_id: self.trace_id,
                span_id: self.span_id,
            },
            parent_id: Some(self.parent_span_id),
            area: Area::Agent,
            operation: op,
            start_ns: number(&self.start_time_unix_nano)?,
            end_ns: number(&self.end_time_unix_nano)?,
            outcome: match success {
                Some(true) => Outcome::Success,
                Some(false) => Outcome::Failure,
                None => outcome(self.status["code"].as_i64().unwrap_or_default()),
            },
            events: vec![],
            fields: Fields::default(),
        };
        span.fields.attempt = get("attempt")
            .and_then(|v| number(&v["intValue"]))
            .and_then(|n| n.try_into().ok());
        span.fields.requested_model = string("gen_ai.request.model")
            .or_else(|| string("model"))
            .and_then(model);
        span.fields.reported_model = string("gen_ai.response.model").and_then(model);
        // Claude's gen_ai.usage.input_tokens already includes both cache
        // buckets. Its four disjoint counters explain one observed request.
        // Only the ACP main report contributes to the turn's totals.
        let tokens = |key| number(&get(key)?["intValue"]);
        if matches!(op, Operation::ModelRequest | Operation::Title)
            && let (Some(input), Some(output), Some(read), Some(write)) = (
                tokens("input_tokens"),
                tokens("output_tokens"),
                tokens("cache_read_tokens"),
                tokens("cache_creation_tokens"),
            )
            && let Some(total) = [output, read, write]
                .into_iter()
                .try_fold(input, u64::checked_add)
        {
            span.events.push(Event {
                time_ns: span.end_ns,
                operation: Operation::Usage,
                outcome: span.outcome,
                source: Source::Native,
                tokens: Some(total),
                input_tokens: Some(input),
                output_tokens: Some(output),
                cache_read_tokens: Some(read),
                cache_write_tokens: Some(write),
                reasoning_tokens: None,
            });
        }
        Some(span)
    }
}
fn model(s: &str) -> Option<String> {
    (s.len() <= 128).then(|| s.to_owned())
}
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
fn attribute<'a>(attrs: &'a [Attribute], key: &str) -> Option<&'a Scalar> {
    attrs.iter().find(|a| a.key == key)?.value.as_ref()
}
fn string<'a>(attrs: &'a [Attribute], key: &str) -> Option<&'a str> {
    attribute(attrs, key)?.string.as_deref()
}
fn integer(attrs: &[Attribute], key: &str) -> Option<i64> {
    let v = attribute(attrs, key)?;
    v.number.or_else(|| v.string.as_deref()?.parse().ok())
}
impl BinarySpan {
    fn parse(self) -> Option<SpanData> {
        if self.trace.len() != 16
            || self.parent.len() != 8
            || self.id.len() != 8
            || self.name.is_empty()
        {
            return None;
        }
        // Never export a raw tracing target, dynamic tool name or event text.
        let op = match self.name.as_str() {
            "model_client.stream_responses_api" => Operation::ModelRequest,
            "session_task.turn" | "turn/start" => Operation::Interaction,
            // Several internal dispatch spans can describe the same call.
            // Keep them only as ancestors. ACP owns the tool observation.
            _ => Operation::ProviderDetail,
        };
        let mut span = SpanData {
            context: SpanContext {
                trace_id: hex(&self.trace),
                span_id: hex(&self.id),
            },
            parent_id: Some(hex(&self.parent)),
            area: Area::Agent,
            operation: op,
            start_ns: self.start,
            end_ns: self.end,
            outcome: outcome(self.status.map_or(0, |s| s.code.into())),
            events: vec![],
            fields: Fields::default(),
        };
        span.fields.requested_model = ["gen_ai.request.model", "model", "model.slug"]
            .into_iter()
            .find_map(|k| string(&self.attributes, k).and_then(model));
        if self.name == "run_turn"
            && let Some(id) = string(&self.attributes, "conversation.id")
        {
            span.fields.session_id = Some(conversation(&span.context.trace_id, id));
        }
        if self.name == "session_task.turn" {
            let count = |k: &str| {
                integer(&self.attributes, &format!("codex.turn.token_usage.{k}"))
                    .and_then(|n| u64::try_from(n).ok())
            };
            if let Some(total) = count("total_tokens") {
                span.events.push(Event {
                    time_ns: self.end,
                    operation: Operation::Usage,
                    outcome: span.outcome,
                    source: Source::Native,
                    tokens: Some(total),
                    input_tokens: count("non_cached_input_tokens"),
                    output_tokens: count("output_tokens"),
                    cache_read_tokens: count("cached_input_tokens"),
                    cache_write_tokens: count("cache_write_input_tokens"),
                    reasoning_tokens: None,
                });
            }
        }
        for event in self.events.into_iter().take(64) {
            let attrs = &event.attributes;
            let name = string(attrs, "event.name").unwrap_or(&event.name);
            let result = match name {
                "codex.api_request" => {
                    let status = integer(attrs, "status")
                        .or_else(|| integer(attrs, "http.response.status_code"))
                        .filter(|v| (100..600).contains(v));
                    span.fields.http_status = status.map(|v| v as u16);
                    span.fields.attempt = integer(attrs, "attempt")
                        .and_then(|n| u32::try_from(n).ok())
                        .and_then(|n| n.checked_add(1));
                    match status {
                        Some(200..=299) => Outcome::Success,
                        Some(_) => Outcome::Failure,
                        None => Outcome::Unknown,
                    }
                }
                "codex.retry" => Outcome::Retry,
                _ => continue,
            };
            if (self.start..=self.end).contains(&event.time) {
                span.events.push(Event {
                    time_ns: event.time,
                    operation: Operation::HttpAttempt,
                    outcome: result,
                    source: Source::Native,
                    tokens: None,
                    input_tokens: None,
                    output_tokens: None,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    reasoning_tokens: None,
                });
            }
        }
        Some(span)
    }
}

pub(super) fn decode(kind: Kind, body: Vec<u8>) -> Option<Vec<SpanData>> {
    let mut spans = vec![];
    match kind {
        Kind::Claude => {
            let mut root: Value = serde_json::from_slice(&body).ok()?;
            for resource in root.get_mut("resourceSpans")?.as_array_mut()? {
                for scope in resource.get_mut("scopeSpans")?.as_array_mut()? {
                    for v in scope.get_mut("spans")?.as_array_mut()? {
                        if spans.len() >= MAX_BATCH {
                            return None;
                        }
                        if let Ok(item) = serde_json::from_value::<JsonSpan>(v.take())
                            && let Some(span) = item.parse()
                        {
                            spans.push(span)
                        }
                    }
                }
            }
        }
        Kind::Codex => {
            let export = Export::decode(prost::bytes::Bytes::from(body)).ok()?;
            for resource in export.resources {
                for scope in Group::decode(resource).ok()?.children {
                    for bytes in Group::decode(scope).ok()?.children {
                        if spans.len() >= MAX_BATCH {
                            return None;
                        }
                        if bytes.len() <= 65536
                            && let Ok(item) = BinarySpan::decode(bytes)
                            && let Some(span) = item.parse()
                        {
                            spans.push(span)
                        }
                    }
                }
            }
        }
    }
    (!spans.is_empty()).then_some(spans)
}

#[test]
fn claude_primary_and_title_tokens_are_supporting_observations_only() {
    for source in ["sdk", "generate_session_title"] {
        let span: JsonSpan = serde_json::from_value(serde_json::json!({
            "traceId":"a".repeat(32), "spanId":"b".repeat(16), "parentSpanId":"c".repeat(16),
            "startTimeUnixNano":"1", "endTimeUnixNano":"2", "name":"claude_code.llm_request",
            "attributes":[
                {"key":"query_source_safe","value":{"stringValue":source}},
                {"key":"gen_ai.request.model","value":{"stringValue":"claude-opus-5-5"}},
                {"key":"gen_ai.response.model","value":{"stringValue":"claude-sonnet-4-6"}},
                {"key":"input_tokens","value":{"intValue":60}},
                {"key":"output_tokens","value":{"intValue":"20"}},
                {"key":"cache_read_tokens","value":{"intValue":30}},
                {"key":"cache_creation_tokens","value":{"intValue":10}},
                {"key":"gen_ai.usage.input_tokens","value":{"intValue":100}},
                {"key":"error","value":{"stringValue":"private"}}
            ]
        }))
        .unwrap();
        let result = span.parse().unwrap();
        assert_eq!(
            result.operation,
            if source == "sdk" {
                Operation::ModelRequest
            } else {
                Operation::Title
            }
        );
        assert_eq!(result.fields.usage, None);
        assert_eq!(
            result.fields.requested_model.as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            result.fields.reported_model.as_deref(),
            Some("claude-sonnet-4-6")
        );
        assert_eq!(result.events[0].tokens, Some(120));
        assert!(!serde_json::to_string(&result).unwrap().contains("private"));
    }
}

//! Convert a borrowed, sanitized batch to the Langfuse v4 OTLP dialect.
//! Never copy vendor attributes to Bruk's records or other destinations.
use factory_module_api::{
    artifact::Role,
    exporter::{ArtifactLink, Batch},
    telemetry::{Area, Confidence, Event, Operation as Op, Outcome, Record, Source, SpanData},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Attributes(BTreeMap<String, String>);

impl Attributes {
    fn set(&mut self, key: &str, value: impl ToString) {
        self.0.insert(key.into(), value.to_string());
    }

    fn metadata(&mut self, key: &str, value: impl ToString) {
        self.set(&format!("langfuse.observation.metadata.{key}"), value)
    }

    fn finish(self) -> Vec<Value> {
        self.0
            .into_iter()
            .map(|(key, value)| json!({"key":key, "value":{"stringValue":value}}))
            .collect()
    }
}

fn kind(s: &SpanData) -> &'static str {
    match s.operation {
        Op::Run | Op::Workflow | Op::Resume | Op::Composite | Op::Lane | Op::Step | Op::Chat => {
            "chain"
        }
        Op::Turn | Op::Delegation => "agent",
        Op::Tool | Op::Shell | Op::Module => "tool",
        Op::ModelRequest
            if matches!(s.fields.source, Some(Source::Module | Source::Native))
                && !matches!(
                    s.fields.confidence,
                    Some(Confidence::Uncertain | Confidence::Unknown)
                ) =>
        {
            "generation"
        }
        Op::Title => "generation",
        Op::Usage if !s.events.is_empty() => "span",
        Op::Usage | Op::Steering => "event",
        _ => "span",
    }
}

fn attributes(s: &SpanData, environment: &str, op: Op, result: Outcome, kind: &str) -> Attributes {
    let f = &s.fields;
    let mut a = Attributes::default();
    a.set("langfuse.environment", environment);
    a.set("langfuse.observation.type", kind);
    a.set(
        "langfuse.trace.name",
        match s.area {
            Area::Workflow => Op::Run,
            Area::Chat => Op::Chat,
            Area::Agent => Op::Turn,
        }
        .as_str(),
    );
    a.set(
        "langfuse.observation.level",
        match result {
            Outcome::Failure | Outcome::Timeout | Outcome::Denied | Outcome::Refused => "ERROR",
            Outcome::Interrupted | Outcome::Unknown | Outcome::Retry => "WARNING",
            _ => "DEFAULT",
        },
    );
    a.metadata("operation", op.as_str());
    a.metadata("outcome", result.as_str());
    if result != Outcome::Success {
        a.set(
            "langfuse.observation.status_message",
            f.failure.map_or(result.as_str(), |v| v.as_str()),
        );
    }
    if let Some(session) = &f.session_id {
        a.set("langfuse.session.id", session);
    }
    // Carry only invariant values as trace attributes. Provider and model
    // may vary between sibling steps and must stay on each observation.
    for (key, value) in [
        ("run_id", &f.run_id),
        ("workflow_id", &f.workflow_id),
        ("workflow_version", &f.workflow_version),
    ] {
        if let Some(value) = value {
            a.set(&format!("langfuse.trace.metadata.{key}"), value);
        }
    }
    if let Value::Object(fields) = json!(f) {
        for (key, value) in fields {
            match value {
                Value::String(v) => a.metadata(&key, v),
                Value::Number(v) => a.metadata(&key, v),
                Value::Bool(v) => a.metadata(&key, v),
                _ => {} // nested usage and granted content are handled separately
            }
        }
    }
    a
}

fn usage(a: &mut Attributes, s: &SpanData) {
    let f = &s.fields;
    let Some(usage) = &f.usage else { return };
    // As with Bruk metrics, the turn owns ACP totals even when native
    // requests arrive later. A direct model step owns its own report.
    let measured = matches!(s.operation, Op::Turn | Op::Usage)
        && !matches!(
            f.source,
            Some(Source::Native | Source::Transcript | Source::CodexRollout)
        )
        || s.operation == Op::ModelRequest
            && f.source == Some(Source::Module)
            && kind(s) == "generation";
    a.metadata(
        "usage_kind",
        match s.operation {
            Op::Title => "background",
            Op::Turn => "turn_summary",
            Op::Usage => "after_turn",
            _ if measured => "generation",
            _ => "detail",
        },
    );
    if f.tokens_reported != Some(false) {
        let tokens = json!({
            "input":usage.input_tokens, "cache_read":usage.cache_read_tokens,
            "cache_write":usage.cache_write_tokens, "output":usage.output_tokens.saturating_add(usage.reasoning_tokens),
            "total":usage.total_tokens(),
        });
        a.metadata("tokens", usage.total_tokens());
        a.metadata("reasoning_tokens", usage.reasoning_tokens);
        if measured {
            a.set("langfuse.observation.usage_details", tokens);
        } else {
            a.metadata("usage_breakdown", tokens);
        }
    }
    // Langfuse may infer prices from model attributes, even without an
    // explicit cost. Keep the model filterable in metadata in that case.
    if let Some(cost) = usage.cost_micros {
        a.metadata("cost_micros", cost);
        a.metadata(
            "cost_source",
            if usage.cost_is_estimate {
                "estimate"
            } else {
                "reported"
            },
        );
        if usage.cost_is_estimate {
            a.metadata(
                "estimated_cost_usd",
                format!("{}.{:06}", cost / 1_000_000, cost % 1_000_000),
            );
        } else if measured {
            a.set(
                "langfuse.observation.cost_details",
                json!({"total":cost as f64/1_000_000.0}),
            );
            if let Some(model) = &f.reported_model {
                a.set("langfuse.observation.model.name", model);
            }
        }
    }
}

fn observation(s: &SpanData, environment: &str) -> Value {
    let mut attrs = attributes(s, environment, s.operation, s.outcome, kind(s));
    usage(&mut attrs, s);
    let content = &s.fields.content;
    // Langfuse resolves S3 URIs embedded even in ordinary input/output
    // text. Only the module's verified metadata may request this access.
    let safe = |v: &&String| !v.to_ascii_lowercase().contains("s3://");
    if let Some(input) = content
        .prompt
        .as_ref()
        .or(content.tool_input.as_ref())
        .filter(safe)
    {
        attrs.set("langfuse.observation.input", input);
    }
    if let Some(output) = content
        .reply
        .as_ref()
        .or(content.tool_output.as_ref())
        .filter(safe)
    {
        attrs.set("langfuse.observation.output", output);
    } else if content.tool_output.is_some() {
        attrs.metadata("tool_output_status", "filtered");
    }
    let mut span = json!({
        "traceId":s.context.trace_id,"spanId":s.context.span_id,"flags":1,
        "name":s.operation,"kind":if matches!(s.operation,Op::ModelRequest|Op::HttpAttempt) {3} else {1},
        "startTimeUnixNano":s.start_ns.to_string(),"endTimeUnixNano":s.end_ns.to_string(),
        "status":{"code":status(s.outcome)}, "attributes":attrs.finish()
    });
    if let Some(parent) = &s.parent_id {
        span["parentSpanId"] = json!(parent);
    }
    span
}

fn status(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::Success => 1,
        Outcome::Failure | Outcome::Timeout | Outcome::Denied | Outcome::Refused => 2,
        _ => 0,
    }
}

// OTLP span events have no independent ID. A deterministic child lets
// Langfuse present a response or HTTP attempt on the timeline once.
fn event(s: &SpanData, environment: &str, index: usize, event: &Event) -> Value {
    let digest = Sha256::digest(format!(
        "event:{}:{}:{index}",
        s.context.trace_id, s.context.span_id
    ));
    let id = hex::encode(digest);
    let mut attrs = attributes(s, environment, event.operation, event.outcome, "event");
    attrs.metadata("source", event.source.as_str());
    attrs.metadata("event_index", index + 1);
    for (key, value) in json!(event).as_object().unwrap() {
        if key.ends_with("tokens") && value.is_number() {
            attrs.metadata(key, value);
        }
    }
    json!({
        "traceId":s.context.trace_id,"spanId":&id[..16],"parentSpanId":s.context.span_id,
        "flags":1,"kind":1,"name":event.operation,"attributes":attrs.finish(),
        "startTimeUnixNano":event.time_ns.to_string(),"endTimeUnixNano":event.time_ns.to_string(),
        "status":{"code":status(event.outcome)}
    })
}

pub(super) fn encode(batch: &Batch, environment: &str) -> Value {
    let mut seen = BTreeSet::new();
    let mut spans = Vec::new();
    for record in &batch.records {
        let Record::Trace(s) = record else {
            continue;
        };
        if seen.insert((&s.context.trace_id, &s.context.span_id)) {
            spans.push(observation(s, environment));
            spans.extend(
                s.events
                    .iter()
                    .enumerate()
                    .map(|(i, e)| event(s, environment, i, e)),
            );
        }
    }
    envelope(&batch.resource, spans)
}

fn envelope(resource: &factory_module_api::telemetry::Resource, spans: Vec<Value>) -> Value {
    json!({"resourceSpans":[{
        "resource":{"attributes":[
            {"key":"service.name","value":{"stringValue":resource.service_name}},
            {"key":"service.version","value":{"stringValue":resource.service_version}}
        ]},
        "scopeSpans":[{"scope":{"name":factory_module_api::telemetry::SCOPE,"version":resource.service_version},"spans":spans}]
    }]})
}

fn role(link: &ArtifactLink) -> &'static str {
    match link.execution.role {
        Role::Producer => "produced",
        Role::Reviewer => "reviewed",
        Role::Consumer => "used",
    }
}

pub(super) fn add_links(payload: &mut Value, bucket: &crate::s3::Bucket, links: &[&ArtifactLink]) {
    for span in payload["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array_mut()
        .unwrap()
    {
        if span["name"] != Op::Step.as_str() {
            continue;
        }
        let mut attrs = Attributes::default();
        let mut counts = BTreeMap::new();
        let mut versions = BTreeSet::new();
        for link in links {
            if link.execution.run_id == span["traceId"]
                && link.execution.step_execution_id == span["spanId"]
                && let Some(uri) = bucket.reference(link)
                && versions.insert(&link.delivery.manifest.version_id)
            {
                let role = role(link);
                let index = counts.entry(role).or_insert(0);
                *index += 1;
                attrs.metadata(&format!("artifact_{role}_{index}"), uri);
            }
        }
        span["attributes"]
            .as_array_mut()
            .unwrap()
            .extend(attrs.finish());
    }
}

pub(super) fn attachment(
    resource: &factory_module_api::telemetry::Resource,
    environment: &str,
    link: &ArtifactLink,
    uri: &str,
) -> Value {
    let trace = &link.execution.run_id;
    let parent = &link.execution.step_execution_id;
    let version = &link.delivery.manifest.version_id;
    let digest = Sha256::digest(format!("artifact:{trace}:{parent}:{version}"));
    let id = hex::encode(digest);
    let mut attrs = Attributes::default();
    attrs.set("langfuse.environment", environment);
    attrs.set("langfuse.trace.name", Op::Run.as_str());
    attrs.set("langfuse.trace.metadata.run_id", trace);
    attrs.set("langfuse.observation.type", "event");
    attrs.metadata("step_execution_id", parent);
    attrs.metadata(&format!("artifact_{}_1", role(link)), uri);
    // A late publication occupies no extra time and carries no accounting data.
    let time = link.end_ns.to_string();
    envelope(
        resource,
        vec![json!({
            "traceId": trace, "spanId": &id[..16], "parentSpanId":parent, "kind":1,
            "name":"workflow.artifact","flags":1,"attributes": attrs.finish(),
            "startTimeUnixNano":time, "endTimeUnixNano":time, "status":{"code":1}
        })],
    )
}

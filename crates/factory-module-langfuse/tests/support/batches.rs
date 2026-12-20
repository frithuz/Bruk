//! Structured inputs shared by the wire tests and offline exporter.
use factory_module_api::{
    agent::UsageReport,
    exporter::{Batch, Destination},
    telemetry::{
        Area, Confidence, Content, Event, Fields, Operation as Op, Outcome as End, Record,
        Resource, Role, SCHEMA_VERSION, SCOPE, Source, SpanContext, SpanData,
    },
};
use serde_json::Value;

pub const ORIGIN: &str = "http://127.0.0.1:34554";

pub fn sample(start: u64) -> Batch {
    let id = |number: u64| format!("{:016x}", start + number);
    let session = format!("{}{}", id(100), id(101));
    let mut records = vec![];
    let mut span = |number: u64,
                    parent: Option<u64>,
                    op: Op,
                    result: End,
                    mut f: Fields,
                    events: Vec<Event>| {
        let (trace, provider) = match number {
            0..=19 => (1, "claude"),
            20..=39 => (2, "codex"),
            40..=59 => (3, "antigravity"),
            _ => (4, "bruk.openrouter"),
        };
        let chat = matches!(trace, 2 | 3);
        let trace_id = format!("{}{}", id(trace), id(trace + 5));
        f.provider = Some(provider.into());
        if chat {
            f.session_id = Some(session.clone());
        } else {
            f.run_id = Some(trace_id.clone());
            f.workflow_id = Some(id(99));
            f.workflow_version = Some(id(98));
        }
        let offset = if parent.is_none() { 0 } else { number % 20 };
        records.push(Record::Trace(Box::new(SpanData {
            area: if chat { Area::Chat } else { Area::Workflow },
            context: SpanContext {
                trace_id,
                span_id: id(number),
            },
            parent_id: parent.map(id),
            operation: op,
            start_ns: start + offset * 1_000_000,
            end_ns: start + (1000 - offset) * 1_000_000,
            outcome: result,
            fields: f,
            events,
        })))
    };
    let plain = Fields::default();
    let usage = UsageReport::default()
        .with_input_tokens(70)
        .with_cache_read_tokens(30)
        .with_output_tokens(13)
        .with_reasoning_tokens(7);
    let rollup = |n: u64| Fields {
        usage: Some(
            UsageReport::default()
                .with_input_tokens(70 * n)
                .with_cache_read_tokens(30 * n)
                .with_output_tokens(20 * n),
        ),
        source: Some(Source::Acp),
        role: Some(Role::Lead),
        ..Default::default()
    };
    let native = Fields {
        source: Some(Source::Native),
        confidence: Some(Confidence::Verified),
        ..Default::default()
    };
    span(0, None, Op::Run, End::Success, plain.clone(), vec![]);
    for i in 1..=2 {
        span(
            i,
            Some(0),
            Op::Step,
            if i == 1 { End::Failure } else { End::Success },
            Fields {
                step_execution_id: Some(id(i)),
                step_id: Some(id(97)),
                step_attempt: Some(i as u32),
                ..Default::default()
            },
            vec![],
        );
    }
    let mut turn = rollup(2);
    turn.usage = Some(
        usage
            .clone()
            .with_input_tokens(190)
            .with_cost_micros(2088)
            .with_cost_is_estimate(true),
    );
    span(3, Some(2), Op::Turn, End::Success, turn, vec![]);
    span(
        4,
        Some(3),
        Op::Interaction,
        End::Success,
        native.clone(),
        vec![],
    );
    for i in 5..=7 {
        span(
            i,
            Some(4),
            if i == 5 { Op::Title } else { Op::ModelRequest },
            End::Success,
            Fields {
                usage: Some(usage.clone()),
                reported_model: Some("claude-opus-5-5".into()),
                ..native.clone()
            },
            vec![],
        );
    }
    span(8, Some(4), Op::Tool, End::Success, native.clone(), vec![]);
    span(8, Some(4), Op::Tool, End::Success, native.clone(), vec![]);
    span(9, Some(0), Op::Workflow, End::Held, plain.clone(), vec![]);
    span(10, Some(0), Op::Resume, End::Success, plain.clone(), vec![]);
    span(20, None, Op::Chat, End::Success, plain.clone(), vec![]);
    span(21, Some(20), Op::Turn, End::Success, rollup(3), vec![]);
    span(
        22,
        Some(21),
        Op::Delegation,
        End::Success,
        plain.clone(),
        vec![],
    );
    span(
        23,
        Some(22),
        Op::Turn,
        End::Success,
        Fields {
            role: Some(Role::Child),
            ..rollup(1)
        },
        vec![],
    );
    for i in 24..=27 {
        span(
            i,
            Some(if i == 27 { 23 } else { 21 }),
            Op::ModelRequest,
            End::Success,
            native.clone(),
            vec![],
        );
    }
    let event = |source, operation, outcome, tokens| Event {
        time_ns: start + 50_000_000,
        source,
        operation,
        outcome,
        tokens,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
    };
    span(
        28,
        Some(24),
        Op::ProviderDetail,
        End::Success,
        native.clone(),
        vec![
            event(Source::Native, Op::HttpAttempt, End::Retry, None),
            event(Source::Native, Op::HttpAttempt, End::Success, None),
        ],
    );
    span(40, None, Op::Chat, End::Success, plain.clone(), vec![]);
    let mut ag = rollup(1);
    ag.usage = Some(usage.clone().with_input_tokens(302));
    span(41, Some(40), Op::Turn, End::Success, ag, vec![]);
    span(
        42,
        Some(41),
        Op::Usage,
        End::Success,
        Fields {
            source: Some(Source::Transcript),
            ..Default::default()
        },
        vec![
            event(Source::Transcript, Op::Usage, End::Success, Some(120)),
            event(Source::Transcript, Op::Usage, End::Success, Some(232)),
        ],
    );
    span(60, None, Op::Run, End::Success, plain, vec![]);
    span(
        61,
        Some(60),
        Op::ModelRequest,
        End::Success,
        Fields {
            reported_model: Some("bruk-synthetic".into()),
            requested_model: Some("auto".into()),
            usage: Some(usage.with_cost_micros(12345)),
            source: Some(Source::Module),
            ..Default::default()
        },
        vec![],
    );
    span(
        62,
        Some(61),
        Op::HttpAttempt,
        End::Success,
        Fields {
            http_status: Some(200),
            ..Default::default()
        },
        vec![],
    );
    span(
        63,
        Some(90),
        Op::ModelRequest,
        End::Unknown,
        Fields {
            confidence: Some(Confidence::Uncertain),
            ..native
        },
        vec![],
    );
    batch(records)
}

pub fn batch(records: Vec<Record>) -> Batch {
    Batch {
        destination: Destination {
            endpoint: format!("{ORIGIN}/api/public/otel/v1/traces"),
            project: "bruk554".into(),
        },
        version: SCHEMA_VERSION,
        scope: SCOPE.into(),
        resource: Resource {
            service_name: "Bruk".into(),
            service_version: "0.0.0".into(),
            environment: None,
        },
        records,
    }
}

pub const CHAT: [(&str, &str, u64); 2] = [
    ("What color is the sky?", "Blue.", 57_168),
    ("And the grass?", "Green.", 32_700),
];

pub fn chat_sample(start: u64) -> Batch {
    let mut records = vec![];
    for (i, (prompt, reply, tokens)) in CHAT.into_iter().enumerate() {
        let time = start + i as u64 * 2_000_000_000;
        let id = |n: u64| format!("{:016x}", time + n);
        let content = Content {
            prompt: Some(prompt.into()),
            reply: Some(reply.into()),
            ..Default::default()
        };
        for (depth, operation) in [(2, Op::Prompt), (1, Op::Turn), (0, Op::Chat)] {
            let mut fields = Fields {
                provider: Some("claude".into()),
                session_id: Some(format!("{start:032x}")),
                role: Some(Role::Lead),
                requested_model: Some("claude-opus-5-5".into()),
                ..Default::default()
            };
            if operation == Op::Turn {
                fields.source = Some(Source::Acp);
                fields.reported_model = fields.requested_model.clone();
                fields.usage = Some(
                    UsageReport::default()
                        .with_input_tokens(tokens - 20)
                        .with_output_tokens(20)
                        .with_cost_micros(2088)
                        .with_cost_is_estimate(true),
                );
            }
            fields.content = content.clone();
            records.push(Record::Trace(Box::new(SpanData {
                context: SpanContext {
                    trace_id: format!("{}{}", id(3), id(4)),
                    span_id: id(depth),
                },
                parent_id: (depth > 0).then(|| id(depth - 1)),
                area: Area::Chat,
                operation,
                start_ns: time + depth * 1_000_000,
                end_ns: time + (1000 - depth) * 1_000_000,
                outcome: End::Success,
                fields,
                events: vec![],
            })));
        }
    }
    batch(records)
}

/// Replay the model, title and tool paths from two isolated managed launches.
/// Only IDs, operation, source, outcome and numeric usage survive projection.
/// Epoch and duration are synthetic. Each saved edge keeps its original IDs.
pub fn managed(start: u64) -> Batch {
    let mut batch = batch(vec![]);
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../scripts/telemetry/langfuse/managed.json"
    ))
    .unwrap();
    for provider in ["claude", "codex"] {
        let case = &cases[provider];
        let usage = if provider == "claude" {
            UsageReport::default()
                .with_input_tokens(120)
                .with_cache_read_tokens(60)
                .with_cache_write_tokens(20)
                .with_output_tokens(40)
                .with_cost_micros(2088)
        } else {
            UsageReport::default()
                .with_input_tokens(140)
                .with_cache_read_tokens(60)
                .with_output_tokens(26)
                .with_reasoning_tokens(14)
        };
        let rows: Vec<(String, Option<String>, Op, Source, End)> =
            serde_json::from_value(case["spans"].clone()).unwrap();
        let parents = rows
            .iter()
            .map(|(id, parent, ..)| (id.as_str(), parent.as_deref()))
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(parents.len(), rows.len());
        for (span_id, parent_id, operation, source, outcome) in &rows {
            let mut depth = 0;
            let mut current = span_id.as_str();
            while let Some(parent) = parents[current] {
                depth += 1;
                assert!(depth < rows.len() as u64);
                current = parent;
            }
            let context = SpanContext {
                trace_id: case["trace"].as_str().unwrap().into(),
                span_id: span_id.clone(),
            };
            assert!(context.valid());
            batch.records.push(Record::Trace(Box::new(SpanData {
                context,
                parent_id: parent_id.clone(),
                area: Area::Chat,
                operation: *operation,
                start_ns: start + depth * 1_000_000,
                end_ns: start + 1_000_000_000 - depth * 1_000_000,
                outcome: *outcome,
                fields: Fields {
                    source: Some(*source),
                    provider: Some(provider.into()),
                    usage: (*operation == Op::Turn).then(|| usage.clone()),
                    ..Fields::default()
                },
                events: vec![],
            })));
        }
    }
    batch
}

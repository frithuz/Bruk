//! Exercise the wire encoder directly. The exporter tests send the same
//! structured inputs through the module's public interface.
use super::*;
use factory_module_api::{
    agent::UsageReport,
    telemetry::{Content, Event, Operation as Op, Outcome as End, Record, Source},
};
#[path = "../tests/support/batches.rs"]
mod batches;
use batches::*;

fn attr<'a>(s: &'a Value, key: &str) -> Option<&'a str> {
    s["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == key)?["value"]["stringValue"]
        .as_str()
}

#[test]
fn stable_observations_account_once_across_providers() {
    let batch = sample(1_800_000_000_000_000_000);
    assert!(batch.valid(TRACES));
    let original = batch.clone();
    let json = wire::encode(&batch, "test");
    assert_eq!(batch, original);
    let entries = json["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), batch.records.len() - 1 + 4);
    assert_eq!(
        entries
            .iter()
            .filter(|s| attr(s, "langfuse.observation.type") == Some("generation"))
            .count(),
        8
    );
    let measured: Vec<Value> = entries
        .iter()
        .filter_map(|s| attr(s, "langfuse.observation.usage_details"))
        .map(|v| serde_json::from_str(v).unwrap())
        .collect();
    assert_eq!(
        measured
            .iter()
            .map(|v| v["total"].as_u64().unwrap())
            .sum::<u64>(),
        240 + 480 + 352 + 120
    );
    assert_eq!(measured.last().unwrap()["output"], 20);
    assert_eq!(
        entries
            .iter()
            .filter(|s| attr(s, "langfuse.observation.cost_details").is_some())
            .count(),
        1
    );
    assert_eq!(
        entries
            .iter()
            .filter(|s| attr(s, "langfuse.observation.model.name").is_some())
            .count(),
        1
    );
    assert_eq!(
        attr(entries.last().unwrap(), "langfuse.observation.type"),
        Some("span")
    );
    assert_eq!(
        attr(&entries[1], "langfuse.observation.level"),
        Some("ERROR")
    );
    assert_eq!(
        attr(&entries[0], "langfuse.observation.level"),
        Some("DEFAULT")
    );
    assert!(!json.to_string().contains("observation.input"));
    assert!(!json.to_string().contains("observation.output"));
}

#[test]
fn approved_chat_roots_stand_alone_and_only_turns_count() {
    let sample = chat_sample(1_800_000_000_000_000_000);
    assert!(sample.valid(TRACES));
    // A root may be the only record in a delivery, long after the attempt.
    let spans: Vec<_> = sample
        .records
        .into_iter()
        .map(|record| {
            let mut encoded = wire::encode(&batch(vec![record]), "test");
            let spans = encoded["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array_mut()
                .unwrap();
            assert_eq!(spans.len(), 1);
            spans.pop().unwrap()
        })
        .collect();
    let groups = spans.as_chunks::<3>().0;
    assert_eq!(groups.len(), CHAT.len());
    assert_ne!(groups[0][2]["traceId"], groups[1][2]["traceId"]);
    let session = attr(&spans[0], "langfuse.session.id").unwrap();
    for (group, (input, output, tokens)) in groups.iter().zip(CHAT) {
        let [prompt, turn, root] = group;
        assert_eq!(root["name"], "chat.turn");
        assert!(root.get("parentSpanId").is_none());
        assert_eq!(turn["parentSpanId"], root["spanId"]);
        assert_eq!(prompt["parentSpanId"], turn["spanId"]);
        for span in group {
            assert_eq!(span["traceId"], root["traceId"]);
            assert_eq!(attr(span, "langfuse.session.id"), Some(session));
            assert_eq!(attr(span, "langfuse.observation.model.name"), None);
            assert_eq!(attr(span, "langfuse.observation.cost_details"), None);
        }
        for span in [root, prompt, turn] {
            assert_eq!(attr(span, "langfuse.observation.input"), Some(input));
            assert_eq!(attr(span, "langfuse.observation.output"), Some(output));
            if span != turn {
                assert_eq!(attr(span, "langfuse.observation.usage_details"), None);
            }
        }
        let usage: Value =
            serde_json::from_str(attr(turn, "langfuse.observation.usage_details").unwrap())
                .unwrap();
        assert_eq!(usage["total"], tokens);
        assert_eq!(
            attr(turn, "langfuse.observation.metadata.reported_model"),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            attr(turn, "langfuse.observation.metadata.cost_source"),
            Some("estimate")
        );
        assert_eq!(
            attr(turn, "langfuse.observation.metadata.estimated_cost_usd"),
            Some("0.002088")
        );
    }
}

#[test]
fn managed_ancestry_replay() {
    let batch = managed(1_800_000_000_000_000_000);
    let json = wire::encode(&batch, "test");
    let spans = json["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    assert_eq!(
        spans
            .iter()
            .filter(|s| s["name"] == "model.request")
            .count(),
        4
    );
    assert_eq!(
        spans.iter().filter(|s| s["name"] == "model.title").count(),
        2
    );
    assert_eq!(
        spans
            .iter()
            .filter(|s| attr(s, "langfuse.observation.usage_details").is_some())
            .count(),
        2
    );
}

#[test]
fn workflow_and_chat_text_cannot_create_external_media_references() {
    for mut batch in [sample(100), chat_sample(100)] {
        for record in &mut batch.records {
            if let Record::Trace(span) = record
                && span.parent_id.is_none()
            {
                span.fields.content.prompt = Some("![file](s3://unapproved/prompt.md)".into());
                span.fields.content.reply = Some("S3://unapproved/reply.json".into());
            }
        }
        assert!(
            !wire::encode(&batch, "test")
                .to_string()
                .contains("unapproved")
        );
    }
}

#[test]
fn codex_tool_and_rollout_children_explain_one_turn_charge() {
    use factory_module_api::telemetry::{ToolKind, ToolOutput};
    let mut sample = chat_sample(1_800_000_000_000_000_000);
    sample.records.truncate(3);
    for record in &mut sample.records {
        let Record::Trace(s) = record else {
            unreachable!()
        };
        s.fields.provider = Some("codex".into());
        s.fields.reported_model = None;
        s.fields.requested_model = None;
        if s.operation == Op::Turn {
            s.fields.usage = Some(
                UsageReport::default()
                    .with_input_tokens(70)
                    .with_cache_read_tokens(30)
                    .with_output_tokens(13)
                    .with_reasoning_tokens(7),
            );
        }
    }
    let Record::Trace(prompt) = &sample.records[0] else {
        unreachable!()
    };
    let mut tool = prompt.clone();
    tool.parent_id = Some(prompt.context.span_id.clone());
    tool.context.span_id = "aaaaaaaaaaaaaaaa".into();
    tool.operation = Op::Tool;
    tool.outcome = End::Failure;
    tool.fields.content = Content {
        tool_output: Some("command failed".into()),
        ..Default::default()
    };
    tool.fields.exit_code = Some(2);
    tool.fields.tool_kind = Some(ToolKind::Command);
    tool.fields.tool_output_status = Some(ToolOutput::Captured);
    let mut detail = prompt.clone();
    detail.context.span_id = "bbbbbbbbbbbbbbbb".into();
    detail.parent_id = Some(prompt.context.span_id.clone());
    detail.operation = Op::Usage;
    detail.fields.content = Content::default();
    detail.fields.source = Some(Source::CodexRollout);
    detail.events.push(Event {
        time_ns: detail.end_ns,
        source: Source::CodexRollout,
        operation: Op::Usage,
        outcome: End::Success,
        tokens: Some(120),
        input_tokens: Some(70),
        output_tokens: Some(13),
        cache_read_tokens: Some(30),
        cache_write_tokens: Some(0),
        reasoning_tokens: Some(7),
    });
    sample
        .records
        .extend([Record::Trace(tool), Record::Trace(detail)]);
    assert!(sample.valid(TRACES));
    let encoded = wire::encode(&sample, "test");
    let spans = encoded["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    let [prompt, turn, root, tool, detail, event] = spans.as_slice() else {
        panic!("unexpected hierarchy")
    };
    for (child, parent) in [
        (turn, root),
        (prompt, turn),
        (tool, prompt),
        (detail, prompt),
        (event, detail),
    ] {
        assert_eq!(child["traceId"], root["traceId"]);
        assert_eq!(child["parentSpanId"], parent["spanId"]);
    }
    assert_eq!(
        attr(tool, "langfuse.observation.output"),
        Some("command failed")
    );
    assert_eq!(
        attr(tool, "langfuse.observation.metadata.exit_code"),
        Some("2")
    );
    assert_eq!(attr(tool, "langfuse.observation.level"), Some("ERROR"));
    assert_eq!(
        attr(event, "langfuse.observation.metadata.source"),
        Some("codex_rollout")
    );
    assert_eq!(
        attr(event, "langfuse.observation.metadata.reasoning_tokens"),
        Some("7")
    );
    assert_eq!(attr(event, "langfuse.observation.type"), Some("event"));
    for span in spans {
        assert!(attr(span, "langfuse.observation.model.name").is_none());
        assert!(attr(span, "langfuse.observation.cost_details").is_none());
        assert_eq!(
            attr(span, "langfuse.observation.usage_details").is_some(),
            span == turn
        );
    }
}

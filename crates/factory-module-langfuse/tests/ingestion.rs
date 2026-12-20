//! Compare the synthetic Langfuse controls and the real module's HTTP bodies.
//! No test contacts a provider or starts an HTTP listener.
mod support;

use std::collections::{HashMap, HashSet};

use factory_module_api::{
    exporter::{Ack, Batch},
    telemetry::{Operation, Record, valid_id},
};
use serde_json::{Value, json};
use support::{batches, exporter, replay};

const START: u64 = 1_800_000_000_000_000_000;

fn spans(body: &Value) -> &[Value] {
    body["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap()
}

fn attr<'a>(span: &'a Value, name: &str) -> Option<&'a str> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == name)?["value"]["stringValue"]
        .as_str()
}

fn detail(span: &Value, field: &str) -> Value {
    attr(span, field)
        .map(|text| serde_json::from_str(text).unwrap())
        .unwrap_or_default()
}

fn tokens(span: &Value) -> u64 {
    let usage = detail(span, "langfuse.observation.usage_details");
    if usage.is_null() {
        return 0;
    }
    let actual: u64 = ["input", "cache_read", "cache_write", "output"]
        .iter()
        .map(|key| usage[key].as_u64().unwrap_or_default())
        .sum();
    assert_eq!(usage["total"], actual);
    actual
}

fn index<'a>(rows: impl IntoIterator<Item = &'a Value>) -> HashMap<&'a str, &'a Value> {
    let mut by_id = HashMap::new();
    for row in rows {
        let key = row["spanId"].as_str().unwrap();
        assert!(valid_id(key, 16));
        assert!(valid_id(row["traceId"].as_str().unwrap(), 32));
        if let Some(other) = by_id.insert(key, row) {
            assert_eq!(row, other, "conflicting duplicate");
        }
    }
    by_id
}

#[test]
fn independent_replay_repeats_one_child_and_delivers_the_title_after_the_root() {
    let bodies = replay::batches(START);
    assert_eq!(bodies.len(), 12);
    assert_eq!(spans(&bodies[1]), &spans(&bodies[0])[..1]);
    assert_eq!(spans(&bodies[0])[0]["name"], "claude_code.llm_request");
    assert_eq!(spans(&bodies[3])[0]["name"], "hold");
    assert_eq!(spans(&bodies[4])[0]["name"], "resume");
    assert_eq!(spans(&bodies[4])[1]["name"], "run");
    let title = &spans(&bodies[5])[0];
    assert_eq!(title["name"], "title");
    assert_eq!(
        attr(title, "langfuse.observation.metadata.background_tokens"),
        Some("120")
    );
    assert_eq!(tokens(title), 0);
    let rows = bodies.iter().flat_map(spans);
    assert_eq!(rows.clone().count(), 40);
    let unique = index(rows);
    assert_eq!(unique.len(), 39);
    let mut roots = HashSet::new();
    let mut sessions = HashSet::new();
    let mut errors = Vec::new();
    for row in unique.values() {
        let mut node = *row;
        let mut visited = HashSet::new();
        while let Some(parent) = node["parentSpanId"].as_str() {
            assert!(visited.insert(parent));
            node = unique[parent];
            assert_eq!(node["traceId"], row["traceId"]);
            for field in [
                "langfuse.trace.name",
                "langfuse.trace.metadata.workflow",
                "langfuse.trace.metadata.provider",
                "langfuse.session.id",
            ] {
                assert_eq!(attr(node, field), attr(row, field));
            }
        }
        if row.get("parentSpanId").is_none() {
            assert!(roots.insert(row["traceId"].as_str().unwrap()));
            if let Some(session) = attr(row, "langfuse.session.id") {
                sessions.insert(session);
            }
        }
        let failed = row["status"]["code"] == 2;
        assert_eq!(
            attr(row, "langfuse.observation.level"),
            Some(if failed { "ERROR" } else { "DEFAULT" })
        );
        if failed {
            errors.push(row["name"].as_str().unwrap());
        }
    }
    assert_eq!(roots.len(), 7);
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        spans(&bodies[9])[0]["traceId"],
        attr(
            &spans(&bodies[10])[0],
            "langfuse.observation.metadata.related_trace"
        )
        .unwrap()
    );
    errors.sort();
    assert_eq!(
        errors,
        ["failed", "responses.stream_request", "step.attempt.1"]
    );
}

#[test]
fn foreground_requests_and_transcript_events_reconcile_with_exported_turns() {
    let bodies = replay::batches(START);
    let unique = index(bodies.iter().flat_map(spans));
    let mut control = HashMap::<_, u64>::new();
    for row in unique.values() {
        let case = attr(row, "langfuse.trace.name").unwrap();
        let provider = attr(row, "langfuse.trace.metadata.provider").unwrap();
        match case {
            "workflow" | "delegation" => *control.entry(provider).or_default() += tokens(row),
            "transcript" => {
                assert_eq!(tokens(row), 0);
                assert_ne!(attr(row, "langfuse.observation.type"), Some("generation"));
                if row["name"] == "response" {
                    *control.entry(provider).or_default() +=
                        attr(row, "langfuse.observation.metadata.tokens")
                            .unwrap()
                            .parse::<u64>()
                            .unwrap();
                }
            }
            "partial" => assert_eq!(tokens(row), 0),
            _ => {}
        }
    }
    assert_eq!(
        control,
        HashMap::from([("claude", 240), ("codex", 480), ("antigravity", 352)])
    );
    assert_eq!(
        attr(
            &spans(&bodies[8])[0],
            "langfuse.observation.metadata.known_tokens"
        ),
        Some("120")
    );

    let body = exporter::payload(&batches::sample(START));
    let rows = spans(&body);
    assert_eq!(rows.len(), 31);
    assert_eq!(index(rows).len(), rows.len());
    assert_eq!(rows.iter().filter(|s| s["name"] == "agent.tool").count(), 1);
    let mut measured = HashMap::<_, u64>::new();
    let mut turns = Vec::new();
    for row in rows {
        assert!(attr(row, "langfuse.observation.input").is_none());
        assert!(attr(row, "langfuse.observation.output").is_none());
        let provider = attr(row, "langfuse.observation.metadata.provider").unwrap();
        if provider == "bruk.openrouter" {
            continue;
        }
        if row["name"] == "agent.turn" {
            assert_eq!(
                attr(row, "langfuse.observation.metadata.usage_kind"),
                Some("turn_summary")
            );
            *measured.entry(provider).or_default() += tokens(row);
            turns.push(tokens(row));
        } else {
            assert_eq!(tokens(row), 0);
        }
    }
    assert_eq!(measured, control);
    assert_eq!(turns, [240, 360, 120, 352]);
}

#[test]
fn only_a_reported_price_enables_model_pricing_in_the_exporter() {
    let control = replay::batches(START);
    let [_, inferred, reported, unknown] = spans(control.last().unwrap()) else {
        panic!("missing controls")
    };
    let model = "langfuse.observation.model.name";
    let price = "langfuse.observation.cost_details";
    for row in [inferred, reported, unknown] {
        assert_eq!(tokens(row), 120);
    }
    assert_eq!(attr(inferred, model), Some("bruk-synthetic"));
    assert!(attr(inferred, price).is_none());
    assert_eq!(attr(reported, model), Some("bruk-synthetic"));
    assert_eq!(detail(reported, price), json!({"total":0.012345}));
    assert_eq!(
        attr(unknown, "langfuse.observation.metadata.model"),
        Some("bruk-synthetic")
    );
    assert!(attr(unknown, model).is_none() && attr(unknown, price).is_none());

    let body = exporter::payload(&batches::sample(START));
    let mut priced = 0;
    for row in spans(&body) {
        if attr(row, price).is_some() || attr(row, model).is_some() {
            assert_eq!(row["name"], "model.request");
            assert_eq!(
                attr(row, "langfuse.observation.metadata.provider"),
                Some("bruk.openrouter")
            );
            assert_eq!(tokens(row), 120);
            assert_eq!(attr(row, model), attr(reported, model));
            assert_eq!(detail(row, price), detail(reported, price));
            priced += 1;
        }
    }
    assert_eq!(priced, 1);
}

// Exercise separate public exporter calls. Delaying a root or title must
// preserve the IDs, parentage and accounting of a single batch.
fn delayed(batch: Batch, late: impl Fn(&Record) -> bool) -> Value {
    let original = exporter::payload(&batch);
    let (later, early) = batch.records.into_iter().partition(late);
    let first = exporter::payload(&batches::batch(early));
    let second = exporter::payload(&batches::batch(later));
    let split = index(spans(&first).iter().chain(spans(&second)));
    assert_eq!(split.len(), spans(&first).len() + spans(&second).len());
    assert_eq!(split, index(spans(&original)));
    original
}

#[test]
fn delayed_chat_roots_preserve_two_answers_and_estimated_costs() {
    let body = delayed(
        batches::chat_sample(START),
        |r| matches!(r,Record::Trace(s) if s.parent_id.is_none()),
    );
    let rows = spans(&body);
    assert_eq!(rows.len(), 6);
    let session = attr(&rows[0], "langfuse.session.id").unwrap();
    assert!(!session.is_empty());
    assert_ne!(rows[0]["traceId"], rows[3]["traceId"]);
    for (group, (question, answer, total)) in rows.as_chunks::<3>().0.iter().zip(batches::CHAT) {
        let [prompt, turn, root] = group;
        assert_eq!(root["name"], "chat.turn");
        assert_eq!(turn["name"], "agent.turn");
        assert_eq!(turn["parentSpanId"], root["spanId"]);
        assert_eq!(prompt["parentSpanId"], turn["spanId"]);
        for row in group {
            assert_eq!(row["traceId"], root["traceId"]);
            assert_eq!(attr(row, "langfuse.session.id"), Some(session));
            assert_eq!(attr(row, "langfuse.observation.input"), Some(question));
            assert_eq!(attr(row, "langfuse.observation.output"), Some(answer));
            assert!(attr(row, "langfuse.observation.model.name").is_none());
            assert!(attr(row, "langfuse.observation.cost_details").is_none());
        }
        assert_eq!(tokens(turn), total);
        assert_eq!(group.iter().map(tokens).sum::<u64>(), total);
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
fn managed_requests_and_late_titles_keep_every_recorded_edge() {
    let body = delayed(
        batches::managed(START),
        |r| matches!(r,Record::Trace(s) if s.operation==Operation::Title),
    );
    let rows = index(spans(&body));
    assert_eq!(rows.len(), 42);
    let expected: Value = serde_json::from_str(include_str!(
        "../../../scripts/telemetry/langfuse/managed.json"
    ))
    .unwrap();
    for provider in ["claude", "codex"] {
        let graph = &expected[provider];
        let mut requests = 0;
        let mut titles = 0;
        let mut total = 0;
        for edge in graph["spans"].as_array().unwrap() {
            let row = rows[edge[0].as_str().unwrap()];
            assert_eq!(row["traceId"], graph["trace"]);
            assert_eq!(row["parentSpanId"], edge[1]);
            assert_eq!(row["name"], edge[2]);
            assert_eq!(
                attr(row, "langfuse.observation.metadata.source"),
                edge[3].as_str()
            );
            assert_eq!(
                attr(row, "langfuse.observation.metadata.outcome"),
                edge[4].as_str()
            );
            assert_eq!(
                attr(row, "langfuse.observation.metadata.provider"),
                Some(provider)
            );
            let turn = row["name"] == "agent.turn";
            total += tokens(row);
            assert_eq!(tokens(row), if turn { 240 } else { 0 });
            let cost = detail(row, "langfuse.observation.cost_details");
            if turn && provider == "claude" {
                assert_eq!(cost, json!({"total":0.002088}));
            } else {
                assert!(cost.is_null());
            }
            if row["name"] == "model.title" || row["name"] == "model.request" {
                if row["name"] == "model.title" {
                    titles += 1;
                } else {
                    requests += 1;
                }
                let mut parent = row;
                let mut visited = HashSet::new();
                while parent["name"] != "agent.turn" {
                    let id = parent["parentSpanId"].as_str().unwrap();
                    assert!(visited.insert(id));
                    parent = rows[id];
                    assert_eq!(parent["traceId"], graph["trace"]);
                }
            }
        }
        assert_eq!((requests, titles, total), (2, 1, 240));
    }
}

#[test]
fn partial_rejections_never_acknowledge_the_whole_batch() {
    let batch = batches::sample(START);
    for (count, expected) in [
        (json!(0), Ack::Delivered {}),
        (json!("0"), Ack::Delivered {}),
        (json!("2"), Ack::Partial { rejected: 2 }),
        (json!(1), Ack::Partial { rejected: 1 }),
        (json!("bad"), Ack::Rejected {}),
    ] {
        let (ack, _) = exporter::send(&batch, json!({"partialSuccess":{"rejectedSpans":count}}));
        assert_eq!(ack, expected);
    }
}

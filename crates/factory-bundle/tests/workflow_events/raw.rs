//! Check the wire data independently of the SQL reports.
use super::{
    metadata,
    workflow::{self, Signal, attrs, check_log, decimal, nonempty, records},
};
use anyhow::{Context, Result, ensure};
use factory_module_api::telemetry::{valid_id, workflow::Declarations};
use factory_test_support::CollectorCapture;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

const DOCUMENT: &str = include_str!("../../../../examples/workflow-events/document.json");
const EXPECTED: &str = include_str!("../../../../examples/artifacts/expected.json");

struct Log<'a> {
    record: &'a Value,
    data: Value,
}

fn step(log: &Log<'_>, span: &Value, launch: &Value) -> Result<()> {
    let Log { record, data } = log;
    let facts = attrs(span)?;
    ensure!(
        facts["bruk.run_id"] == data["bruk.run_id"],
        "wrong workflow trace"
    );
    if record["eventName"] == "run.metadata" {
        ensure!(span["name"] == "workflow.run", "wrong launch span");
        return Ok(());
    }
    ensure!(
        record["spanId"] == data["bruk.step_execution_id"]
            && span["name"] == "workflow.step"
            && facts["bruk.outcome"].is_string()
            && facts["bruk.outcome"] == data["bruk.outcome"],
        "wrong step span"
    );
    let occurred = decimal(&record["timeUnixNano"])?;
    let start = decimal(&span["startTimeUnixNano"])?;
    let end = decimal(&span["endTimeUnixNano"])?;
    ensure!(
        occurred > start && occurred <= end && data["bruk.duration_ns"] == occurred - start,
        "step duration outside span"
    );
    let observed = launch["bruk.metadata.conditions.observed_ns"]
        .as_u64()
        .context("missing launch sample time")?;
    let installed = launch["bruk.metadata.conditions.installed_bytes"]
        .as_u64()
        .context("missing installed memory")?;
    ensure!(
        data["bruk.conditions.observed_ns"] == occurred
            && occurred > observed
            && data
                .as_object()
                .unwrap()
                .keys()
                .filter(|key| key.starts_with("bruk.conditions."))
                .count()
                == 2
            && data["bruk.conditions.available_bytes"]
                .as_u64()
                .is_some_and(|n| n <= installed),
        "missing or invalid later observation"
    );
    Ok(())
}

fn module_span(document: bool, item: &Value, direct: &Value) -> Result<()> {
    let facts = attrs(direct)?;
    ensure!(
        item["operation"].is_string()
            && item["operation"] == direct["name"]
            && item["outcome"].is_string()
            && item["outcome"] == facts["bruk.outcome"]
            && item["start_ns"] == decimal(&direct["startTimeUnixNano"])?
            && item["end_ns"] == decimal(&direct["endTimeUnixNano"])?,
        "module span timing or outcome"
    );
    if !document && item["operation"] == "agent.turn" {
        let usage = &item["fields"]["usage"];
        ensure!(
            usage["input_tokens"] == 10
                && facts["bruk.usage.input_tokens"] == 10
                && usage["output_tokens"] == 2
                && facts["bruk.usage.output_tokens"] == 2
                && usage["cost_micros"] == facts["bruk.usage.cost_micros"],
            "module and Collector usage"
        );
    }
    let reply = &item["fields"]["content"]["reply"];
    ensure!(
        *reply == facts["bruk.content.reply"]
            && if document
                && matches!(
                    item["operation"].as_str(),
                    Some("agent.prompt" | "agent.turn")
                )
            {
                reply == "ORDINARY_REPLY_CONTROL"
            } else {
                reply.is_null()
            },
        "unexpected reply capture"
    );
    Ok(())
}

fn traces(
    document: bool,
    capture: &CollectorCapture,
    module: &[Value],
    logs: &[Log<'_>],
    launch: &Value,
) -> Result<()> {
    let mut spans = HashMap::new();
    for span in records(&capture.traces, Signal::Traces)? {
        let trace = span["traceId"].as_str().context("missing trace ID")?;
        let id = span["spanId"].as_str().context("missing span ID")?;
        ensure!(
            valid_id(trace, 32) && valid_id(id, 16) && spans.insert((trace, id), span).is_none(),
            "invalid or duplicate span"
        );
    }
    if document {
        for operation in ["agent.prompt", "agent.turn"] {
            ensure!(
                spans
                    .values()
                    .filter(|span| span["name"] == operation)
                    .count()
                    == 1,
                "expected a single document {operation}"
            );
        }
    }
    let mut ids = HashSet::new();
    for log in logs {
        let record = log.record;
        let key = (
            record["traceId"].as_str().context("no Log trace")?,
            record["spanId"].as_str().context("no Log span")?,
        );
        step(
            log,
            spans.get(&key).context("Log refers to missing span")?,
            launch,
        )?;
        ids.insert(log.data["bruk.event_id"].as_str().unwrap());
    }
    for batch in module {
        for record in nonempty(batch, "records")? {
            match batch["version"].as_u64() {
                Some(2) => ensure!(
                    ids.remove(record["event_id"].as_str().context("no module event ID")?),
                    "unexpected or duplicate module occurrence"
                ),
                Some(1) if record["signal"] == "trace" => {
                    let item = &record["record"];
                    let ctx = &item["context"];
                    let key = (
                        ctx["trace_id"].as_str().context("no module trace")?,
                        ctx["span_id"].as_str().context("no module span")?,
                    );
                    module_span(
                        document,
                        item,
                        spans
                            .remove(&key)
                            .context("unexpected or duplicate module span")?,
                    )?;
                }
                Some(1) if record["signal"] == "metric" => {}
                _ => anyhow::bail!("unrecognized module signal"),
            }
        }
    }
    ensure!(
        spans.is_empty() && ids.is_empty(),
        "module missing spans or events"
    );
    Ok(())
}

fn development(events: &[&Log<'_>], schema: &Declarations) -> Result<()> {
    ensure!(events.len() == 26, "expected 26 authored events");
    let mut executions = HashMap::new();
    let mut lanes = HashSet::new();
    for event in events {
        let data = &event.data;
        let step = data["bruk.step_id"].as_str().unwrap();
        let attempt = data["bruk.step_attempt"]
            .as_u64()
            .context("missing attempt")?;
        let execution = data["bruk.step_execution_id"].as_str().unwrap();
        ensure!(
            attempt > 0 && *executions.entry((step, attempt)).or_insert(execution) == execution,
            "event/attempt mismatch"
        );
        if event.record["eventName"] == "delivery.review_completed" {
            lanes.insert(data["bruk.lane_id"].as_str().context("missing lane")?);
        }
    }
    ensure!(lanes.len() == 2, "missing parallel lanes");
    let expected: Value = serde_json::from_str(EXPECTED)?;
    let mut attempts = Vec::new();
    for visit in nonempty(&expected, "attempts")? {
        let name = visit["invoke"]
            .as_str()
            .context("missing expected invocation")?;
        attempts.push(
            schema
                .steps
                .get(name)
                .context("unknown expected step")?
                .as_str(),
        );
    }
    let mut actual = executions.keys().map(|(step, _)| *step).collect::<Vec<_>>();
    actual.sort_unstable();
    attempts.sort_unstable();
    ensure!(
        actual == attempts && executions.values().collect::<HashSet<_>>().len() == attempts.len(),
        "missing or duplicate attempts"
    );
    Ok(())
}

fn privacy(capture: &CollectorCapture, module: &Value, document: bool) -> Result<()> {
    workflow::privacy(&serde_json::to_string(&capture.logs)?, false)?;
    workflow::privacy(&serde_json::to_string(&capture.metrics)?, false)?;
    let traces = serde_json::to_string(&capture.traces)?;
    let recorded = module.to_string();
    workflow::module_privacy(&recorded)?;
    for (recipient, payload) in [("Collector", traces), ("module", recorded)] {
        workflow::privacy(&payload, document)?;
        // traces() and module_span() require the control on the sole prompt
        // and turn. Count all fields to rule out extra copies anywhere else.
        if document {
            ensure!(
                payload.matches("ORDINARY_REPLY_CONTROL").count() == 2,
                "unexpected document reply count at {recipient}"
            );
        }
    }
    Ok(())
}

pub fn verify(
    case: &str,
    capture: &CollectorCapture,
    module: &Value,
    profile: &Path,
    before: Option<u64>,
) -> Result<()> {
    let document = case == "document";
    let all = matches!(case, "large" | "small" | "document");
    privacy(capture, module, document)?;
    let batches = module.as_array().context("expected recorded batches")?;
    if !all {
        ensure!(
            batches.is_empty() && capture.traces.is_empty() && capture.metrics.is_empty(),
            "delivery without a grant"
        );
    }
    if case == "off" {
        ensure!(capture.logs.is_empty(), "Logs after stop");
        return Ok(());
    }
    let schema: Declarations = serde_json::from_str(if document {
        DOCUMENT
    } else {
        workflow::DEVELOPMENT
    })?;
    let mut logs = Vec::new();
    let mut ids = HashSet::new();
    let mut runs = HashSet::new();
    for record in records(&capture.logs, Signal::Logs)? {
        let data = check_log(record, &schema)?;
        if !all {
            ensure!(
                record.get("traceId").is_none()
                    && record.get("spanId").is_none()
                    && data
                        .as_object()
                        .unwrap()
                        .keys()
                        .all(|k| !k.starts_with("bruk.conditions.")
                            && !k.starts_with("bruk.system.")),
                "context or machine fields with only Logs enabled"
            );
        }
        runs.insert(data["bruk.run_id"].as_str().unwrap().to_owned());
        ensure!(
            ids.insert(data["bruk.event_id"].as_str().unwrap().to_owned()),
            "duplicate event ID"
        );
        logs.push(Log { record, data });
    }
    ensure!(runs.len() == 1, "expected a single profile run");
    let (launches, events): (Vec<_>, Vec<_>) = logs
        .iter()
        .partition(|r| r.record["eventName"] == "run.metadata");
    let [launch] = launches.as_slice() else {
        anyhow::bail!("expected a single launch")
    };
    metadata::check(
        case,
        profile,
        &launch.data,
        schema
            .workflow_id
            .as_deref()
            .context("missing workflow identity")?,
        before,
    )?;
    if matches!(case, "revoke" | "interrupt") {
        ensure!(
            case != "revoke"
                || events
                    .iter()
                    .any(|r| r.record["eventName"] == "delivery.plan_written"),
            "no delivery before revocation"
        );
        ensure!(
            events.iter().all(|r| {
                let step = r.data["bruk.step_id"].as_str().unwrap();
                (step.starts_with("planning.") || step.starts_with("review."))
                    && r.record["eventName"] != "delivery.plan_approved"
            }),
            "unexpected delivery after interruption"
        );
        return Ok(());
    }
    if all {
        ensure!(
            !records(&capture.metrics, Signal::Metrics)?.is_empty(),
            "missing authorized metrics"
        );
        traces(document, capture, batches, &logs, &launch.data)?;
    }
    if document {
        ensure!(
            events.len() == 1
                && events[0].record["eventName"] == "publishing.quality_checked"
                && events[0].data["bruk.workflow.passed"] == false
                && events[0].data["bruk.workflow.criterion"] == "citations",
            "document decision"
        );
        return Ok(());
    }
    development(&events, &schema)
}

#[test]
fn missing_or_repeated_launch_and_restricted_fields_fail_before_using_a_profile() {
    use serde_json::json;
    let source = include_str!("../../../../examples/workflow-events/queries/fixtures/logs.jsonl");
    let mut batch: Value = serde_json::from_str(source.lines().next().unwrap()).unwrap();
    for (rows, error) in [
        (vec![1], "expected a single launch"),
        (vec![0, 0], "duplicate event ID"),
        (vec![0, 1], "machine fields without a grant"),
    ] {
        let mut changed = batch.clone();
        let logs = &mut changed["resourceLogs"][0]["scopeLogs"][0]["logRecords"];
        *logs = Value::Array(rows.into_iter().map(|i: usize| logs[i].clone()).collect());
        let capture = CollectorCapture {
            logs: vec![changed],
            ..Default::default()
        };
        let error_seen = verify("logs", &capture, &json!([]), Path::new(""), None).unwrap_err();
        assert!(error_seen.to_string().contains(error), "{error_seen}");
    }
    batch["private"] = json!("NOTE_CANARY");
    let captured = CollectorCapture {
        logs: vec![batch],
        ..Default::default()
    };
    let diagnostic = verify("logs", &captured, &json!([]), Path::new(""), None).unwrap_err();
    assert!(diagnostic.to_string().contains("sensitive telemetry"));
    assert!(!diagnostic.to_string().contains("NOTE_CANARY"));
}

#[test]
fn a_log_must_fall_inside_the_step_and_report_the_observed_duration() {
    use serde_json::json;
    let record = json!({"timeUnixNano":"123","spanId":"step"});
    let mut log = Log {
        record: &record,
        data: json!({
            "bruk.run_id":"run","bruk.step_execution_id":"step","bruk.duration_ns":23,
            "bruk.outcome":"success","bruk.conditions.observed_ns":123,"bruk.conditions.available_bytes":35
        }),
    };
    let launch = json!({"bruk.metadata.conditions.observed_ns":99,"bruk.metadata.conditions.installed_bytes":40});
    let mut span = json!({"name":"workflow.step","startTimeUnixNano":"100","endTimeUnixNano":"124",
        "attributes":[{"key":"bruk.run_id","value":{"stringValue":"run"}},
            {"key":"bruk.outcome","value":{"stringValue":"success"}}]});
    step(&log, &span, &launch).unwrap();
    span["endTimeUnixNano"] = json!("122");
    assert!(step(&log, &span, &launch).is_err());
    span["endTimeUnixNano"] = json!("124");
    for (key, value) in [
        ("bruk.duration_ns", 24),
        ("bruk.conditions.available_bytes", 42),
        ("bruk.conditions.observed_ns", 122),
    ] {
        let initial = log.data[key].clone();
        log.data[key] = json!(value);
        assert!(step(&log, &span, &launch).is_err(), "{key}");
        log.data[key] = initial;
    }
}

#[test]
fn valid_document_replies_cannot_hide_copies_in_logs_metrics_or_other_attributes() {
    use serde_json::json;
    let operations = ["agent.prompt", "agent.turn"];
    let spans = operations.map(|name| {
        json!({"name":name,"attributes":[
            {"key":"bruk.content.reply","value":{"stringValue":"ORDINARY_REPLY_CONTROL"}}
        ]})
    });
    let records = operations.map(|operation| json!({
        "signal":"trace", "record":{"operation":operation,"fields":{"content":{"reply":"ORDINARY_REPLY_CONTROL"}}}
    }));
    let module = json!([{"version":1,"records":records}]);
    let mut capture = CollectorCapture {
        traces: vec![json!({"resourceSpans":[{"scopeSpans":[{"spans":spans}]}]})],
        ..Default::default()
    };
    privacy(&capture, &module, true).unwrap();
    for leak in [
        json!({"version":2,"records":[{"event_id":"id","data":{"message":"ORDINARY_REPLY_CONTROL"}}]}),
        json!({"version":1,"records":[{"signal":"metric","record":{"label":"ORDINARY_REPLY_CONTROL"}}]}),
    ] {
        let mut extra = module.clone();
        extra.as_array_mut().unwrap().push(leak);
        assert!(privacy(&capture, &extra, true).is_err());
    }
    capture.traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][1]["attributes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"other","value":{"stringValue":"ORDINARY_REPLY_CONTROL"}}));
    assert!(privacy(&capture, &module, true).is_err());
}

#[test]
fn only_the_document_control_turn_carries_a_reply() {
    use serde_json::json;
    let item = json!({"operation":"agent.turn","outcome":"success","start_ns":1,"end_ns":2,
        "fields":{"content":{"reply":"ORDINARY_REPLY_CONTROL"},"usage":{"input_tokens":10,"output_tokens":2,"cost_micros":200}}});
    let mut span = json!({"name":"agent.turn","startTimeUnixNano":"1","endTimeUnixNano":"2",
        "attributes":[{"key":"bruk.outcome","value":{"stringValue":"success"}},
            {"key":"bruk.usage.input_tokens","value":{"intValue":"10"}},
            {"key":"bruk.usage.output_tokens","value":{"intValue":"2"}},
            {"key":"bruk.usage.cost_micros","value":{"intValue":"200"}},
            {"key":"bruk.content.reply","value":{"stringValue":"ORDINARY_REPLY_CONTROL"}}]});
    module_span(true, &item, &span).unwrap();
    assert!(module_span(false, &item, &span).is_err());
    span["attributes"].as_array_mut().unwrap().pop();
    assert!(module_span(true, &item, &span).is_err());
    let mut regular = item;
    regular["fields"]["content"]["reply"] = Value::Null;
    module_span(false, &regular, &span).unwrap();
    regular["fields"]["usage"]["cost_micros"] = json!(201);
    assert!(module_span(false, &regular, &span).is_err());
}

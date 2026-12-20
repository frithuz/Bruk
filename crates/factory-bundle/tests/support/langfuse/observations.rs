//! Compare stored observations with the submitted wire data. Keep server
//! values out of all output, even when a query or comparison fails.
use super::{Client, Mode};
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

type Rows<'a> = HashMap<&'a str, &'a Value>;

fn attr<'a>(span: &'a Value, name: &str) -> Option<&'a str> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == name)?["value"]["stringValue"]
        .as_str()
}

fn details(span: &Value, key: &str) -> Result<Value> {
    attr(span, key)
        .map(serde_json::from_str)
        .transpose()
        .map(|v| v.unwrap_or(Value::Null))
        .map_err(|_| anyhow::anyhow!("invalid submitted details"))
}

fn compare(mode: Mode, sent: &Value, row: &Value) -> Result<()> {
    ensure!(
        row["name"] == sent["name"]
            && row["traceId"] == sent["traceId"]
            && row.get("parentObservationId") == Some(&sent["parentSpanId"]),
        "stored ancestry changed"
    );
    for (time, raw) in [
        ("startTime", "startTimeUnixNano"),
        ("endTime", "endTimeUnixNano"),
    ] {
        let actual = row[time]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .context("missing observation time")?;
        let ns = sent[raw]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .context("missing submitted time")?;
        ensure!(
            actual.timestamp_millis() == ns / 1_000_000,
            "stored timestamp changed"
        );
    }
    let kind = attr(sent, "langfuse.observation.type").context("missing observation kind")?;
    ensure!(
        row["type"] == kind.to_ascii_uppercase()
            && row["level"].as_str() == attr(sent, "langfuse.observation.level"),
        "stored type or level changed"
    );
    ensure!(
        row["sessionId"] == attr(sent, "langfuse.session.id").unwrap_or(""),
        "stored session changed"
    );
    let fields = if mode == Mode::Replay {
        [
            ("provider", "langfuse.trace.metadata.provider"),
            ("workflow", "langfuse.trace.metadata.workflow"),
        ]
    } else {
        [
            ("provider", "langfuse.observation.metadata.provider"),
            ("outcome", "langfuse.observation.metadata.outcome"),
        ]
    };
    for (key, source) in fields {
        if let Some(value) = attr(sent, source) {
            ensure!(row["metadata"][key] == value, "stored metadata changed");
        }
    }
    if mode == Mode::Replay
        && let Some(tokens) = attr(sent, "langfuse.observation.metadata.tokens")
    {
        let value = &row["metadata"]["tokens"];
        ensure!(
            value.as_u64().or_else(|| value.as_str()?.parse().ok())
                == Some(tokens.parse().context("invalid submitted event tokens")?),
            "stored event tokens changed"
        );
    }
    for (key, source) in [
        ("input", "langfuse.observation.input"),
        ("output", "langfuse.observation.output"),
    ] {
        ensure!(
            row[key] == json!(attr(sent, source)),
            "stored content changed"
        );
    }
    if mode == Mode::Chat {
        ensure!(
            row["isRootObservation"] == sent.get("parentSpanId").is_none()
                && row["model"].is_null(),
            "incorrect chat root or model"
        );
        if sent["name"] == "agent.turn" {
            ensure!(
                row["metadata"]["reported_model"] == "claude-opus-5-5"
                    && row["metadata"]["cost_source"] == "estimate"
                    && row["metadata"]["estimated_cost_usd"] == 0.002088,
                "chat estimate metadata changed"
            );
        }
    }
    let usage = details(sent, "langfuse.observation.usage_details")?;
    ensure!(
        row["usageDetails"].is_object() && row["usageDetails"]["total"] == usage["total"],
        "stored token total changed"
    );
    if mode == Mode::Replay && sent["name"] == "inferred" {
        // Pricing is optional in a new project. If enabled it must use the
        // fixture price, never a price inferred for a real model.
        ensure!(
            matches!(row.get("totalCost"), Some(Value::Null))
                || row["totalCost"]
                    .as_f64()
                    .is_some_and(|n| (n - 0.014).abs() < 1e-9),
            "unexpected inferred price"
        );
    } else {
        let cost = details(sent, "langfuse.observation.cost_details")?;
        ensure!(
            row.get("totalCost") == Some(&cost["total"]),
            "stored price changed"
        );
    }
    Ok(())
}

fn filters(client: &Client, mode: Mode, expected: &Rows) -> Result<()> {
    let filters: &[(&str, &str, &[&str])] = match mode {
        Mode::Replay => &[("model", "bruk-synthetic", &["inferred", "reported"])],
        Mode::Module => &[
            ("model", "bruk-synthetic", &["model.request"]),
            ("level", "ERROR", &["workflow.step"]),
            ("metadata.outcome", "retry", &["http.attempt"]),
        ],
        Mode::Routes => &[
            (
                "level",
                "ERROR",
                &["workflow.step", "workflow.step", "workflow.shell"],
            ),
            ("name", "wait.approval", &["wait.approval"]),
            (
                "type",
                "TOOL",
                &[
                    "agent.tool",
                    "workflow.shell",
                    "workflow.shell",
                    "workflow.shell",
                ],
            ),
            ("model", "gpt-5.5", &["model.request"]),
            ("metadata.outcome", "retry", &["http.attempt"]),
            ("metadata.usage_kind", "turn_summary", &["agent.turn"; 4]),
        ],
        _ => &[],
    };
    for &(field, value, names) in filters {
        let mut rule = json!({"column":field,"type":"string","operator":"=","value":value});
        if let Some(key) = field.strip_prefix("metadata.") {
            rule["column"] = json!("metadata");
            rule["type"] = json!("stringObject");
            rule["key"] = json!(key);
        }
        let mut seen = HashSet::new();
        let mut matched = vec![];
        let rows = client.observations(Some(rule))?;
        for row in &rows {
            let id = row["id"].as_str().context("missing filtered ID")?;
            if let Some(sent) = expected.get(id) {
                let matches = match field {
                    "name" => sent["name"] == value,
                    "model" => attr(sent, "langfuse.observation.model.name") == Some(value),
                    "type" => attr(sent, "langfuse.observation.type")
                        .is_some_and(|kind| kind.eq_ignore_ascii_case(value)),
                    _ => attr(sent, &format!("langfuse.observation.{field}")) == Some(value),
                };
                ensure!(
                    matches && seen.insert(id) && sent["name"] == row["name"],
                    "duplicate or changed filter match"
                );
                matched.push(row["name"].as_str().context("missing filter name")?);
            }
        }
        matched.sort_unstable();
        let mut want = names.to_vec();
        want.sort_unstable();
        ensure!(
            matched == want,
            "unexpected observation filter results for {field}"
        );
    }
    Ok(())
}

fn totals(mode: Mode, rows: &Rows) -> Result<u64> {
    let mut tokens = HashMap::<_, u64>::new();
    let mut events = 0u64;
    let mut chats = HashSet::new();
    let mut managed = 0;
    for row in rows.values() {
        let amount = row["usageDetails"]["total"].as_u64().unwrap_or_default();
        if amount != 0 {
            let provider = row["metadata"]["provider"]
                .as_str()
                .context("missing usage provider")?;
            *tokens.entry(provider).or_default() += amount;
        }
        if mode == Mode::Replay && row["metadata"]["provider"] == "antigravity" {
            ensure!(
                row["type"] != "GENERATION",
                "transcript counted as generation"
            );
            if row["type"] == "EVENT" {
                let value = &row["metadata"]["tokens"];
                let n = value
                    .as_u64()
                    .or_else(|| value.as_str()?.parse().ok())
                    .context("missing transcript tokens")?;
                events = events.checked_add(n).context("invalid transcript tokens")?;
            }
        }
        if mode != Mode::Managed && row["name"] == "chat.turn" {
            let session = row["sessionId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("missing conversation ID")?;
            chats.insert(session);
        }
        if mode == Mode::Managed
            && matches!(row["name"].as_str(), Some("model.request" | "model.title"))
        {
            let mut current = *row;
            let mut seen = HashSet::new();
            while current["name"] != "agent.turn" {
                let id = current["parentObservationId"]
                    .as_str()
                    .context("missing managed parent")?;
                ensure!(seen.insert(id), "cycle in managed ancestry");
                current = rows.get(id).context("missing managed observation")?;
                ensure!(
                    current["traceId"] == row["traceId"],
                    "foreign managed parent"
                );
            }
            ensure!(
                current["usageDetails"]["total"] == 240,
                "wrong managed turn usage"
            );
            managed += 1;
        }
    }
    if matches!(mode, Mode::Module | Mode::Chat | Mode::Routes) {
        ensure!(chats.len() == 1, "wrong session grouping");
    }
    let expected = match mode {
        Mode::Replay => {
            ensure!(events == 352 + 120, "transcript token mismatch");
            HashMap::from([("claude", 240), ("codex", 480), ("synthetic", 360)])
        }
        Mode::Module => HashMap::from([
            ("claude", 240),
            ("codex", 480),
            ("antigravity", 352),
            ("bruk.openrouter", 120),
        ]),
        Mode::Chat => HashMap::from([("claude", 89_868)]),
        Mode::Managed => {
            ensure!(managed == 6, "missing managed requests or titles");
            HashMap::from([("claude", 240), ("codex", 240)])
        }
        Mode::Routes => {
            ensure!(tokens.values().sum::<u64>() == 832, "route token mismatch");
            return Ok(832);
        }
    };
    ensure!(tokens == expected, "stored usage mismatch");
    Ok(tokens.values().sum())
}

pub(super) fn verify(client: &Client, port: u16, mode: Mode, bodies: &[Value]) -> Result<Value> {
    let mut expected = Rows::new();
    let mut repeated = None;
    let mut links = BTreeSet::new();
    let base = format!("http://127.0.0.1:{port}/project/bruk554");
    for body in bodies {
        for resource in body["resourceSpans"]
            .as_array()
            .context("missing resource")?
        {
            for scope in resource["scopeSpans"].as_array().context("missing scope")? {
                for span in scope["spans"]
                    .as_array()
                    .context("missing submitted spans")?
                {
                    let id = span["spanId"].as_str().context("missing span ID")?;
                    if let Some(first) = expected.insert(id, span) {
                        ensure!(
                            mode == Mode::Replay && repeated.replace(id).is_none() && first == span,
                            "unexpected duplicate submission"
                        );
                    }
                    let linked = if mode == Mode::Routes {
                        matches!(
                            span["name"].as_str(),
                            Some("wait.approval" | "workflow.resume")
                        )
                    } else {
                        span.get("parentSpanId").is_none()
                    };
                    if linked {
                        let trace = span["traceId"].as_str().context("missing trace ID")?;
                        ensure!(
                            factory_module_api::telemetry::valid_id(trace, 32),
                            "unexpected trace ID"
                        );
                        links.insert(format!("{base}/traces/{trace}"));
                    }
                    if let Some(session) = attr(span, "langfuse.session.id") {
                        ensure!(
                            factory_module_api::telemetry::valid_id(session, 32),
                            "unexpected session ID"
                        );
                        links.insert(format!("{base}/sessions/{session}"));
                    }
                }
            }
        }
    }
    ensure!(!expected.is_empty(), "no submitted observations");
    loop {
        let snapshot = client.observations(None)?;
        let mut rows = Rows::new();
        let mut duplicate = false;
        for row in &snapshot {
            let id = row["id"].as_str().context("missing observation ID")?;
            if let Some(span) = expected.get(id) {
                compare(mode, span, row)?;
                if rows.insert(id, row).is_some() {
                    ensure!(
                        !duplicate && repeated == Some(id),
                        "repeated observation, use a fresh project"
                    );
                    duplicate = true;
                }
            }
        }
        if rows.len() == expected.len() {
            let tokens = totals(mode, &rows)?;
            filters(client, mode, &expected)?;
            return Ok(
                json!({"mode":format!("{mode:?}").to_ascii_lowercase(),"observations":rows.len(),
                "rows":rows.len()+usize::from(duplicate),"tokens":tokens,"links":links}),
            );
        }
        client.wait(1)?;
    }
}

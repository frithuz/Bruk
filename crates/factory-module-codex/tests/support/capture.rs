//! Offline attribution check for BRUK-551. Errors never include capture data.
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

type Checked<T> = Result<T, &'static str>;
type Index<'a> = HashMap<&'a str, &'a Value>;

fn fingerprint(id: &str) -> String {
    hex::encode(&Sha256::digest(id.as_bytes())[..6])
}

fn sensitive(text: &str) -> bool {
    [
        "REPO551",
        "ERROR551",
        "HOST551",
        "RESULT551",
        "PROMPT551",
        "ANSWER551",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

fn rows(folder: &Path, name: &str) -> Checked<Vec<Value>> {
    let text = fs::read_to_string(folder.join(name)).map_err(|_| "missing or unreadable log")?;
    text.lines()
        .map(|line| {
            let row: Value = serde_json::from_str(line).map_err(|_| "invalid JSON line")?;
            if !row.is_object() {
                return Err("expected log record");
            }
            // Check decoded strings as well, including escaped canaries.
            if name == "collector" && (sensitive(line) || sensitive(&row.to_string())) {
                return Err("sensitive collector data");
            }
            Ok(row)
        })
        .collect()
}

fn lowercase_hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn id(value: &str, width: usize) -> bool {
    lowercase_hex(value, width) && value.bytes().any(|b| b != b'0')
}

fn list<'a>(row: &'a Value, key: &str) -> Checked<&'a [Value]> {
    row[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or("missing span collection")
}

fn index(rows: &[Value]) -> Checked<Index<'_>> {
    let mut spans = Index::new();
    for row in rows {
        for resource in list(&row["data"], "resourceSpans")? {
            for scope in list(resource, "scopeSpans")? {
                for span in list(scope, "spans")? {
                    let key = span["spanId"].as_str().ok_or("missing span ID")?;
                    if !id(key, 16)
                        || !span["traceId"].as_str().is_some_and(|s| id(s, 32))
                        || span["name"].as_str().is_none_or(str::is_empty)
                        || span
                            .get("parentSpanId")
                            .is_some_and(|p| !p.as_str().is_some_and(|s| id(s, 16)))
                    {
                        return Err("invalid span");
                    }
                    if spans.insert(key, span).is_some() {
                        return Err("duplicate span");
                    }
                }
            }
        }
    }
    // Validate every retained parent, including links above agent.turn.
    // A missing parent can reflect an interrupted capture. A conflicting
    // trace or a cycle can never be a valid partial path.
    let mut checked = HashSet::new();
    for (&start, span) in &spans {
        let mut path = HashSet::new();
        let mut key = start;
        while let Some(node) = spans.get(key) {
            if node["traceId"] != span["traceId"] || !path.insert(key) {
                return Err("foreign or cyclic parent");
            }
            if checked.contains(key) {
                break;
            }
            let Some(parent) = node["parentSpanId"].as_str() else {
                break;
            };
            key = parent;
        }
        checked.extend(path);
    }
    Ok(spans)
}

fn turn<'a>(spans: &Index<'a>, context: &str, title: bool) -> Checked<Option<&'a Value>> {
    let fields = context.split('-').collect::<Vec<_>>();
    let ["00", trace, start, flags] = fields.as_slice() else {
        return Err("invalid traceparent");
    };
    if !id(trace, 32) || !id(start, 16) || !lowercase_hex(flags, 2) {
        return Err("invalid traceparent");
    }
    let mut current = *start;
    let mut request = false;
    while let Some(span) = spans.get(current) {
        if span["traceId"] != *trace {
            return Err("foreign traceparent");
        }
        match span["name"].as_str() {
            Some("agent.turn") => {
                if !request {
                    return Err("missing model request");
                }
                return Ok(Some(span));
            }
            Some(name @ ("model.title" | "model.request")) => {
                if (name == "model.title") != title {
                    return Err("wrong title or primary request");
                }
                request = true;
            }
            _ => {}
        }
        let Some(parent) = span["parentSpanId"].as_str() else {
            break;
        };
        current = parent;
    }
    Ok(None)
}

fn usage(turn: &Value) -> Checked<u64> {
    let mut keys = HashSet::new();
    let mut total = 0u64;
    for attr in list(turn, "attributes")? {
        let key = attr["key"].as_str().ok_or("missing attribute key")?;
        if key.starts_with("bruk.usage.") && key.ends_with("_tokens") {
            if !keys.insert(key) {
                return Err("duplicate usage counter");
            }
            let value = &attr["value"]["intValue"];
            let tokens = value
                .as_u64()
                .or_else(|| value.as_str()?.parse().ok())
                .ok_or("invalid usage counter")?;
            total = total.checked_add(tokens).ok_or("token total overflow")?;
        }
    }
    Ok(total)
}

pub fn verify(folder: &Path) -> Checked<Value> {
    const MIXED: [&str; 7] = ["lead", "helper", "tool", "first", "resume", "alpha", "beta"];
    if !fs::read(folder.join("otlp"))
        .map_err(|_| "missing competing log")?
        .is_empty()
    {
        return Err("competing route received data");
    }
    let records = rows(folder, "collector")?;
    let spans = index(&records)?;
    let calls = rows(folder, "calls")?;
    let mut turns = Index::new();
    let mut primary = HashSet::new();
    let mut mixed = false;
    let (mut requests, mut titles, mut unfinished, mut disabled) = (0, 0, 0, 0);
    for row in &calls {
        let Some(context) = row.get("traceparent") else {
            continue;
        };
        let label = row["label"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("missing label")?;
        if label.starts_with("repooff") {
            if !context.is_null() && context != "" {
                return Err("disabled context was sent");
            }
            disabled += 1;
            continue;
        }
        let title = label.ends_with("_title");
        let case = label.strip_suffix("_title").unwrap_or(label);
        mixed |= MIXED.contains(&case);
        let Some(found) = turn(
            &spans,
            context.as_str().ok_or("missing traceparent")?,
            title,
        )?
        else {
            // Cancelled streams and the original override replay may have no
            // completed path. They must never be counted as verified turns.
            unfinished += 1;
            continue;
        };
        if turns
            .insert(case, found)
            .is_some_and(|prior| prior["spanId"] != found["spanId"])
        {
            return Err("turn changed within scenario");
        }
        if title {
            titles += 1;
        } else {
            primary.insert(case);
            requests += 1;
        }
    }
    if requests + titles + unfinished + disabled == 0 {
        return Err("no requests");
    }
    let mut report = json!({"spans": spans.len(), "primary":requests, "titles":titles, "unfinished":unfinished, "off":disabled});
    // The mixed series includes lead, helper, tool, parallel and resumed
    // turns. Override-only and disabled-only runs use the same file format.
    if mixed {
        if !MIXED.iter().all(|name| primary.contains(name)) {
            return Err("missing primary request");
        }
        if turns["lead"]["traceId"] != turns["helper"]["traceId"]
            || turns["lead"]["spanId"] == turns["helper"]["spanId"]
            || turns["first"]["traceId"] == turns["resume"]["traceId"]
            || turns["alpha"]["traceId"] == turns["beta"]["traceId"]
        {
            return Err("wrong trace or turn grouping");
        }
        for (label, expected) in [("lead", 360), ("helper", 120), ("tool", 240)] {
            let span = turns[label];
            let tokens = usage(span)?;
            if tokens != expected {
                return Err("wrong token total");
            }
            report[label] = json!({
                "trace": fingerprint(span["traceId"].as_str().unwrap()),
                "turn": fingerprint(span["spanId"].as_str().unwrap()),
                "tokens": tokens,
            });
        }
    }
    Ok(report)
}

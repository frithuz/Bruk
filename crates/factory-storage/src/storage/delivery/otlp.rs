//! OTLP/HTTP JSON Logs with the exact signed record as a string body.
//! No general logs, transcripts or diagnostic telemetry are subscribed.
use super::{Batch, Response};
use crate::storage::audit;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn encode(batch: &Batch) -> Option<String> {
    let mut logs = Vec::with_capacity(batch.records.len());
    for (i, signed) in batch.records.iter().enumerate() {
        let seq = batch.first + i as u64;
        if !audit::valid_record(signed, &batch.run, seq) {
            return None;
        }
        let record = serde_json::from_str::<Value>(signed).ok()?;
        let event = serde_json::from_str::<Value>(record["event"].as_str()?).ok()?;
        let nanos = |field: &str| {
            event[field]
                .as_u64()?
                .checked_mul(1_000_000)
                .map(|n| n.to_string())
        };
        let mut log = json!({
            "timeUnixNano":nanos("time_ms")?,
            "observedTimeUnixNano":nanos("recorded_ms")?,
            "body":{"stringValue":signed},
            "attributes":[
                {"key":"bruk.event_id","value":{"stringValue":event["event_id"].as_str()?}},
                {"key":"bruk.run_id","value":{"stringValue":batch.run}},
                {"key":"bruk.sequence","value":{"intValue":seq.to_string()}},
                {"key":"bruk.batch_id","value":{"stringValue":batch.id}}
            ]
        });
        for (name, field, n) in [("traceId", "trace_id", 32), ("spanId", "span_id", 16)] {
            if let Some(id) = event[field].as_str()
                && id.len() == n
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && id.bytes().any(|b| b != b'0')
            {
                log[name] = json!(id);
            }
        }
        logs.push(log);
    }
    let data = json!({"resourceLogs":[{
        "resource":{"attributes":[{"key":"service.name","value":{"stringValue":"Bruk"}}]},
        "scopeLogs":[{"scope":{"name":"bruk.audit","version":"1"},"logRecords":logs}]
    }]})
    .to_string();
    (data.len() <= 4 * 1024 * 1024).then_some(data)
}

fn ack(bytes: &[u8], count: usize) -> Response {
    let invalid = Response::Unconfirmed("ack");
    let Ok(Value::Object(reply)) = serde_json::from_slice::<Value>(bytes) else {
        return invalid;
    };
    let Some(partial) = reply.get("partialSuccess") else {
        return if reply.is_empty() {
            Response::Accepted
        } else {
            invalid
        };
    };
    let Some(partial) = partial.as_object() else {
        return invalid;
    };
    let Some(n) = partial.get("rejectedLogRecords") else {
        return if partial.keys().all(|key| key == "errorMessage") {
            Response::Accepted
        } else {
            invalid
        };
    };
    match n.as_u64().or_else(|| n.as_str()?.parse().ok()) {
        Some(0) => Response::Accepted,
        Some(n) if n <= count as u64 => Response::Partial(n),
        _ => invalid,
    }
}

pub(super) fn send(
    url: &str,
    authorization: &str,
    json: &str,
    fingerprint: String,
    count: usize,
) -> Response {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .max_redirects(0)
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into();
    let Ok(mut reply) = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Authorization", authorization)
        .send(json.as_bytes())
    else {
        return Response::Retry("offline", 0);
    };
    match reply.status().as_u16() {
        200 if reply
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
            }) =>
        {
            match reply.body_mut().with_config().limit(65536).read_to_vec() {
                Ok(bytes) => ack(&bytes, count),
                Err(_) => Response::Unconfirmed("unreadable"),
            }
        }
        200..=299 => Response::Unconfirmed("ack"),
        401 | 403 => Response::Unauthorized(fingerprint),
        408 | 429 | 502 | 503 | 504 => {
            let after = reply
                .headers()
                .get("retry-after")
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            Response::Retry("throttled", after)
        }
        _ => Response::Rejected("rejected"),
    }
}

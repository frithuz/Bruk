//! Inspect every received envelope before comparing across batch boundaries.
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use factory_test_support::Request;
use serde_json::{Value, json};

use super::routes;

#[derive(Default)]
pub(super) struct Delivery {
    pub spans: Vec<Value>,
    pub metrics: Vec<Value>,
    pub rows: Vec<Value>,
}

pub(super) fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("canary") || lower.contains("langfuse")
}

pub(super) fn attribute<'a>(row: &'a Value, name: &str) -> Option<&'a Value> {
    let fields = row["attributes"].as_array()?;
    let value = fields.iter().find(|a| a["key"] == name)?["value"].as_object()?;
    if value.len() != 1 {
        return None;
    }
    value.values().next()
}

fn list<'a>(data: &'a Value, key: &str) -> Result<&'a [Value]> {
    data[key]
        .as_array()
        .filter(|v| !v.is_empty())
        .map(Vec::as_slice)
        .context("empty or invalid telemetry envelope")
}

fn items(data: &Value, resources: &str, scopes: &str, items: &str) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for group in list(data, resources)? {
        for scope in list(group, scopes)? {
            rows.extend_from_slice(list(scope, items)?);
        }
    }
    Ok(rows)
}

fn inspect(request: &Request) -> Result<Value> {
    ensure!(
        request.method == "POST" && request.header("content-type") == Some("application/json"),
        "expected JSON POST"
    );
    let mut auth = None;
    for (name, value) in &request.headers {
        if name.eq_ignore_ascii_case("authorization") {
            ensure!(
                auth.replace(value.as_str()).is_none(),
                "duplicate authorization"
            );
        } else {
            ensure!(
                !sensitive(name)
                    && !sensitive(value)
                    && !name.to_ascii_lowercase().contains("authorization"),
                "sensitive header"
            );
        }
    }
    if request.path == "/v1/traces" {
        ensure!(auth == Some("Bearer KEY_CANARY"), "wrong trace key");
    } else {
        ensure!(auth.is_none(), "authorization crossed routes");
    }
    let body: Value = serde_json::from_slice(&request.body).context("invalid telemetry JSON")?;
    ensure!(
        body.as_object().is_some_and(|o| o.len() == 1),
        "mixed signals"
    );
    // Inspect decoded JSON too, so Unicode escapes cannot conceal a canary.
    let text = body.to_string();
    ensure!(
        !sensitive(&text) && !sensitive(&String::from_utf8_lossy(&request.body)),
        "sensitive telemetry content"
    );
    if request.path == "/v1/metrics" {
        ensure!(!text.contains("session.id"), "private metric label");
    }
    Ok(body)
}

pub(super) fn verify(case: &str, requests: &[Arc<Request>]) -> Result<Value> {
    if case == "off" {
        ensure!(requests.is_empty(), "disabled route delivered data");
        return Ok(json!({"requests":0}));
    }
    let mut delivery = Delivery::default();
    for request in requests {
        let body = inspect(request)?;
        match request.path.as_str() {
            "/v1/traces" if case != "relay" => {
                delivery
                    .spans
                    .extend(items(&body, "resourceSpans", "scopeSpans", "spans")?)
            }
            "/v1/metrics" if case != "relay" => {
                delivery
                    .metrics
                    .extend(items(&body, "resourceMetrics", "scopeMetrics", "metrics")?)
            }
            "/records" if super::relay(case) => {
                delivery.rows.extend_from_slice(list(&body, "rows")?)
            }
            _ => bail!("unexpected destination"),
        }
    }
    routes::compare(case, &delivery)
}

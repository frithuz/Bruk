//! Concurrent Langfuse, direct OTLP and SDK delivery through a verified Dev snapshot.
//! The viewer receives a single project check, traces through a deliberate 429,
//! then exactly one recovery span under the replacement grant.
use std::collections::{HashMap, HashSet};

use anyhow::bail;

#[cfg(test)]
mod tests;

use super::{
    delivery::{self, attribute},
    routes, *,
};

const PROJECTS: &str = "/api/public/projects";
const INGEST: &str = "/api/public/otel/v1/traces";
const TOKENS: u64 = 832;

pub struct Report {
    pub summary: Value,
    /// Only validated trace requests accepted by the original project.
    pub approved: Vec<Value>,
}

pub fn from_checkout(root: &Path, rebuild: bool) -> Result<Report> {
    let temp = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()?;
    let snapshot = crate::self_host::snapshot(root, &temp.path().join("Private Dev.app"), rebuild)?;
    exercise(&snapshot, Duration::from_secs(95))
}

pub fn exercise(snapshot: &Snapshot, timeout: Duration) -> Result<Report> {
    with_relay(timeout, |binary, root| {
        let requests = observe(snapshot, "viewer", binary, &root.join("relay"), timeout)?;
        verify(&requests)
    })
}

enum Delivery {
    Independent,
    Connection,
    Accepted(Value, Vec<Value>),
    Denied(Value),
    Replacement(Value),
}

fn field<'a>(span: &'a Value, name: &str) -> Option<&'a str> {
    attribute(span, name)?.as_str()
}

fn classify(request: &Request) -> Result<Delivery> {
    if !matches!(request.path.as_str(), PROJECTS | INGEST) {
        return Ok(Delivery::Independent);
    }
    let mut project = None;
    let mut version = None;
    let mut auth = None;
    for (name, value) in &request.headers {
        let slot = match name.to_ascii_lowercase().as_str() {
            "authorization" => &mut auth,
            "x-langfuse-ingestion-version" => &mut version,
            "langfuse-project-id" => &mut project,
            _ => {
                ensure!(
                    !delivery::sensitive(name)
                        && !delivery::sensitive(value)
                        && !name.to_ascii_lowercase().contains("authorization"),
                    "sensitive viewer header"
                );
                continue;
            }
        };
        ensure!(
            slot.replace(value.as_str()).is_none(),
            "duplicate viewer header"
        );
    }
    ensure!(
        auth == Some("Bearer VIEWER_CANARY") && version == Some("4"),
        "wrong viewer credential or version"
    );
    if request.path == PROJECTS {
        ensure!(
            request.method == "GET" && request.body.is_empty() && project == Some("bruk554"),
            "invalid project check"
        );
        return Ok(Delivery::Connection);
    }
    ensure!(
        request.method == "POST" && request.header("content-type") == Some("application/json"),
        "expected viewer JSON POST"
    );
    let body: Value = serde_json::from_slice(&request.body).context("invalid viewer JSON")?;
    ensure!(
        !body.to_string().to_ascii_lowercase().contains("canary")
            && !String::from_utf8_lossy(&request.body)
                .to_ascii_lowercase()
                .contains("canary"),
        "sensitive viewer data"
    );
    ensure!(
        body.as_object().is_some_and(|o| o.len() == 1),
        "mixed viewer signals"
    );
    let mut rows = delivery::items(&body, "resourceSpans", "scopeSpans", "spans")?;
    for row in &rows {
        let mut seen = HashSet::new();
        for item in row["attributes"]
            .as_array()
            .context("missing viewer attributes")?
        {
            let key = item["key"].as_str().context("invalid viewer attribute")?;
            ensure!(
                key.starts_with("langfuse.")
                    && seen.insert(key)
                    && item["value"]["stringValue"].is_string(),
                "invalid viewer attribute"
            );
        }
        ensure!(
            field(row, "langfuse.observation.type").is_some_and(|t| !t.is_empty()),
            "missing viewer dialect"
        );
    }
    match project {
        Some("bruk554")
            if rows.iter().any(|s| {
                s["name"] == "wait.machine"
                    && field(s, "langfuse.observation.metadata.outcome") == Some("held")
            }) =>
        {
            ensure!(rows.len() == 1, "unexpected companions to refused wait");
            Ok(Delivery::Denied(rows.remove(0)))
        }
        Some("bruk554") => Ok(Delivery::Accepted(body, rows)),
        Some("second") => {
            ensure!(
                rows.len() == 1
                    && rows[0]["name"] == "workflow.recovery"
                    && rows[0].get("parentSpanId").is_none(),
                "replacement inherited old work"
            );
            Ok(Delivery::Replacement(rows.remove(0)))
        }
        _ => bail!("unknown project"),
    }
}

pub(super) fn reply(request: &Request) -> Result<Response> {
    Ok(match classify(request)? {
        Delivery::Connection => Response::json(200, &json!({"data":[{"id":"bruk554"}]})),
        Delivery::Denied(_) => {
            let mut reply = Response::json(429, &json!({}));
            reply.headers.push(("Retry-After".into(), "5".into()));
            reply
        }
        _ => Response::json(200, &json!({})),
    })
}

fn same_span(direct: &Value, viewer: &Value) -> Result<()> {
    ensure!(
        ["traceId", "spanId", "parentSpanId", "name"]
            .iter()
            .all(|key| direct.get(key) == viewer.get(key))
            && field(direct, "bruk.outcome")
                == field(viewer, "langfuse.observation.metadata.outcome")
            && field(direct, "bruk.role") == field(viewer, "langfuse.observation.metadata.role")
            && field(direct, "gen_ai.provider.name")
                == field(viewer, "langfuse.observation.metadata.provider"),
        "viewer ancestry or outcome changed"
    );
    Ok(())
}

fn verify(requests: &[Arc<Request>]) -> Result<Report> {
    let mut independent = vec![];
    let mut connected = false;
    let mut approved = vec![];
    let mut accepted = HashMap::new();
    let mut denied = None;
    let mut recovery = None;
    for request in requests {
        match classify(request)? {
            Delivery::Independent => independent.push(request.clone()),
            Delivery::Connection => {
                ensure!(!connected, "duplicate project check");
                connected = true;
            }
            Delivery::Accepted(body, rows) => {
                ensure!(
                    connected && denied.is_none(),
                    "delivery outside active grant"
                );
                for row in rows {
                    let id = row["spanId"]
                        .as_str()
                        .context("missing viewer span ID")?
                        .to_owned();
                    ensure!(accepted.insert(id, row).is_none(), "duplicate viewer span");
                }
                approved.push(body);
            }
            Delivery::Denied(row) => {
                ensure!(
                    connected && denied.replace(row).is_none(),
                    "wait retried after revocation"
                );
            }
            Delivery::Replacement(row) => {
                ensure!(
                    denied.is_some() && recovery.replace(row).is_none(),
                    "unexpected replacement delivery"
                );
            }
        }
    }
    let denied = denied.context("missing refused wait")?;
    let recovery = recovery.context("missing replacement recovery")?;
    let independent = delivery::collect("viewer", &independent)?;
    routes::independent_routes(&independent, TOKENS)?;
    compare(&independent.spans, &accepted, &denied, &recovery)?;
    let summary = json!({
        "direct":independent.spans.len(),
        "relay":independent.rows.iter().filter(|s|s.get("span").is_some()).count(),
        "viewer":accepted.len(),
        "tokens":TOKENS,
    });
    Ok(Report { summary, approved })
}

fn compare(
    direct: &[Value],
    accepted: &HashMap<String, Value>,
    denied: &Value,
    recovery: &Value,
) -> Result<()> {
    let mut interrupted = vec![];
    let mut cleanup = 0;
    let mut recovered = 0;
    let mut expected = 0;
    for row in direct {
        let name = row["name"].as_str().context("missing operation")?;
        if row["traceId"] == denied["traceId"] {
            interrupted.push(name);
            if name == "wait.machine" {
                same_span(row, denied)?;
            }
            if name != "workflow.preflight" {
                continue;
            }
        }
        if row.get("parentSpanId").is_none() {
            if name == "workflow.cleanup" {
                cleanup += 1;
                continue;
            }
            if name == "workflow.recovery" {
                same_span(row, recovery)?;
                recovered += 1;
                continue;
            }
        }
        let id = row["spanId"].as_str().context("missing span")?;
        same_span(row, accepted.get(id).context("missing viewer delivery")?)?;
        expected += 1;
    }
    ensure!(
        interrupted
            == [
                "workflow.preflight",
                "wait.machine",
                "workflow.resume",
                "workflow.run"
            ],
        "revoked workflow incomplete"
    );
    ensure!(
        cleanup == 1 && recovered == 1,
        "missing work after revocation"
    );
    ensure!(expected == accepted.len(), "extra viewer delivery");
    let traces = accepted
        .values()
        .map(|s| s["traceId"].as_str())
        .collect::<HashSet<_>>();
    ensure!(traces.len() == 5, "unexpected viewer trace count");
    check_usage(accepted)
}

fn check_usage(rows: &HashMap<String, Value>) -> Result<()> {
    let mut total = 0u64;
    let mut chats = vec![];
    let mut chat_provider = None;
    let mut counts = vec![];
    for span in rows.values() {
        if span["name"] == "chat.turn" {
            chats.push(field(span, "langfuse.session.id").context("missing session")?);
            // Third-party provider names are private. Both chat roots and
            // their turns should carry the same profile-local opaque ID.
            let provider = field(span, "langfuse.observation.metadata.provider")
                .context("missing chat provider")?;
            ensure!(
                provider.len() == 32
                    && provider.bytes().all(|b| b.is_ascii_hexdigit())
                    && chat_provider
                        .replace(provider)
                        .is_none_or(|p| p == provider),
                "unexpected chat provider"
            );
        }
        if let Some(data) = field(span, "langfuse.observation.usage_details") {
            let usage: Value = serde_json::from_str(data).context("invalid viewer usage")?;
            let n = usage["total"].as_u64().context("missing viewer usage")?;
            total = total.checked_add(n).context("invalid viewer usage")?;
            let provider = field(span, "langfuse.observation.metadata.provider")
                .context("missing provider")?;
            let operation = span["name"].as_str().context("missing operation")?;
            counts.push((operation, provider, n));
            if provider == "codex" {
                let parent = |row: &Value| {
                    row["parentSpanId"]
                        .as_str()
                        .and_then(|id| rows.get(id))
                        .context("missing delegation")
                };
                let delegation = parent(span)?;
                let lead = parent(delegation)?;
                ensure!(
                    field(span, "langfuse.observation.metadata.role") == Some("child")
                        && delegation["name"] == "agent.child"
                        && lead["name"] == "agent.turn"
                        && field(lead, "langfuse.observation.metadata.provider")
                            == Some("antigravity"),
                    "incorrect delegated turn"
                );
            }
        }
    }
    ensure!(total == TOKENS, "viewer token total");
    ensure!(
        chats.len() == 2 && !chats[0].is_empty() && chats[0] == chats[1],
        "chat grouping"
    );
    counts.sort_unstable();
    let provider = chat_provider.context("missing chat provider")?;
    let mut expected = [
        ("agent.turn", "antigravity", 352),
        ("agent.turn", "codex", 120),
        ("agent.turn", provider, 120),
        ("agent.turn", provider, 120),
        ("model.request", "bruk.openrouter", 120),
    ];
    expected.sort_unstable();
    ensure!(counts == expected, "unexpected usage owners");
    Ok(())
}

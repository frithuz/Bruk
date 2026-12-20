//! Disposable loopback observations API. All IDs, usage and content in
//! these tests come from local synthetic inputs.
#[path = "support/langfuse/mod.rs"]
mod live;

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use chrono::{DateTime, SecondsFormat};
use factory_test_support::{Receiver, Response};
use live::Mode;
use serde_json::{Value, json};

const SECRET: &str = "SYNTHETIC_PROJECT_KEY";

fn stored(span: &Value) -> Value {
    let date = |name: &str| {
        let ns = span[name].as_str().unwrap().parse::<i64>().unwrap();
        DateTime::from_timestamp_nanos(ns).to_rfc3339_opts(SecondsFormat::Millis, true)
    };
    let mut row = json!({
        "id":span["spanId"],"traceId":span["traceId"],"name":span["name"],
        "isRootObservation":span.get("parentSpanId").is_none(),
        "startTime":date("startTimeUnixNano"),"endTime":date("endTimeUnixNano"),
        "parentObservationId":span["parentSpanId"],"sessionId":"","metadata":{},
        "usageDetails":{},"totalCost":null,"model":null,"input":null,"output":null,
    });
    for a in span["attributes"].as_array().unwrap() {
        let key = a["key"].as_str().unwrap();
        let val = a["value"]["stringValue"].as_str().unwrap();
        match key {
            "langfuse.session.id" => row["sessionId"] = json!(val),
            "langfuse.observation.input" => row["input"] = json!(val),
            "langfuse.observation.output" => row["output"] = json!(val),
            "langfuse.observation.type" => row["type"] = json!(val.to_uppercase()),
            "langfuse.observation.level" => row["level"] = json!(val),
            "langfuse.observation.model.name" => row["model"] = json!(val),
            "langfuse.observation.usage_details" => {
                row["usageDetails"] = serde_json::from_str(val).unwrap()
            }
            "langfuse.observation.cost_details" => {
                row["totalCost"] = serde_json::from_str::<Value>(val).unwrap()["total"].clone()
            }
            _ => {
                if let Some((_, field)) = key.split_once(".metadata.") {
                    row["metadata"][field] =
                        serde_json::from_str(val).unwrap_or_else(|_| json!(val));
                }
            }
        }
    }
    if span["name"] == "inferred" {
        row["totalCost"] = json!(0.014);
    }
    row
}

fn project(fault: &'static str) -> Receiver {
    let state = Mutex::new((Vec::<Value>::new(), 0));
    Receiver::listen(0, 2_000_000, move |r, _| {
        assert_eq!(
            r.header("authorization"),
            Some("Bearer SYNTHETIC_PROJECT_KEY")
        );
        assert_eq!(r.header("langfuse-project-id"), Some("bruk554"));
        assert_eq!(r.header("x-langfuse-ingestion-version"), Some("4"));
        assert!(!r.path.contains(SECRET) && !String::from_utf8_lossy(&r.body).contains(SECRET));
        if r.path == "/api/public/projects" {
            assert_eq!(r.method, "GET");
            return Ok(match fault {
                "redirect" => {
                    let mut response = Response::json(307, &json!({"error":SECRET}));
                    response
                        .headers
                        .push(("Location".into(), "/api/public/redirected".into()));
                    response
                }
                "wrong" => Response::json(200, &json!({"data":[{"id":SECRET}]})),
                "multiple" => {
                    Response::json(200, &json!({"data":[{"id":"bruk554"},{"id":SECRET}]}))
                }
                "denied" => Response::json(401, &json!({"error":SECRET})),
                _ => Response::json(200, &json!({"data":[{"id":"bruk554"}]})),
            });
        }
        let mut guard = state.lock().unwrap();
        let (rows, queries) = &mut *guard;
        if r.path == "/api/public/otel/v1/traces" {
            assert_eq!(r.method, "POST");
            let body: Value = serde_json::from_slice(&r.body).unwrap();
            let spans = body["resourceSpans"][0]["scopeSpans"][0]["spans"]
                .as_array()
                .unwrap();
            rows.extend(spans.iter().map(stored));
            let rejected = match fault {
                "partial" => json!("1"),
                "partial-int" => json!(1),
                "malformed" => json!(SECRET),
                _ => json!("0"),
            };
            return Ok(Response::json(
                200,
                &json!({"partialSuccess":{"rejectedSpans":rejected}}),
            ));
        }
        assert_eq!(r.method, "GET");
        let query = r.path.strip_prefix("/api/public/v2/observations?").unwrap();
        let mut result = rows.clone();
        if let Some((_, raw)) =
            form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "filter")
        {
            let filter: Value = serde_json::from_str(&raw).unwrap();
            let rule = &filter[0];
            assert_eq!(rule["operator"], "=");
            result.retain(|row| {
                let column = rule["column"].as_str().unwrap();
                let field = if column == "metadata" {
                    assert_eq!(rule["type"], "stringObject");
                    &row[column][rule["key"].as_str().unwrap()]
                } else {
                    assert_eq!(rule["type"], "string");
                    &row[column]
                };
                field == &rule["value"]
            });
            if fault == "filters" {
                result.clear();
            } else if fault == "same-name" && rule["column"] == "level" {
                result[0] = rows
                    .iter()
                    .find(|row| row["name"] == "workflow.step" && row["level"] != "ERROR")
                    .unwrap()
                    .clone();
            }
        } else {
            *queries += 1;
            // After two empty snapshots, hold the next reply until the client
            // times out and cancels the server. Writing at the deadline races
            // the client closing its socket.
            if fault == "never" && *queries == 3 {
                let mut reply = Response::json(200, &json!({"data":[]}));
                reply.delay = Duration::from_secs(5);
                return Ok(reply);
            }
            if *queries == 1 || fault == "never" {
                result.clear();
            } else {
                match fault {
                    "duplicate" => result.push(result[0].clone()),
                    "parentObservationId"
                    | "traceId"
                    | "level"
                    | "type"
                    | "input"
                    | "output"
                    | "sessionId"
                    | "model"
                    | "totalCost"
                    | "startTime"
                    | "endTime" => result[0][fault] = json!(SECRET),
                    "estimate" => {
                        result
                            .iter_mut()
                            .find(|r| r["name"] == "agent.turn")
                            .unwrap()["metadata"]["estimated_cost_usd"] = json!(0.0)
                    }
                    "tokens" => result[0]["usageDetails"]["total"] = json!(999),
                    "wrong-event" => {
                        let mut events = result.iter_mut().filter(|row| row["name"] == "response");
                        events.next().unwrap()["metadata"]["tokens"] = json!(119);
                        events.last().unwrap()["metadata"]["tokens"] = json!(121);
                    }
                    _ => {}
                }
            }
        }
        Ok(Response::json(200, &json!({"data":result})))
    })
    .unwrap()
}

fn exercise(mode: Mode, fault: &'static str) -> anyhow::Result<Vec<Value>> {
    let server = project(fault);
    let timeout = if fault == "never" {
        Duration::from_millis(400)
    } else {
        Duration::from_secs(5)
    };
    let result = live::check(
        mode,
        vec![],
        server.address.port(),
        SECRET,
        timeout,
        Duration::from_millis(5),
    );
    if result.is_err() {
        server.cancel();
    }
    let requests = server.into_requests().unwrap();
    if fault == "never" {
        let polls = requests
            .iter()
            .filter(|r| r.path.starts_with("/api/public/v2/observations?"))
            .count();
        assert_eq!(polls, 3, "must retry both empty snapshots");
    }
    if matches!(fault, "redirect" | "wrong" | "multiple" | "denied") {
        assert_eq!(requests.len(), 1);
    }
    if matches!(fault, "partial" | "partial-int" | "malformed") {
        assert_eq!(requests.len(), 2);
    }
    if result.is_ok() {
        let posts = requests.iter().filter(|r| r.method == "POST").count();
        assert_eq!(posts, if mode == Mode::Replay { 12 } else { 2 });
        assert!(requests.len() >= posts + 3, "must poll after missing rows");
    }
    assert!(!format!("{result:?}").contains(SECRET));
    result
}

#[test]
fn delayed_ingestion_is_verified_against_local_observations() {
    for (mode, unique, rows, tokens) in [
        (Mode::Replay, 39, 40, 1080),
        (Mode::Module, 31, 31, 1192),
        (Mode::Managed, 42, 42, 480),
        (Mode::Chat, 6, 6, 89868),
    ] {
        let reports = exercise(mode, "").unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["observations"], unique);
        assert_eq!(reports[0]["rows"], rows);
        assert_eq!(reports[0]["tokens"], tokens);
    }
}

#[test]
fn project_scope_redirects_and_partial_success_fail_before_any_further_request() {
    for fault in [
        "wrong",
        "multiple",
        "redirect",
        "denied",
        "partial",
        "partial-int",
        "malformed",
    ] {
        assert!(exercise(Mode::Chat, fault).is_err(), "{fault}");
    }
}

#[test]
fn changed_observations_duplicate_rows_and_wrong_filter_results_fail() {
    for fault in [
        "parentObservationId",
        "traceId",
        "level",
        "type",
        "input",
        "output",
        "sessionId",
        "model",
        "totalCost",
        "startTime",
        "endTime",
        "estimate",
        "tokens",
        "duplicate",
    ] {
        assert!(exercise(Mode::Chat, fault).is_err(), "{fault}");
    }
    assert!(exercise(Mode::Module, "filters").is_err());
    assert!(exercise(Mode::Module, "same-name").is_err());
    assert!(exercise(Mode::Replay, "wrong-event").is_err());
}

#[test]
fn observations_that_never_arrive_are_bounded() {
    let start = Instant::now();
    assert!(exercise(Mode::Managed, "never").is_err());
    assert!(start.elapsed() < Duration::from_secs(3));
}

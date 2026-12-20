use super::*;

fn request(path: &str, data: Value) -> Arc<Request> {
    let mut headers = vec![("Content-Type".into(), "application/json".into())];
    if path == "/v1/traces" {
        headers.push(("Authorization".into(), "Bearer KEY_CANARY".into()));
    }
    Arc::new(Request {
        method: "POST".into(),
        path: path.into(),
        http_minor: 1,
        headers,
        body: data.to_string().into_bytes(),
    })
}

fn attr(name: &str, value: Value) -> Value {
    let key = if value.is_boolean() {
        "boolValue"
    } else if value.is_number() {
        "doubleValue"
    } else {
        "stringValue"
    };
    json!({"key":name, "value":{(key):value}})
}

/// Small independent wire samples. Each path can represent all operations,
/// workflow operations only, or the work delivered before revocation.
fn capture(case: &str) -> Vec<Arc<Request>> {
    let mut spans = Vec::new();
    let mut metrics = Vec::new();
    let mut rows = Vec::new();
    let forward = |scope| match case {
        "split" => scope != "chat",
        "stop-relay" => scope == "early",
        _ => relay(case),
    };
    let direct = |scope| case != "relay" && (case != "stop-direct" || scope == "early");
    for (scope, trace, id, parent, op) in [
        ("early", "w", "shell", Some("workflow"), "workflow.shell"),
        ("workflow", "w", "workflow", None, "workflow.run"),
        ("workflow", "w", "lane1", Some("workflow"), "workflow.lane"),
        ("workflow", "w", "lane2", Some("workflow"), "workflow.lane"),
        ("workflow", "w", "gate", Some("lane2"), "wait.approval"),
        ("workflow", "w", "step", Some("workflow"), "workflow.step"),
        ("chat", "a", "chat1", None, "chat.turn"),
        ("chat", "b", "chat2", None, "chat.turn"),
        ("chat", "a", "turn1", Some("chat1"), "agent.turn"),
        ("chat", "b", "turn2", Some("chat2"), "agent.turn"),
    ] {
        let outcome = if id == "shell" { "failure" } else { "success" };
        let mut attributes = vec![attr("bruk.outcome", json!(outcome))];
        match op {
            "workflow.shell" => attributes.push(attr("bruk.exit_code", json!("7"))),
            "workflow.step" => attributes.push(attr("bruk.attempt", json!("2"))),
            "chat.turn" => attributes.push(attr("session.id", json!("group"))),
            "agent.turn" => {
                attributes.push(attr("gen_ai.request.model", json!("model")));
                attributes.push(attr("gen_ai.response.model", json!("model")));
                if id == "turn2" {
                    attributes.push(attr("bruk.usage.cost_is_estimate", json!(true)));
                    attributes.push(attr("bruk.cost.usd", json!(0.012345)));
                }
            }
            _ => {}
        }
        let mut span = json!({"traceId":trace,"spanId":id,"name":op,"attributes":attributes,
            "status":{"code":if id=="shell"{2}else{1}}, "startTimeUnixNano":"1","endTimeUnixNano":"2"});
        if let Some(parent) = parent {
            span["parentSpanId"] = json!(parent);
        }
        if direct(scope) {
            spans.push(span);
        }
        if forward(scope) {
            rows.push(
                json!({"trace":trace,"span":id,"parent":parent,"operation":op,"outcome":outcome}),
            );
        }
    }
    for (scope, name, unit, kind, amount) in [
        ("early", "bruk.operation.completed", "{operation}", None, 1.),
        ("chat", "bruk.usage.tokens", "{token}", Some("input"), 200.),
        ("chat", "bruk.usage.tokens", "{token}", Some("output"), 40.),
        (
            "chat",
            "bruk.usage.cost",
            "USD",
            Some("estimated"),
            0.012345,
        ),
        ("chat", "bruk.cost.unknown", "{report}", None, 1.),
    ] {
        let operation = if scope == "chat" {
            "agent.turn"
        } else {
            "workflow.shell"
        };
        let mut attributes = vec![attr("bruk.operation", json!(operation))];
        if let Some(kind) = kind {
            attributes.push(attr("bruk.kind", json!(kind)));
        }
        if direct(scope) {
            metrics.push(json!({"name":name,"unit":unit,"sum":{"dataPoints":[{"attributes":attributes,"asDouble":amount}]}}));
        }
        if forward(scope) {
            rows.push(json!({"measure":name,"unit":unit,"operation":operation,"kind":kind,"amount":amount}));
        }
    }
    let mut requests = Vec::new();
    if !spans.is_empty() {
        requests.push(request(
            "/v1/traces",
            json!({"resourceSpans":[{"scopeSpans":[{"spans":spans}]}]}),
        ));
        requests.push(request(
            "/v1/metrics",
            json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":metrics}]}]}),
        ));
    }
    if !rows.is_empty() {
        rows.reverse();
        requests.push(request("/records", json!({"rows":rows})));
    }
    requests
}

#[test]
fn independent_route_filters_reconcile_spans_and_usage() {
    assert_eq!(delivery::verify("off", &[]).unwrap(), json!({"requests":0}));
    for (case, direct, relay) in [
        ("direct", 10, 0),
        ("relay", 0, 10),
        ("both", 10, 10),
        ("split", 10, 6),
        ("stop-direct", 1, 10),
        ("stop-relay", 10, 1),
    ] {
        assert_eq!(
            delivery::verify(case, &capture(case)).unwrap(),
            json!({"direct":direct,"relay":relay,"tokens":240}),
            "{case}"
        );
    }
    for case in [
        "off",
        "direct",
        "relay",
        "split",
        "stop-direct",
        "stop-relay",
    ] {
        assert!(delivery::verify(case, &capture("both")).is_err(), "{case}");
    }
    for case in ["stop-direct", "stop-relay"] {
        assert!(delivery::verify(case, &capture("relay")).is_err());
        assert!(delivery::verify(case, &capture("direct")).is_err());
    }
}

#[test]
fn revocation_excludes_late_children_even_when_the_roots_are_absent() {
    let complete = capture("both");
    let direct: Value = serde_json::from_slice(&complete[0].body).unwrap();
    let forwarded: Value = serde_json::from_slice(&complete[2].body).unwrap();
    for id in ["turn1", "gate", "lane2"] {
        let span = direct["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["spanId"] == id)
            .unwrap();
        let row = forwarded["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["span"] == id)
            .unwrap();
        let mut stopped = capture("stop-direct");
        stopped.push(request(
            "/v1/traces",
            json!({"resourceSpans":[{"scopeSpans":[{"spans":[span]}]}]}),
        ));
        assert!(delivery::verify("stop-direct", &stopped).is_err(), "{id}");
        let mut stopped = capture("stop-relay");
        stopped.push(request("/records", json!({"rows":[row]})));
        assert!(delivery::verify("stop-relay", &stopped).is_err(), "{id}");
    }
}

fn broken(index: usize, edit: impl FnOnce(&mut Value)) -> String {
    let mut requests = capture("both");
    let req = Arc::get_mut(&mut requests[index]).unwrap();
    let mut body: Value = serde_json::from_slice(&req.body).unwrap();
    edit(&mut body);
    req.body = body.to_string().into_bytes();
    delivery::verify("both", &requests).unwrap_err().to_string()
}

#[test]
fn invalid_spans_metrics_and_payloads_are_rejected() {
    let spans = "/resourceSpans/0/scopeSpans/0/spans";
    let metrics = "/resourceMetrics/0/scopeMetrics/0/metrics";
    for (key, value, error) in [
        ("parentSpanId", "chat1", "foreign parent"),
        ("parentSpanId", "shell", "cycle"),
        ("parentSpanId", "lost", "missing parent"),
        ("spanId", "gate", "duplicate span"),
        ("endTimeUnixNano", "0", "negative duration"),
        ("content", "CONTENT_CANARY", "sensitive"),
        ("vendor", "LangFuse", "sensitive"),
    ] {
        let reason = broken(0, |body| {
            body.pointer_mut(spans).unwrap()[0][key] = json!(value)
        });
        assert!(reason.contains(error), "{reason}");
    }
    assert!(
        broken(1, |body| {
            body.pointer_mut(metrics).unwrap()[0]["sum"]["dataPoints"][0]["attributes"][0]["key"] =
                json!("session.id");
        })
        .contains("private metric label")
    );
    assert!(
        broken(1, |body| {
            body.pointer_mut(metrics).unwrap()[1]["sum"]["dataPoints"][0]["asDouble"] = json!(199);
        })
        .contains("token")
    );
    assert!(
        broken(2, |body| body["rows"][0]["session.id"] = json!("leak")).contains("relay fields")
    );
    assert!(
        broken(2, |body| body["rows"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap()["outcome"] = json!("success"))
        .contains("fan-out")
    );
}

#[test]
fn credentials_are_unique_and_destination_specific() {
    for (index, key) in [
        (0, "authorization"),
        (1, "Authorization"),
        (2, "proxy-Authorization"),
        (2, "X-Custom"),
    ] {
        let mut requests = capture("both");
        Arc::get_mut(&mut requests[index])
            .unwrap()
            .headers
            .push((key.into(), "Bearer KEY_CANARY".into()));
        let error = delivery::verify("both", &requests).unwrap_err().to_string();
        assert!(!error.contains("CANARY"));
    }
    let mut requests = capture("direct");
    Arc::get_mut(&mut requests[0]).unwrap().headers.pop();
    assert!(delivery::verify("direct", &requests).is_err());
}

#[test]
fn a_failed_check_identifies_its_mode_without_printing_raw_output() {
    let mut checked = Vec::new();
    let error = exercise_cases(|case| {
        checked.push(case.to_owned());
        if case == "relay" {
            delivery::verify(
                case,
                &[request("/records", json!({"rows":["CONTENT_CANARY"]}))],
            )
        } else {
            Ok(json!({"requests":0}))
        }
    })
    .unwrap_err();
    assert_eq!(checked, ["off", "direct", "relay"]);
    assert_eq!(
        format!("{error:#}"),
        "telemetry relay failed (sensitive telemetry content)"
    );
    let failure = sdk_failure(
        factory_types::ChildError::NotFound {
            program: "/private/SDK_CANARY".into(),
        }
        .into(),
    );
    assert!(!format!("{failure:#}").contains("CANARY"));
    let failure = sdk_failure(anyhow!("SDK connection 0 failed with exit status 1"));
    assert!(failure.to_string().contains("exit status 1"));
}

#[test]
fn exported_batches_are_matched_to_unmodified_sdk_replies() {
    let frame = |direction, data: Value| {
        Arc::new(Frame {
            connection: 0,
            direction,
            bytes: data.to_string().into_bytes(),
        })
    };
    let req = request("/records", json!({"rows":[{}]}));
    let incoming = frame(Direction::ToSdk, json!({"method":"telemetry.export"}));
    let reply = frame(
        Direction::FromSdk,
        json!({"result":{"status":"post","json":String::from_utf8(req.body.clone()).unwrap()}}),
    );
    let frames = vec![incoming, reply];
    check_sdk("both", &frames, std::slice::from_ref(&req)).unwrap();
    for bytes in [
        br#"{"id":12,"result":{"credential":"Bearer KEY_CANARY"}}"#.as_slice(),
        br#"{"method":"module.init","params":{"prompt":"CONTENT_\u0043ANARY"}}"#,
        br#"{"result":"KEY_CANARY","result":{}}"#,
    ] {
        let mut leaking = frames.clone();
        leaking.push(Arc::new(Frame {
            direction: Direction::ToSdk,
            connection: 0,
            bytes: bytes.to_vec(),
        }));
        assert_eq!(
            check_sdk("both", &leaking, std::slice::from_ref(&req))
                .unwrap_err()
                .to_string(),
            "sensitive SDK payload"
        );
    }
    assert!(check_sdk("both", &frames, &[]).is_err());
    assert!(check_sdk("both", &frames[..1], &[req]).is_err());
}

fn early_requests() -> Vec<Arc<Request>> {
    capture("stop-direct")
        .into_iter()
        .filter(|r| r.path != "/records")
        .collect()
}

#[test]
fn unavailable_destinations_require_real_traffic_and_distinct_retry_policies() {
    let mut traffic = early_requests();
    assert_eq!(
        delivery::verify("offline", &[]).unwrap(),
        json!({"requests":0})
    );
    assert!(delivery::verify("offline", &traffic).is_err());
    for case in ["denied", "busy", "slow", "cancel", "reset", "rotate"] {
        assert!(delivery::verify(case, &[]).is_err(), "{case}");
        assert!(delivery::verify(case, &traffic[..1]).is_err(), "{case}");
        assert!(delivery::verify(case, &traffic[1..]).is_err(), "{case}");
    }
    for case in ["denied", "slow"] {
        assert_eq!(
            delivery::verify(case, &traffic).unwrap(),
            json!({"requests":2})
        );
    }
    assert!(delivery::verify("busy", &traffic).is_err());
    traffic.push(traffic[1].clone());
    assert!(
        delivery::verify("busy", &traffic).is_err(),
        "only retried metrics"
    );
    assert!(delivery::verify("denied", &traffic).is_err());
    traffic.push(traffic[0].clone());
    assert_eq!(
        delivery::verify("busy", &traffic).unwrap(),
        json!({"requests":4})
    );
    traffic.remove(2);
    assert!(delivery::verify("denied", &traffic).is_err());
}

#[test]
fn reset_must_cut_off_both_roots_and_chat_usage() {
    let early = early_requests();
    assert_eq!(
        delivery::verify("reset", &early).unwrap(),
        json!({"requests":2})
    );
    let complete = capture("direct");
    let body: Value = serde_json::from_slice(&complete[0].body).unwrap();
    let spans = body["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    for op in ["workflow.run", "chat.turn", "agent.turn", "wait.approval"] {
        let row = spans.iter().find(|s| s["name"] == op).unwrap();
        let mut late = early.clone();
        late.push(request(
            "/v1/traces",
            json!({"resourceSpans":[{"scopeSpans":[{"spans":[row]}]}]}),
        ));
        assert!(delivery::verify("reset", &late).is_err(), "{op}");
    }
    let late_metrics = [early[0].clone(), complete[1].clone()];
    assert!(delivery::verify("reset", &late_metrics).is_err());
}

fn rotation() -> Vec<Arc<Request>> {
    let mut requests = capture("direct");
    let mut traces: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let spans = traces["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array_mut()
        .unwrap();
    spans.retain(|s| s["traceId"] != "w");
    let original = early_requests().remove(0);
    let mut rotated = request("/v1/traces", traces);
    Arc::get_mut(&mut rotated).unwrap().headers[1].1 = "Bearer ROTATED_CANARY".into();
    requests[0] = original;
    requests.push(rotated);
    requests
}

#[test]
fn rotation_requires_the_original_key_followed_by_the_replacement_only() {
    let mut requests = rotation();
    assert!(
        delivery::verify("rotate", &requests[..2]).is_err(),
        "rotation never happened"
    );
    assert_eq!(
        delivery::verify("rotate", &requests).unwrap(),
        json!({"requests":3})
    );
    assert!(delivery::verify("direct", &requests).is_err());
    assert!(
        delivery::verify("rotate", &requests[1..]).is_err(),
        "missing original key"
    );
    requests.push(requests[0].clone());
    assert!(
        delivery::verify("rotate", &requests).is_err(),
        "reverted key"
    );
    assert!(
        delivery::verify("rotate", &capture("direct")).is_err(),
        "chats used stale key"
    );
}

fn cancelled() -> Vec<Arc<Request>> {
    let mut requests = capture("direct");
    let mut body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let root = &mut body["resourceSpans"][0]["scopeSpans"][0]["spans"][1];
    assert_eq!(root["name"], "workflow.run");
    root["attributes"][0] = attr("bruk.outcome", json!("cancelled"));
    requests[0] = request("/v1/traces", body);
    requests
}

#[test]
fn stop_requires_a_cancelled_workflow_and_complete_chats() {
    let mut requests = cancelled();
    assert!(
        delivery::verify("cancel", &capture("direct")).is_err(),
        "workflow succeeded"
    );
    assert_eq!(
        delivery::verify("cancel", &requests).unwrap(),
        json!({"requests":2})
    );
    requests[1] = early_requests().remove(1);
    assert!(
        delivery::verify("cancel", &requests).is_err(),
        "chat usage missing"
    );
}

#[test]
fn self_host_telemetry_returns_only_the_fourteen_case_reports() {
    let result = exercise_cases(|case| {
        let traffic = match case {
            "off" | "offline" => vec![],
            "denied" | "slow" | "reset" => early_requests(),
            "busy" => {
                let mut requests = early_requests();
                requests.extend_from_within(..);
                requests
            }
            "rotate" => rotation(),
            "cancel" => cancelled(),
            _ => capture(case),
        };
        delivery::verify(case, &traffic)
    })
    .unwrap();
    assert_eq!(
        result,
        json!({
            "off":{"requests":0},
            "direct":{"direct":10,"relay":0,"tokens":240},
            "relay":{"direct":0,"relay":10,"tokens":240},
            "both":{"direct":10,"relay":10,"tokens":240},
            "split":{"direct":10,"relay":6,"tokens":240},
            "stop-relay":{"direct":10,"relay":1,"tokens":240},
            "stop-direct":{"direct":1,"relay":10,"tokens":240},
            "denied":{"requests":2},
            "busy":{"requests":4},
            "slow":{"requests":2},
            "offline":{"requests":0},
            "cancel":{"requests":2},
            "reset":{"requests":2},
            "rotate":{"requests":3}
        })
    );
}

#[test]
fn local_responses_are_controlled_and_cancellation_releases_a_stalled_request() {
    use std::{
        io::{Read, Write},
        net::TcpStream,
        time::Instant,
    };
    let limit = Duration::from_secs(3);
    let offline = collector("offline").unwrap();
    assert!(TcpStream::connect_timeout(&offline.address, limit).is_err());
    for case in ["denied", "busy", "slow"] {
        let receiver = collector(case).unwrap();
        let mut socket = TcpStream::connect_timeout(&receiver.address, limit).unwrap();
        socket.set_read_timeout(Some(limit)).unwrap();
        socket.set_write_timeout(Some(limit)).unwrap();
        socket
            .write_all(b"POST /v1/traces HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}")
            .unwrap();
        assert_eq!(receiver.request(limit).unwrap().path, "/v1/traces");
        if case == "slow" {
            let start = Instant::now();
            receiver.cancel();
            receiver.finish();
            assert!(start.elapsed() < limit);
        } else {
            let mut reply = String::new();
            socket.read_to_string(&mut reply).unwrap();
            let status = if case == "denied" { 401 } else { 429 };
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")));
            receiver.finish();
        }
    }
}

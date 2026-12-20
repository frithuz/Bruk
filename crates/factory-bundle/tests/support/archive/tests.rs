use std::net::TcpStream;

use super::*;
use factory_test_support::Direction;

const KEY: &str = "11001100110011001100110011001100";

fn trace() -> Request {
    Request {
        method: "POST".into(),
        path: "/api/public/otel/v1/traces".into(),
        http_minor: 1,
        headers: vec![("Authorization".into(), "Bearer TRACE_CANARY".into())],
        body: json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
            "name":"workflow.run", "traceId":"0123456789abcdef0123456789abcdef", "spanId":"0123456789abcdef"
        }]}]}]}).to_string().into_bytes(),
    }
}

#[test]
fn empty_envelopes_and_incomplete_spans_are_not_trace_delivery() {
    let mut invalid = vec![
        json!({"resourceSpans":[]}),
        json!({"resourceSpans":[{}]}),
        json!({"resourceSpans":[{"scopeSpans":[]}]}),
        json!({"resourceSpans":[{"scopeSpans":[{"spans":[]}]}]}),
    ];
    for (field, value) in [
        ("traceId", "short"),
        ("spanId", "0000000000000000"),
        ("name", ""),
    ] {
        let mut body: Value = serde_json::from_slice(&trace().body).unwrap();
        body["resourceSpans"][0]["scopeSpans"][0]["spans"][0][field] = json!(value);
        invalid.push(body);
    }
    for body in invalid {
        let mut request = trace();
        request.body = body.to_string().into_bytes();
        assert!(telemetry("traces", KEY, &[Arc::new(request)]).is_err());
    }
}

#[test]
fn credentials_are_confined_to_the_intended_service() {
    let valid = [Arc::new(trace())];
    telemetry("traces", KEY, &valid).unwrap();
    assert!(telemetry("off", KEY, &valid).is_err());
    assert!(private(KEY, &valid, &[]).is_err());
    for (name, value) in [
        ("aUtHoRiZaTiOn", "Bearer TRACE_CANARY"),
        ("Proxy-Authorization", "other"),
        ("X-Identity", KEY),
        ("X-Other", "TRACE_CANARY"),
    ] {
        let mut req = trace();
        req.headers.push((name.into(), value.into()));
        assert!(
            telemetry("traces", KEY, &[Arc::new(req)]).is_err(),
            "{name}"
        );
    }
    for message in [
        json!({"result":KEY}),
        json!({"method":"host.http.send","params":{"request":{"body":KEY.as_bytes()}}}),
    ] {
        let frame = Frame {
            connection: 1,
            direction: Direction::FromSdk,
            bytes: serde_json::to_vec(&message).unwrap(),
        };
        assert!(private(KEY, &[], &[Arc::new(frame)]).is_err());
    }
}

#[test]
fn an_interrupted_request_releases_the_barrier_and_http_service() {
    for cancel in [true, false] {
        let barrier = TcpListener::bind("127.0.0.1:0").unwrap();
        barrier.set_nonblocking(true).unwrap();
        let address = barrier.local_addr().unwrap();
        let listener = handler("revoke", Arc::default(), barrier).unwrap();
        let http = listener.address;
        let mut client = TcpStream::connect_timeout(&http, Duration::from_secs(2)).unwrap();
        client
            .write_all(b"PUT /archive/test/0 HTTP/1.1\r\nContent-Length: 1\r\n\r\nx")
            .unwrap();
        listener.request(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        if cancel {
            listener.cancel();
            listener.into_requests().unwrap();
        } else {
            // Early return from a failing desktop launch drops these guards.
            drop(listener);
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        for socket in [http, address] {
            assert!(TcpStream::connect_timeout(&socket, Duration::from_secs(1)).is_err());
        }
    }
}

fn workflow_logs() -> Value {
    let mut batch: Value = serde_json::from_str(
        include_str!("../../../../../examples/workflow-events/queries/fixtures/logs.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let logs = batch["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array_mut()
        .unwrap();
    logs.truncate(27);
    for log in logs {
        log["attributes"].as_array_mut().unwrap().retain(|attr| {
            let key = attr["key"].as_str().unwrap();
            !key.starts_with("bruk.metadata.system.")
                && !key.starts_with("bruk.metadata.conditions.")
                && !key.starts_with("bruk.conditions.")
        });
    }
    batch
}

#[test]
fn logs_only_refuses_private_fields_replays_and_other_signals() {
    use factory_test_support::CollectorCapture;
    let temp = tempdir().unwrap();
    fs::write(temp.path().join("receiver.json"), "[]").unwrap();
    let check = |batch, traces| {
        events::verify(
            "logs",
            KEY,
            temp.path(),
            CollectorCapture {
                logs: vec![batch],
                traces,
                ..Default::default()
            },
        )
    };
    let logs = workflow_logs();
    assert_eq!(check(logs.clone(), vec![]).unwrap(), 27);
    assert!(check(logs.clone(), vec![json!({})]).is_err());
    let refuse = |edit: fn(&mut Value)| {
        let mut batch = logs.clone();
        edit(&mut batch["resourceLogs"][0]["scopeLogs"][0]["logRecords"]);
        assert!(check(batch, vec![]).is_err());
    };
    refuse(|rows| rows[2] = rows[1].clone());
    refuse(|rows| rows[0]["traceId"] = json!("b".repeat(32)));
    refuse(|rows| rows[1]["body"] = json!({"stringValue":"text"}));
    refuse(|rows| rows[1]["attributes"][2]["value"] = json!({"intValue":true}));
    refuse(|rows| {
        rows[1]["attributes"].as_array_mut().unwrap().push(json!({
            "key":"bruk.workflow.forbidden","value":{"stringValue":"unexpected"}
        }))
    });
    refuse(|rows| {
        rows[0]["attributes"].as_array_mut().unwrap().push(json!({
            "key":"bruk.metadata.system.cpu_model","value":{"stringValue":"Synthetic large"}
        }))
    });
}

#[test]
fn capture_matches_each_module_event_and_span_without_exposing_machine_data_or_replies() {
    use factory_test_support::CollectorCapture;
    let temp = tempdir().unwrap();
    let mut logs = workflow_logs();
    let group = &mut logs["resourceLogs"][0]["scopeLogs"][0];
    group["logRecords"][0]["attributes"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "key":"bruk.metadata.system.cpu_model","value":{"stringValue":"Synthetic large"}
        }));
    let ids: Vec<_> = group["logRecords"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| json!({"event_id":crate::workflow::attrs(row).unwrap()["bruk.event_id"]}))
        .collect();
    let trace_id = "a".repeat(32);
    let span_id = "b".repeat(16);
    let module = json!([
        {"version":2,"records":ids},
        {"version":1,"records":[{"signal":"trace","record":{
            "context":{"trace_id":trace_id,"span_id":span_id}
        }}]}
    ]);
    let spans = json!({"resourceSpans":[{
        "resource":logs["resourceLogs"][0]["resource"],
        "scopeSpans":[{"scope":{"name":"dev.bruk","version":"1"},"spans":[{
            "name":"workflow.run","traceId":trace_id,"spanId":span_id
        }]}]
    }]});
    let metrics: Value = serde_json::from_str(
        include_str!("../../../../../examples/workflow-events/queries/fixtures/metrics.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let check = |batches: Value| {
        fs::write(temp.path().join("receiver.json"), batches.to_string()).unwrap();
        events::verify(
            "capture",
            KEY,
            temp.path(),
            CollectorCapture {
                logs: vec![logs.clone()],
                traces: vec![spans.clone()],
                metrics: vec![metrics.clone()],
            },
        )
    };
    assert_eq!(check(module.clone()).unwrap(), 27);
    let refuse = |edit: fn(&mut Value)| {
        let mut changed = module.clone();
        edit(&mut changed);
        assert!(check(changed).is_err());
    };
    refuse(|m| m[0]["records"][1] = m[0]["records"][0].clone());
    refuse(|m| m[1]["records"][0]["record"]["context"]["span_id"] = json!("c".repeat(16)));
    refuse(|m| m[1]["records"][0]["record"]["fields"]["content"]["reply"] = json!("text"));
    refuse(|m| m[0]["records"][0]["cpu_model"] = json!("Synthetic large"));
    refuse(|m| m[0]["records"][0]["value"] = json!(KEY));
    refuse(|m| m[1]["records"][0]["value"] = json!("NOTE_CANARY"));
}

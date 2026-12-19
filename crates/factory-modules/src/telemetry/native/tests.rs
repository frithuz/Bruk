use super::*;
use crate::clock::FakeClock;
use serde_json::{Value, json};
fn runtime() -> (Telemetry, Recording) {
    runtime_with_clock(SharedClock::default())
}
fn runtime_with_clock(clock: SharedClock) -> (Telemetry, Recording) {
    let t = Telemetry::new("test", Path::new(&Uuid::new_v4().to_string()), clock);
    let capture = Capture {
        native: true,
        ..Capture::default()
    };
    t.set_capture(capture);
    let records = t.record_with(
        "native",
        Grant {
            traces: true,
            metrics: true,
            capture,
        },
    );
    (t, records)
}
fn post(launch: &NativeTrace, kind: &str, body: &[u8]) -> String {
    let url = launch.endpoint.parse::<ureq::http::Uri>().unwrap();
    let mut stream = TcpStream::connect(url.authority().unwrap().as_str()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        &mut stream,
        "POST {} HTTP/1.1\r\nHost: localhost\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        url.path(),
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}
fn json_batch(spans: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"resourceSpans":[{"resource":{"attributes":[{"key":"private","value":{"stringValue":"canary"}}]},"scopeSpans":[{"spans":spans}]}]})).unwrap()
}
fn item(trace: &str, id: &str, parent: &str, name: &str) -> Value {
    json!({"traceId":trace,"spanId":id,"parentSpanId":parent,"name":name,"status":{"code":0,"message":"canary"},
        "startTimeUnixNano":"100","endTimeUnixNano":"200",
        "attributes":[{"key":"query_source_safe","value":{"stringValue":"generate_session_title"}},
        {"key":"gen_ai.response.model","value":{"stringValue":"canary"}},
        {"key":"api_key","value":{"stringValue":"canary"}}]})
}
#[test]
fn no_receiver_without_permissions_known_module_and_eligible_version() {
    let t = Telemetry::default();
    let mut turn = t.start(Operation::Turn);
    assert!(turn.native_launch("bruk.claude", "claude").is_none());
    let (t, _) = runtime();
    let mut turn = t.start(Operation::Turn);
    assert!(turn.native_launch("other.claude", "claude").is_none());
    assert!(
        turn.native_launch("bruk.antigravity", "antigravity")
            .is_none()
    );
    let ticket = turn.native_launch("bruk.codex", "codex").unwrap();
    assert!(ticket.start("2.15.0", "0.177.4", None).is_none());
    assert!(ticket.start("2.16.1", "0.177.4", None).is_none());
    assert!(ticket.start("2.14.1", "0.178.0", None).is_none());
    assert!(ticket.start("2.16.1", "0.178.1", None).is_none());
    assert!(lock(&t.0.receiver.hub).upgrade().is_none());
    t.remove("native");
    assert!(ticket.listen().is_none());
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn verified_codex_pairs_start_the_receiver() {
    for (adapter, runtime) in [("2.14.1", "0.177.4"), ("2.16.1", "0.178.0")] {
        let (t, _) = runtime_with_clock(SharedClock::default());
        let mut turn = t.start(Operation::Turn);
        let ticket = turn.native_launch("bruk.codex", "codex").unwrap();
        assert!(ticket.start(adapter, runtime, None).is_some());
    }
}
#[test]
fn delayed_claude_batch_waits_for_real_ancestors_and_stops_on_reuse() {
    let clock = FakeClock::new();
    let (t, recording) = runtime_with_clock(clock.clone().into());
    let no_native = t.record("host");
    let mut turn = t.start(Operation::Turn);
    let root = turn.context().context;
    let ticket = turn.native_launch("bruk.claude", "claude").unwrap();
    let launch = ticket.listen().unwrap();
    assert!(ticket.listen().is_none());
    assert_eq!(launch.traceparent, root.traceparent());
    turn.finish(Outcome::Cancelled);
    let send = |v| post(&launch, "application/json", &json_batch(v));
    let interaction = "23d8c61ad8c9332a";
    let request = item(
        &root.trace_id,
        "6c0374012494f9fa",
        interaction,
        "claude_code.llm_request",
    );
    assert!(send(json!([request, request])).contains("200 OK"));
    assert_eq!(recording.spans().len(), 1);
    // BRUK-550's concurrent build observed a batch 751 ms after exit.
    clock.advance(Duration::from_millis(751));
    let ancestor = item(
        &root.trace_id,
        interaction,
        &root.span_id,
        "claude_code.interaction",
    );
    send(json!([ancestor]));
    send(json!([ancestor]));
    let spans = recording.spans();
    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].outcome, Outcome::Cancelled);
    assert_eq!(spans[1].parent_id.as_ref(), Some(&root.span_id));
    assert_eq!(spans[2].parent_id.as_deref(), Some(interaction));
    assert_eq!(spans[2].operation, Operation::Title);
    assert_eq!(no_native.spans().len(), 1);
    assert!(
        !serde_json::to_string(&recording.records())
            .unwrap()
            .contains("canary")
    );
    ticket.check_turn(&t.start(Operation::Turn).context().context);
    assert!(!ticket.live());
}
fn field(n: u8, body: &[u8]) -> Vec<u8> {
    let mut bytes = vec![(n << 3) | 2];
    prost::encoding::encode_varint(body.len() as u64, &mut bytes);
    bytes.extend_from_slice(body);
    bytes
}
fn binary(root: &SpanContext) -> Vec<u8> {
    let decode = |s: &str| {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>()
    };
    let attr = |key: &str, value: &str| {
        field(
            3,
            &[
                field(1, key.as_bytes()),
                field(2, &field(1, value.as_bytes())),
            ]
            .concat(),
        )
    };
    let time = |n: u8, ns: u64| [vec![(n << 3) | 1], ns.to_le_bytes().to_vec()].concat();
    let event = |status: &str| {
        field(
            11,
            &[
                time(1, 150),
                field(2, b"private message"),
                attr("event.name", "codex.api_request"),
                attr("status", status),
            ]
            .concat(),
        )
    };
    let span = [
        field(1, &decode(&root.trace_id)),
        field(2, &[2; 8]),
        field(4, &decode(&root.span_id)),
        field(5, b"model_client.stream_responses_api"),
        time(7, 100),
        time(8, 200),
        event("503"),
        event("200"),
    ]
    .concat();
    field(1, &field(2, &field(2, &span)))
}
#[test]
fn delayed_codex_protobuf_excludes_other_profile_and_retains_attempts() {
    let clock = FakeClock::new();
    let (t, recording) = runtime_with_clock(clock.clone().into());
    let mut turn = t.start(Operation::Turn);
    let ticket = turn.native_launch("bruk.codex", "codex").unwrap();
    let launch = ticket.listen().unwrap();
    let root = turn.context().context;
    turn.finish(Outcome::Interrupted);
    // BRUK-551 cancellation and metadata probe offsets from ACP EOF.
    clock.advance(Duration::from_millis(20));
    let send = |body: &[u8]| post(&launch, "application/x-protobuf", body);
    assert!(send(&[0xff]).contains("400 Bad Request"));
    let other = runtime().0.start(Operation::Turn).context().context;
    send(&binary(&other));
    assert_eq!(recording.spans().len(), 1);
    clock.advance(Duration::from_millis(8));
    assert!(send(&binary(&root)).contains("200 OK"));
    let spans = recording.spans();
    assert_eq!(spans.len(), 2);
    let s = &spans[1];
    assert_eq!(s.context.trace_id, root.trace_id);
    assert_eq!(s.parent_id.as_ref(), Some(&root.span_id));
    assert_eq!(s.events.len(), 2);
    assert_eq!(s.events[0].outcome, Outcome::Failure);
    assert_eq!(s.events[1].outcome, Outcome::Success);
    assert!(s.fields.usage.is_none() && s.fields.reported_model.is_none());
    assert!(t.native_losses() >= 2);
    t.remove("native");
    assert!(!ticket.live());
}

#[test]
fn late_delivery_window_ends_at_the_drain_deadline() {
    let clock = FakeClock::new();
    let (host, _) = runtime_with_clock(clock.clone().into());
    let mut turn = host.start(Operation::Turn);
    let ticket = turn.native_launch("bruk.claude", "claude").unwrap();
    ticket.listen().unwrap();
    turn.finish(Outcome::Success);
    clock.advance(DRAIN - Duration::from_nanos(1));
    assert!(ticket.live());
    clock.advance(Duration::from_nanos(1));
    assert!(!ticket.live());
}
#[test]
fn conflicting_out_of_order_ids_are_quarantined_and_stalls_cannot_delay_the_turn() {
    let (t, records) = runtime();
    let mut turn = t.start(Operation::Turn);
    let ticket = turn.native_launch("bruk.claude", "claude").unwrap();
    let launch = ticket.listen().unwrap();
    let root = turn.context().context;
    let one = item(
        &root.trace_id,
        "1111111111111111",
        &root.span_id,
        "claude_code.interaction",
    );
    let mut two = one.clone();
    two["endTimeUnixNano"] = json!(201);
    let child = item(
        &root.trace_id,
        "2222222222222222",
        "1111111111111111",
        "claude_code.llm_request",
    );
    post(
        &launch,
        "application/json",
        &json_batch(json!([one, child, two])),
    );
    assert!(records.spans().is_empty());
    let url = launch.endpoint.parse::<ureq::http::Uri>().unwrap();
    let mut open = TcpStream::connect(url.authority().unwrap().as_str()).unwrap();
    open.write_all(b"POST /").unwrap();
    let start = Instant::now();
    turn.finish(Outcome::Success);
    t.stop_delivery();
    assert!(start.elapsed() < Duration::from_millis(300));
    assert!(!ticket.live());
    assert_eq!(records.spans().len(), 1);
}

#[test]
fn codex_keeps_only_relevant_ancestors_and_separates_title_threads() {
    let (t, records) = runtime();
    let mut turn = t.start(Operation::Turn);
    let ticket = turn.native_launch("bruk.codex", "codex").unwrap();
    let _launch = ticket.listen().unwrap();
    ticket.session_opened("main");
    let root = &ticket.parent.context;
    let node = |id: u64, parent: &str, operation, thread: Option<&str>| {
        let mut span = wire::decode(Kind::Codex, binary(root)).unwrap().remove(0);
        span.context.span_id = format!("{id:016x}");
        span.parent_id = Some(parent.into());
        span.operation = operation;
        span.events.clear();
        span.fields.session_id = thread.map(|v| conversation(&root.trace_id, v));
        span.fields.requested_model = Some("gpt-5.6-luna".into());
        span
    };
    let mut graph = Graph::default();
    let mut send = |input| {
        assert_eq!(
            graph.accept(Kind::Codex, input, std::slice::from_ref(&ticket)),
            0
        )
    };
    send(
        (1..1001)
            .map(|i| node(i, &root.span_id, Operation::ProviderDetail, None))
            .collect(),
    );
    assert!(records.spans().is_empty());
    for (index, thread) in ["main", "automatic"].into_iter().enumerate() {
        let n = index as u64 * 2 + 1001;
        send(vec![node(
            n,
            "0000000000000001",
            Operation::ProviderDetail,
            Some(thread),
        )]);
        send(vec![node(
            n + 1,
            &format!("{n:016x}"),
            Operation::ModelRequest,
            None,
        )]);
    }
    let spans = records.spans();
    assert_eq!(spans.len(), 5);
    assert_eq!(spans[2].operation, Operation::ModelRequest);
    assert_eq!(spans[4].operation, Operation::Title);
    assert!(spans.iter().all(|s| s.fields.session_id.is_none()));
}

#[test]
fn split_native_request_respects_the_read_deadline_after_nonblocking_accept() {
    use std::sync::mpsc;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    // macOS inherits the listener's mode. Reproduce that on every OS.
    peer.set_nonblocking(true).unwrap();
    client
        .write_all(
            b"POST /trace HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{",
        )
        .unwrap();
    let (send, recv) = mpsc::channel();
    let reader = thread::spawn(move || send.send(read(&mut peer, "/trace")).unwrap());
    assert_eq!(
        recv.recv_timeout(Duration::from_millis(20)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    client.write_all(b"}").unwrap();
    let (kind, body) = recv.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
    assert_eq!(kind, Kind::Claude);
    assert_eq!(body, b"{}");
    reader.join().unwrap();
}

/// Replay the BRUK-550 summary projection, including the two live-query
/// prompts, delayed titles, a conflicting repository and disabled gates.
#[test]
fn recorded_claude_topologies_reach_only_their_expected_parent() {
    let mut count = 0;
    for line in include_str!("claude-0.117.1.jsonl").lines() {
        let mut case: Value = serde_json::from_str(line).unwrap();
        let (host, sink) = runtime();
        let host_only = host.record("host-only");
        let mut root = if let Some(parent) = case["parent"].as_str() {
            let mut parts = parent.split('-').skip(1);
            let context = SpanContext {
                trace_id: parts.next().unwrap().into(),
                span_id: parts.next().unwrap().into(),
            };
            host.resume(context, Operation::Turn, 1)
        } else {
            host.start(Operation::Turn)
        };
        let ticket = root.native_launch("bruk.claude", "claude").unwrap();
        *lock(&ticket.phase) = Phase::Active(host.0.clock.now() + MAX_AGE);
        let mut graph = Graph::default();
        let kind = case["case"].as_str().unwrap().to_owned();
        let rows = case["spans"].as_array_mut().unwrap();
        for row in rows.iter_mut() {
            row["startTimeUnixNano"] = json!("100");
            row["endTimeUnixNano"] = json!("200");
            row["status"] = json!({"code":row["status"]});
            row["attributes"] = json!([
                {"key":"query_source_safe","value":{"stringValue":row["query_source_safe"]}},
                {"key":"success","value":{"boolValue":row["success"]}},
                {"key":"attempt","value":{"intValue":row["attempt"]}},
            ]);
        }
        count += rows.len();
        let decoded = wire::decode(Kind::Claude, json_batch(json!(rows)));
        assert_eq!(decoded.is_none(), rows.is_empty(), "{kind}");
        for span in decoded.into_iter().flatten() {
            graph.accept(Kind::Claude, vec![span], std::slice::from_ref(&ticket));
        }
        let visible = sink.spans();
        let refused = matches!(kind.as_str(), "repo" | "meta");
        assert_eq!(
            visible.len(),
            if refused { 0 } else { rows.len() },
            "{kind}"
        );
        let mut connected = BTreeSet::from([ticket.parent.context.span_id.clone()]);
        for span in &visible {
            assert!(connected.contains(span.parent_id.as_ref().unwrap()));
            connected.insert(span.context.span_id.clone());
            assert_eq!(span.fields.source, Some(Source::Native));
            assert_eq!(span.fields.usage, None);
        }
        let requests: Vec<_> = visible
            .iter()
            .filter(|s| s.operation == Operation::ModelRequest)
            .collect();
        match kind.as_str() {
            "cancel" => assert!(requests.is_empty()),
            "bad" => assert_eq!(requests[0].outcome, Outcome::Failure),
            "retry" => {
                assert_eq!(requests.len(), 1);
                assert_eq!(requests[0].fields.attempt, Some(2));
            }
            "options" | "late" => {
                assert_eq!(requests.len(), 2);
                assert_ne!(requests[0].parent_id, requests[1].parent_id);
                assert_eq!(
                    visible
                        .iter()
                        .filter(|s| s.operation == Operation::Title)
                        .count(),
                    2
                );
            }
            _ => {}
        }
        if kind == "tool" || kind == "toolbad" {
            check_tool_accounting(root, &host_only, &sink);
        } else {
            root.suspend();
        }
    }
    assert_eq!(count, 108);
}

/// Apply the same main ACP report to both grants. A failed command may
/// still have a successful follow-up. The automatic title adds no charge.
fn check_tool_accounting(mut turn: Span, host: &Recording, native: &Recording) {
    use factory_module_api::agent::{UsageReport, UsageScope};
    turn.fields().source = Some(Source::Acp);
    turn.fields().usage = Some(
        UsageReport::new(UsageScope::Turn)
            .with_input_tokens(120)
            .with_cache_read_tokens(60)
            .with_cache_write_tokens(20)
            .with_output_tokens(40)
            .with_cost_micros(2088),
    );
    turn.finish(Outcome::Success);
    assert_eq!(host.spans().len(), 1);
    assert_eq!(host.spans().last(), native.spans().last());
    let counters = |records: &Recording, name: &str| {
        records
            .records()
            .into_iter()
            .filter_map(|r| match r {
                Record::Metric(m) if m.name == name => Some(m),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for name in [
        "bruk.usage.tokens",
        "bruk.usage.cost",
        "bruk.usage.coverage",
    ] {
        assert_eq!(counters(host, name), counters(native, name));
    }
    let sum = |name| counters(native, name).iter().map(|m| m.value).sum::<f64>();
    assert_eq!(sum("bruk.usage.tokens"), 240.);
    assert_eq!(sum("bruk.usage.cost"), 0.002088);
    assert_eq!(sum("bruk.usage.coverage"), 1.);
    assert_eq!(counters(host, "bruk.operation.completed").len(), 1);
    let completed = counters(native, "bruk.operation.completed");
    assert_eq!(completed.len(), 4);
    for (op, n) in [
        (Operation::Turn, 1),
        (Operation::ModelRequest, 2),
        (Operation::Title, 1),
    ] {
        assert_eq!(completed.iter().filter(|m| m.operation == op).count(), n);
    }
}

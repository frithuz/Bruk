use super::*;
use crate::clock::FakeClock;
use std::time::Duration;

#[test]
fn concurrent_trees_are_explicit_and_finish_once() {
    let clock = FakeClock::default();
    let t = Telemetry::new("1", Path::new("one"), clock.clone().into());
    assert!(!t.enabled());
    let sink = t.record("a");
    let second = t.record("b");
    let run = t.start(Operation::Run);
    let chat = t.start(Operation::Chat);
    let parent = run.context();
    let worker = std::thread::spawn(move || parent.child(Operation::Step).finish(Outcome::Failure));
    chat.child(Operation::Turn).finish(Outcome::Cancelled);
    worker.join().unwrap();
    t.remove("b");
    clock.advance(Duration::from_secs(2));
    run.finish(Outcome::Success);
    drop(chat);
    let spans = sink.spans();
    assert_eq!(spans.len(), 4);
    assert_eq!(second.spans().len(), 2);
    assert_ne!(spans[2].context.trace_id, spans[3].context.trace_id);
    for s in &spans[..2] {
        let root = &spans[if s.area == Area::Chat { 3 } else { 2 }];
        assert_eq!(s.context.trace_id, root.context.trace_id);
        assert_eq!(s.parent_id.as_ref(), Some(&root.context.span_id));
        assert_eq!(root.end_ns - root.start_ns, 2_000_000_000);
    }
    assert_eq!(spans[3].outcome, Outcome::Interrupted);
}
#[test]
fn no_redirect_on_replacement_or_shutdown() {
    let t = Telemetry::default();
    let first = t.start(Operation::Run);
    let sink = t.record("a");
    first.finish(Outcome::Success);
    let run = t.start(Operation::Run);
    let other = t.record("a");
    run.finish(Outcome::Failure);
    assert!(sink.records().is_empty() && other.records().is_empty());
    let bad = SpanContext {
        trace_id: "0".repeat(32),
        span_id: span_id(),
    };
    let fresh = t.resume(bad, Operation::Run, 0);
    assert!(fresh.context().context.valid());
    assert_eq!(fresh.context().context.traceparent().len(), 55);
    t.shutdown();
    drop(fresh);
    assert!(!t.enabled());
    assert!(other.records().is_empty());
}

#[test]
fn split_secret_private_models_and_native_content_never_reach_consumers() {
    use factory_secrets::{SecretRedactor, StreamingRedactor};
    let secret = "CANARY_ISSUE_549";
    let redact = Arc::new(SecretRedactor::from_raw_pairs([(
        "KEY".to_string(),
        secret.to_string(),
    )]));
    let mut stream = StreamingRedactor::new(redact.clone());
    let reply = stream.push("allowed CANARY_") + &stream.push("ISSUE_549") + &stream.flush();
    let t = Telemetry::default();
    let _lease = t.0.redactors.register(redact);
    let capture = Capture {
        replies: true,
        native: true,
        ..Capture::default()
    };
    t.set_capture(capture);
    let meta = t.record("meta");
    let full = t.record_with(
        "rich",
        Grant {
            traces: true,
            metrics: false,
            capture,
        },
    );
    let mut chat = t.start(Operation::Chat);
    let f = chat.fields();
    f.content.prompt = Some("private".into());
    f.content.reply = Some(reply);
    f.reported_model = Some(format!("https://example.org/{secret}"));
    f.usage = Some(factory_module_api::agent::UsageReport::default().with_model(secret));
    let mut native = chat.child(Operation::Interaction);
    native.fields().source = Some(Source::Native);
    native.fields().content.reply = Some("private".into());
    native.finish(Outcome::Failure);
    chat.finish(Outcome::Success);
    assert_eq!(meta.spans().len(), 1);
    assert_eq!(full.spans().len(), 2);
    for sink in [&meta, &full] {
        let data = serde_json::to_string(&sink.records()).unwrap();
        assert!(
            !data.contains("private") && !data.contains(secret) && !data.contains("example.org")
        );
    }
    assert!(
        !serde_json::to_string(&meta.records())
            .unwrap()
            .contains("allowed")
    );
    assert!(
        serde_json::to_string(&full.records())
            .unwrap()
            .contains("allowed")
    );
    let next = t.start(Operation::Chat);
    t.set_capture(Capture::default());
    drop(next);
    assert_eq!(full.spans().len(), 2);
    assert!(
        !t.start(Operation::Chat)
            .context()
            .captures(|c| c.transcript)
    );
}

#[test]
fn host_headers_and_baggage_are_not_inherited_by_sessions() {
    use crate::{SessionEnvironment, process::child_environment};
    use factory_module_api::services::ProcessSpec;
    let host = |name: &str| {
        matches!(
            name,
            "OTEL_EXPORTER_OTLP_HEADERS"
                | "OTEL_EXPORTER_OTLP_ENDPOINT"
                | "TRACEPARENT"
                | "BAGGAGE"
                | "LANGFUSE_SECRET_KEY"
        )
        .then(|| "canary".into())
    };
    for program in ["agy", "claude", "codex-acp", "sh", "bruk-mcp-relay"] {
        let env = child_environment(
            &ProcessSpec::new(program),
            Some(&SessionEnvironment::default()),
            &host,
        );
        assert!(!env.values().any(|v| v == "canary"));
    }
}

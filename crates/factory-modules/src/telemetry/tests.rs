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

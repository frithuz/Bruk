use crate::{
    chart::Document,
    machine::{Event, Run, Status},
    registry::Registry,
};
use serde_json::json;

fn complete(run: &mut Run, actor: &str) {
    let work = run.pending().iter().find(|w| w.invoke_id == actor).unwrap();
    let result = json!({"output":actor});
    run.apply(Event::Completed(work.id.clone(), result))
        .unwrap();
}

#[test]
fn completion_payload_is_private_even_in_an_eventless_guard() {
    let doc = Document::parse(
        r#"
id: private
initial: p
states:
  p:
    type: parallel
    states:
      a:
        id: writer
        initial: waiting
        states:
          waiting:
            invoke:
              id: left
              src: bruk.gate
              onDone:
                target: done
                actions: [{type: bruk.assign, params: {field: saved, value: "{{ event.output.output }}"}}]
          done:
            type: final
            output: {output: "{{ steps.left.output }}"}
      b:
        initial: waiting
        states:
          waiting:
            invoke: {id: right, src: bruk.gate, onDone: {target: done}}
            always:
              guard: {type: bruk.when, params: {expr: "(event.output.output ?? '') == 'left'"}}
              target: leaked
          leaked: {type: final}
          done: {type: final}
    onDone: {target: done}
  done: {type: final}
output: {left: "{{ steps.left.output }}", right: "{{ steps.right.output }}", saved: "{{ context.saved }}"}
"#,
    )
    .unwrap();
    let machine = Registry::default().compile(&doc).unwrap();
    let mut run = machine.start("r", json!({}), 0).unwrap();
    complete(&mut run, "left");
    assert_eq!(run.status(), Status::Active);
    assert_eq!(run.pending()[0].invoke_id, "right");
    let mut run = machine.restore(&run.checkpoint()).unwrap();
    complete(&mut run, "right");
    assert_eq!(run.status(), Status::Done);
    assert_eq!(
        run.output(),
        Some(&json!({"left":"left","right":"right","saved":"left"}))
    );
}

#[test]
fn named_delays_use_the_same_context_as_other_expressions_in_the_region() {
    let yaml = r#"
id: backoff
meta:
  bruk:
    delays:
      wait: {type: bruk.backoff, params: {field: attempt, base_ms: 20, max_ms: 1000}}
context: {attempt: 1}
initial: p
states:
  p:
    type: parallel
    states:
      a:
        initial: waiting
        states:
          waiting:
            invoke:
              id: left
              src: bruk.gate
              onDone:
                target: done
                actions: [{type: bruk.increment, params: {field: attempt}}]
          done: {type: final}
      b:
        initial: waiting
        states:
          waiting:
            invoke: {id: right, src: bruk.gate, onDone: {target: cooldown}}
          cooldown:
            after: {wait: {target: done}}
          done: {type: final}
    onDone: {target: shared}
  shared:
    after: {wait: {target: done}}
  done: {type: final}
"#;
    for timer in [
        "after: {wait: {target: done}}",
        "timeout: wait\n            onTimeout: {target: done}",
    ] {
        let doc =
            Document::parse(&yaml.replacen("after: {wait: {target: done}}", timer, 1)).unwrap();
        let machine = Registry::default().compile(&doc).unwrap();
        for [first, second] in [["left", "right"], ["right", "left"]] {
            let mut run = machine.start("r", json!({}), 0).unwrap();
            complete(&mut run, first);
            let mut run = machine.restore(&run.checkpoint()).unwrap();
            complete(&mut run, second);
            assert_eq!(run.next_deadline(), Some(20));
            run.apply(Event::Time(20)).unwrap();
            assert_eq!(run.next_deadline(), Some(60));
            run.apply(Event::Time(60)).unwrap();
            assert_eq!(run.status(), Status::Done);
        }
    }
}

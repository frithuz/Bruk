use super::*;
use serde_json::json;

fn scope() -> Value {
    json!({
        "inputs":{"priority":null, "issue":{"title":" Résumé "}},
        "steps":{"review-bot":{"result":[{"score":9, "ready":true}]}},
        "context":{"attempt":2},
        "event":{"output":{"message":"{{ context.attempt }}"}}
    })
}

#[test]
fn guard_reads_typed_results_and_advertises_the_same_static_references() {
    let source = r#"steps["review-bot"].result[0].ready &&
        (steps['review-bot'].result[0].score >= 9 || inputs.priority != null) &&
        context.attempt < 3"#;
    let guard = Expression::parse(source).unwrap();
    let original = scope();
    assert_eq!(guard.evaluate(&original).unwrap(), true);
    assert_eq!(
        guard.references(),
        [
            vec!["steps", "review-bot", "result", "0", "ready"],
            vec!["steps", "review-bot", "result", "0", "score"],
            vec!["inputs", "priority"],
            vec!["context", "attempt"],
        ]
    );
    let mut changed = original.clone();
    changed["context"]["attempt"] = json!(3);
    assert_eq!(guard.evaluate(&changed).unwrap(), false);
    assert_eq!(original, scope());
}

#[test]
fn precedence_short_circuit_defaults_and_text_helpers() {
    for (source, expected) in [
        ("1 + 5 % 3 * 2 - 1", json!(4)),
        ("-(1 + 2) / 2", json!(-1.5)),
        ("true || 1 / 0 == 0", json!(true)),
        ("false && inputs.absent", json!(false)),
        ("1 < 2 && 3 >= 4 || !false", json!(true)),
        (
            "exists(inputs.priority) && inputs.priority == null",
            json!(true),
        ),
        ("exists(inputs.missing.deep)", json!(false)),
        ("inputs.missing ?? inputs.priority ?? 42", json!(42)),
        ("false ?? true", json!(false)),
        ("lower(trim(inputs.issue.title)) + '!'", json!("résumé!")),
        (r#"upper("a\nb")"#, json!("A\nB")),
        ("len(trim(inputs.issue.title))", json!(6)),
        (
            "starts_with('abc','a') && contains('abc', 'bc') && ends_with('abc','c')",
            json!(true),
        ),
    ] {
        assert_eq!(
            Expression::parse(source)
                .unwrap()
                .evaluate(&scope())
                .unwrap(),
            expected,
            "{source}"
        );
    }
}

#[test]
fn mixed_escaped_and_typed_interpolations_are_evaluated_once() {
    let template=Template::parse(&json!({
        "mixed":"title {{ trim(inputs.issue.title) }} {{context.attempt}} {{'a}}b'}}",
        "values":["{{ steps['review-bot'].result[0].ready }}","{{ context.attempt }}","{{ inputs.priority }}"],
        "text":"{{event.output.message}}",
        "object":"json={{ event.output }}",
        "{{inputs.unused}}":2,
    })).unwrap();
    assert!(!template.is_literal());
    assert_eq!(template.references().len(), 7);
    assert_eq!(
        template.evaluate(&scope()).unwrap(),
        json!({
            "mixed":"title Résumé 2 a}}b",
            "values":[true,2,null],
            "text":"{{ context.attempt }}",
            "object":"json={\"message\":\"{{ context.attempt }}\"}",
            "{{inputs.unused}}":2
        })
    );
}

#[test]
fn invalid_operands_limits_and_syntax_have_locations_without_data() {
    for text in [
        "global.test",
        "eval('bad')",
        "inputs.map(x)",
        "steps[inputs.key]",
        "1 <",
        "true = false",
        "!",
        "'e",
        "[1]",
    ] {
        assert!(
            Expression::parse(text).unwrap_err().contains("byte"),
            "{text}"
        );
    }
    for bad in [
        "( ".repeat(100),
        "1 + ".repeat(90) + "1",
        "!".repeat(200) + "true",
        "a".repeat(5000),
    ] {
        assert!(Expression::parse(&bad).unwrap_err().contains("limit"));
    }
    for text in [
        "inputs.missing",
        "inputs.title + 2",
        "true && 1",
        "1 / 0",
        "2 * 9007199254740991",
        "inputs.title[0]",
    ] {
        let input = json!({"inputs":{"title":"sensitive content"}});
        let template = Template::parse(&json!({"a/b":[format!("{{{{ {text} }}}}")]})).unwrap();
        let error = template.evaluate(&input).unwrap_err();
        assert!(
            error.starts_with("/a~1b/0:") && error.contains("byte") && !error.contains("sensitive"),
            "{error}"
        );
    }
    for source in ["{{ 2 + }}", "{{ inputs.title"] {
        assert!(
            Template::parse(&json!({"env":{"KEY":source}}))
                .unwrap_err()
                .starts_with("/env/KEY:")
        );
    }
    let huge = json!({"steps":{"a":"s".repeat(BYTES)}});
    assert!(
        Expression::parse("steps.a")
            .unwrap()
            .evaluate(&huge)
            .unwrap_err()
            .contains("limit")
    );
    assert!(
        Template::parse(&json!("{{1}}".repeat(5000)))
            .unwrap_err()
            .contains("limit")
    );
    let nested = (0..50).fold(Value::Null, |v, _| Value::Array(vec![v]));
    assert!(Template::parse(&nested).unwrap_err().contains("nesting"));
}

#[test]
fn one_binding_runs_in_the_machine_as_a_guard_action_input_and_output() {
    use crate::{
        chart::Document,
        machine::{Event, Status},
        registry::Registry,
    };

    let yaml = r#"
id: expressions
meta: {bruk: {inputs: {enabled: {type: boolean, required: true}}}}
context: {attempt: 1}
initial: ask
states:
  ask:
    invoke:
      id: ask
      src: bruk.gate
      input: {prompt: "Proceed? {{ inputs.enabled && context.attempt < 3 }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "inputs.enabled && context.attempt < 3"}}
          target: yes
          actions:
            - type: bruk.assign
              params: {field: accepted, value: "{{ inputs.enabled && context.attempt < 3 }}"}
        - target: no
  yes: {type: final}
  no: {type: final}
output: {ok: "{{ inputs.enabled && context.attempt < 3 }}"}
"#;
    let chart = Document::parse(yaml).unwrap();
    let machine = Registry::default().compile(&chart).unwrap();
    let mut run = machine
        .start("attempt", json!({"enabled":true}), 0)
        .unwrap();
    let job = &run.pending()[0];
    assert_eq!(job.input["prompt"], "Proceed? true");
    run.apply(Event::Completed(
        job.id.clone(),
        json!({"choice":"approve"}),
    ))
    .unwrap();
    assert_eq!(run.status(), Status::Done);
    assert_eq!(run.value(), "yes");
    assert_eq!(run.context()["context"]["accepted"], true);
    assert_eq!(run.output().unwrap()["ok"], true);
}

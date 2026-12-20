#[path = "support/capture.rs"]
mod capture;

use std::{fs, path::Path};

use serde_json::{Value, json};

const CALLS: &str = include_str!("fixtures/codex/calls");
const COLLECTOR: &str = include_str!("fixtures/codex/collector");

fn check(calls: &str, collector: &str, competing: &str) -> Result<Value, &'static str> {
    let temp = tempfile::Builder::new()
        .prefix("PRIVATE path ")
        .tempdir()
        .unwrap();
    for (name, data) in [
        ("calls", calls),
        ("collector", collector),
        ("otlp", competing),
    ] {
        fs::write(temp.path().join(name), data).unwrap();
    }
    capture::verify(temp.path())
}

#[test]
fn mixed_series_reports_counts_totals_and_short_fingerprints() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex");
    assert_eq!(
        capture::verify(&folder).unwrap(),
        json!({
            "spans":27, "primary":10, "titles":3, "unfinished":1, "off":2,
            "lead":{"trace":"8a83665f3798","turn":"665e994827f6","tokens":360},
            "helper":{"trace":"8a83665f3798","turn":"bbb91291fa16","tokens":120},
            "tool":{"trace":"0d6ba19b6253","turn":"fb4714aaedd1","tokens":240},
        })
    );
}

#[test]
fn override_cancellation_and_disabled_controls_are_counted_separately() {
    let controls = CALLS
        .lines()
        .filter(|line| line.contains("repooff"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        check(&controls, "", "").unwrap(),
        json!({"spans":0, "primary":0, "titles":0, "unfinished":0, "off":2})
    );
    let repo = CALLS
        .lines()
        .filter(|line| line.contains("first"))
        .collect::<Vec<_>>()
        .join("\n")
        .replace("first", "repo");
    let capture = COLLECTOR.lines().nth(3).unwrap();
    assert_eq!(
        check(&repo, capture, "").unwrap(),
        json!({"spans":4,"primary":1,"titles":1,"unfinished":0,"off":0})
    );
    // One request has an HTTP span with an absent parent. The title has
    // no matching span at all. Neither is a verified model delivery.
    let partial = capture
        .replace("0000000000000015", "0000000000000075")
        .replace("0000000000000018", "0000000000000078")
        .replacen("0000000000000075", "0000000000000015", 1);
    assert_eq!(
        check(&repo, &partial, "").unwrap(),
        json!({"spans":4,"primary":0,"titles":0,"unfinished":2,"off":0})
    );
    let leaked = controls.replace(
        "null",
        r#""00-11111111111111111111111111111111-0000000000000003-01""#,
    );
    assert_eq!(check(&leaked, "", ""), Err("disabled context was sent"));
}

fn change_span(row: usize, span: usize, edit: impl FnOnce(&mut Value)) -> String {
    let mut rows: Vec<Value> = COLLECTOR
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    edit(&mut rows[row]["data"]["resourceSpans"][0]["scopeSpans"][0]["spans"][span]);
    rows.iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn duplicate_cyclic_and_foreign_parents_are_rejected() {
    for (key, value) in [
        ("spanId", "0000000000000001"),
        ("parentSpanId", "0000000000000003"),
        ("parentSpanId", "0000000000000010"),
        ("traceId", "22222222222222222222222222222222"),
    ] {
        let bad = change_span(0, 1, |span| span[key] = json!(value));
        assert!(check(CALLS, &bad, "").is_err(), "{key}");
    }
    let cycle = change_span(0, 0, |span| {
        span["parentSpanId"] = json!("0000000000000002")
    });
    assert_eq!(check(CALLS, &cycle, ""), Err("foreign or cyclic parent"));
    for bad in [
        "00-invalid",
        "00-11111111111111111111111111111111-0000000000000000-01",
        "00-22222222222222222222222222222222-0000000000000003-01",
    ] {
        let calls = CALLS.replacen(
            "00-11111111111111111111111111111111-0000000000000003-01",
            bad,
            1,
        );
        assert!(check(&calls, COLLECTOR, "").is_err());
    }
}

#[test]
fn titles_and_followups_require_the_correct_request_and_the_same_turn() {
    for wrong in [
        COLLECTOR.replacen("model.title", "model.request", 1),
        COLLECTOR.replacen("model.request", "model.title", 1),
        COLLECTOR.replacen("model.request", "provider.detail", 1),
        change_span(0, 5, |span| {
            span["parentSpanId"] = json!("0000000000000007")
        }),
        change_span(0, 3, |span| {
            span["parentSpanId"] = json!("0000000000000007")
        }),
    ] {
        assert!(check(CALLS, &wrong, "").is_err());
    }
}

#[test]
fn mixed_turns_require_all_partners_and_independent_traces() {
    for name in ["lead", "helper", "tool", "first", "resume", "alpha", "beta"] {
        let calls = CALLS
            .lines()
            .filter(|line| !line.contains(name))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            check(&calls, COLLECTOR, ""),
            Err("missing primary request"),
            "{name}"
        );
    }
    for (from, to) in [("3", "4"), ("5", "6")] {
        let rewrite = |s: &str| s.replace(&from.repeat(32), &to.repeat(32));
        assert_eq!(
            check(&rewrite(CALLS), &rewrite(COLLECTOR), ""),
            Err("wrong trace or turn grouping")
        );
    }
    let alias = change_span(1, 1, |span| {
        span["parentSpanId"] = json!("0000000000000001")
    });
    assert_eq!(
        check(CALLS, &alias, ""),
        Err("wrong trace or turn grouping")
    );
}

#[test]
fn totals_reject_changed_missing_repeated_or_overflowing_usage() {
    for row in 0..3 {
        let bad = change_span(row, 0, |span| {
            span["attributes"][0]["value"]["intValue"] = json!("1")
        });
        assert_eq!(check(CALLS, &bad, ""), Err("wrong token total"));
    }
    for value in [json!(-1), json!(u64::MAX), Value::Null] {
        let bad = change_span(0, 0, |span| {
            span["attributes"][0]["value"]["intValue"] = value
        });
        assert!(check(CALLS, &bad, "").is_err());
    }
    let repeated = change_span(2, 0, |span| {
        span["attributes"][0]["key"] = json!("bruk.usage.output_tokens")
    });
    assert_eq!(check(CALLS, &repeated, ""), Err("duplicate usage counter"));
}

#[test]
fn malformed_inputs_competing_exports_and_escaped_canaries_do_not_leak() {
    for marker in [
        "REPO551",
        "ERROR551",
        "HOST551",
        "RESULT551",
        "PROMPT551",
        "ANSWER551",
        r"PROMPT\u003551",
    ] {
        let data = COLLECTOR.replacen("provider.detail", marker, 1);
        assert_eq!(check(CALLS, &data, ""), Err("sensitive collector data"));
    }
    assert_eq!(check("PRIVATE", COLLECTOR, ""), Err("invalid JSON line"));
    assert_eq!(check(CALLS, "PRIVATE", ""), Err("invalid JSON line"));
    assert_eq!(
        check(CALLS, COLLECTOR, "PRIVATE"),
        Err("competing route received data")
    );
    assert_eq!(check("", "", ""), Err("no requests"));
    assert_eq!(
        capture::verify(tempfile::tempdir().unwrap().path()),
        Err("missing competing log")
    );
}

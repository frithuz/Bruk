#[path = "support/stop.rs"]
mod stop;

use serde_json::{Value, json};

fn retained() -> Value {
    serde_json::from_str(stop::RETAINED).unwrap()
}

fn reject(case: &str, change: impl FnOnce(&mut Value)) {
    let mut report = retained();
    change(&mut report["workspaceHooks"]["cases"][case]);
    assert_eq!(stop::check(&report.to_string()), Err(case));
}

#[test]
fn retained_and_comparison_formats_report_only_aggregate_counts() {
    let totals = json!({"cases":12, "sessions":14, "modelAttempts":28, "stops":12, "tokens":1792});
    assert_eq!(stop::check(stop::RETAINED), Ok(totals.clone()));
    let mut report = retained();
    report["profileHooks"] = report
        .as_object_mut()
        .unwrap()
        .remove("workspaceHooks")
        .unwrap();
    report["profileHooks"]["cases"]["extra"] = json!("PRIVATE");
    for session in report["profileHooks"]["cases"]["parallel"]["sessions"]
        .as_array_mut()
        .unwrap()
    {
        session["hooks"][3]["extra"] = json!("PRIVATE");
    }
    assert_eq!(stop::check(&report.to_string()), Ok(totals.clone()));
    let markdown = format!("# Comparison\r\n\r\n```json\r\n{report:#}\r\n```\r\nPRIVATE");
    assert_eq!(stop::check(&markdown), Ok(totals));
}

#[test]
fn malformed_captures_and_unknown_versions_fail_without_echoing_input() {
    for source in [
        "PRIVATE",
        "[]",
        "```json\nPRIVATE\n```",
        &format!("```json\n{}", stop::RETAINED),
    ] {
        assert_eq!(stop::check(source), Err("JSON or Markdown"));
    }
    let mut report = retained();
    report["version"] = json!("PRIVATE");
    assert_eq!(stop::check(&report.to_string()), Err("version"));
}

#[test]
fn every_case_and_each_reported_or_missing_token_total_is_required() {
    for (case, sample) in retained()["workspaceHooks"]["cases"].as_object().unwrap() {
        reject(case, |data| *data = Value::Null);
        for (i, session) in sample["sessions"].as_array().unwrap().iter().enumerate() {
            for turn in 0..session["acpUsage"].as_array().unwrap().len() {
                reject(case, |data| {
                    data["sessions"][i]["acpUsage"][turn] = json!(999)
                });
            }
        }
    }
}

#[test]
fn a_quoted_warning_is_successful_and_cancellation_has_no_stop() {
    reject("quote", |data| {
        data["sessions"][0]["hooks"][3]["reason"] = json!("ERROR")
    });
    reject("fail", |data| {
        data["sessions"][0]["hooks"][2]["hasError"] = json!(false)
    });
    reject("toolcut", |data| {
        data["sessions"][0]["hooks"][6]["promptMarker"] = json!(false)
    });
    reject("cancel", |data| {
        data["sessions"][0]["stop"] = json!(["end_turn"])
    });
    reject("cancel", |data| {
        data["sessions"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"Stop"}))
    });
    reject("readonly", |data| {
        data["sessions"][0]["hooks"] = json!([{"name":"SessionStart"}])
    });
    reject("lead", |data| {
        data["sessions"][1]["hooks"] = json!([{"name":"Stop"}])
    });
}

#[test]
fn attempts_and_invocation_boundaries_are_independent() {
    for case in ["retry", "quota"] {
        reject(case, |data| data["modelAttempts"] = json!(1));
    }
    reject("quota", |data| {
        data["sessions"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .insert(2, json!({"name":"PostInvocation", "invocationNum":0}));
    });
    for (case, left, right) in [("tool", 3, 4), ("retry", 1, 2), ("toolcut", 2, 3)] {
        reject(case, |data| {
            data["sessions"][0]["hooks"]
                .as_array_mut()
                .unwrap()
                .swap(left, right)
        });
    }
}

#[test]
fn concurrent_and_resumed_stops_collide_even_when_extra_fields_are_retained() {
    reject("parallel", |data| {
        data["sessions"][1]["alias"] = json!("s1")
    });
    reject("parallel", |data| {
        data["sessions"][1]["hooks"][3]["extra"] = json!("PRIVATE")
    });
    reject("reopen", |data| {
        data["sessions"][0]["open"][1] = json!("session/new")
    });
    reject("reopen", |data| {
        data["sessions"][0]["hooks"][4]["invocationNum"] = json!(1)
    });
    reject("reopen", |data| {
        data["sessions"][0]["hooks"][6]["extra"] = json!("PRIVATE")
    });
    reject("reopen", |data| {
        for i in [3, 6] {
            data["sessions"][0]["hooks"][i]["executionNum"] = json!(1);
        }
    });
}

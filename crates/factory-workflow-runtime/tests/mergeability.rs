//! Exercise both project workflows with real composite scopes and synthetic step results.
use factory_workflow_runtime::session::Session;
use factory_workflows::{
    definitions::BrukCatalog,
    machine::{Event, Status},
    registry::Registry,
};
use serde_json::{Value, json};
use std::path::Path;

fn start(name: &str, input: Value) -> Session {
    let catalog =
        BrukCatalog::load_for_project(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let frozen = catalog.charts.freeze(name).unwrap();
    Session::start(frozen, &Registry::default(), "test", input, 0).unwrap()
}

fn finish(run: &mut Session, id: &str, output: Value) {
    let work = &run.execution.pending()[0];
    assert_eq!(work.invoke_id, id);
    run.apply(Event::Completed(work.id.clone(), output))
        .unwrap();
}

fn assess(run: &mut Session, number: usize, verdict: &str) {
    let revision = format!("revision-{number}");
    let diff = format!("diff-{number}");
    let pending = run.execution.pending();
    assert_eq!(pending.len(), 4);
    for job in pending {
        assert_eq!(job.input["agent"], "mergeability-reviewer");
        assert_eq!(job.input["artifact_versions"]["revision"], revision);
        assert_eq!(job.input["artifact_versions"]["diff"], diff);
    }
    for _ in 0..4 {
        let lane = run.execution.pending()[0].invoke_id.clone();
        finish(
            run,
            &lane,
            json!({"artifacts":{(&lane):format!("{lane}-{number}")}}),
        );
    }
    finish(
        run,
        "collect",
        json!({"exit_code":0,"artifacts":{"reviews":format!("reviews-{number}")}}),
    );
    assert_eq!(
        run.execution.pending()[0].input["agent"],
        "mergeability-assessor"
    );
    finish(
        run,
        "assess",
        json!({"artifacts":{"assessment":format!("assessment-{number}")}}),
    );
    finish(
        run,
        "advice",
        json!({"exit_code":0,"stdout":format!("**Merge — {verdict}**"),"artifacts":{
            "review":format!("review-{number}"), "report":format!("report-{number}"),"results":format!("results-{number}")
        }}),
    );
}

#[test]
fn local_fixes_return_to_fresh_reviews_of_the_new_tree() {
    let mut run = start(
        "project/implement-feature",
        json!({"issue":{"key":"BRUK-42"}}),
    );
    for (id, text) in [
        ("prepare", ""),
        ("challenge", "current\nREADY"),
        ("red", "test\nFOCUSED FAIL\nRED"),
        ("green", "ok\nFOCUSED PASS\nGREEN"),
        ("test_green", ""),
        ("refactor", "ok\nREVIEW COMPLETE\nUNCHANGED"),
        ("test_refactor", ""),
    ] {
        finish(&mut run, id, json!({"exit_code":0,"output":text}));
    }
    for (number, verdict) in [(1, "BLOCK"), (2, "HOLD"), (3, "READY")] {
        finish(
            &mut run,
            "snapshot",
            json!({"exit_code":0, "stdout":"base", "artifacts":{
                "revision":format!("revision-{number}"),"diff":format!("diff-{number}"),"snapshot":format!("issue-{number}")
            }}),
        );
        assess(&mut run, number, verdict);
        if verdict != "READY" {
            assert_eq!(
                run.execution.pending()[0].input["artifact_versions"]["results"],
                format!("results-{number}")
            );
            finish(
                &mut run,
                "fix_mergeability",
                json!({"final_message":"verified\nFOCUSED PASS\nFIXED"}),
            );
            finish(&mut run, "test_fixes", json!({"exit_code":0}));
        }
    }
    assert_eq!(run.execution.pending()[0].invoke_id, "pull_request");
}

#[test]
fn a_moving_pr_head_replaces_the_report_and_only_publishes_the_last_body() {
    let url = "https://github.com/example/store/pull/17";
    let mut run = start(
        "project/pr-mergeability",
        json!({"pull_request":{"url":url,"number":17,"base":"main"}}),
    );
    finish(
        &mut run,
        "snapshot",
        json!({"exit_code":0,"artifacts":{"snapshot":"pr"}}),
    );
    for (number, verdict) in [(1, "READY"), (2, "HOLD")] {
        finish(
            &mut run,
            "prepare",
            json!({"exit_code":0,"stdout":"base","artifacts":{
                "revision":format!("revision-{number}"),"diff":format!("diff-{number}")
            }}),
        );
        assess(&mut run, number, verdict);
        assert_eq!(
            run.execution.pending()[0].input["artifact_versions"]["review"],
            format!("review-{number}")
        );
        if number == 1 {
            finish(
                &mut run,
                "publish",
                json!({"exit_code":75,"stdout":"a".repeat(40)}),
            );
        }
    }
    finish(
        &mut run,
        "publish",
        json!({"exit_code":0,"stdout":format!("{url}#pullrequestreview-3")}),
    );
    assert_eq!(run.execution.status(), Status::Done);
    let output = run.execution.output().unwrap();
    assert_eq!(output["report"], "**Merge — HOLD**");
    assert_eq!(output["results_file"], "results-2");
}

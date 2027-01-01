//! Exercise Bruk's own project workflow without running agents or publishing.
use factory_module_api::agent::{ToolCheck, ToolPolicy};
use factory_types::{AgentProviderId, ProjectSandboxMode};
use factory_workflows::{
    definitions::BrukCatalog,
    machine::{Event, Machine, Run},
};
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};

const RED: &str = "assertion failed\nFOCUSED FAIL\nRED";
const GREEN: &str = "fixed\nFOCUSED PASS\nGREEN";
const TEST_DEFECT: &str = "prompt count omits the initial request\nTEST_DEFECT";
const CORRECTED: &str = "counted the initial request\nFOCUSED PASS\nCORRECTED";
const REFACTORED: &str = "simplified\r\nFOCUSED PASS\r\nREFACTORED";

fn project() -> BrukCatalog {
    BrukCatalog::load_for_project(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

static MACHINE: LazyLock<Machine> = LazyLock::new(|| {
    let catalog = project();
    let chart = catalog
        .charts
        .workflow("project/implement-feature")
        .unwrap();
    catalog.charts.registry.compile(&chart.document).unwrap()
});

fn start() -> Run {
    MACHINE
        .start("feature", json!({"issue":{"key":"BRUK-42"}}), 0)
        .unwrap()
}

fn finish(run: &mut Run, id: &str, output: Value) {
    let work = &run.pending()[0];
    assert_eq!(work.invoke_id, id, "{work:?}");
    run.apply(Event::Completed(work.id.clone(), output))
        .unwrap();
}

fn reply(run: &mut Run, id: &str, report: &str) {
    assert_eq!(run.pending()[0].input["agent"], id);
    finish(run, id, json!({"output":report}));
}

fn correct_tests(run: &mut Run, report: &str) {
    assert_eq!(run.pending()[0].input["agent"], "red");
    finish(run, "correct_tests", json!({"output":report}));
}

fn prompt(run: &Run) -> &str {
    let work = &run.pending()[0];
    assert_eq!(work.src, "bruk.agent", "{work:?}");
    work.input["prompt"].as_str().unwrap()
}

fn suite(run: &mut Run, id: &str, code: i32) {
    let work = &run.pending()[0];
    assert_eq!(work.src, "bruk.shell");
    assert_eq!(
        work.input["command"],
        "bash .agents/bruk/scripts/verify-workspace.sh"
    );
    assert_eq!(work.input["env"]["CARGO_BUILD_JOBS"], "3");
    assert!(work.input["env"].get("NEXTEST_TEST_THREADS").is_none());
    finish(
        run,
        id,
        json!({"exit_code":code,"output":"suite diagnostics"}),
    );
}

fn ready() -> Run {
    let mut run = start();
    finish(&mut run, "prepare", json!({"exit_code":0}));
    finish(&mut run, "challenge", json!({"output":"confirmed\nREADY"}));
    run
}

fn implemented() -> Run {
    let mut run = ready();
    reply(&mut run, "red", RED);
    reply(&mut run, "green", GREEN);
    run
}

fn refactored(report: &str) -> Run {
    let mut run = implemented();
    suite(&mut run, "test_green", 0);
    reply(&mut run, "refactor", report);
    run
}

fn tested() -> Run {
    let mut run = refactored(REFACTORED);
    suite(&mut run, "test_refactor", 0);
    run
}

fn snapshot(run: &mut Run, revision: &str) {
    let input = &run.pending()[0].input;
    assert_eq!(
        input["command"],
        "bash .agents/bruk/scripts/snapshot-feature.sh"
    );
    assert_eq!(input["env"]["ISSUE"], "BRUK-42");
    assert_eq!(input["env"]["REQUIREMENTS"], "confirmed\nREADY");
    finish(
        run,
        "snapshot",
        json!({"exit_code":0,"stdout":"base\n","artifacts":{
            "snapshot":"issue", "revision":revision, "diff":format!("diff-{revision}")
        }}),
    );
}

fn review(run: &mut Run, revision: &str, verdict: &str) {
    snapshot(run, revision);
    let call = &run.pending()[0];
    assert_eq!(call.src, "composite/mergeability");
    assert_eq!(call.input["merge_base"], "base");
    assert_eq!(
        call.input["artifact_versions"],
        json!({
            "snapshot":"issue", "revision":revision, "diff":format!("diff-{revision}")
        })
    );
    finish(
        run,
        "mergeability",
        json!({
            "report":format!("**Merge — {verdict}** Assessed {revision}"),
            "artifacts":{"results":format!("results-{revision}"),"review":"review","report":"report"}
        }),
    );
}

fn fix(run: &mut Run, report: &str) {
    assert_eq!(run.pending()[0].input["agent"], "mergeability-fixer");
    finish(run, "fix_mergeability", json!({"final_message":report}));
}

#[test]
fn coding_agents_can_run_pnpm_but_leave_publication_to_bruk() {
    let catalog = project();
    for name in ["red", "green", "refactor", "mergeability-fixer"] {
        let agent = catalog.resolve_agent(name).unwrap();
        assert_eq!(agent.sandbox, Some(ProjectSandboxMode::WorkspaceWrite));
        let policy = ToolPolicy::new(&agent.tools.allow, &agent.tools.deny);
        for command in [
            "pnpm test",
            "pnpm run test",
            "pnpm lint",
            "pnpm run lint",
            "pnpm -C scripts fmt:check",
            "pnpm exec cargo test -p factory-workflows",
        ] {
            assert_eq!(
                policy.check("Bash", Some(command)),
                ToolCheck::Allowed,
                "{name}: {command}"
            );
        }
        for command in ["git add .", "git commit -m work", "git push origin HEAD"] {
            assert!(
                matches!(policy.check("Bash", Some(command)), ToolCheck::Denied(_)),
                "{name}: {command}"
            );
        }
    }
}

#[test]
fn preparation_precedes_every_agent_and_stops_on_install_failure() {
    let mut run = start();
    let work = &run.pending()[0];
    assert_eq!(work.src, "bruk.shell");
    assert_eq!(work.input["env"]["CARGO_BUILD_JOBS"], "3");
    finish(
        &mut run,
        "prepare",
        json!({"exit_code":1,"output":"stale lockfile"}),
    );
    let failure = &run.pending()[0];
    assert_eq!(failure.src, "bruk.fail");
    assert!(
        failure.input["message"]
            .as_str()
            .unwrap()
            .contains("stale lockfile")
    );
}

#[cfg(unix)]
#[test]
fn preparation_runs_the_fixed_install_only_on_the_bruk_run_branch() {
    use std::{os::unix::fs::symlink, process::Command};

    // Echo the install arguments instead of invoking the package manager.
    let dir = tempfile::tempdir().unwrap();
    symlink("/bin/echo", dir.path().join("pnpm")).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q", "-b", "run"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/fork/Bruk.git",
    ]);
    let run = start();
    let command = run.pending()[0].input["command"].as_str().unwrap();
    let prepare = |branch: &str| {
        Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(dir.path())
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .env("BRUK_RUN_BRANCH", branch)
            .output()
            .unwrap()
    };
    assert!(!prepare("run").status.success());
    git(&[
        "remote",
        "set-url",
        "origin",
        "git@github.com:frithuz/Bruk.git",
    ]);
    assert!(!prepare("").status.success());
    assert!(!prepare("other").status.success());
    let output = prepare("run");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"install --frozen-lockfile --ignore-scripts\n"
    );
}

#[test]
fn deferred_or_incomplete_replies_never_advance() {
    let mut run = ready();
    reply(&mut run, "red", "I'll check later\nRED");
    assert_eq!(run.pending()[0].src, "bruk.fail");
    let mut run = ready();
    reply(&mut run, "red", RED);
    reply(&mut run, "green", "still running\nGREEN");
    assert_eq!(run.pending()[0].src, "bruk.fail");
    let run = refactored("scheduled a wakeup\nUNCHANGED");
    assert_eq!(run.pending()[0].src, "bruk.fail");
}

#[test]
fn red_corrects_tests_in_place_and_green_still_has_to_verify_them() {
    let mut run = ready();
    reply(&mut run, "red", RED);
    reply(&mut run, "green", TEST_DEFECT);
    for evidence in ["BRUK-42", "confirmed\nREADY", RED, TEST_DEFECT] {
        assert!(prompt(&run).contains(evidence), "missing {evidence}");
    }
    correct_tests(&mut run, CORRECTED);
    for (agent, report) in [("green", GREEN), ("refactor", REFACTORED)] {
        assert!(prompt(&run).contains(CORRECTED) && !prompt(&run).contains(RED));
        reply(&mut run, agent, report);
        suite(&mut run, &format!("test_{agent}"), 0);
    }
    assert_eq!(run.pending()[0].input["env"]["TESTS"], CORRECTED);
    review(&mut run, "original", "READY");
    assert_eq!(run.pending()[0].invoke_id, "pull_request");
    assert!(prompt(&run).contains(CORRECTED) && !prompt(&run).contains(RED));
}

#[test]
fn only_explicit_test_defects_and_verified_corrections_continue() {
    let mut run = ready();
    reply(&mut run, "red", RED);
    for report in [
        "compile failed\nBLOCKED",
        "suspect\nTEST_DEFECT\nBLOCKED",
        "TEST_DEFECT",
    ] {
        let mut stopped = MACHINE.restore(&run.checkpoint()).unwrap();
        reply(&mut stopped, "green", report);
        assert_eq!(stopped.pending()[0].invoke_id, "green_failed");
    }
    reply(&mut run, "green", TEST_DEFECT);
    for report in [
        "test is valid\nBLOCKED",
        "still running\nCORRECTED",
        "FOCUSED PASS\nCORRECTED",
        RED,
    ] {
        let mut stopped = MACHINE.restore(&run.checkpoint()).unwrap();
        correct_tests(&mut stopped, report);
        let failure = &stopped.pending()[0];
        assert_eq!(failure.src, "bruk.fail");
        assert_eq!(failure.invoke_id, "correction_failed");
        assert!(failure.input["message"].as_str().unwrap().contains(report));
    }
}

#[test]
fn test_corrections_are_bounded_and_keep_the_latest_evidence() {
    let mut run = ready();
    reply(&mut run, "red", RED);
    reply(&mut run, "green", TEST_DEFECT);
    let remaining = "delivery still fails\r\nFOCUSED FAIL\r\nCORRECTED";
    correct_tests(&mut run, remaining);
    assert!(prompt(&run).contains(remaining));
    let second = "session resume counted as a new conversation\r\nTEST_DEFECT";
    reply(&mut run, "green", second);
    assert!(prompt(&run).contains(remaining) && prompt(&run).contains(second));
    correct_tests(&mut run, CORRECTED);
    let mut run = MACHINE.restore(&run.checkpoint()).unwrap();
    reply(&mut run, "green", TEST_DEFECT);
    let failure = &run.pending()[0];
    assert_eq!(failure.src, "bruk.fail");
    assert_eq!(failure.invoke_id, "test_correction_limit");
    assert!(
        failure.input["message"]
            .as_str()
            .unwrap()
            .contains(TEST_DEFECT)
    );
}

#[test]
fn test_correction_does_not_reset_the_suite_repair_limit() {
    let mut run = implemented();
    suite(&mut run, "test_green", 100);
    reply(&mut run, "green", TEST_DEFECT);
    correct_tests(&mut run, CORRECTED);
    assert!(prompt(&run).contains("suite diagnostics") && prompt(&run).contains(CORRECTED));
    reply(&mut run, "green", GREEN);
    suite(&mut run, "test_green", 101);
    assert_eq!(run.pending()[0].src, "bruk.fail");
}

#[test]
fn lint_in_passing_tests_can_go_back_to_red_before_a_fresh_check() {
    let mut run = implemented();
    let diagnostic = "tests.rs:2517: unnecessary clone\npnpm lint exited 101\npnpm test passed";
    finish(
        &mut run,
        "test_green",
        json!({"exit_code":101,"output":diagnostic}),
    );
    assert!(prompt(&run).contains(diagnostic));
    assert!(prompt(&run).contains("TEST_DEFECT"));
    reply(&mut run, "green", &format!("{diagnostic}\nTEST_DEFECT"));
    assert!(prompt(&run).contains(diagnostic));
    correct_tests(&mut run, CORRECTED);
    reply(&mut run, "green", GREEN);
    suite(&mut run, "test_green", 0);
    assert!(!prompt(&run).contains(diagnostic));
    reply(&mut run, "refactor", REFACTORED);
    suite(&mut run, "test_refactor", 0);
    review(&mut run, "original", "READY");
    assert_eq!(run.pending()[0].invoke_id, "pull_request");
    assert!(prompt(&run).contains("Clippy"));
}

#[test]
fn shell_launch_errors_and_missing_exit_codes_stop_the_run() {
    for mut run in [start(), implemented(), refactored(REFACTORED)] {
        let id = run.pending()[0].id.clone();
        let mut incomplete = MACHINE.restore(&run.checkpoint()).unwrap();
        incomplete
            .apply(Event::Completed(id.clone(), json!({})))
            .unwrap();
        assert_eq!(incomplete.pending()[0].src, "bruk.fail");
        run.apply(Event::Failed(id, json!({"message":"could not launch"})))
            .unwrap();
        let failure = &run.pending()[0];
        assert_eq!(failure.src, "bruk.fail");
        assert!(
            failure.input["message"]
                .as_str()
                .unwrap()
                .contains("could not launch")
        );
    }
}

#[test]
fn both_phases_get_one_repair_with_diagnostics_and_a_fresh_suite() {
    let mut run = implemented();
    for (agent, check, code, report) in [
        ("green", "test_green", 101, GREEN),
        ("refactor", "test_refactor", 100, REFACTORED),
    ] {
        finish(
            &mut run,
            check,
            json!({"exit_code":code,"stdout":"test name","stderr":"suite diagnostics"}),
        );
        let prompt = run.pending()[0].input["prompt"].as_str().unwrap();
        assert!(
            prompt.contains("test name\nsuite diagnostics") && prompt.contains(&code.to_string())
        );
        reply(&mut run, agent, report);
        suite(&mut run, check, 0);
        if agent == "green" {
            reply(&mut run, "refactor", REFACTORED);
        }
    }
    assert_eq!(run.pending()[0].invoke_id, "snapshot");
}

#[test]
fn repeated_failure_or_incomplete_verification_stops_before_publication() {
    for (mut run, agent, check, report) in [
        (implemented(), "green", "test_green", GREEN),
        (
            refactored(REFACTORED),
            "refactor",
            "test_refactor",
            REFACTORED,
        ),
    ] {
        for code in [1, 4, 96, 106, 126, 127, -1] {
            let mut stopped = MACHINE.restore(&run.checkpoint()).unwrap();
            suite(&mut stopped, check, code);
            assert_eq!(stopped.pending()[0].src, "bruk.fail");
        }
        suite(&mut run, check, 100);
        reply(&mut run, agent, report);
        finish(
            &mut run,
            check,
            json!({"exit_code":101,"stdout":"pnpm lint","stderr":"lint still failing"}),
        );
        let failure = &run.pending()[0];
        assert_eq!(failure.src, "bruk.fail");
        assert!(
            failure.input["message"]
                .as_str()
                .unwrap()
                .contains("pnpm lint\nlint still failing")
        );
    }
}

#[test]
fn three_review_fix_rounds_keep_history_across_resume_and_seal_the_last_tested_tree() {
    let mut run = tested();
    for (round, verdict) in [(1, "BLOCK"), (2, "HOLD"), (3, "BLOCK")] {
        review(&mut run, &format!("tree-{round}"), verdict);
        assert_eq!(
            run.pending()[0].input["artifact_versions"]["results"],
            format!("results-tree-{round}")
        );
        assert!(prompt(&run).contains(&format!("round {round} of at most 3")));
        for prior in 1..round {
            assert!(prompt(&run).contains(&format!("Assessed tree-{prior}")));
            assert!(prompt(&run).contains(&format!("retry ordering attempt {prior}")));
        }
        fix(
            &mut run,
            &format!("retry ordering attempt {round}\r\nFOCUSED PASS\r\nFIXED"),
        );
        suite(&mut run, "test_fixes", 0);
        run = MACHINE.restore(&run.checkpoint()).unwrap();
    }
    snapshot(&mut run, "final");
    assert_eq!(run.pending()[0].invoke_id, "pull_request");
    for round in 1..=3 {
        assert!(prompt(&run).contains(&format!("retry ordering attempt {round}")));
    }
    assert!(prompt(&run).contains("**Merge — BLOCK** Assessed tree-3"));
    finish(
        &mut run,
        "pull_request",
        json!({
            "final_message":"OPEN_PR\nlib.rs\n\napi: change\n\nFixes: BRUK-42"
        }),
    );
    assert_eq!(run.pending()[0].invoke_id, "publish");
    assert_eq!(
        run.pending()[0].input["artifact_versions"]["revision"],
        "final"
    );
}

#[test]
fn a_clean_rereview_or_exhausted_safe_fixes_end_the_loop_early() {
    let mut run = tested();
    review(&mut run, "original", "BLOCK");
    fix(&mut run, "fixed retry ordering\nFOCUSED PASS\nFIXED");
    suite(&mut run, "test_fixes", 0);
    let mut stalled = MACHINE.restore(&run.checkpoint()).unwrap();
    review(&mut run, "fixed", "READY");
    assert_eq!(run.pending()[0].invoke_id, "pull_request");
    assert!(prompt(&run).contains("**Merge — READY** Assessed fixed"));
    review(&mut stalled, "fixed", "HOLD");
    fix(&mut stalled, "release owner must verify alert\nNO_SAFE_FIX");
    assert_eq!(stalled.pending()[0].invoke_id, "pull_request");
    assert!(prompt(&stalled).contains("release owner must verify alert"));
    assert!(prompt(&stalled).contains("fixed retry ordering"));
}

#[test]
fn missing_review_evidence_incomplete_fixes_and_failed_checks_stop_publication() {
    let mut run = tested();
    let mut incomplete = MACHINE.restore(&run.checkpoint()).unwrap();
    finish(
        &mut incomplete,
        "snapshot",
        json!({"exit_code":0,"stdout":"base"}),
    );
    assert_eq!(incomplete.pending()[0].src, "bruk.fail");
    let mut invalid = MACHINE.restore(&run.checkpoint()).unwrap();
    review(&mut invalid, "original", "UNKNOWN");
    assert_eq!(invalid.pending()[0].src, "bruk.fail");
    review(&mut run, "original", "HOLD");
    for report in [
        "no tests\nFIXED",
        "changed ticket\nBLOCKED",
        "NO_SAFE_FIX",
        "",
    ] {
        let mut stopped = MACHINE.restore(&run.checkpoint()).unwrap();
        finish(
            &mut stopped,
            "fix_mergeability",
            json!({
                "output":"progress\nFOCUSED PASS\nFIXED", "final_message":report
            }),
        );
        assert_eq!(stopped.pending()[0].src, "bruk.fail");
    }
    fix(&mut run, "added coverage\nFOCUSED PASS\nFIXED");
    suite(&mut run, "test_fixes", 100);
    assert_eq!(run.pending()[0].invoke_id, "suite_failed");
}

#[test]
fn pull_request_agent_uses_claude_with_repository_instructions() {
    let mut run = tested();
    review(&mut run, "original", "READY");
    let work = &run.pending()[0];
    assert_eq!(work.invoke_id, "pull_request");
    assert_eq!(work.src, "bruk.agent");
    let agent = project()
        .resolve_agent(work.input["agent"].as_str().unwrap())
        .unwrap();
    assert_eq!(agent.canonical_id, "project/pull-request");
    assert_eq!(agent.provider, Some(AgentProviderId::from_static("claude")));
    assert!(agent.include_repo_instructions);
}

#[test]
fn only_the_final_message_can_request_publication() {
    let mut run = tested();
    review(&mut run, "original", "READY");
    let request = "OPEN_PR\nlib.rs\n\napi: change\n\nVersion-Bump: Minor\nFixes: BRUK-42";
    let progress = "Ticket matches (id 1026, updatedAt matches). Now the diffs.";
    let checkpoint = run.checkpoint();
    finish(
        &mut run,
        "pull_request",
        json!({"output":format!("{progress}{request}"), "final_message":request}),
    );
    let publish = &run.pending()[0];
    assert_eq!(publish.invoke_id, "publish");
    assert_eq!(publish.input["env"]["PR_REQUEST"], request);

    // An earlier message cannot supply a missing header or override a refusal.
    for reply in [
        "lib.rs\n\napi: change\n\nFixes: BRUK-42",
        "Ticket changed.\nBLOCKED",
    ] {
        let mut blocked = MACHINE.restore(&checkpoint).unwrap();
        finish(
            &mut blocked,
            "pull_request",
            json!({"output":format!("OPEN_PR\n{reply}"), "final_message":reply}),
        );
        let failure = &blocked.pending()[0];
        assert_eq!(failure.invoke_id, "request_failed");
        assert_eq!(
            failure.input["message"],
            format!("Could not prepare a pull request for BRUK-42. {reply}")
        );
    }
}

#[test]
fn even_unchanged_code_needs_a_second_suite_and_major_approval() {
    let mut run = refactored("already simple\nREVIEW COMPLETE\nUNCHANGED");
    suite(&mut run, "test_refactor", 0);
    review(&mut run, "original", "READY");
    let request = "OPEN_PR\nlib.rs\n\napi: change\n\nVersion-Bump: Major\nFixes: BRUK-42";
    finish(
        &mut run,
        "pull_request",
        json!({"output":format!("Checking changes.{request}"), "final_message":request}),
    );
    let approval = run.pending()[0].input["prompt"].as_str().unwrap();
    assert!(approval.contains(request));
    assert!(!approval.contains("Checking changes."));
    let mut declined = MACHINE.restore(&run.checkpoint()).unwrap();
    finish(&mut declined, "approve_major", json!({"choice":"reject"}));
    assert_eq!(declined.pending()[0].src, "bruk.fail");
    finish(&mut run, "approve_major", json!({"choice":"approve"}));
    let publish = &run.pending()[0];
    assert_eq!(publish.invoke_id, "publish");
    assert_eq!(publish.input["env"]["PR_REQUEST"], request);
    assert_eq!(publish.input["env"]["MAJOR_APPROVAL"], "approve");
    let url = "https://github.com/frithuz/Bruk/pull/1";
    finish(&mut run, "publish", json!({"exit_code":0,"stdout":url}));
    assert_eq!(run.output().unwrap()["pr_url"], url);
}

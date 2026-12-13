//! Observable workflow behavior, independent of the file format and scheduler. Only the clock, hold/resume
//! and replies from already started work drive the run. Every other entry is an assertion.

use super::adapter::drive;
use Case::*;
use Observation::*;
use Reply::*;

pub(super) enum Case {
    FixIssue,
    Branch,
    Handler,
    All,
    First,
    Wait,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Reply {
    Exit(i32, &'static str),
    Answer(&'static str, &'static str),
    Error(&'static str),
}

#[derive(Debug)]
pub(super) enum Observation {
    Start(&'static [&'static str]),
    Finish(&'static str, Reply),
    HoldAndResume,
    Skipped(&'static [&'static str]),
    Stop(&'static [&'static str]),
    Kept(&'static [&'static str]),
    AdvanceSeconds(u64),
    TextContains(&'static str),
    Output(&'static str, &'static str),
    Succeeded,
    Failed(&'static [&'static str]),
}

fn at_review() -> Vec<Observation> {
    vec![
        Start(&["read_plan"]),
        Finish("read_plan", Exit(0, "The plan")),
        Start(&["implement"]),
        TextContains("The plan"),
        Finish("implement", Exit(0, "Fixed")),
        Start(&["run_tests"]),
        Finish("run_tests", Exit(0, "All passed")),
        Start(&["polish"]),
        TextContains("make test"),
        TextContains("The plan"),
        Finish("polish", Exit(0, "Polished")),
        Start(&["review_gate"]),
    ]
}

#[test]
fn fix_issue_revises_then_opens_one_pull_request() {
    let mut trace = at_review();
    trace.extend([
        Finish(
            "review_gate",
            Answer("request_changes", "Rename the helper"),
        ),
        Start(&["polish"]),
        TextContains("Rename the helper"),
        Finish("polish", Exit(0, "Renamed")),
        Start(&["review_gate"]),
        Finish("review_gate", Answer("approve", "")),
        Start(&["open_pr"]),
        Output("review_gate.choice", "approve"),
        Finish("open_pr", Exit(0, "https://example.test/pull/9")),
        Succeeded,
    ]);
    drive(FixIssue, &trace);
}

#[test]
fn fix_issue_reports_the_last_revision_once_then_fails() {
    let mut trace = at_review();
    for note in ["Add tests", "Still not ready"] {
        trace.extend([
            Finish("review_gate", Answer("request_changes", note)),
            Start(&["polish"]),
            TextContains(note),
            Finish("polish", Exit(0, "Revised")),
            Start(&["review_gate"]),
        ]);
    }
    trace.extend([
        Finish("review_gate", Answer("request_changes", "Final note")),
        Start(&["report_review"]),
        TextContains("Final note"),
        Finish("report_review", Exit(0, "Commented")),
        Failed(&["3", "attempts"]),
    ]);
    drive(FixIssue, &trace);
}

#[test]
fn first_matching_guard_wins_and_the_other_paths_are_skipped() {
    drive(
        Branch,
        &[
            Start(&["size"]),
            Finish("size", Exit(0, "big and small")),
            Skipped(&["tidy", "note"]),
            Start(&["split"]),
            Output("route.case", "big"),
            Finish("split", Exit(0, "split output")),
            Start(&["merge"]),
            Output("split.output", "split output"),
            Finish("merge", Exit(0, "merged")),
            Start(&["after"]),
            Finish("after", Exit(0, "finished")),
            Succeeded,
        ],
    );
}

#[test]
fn the_same_guards_can_take_the_second_path_or_the_default() {
    for size in [Exit(0, "small"), Exit(1, "huge")] {
        drive(
            Branch,
            &[
                Start(&["size"]),
                Finish("size", size),
                Skipped(&["split", "merge", "note"]),
                Start(&["tidy"]),
                Output("route.case", "case-2"),
                Finish("tidy", Exit(0, "tidied")),
                Start(&["after"]),
                Finish("after", Exit(0, "finished")),
                Succeeded,
            ],
        );
    }
    drive(
        Branch,
        &[
            Start(&["size"]),
            Finish("size", Exit(0, "medium")),
            Skipped(&["split", "merge", "tidy"]),
            Start(&["note"]),
            Output("route.case", "else"),
            Finish("note", Exit(0, "noted")),
            Start(&["after"]),
            Finish("after", Exit(0, "finished")),
            Succeeded,
        ],
    );
}

#[test]
fn a_failed_handler_preserves_each_failure_in_order() {
    drive(
        Handler,
        &[
            Start(&["look"]),
            Finish("look", Error("look broke")),
            Start(&["note"]),
            Finish("note", Error("note broke")),
            Start(&["tell"]),
            Finish("tell", Error("tracker unavailable")),
            Failed(&["look broke", "note broke", "tracker unavailable"]),
        ],
    );
}

#[test]
fn a_hold_preserves_the_completed_sibling_and_its_output() {
    drive(
        All,
        &[
            Start(&["build"]),
            Finish("build", Exit(0, "built")),
            Start(&["lint", "unit"]),
            Finish("lint", Exit(0, "lint clean")),
            HoldAndResume,
            Start(&["unit"]),
            Finish("unit", Exit(0, "12 passed")),
            Start(&["e2e"]),
            Finish("e2e", Exit(0, "3 passed")),
            Kept(&["lint", "test"]),
            Start(&["ship"]),
            Output("lint.output", "lint clean"),
            Output("e2e.output", "3 passed"),
            Finish("ship", Exit(0, "shipped")),
            Succeeded,
        ],
    );
}

#[test]
fn first_success_waits_for_cancellation_even_when_the_loser_returns_success() {
    drive(
        First,
        &[
            Start(&["build"]),
            Finish("build", Exit(0, "built")),
            Start(&["lint", "unit"]),
            Finish("unit", Exit(0, "12 passed")),
            Start(&["e2e"]),
            Finish("lint", Exit(0, "lint clean")),
            Stop(&["e2e"]),
            Start(&[]),
            Finish("e2e", Exit(0, "late success")),
            Kept(&["lint"]),
            Start(&["ship"]),
            Output("checks.lanes.test.status", "stopped"),
            Finish("ship", Exit(0, "shipped")),
            Succeeded,
        ],
    );
}

#[test]
fn a_failed_check_waits_five_seconds_before_retry() {
    drive(
        Wait,
        &[
            Start(&["check"]),
            Finish("check", Exit(1, "try again")),
            AdvanceSeconds(4),
            Start(&[]),
            AdvanceSeconds(1),
            Start(&["check"]),
            Finish("check", Exit(0, "passed")),
            Succeeded,
        ],
    );
}

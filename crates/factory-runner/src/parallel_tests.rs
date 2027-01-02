//! Parallel blocks through the runner (BRUK-175), end to end: shell steps and approval gates in a
//! real git checkout, their lanes running at once.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::Duration,
};

use crate::machine_tests::fixtures::*;
use factory_workflows::run_hold::{GateAnswer, RunResume};
use factory_workflows::workflow_run::{RunExecutionState, RunStepStatus, WorkflowRunViewData};
use serde_json::json;

use super::*;
use crate::tests::{gone, read_pid, tool_only_request};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A project with one commit, its workflow \`wf\` (\`yaml\`), and a folder outside its checkout
/// for the steps to leave marks in.
struct Project {
    _temp: tempfile::TempDir,
    repo: PathBuf,
    marks: PathBuf,
    request: WorkflowRunRequest,
}

impl Project {
    fn new(yaml: impl Fn(&Path) -> Vec<State>) -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("app.ts"), "export {};\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let marks = temp.path().join("marks");
        fs::create_dir_all(&marks).unwrap();
        let source = machine("wf", yaml(&marks)).to_string();
        let request = tool_only_request(&repo, &source, temp.path().join("rt"));
        Self {
            _temp: temp,
            repo,
            marks,
            request,
        }
    }

    fn marked(&self, name: &str) -> bool {
        self.marks.join(name).exists()
    }
}

/// Runs \`req\` to its end, showing each event to \`on_event\` as it arrives.
fn run_with(
    req: WorkflowRunRequest,
    mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> Vec<RunnerEvent> {
    let (control, rx) = spawn_workflow_run(req);
    let mut events = Vec::new();
    loop {
        let event = match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.stop();
                panic!("workflow run did not finish within 60s");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        on_event(&control, &event);
        let done = matches!(event, RunnerEvent::RunFinished { .. });
        events.push(event);
        if done {
            break;
        }
    }
    events
}

fn finished(events: &[RunnerEvent]) -> (RunExecutionState, Option<String>) {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunFinished { status, error, .. } => Some((*status, error.clone())),
            _ => None,
        })
        .expect("the run finishes")
}

/// How the step \`id\` ended, by the path its events carry.
fn ended(events: &[RunnerEvent], path: &str) -> Option<RunStepStatus> {
    events.iter().rev().find_map(|event| match event {
        RunnerEvent::StepFinished {
            node_path, status, ..
        } if node_path.to_string() == path => Some(*status),
        RunnerEvent::StepStatusChanged {
            node_path, status, ..
        } if node_path.to_string() == path => Some(*status),
        _ => None,
    })
}

/// What the step at \`path\` printed last.
fn printed(events: &[RunnerEvent], path: &str) -> String {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            RunnerEvent::StepFinished {
                node_path,
                output_preview,
                ..
            } if node_path.to_string() == path => Some(output_preview.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// A shell step that marks \`<marks>/<name>.started\`, then waits up to 10s for \`<marks>/<other>.started\`
/// and fails if it never comes: it succeeds only while the step that marks it runs at once.
fn meets(marks: &Path, name: &str, other: &str) -> State {
    let marks = marks.display();
    checked(read_only(
        name,
        "done",
        &format!(
            "touch '{marks}/{name}.started'; i=0; while [ ! -f '{marks}/{other}.started' ]; do i=$((i+1)); [ $i -gt 200 ] && exit 9; sleep 0.05; done; echo {name} met {other}"
        ),
    ))
}

/// A nonzero process exit is a result. These lanes explicitly report it
/// as a failed region so the surrounding chart can decide what to do.
fn checked(step: State) -> State {
    guarded(
        step,
        json!([
        {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"done"},
        {"target":"failed"}
        ]),
    )
}
fn ship(marks: &Path) -> State {
    shell("ship", "done", &format!("touch '{}/ship'", marks.display()))
}

/// The lanes \`lint\` and \`test\` run at once: each waits for the other to start. Once both are
/// done, the step after the block reads what the block gives.
#[test]
fn lanes_run_at_once_and_the_step_after_the_block_reads_what_it_gives() {
    let project = Project::new(|marks| {
        let mut send = shell(
            "ship",
            "done",
            r#"printf '%s|%s|%s' "$STATUS" "$CHANGES" "$OUTPUT""#,
        );
        send.1["invoke"]["input"]["env"] = json!({
         "STATUS":"{{ context.checks.lanes[0].status }}",
         "CHANGES":"{{ context.checks.lanes[0].changes.summary }}",
         "OUTPUT":"{{ context.checks.lanes[1].output }}"
        });
        vec![
            parallel(
                "checks",
                "ship",
                "all",
                vec![
                    ("lint", vec![meets(marks, "lint", "unit")]),
                    ("test", vec![meets(marks, "unit", "lint")]),
                ],
            ),
            send,
        ]
    });
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert_eq!(
        ended(&events, "checks/workers/lint/lint/lint"),
        Some(RunStepStatus::Done)
    );
    assert_eq!(
        ended(&events, "checks/workers/test/unit/unit"),
        Some(RunStepStatus::Done)
    );
    let shipped = printed(&events, "ship/ship");
    assert_eq!(shipped, "ok|no files changed|unit met lint");
}

/// With \`max_parallel_steps\` at 1, the lanes' steps wait for the slot and start in lane order.
#[test]
fn with_one_step_at_once_the_lanes_steps_take_turns_in_lane_order() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        vec![parallel(
            "checks",
            "done",
            "all",
            vec![
                (
                    "first",
                    vec![checked(read_only(
                        "a",
                        "done",
                        &format!("sleep 0.3; [ ! -f '{marks}/b' ] && touch '{marks}/a'"),
                    ))],
                ),
                (
                    "second",
                    vec![checked(read_only(
                        "b",
                        "done",
                        &format!("[ -f '{marks}/a' ] && touch '{marks}/b'"),
                    ))],
                ),
            ],
        )]
    });
    let mut request = project.request.clone();
    request.parallel_steps = 1;
    let events = run_with(request, |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(project.marked("a") && project.marked("b"));
}

/// Keep a sibling running until the test releases it or the runner stops it.
/// A missed cancellation leaves a mark even if the runner waits for it to exit.
fn waiting_lane(marks: &Path, name: &str) -> State {
    let marks = marks.display();
    checked(read_only(
        name,
        "done",
        &format!(
            "echo $$ > '{marks}/waiting.pid'; i=0; while [ ! -f '{marks}/release' ]; do \
             i=$((i+1)); [ $i -gt 400 ] && break; sleep 0.05; done; touch '{marks}/{name}'"
        ),
    ))
}

fn after_sibling_starts(marks: &Path, command: &str) -> String {
    format!(
        "until [ -s '{}/waiting.pid' ]; do sleep 0.05; done; {command}",
        marks.display()
    )
}

fn failing_block(policy: &str, marks: &Path) -> Vec<State> {
    let mut block = parallel(
        "checks",
        "ship",
        policy,
        vec![
            (
                "lint",
                vec![checked(read_only(
                    "lint",
                    "done",
                    &after_sibling_starts(marks, "echo 2 problems; exit 3"),
                ))],
            ),
            ("test", vec![waiting_lane(marks, "unit")]),
        ],
    );
    block.1["states"]["failure"]["invoke"]["input"]["message"] =
        json!("lane '{{ context.checks.lanes[0].id }}' of parallel block 'Checks' failed");
    vec![block, ship(marks)]
}

/// A cancel-on-failure transition stops pending siblings and fails the run.
#[test]
fn a_failing_lane_stops_the_others_and_fails_the_run() {
    let project = Project::new(|marks| failing_block("cancel", marks));
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("lane 'lint' of parallel block 'Checks' failed"),
        "{error}"
    );
    assert_eq!(
        ended(&events, "checks/workers/test/unit/unit"),
        Some(RunStepStatus::Stopped)
    );
    assert!(gone(read_pid(&project.marks.join("waiting.pid"))));
    assert!(!project.marked("unit") && !project.marked("ship"));
}

/// A normal join waits for all regions, even when one has failed.
#[test]
fn with_wait_the_other_lanes_finish_before_the_block_fails() {
    let project = Project::new(|marks| failing_block("all", marks));
    let events = run_with(project.request.clone(), |_, event| {
        if matches!(event, RunnerEvent::StepFinished { node_path, .. }
            if node_path.to_string() == "checks/workers/lint/lint/lint")
        {
            fs::write(project.marks.join("release"), "").unwrap();
        }
    });
    assert!(project.marked("release"));
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(
        error
            .unwrap()
            .contains("lane 'lint' of parallel block 'Checks' failed")
    );
    assert_eq!(
        ended(&events, "checks/workers/test/unit/unit"),
        Some(RunStepStatus::Done)
    );
    assert!(project.marked("unit") && !project.marked("ship"));
}

/// Under \`join: first\`, the first lane to succeed wins: the others stop, and the run goes on.
#[test]
fn under_first_the_first_lane_to_succeed_wins() {
    let project = Project::new(|marks| {
        vec![
            parallel(
                "mirrors",
                "ship",
                "first",
                vec![
                    ("slow", vec![waiting_lane(marks, "slow")]),
                    (
                        "broken",
                        vec![checked(read_only("broken", "done", "exit 1"))],
                    ),
                    (
                        "fast",
                        vec![checked(read_only(
                            "fast",
                            "done",
                            &after_sibling_starts(marks, "echo fast"),
                        ))],
                    ),
                ],
            ),
            ship(marks),
        ]
    });
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(gone(read_pid(&project.marks.join("waiting.pid"))));
    assert_eq!(
        ended(&events, "mirrors/workers/slow/slow/slow"),
        Some(RunStepStatus::Stopped)
    );
    assert_eq!(
        ended(&events, "mirrors/workers/fast/fast/fast"),
        Some(RunStepStatus::Done)
    );
    assert!(project.marked("ship") && !project.marked("slow"));
}

/// A shell step that says \`writes: false\` and changes a file fails, and the file is put back.
#[test]
fn a_read_only_step_that_changes_a_file_fails_and_the_file_is_put_back() {
    let project = Project::new(|marks| {
        vec![
            parallel(
                "checks",
                "ship",
                "all",
                vec![
                    (
                        "lint",
                        vec![read_only("lint", "done", "echo changed >> app.ts")],
                    ),
                    ("test", vec![read_only("unit", "done", "true")]),
                ],
            ),
            ship(marks),
        ]
    });
    let mut request = project.request.clone();
    request.use_isolated_worktrees = false;
    let events = run_with(request, |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(error.contains("app.ts"), "{error}");
    assert!(error.contains("though"), "{error}");
    assert_eq!(
        fs::read_to_string(project.repo.join("app.ts")).unwrap(),
        "export {};\n"
    );
    assert!(!project.marked("ship"));
}

/// The copies of the run's files the run's writing lanes worked in that are still in its folder
/// (BRUK-176).
fn lane_copies(request: &WorkflowRunRequest) -> Vec<String> {
    let root = &request.runtime_root;
    let mut copies: Vec<String> = fs::read_dir(root)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("lane-"))
                .collect()
        })
        .unwrap_or_default();
    copies.sort();
    copies
}

/// What the run's held report says, once it's held.
fn held_report(events: &[RunnerEvent]) -> RunHoldReport {
    events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunHeld { report } => Some((**report).clone()),
            _ => None,
        })
        .expect("the run was held")
}

/// What each lane of the run changed, as the Diff tab shows it: the paths, by lane id.
fn lane_diffs(events: &[RunnerEvent]) -> Vec<(String, Vec<String>)> {
    let mut view = WorkflowRunViewData::starting("repo", "Wf", 1);
    for event in events {
        apply_runner_event_to_view_data(&mut view, event);
    }
    let mut lanes: Vec<(String, Vec<String>)> = view
        .lane_diffs
        .iter()
        .map(|lane| {
            (
                lane.lane.clone(),
                lane.diffs.iter().map(|diff| diff.path.clone()).collect(),
            )
        })
        .collect();
    lanes.sort();
    lanes
}

/// Two lanes that write, each in a copy of its own: what each changes comes into the run's
/// directory at the join, in lane order.
fn two_writing_lanes(marks: &Path) -> Vec<State> {
    let marks = marks.display();
    let mut send = shell(
        "ship",
        "done",
        r#"printf '%s|%s|%s' "$STATUS" "$CHANGES" "$LANES""#,
    );
    send.1["invoke"]["input"]["env"] = json!({
    "STATUS":"{{ context.checks.status }}",
    "CHANGES":"{{ context.checks.lanes[0].changes.summary }}",
    "LANES":"{{ context.checks.lanes[1].id }}: {{ context.checks.lanes[1].status }}, {{ context.checks.lanes[1].changes.summary }}"
    });
    vec![
        parallel(
            "checks",
            "ship",
            "all",
            vec![
                (
                    "docs",
                    vec![shell(
                        "docs",
                        "done",
                        &format!("pwd > '{marks}/docs.pwd'; printf 'hello\\n' > docs.md"),
                    )],
                ),
                (
                    "fmt",
                    vec![shell(
                        "fmt",
                        "done",
                        &format!("pwd > '{marks}/fmt.pwd'; printf 'export {{ a }};\\n' > app.ts"),
                    )],
                ),
            ],
        ),
        send,
    ]
}

/// Two writing lanes each work in a copy of their own, and what each changed comes into the
/// run's worktree at the join: the step after the block finds both, and reads what each changed.
/// The Diff tab shows each lane's changes, and the kept lanes' copies are gone.
#[test]
fn two_writing_lanes_merge_into_the_runs_worktree() {
    let project = Project::new(two_writing_lanes);
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    let worktree = project.request.runtime_root.join("worktree");
    assert_eq!(
        fs::read_to_string(worktree.join("docs.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("app.ts")).unwrap(),
        "export { a };\n"
    );
    // Each lane ran in a copy of its own, not in the run's worktree.
    let docs_dir = fs::read_to_string(project.marks.join("docs.pwd")).unwrap();
    let fmt_dir = fs::read_to_string(project.marks.join("fmt.pwd")).unwrap();
    assert!(
        docs_dir.trim().ends_with("lane-checks-workers-docs"),
        "{docs_dir}"
    );
    assert!(
        fmt_dir.trim().ends_with("lane-checks-workers-fmt"),
        "{fmt_dir}"
    );
    let shipped = printed(&events, "ship/ship");
    assert!(
        shipped.starts_with("ok|1 file changed (+1 \u{2212}0): docs.md|"),
        "{shipped}"
    );
    assert!(
        shipped.contains("fmt: ok, 1 file changed (+1 \u{2212}1): app.ts"),
        "{shipped}"
    );
    assert_eq!(
        lane_diffs(&events),
        [
            ("docs".to_owned(), vec!["docs.md".to_owned()]),
            ("fmt".to_owned(), vec!["app.ts".to_owned()]),
        ]
    );
    assert!(lane_copies(&project.request).is_empty());
    // Nothing was committed, and the worktree's index is as it was.
    assert_eq!(git(&worktree, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&worktree, &["diff", "--cached", "--name-only"]), "");
}

/// A run in the project's checkout merges its writing lanes' changes into the checkout, leaving
/// its index and branch alone, and the user's uncommitted work in it as it was.
#[test]
fn writing_lanes_merge_into_the_projects_checkout() {
    let project = Project::new(two_writing_lanes);
    fs::write(project.repo.join("notes.txt"), "mine\n").unwrap();
    let mut request = project.request.clone();
    request.use_isolated_worktrees = false;
    let events = run_with(request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    let repo = &project.repo;
    assert_eq!(fs::read_to_string(repo.join("docs.md")).unwrap(), "hello\n");
    assert_eq!(
        fs::read_to_string(repo.join("app.ts")).unwrap(),
        "export { a };\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("notes.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(git(repo, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(repo, &["branch", "--show-current"]), "main");
    assert_eq!(git(repo, &["diff", "--cached", "--name-only"]), "");
    assert!(lane_copies(&request).is_empty());
}

/// Two lanes that change the same line of the same file.
fn conflicting_lanes(marks: &Path) -> Vec<State> {
    let mut send = shell(
        "ship",
        "done",
        &format!(r#"printf '%s' "$STATUS" > '{}/ship'"#, marks.display()),
    );
    send.1["invoke"]["input"]["env"] = json!({"STATUS":"{{ context.checks.status }}"});
    vec![
        parallel(
            "checks",
            "ship",
            "all",
            vec![
                (
                    "one",
                    vec![shell(
                        "one",
                        "done",
                        "printf 'export const a = 1;\\n' > app.ts",
                    )],
                ),
                (
                    "two",
                    vec![shell(
                        "two",
                        "done",
                        "printf 'export const a = 2;\\n' > app.ts",
                    )],
                ),
            ],
        ),
        send,
    ]
}

/// Runs the conflicting lanes to their hold: the report, and the run's worktree.
fn held_at_a_conflict(project: &Project) -> (RunHoldReport, PathBuf) {
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::MergeConflict, "{error:?}");
    let report = held_report(&events);
    let worktree = project.request.runtime_root.join("worktree");
    (report, worktree)
}

/// Goes on with the run `report` holds.
fn resume_from(project: &Project, report: &RunHoldReport) -> Vec<RunnerEvent> {
    let mut request = project.request.clone();
    request.resume = report.resume.clone();
    run_with(request, |_, _| {})
}

/// Lanes whose changes conflict hold the run as a merge conflict at the block's join: the file
/// holds conflict markers naming the lanes, the report names the files and lanes, and the step
/// after the block doesn't run. Resume with the markers still there holds it again; once a person
/// resolves them, Resume goes on after the block, which gives `ok`.
#[test]
fn a_conflict_holds_the_run_until_its_resolved_and_resumed() {
    let project = Project::new(conflicting_lanes);
    let (report, worktree) = held_at_a_conflict(&project);
    assert_eq!(report.state(), RunExecutionState::MergeConflict);
    let conflict = report.merge_conflict.clone().expect("the conflict");
    assert_eq!(conflict.block, "checks/workers");
    assert_eq!(conflict.lines(), "app.ts (one, two)");
    assert_eq!(
        report.hold.cause,
        "the lanes of parallel block 'checks/workers' changed app.ts (one, two) in ways that conflict"
    );
    let app = fs::read_to_string(worktree.join("app.ts")).unwrap();
    assert!(app.contains("<<<<<<< one\n"), "{app}");
    assert!(app.contains(">>>>>>> two\n"), "{app}");
    assert!(!project.marked("ship"));
    let retained = lane_copies(&project.request);
    assert_eq!(retained.len(), 2);

    // Resume with the markers still there holds it again.
    let events = resume_from(&project, &report);
    assert_eq!(finished(&events).0, RunExecutionState::MergeConflict);
    assert!(!project.marked("ship"));
    let report = held_report(&events);
    assert_eq!(lane_copies(&project.request), retained);

    // Once a person resolves them, it goes on.
    fs::write(worktree.join("app.ts"), "export const a = 3;\n").unwrap();
    let events = resume_from(&project, &report);
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(lane_copies(&project.request).is_empty());
    assert_eq!(
        fs::read_to_string(project.marks.join("ship")).unwrap(),
        "ok"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("app.ts")).unwrap(),
        "export const a = 3;\n"
    );
}

/// Keep <lane>'s version puts that lane's version of each file it changed in place of the
/// markers, and Resume goes on after the block.
#[test]
fn keeping_a_lanes_version_resolves_the_conflict() {
    use factory_runner_api::Runner;

    let project = Project::new(conflicting_lanes);
    let (report, worktree) = held_at_a_conflict(&project);
    let conflict = report.merge_conflict.clone().unwrap();
    assert!(LocalRunner.keep_lane_version(&conflict, "nope").is_err());
    assert_eq!(
        LocalRunner.keep_lane_version(&conflict, "two").unwrap(),
        ["app.ts"]
    );
    assert_eq!(
        fs::read_to_string(worktree.join("app.ts")).unwrap(),
        "export const a = 2;\n"
    );
    assert!(conflicts_left(&conflict).is_empty());
    let events = resume_from(&project, &report);
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(project.marked("ship"));
}

fn resolving_lanes(marks: &Path, resolver: State) -> Vec<State> {
    let mut states = conflicting_lanes(marks);
    with_resolution(&mut states[0], resolver, None);
    states
}
/// The run's worktree.
fn worktree_of(project: &Project) -> PathBuf {
    project.request.runtime_root.join("worktree")
}

/// A person resolves the conflict at an approval gate in the conflict handler, which reads it in
/// `conflicts`. Changing the snapshot invalidates the first approval. Once the
/// original is approved, the conflict hold accepts a resolution and resumes
/// after the block without asking at the gate again.
#[test]
fn a_person_resolves_the_conflict_at_a_gate_in_on_merge_conflict() {
    for edit_before_review in [true, false] {
        let project = Project::new(|marks| {
            resolving_lanes(
                marks,
                invoke(
                    "resolve",
                    "verify",
                    "Resolve",
                    "bruk.gate",
                    json!({
                     "prompt":"Resolve {{ steps.merge_checks.files[0] }} ({{ steps.merge_checks.conflicts[0].lanes[0] }}, {{ steps.merge_checks.conflicts[0].lanes[1] }})"
                    }),
                ),
            )
        });
        let worktree = worktree_of(&project);
        let mut asked = None;
        let events = run_with(project.request.clone(), |control, event| {
            if let RunnerEvent::ApprovalRequested {
                gate_id,
                node_path,
                prompt,
                ..
            } = event
            {
                assert_eq!(node_path.to_string(), "checks/resolve/resolve");
                let app = fs::read_to_string(worktree.join("app.ts")).unwrap();
                assert!(app.contains("<<<<<<< one\n"), "{app}");
                if edit_before_review {
                    fs::write(worktree.join("app.ts"), "export const a = 3;\n").unwrap();
                    assert!(!control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
                    assert!(!project.marked("ship"));
                    fs::write(worktree.join("app.ts"), app).unwrap();
                }
                asked = Some(prompt.clone());
                assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
            }
        });
        assert_eq!(asked.as_deref(), Some("Resolve app.ts (one, two)"));
        assert_eq!(finished(&events).0, RunExecutionState::MergeConflict);
        assert!(!project.marked("ship"));
        let report = held_report(&events);
        let conflict = report.merge_conflict.clone().expect("the conflict");
        assert_eq!(conflict.lines(), "app.ts (one, two)");
        assert_eq!(report.before.path.to_string(), "checks/verify/verify");

        fs::write(worktree.join("app.ts"), "export const a = 3;\n").unwrap();
        let events = resume_from(&project, &report);
        assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, RunnerEvent::ApprovalRequested { .. }))
        );
        assert_eq!(
            fs::read_to_string(project.marks.join("ship")).unwrap(),
            "ok"
        );
    }
}

/// A person decides how to resolve the conflict at a gate with choices in the conflict handler,
/// and a branch on their choice resolves it: here, keeping lane `two`'s version. When they choose
/// to resolve it themselves, no case holds, the markers are still there, and the run is held as a
/// merge conflict.
#[test]
fn a_person_decides_at_a_gate_and_a_branch_resolves_the_conflict() {
    for choice in ["two", "myself"] {
        let project = Project::new(|marks| {
            let decide = invoke(
                "decide",
                "verify",
                "Decide",
                "bruk.gate",
                json!({
                "prompt":"Which version of {{ steps.merge_checks.files[0] }}?",
                "choices":[{"id":"one","label":"Keep one"},{"id":"two","label":"Keep two"},{"id":"myself","label":"I'll resolve it"}]
                }),
            );
            let mut states = resolving_lanes(
                marks,
                guarded(
                    decide,
                    json!([
                     {"guard":{"type":"bruk.when","params":{"expr":"event.output.choice == 'one'"}},"target":"keep_one"},
                     {"guard":{"type":"bruk.when","params":{"expr":"event.output.choice == 'two'"}},"target":"keep_two"},
                     {"target":"verify"}
                    ]),
                ),
            );
            for (id, n) in [("keep_one", 1), ("keep_two", 2)] {
                states[0].1["states"][id] = shell(
                    id,
                    "verify",
                    &format!("printf 'export const a = {n};\\n' > app.ts"),
                )
                .1;
            }
            states
        });
        let mut asked = None;
        let events = run_with(project.request.clone(), |control, event| {
            if let RunnerEvent::ApprovalRequested {
                gate_id,
                prompt,
                choices,
                ..
            } = event
            {
                asked = Some(prompt.clone());
                assert_eq!(choices.len(), 3);
                assert!(control.resolve_gate(
                    gate_id,
                    GateDecision::Choice {
                        id: choice.to_owned(),
                        note: None,
                    }
                ));
            }
        });
        assert_eq!(asked.as_deref(), Some("Which version of app.ts?"));
        if choice == "myself" {
            assert_eq!(finished(&events).0, RunExecutionState::MergeConflict);
            assert!(!project.marked("ship"));
            continue;
        }
        assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
        assert_eq!(
            ended(&events, "checks/keep_two/keep_two"),
            Some(RunStepStatus::Done)
        );
        assert_eq!(
            fs::read_to_string(worktree_of(&project).join("app.ts")).unwrap(),
            "export const a = 2;\n"
        );
        assert_eq!(
            fs::read_to_string(project.marks.join("ship")).unwrap(),
            "ok"
        );
    }
}

/// A shell step in the conflict handler resolves the conflict, reading the files in
/// `conflicts.files`.
#[test]
fn a_shell_step_resolves_the_files_in_conflicts_files() {
    let project = Project::new(|marks| {
        let mut resolver = shell(
            "resolve",
            "verify",
            r#"printf "export const a = 3;\n" > "$FILE""#,
        );
        resolver.1["invoke"]["input"]["env"] = json!({"FILE":"{{ steps.merge_checks.files[0] }}"});
        resolving_lanes(marks, resolver)
    });
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert_eq!(
        fs::read_to_string(worktree_of(&project).join("app.ts")).unwrap(),
        "export const a = 3;\n"
    );
    assert_eq!(
        fs::read_to_string(project.marks.join("ship")).unwrap(),
        "ok"
    );
}

/// An unhandled conflict-resolution error fails the run,
/// saying what conflicted and what failed; the step after the block doesn't run.
#[test]
fn a_failing_on_merge_conflict_step_fails_the_run() {
    let project = Project::new(|marks| {
        let resolver = guarded(
            shell("resolve", "verify", "exit 4"),
            json!([
             {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"verify"},
             {"target":"failure"}
            ]),
        );
        let mut states = resolving_lanes(marks, resolver);
        states[0].1["states"]["failure"]["invoke"]["input"]["message"] = json!(
            "Resolving the conflict in checks exited with status {{ steps.resolve.exit_code ?? -1 }}"
        );
        states
    });
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("Resolving the conflict in checks exited with status 4"),
        "{error}"
    );
    assert_eq!(
        ended(&events, "checks/resolve/resolve"),
        Some(RunStepStatus::Done)
    );
    assert!(!project.marked("ship"));
}

/// Two lanes that each change `app.ts` their own way and a third that fails, under `join: pick`
/// (BRUK-178), with `pick` as the block's `pick:` steps (YAML lines, indented under it), and `ship`
/// after it, which marks what the block gave and the files it finds.
fn picking_lanes(marks: &Path, picker: State) -> Vec<State> {
    let mut send = shell(
        "ship",
        "done",
        &format!(
            r#"printf '%s|%s' "$STATUS" "$PICKED" > '{}/ship'"#,
            marks.display()
        ),
    );
    send.1["invoke"]["input"]["env"] =
        json!({"STATUS":"{{ context.attempts.status }}","PICKED":"{{ context.attempts.picked }}"});
    let mut block = parallel(
        "attempts",
        "ship",
        "pick",
        vec![
            (
                "one",
                vec![checked(shell(
                    "one",
                    "done",
                    "printf 'export const a = 1;\\n' > app.ts; echo one > one.txt",
                ))],
            ),
            (
                "two",
                vec![checked(shell(
                    "two",
                    "done",
                    "printf 'export const a = 2;\\n' > app.ts",
                ))],
            ),
            (
                "broken",
                vec![checked(shell(
                    "broken",
                    "done",
                    "echo broken > broken.txt; exit 1",
                ))],
            ),
        ],
    );
    block.1["states"]["failure"]["invoke"]["input"]["message"] =
        json!("Could not select a successful lane in attempts");
    with_pick(&mut block, picker);
    vec![block, send]
}

/// A person picks between the lanes that succeeded at a gate written `choices: lanes` (BRUK-178),
/// which offers each with the files it changed; the lane that failed isn't offered. Nothing comes
/// into the run's worktree until they pick, and then only the picked lane's changes do, though the
/// other lane changed the same file. The step after the block reads what was picked.
#[test]
fn a_person_picks_a_lane_and_only_its_changes_come_in() {
    let project = Project::new(|marks| {
        picking_lanes(
            marks,
            invoke(
                "choose",
                "merge",
                "Choose",
                "bruk.gate",
                json!({
                "prompt":"Which?","choices":"lanes","lanes":"{{ context.attempts.lanes }}"
                }),
            ),
        )
    });
    let worktree = worktree_of(&project);
    let mut offered = Vec::new();
    let mut asked = String::new();
    let events = run_with(project.request.clone(), |control, event| {
        if let RunnerEvent::ApprovalRequested {
            gate_id,
            node_path,
            prompt,
            choices,
            ..
        } = event
        {
            assert_eq!(node_path.to_string(), "attempts/choose/choose");
            assert_eq!(
                fs::read_to_string(worktree.join("app.ts")).unwrap(),
                "export {};\n"
            );
            assert!(!worktree.join("one.txt").exists());
            offered = choices.clone();
            asked = prompt.clone();
            assert!(control.resolve_gate(
                gate_id,
                GateDecision::Choice {
                    id: "one".to_owned(),
                    note: None,
                },
            ));
        }
    });
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(
        asked.contains("Which?") && !asked.contains("broken"),
        "{asked}"
    );
    // Each choice as `<id> (<label>): <path> +<added> -<removed>, …`.
    let offered: Vec<String> = offered
        .iter()
        .map(|choice| {
            assert!(choice.files.iter().all(|file| file.lines.is_empty()));
            let files: Vec<String> = choice
                .files
                .iter()
                .map(|file| format!("{} +{} -{}", file.path, file.additions, file.deletions))
                .collect();
            format!("{} ({}): {}", choice.id, choice.label, files.join(", "))
        })
        .collect();
    assert_eq!(
        offered,
        [
            "one (Keep one): app.ts +1 -1, one.txt +1 -0",
            "two (Keep two): app.ts +1 -1",
        ]
    );
    assert_eq!(
        fs::read_to_string(worktree.join("app.ts")).unwrap(),
        "export const a = 1;\n"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("one.txt")).unwrap(),
        "one\n"
    );
    assert!(!worktree.join("broken.txt").exists());
    assert_eq!(
        fs::read_to_string(project.marks.join("ship")).unwrap(),
        "ok|one"
    );
    assert!(lane_copies(&project.request).is_empty());
    // Nothing was committed, and the worktree's index is as it was.
    assert_eq!(git(&worktree, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(git(&worktree, &["diff", "--cached", "--name-only"]), "");
}

/// A shell step can pick too, by what it prints (BRUK-178). One that names no lane that succeeded
/// fails the run, and no lane's changes come in.
#[test]
fn a_step_that_names_no_lane_that_succeeded_fails_the_run() {
    for named in ["two", "broken"] {
        let project = Project::new(|marks| {
            picking_lanes(
                marks,
                read_only("judge", "merge", &format!("echo ' {named} '")),
            )
        });
        let worktree = worktree_of(&project);
        let events = run_with(project.request.clone(), |_, _| {});
        let (status, error) = finished(&events);
        if named == "two" {
            assert_eq!((status, error), (RunExecutionState::Succeeded, None));
            assert_eq!(
                fs::read_to_string(worktree.join("app.ts")).unwrap(),
                "export const a = 2;\n"
            );
            assert!(!worktree.join("one.txt").exists());
            assert_eq!(
                fs::read_to_string(project.marks.join("ship")).unwrap(),
                "ok|two"
            );
            continue;
        }
        assert_eq!(status, RunExecutionState::Failed);
        let error = error.unwrap();
        assert!(
            error.contains("Could not select a successful lane in attempts"),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(worktree.join("app.ts")).unwrap(),
            "export {};\n"
        );
        assert!(!project.marked("ship"));
    }
}

/// The slow lane publishes its changes and starts another step before the fast lane finishes.
fn writing_mirrors(marks: &Path, policy: &str, fast_command: &str) -> Vec<State> {
    let marks = marks.display();
    let mut send = shell(
        "ship",
        "done",
        &format!(r#"ls > '{marks}/ship' && printf '%s|%s' "$CHANGES" "$DIFF""#),
    );
    send.1["invoke"]["input"]["env"] = json!({
    "CHANGES":"{{ context.mirrors.lanes[0].changes.summary ?? 'no files changed' }}",
    "DIFF":"{{ context.mirrors.lanes[0].changes.diff ?? '' }}"
    });
    vec![
        parallel(
            "mirrors",
            "ship",
            policy,
            vec![
                (
                    "slow",
                    vec![
                        shell("slow", "wait", "echo slow > slow.txt"),
                        shell(
                            "wait",
                            "done",
                            &format!("touch '{marks}/waiting'; exec sleep 60"),
                        ),
                    ],
                ),
                (
                    "fast",
                    vec![checked(shell(
                        "fast",
                        "done",
                        &format!(
                            "until [ -f '{marks}/waiting' ]; do sleep 0.05; done; {fast_command}"
                        ),
                    ))],
                ),
            ],
        ),
        send,
    ]
}

fn assert_stopped_mirror_diff(events: &[RunnerEvent]) {
    assert_eq!(
        ended(events, "mirrors/workers/slow/wait/wait"),
        Some(RunStepStatus::Stopped)
    );
    assert_eq!(
        lane_diffs(events),
        [
            ("fast".to_owned(), vec!["fast.txt".to_owned()]),
            ("slow".to_owned(), Vec::new()),
        ]
    );
}

/// Under `join: first`, only the winner's changes come in and the stopped lane reports no changes.
#[test]
fn under_first_only_the_winners_changes_come_in() {
    let project = Project::new(|marks| writing_mirrors(marks, "first", "echo fast > fast.txt"));
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    let listed = fs::read_to_string(project.marks.join("ship")).unwrap();
    assert!(listed.contains("fast.txt"), "{listed}");
    assert!(!listed.contains("slow.txt"), "{listed}");
    assert_eq!(printed(&events, "ship/ship"), "no files changed|");
    assert_stopped_mirror_diff(&events);
    assert!(lane_copies(&project.request).is_empty());
}

#[test]
fn a_writing_lane_stopped_by_a_failure_reports_no_changes() {
    let project =
        Project::new(|marks| writing_mirrors(marks, "cancel", "echo fast > fast.txt; exit 1"));
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events).0, RunExecutionState::Failed);
    assert_eq!(
        ended(&events, "mirrors/workers/fast/fast/fast"),
        Some(RunStepStatus::Done)
    );
    assert_stopped_mirror_diff(&events);
}

/// A block that fails brings no lane's changes in, and its lanes' copies stay until the run ends:
/// then they go, unless failed runs keep them (Keep failed git worktrees).
#[test]
fn a_failed_block_brings_nothing_in_and_its_copies_stay_as_asked() {
    let yaml = |_: &Path| {
        let mut block = parallel(
            "checks",
            "done",
            "all",
            vec![
                (
                    "good",
                    vec![checked(shell("good", "done", "echo good > good.txt"))],
                ),
                (
                    "bad",
                    vec![checked(shell(
                        "bad",
                        "done",
                        "sleep 0.2; echo bad > bad.txt; exit 1",
                    ))],
                ),
            ],
        );
        block.1["states"]["failure"]["invoke"]["input"]["message"] =
            json!("lane '{{ context.checks.lanes[1].id }}' of parallel block 'Checks' failed");
        vec![block]
    };
    for keep in [false, true] {
        let project = Project::new(yaml);
        let mut request = project.request.clone();
        request.keep_failed_lane_copies = keep;
        let events = run_with(request.clone(), |_, _| {});
        let (status, error) = finished(&events);
        assert_eq!(status, RunExecutionState::Failed);
        assert!(
            error
                .unwrap()
                .contains("lane 'bad' of parallel block 'Checks' failed"),
            "keep={keep}"
        );
        let worktree = request.runtime_root.join("worktree");
        assert!(!worktree.join("good.txt").exists() && !worktree.join("bad.txt").exists());
        if keep {
            assert_eq!(
                lane_copies(&request),
                ["lane-checks-workers-bad", "lane-checks-workers-good"]
            );
            let kept = request.runtime_root.join("lane-checks-workers-good");
            assert_eq!(fs::read_to_string(kept.join("good.txt")).unwrap(), "good\n");
        } else {
            assert!(lane_copies(&request).is_empty(), "keep={keep}");
        }
    }
}

/// A run outside git fails at a block with writing lanes, before any of its steps start, saying
/// why; the steps before it run.
#[test]
fn without_git_a_block_with_writing_lanes_fails_before_it_starts() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        vec![
            shell("build", "checks", &format!("touch '{marks}/build'")),
            parallel(
                "checks",
                "done",
                "all",
                vec![(
                    "lint",
                    vec![shell("lint", "done", &format!("touch '{marks}/lint'"))],
                )],
            ),
        ]
    });
    let plain = project.marks.parent().unwrap().join("plain");
    fs::create_dir_all(&plain).unwrap();
    let mut request = project.request.clone();
    request.project_root = plain;
    request.use_isolated_worktrees = false;
    let events = run_with(request, |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("Parallel state 'checks/workers' has lanes that change files"),
        "{error}"
    );
    assert!(error.contains("isn't in a git repository"), "{error}");
    assert!(project.marked("build") && !project.marked("lint"));
}

/// An approval gate waiting for a person takes no slot: with one step at once, the other lane's
/// step runs while it waits, and the run goes on once it's approved.
#[test]
fn a_gate_waiting_for_a_person_takes_no_slot() {
    let project = Project::new(|marks| {
        vec![
            parallel(
                "checks",
                "ship",
                "all",
                vec![
                    ("review", vec![gate("review", "done")]),
                    (
                        "lint",
                        vec![read_only(
                            "lint",
                            "done",
                            &format!("touch '{}/lint'", marks.display()),
                        )],
                    ),
                ],
            ),
            ship(marks),
        ]
    });
    let mut request = project.request.clone();
    request.parallel_steps = 1;
    let mut gate = None;
    let mut lint_done = false;
    let mut answered = false;
    let events = run_with(request, |control, event| {
        match event {
            RunnerEvent::ApprovalRequested { gate_id, .. } => gate = Some(gate_id.clone()),
            RunnerEvent::StepFinished { node_path, .. }
                if node_path.to_string() == "checks/workers/lint/lint/lint" =>
            {
                lint_done = true;
            }
            _ => {}
        }
        if lint_done
            && !answered
            && let Some(gate) = &gate
        {
            answered = control.resolve_gate(gate, GateDecision::Approve { note: None });
        }
    });
    assert!(answered);
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(project.marked("lint") && project.marked("ship"));
}

/// A step that moves the checkout holds the run as Frozen, and a gate waiting beside it is held at
/// once, as a position. An answer given while the run is held is kept: at Resume the gate takes
/// it without asking, and the run goes on.
#[test]
fn a_gate_held_beside_a_step_takes_the_answer_given_while_held_at_resume() {
    let project = Project::new(|marks| {
        vec![
            parallel(
                "checks",
                "ship",
                "all",
                vec![
                    ("review", vec![gate("review", "done")]),
                    (
                        "lint",
                        vec![read_only(
                            "lint",
                            "done",
                            &format!(
                                "sleep 0.3; if [ ! -f '{0}/moved' ]; then touch '{0}/moved'; git checkout -q -b moved; fi",
                                marks.display()
                            ),
                        )],
                    ),
                ],
            ),
            ship(marks),
        ]
    });
    let mut gate = None;
    let events = run_with(project.request.clone(), |_, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            gate = Some(gate_id.clone());
        }
    });
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Frozen, "{error:?}");
    let gate = gate.expect("the gate asked");
    let mut resume: RunResume = events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunHeld { report } => report.resume.clone(),
            _ => None,
        })
        .expect("the held run can go on");
    assert!(
        saved(&project.request)
            .pending()
            .iter()
            .any(|w| w.gate_id().as_ref() == Some(&gate))
    );
    assert!(!project.marked("ship"));

    crate::chart::save_answer(&project.request, &gate, &GateAnswer::Approve { note: None });
    resume
        .gate_answers
        .insert(gate.clone(), GateAnswer::Approve { note: None });
    let mut request = project.request.clone();
    request.resume = Some(resume);
    let events = run_with(request, |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::ApprovalRequested { .. })),
        "the gate took the kept answer without asking"
    );
    assert!(project.marked("ship"));
}

#[test]
fn a_failure_during_a_hold_cancels_the_held_lane_and_gate_on_resume() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        let mut block = parallel(
            "checks",
            "after",
            "cancel",
            vec![
                ("review", vec![gate("gate", "done")]),
                (
                    "broken",
                    vec![checked(shell(
                        "fail",
                        "done",
                        &format!("while [ ! -f '{marks}/release' ]; do sleep 0.02; done; exit 1"),
                    ))],
                ),
                (
                    "held",
                    vec![
                        read_only("move", "write", "git checkout -q -b moved"),
                        shell("write", "done", "touch never"),
                    ],
                ),
            ],
        );
        block.1["states"]["failure"] = shell(
            "handle",
            "finished",
            &format!("echo handled >> '{marks}/handled'"),
        )
        .1;
        vec![
            block,
            shell("after", "done", &format!("echo after >> '{marks}/after'")),
        ]
    });
    let release = project.marks.join("release");
    let mut view = WorkflowRunViewData::starting("repo", "Wf", 1);
    let events = run_with(project.request.clone(), |control, event| {
        apply_runner_event_to_view_data(&mut view, event);
        crate::tests::release_during_hold(control, event, "fail", &release);
    });
    assert_eq!(finished(&events), (RunExecutionState::Frozen, None));
    assert!(!project.marked("handled"));
    let mut resume = held_report(&events).resume.unwrap();
    let chart = saved(&project.request);
    assert!(chart.pending().iter().any(|w| w.invoke_id == "move"));
    assert!(
        resume
            .lane_copies
            .iter()
            .any(|dir| dir.ends_with("lane-checks-workers-held"))
    );
    let gate = chart
        .pending()
        .iter()
        .find(|w| w.invoke_id == "gate")
        .unwrap();
    let gate_index = view
        .steps
        .iter()
        .position(|step| step.node_path == gate.id.path)
        .unwrap();
    assert_eq!(view.steps[gate_index].status, RunStepStatus::NeedsApproval);
    let gate_id = gate.gate_id().unwrap();
    crate::chart::save_answer(
        &project.request,
        &gate_id,
        &GateAnswer::Approve { note: None },
    );
    resume
        .gate_answers
        .insert(gate_id.clone(), GateAnswer::Approve { note: None });
    let mut request = project.request.clone();
    request.resume = Some(resume);
    let events = run_with(request, |control, event| {
        apply_runner_event_to_view_data(&mut view, event);
        if matches!(event, RunnerEvent::RunFinished { .. }) {
            assert!(!control.kept_gate_answers().contains_key(&gate_id));
        }
    });
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert_eq!(
        ended(&events, "checks/workers/held/move/move"),
        Some(RunStepStatus::Stopped)
    );
    assert_eq!(view.steps[gate_index].status, RunStepStatus::Stopped);
    assert!(view.steps[gate_index].next_callout.is_none());
    assert_eq!(
        fs::read_to_string(project.marks.join("handled")).unwrap(),
        "handled\n"
    );
    assert_eq!(
        fs::read_to_string(project.marks.join("after")).unwrap(),
        "after\n"
    );
}

#[test]
fn a_siblings_result_is_buffered_until_resume_before_a_reset_and_retry() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        let check = counted(guarded(
            shell(
                "check",
                "done",
                &format!(
                    "if [ -f '{marks}/retried' ]; then grep -q export app.ts; exit $?; fi; while [ ! -f '{marks}/release' ]; do sleep 0.02; done; touch '{marks}/retried'; echo dirty > app.ts; exit 1"
                ),
            ),
            json!([
             {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"done"},
             {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"reset"},
             {"target":"failed"}
            ]),
        ));
        vec![parallel(
            "checks",
            "done",
            "all",
            vec![
                (
                    "poll",
                    vec![
                        check,
                        invoke("reset", "sleep", "Discard edits", "bruk.reset", json!({})),
                        ("sleep".into(), json!({"after":{"20ms":{"target":"check"}}})),
                    ],
                ),
                (
                    "held",
                    vec![read_only(
                        "move",
                        "done",
                        &format!(
                            "if [ ! -f '{marks}/moved' ]; then touch '{marks}/moved'; git checkout -q -b moved; fi"
                        ),
                    )],
                ),
            ],
        )]
    });
    let release = project.marks.join("release");
    let mut request = project.request.clone();

    let events = run_with(request.clone(), |control, event| {
        crate::tests::release_during_hold(control, event, "check", &release);
    });
    assert_eq!(finished(&events), (RunExecutionState::Frozen, None));
    let resume = held_report(&events).resume.unwrap();
    let journal = crate::chart::standalone_journal(&request).unwrap();
    let buffered = &journal.checkpoint().host().buffered;
    assert_eq!(buffered.len(), 1);
    assert_eq!(buffered[0].1.as_ref().unwrap()["exit_code"], 1);
    let chart = saved(&request);
    assert_eq!(chart.context()["context"]["attempt"], 1);
    assert_eq!(chart.next_deadline(), None);
    let file = resume
        .lane_copies
        .iter()
        .find(|dir| dir.ends_with("lane-checks-workers-poll"))
        .unwrap()
        .join("app.ts");
    assert_eq!(fs::read_to_string(file).unwrap(), "dirty\n");
    request.resume = Some(resume);
    let events = run_with(request, |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert_eq!(
        fs::read_to_string(worktree_of(&project).join("app.ts")).unwrap(),
        "export {};\n"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e,RunnerEvent::StepStarted{step_id,..} if step_id=="check"))
            .count(),
        1
    );
}

#[test]
fn a_missing_or_linked_run_root_cannot_create_locks_or_resume_another_workspace() {
    use factory_workflow_runtime::checkpoint::HostState;

    let mut project = Project::new(|_| Vec::new());
    let req = &mut project.request;
    let root = std::mem::take(&mut req.runtime_root);
    assert!(crate::recovery::worker_lease(req).is_err());
    req.runtime_root = root.join("../marks");
    assert!(crate::recovery::worker_lease(req).is_err());
    assert!(!root.exists());
    req.runtime_root = root.clone();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&project.marks, &root).unwrap();
        assert!(crate::recovery::worker_lease(req).is_err());
        assert!(!project.marks.join(".worker.lock").exists());
        fs::remove_file(&root).unwrap();
    }
    let mut saved = HostState {
        is_isolated_worktree: true,
        working_dir: project.marks.clone(),
        ..HostState::default()
    };
    assert!(req.validate_workspace(&saved).is_err());
    saved.working_dir = root.join(RUN_WORKTREE_DIR);
    fs::create_dir_all(&saved.working_dir).unwrap();
    req.validate_workspace(&saved).unwrap();
    assert!(!factory_runner_api::is_run_lane(
        &root,
        &project.marks.join("lane-1")
    ));
    assert!(factory_runner_api::is_run_lane(&root, &root.join("lane-1")));
}

#[test]
fn a_queued_approval_cannot_authorize_files_changed_during_a_pause() {
    let project = Project::new(|marks| {
        vec![
            invoke(
                "review",
                "ship",
                "Review",
                "bruk.gate",
                json!({"prompt":"Ship?"}),
            ),
            ship(marks),
        ]
    });
    let mut gate = None;
    let events = run_with(project.request.clone(), |c, e| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = e {
            gate = Some(gate_id.clone());
            c.pause();
        }
    });
    assert_eq!(finished(&events).0, RunExecutionState::Paused);
    let id = gate.unwrap();
    let answer = GateAnswer::Approve { note: None };
    crate::chart::save_answer(&project.request, &id, &answer);
    let mut req = project.request.clone();
    let journal = crate::chart::standalone_journal(&req).unwrap();
    req.resume = Some(crate::chart::resume_info(journal.checkpoint().host()));
    assert_eq!(
        req.resume.as_ref().unwrap().gate_answers.get(&id),
        Some(&answer)
    );
    fs::write(
        worktree_of(&project).join("app.ts"),
        "changed after approval",
    )
    .unwrap();
    let events = run_with(req, |_, _| {});
    assert_eq!(finished(&events).0, RunExecutionState::Failed);
    assert!(!project.marked("ship"));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RunnerEvent::ApprovalRequested { .. }))
    );
}

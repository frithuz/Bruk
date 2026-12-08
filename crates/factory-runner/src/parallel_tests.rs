//! Parallel blocks through the runner (BRUK-175), end to end: shell steps and approval gates in a
//! real git checkout, their lanes running at once.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::{Duration, Instant},
};

use factory_workflows::definitions::{BRUK_CONFIG_DIR, BrukCatalog};
use factory_workflows::run_hold::{GateAnswer, RunResume};
use factory_workflows::workflow_run::{RunExecutionState, RunStepStatus, WorkflowRunViewData};

use super::*;
use crate::tests::tool_only_request;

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
    fn new(yaml: impl Fn(&Path) -> String) -> Self {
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
        let defs = temp.path().join("defs");
        let workflows = defs.join(BRUK_CONFIG_DIR).join("workflows");
        fs::create_dir_all(&workflows).unwrap();
        fs::write(workflows.join("wf.yaml"), yaml(&marks)).unwrap();
        let catalog = BrukCatalog::load_for_project(&defs);
        let workflow = catalog
            .resolve_workflow("wf")
            .cloned()
            .unwrap_or_else(|| panic!("the workflow loads: {:?}", catalog.load_diagnostics));
        let runtime = temp.path().join("rt");
        let mut request = tool_only_request(&repo, Vec::new(), runtime);
        request.workflow = workflow;
        request.catalog = catalog;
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
fn meets(marks: &Path, name: &str, other: &str) -> String {
    let marks = marks.display();
    format!(
        "{{ kind: shell_command, id: {name}, name: {name}, writes: false, command: \"touch '{marks}/{name}.started'; i=0; while [ ! -f '{marks}/{other}.started' ]; do i=$((i+1)); [ $i -gt 200 ] && exit 9; sleep 0.05; done; echo {name} met {other}\" }}"
    )
}

/// The lanes \`lint\` and \`test\` run at once: each waits for the other to start. Once both are
/// done, the step after the block reads what the block gives.
#[test]
fn lanes_run_at_once_and_the_step_after_the_block_reads_what_it_gives() {
    let project = Project::new(|marks| {
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: lint
        steps:
          - {}
      - id: test
        steps:
          - {}
  - kind: shell_command
    id: ship
    name: Ship
    command: printf '%s|%s' \"$STATUS\" \"$LANES\"
    env:
      STATUS: \"{{{{ steps.checks.lanes.lint.status }}}}\"
      LANES: \"{{{{ steps.checks.lanes }}}}\"
",
            meets(marks, "lint", "unit"),
            meets(marks, "unit", "lint"),
        )
    });
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert_eq!(
        ended(&events, "checks/lint/lint"),
        Some(RunStepStatus::Done)
    );
    assert_eq!(
        ended(&events, "checks/test/unit"),
        Some(RunStepStatus::Done)
    );
    let shipped = printed(&events, "ship");
    assert!(shipped.starts_with("ok|"), "{shipped}");
    assert!(shipped.contains("lint: ok, no files changed"), "{shipped}");
    assert!(shipped.contains("  unit met lint"), "{shipped}");
}

/// With \`max_parallel_steps\` at 1, the lanes' steps wait for the slot and start in lane order.
#[test]
fn with_one_step_at_once_the_lanes_steps_take_turns_in_lane_order() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: first
        steps:
          - {{ kind: shell_command, id: a, name: A, writes: false, command: \"sleep 0.3; [ ! -f '{marks}/b' ] && touch '{marks}/a'\" }}
      - id: second
        steps:
          - {{ kind: shell_command, id: b, name: B, writes: false, command: \"[ -f '{marks}/a' ] && touch '{marks}/b'\" }}
"
        )
    });
    let mut request = project.request.clone();
    request.parallel_steps = 1;
    let events = run_with(request, |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(project.marked("a") && project.marked("b"));
}

fn failing_block(settings: &str, marks: &Path) -> String {
    let marks = marks.display();
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
{settings}
    lanes:
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, writes: false, command: \"echo 2 problems; exit 3\" }}
      - id: test
        steps:
          - {{ kind: shell_command, id: unit, name: Unit, writes: false, command: \"sleep 1.5; touch '{marks}/unit'\" }}
  - {{ kind: shell_command, id: ship, name: Ship, command: \"touch '{marks}/ship'\" }}
"
    )
}

/// Under \`join: all\`, a lane that fails stops the others at once and fails the run with its
/// reason.
#[test]
fn a_failing_lane_stops_the_others_and_fails_the_run() {
    let project = Project::new(|marks| failing_block("    join: all", marks));
    let started = Instant::now();
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("lane 'lint' of parallel block 'Checks' failed"),
        "{error}"
    );
    assert_eq!(
        ended(&events, "checks/test/unit"),
        Some(RunStepStatus::Stopped)
    );
    assert!(started.elapsed() < Duration::from_millis(1400));
    assert!(!project.marked("unit") && !project.marked("ship"));
}

/// With \`on_lane_failure: wait\`, the other lanes finish before the block fails.
#[test]
fn with_wait_the_other_lanes_finish_before_the_block_fails() {
    let project =
        Project::new(|marks| failing_block("    join: all\n    on_lane_failure: wait", marks));
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    assert!(
        error
            .unwrap()
            .contains("lane 'lint' of parallel block 'Checks' failed")
    );
    assert_eq!(
        ended(&events, "checks/test/unit"),
        Some(RunStepStatus::Done)
    );
    assert!(project.marked("unit") && !project.marked("ship"));
}

/// Under \`join: first\`, the first lane to succeed wins: the others stop, and the run goes on.
#[test]
fn under_first_the_first_lane_to_succeed_wins() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: mirrors
    name: Mirrors
    join: first
    lanes:
      - id: slow
        steps:
          - {{ kind: shell_command, id: slow, name: Slow, writes: false, command: \"sleep 5; touch '{marks}/slow'\" }}
      - id: broken
        steps:
          - {{ kind: shell_command, id: broken, name: Broken, writes: false, command: \"exit 1\" }}
      - id: fast
        steps:
          - {{ kind: shell_command, id: fast, name: Fast, writes: false, command: \"sleep 0.2; echo fast\" }}
  - {{ kind: shell_command, id: ship, name: Ship, command: \"touch '{marks}/ship'\" }}
"
        )
    });
    let started = Instant::now();
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(
        ended(&events, "mirrors/slow/slow"),
        Some(RunStepStatus::Stopped)
    );
    assert_eq!(
        ended(&events, "mirrors/fast/fast"),
        Some(RunStepStatus::Done)
    );
    assert!(project.marked("ship") && !project.marked("slow"));
}

/// A shell step that says \`writes: false\` and changes a file fails, and the file is put back.
#[test]
fn a_read_only_step_that_changes_a_file_fails_and_the_file_is_put_back() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, writes: false, command: \"echo changed >> app.ts\" }}
      - id: test
        steps:
          - {{ kind: shell_command, id: unit, name: Unit, writes: false, command: \"true\" }}
  - {{ kind: shell_command, id: ship, name: Ship, command: \"touch '{marks}/ship'\" }}
"
        )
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
    let root = request.runtime_root.as_ref().unwrap();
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
fn two_writing_lanes(marks: &Path) -> String {
    let marks = marks.display();
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: docs
        steps:
          - {{ kind: shell_command, id: docs, name: Docs, command: \"pwd > '{marks}/docs.pwd'; printf 'hello\\\\n' > docs.md\" }}
      - id: fmt
        steps:
          - {{ kind: shell_command, id: fmt, name: Fmt, command: \"pwd > '{marks}/fmt.pwd'; printf 'export {{ a }};\\\\n' > app.ts\" }}
  - kind: shell_command
    id: ship
    name: Ship
    command: printf '%s|%s|%s' \"$STATUS\" \"$CHANGES\" \"$LANES\"
    env:
      STATUS: \"{{{{ steps.checks.status }}}}\"
      CHANGES: \"{{{{ steps.checks.lanes.docs.changes }}}}\"
      LANES: \"{{{{ steps.checks.lanes }}}}\"
"
    )
}

/// Two writing lanes each work in a copy of their own, and what each changed comes into the
/// run's worktree at the join: the step after the block finds both, and reads what each changed.
/// The Diff tab shows each lane's changes, and the kept lanes' copies are gone.
#[test]
fn two_writing_lanes_merge_into_the_runs_worktree() {
    let project = Project::new(two_writing_lanes);
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    let worktree = project
        .request
        .runtime_root
        .clone()
        .unwrap()
        .join("worktree");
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
    assert!(docs_dir.trim().ends_with("lane-checks-docs"), "{docs_dir}");
    assert!(fmt_dir.trim().ends_with("lane-checks-fmt"), "{fmt_dir}");
    let shipped = printed(&events, "ship");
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
fn conflicting_lanes(marks: &Path) -> String {
    let marks = marks.display();
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: one
        steps:
          - {{ kind: shell_command, id: one, name: One, command: \"printf 'export const a = 1;\\\\n' > app.ts\" }}
      - id: two
        steps:
          - {{ kind: shell_command, id: two, name: Two, command: \"printf 'export const a = 2;\\\\n' > app.ts\" }}
  - kind: shell_command
    id: ship
    name: Ship
    command: \"printf '%s' \\\"$STATUS\\\" > '{marks}/ship'\"
    env:
      STATUS: \"{{{{ steps.checks.status }}}}\"
"
    )
}

/// Runs the conflicting lanes to their hold: the report, and the run's worktree.
fn held_at_a_conflict(project: &Project) -> (RunHoldReport, PathBuf) {
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::MergeConflict, "{error:?}");
    let report = held_report(&events);
    let worktree = project
        .request
        .runtime_root
        .clone()
        .unwrap()
        .join("worktree");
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
    assert_eq!(conflict.block, "Checks");
    assert_eq!(conflict.lines(), "app.ts (one, two)");
    assert_eq!(
        report.hold.cause,
        "the lanes of parallel block 'Checks' changed app.ts (one, two) in ways that conflict"
    );
    let app = fs::read_to_string(worktree.join("app.ts")).unwrap();
    assert!(app.contains("<<<<<<< one\n"), "{app}");
    assert!(app.contains(">>>>>>> two\n"), "{app}");
    assert!(!project.marked("ship"));
    assert!(lane_copies(&project.request).is_empty());

    // Resume with the markers still there holds it again.
    let events = resume_from(&project, &report);
    assert_eq!(finished(&events).0, RunExecutionState::MergeConflict);
    assert!(!project.marked("ship"));
    let report = held_report(&events);

    // Once a person resolves them, it goes on.
    fs::write(worktree.join("app.ts"), "export const a = 3;\n").unwrap();
    let events = resume_from(&project, &report);
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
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
    let project = Project::new(conflicting_lanes);
    let (report, worktree) = held_at_a_conflict(&project);
    let conflict = report.merge_conflict.clone().unwrap();
    assert!(keep_lane_version(&conflict, "nope").is_err());
    assert_eq!(keep_lane_version(&conflict, "two").unwrap(), ["app.ts"]);
    assert_eq!(
        fs::read_to_string(worktree.join("app.ts")).unwrap(),
        "export const a = 2;\n"
    );
    assert!(conflicts_left(&conflict).is_empty());
    let events = resume_from(&project, &report);
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(project.marked("ship"));
}

/// [`conflicting_lanes`] with `handler` as the block's `on_merge_conflict:` steps (BRUK-177): YAML
/// lines, indented under it.
fn resolving_lanes(marks: &Path, handler: &str) -> String {
    conflicting_lanes(marks).replacen(
        "    lanes:\n",
        &format!("    on_merge_conflict:\n{handler}    lanes:\n"),
        1,
    )
}

/// The run's worktree.
fn worktree_of(project: &Project) -> PathBuf {
    project
        .request
        .runtime_root
        .clone()
        .unwrap()
        .join("worktree")
}

/// A person resolves the conflict at an approval gate in `on_merge_conflict:`, which reads it in
/// `conflicts`: once they approve, the run goes on after the block, which gives `ok`. Approved with
/// the markers still there, the run is held as a merge conflict at the block, and goes on once
/// they're resolved and it's resumed, without asking at the gate again.
#[test]
fn a_person_resolves_the_conflict_at_a_gate_in_on_merge_conflict() {
    for resolve in [true, false] {
        let project = Project::new(|marks| {
            resolving_lanes(
                marks,
                r#"      - { kind: approval_gate, id: resolve, name: Resolve, prompt: "Resolve {{ steps.checks.conflicts }}" }
"#,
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
                assert_eq!(node_path.to_string(), "checks/resolve");
                let app = fs::read_to_string(worktree.join("app.ts")).unwrap();
                assert!(app.contains("<<<<<<< one\n"), "{app}");
                if resolve {
                    fs::write(worktree.join("app.ts"), "export const a = 3;\n").unwrap();
                }
                asked = Some(prompt.clone());
                assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
            }
        });
        assert_eq!(asked.as_deref(), Some("Resolve app.ts (one, two)"));
        if resolve {
            assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
            assert_eq!(
                fs::read_to_string(project.marks.join("ship")).unwrap(),
                "ok"
            );
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, RunnerEvent::RunHeld { .. }))
            );
            continue;
        }
        assert_eq!(finished(&events).0, RunExecutionState::MergeConflict);
        assert!(!project.marked("ship"));
        let report = held_report(&events);
        let conflict = report.merge_conflict.clone().expect("the conflict");
        assert_eq!(conflict.lines(), "app.ts (one, two)");
        assert_eq!(report.before.path.to_string(), "checks");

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

/// A person decides how to resolve the conflict at a gate with choices in `on_merge_conflict:`,
/// and a branch on their choice resolves it: here, keeping lane `two`'s version. When they choose
/// to resolve it themselves, no case holds, the markers are still there, and the run is held as a
/// merge conflict.
#[test]
fn a_person_decides_at_a_gate_and_a_branch_resolves_the_conflict() {
    for choice in ["two", "myself"] {
        let project = Project::new(|marks| {
            resolving_lanes(
                marks,
                r#"      - kind: approval_gate
        id: decide
        name: Decide
        prompt: "Which version of {{ steps.checks.conflicts.files }}?"
        choices:
          - { id: one, label: Keep one }
          - { id: two, label: Keep two }
          - { id: myself, label: I'll resolve it }
      - kind: branch
        id: pick
        name: Pick
        cases:
          - id: one
            when:
              - { step: decide, field: choice, operator: equals, expected: one }
            steps:
              - { kind: shell_command, id: keep_one, name: Keep one, command: "printf 'export const a = 1;\\n' > app.ts" }
          - id: two
            when:
              - { step: decide, field: choice, operator: equals, expected: two }
            steps:
              - { kind: shell_command, id: keep_two, name: Keep two, command: "printf 'export const a = 2;\\n' > app.ts" }
"#,
            )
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
            ended(&events, "checks/pick/keep_two"),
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

/// A shell step in `on_merge_conflict:` resolves the conflict, reading the files in
/// `conflicts.files`.
#[test]
fn a_shell_step_resolves_the_files_in_conflicts_files() {
    let project = Project::new(|marks| {
        resolving_lanes(
            marks,
            r#"      - kind: shell_command
        id: resolve
        name: Resolve
        command: 'for f in $FILES; do printf "export const a = 3;\n" > "$f"; done'
        env:
          FILES: "{{ steps.checks.conflicts.files }}"
"#,
        )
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

/// An `on_merge_conflict:` step that fails fails the block, and with no `on_failure:` the run,
/// saying what conflicted and what failed; the step after the block doesn't run.
#[test]
fn a_failing_on_merge_conflict_step_fails_the_run() {
    let project = Project::new(|marks| {
        resolving_lanes(
            marks,
            r#"      - { kind: shell_command, id: resolve, name: Resolve, command: "exit 4" }
"#,
        )
    });
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.starts_with(
            "parallel block 'Checks' had a merge conflict, and its on_merge_conflict step 'Resolve' failed:"
        ),
        "{error}"
    );
    assert_eq!(
        ended(&events, "checks/resolve"),
        Some(RunStepStatus::Failed)
    );
    assert!(!project.marked("ship"));
}

/// Two lanes that each change `app.ts` their own way and a third that fails, under `join: pick`
/// (BRUK-178), with `pick` as the block's `pick:` steps (YAML lines, indented under it), and `ship`
/// after it, which marks what the block gave and the files it finds.
fn picking_lanes(marks: &Path, pick: &str) -> String {
    let marks = marks.display();
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: attempts
    name: Attempts
    join: pick
    lanes:
      - id: one
        steps:
          - {{ kind: shell_command, id: one, name: One, command: \"printf 'export const a = 1;\\\\n' > app.ts; echo one > one.txt\" }}
      - id: two
        steps:
          - {{ kind: shell_command, id: two, name: Two, command: \"printf 'export const a = 2;\\\\n' > app.ts\" }}
      - id: broken
        steps:
          - {{ kind: shell_command, id: broken, name: Broken, command: \"echo broken > broken.txt; exit 1\" }}
    pick:
{pick}  - kind: shell_command
    id: ship
    name: Ship
    command: \"printf '%s|%s' \\\"$STATUS\\\" \\\"$PICKED\\\" > '{marks}/ship'\"
    env:
      STATUS: \"{{{{ steps.attempts.status }}}}\"
      PICKED: \"{{{{ steps.attempts.picked }}}}\"
"
    )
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
            "      - { kind: approval_gate, id: choose, name: Choose, prompt: \"Which? {{ steps.attempts.lanes }}\", choices: lanes }\n",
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
            assert_eq!(node_path.to_string(), "attempts/choose");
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
    assert!(asked.contains("broken: failed"), "{asked}");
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
                &format!(
                    "      - {{ kind: shell_command, id: judge, name: Judge, writes: false, command: \"echo ' {named} '\" }}\n"
                ),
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
            error.contains(
                "parallel block 'Attempts' couldn't pick a lane: its pick steps named 'broken', which isn't 'one' or 'two'"
            ),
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
fn writing_mirrors(marks: &Path, join: &str, fast_command: &str) -> String {
    let marks = marks.display();
    format!(
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: mirrors
    name: Mirrors
    join: {join}
    lanes:
      - id: slow
        steps:
          - {{ kind: shell_command, id: slow, name: Slow, command: \"echo slow > slow.txt\" }}
          - {{ kind: shell_command, id: wait, name: Wait, command: \"touch '{marks}/waiting'; exec sleep 60\" }}
      - id: fast
        steps:
          - {{ kind: shell_command, id: fast, name: Fast, command: \"until [ -f '{marks}/waiting' ]; do sleep 0.05; done; {fast_command}\" }}
  - kind: shell_command
    id: ship
    name: Ship
    command: ls > '{marks}/ship' && printf '%s|%s' \"$CHANGES\" \"$DIFF\"
    env:
      CHANGES: \"{{{{ steps.mirrors.lanes.slow.changes }}}}\"
      DIFF: \"{{{{ steps.mirrors.lanes.slow.diff }}}}\"
"
    )
}

fn assert_stopped_mirror_diff(events: &[RunnerEvent]) {
    assert_eq!(
        ended(events, "mirrors/slow/wait"),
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
    assert_eq!(printed(&events, "ship"), "no files changed|");
    assert_stopped_mirror_diff(&events);
    assert!(lane_copies(&project.request).is_empty());
}

#[test]
fn a_writing_lane_stopped_by_a_failure_reports_no_changes() {
    // Under join: all, on_lane_failure defaults to cancel.
    let project =
        Project::new(|marks| writing_mirrors(marks, "all", "echo fast > fast.txt; exit 1"));
    let events = run_with(project.request.clone(), |_, _| {});
    assert_eq!(finished(&events).0, RunExecutionState::Failed);
    assert_eq!(
        ended(&events, "mirrors/fast/fast"),
        Some(RunStepStatus::Failed)
    );
    assert_stopped_mirror_diff(&events);
}

/// A block that fails brings no lane's changes in, and its lanes' copies stay until the run ends:
/// then they go, unless failed runs keep them (Keep failed git worktrees).
#[test]
fn a_failed_block_brings_nothing_in_and_its_copies_stay_as_asked() {
    let yaml = |_: &Path| {
        "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    on_lane_failure: wait
    lanes:
      - id: good
        steps:
          - { kind: shell_command, id: good, name: Good, command: \"echo good > good.txt\" }
      - id: bad
        steps:
          - { kind: shell_command, id: bad, name: Bad, command: \"sleep 0.2; echo bad > bad.txt; exit 1\" }
"
        .to_owned()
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
        let worktree = request.runtime_root.clone().unwrap().join("worktree");
        assert!(!worktree.join("good.txt").exists() && !worktree.join("bad.txt").exists());
        if keep {
            assert_eq!(
                lane_copies(&request),
                ["lane-checks-bad", "lane-checks-good"]
            );
            let kept = request
                .runtime_root
                .clone()
                .unwrap()
                .join("lane-checks-good");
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
        format!(
            "id: wf
name: Wf
steps:
  - {{ kind: shell_command, id: build, name: Build, command: \"touch '{marks}/build'\" }}
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, command: \"touch '{marks}/lint'\" }}
"
        )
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
        error.contains("parallel block 'Checks' has lanes that change files"),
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
        let marks = marks.display();
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: review
        steps:
          - {{ kind: approval_gate, id: review, name: Review, prompt: Go on? }}
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, writes: false, command: \"touch '{marks}/lint'\" }}
  - {{ kind: shell_command, id: ship, name: Ship, command: \"touch '{marks}/ship'\" }}
"
        )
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
                if node_path.to_string() == "checks/lint/lint" =>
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
        let marks = marks.display();
        format!(
            "id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: review
        steps:
          - {{ kind: approval_gate, id: review, name: Review, prompt: Go on? }}
      - id: lint
        steps:
          - {{ kind: shell_command, id: lint, name: Lint, writes: false, command: \"sleep 0.3; if [ ! -f '{marks}/moved' ]; then touch '{marks}/moved'; git checkout -q -b moved; fi\" }}
  - {{ kind: shell_command, id: ship, name: Ship, command: \"touch '{marks}/ship'\" }}
"
        )
    });
    let mut gate = None;
    let events = run_with(project.request.clone(), |_, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            gate = Some(gate_id.clone());
        }
    });
    let (status, _) = finished(&events);
    assert_eq!(status, RunExecutionState::Frozen);
    let gate = gate.expect("the gate asked");
    let mut resume: RunResume = events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::RunHeld { report } => report.resume.clone(),
            _ => None,
        })
        .expect("the held run can go on");
    assert!(
        resume
            .positions
            .iter()
            .any(|p| p.node.to_string() == "checks/review/review"),
        "{:?}",
        resume.positions
    );
    assert!(!project.marked("ship"));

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
        format!(
            r#"id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    join: all
    on_lane_failure: cancel
    lanes:
      - id: review
        steps:
          - {{ kind: approval_gate, id: gate, name: Review, prompt: Approve? }}
      - id: broken
        steps:
          - {{ kind: shell_command, id: fail, name: Fail, command: "while [ ! -f '{marks}/release' ]; do sleep 0.02; done; exit 1" }}
      - id: held
        steps:
          - {{ kind: shell_command, id: move, name: Move, writes: false, command: "git checkout -q -b moved" }}
          - {{ kind: shell_command, id: write, name: Write, command: "touch never" }}
    on_failure:
      then: continue
      steps:
        - {{ kind: shell_command, id: handle, name: Handle, command: "echo handled >> '{marks}/handled'" }}
  - {{ kind: shell_command, id: after, name: After, command: "echo after >> '{marks}/after'" }}
"#
        )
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
    let moved = resume
        .positions
        .iter()
        .find(|p| p.node.to_string() == "checks/held/move")
        .unwrap();
    assert!(
        resume
            .lane_copies
            .contains(&moved.copies.last().unwrap().dir)
    );
    let gate = resume
        .positions
        .iter()
        .find(|p| p.node.to_string() == "checks/review/gate")
        .unwrap();
    let gate_index = gate.step_index.unwrap();
    assert_eq!(view.steps[gate_index].status, RunStepStatus::NeedsApproval);
    let gate_id = approval_gate_id(&project.request.run_id, gate_index);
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
        ended(&events, "checks/held/move"),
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
fn a_siblings_next_loop_attempt_discards_changes_without_waiting_during_a_hold() {
    let project = Project::new(|marks| {
        let marks = marks.display();
        format!(
            r#"id: wf
name: Wf
steps:
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: poll
        steps:
          - kind: loop
            id: poll
            name: Poll
            max_attempts: 2
            wait_between: one_minute
            discard_file_changes: true
            steps:
              - kind: shell_command
                id: check
                name: Check
                command: "if [ -f '{marks}/retried' ]; then exit 0; fi; while [ ! -f '{marks}/release' ]; do sleep 0.02; done; touch '{marks}/retried'; echo dirty > app.ts; exit 1"
      - id: held
        steps:
          - {{ kind: shell_command, id: move, name: Move, writes: false, command: "if [ ! -f '{marks}/moved' ]; then touch '{marks}/moved'; git checkout -q -b moved; fi" }}
"#
        )
    });
    let release = project.marks.join("release");
    let mut request = project.request.clone();
    let waits = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&waits);
    request.test_hooks.loop_wait = Some(Arc::new(move |wait| recorded.lock().unwrap().push(wait)));
    let events = run_with(request.clone(), |control, event| {
        crate::tests::release_during_hold(control, event, "check", &release);
    });
    assert_eq!(finished(&events), (RunExecutionState::Frozen, None));
    let resume = held_report(&events).resume.unwrap();
    let check = resume
        .positions
        .iter()
        .find(|p| p.node.to_string() == "checks/poll/poll/check")
        .unwrap();
    assert_eq!(check.loops.last().unwrap().attempt, 2);
    let file = check.copies.last().unwrap().dir.join("app.ts");
    assert_eq!(fs::read_to_string(file).unwrap(), "export {};\n");
    request.resume = Some(resume);
    let events = run_with(request, |_, _| {});
    assert_eq!(finished(&events), (RunExecutionState::Succeeded, None));
    assert!(waits.lock().unwrap().is_empty());
}

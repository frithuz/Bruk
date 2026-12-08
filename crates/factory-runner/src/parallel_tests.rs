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
use factory_workflows::workflow_run::{RunExecutionState, RunStepStatus};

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

/// A block with a lane that writes is refused before any step runs, until lanes get their own
/// worktrees.
#[test]
fn a_block_with_a_writing_lane_is_refused_before_any_step() {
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
          - {{ kind: shell_command, id: lint, name: Lint, command: \"true\" }}
"
        )
    });
    let events = run_with(project.request.clone(), |_, _| {});
    let (status, error) = finished(&events);
    assert_eq!(status, RunExecutionState::Failed);
    let error = error.unwrap();
    assert!(
        error.contains("step 'Lint' in parallel block 'Checks' may change the run's files"),
        "{error}"
    );
    assert!(!project.marked("build"));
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
